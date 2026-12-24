//! Detects AI clients (Claude Code, Grok Build, opencode, VS Code, Codex) and
//! registers or removes the `sonarqube` MCP server in each one's own config.
//! Presence means a real executable or app install; a config dir alone doesn't
//! count.
pub mod autostart;
pub mod json;
pub mod skill;
mod toml;
#[path = "../tui.rs"]
pub mod tui;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use std::{env, fs, thread};

/// The MCP server name registered in every client.
pub const SERVER_NAME: &str = "sonarqube";
/// Used when the user already has a different "sonarqube" server (e.g. a remote
/// SonarQube); that entry is never overwritten.
const ALT_SERVER_NAME: &str = "sonarqube-local";
const NAMES: [&str; 2] = [SERVER_NAME, ALT_SERVER_NAME];
/// The header that names a client's workspace to the gateway.
const WORKSPACE_HEADER: &str = "X-Sonarless-Workspace";

type Look = Box<dyn Fn(&str) -> Option<PathBuf>>;
type Run = Box<dyn Fn(&str, &[&str]) -> Result<String>>;
type Var = Box<dyn Fn(&str) -> Option<String>>;

/// What detection and registration look at (overridable in tests).
pub struct Env {
    pub home: PathBuf,
    /// linux, darwin, windows, ...: the names files and messages have always used.
    pub goos: &'static str,
    /// PATH lookup.
    pub look: Look,
    /// Runs a program and returns its output, stdout and stderr together.
    pub run: Run,
    /// Whether an app install path exists.
    pub app: Box<dyn Fn(&Path) -> bool>,
    /// An environment variable, if set and not empty.
    pub var: Var,
    /// Where the skill registry lives; none is sonarless-mcp's config dir.
    pub config_dir: Option<PathBuf>,
}

impl Env {
    /// The real home, OS and PATH (plus common user bin dirs that non-interactive
    /// shells often lack).
    pub fn real() -> Self {
        let home = crate::config::home_dir().unwrap_or_default();
        let goos = match env::consts::OS {
            "macos" => "darwin",
            os => os,
        };
        let look = {
            let home = home.clone();
            move |name: &str| find(&home, goos, name)
        };
        Self {
            run: Box::new({
                let look = look.clone();
                move |name, args| run(look(name), name, args)
            }),
            look: Box::new(look),
            app: Box::new(|path| path.exists()),
            var: Box::new(crate::config::env_var),
            home,
            goos,
            config_dir: None,
        }
    }

    pub fn has(&self, name: &str) -> bool {
        (self.look)(name).is_some()
    }

    fn app_at(&self, path: PathBuf) -> bool {
        (self.app)(&path)
    }

    /// `under` in the directory the variable names, or in the home at `fallback`.
    fn var_or_home(&self, name: &str, fallback: &str, under: &str) -> PathBuf {
        match (self.var)(name) {
            Some(dir) => at(Path::new(&dir), under),
            None => at(&at(&self.home, fallback), under),
        }
    }

    /// The per-OS dir where editors keep user settings.
    fn app_data(&self) -> PathBuf {
        match self.goos {
            "darwin" => at(&self.home, "Library/Application Support"),
            "windows" => self.var_or_home("APPDATA", "AppData/Roaming", ""),
            _ => self.var_or_home("XDG_CONFIG_HOME", ".config", ""),
        }
    }

    /// opencode's config dir.
    fn opencode_dir(&self) -> PathBuf {
        if self.goos == "windows" {
            return at(&self.home, ".config/opencode");
        }
        self.var_or_home("XDG_CONFIG_HOME", ".config", "opencode")
    }
}

/// `under` (slash-separated) in `dir`, without "." and ".." elements.
pub fn at(dir: &Path, under: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for part in dir.join(under).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir if matches!(out.components().next_back(), Some(Component::Normal(_))) => {
                out.pop();
            }
            Component::ParentDir if out.has_root() => {}
            part => out.push(part),
        }
    }
    out
}

fn find(home: &Path, goos: &str, name: &str) -> Option<PathBuf> {
    if let Some(path) = crate::files::look_path(name) {
        return Some(path);
    }
    let mut dirs: Vec<PathBuf> = [
        ".local/bin",
        ".opencode/bin",
        ".claude/local",
        ".local/share/fnm/aliases/default/bin",
        ".npm-global/bin",
        ".bun/bin",
        ".volta/bin",
    ]
    .iter()
    .map(|d| at(home, d))
    .collect();
    let names = if goos == "windows" {
        dirs.extend(crate::config::env_var("APPDATA").map(|a| at(Path::new(&a), "npm")));
        vec![format!("{name}.exe"), format!("{name}.cmd"), name.into()]
    } else {
        if goos == "darwin" {
            dirs.extend(["/opt/homebrew/bin".into(), "/usr/local/bin".into()]);
        }
        vec![name.into()]
    };
    dirs.iter()
        .flat_map(|d| names.iter().map(|n| d.join(n)))
        .find(|p| p.metadata().is_ok_and(|m| !m.is_dir()))
}

/// Runs a client's or the system's own command, for at most 30 seconds.
fn run(path: Option<PathBuf>, name: &str, args: &[&str]) -> Result<String> {
    const LIMIT: Duration = Duration::from_secs(30);
    const MAX_OUTPUT: u64 = 4 << 20;
    let path = path.context("executable file not found in $PATH")?;
    let (mut output, stdout) = io::pipe()?;
    let mut child = {
        let mut cmd = crate::process::command(&path);
        cmd.args(args)
            .stdin(Stdio::null())
            .stderr(stdout.try_clone()?)
            .stdout(stdout);
        cmd.spawn().map_err(|e| io_error("fork/exec", &path, &e))?
    };
    let (send, received) = mpsc::channel();
    thread::spawn(move || {
        let mut text = vec![];
        let _ = output.by_ref().take(MAX_OUTPUT).read_to_end(&mut text);
        let _ = send.send(text);
        let _ = io::copy(&mut output, &mut io::sink());
    });
    let deadline = Instant::now() + LIMIT;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        thread::sleep(Duration::from_millis(5));
    };
    // A program it left running may hold the output open.
    let text = received.recv_timeout(Duration::from_secs(2)).unwrap_or_default();
    let text = String::from_utf8_lossy(&text).into_owned();
    let why = match status {
        Some(status) if status.success() => return Ok(text),
        Some(status) => crate::process::ended(status),
        None => "signal: killed".into(),
    };
    bail!("{name} {}: {why}: {}", args.join(" "), text.trim())
}

