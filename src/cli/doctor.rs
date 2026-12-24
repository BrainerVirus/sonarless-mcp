//! `doctor`: checks the setup and prints the fix for each problem.
use super::setup::{client_exe, gateway_direct, gateway_env, gateway_log};
use super::{Env, Verb};
use crate::clients::skill::{self, Registry};
use crate::clients::{self, Client, Needs, SetupOptions, autostart, json};
use crate::config::{self, Config, PortError, env_var};
use crate::idle::{procs, spawn};
use crate::mcp::cds;
use crate::remote::{self, Remote};
use crate::sonar::api::status_of;
use crate::update::{self, ARCH, Http, OS, Release};
use crate::{docker, files, http};
use anyhow::{Context, Result, anyhow, bail};
use clap::{Arg, ArgAction, ArgMatches, Command};
use regex_lite::Regex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, BufRead, IsTerminal, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};
use std::{fs, thread};

pub const VERB: Verb = Verb { command, run };

/// The version of `doctor --json`'s shape: fields are only ever added; a removal or
/// a change of meaning bumps it.
const SCHEMA: u32 = 1;

/// Bounds a whole run; each network probe has its own, shorter limit.
const TOTAL_LIMIT: Duration = Duration::from_secs(10);
const PROBE_LIMIT: Duration = Duration::from_secs(3);

fn command() -> Command {
    let switch =
        |name: &'static str, help: &'static str| Arg::new(name).long(name).action(ArgAction::SetTrue).help(help);
    Command::new("doctor")
        .about("Check the install, docker, containers, gateway, clients and skill; print the fix for each problem")
        .long_about(
            "\
Run every check sonarless-mcp knows and print each as pass, warn or fail,
with the exact command that fixes it: which binary runs and whether other
copies sit on PATH, the version against the cached latest release, the
background upgrade (and its log), docker, the server and MCP containers
(state, memory against the limit), the ports, the gateway and its login
service, stdio bridges still running an older binary, the local token, each
remote (offline is a warning), the engine, the agent skill copies, each
detected AI client's entry and the project in the current directory.

The checks run at once with short timeouts and reach only localhost and the
configured remotes; --check-latest also asks GitHub for the latest release.

--fix offers the safe local repairs it found (register a client again,
install or refresh skill copies, start the gateway or the server, install
the login service), asks y/N and applies them; --yes skips the question. It
never deletes containers, volumes or data.

An invalid port setting fails a config check of its own, and then no other
check runs (they would probe the wrong ports) and --fix repairs nothing.

Exit status: 0 when every check passes or warns, 1 when any check fails.",
        )
        .after_long_help(
            "Examples:\n  sonarless-mcp doctor\n  sonarless-mcp doctor --json\n  sonarless-mcp doctor --fix",
        )
        .arg(switch(
            "check-latest",
            "ask GitHub for the latest release instead of using the cached check",
        ))
        .arg(switch(
            "fix",
            "apply the safe local repairs found, after a y/N question",
        ))
        .arg(switch(
            "json",
            "print the checks as JSON: {schema, version, os, arch, checks: [{id, status, summary, fix}], overall}",
        ))
        .arg(switch("yes", "with --fix: apply without asking").short('y'))
}

fn run(args: &ArgMatches) -> Result<()> {
    let (e, problems) = Env::load_for_repair(Some(".".as_ref()))?;
    let mut out = io::stdout();
    if !problems.is_empty() {
        let report = Report::new(crate::version(), config_problems(&problems));
        return report.show(&mut out, args.get_flag("json"));
    }
    let options = Options {
        json: args.get_flag("json"),
        fix: args.get_flag("fix"),
        yes: args.get_flag("yes"),
        tty: io::stdin().is_terminal(),
    };
    let machine = Machine::real(&e, args.get_flag("check-latest"))?;
    machine.doctor(&options, &mut io::stdin().lock(), &mut out, &mut io::stderr())
}

/// The sonarless_doctor tool's answer: the report, no repairs.
pub fn report_json(e: &Env) -> Result<String> {
    Ok(json::to_string_pretty(&Machine::real(e, false)?.collect()))
}

// --- the report ---

/// The worst one last.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Pass,
    /// Works, but worth a look.
    Warn,
    /// Broken.
    Fail,
}

/// One finding.
#[derive(Debug, Serialize)]
struct Check {
    /// Stable: binary, docker, client.claude, remote.<name>, ...
    id: String,
    status: Status,
    summary: String,
    /// The exact command (or step) that fixes it.
    #[serde(skip_serializing_if = "String::is_empty")]
    fix: String,
    #[serde(skip)]
    repair: Option<Repair>,
}

impl Check {
    fn pass(id: impl Into<String>, summary: impl Into<String>) -> Self {
        Self::new(id, Status::Pass, summary, "")
    }

    fn warn(id: impl Into<String>, summary: impl Into<String>, fix: impl Into<String>) -> Self {
        Self::new(id, Status::Warn, summary, fix)
    }

    fn fail(id: impl Into<String>, summary: impl Into<String>, fix: impl Into<String>) -> Self {
        Self::new(id, Status::Fail, summary, fix)
    }

    fn new(id: impl Into<String>, status: Status, summary: impl Into<String>, fix: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            status,
            summary: summary.into(),
            fix: fix.into(),
            repair: None,
        }
    }

    fn repaired_by(mut self, repair: Repair) -> Self {
        self.repair = Some(repair);
        self
    }
}

/// `doctor --json` and the sonarless_doctor tool's answer.
#[derive(Debug, Serialize)]
struct Report {
    schema: u32,
    version: String,
    os: &'static str,
    arch: &'static str,
    checks: Vec<Check>,
    /// The worst status.
    overall: Status,
}

impl Report {
    fn new(version: &str, checks: Vec<Check>) -> Self {
        Self {
            schema: SCHEMA,
            version: version.into(),
            os: OS,
            arch: ARCH,
            overall: checks.iter().map(|c| c.status).max().unwrap_or(Status::Pass),
            checks,
        }
    }

    /// Prints the report; an error when a check fails.
    fn show(&self, out: &mut dyn Write, as_json: bool) -> Result<()> {
        if as_json {
            writeln!(out, "{}", json::to_string_pretty(self))?;
        } else {
            self.print(out)?;
        }
        if self.overall == Status::Fail {
            bail!("doctor found failing checks");
        }
        Ok(())
    }

    fn print(&self, out: &mut dyn Write) -> io::Result<()> {
        writeln!(
            out,
            "sonarless-mcp doctor {} ({}/{})\n",
            self.version, self.os, self.arch
        )?;
        for c in &self.checks {
            let label = match c.status {
                Status::Pass => "PASS",
                Status::Warn => "WARN",
                Status::Fail => "FAIL",
            };
            writeln!(out, "{label}  {:<18} {}", c.id, c.summary)?;
            if !c.fix.is_empty() && c.status != Status::Pass {
                writeln!(out, "      {:<18} fix: {}", "", c.fix)?;
            }
        }
        let count = |status| self.checks.iter().filter(|c| c.status == status).count();
        let (warnings, failures) = (count(Status::Warn), count(Status::Fail));
        writeln!(
            out,
            "\n{} checks: {warnings} warning(s), {failures} failure(s).",
            self.checks.len()
        )?;
        if warnings + failures > 0 {
            writeln!(
                out,
                "`sonarless-mcp doctor --fix` applies the safe local repairs; a bug? `sonarless-mcp feedback`."
            )?;
        }
        Ok(())
    }
}

/// One failing check per invalid port with its fix. No other check runs then: they
/// would probe (and --fix start) the wrong ports.
fn config_problems(problems: &[PortError]) -> Vec<Check> {
    let check = |p: &PortError| {
        let name = &p.name;
        let in_project_file = Path::new(&p.source).file_name().is_some_and(|f| f == ".sonarless.env");
        let fix = if p.source == "env" {
            format!("unset {name} in your environment or set it to a port 1-65535")
        } else if in_project_file {
            format!(
                "remove {name} from {} (a machine-wide setting; set it in config.env)",
                p.source
            )
        } else {
            format!("sonarless-mcp config set {name} <port 1-65535>")
        };
        Check::fail(
            format!("config.{name}"),
            format!("{p}; the other checks run once it is fixed"),
            fix,
        )
    };
    problems.iter().map(check).collect()
}

// --- repairs ---

/// A safe local repair --fix may apply: it writes client entries, skill copies or
/// the login service, or starts something; it never deletes containers, volumes or
/// data.
#[derive(Clone, Debug, PartialEq)]
enum Repair {
    StartServer,
    StartGateway,
    InstallAutostart,
    NewToken,
    Skills {
        stale: bool,
        /// Skills directories without a copy.
        missing: Vec<PathBuf>,
    },
    Register {
        client: Client,
        stdio: bool,
    },
}

const NO_STALE_COPY_LEFT: &str = "some copies could not be rewritten; see sonarless-mcp skill list";

impl Repair {
    fn what(&self) -> String {
        match self {
            Self::StartServer => "start the SonarQube server".into(),
            Self::StartGateway => "start the gateway".into(),
            Self::InstallAutostart => "install the gateway's login service".into(),
            Self::NewToken => "create a new local SonarQube token".into(),
            Self::Skills { stale, missing } => {
                let mut whats = vec![];
                if *stale {
                    whats.push("update the stale skill copies".to_owned());
                }
                if !missing.is_empty() {
                    whats.push(format!("install the skill into {}", paths(missing)));
                }
                whats.join("; ")
            }
            Self::Register { client, .. } => format!("register sonarless-mcp in {}", client.label()),
        }
    }

