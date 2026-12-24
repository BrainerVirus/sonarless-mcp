//! What the release checks, notices and background upgrades remember between
//! runs. Go versions of sonarless-mcp read and write the same file.
use super::release::{Client, Release};
use super::{Error, newer};
use crate::files;
use crate::gofmt::json_time;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime};

const DAY: Duration = Duration::from_secs(24 * 3600);

/// How long a release check is reused before asking again, and the least time
/// between two daily background runs.
const CHECK_INTERVAL: Duration = DAY;

/// How old a release must be before the background upgrade installs it, so a
/// broken release can be pulled before it spreads. A manual `upgrade` does not
/// wait.
pub const SOAK_PERIOD: Duration = DAY;

/// The least time between two background run starts, so a child that dies before
/// it records anything is not restarted on every command.
const SPAWN_INTERVAL: Duration = Duration::from_secs(3600);

const MAX_ERROR_LEN: usize = 500;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    #[serde(with = "json_time")]
    pub checked_at: Option<SystemTime>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub latest_version: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub latest_url: String,
    /// When `latest_version` was published.
    #[serde(with = "json_time")]
    pub latest_published_at: Option<SystemTime>,
    /// The last notice printed, so a newer release is announced once per
    /// `CHECK_INTERVAL`.
    #[serde(with = "json_time")]
    pub notified_at: Option<SystemTime>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub notified_version: String,
    #[serde(rename = "auto_upgrade")]
    pub auto: AutoState,
}

/// What the background upgrade remembers between runs.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoState {
    /// When a command last started a background run.
    #[serde(with = "json_time")]
    pub started_at: Option<SystemTime>,

    /// The last successful background upgrade; `announced` is set once a
    /// terminal was told about it.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub from: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub to: String,
    #[serde(with = "json_time")]
    pub upgraded_at: Option<SystemTime>,
    #[serde(skip_serializing_if = "is_default")]
    pub announced: bool,

    /// The last failed attempt since the last success: the release it tried,
    /// when, why, how many failures in a row, and when it may try again.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub failed_version: String,
    #[serde(with = "json_time")]
    pub failed_at: Option<SystemTime>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
    #[serde(skip_serializing_if = "is_default")]
    pub failures: u32,
    #[serde(with = "json_time")]
    pub retry_at: Option<SystemTime>,
}

fn is_default<T: Default + PartialEq>(v: &T) -> bool {
    *v == T::default()
}

/// The state file in `cache_dir`.
pub fn state_path(cache_dir: &Path) -> PathBuf {
    cache_dir.join("update-state.json")
}

