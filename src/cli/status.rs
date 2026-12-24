//! `status` and `stop`.
use super::{Env, Verb, server};
use crate::clients::{self, autostart};
use crate::config::ENGINE_NATIVE;
use crate::idle::procs::{self, Proc};
use crate::mcp::cds;
use crate::mcp::gateway::{self, GatewayState, since};
use crate::{docker, gofmt, idle, remote};
use anyhow::{Result, anyhow};
use clap::{Arg, ArgAction, Command};
use regex_lite::Regex;
use serde::Serialize;
use std::collections::BTreeMap;
use std::fmt::Write;
use std::time::SystemTime;

pub const STATUS: Verb = Verb {
    command: || {
        Command::new("status")
            .about("Show containers (with memory), gateway, stdio bridges, running scans and idle-stop state")
            .arg(
                Arg::new("json")
                    .long("json")
                    .action(ArgAction::SetTrue)
                    .help("print the status as JSON"),
            )
    },
    run: |args| {
        let e = Env::machine()?;
        docker::available()?;
        let r = collect(&e, None);
        if args.get_flag("json") {
            println!("{}", serde_json::to_string_pretty(&r)?);
        } else {
            print!("{}", human(&r));
        }
        Ok(())
    },
};

pub const STOP: Verb = Verb {
    command: || {
        Command::new("stop")
            .about("Stop the SonarQube server and MCP containers (--all: the gateway too)")
            .long_about(
                "Stop the shared SonarQube server, the local MCP container and every remote\n\
                 MCP container. Data is kept; the next request or scan starts them again.\n\n\
                 --all also stops the gateway AI clients connect to. Plain stop leaves it\n\
                 running on purpose: it holds no container memory, and connected clients\n\
                 (and the login service that keeps it up) expect it to answer.",
            )
            .arg(
                Arg::new("all")
                    .long("all")
                    .action(ArgAction::SetTrue)
                    .help("also stop the gateway"),
            )
    },
    run: |args| {
        let e = Env::machine()?;
        let (text, result) = stop(&e, args.get_flag("all"), &clients::Env::real());
        print!("{text}");
        result
    },
};

/// `status --json`.
#[derive(Serialize)]
pub struct Report {
    /// What answers the SonarQube MCP tools: java (the MCP container) or native
    /// (sonarless-mcp itself, no MCP container).
    pub engine: String,
    /// Why the default engine is java.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine_reason: Option<String>,
    /// Why containers are missing: docker unavailable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub docker: Option<String>,
    pub containers: Vec<ContainerStatus>,
    /// The local MCP server's class-data archive (absent without docker).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub appcds: Option<cds::Status>,
    /// The SonarQube server's JDK AOT caches (absent without docker).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_aot: Option<String>,
    pub gateway: GatewayState,
    pub shims: Vec<Proc>,
    pub scans: Vec<Proc>,
    pub idle: Idle,
}

#[derive(Serialize)]
pub struct ContainerStatus {
    /// server, mcp, remote
    pub role: &'static str,
    pub name: String,
    /// absent, running, exited, ...
    pub state: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub image: String,
    pub url: String,
    /// In use now, running containers only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Idle {
    /// "0s" = auto-stop disabled
    pub timeout: String,
    #[serde(skip_serializing_if = "Option::is_none", with = "gofmt::json_time")]
    pub last_activity: Option<SystemTime>,
}

