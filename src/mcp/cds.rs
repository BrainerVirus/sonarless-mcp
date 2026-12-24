//! AppCDS for the MCP server's JVM (measured in docs/performance.md): a static class-data archive built for one MCP image
//! and one set of JVM options. A start never waits for it. With no finished archive the container starts plain and a
//! one-off container (<instance>-cds, the name is the mutex) builds one afterwards; the next start of the MCP container
//! maps it. The archive lives in the named volume <instance>-cds, mounted read-only, and the JVM runs with -Xshare:auto,
//! so a missing, stale or corrupt archive costs startup time, never the start.
use super::Container;
use super::container::{instance_label, java_opts, push_env, server_env};
use crate::config::{self, Config};
use crate::sonar::LABEL_MANAGED;
use crate::{docker, files, gofmt};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::io::{ErrorKind, Read};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

// Archive states, as `status` and sonarless_status report them.

/// SONARLESS_MCP_APPCDS=false.
pub const DISABLED: &str = "disabled";
/// No archive for this image and options yet.
pub const NONE: &str = "none";
/// The one-off build container is running.
pub const BUILDING: &str = "building";
/// Built; the MCP container maps it from its next start.
pub const READY: &str = "ready";
/// The running MCP container was started with it.
pub const USED: &str = "used";
/// The build failed or the JVM rejected the archive.
pub const FAILED: &str = "failed";

/// The archive key an MCP container was created with (empty: none).
pub const LABEL: &str = "sonarless-mcp.cds";
/// Marks the build container with the key it builds.
const LABEL_BUILD: &str = "sonarless-mcp.cds-build";
/// Where the MCP container sees the volume (read-only).
const MOUNT: &str = "/cds";
/// Where the build container mounts the volume: the image's own writable dir, so
/// Docker gives a fresh volume that dir's owner (the image's user, appuser
/// 100:101) without a root container.
const BUILD_DIR: &str = "/app/storage";
/// How long a failed build or a rejected archive is left alone before the next
/// start tries again; a new image or new JVM options (another key) are tried at once.
const RETRY: Duration = Duration::from_secs(24 * 60 * 60);
/// Ends a build that hangs (it takes about 15 s).
const BUILD_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// How often `rebuild` looks at the build container.
const POLL: Duration = Duration::from_secs(1);
/// The most container output kept to look for one line in.
const MAX_LOGS: u64 = 8 << 20;

/// The archive state of the local MCP server.
#[derive(Debug, PartialEq, Serialize)]
pub struct Status {
    pub state: &'static str,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub key: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub detail: String,
}

impl Status {
    fn new(state: &'static str, key: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            state,
            key: key.into(),
            detail: detail.into(),
        }
    }
}

/// "used", "failed: why".
impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(self.state)?;
        if self.detail.is_empty() {
            return Ok(());
        }
        write!(f, ": {}", self.detail)
    }
}

/// The last build's outcome, <cache dir>/<instance>-cds.json.
#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct Record {
    key: String,
    /// READY or FAILED; empty once the archive's volume is gone.
    state: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    detail: String,
    #[serde(with = "gofmt::json_time")]
    at: Option<SystemTime>,
    /// The start (`started_at`) of the local MCP container whose JVM was seen
    /// mapping the archive: `used` is confirmed, not assumed.
    #[serde(skip_serializing_if = "String::is_empty")]
    mapped: String,
}

impl Record {
    fn ready(key: &str) -> Self {
        Self {
            key: key.into(),
            state: READY.into(),
            ..Self::default()
        }
    }

    fn failed(key: &str, detail: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            state: FAILED.into(),
            detail: detail.into(),
            ..Self::default()
        }
    }

    fn file(cfg: &Config) -> PathBuf {
        cfg.cache_dir.join(format!("{}.json", cfg.cds_name()))
    }

    fn read(cfg: &Config) -> Self {
        std::fs::read(Self::file(cfg))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    /// Best effort: without a record the next start builds again.
    fn write(mut self, cfg: &Config) {
        self.at.get_or_insert_with(SystemTime::now);
        let Ok(mut json) = serde_json::to_string(&self) else {
            return;
        };
        // Go's encoding/json escapes these; outside strings JSON has none of them.
        for c in ['<', '>', '&', '\u{2028}', '\u{2029}'] {
            if json.contains(c) {
                json = json.replace(c, &format!("\\u{:04x}", u32::from(c)));
            }
        }
        let _ = files::replace(&Self::file(cfg), json.as_bytes(), 0o644);
    }

    fn is(&self, key: &str, state: &str) -> bool {
        self.key == key && self.state == state
    }
}

/// Whether `t` is at least `age` ago.
fn older_than(t: SystemTime, age: Duration) -> bool {
    t.elapsed().is_ok_and(|e| e >= age)
}

/// Names the archive of one image and one set of JVM options: an archive only
/// fits the jar it was dumped from, and the dump must run with the options of the
/// runs that map it.
fn key(image_id: &str, opts: &str) -> String {
    let id = image_id.strip_prefix("sha256:").unwrap_or(image_id);
    let id = id.get(..12).unwrap_or(id);
    let opts: Vec<_> = opts.split_whitespace().collect();
    format!("{id}-{}", files::sha256_hex(opts.join(" ").as_bytes(), 4))
}