    fn run(&self, m: &Machine) -> Result<()> {
        let cfg = &m.probes.e.cfg;
        let exe = m.probes.exe.as_str();
        match self {
            Self::StartServer => m.probes.e.server.ensure(),
            Self::StartGateway => start_gateway(cfg, Duration::from_secs(5)),
            Self::InstallAutostart => autostart::install(&m.clients, exe, &gateway_log(cfg), &gateway_env()).map(drop),
            Self::NewToken => m.probes.e.server.token().map(drop),
            Self::Skills { stale, missing } => {
                let synced = if *stale { m.sync_skills() } else { Ok(()) };
                let installed = m.install_skills(missing);
                let errors: Vec<_> = [synced, installed]
                    .into_iter()
                    .filter_map(|r| Some(format!("{:#}", r.err()?)))
                    .collect();
                if errors.is_empty() {
                    Ok(())
                } else {
                    bail!(errors.join("\n"))
                }
            }
            Self::Register { client, stdio } => {
                let token = cfg.gateway_token()?;
                let options = SetupOptions {
                    exe,
                    direct: &gateway_direct(cfg, exe),
                    env_token: env_var(config::GATEWAY_TOKEN_ENV).as_deref() == Some(&token),
                    stdio: *stdio,
                    gateway_env: &gateway_env(),
                    log_file: &gateway_log(cfg),
                };
                let (outcomes, _) = clients::setup(&m.clients, &[*client], &options);
                outcomes.into_iter().try_for_each(|o| o.name.map(drop))
            }
        }
    }
}

fn paths(list: &[PathBuf]) -> String {
    let shown: Vec<_> = list.iter().map(|p| p.display().to_string()).collect();
    shown.join(", ")
}

/// Asks a y/N question. Without a terminal it needs `yes`, so a script never hangs
/// on (or skips past) it.
pub fn confirm(input: &mut dyn BufRead, out: &mut dyn Write, question: &str, yes: bool, tty: bool) -> Result<bool> {
    if yes {
        return Ok(true);
    }
    if !tty {
        bail!("no terminal to answer y/N; re-run with --yes");
    }
    write!(out, "{question} [y/N] ")?;
    out.flush()?;
    let mut line = String::new();
    input.read_line(&mut line)?;
    Ok(["y", "yes"].contains(&line.trim().to_lowercase().as_str()))
}

struct Options {
    json: bool,
    fix: bool,
    yes: bool,
    /// Whether a person can answer the question.
    tty: bool,
}

// --- what the checks look at ---

type Docker = Box<dyn Fn(Duration, &[&str]) -> Result<String> + Sync>;
type Latest = fn(Duration) -> Result<Release, update::Error>;

/// What the checks look at; tests replace parts of it.
struct Machine<'a> {
    probes: Probes<'a>,
    /// Stays on one thread.
    clients: clients::Env,
}

/// What the checks that wait for something look at, from threads of their own.
struct Probes<'a> {
    e: &'a Env,
    version: &'a str,
    /// The running binary, symlinks resolved.
    exe: String,
    /// PATH
    path: OsString,
    goos: &'static str,
    /// Asks GitHub for the newest release (--check-latest); none reads only the
    /// cached release check.
    latest: Option<Latest>,
    /// Whether something accepts connections on 127.0.0.1:port.
    listening: Box<dyn Fn(u16) -> bool + Sync>,
    /// Runs docker; none without its CLI.
    docker: Option<Docker>,
    /// Set by `collect`.
    until: Instant,
}

fn listening(port: u16) -> bool {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    TcpStream::connect_timeout(&address, Duration::from_millis(300)).is_ok()
}

/// What the docker side found.
#[derive(Default)]
struct DockerSide {
    docker: Vec<Check>,
    containers: Vec<Check>,
    token: Vec<Check>,
    engine: Vec<Check>,
    server_runs: bool,
    mcp_runs: bool,
}

/// A container as `docker inspect` shows it.
struct Container {
    status: String,
    image: String,
}

impl Container {
    fn running(&self) -> bool {
        self.status == "running"
    }
}

impl<'a> Machine<'a> {
    /// This binary, PATH, the clients installed here and `e`'s project.
    fn real(e: &'a Env, check_latest: bool) -> Result<Self> {
        let clients = clients::Env::real();
        let docker: Docker = Box::new(docker::run_within);
        let latest: Latest = |limit| update::Client::new(Http::within(limit)).latest();
        Ok(Self {
            probes: Probes {
                e,
                version: crate::version(),
                exe: client_exe()?,
                path: std::env::var_os("PATH").unwrap_or_default(),
                goos: clients.goos,
                latest: check_latest.then_some(latest),
                listening: Box::new(listening),
                docker: files::look_path("docker").map(|_| docker),
                until: Instant::now(),
            },
            clients,
        })
    }

    fn doctor(mut self, o: &Options, input: &mut dyn BufRead, out: &mut dyn Write, err: &mut dyn Write) -> Result<()> {
        let mut report = self.collect();
        if o.fix {
            // The question and its outcome go to stderr with --json: stdout is the report.
            let w: &mut dyn Write = if o.json { &mut *err } else { &mut *out };
            if self.repair(&report, o, input, w)? {
                report = self.collect();
            }
        }
        report.show(out, o.json)
    }

    /// Offers and applies the repairs; whether any was tried.
    fn repair(&self, report: &Report, o: &Options, input: &mut dyn BufRead, w: &mut dyn Write) -> Result<bool> {
        let of = |c: &'_ Check| Some((c.id.clone(), c.repair.clone()?));
        let repairs: Vec<_> = report.checks.iter().filter_map(of).collect();
        if repairs.is_empty() {
            writeln!(w, "Nothing --fix can repair; the fixes below are for you to run.")?;
            return Ok(false);
        }
        writeln!(w, "doctor --fix would:")?;
        for (id, repair) in &repairs {
            writeln!(w, "  - {} ({id})", repair.what())?;
        }
        if !confirm(input, w, "Apply these repairs?", o.yes, o.tty)? {
            writeln!(w, "Nothing changed.")?;
            return Ok(false);
        }
        for (_, repair) in &repairs {
            match repair.run(self) {
                Ok(()) => writeln!(w, "  ✓ {}", repair.what())?,
                Err(e) => writeln!(w, "  ✗ {}: {e:#}", repair.what())?,
            }
        }
        writeln!(w)?;
        Ok(true)
    }

    /// Runs every check, those that wait for something at once. The order of the
    /// result is fixed.
    fn collect(&mut self) -> Report {
        self.probes.until = Instant::now() + TOTAL_LIMIT;
        let p = &self.probes;
        let checks = thread::scope(|s| {
            let docker = s.spawn(|| p.docker_side());
            let version = s.spawn(|| p.check_version());
            let gateway = s.spawn(|| Gateway::find(&p.e.cfg));
            let bridges = s.spawn(|| p.check_bridges());
            let remotes = s.spawn(|| p.check_remotes());
            let direct = self.direct_clients();
            let autostart = self.check_autostart(&direct);
            let skill = self.check_skill();
            let entries = self.check_clients();

            let done = "a check does not panic";
            let docker = docker.join().expect(done);
            let gateway = gateway.join().expect(done);
            let ports = p.check_ports(&docker, &gateway);
            [
                vec![p.check_binary()],
                version.join().expect(done),
                docker.docker,
                docker.containers,
                ports,
                vec![p.check_gateway(&gateway, &direct), autostart],
                vec![bridges.join().expect(done)],
                docker.token,
                remotes.join().expect(done),
                docker.engine,
                vec![skill],
                entries,
                vec![self.check_project()],
                p.check_project_config().into_iter().collect(),
            ]
        });
        Report::new(p.version, checks.into_iter().flatten().collect())
    }
}

// --- binary and version ---

/// `path` with symlinks resolved, if it exists.
fn resolved(path: &Path) -> String {
    let path = path.canonicalize().unwrap_or_else(|_| path.into());
    let path = path.to_string_lossy();
    path.strip_prefix(r"\\?\").unwrap_or(&path).into()
}

/// "2026-12-24", in local time; Go's zero time when there is none.
fn day(t: Option<SystemTime>) -> String {
    t.map_or_else(|| "0001-01-01".into(), |t| update::local_time(t, "%Y-%m-%d"))
}

impl Probes<'_> {
    /// Every sonarless-mcp binary on PATH, symlinks resolved, in the order a shell
    /// finds them.
    fn copies_on_path(&self) -> Vec<String> {
        let name = if self.goos == "windows" {
            "sonarless-mcp.exe"
        } else {
            "sonarless-mcp"
        };
        let mut out = vec![];
        for dir in std::env::split_paths(&self.path).filter(|d| !d.as_os_str().is_empty()) {
            let file = dir.join(name);
            if file.metadata().is_ok_and(|m| !m.is_dir()) {
                let file = resolved(&file);
                if !out.contains(&file) {
                    out.push(file);
                }
            }
        }
        out
    }

    fn check_binary(&self) -> Check {
        let id = "binary";
        let (exe, copies) = (&self.exe, self.copies_on_path());
        match copies.as_slice() {
            [] => Check::warn(
                id,
                format!("running {exe}; no sonarless-mcp on PATH"),
                format!(
                    "add {} to PATH (docs/install.md#path), then open a new terminal",
                    Path::new(exe).parent().unwrap_or(Path::new("")).display()
                ),
            ),
            [first, ..] if first != exe => Check::warn(
                id,
                format!("this is {exe}, but PATH runs {first}"),
                format!(
                    "keep one install: delete the copies you don't use ({})",
                    copies.join(", ")
                ),
            ),
            [_] => Check::pass(id, format!("{exe} (the only copy on PATH)")),
            [_, others @ ..] => Check::warn(
                id,
                format!("{} installs on PATH; {exe} runs", copies.len()),
                format!("delete the other copies: {}", others.join(", ")),
            ),
        }
    }

    fn check_version(&self) -> Vec<Check> {
        let (cfg, version) = (&self.e.cfg, self.version);
        if !update::is_release_build(version) {
            return vec![
                Check::pass(
                    "version",
                    format!("development build {version}; not compared with releases"),
                ),
                Check::pass("auto-upgrade", "off for development builds"),
            ];
        }
        let path = update::state_path(&cfg.cache_dir);
        let mut failed = None;
        if let Some(latest) = self.latest {
            match latest(self.limit(PROBE_LIMIT)) {
                Ok(rel) => update::update_state(&path, |s| s.record_check(Some(&rel), SystemTime::now())),
                Err(e) => {
                    failed = Some(Check::warn(
                        "version",
                        format!("{version}; the release check failed: {e}"),
                        "check the network and run `sonarless-mcp upgrade --check`",
                    ));
                }
            }
        }
        let s = update::read_state(&path);
        let checked = day(s.checked_at);
        let current = failed.unwrap_or_else(|| {
            if s.latest_version.is_empty() {
                let hint = "no release check cached yet (`sonarless-mcp doctor --check-latest` asks GitHub)";
                Check::pass("version", format!("{version}; {hint}"))
            } else if update::newer(&s.latest_version, version) {
                let summary = format!("{version}; {} is out (checked {checked})", s.latest_version);
                Check::warn("version", summary, "sonarless-mcp upgrade")
            } else {
                Check::pass(
                    "version",
                    format!("{version} is the latest release (checked {checked})"),
                )
            }
        });
        let log = cfg.cache_dir.join("update.log");
        let (id, log, a) = ("auto-upgrade", log.display(), s.auto);
        let auto = if !cfg.bool(config::AUTO_UPDATE) {
            Check::pass(id, format!("off ({}=false)", config::AUTO_UPDATE))
        } else if !a.error.is_empty() {
            Check::warn(
                id,
                format!(
                    "the background upgrade to {} failed {} time(s), last on {}: {} (log {log})",
                    a.failed_version,
                    a.failures,
                    day(a.failed_at),
                    a.error
                ),
                "sonarless-mcp upgrade (prints why it fails)",
            )
        } else if !a.to.is_empty() {
            Check::pass(
                id,
                format!(
                    "on; last upgraded {} → {} on {} (log {log})",
                    a.from,
                    a.to,
                    day(a.upgraded_at)
                ),
            )
        } else {
            Check::pass(id, format!("on (log {log})"))
        };
        vec![current, auto]
    }

    /// `limit`, but not past the end of the whole run.
    fn limit(&self, limit: Duration) -> Duration {
        let left = self.until.saturating_duration_since(Instant::now());
        limit.min(left).max(Duration::from_millis(1))
    }
}

