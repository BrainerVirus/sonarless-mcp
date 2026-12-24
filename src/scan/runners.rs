//! The scanner of each build system: a container, or the project's own build tool.
use super::Props;
use crate::config::{self, Config};
use crate::project::{Build, Project};
use crate::{files, process};
use anyhow::{Context, Result, anyhow, bail};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

/// Where the scanner container keeps its cache (SONAR_USER_HOME): the analyzers
/// it downloads from the server and the JRE it provisions. Mounted from the cache
/// dir, so a scan reuses what the last one fetched (about 300 MB) instead of
/// downloading it again.
pub(super) const SCANNER_HOME: &str = "/opt/sonar-cache";

/// The scanner's sonar.working.directory inside the container when it runs as the
/// host user (Linux).
pub(super) const SCANNER_WORK_DIR: &str = "/tmp/sonarless-scannerwork";

/// Applies the SonarQube plugin to builds that don't declare it.
const GRADLE_INIT: &str = r#"initscript {
  repositories { gradlePluginPortal() }
  dependencies { classpath("org.sonarsource.scanner.gradle:sonarqube-gradle-plugin:latest.release") }
}
rootProject {
  afterEvaluate {
    if (!plugins.hasPlugin("org.sonarqube")) {
      apply plugin: org.sonarqube.gradle.SonarQubePlugin
    }
  }
}
"#;

/// The project's Maven or Gradle wrapper, else the tool on PATH. None: it runs in
/// a container (or the build system has no such tool).
pub fn build_tool(build: Build, root: &Path) -> Option<PathBuf> {
    let (wrapper, tool) = match build {
        Build::Maven => ("mvnw", "mvn"),
        Build::Gradle => ("gradlew", "gradle"),
        Build::Cli | Build::Dotnet => return None,
    };
    let extensions: &[&str] = if cfg!(windows) { &[".cmd", ".bat"] } else { &[""] };
    extensions
        .iter()
        .map(|ext| root.join(format!("{wrapper}{ext}")))
        .find(|p| p.is_file())
        .or_else(|| files::look_path(tool))
}

/// Where a scanner's output goes: the log, and a copy of it for --verbose.
pub struct Sink<'a> {
    pub log: File,
    pub copy: Option<&'a mut dyn Write>,
    /// See `Options::scanner_pid`.
    pub pid: Option<&'a AtomicU32>,
}

impl Sink<'_> {
    /// Runs `command` to its end; a failure reads as Go's os/exec words it.
    fn run(&mut self, mut command: Command) -> Result<()> {
        command.stdin(Stdio::null());
        let program = command.get_program().to_owned();
        let show_pid = |pid| {
            if let Some(shown) = self.pid {
                shown.store(pid, Ordering::SeqCst);
            }
        };
        let start = |command: &mut Command| {
            let child = command.spawn().map_err(|e| start_error(&program, &e))?;
            show_pid(child.id());
            anyhow::Ok(child)
        };
        let status = match &mut self.copy {
            None => {
                command.stdout(self.log.try_clone()?).stderr(self.log.try_clone()?);
                start(&mut command)?.wait()
            }
            Some(copy) => {
                let (mut output, input) = io::pipe()?;
                command.stdout(input.try_clone()?).stderr(input);
                let mut child = start(&mut command)?;
                drop(command); // its ends of the pipe would keep the output from ending
                let copied = tee(&mut output, &mut self.log, copy);
                drop(output);
                let status = child.wait();
                copied.and(status)
            }
        };
        show_pid(0);
        let status = status?;
        if status.success() {
            return Ok(());
        }
        bail!(exit_text(status))
    }
}

fn tee(from: &mut impl Read, log: &mut File, copy: &mut dyn Write) -> io::Result<()> {
    let mut buf = [0; 16 << 10];
    loop {
        let n = match from.read(&mut buf) {
            Ok(0) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            r => r?,
        };
        log.write_all(&buf[..n])?;
        copy.write_all(&buf[..n])?;
        copy.flush()?;
    }
}

fn start_error(program: &std::ffi::OsStr, e: &io::Error) -> anyhow::Error {
    let name = program.to_string_lossy();
    if e.kind() == io::ErrorKind::NotFound && !Path::new(program).is_absolute() {
        let path = if cfg!(windows) { "%PATH%" } else { "$PATH" };
        return anyhow!("exec: {name:?}: executable file not found in {path}");
    }
    let text = e.to_string();
    let text = text.split(" (os error").next().unwrap_or(&text).to_lowercase();
    anyhow!("fork/exec {name}: {text}")
}

fn exit_text(status: ExitStatus) -> String {
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return match signal {
            1 => "signal: hangup".into(),
            2 => "signal: interrupt".into(),
            9 => "signal: killed".into(),
            15 => "signal: terminated".into(),
            n => format!("signal: signal {n}"),
        };
    }
    format!("exit status {}", status.code().unwrap_or(-1))
}

/// One run of a scanner.
pub struct Run<'a> {
    pub cfg: &'a Config,
    pub project: &'a Project,
    pub token: &'a str,
    pub tests: bool,
    pub docker: &'a dyn Fn(&[String]) -> Result<Command>,
    pub sink: Sink<'a>,
}