/// The archive's path inside the MCP container.
fn archive(key: &str) -> String {
    format!("{MOUNT}/{key}.jsa")
}

/// The volume of the archives, as the MCP container mounts it: a named volume,
/// not a bind mount, is the same on Docker Desktop and with Windows paths.
pub(super) fn run_mount(cfg: &Config) -> String {
    format!("type=volume,src={},dst={MOUNT},readonly", cfg.cds_name())
}

/// The JVM options of a run that maps the archive. -Xshare:auto (the JVM's
/// default, spelled out) runs without the archive when it does not fit, instead of
/// failing the start; -XX:+VerifySharedSpaces checksums it first (about 60 ms), so
/// a corrupt archive is rejected the same way instead of being mapped.
pub(super) fn run_opts(opts: &str, key: &str) -> String {
    format!(
        "{opts} -XX:SharedArchiveFile={} -Xshare:auto -XX:+VerifySharedSpaces",
        archive(key)
    )
    .trim()
    .into()
}

/// What one start does about the archive.
#[derive(Debug, PartialEq)]
pub(super) enum Plan {
    /// AppCDS is off, or there is no archive to map and no reason to build one now.
    Plain,
    /// A finished archive for this key exists: map it.
    Use(String),
    /// None and none on its way: build one after the start.
    Build(String),
}

impl Plan {
    /// Decides what a start of an MCP container running `image_id` does about the
    /// archive. For the archive's owner, the local container, it first settles the
    /// last build (see `reap`) and may reset the record; any other container only
    /// reads the record and maps a ready archive, so a remote never changes what
    /// the local container sees.
    pub(super) fn for_start(cfg: &Config, image_id: &str, owner: bool) -> Self {
        if !cfg.bool(config::MCP_APPCDS) || image_id.is_empty() {
            return Self::Plain;
        }
        let key = key(image_id, java_opts(cfg));
        let record = if owner {
            match reap(cfg) {
                Some(record) => record,
                None => return Self::Plain, // a build is running
            }
        } else {
            Record::read(cfg)
        };
        if record.is(&key, READY) {
            if docker::volume_exists(&cfg.cds_name()) {
                return Self::Use(key);
            }
            if owner {
                Record::default().write(cfg); // the volume was removed: build again
            }
        }
        let wait = record.is(&key, FAILED) && record.at.is_some_and(|at| !older_than(at, RETRY));
        if owner && !wait { Self::Build(key) } else { Self::Plain }
    }

    /// The value of the container's `LABEL`.
    pub(super) fn label(&self) -> &str {
        match self {
            Self::Use(key) => key,
            _ => "",
        }
    }
}

/// The build container as it is now.
struct Build {
    key: String,
    started_at: String,
    /// The record a finished one leaves; none while it runs.
    outcome: Option<Record>,
}

impl Build {
    /// Reads the build container without changing anything.
    fn find(cfg: &Config) -> Option<Self> {
        let c = docker::inspect(&cfg.cds_name()).ok()?;
        let key = c.label(LABEL_BUILD).to_owned();
        if key.is_empty() {
            return None;
        }
        let outcome = if c.running() {
            None
        } else if c.status == "created" {
            // Never started (docker run failed): nothing to settle.
            Some(Record::failed(&key, "the build container did not start"))
        } else if c.exit_code == 0 {
            Some(Record::ready(&key))
        } else {
            let mut detail = format!("the build exited with status {}", c.exit_code);
            let logs = container_logs(&cfg.cds_name(), None);
            if let Some(line) = logs.trim().lines().next_back() {
                detail += &format!(": {}", line.trim());
            }
            Some(Record::failed(&key, detail))
        };
        Some(Self {
            key,
            started_at: c.started_at,
            outcome,
        })
    }

    fn running(cfg: &Config) -> bool {
        Self::find(cfg).is_some_and(|b| b.outcome.is_none())
    }
}

/// Records the outcome of a finished build and removes its container, ends a build
/// that hangs, and returns the record; none while a build runs.
fn reap(cfg: &Config) -> Option<Record> {
    if let Some(build) = Build::find(cfg) {
        let outcome = match build.outcome {
            Some(outcome) => outcome,
            None => {
                let started = gofmt::parse_rfc3339(&build.started_at);
                if !started.is_some_and(|t| older_than(t, BUILD_TIMEOUT)) {
                    return None;
                }
                let limit = gofmt::duration(BUILD_TIMEOUT);
                Record::failed(&build.key, format!("the build took longer than {limit}"))
            }
        };
        outcome.write(cfg);
        let _ = docker::remove(&cfg.cds_name());
    }
    Some(Record::read(cfg))
}

