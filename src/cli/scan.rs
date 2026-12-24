use super::{Env, Exit, Verb, dir_arg, text};
use crate::config::{self, Config};
use crate::gofmt;
use crate::remote::{self, Remote};
use crate::scan::{GATE_FAILED, Options, ScanResult, run_gate};
use anyhow::{Result, anyhow};
use clap::{Arg, ArgAction, ArgMatches, Command};
use std::collections::HashMap;
use std::sync::atomic::AtomicU32;
#[cfg(unix)]
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

pub const VERB: Verb = Verb { command, run };

/// The exit status of `scan --fail-on-gate` on a failing quality gate.
const GATE_FAILED_STATUS: i32 = 2;

fn command() -> Command {
    Command::new("scan")
        .about("Scan a project (auto-detects key and maven/gradle/dotnet/cli scanner)")
        .long_about(format!(
            "Scan a project (auto-detects key and maven/gradle/dotnet/cli scanner) and print\n\
             a summary: its quality gate, key metrics and where the full scanner log is\n\
             saved (--verbose streams it). SCM is turned off when the scanner could not\n\
             read it (no git repository, a shallow clone, ...) unless -D sonar.scm.disabled\n\
             is given. A failing gate exits 0 unless --fail-on-gate (or\n\
             {}=true) is set; then it exits 2.",
            config::FAIL_ON_GATE
        ))
        .arg(dir_arg("dir"))
        .arg(
            Arg::new("scanner")
                .long("scanner")
                .value_name("scanner")
                .overrides_with("scanner")
                .help("force scanner: cli, maven, gradle or dotnet"),
        )
        .arg(switch("tests", "run tests during build-based scans (for coverage)"))
        .arg(
            Arg::new("define")
                .short('D')
                .long("define")
                .value_name("property")
                .action(ArgAction::Append)
                .allow_hyphen_values(true)
                .help("extra analysis property, e.g. -D sonar.exclusions=**/gen/**"),
        )
        .arg(switch(
            "verbose",
            "stream the scanner's full output (it is always saved to the scan log)",
        ))
        .arg(switch(
            "fail-on-gate",
            "exit 2 when the quality gate fails (for CI and scripts)",
        ))
}

/// A flag that also takes `=true` or `=false`, which overrides a setting.
fn switch(name: &'static str, help: &'static str) -> Arg {
    let parse = |v: &str| match v {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Ok(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Ok(false),
        _ => Err("want true or false"),
    };
    Arg::new(name)
        .long(name)
        .num_args(0..=1)
        .require_equals(true)
        .default_missing_value("true")
        .hide_possible_values(true)
        .value_name("true|false")
        .value_parser(parse)
        .overrides_with(name)
        .help(help)
}

static SCANNER_PID: AtomicU32 = AtomicU32::new(0);

/// Ends the scan on an interrupt or SIGTERM. A running scanner is killed, not left
/// behind (a cancelled CI job signals only this process), and the scan then fails
/// the usual way.
#[cfg(unix)]
fn end_on_signal(scanner: &AtomicU32) {
    use rustix::process::{Pid, Signal, kill_process};
    use std::future::poll_fn;
    use std::task::{Context, Poll};
    use tokio::signal::unix::{SignalKind, signal};
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_io().build() else {
        return; // the signals keep their default, ending this process only
    };
    let signalled = runtime.block_on(async {
        let mut interrupt = signal(SignalKind::interrupt())?;
        let mut terminate = signal(SignalKind::terminate())?;
        let received = |cx: &mut Context| match interrupt.poll_recv(cx) {
            Poll::Pending => terminate.poll_recv(cx),
            ready => ready,
        };
        poll_fn(received).await;
        std::io::Result::Ok(())
    });
    if signalled.is_err() {
        return;
    }
    let pid = i32::try_from(scanner.load(Ordering::SeqCst))
        .ok()
        .and_then(Pid::from_raw);
    if !pid.is_some_and(|pid| kill_process(pid, Signal::KILL).is_ok()) {
        eprintln!("error: context canceled");
        std::process::exit(1);
    }
}

fn run(args: &ArgMatches) -> Result<()> {
    #[cfg(unix)]
    std::thread::spawn(|| end_on_signal(&SCANNER_PID));
    let e = Env::project(text(args, "dir"))?;
    super::upgrade::auto_update(&e.cfg);
    let given = |name: &str| args.get_one::<bool>(name).copied();
    let extra_args: Vec<String> = args.get_many("define").into_iter().flatten().cloned().collect();
    let options = Options {
        scanner: text(args, "scanner")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| e.cfg.get(config::SCANNER)),
        tests: given("tests").unwrap_or_else(|| e.cfg.bool(config::SCAN_TESTS)),
        extra_args: &extra_args,
        verbose: given("verbose").unwrap_or(false),
        scanner_pid: Some(&SCANNER_PID),
        out: &mut std::io::stdout(),
    };
    let result = run_gate(&e.cfg, &e.server, &e.project, options)?;
    if result.gate.as_ref().is_ok_and(|g| g == GATE_FAILED)
        && let Some(hint) = sync_hint(&unsynced_remotes(&e.cfg, &e.project.key, SystemTime::now()))
    {
        eprintln!("{hint}");
    }
    let fail_on_gate = given("fail-on-gate").unwrap_or_else(|| e.cfg.bool(config::FAIL_ON_GATE));
    gate_verdict(result, fail_on_gate)
}

