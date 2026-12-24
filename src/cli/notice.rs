//! Tells a person at a terminal about a newer release.
//!
//! It runs only when stdout and stderr are both terminals, never with --json,
//! for the commands in `SKIPS`, in CI, for development builds, or with
//! SONARLESS_UPDATE_NOTICE=false. The latest release is cached in the state file
//! and refreshed from GitHub at most once a day in a thread while the command
//! runs. A refresh not finished `GRACE` after the command is recorded as the
//! day's check (so the next runs do not ask again) and finished by a detached
//! `upgrade --refresh`, which caches the answer for the next run. The notice
//! itself is one line on stderr, at most once a day per release, plus the last
//! background upgrade failure, and a background upgrade that succeeded is
//! announced once.
use crate::config::{Config, UPDATE_NOTICE, env_var};
use crate::update::{self, Client, Http, Release};
use clap::ArgMatches;
use clap::parser::ValueSource;
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::thread;
use std::time::{Duration, SystemTime};

/// Bounds the daily release check, which runs while the command does.
const CHECK_LIMIT: Duration = Duration::from_secs(3);

/// How long a finished command waits for a release check still in flight before
/// handing it off, so a slow or unreachable server never delays the exit by more
/// than this.
const GRACE: Duration = Duration::from_millis(5);

/// The commands that never print a notice: protocol servers and helpers whose
/// output belongs to an AI client or a log, the upgrade itself, and shell
/// completion. doctor reaches GitHub only with --check-latest; feedback's output
/// is the payload.
const SKIPS: [&str; 8] = [
    "mcp",
    "serve",
    "daemon",
    "ensure",
    "upgrade",
    "completion",
    "doctor",
    "feedback",
];

/// What is due once the command finished; empty when no notice may print.
pub struct Notice(Option<(Config, Pending)>);

/// Starts the daily release check for a terminal command.
pub fn start(name: &str, args: &ArgMatches) -> Notice {
    let ci = ["CI", "BUILD_NUMBER", "RUN_ID"].iter().any(|v| env_var(v).is_some());
    if !update::is_release_build(crate::version()) || ci || skipped(name, args) {
        return Notice(None);
    }
    if !io::stdout().is_terminal() || !io::stderr().is_terminal() {
        return Notice(None);
    }
    let Ok((cfg, _)) = Config::load(None) else {
        return Notice(None);
    };
    if !cfg.bool(UPDATE_NOTICE) {
        return Notice(None);
    }
    let mut pending = Pending {
        state: update::state_path(&cfg.cache_dir),
        current: crate::version().into(),
        auto: update::enabled(&cfg, crate::version()),
        now: SystemTime::now(),
        check: None,
    };
    pending.start_check(|| Client::new(Http::within(CHECK_LIMIT)));
    Notice(Some((cfg, pending)))
}

/// Whether the command, or a subcommand of it, prints no notice.
fn skipped(name: &str, args: &ArgMatches) -> bool {
    let json = args.try_contains_id("json").is_ok() && args.value_source("json") == Some(ValueSource::CommandLine);
    json || SKIPS.contains(&name) || args.subcommand().is_some_and(|(name, args)| skipped(name, args))
}

impl Notice {
    /// Prints the update notice, if there is one, after the command.
    pub fn print(self) {
        let Some((cfg, pending)) = self.0 else { return };
        if pending.print(&mut io::stderr(), GRACE) == Check::HandedOff {
            // It never waits for the child; when the child cannot start, the next
            // check is a day away all the same.
            let _ = crate::idle::spawn::detached(&cfg, "release-check.log", &["upgrade", "--refresh"]);
        }
    }
}

struct Pending {
    state: PathBuf,
    current: String,
    /// The background upgrade is on.
    auto: bool,
    now: SystemTime,
    /// The running release check: the latest release, or none when it failed.
    check: Option<Receiver<Option<Release>>>,
}

#[derive(Debug, PartialEq)]
enum Check {
    Settled,
    /// Recorded as the day's attempt; another process has to finish it.
    HandedOff,
}

impl Pending {
    /// Asks for the latest release in a thread when the last check is a day old.
    /// Only this thread writes the state file: the other one may be abandoned.
    fn start_check(&mut self, client: impl FnOnce() -> Client + Send + 'static) {
        if update::read_state(&self.state).check_due(self.now) {
            let (done, check) = channel();
            thread::spawn(move || {
                let _ = done.send(client().latest().ok());
            });
            self.check = Some(check);
        }
    }