// --- docker, containers and ports ---

/// The share of a container's memory limit that warns.
const MEMORY_NEAR_LIMIT: f64 = 90.0;

struct Memory {
    used: String,
    limit: String,
    percent: f64,
}

impl Probes<'_> {
    fn docker(&self, limit: Duration, args: &[&str]) -> Result<String> {
        let run = self.docker.as_ref().context("docker CLI not found")?;
        run(self.limit(limit), args)
    }

    /// Docker first: the other checks here need it.
    fn docker_side(&self) -> DockerSide {
        let cfg = &self.e.cfg;
        let docker = match self.check_docker() {
            Ok(check) => check,
            Err(check) => {
                return DockerSide {
                    docker: vec![check],
                    token: vec![Check::pass("token", "not checked: docker is not available")],
                    engine: vec![self.check_engine(false)],
                    ..DockerSide::default()
                };
            }
        };
        let (server_name, mcp_name) = (cfg.server_container(), cfg.mcp_container());
        let (server, mcp) = thread::scope(|s| {
            let mcp = s.spawn(|| self.inspect(&mcp_name));
            (self.inspect(&server_name), mcp.join().ok().flatten())
        });
        let runs = |c: &Option<Container>| c.as_ref().is_some_and(Container::running);
        let (server_runs, mcp_runs) = (runs(&server), runs(&mcp));
        let mut roles = vec![("container.server", &server_name, server)];
        if !cfg.native() || mcp.is_some() {
            roles.push(("container.mcp", &mcp_name, mcp));
        }
        thread::scope(|s| {
            let token = s.spawn(|| self.check_token(server_runs));
            let engine = s.spawn(|| self.check_engine(true));
            DockerSide {
                docker: vec![docker],
                containers: self.check_containers(&roles),
                token: token.join().into_iter().collect(),
                engine: engine.join().into_iter().collect(),
                server_runs,
                mcp_runs,
            }
        })
    }

    /// The docker check; an error when docker cannot be used.
    fn check_docker(&self) -> Result<Check, Check> {
        let id = "docker";
        let linux = self.goos == "linux";
        if self.docker.is_none() {
            return Err(Check::fail(
                id,
                "docker CLI not found on PATH",
                "install Docker Desktop (macOS, Windows) or Docker Engine (Linux): https://docs.docker.com/get-docker/",
            ));
        }
        let version = self.docker(Duration::from_secs(5), &["version", "--format", "{{.Server.Version}}"]);
        let e = match version {
            Ok(v) => return Ok(Check::pass(id, format!("daemon {v} reachable"))),
            Err(e) => format!("{e:#}"),
        };
        Err(if e.to_lowercase().contains("permission denied") {
            let fix = if linux {
                "sudo usermod -aG docker \"$USER\", then log out and back in"
            } else {
                "give your user access to the docker socket"
            };
            Check::fail(id, "docker daemon: permission denied", fix)
        } else {
            let fix = if linux {
                "sudo systemctl start docker (or start Docker Desktop)"
            } else {
                "start Docker Desktop"
            };
            Check::fail(id, format!("docker daemon not reachable: {e}"), fix)
        })
    }

    fn inspect(&self, name: &str) -> Option<Container> {
        let out = self.docker(TOTAL_LIMIT, &["container", "inspect", name]).ok()?;
        let all: serde_json::Value = serde_json::from_str(&out).ok()?;
        let text = |v: &serde_json::Value| v.as_str().unwrap_or_default().to_owned();
        let c = all.get(0)?;
        Some(Container {
            status: text(&c["State"]["Status"]),
            image: text(&c["Config"]["Image"]),
        })
    }

    fn check_containers(&self, roles: &[(&str, &String, Option<Container>)]) -> Vec<Check> {
        let running = roles
            .iter()
            .filter(|(.., c)| c.as_ref().is_some_and(Container::running));
        let memory = self.memory(&running.map(|(_, name, _)| name.as_str()).collect::<Vec<_>>());
        let check = |(id, name, c): &(&str, &String, Option<Container>)| {
            let Some(Container { status, image }) = c else {
                return Check::pass(*id, format!("{name} not created yet (created on first use)"));
            };
            match status.as_str() {
                "running" => {
                    let mut summary = format!("{name} running ({image})");
                    let Some(m) = memory.get(name.as_str()) else {
                        return Check::pass(*id, summary);
                    };
                    summary += &format!("; memory {} of {} ({:.0}%)", m.used, m.limit, m.percent);
                    if m.percent < MEMORY_NEAR_LIMIT {
                        return Check::pass(*id, summary);
                    }
                    Check::warn(
                        *id,
                        summary + ": near its limit",
                        "give Docker more memory (Docker Desktop: Settings → Resources), or lower SONARLESS_WEB_HEAP / SONARLESS_CE_HEAP / SONARLESS_SEARCH_HEAP",
                    )
                }
                "exited" | "created" => Check::pass(*id, format!("{name} stopped ({image}); starts on next use")),
                _ => {
                    let summary = format!("{name} is {status} ({image})");
                    let check = Check::fail(*id, summary, "sonarless-mcp stop, then sonarless-mcp start");
                    if *id == "container.server" {
                        check.repaired_by(Repair::StartServer)
                    } else {
                        check
                    }
                }
            }
        };
        roles.iter().map(check).collect()
    }

    /// Each running container's memory, its limit and the share of it in use.
    fn memory(&self, names: &[&str]) -> BTreeMap<String, Memory> {
        if names.is_empty() {
            return BTreeMap::new();
        }
        let mut args = vec![
            "stats",
            "--no-stream",
            "--format",
            "{{.Name}}\t{{.MemUsage}}\t{{.MemPerc}}",
        ];
        args.extend(names);
        let read = |line: &str| {
            let mut fields = line.trim().split('\t');
            let (name, usage) = (fields.next()?, fields.next()?);
            let (used, limit) = usage.split_once('/').unwrap_or((usage, ""));
            let percent = fields.next().unwrap_or_default().trim().trim_end_matches('%');
            let memory = Memory {
                used: used.trim().into(),
                limit: limit.trim().into(),
                percent: percent.parse().unwrap_or(0.0),
            };
            Some((name.to_owned(), memory))
        };
        let out = self.docker(TOTAL_LIMIT, &args).unwrap_or_default();
        out.lines().filter_map(read).collect()
    }

    fn check_ports(&self, docker: &DockerSide, gateway: &Gateway) -> Vec<Check> {
        let cfg = &self.e.cfg;
        let mut ports = vec![(
            "port.server",
            config::SERVER_PORT,
            "the SonarQube server",
            docker.server_runs,
        )];
        if !cfg.native() {
            ports.push(("port.mcp", config::MCP_PORT, "the MCP server", docker.mcp_runs));
        }
        ports.push(("port.gateway", config::GATEWAY_PORT, "the gateway", gateway.running));
        let check = |(id, key, owner, owned)| {
            let port = cfg.port(key);
            if !(self.listening)(port) {
                Check::pass(id, format!("127.0.0.1:{port} free for {owner}"))
            } else if owned {
                Check::pass(id, format!("127.0.0.1:{port} used by {owner}"))
            } else {
                Check::fail(
                    id,
                    format!("127.0.0.1:{port} ({key}) is taken by another program"),
                    format!("sonarless-mcp config set {key} <free port>"),
                )
            }
        };
        ports.into_iter().map(check).collect()
    }
}

// --- gateway, login service and bridges ---

/// The gateway on this machine: it answers on its port, or its recorded pid still
/// runs `serve`.
#[derive(Default)]
struct Gateway {
    running: bool,
    pid: u32,
    version: String,
}