/// Suggests syncing from the first unsynced remote.
fn sync_hint(unsynced: &[Unsynced]) -> Option<String> {
    let Unsynced { name, why } = unsynced.first()?;
    Some(format!(
        "hint: CI may judge this project with another gate or rule sets. `sonarless-mcp remote sync {name}` copies \
         them from {name} ({why}), so local scans fail on what CI fails on.{}",
        also_unsynced(unsynced)
    ))
}

/// When an earlier `remote sync` is old enough that a failing gate suggests
/// syncing again (the remote's gate or rules may have changed).
const SYNC_STALE: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// A remote a project was not synced from recently, and why.
#[derive(Debug)]
pub struct Unsynced {
    pub name: String,
    pub why: String,
}

/// The remotes the project `local_key` was never synced from, then those not
/// synced for `SYNC_STALE`; empty when there is no remote or every remote was
/// synced recently, so a scan stays quiet without remotes.
pub fn unsynced_remotes(cfg: &Config, local_key: &str, now: SystemTime) -> Vec<Unsynced> {
    let remotes = remote::load(cfg).unwrap_or_default();
    if remotes.is_empty() {
        return vec![];
    }
    let syncs = last_syncs(cfg);
    unsynced_among(remotes, now, |name| {
        gofmt::parse_rfc3339(syncs.get(name)?.get(local_key)?)
    })
}

/// When each project was last synced from each remote, as `remote sync` records it.
fn last_syncs(cfg: &Config) -> HashMap<String, HashMap<String, String>> {
    let text = std::fs::read(cfg.cache_dir.join("remote-syncs.json")).unwrap_or_default();
    serde_json::from_slice(&text).unwrap_or_default()
}

fn unsynced_among(
    remotes: Vec<Remote>,
    now: SystemTime,
    last_synced: impl Fn(&str) -> Option<SystemTime>,
) -> Vec<Unsynced> {
    let (mut never, mut stale) = (vec![], vec![]); // never synced first: the likelier cause
    for Remote { name, .. } in remotes {
        match last_synced(&name).map(|last| now.duration_since(last).unwrap_or_default()) {
            None => never.push(Unsynced {
                name,
                why: "never synced for this project".into(),
            }),
            Some(age) if age > SYNC_STALE => stale.push(Unsynced {
                name,
                why: format!("last synced {} days ago", age.as_secs() / 86400),
            }),
            Some(_) => {}
        }
    }
    never.append(&mut stale);
    never
}

/// Names the unsynced remotes after the first (the one the hint suggests), up to
/// three in all, then counts the rest; empty when there is only one.
pub fn also_unsynced(unsynced: &[Unsynced]) -> String {
    const MAX_NAMED: usize = 3;
    let mut parts: Vec<_> = unsynced
        .iter()
        .take(MAX_NAMED)
        .skip(1)
        .map(|u| format!("{} ({})", u.name, u.why))
        .collect();
    if parts.is_empty() {
        return String::new();
    }
    if unsynced.len() > MAX_NAMED {
        parts.push(format!("+{} more", unsynced.len() - MAX_NAMED));
    }
    format!(" Also unsynced: {}.", parts.join(", "))
}