    /// Prints what is due, waiting at most `grace` for the release check.
    fn print(self, out: &mut dyn Write, grace: Duration) -> Check {
        let mut settled = Check::Settled;
        if let Some(check) = &self.check {
            let latest = check.recv_timeout(grace);
            if matches!(latest, Err(RecvTimeoutError::Timeout)) {
                settled = Check::HandedOff;
            }
            let latest = latest.ok().flatten();
            update::update_state(&self.state, |s| s.record_check(latest.as_ref(), self.now));
        }
        let state = update::read_state(&self.state);
        let auto = &state.auto;
        if !auto.to.is_empty() && !auto.announced {
            let _ = writeln!(
                out,
                "sonarless-mcp upgraded {} → {} in the background",
                auto.from, auto.to
            );
            update::update_state(&self.state, |s| s.auto.announced = true);
        }
        if !state.pending(&self.current, self.now) {
            return settled;
        }
        let how = if self.auto {
            "it installs itself in the background a day after its release, or run `sonarless-mcp upgrade` now"
        } else {
            "run `sonarless-mcp upgrade`"
        };
        let (current, latest, url) = (&self.current, &state.latest_version, &state.latest_url);
        let _ = writeln!(
            out,
            "A new release of sonarless-mcp is available: {current} → {latest}; {how} ({url})"
        );
        if !auto.error.is_empty() && auto.failed_version == *latest {
            // Without control characters, so a recorded error cannot drive the terminal.
            let error: String = auto.error.chars().filter(|c| !c.is_control()).collect();
            let at = |t: Option<SystemTime>| {
                t.map(|t| update::local_time(t, "%Y-%m-%d %H:%M:%S"))
                    .unwrap_or_default()
            };
            let _ = writeln!(
                out,
                "The background upgrade to {latest} failed at {}: {error}; it retries after {}",
                at(auto.failed_at),
                at(auto.retry_at)
            );
        }
        update::update_state(&self.state, |s| {
            s.notified_at = Some(self.now);
            s.notified_version.clone_from(latest);
        });
        settled
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::fake::{FakeRelease, Fixture, hours, now};

    const LINE: &str = "A new release of sonarless-mcp is available: 1.0.0 → 1.1.0; run `sonarless-mcp upgrade` \
                        (https://github.com/BrainerVirus/sonarless-mcp/releases/tag/v1.1.0)\n";

    /// Release 1.0.0 whose cached check, made at `now()`, found 1.1.0.
    fn fixture() -> Fixture {
        let fx = Fixture::new("1.0.0", &[FakeRelease::new("1.1.0")]);
        update::refresh(&fx.up.client, &update::state_path(&fx.up.cache_dir), now()).unwrap();
        fx.asked();
        fx
    }

    fn pending(fx: &Fixture, now: SystemTime) -> Pending {
        let mut p = Pending {
            state: update::state_path(&fx.up.cache_dir),
            current: fx.up.current.clone(),
            auto: false,
            now,
            check: None,
        };
        let client = fx.up.client.clone();
        p.start_check(move || client);
        p
    }

    fn print(p: Pending, grace: Duration) -> (String, Check) {
        let mut out = vec![];
        let check = p.print(&mut out, grace);
        (String::from_utf8(out).unwrap(), check)
    }

    fn notify(fx: &Fixture, now: SystemTime) -> String {
        let (text, check) = print(pending(fx, now), Duration::from_secs(60));
        assert_eq!(check, Check::Settled);
        text
    }

    #[test]
    fn a_newer_release_is_named_once_a_day() {
        let fx = fixture();
        assert_eq!(notify(&fx, now()), LINE);
        assert_eq!(notify(&fx, now() + hours(1)), "");
        assert!(fx.asked().is_empty());
        assert_eq!(notify(&fx, now() + hours(25)), LINE);
        assert_eq!(notify(&fx, now() + hours(26)), "");
        assert_eq!(fx.asked().len(), 1, "one release check a day");
    }

    #[test]
    fn with_the_background_upgrade_on_it_installs_itself() {
        let fx = fixture();
        let mut p = pending(&fx, now());
        p.auto = true;
        let (text, _) = print(p, GRACE);
        assert!(
            text.contains("installs itself in the background a day after its release"),
            "{text}"
        );
    }

    #[test]
    fn a_hanging_check_is_handed_off_once() {
        let fx = fixture();
        fx.hook(|_| {
            thread::sleep(Duration::from_secs(3));
            None
        });
        let day_later = now() + hours(25);
        let start = std::time::Instant::now();
        let (text, check) = print(pending(&fx, day_later), Duration::from_millis(20));
        assert!(start.elapsed() < Duration::from_secs(2), "waited {:?}", start.elapsed());
        assert_eq!((text.as_str(), check), (LINE, Check::HandedOff));
        let s = fx.state();
        assert_eq!((s.checked_at, s.latest_version.as_str()), (Some(day_later), "1.1.0"));
        assert!(pending(&fx, day_later + hours(23)).check.is_none());
    }

    #[test]
    fn a_background_upgrade_is_announced_once() {
        let mut fx = fixture();
        fx.up.current = "1.1.0".into();
        update::update_state(&update::state_path(&fx.up.cache_dir), |s| {
            s.auto.record_background_success("1.0.0", "1.1.0", now());
        });
        assert_eq!(
            notify(&fx, now()),
            "sonarless-mcp upgraded 1.0.0 → 1.1.0 in the background\n"
        );
        assert_eq!(notify(&fx, now()), "");
    }

    #[test]
    fn a_failed_background_upgrade_is_reported_with_its_release() {
        let fx = fixture();
        update::update_state(&update::state_path(&fx.up.cache_dir), |s| {
            let e = update::Error::Other("no \u{1b}[31mspace".into());
            s.auto.record_failure("1.1.0", &e, now());
        });
        let at = |t| update::local_time(t, "%Y-%m-%d %H:%M:%S");
        let want = format!(
            "{LINE}The background upgrade to 1.1.0 failed at {}: no [31mspace; it retries after {}\n",
            at(now()),
            at(now() + hours(24))
        );
        assert_eq!(notify(&fx, now()), want);
    }

    #[test]
    fn servers_scripts_and_the_upgrade_get_no_notice() {
        let skips = |args: &[&str]| {
            let line = [&["sonarless-mcp"], args].concat();
            let matches = super::super::root().try_get_matches_from(line).unwrap();
            let (name, args) = matches.subcommand().unwrap();
            skipped(name, args)
        };
        for args in [&["upgrade"][..], &["update"], &["daemon"], &["version", "--json"]] {
            assert!(skips(args), "{args:?}");
        }
        for args in [&["start"][..], &["version"]] {
            assert!(!skips(args), "{args:?}");
        }
    }
}