/// Gathers what `status` and the sonarless_status tool show. With docker
/// unavailable (`docker_error`) containers are skipped and the report says why; the
/// gateway, bridges and scans are still reported.
pub fn collect(e: &Env, docker_error: Option<String>) -> Report {
    let cfg = &e.cfg;
    let gateway = gateway::state(cfg);
    // One process query for both.
    let (shims, scans) = procs::running(cfg, &[procs::KIND_SHIM, procs::KIND_SCAN])
        .into_iter()
        .partition(|p| p.kind == procs::KIND_SHIM);
    let mut r = Report {
        engine: cfg.engine().into(),
        engine_reason: cfg.engine_reason(),
        docker: docker_error,
        containers: vec![],
        appcds: None,
        server_aot: None,
        gateway,
        shims,
        scans,
        idle: Idle {
            timeout: gofmt::duration(cfg.idle_timeout().ok().flatten().unwrap_or_default()),
            last_activity: idle::last(cfg),
        },
    };
    if r.docker.is_some() {
        return r;
    }
    let mut running = vec![];
    let mut add = |role, name: String, url: String, only_if_there: bool| {
        let found = docker::inspect(&name);
        if only_if_there && found.is_err() {
            return;
        }
        let mut c = ContainerStatus {
            role,
            state: "absent".into(),
            image: String::new(),
            url,
            memory: None,
            name,
        };
        if let Ok(found) = found {
            if found.running() {
                running.push(c.name.clone());
            }
            (c.state, c.image) = (found.status, found.image);
        }
        r.containers.push(c);
    };
    let native = cfg.native();
    add("server", cfg.server_container(), cfg.server_url(), false);
    // With the native engine only a container left from the java engine shows.
    add("mcp", cfg.mcp_container(), cfg.mcp_url(), native);
    let urls: BTreeMap<_, _> = remote::load(cfg)
        .unwrap_or_default()
        .into_iter()
        .map(|r| (format!("{}-{}", cfg.mcp_container(), r.name), r.url))
        .collect();
    for name in server::remote_container_names(e) {
        let url = urls.get(&name).cloned().unwrap_or_default();
        add("remote", name, url, false);
    }
    let mut memory = docker::memory(&running).unwrap_or_default();
    for c in &mut r.containers {
        c.memory = memory.remove(&c.name);
    }
    if !native {
        r.appcds = Some(cds::status(cfg));
    }
    r.server_aot = Some(e.server.aot_status());
    r
}

/// Describes a running scan: "app (maven, scanning 2m0s, /ws/app)".
pub fn scan_line(p: &Proc) -> String {
    let state = if p.state.is_empty() { procs::SCANNING } else { &p.state };
    format!(
        "{} ({}, {state} {}, {})",
        p.project,
        p.scanner,
        since(p.started),
        p.workspace
    )
}

pub fn or_none(workspace: &str) -> &str {
    if workspace.is_empty() {
        "(no workspace)"
    } else {
        workspace
    }
}

/// `writeln!` to a String, which cannot fail.
macro_rules! line {
    ($out:expr, $($text:tt)*) => { writeln!($out, $($text)*).unwrap_or_default() };
}

fn human(r: &Report) -> String {
    let mut w = String::new();
    if r.engine == ENGINE_NATIVE {
        line!(
            w,
            "engine  native: sonarless-mcp answers the SonarQube MCP tools (no MCP container)"
        );
    } else {
        let why = r.engine_reason.as_ref().map(|why| format!(" ({why})"));
        line!(
            w,
            "engine  java: the SonarQube MCP container answers the tools{}",
            why.unwrap_or_default()
        );
    }
    for c in &r.containers {
        let mut state = c.state.clone();
        if !c.image.is_empty() {
            state += &format!(" ({})", c.image);
        }
        let memory = c.memory.as_deref().unwrap_or("-");
        line!(w, "{:<7} {:<20} {state:<48} {memory:<9} {}", c.role, c.name, c.url);
    }
    if let Some(cds) = &r.appcds {
        line!(w, "appcds  MCP class-data archive {cds}");
    }
    if let Some(aot) = &r.server_aot {
        line!(w, "aot     SonarQube AOT caches {aot}");
    }
    let g = &r.gateway;
    if g.running {
        let _ = write!(w, "gateway running on port {}", g.port);
        if g.pid > 0 {
            let _ = write!(w, ", pid {}", g.pid);
        }
        if !g.uptime.is_empty() {
            let _ = write!(w, ", up {}", g.uptime);
        }
        line!(w, "; {} session(s)", g.sessions.len());
        for s in &g.sessions {
            line!(
                w,
                "  session {}, last request {} ago",
                or_none(&s.workspace),
                since(s.last_request)
            );
        }
        if !g.note.is_empty() {
            line!(w, "  {}", g.note);
        }
    } else {
        line!(w, "gateway not running (port {})", g.port);
    }
    if r.shims.is_empty() {
        line!(w, "bridge  no stdio bridges running");
    }
    for p in &r.shims {
        line!(
            w,
            "bridge  pid {}, {}, up {}",
            p.pid,
            or_none(&p.workspace),
            since(p.started)
        );
    }
    if r.scans.is_empty() {
        line!(w, "scan    none running");
    }
    for p in &r.scans {
        line!(w, "scan    pid {}, {}", p.pid, scan_line(p));
    }
    match (r.idle.timeout.as_str(), r.idle.last_activity) {
        ("0s", _) => line!(w, "idle    auto-stop disabled"),
        (timeout, None) => line!(w, "idle    auto-stop after {timeout}; no activity recorded"),
        (timeout, last) => line!(
            w,
            "idle    auto-stop after {timeout}; last activity {} ago",
            since(last)
        ),
    }
    w
}

