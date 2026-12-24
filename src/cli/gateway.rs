//! `serve` and `ensure`: the gateway AI clients connect to over HTTP.
use super::{Env, Verb, agent_tools, mcp, stderr_log, upgrade};
use crate::clients::autostart::SUPERVISED_ENV;
use crate::config::{self, AUTO_UPDATE};
use crate::idle::spawn;
use crate::mcp::gateway::{self, AlreadyRunning, End, Gateway, WORKSPACE_HEADER};
use crate::mcp::shim::Shim;
use crate::{process, project};
use anyhow::Result;
use clap::{Arg, ArgAction, ArgMatches, Command};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const SERVE: Verb = Verb {
    command: || {
        Command::new("serve")
            .arg(super::ignored_args())
            .about("Run the gateway AI clients connect to over HTTP (started at login by setup)")
            .long_about(
                "Serve one Streamable HTTP MCP endpoint on 127.0.0.1 (SONARLESS_GATEWAY_PORT)\n\
                 for every AI client, instead of one \"sonarless-mcp mcp\" process per client.\n\
                 It does what the stdio shim does: starts the containers on the first request,\n\
                 keeps tokens fresh, defaults projectKey per workspace (X-Sonarless-Workspace\n\
                 header), routes the \"server\" argument to remotes and serves the sonarless_*\n\
                 tools. Clients authenticate with the token in the gateway token file.\n\n\
                 setup installs it as a login service (systemd user unit / LaunchAgent);\n\
                 Claude Code starts it itself through \"sonarless-mcp ensure\".",
            )
    },
    run: |_| serve(),
};

pub const ENSURE: Verb = Verb {
    command: || {
        Command::new("ensure")
            .about("Start the gateway unless it is running (cheap when it is)")
            .long_about(
                "Start the gateway (\"sonarless-mcp serve\") in the background unless it already\n\
                 answers, and wait until it does. With --headers, also print the HTTP headers a\n\
                 client sends it as JSON (the token, and the workspace Claude Code runs in): Claude Code runs \
                 \"sonarless-mcp ensure --headers\" as\n\
                 the headersHelper of its direct entry, so the token never sits in its config.",
            )
            .arg(
                Arg::new("headers")
                    .long("headers")
                    .action(ArgAction::SetTrue)
                    .help("print the client's auth headers as JSON (Claude Code headersHelper)"),
            )
    },
    run: ensure,
};

fn serve() -> Result<()> {
    let e = Env::machine()?;
    let token = e.cfg.gateway_token()?;
    let exe = process::current_exe()?;
    let gateway = Gateway::new(e.cfg.clone(), token, crate::version(), Box::new(session));
    // No bridge runs for direct clients: the gateway keeps the binary current. The
    // check acts once a day; the new binary is picked up by the gateway.
    let updates = {
        let cfg = e.cfg.clone();
        move || {
            // Off also leaves installed skill copies alone.
            if cfg.bool(AUTO_UPDATE) {
                upgrade::auto_update(&cfg);
            }
        }
    };
    match gateway.serve(&exe, updates) {
        Err(err) if err.is::<AlreadyRunning>() => {
            eprintln!("sonarless-mcp: gateway already running on {}", e.cfg.gateway_url());
            Ok(())
        }
        // A service manager restarts it; otherwise start the new binary here.
        Ok(End::Replaced) if config::env_var(SUPERVISED_ENV).is_none() => {
            spawn::detached_exe(&exe, &e.cfg, "gateway.log", &["serve"])
        }
        ended => ended.map(drop),
    }
}

/// The shim the gateway runs for one workspace: the same backends and sonarless_*
/// tools as `sonarless-mcp mcp <workspace>`.
fn session(ws: &str) -> Result<Shim> {
    let load = |ws: &str| {
        if ws.is_empty() {
            Env::machine()
        } else {
            Env::project(Some(ws))
        }
    };
    let e = load(ws)?;
    let known = !ws.is_empty();
    let mut shim = Shim::new(
        e.cfg.clone(),
        mcp::backends(&e)?,
        known.then(|| e.project.clone()),
        stderr_log(),
    );
    shim.local = Box::new(move || {
        let tools = agent_tools::agent_tools(&e).into_iter();
        if known {
            tools.collect()
        } else {
            tools.map(agent_tools::asking_for_workspace).collect()
        }
    });
    // After a remotes.json change: the backends a new session would get.
    let ws = ws.to_owned();
    shim.reload = Some(Box::new(move || mcp::backends(&load(&ws)?)));
    Ok(shim)
}

