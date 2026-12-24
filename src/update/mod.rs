//! Keeps an installed sonarless-mcp current from GitHub Releases: `upgrade`
//! installs the latest (or a named) release, a daily background run installs a
//! newer release once it is `SOAK_PERIOD` old, and the terminal notice names a
//! newer release. Every install verifies the Sigstore signature of the release's
//! checksums file, the archive's checksum and the new binary's `version` before
//! it atomically replaces the running binary. Development builds (version "dev",
//! snapshots) never update themselves.
//!
//! The design is ported from ytrack (github.com/BrainerVirus/youtrack-cli).
mod archive;
mod download;
#[cfg(test)]
pub mod fake;
mod http;
mod release;
mod signature;
mod state;
#[cfg(test)]
mod tests;
mod token;
mod version;

pub use http::Http;
pub use release::{Client, REPO, Release};
pub use signature::Verifier;
pub use state::{SOAK_PERIOD, read_state, refresh, soaked, state_path, update_state};
pub use version::{is_release, newer};

use crate::config::{self, Config};
use crate::files;
use crate::sonar::Log;
use anyhow::{Context, Result};
use release::RateLimit;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// This platform as the release archives name it.
pub const OS: &str = match std::env::consts::OS.as_bytes() {
    b"macos" => "darwin",
    _ => std::env::consts::OS,
};
pub const ARCH: &str = match std::env::consts::ARCH.as_bytes() {
    b"x86_64" => "amd64",
    b"aarch64" => "arm64",
    _ => std::env::consts::ARCH,
};

/// The newest release published before releases were signed; --allow-unsigned
/// never installs a later one (install.sh and install.ps1 use the same cutoff).
const LAST_UNSIGNED_RELEASE: &str = "0.8.1";

/// Why a release could not be found or installed.
#[derive(Debug)]
pub enum Error {
    /// A failed check. The installed binary is untouched.
    Refused(String),
    /// A release without a signature bundle: one published before sonarless-mcp
    /// signed its releases, or one whose signing failed.
    Unsigned(String),
    NotFound,
    RateLimited(RateLimit),
    Other(String),
}

impl Error {
    fn refused(why: impl Into<String>) -> Self {
        Self::Refused(why.into())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Refused(why) => write!(f, "refusing to upgrade: {why}"),
            Self::Unsigned(why) => write!(f, "refusing to upgrade: the release is not signed: {why}"),
            Self::NotFound => f.write_str("release not found"),
            Self::RateLimited(limit) => limit.fmt(f),
            Self::Other(e) => f.write_str(e),
        }
    }
}

impl std::error::Error for Error {}

/// `t` in local time, in a strftime format.
pub fn local_time(t: SystemTime, format: &str) -> String {
    jiff::Timestamp::try_from(t)
        .map(|t| {
            t.to_zoned_datetime(jiff::tz::TimeZone::system())
                .strftime(format)
                .to_string()
        })
        .unwrap_or_default()
}

/// Whether `version` is a release's, not a development or snapshot build's.
pub fn is_release_build(version: &str) -> bool {
    is_release(version) && !version.contains("SNAPSHOT")
}

/// Whether this build may upgrade itself in the background.
pub fn enabled(cfg: &Config, version: &str) -> bool {
    cfg.bool(config::AUTO_UPDATE) && is_release_build(version)
}

/// What a run of a sonarless-mcp binary printed (stdout and stderr) and why it
/// failed, if it did.
pub struct Ran {
    pub output: Vec<u8>,
    pub error: Option<String>,
}

/// Runs the sonarless-mcp binary at `exe`, with the background upgrade and the
/// notice turned off, so it never starts one of its own.
pub fn run_binary(exe: &Path, args: &[&str]) -> Ran {
    let mut cmd = crate::process::command(exe);
    cmd.args(args)
        .env(config::AUTO_UPDATE, "false")
        .env(config::UPDATE_NOTICE, "false");
    match crate::process::output_within(cmd, Duration::from_secs(60)) {
        Ok(out) => Ran {
            output: [out.stdout, out.stderr].concat(),
            error: (!out.status.success()).then(|| match out.status.code() {
                Some(code) => format!("exit status {code}"),
                None => out.status.to_string(),
            }),
        },
        Err(e) => Ran {
            output: vec![],
            error: Some(e.to_string()),
        },
    }
}

