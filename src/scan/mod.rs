//! Runs a SonarQube analysis of a project against the shared local server, using
//! the scanner that fits the project's build system.
mod output;
mod runners;
mod scm;

use crate::config::Config;
use crate::project::{Build, Project};
use crate::sonar::Server;
use crate::{docker, files, gofmt, idle};
use anyhow::{Context, Result, anyhow, bail};
use idle::procs::{self, Proc};
use runners::{Run, Sink};
use std::collections::BTreeMap;
use std::io::Write;
use std::process::Command;
use std::sync::atomic::AtomicU32;
use std::thread;
use std::time::{Duration, Instant};

/// The quality gate status of a project that fails its gate.
pub const GATE_FAILED: &str = "ERROR";

/// How to scan, and where to say so.
pub struct Options<'a> {
    /// Forces cli, maven, gradle or dotnet; empty detects it.
    pub scanner: &'a str,
    /// Runs tests (coverage) in build-based scans.
    pub tests: bool,
    /// Extra sonar.x=y properties.
    pub extra_args: &'a [String],
    /// Streams the scanner's output to `out`, not only to the log.
    pub verbose: bool,
    /// Holds the pid of the running scanner (0: none), for whoever may have to end it.
    pub scanner_pid: Option<&'a AtomicU32>,
    pub out: &'a mut dyn Write,
}

/// What a finished scan learned about the project's quality gate.
#[derive(Debug)]
pub struct ScanResult {
    /// OK, ERROR or NONE, or why it could not be read.
    pub gate: Result<String>,
}

type Props = BTreeMap<String, String>;

/// What a scan does outside this process, for tests to replace.
struct Outside<'a> {
    /// Starts the server and returns an analysis token.
    prepare: &'a dyn Fn(&Config, &Server, &Project) -> Result<String>,
    docker: &'a dyn Fn(&[String]) -> Result<Command>,
    /// How often to ask whether the report is processed.
    poll_every: Duration,
}

/// Scans `p`, waits for the server to finish processing the report and returns
/// the quality gate the scan ended with. A failing gate is a result, not an error.
pub fn run_gate(cfg: &Config, server: &Server, p: &Project, options: Options) -> Result<ScanResult> {
    let outside = Outside {
        prepare: &prepare,
        docker: &|args| docker::command(args),
        poll_every: Duration::from_secs(2),
    };
    run_with(cfg, server, p, options, &outside)
}

/// Progress lines never fail a scan.
macro_rules! say {
    ($out:expr, $($text:tt)*) => { let _ = writeln!($out, $($text)*); };
}

fn run_with(cfg: &Config, server: &Server, p: &Project, options: Options, outside: &Outside) -> Result<ScanResult> {
    let Options {
        scanner,
        tests,
        extra_args,
        verbose,
        scanner_pid,
        out,
    } = options;
    let p = &with_defines(p, extra_args);
    let _keepalive = idle::keepalive(cfg);

    let scanner = if scanner.is_empty() { p.build.name() } else { scanner };
    // `status` lists the scan from now on, waiting for the server included;
    // dropping the record clears it on every way out.
    let mut record = procs::register(
        cfg,
        Proc {
            kind: procs::KIND_SCAN.into(),
            state: procs::WAITING.into(),
            workspace: p.root.display().to_string(),
            project: p.key.clone(),
            scanner: scanner.into(),
            ..Proc::default()
        },
    )
    .ok();

    let token = (outside.prepare)(cfg, server, p)?;
    if let Some(r) = &mut record {
        r.update(procs::SCANNING);
    }
    let Some(build) = Build::from_name(scanner) else {
        bail!("unknown scanner {scanner:?} (want cli, maven, gradle or dotnet)");
    };
    let bin = runners::build_tool(build, &p.root);
    let (container, how) = match build {
        Build::Cli => (true, " (sonar-scanner container)"),
        Build::Maven if bin.is_none() => (true, " (no mvnw/mvn found; maven container)"),
        Build::Gradle if bin.is_none() => (true, " (no gradlew/gradle found; gradle container)"),
        _ => (false, ""),
    };
    say!(
        out,
        "Scanning {}\n  project: {} ({})\n  name:    {}\n  scanner: {scanner}{how}",
        p.root.display(),
        p.key,
        p.key_source,
        p.name
    );

    // sonarless-mcp waits for the report itself and reports the gate; a
    // scanner told to wait (sonar.qualitygate.wait in the project's settings)
    // would exit non-zero on a failing gate and look like a failed scan.
    let mut props: Props = [
        ("sonar.projectKey", p.key.as_str()),
        ("sonar.projectName", &p.name),
        ("sonar.qualitygate.wait", "false"),
    ]
    .map(|(k, v)| (k.into(), v.into()))
    .into();
    props.extend(extra_args.iter().map(|define| {
        let (k, v) = split_define(define);
        (k.into(), v.unwrap_or_default().into())
    }));
    // SCM off when the scanner could not read it anyway, rather than a warning
    // and a slower scan; a value the user set wins.
    if !props.contains_key(scm::DISABLED)
        && !p.props.contains_key(scm::DISABLED)
        && let Some(why) = scm::off(&p.root, container, || files::look_path("git").is_some())
    {
        props.insert(scm::DISABLED.into(), "true".into());
        say!(out, "  scm:     off ({why}); -D {}=false keeps it on", scm::DISABLED);
    }

    let log_path = output::log_path(cfg, &p.key);
    let log = output::open_log(&log_path).with_context(|| log_path.display().to_string())?;
    say!(out, "  log:     {}", log_path.display());
    if !verbose {
        say!(out, "Running the scanner (--verbose streams its output)...");
    }

    let start = Instant::now();
    let scanned = Run {
        cfg,
        project: p,
        token: &token,
        tests,
        docker: outside.docker,
        sink: Sink {
            log,
            copy: verbose.then_some(&mut *out),
            pid: scanner_pid,
        },
    }
    .scan(build, bin.as_deref(), props);
    let took = gofmt::duration(Duration::from_secs(start.elapsed().as_secs_f64().round() as u64));
    if let Err(e) = scanned {
        if !verbose {
            say!(
                out,
                "The scanner failed after {took}. Last lines of its log:\n{}",
                output::log_tail(&log_path, output::TAIL_LINES)
            );
        }
        bail!("{scanner} scan failed: {e:#} (full log: {})", log_path.display());
    }
    say!(out, "Scanner finished in {took}.");
    wait_processed(cfg, server, &p.key, out, outside.poll_every)
}

