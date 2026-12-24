//! Short-lived work records itself in the cache dir (procs/), so `status` can
//! list what runs on this machine: stdio bridges and scans. A record whose
//! process is gone, or whose pid now runs another program, is dropped. The files
//! are the Go versions' own, which may still be running during an upgrade.
use crate::config::Config;
use crate::{files, gofmt, process};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const KIND_SHIM: &str = "shim";
pub const KIND_SCAN: &str = "scan";
/// A scan waiting for the server to start.
pub const WAITING: &str = "waiting";
/// A scan whose scanner runs, or whose report the server processes.
pub const SCANNING: &str = "scanning";

/// One running stdio bridge or scan.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Proc {
    pub kind: String,
    pub pid: u32,
    pub exe: String,
    #[serde(with = "gofmt::json_time")]
    pub started: Option<SystemTime>,
    /// The process's command: mcp, scan, serve.
    pub verb: String,
    /// Scans: waiting, scanning.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub state: String,
    /// The project root.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub workspace: String,
    /// Scans: the project key.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub project: String,
    /// Scans: cli, maven, gradle, dotnet.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub scanner: String,
}

fn dir(cfg: &Config) -> PathBuf {
    cfg.cache_dir.join("procs")
}

/// A registered process; dropping it removes the record.
pub struct Record {
    file: PathBuf,
    proc: Proc,
}

/// Records `p` as this process, started now. Records name workspaces, so they are
/// readable by the user only.
pub fn register(cfg: &Config, mut p: Proc) -> std::io::Result<Record> {
    let now = SystemTime::now();
    p.pid = std::process::id();
    p.exe = crate::process::current_exe()
        .map(|e| e.display().to_string())
        .unwrap_or_default();
    p.verb = std::env::args().nth(1).unwrap_or_default();
    p.started = Some(now);
    files::create_private_dir(&dir(cfg))?;
    let _ = files::chmod(&dir(cfg), 0o700); // made by an older build with 0755
    let nanos = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let r = Record {
        file: dir(cfg).join(format!("{}-{}-{nanos}.json", p.kind, p.pid)),
        proc: p,
    };
    r.write()?;
    Ok(r)
}

impl Record {
    fn write(&self) -> std::io::Result<()> {
        files::write_private(&self.file, &serde_json::to_vec(&self.proc)?)
    }

    /// Records a new state.
    pub fn update(&mut self, state: &str) {
        self.proc.state = state.into();
        let _ = self.write();
    }
}

impl Drop for Record {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.file);
    }
}

/// The recorded processes of the given kinds that still run, oldest first; the
/// records of those that don't are deleted. The OS is asked about all their pids
/// at once.
pub fn running(cfg: &Config, kinds: &[&str]) -> Vec<Proc> {
    running_among(cfg, kinds, command_lines)
}

fn running_among(cfg: &Config, kinds: &[&str], ask: impl Fn(&[u32]) -> HashMap<u32, String>) -> Vec<Proc> {
    let mut found: Vec<(PathBuf, Proc)> = vec![];
    for entry in fs::read_dir(dir(cfg)).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".json") || !kinds.iter().any(|k| name.starts_with(&format!("{k}-"))) {
            continue;
        }
        let Ok(text) = fs::read(entry.path()) else { continue };
        match serde_json::from_slice::<Proc>(&text) {
            Ok(p) if p.pid > 0 => found.push((entry.path(), p)),
            _ => drop(fs::remove_file(entry.path())),
        }
    }
    if found.is_empty() {
        return vec![];
    }
    let lines = ask(&found.iter().map(|(_, p)| p.pid).collect::<Vec<_>>());
    found.retain(|(file, p)| {
        let runs = lines.get(&p.pid).is_some_and(|l| same_program(l, &p.exe, &p.verb));
        if !runs {
            let _ = fs::remove_file(file);
        }
        runs
    });
    let mut out: Vec<_> = found.into_iter().map(|(_, p)| p).collect();
    out.sort_by_key(|p| p.started);
    out
}

/// Waits until a process a test started shows as `<exe> <verb>`: right after its
/// start the OS may still show the test's own command line, or none.
#[cfg(all(test, unix))]
pub fn await_program(pid: u32, exe: &str, verb: &str) {
    while !command_line(pid).is_some_and(|l| same_program(&l, exe, verb)) {
        std::thread::yield_now();
    }
}