fn ensure(args: &ArgMatches) -> Result<()> {
    let e = Env::machine()?;
    let token = e.cfg.gateway_token()?;
    // Claude Code gives the helper 10s; the gateway itself starts in milliseconds
    // (containers start on its first request, not here).
    let up = gateway::ensure(&e.cfg, Duration::from_secs(5));
    if !args.get_flag("headers") {
        up?;
        println!("gateway is up: {}", e.cfg.gateway_url());
        return Ok(());
    }
    if let Err(err) = up {
        eprintln!("sonarless-mcp: {err:#}");
    }
    let mut headers = BTreeMap::from([("Authorization", format!("Bearer {token}"))]);
    if let Some(ws) = helper_workspace() {
        headers.insert(WORKSPACE_HEADER, ws.to_string_lossy().into_owned());
    }
    println!("{}", serde_json::to_string(&headers)?);
    Ok(())
}

/// The directory Claude Code runs in, for the workspace header. Claude runs the
/// helper in the project for project-scoped servers but in its config dir
/// (~/.claude) for user-scoped ones, and its PWD variable can be stale (started
/// from a GUI), so when the helper's own directory is the config dir it asks the
/// process tree: helper <- shell <- Claude Code. None when nothing better is known.
fn helper_workspace() -> Option<PathBuf> {
    let claude = config::env_var("CLAUDE_CONFIG_DIR").map(PathBuf::from);
    let claude = claude.or_else(|| Some(config::home_dir()?.join(".claude")));
    workspace_among(
        std::env::current_dir().ok(),
        &claude.unwrap_or_default(),
        parent_id(),
        process_info,
    )
}

#[cfg(unix)]
fn parent_id() -> u32 {
    std::os::unix::process::parent_id()
}

#[cfg(not(unix))]
fn parent_id() -> u32 {
    0
}

/// `info` gives a process's directory and its parent.
fn workspace_among(
    own: Option<PathBuf>,
    claude: &Path,
    parent: u32,
    info: impl Fn(u32) -> (Option<PathBuf>, u32),
) -> Option<PathBuf> {
    let claude = project::clean(claude);
    let usable = |d: &PathBuf| d.parent().is_some_and(|p| !p.as_os_str().is_empty()) && project::clean(d) != claude;
    if let Some(own) = own.filter(usable) {
        return Some(own);
    }
    let mut pid = parent;
    for _ in 0..4 {
        if pid <= 1 {
            break;
        }
        let (dir, parent) = info(pid);
        if let Some(dir) = dir.filter(usable) {
            return Some(dir);
        }
        pid = parent;
    }
    None
}

/// A process's working directory and parent (none and 0 when the OS doesn't tell:
/// Windows has no cheap way).
fn process_info(pid: u32) -> (Option<PathBuf>, u32) {
    if cfg!(target_os = "linux") {
        let dir = std::fs::read_link(format!("/proc/{pid}/cwd")).ok();
        // pid (comm) state ppid ...; comm may contain spaces and parens.
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        let parent = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().nth(1)?.parse().ok());
        return (dir, parent.unwrap_or(0));
    }
    if cfg!(target_os = "macos") {
        let id = pid.to_string();
        let output = |program: &str, args: &[&str]| {
            let mut cmd = process::command(program);
            cmd.args(args);
            let out = process::output_within(cmd, Duration::from_secs(2)).ok();
            String::from_utf8_lossy(&out.map(|o| o.stdout).unwrap_or_default()).into_owned()
        };
        let parent = output("ps", &["-o", "ppid=", "-p", &id]).trim().parse().unwrap_or(0);
        let open = output("lsof", &["-a", "-p", &id, "-d", "cwd", "-Fn"]);
        let dir = open.lines().rev().find_map(|l| l.strip_prefix('n')).map(PathBuf::from);
        return (dir, parent);
    }
    (None, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_helper_names_claudes_directory_not_its_config_dir() {
        let (claude, project) = (Path::new("/home/me/.claude"), PathBuf::from("/src/app"));
        // A project-scoped server: the helper runs in the project.
        let never = |_| panic!("asked the process tree");
        assert_eq!(
            workspace_among(Some(project.clone()), claude, 7, never),
            Some(project.clone())
        );
        // A user-scoped one: helper <- shell (7) <- Claude Code (8).
        let tree = |pid| match pid {
            7 => (Some(claude.join("../.claude")), 8),
            _ => (Some(project.clone()), 1),
        };
        assert_eq!(
            workspace_among(Some(claude.into()), claude, 7, tree),
            Some(project.clone())
        );
        assert_eq!(workspace_among(Some("/".into()), claude, 7, |_| (None, 0)), None);
        assert_eq!(workspace_among(None, claude, 7, |pid| (None, pid)), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_process_tree_is_read() {
        let (dir, parent) = process_info(std::process::id());
        assert_eq!((dir, parent), (std::env::current_dir().ok(), parent_id()));
    }
}