fn get_within_a_second(url: &str, token: &str) -> Option<Vec<u8>> {
    let mut request = http::within(url, Duration::from_secs(1)).get(url);
    if !token.is_empty() {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    let mut answer = request.call().ok().filter(|r| r.status() == 200)?;
    answer.body_mut().with_config().limit(1 << 20).read_to_vec().ok()
}

impl Gateway {
    fn alive(cfg: &Config) -> bool {
        get_within_a_second(&cfg.gateway_health_url(), "").is_some()
    }

    /// Never starts anything, nor creates the token.
    fn find(cfg: &Config) -> Self {
        #[derive(Deserialize)]
        struct Record {
            pid: u32,
            #[serde(default)]
            exe: String,
        }
        #[derive(Deserialize)]
        struct Answer {
            #[serde(default)]
            pid: u32,
            #[serde(default)]
            version: String,
        }
        let token = fs::read_to_string(cfg.gateway_token_file()).unwrap_or_default();
        let url = format!("http://127.0.0.1:{}/status", cfg.port(config::GATEWAY_PORT));
        let answer = Some(token.trim())
            .filter(|t| !t.is_empty())
            .and_then(|t| serde_json::from_slice::<Answer>(&get_within_a_second(&url, t)?).ok());
        if let Some(Answer { pid, version }) = answer {
            return Self {
                running: true,
                pid,
                version,
            };
        }
        let record = fs::read(cfg.cache_dir.join("gateway.pid")).unwrap_or_default();
        let recorded = serde_json::from_slice::<Record>(&record)
            .ok()
            .filter(|r| r.pid > 0)
            .filter(|r| procs::command_line(r.pid).is_some_and(|line| procs::same_program(&line, &r.exe, "serve")));
        Self {
            running: recorded.is_some() || Self::alive(cfg),
            pid: recorded.map_or(0, |r| r.pid),
            version: String::new(),
        }
    }
}

/// Starts the gateway in the background unless one answers, and waits until it does.
fn start_gateway(cfg: &Config, wait: Duration) -> Result<()> {
    if Gateway::alive(cfg) {
        return Ok(());
    }
    spawn::detached(cfg, "gateway.log", &["serve"])?;
    let deadline = Instant::now() + wait;
    while !Gateway::alive(cfg) {
        if Instant::now() > deadline {
            bail!(
                "gateway not answering on {} after {}; see {}",
                cfg.gateway_url(),
                crate::gofmt::duration(wait),
                gateway_log(cfg).display()
            );
        }
        thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

fn labels(list: &[Client]) -> String {
    list.iter().map(|c| c.label()).collect::<Vec<_>>().join(", ")
}

/// The verb for a subject of `n` clients.
fn verb<'a>(n: usize, one: &'a str, many: &'a str) -> &'a str {
    if n == 1 { one } else { many }
}

impl Probes<'_> {
    fn check_gateway(&self, g: &Gateway, direct: &[Client]) -> Check {
        let (id, port) = ("gateway", self.e.cfg.port(config::GATEWAY_PORT));
        if g.running && !g.version.is_empty() && g.version != self.version {
            return Check::warn(
                id,
                format!(
                    "running on port {port} but it is sonarless-mcp {}, this is {}",
                    g.version, self.version
                ),
                "sonarless-mcp stop --all, then sonarless-mcp ensure (a login service restarts it by itself)",
            );
        }
        if g.running {
            let version = if g.version.is_empty() { "-" } else { &g.version };
            return Check::pass(id, format!("running on port {port} (pid {}, {version})", g.pid));
        }
        if direct.is_empty() {
            return Check::pass(id, "not running (no client connects to it directly)");
        }
        let connect = verb(direct.len(), "connects", "connect");
        let summary = format!("not running; {} {connect} to it", labels(direct));
        Check::warn(id, summary, "sonarless-mcp ensure").repaired_by(Repair::StartGateway)
    }

    fn check_bridges(&self) -> Check {
        let id = "bridges";
        let running = procs::running(&self.e.cfg, &[procs::KIND_SHIM]);
        if running.is_empty() {
            return Check::pass(id, "no stdio bridges running");
        }
        let changed = fs::metadata(&self.exe).and_then(|m| m.modified()).ok();
        let is_stale = |p: &&procs::Proc| {
            !Path::new(&p.exe).exists() || resolved(Path::new(&p.exe)) != self.exe || changed > p.started
        };
        let stale: Vec<_> = running
            .iter()
            .filter(is_stale)
            .map(|p| format!("pid {}", p.pid))
            .collect();
        if stale.is_empty() {
            return Check::pass(id, format!("{} stdio bridge(s), all on this binary", running.len()));
        }
        Check::warn(
            id,
            format!(
                "{} of {} stdio bridge(s) run an older sonarless-mcp binary ({})",
                stale.len(),
                running.len(),
                first_few(&stale)
            ),
            "restart the AI clients that use the stdio bridge",
        )
    }
}

/// The first five; the rest are counted.
fn first_few(items: &[String]) -> String {
    const MOST: usize = 5;
    let mut shown = items[..items.len().min(MOST)].join(", ");
    if items.len() > MOST {
        shown += &format!(", +{} more", items.len() - MOST);
    }
    shown
}

/// Whether a login service file sets another sonarless-mcp config than this
/// process has: what decides which config, containers and gateway it uses.
fn other_config(goos: &str, file: &str) -> bool {
    let recorded = service_env(goos, file);
    [
        "SONARLESS_HOME",
        "XDG_CONFIG_HOME",
        "XDG_CACHE_HOME",
        "SONARLESS_INSTANCE",
    ]
    .iter()
    .any(|name| recorded.get(*name).map_or("", String::as_str) != env_var(name).unwrap_or_default())
}

/// The environment a login service file sets.
fn service_env(goos: &str, file: &str) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    if goos == "linux" {
        // Environment="K=V", quoted as systemd reads it.
        for line in file.lines() {
            let Some(quoted) = line.trim().strip_prefix("Environment=") else {
                continue;
            };
            let quoted = quoted.strip_prefix('"').unwrap_or(quoted);
            let quoted = quoted.strip_suffix('"').unwrap_or(quoted);
            let mut value = String::new();
            let mut chars = quoted.chars().peekable();
            while let Some(c) = chars.next() {
                let escapes = |next: &char| matches!((c, next), ('\\', '\\' | '"') | ('%', '%'));
                value.push(chars.next_if(escapes).unwrap_or(c));
            }
            if let Some((k, v)) = value.split_once('=') {
                env.insert(k.into(), v.into());
            }
        }
    } else if goos == "darwin" {
        let vars = file
            .split_once("<key>EnvironmentVariables</key>")
            .map_or("", |(_, vars)| vars);
        let plain = |s: &str| {
            let s = s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"");
            s.replace("&amp;", "&")
        };
        for entry in vars.split("<key>").skip(1) {
            let value = |e: &str| Some(e.split_once("</key><string>")?.1.split_once("</string>")?.0.to_owned());
            if let (Some((key, _)), Some(value)) = (entry.split_once("</key>"), value(entry)) {
                env.insert(plain(key), plain(&value));
            }
        }
    }
    env
}

impl Machine<'_> {
    /// The clients whose entry connects to the gateway over HTTP (not the stdio
    /// bridge).
    fn direct_clients(&self) -> Vec<Client> {
        let url = self.probes.e.cfg.gateway_url();
        let direct = |c: &Client| c.entry(&self.clients).is_some_and(|entry| entry.contains(&url));
        Client::ALL.into_iter().filter(direct).collect()
    }

    fn check_autostart(&self, direct: &[Client]) -> Check {
        let id = "gateway.autostart";
        let env = &self.clients;
        if !autostart::supported(env) {
            return Check::pass(id, "no login service on this system");
        }
        if let Some(file) = autostart::installed(env) {
            let text = fs::read(&file).unwrap_or_default();
            let text = String::from_utf8_lossy(&text);
            let file = file.display();
            if other_config(env.goos, &text) {
                return Check::pass(id, format!("{file} runs another sonarless-mcp config; left alone"));
            }
            if text.contains(&self.probes.exe) {
                return Check::pass(id, format!("installed: {file}"));
            }
            return Check::warn(
                id,
                format!("{file} starts another sonarless-mcp binary"),
                "sonarless-mcp setup (installs it again for this binary)",
            )
            .repaired_by(Repair::InstallAutostart);
        }
        let needs_it = |c: &Client| c.needs() != Needs::Hook;
        let needing: Vec<_> = direct.iter().copied().filter(needs_it).collect();
        if needing.is_empty() {
            return Check::pass(id, "not installed (no client needs it)");
        }
        let need = verb(needing.len(), "needs", "need");
        let summary = format!(
            "not installed; {} {need} the gateway running at login",
            labels(&needing)
        );
        Check::warn(id, summary, "sonarless-mcp setup").repaired_by(Repair::InstallAutostart)
    }
}

// --- tokens, remotes and engine ---

impl Probes<'_> {
    fn check_token(&self, server_runs: bool) -> Check {
        let id = "token";
        if !server_runs {
            return Check::pass(id, "server not running; the token is checked when it starts");
        }
        let Some(token) = self.e.server.stored_token() else {
            let fix = "sonarless-mcp doctor --fix (or any tool call creates one)";
            return Check::warn(id, "no local token yet", fix).repaired_by(Repair::NewToken);
        };
        let url = self.e.cfg.server_url();
        match self.accepts(&url, &token) {
            Ok(true) => Check::pass(id, "the local server accepts the stored token"),
            Ok(false) => Check::warn(
                id,
                "the local server rejects the stored token",
                "sonarless-mcp doctor --fix (or any tool call makes a new one)",
            )
            .repaired_by(Repair::NewToken),
            Err(e) => Check::warn(
                id,
                format!("server running but not answering on {url}: {e:#}"),
                "wait for it to finish starting; sonarless-mcp status",
            ),
        }
    }

    fn accepts(&self, url: &str, token: &str) -> Result<bool> {
        crate::sonar::Client::within(url, token, "", self.limit(PROBE_LIMIT)).check_auth()
    }

    fn check_remotes(&self) -> Vec<Check> {
        let remotes = match remote::load(&self.e.cfg) {
            Ok(remotes) => remotes,
            Err(e) => {
                let summary = format!("remotes.json unreadable: {e:#}");
                return vec![Check::fail("remotes", summary, "sonarless-mcp remote list")];
            }
        };
        if remotes.is_empty() {
            return vec![Check::pass("remotes", "none configured")];
        }
        thread::scope(|s| {
            let checks: Vec<_> = remotes.iter().map(|r| s.spawn(|| self.check_remote(r))).collect();
            checks.into_iter().filter_map(|c| c.join().ok()).collect()
        })
    }

    fn check_remote(&self, Remote { name, url, .. }: &Remote) -> Check {
        let id = format!("remote.{name}");
        let new_token = format!("sonarless-mcp remote update {name} --token");
        let token = remote::token(&self.e.cfg, name).unwrap_or_default();
        if token.is_empty() {
            return Check::fail(id, format!("{name}: no token stored"), new_token);
        }
        match self.accepts(url, &token) {
            Ok(true) => Check::pass(id, format!("{name} ({url}) reachable; token accepted")),
            Ok(false) => Check::fail(id, format!("{name} ({url}) rejects the stored token"), new_token),
            Err(e) if status_of(&e).is_some() => {
                Check::warn(id, format!("{name} ({url}) answered {e}"), "sonarless-mcp remote list")
            }
            Err(_) => Check::warn(
                id,
                format!("{name} ({url}) unreachable right now (VPN or network down?)"),
                "connect to the VPN or network; the local server keeps working",
            ),
        }
    }

    fn check_engine(&self, docker_ok: bool) -> Check {
        let (id, cfg) = ("engine", &self.e.cfg);
        if cfg.native() {
            return Check::pass(
                id,
                "native: sonarless-mcp answers the SonarQube tools, no MCP container",
            );
        }
        let java = match cfg.engine_reason() {
            Some(why) => format!("java ({why}; the sonarqube-mcp container)"),
            None => "java (the sonarqube-mcp container)".into(),
        };
        if !docker_ok {
            return Check::pass(id, java);
        }
        let archive = cds::status(cfg);
        if archive.state == cds::FAILED {
            return Check::warn(
                id,
                format!(
                    "java; the MCP class-data archive failed: {} (the MCP server starts slower)",
                    archive.detail
                ),
                "sonarless-mcp appcds rebuild",
            );
        }
        Check::pass(id, format!("{java}; class-data archive {archive}"))
    }
}