/// Whether a command line runs `<exe> <verb> ...`: its program (argv[0]) is exe,
/// or a file of the same name (on PATH, a symlink; Windows names compare
/// case-insensitively, ".exe" optional), and its first argument is verb. Merely
/// mentioning sonarless-mcp in the arguments of another program does not count.
pub fn same_program(cmdline: &str, exe: &str, verb: &str) -> bool {
    let cmdline = cmdline.trim();
    if cmdline.is_empty() || exe.is_empty() || verb.is_empty() {
        return false;
    }
    let (prog, rest) = if let Some(quoted) = cmdline.strip_prefix('"') {
        // Windows quotes a program path with spaces.
        match quoted.split_once('"') {
            Some(split) => split,
            None => return false,
        }
    } else if cmdline
        .get(..exe.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(exe))
        && cmdline[exe.len()..].starts_with(' ')
    {
        cmdline.split_at(exe.len()) // a path with spaces, unquoted (/proc)
    } else {
        cmdline.split_once(' ').unwrap_or((cmdline, ""))
    };
    rest.split_whitespace().next() == Some(verb) && program_name(prog) == program_name(exe)
}

/// A program path's file name, lower case, without ".exe".
fn program_name(p: &str) -> String {
    let name = p.rsplit(['/', '\\']).next().unwrap_or(p).to_lowercase();
    name.strip_suffix(".exe").unwrap_or(&name).into()
}

/// A running process's command line, unless it is gone or the OS won't say.
pub fn command_line(pid: u32) -> Option<String> {
    command_lines(&[pid]).remove(&pid)
}

/// The command lines of the pids that still run, in one OS query (one PowerShell
/// start on Windows, not one per pid).
pub fn command_lines(pids: &[u32]) -> HashMap<u32, String> {
    if pids.is_empty() {
        return HashMap::new();
    }
    if cfg!(target_os = "linux") {
        let line = |pid: &u32| {
            let raw = fs::read(Path::new("/proc").join(pid.to_string()).join("cmdline")).ok()?;
            let text = String::from_utf8_lossy(&raw).replace('\0', " ").trim().to_owned();
            Some((*pid, text)).filter(|(_, l)| !l.is_empty())
        };
        return pids.iter().filter_map(line).collect();
    }
    let ids: Vec<_> = pids.iter().map(u32::to_string).collect();
    let out = if cfg!(windows) {
        let filter = format!("ProcessId={}", ids.join(" OR ProcessId="));
        let script = format!(
            "Get-CimInstance Win32_Process -Filter '{filter}' | ForEach-Object {{ \"$($_.ProcessId)`t$($_.CommandLine)\" }}"
        );
        process::command("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .output()
    } else {
        process::command("ps")
            .args(["-o", "pid=,command=", "-p", &ids.join(",")])
            .output()
    };
    out.map(|o| parse_lines(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default()
}

/// Reads "<pid><blank or tab><command line>" lines.
fn parse_lines(text: &str) -> HashMap<u32, String> {
    let parse = |line: &str| {
        let (pid, cmd) = line.trim().split_once([' ', '\t'])?;
        Some((pid.parse().ok()?, cmd.trim().to_owned())).filter(|(_, cmd)| !cmd.is_empty())
    };
    text.lines().filter_map(parse).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_program_by_any_spelling() {
        let exe = "/opt/my tools/sonarless-mcp";
        for (line, want) in [
            ("/opt/my tools/sonarless-mcp mcp /w", true),
            ("sonarless-mcp mcp", true),
            (r#""C:\Program Files\Sonarless-MCP.exe" mcp"#, true),
            ("sonarless-mcp serve", false),
            ("vim sonarless-mcp mcp", false),
            ("sonarless-mcp", false),
            ("", false),
        ] {
            assert_eq!(same_program(line, exe, "mcp"), want, "{line}");
        }
    }

    #[test]
    fn go_records_are_read_and_dead_ones_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = Config::for_test(tmp.path());
        fs::create_dir_all(dir(&cfg)).unwrap();
        let record = |pid: u32, started: &str| {
            let text = format!(
                r#"{{"kind":"shim","pid":{pid},"exe":"/b/sonarless-mcp","started":"{started}","verb":"mcp","workspace":"/w"}}"#
            );
            fs::write(dir(&cfg).join(format!("shim-{pid}-1.json")), text).unwrap();
        };
        record(7, "2026-12-24T00:10:28.123456789-03:00");
        record(8, "2026-12-24T00:09:28-03:00");
        record(9, "2026-12-24T00:09:28-03:00");
        let alive = |_: &[u32]| [(7, "/b/sonarless-mcp mcp".into()), (8, "sonarless-mcp mcp".into())].into();
        let got = running_among(&cfg, &[KIND_SHIM], alive);
        assert_eq!(got.iter().map(|p| p.pid).collect::<Vec<_>>(), [8, 7]);
        assert_eq!(fs::read_dir(dir(&cfg)).unwrap().count(), 2);
    }

    #[test]
    fn a_record_goes_away_with_its_process() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = Config::for_test(tmp.path());
        let r = register(
            &cfg,
            Proc {
                kind: KIND_SCAN.into(),
                ..Proc::default()
            },
        )
        .unwrap();
        assert_eq!(fs::read_dir(dir(&cfg)).unwrap().count(), 1);
        drop(r);
        assert_eq!(fs::read_dir(dir(&cfg)).unwrap().count(), 0);
    }
}