/// Runs the candidate binary's `version` and refuses it unless it succeeds and
/// names `version`. Releases before the `version` command only answer
/// `--version`, so that is tried when `version` fails.
fn smoke_test(run: fn(&Path, &[&str]) -> Ran, candidate: &Path, version: &str) -> Result<(), Error> {
    let mut ran = run(candidate, &["version"]);
    if let Some(e) = ran.error {
        ran = run(candidate, &["--version"]);
        if ran.error.is_some() {
            return Err(Error::refused(format!(
                "the new binary failed `sonarless-mcp version`: {e}"
            )));
        }
    }
    let said = String::from_utf8_lossy(&ran.output);
    if !said.contains(version) {
        return Err(Error::refused(format!(
            "the new binary's `sonarless-mcp version` does not name {version}: {:?}",
            said.trim()
        )));
    }
    Ok(())
}

/// Finds, verifies and installs releases.
pub struct Upgrader {
    /// The running version.
    pub current: String,
    pub client: Client,
    pub verifier: Verifier,
    /// The running binary.
    pub exe: PathBuf,
    pub os: &'static str,
    pub arch: &'static str,
    pub run: fn(&Path, &[&str]) -> Ran,
    pub now: SystemTime,
    /// Where the state file, the lock and Sigstore's metadata live.
    pub cache_dir: PathBuf,
    /// Gets progress lines (downloads, fallbacks).
    pub log: Log,
}

/// What an upgrade or a check found and did.
#[derive(Debug)]
pub struct Outcome {
    pub current: String,
    pub latest: String,
    /// The release page.
    pub url: String,
    pub published_at: Option<SystemTime>,
    /// `latest` is newer than `current`.
    pub newer: bool,
    pub done: Done,
}

#[derive(Debug, PartialEq)]
pub enum Done {
    /// Nothing changed.
    Nothing,
    /// The binary at `path` was replaced; `unsigned`: on its checksum alone
    /// (--allow-unsigned).
    Installed { path: PathBuf, unsigned: bool },
    /// Background: the release is not `SOAK_PERIOD` old yet.
    Waiting,
    /// Background: an earlier failure blocks the next attempt until then.
    BackingOff(Option<SystemTime>),
}

impl Upgrader {
    /// The upgrader of the running binary, for a run that may take `total`.
    pub fn new(cfg: &Config, total: Duration, log: Log) -> Result<Self> {
        Ok(Self {
            current: crate::version().into(),
            client: Client::new(Http::within(total)),
            verifier: Verifier::new(&cfg.cache_dir),
            exe: crate::process::current_exe().context("cannot locate the sonarless-mcp binary")?,
            os: OS,
            arch: ARCH,
            run: run_binary,
            now: SystemTime::now(),
            cache_dir: cfg.cache_dir.clone(),
            log,
        })
    }

    fn release(&self, tag: Option<&str>) -> Result<Release, Error> {
        let Some(tag) = tag else {
            return self.client.latest();
        };
        self.client.tag(tag).map_err(|e| match e {
            Error::NotFound => Error::Other(format!("release {tag} not found")),
            e => e,
        })
    }

    /// Reports the latest release (or the one named by `tag`) against the running
    /// version. It changes nothing: no download, no state, no binary.
    pub fn check(&self, tag: Option<&str>) -> Result<Outcome, Error> {
        self.release(tag).map(|rel| self.outcome(&rel))
    }

    fn outcome(&self, rel: &Release) -> Outcome {
        Outcome {
            current: self.current.clone(),
            latest: rel.version().into(),
            url: rel.url.clone(),
            published_at: rel.published_at,
            newer: newer(rel.version(), &self.current),
            done: Done::Nothing,
        }
    }

    /// Installs the latest release when it is newer than the running one, or the
    /// release named by `tag` (also an older one). `allow_unsigned` installs a
    /// release without a signature on its checksum alone, and only an older
    /// release named by `tag`: releases before signing existed have none, while a
    /// newer one must always be signed.
    pub fn upgrade(&self, tag: Option<&str>, allow_unsigned: bool) -> Result<Outcome, Error> {
        let current = &self.current;
        if allow_unsigned && tag.is_none() {
            return Err(Error::Other(
                "--allow-unsigned needs --version naming an older release".into(),
            ));
        }
        if tag.is_none() && !is_release(current) {
            return Err(Error::Other(
                "a development build does not upgrade itself: reinstall it with the installer (docs/install.md), \
                 or name a release with --version"
                    .into(),
            ));
        }
        let rel = self.release(tag)?;
        let mut res = self.outcome(&rel);
        let latest = &res.latest;
        let installed = match tag {
            None => !res.newer,
            Some(_) => latest == current.strip_prefix('v').unwrap_or(current),
        };
        if installed {
            return Ok(res);
        }
        if allow_unsigned && !newer(current, latest) {
            return Err(Error::Other(format!(
                "--allow-unsigned only installs a release older than the running {current}; {latest} is not"
            )));
        }
        if allow_unsigned && newer(latest, LAST_UNSIGNED_RELEASE) {
            return Err(Error::Other(format!(
                "--allow-unsigned only installs a release from before signing ({LAST_UNSIGNED_RELEASE} or older); \
                 {latest} must be signed"
            )));
        }
        res.done = self.install(&rel, allow_unsigned)?;
        self.update_state(|s| s.auto.record_success());
        Ok(res)
    }