/// A container's output, stdout and stderr, since an RFC 3339 time (none: all of it).
fn container_logs(name: &str, since: Option<&str>) -> String {
    let mut args = vec!["logs"];
    args.extend(since.into_iter().flat_map(|t| ["--since", t]));
    args.push(name);
    let read = || -> Result<Vec<u8>> {
        let (reader, writer) = std::io::pipe()?;
        let mut command = docker::command(&args)?;
        command.stdout(writer.try_clone()?).stderr(writer);
        let mut child = command.spawn()?;
        drop(command); // its ends of the pipe would keep the read below waiting
        let mut out = vec![];
        let read = reader.take(MAX_LOGS).read_to_end(&mut out); // closes the pipe, which ends a longer output
        child.wait()?;
        read?;
        Ok(out)
    };
    String::from_utf8_lossy(&read().unwrap_or_default()).into()
}

/// The JVM's first complaint about the archive in a run's output (none when it
/// mapped it): with -Xshare:auto every reason to run without it (a changed jar, a
/// bad checksum, a truncated file) is a [warning][cds] line.
fn rejection(logs: &str) -> Option<&str> {
    logs.lines()
        .find(|l| l.contains("][cds") && (l.contains("[warning]") || l.contains("[error]")))
        .map(str::trim)
}

/// Looks at the start of the local container, created or started with the archive
/// `key`: a rejection in the JVM's log, else whether the JVM maps the file. A
/// rejected or unmapped archive is recorded as failed, so the next start runs plain
/// and the status says why; a mapped one confirms `used`.
pub(super) fn check(m: &Container, key: &str) {
    let name = m.name();
    let Ok(c) = docker::inspect(&name) else { return };
    let logs = container_logs(&name, Some(&c.started_at).filter(|t| !t.is_empty()).map(String::as_str));
    let why = if let Some(line) = rejection(&logs) {
        format!("the JVM did not use the archive: {line}")
    } else {
        match mapped(&name, key) {
            Err(unknown) => {
                (m.log)(&format!(
                    "Could not check that {name} maps the MCP class-data archive: {unknown}"
                ));
                return;
            }
            Ok(true) => {
                let mut record = Record::read(&m.cfg);
                if record.is(key, READY) {
                    record.mapped = c.started_at;
                    record.write(&m.cfg);
                }
                return;
            }
            Ok(false) => format!(
                "the JVM did not map {} (the file is missing or unreadable)",
                archive(key)
            ),
        }
    };
    (m.log)(&format!(
        "MCP class-data archive not used ({why}); {name} runs without it"
    ));
    Record::failed(key, why).write(&m.cfg);
}

/// Whether a process in the running container maps the archive. One busybox sh and
/// grep over /proc/*/maps does it; an image without them is read with cat alone:
/// the JVM is the child of Docker's init (PID 1, --init). The error says why
/// neither worked.
fn mapped(name: &str, key: &str) -> Result<bool, String> {
    let path = archive(key);
    let grep = format!("grep -l -F '{path}' /proc/[0-9]*/maps 2>/dev/null");
    let (out, status) = docker::exec(name, &["sh", "-c", &grep]).map_err(|e| format!("{e:#}"))?;
    match status {
        _ if !out.trim().is_empty() => return Ok(true),
        1 | 2 => return Ok(false), // grep ran and found nothing
        126 | 127 => {}
        _ => return Err(format!("docker exec exited with status {status}")),
    }
    let cat = |file: &str| match docker::exec(name, &["cat", file]) {
        Ok((out, 0)) => Some(out),
        _ => None,
    };
    let children =
        cat("/proc/1/task/1/children").ok_or("the image has neither sh and grep nor cat to read /proc with")?;
    Ok(children
        .split_whitespace()
        .any(|pid| cat(&format!("/proc/{pid}/maps")).is_some_and(|maps| maps.contains(&path))))
}

/// Starts the one-off container that builds the archive for `key`, unless one
/// already runs (its fixed name is the lock between processes). It returns at once:
/// the build takes about 15 s and the MCP server is already up.
pub(super) fn start_build(m: &Container, key: &str) {
    let cfg = &m.cfg;
    let name = cfg.cds_name();
    let managed = format!("{LABEL_MANAGED}=true");
    let volume = [
        "volume",
        "create",
        "--label",
        &managed,
        "--label",
        &instance_label(cfg),
        &name,
    ];
    if let Err(e) = docker::run(&volume) {
        Record::failed(key, format!("{e:#}")).write(cfg);
        return;
    }
    let image_id = docker::image_id(&m.image).unwrap_or_default();
    let mut args: Vec<String> = [
        "run",
        "-d",
        "--init",
        "--name",
        &name,
        "--network",
        cfg.network(),
        "--label",
        &managed,
        "--label",
        &format!("{LABEL_BUILD}={key}"),
        "--mount",
        &format!("type=volume,src={name},dst={BUILD_DIR}"),
    ]
    .map(Into::into)
    .into();
    push_env(
        &mut args,
        [
            "SONARQUBE_TRANSPORT=http".into(),
            "SONARQUBE_HTTP_HOST=127.0.0.1".into(),
            format!("SONARQUBE_URL={}", m.sonar_url),
            "SONARQUBE_LOG_TO_FILE_DISABLED=true".into(),
            "STORAGE_PATH=/tmp/storage".into(), // the volume holds archives only
            format!("CDS_DIR={BUILD_DIR}"),
            format!("CDS_KEY={key}"),
            format!("CDS_OPTS={}", java_opts(cfg)),
        ],
    );
    push_env(&mut args, server_env(cfg));
    args.extend(["--entrypoint", "sh", &image_id, "-c", BUILD_SCRIPT].map(Into::into));
    match docker::run(&args) {
        Ok(_) => (m.log)(&format!(
            "Building the MCP class-data archive in the background ({name})..."
        )),
        Err(e) if e.to_string().contains("already in use") => {} // another process started the build first
        Err(e) => {
            let _ = docker::remove(&name);
            Record::failed(key, format!("{e:#}")).write(cfg);
        }
    }
}