/// A file error as the Go versions worded it: "open /x: permission denied".
fn io_error(what: &str, path: &Path, e: &io::Error) -> anyhow::Error {
    let text = e.to_string();
    let text = text.split(" (os error").next().unwrap_or_default();
    let mut chars = text.chars();
    let first = chars.next().map(|c| c.to_ascii_lowercase());
    let text: String = first.into_iter().chain(chars).collect();
    anyhow!("{what} {}: {text}", path.display())
}

/// The file behind `file`: configs are written through symlinks (dotfiles managers
/// link them into place), because replacing the link with a file would detach it
/// from the managed copy.
fn target_of(file: &Path) -> Result<PathBuf> {
    let file = crate::files::real_path(file).unwrap_or_else(|_| file.into());
    if let Some(dir) = file.parent() {
        let mut b = fs::DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o755);
        b.create(dir).map_err(|e| io_error("mkdir", dir, &e))?;
    }
    Ok(file)
}

fn write_file(file: &Path, text: &str) -> Result<()> {
    let file = target_of(file)?;
    crate::files::replace(&file, text.as_bytes(), 0o644).map_err(|e| io_error("open", &file, &e))
}

/// Writes a file only its owner can read, whatever mode an existing copy had:
/// autostart files can carry settings such as SONARLESS_ADMIN_PASS. On Windows the
/// mode is not enforced; the file lives under %AppData%, which only its user can
/// read.
fn write_private_file(file: &Path, text: &str) -> Result<()> {
    let file = target_of(file)?;
    crate::files::write_private(&file, text.as_bytes()).map_err(|e| io_error("open", &file, &e))
}

/// Quotes a word for a POSIX shell when it needs it.
pub fn shell_quote(s: &str) -> String {
    if !s.contains([' ', '\'', '"', '$', '`', '\\']) {
        return s.into();
    }
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// What a client must have to reach the shared gateway directly over HTTP (no
/// per-client process) instead of launching the stdio shim.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Needs {
    /// The client runs a command before it connects (Claude Code's headersHelper)
    /// that starts the gateway and hands it the token.
    Hook,
    /// The gateway must already run (login autostart); the client reads the token
    /// from the token file.
    Autostart,
    /// As `Autostart`, but the client can only read the token from an environment
    /// variable (SONARLESS_MCP_TOKEN).
    AutostartEnv,
}

/// What a direct client entry points at.
pub struct Direct {
    /// The sonarless-mcp binary (Claude's headers helper runs it).
    pub exe: String,
    /// The gateway's MCP endpoint.
    pub url: String,
    /// The gateway token, for clients with file references.
    pub token_file: PathBuf,
    /// The variable holding the token, for the others.
    pub token_env: &'static str,
}

impl Direct {
    /// Claude Code's user-scope entry. The helper starts the gateway and prints
    /// the token and workspace headers: a static ${PWD} header would carry
    /// Claude's inherited PWD, stale when it was started from a GUI or with a
    /// different working directory.
    pub fn claude(&self) -> Value {
        json!({
            "headersHelper": format!("{} ensure --headers", shell_quote(&self.exe)),
            "type": "http",
            "url": self.url,
        })
    }

    /// Reads the token from the file ({file:} takes an absolute path; forward
    /// slashes work on Windows too). OAuth is on by default for remote servers, so
    /// it is turned off. It names no workspace: one opencode process serves every
    /// project, and `{env:PWD}` is the folder that process was started in, so the
    /// gateway asks for a `workspace` tool argument instead.
    pub fn opencode(&self, v2: bool) -> Value {
        let mut file = self.token_file.to_string_lossy().into_owned();
        if cfg!(windows) {
            file = file.replace('\\', "/");
        }
        let headers = json!({"Authorization": format!("Bearer {{file:{file}}}")});
        if v2 {
            json!({"headers": headers, "oauth": false, "type": "remote", "url": self.url})
        } else {
            json!({"enabled": true, "headers": headers, "oauth": false, "type": "remote", "url": self.url})
        }
    }

    /// VS Code's entry in the Copilot harness's native mcp-config.json. Its
    /// `${NAME}` references read the token from the environment; it has no
    /// workspace variable, so the gateway asks for a `workspace` tool argument
    /// instead (MCP's replacement for roots).
    pub fn copilot(&self) -> Value {
        json!({
            "headers": {"Authorization": format!("Bearer ${{{}}}", self.token_env)},
            "tools": ["*"],
            "type": "http",
            "url": self.url,
        })
    }

    pub fn cursor(&self) -> Value {
        json!({
            "headers": {
                "Authorization": format!("Bearer ${{env:{}}}", self.token_env),
                WORKSPACE_HEADER: "${workspaceFolder}",
            },
            "url": self.url,
        })
    }

    pub fn codex(&self, name: &str) -> String {
        // TOML basic strings share JSON's escaping.
        format!(
            "[mcp_servers.{name}]\nurl = {}\nbearer_token_env_var = {}\nenv_http_headers = {{ \"{WORKSPACE_HEADER}\" = \"PWD\" }}\n",
            json::to_string(&self.url),
            json::to_string(&self.token_env),
        )
    }
}

