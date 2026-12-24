//! The one long-lived process AI clients reach directly over Streamable HTTP,
//! instead of each launching a stdio bridge. Each workspace gets its own `Shim`
//! (project defaults, sonarless_* tools, routing to remote servers), so behaviour
//! matches the bridge; containers start on the first request and every request
//! counts as activity for the idle watcher.
mod http;
mod pid;
mod status;
#[cfg(test)]
mod tests;

pub use http::{AlreadyRunning, End};
pub use pid::stop;

#[cfg(test)]
pub use status::GatewaySession;
pub use status::{GatewayState, since, state};

use super::shim::{Message, Notify, Shim, decode_messages, take_workspace_arg, tool_error};
use crate::config::Config;
use crate::{gofmt, http as client, idle, project};
use anyhow::{Result, bail};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::mpsc;

/// Carries the client's workspace directory, so the gateway can default
/// projectKey per workspace as the stdio bridge does.
pub const WORKSPACE_HEADER: &str = "X-Sonarless-Workspace";

/// Drops a workspace's session after this long without requests.
const SESSION_TTL: Duration = Duration::from_secs(60 * 60);
/// How many notifications a stuck event stream holds before it misses some.
const STREAM_QUEUE: usize = 8;

/// How many messages of one batch are answered at a time.
const BATCH_THREADS: usize = 32;

/// Builds the shim of a workspace ("" = no workspace known).
pub type NewSession = Box<dyn Fn(&str) -> Result<Shim> + Send + Sync>;

pub struct Gateway {
    cfg: Arc<Config>,
    /// Clients must send "Authorization: Bearer <token>".
    token: String,
    version: &'static str,
    new_session: NewSession,
    started: SystemTime,
    sessions: Mutex<BTreeMap<String, Arc<Session>>>,
    inflight: AtomicUsize,
}

struct Session {
    shim: Arc<Shim>,
    used: Mutex<SystemTime>,
    events: Arc<Events>,
}

/// The open event streams of a session.
#[derive(Default)]
struct Events(Mutex<Streams>);

#[derive(Default)]
struct Streams {
    open: Vec<mpsc::Sender<Message>>,
    /// By method: notifications sent while no stream was open.
    pending: BTreeMap<String, Message>,
}

/// What a POST is answered with.
enum Reply {
    /// Only notifications and responses came in.
    Accepted,
    Json(Vec<u8>),
    Events(Vec<u8>),
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn log(text: &str) {
    eprintln!("{} {text}", gofmt::rfc3339(SystemTime::now()));
}

impl Events {
    /// Pushes a server-initiated message to the open event streams, or keeps it for
    /// the next one (a client may open its stream after a cold start finished).
    fn notify(&self, m: Message) {
        let mut streams = lock(&self.0);
        streams.open.retain(|s| !s.is_closed());
        if streams.open.is_empty() {
            streams.pending.insert(m.method.clone(), m);
            return;
        }
        for stream in &streams.open {
            let _ = stream.try_send(m.clone()); // a stuck stream must not block the shim
        }
    }

    fn subscribe(&self) -> mpsc::Receiver<Message> {
        let (stream, messages) = mpsc::channel(STREAM_QUEUE);
        let mut streams = lock(&self.0);
        for m in std::mem::take(&mut streams.pending).into_values() {
            let _ = stream.try_send(m);
        }
        streams.open.retain(|s| !s.is_closed());
        streams.open.push(stream);
        messages
    }

    fn count(&self) -> usize {
        lock(&self.0).open.iter().filter(|s| !s.is_closed()).count()
    }

