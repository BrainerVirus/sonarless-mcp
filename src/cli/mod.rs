//! The command line: every command, what they share, and how errors are shown.
//!
//! Exit statuses are a contract with CI and scripts: 0 success, 1 any error, 2 a
//! failing quality gate under `scan --fail-on-gate`. Never reuse a number.
pub mod agent_tools;
mod appcds;
mod completion;
mod config;
#[cfg(test)]
mod docs;
mod doctor;
mod feedback;
mod gateway;
mod hints;
mod mcp;
mod mcp_config;
mod new_code;
pub mod notice;
#[cfg(feature = "parse-only")]
pub mod parse_only;
mod remote;
mod scan;
mod scrub;
mod server;
mod setup;
mod skill;
mod status;
pub mod upgrade;
mod version;

use crate::config::{Config, PROJECT_KEY, PROJECT_NAME, PortError, env_help, project_machine_wide};
use crate::mcp::Container;
use crate::project::{self, Project};
use crate::sonar::{Log, Server};
use anyhow::{Result, anyhow};
use clap::{Arg, ArgAction, ArgMatches, Command};
use std::collections::HashSet;
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

/// One command: how it is parsed and what it does.
pub struct Verb {
    pub command: fn() -> Command,
    pub run: fn(&ArgMatches) -> Result<()>,
}

/// Every command, in the order --help lists them.
const VERBS: &[Verb] = &[
    appcds::VERB,
    completion::VERB,
    config::VERB,
    server::DAEMON,
    doctor::VERB,
    gateway::ENSURE,
    feedback::VERB,
    mcp::VERB,
    mcp_config::VERB,
    server::PROJECT,
    remote::VERB,
    server::RESET,
    server::RESULTS,
    scan::VERB,
    gateway::SERVE,
    setup::VERB,
    skill::VERB,
    server::START,
    status::STATUS,
    status::STOP,
    upgrade::VERB,
    version::VERB,
];

/// An error with its own exit status.
#[derive(Debug)]
pub struct Exit {
    pub status: i32,
    pub message: String,
}