impl Run<'_> {
    /// Scans with the scanner of `build`; `bin` is its `build_tool`.
    pub fn scan(mut self, build: Build, bin: Option<&Path>, props: Props) -> Result<()> {
        match build {
            Build::Cli => {
                let args = cli_args(self.cfg, self.project, self.token, props)?;
                self.docker(&args)
            }
            Build::Maven => self.maven(bin, props),
            Build::Gradle => self.gradle(bin, props),
            Build::Dotnet => self.dotnet(&props),
        }
    }

    fn docker(&mut self, args: &[String]) -> Result<()> {
        let command = (self.docker)(args)?;
        self.sink.run(command)
    }

    /// Runs a build tool in the project.
    fn local(&mut self, bin: &Path, args: &[String]) -> Result<()> {
        let mut command = process::command(bin);
        command.args(args).current_dir(&self.project.root);
        self.sink.run(command)
    }

    fn maven(&mut self, bin: Option<&Path>, props: Props) -> Result<()> {
        let mut goals = strings(&["-B"]);
        if !self.tests {
            goals.push("-DskipTests".into());
        }
        goals.extend(strings(&[
            "verify",
            "org.sonarsource.scanner.maven:sonar-maven-plugin:sonar",
        ]));
        if let Some(bin) = bin {
            goals.extend(self.server_props(self.cfg.server_url(), props));
            return self.local(bin, &goals);
        }
        let mut args = self.container_args();
        args.extend(["-v".into(), format!("{}:/tmp/.m2", home_dir(".m2")?.display())]);
        args.extend(strings(&["-e", "MAVEN_CONFIG=/tmp/.m2"]));
        args.extend(as_user());
        // user.home=/tmp: writable for any uid (the scanner caches in ~/.sonar).
        args.extend(strings(&["maven:3-eclipse-temurin-21", "mvn", "-Duser.home=/tmp"]));
        args.extend(goals);
        args.extend(self.server_props(self.cfg.server_url_in_network(), props));
        self.docker(&args)
    }

    fn gradle(&mut self, bin: Option<&Path>, props: Props) -> Result<()> {
        let init = self.cfg.cache_dir.join("sonarless-init.gradle");
        create_dir(&self.cfg.cache_dir)?;
        files::replace(&init, GRADLE_INIT.as_bytes(), 0o644).with_context(|| init.display().to_string())?;
        let mut tasks = strings(&["--no-daemon"]);
        tasks.extend(strings(if self.tests {
            &["build", "sonar"]
        } else {
            &["assemble", "sonar", "-x", "test"]
        }));
        if let Some(bin) = bin {
            let mut args = vec!["-I".into(), init.display().to_string()];
            args.extend(tasks);
            args.extend(self.server_props(self.cfg.server_url(), props));
            return self.local(bin, &args);
        }
        let mut args = self.container_args();
        args.extend(["-v".into(), format!("{}:/gradle-home", home_dir(".gradle")?.display())]);
        args.extend(strings(&["-e", "GRADLE_USER_HOME=/gradle-home", "-v"]));
        args.push(format!("{}:/sonarless-init.gradle:ro", init.display()));
        args.extend(as_user());
        args.extend(strings(&["gradle:jdk21", "gradle", "-I", "/sonarless-init.gradle"]));
        args.extend(tasks);
        args.extend(self.server_props(self.cfg.server_url_in_network(), props));
        self.docker(&args)
    }

    /// Uses the dotnet-sonarscanner global tool (begin, build, end).
    fn dotnet(&mut self, props: &Props) -> Result<()> {
        let Some(dotnet) = files::look_path("dotnet") else {
            bail!("dotnet SDK not found in PATH");
        };
        let help = process::command(&dotnet)
            .args(["sonarscanner", "--help"])
            .stdin(Stdio::null())
            .output();
        let begins = |text: &[u8]| String::from_utf8_lossy(text).contains("begin");
        if !help.is_ok_and(|o| begins(&o.stdout) || begins(&o.stderr)) {
            bail!("dotnet-sonarscanner not installed; run: dotnet tool install --global dotnet-sonarscanner");
        }
        let token = format!("/d:sonar.token={}", self.token);
        let mut begin = strings(&["sonarscanner", "begin"]);
        begin.extend([
            format!("/k:{}", self.project.key),
            format!("/n:{}", self.project.name),
            format!("/d:sonar.host.url={}", self.cfg.server_url()),
            token.clone(),
        ]);
        let named = |k: &str| k == "sonar.projectKey" || k == "sonar.projectName";
        begin.extend(
            props
                .iter()
                .filter(|(k, _)| !named(k))
                .map(|(k, v)| format!("/d:{k}={v}")),
        );
        let mut steps = vec![begin, strings(&["build"])];
        if self.tests {
            steps.push(strings(&["test", "--no-build"]));
        }
        steps.push(vec!["sonarscanner".into(), "end".into(), token]);
        steps.iter().try_for_each(|step| self.local(&dotnet, step))
    }

    /// The start of a build container's arguments: the project is its working dir.
    fn container_args(&self) -> Vec<String> {
        let mut args = strings(&["run", "--rm", "--network", self.cfg.network(), "-v"]);
        args.push(format!("{}:/usr/src", self.project.root.display()));
        args.extend(strings(&["-w", "/usr/src"]));
        args
    }

    /// The properties for a scanner that finds the server at `url`.
    fn server_props(&self, url: String, props: Props) -> Vec<String> {
        let mut all = Props::from([
            ("sonar.host.url".into(), url),
            ("sonar.token".into(), self.token.into()),
        ]);
        all.extend(props);
        define_args(&all)
    }
}

