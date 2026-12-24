//! The running gateway records itself in the cache dir so `setup --remove` and
//! `stop --all` can stop it where no service manager does (Windows, or a gateway
//! Claude Code's helper started), and `status` can show it. Before stopping, the
//! pid is checked to still be a sonarless-mcp gateway: a pid the OS reused is
//! never touched. The Go versions read and wrote the same file.
use crate::config::Config;
use crate::idle::procs;
use crate::{files, gofmt, process};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::time::SystemTime;

#[derive(Debug, Deserialize, Serialize)]
pub struct Record {
    pub pid: u32,
    #[serde(default)]
    pub exe: String,
    #[serde(default, with = "gofmt::json_time")]
    pub started: Option<SystemTime>,
}

pub fn file(cfg: &Config) -> PathBuf {
    cfg.cache_dir.join("gateway.pid")
}

pub fn read(cfg: &Config) -> Option<Record> {
    let text = fs::read(file(cfg)).ok()?;
    serde_json::from_slice(&text).ok().filter(|r: &Record| r.pid > 0)
}

/// This process's record; dropping it deletes it, if it is still this process's.
pub struct Recorded<'a>(&'a Config);

impl<'a> Recorded<'a> {
    pub fn new(cfg: &'a Config) -> Result<Self> {
        let record = Record {
            pid: std::process::id(),
            exe: process::current_exe()
                .map(|e| e.display().to_string())
                .unwrap_or_default(),
            started: Some(SystemTime::now()),
        };
        files::replace(&file(cfg), &serde_json::to_vec(&record)?, 0o644)?;
        Ok(Self(cfg))
    }
}

impl Drop for Recorded<'_> {
    fn drop(&mut self) {
        if read(self.0).is_some_and(|r| r.pid == std::process::id()) {
            let _ = fs::remove_file(file(self.0));
        }
    }
}

impl Record {
    /// Whether the recorded process still runs `<exe> serve`.
    pub fn runs(&self, command_line: impl Fn(u32) -> Option<String>) -> bool {
        command_line(self.pid).is_some_and(|line| procs::same_program(&line, &self.exe, "serve"))
    }
}

/// Stops the gateway recorded in the cache dir, if that process is still a
/// sonarless-mcp gateway, and reports whether one was stopped.
pub fn stop(cfg: &Config) -> Result<bool> {
    let Some(record) = read(cfg) else { return Ok(false) };
    let stopped = if record.runs(procs::command_line) {
        terminate(record.pid).map(|()| true)
    } else {
        Ok(false)
    };
    let _ = fs::remove_file(file(cfg)); // stopped now, or stale
    stopped
}

/// Asks a process to stop: SIGTERM (the gateway drains requests) where there are
/// signals.
fn terminate(pid: u32) -> Result<()> {
    #[cfg(unix)]
    {
        use anyhow::Context;
        let pid = i32::try_from(pid).ok().and_then(rustix::process::Pid::from_raw);
        let pid = pid.context("not a process id")?;
        rustix::process::kill_process(pid, rustix::process::Signal::TERM)?;
    }
    #[cfg(not(unix))]
    {
        let out = process::command("taskkill")
            .args(["/F", "/PID", &pid.to_string()])
            .output()?;
        if !out.status.success() {
            anyhow::bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn only_a_process_that_is_still_the_gateway_is_stopped() {
        use std::os::unix::process::ExitStatusExt;
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::for_test(dir.path());
        assert!(!stop(&cfg).unwrap());
        fs::create_dir_all(&cfg.cache_dir).unwrap();
        // A shell called sonarless-mcp that runs a script called `verb`.
        let start = |verb: &str| {
            fs::write(dir.path().join(verb), "read line").unwrap();
            let mut cmd = std::process::Command::new("sh");
            std::os::unix::process::CommandExt::arg0(&mut cmd, "sonarless-mcp");
            cmd.arg(verb)
                .current_dir(dir.path())
                .stdin(std::process::Stdio::piped());
            let child = cmd.spawn().unwrap();
            // The kernel fills /proc/<pid>/cmdline a moment after exec.
            while procs::command_line(child.id()).is_none() {
                std::thread::yield_now();
            }
            let record = format!(
                r#"{{"pid":{},"exe":"/bin/sonarless-mcp","started":"2026-12-24T00:10:28.1-03:00"}}"#,
                child.id()
            );
            fs::write(file(&cfg), record).unwrap();
            child
        };
        let mut other = start("scan");
        assert!(!stop(&cfg).unwrap() && !file(&cfg).exists());
        assert!(
            other.try_wait().unwrap().is_none(),
            "stopped a process that is no gateway"
        );
        other.kill().unwrap();
        other.wait().unwrap();

        let mut gateway = start("serve");
        assert!(stop(&cfg).unwrap() && !file(&cfg).exists());
        assert_eq!(gateway.wait().unwrap().signal(), Some(15));
    }

    #[test]
    fn a_record_another_gateway_took_over_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::for_test(dir.path());
        drop(Recorded::new(&cfg).unwrap());
        assert!(read(&cfg).is_none());
        let mine = Recorded::new(&cfg).unwrap();
        assert_eq!(read(&cfg).unwrap().pid, std::process::id());
        fs::write(file(&cfg), r#"{"pid":1,"exe":"/b/sonarless-mcp"}"#).unwrap();
        drop(mine);
        assert_eq!(read(&cfg).unwrap().pid, 1);
    }
}
