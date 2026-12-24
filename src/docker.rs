//! A thin wrapper over the docker CLI. Shelling out keeps the binary small and
//! behaves the same on Linux, macOS and Windows (Docker Desktop), with no daemon
//! API versioning to track.
use crate::process;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fmt;
use std::fs::File;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

/// A container, network, volume or image that doesn't exist.
#[derive(Debug)]
pub struct NotFound(String);

impl fmt::Display for NotFound {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "not found: {}", self.0)
    }
}

impl std::error::Error for NotFound {}

pub fn is_not_found(e: &anyhow::Error) -> bool {
    e.is::<NotFound>()
}

/// `docker args...`. A unit test may only reach a docker its own fakes put
/// under the temp dir.
pub fn command<S: AsRef<std::ffi::OsStr>>(args: &[S]) -> Result<Command> {
    #[cfg(test)]
    if let Some(p) = crate::files::look_path("docker")
        && !p.starts_with(std::env::temp_dir())
    {
        bail!("refusing to run {} from a test: put a fake docker on PATH", p.display());
    }
    let mut c = process::command("docker");
    c.args(args).stdin(Stdio::null());
    Ok(c)
}

/// Runs `docker args...` and returns its trimmed stdout.
pub fn run<S: AsRef<str>>(args: &[S]) -> Result<String> {
    let args: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
    let out = command(&args)?
        .output()
        .with_context(|| format!("docker {}", args[0]))?;
    stdout(args[0], out)
}

/// `run` for at most `limit`: a daemon that hangs must not hang the caller.
pub fn run_within(limit: Duration, args: &[&str]) -> Result<String> {
    let out = process::output_within(command(args)?, limit).with_context(|| format!("docker {}", args[0]))?;
    stdout(args[0], out)
}

fn stdout(verb: &str, out: Output) -> Result<String> {
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).trim().into());
    }
    let msg = String::from_utf8_lossy(&out.stderr).trim().to_owned();
    if msg.contains("No such") || msg.contains("not found") {
        return Err(NotFound(msg).into());
    }
    bail!(
        "docker {verb}: {}",
        if msg.is_empty() { out.status.to_string() } else { msg }
    )
}

/// Runs a command in a running container and returns its stdout and exit
/// status. Docker's own failures have their own statuses: 126 when the command
/// cannot run, 127 when the image lacks it.
pub fn exec(name: &str, args: &[&str]) -> Result<(String, i32)> {
    let out = command(&[&["exec", name], args].concat())?
        .stderr(Stdio::null())
        .output()?;
    Ok((
        String::from_utf8_lossy(&out.stdout).into(),
        out.status.code().unwrap_or(-1),
    ))
}

/// Runs `docker args...` with its output going to `out`. Never stdout from MCP
/// code paths: there it's the protocol.
pub fn stream(out: &File, args: &[&str]) -> Result<()> {
    let status = command(args)?
        .stdout(out.try_clone()?)
        .stderr(out.try_clone()?)
        .status()?;
    if status.success() { Ok(()) } else { bail!("{status}") }
}

/// Reports whether the docker daemon is reachable.
pub fn available() -> Result<()> {
    if crate::files::look_path("docker").is_none() {
        bail!("docker CLI not found in PATH; install Docker Desktop or Docker Engine");
    }
    match run(&["version", "--format", "{{.Server.Version}}"]) {
        Ok(_) => Ok(()),
        Err(e) => bail!("docker daemon not reachable (is Docker running?): {e}"),
    }
}

/// The subset of `docker inspect` sonarless-mcp needs.
#[derive(Debug, Default)]
pub struct Container {
    pub name: String,
    /// The image reference the container was created from.
    pub image: String,
    /// The image ID the container runs.
    pub image_id: String,
    /// created, running, exited, ...
    pub status: String,
    /// The last run's exit status (meaningful once exited).
    pub exit_code: i32,
    /// When it last started, as the daemon prints it (RFC 3339), for `docker logs --since`.
    pub started_at: String,
    pub labels: BTreeMap<String, String>,
    pub mounts: Vec<Mount>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct Mount {
    /// volume, bind
    pub r#type: String,
    /// The volume's name (anonymous volumes have a hex name).
    pub name: String,
    pub destination: String,
}

impl Container {
    pub fn running(&self) -> bool {
        self.status == "running"
    }