/// Loads the state. A missing or unreadable file is an empty state.
pub fn read_state(path: &Path) -> State {
    fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn write_state(path: &Path, s: &State) -> io::Result<()> {
    // encoding/json's escapes; in JSON these characters occur only in strings.
    let text = serde_json::to_string_pretty(s)?
        .replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e");
    files::replace(path, (text + "\n").as_bytes(), 0o600)
}

/// Applies `change` to the state at `path` and saves it (best effort: a cache
/// directory that cannot be written only means the next run asks again).
pub fn update_state(path: &Path, change: impl FnOnce(&mut State)) {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _held = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    let mut s = read_state(path);
    change(&mut s);
    let _ = write_state(path, &s);
}

/// How long ago `t` was; none for a time in the future (a clock change).
fn age(t: Option<SystemTime>, now: SystemTime) -> Option<Duration> {
    now.duration_since(t?).ok()
}

fn recent(t: Option<SystemTime>, now: SystemTime, within: Duration) -> bool {
    age(t, now).is_some_and(|age| age < within)
}

/// Whether a release published at `published` is at least `SOAK_PERIOD` old. An
/// unknown publication time is not soaked.
pub fn soaked(published: Option<SystemTime>, now: SystemTime) -> bool {
    age(published, now).is_some_and(|age| age >= SOAK_PERIOD)
}

/// The wait after the nth background upgrade failure in a row: 1 day, 2, 4,
/// then 8 days at most.
fn backoff(failures: u32) -> Duration {
    DAY * (1 << failures.saturating_sub(1).min(3))
}

impl State {
    /// Records a release check made at `now`. One that failed (`latest` is none)
    /// keeps the cached release and still counts, so an offline machine asks once
    /// a day.
    pub fn record_check(&mut self, latest: Option<&Release>, now: SystemTime) {
        self.checked_at = Some(now);
        if let Some(rel) = latest.filter(|r| r.stable()) {
            self.latest_version = rel.version().into();
            self.latest_url.clone_from(&rel.url);
            self.latest_published_at = rel.published_at;
        }
    }

    /// Whether a new release check may go to the network.
    pub fn check_due(&self, now: SystemTime) -> bool {
        !recent(self.checked_at, now, CHECK_INTERVAL)
    }

    /// Whether a command should start the background run for `current`: once a
    /// day for the release check and the MCP image refresh, and earlier when the
    /// cached newer release has just soaked (unless a failure's backoff is
    /// active). Never twice within `SPAWN_INTERVAL`.
    pub fn run_due(&self, current: &str, now: SystemTime) -> bool {
        let started = self.auto.started_at;
        if recent(started, now, SPAWN_INTERVAL) {
            return false;
        }
        !recent(started, now, CHECK_INTERVAL)
            || (newer(&self.latest_version, current)
                && soaked(self.latest_published_at, now)
                && !self.auto.backing_off(now))
    }

    /// Whether the cached release is newer than `current` and was not announced
    /// within `CHECK_INTERVAL`.
    pub fn pending(&self, current: &str, now: SystemTime) -> bool {
        newer(&self.latest_version, current)
            && !(self.notified_version == self.latest_version && recent(self.notified_at, now, CHECK_INTERVAL))
    }
}

impl AutoState {
    /// Whether a failed background upgrade still blocks a new attempt.
    pub fn backing_off(&self, now: SystemTime) -> bool {
        self.retry_at.is_some_and(|t| now < t)
    }

    /// Records a failed background upgrade to `version` and schedules the next
    /// attempt.
    pub fn record_failure(&mut self, version: &str, error: &Error, now: SystemTime) {
        let mut text = error.to_string().split_whitespace().collect::<Vec<_>>().join(" ");
        if text.len() > MAX_ERROR_LEN {
            text.truncate(text.floor_char_boundary(MAX_ERROR_LEN));
            text.push('…');
        }
        self.failures = self.failures.saturating_add(1);
        self.failed_version = version.into();
        self.failed_at = Some(now);
        self.error = text;
        self.retry_at = Some(now + backoff(self.failures));
    }

    /// Clears any failure and backoff after an upgrade.
    pub fn record_success(&mut self) {
        *self = Self {
            started_at: self.started_at,
            ..Self::default()
        };
    }

    /// `record_success` of a background upgrade, which a terminal announces once.
    pub fn record_background_success(&mut self, from: &str, to: &str, now: SystemTime) {
        self.record_success();
        self.from = from.into();
        self.to = to.into();
        self.upgraded_at = Some(now);
    }
}

/// Asks for the latest release, whatever the last check's age, and records the
/// answer.
pub fn refresh(client: &Client, path: &Path, now: SystemTime) -> Result<(), Error> {
    let latest = client.latest();
    update_state(path, |s| s.record_check(latest.as_ref().ok(), now));
    latest.map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gofmt::parse_rfc3339;

    const HOUR: Duration = Duration::from_secs(3600);

    fn now() -> SystemTime {
        parse_rfc3339("2026-11-21T12:00:00Z").unwrap()
    }

    /// As the Go version writes it (json.MarshalIndent of its State).
    const GO_STATE: &str = r#"{
  "checked_at": "2026-11-21T09:00:00.123456789-03:00",
  "latest_version": "1.1.0",
  "latest_url": "https://github.com/BrainerVirus/sonarless-mcp/releases/tag/v1.1.0",
  "latest_published_at": "2026-11-20T10:00:00Z",
  "notified_at": "0001-01-01T00:00:00Z",
  "auto_upgrade": {
    "started_at": "2026-11-21T09:00:00-03:00",
    "upgraded_at": "0001-01-01T00:00:00Z",
    "failed_version": "1.1.0",
    "failed_at": "2026-11-21T09:00:00-03:00",
    "error": "refusing to upgrade: a \u003cb\u003e \u0026 c",
    "failures": 2,
    "retry_at": "2026-11-23T09:00:00-03:00"
  }
}
"#;

    #[test]
    fn a_go_state_survives_a_rewrite() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(dir.path());
        fs::write(&path, GO_STATE).unwrap();
        let s = read_state(&path);
        assert_eq!(s.checked_at, parse_rfc3339("2026-11-21T12:00:00.123456789Z"));
        assert_eq!((s.notified_at, s.auto.failures), (None, 2));
        assert_eq!(s.auto.error, "refusing to upgrade: a <b> & c");
        assert!(s.auto.backing_off(now()));

        update_state(&path, |_| {});
        assert_eq!(read_state(&path), s);
        let text = fs::read_to_string(&path).unwrap();
        let keys = |t: &str| -> Vec<String> { t.lines().map(|l| l.split(": ").next().unwrap().into()).collect() };
        assert_eq!(keys(&text), keys(GO_STATE), "Go's keys, in Go's order");
        assert!(text.contains(r#""notified_at": "0001-01-01T00:00:00Z""#));
        assert!(text.contains(r"a \u003cb\u003e \u0026 c"));
    }

    #[test]
    fn an_unreadable_state_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(dir.path());
        assert_eq!(read_state(&path), State::default());
        fs::write(&path, "{").unwrap();
        assert_eq!(read_state(&path), State::default());
    }

    #[test]
    fn run_due() {
        let ago = |d: Duration| Some(now() - d);
        let state = |started: Option<SystemTime>, published: Option<SystemTime>| State {
            latest_version: if published.is_some() { "1.1.0" } else { "" }.into(),
            latest_published_at: published,
            auto: AutoState {
                started_at: started,
                ..AutoState::default()
            },
            ..State::default()
        };
        let (soaked, fresh) = (ago(25 * HOUR), ago(HOUR));
        let mut backing_off = state(ago(2 * HOUR), soaked);
        backing_off.auto.retry_at = Some(now() + HOUR);
        for (name, s, want) in [
            ("never started", State::default(), true),
            ("started a day ago", state(ago(24 * HOUR), None), true),
            ("started 2h ago, nothing newer", state(ago(2 * HOUR), None), false),
            ("started 2h ago, a newer one soaked", state(ago(2 * HOUR), soaked), true),
            (
                "started 2h ago, a newer one is fresh",
                state(ago(2 * HOUR), fresh),
                false,
            ),
            (
                "started 10m ago, a newer one soaked",
                state(ago(HOUR / 6), soaked),
                false,
            ),
            ("started 2h ago, soaked but backing off", backing_off, false),
            ("started in the future", state(Some(now() + HOUR), None), true),
        ] {
            assert_eq!(s.run_due("1.0.0", now()), want, "{name}");
        }
    }

    #[test]
    fn a_release_is_pending_at_most_once_a_day() {
        let mut s = State::default();
        assert!(!s.pending("1.0.0", now()));
        s.latest_version = "1.1.0".into();
        assert!(s.pending("1.0.0", now()));
        s.notified_version = "1.1.0".into();
        s.notified_at = Some(now());
        assert!(!s.pending("1.0.0", now() + 23 * HOUR));
        assert!(s.pending("1.0.0", now() + 24 * HOUR));
        assert!(!s.pending("1.1.0", now() + 48 * HOUR), "the running version");
    }

    #[test]
    fn failures_back_off_up_to_eight_days_and_a_success_clears_them() {
        let mut a = AutoState {
            started_at: Some(now()),
            ..AutoState::default()
        };
        for days in [1, 2, 4, 8, 8] {
            a.record_failure("1.1.0", &Error::Other(format!("a\n b {}", "é".repeat(400))), now());
            assert_eq!(a.retry_at, Some(now() + days * DAY));
        }
        assert!(a.error.starts_with("a b é") && a.error.ends_with('…') && a.error.len() <= MAX_ERROR_LEN + 3);
        a.record_background_success("1.0.0", "1.1.0", now());
        assert_eq!((a.failures, a.retry_at, a.started_at), (0, None, Some(now())));
        assert_eq!((a.from.as_str(), a.to.as_str()), ("1.0.0", "1.1.0"));
    }
}