    /// Ends every open stream.
    fn close(&self) {
        lock(&self.0).open.clear();
    }
}

impl Session {
    fn touch(&self) {
        *lock(&self.used) = SystemTime::now();
    }
}

/// Counts a request as being served until it is dropped.
struct InFlight(Arc<Gateway>);

impl InFlight {
    fn new(g: &Arc<Gateway>) -> Self {
        g.inflight.fetch_add(1, Ordering::SeqCst);
        Self(g.clone())
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.inflight.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Gateway {
    pub fn new(cfg: Arc<Config>, token: String, version: &'static str, new_session: NewSession) -> Self {
        Self {
            cfg,
            token,
            version,
            new_session,
            started: SystemTime::now(),
            sessions: Mutex::default(),
            inflight: AtomicUsize::new(0),
        }
    }

    /// Whether a request is being served right now.
    fn busy(&self) -> bool {
        self.inflight.load(Ordering::SeqCst) > 0
    }

    fn session(&self, workspace: &str) -> Result<Arc<Session>> {
        let key = workspace_key(workspace);
        if let Some(s) = lock(&self.sessions).get(&key) {
            s.touch();
            return Ok(s.clone());
        }
        // Built without the lock: it reads the workspace's files.
        let mut shim = (self.new_session)(&key)?;
        let events = Arc::new(Events::default());
        shim.stateless = true;
        shim.ask_workspace = key.is_empty();
        shim.notify = Some({
            let events = events.clone();
            Box::new(move |m| events.notify(m)) as Notify
        });
        let fresh = Arc::new(Session {
            shim: Arc::new(shim),
            used: Mutex::new(SystemTime::now()),
            events,
        });
        let s = lock(&self.sessions)
            .entry(key.clone())
            .or_insert_with(|| fresh.clone())
            .clone();
        if Arc::ptr_eq(&s, &fresh) {
            s.shim.start();
            log(&format!("session for workspace {key:?}"));
        }
        s.touch();
        Ok(s)
    }

    /// Forgets the sessions of workspaces nobody has used for a while.
    fn sweep(&self) {
        let used = |s: &Session| lock(&s.used).elapsed().unwrap_or_default();
        lock(&self.sessions).retain(|_, s| used(s) <= SESSION_TTL);
    }

    fn close_streams(&self) {
        for s in lock(&self.sessions).values() {
            s.events.close();
        }
    }

    /// Answers the JSON-RPC message or batch a client POSTed. It blocks for as long
    /// as the tools take.
    fn answer(&self, workspace: &str, body: &[u8]) -> Reply {
        let batch = body.trim_ascii().starts_with(b"[");
        let messages = decode_messages(body);
        let Some(first) = messages.first() else {
            let null = serde_json::value::to_raw_value(&()).ok();
            return Reply::Json(Message::error(null, -32700, "parse error".into()).line());
        };
        let own = match self.session(workspace) {
            Ok(s) => s,
            Err(e) => return Reply::Json(first.fail(-32603, format!("sonarless-mcp: {e:#}")).line()),
        };
        // A message without a method is a response from the client: this server never asks.
        let calls: Vec<_> = messages.into_iter().filter(|m| !m.method.is_empty()).collect();
        let requests = calls.iter().filter(|m| m.is_request()).count();
        let replies = Mutex::new(vec![]);
        let collect = |m: Message| lock(&replies).push(m);
        let helpers = calls.len().min(BATCH_THREADS).saturating_sub(1);
        let calls = Mutex::new(calls.into_iter());
        let work = || {
            loop {
                let Some(m) = lock(&calls).next() else { break };
                self.route(&own, m, &collect);
            }
        };
        thread::scope(|scope| {
            for _ in 0..helpers {
                // Without the thread, the others do its work.
                let _ = thread::Builder::new().spawn_scoped(scope, work);
            }
            work();
        });
        let replies = replies.into_inner().unwrap_or_else(PoisonError::into_inner);
        match &replies[..] {
            _ if requests == 0 => Reply::Accepted,
            _ if batch => {
                let lines: Vec<_> = replies.iter().map(|m| m.line().trim_ascii_end().to_vec()).collect();
                Reply::Json([&b"["[..], &lines.join(&b','), b"]\n"].concat())
            }
            [reply] => Reply::Json(reply.line()),
            // Progress or log notifications came with the answer: stream them in order.
            _ => Reply::Events(replies.iter().flat_map(event).collect()),
        }
    }

    /// Answers one message, in the session of the workspace it names if it names one.
    fn route(&self, own: &Session, mut m: Message, out: &dyn Fn(Message)) {
        let Some(ws) = take_workspace_arg(&mut m) else {
            own.touch();
            return own.shim.handle(m, out);
        };
        // The client named its workspace in the call: answer it in that workspace's
        // session, as if it had sent the header.
        if workspace_key(&ws).is_empty() {
            let dir = Path::new(&ws);
            let what = if dir.is_absolute() && dir.is_dir() {
                "your home folder, a folder that contains it or a whole disk, not a project"
            } else {
                "not an existing absolute directory"
            };
            return out(m.reply(tool_error(&format!(
                "workspace {ws:?} is {what}; pass the absolute path of the project you are working in"
            ))));
        }
        // The client listens to its own session: keep it, and tell it what changed.
        own.touch();
        own.shim.reload_remotes();
        match self.session(&ws) {
            Ok(s) => s.shim.handle(m, out),
            Err(e) => out(m.fail(-32603, format!("sonarless-mcp: {e:#}"))),
        }
    }
}

/// `m` as a server-sent event.
fn event(m: &Message) -> Vec<u8> {
    [&b"event: message\ndata: "[..], &m.line(), b"\n"].concat()
}

/// The project root the header names, or "" when the client sent nothing usable
/// (unexpanded placeholder, relative or missing dir) or a folder that is no
/// project: the home folder of a client that runs one process for all of them.
fn workspace_key(ws: &str) -> String {
    let dir = Path::new(ws.trim());
    if !dir.is_absolute() || !dir.is_dir() {
        return String::new();
    }
    let root = project::find_root(&project::clean(dir));
    if project::is_nobodys(&root) {
        return String::new();
    }
    root.to_string_lossy().into_owned()
}

/// Whether a gateway answers /health on the port.
pub fn alive(cfg: &Config) -> bool {
    let url = cfg.gateway_health_url();
    let answer = client::within(&url, Duration::from_secs(1)).get(&url).call();
    answer.is_ok_and(|r| r.status() == 200)
}

/// Starts the gateway in the background unless one answers, and waits (up to
/// `wait`) until it does. Cheap when it is already up.
pub fn ensure(cfg: &Config, wait: Duration) -> Result<()> {
    if alive(cfg) {
        return Ok(());
    }
    idle::spawn::detached(cfg, "gateway.log", &["serve"])?;
    let deadline = Instant::now() + wait;
    while !alive(cfg) {
        if Instant::now() > deadline {
            bail!(
                "gateway not answering on {} after {}; see {}",
                cfg.gateway_url(),
                gofmt::duration(wait),
                cfg.cache_dir.join("gateway.log").display()
            );
        }
        thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}