/// Returns what to print, also next to an error.
fn stop(e: &Env, all: bool, ce: &clients::Env) -> (String, Result<()>) {
    let mut w = String::new();
    let mut errors: Vec<_> = server::stop_containers(e).err().into_iter().collect();
    if all {
        let (stopped, note, failed) = stop_gateway(e, ce);
        if let Some(note) = note {
            line!(w, "{note}");
        }
        if stopped && failed.is_empty() {
            line!(w, "Gateway stopped.");
        }
        errors.extend(failed);
    }
    if errors.is_empty() {
        line!(w, "Stopped.");
        return (w, Ok(()));
    }
    let text: Vec<_> = errors.iter().map(|e| format!("{e:#}")).collect();
    (w, Err(anyhow!(text.join("\n"))))
}

/// Stops this config's gateway: through its login service where setup installed one
/// for this config (a service manager would restart a killed gateway at once), then
/// any gateway recorded in this config's cache dir (Windows, or one Claude Code's
/// helper started). The login service is one per user: when it was installed for
/// another config (another SONARLESS_HOME or instance) it is left alone and the
/// note says so. Returns whether a gateway was asked to stop, the note and the
/// errors. A client that connects later starts it again (Claude Code's helper, or
/// the login service at the next login).
fn stop_gateway(e: &Env, ce: &clients::Env) -> (bool, Option<String>, Vec<anyhow::Error>) {
    let (mut stopped, mut note, mut errors) = (false, None, vec![]);
    if let Some(file) = autostart::installed(ce).filter(|_| ["linux", "darwin"].contains(&ce.goos)) {
        let text = std::fs::read_to_string(&file);
        let other = other_config(ce, text.as_deref().unwrap_or_default());
        let base = file.file_name().unwrap_or_default().to_string_lossy();
        if text.is_err() || !other.is_empty() {
            note = Some(format!(
                "Left the login-service gateway running: {} belongs to another sonarless-mcp config ({other}).",
                file.display()
            ));
        } else if ce.goos == "linux" {
            match (ce.run)("systemctl", &["--user", "stop", &base]) {
                Ok(_) => stopped = true,
                Err(e) => errors.push(e),
            }
        } else {
            let label = base.trim_end_matches(".plist");
            // Fails when it is not loaded: nothing to stop.
            stopped = (ce.run)("launchctl", &["bootout", &format!("gui/{}/{label}", user_id())]).is_ok();
        }
    }
    match gateway::stop(&e.cfg) {
        Ok(killed) => stopped |= killed,
        Err(e) => errors.push(e),
    }
    (stopped, note, errors)
}

#[cfg(unix)]
fn user_id() -> i64 {
    rustix::process::getuid().as_raw().into()
}

#[cfg(not(unix))]
fn user_id() -> i64 {
    -1
}

/// The variables that pick which config a gateway reads: setup writes them into the
/// login service as it saw them (`setup::gateway_env`).
const CONFIG_ENV: [&str; 4] = [
    "SONARLESS_HOME",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "SONARLESS_INSTANCE",
];

/// Compares the environment recorded in a login service file (systemd unit or
/// LaunchAgent) with this process's for CONFIG_ENV; returns the differences ("" when
/// the service runs this config).
pub fn other_config(ce: &clients::Env, file: &str) -> String {
    let recorded = service_env(ce.goos, file);
    let differs = |name: &&str| {
        let (its, here) = (
            recorded.get(*name).cloned().unwrap_or_default(),
            (ce.var)(name).unwrap_or_default(),
        );
        (its != here).then(|| format!("its {name}={its:?}, here {here:?}"))
    };
    CONFIG_ENV.iter().filter_map(differs).collect::<Vec<_>>().join(", ")
}

