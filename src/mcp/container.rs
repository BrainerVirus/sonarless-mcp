//! One shared SonarQube MCP server (Streamable HTTP, in a container) for every client on the machine: the local one and
//! one per remote server.
use super::cds;
use crate::config::{self, Config};
use crate::sonar::{LABEL_MANAGED, LABEL_SPEC, Log};
use crate::{docker, files, http};
use anyhow::{Result, anyhow, bail};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Names the SONARLESS_INSTANCE an MCP container belongs to, so `stop` and the
/// idle watcher find this instance's leftover remote containers without matching
/// another instance's by name.
const LABEL_INSTANCE: &str = "sonarless-mcp.instance";

const START_TIMEOUT: Duration = Duration::from_secs(90);

/// The `key=value` label of cfg's instance on its MCP containers.
pub fn instance_label(cfg: &Config) -> String {
    format!("{LABEL_INSTANCE}={}", cfg.get(config::INSTANCE))
}

/// One shared MCP server container: the local one (talking to the local SonarQube) or one per remote server.
#[derive(Clone)]
pub struct Container {
    pub cfg: Arc<Config>,
    pub log: Log,
    /// The host port, bound to 127.0.0.1.
    pub port: u16,
    /// The image to run: a tag for the local container; for remotes the exact
    /// image ID the local one runs, so every server exposes the same tool schemas.
    pub image: String,
    /// The SonarQube URL as seen from inside the container.
    pub(super) sonar_url: String,
    /// Marks the class-data archive's owner, the local container: it settles and
    /// starts builds, checks that its JVM maps the archive and writes the
    /// archive's record. Remote containers only map a ready archive (read-only,
    /// -Xshare:auto) and never probe it or write the record.
    pub(super) owns_archive: bool,
    name: String,
}

impl Container {
    pub fn local(cfg: Arc<Config>, log: Log) -> Self {
        Self {
            name: cfg.mcp_container(),
            port: cfg.port(config::MCP_PORT),
            image: cfg.get(config::MCP_IMAGE).into(),
            sonar_url: cfg.server_url_in_network(),
            owns_archive: true,
            cfg,
            log,
        }
    }

    pub fn remote(cfg: Arc<Config>, log: Log, name: &str, url: &str, port: u16) -> Self {
        Self {
            name: format!("{}-{name}", cfg.mcp_container()),
            port,
            image: cfg.get(config::MCP_IMAGE).into(),
            sonar_url: url.into(),
            owns_archive: false,
            cfg,
            log,
        }
    }

    pub fn name(&self) -> String {
        self.name.clone()
    }