// --- skill, clients and project ---

impl Machine<'_> {
    fn check_skill(&self) -> Check {
        let id = "skill";
        let (env, version) = (&self.clients, self.probes.version);
        if !update::is_release(version) {
            return Check::pass(id, "development build: skill copies not compared");
        }
        let registry = match Registry::open(env) {
            Ok(registry) => registry,
            Err(e) => {
                let summary = format!("skill registry unreadable: {e:#}");
                return Check::warn(id, summary, "sonarless-mcp skill list");
            }
        };
        let mut copies = registry.copies(env, version);
        copies.retain(|c| c.state == skill::State::Stale);
        let (stale, in_repositories): (Vec<_>, Vec<_>) = copies.into_iter().partition(|c| c.managed);
        let mut missing: Vec<PathBuf> = vec![]; // skills directories of detected clients without a copy
        for client in Client::ALL.into_iter().filter(|c| c.detected(env)) {
            let dir = client.skill_dir(env);
            if !missing.contains(&dir) && skill::inspect(env, &dir, version).state == skill::State::Missing {
                missing.push(dir);
            }
        }
        let (mut problems, mut fixes) = (vec![], vec![]);
        if !stale.is_empty() {
            let list: Vec<_> = stale.iter().map(|c| c.path.clone()).collect();
            problems.push(format!("{} stale cop(ies): {}", stale.len(), paths(&list)));
            fixes.push("sonarless-mcp skill sync".to_owned());
        }
        if !missing.is_empty() {
            problems.push(format!("no copy in {}", paths(&missing)));
            fixes.push("sonarless-mcp skill install".into());
        }
        for copy in &in_repositories {
            problems.push(format!("stale repository copy in {}", copy.dir.display()));
            fixes.push(format!("sonarless-mcp skill install --dir {}", copy.dir.display()));
        }
        if problems.is_empty() {
            let summary = format!("every copy is at {version} (sonarless-mcp skill list shows them)");
            return Check::pass(id, summary);
        }
        let check = Check::warn(id, problems.join("; "), fixes.join("; "));
        let stale = !stale.is_empty();
        if stale || !missing.is_empty() {
            return check.repaired_by(Repair::Skills { stale, missing });
        }
        check
    }

    fn sync_skills(&self) -> Result<()> {
        let _lock = skill::lock(&self.clients, skill::LOCK_WAIT);
        let mut registry = Registry::open(&self.clients)?;
        let results = registry.sync(&self.clients, self.probes.version, false);
        let saved = registry.save();
        if results.iter().any(|r| r.error.is_some()) {
            bail!(NO_STALE_COPY_LEFT);
        }
        saved
    }

    fn install_skills(&self, dirs: &[PathBuf]) -> Result<()> {
        let version = self.probes.version;
        let failed: Vec<_> = dirs
            .iter()
            .filter_map(|dir| Some(format!("{:#}", skill::install_dir(dir, version).err()?)))
            .collect();
        skill::record(&self.clients, dirs, version);
        if failed.is_empty() {
            Ok(())
        } else {
            Err(anyhow!(failed.join("\n")))
        }
    }

    fn check_clients(&self) -> Vec<Check> {
        let (env, exe) = (&self.clients, &self.probes.exe);
        let gateway = self.probes.e.cfg.gateway_url();
        let check = |client: Client| {
            let entry = client.entry(env);
            if entry.is_none() && !client.detected(env) {
                return None;
            }
            let (id, label) = (format!("client.{}", client.id()), client.label());
            // A registered client keeps its transport: a stdio entry is rewritten as a
            // stdio entry, never switched to direct HTTP behind the user's back.
            let stdio = entry.as_ref().is_some_and(|e| !e.contains(&gateway));
            let register = |summary: String| {
                let flag = if stdio { " --stdio" } else { "" };
                let fix = format!(
                    "sonarless-mcp setup --clients {}{flag}, then restart {label}",
                    client.id()
                );
                Check::warn(id.clone(), summary, fix).repaired_by(Repair::Register { client, stdio })
            };
            let Some(entry) = entry else {
                return Some(register(format!(
                    "{label} is installed but sonarless-mcp is not registered in it"
                )));
            };
            let binaries = entry_binaries(&entry);
            if let Some(first) = binaries.first()
                && !binaries.iter().any(|b| resolved(Path::new(b)) == *exe)
            {
                return Some(register(format!("{label}'s entry runs {first}, not {exe}")));
            }
            let how = if stdio {
                "stdio bridge"
            } else {
                "direct HTTP to the gateway"
            };
            Some(Check::pass(
                id,
                format!("{label}: registered ({how}) in {}", client.location(env)),
            ))
        };
        Client::ALL.into_iter().filter_map(check).collect()
    }

    fn check_project(&self) -> Check {
        let (id, p) = ("project", &self.probes.e.project);
        if p.root.as_os_str().is_empty() {
            return Check::pass(id, "no workspace");
        }
        let summary = format!(
            "{}: key {} (from {}), scanner {}",
            p.root.display(),
            p.key,
            p.key_source,
            p.build.name()
        );
        let home = &self.clients.home;
        if !home.as_os_str().is_empty() && clients::at(&p.root, "") == clients::at(home, "") {
            return Check::warn(
                id,
                summary + "; this is your home directory, not a project",
                "cd into the project, then sonarless-mcp project",
            );
        }
        Check::pass(id, summary)
    }
}

impl Probes<'_> {
    /// Warns about machine-wide settings (ports above all) in the project's
    /// .sonarless.env, which every command ignores.
    fn check_project_config(&self) -> Option<Check> {
        let id = "config.project";
        let root = &self.e.project.root;
        if root.as_os_str().is_empty() {
            return None;
        }
        let found = match config::project_machine_wide(root) {
            Ok(found) if found.is_empty() => return None,
            Ok(found) => found,
            Err(e) => return Some(Check::warn(id, format!("{e:#}"), "")),
        };
        let summary: Vec<_> = found.iter().map(config::MachineWide::warning).collect();
        let fix =
            |m: &config::MachineWide| format!("remove {} from {}, then {}", m.name, m.file.display(), m.set_command());
        let fixes: Vec<_> = found.iter().map(fix).collect();
        Some(Check::warn(id, summary.join("; "), fixes.join("; ")))
    }
}