/// The name and value of a `-D` property, given with or without its own "-D".
fn split_define(define: &str) -> (&str, Option<&str>) {
    let define = define.strip_prefix("-D").unwrap_or(define);
    define.split_once('=').map_or((define, None), |(k, v)| (k, Some(v)))
}

/// Applies a -D sonar.projectKey or sonar.projectName to a copy of `p`, so the
/// project is created, recorded, waited for and gated under the key the scanner
/// analyses, not the detected one.
fn with_defines(p: &Project, defines: &[String]) -> Project {
    let mut p = p.clone();
    for define in defines {
        let (k, Some(v)) = split_define(define) else { continue };
        match k.trim() {
            _ if v.is_empty() => {}
            "sonar.projectKey" if p.key != v => {
                (p.key, p.key_source) = (v.into(), "-D sonar.projectKey".into());
            }
            "sonar.projectName" => (p.name, p.name_source) = (v.into(), "-D sonar.projectName".into()),
            _ => {}
        }
    }
    p
}

/// Starts the server (or waits for it), and returns an analysis token once the
/// project exists there.
fn prepare(cfg: &Config, server: &Server, p: &Project) -> Result<String> {
    server.ensure()?;
    let _ = idle::ensure_watcher(cfg);
    let token = server.token()?;
    server
        .admin()
        .ensure_project(&p.key, &p.name)
        .map_err(|e| anyhow!("create project {}: {e:#}", p.key))?;
    Ok(token)
}

/// Waits for the background task that ingests the report.
fn wait_processed(
    cfg: &Config,
    server: &Server,
    key: &str,
    out: &mut dyn Write,
    poll_every: Duration,
) -> Result<ScanResult> {
    let admin = server.admin();
    // stdout holds an unfinished line back until it is flushed.
    let mut show = |text: &str| {
        let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
    };
    show("Waiting for SonarQube to process the report ");
    let deadline = Instant::now() + Duration::from_secs(10 * 60);
    while !admin.pending_tasks(key).is_ok_and(|n| n == 0) {
        if Instant::now() > deadline {
            show("\n");
            bail!("report still processing after 10m; check the web UI");
        }
        show(".");
        thread::sleep(poll_every);
    }
    let gate = admin.quality_gate(key);
    let shown = gate
        .as_ref()
        .map_or_else(|e| format!("unknown ({e:#})"), ToString::to_string);
    let url = cfg.server_url();
    say!(out, "\nDone. Quality gate: {shown}");
    if let Some(metrics) = output::summarize_measures(&admin, key) {
        say!(out, "  {metrics}");
    }
    say!(out, "  dashboard: {url}/dashboard?id={key}");
    say!(
        out,
        "  issues:    the MCP tool search_sonar_issues_in_projects, or {url}/project/issues?id={key}&resolved=false"
    );
    Ok(ScanResult { gate })
}

#[cfg(test)]
pub mod tests;