    /// The MCP endpoint on the host.
    #[allow(dead_code)] // the backends of `mcp` and `serve`
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/mcp", self.port)
    }

    /// The image ID the container runs, if it exists.
    #[allow(dead_code)] // the backends of `mcp` and `serve` run remotes on the local container's image
    pub fn running_image_id(&self) -> Option<String> {
        docker::inspect(&self.name).ok().map(|c| c.image_id)
    }

    /// Hashes everything that requires recreating the container to change; the
    /// same hash as the Go versions', or an upgrade would recreate it.
    pub(super) fn spec(&self) -> String {
        let port = self.port.to_string();
        let mut parts = vec![
            self.image.as_str(),
            &port,
            self.cfg.network(),
            &self.sonar_url,
            self.cfg.get(config::MCP_TOOLSETS),
            self.cfg.get(config::MCP_READ_ONLY),
            self.cfg.get(config::MCP_JAVA_OPTS),
        ];
        // Only when off, so the default keeps the spec (and the container) of
        // installs from before AppCDS. Whether an archive exists is not part of
        // the spec: a running container is never recreated to pick one up.
        if !self.cfg.bool(config::MCP_APPCDS) {
            parts.push("appcds=false");
        }
        files::sha256_hex(parts.join("\0").as_bytes(), 8)
    }

    /// Starts (or creates/recreates) the container and waits until it answers. A
    /// container it creates or starts maps the class-data archive when a finished
    /// one fits; without one it starts plain and, for the local container, a build
    /// starts in the background once the server answers.
    #[allow(dead_code)] // the backends of `mcp` and `serve` start it
    pub fn ensure(&self) -> Result<()> {
        let _lock = files::lock(&self.cfg.cache_dir, &format!("{}.lock", self.name))?;
        let existing = match docker::inspect(&self.name) {
            Ok(c) => Some(c),
            Err(e) if docker::is_not_found(&e) => None,
            Err(e) => return Err(e),
        };
        let spec = self.spec();
        if existing
            .as_ref()
            .is_some_and(|c| c.running() && c.label(LABEL_SPEC) == spec)
        {
            return self.wait_http();
        }
        // The archive only matters to a container this call creates or starts.
        let image_id = docker::image_id(&self.image).unwrap_or_default();
        let plan = cds::Plan::for_start(&self.cfg, &image_id, self.owns_archive);
        match existing {
            None => self.create(&spec, &plan)?,
            Some(c) if c.label(LABEL_SPEC) != spec => {
                (self.log)(&format!("MCP settings changed; recreating {}...", self.name));
                self.recreate(&spec, &plan)?;
            }
            // A newer image was pulled (auto-update), or an archive was built or
            // rejected since: pick it up while nothing uses the container. A
            // running container is never swapped mid-session.
            Some(c) if c.image_id != image_id || c.label(cds::LABEL) != plan.label() => {
                self.recreate(&spec, &plan)?;
            }
            Some(_) => docker::start(&self.name)?,
        }
        self.wait_http()?;
        if self.owns_archive {
            match plan {
                cds::Plan::Use(key) => cds::check(self, &key),
                cds::Plan::Build(key) => cds::start_build(self, &key),
                cds::Plan::Plain => {}
            }
        }
        Ok(())
    }

    fn recreate(&self, spec: &str, plan: &cds::Plan) -> Result<()> {
        docker::remove(&self.name)?;
        self.create(spec, plan)
    }

    fn create(&self, spec: &str, plan: &cds::Plan) -> Result<()> {
        (self.log)(&format!(
            "Creating shared MCP container {} ({})...",
            self.name, self.image
        ));
        let mut args: Vec<String> = ["run", "-d", "--init", "--name", &self.name].map(Into::into).into();
        args.extend(["--network".into(), self.cfg.network().into()]);
        args.extend(["-p".into(), format!("127.0.0.1:{}:8080", self.port)]);
        for label in [
            format!("{LABEL_MANAGED}=true"),
            instance_label(&self.cfg),
            format!("{LABEL_SPEC}={spec}"),
            format!("{}={}", cds::LABEL, plan.label()),
        ] {
            args.extend(["--label".into(), label]);
        }
        push_env(
            &mut args,
            [
                "SONARQUBE_TRANSPORT=http".into(),
                "SONARQUBE_HTTP_HOST=0.0.0.0".into(),
                format!("SONARQUBE_URL={}", self.sonar_url),
                "SONARQUBE_LOG_TO_FILE_DISABLED=true".into(),
            ],
        );
        push_env(&mut args, server_env(&self.cfg));
        let mut opts = java_opts(&self.cfg).to_owned();
        if let cds::Plan::Use(key) = plan {
            args.extend(["--mount".into(), cds::run_mount(&self.cfg)]);
            opts = cds::run_opts(&opts, key);
        }
        if !opts.is_empty() {
            push_env(&mut args, [format!("JAVA_TOOL_OPTIONS={opts}")]);
        }
        args.push(self.image.clone());
        docker::run(&args).map(drop).map_err(|e| {
            let text = e.to_string();
            if !text.contains("address already in use") && !text.contains("port is already allocated") {
                return e;
            }
            let _ = docker::remove(&self.name); // don't leave a container that can never start
            anyhow!(
                "port {} is already in use by another program; stop it or set {} (local) or the remote's port to a free one",
                self.port,
                config::MCP_PORT
            )
        })
    }

    /// Whether the MCP server answers 200 on /health now. The server's security
    /// filter answers it before authentication once Jetty is up, the same moment
    /// /mcp starts answering 401, and its tools are loaded before Jetty starts
    /// (SonarQubeMcpServer.start, 1.33). Unlike "any HTTP answer on /mcp", it
    /// rejects another program on the port, and it logs no auth failure per poll.
    #[allow(dead_code)] // the backends of `mcp` and `serve`
    pub fn alive(&self) -> bool {
        self.healthy(&http::within(Duration::from_secs(2)))
    }

    fn healthy(&self, agent: &ureq::Agent) -> bool {
        agent
            .get(format!("http://127.0.0.1:{}/health", self.port))
            .config()
            .proxy(None) // ureq would send loopback requests to HTTP_PROXY
            .build()
            .call()
            .is_ok_and(|r| r.status() == 200)
    }

    fn wait_http(&self) -> Result<()> {
        let agent = http::within(Duration::from_secs(2));
        let deadline = Instant::now() + START_TIMEOUT;
        while !self.healthy(&agent) {
            if Instant::now() > deadline {
                let logs = docker::run(&["logs", "--tail", "20", &self.name]).unwrap_or_default();
                bail!("MCP container not answering on {} after 90s\n{logs}", self.url());
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        Ok(())
    }

    #[allow(dead_code)] // `status` and the agent tools
    pub fn running(&self) -> bool {
        docker::inspect(&self.name).is_ok_and(|c| c.running())
    }

    pub fn stop(&self) -> Result<()> {
        docker::stop(&self.name)
    }
}

pub(super) fn push_env(args: &mut Vec<String>, vars: impl IntoIterator<Item = String>) {
    for var in vars {
        args.extend(["-e".into(), var]);
    }
}

/// The settings the MCP server and its training start both take from the environment.
pub(super) fn server_env(cfg: &Config) -> Vec<String> {
    let mut env = vec![];
    // "default" or empty: the server's own default toolsets.
    let toolsets = cfg.get(config::MCP_TOOLSETS).trim();
    if !toolsets.is_empty() && !toolsets.eq_ignore_ascii_case("default") {
        env.push(format!("SONARQUBE_TOOLSETS={toolsets}"));
    }
    if cfg.bool(config::MCP_READ_ONLY) {
        env.push("SONARQUBE_READ_ONLY=true".into());
    }
    env
}

/// The options of the MCP server's JVM, as JAVA_TOOL_OPTIONS carries them; empty
/// for "none" or empty: the JVM's own defaults.
pub(super) fn java_opts(cfg: &Config) -> &str {
    let opts = cfg.get(config::MCP_JAVA_OPTS).trim();
    if opts.eq_ignore_ascii_case("none") { "" } else { opts }
}

/// What the tests of this module and of `cds` share.
#[cfg(all(test, unix))]
pub(super) mod testing {
    use super::*;
    use std::fs;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::path::PathBuf;

    pub const IMAGE_ID: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    /// When the fake's containers start.
    pub const STARTED: &str = "2026-11-25T10:00:00.123456789Z";
    const DIR_ENV: &str = "SL_TEST_FAKE_DOCKER_DIR";

    /// A fake `docker` backed by a directory: c/<name>.json is a container's inspect
    /// output (absent: no such container), v/<name> a volume, logs/<name> a
    /// container's output, maps/<name> what its JVM maps, image the image ID. `run`
    /// creates a running container with the labels it was given (the build container
    /// exits with the status in buildexit, if set) and fails with a name conflict
    /// like the real CLI; its JVM maps the archive it is given unless nomap exists.
    /// `exec` answers the mapping probe (nosh, nocat: the image lacks them); `rm`
    /// removes a container. Every call is logged.
    const SCRIPT: &str = r##"#!/bin/sh
D=$(dirname "$0")
echo "$*" >> "$D/calls.log"
last=""
for a in "$@"; do last=$a; done
case "$1 $2" in
"container inspect")
  [ -f "$D/c/$3.json" ] || { echo "Error: No such container: $3" >&2; exit 1; }
  cat "$D/c/$3.json" ;;
"image inspect") cat "$D/image" ;;
"volume inspect")
  [ -f "$D/v/$3" ] || { echo "Error: no such volume: $3" >&2; exit 1; } ;;