/// Runs in the build container (the MCP image's busybox sh): a training start of
/// the MCP server that lists the classes it loads, then -Xshare:dump with the same
/// options into a temporary file, a test map of the result, and a rename, so the
/// MCP container only ever sees a whole archive. It removes every other archive
/// (only the current image's is kept) and any temporary file a killed build left.
/// The training start needs SonarQube: the server checks it before it answers
/// /health.
const BUILD_SCRIPT: &str = r#"set -u
d=$CDS_DIR key=$CDS_KEY
jar=${CDS_JAR:-/app/sonarqube-mcp-server.jar}
out="$d/$key.jsa" tmp="$d/.$key.jsa.tmp" lst="$d/.$key.classes"
fail() { echo "cds: $*" >&2; exit 1; }
# A finished background job stays a zombie until waited for, and kill -0
# still reaches a zombie; /proc tells them apart (kill -0 where there is none).
alive() {
  if [ -d /proc/self ]; then
    [ -r "/proc/$1/status" ] && ! grep -q '^State:[[:space:]]*Z' "/proc/$1/status"
  else
    kill -0 "$1" 2>/dev/null
  fi
}
rm -f "$d"/.*.tmp "$d"/.*.classes
trap 'rm -f "$tmp" "$lst"' EXIT
JAVA_TOOL_OPTIONS="$CDS_OPTS -XX:DumpLoadedClassList=$lst" ${CDS_ENTRYPOINT:-/usr/local/bin/docker-entrypoint} >/tmp/cds-train.log 2>&1 &
pid=$!
i=0
until wget -q -O /dev/null "${CDS_HEALTH:-http://127.0.0.1:8080}/health" 2>/dev/null; do
  i=$((i + 1))
  if [ "$i" -gt "${CDS_TRIES:-600}" ] || ! alive "$pid"; then
    tail -n 3 /tmp/cds-train.log >&2
    kill "$pid" 2>/dev/null
    fail "the training start never answered /health (is SonarQube reachable?)"
  fi
  sleep 0.2
done
wget -q -O /dev/null --header 'Content-Type: application/json' --header 'Accept: application/json, text/event-stream' \
  --post-data '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"sonarless-cds","version":"0"}}}' \
  "${CDS_HEALTH:-http://127.0.0.1:8080}/mcp" 2>/dev/null
kill "$pid"
wait "$pid"
[ -s "$lst" ] || fail "the training start wrote no class list"
java $CDS_OPTS -Xshare:dump -XX:SharedClassListFile="$lst" -XX:SharedArchiveFile="$tmp" -cp "$jar" >/tmp/cds-dump.log 2>&1 ||
  { tail -n 3 /tmp/cds-dump.log >&2; fail "the dump failed"; }
java $CDS_OPTS -Xshare:on -XX:+VerifySharedSpaces -XX:SharedArchiveFile="$tmp" -cp "$jar" -version >/dev/null 2>&1 ||
  fail "the new archive does not map"