/// One supported AI client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Client {
    /// Managed through its own CLI.
    Claude,
    /// Grok Build (formerly Cursor): ~/.cursor/mcp.json, which both its desktop
    /// app and its terminal UI (`grok`) read.
    Cursor,
    Opencode,
    /// Copilot's native ~/.copilot/mcp-config.json. VS Code 1.150 runs agents on
    /// the Copilot harness, which reads MCP servers from
    /// $COPILOT_HOME/mcp-config.json (top-level mcpServers). The editor's own
    /// Code/User/mcp.json is the deprecated Local harness's format, only
    /// forwarded; our entry there is removed so the server isn't listed twice. The
    /// native format has no ${workspaceFolder}, so the gateway entry carries no
    /// workspace header: the gateway then asks for a `workspace` tool argument.
    Vscode,
    Codex,
}

/// Whether a config entry launches sonarless-mcp: only those are ours.
fn ours(entry: &str) -> bool {
    entry.contains("sonarless-mcp")
}

fn ours_among(entry: impl Fn(&str) -> Option<String>) -> Option<String> {
    NAMES.iter().find_map(|n| entry(n).filter(|e| ours(e)))
}

fn codex_header(name: &str) -> String {
    format!("[mcp_servers.{name}]")
}

impl Client {
    /// The supported clients in display order.
    pub const ALL: [Self; 5] = [Self::Claude, Self::Cursor, Self::Opencode, Self::Vscode, Self::Codex];

