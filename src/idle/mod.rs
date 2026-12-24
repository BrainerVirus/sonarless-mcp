//! Stops the shared SonarQube server and MCP container after a period without
//! use. Activity is the mtime of a stamp file (touched by MCP requests and scans)
//! plus inbound network traffic to the server container (web UI use). One watcher
//! runs per machine, guarded by a file lock; it exits once it has stopped the
//! containers.
pub mod procs;
pub mod spawn;

use crate::config::Config;
use crate::{docker, files, gofmt};
use anyhow::{Context, Result};
use std::fs::{self, File};
use std::path::PathBuf;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::thread;
use std::time::{Duration, SystemTime};

const POLL_EVERY: Duration = Duration::from_secs(60);
/// The inbound bytes per poll above which the server counts as in use (someone
/// browsing the UI or calling the API directly).
const WEB_TRAFFIC: u64 = 64 << 10;
const WATCHER_LOCK: &str = "watcher.lock";

fn stamp_file(cfg: &Config) -> PathBuf {
    cfg.cache_dir.join("last-activity")
}

/// Records activity now.
pub fn touch(cfg: &Config) {
    let touched = File::options()
        .write(true)
        .open(stamp_file(cfg))
        .and_then(|f| f.set_modified(SystemTime::now()));
    if touched.is_err() {
        let _ = fs::create_dir_all(&cfg.cache_dir);
        let _ = fs::write(stamp_file(cfg), b"");
    }
}

/// The time of the last recorded activity, if any.
pub fn last(cfg: &Config) -> Option<SystemTime> {
    fs::metadata(stamp_file(cfg)).ok()?.modified().ok()
}

/// Records activity every minute until it is dropped; for long scans.
pub struct Keepalive(Option<Sender<()>>);

pub fn keepalive(cfg: &Config) -> Keepalive {
    let (stop, stopped) = channel();
    let cfg = cfg.clone();
    thread::spawn(move || {
        touch(&cfg);
        while stopped.recv_timeout(POLL_EVERY) == Err(RecvTimeoutError::Timeout) {
            touch(&cfg);
        }
    });
    Keepalive(Some(stop))
}

impl Drop for Keepalive {
    fn drop(&mut self) {
        self.0.take();
    }
}

/// Starts the background watcher if idle stop is enabled and none is running. It
/// never blocks on the watcher.
pub fn ensure_watcher(cfg: &Config) -> Result<()> {
    if cfg.idle_timeout().unwrap_or_default().is_none() {
        return Ok(());
    }
    // The lock is dropped at once and the child takes it; a race just means it
    // exits early.
    if files::try_lock(&cfg.cache_dir, WATCHER_LOCK)?.is_none() {
        return Ok(());
    }
    spawn::detached(cfg, "watcher.log", &["daemon"])
}

/// Runs the watcher loop in the foreground (the `daemon` command). `stop` is
/// called once the idle timeout passes; containers[0] is the server.
pub fn watch(cfg: &Config, containers: &[String], stop: impl FnOnce() -> Result<()>, log: impl Fn(&str)) -> Result<()> {
    let Some(timeout) = cfg.idle_timeout().unwrap_or_default() else {
        return Ok(());
    };
    let Some(_lock) = files::try_lock(&cfg.cache_dir, WATCHER_LOCK)? else {
        return Ok(()); // another watcher owns the job
    };
    let log = |text: String| log(&format!("{} {text}", gofmt::rfc3339(SystemTime::now())));
    log(format!(
        "watcher started (pid {}, idle timeout {})",
        std::process::id(),
        gofmt::duration(timeout)
    ));
    if last(cfg).is_none() {
        touch(cfg);
    }
    let mut last_rx = None;
    loop {
        if !containers
            .iter()
            .any(|name| docker::inspect(name).is_ok_and(|c| c.running()))
        {
            log("nothing running; watcher exiting".into());
            return Ok(());
        }
        if let Ok(rx) = inbound_bytes(&containers[0]) {
            if last_rx.is_some_and(|last| rx > last + WEB_TRAFFIC) {
                touch(cfg);
            }
            last_rx = Some(rx);
        }
        let idle = last(cfg).and_then(|t| t.elapsed().ok()).unwrap_or_default();
        if idle >= timeout {
            let idle = gofmt::duration(Duration::from_secs(idle.as_secs()));
            log(format!("idle for {idle}; stopping {}", containers.join(", ")));
            return stop();
        }
        thread::sleep(POLL_EVERY);
    }
}

/// The container's received bytes, from `docker stats`.
fn inbound_bytes(name: &str) -> Result<u64> {
    let out = docker::run(&["stats", "--no-stream", "--format", "{{.NetIO}}", name])?;
    let received = out.split('/').next().unwrap_or_default().trim();
    parse_size(received).with_context(|| format!("unknown size {received:?}"))
}

/// Parses docker's human sizes: "1.5kB", "3.2MB", "12B", "1GiB".
fn parse_size(s: &str) -> Option<u64> {
    let digits = s.find(|c: char| !c.is_ascii_digit() && c != '.')?;
    let unit = match &s[digits..] {
        "B" => 1.0,
        "kB" | "KB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        "TB" => 1e12,
        "KiB" => 1024.0,
        "MiB" => 1_048_576.0,
        "GiB" => 1_073_741_824.0,
        "TiB" => 1_099_511_627_776.0,
        _ => return None,
    };
    s[..digits].parse::<f64>().ok().map(|n| (n * unit) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docker_sizes() {
        for (text, want) in [
            ("1.5kB", Some(1500)),
            ("3.2MB", Some(3_200_000)),
            ("12B", Some(12)),
            ("1GiB", Some(1 << 30)),
            ("x", None),
            ("5", None),
        ] {
            assert_eq!(parse_size(text), want, "{text}");
        }
    }

    #[test]
    fn touch_moves_the_stamp() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::for_test(dir.path());
        assert!(last(&cfg).is_none());
        touch(&cfg);
        assert!(last(&cfg).unwrap().elapsed().unwrap_or_default() < Duration::from_secs(5));
    }
}