mv -f "$tmp" "$out" || fail "could not publish the archive"
for f in "$d"/*.jsa; do [ "$f" = "$out" ] || rm -f "$f"; done
echo "cds: built $out from $(wc -l <"$lst") classes"
"#;

/// The local MCP server's archive state, for `status` and sonarless_status. It
/// changes nothing: a finished build is settled by the next start.
pub fn status(cfg: &Config) -> Status {
    if !cfg.bool(config::MCP_APPCDS) {
        return Status::new(DISABLED, "", format!("{}=false", config::MCP_APPCDS));
    }
    let key = docker::image_id(cfg.get(config::MCP_IMAGE)).map_or_else(String::new, |id| key(&id, java_opts(cfg)));
    let record = match Build::find(cfg) {
        Some(Build {
            key,
            started_at,
            outcome: None,
        }) => return Status::new(BUILDING, key, format!("started {started_at}")),
        Some(Build {
            outcome: Some(outcome), ..
        }) => outcome,
        None => Record::read(cfg),
    };
    if record.key.is_empty() || record.key != key {
        return Status::new(NONE, key, "built in the background after the next MCP start");
    }
    if record.state == FAILED {
        let detail = format!(
            "{}; tried again after {} or with a new image",
            record.detail,
            retry_time(record.at)
        );
        return Status::new(FAILED, key, detail);
    }
    match docker::inspect(&cfg.mcp_container()) {
        Ok(c) if c.running() && c.label(LABEL) == key => {
            if !record.mapped.is_empty() && record.mapped == c.started_at {
                return Status::new(USED, key, "");
            }
            let detail = "the running MCP server was started with it, but its JVM was not seen mapping it; checked again at its next start";
            Status::new(READY, key, detail)
        }
        _ => Status::new(READY, key, "the MCP server uses it from its next start"),
    }
}

/// When a failure recorded `at` is tried again, in local time. A build no start has
/// settled yet has no time, which Go prints as its zero time.
fn retry_time(at: Option<SystemTime>) -> String {
    at.and_then(|at| jiff::Timestamp::try_from(at.checked_add(RETRY)?).ok())
        .map_or_else(
            || "0001-01-02 00:00:00".into(),
            |t| {
                let local = jiff::tz::TimeZone::system().to_datetime(t);
                local.strftime("%Y-%m-%d %H:%M:%S").to_string()
            },
        )
}

/// Drops the archive record and builds the archive for the current MCP image and
/// JVM options now, in the background build container; with `wait` it returns once
/// the build ended. The SonarQube server must be up (the training start needs it).
/// The MCP container `m` maps the new archive from its next start.
pub fn rebuild(m: &Container, wait: bool) -> Result<Status> {
    let cfg = &m.cfg;
    if !cfg.bool(config::MCP_APPCDS) {
        bail!("the MCP class-data archive is off ({}=false)", config::MCP_APPCDS);
    }
    let Some(image_id) = docker::image_id(&m.image) else {
        bail!("MCP image {} is not pulled yet; use the MCP server once first", m.image);
    };
    let lock = files::lock(&cfg.cache_dir, &format!("{}.lock", m.name()))?;
    if !Build::running(cfg) {
        let _ = docker::remove(&cfg.cds_name()); // a finished build's container
        if let Err(e) = std::fs::remove_file(Record::file(cfg))
            && e.kind() != ErrorKind::NotFound
        {
            return Err(e.into());
        }
        start_build(m, &key(&image_id, java_opts(cfg)));
    }
    drop(lock);
    let deadline = Instant::now() + BUILD_TIMEOUT;
    while wait && Instant::now() < deadline {
        if !Build::running(cfg) {
            reap(cfg);
            break;
        }
        std::thread::sleep(POLL);
    }
    Ok(status(cfg))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::mcp::container::testing::{Docker, IMAGE_ID, STARTED, with_docker};
    use crate::sonar::LABEL_SPEC;

    fn key_of(c: &Container) -> String {
        key(IMAGE_ID, java_opts(&c.cfg))
    }

    /// Instance sltest's local container, with its archive finished.
    fn with_archive(d: &Docker) -> (Container, String) {
        let c = d.local(&[]);
        let key = key_of(&c);
        d.write("v/sltest-cds", "");
        Record::ready(&key).write(&c.cfg);
        (c, key)
    }

    /// The record Go 0.24.1 writes once it saw the archive mapped.
    #[test]
    fn a_record_go_wrote_is_used_and_not_rebuilt() {
        with_docker(|d| {
            let c = d.local(&[]);
            let key = key_of(&c);
            d.write("v/sltest-cds", "");
            std::fs::create_dir_all(&c.cfg.cache_dir).unwrap();
            let go = format!(
                r#"{{"key":"{key}","state":"ready","at":"2026-11-25T07:00:00.123456789-03:00","mapped":"2026-11-25T10:00:00Z"}}"#
            );
            std::fs::write(Record::file(&c.cfg), go).unwrap();
            c.ensure().unwrap();
            let run = d.run_of("sltest-mcp").unwrap();
            assert!(run.contains(&format!("-XX:SharedArchiveFile=/cds/{key}.jsa")), "{run}");
            assert_eq!(d.run_of("sltest-cds"), None);
            assert_eq!(status(&c.cfg).state, USED);
            let record = std::fs::read_to_string(Record::file(&c.cfg)).unwrap();
            assert!(record.ends_with(&format!(r#","mapped":"{STARTED}"}}"#)), "{record}");
        });
    }

    #[test]
    fn a_record_is_written_in_gos_form() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::for_test(dir.path());
        let mut record = Record::failed("k", "a <b> & \"c\"");
        record.at = gofmt::parse_rfc3339("2026-11-25T10:00:00.5Z");
        let at = gofmt::rfc3339_nano(record.at.unwrap());
        record.write(&cfg);
        assert_eq!(
            std::fs::read_to_string(Record::file(&cfg)).unwrap(),
            format!(r#"{{"key":"k","state":"failed","detail":"a \u003cb\u003e \u0026 \"c\"","at":"{at}"}}"#)
        );
        assert_eq!(Record::read(&cfg).detail, "a <b> & \"c\"");
    }

    #[test]
    fn no_archive_starts_plain_then_builds_in_the_background() {
        with_docker(|d| {
            let c = d.local(&[]);
            c.ensure().unwrap();
            let run = d.run_of("sltest-mcp").unwrap();
            assert!(!run.contains("SharedArchiveFile") && !run.contains("--mount"), "{run}");
            let build = d.run_of("sltest-cds").unwrap();
            assert!(d.index("run -d --init --name sltest-mcp ") < d.index("run -d --init --name sltest-cds "));
            assert!(!build.contains(" -p "), "the build container publishes a port");
            let s = status(&c.cfg);
            assert_eq!((s.state, s.key), (BUILDING, key_of(&c)));
        });
    }

    #[test]
    fn a_finished_archive_is_used_on_the_next_start() {
        with_docker(|d| {
            let (c, key) = with_archive(d);
            // Stopped, created plain before the archive existed.
            d.container("sltest-mcp", "exited", 143, &[(LABEL_SPEC, &c.spec())]);
            c.ensure().unwrap();
            let run = d.run_of("sltest-mcp").unwrap();
            for want in [
                format!(" --label sonarless-mcp.cds={key} "),
                " --mount type=volume,src=sltest-cds,dst=/cds,readonly ".into(),
                format!("-XX:SharedArchiveFile=/cds/{key}.jsa -Xshare:auto -XX:+VerifySharedSpaces "),
            ] {
                assert!(run.contains(&want), "no {want:?} in {run}");
            }
            assert_eq!(d.run_of("sltest-cds"), None);
            assert_eq!(status(&c.cfg).state, USED);
        });
    }

    #[test]
    fn a_running_container_is_not_swapped_for_an_archive() {
        with_docker(|d| {
            let (c, _) = with_archive(d);
            d.container("sltest-mcp", "running", 0, &[(LABEL_SPEC, &c.spec())]);
            c.ensure().unwrap();
            assert_eq!(d.run_of("sltest-mcp"), None);
            assert_eq!(status(&c.cfg).state, READY);
        });
    }

    #[test]
    fn a_rejected_archive_falls_back_to_plain() {
        with_docker(|d| {
            for warning in [
                "[0.056s][warning][cds] /app/sonarqube-mcp-server.jar timestamp has changed.",
                "[0.020s][warning][cds] Checksum verification failed.",
                "[0.003s][warning][cds] The shared archive file has been truncated.",
            ] {
                d.reset();
                let (c, key) = with_archive(d);
                let logs =
                    format!("Picked up JAVA_TOOL_OPTIONS: -Xmx64m\n{warning}\nINFO SonarQube MCP Server started\n");
                d.write("logs/sltest-mcp", &logs);
                c.ensure().unwrap();
                let s = status(&c.cfg);
                assert!(s.state == FAILED && s.detail.contains(warning), "{s}");
                assert!(d.index(&format!("logs --since {STARTED} sltest-mcp")).is_some());

                // The container stops (idle); the next start runs plain and builds
                // nothing: a rejection is not retried in a loop.
                d.container("sltest-mcp", "exited", 143, &[(LABEL_SPEC, &c.spec()), (LABEL, &key)]);
                d.forget_calls();
                c.ensure().unwrap();
                let run = d.run_of("sltest-mcp").expect("recreated");
                assert!(!run.contains("SharedArchiveFile"), "{run}");
                assert_eq!(d.run_of("sltest-cds"), None, "rebuilt at once");
            }
        });
    }

    #[test]
    fn an_archive_of_another_image_is_not_used() {
        with_docker(|d| {
            let (c, current) = with_archive(d);
            Record::ready(&key("sha256:ffffffffffff0000", java_opts(&c.cfg))).write(&c.cfg);
            c.ensure().unwrap();
            assert!(!d.run_of("sltest-mcp").unwrap().contains("--mount"));
            let build = d.run_of("sltest-cds").unwrap();
            assert!(build.contains(&format!("cds-build={current} ")), "{build}");
        });
    }

    #[test]
    fn the_archive_key_follows_the_image_and_the_options() {
        let a = key(IMAGE_ID, "-Xmx64m -XX:+UseSerialGC");
        assert_eq!(a, key(IMAGE_ID, " -Xmx64m  -XX:+UseSerialGC "));
        assert_ne!(a, key("sha256:ffffffffffff0000", "-Xmx64m -XX:+UseSerialGC"));
        assert_ne!(a, key(IMAGE_ID, "-Xmx128m -XX:+UseSerialGC"));
        assert!(a.starts_with("0123456789ab-"), "{a}");
    }

    #[test]
    fn turned_off_it_neither_builds_nor_uses() {
        with_docker(|d| {
            with_archive(d);
            let c = d.local(&[(config::MCP_APPCDS, "false")]);
            c.ensure().unwrap();
            let calls = d.calls().join("\n");
            assert!(
                !calls.contains("sltest-cds") && !calls.contains("SharedArchiveFile"),
                "{calls}"
            );
            assert_eq!(status(&c.cfg).to_string(), "disabled: SONARLESS_MCP_APPCDS=false");
            assert!(rebuild(&c, false).is_err());
        });
    }

    #[test]
    fn a_finished_build_is_settled() {
        with_docker(|d| {
            let c = d.local(&[]);
            let key = key_of(&c);
            d.write("v/sltest-cds", "");
            d.container("sltest-cds", "exited", 0, &[(LABEL_BUILD, &key)]);
            assert_eq!(status(&c.cfg).state, READY);
            c.ensure().unwrap();
            assert!(d.index("rm -fv sltest-cds").is_some());
            let run = d.run_of("sltest-mcp").unwrap();
            assert!(run.contains(&format!("SharedArchiveFile=/cds/{key}.jsa")), "{run}");
        });
    }

    #[test]
    fn a_failed_build_is_retried_after_a_day() {
        with_docker(|d| {
            let c = d.local(&[]);
            d.container("sltest-cds", "exited", 1, &[(LABEL_BUILD, &key_of(&c))]);
            d.write("logs/sltest-cds", "starting\ncds: the dump failed\n");
            c.ensure().unwrap();
            assert!(!d.run_of("sltest-mcp").unwrap().contains("SharedArchiveFile"));
            assert_eq!(d.run_of("sltest-cds"), None, "retried at once");
            let s = status(&c.cfg);
            let why = "failed: the build exited with status 1: cds: the dump failed; tried again after ";
            assert!(s.to_string().starts_with(why), "{s}");

            let mut record = Record::read(&c.cfg);
            record.at = Some(SystemTime::now() - RETRY - Duration::from_secs(60));
            record.write(&c.cfg);
            docker::remove("sltest-mcp").unwrap();
            c.ensure().unwrap();
            assert!(d.run_of("sltest-cds").is_some(), "not retried after a day");
        });
    }

    #[test]
    fn a_build_that_hangs_is_ended() {
        with_docker(|d| {
            let c = d.local(&[]);
            d.container_since("sltest-cds", "running", 0, &[(LABEL_BUILD, &key_of(&c))], STARTED);
            c.ensure().unwrap();
            assert!(d.index("rm -fv sltest-cds").is_some());
            let s = status(&c.cfg);
            assert!(s.detail.starts_with("the build took longer than 10m0s; "), "{s}");
        });
    }

    #[test]
    fn a_running_build_is_not_started_twice() {
        with_docker(|d| {
            let c = d.local(&[]);
            d.container("sltest-cds", "running", 0, &[(LABEL_BUILD, &key_of(&c))]);
            c.ensure().unwrap();
            assert_eq!(rebuild(&c, false).unwrap().state, BUILDING);
            assert_eq!(d.run_of("sltest-cds"), None);
        });
    }

    #[test]
    fn losing_the_race_to_build_is_not_a_failure() {
        with_docker(|d| {
            let c = d.local(&[]);
            // Another process created the build container between the check and
            // this run: the fake answers the run with a name conflict.
            d.container("sltest-cds", "running", 0, &[]);
            start_build(&c, &key_of(&c));
            assert!(d.run_of("sltest-cds").is_some());
            assert_eq!(Record::read(&c.cfg).state, "");
        });
    }

    #[test]
    fn a_removed_volume_is_rebuilt() {
        with_docker(|d| {
            let c = d.local(&[]);
            Record::ready(&key_of(&c)).write(&c.cfg); // but no volume
            c.ensure().unwrap();
            assert!(!d.run_of("sltest-mcp").unwrap().contains("--mount"));
            assert!(d.run_of("sltest-cds").is_some());
        });
    }

    #[test]
    fn only_the_jvms_complaints_are_rejections() {
        for (line, rejected) in [
            (
                "[0.003s][warning][cds] The shared archive file has been truncated.",
                true,
            ),
            (
                "[0.001s][error][cds] An error has occurred while processing the shared archive file.",
                true,
            ),
            (
                "Picked up JAVA_TOOL_OPTIONS: -Xmx64m -XX:SharedArchiveFile=/cds/x.jsa -Xshare:auto",
                false,
            ),
            (
                "INFO SonarQube MCP Server - Using discovered analyzers, enabling languages: []",
                false,
            ),
            (
                "[0.003s][info][cds] full module graph: disabled because archive was created without full module graph",
                false,
            ),
        ] {
            assert_eq!(rejection(&format!("x\n{line}\ny")).is_some(), rejected, "{line}");
        }
    }

    #[test]
    fn used_is_confirmed_by_the_mapping() {
        with_docker(|d| {
            for (files, state, detail) in [
                (&[][..], USED, ""),
                (&["nosh"], USED, ""),
                (&["nomap"], FAILED, "did not map /cds/"),
                (&["nomap", "nosh"], FAILED, "did not map /cds/"),
                (&["nosh", "nocat"], READY, "not seen mapping it"),
            ] {
                d.reset();
                let (c, _) = with_archive(d);
                files.iter().for_each(|f| d.write(f, ""));
                c.ensure().unwrap();
                let s = status(&c.cfg);
                assert!(s.state == state && s.detail.contains(detail), "{files:?}: {s}");
            }
        });
    }

    #[test]
    fn used_counts_only_for_the_start_that_was_checked() {
        with_docker(|d| {
            let (c, key) = with_archive(d);
            // Mapped by an earlier start; the running container started since.
            let mut record = Record::ready(&key);
            record.mapped = "2026-11-24T08:00:00Z".into();
            record.write(&c.cfg);
            d.container("sltest-mcp", "running", 0, &[(LABEL_SPEC, &c.spec()), (LABEL, &key)]);
            let s = status(&c.cfg);
            assert!(s.state == READY && s.detail.contains("not seen mapping"), "{s}");
        });
    }

    #[test]
    fn rebuild_does_not_wait_a_day() {
        with_docker(|d| {
            let c = d.local(&[]);
            Record::failed(&key_of(&c), "the dump failed").write(&c.cfg);
            d.write("buildexit", "0");
            assert_eq!(rebuild(&c, true).unwrap().state, READY);
            assert!(d.run_of("sltest-cds").is_some());
            let settled = d.calls().iter().rposition(|c| c == "rm -fv sltest-cds");
            assert!(settled > d.index("run "), "finished build container not removed");
        });
    }

    /// A remote container maps a ready archive but never probes it, settles a
    /// build or writes the record: what it sees must not change the local one's.
    #[test]
    fn a_remote_maps_the_archive_but_never_probes_builds_or_records() {
        with_docker(|d| {
            for case in ["fits", "rejected", "finished build", "no archive"] {
                d.reset();
                let (c, key) = with_archive(d);
                match case {
                    "rejected" => {
                        d.write(
                            "logs/sltest-mcp-work",
                            "[0.020s][warning][cds] Checksum verification failed.\n",
                        );
                        d.write("nomap", "");
                    }
                    "finished build" => d.container("sltest-cds", "exited", 1, &[(LABEL_BUILD, "other-key")]),
                    "no archive" => std::fs::remove_file(Record::file(&c.cfg)).unwrap(),
                    _ => {}
                }
                let before = std::fs::read(Record::file(&c.cfg)).ok();
                let r = Container::remote(c.cfg.clone(), c.log.clone(), "work", "http://sonar.example", c.port);
                r.ensure().unwrap();
                let run = d.run_of("sltest-mcp-work").unwrap();
                assert_eq!(
                    run.contains(&format!("=/cds/{key}.jsa ")),
                    case != "no archive",
                    "{case}: {run}"
                );
                for banned in [
                    "exec ",
                    "logs ",
                    "rm ",
                    "container inspect sltest-cds",
                    "run -d --init --name sltest-cds ",
                ] {
                    assert_eq!(d.index(banned), None, "{case}: {banned}");
                }
                assert_eq!(std::fs::read(Record::file(&c.cfg)).ok(), before, "{case}");
            }
        });
    }

    /// The build script itself, run by sh against fake java, wget and entrypoint: it
    /// publishes atomically, keeps only the new archive, and leaves no temporary file
    /// behind when the dump fails (a full disk, say).
    #[test]
    fn the_build_script_publishes_a_whole_archive_or_nothing() {
        let bin = tempfile::tempdir().unwrap();
        let tool = |name: &str, body: &str| {
            let path = bin.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
            files::chmod(&path, 0o755).unwrap();
        };
        // The training start writes its class list, then serves until SIGTERM.
        tool(
            "entrypoint",
            r#"for o in $JAVA_TOOL_OPTIONS; do case "$o" in -XX:DumpLoadedClassList=*) echo java/lang/Object > "${o#*=}" ;; esac; done
trap 'exit 0' TERM
while :; do sleep 0.05; done
"#,
        );
        // /health answers once the class list is written, as the real server
        // answers after its startup.
        tool(
            "wget",
            r#"[ -n "${WGET_FAIL:-}" ] && exit 1
for f in "$CDS_DIR"/.*.classes; do [ -s "$f" ] && exit 0; done
exit 1
"#,
        );
        tool(
            "java",
            r#"for a in "$@"; do case "$a" in -XX:SharedArchiveFile=*) f=${a#*=} ;; esac; done
case "$*" in
*-Xshare:dump*)
  echo partial > "$f"
  [ -n "${DUMP_FAIL:-}" ] && { echo "No space left on device" >&2; exit 1; }
  echo archive > "$f" ;;
esac
exit 0
"#,
        );
        let path = format!("{}:{}", bin.path().display(), std::env::var("PATH").unwrap());
        for (env, error, left) in [
            (&[][..], None, "k1.jsa"),
            (
                &[("DUMP_FAIL", "1")],
                Some("No space left on device\ncds: the dump failed"),
                "old.jsa",
            ),
            // CDS_TRIES bounds the wait where no /proc tells a zombie apart.
            (
                &[("WGET_FAIL", "1"), ("CDS_ENTRYPOINT", "true"), ("CDS_TRIES", "3")],
                Some("never answered /health"),
                "old.jsa",
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("old.jsa"), "old").unwrap();
            std::fs::write(dir.path().join(".killed.jsa.tmp"), "x").unwrap();
            let out = crate::process::command("sh")
                .args(["-c", BUILD_SCRIPT])
                .env("PATH", &path)
                .env("CDS_DIR", dir.path())
                .env("CDS_ENTRYPOINT", bin.path().join("entrypoint"))
                .envs([("CDS_KEY", "k1"), ("CDS_OPTS", "-Xmx64m"), ("CDS_JAR", "/x.jar")])
                .envs(env.iter().copied())
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.success(), error.is_none(), "{stderr}");
            assert!(stderr.contains(error.unwrap_or_default()), "{stderr}");
            let names: Vec<_> = std::fs::read_dir(dir.path())
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            assert_eq!(names, [left]);
            if error.is_none() {
                assert_eq!(std::fs::read(dir.path().join(left)).unwrap(), b"archive\n");
            }
        }
    }
}
