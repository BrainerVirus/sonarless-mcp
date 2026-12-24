//! Bridges a client to the SonarQube MCP servers: it boots them on demand, keeps
//! tokens fresh, defaults projectKey (and a remote's branch) for the workspace,
//! and routes each tool call to the server the agent picks with the extra
//! `server` argument. `sonarless-mcp mcp` runs one over stdio; the gateway drives
//! one per workspace over HTTP.
mod annotate;
mod args;
mod backend;
mod cache;
mod forward;
mod issues;
mod message;
mod notes;
mod route;
mod scan_wait;
mod syntax;
#[cfg(test)]
pub mod testing;
#[cfg(test)]
mod tests;
mod workspace;

pub use backend::{Backend, Endpoint};

pub use message::{Message, decode_messages, tool_error};

pub use workspace::{WORKSPACE_ARG, take_workspace_arg};

use crate::config::Config;
use crate::project::Project;
use crate::sonar::Log;
use crate::{gofmt, idle};
use anyhow::{Result, bail};
use message::{Raw, call_params, raw, tool_result};
use route::Refusal;
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};
use std::ffi::OsString;
use std::io::{BufRead, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, RwLock};
use std::time::{Duration, Instant, SystemTime};
use std::{fs, thread};

/// The longest message a client may send on one line.
const MAX_LINE: u64 = 64 << 20;
/// How long a server that just came up may take to list its tools again.
const LIST_AGAIN: Duration = Duration::from_secs(10);
/// A line buffer that grew past this is given back after its message.
const KEPT_LINE: usize = 16 << 10;

/// Runs a local tool with its arguments; the text goes to the agent.
pub type RunTool = Arc<dyn Fn(&Value) -> Result<String> + Send + Sync>;

/// One of sonarless-mcp's own tools, answered by the bridge.
#[derive(Clone)]
pub struct LocalTool {
    /// The tool as tools/list shows it (name, description, inputSchema, annotations).
    pub definition: Value,
    pub run: RunTool,
}

/// Receives the messages the server starts itself (tools/list_changed).
pub type Notify = Box<dyn Fn(Message) + Send + Sync>;
/// Rebuilds the backends, the local one first.
pub type Reload = Box<dyn Fn() -> Result<Vec<Backend>> + Send + Sync>;

/// How long the bridge waits for what.
#[derive(Clone, Copy)]
struct Waits {
    /// For a cold start, before initialize and tools/list are answered from the
    /// cache; MCP clients often give up on servers after ~30s.
    start: Duration,
    /// `start` for HTTP clients, which can not be told later that the tool list
    /// changed; it stays under Codex's 10s startup timeout.
    stateless_start: Duration,
    /// For a running scan of the project a call is about: under the 60s tool
    /// timeout some clients have.
    scan: Duration,
    scan_poll: Duration,
    /// After a failed reload, before the unchanged files are tried again.
    reload_retry: Duration,
}

impl Default for Waits {
    fn default() -> Self {
        Self {
            start: Duration::from_secs(3),
            stateless_start: Duration::from_secs(8),
            scan: Duration::from_secs(45),
            scan_poll: Duration::from_secs(1),
            reload_retry: Duration::from_secs(10),
        }
    }
}

pub struct Shim {
    pub cfg: Arc<Config>,
    pub project: Option<Project>,
    pub log: Log,
    /// sonarless-mcp's own tools.
    pub local: Box<dyn Fn() -> Vec<LocalTool> + Send + Sync>,
    /// Served over HTTP by the gateway: a cold start waits longer before it is
    /// answered without SonarQube's tools.
    pub stateless: bool,
    /// The client sent no workspace (a gateway session without the workspace
    /// header, e.g. VS Code's Copilot harness), so every tool takes a `workspace`
    /// argument the gateway routes on.
    pub ask_workspace: bool,
    /// Set by `run` for stdio; the gateway forwards to its event streams.
    pub notify: Option<Notify>,
    /// Called after remotes.json or a remote's token file changed, so a remote
    /// added, updated or removed (or a new token) reaches this session on its next
    /// request. None keeps the backends the shim started with.
    pub reload: Option<Reload>,