    pub fn id(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Cursor => "cursor",
            Self::Opencode => "opencode",
            Self::Vscode => "vscode",
            Self::Codex => "codex",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Cursor => "Grok Build (Cursor)",
            Self::Opencode => "opencode",
            Self::Vscode => "VS Code",
            Self::Codex => "Codex",
        }
    }

    pub fn needs(self) -> Needs {
        match self {
            Self::Claude => Needs::Hook,
            Self::Opencode => Needs::Autostart,
            Self::Cursor | Self::Vscode | Self::Codex => Needs::AutostartEnv,
        }
    }

    /// Whether the client is installed.
    pub fn detected(self, e: &Env) -> bool {
        let local_app = |under: &str| e.app_at(e.var_or_home("LOCALAPPDATA", "AppData/Local", under));
        match (self, e.goos) {
            (Self::Claude, _) => e.has("claude"),
            (Self::Opencode, _) => e.has("opencode"),
            (Self::Codex, _) => e.has("codex"),
            (Self::Cursor, os) => {
                let app = match os {
                    "darwin" => {
                        e.app_at("/Applications/Cursor.app".into()) || e.app_at(at(&e.home, "Applications/Cursor.app"))
                    }
                    "windows" => local_app("Programs/cursor/Cursor.exe"),
                    _ => ["/usr/share/cursor", "/opt/Cursor", "/opt/cursor"]
                        .iter()
                        .any(|p| e.app_at(p.into())),
                };
                app || e.has("cursor") || e.has("grok")
            }
            (Self::Vscode, os) => {
                let app = match os {
                    "darwin" => e.app_at("/Applications/Visual Studio Code.app".into()),
                    "windows" => local_app("Programs/Microsoft VS Code/Code.exe"),
                    _ => false,
                };
                app || e.has("code")
            }
        }
    }

    /// The config file; for Claude Code, where it keeps its user-scope MCP servers
    /// (only read: its CLI writes it).
    fn file(self, e: &Env) -> PathBuf {
        match self {
            Self::Claude => e.var_or_home("CLAUDE_CONFIG_DIR", "", ".claude.json"),
            Self::Cursor => at(&e.home, ".cursor/mcp.json"),
            Self::Opencode => e.opencode_dir().join("opencode.json"),
            Self::Vscode => e.var_or_home("COPILOT_HOME", ".copilot", "mcp-config.json"),
            Self::Codex => e.var_or_home("CODEX_HOME", ".codex", "config.toml"),
        }
    }

    /// The JSON sections of `file`. Entries are written to the first; every section
    /// is checked for (and cleaned of) entries an older layout left behind.
    fn sections(self, e: &Env) -> &'static [&'static str] {
        match self {
            Self::Opencode if opencode_v2(e, &self.file(e)) => &["mcp.servers", "mcp"],
            Self::Opencode => &["mcp"],
            _ => &["mcpServers"],
        }
    }

    /// Which file or command a change goes to.
    pub fn location(self, e: &Env) -> String {
        match self {
            Self::Claude => "claude mcp (user scope)".into(),
            _ => self.file(e).display().to_string(),
        }
    }

    /// The entry registered under `name`, where changes are made.
    fn registered(self, e: &Env, section: &str, name: &str) -> Option<String> {
        match self {
            Self::Claude => (e.run)("claude", &["mcp", "get", name]).ok(),
            Self::Codex => {
                let text = fs::read_to_string(self.file(e)).ok()?;
                // `[mcp_servers]` + `name = { ... }` is the same entry, inline.
                toml::body(&text, &codex_header(name))
                    .or_else(|| toml::inline(&text, "[mcp_servers]", name).map(Into::into))
            }
            _ => json::entry(&self.file(e), section, name),
        }
    }

    /// Whether sonarless-mcp is registered.
    pub fn configured(self, e: &Env) -> bool {
        match self {
            Self::Claude => e.has("claude") && ours_among(|n| self.registered(e, "", n)).is_some(),
            Self::Vscode => self.entry(e).is_some() || vscode_legacy_entry(e).is_some() || self.unreadable(e).is_some(),
            _ => self.entry(e).is_some() || self.unreadable(e).is_some(),
        }
    }

    /// Why an entry cannot be looked up in a config that names sonarless-mcp: it is
    /// not plain JSON (a comment, say).
    pub fn unreadable(self, e: &Env) -> Option<anyhow::Error> {
        let why = |file: &Path| json::unreadable(file, "sonarless-mcp");
        match self {
            Self::Claude | Self::Codex => None,
            Self::Vscode => why(&self.file(e)).or_else(|| why(&vscode_legacy_file(e))),
            _ => why(&self.file(e)),
        }
    }

    /// Whether the entry names the folder opencode was started in as the workspace
    /// of every project, as setup wrote it up to 0.25.0.
    pub fn names_one_workspace_for_all(self, entry: &str) -> bool {
        self == Self::Opencode && entry.contains(WORKSPACE_HEADER) && entry.contains("env:PWD")
    }

    /// The raw text of the registered entry that launches sonarless-mcp (what
    /// `doctor` checks), if there is one. It runs no claude command (which writes
    /// the CLI's own logs): Claude Code's is read from its config file.
    pub fn entry(self, e: &Env) -> Option<String> {
        match self {
            Self::Claude if !e.has("claude") => None,
            Self::Claude => ours_among(|n| json::entry(&self.file(e), "mcpServers", n)),
            Self::Codex => ours_among(|n| self.registered(e, "", n)),
            _ => self
                .sections(e)
                .iter()
                .find_map(|s| ours_among(|n| self.registered(e, s, n))),
        }
    }

    /// Registers the stdio shim `exe mcp` and returns the server name used.
    pub fn register(self, e: &Env, exe: &str) -> Result<&'static str> {
        self.write(e, |name, v2| match self {
            Self::Claude => Entry::Claude(["add", "-s", "user", name, "--", exe, "mcp"].map(Into::into).to_vec()),
            Self::Cursor => Entry::Json(json!({"args": ["mcp", "${workspaceFolder}"], "command": exe})),
            Self::Opencode if v2 => Entry::Json(json!({"command": [exe, "mcp"], "type": "local"})),
            Self::Opencode => Entry::Json(json!({"command": [exe, "mcp"], "enabled": true, "type": "local"})),
            Self::Vscode => Entry::Json(json!({"args": ["mcp"], "command": exe, "tools": ["*"], "type": "stdio"})),
            Self::Codex => Entry::Toml(format!(
                "{}\ncommand = {}\nargs = [\"mcp\"]\n",
                codex_header(name),
                json::to_string(&exe) // TOML basic strings share JSON's escaping
            )),
        })
    }

    /// Registers the gateway's HTTP endpoint and returns the server name used.
    pub fn register_direct(self, e: &Env, d: &Direct) -> Result<&'static str> {
        self.write(e, |name, v2| match self {
            Self::Claude => Entry::Claude(vec![
                "add-json".into(),
                "-s".into(),
                "user".into(),
                name.into(),
                json::to_string(&d.claude()),
            ]),
            Self::Cursor => Entry::Json(d.cursor()),
            Self::Opencode => Entry::Json(d.opencode(v2)),
            Self::Vscode => Entry::Json(d.copilot()),
            Self::Codex => Entry::Toml(d.codex(name)),
        })
    }

    /// Writes the entry `make` returns for the chosen name (and whether opencode
    /// uses its v2 layout).
    fn write(self, e: &Env, make: impl Fn(&str, bool) -> Entry) -> Result<&'static str> {
        let sections = self.sections(e);
        let foreign = self
            .registered(e, sections[0], SERVER_NAME)
            .is_some_and(|entry| !ours(&entry));
        let name = if foreign { ALT_SERVER_NAME } else { SERVER_NAME };
        match make(name, sections.len() > 1) {
            Entry::Claude(args) => {
                let args = keep_always_load(args, json::entry(&self.file(e), "mcpServers", name));
                let _ = claude_remove(e, name);
                let args: Vec<_> = ["mcp"].into_iter().chain(args.iter().map(String::as_str)).collect();
                (e.run)("claude", &args)?;
            }
            Entry::Json(value) => json::set(&self.file(e), sections[0], name, &value)?,
            Entry::Toml(block) => toml::replace(&self.file(e), &codex_header(name), Some(&block))?,
        }
        if self == Self::Vscode {
            vscode_legacy_remove(e)?;
        }
        Ok(name)
    }

    /// Unregisters sonarless-mcp; other servers are left as they are.
    pub fn remove(self, e: &Env) -> Result<()> {
        if let Some(why) = self.unreadable(e) {
            return Err(why);
        }
        for section in self.sections(e) {
            for name in NAMES {
                if !self.registered(e, section, name).is_some_and(|v| ours(&v)) {
                    continue;
                }
                match self {
                    Self::Claude => claude_remove(e, name)?,
                    Self::Codex => toml::replace(&self.file(e), &codex_header(name), None)?,
                    _ => json::delete(&self.file(e), section, name)?,
                }
            }
        }
        if self == Self::Vscode {
            vscode_legacy_remove(e)?;
        }
        Ok(())
    }
}

/// An entry in the form a client's config takes.
enum Entry {
    /// `claude mcp` arguments.
    Claude(Vec<String>),
    Json(Value),
    Toml(String),
}

fn claude_remove(e: &Env, name: &str) -> Result<()> {
    (e.run)("claude", &["mcp", "remove", "-s", "user", name]).map(drop)
}

/// `claude mcp add` arguments that keep the user's choice of loading the server's
/// tools upfront, which registering again would drop.
fn keep_always_load(args: Vec<String>, before: Option<String>) -> Vec<String> {
    let before: Option<Value> = before.and_then(|b| serde_json::from_str(&b).ok());
    let choice = before.as_ref().and_then(|b| b.get("alwaysLoad"));
    // Claude Code refuses anything but true and false.
    let Some(choice) = choice.filter(|c| c.is_boolean()) else {
        return args;
    };
    let (name, mut entry) = match &args[..] {
        [add, _, _, name, _, exe, rest @ ..] if add == "add" => {
            (name, json!({"type": "stdio", "command": exe, "args": rest}))
        }
        [_, _, _, name, entry] => match serde_json::from_str(entry) {
            Ok(entry) => (name, entry),
            Err(_) => return args,
        },
        _ => return args,
    };
    entry["alwaysLoad"] = choice.clone();
    ["add-json", "-s", "user", name, &entry.to_string()]
        .map(Into::into)
        .to_vec()
}