/// The sonarless-mcp binaries a client entry (JSON or TOML) launches.
fn entry_binaries(entry: &str) -> Vec<String> {
    let re = |pattern| Regex::new(pattern).expect("a valid pattern");
    // The path of a URL (the gateway's is /sonarless-mcp) is not a binary.
    let entry = re(r#"[A-Za-z][A-Za-z0-9+.-]*://[^\s"']*"#).replace_all(entry, "");
    let binary = re(r#"((?:[A-Za-z]:)?(?:\\\\|\\|/)[^"'\n,\[\]=]*?sonarless-mcp(?:\.exe)?)(?:["'\s,\]]|$)"#);
    let mut out = vec![];
    for found in binary.captures_iter(&entry) {
        let path = found[1].replace(r"\\", r"\");
        if !out.contains(&path) {
            out.push(path);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::stderr_log;
    use crate::clients::tests::Home;
    use crate::mcp::Container as McpContainer;
    use crate::mcp::shim::testing::{Answer, Http};
    use crate::project::Project;
    use crate::sonar::Server;
    use std::sync::Arc;

    /// What the fake docker answers: the daemon's error (none: version 27.0), each
    /// container's state, and its "<MemUsage>\t<MemPerc>".
    #[derive(Clone, Copy, Default)]
    struct FakeDocker {
        error: Option<&'static str>,
        status: &'static [(&'static str, &'static str)],
        stats: &'static [(&'static str, &'static str)],
    }

    impl FakeDocker {
        fn run(self, args: &[&str]) -> Result<String> {
            let of = |list: &[(&str, &'static str)], name: &str| list.iter().find(|(n, _)| *n == name).map(|(_, v)| *v);
            match args {
                ["version", ..] => match self.error {
                    Some(e) => bail!("docker version: {e}"),
                    None => Ok("27.0".into()),
                },
                ["container", "inspect", name] => {
                    let status = of(self.status, name).context("No such container")?;
                    Ok(format!(
                        r#"[{{"Config":{{"Image":"img:{name}"}},"State":{{"Status":"{status}"}}}}]"#
                    ))
                }
                ["stats", _, _, _, names @ ..] => {
                    let line = |n: &&str| Some(format!("{n}\t{}", of(self.stats, n)?));
                    Ok(names.iter().filter_map(line).collect::<Vec<_>>().join("\n"))
                }
                _ => bail!("unexpected docker {args:?}"),
            }
        }
    }

    /// An isolated install: its own home, instance and ports, one sonarless-mcp
    /// binary on its PATH, no clients, nothing listening and a fake docker.
    struct Fixture {
        home: Home,
        cfg: Config,
        project: Project,
        exe: String,
        version: &'static str,
        docker: Option<FakeDocker>,
    }

    fn closed_port() -> String {
        Http::closed().rsplit(':').next().unwrap().into()
    }

    impl Fixture {
        fn new(docker: FakeDocker) -> Self {
            let mut home = Home::new("linux");
            home.env.look = Box::new(|_| None);
            let root = home.dir.path().canonicalize().unwrap();
            let mut cfg = Config::for_test(root.join("sonarless"));
            cfg.set_for_test(config::INSTANCE, "doctest");
            cfg.set_for_test(config::MCP_ENGINE, "java"); // the container checks; native has its own test
            for port in [config::SERVER_PORT, config::MCP_PORT, config::GATEWAY_PORT] {
                cfg.set_for_test(port, &closed_port());
            }
            let exe = root.join("bin/sonarless-mcp");
            fs::create_dir_all(exe.parent().unwrap()).unwrap();
            fs::write(&exe, "").unwrap();
            Self {
                home,
                cfg,
                project: Project::default(),
                exe: exe.display().to_string(),
                version: "dev",
                docker: Some(docker),
            }
        }

        /// The clients found on PATH.
        fn detect(&mut self, programs: &'static [&'static str]) {
            self.home.env.look = Box::new(|name| programs.contains(&name).then(|| Path::new("/usr/bin").join(name)));
        }

        fn with<T>(self, check: impl FnOnce(Machine) -> T) -> T {
            let cfg = Arc::new(self.cfg);
            let e = Env {
                cfg: cfg.clone(),
                project: self.project,
                server: Server {
                    cfg: cfg.clone(),
                    log: stderr_log(),
                },
                mcp: McpContainer::local(cfg, stderr_log()),
            };
            let docker = self.docker.map(|d| -> Docker { Box::new(move |_, args| d.run(args)) });
            check(Machine {
                probes: Probes {
                    e: &e,
                    version: self.version,
                    path: Path::new(&self.exe).parent().unwrap().into(),
                    exe: self.exe,
                    goos: "linux",
                    latest: None,
                    listening: Box::new(|_| false),
                    docker,
                    until: Instant::now() + TOTAL_LIMIT,
                },
                clients: self.home.env,
            })
        }

        fn report(self) -> Report {
            self.with(|mut m| m.collect())
        }

        /// What doctor prints (stdout, stderr) and its error.
        fn doctor(self, input: &str, o: Options) -> (String, String, Result<()>) {
            let (mut out, mut err) = (vec![], vec![]);
            let result = self.with(|m| m.doctor(&o, &mut input.as_bytes(), &mut out, &mut err));
            let text = |b| String::from_utf8(b).unwrap();
            (text(out), text(err), result)
        }
    }

    const PLAIN: Options = Options {
        json: false,
        fix: false,
        yes: false,
        tty: false,
    };

    #[track_caller]
    fn expect(c: &Check, status: Status, summary: &str, fix: &str) {
        assert!(
            c.status == status && c.summary.contains(summary) && c.fix.contains(fix),
            "{c:?}\nwant {status:?} with {summary:?} (fix {fix:?})"
        );
    }

    impl Report {
        #[track_caller]
        fn check(&self, id: &str) -> &Check {
            let found = self.checks.iter().find(|c| c.id == id);
            found.unwrap_or_else(|| panic!("no check {id} in {:?}", self.checks))
        }

        fn has(&self, id: &str) -> bool {
            self.checks.iter().any(|c| c.id == id)
        }
    }

    use Status::{Fail, Pass, Warn};

    #[test]
    fn without_docker_its_check_fails_and_no_container_is_checked() {
        let mut f = Fixture::new(FakeDocker::default());
        f.docker = None;
        let (out, _, result) = f.doctor("", PLAIN);
        assert_eq!(result.unwrap_err().to_string(), "doctor found failing checks");
        assert!(
            out.contains("FAIL  docker") && out.contains("fix: install Docker"),
            "{out}"
        );
        assert!(!out.contains("container.server"), "{out}");
    }

    #[test]
    fn a_docker_error_names_its_fix() {
        let with = |error| {
            Fixture::new(FakeDocker {
                error: Some(error),
                ..FakeDocker::default()
            })
        };
        let denied = with("permission denied while trying to connect to the Docker daemon socket").report();
        expect(
            denied.check("docker"),
            Fail,
            "permission denied",
            "sudo usermod -aG docker \"$USER\"",
        );
        assert_eq!(denied.overall, Fail);
        let down = with("Cannot connect to the Docker daemon").with(|mut m| {
            m.probes.goos = "darwin";
            m.collect()
        });
        expect(down.check("docker"), Fail, "not reachable", "start Docker Desktop");
    }

    #[test]
    fn containers_are_checked_by_state_and_memory() {
        let r = Fixture::new(FakeDocker {
            status: &[("doctest-server", "running"), ("doctest-mcp", "running")],
            stats: &[
                ("doctest-server", "500MiB / 2GiB\t24.41%"),
                ("doctest-mcp", "190MiB / 200MiB\t95.00%"),
            ],
            ..FakeDocker::default()
        })
        .report();
        expect(r.check("docker"), Pass, "27.0", "");
        expect(
            r.check("container.server"),
            Pass,
            "doctest-server running (img:doctest-server); memory 500MiB of 2GiB (24%)",
            "",
        );
        expect(
            r.check("container.mcp"),
            Warn,
            "near its limit",
            "give Docker more memory",
        );

        let r = Fixture::new(FakeDocker {
            status: &[("doctest-server", "exited")],
            ..FakeDocker::default()
        })
        .report();
        expect(r.check("container.server"), Pass, "starts on next use", "");
        expect(r.check("container.mcp"), Pass, "not created yet", "");

        let r = Fixture::new(FakeDocker {
            status: &[("doctest-server", "dead")],
            ..FakeDocker::default()
        })
        .report();
        let c = r.check("container.server");
        expect(c, Fail, "is dead", "sonarless-mcp stop, then sonarless-mcp start");
        assert_eq!(c.repair, Some(Repair::StartServer));
    }

    #[cfg(unix)]
    #[test]
    fn other_copies_on_path_are_named_by_their_real_path() {
        Fixture::new(FakeDocker::default()).with(|mut m| {
            expect(&m.probes.check_binary(), Pass, "the only copy on PATH", "");
            let ours = PathBuf::from(&m.probes.path);
            let real = ours.parent().unwrap().join("other");
            let link = ours.parent().unwrap().join("link");
            fs::create_dir(&real).unwrap();
            fs::write(real.join("sonarless-mcp"), "").unwrap();
            std::os::unix::fs::symlink(&real, &link).unwrap();
            let other = real.join("sonarless-mcp").display().to_string();
            let mut with = |dirs: &[&Path]| {
                m.probes.path = std::env::join_paths(dirs).unwrap();
                m.probes.check_binary()
            };
            expect(
                &with(&[&ours, &link]),
                Warn,
                "2 installs on PATH",
                &format!("delete the other copies: {other}"),
            );
            expect(
                &with(&[&link, &ours]),
                Warn,
                &format!("but PATH runs {other}"),
                "keep one install",
            );
            expect(
                &with(&[Path::new("/nonexistent")]),
                Warn,
                "no sonarless-mcp on PATH",
                &format!("add {} to PATH", ours.display()),
            );
        });
    }

    #[test]
    fn the_version_is_compared_with_the_cached_release() {
        let mut f = Fixture::new(FakeDocker::default());
        f.version = "2.0.0";
        f.with(|mut m| {
            let path = update::state_path(&m.probes.e.cfg.cache_dir);
            let latest = |version: &str| {
                update::update_state(&path, |s| {
                    s.checked_at = Some(SystemTime::now());
                    s.latest_version = version.into();
                });
            };
            expect(&m.probes.check_version()[0], Pass, "no release check cached yet", "");
            latest("2.1.0");
            let [version, auto] = m.probes.check_version().try_into().unwrap();
            expect(&version, Warn, "2.1.0 is out", "sonarless-mcp upgrade");
            let log = m.probes.e.cfg.cache_dir.join("update.log").display().to_string();
            expect(&auto, Pass, &format!("on (log {log}"), "");
            latest("2.0.0");
            expect(&m.probes.check_version()[0], Pass, "2.0.0 is the latest release", "");

            // --check-latest asks and caches the answer.
            m.probes.latest = Some(|_| {
                let mut latest = Release::default();
                latest.tag = "v2.2.0".into();
                Ok(latest)
            });
            expect(
                &m.probes.check_version()[0],
                Warn,
                "2.2.0 is out",
                "sonarless-mcp upgrade",
            );
            assert_eq!(update::read_state(&path).latest_version, "2.2.0");
            m.probes.latest = Some(|_| Err(update::Error::Other("offline".into())));
            expect(
                &m.probes.check_version()[0],
                Warn,
                "the release check failed: offline",
                "upgrade --check",
            );

            update::update_state(&path, |s| {
                s.auto.failed_version = "2.1.0".into();
                s.auto.failed_at = Some(SystemTime::now());
                s.auto.error = "signature check failed".into();
                s.auto.failures = 2;
            });
            let failed = &m.probes.check_version()[1];
            expect(failed, Warn, "signature check failed", "sonarless-mcp upgrade");
            assert!(
                failed.summary.contains(&log) && failed.summary.contains("2 time(s)"),
                "{failed:?}"
            );
        });
    }

    #[test]
    fn a_port_another_program_holds_fails() {
        let f = Fixture::new(FakeDocker::default());
        let taken = f.cfg.port(config::SERVER_PORT);
        let r = f.with(|mut m| {
            m.probes.listening = Box::new(move |p| p == taken);
            m.collect()
        });
        expect(
            r.check("port.server"),
            Fail,
            "taken by another program",
            "sonarless-mcp config set SONARLESS_SERVER_PORT <free port>",
        );
        expect(r.check("port.gateway"), Pass, "free for the gateway", "");

        let f = Fixture::new(FakeDocker {
            status: &[("doctest-server", "running")],
            ..FakeDocker::default()
        });
        let r = f.with(|mut m| {
            m.probes.listening = Box::new(|_| true);
            m.collect()
        });
        expect(r.check("port.server"), Pass, "used by the SonarQube server", "");
        expect(
            r.check("port.mcp"),
            Fail,
            "taken by another program",
            "SONARLESS_MCP_PORT",
        );
    }

    #[test]
    fn a_direct_client_needs_the_gateway_and_its_login_service() {
        let mut f = Fixture::new(FakeDocker::default());
        f.detect(&["systemctl"]);
        let entry = format!(r#"{{"mcp": {{"sonarqube": {{"url": "{}"}}}}}}"#, f.cfg.gateway_url());
        f.home.write(".config/opencode/opencode.json", &entry);
        let cursor = entry.replace("\"mcp\"", "\"mcpServers\"");
        f.with(|mut m| {
            let r = m.collect();
            let (gateway, login) = (r.check("gateway"), r.check("gateway.autostart"));
            expect(
                gateway,
                Warn,
                "not running; opencode connects to it",
                "sonarless-mcp ensure",
            );
            expect(
                login,
                Warn,
                "opencode needs the gateway running at login",
                "sonarless-mcp setup",
            );
            assert_eq!(gateway.repair, Some(Repair::StartGateway));
            assert_eq!(login.repair, Some(Repair::InstallAutostart));
            expect(
                r.check("client.opencode"),
                Pass,
                "opencode: registered (direct HTTP to the gateway) in ",
                "",
            );

            fs::create_dir_all(m.clients.home.join(".cursor")).unwrap();
            fs::write(m.clients.home.join(".cursor/mcp.json"), cursor).unwrap();
            let r = m.collect();
            expect(
                r.check("gateway"),
                Warn,
                "not running; Grok Build (Cursor), opencode connect to it",
                "",
            );
            expect(
                r.check("gateway.autostart"),
                Warn,
                "Grok Build (Cursor), opencode need the gateway running at login",
                "",
            );

            // Installed for this binary with this config, then for another binary.
            let unit = m
                .clients
                .home
                .join(".config/systemd/user/sonarless-mcp-gateway.service");
            fs::create_dir_all(unit.parent().unwrap()).unwrap();
            let env: String = [
                "SONARLESS_HOME",
                "XDG_CONFIG_HOME",
                "XDG_CACHE_HOME",
                "SONARLESS_INSTANCE",
            ]
            .iter()
            .filter_map(|k| Some(format!("Environment=\"{k}={}\"\n", env_var(k)?)))
            .collect();
            let exe = m.probes.exe.clone();
            let mut check = |text: String| {
                fs::write(&unit, text).unwrap();
                let r = m.collect();
                let c = r.check("gateway.autostart");
                (c.status, c.summary.clone())
            };
            assert_eq!(check(format!("ExecStart=\"{exe}\" serve\n{env}")).0, Pass);
            let (status, summary) = check(format!("ExecStart=\"/old/sonarless-mcp\" serve\n{env}"));
            assert!(
                status == Warn && summary.contains("starts another sonarless-mcp binary"),
                "{summary}"
            );
            let (status, summary) = check("Environment=\"SONARLESS_INSTANCE=elsewhere\"\n".into());
            assert!(
                status == Pass && summary.contains("another sonarless-mcp config"),
                "{summary}"
            );
        });
    }

    #[test]
    fn stdio_clients_do_not_need_the_gateway() {
        let f = Fixture::new(FakeDocker::default());
        let entry = format!(r#"{{"mcpServers": {{"sonarqube": {{"command": "{}"}}}}}}"#, f.exe);
        f.home.write(".cursor/mcp.json", &entry);
        let r = f.report();
        expect(r.check("gateway"), Pass, "no client connects to it directly", "");
        expect(r.check("gateway.autostart"), Pass, "no login service", "");
    }

    #[test]
    fn a_login_services_environment_is_read_back() {
        let unit = "[Service]\nEnvironment=\"SONARLESS_HOME=/a \\\"b\\\"/50%%\\\\x\"\nEnvironment=\"X=1\"\n";
        assert_eq!(service_env("linux", unit)["SONARLESS_HOME"], "/a \"b\"/50%\\x");
        let plist = "<key>Label</key><string>no</string><key>EnvironmentVariables</key><dict>\n    \
                     <key>SONARLESS_HOME</key><string>/a&amp;b</string>\n    <key>X</key><string>1</string>\n</dict>";
        let env = service_env("darwin", plist);
        assert_eq!((env["SONARLESS_HOME"].as_str(), env.len()), ("/a&b", 2));
        assert!(service_env("windows", unit).is_empty());
    }

    #[test]
    fn a_running_gateway_is_named_with_its_version() {
        let http = Http::serve(|r| match (r.path(), r.token()) {
            ("/status", "secret") => Answer::json(r#"{"pid":7,"version":"1.0.0"}"#),
            ("/health", _) => Answer::json("{}"),
            _ => Answer::status(401, ""),
        });
        let mut f = Fixture::new(FakeDocker::default());
        f.version = "2.0.0";
        f.cfg
            .set_for_test(config::GATEWAY_PORT, http.url.rsplit(':').next().unwrap());
        f.with(|mut m| {
            let port = m.probes.e.cfg.port(config::GATEWAY_PORT);
            let without_token = m.collect();
            expect(
                without_token.check("gateway"),
                Pass,
                &format!("running on port {port} (pid 0, -)"),
                "",
            );
            let file = m.probes.e.cfg.gateway_token_file();
            assert!(!file.exists(), "doctor created the gateway token");
            files::write_private(&file, b"secret").unwrap();
            expect(
                m.collect().check("gateway"),
                Warn,
                "it is sonarless-mcp 1.0.0, this is 2.0.0",
                "sonarless-mcp stop --all",
            );
            m.probes.version = "1.0.0";
            expect(m.collect().check("gateway"), Pass, "(pid 7, 1.0.0)", "");
        });
    }

    /// A bridge record of a process whose command line looks like a bridge.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_bridge_older_than_the_binary_asks_to_restart_the_clients() {
        use std::os::unix::process::CommandExt;
        let f = Fixture::new(FakeDocker::default());
        let procs = f.cfg.cache_dir.join("procs");
        fs::create_dir_all(&procs).unwrap();
        let mut bridges = vec![];
        for (i, started) in ["2020-01-01T00:00:00Z", "2099-01-01T00:00:00Z"].iter().enumerate() {
            let script = f.home.dir.path().join("mcp");
            fs::write(&script, "read line").unwrap();
            let child = std::process::Command::new("sh")
                .arg0(&f.exe)
                .arg("mcp")
                .current_dir(f.home.dir.path())
                .stdin(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            while !procs::command_line(child.id()).is_some_and(|l| l.ends_with(" mcp")) {
                thread::yield_now();
            }
            let record = format!(
                r#"{{"kind":"shim","pid":{},"exe":"{}","started":"{started}","verb":"mcp"}}"#,
                child.id(),
                f.exe
            );
            fs::write(procs.join(format!("shim-{}-{i}.json", child.id())), record).unwrap();
            bridges.push(child);
        }
        let old = bridges[0].id();
        let r = f.report();
        for mut bridge in bridges {
            bridge.kill().unwrap();
            bridge.wait().unwrap();
        }
        expect(
            r.check("bridges"),
            Warn,
            &format!("1 of 2 stdio bridge(s) run an older sonarless-mcp binary (pid {old})"),
            "restart the AI clients",
        );
    }

    #[test]
    fn long_lists_are_cut() {
        let list = |n: usize| (0..n).map(|i| i.to_string()).collect::<Vec<_>>();
        assert_eq!(first_few(&list(5)), "0, 1, 2, 3, 4");
        assert_eq!(first_few(&list(7)), "0, 1, 2, 3, 4, +2 more");
    }

    fn sonar(valid: bool) -> String {
        Http::serve(move |r| match r.path() {
            "/api/authentication/validate" => Answer::json(format!(r#"{{"valid":{valid}}}"#)),
            _ => Answer::status(404, ""),
        })
        .url
    }

    #[test]
    fn the_local_token_is_tried() {
        for (valid, status, summary) in [
            (true, Pass, "accepts the stored token"),
            (false, Warn, "rejects the stored token"),
        ] {
            let mut f = Fixture::new(FakeDocker {
                status: &[("doctest-server", "running")],
                ..FakeDocker::default()
            });
            f.cfg
                .set_for_test(config::SERVER_PORT, sonar(valid).rsplit(':').next().unwrap());
            f.with(|mut m| {
                let r = m.collect();
                assert_eq!(r.check("token").repair, Some(Repair::NewToken), "no token yet");
                files::write_private(&m.probes.e.cfg.config_dir.join("token"), b"squ_abc").unwrap();
                let r = m.collect();
                expect(r.check("token"), status, summary, "");
                assert_eq!(r.check("token").repair.is_some(), !valid);
            });
        }
    }

    #[test]
    fn an_offline_remote_warns_and_a_rejected_token_fails() {
        let f = Fixture::new(FakeDocker::default());
        for (port, (name, url)) in (42400..).zip([("ci", sonar(true)), ("old", sonar(false)), ("vpn", Http::closed())])
        {
            let r = Remote {
                name: name.into(),
                url,
                port,
                ..Remote::default()
            };
            remote::add(&f.cfg, r, "squ_tok").unwrap();
        }
        let r = f.report();
        expect(r.check("remote.ci"), Pass, "token accepted", "");
        expect(
            r.check("remote.old"),
            Fail,
            "rejects the stored token",
            "sonarless-mcp remote update old --token",
        );
        expect(
            r.check("remote.vpn"),
            Warn,
            "unreachable right now",
            "connect to the VPN",
        );
        let none = Fixture::new(FakeDocker::default()).report();
        expect(none.check("remotes"), Pass, "none configured", "");
    }

    #[test]
    fn the_native_engine_has_no_container_to_check() {
        let mut f = Fixture::new(FakeDocker::default());
        f.cfg.set_for_test(config::MCP_ENGINE, "native");
        let r = f.report();
        expect(r.check("engine"), Pass, "native: sonarless-mcp answers", "");
        assert!(!r.has("port.mcp") && !r.has("container.mcp"));
    }

    #[test]
    fn stale_skill_copies_are_repaired() {
        let mut f = Fixture::new(FakeDocker::default());
        f.version = "2.0.0";
        let dir = f.home.env.home.join(".claude/skills");
        skill::install_dir(&dir, "1.0.0").unwrap();
        skill::record(&f.home.env, std::slice::from_ref(&dir), "1.0.0");
        f.with(|m| {
            expect(&m.check_skill(), Warn, "1 stale cop(ies)", "sonarless-mcp skill sync");
            let yes = Options {
                fix: true,
                yes: true,
                ..PLAIN
            };
            let mut out = vec![];
            m.doctor(&yes, &mut io::empty(), &mut out, &mut io::sink()).unwrap();
            let out = String::from_utf8(out).unwrap();
            assert!(out.contains("  ✓ update the stale skill copies\n"), "{out}");
            assert!(
                out.contains("every copy is at 2.0.0 (sonarless-mcp skill list shows them)"),
                "{out}"
            );
        });
    }

    #[test]
    fn a_detected_client_without_the_skill_gets_it_installed() {
        let mut f = Fixture::new(FakeDocker::default());
        f.version = "2.0.0";
        f.detect(&["claude"]);
        f.with(|m| {
            let dir = m.clients.home.join(".claude/skills");
            let c = m.check_skill();
            expect(
                &c,
                Warn,
                &format!("no copy in {}", dir.display()),
                "sonarless-mcp skill install",
            );
            c.repair.unwrap().run(&m).unwrap();
            expect(&m.check_skill(), Pass, "every copy is at 2.0.0", "");
        });
    }

    #[test]
    fn client_entries_are_checked_against_this_binary() {
        let mut f = Fixture::new(FakeDocker::default());
        f.detect(&["claude", "cursor"]);
        let old = r#"{"mcpServers": {"sonarqube": {"command": "/old/bin/sonarless-mcp", "args": ["mcp"]}}}"#;
        f.home.write(".cursor/mcp.json", old);
        f.home.write(
            ".codex/config.toml",
            &format!("[mcp_servers.sonarqube]\ncommand = \"{}\"\n", f.exe),
        );
        let exe = f.exe.clone();
        let r = f.report();
        expect(
            r.check("client.claude"),
            Warn,
            "Claude Code is installed but sonarless-mcp is not registered",
            "sonarless-mcp setup --clients claude, then restart Claude Code",
        );
        expect(
            r.check("client.cursor"),
            Warn,
            &format!("entry runs /old/bin/sonarless-mcp, not {exe}"),
            "sonarless-mcp setup --clients cursor --stdio",
        );
        expect(r.check("client.codex"), Pass, "registered (stdio bridge) in ", "");
        assert!(
            !r.has("client.opencode") && !r.has("client.vscode"),
            "neither installed nor registered"
        );
    }

    #[test]
    fn nothing_is_repaired_without_a_yes() {
        let fixture = || {
            let mut f = Fixture::new(FakeDocker::default());
            f.detect(&["cursor"]);
            f
        };
        let fix = |tty| Options {
            fix: true,
            tty,
            ..PLAIN
        };
        let (_, _, result) = fixture().doctor("y\n", fix(false));
        assert!(result.unwrap_err().to_string().contains("--yes"));

        let f = fixture();
        let file = f.home.env.home.join(".cursor/mcp.json");
        let kept = f.home.dir.path().to_owned();
        f.with(|m| {
            let mut out = vec![];
            let _ = m.doctor(&fix(true), &mut "n\n".as_bytes(), &mut out, &mut io::sink());
            let out = String::from_utf8(out).unwrap();
            assert!(
                out.contains("  - register sonarless-mcp in Grok Build (Cursor) (client.cursor)\n"),
                "{out}"
            );
            assert!(out.contains("Apply these repairs? [y/N] Nothing changed.\n"), "{out}");
            assert!(!file.exists() && kept.exists());
        });

        let (out, _, _) = fixture().doctor("y\n", fix(true));
        assert!(
            out.contains("  ✓ register sonarless-mcp in Grok Build (Cursor)\n"),
            "{out}"
        );
        assert!(out.contains("PASS  client.cursor"), "{out}");
    }

    #[test]
    fn a_repaired_client_keeps_its_transport() {
        let yes = || Options {
            fix: true,
            yes: true,
            ..PLAIN
        };
        for direct in [false, true] {
            let f = Fixture::new(FakeDocker::default());
            let url = f.cfg.gateway_url();
            let entry = if direct {
                format!(r#"{{"url": "{url}", "x": "/old/bin/sonarless-mcp"}}"#)
            } else {
                r#"{"command": "/old/bin/sonarless-mcp", "args": ["mcp"]}"#.into()
            };
            let file = f.home.write(
                ".cursor/mcp.json",
                &format!(r#"{{"mcpServers": {{"sonarqube": {entry}}}}}"#),
            );
            f.with(|m| {
                let r = m.check_clients();
                let stdio = !direct;
                let client = Client::Cursor;
                assert_eq!(r[0].repair, Some(Repair::Register { client, stdio }));
                if stdio {
                    let _ = m.doctor(&yes(), &mut io::empty(), &mut io::sink(), &mut io::sink());
                    let text = fs::read_to_string(&file).unwrap();
                    assert!(text.contains("\"command\"") && !text.contains(&url), "{text}");
                }
            });
        }
    }

    #[test]
    fn only_unrepairable_problems_ask_nothing() {
        let f = Fixture::new(FakeDocker {
            error: Some("Cannot connect"),
            ..FakeDocker::default()
        });
        let (out, _, result) = f.doctor("", Options { fix: true, ..PLAIN });
        assert!(out.contains("Nothing --fix can repair") && result.is_err(), "{out}");
    }

    #[test]
    fn the_json_shape_is_stable() {
        let f = Fixture::new(FakeDocker {
            status: &[("doctest-server", "dead")],
            ..FakeDocker::default()
        });
        let (out, _, result) = f.doctor("", Options { json: true, ..PLAIN });
        assert!(result.is_err());
        assert!(
            out.starts_with("{\n  \"schema\": 1,\n  \"version\": \"dev\",\n"),
            "{out}"
        );
        let r: serde_json::Value = serde_json::from_str(&out).unwrap();
        let keys = |v: &serde_json::Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
        assert_eq!(keys(&r), ["schema", "version", "os", "arch", "checks", "overall"]);
        assert_eq!(r["overall"], "fail");
        for c in r["checks"].as_array().unwrap() {
            let passed = c["status"] == "pass";
            let fields: &[&str] = if passed {
                &["id", "status", "summary"]
            } else {
                &["id", "status", "summary", "fix"]
            };
            assert_eq!(keys(c), fields, "{c}");
        }
    }

    #[test]
    fn warnings_alone_exit_zero() {
        let (out, _, result) = Fixture::new(FakeDocker::default()).with(|mut m| {
            m.probes.path = OsString::new(); // binary not on PATH: a warning
            let mut out = vec![];
            let result = m.doctor(&PLAIN, &mut io::empty(), &mut out, &mut io::sink());
            (String::from_utf8(out).unwrap(), (), result)
        });
        assert!(result.is_ok() && out.contains("WARN  binary"), "{out}");
    }

    #[test]
    fn the_project_and_its_settings_file_are_checked() {
        let project = |root: &Path| Project {
            root: root.into(),
            key: "app".into(),
            key_source: "sonar-project.properties".into(),
            ..Project::default()
        };
        let mut f = Fixture::new(FakeDocker::default());
        f.project = project(&f.home.env.home);
        expect(
            f.report().check("project"),
            Warn,
            "your home directory",
            "cd into the project",
        );

        let dir = tempfile::tempdir().unwrap();
        let checked = || {
            let mut f = Fixture::new(FakeDocker::default());
            f.project = project(dir.path());
            f.report()
        };
        let clean = checked();
        expect(
            clean.check("project"),
            Pass,
            "key app (from sonar-project.properties), scanner cli",
            "",
        );
        assert!(!clean.has("config.project"));
        fs::write(dir.path().join(".sonarless.env"), "SONARLESS_MCP_PORT=9400\n").unwrap();
        expect(
            checked().check("config.project"),
            Warn,
            "SONARLESS_MCP_PORT=9400 is ignored: ports are machine-wide",
            "sonarless-mcp config set SONARLESS_MCP_PORT 9400",
        );
    }

    #[test]
    fn binaries_are_found_in_client_entries() {
        for (entry, want) in [
            (
                r#"{"command": "/home/u/.local/bin/sonarless-mcp", "args": ["mcp"]}"#,
                "/home/u/.local/bin/sonarless-mcp",
            ),
            (
                r#"{"command": ["/opt/x/sonarless-mcp", "mcp"]}"#,
                "/opt/x/sonarless-mcp",
            ),
            (
                r#"{"command": "C:\\Users\\u\\bin\\sonarless-mcp.exe"}"#,
                r"C:\Users\u\bin\sonarless-mcp.exe",
            ),
            (
                "sonarqube:\n  Type: http\n  Headers helper: /usr/local/bin/sonarless-mcp ensure --headers\n",
                "/usr/local/bin/sonarless-mcp",
            ),
            (
                "[mcp_servers.sonarqube]\ncommand = \"/a b/sonarless-mcp\"\n",
                "/a b/sonarless-mcp",
            ),
            (r#"{"type": "http", "url": "http://127.0.0.1:9233/sonarless-mcp"}"#, ""),
            (
                r#"{"headers": {"Authorization": "Bearer {file:/home/u/.config/sonarless-mcp/mcp-gateway-token}"}}"#,
                "",
            ),
        ] {
            assert_eq!(entry_binaries(entry).join(","), want, "{entry}");
        }
    }

    #[test]
    fn an_invalid_port_is_the_only_finding() {
        let problem = |name: &str, value: &str, source: &str| PortError {
            name: name.into(),
            value: value.into(),
            source: source.into(),
        };
        let checks = config_problems(&[
            problem("SONARLESS_SERVER_PORT", "99999", "/h/config.env"),
            problem("SONARLESS_MCP_PORT", "abc", "env"),
            problem("SONARLESS_GATEWAY_PORT", "x", "/ws/.sonarless.env"),
        ]);
        assert_eq!(checks[0].id, "config.SONARLESS_SERVER_PORT");
        expect(
            &checks[0],
            Fail,
            "SONARLESS_SERVER_PORT=\"99999\" (from /h/config.env) is not a port number (1-65535); the other checks run once it is fixed",
            "sonarless-mcp config set SONARLESS_SERVER_PORT <port 1-65535>",
        );
        expect(
            &checks[1],
            Fail,
            "(from env)",
            "unset SONARLESS_MCP_PORT in your environment",
        );
        expect(
            &checks[2],
            Fail,
            "",
            "remove SONARLESS_GATEWAY_PORT from /ws/.sonarless.env",
        );
    }
}