/// The `docker run` of the sonar-scanner CLI container, on the shared network.
pub(super) fn cli_args(cfg: &Config, p: &Project, token: &str, mut props: Props) -> Result<Vec<String>> {
    if p.props_file.is_none() {
        props
            .entry("sonar.sources".into())
            .or_insert_with(|| cfg.get(config::SOURCES).into());
    }
    // Created as the user first: Docker would create a missing bind-mount source
    // root-owned.
    let cache = cfg.cache_dir.join("scanner");
    create_dir(&cache)?;
    let mut args = strings(&["run", "--rm", "--network", cfg.network()]);
    for env in [
        format!("SONAR_HOST_URL={}", cfg.server_url_in_network()),
        format!("SONAR_TOKEN={token}"),
        format!("SONAR_USER_HOME={SCANNER_HOME}"),
    ] {
        args.extend(["-e".into(), env]);
    }
    args.extend(["-v".into(), format!("{}:/usr/src", p.root.display())]);
    args.extend(["-v".into(), format!("{}:{SCANNER_HOME}", cache.display())]);
    let user = as_user(); // keep files the scanner writes (cache, repo) owned by the user
    if !user.is_empty() {
        args.extend(user);
        // The image points sonar.working.directory at /tmp/.scannerwork, which it
        // ships owned by uid 1000 and mode 0754: any other uid fails with "Unable
        // to create root temp directory". A fresh dir in /tmp works for every uid.
        args.extend(["-e".into(), format!("SCANNER_WORKDIR_PATH={SCANNER_WORK_DIR}")]);
    }
    // sonar-shellcheck-plugin runs it scanner-side.
    if let Some(shellcheck) = cfg
        .plugins_dir()
        .map(|d| d.join("shellcheck"))
        .filter(|sc| sc.is_file())
    {
        args.extend([
            "-v".into(),
            format!("{}:/usr/local/bin/shellcheck:ro", shellcheck.display()),
        ]);
    }
    args.push(cfg.get(config::SCANNER_IMAGE).into());
    args.extend(define_args(&props));
    Ok(args)
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|&a| a.into()).collect()
}

fn define_args(props: &Props) -> Vec<String> {
    props.iter().map(|(k, v)| format!("-D{k}={v}")).collect()
}

/// Runs a container as the current user on Linux, so build output in the project
/// and the shared caches stay owned by the user (Docker Desktop on macOS/Windows
/// maps ownership itself).
fn as_user() -> Vec<String> {
    #[cfg(target_os = "linux")]
    {
        let (uid, gid) = (rustix::process::getuid(), rustix::process::getgid());
        let user = format!("{}:{}", uid.as_raw(), gid.as_raw());
        strings(&["--user", &user, "-e", "HOME=/tmp"])
    }
    #[cfg(not(target_os = "linux"))]
    vec![]
}

/// ~/<name>, created as the user first: if Docker had to create a missing
/// bind-mount source it would make it root-owned.
fn home_dir(name: &str) -> Result<PathBuf> {
    let home = config::home_dir().context(if cfg!(windows) {
        "%userprofile% is not defined"
    } else {
        "$HOME is not defined"
    })?;
    let dir = home.join(name);
    create_dir(&dir)?;
    Ok(dir)
}

fn create_dir(path: &Path) -> Result<()> {
    let mut b = fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o755);
    b.create(path).with_context(|| path.display().to_string())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn failures_read_as_go_words_them() {
        let dir = tempfile::tempdir().unwrap();
        let log = File::create(dir.path().join("log")).unwrap();
        let mut sink = Sink {
            log,
            copy: None,
            pid: None,
        };
        let mut run = |program: &str, args: &[&str]| {
            let mut c = process::command(program);
            c.args(args);
            sink.run(c).unwrap_err().to_string()
        };
        assert_eq!(run("/bin/sh", &["-c", "exit 3"]), "exit status 3");
        assert_eq!(run("/bin/sh", &["-c", "kill -9 $$"]), "signal: killed");
        assert_eq!(
            run("sonarless-no-such-tool", &[]),
            r#"exec: "sonarless-no-such-tool": executable file not found in $PATH"#
        );
        let plain = dir.path().join("mvnw");
        fs::write(&plain, "").unwrap();
        let plain = plain.display().to_string();
        assert_eq!(run(&plain, &[]), format!("fork/exec {plain}: permission denied"));
    }
}