    /// The daily background run: refreshes the cached latest release and installs
    /// it once it is newer and at least `SOAK_PERIOD` old, unless an earlier
    /// failure's backoff is active. It records the outcome in the state file,
    /// where the next terminal notice reports it.
    pub fn background(&self) -> Result<Outcome, Error> {
        let rel = self.client.latest();
        self.update_state(|s| s.record_check(rel.as_ref().ok(), self.now));
        let rel = rel?;
        let mut res = self.outcome(&rel);
        res.newer &= rel.stable();
        if !res.newer {
            return Ok(res);
        }
        let auto = read_state(&state_path(&self.cache_dir)).auto;
        res.done = if !soaked(rel.published_at, self.now) {
            Done::Waiting
        } else if auto.backing_off(self.now) {
            Done::BackingOff(auto.retry_at)
        } else {
            let done = self.install(&rel, false);
            self.update_state(|s| match &done {
                Ok(_) => s.auto.record_background_success(&self.current, &res.latest, self.now),
                Err(e) => s.auto.record_failure(&res.latest, e, self.now),
            });
            done?
        };
        Ok(res)
    }

    fn update_state(&self, change: impl FnOnce(&mut state::State)) {
        update_state(&state_path(&self.cache_dir), change);
    }

    /// Downloads and verifies a release, runs the new binary's `version` and
    /// swaps it in for the running binary. Any failure leaves it untouched.
    fn install(&self, rel: &Release, allow_unsigned: bool) -> Result<Done, Error> {
        let exe = resolved(&self.exe);
        let latest = rel.version();
        let _lock = files::lock(&self.cache_dir, "update.lock")
            .map_err(|e| Error::Other(format!("cannot lock {}: {e}", self.cache_dir.display())))?;
        archive::remove_old(&exe);

        (self.log)(&format!(
            "downloading sonarless-mcp {latest} for {}/{}",
            self.os, self.arch
        ));
        let downloader = download::Downloader {
            http: &self.client.http,
            api_url: &self.client.api_url,
            token: &self.client.token,
            verifier: &self.verifier,
            os: self.os,
            arch: self.arch,
            log: &self.log,
        };
        let install = || {
            let binary = downloader.binary(rel, allow_unsigned)?;
            archive::replace_executable(&exe, &binary.data, |candidate| smoke_test(self.run, candidate, latest))?;
            Ok(binary.unsigned)
        };
        let unchanged = format!("{} was not changed", exe.display());
        match install() {
            Ok(unsigned) => Ok(Done::Installed { path: exe, unsigned }),
            Err(Error::Refused(why)) => Err(Error::Refused(format!("{why}; {unchanged}"))),
            Err(Error::Unsigned(why)) => Err(Error::Unsigned(format!(
                "{why}; {}; {unchanged}",
                unsigned_hint(&self.current, latest)
            ))),
            Err(e) => Err(e),
        }
    }
}

/// `exe` with symlinks resolved, so an upgrade replaces the binary and not the
/// link to it.
fn resolved(exe: &Path) -> PathBuf {
    let Ok(path) = exe.canonicalize() else {
        return exe.into();
    };
    // Windows answers with a verbatim path (\\?\C:\...), which nobody should read.
    match path.to_str().and_then(|p| p.strip_prefix(r"\\?\")) {
        Some(plain) if !plain.starts_with("UNC") => plain.into(),
        _ => path,
    }
}

/// What to do about a release without a signature.
fn unsigned_hint(current: &str, target: &str) -> String {
    if newer(current, target) {
        return format!(
            "releases published before sonarless-mcp signed them carry none; to install this older release \
             on its checksum alone, run `sonarless-mcp upgrade --version v{target} --allow-unsigned`"
        );
    }
    format!("a release newer than the running one must be signed; please report it at https://github.com/{REPO}/issues")
}