    /// [0] is the default (local). A reload swaps the list, so an in-flight call
    /// finishes on the backend it got.
    backends: RwLock<Arc<[Arc<Backend>]>>,
    remotes: Mutex<Remotes>,
    /// Made for the first backend that is reached over HTTP.
    http: OnceLock<ureq::Agent>,
    /// How the first boot of the default backend ended.
    booted: Mutex<Option<Result<(), String>>>,
    boot_ended: Condvar,
    /// initialize or tools/list was answered without SonarQube's tools.
    degraded: AtomicBool,
    /// The tools/list a client got from the cache, before SonarQube was up.
    listed_cold: Mutex<Option<Arc<RawValue>>>,
    touched: Mutex<Option<Instant>>,
    /// When a call last fetched tools/list for an unknown schema.
    schemas_at: Mutex<Option<Instant>>,
    waits: Waits,
}

/// The remotes' files as last seen.
#[derive(Default)]
struct Remotes {
    stamp: Stamp,
    /// After a failed reload, when the same files are tried again.
    retry: Option<Instant>,
}

type Stamp = Vec<(OsString, u64, Option<SystemTime>)>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shim {
    /// A shim over `backends`, the local one first.
    pub fn new(cfg: Arc<Config>, backends: Vec<Backend>, project: Option<Project>, log: Log) -> Self {
        Self {
            cfg,
            project,
            log,
            local: Box::new(Vec::new),
            stateless: false,
            ask_workspace: false,
            notify: None,
            reload: None,
            backends: RwLock::new(backends.into_iter().map(Arc::new).collect()),
            remotes: Mutex::default(),
            http: OnceLock::new(),
            booted: Mutex::new(None),
            boot_ended: Condvar::new(),
            degraded: AtomicBool::new(false),
            listed_cold: Mutex::new(None),
            touched: Mutex::new(None),
            schemas_at: Mutex::new(None),
            waits: Waits::default(),
        }
    }

    fn backends(&self) -> Arc<[Arc<Backend>]> {
        self.backends.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn default_backend(&self) -> Arc<Backend> {
        self.backends()[0].clone()
    }

    /// Boots the default backend in the background; `handle` waits on it.
    pub fn start(self: &Arc<Self>) {
        lock(&self.remotes).stamp = self.remotes_stamp();
        let shim = self.clone();
        thread::spawn(move || {
            let result = shim.default_backend().boot(shim.project.as_ref());
            let up = result.is_ok();
            *lock(&shim.booted) = Some(result.map_err(|e| format!("{e:#}")));
            shim.boot_ended.notify_all();
            if up {
                shim.after_boot();
            }
        });
    }

    /// Serves MCP on `input` and `output` until `input` closes.
    pub fn run(mut self, input: impl BufRead, output: impl Write + Send + 'static) -> Result<()> {
        let output = Mutex::new(output);
        self.notify = Some(Box::new(move |m| {
            let line = m.line();
            let mut output = lock(&output);
            // A client that is gone also closes its end of `input`.
            let _ = output.write_all(&line).and_then(|()| output.flush());
        }));
        let shim = &Arc::new(self);
        shim.start();
        thread::scope(|requests| {
            shim.read(input, |m| {
                let request = Arc::new(Mutex::new(Some(m)));
                let theirs = request.clone();
                let answer = |request: &Mutex<Option<Message>>| {
                    if let Some(m) = lock(request).take() {
                        shim.handle(m, &|m| shim.send(m));
                    }
                };
                // An OS out of threads: answer here, before reading on.
                if thread::Builder::new()
                    .spawn_scoped(requests, move || answer(&theirs))
                    .is_err()
                {
                    answer(&request);
                }
            })
        })
    }

    /// Reads messages until `input` closes, one per line.
    fn read(&self, mut input: impl BufRead, serve: impl Fn(Message)) -> Result<()> {
        let mut line = vec![];
        loop {
            line.clear();
            line.shrink_to(KEPT_LINE);
            if input.by_ref().take(MAX_LINE).read_until(b'\n', &mut line)? == 0 {
                return Ok(());
            }
            if line.len() as u64 == MAX_LINE {
                bail!("a message is longer than {} MiB", MAX_LINE >> 20);
            }
            if line.trim_ascii().is_empty() {
                continue;
            }
            match Message::parse(&line) {
                Err(e) => self.send(Message::error(Some(raw(&())), -32700, format!("parse error: {e}"))),
                // A response from the client has no method: this server never asks.
                Ok(m) if m.method.is_empty() => {}
                Ok(m) => serve(m),
            }
        }
    }

    fn send(&self, m: Message) {
        if let Some(notify) = &self.notify {
            notify(m);
        }
    }

    /// Answers one message; every answer goes to `out`.
    pub fn handle(&self, msg: Message, out: &dyn Fn(Message)) {
        self.touch();
        self.reload_remotes();
        if ["initialize", "tools/list"].contains(&&*msg.method)
            && let Some(reason) = self.not_up()
        {
            return self.answer_cold(&msg, &reason, out);
        }
        if !msg.is_request() {
            return self.pass_notification(&msg);
        }
        if msg.method == "tools/call" {
            return self.call(msg, out);
        }
        self.wait_booted(None);
        match self.forward(&self.default_backend(), &msg, None) {
            Ok(replies) => self.relay(&msg, replies, out),
            Err(e) => out(msg.fail(-32603, format!("sonarless-mcp: {e:#}"))),
        }
    }

    /// Why SonarQube's tools can't be listed yet, after waiting for a cold start.
    fn not_up(&self) -> Option<String> {
        let wait = if self.stateless {
            self.waits.stateless_start
        } else {
            self.waits.start
        };
        match self.wait_booted(Some(wait)) {
            Some(Ok(())) => None,
            Some(Err(e)) => Some(format!("SonarQube is not available right now: {e}")),
            None => Some(
                "SonarQube is starting (the first start can take a minute); its tools appear when it is up.".into(),
            ),
        }
    }

    /// Answers initialize or tools/list from the cache. With nothing cached and
    /// SonarQube still starting or unable to start (e.g. Docker down) the bridge
    /// comes up anyway with the sonarless_* tools so the agent isn't stuck;
    /// tools/list_changed follows once it's up.
    fn answer_cold(&self, msg: &Message, reason: &str, out: &dyn Fn(Message)) {
        let params: Value = msg
            .params
            .as_deref()
            .and_then(|p| serde_json::from_str(p.get()).ok())
            .unwrap_or_default();
        let asked = params["protocolVersion"].as_str().filter(|v| !v.is_empty());
        if let Some(cached) = cache::get(&self.cfg, &msg.method) {
            let mut answer = self.annotate(&msg.method, &cached);
            // Saved for a client that may have asked for another version.
            if msg.method == "initialize"
                && let Some(asked) = asked
                && let Ok(mut init) = serde_json::from_str::<Map<String, Value>>(answer.get())
            {
                init.insert("protocolVersion".into(), json!(asked));
                answer = raw(&init);
            }
            out(msg.reply(answer));
            if msg.method == "tools/list" {
                *lock(&self.listed_cold) = Some(cached);
                self.tell_if_up();
            }
            return;
        }
        let mut urgent = String::new();
        let answer = if msg.method == "tools/list" {
            json!({"tools": []})
        } else {
            let hint = if self.stateless {
                " If they don't appear by themselves, reconnect this MCP server (e.g. /mcp in Claude Code) once it is up."
            } else {
                ""
            };
            urgent = format!("{reason}{hint}");
            json!({
                "protocolVersion": asked.unwrap_or("2025-06-18"),
                "capabilities": {"tools": {"listChanged": true}},
                "serverInfo": {"name": "sonarless-mcp"},
                "instructions": "",
            })
        };
        self.degraded.store(true, Ordering::SeqCst);
        let mut answer = self.annotate(&msg.method, &raw(&answer));
        if !urgent.is_empty() {
            answer = annotate::instruct_first(&answer, &urgent);
        }
        out(msg.reply(answer));
        self.tell_if_up();
    }

    /// The boot may have ended since the wait did, before a cold answer was noted.
    fn tell_if_up(&self) {
        if let Some(Ok(())) = self.wait_booted(Some(Duration::ZERO)) {
            self.tell_list_changed();
        }
    }

    /// Best effort, once SonarQube is up.
    fn pass_notification(&self, msg: &Message) {
        if let Some(Ok(())) = self.wait_booted(Some(Duration::ZERO)) {
            let _ = self.forward(&self.default_backend(), msg, None);
        }
    }

    fn call(&self, mut msg: Message, out: &dyn Fn(Message)) {
        let (name, args) = call_params(msg.params.as_deref());
        if let Some(tool) = self.local_tool(&name) {
            // Local tools don't need SonarQube, so they work even while it is starting or down.
            let (text, failed) = match (tool.run)(&Value::Object(args)) {
                Ok(text) => (text, false),
                Err(e) => (format!("{e:#}"), true),
            };
            return out(msg.reply(tool_result(&text, failed)));
        }
        self.wait_booted(None);
        let routed = match self.route(msg.params.take()) {
            Ok(routed) => routed,
            Err(Refusal::Tool(text)) => return out(msg.reply(tool_error(&text))),
            Err(Refusal::Protocol(text)) => return out(msg.fail(-32602, format!("sonarless-mcp: {text}"))),
        };
        msg.params = routed.params;
        let scan_note = if routed.backend.remote {
            None
        } else {
            self.wait_for_scan(msg.params.as_deref())
        };
        let mut replies = match self.call_tool(&routed.backend, &msg) {
            Ok(replies) => replies,
            Err(e) => return out(msg.reply(tool_error(&format!("{e:#}")))),
        };
        if routed.backend.remote {
            self.remote_notes(&routed.backend, &msg, &mut replies);
        }
        for r in replies.iter_mut().filter(|r| r.answers(&msg) && r.error.is_none()) {
            if let Some(note) = &scan_note {
                r.append(note);
            }
            if self.ask_workspace && r.is_tool_error() {
                r.append(&format!("sonarless-mcp: {}", workspace::REMINDER));
            }
            if !routed.notes.is_empty() {
                r.append(&format!("sonarless-mcp: {}", routed.notes.join(" ")));
            }
        }
        self.relay(&msg, replies, out);
    }

    /// Passes the server's replies on, initialize and tools/list annotated.
    fn relay(&self, msg: &Message, replies: Vec<Message>, out: &dyn Fn(Message)) {
        let mut answered = false;
        for mut r in replies {
            if r.answers(msg) {
                answered = true;
                if ["initialize", "tools/list"].contains(&&*msg.method)
                    && let Some(result) = r.result.take_if(|_| r.error.is_none())
                {
                    r.result = Some(self.annotate(&msg.method, &result));
                    cache::put(&self.cfg, &msg.method, result);
                }
            }
            out(r);
        }
        if !answered {
            // An empty or garbled body, or a 202 to a request: never leave the client waiting.
            out(if msg.method == "tools/call" {
                msg.reply(tool_error(NO_ANSWER))
            } else {
                msg.fail(-32603, format!("sonarless-mcp: {NO_ANSWER}"))
            });
        }
    }

    fn annotate(&self, method: &str, result: &RawValue) -> Raw {
        if method == "initialize" {
            self.annotate_initialize(result)
        } else {
            self.annotate_tools(result)
        }
    }

    fn local_tool(&self, name: &str) -> Option<LocalTool> {
        (self.local)().into_iter().find(|t| t.definition["name"] == name)
    }

    /// How the first boot ended, waiting for it at most `limit` (none: until it ends).
    fn wait_booted(&self, limit: Option<Duration>) -> Option<Result<(), String>> {
        let booted = lock(&self.booted);
        let booting = |b: &mut Option<_>| b.is_none();
        let booted = match limit {
            None => self
                .boot_ended
                .wait_while(booted, booting)
                .unwrap_or_else(PoisonError::into_inner),
            Some(limit) => {
                self.boot_ended
                    .wait_timeout_while(booted, limit, booting)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0
            }
        };
        booted.clone()
    }

    /// Runs after a backend came up: keep the idle watcher alive (it exits after
    /// stopping the containers) and, if clients were answered without SonarQube's
    /// tools, tell them the list changed.
    fn after_boot(&self) {
        if let Err(e) = idle::ensure_watcher(&self.cfg) {
            (self.log)(&format!("sonarless-mcp: idle watcher not started: {e:#}"));
        }
        self.tell_list_changed();
    }

    fn tell_list_changed(&self) {
        let outdated = self.cold_list_is_outdated();
        if self.degraded.swap(false, Ordering::SeqCst) || outdated {
            self.send(Message::list_changed());
        }
    }

    /// Whether SonarQube, now up, lists other tools than the cache did: another
    /// version of it or of its MCP server may have started. Then the instructions
    /// are saved again too, for the next cold start.
    fn cold_list_is_outdated(&self) -> bool {
        let local = self.default_backend();
        if !local.ready() {
            return false; // only a remote came up
        }
        let Some(shown) = lock(&self.listed_cold).take() else {
            return false;
        };
        let ask = |method: &str| {
            let ask = format!(r#"{{"jsonrpc":"2.0","id":"again","method":{method:?},"params":{{}}}}"#);
            let ask = Message::parse(ask.as_bytes()).expect("a request");
            let replies = self.forward(&local, &ask, Some(LIST_AGAIN)).unwrap_or_default();
            let answer = replies.into_iter().find(|r| r.answers(&ask))?;
            answer.result.filter(|_| answer.error.is_none())
        };
        let Some(list) = ask("tools/list").filter(|list| list.get() != shown.get()) else {
            return false;
        };
        cache::put(&self.cfg, "tools/list", list);
        if let Some(init) = ask("initialize") {
            cache::put(&self.cfg, "initialize", init);
        }
        true
    }

    /// Identifies the current version of remotes.json and of the remotes' token
    /// files, so a token written on its own reloads too. A few stats per request
    /// are cheap next to the HTTP call.
    fn remotes_stamp(&self) -> Stamp {
        let dir = &self.cfg.config_dir;
        let mut files = vec![dir.join("remotes.json")];
        for entry in fs::read_dir(dir.join("remotes")).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "token") {
                files.push(path);
            }
        }
        files.sort();
        let stat = |path: std::path::PathBuf| {
            let meta = fs::metadata(&path).ok()?;
            Some((path.into_os_string(), meta.len(), meta.modified().ok()))
        };
        files.into_iter().filter_map(stat).collect()
    }

    /// Picks up remotes.json and token changes (remote add, update, remove)
    /// without a client restart: the remote backends are rebuilt, the booted local
    /// one is kept, and clients are told the tool list (its `server` choices)
    /// changed.
    pub fn reload_remotes(&self) {
        let Some(reload) = &self.reload else { return };
        let stamp = self.remotes_stamp();
        // Held while the files are read: a request that arrives meanwhile must see
        // the new remotes too.
        let mut seen = lock(&self.remotes);
        if stamp == seen.stamp && seen.retry.is_none_or(|at| Instant::now() < at) {
            return;
        }
        seen.stamp = stamp;
        match reload() {
            Err(e) => {
                // Try the same files again after a pause rather than on every request.
                let pause = self.waits.reload_retry;
                seen.retry = Some(Instant::now() + pause);
                (self.log)(&format!(
                    "sonarless-mcp: remotes changed but could not be reloaded (retrying in {}): {e:#}",
                    gofmt::duration(pause)
                ));
            }
            Ok(fresh) => {
                seen.retry = None;
                let remotes = fresh.into_iter().skip(1).map(Arc::new);
                let next = std::iter::once(self.default_backend()).chain(remotes).collect();
                *self.backends.write().unwrap_or_else(PoisonError::into_inner) = next;
                drop(seen);
                self.send(Message::list_changed());
            }
        }
    }

    /// Records activity for the idle watcher, at most every 30s.
    fn touch(&self) {
        let mut touched = lock(&self.touched);
        if touched.is_none_or(|at| at.elapsed() > Duration::from_secs(30)) {
            *touched = Some(Instant::now());
            drop(touched);
            idle::touch(&self.cfg);
        }
    }
}

const NO_ANSWER: &str = "the SonarQube MCP server returned no answer for this request";
