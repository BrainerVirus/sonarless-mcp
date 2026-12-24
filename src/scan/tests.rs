use super::*;
use std::cell::RefCell;
use std::fs;
use std::io::{BufRead, BufReader};
use std::net::TcpListener;
#[cfg(unix)]
use std::path::PathBuf;
use std::sync::Arc;
#[cfg(unix)]
use std::sync::Mutex;
use tempfile::TempDir;

/// Answers one request path (with its query) with a status and a body.
pub type Answer = Box<dyn FnMut(&str) -> (u16, String) + Send>;

/// A SonarQube on a free port. Its thread ends with the test process.
pub fn serve(mut answer: Answer) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let request = lines.next().unwrap().unwrap();
            while lines.next().is_some_and(|l| l.is_ok_and(|l| !l.is_empty())) {}
            let (status, body) = answer(request.split(' ').nth(1).unwrap());
            let _ = write!(
                stream,
                "HTTP/1.1 {status} x\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    port
}

/// The calls a scan makes after the scanner ends; no `gate` fails its read.
#[cfg(unix)]
fn sonar(gate: Option<&'static str>) -> u16 {
    serve(Box::new(move |url| {
        let path = url.split('?').next().unwrap();
        match (path, gate) {
            ("/api/ce/component", _) => (200, r#"{"queue":[]}"#.into()),
            ("/api/measures/component", _) => (
                200,
                r#"{"component":{"measures":[{"metric":"bugs","value":"2"},
                    {"metric":"new_violations","period":{"value":"3"}},{"metric":"coverage","value":"81.5"}]}}"#
                    .into(),
            ),
            ("/api/qualitygates/project_status", Some(gate)) => {
                (200, format!(r#"{{"projectStatus":{{"status":"{gate}"}}}}"#))
            }
            ("/api/qualitygates/project_status", None) => (500, r#"{"errors":[{"msg":"boom"}]}"#.into()),
            _ => (404, String::new()),
        }
    }))
}

#[cfg_attr(windows, allow(dead_code))] // the Unix tests read all of it
struct Bench {
    dir: TempDir,
    cfg: Arc<Config>,
    project: Project,
    /// What the scanner container's stand-in runs.
    script: String,
    out: Vec<u8>,
    prepared: RefCell<Vec<Project>>,
    fail_prepare: bool,
}

/// A scanner that prints 100 numbered lines, then exits with `status`.
fn noisy(status: u8) -> String {
    format!(
        "i=1; while [ $i -le 100 ]; do echo \"INFO: analyzer line $i\"; i=$((i+1)); done\n\
         echo 'ERROR: last words of the scanner' >&2; exit {status}"
    )
}

impl Bench {
    fn new(port: u16) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config::for_test(dir.path().join("home"));
        cfg.set_for_test(crate::config::SERVER_PORT, &port.to_string());
        let root = dir.path().join("app");
        fs::create_dir(&root).unwrap();
        Self {
            cfg: Arc::new(cfg),
            project: Project {
                root,
                key: "app".into(),
                name: "app".into(),
                ..Project::default()
            },
            dir,
            script: noisy(0),
            out: vec![],
            prepared: RefCell::default(),
            fail_prepare: false,
        }
    }

    /// Scans, and returns the scanner's arguments, one per line, with the result.
    fn scan(&mut self, extra_args: &[&str], verbose: bool) -> (String, Result<ScanResult>) {
        let extra_args: Vec<String> = extra_args.iter().map(|&a| a.into()).collect();
        let args = RefCell::new(vec![]);
        let server = Server {
            cfg: self.cfg.clone(),
            log: Arc::new(|_| {}),
        };
        let outside = Outside {
            prepare: &|_, _, p| {
                self.prepared.borrow_mut().push(p.clone());
                if self.fail_prepare {
                    bail!("server did not start: {}", records(&self.cfg));
                }
                Ok("tok".into())
            },
            docker: &|a| {
                *args.borrow_mut() = a.to_vec();
                let mut c = crate::process::command("/bin/sh");
                c.args(["-c", &self.script]);
                Ok(c)
            },
            poll_every: Duration::from_millis(5),
        };
        let options = Options {
            scanner: "",
            tests: false,
            extra_args: &extra_args,
            verbose,
            scanner_pid: None,
            out: &mut self.out,
        };
        let result = run_with(&self.cfg, &server, &self.project, options, &outside);
        (args.into_inner().join("\n"), result)
    }

    #[cfg(unix)]
    fn output(&self) -> String {
        String::from_utf8(self.out.clone()).unwrap()
    }

    #[cfg(unix)]
    fn log(&self) -> PathBuf {
        output::log_path(&self.cfg, "app")
    }
}