/// Whether opencode uses its v2 layout: servers under `mcp.servers` (not directly
/// under `mcp`) and `disabled` (no `enabled`). The config file decides when it
/// says; otherwise the installed version.
fn opencode_v2(e: &Env, file: &Path) -> bool {
    if json::entry(file, "mcp", "servers").is_some() {
        return true;
    }
    if json::object_at(file, &["mcp"]) == Some(true) {
        return false; // v1 entries straight under mcp
    }
    let Ok(out) = (e.run)("opencode", &["--version"]) else {
        return false;
    };
    let version = out.trim();
    let version = version.strip_prefix("opencode ").unwrap_or(version);
    let version = version.strip_prefix('v').unwrap_or(version);
    let major = version.split('.').next().unwrap_or_default();
    major.parse::<i64>().is_ok_and(|n| n >= 2)
}

/// The editor-managed user mcp.json (the Local harness) older versions wrote: read
/// and cleaned, never written.
fn vscode_legacy_file(e: &Env) -> PathBuf {
    at(&e.app_data(), "Code/User/mcp.json")
}

fn vscode_legacy_entry(e: &Env) -> Option<String> {
    ours_among(|n| json::entry(&vscode_legacy_file(e), "servers", n))
}

fn vscode_legacy_remove(e: &Env) -> Result<()> {
    let file = vscode_legacy_file(e);
    for name in NAMES {
        if json::entry(&file, "servers", name).is_some_and(|v| ours(&v)) {
            json::delete(&file, "servers", name)?;
        }
    }
    Ok(())
}

/// What drives `setup`.
pub struct SetupOptions<'a> {
    /// The sonarless-mcp binary for shim entries.
    pub exe: &'a str,
    pub direct: &'a Direct,
    /// `direct.token_env` holds the gateway token in setup's environment.
    pub env_token: bool,
    /// Register the stdio shim everywhere (no gateway).
    pub stdio: bool,
    /// Passed to the autostarted gateway (e.g. SONARLESS_HOME).
    pub gateway_env: &'a BTreeMap<String, String>,
    /// The gateway's log (macOS LaunchAgent).
    pub log_file: &'a Path,
}

/// What `setup` did for one client.
pub struct Outcome {
    pub client: Client,
    /// The server name registered.
    pub name: Result<&'static str>,
    /// An HTTP entry for the gateway (else the stdio shim).
    pub direct: bool,
    /// Why a client that can go direct kept the shim.
    pub why: Option<String>,
    /// It kept the shim only because the token variable is missing.
    pub needs_env: bool,
}

/// Registers each client: directly with the gateway where what the client needs is
/// in place (installing the login autostart when a chosen client relies on it), the
/// stdio shim otherwise. Also returns the autostart file installed, if one was
/// needed and possible.
pub fn setup(e: &Env, chosen: &[Client], o: &SetupOptions) -> (Vec<Outcome>, Option<PathBuf>) {
    let relies_on_autostart = |c: &Client| match c.needs() {
        Needs::Hook => false,
        Needs::Autostart => true,
        Needs::AutostartEnv => o.env_token,
    };
    let autostart = if o.stdio || !chosen.iter().any(relies_on_autostart) {
        Err(String::new())
    } else if !autostart::supported(e) {
        Err(format!("no login autostart for the gateway on {}", e.goos))
    } else {
        autostart::install(e, o.exe, o.log_file, o.gateway_env)
            .map_err(|err| format!("gateway autostart failed: {err:#}"))
    };
    let register = |&client: &Client| {
        let needs_env = !o.stdio && client.needs() == Needs::AutostartEnv && !o.env_token;
        let why = match &autostart {
            _ if o.stdio || client.needs() == Needs::Hook => None,
            _ if needs_env => Some(format!(
                "{} is not set to the gateway token in this shell",
                o.direct.token_env
            )),
            Err(why) => Some(why.clone()),
            Ok(_) => None,
        };
        let direct = !o.stdio && why.is_none();
        Outcome {
            client,
            name: if direct {
                client.register_direct(e, o.direct)
            } else {
                client.register(e, o.exe)
            },
            direct,
            why,
            needs_env,
        }
    };
    (chosen.iter().map(register).collect(), autostart.ok())
}

/// A SonarQube URL and token found in an AI client's config.
pub struct Credentials {
    pub client: &'static str,
    pub file: PathBuf,
    pub url: String,
    pub token: String,
}