    pub fn label(&self, name: &str) -> &str {
        self.labels.get(name).map_or("", String::as_str)
    }
}

/// The container, or a `NotFound` error.
pub fn inspect(name: &str) -> Result<Container> {
    #[derive(Default, Deserialize)]
    #[serde(default, rename_all = "PascalCase")]
    struct Raw {
        name: String,
        image: String,
        config: RawConfig,
        state: State,
        mounts: Option<Vec<Mount>>,
    }
    #[derive(Default, Deserialize)]
    #[serde(default, rename_all = "PascalCase")]
    struct RawConfig {
        image: String,
        labels: Option<BTreeMap<String, String>>,
    }
    #[derive(Default, Deserialize)]
    #[serde(default, rename_all = "PascalCase")]
    struct State {
        status: String,
        exit_code: i32,
        started_at: String,
    }
    let out = run(&["container", "inspect", name])?;
    let raw: Vec<Raw> = serde_json::from_str(&out).with_context(|| format!("parse docker inspect {name}"))?;
    let r = raw
        .into_iter()
        .next()
        .with_context(|| format!("parse docker inspect {name}: empty"))?;
    Ok(Container {
        name: r.name.trim_start_matches('/').into(),
        image: r.config.image,
        image_id: r.image,
        status: r.state.status,
        exit_code: r.state.exit_code,
        started_at: r.state.started_at,
        labels: r.config.labels.unwrap_or_default(),
        mounts: r.mounts.unwrap_or_default(),
    })
}

/// The local ID of an image reference, if it is pulled.
pub fn image_id(reference: &str) -> Option<String> {
    run(&["image", "inspect", "--format", "{{.Id}}", reference])
        .ok()
        .filter(|id| !id.is_empty())
}

/// Creates the network if missing.
pub fn ensure_network(name: &str) -> Result<()> {
    if run(&["network", "inspect", name]).is_err() {
        run(&["network", "create", name])?;
    }
    Ok(())
}

pub fn volume_exists(name: &str) -> bool {
    run(&["volume", "inspect", name]).is_ok()
}

pub fn start(name: &str) -> Result<()> {
    run(&["start", name]).map(drop)
}

/// A missing container is not an error for `stop` and `remove`.
fn unless_missing(r: Result<String>) -> Result<()> {
    match r {
        Err(e) if !is_not_found(&e) => Err(e),
        _ => Ok(()),
    }
}

pub fn stop(name: &str) -> Result<()> {
    unless_missing(run(&["stop", name]))
}

/// Force-removes a container and its anonymous volumes. Named volumes (the
/// server's data) are kept. The SonarQube image declares /opt/sonarqube/temp a
/// volume, so without -v every recreate of the server container left one
/// anonymous volume behind.
pub fn remove(name: &str) -> Result<()> {
    unless_missing(run(&["rm", "-fv", name]))
}

/// The containers (running or not) that carry `label` (a `key=value` filter).
pub fn names(label: &str) -> Result<Vec<String>> {
    let out = run(&[
        "ps",
        "-a",
        "--filter",
        &format!("label={label}"),
        "--format",
        "{{.Names}}",
    ])?;
    Ok(out.split_whitespace().map(Into::into).collect())
}

/// The memory each running container uses now, as docker prints it ("512MiB"),
/// by container name. Names that aren't running are left out.
pub fn memory(names: &[String]) -> Result<BTreeMap<String, String>> {
    if names.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut args = vec!["stats", "--no-stream", "--format", "{{.Name}}\t{{.MemUsage}}"];
    args.extend(names.iter().map(String::as_str));
    let used = |line: &str| {
        let (name, usage) = line.trim().split_once('\t')?;
        Some((name.to_owned(), usage.split('/').next()?.trim().to_owned()))
    };
    Ok(run(&args)?.lines().filter_map(used).collect())
}