impl fmt::Display for Exit {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Exit {}

/// The whole command tree.
pub fn root() -> Command {
    let long = format!(
        "Local SonarQube for any project, plus a shared MCP server for AI agents.\n\n\
         Exit status: 0 on success, 1 on any error (a usage error names the flag you\n\
         probably meant; doctor exits 1 when a check fails), 2 when scan --fail-on-gate\n\
         (or SONARLESS_FAIL_ON_GATE=true) finds a failing quality gate. Without it a\n\
         failing gate is reported, not an error.\n\n\
         Agents: issues, hotspots, rules, quality gates and a remote server's results are\n\
         read by calling the `sonarqube` MCP server's tools; no command here lists them.\n\n{}",
        env_help()
    );
    let root = Command::new("sonarless-mcp")
        .about("Local SonarQube for any project, plus a shared MCP server for AI agents")
        .long_about(long)
        .version(crate::version())
        .arg_required_else_help(true)
        .args_override_self(true) // the last one wins, as in the Go CLI
        .subcommand_required(true)
        .max_term_width(100)
        .subcommands(VERBS.iter().map(|v| (v.command)()));
    dashed_values(root)
}

pub fn main() {
    let root = root();
    let args: Vec<_> = std::env::args_os().collect();
    if let Some(answer) = completion::answer(&root, &args[1..]) {
        return print!("{answer}");
    }
    let args = go_switches(&root, args);
    let matches = match root.try_get_matches_from(args) {
        Ok(m) => m,
        Err(e) => std::process::exit(hints::usage_error(e)),
    };
    let (name, args) = matches.subcommand().expect("a command is required");
    upgrade::refresh_skills_before(name);
    let notice = notice::start(name, args);
    let verb = VERBS
        .iter()
        .find(|v| (v.command)().get_name() == name)
        .expect("a parsed command is registered");
    let result = (verb.run)(args);
    notice.print();
    if let Err(e) = result {
        eprintln!("error: {e:#}");
        std::process::exit(e.downcast_ref::<Exit>().map_or(1, |e| e.status));
    }
}

/// Lets the value of every option start with a dash, as in the Go CLI
/// (`--actual '- first step'`).
fn dashed_values(command: Command) -> Command {
    let command = command.mut_args(|a| {
        if takes_value(&a) {
            a.allow_hyphen_values(true)
        } else {
            a
        }
    });
    command.mut_subcommands(dashed_values)
}

fn takes_value(a: &Arg) -> bool {
    !a.is_positional() && matches!(a.get_action(), ArgAction::Set | ArgAction::Append)
}

/// Rewrites `--switch=true` and `--switch=false`, which the Go CLI took and
/// scripts may use, to the switch or nothing: clap's switches take no value.
fn go_switches(root: &Command, args: Vec<OsString>) -> Vec<OsString> {
    let mut command = root;
    let mut out: Vec<OsString> = Vec::with_capacity(args.len());
    let mut args = args.into_iter();
    out.extend(args.next());
    while let Some(arg) = args.next() {
        if arg == "--" {
            out.push(arg);
            break;
        }
        let word = arg.to_str().unwrap_or_default();
        if let Some(sub) = command.find_subcommand(word) {
            command = sub;
        }
        let (flag, value) = word.split_once('=').map_or((word, None), |(f, v)| (f, Some(v)));
        let spellings = |a: &Arg| {
            [
                a.get_long().map(|l| format!("--{l}")),
                a.get_short().map(|s| format!("-{s}")),
            ]
        };
        let known = command
            .get_arguments()
            .find(|a| spellings(a).iter().flatten().any(|s| s == flag));
        match (known, value) {
            (Some(a), Some(value)) if matches!(a.get_action(), ArgAction::SetTrue) => match value {
                "1" | "t" | "T" | "true" | "TRUE" | "True" => out.push(flag.into()),
                "0" | "f" | "F" | "false" | "FALSE" | "False" => {
                    out.retain(|given| !spellings(a).iter().flatten().any(|s| *given == **s));
                }
                _ => out.push(arg),
            },
            (Some(a), None) if takes_value(a) => {
                out.push(arg);
                out.extend(args.next()); // its value, whatever it looks like
            }
            _ => out.push(arg),
        }
    }
    out.extend(args);
    out
}

/// What most commands need.
#[derive(Clone)]
pub struct Env {
    pub cfg: Arc<Config>,
    /// The workspace's project; empty for machine-wide commands.
    pub project: Project,
    pub server: Server,
    pub mcp: Container,
}

/// Progress on stderr. In `mcp` mode stdout is the protocol.
pub fn stderr_log() -> Log {
    Arc::new(|line| eprintln!("{line}"))
}

impl Env {
    /// A machine-wide command's environment. An invalid port setting is an error.
    pub fn machine() -> Result<Self> {
        no_problems(Self::load_for_repair(None)?)
    }

    /// The environment for the project around `dir` (none: the working directory).
    pub fn project(dir: Option<&str>) -> Result<Self> {
        // `scan "$DIR"` with DIR unset means here, too.
        let dir = dir.filter(|d| !d.is_empty()).unwrap_or(".");
        no_problems(Self::load_for_repair(Some(dir.as_ref()))?)
    }