/// Scans the JSON-configured clients for MCP entries that aren't sonarless-mcp but
/// carry SONARQUBE_URL and SONARQUBE_TOKEN (e.g. a docker-run SonarQube MCP pointed
/// at a company server).
pub fn find_sonarqube_credentials(e: &Env) -> Vec<Credentials> {
    #[derive(serde::Deserialize)]
    struct Server {
        env: Option<BTreeMap<String, String>>,
        environment: Option<BTreeMap<String, String>>,
    }
    let opencode = e.opencode_dir().join("opencode.json");
    let sources = [
        ("VS Code", vscode_legacy_file(e), "servers"),
        ("Cursor", at(&e.home, ".cursor/mcp.json"), "mcpServers"),
        ("opencode", opencode.clone(), "mcp.servers"),
        ("opencode", opencode, "mcp"),
    ];
    let mut out = vec![];
    for (client, file, section) in sources {
        for entry in json::section(&file, section).unwrap_or_default() {
            if ours(&entry) {
                continue;
            }
            let Ok(server) = serde_json::from_str::<Server>(&entry) else {
                continue;
            };
            let mut vars = server.env.or(server.environment).unwrap_or_default();
            let mut take = |name| vars.remove(name).unwrap_or_default();
            let (url, token) = (take("SONARQUBE_URL"), take("SONARQUBE_TOKEN"));
            if url.is_empty() || token.is_empty() || url.contains("${") || token.contains("${") {
                continue; // missing, or a placeholder resolved by the client at runtime
            }
            out.push(Credentials {
                client,
                file: file.clone(),
                url,
                token,
            });
        }
    }
    out
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;

    const EXE: &str = "/opt/bin/sonarless-mcp";

    /// A temporary home where every client is installed and every command succeeds,
    /// except `claude mcp get`: nothing is registered.
    pub struct Home {
        pub env: Env,
        pub dir: tempfile::TempDir,
        calls: Rc<RefCell<Vec<String>>>,
    }

    impl Home {
        pub fn new(goos: &'static str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let calls = Rc::new(RefCell::new(vec![]));
            let log = calls.clone();
            let env = Env {
                home: dir.path().join("home"),
                goos,
                look: Box::new(|name| Some(Path::new("/usr/bin").join(name))),
                run: Box::new(move |name, args| {
                    log.borrow_mut().push(format!("{name} {}", args.join(" ")));
                    if name == "claude" && args[1] == "get" {
                        bail!("none");
                    }
                    Ok(String::new())
                }),
                app: Box::new(|_| false),
                var: Box::new(|_| None),
                config_dir: Some(dir.path().join("config")),
            };
            Self { env, dir, calls }
        }

        pub fn calls(&self) -> Vec<String> {
            self.calls.borrow().clone()
        }

        pub fn write(&self, under: &str, text: &str) -> PathBuf {
            let file = at(&self.env.home, under);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, text).unwrap();
            file
        }

        fn read(&self, under: &str) -> String {
            fs::read_to_string(at(&self.env.home, under)).unwrap()
        }

        fn set_vars(&mut self, vars: &[(&str, String)]) {
            let vars: HashMap<_, _> = vars.iter().map(|(k, v)| ((*k).to_owned(), v.clone())).collect();
            self.env.var = Box::new(move |name| vars.get(name).cloned());
        }

        fn setup(&self, chosen: &[Client], env_token: bool, stdio: bool) -> (Vec<Outcome>, Option<PathBuf>) {
            let o = SetupOptions {
                exe: EXE,
                direct: &direct(),
                env_token,
                stdio,
                gateway_env: &BTreeMap::new(),
                log_file: Path::new("/l"),
            };
            setup(&self.env, chosen, &o)
        }
    }

    fn direct() -> Direct {
        Direct {
            exe: EXE.into(),
            url: "http://127.0.0.1:9233/sonarless-mcp".into(),
            token_file: "/c/mcp-gateway-token".into(),
            token_env: "SONARLESS_MCP_TOKEN",
        }
    }

    #[test]
    fn setup_points_every_client_at_the_gateway() {
        let h = Home::new("linux");
        h.write(".codex/config.toml", "model = \"o3\"\n");
        h.write(
            ".config/opencode/opencode.json",
            r#"{"mcp":{"context7":{"url":"https://x"}}}"#,
        );
        let (outcomes, autostart) = h.setup(&Client::ALL, true, false);
        for o in &outcomes {
            assert!(
                o.direct && o.name.as_ref().is_ok_and(|n| *n == SERVER_NAME),
                "{:?} {:?}",
                o.client,
                o.why
            );
        }
        assert!(autostart.is_some_and(|f| f.exists()));
        assert!(h.calls().contains(
            &r#"claude mcp add-json -s user sonarqube {"headersHelper":"/opt/bin/sonarless-mcp ensure --headers","type":"http","url":"http://127.0.0.1:9233/sonarless-mcp"}"#.to_owned()
        ));
        assert_eq!(
            h.read(".cursor/mcp.json"),
            r#"{
  "mcpServers": {
    "sonarqube": {
      "headers": {
        "Authorization": "Bearer ${env:SONARLESS_MCP_TOKEN}",
        "X-Sonarless-Workspace": "${workspaceFolder}"
      },
      "url": "http://127.0.0.1:9233/sonarless-mcp"
    }
  }
}
"#
        );
        assert_eq!(
            h.read(".codex/config.toml"),
            r#"model = "o3"

[mcp_servers.sonarqube]
url = "http://127.0.0.1:9233/sonarless-mcp"
bearer_token_env_var = "SONARLESS_MCP_TOKEN"
env_http_headers = { "X-Sonarless-Workspace" = "PWD" }
"#
        );
        let opencode = h.read(".config/opencode/opencode.json");
        for want in [
            "\"context7\"",
            "\"enabled\": true",
            "\"oauth\": false",
            "\"Bearer {file:/c/mcp-gateway-token}\"",
        ] {
            assert!(opencode.contains(want), "{want} not in {opencode}");
        }
        assert!(
            !opencode.contains(WORKSPACE_HEADER),
            "one process serves every project: {opencode}"
        );
        let vscode = h.read(".copilot/mcp-config.json");
        assert!(
            vscode.contains("\"Bearer ${SONARLESS_MCP_TOKEN}\"") && !vscode.contains(WORKSPACE_HEADER),
            "the native format can't expand a workspace: {vscode}"
        );
        for c in [Client::Cursor, Client::Opencode, Client::Vscode, Client::Codex] {
            assert!(c.configured(&h.env), "{c:?}: a direct entry is not recognised as ours");
            c.remove(&h.env).unwrap();
            assert!(!c.configured(&h.env), "{c:?}");
        }
        assert_eq!(h.read(".codex/config.toml"), "model = \"o3\"\n");
    }

    #[test]
    fn the_shim_is_kept_where_direct_cannot_work() {
        let direct =
            |outcomes: &[Outcome]| -> Vec<_> { outcomes.iter().filter(|o| o.direct).map(|o| o.client).collect() };

        let h = Home::new("linux");
        let (got, _) = h.setup(&Client::ALL, false, false);
        assert_eq!(direct(&got), [Client::Claude, Client::Opencode]);
        assert!(
            got.iter()
                .all(|o| o.needs_env == (o.client.needs() == Needs::AutostartEnv))
        );
        assert!(h.read(".codex/config.toml").contains("args = [\"mcp\"]"));

        let mut h = Home::new("windows");
        h.env.look = Box::new(|name| (name != "wscript").then(|| name.into()));
        let (got, autostart) = h.setup(&Client::ALL, true, false);
        assert_eq!((direct(&got), autostart), (vec![Client::Claude], None));

        let mut h = Home::new("linux");
        h.env.run = Box::new(|name, _| {
            if name == "systemctl" {
                bail!("no user session bus");
            }
            Ok(String::new())
        });
        let (got, autostart) = h.setup(&Client::ALL, true, false);
        assert_eq!((direct(&got), autostart), (vec![Client::Claude], None));
        assert!(
            autostart::installed(&h.env).is_none(),
            "a failed autostart left its unit"
        );
        assert_eq!(
            got[2].why.as_deref(),
            Some("gateway autostart failed: no user session bus")
        );

        let h = Home::new("linux");
        let (got, autostart) = h.setup(&Client::ALL, true, true);
        assert_eq!((direct(&got), autostart), (vec![], None));
        assert!(got.iter().all(|o| o.why.is_none()));
    }

    #[test]
    fn a_config_dir_alone_is_not_an_installed_client() {
        let mut h = Home::new("linux");
        h.write(".cursor/mcp.json", "{}");
        h.env.look = Box::new(|_| None);
        assert!(Client::ALL.iter().all(|c| !c.detected(&h.env)));
        h.env.look = Box::new(|name| (name == "grok").then(|| name.into()));
        for c in Client::ALL {
            assert_eq!(c.detected(&h.env), c == Client::Cursor, "{c:?}");
        }
    }

    #[test]
    fn someone_elses_server_is_kept() {
        let h = Home::new("linux");
        h.write(
            ".cursor/mcp.json",
            r#"{"mcpServers":{"sonarqube":{"command":"docker"}}}"#,
        );
        for (client, file, foreign) in [
            (Client::Cursor, ".cursor/mcp.json", "\"command\": \"docker\""),
            (
                Client::Codex,
                ".codex/config.toml",
                "[mcp_servers.sonarqube]\ncommand = \"docker\"\n",
            ),
            (
                Client::Codex,
                ".codex/config.toml",
                "[mcp_servers]\nsonarqube = { command = \"docker\" }\n",
            ),
        ] {
            if client == Client::Codex {
                h.write(file, foreign);
            }
            assert!(!client.configured(&h.env) && client.entry(&h.env).is_none());
            for _ in 0..2 {
                assert_eq!(client.register(&h.env, EXE).unwrap(), ALT_SERVER_NAME);
            }
            assert!(client.entry(&h.env).unwrap().contains(EXE));
            client.remove(&h.env).unwrap();
            let left = h.read(file);
            assert!(left.contains(foreign) && !left.contains(ALT_SERVER_NAME), "{left}");
        }
    }

    #[test]
    fn a_commented_codex_header_is_recognised() {
        let h = Home::new("linux");
        h.write(
            ".codex/config.toml",
            "[mcp_servers.sonarqube] # ours\ncommand = \"/old/sonarless-mcp\"\n",
        );
        assert!(Client::Codex.configured(&h.env));
        assert_eq!(Client::Codex.register(&h.env, EXE).unwrap(), SERVER_NAME);
        assert_eq!(h.read(".codex/config.toml").matches("mcp_servers.").count(), 1);
    }

    #[test]
    fn claudes_entry_is_read_from_its_file_and_runs_nothing() {
        let mut h = Home::new("linux");
        assert_eq!(Client::Claude.entry(&h.env), None);
        h.write(
            ".claude.json",
            r#"{"mcpServers":{"sonarqube":{"url":"https://x"},"sonarqube-local":{"url":"http://127.0.0.1:9233/sonarless-mcp"}}}"#,
        );
        assert!(Client::Claude.entry(&h.env).unwrap().contains("9233"));
        h.write(
            "cfg/.claude.json",
            r#"{"mcpServers":{"sonarqube":{"command":"docker"}}}"#,
        );
        h.set_vars(&[("CLAUDE_CONFIG_DIR", h.env.home.join("cfg").display().to_string())]);
        assert_eq!(Client::Claude.entry(&h.env), None);
        assert!(h.calls().is_empty());
    }

    #[test]
    fn opencode_layouts() {
        for (body, version, section, v2) in [
            (r#"{"mcp":{"servers":{"a":{}}}}"#, "", "mcp.servers", true),
            (r#"{"mcp":{"a":{}}}"#, "opencode 2.3.0", "mcp", false),
            (r#"{"model":"x"}"#, "opencode v2.3.0", "mcp.servers", true),
            (r#"{"model":"x"}"#, "1.0.4", "mcp", false),
        ] {
            let mut h = Home::new("linux");
            let f = h.write(".config/opencode/opencode.json", body);
            h.env.run = Box::new(move |_, _| Ok(format!("{version}\n")));
            Client::Opencode.register_direct(&h.env, &direct()).unwrap();
            let entry = json::entry(&f, section, SERVER_NAME).unwrap();
            assert_eq!(entry.contains("\"enabled\""), !v2, "{body} {version}");
            Client::Opencode.remove(&h.env).unwrap();
            assert!(!Client::Opencode.configured(&h.env));
        }
    }

    #[test]
    fn an_entry_that_cannot_be_read_is_not_reported_as_removed() {
        let h = Home::new("linux");
        let file = ".config/opencode/opencode.json";
        let text = "{\n  // mine\n  \"mcp\": {\"sonarqube\": {\"command\": [\"/b/sonarless-mcp\", \"mcp\"]}}\n}\n";
        h.write(file, text);
        assert!(
            Client::Opencode.configured(&h.env),
            "the gateway would be removed under it"
        );
        let refused = Client::Opencode.remove(&h.env).unwrap_err().to_string();
        assert!(refused.contains("by hand"), "{refused}");
        assert_eq!(h.read(file), text);
        h.write(file, "{ // nothing of ours\n}");
        Client::Opencode.remove(&h.env).unwrap();
        assert!(!Client::Opencode.configured(&h.env));
    }

    #[test]
    fn vscode_moves_from_the_editors_file_to_copilots() {
        let mut h = Home::new("linux");
        let legacy = ".config/Code/User/mcp.json";
        h.write(
            legacy,
            r#"{"servers":{"sonarqube":{"command":"/x/sonarless-mcp"},"github":{"type":"http"}}}"#,
        );
        assert!(Client::Vscode.configured(&h.env), "setup --remove would miss it");
        Client::Vscode.register_direct(&h.env, &direct()).unwrap();
        let old = h.read(legacy);
        assert!(!old.contains("sonarless-mcp") && old.contains("github"), "{old}");
        Client::Vscode.remove(&h.env).unwrap();
        assert!(!Client::Vscode.configured(&h.env));

        h.set_vars(&[("COPILOT_HOME", h.env.home.join("copilot").display().to_string())]);
        Client::Vscode.register(&h.env, EXE).unwrap();
        assert!(h.read("copilot/mcp-config.json").contains("\"stdio\""));
    }

    #[test]
    fn registering_again_keeps_the_choice_of_loading_tools_upfront() {
        let h = Home::new("linux");
        let entry = r#"{"mcpServers":{"sonarqube":{"command":"/old/sonarless-mcp","alwaysLoad":false}}}"#;
        h.write(".claude.json", entry);
        Client::Claude.register(&h.env, EXE).unwrap();
        let want = r#"claude mcp add-json -s user sonarqube {"type":"stdio","command":"/opt/bin/sonarless-mcp","args":["mcp"],"alwaysLoad":false}"#;
        assert_eq!(h.calls.borrow().last().unwrap(), want);
        let direct = r#"{"type":"http","url":"u"}"#;
        let args = ["add-json", "-s", "user", "sonarqube", direct]
            .map(String::from)
            .to_vec();
        assert_eq!(keep_always_load(args.clone(), None), args);
        for invalid in [r#"{"alwaysLoad":null}"#, r#"{"alwaysLoad":"false"}"#, "[", "0"] {
            assert_eq!(keep_always_load(args.clone(), Some(invalid.into())), args, "{invalid}");
        }
        let kept = keep_always_load(args, Some(r#"{"alwaysLoad":true}"#.into()));
        assert_eq!(kept[4], r#"{"type":"http","url":"u","alwaysLoad":true}"#);
    }

    #[cfg(unix)]
    #[test]
    fn configs_are_written_through_symlinks_and_keep_their_mode() {
        use std::os::unix::fs::PermissionsExt;
        let h = Home::new("linux");
        let real = h.write("dotfiles/mcp.json", "{}");
        fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).unwrap();
        let link = h.write(".cursor/x", "").with_file_name("mcp.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        Client::Cursor.register(&h.env, EXE).unwrap();
        assert!(link.is_symlink() && h.read("dotfiles/mcp.json").contains(EXE));
        assert_eq!(real.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn credentials_of_other_sonarqube_servers_are_found() {
        let h = Home::new("linux");
        let file = h.write(
            ".config/Code/User/mcp.json",
            r#"{"servers":{
              "sonarqube":{"command":"docker","env":{"SONARQUBE_URL":"https://sonar.example.com","SONARQUBE_TOKEN":"squ_x"}},
              "templated":{"env":{"SONARQUBE_URL":"https://y","SONARQUBE_TOKEN":"${input:token}"}},
              "sonarqube-local":{"command":"/bin/sonarless-mcp","env":{"SONARQUBE_URL":"https://z","SONARQUBE_TOKEN":"t"}}}}"#,
        );
        let got = find_sonarqube_credentials(&h.env);
        assert_eq!(got.len(), 1);
        let c = &got[0];
        assert_eq!(
            (c.client, &c.file, c.url.as_str(), c.token.as_str()),
            ("VS Code", &file, "https://sonar.example.com", "squ_x")
        );
        let entry = r#"{"environment":{"SONARQUBE_URL":"https://o","SONARQUBE_TOKEN":"squ_o"}}"#;
        for layout in [r#"{"mcp":{"servers":{"sonar":ENTRY}}}"#, r#"{"mcp":{"sonar":ENTRY}}"#] {
            h.write(".config/opencode/opencode.json", &layout.replace("ENTRY", entry));
            let got = find_sonarqube_credentials(&h.env);
            assert_eq!((got.len(), got[1].url.as_str()), (2, "https://o"), "{layout}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_command_reports_its_status_and_output() {
        let sh = || Some("/bin/sh".into());
        assert_eq!(run(sh(), "sh", &["-c", "echo a; echo b >&2"]).unwrap(), "a\nb\n");
        assert_eq!(
            run(sh(), "sh", &["-c", "echo no; exit 3"]).unwrap_err().to_string(),
            "sh -c echo no; exit 3: exit status 3: no"
        );
        assert!(run(None, "sh", &[]).is_err());
    }

    #[test]
    fn paths_are_cleaned() {
        for (dir, under, want) in [
            ("/a/", "b/./c", "/a/b/c"),
            ("/a/b", "../../../c", "/c"),
            ("a", "../../b", "../b"),
        ] {
            let want = want.replace('/', std::path::MAIN_SEPARATOR_STR);
            assert_eq!(at(Path::new(dir), under).to_str(), Some(&*want));
        }
    }
}