/// The scan records `status` reads.
fn records(cfg: &Config) -> String {
    let dir = fs::read_dir(cfg.cache_dir.join("procs"))
        .into_iter()
        .flatten()
        .flatten();
    dir.filter_map(|f| fs::read_to_string(f.path()).ok()).collect()
}

#[test]
fn a_scan_is_recorded_while_it_waits_for_the_server() {
    let mut b = Bench::new(1);
    b.fail_prepare = true;
    let e = b.scan(&[], false).1.unwrap_err().to_string();
    for want in [
        r#""state":"waiting""#,
        r#""project":"app""#,
        r#""scanner":"cli""#,
        r#""kind":"scan""#,
    ] {
        assert!(e.contains(want), "{want} in {e}");
    }
    assert_eq!(records(&b.cfg), "", "a failed scan is still recorded");
}

#[cfg(unix)]
#[test]
fn a_scan_is_recorded_as_scanning_until_it_ends() {
    let mut b = Bench::new(1);
    b.script = format!("cat '{}'/scan-*.json; exit 1", b.cfg.cache_dir.join("procs").display());
    let e = b.scan(&[], false).1.unwrap_err().to_string();
    assert!(e.starts_with("cli scan failed: exit status 1"), "{e}");
    assert!(fs::read_to_string(b.log()).unwrap().contains(r#""state":"scanning""#));
    assert_eq!(records(&b.cfg), "");
}

#[cfg(unix)]
#[test]
fn every_gate_is_a_result() {
    for gate in ["OK", GATE_FAILED, "NONE"] {
        let mut b = Bench::new(sonar(Some(gate)));
        let result = b.scan(&[], false).1.unwrap();
        assert_eq!(result.gate.unwrap(), gate);
        assert!(b.output().contains(&format!("Quality gate: {gate}\n")));
    }
    let mut b = Bench::new(sonar(None));
    assert!(b.scan(&[], false).1.unwrap().gate.is_err());
    assert!(b.output().contains("Quality gate: unknown (sonarqube API 500: "));
}

/// A scan given another key (-D sonar.projectKey=…, e.g. in a scratch copy whose
/// directory name is not the key) must wait for that project's report and read
/// that project's gate: waiting on the detected key returned at once, before the
/// report was processed, so agents read the previous analysis.
#[cfg(unix)]
#[test]
fn an_overridden_key_is_the_one_waited_for() {
    for define in ["sonar.projectKey=ci-key", "-Dsonar.projectKey=ci-key"] {
        let asked = Arc::new(Mutex::new(vec![]));
        let seen = asked.clone();
        let mut pending = 3;
        let mut b = Bench::new(serve(Box::new(move |url| {
            seen.lock().unwrap().push(url.to_owned());
            match url {
                "/api/ce/component?component=ci-key" if pending > 0 => {
                    pending -= 1;
                    (200, r#"{"queue":[{"id":"t1"}]}"#.into())
                }
                "/api/qualitygates/project_status?projectKey=ci-key" if pending == 0 => {
                    (200, r#"{"projectStatus":{"status":"OK"}}"#.into())
                }
                _ => (200, r#"{"queue":[],"projectStatus":{"status":"NONE"}}"#.into()),
            }
        })));
        let (_, result) = b.scan(&[define, "sonar.projectName=CI name"], false);
        assert_eq!(result.unwrap().gate.unwrap(), "OK");
        let asked = asked.lock().unwrap();
        assert!(asked.iter().all(|url| url.contains("ci-key")), "{asked:?}");
        let prepared = &b.prepared.borrow()[0];
        assert_eq!((prepared.key.as_str(), prepared.name.as_str()), ("ci-key", "CI name"));
        assert!(b.output().contains("project: ci-key (-D sonar.projectKey)"));
        assert!(b.output().contains("process the report ...\n"));
    }
}

#[cfg(unix)]
#[test]
fn the_default_output_is_a_summary_next_to_the_full_log() {
    use std::os::unix::fs::PermissionsExt;
    let mut b = Bench::new(sonar(Some("OK")));
    b.scan(&[], false).1.unwrap();
    let out = b.output();
    assert!(!out.contains("analyzer line"), "{out}");
    for want in [
        "Scanner finished in 0s.",
        &format!("  log:     {}\n", b.log().display()),
        "  metrics:   new issues 3, bugs 2, coverage 81.5%\n",
        "search_sonar_issues_in_projects",
        "dashboard?id=app\n",
    ] {
        assert!(out.contains(want), "{want} in {out}");
    }
    let log = fs::read_to_string(b.log()).unwrap();
    assert!(log.starts_with("INFO: analyzer line 1\n") && log.ends_with("last words of the scanner\n"));
    assert_eq!(fs::metadata(b.log()).unwrap().permissions().mode() & 0o777, 0o600);
}

#[cfg(unix)]
#[test]
fn verbose_streams_the_output_and_still_saves_it() {
    let mut b = Bench::new(sonar(Some("OK")));
    b.scan(&[], true).1.unwrap();
    let log = fs::read_to_string(b.log()).unwrap();
    assert!(log.contains("analyzer line 100\nERROR: last words"));
    assert!(b.output().contains(&log), "{}", b.output());
}

#[cfg(unix)]
#[test]
fn a_failed_scan_shows_the_tail_of_its_log() {
    let mut b = Bench::new(1);
    b.script = noisy(3);
    let e = b.scan(&[], false).1.unwrap_err().to_string();
    assert_eq!(
        e,
        format!("cli scan failed: exit status 3 (full log: {})", b.log().display())
    );
    let out = b.output();
    assert!(out.contains("  INFO: analyzer line 62\n") && out.ends_with("  ERROR: last words of the scanner\n"));
    assert!(!out.contains("analyzer line 61\n"), "{out}");
}

#[cfg(unix)]
#[test]
fn scm_is_turned_off_unless_the_user_set_it() {
    let mut b = Bench::new(sonar(Some("OK")));
    assert_eq!(scm::git_top(b.dir.path()), None, "the temp dir is inside a repository");
    let (args, _) = b.scan(&[], false);
    assert!(args.contains("-Dsonar.scm.disabled=true"));
    assert!(
        b.output()
            .contains("  scm:     off (not a git repository); -D sonar.scm.disabled=false keeps it on\n")
    );
    for value in ["false", "true"] {
        let define = format!("sonar.scm.disabled={value}");
        b.out.clear();
        let (args, _) = b.scan(&[&define], false);
        assert!(args.contains(&format!("-D{define}")) && args.matches("scm.disabled").count() == 1);
        assert!(!b.output().contains("scm:"));
    }
    // As read from sonar-project.properties.
    b.project.props.insert(scm::DISABLED.into(), "false".into());
    b.out.clear();
    assert!(!b.scan(&[], false).0.contains("scm.disabled"));
    assert!(!b.output().contains("scm:"));
}

#[test]
fn the_scanner_cache_is_mounted_and_its_work_dir_fits_any_uid() {
    let b = Bench::new(1);
    let args = runners::cli_args(&b.cfg, &b.project, "tok", Props::new())
        .unwrap()
        .join("\n");
    let cache = b.cfg.cache_dir.join("scanner");
    assert!(cache.is_dir());
    assert!(args.contains(&format!("-v\n{}:{}\n", cache.display(), runners::SCANNER_HOME)));
    // The image's own work dir (/tmp/.scannerwork) is writable only by uid 1000.
    let work_dir = format!("-e\nSCANNER_WORKDIR_PATH={}\n", runners::SCANNER_WORK_DIR);
    assert_eq!(args.contains(&work_dir), cfg!(target_os = "linux"));
}