/// Turns a finished scan's gate into the command's result: a failing gate is
/// reported, not an error, unless `fail_on_gate`. With it an unreadable gate is an
/// error too, so CI never passes without a verdict.
fn gate_verdict(result: ScanResult, fail_on_gate: bool) -> Result<()> {
    if !fail_on_gate {
        return Ok(());
    }
    let gate = result
        .gate
        .map_err(|e| anyhow!("could not read the quality gate: {e:#}"))?;
    if gate == GATE_FAILED {
        return Err(Exit {
            status: GATE_FAILED_STATUS,
            message: "quality gate failed (--fail-on-gate)".into(),
        }
        .into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_exit_status_follows_the_gate_only_when_asked() {
        let status = |gate: Result<&str>, fail_on_gate| {
            let result = ScanResult {
                gate: gate.map(Into::into),
            };
            match gate_verdict(result, fail_on_gate) {
                Ok(()) => 0,
                Err(e) => e.downcast_ref::<Exit>().map_or(1, |e| e.status),
            }
        };
        let unreadable = || Err(anyhow!("connection refused"));
        assert_eq!(status(Ok(GATE_FAILED), false), 0);
        assert_eq!(status(Ok(GATE_FAILED), true), 2);
        assert_eq!(status(Ok("OK"), true), 0);
        assert_eq!(status(Ok("NONE"), true), 0);
        assert_eq!(status(unreadable(), true), 1);
        assert_eq!(status(unreadable(), false), 0);
    }

    #[test]
    fn flags_read_as_the_go_ones() {
        let parse = |args: &[&str]| command().try_get_matches_from([&["scan"], args].concat());
        let flag = |args: &[&str], name: &str| parse(args).unwrap().get_one::<bool>(name).copied();
        assert_eq!(flag(&["dir"], "fail-on-gate"), None);
        assert_eq!(flag(&["--fail-on-gate", "dir"], "fail-on-gate"), Some(true));
        assert_eq!(flag(&["--fail-on-gate=false"], "fail-on-gate"), Some(false));
        assert_eq!(flag(&["--tests", "--tests=0"], "tests"), Some(false));
        assert!(parse(&["--verbose=maybe"]).is_err());
        assert!(parse(&["one", "two"]).is_err());
        let m = parse(&["-D", "-Da=1", "-Db=2,3", "--define", "c=4", "dir"]).unwrap();
        let defines: Vec<_> = m.get_many::<String>("define").unwrap().collect();
        assert_eq!(defines, ["-Da=1", "b=2,3", "c=4"]);
        assert_eq!(text(&m, "dir"), Some("dir"));
    }

    #[test]
    fn a_failing_gate_suggests_the_remotes_not_synced_lately() {
        const DAY: u64 = 24 * 60 * 60;
        let now = SystemTime::now();
        // Each remote with how many days ago it was synced.
        let hint = |remotes: &[(&str, Option<u64>)]| {
            let list = remotes.iter().map(|(name, _)| Remote {
                name: (*name).into(),
                ..Remote::default()
            });
            let synced = |name: &str| {
                let days = remotes.iter().find(|(n, _)| *n == name)?.1?;
                Some(now - Duration::from_secs(days * DAY))
            };
            sync_hint(&unsynced_among(list.collect(), now, synced))
        };
        assert_eq!(hint(&[]), None);
        assert_eq!(hint(&[("work", Some(1))]), None);
        assert!(
            hint(&[("work", Some(40))])
                .unwrap()
                .contains("(last synced 40 days ago)")
        );
        assert_eq!(
            hint(&[("qa", None), ("work", None)]).unwrap(),
            "hint: CI may judge this project with another gate or rule sets. `sonarless-mcp remote sync qa` copies \
             them from qa (never synced for this project), so local scans fail on what CI fails on. Also unsynced: \
             work (never synced for this project)."
        );
        let five = [("r1", Some(40)), ("r2", None), ("r3", None), ("r4", None), ("r5", None)];
        let five = hint(&five).unwrap();
        assert!(five.contains("remote sync r2`"), "{five}");
        assert!(
            five.ends_with("r3 (never synced for this project), r4 (never synced for this project), +2 more."),
            "{five}"
        );
    }

    #[test]
    fn sync_times_go_wrote_are_read() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::for_test(dir.path());
        assert!(last_syncs(&cfg).is_empty());
        let text = r#"{"work": {"app": "2026-12-01T10:00:00.5Z"}}"#;
        crate::files::write_private(&cfg.cache_dir.join("remote-syncs.json"), text.as_bytes()).unwrap();
        assert!(gofmt::parse_rfc3339(&last_syncs(&cfg)["work"]["app"]).is_some());
    }
}