    /// For the commands that show or repair the settings (config, doctor): an
    /// invalid port is kept as it is and returned as a problem. Nothing may start
    /// or reach a server with this environment while there are any.
    pub fn load_for_repair(dir: Option<&Path>) -> Result<(Self, Vec<PortError>)> {
        let root = dir.map(project::find_root);
        let (cfg, found) = Config::load_for_repair(root.as_deref())?;
        found.warnings.iter().for_each(|w| warn(w));
        let project = match &root {
            Some(root) => {
                let mut p = project::detect(root);
                let chosen =
                    |name| Some((cfg.get(name).to_owned(), cfg.source(name).to_owned())).filter(|c| !c.0.is_empty());
                if let Some(c) = chosen(PROJECT_KEY) {
                    (p.key, p.key_source) = c;
                }
                if let Some(c) = chosen(PROJECT_NAME) {
                    (p.name, p.name_source) = c;
                }
                p
            }
            None => {
                // A machine-wide command never applies a project file, but a port
                // set there must not go unnoticed: say where it belongs.
                for m in project_machine_wide(&project::find_root(".".as_ref())).unwrap_or_default() {
                    warn(&m.warning());
                }
                Project::default()
            }
        };
        let cfg = Arc::new(cfg);
        let server = Server {
            cfg: cfg.clone(),
            log: stderr_log(),
        };
        let mcp = Container::local(cfg.clone(), stderr_log());
        Ok((
            Self {
                cfg,
                project,
                server,
                mcp,
            },
            found.problems,
        ))
    }
}

fn no_problems((env, problems): (Env, Vec<PortError>)) -> Result<Env> {
    join_problems(&problems).map(|()| env)
}

/// Every problem in one error.
pub fn join_problems(problems: &[PortError]) -> Result<()> {
    if problems.is_empty() {
        return Ok(());
    }
    Err(anyhow!(
        problems.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n")
    ))
}

/// Prints a config warning, once per process (the gateway loads the config on
/// every request).
fn warn(text: &str) {
    static WARNED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);
    if WARNED.lock().expect("no panic while warning").insert(text.into()) {
        eprintln!("warning: {text}");
    }
}

/// An optional positional directory.
pub fn dir_arg(name: &'static str) -> Arg {
    Arg::new(name).value_name(name)
}

/// For the commands whose Go version ignored extra arguments, which a script may
/// pass (`start .`).
pub fn ignored_args() -> Arg {
    Arg::new("ignored").num_args(0..).hide(true)
}

/// This binary with symlinks resolved: what client configs and services point at.
pub fn installed_exe() -> Result<PathBuf> {
    let exe = crate::process::current_exe()?;
    Ok(crate::files::real_path(&exe).unwrap_or(exe))
}

/// The parsed value of an optional string argument.
pub fn text<'a>(args: &'a ArgMatches, name: &str) -> Option<&'a str> {
    args.get_one::<String>(name).map(String::as_str)
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_options_value_may_start_with_a_dash() {
        let root = super::root();
        for line in [
            "feedback --actual -x --expected --kind",
            "remote add x --url -u --branch -b",
            "results -o -out.json",
            "scan -D -x=y",
            "skill install --dir -sk",
            "setup --clients -x",
            "upgrade --version -1",
        ] {
            let args = std::iter::once("sonarless-mcp").chain(line.split(' '));
            let parsed = root.clone().try_get_matches_from(args);
            assert!(parsed.is_ok(), "{line}: {}", parsed.unwrap_err());
        }
    }

    #[test]
    fn switches_take_gos_values() {
        let root = super::root();
        for (given, want) in [
            ("setup --yes=true", "setup --yes"),
            ("setup --yes=false", "setup"),
            ("setup --yes --yes=0", "setup"),
            ("setup --yes=maybe", "setup --yes=maybe"),
            ("setup --clients=true", "setup --clients=true"),
            ("scan -- --yes=false", "scan -- --yes=false"),
            ("setup -y=true", "setup -y"),
            ("setup --yes -y=false", "setup"),
            (
                "feedback --title --yes=true --yes=true",
                "feedback --title --yes=true --yes",
            ),
        ] {
            let args = |line: &str| line.split(' ').map(Into::into).collect::<Vec<std::ffi::OsString>>();
            let line = |l: &str| args(&format!("sonarless-mcp {l}"));
            assert_eq!(super::go_switches(&root, line(given)), line(want));
        }
        root.debug_assert();
    }
}