/// Reads the environment a login service file sets.
fn service_env(goos: &str, file: &str) -> BTreeMap<String, String> {
    if goos == "linux" {
        // Environment="K=V", as autostart quotes it.
        let entry = |line: &str| {
            let v = line.trim().strip_prefix("Environment=")?;
            let v = v.strip_prefix('"').unwrap_or(v);
            let v = unescape(
                v.strip_suffix('"').unwrap_or(v),
                &[(r"\\", r"\"), ("\\\"", "\""), ("%%", "%")],
            );
            v.split_once('=').map(|(k, v)| (k.to_owned(), v.to_owned()))
        };
        return file.lines().filter_map(entry).collect();
    }
    // <key>K</key><string>V</string> under EnvironmentVariables
    let vars = file
        .split_once("<key>EnvironmentVariables</key>")
        .map_or("", |(_, vars)| vars);
    let Ok(entry) = Regex::new("<key>([^<]*)</key><string>([^<]*)</string>") else {
        return BTreeMap::new();
    };
    let plain = |s: &str| unescape(s, &[("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&amp;", "&")]);
    entry
        .captures_iter(vars)
        .map(|c| (plain(&c[1]), plain(&c[2])))
        .collect()
}

/// Replaces each escape once, from left to right.
fn unescape(mut s: &str, escapes: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(s.len());
    while let Some(c) = s.chars().next() {
        let (plain, len) = match escapes.iter().find(|(escape, _)| s.starts_with(escape)) {
            Some((escape, plain)) => (*plain, escape.len()),
            None => (&s[..c.len_utf8()], c.len_utf8()),
        };
        out += plain;
        s = &s[len..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_environment_of_a_login_service_is_read() {
        let unit = "[Service]\nExecStart=\"/opt/bin/sonarless-mcp\" serve\n\
                    Environment=\"SONARLESS_HOME=/home/me/my \\\"sq\\\" 100%%\"\nEnvironment=\"SONARLESS_INSTANCE=work\"\n";
        let env = service_env("linux", unit);
        assert_eq!(env["SONARLESS_HOME"], "/home/me/my \"sq\" 100%");
        assert_eq!(env["SONARLESS_INSTANCE"], "work");
        let plist = "<dict>\n  <key>Label</key><string>io.github.x</string>\n  <key>EnvironmentVariables</key><dict>\n    \
                     <key>SONARLESS_HOME</key><string>/Users/me/a &amp; b &amp;lt;</string>\n  </dict>\n</dict>";
        let want = [("SONARLESS_HOME".to_owned(), "/Users/me/a & b &lt;".to_owned())];
        assert_eq!(service_env("darwin", plist), want.into());
    }

    #[test]
    fn a_scan_without_a_state_is_scanning() {
        let p = Proc {
            project: "app".into(),
            scanner: "maven".into(),
            workspace: "/ws/app".into(),
            started: Some(SystemTime::now()),
            ..Proc::default()
        };
        assert_eq!(scan_line(&p), "app (maven, scanning 0s, /ws/app)");
    }

    /// A login service is one per user: it is stopped only when it runs this config.
    #[test]
    fn stop_all_leaves_another_configs_gateway() {
        use crate::clients::tests::Home;
        use crate::config::Config;
        use std::sync::Arc;
        let dir = tempfile::tempdir().unwrap();
        let cfg = Arc::new(Config::for_test(dir.path()));
        let log: crate::sonar::Log = Arc::new(|_| {});
        let e = Env {
            project: Default::default(),
            server: crate::sonar::Server {
                cfg: cfg.clone(),
                log: log.clone(),
            },
            mcp: crate::mcp::Container::local(cfg.clone(), log),
            cfg,
        };
        let mut h = Home::new("linux");
        let unit = |env: &str| h.write(".config/systemd/user/sonarless-mcp-gateway.service", env);
        let file = unit("[Service]\nEnvironment=\"PATH=/usr/bin\"\n");
        h.env.var = Box::new(|name| (name == "SONARLESS_HOME").then(|| "/scratch".into()));
        let (stopped, note, errors) = stop_gateway(&e, &h.env);
        assert!(!stopped && errors.is_empty() && h.calls().is_empty());
        assert_eq!(
            note.unwrap(),
            format!(
                "Left the login-service gateway running: {} belongs to another sonarless-mcp config (its \
                 SONARLESS_HOME=\"\", here \"/scratch\").",
                file.display()
            )
        );
        h.write(
            ".config/systemd/user/sonarless-mcp-gateway.service",
            "[Service]\nEnvironment=\"PATH=/usr/bin\"\nEnvironment=\"SONARLESS_HOME=/scratch\"\n",
        );
        let (stopped, note, _) = stop_gateway(&e, &h.env);
        assert!(stopped && note.is_none());
        assert_eq!(h.calls(), ["systemctl --user stop sonarless-mcp-gateway.service"]);
    }
}