"volume create") touch "$D/v/$last" ;;
logs*) cat "$D/logs/$last" 2>/dev/null ;;
rm*) rm -f "$D/c/$last.json" ;;
"exec "*)
  name=$2
  case "$3" in
  sh)
    [ -f "$D/nosh" ] && { echo 'OCI runtime exec failed: exec: "sh": executable file not found in $PATH' >&2; exit 127; }
    m=$(cat "$D/maps/$name" 2>/dev/null)
    m=${m##* } # the mapped file
    [ -n "$m" ] && case "$5" in *"'$m'"*) echo /proc/7/maps; exit 0 ;; esac
    exit 1 ;;
  cat)
    [ -f "$D/nocat" ] && { echo 'OCI runtime exec failed: exec: "cat": executable file not found in $PATH' >&2; exit 127; }
    case "$4" in
    /proc/1/task/1/children) echo 7 ;;
    /proc/7/maps) cat "$D/maps/$name" 2>/dev/null; echo "7f00 r-xp /opt/jdk/lib/server/libjvm.so" ;;
    esac ;;
  esac ;;
run*)
  [ -f "$D/portused" ] && { echo "Bind for 127.0.0.1:1 failed: port is already allocated" >&2; exit 125; }
  name="" labels="" prev=""
  for a in "$@"; do
    case "$prev" in
    --name) name=$a ;;
    --label) labels="$labels${labels:+,}\"${a%%=*}\":\"${a#*=}\"" ;;
    esac
    prev=$a
  done
  if [ -f "$D/c/$name.json" ]; then
    echo "docker: Error response from daemon: Conflict. The container name \"/$name\" is already in use by container \"abc\"." >&2
    exit 125
  fi
  status=running code=0
  case "$name" in *-cds) [ -f "$D/buildexit" ] && status=exited code=$(cat "$D/buildexit") ;; esac
  printf '[{"Name":"/%s","Image":"%s","Config":{"Image":"img","Labels":{%s}},"State":{"Status":"%s","ExitCode":%s,"StartedAt":"%s"}}]' \
    "$name" "$(cat "$D/image")" "$labels" "$status" "$code" "2026-11-25T10:00:00.123456789Z" > "$D/c/$name.json"
  # The JVM maps the archive it is given, unless the test says otherwise.
  for a in "$@"; do
    case "$a" in *-XX:SharedArchiveFile=*)
      f=${a#*-XX:SharedArchiveFile=}; f=${f%% *}
      [ -f "$D/nomap" ] || echo "7f00-7f01 rw-p 00001000 fc:00 1 $f" > "$D/maps/$name" ;;
    esac
  done
  echo cid ;;
esac
exit 0
"##;

    pub struct Docker {
        dir: PathBuf,
    }

    /// Runs `body` with the fake first on PATH. A test cannot change its own
    /// environment while others run, so this starts the test again as a process of
    /// its own, and only there runs the body.
    pub fn with_docker(body: impl FnOnce(&Docker)) {
        if let Some(dir) = std::env::var_os(DIR_ENV) {
            let d = Docker { dir: dir.into() };
            d.reset();
            return body(&d);
        }
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("docker");
        fs::write(&script, SCRIPT).unwrap();
        files::chmod(&script, 0o755).unwrap();
        let test = std::thread::current().name().unwrap().to_owned();
        let out = crate::process::command(crate::process::current_exe().unwrap())
            .args(["--exact", &test, "--nocapture"])
            .env(
                "PATH",
                format!("{}:{}", dir.path().display(), std::env::var("PATH").unwrap()),
            )
            .env(DIR_ENV, dir.path())
            .env("HTTP_PROXY", "http://127.0.0.1:1") // loopback never goes through it
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    impl Docker {
        /// Forgets every container, volume, call and config file.
        pub fn reset(&self) {
            for entry in fs::read_dir(&self.dir).unwrap().map(|e| e.unwrap().path()) {
                if entry.is_dir() {
                    fs::remove_dir_all(entry).unwrap();
                } else if !entry.ends_with("docker") {
                    fs::remove_file(entry).unwrap();
                }
            }
            for sub in ["c", "v", "logs", "maps"] {
                fs::create_dir(self.dir.join(sub)).unwrap();
            }
            self.write("image", IMAGE_ID);
        }

        pub fn write(&self, file: &str, content: &str) {
            fs::write(self.dir.join(file), content).unwrap();
        }

        /// Records a container that started now.
        pub fn container(&self, name: &str, status: &str, exit: i32, labels: &[(&str, &str)]) {
            let now = crate::gofmt::rfc3339_nano(std::time::SystemTime::now());
            self.container_since(name, status, exit, labels, &now);
        }

        pub fn container_since(&self, name: &str, status: &str, exit: i32, labels: &[(&str, &str)], started: &str) {
            let labels: std::collections::BTreeMap<_, _> = labels.iter().copied().collect();
            let inspected = serde_json::json!([{
                "Name": format!("/{name}"),
                "Image": IMAGE_ID,
                "Config": {"Image": "img", "Labels": labels},
                "State": {"Status": status, "ExitCode": exit, "StartedAt": started},
            }]);
            self.write(&format!("c/{name}.json"), &inspected.to_string());
        }

        pub fn calls(&self) -> Vec<String> {
            let log = fs::read_to_string(self.dir.join("calls.log")).unwrap_or_default();
            log.lines().map(Into::into).collect()
        }

        pub fn forget_calls(&self) {
            fs::remove_file(self.dir.join("calls.log")).unwrap();
        }

        /// The first call that starts with `prefix`.
        pub fn index(&self, prefix: &str) -> Option<usize> {
            self.calls().iter().position(|c| c.starts_with(prefix))
        }

        /// The `docker run` call that created `name`.
        pub fn run_of(&self, name: &str) -> Option<String> {
            let named = format!(" --name {name} ");
            self.calls()
                .into_iter()
                .find(|c| c.starts_with("run ") && c.contains(&named))
        }

        /// The local container of instance sltest, which answers on a fake MCP server.
        pub fn local(&self, settings: &[(&str, &str)]) -> Container {
            let mut cfg = Config::for_test(self.dir.join("home"));
            cfg.set_for_test(config::INSTANCE, "sltest");
            for (name, value) in settings {
                cfg.set_for_test(name, value);
            }
            let mut c = Container::local(Arc::new(cfg), Arc::new(|_| {}));
            c.port = fake_mcp(true);
            c
        }
    }

    /// Mimics the SonarQube MCP server's HTTP filters: /health answers 200 before
    /// authentication, anything else gets 401. Returns its port.
    pub fn fake_mcp(health: bool) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for mut client in listener.incoming().flatten() {
                let mut request = vec![];
                let mut b = [0; 1024];
                while !request.ends_with(b"\r\n\r\n") {
                    match client.read(&mut b) {
                        Ok(n @ 1..) => request.extend(&b[..n]),
                        _ => break,
                    }
                }
                let ok = health && request.starts_with(b"GET /health ");
                let status = if ok { "200 OK" } else { "401 Unauthorized" };
                let _ = write!(
                    client,
                    "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
            }
        });
        port
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::testing::*;
    use super::*;

    fn container(settings: &[(&str, &str)]) -> Container {
        let mut cfg = Config::for_test("/nonexistent");
        settings.iter().for_each(|(name, value)| cfg.set_for_test(name, value));
        Container::local(Arc::new(cfg), Arc::new(|_| {}))
    }

    #[test]
    fn alive_asks_health() {
        let mut c = container(&[]);
        c.port = fake_mcp(true);
        assert!(c.alive());
        // Another program on the port answers HTTP, but not the MCP server's /health.
        c.port = fake_mcp(false);
        assert!(!c.alive());
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        c.port = closed.local_addr().unwrap().port();
        drop(closed);
        assert!(!c.alive());
    }

    #[test]
    fn the_servers_settings() {
        let env = |toolsets, read_only| {
            server_env(&container(&[(config::MCP_TOOLSETS, toolsets), (config::MCP_READ_ONLY, read_only)]).cfg)
        };
        assert_eq!(env("issues,projects", "false"), ["SONARQUBE_TOOLSETS=issues,projects"]);
        assert_eq!(env(" Default ", "true"), ["SONARQUBE_READ_ONLY=true"]);
        assert!(env("", "false").is_empty());
        for (opts, want) in [
            (" -Xmx64m -XX:+UseSerialGC ", "-Xmx64m -XX:+UseSerialGC"),
            ("none", ""),
            ("", ""),
        ] {
            assert_eq!(java_opts(&container(&[(config::MCP_JAVA_OPTS, opts)]).cfg), want);
        }
    }

    /// The spec labels of the Go sonarless-mcp for these settings (internal/mcp,
    /// Container.spec). A change here recreates every user's container.
    #[test]
    fn the_container_spec_is_the_one_go_computed() {
        for (settings, local, remote) in [
            (&[][..], "e3ee6d419830580d", "ddfe0ea2646da3f3"),
            (&[(config::MCP_APPCDS, "false")], "655fb9465a343836", "ac0492f5362910bf"),
            (
                &[(config::MCP_IMAGE, "x/y:1"), (config::MCP_JAVA_OPTS, "-Xmx99m  -Da=b")],
                "263a2fccef5e6dc1",
                "e520efcef38b0363",
            ),
        ] {
            let c = container(&[&[(config::INSTANCE, "slbb"), (config::MCP_PORT, "39234")], settings].concat());
            assert_eq!(c.spec(), local, "{settings:?}");
            let r = Container::remote(c.cfg.clone(), c.log.clone(), "work", "http://sonar.example", 39235);
            assert_eq!(r.spec(), remote, "{settings:?}");
        }
    }

    #[test]
    fn every_container_carries_its_instance() {
        with_docker(|d| {
            let c = d.local(&[]);
            c.ensure().unwrap();
            let r = Container::remote(c.cfg.clone(), c.log.clone(), "work", "http://sonar.example", c.port);
            r.ensure().unwrap();
            for name in ["sltest-mcp", "sltest-mcp-work"] {
                let run = d.run_of(name).unwrap();
                assert!(run.contains(" --label sonarless-mcp.instance=sltest "), "{run}");
            }
        });
    }

    #[test]
    fn a_taken_port_says_what_to_change() {
        with_docker(|d| {
            let c = d.local(&[]);
            d.write("portused", "");
            let e = c.ensure().unwrap_err().to_string();
            let want = format!(
                "port {} is already in use by another program; stop it or set SONARLESS_MCP_PORT (local) or the remote's port to a free one",
                c.port
            );
            assert_eq!(e, want);
            assert!(d.index("rm -fv sltest-mcp").is_some());
        });
    }
}
