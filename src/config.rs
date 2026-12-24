//! Loads sonarless-mcp settings from layered sources: built-in defaults < user
//! config.env < project .sonarless.env < environment.
//!
//! Server and MCP settings are shared by every project (one SonarQube for the
//! whole machine), so a project file may only set scan-related keys.
use anyhow::{Context, Result, anyhow, bail};
use regex_lite::Regex;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{env, fmt, fs, io};

/// One setting: its env name, default and whether a project file may override it.
#[derive(Clone, Copy)]
pub struct Key {
    pub name: &'static str,
    pub default: &'static str,
    /// Settable from a project's .sonarless.env.
    pub project: bool,
    pub help: &'static str,
    /// Stands for `default` in --help (a long value).
    pub help_default: &'static str,
}

pub const INSTANCE: &str = "SONARLESS_INSTANCE";
pub const SONARQUBE_VERSION: &str = "SONARLESS_SONARQUBE_VERSION";
pub const SERVER_PORT: &str = "SONARLESS_SERVER_PORT";
pub const ADMIN_USER: &str = "SONARLESS_ADMIN_USER";
pub const ADMIN_PASS: &str = "SONARLESS_ADMIN_PASS";
pub const PLUGINS_DIR: &str = "SONARLESS_PLUGINS_DIR";
pub const MCP_PORT: &str = "SONARLESS_MCP_PORT";
pub const GATEWAY_PORT: &str = "SONARLESS_GATEWAY_PORT";
pub const MCP_IMAGE: &str = "SONARLESS_MCP_IMAGE";
pub const MCP_TOOLSETS: &str = "SONARLESS_MCP_TOOLSETS";
pub const MCP_READ_ONLY: &str = "SONARLESS_MCP_READ_ONLY";
pub const MCP_JAVA_OPTS: &str = "SONARLESS_MCP_JAVA_OPTS";
pub const MCP_APPCDS: &str = "SONARLESS_MCP_APPCDS";
pub const MCP_ENGINE: &str = "SONARLESS_MCP_ENGINE";
pub const IDLE_TIMEOUT: &str = "SONARLESS_IDLE_TIMEOUT";
pub const PROJECT_KEY: &str = "SONARLESS_PROJECT_KEY";
pub const PROJECT_NAME: &str = "SONARLESS_PROJECT_NAME";
pub const SOURCES: &str = "SONARLESS_SOURCES";
pub const SCANNER: &str = "SONARLESS_SCANNER";
pub const SCANNER_IMAGE: &str = "SONARLESS_SCANNER_IMAGE";
pub const SCAN_TESTS: &str = "SONARLESS_SCAN_TESTS";
pub const FAIL_ON_GATE: &str = "SONARLESS_FAIL_ON_GATE";
pub const METRICS_FILE: &str = "SONARLESS_METRICS_FILE";
pub const AUTO_UPDATE: &str = "SONARLESS_AUTO_UPDATE";
pub const UPDATE_NOTICE: &str = "SONARLESS_UPDATE_NOTICE";
pub const AGENT_TOOLS: &str = "SONARLESS_MCP_AGENT_TOOLS";
pub const WEB_HEAP: &str = "SONARLESS_WEB_HEAP";
pub const CE_HEAP: &str = "SONARLESS_CE_HEAP";
pub const SEARCH_HEAP: &str = "SONARLESS_SEARCH_HEAP";
pub const SERVER_AOT: &str = "SONARLESS_SERVER_AOT";

/// The MCP server's own HTTP default minus dependency-risks: its one tool needs
/// SonarQube's SCA (Enterprise), so on the local Community server it can only
/// fail, and it is ~7% of tools/list. The categories with no HTTP tools
/// (analysis, ide, cag) are left out.
pub const DEFAULT_MCP_TOOLSETS: &str =
    "coverage,duplications,issues,measures,projects,quality-gates,rules,security-hotspots";

/// SONARLESS_MCP_ENGINE values: the sonarqube-mcp container or the engine built
/// into sonarless-mcp (the default).
pub const ENGINE_JAVA: &str = "java";
pub const ENGINE_NATIVE: &str = "native";

/// Moves the config and cache dirs under one directory.
pub const HOME_ENV: &str = "SONARLESS_HOME";
/// Where clients that can only read the gateway token from the environment
/// (Cursor, VS Code, Codex) take it from.
pub const GATEWAY_TOKEN_ENV: &str = "SONARLESS_MCP_TOKEN";
/// The gateway's MCP endpoint path. It names the tool so a client entry
/// pointing at it is recognisably sonarless-mcp's own.
pub const GATEWAY_PATH: &str = "/sonarless-mcp";

const fn key(name: &'static str, default: &'static str, help: &'static str) -> Key {
    Key {
        name,
        default,
        project: false,
        help,
        help_default: "",
    }
}

const fn project_key(name: &'static str, default: &'static str, help: &'static str) -> Key {
    Key {
        name,
        default,
        project: true,
        help,
        help_default: "",
    }
}

/// Every supported setting.
pub const KEYS: &[Key] = &[
    key(
        SONARQUBE_VERSION,
        "26.12.0.136340-community",
        "SonarQube image tag (e.g. to match your CI's server)",
    ),
    key(
        SERVER_PORT,
        "9234",
        "host port for the SonarQube web UI/API (127.0.0.1)",
    ),
    key(ADMIN_USER, "admin", "local admin user"),
    key(ADMIN_PASS, "admin", "local admin password"),
    key(
        PLUGINS_DIR,
        "",
        "dir of extra plugin jars (default: <config dir>/plugins)",
    ),
    key(
        MCP_PORT,
        "9235",
        "host port for the shared MCP container (127.0.0.1), java engine only",
    ),
    key(
        GATEWAY_PORT,
        "9233",
        "host port of the gateway AI clients connect to directly over HTTP (127.0.0.1)",
    ),
    key(
        MCP_IMAGE,
        "sonarsource/sonarqube-mcp:latest",
        "SonarQube MCP server image",
    ),
    Key {
        name: MCP_TOOLSETS,
        default: DEFAULT_MCP_TOOLSETS,
        project: false,
        help: "comma-separated toolset names the MCP server enables; the value `default` (or empty) hands the choice to the MCP server",
        help_default: "the MCP server's own minus dependency-risks; see docs/configuration.md",
    },
    key(MCP_READ_ONLY, "false", "disable MCP write tools"),
    key(
        MCP_JAVA_OPTS,
        "-Xmx64m -XX:+UseSerialGC -XX:TieredStopAtLevel=1 -XX:ReservedCodeCacheSize=32m -XX:MaxMetaspaceSize=128m -Xss512k",
        "JVM options of the shared MCP server (JAVA_TOOL_OPTIONS); a small heap and C1-only JIT keep it near 200 MiB; none leaves the JVM defaults",
    ),
    key(
        MCP_ENGINE,
        ENGINE_NATIVE,
        "what answers the SonarQube MCP tools: native answers them inside sonarless-mcp from the SonarQube Web API, with no MCP container; java runs the sonarqube-mcp container (by default only when SONARLESS_MCP_TOOLSETS asks for a toolset native lacks)",
    ),
    key(
        MCP_APPCDS,
        "true",
        "start the shared MCP server from a class-data archive (AppCDS) built in the background for its image and JVM options: ready in about half the time with ~30 MiB less memory; false neither builds nor uses one",
    ),
    key(
        IDLE_TIMEOUT,
        "30m",
        "stop server+MCP after this long unused; 0 disables",
    ),
    key(
        WEB_HEAP,
        "256m",
        "max Java heap of SonarQube's web server (SonarQube's own default is 512m)",
    ),
    key(
        CE_HEAP,
        "384m",
        "max Java heap of SonarQube's compute engine, which processes scan reports; raise it if big projects fail with OutOfMemoryError (SonarQube's own: 512m)",
    ),
    key(
        SEARCH_HEAP,
        "256m",
        "Java heap of SonarQube's Elasticsearch; it also maps index files outside the heap (SonarQube's own: 512m)",
    ),
    key(
        SERVER_AOT,
        "true",
        "start SonarQube's web server and compute engine from JDK AOT caches each JVM writes when the server stops: restarts ready in about half the time; false neither writes nor uses them",
    ),
    key(INSTANCE, "sonarless", "prefix for the containers, network and volumes"),
    key(
        AGENT_TOOLS,
        "true",
        "expose sonarless_* tools (scan, status, project, remote sync) to agents next to the SonarQube tools",
    ),
    key(
        AUTO_UPDATE,
        "true",
        "upgrade daily in the background to a signed sonarless-mcp release once it is a day old, and pull a newer MCP image",
    ),
    key(
        UPDATE_NOTICE,
        "true",
        "in a terminal, say on stderr (at most once a day) when a newer sonarless-mcp release exists",
    ),
    project_key(PROJECT_KEY, "", "override the detected project key"),
    project_key(PROJECT_NAME, "", "override the detected project name"),
    project_key(
        SOURCES,
        ".",
        "sonar.sources for CLI scans without sonar-project.properties",
    ),
    project_key(
        SCANNER,
        "",
        "force scanner: cli, maven, gradle or dotnet (auto when empty)",
    ),
    project_key(
        SCANNER_IMAGE,
        "sonarsource/sonar-scanner-cli:12.5",
        "sonar-scanner CLI image",
    ),
    project_key(
        SCAN_TESTS,
        "false",
        "run tests during maven/gradle/dotnet scans (needed for coverage)",
    ),
    project_key(
        FAIL_ON_GATE,
        "false",
        "`sonarless-mcp scan` exits 2 when the quality gate fails, for CI and scripts (like scan --fail-on-gate)",
    ),
    project_key(
        METRICS_FILE,
        "sonar-metrics.json",
        "file written by `sonarless-mcp results`",
    ),
];

/// The variables sonarless-mcp reads that are not settings: they come from the
/// environment only, never from a config file.
pub const OTHER_ENV: &[(&str, &str)] = &[
    (
        HOME_ENV,
        "keep the config in this dir and the cache in its cache/ subdir instead of the OS dirs (tests, a second install)",
    ),
    (
        GATEWAY_TOKEN_ENV,
        "the gateway token, for clients that read it from the environment (Cursor, VS Code, Codex); setup connects them directly once it is set",
    ),
    (
        "SONARLESS_REMOTE_TOKEN",
        "token for `remote add` / `remote update`, instead of the hidden prompt",
    ),
    (
        "SONARLESS_GATEWAY_SUPERVISED",
        "set by the login service: on a self-update the gateway exits and the service restarts it (internal)",
    ),
    (
        "GH_TOKEN",
        "GitHub token for release checks and `upgrade` (5,000 API requests an hour instead of 60 per IP); without it, GITHUB_TOKEN, then the gh CLI's login",
    ),
    ("GITHUB_TOKEN", "GitHub token used when GH_TOKEN is unset"),
];

/// Describes every variable sonarless-mcp reads, for the root command's help.
pub fn env_help() -> String {
    let mut b = String::from(
        "Settings: environment, user config.env, or (marked [project]) a project's\n\
         .sonarless.env; `sonarless-mcp config` shows the effective values.\n",
    );
    for k in KEYS {
        b += &format!("  {}\n      {}", k.name, k.help);
        let default = if k.help_default.is_empty() {
            k.default
        } else {
            k.help_default
        };
        if !default.is_empty() {
            b += &format!(" (default: {default})");
        }
        b += if k.project { " [project]\n" } else { "\n" };
    }
    b += "\nOther environment variables:\n";
    for (name, help) in OTHER_ENV {
        b += &format!("  {name}\n      {help}\n");
    }
    b
}

const PORT_KEYS: [&str; 3] = [SERVER_PORT, MCP_PORT, GATEWAY_PORT];
const BOOL_KEYS: [&str; 8] = [
    MCP_READ_ONLY,
    MCP_APPCDS,
    SERVER_AOT,
    AGENT_TOOLS,
    AUTO_UPDATE,
    UPDATE_NOTICE,
    SCAN_TESTS,
    FAIL_ON_GATE,
];
const HEAP_KEYS: [&str; 3] = [WEB_HEAP, CE_HEAP, SEARCH_HEAP];
/// The SONARLESS_SCANNER values; empty detects the build.
const SCANNERS: [&str; 4] = ["cli", "maven", "gradle", "dotnet"];

/// An invalid port setting. It is an error, never a fallback to the default: a
/// second install or a test isolated on its own ports must not reach the real
/// install's.
#[derive(Clone, Debug)]
pub struct PortError {
    pub name: String,
    pub value: String,
    pub source: String,
}

impl fmt::Display for PortError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(
            f,
            "{}={:?} (from {}) is not a port number (1-65535)",
            self.name, self.value, self.source
        )
    }
}

impl std::error::Error for PortError {}

/// The resolved configuration.
#[derive(Clone, Default)]
pub struct Config {
    values: BTreeMap<&'static str, String>,
    sources: BTreeMap<&'static str, String>,
    /// User config dir (config.env, token).
    pub config_dir: PathBuf,
    /// Activity stamp, locks, tool cache, logs.
    pub cache_dir: PathBuf,
}

/// What `Config::load_for_repair` found besides the configuration.
#[derive(Default)]
pub struct Findings {
    pub warnings: Vec<String>,
    /// Invalid ports. Nothing may start or reach a server while there are any.
    pub problems: Vec<PortError>,
}

/// An environment variable; unset and empty are the same.
pub fn env_var(name: &str) -> Option<String> {
    env::var(name).ok().filter(|v| !v.is_empty())
}

/// The user's home directory.
pub fn home_dir() -> Option<PathBuf> {
    env_var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(Into::into)
}

/// The OS's per-user config and cache roots (Go's os.UserConfigDir and
/// os.UserCacheDir, which installed versions used).
pub fn os_dirs() -> Result<(PathBuf, PathBuf)> {
    if cfg!(windows) {
        let dir = |name: &str| {
            env_var(name)
                .map(PathBuf::from)
                .with_context(|| format!("%{name}% is not defined"))
        };
        return Ok((dir("AppData")?, dir("LocalAppData")?));
    }
    let home = || home_dir().context("$HOME is not defined");
    if cfg!(target_os = "macos") {
        return Ok((
            home()?.join("Library/Application Support"),
            home()?.join("Library/Caches"),
        ));
    }
    let xdg = |name: &str, under_home: &str| match env_var(name).map(PathBuf::from) {
        Some(d) if d.is_absolute() => Ok(d),
        Some(_) => Err(anyhow!("path in ${name} is relative")),
        None => Ok(home()?.join(under_home)),
    };
    Ok((xdg("XDG_CONFIG_HOME", ".config")?, xdg("XDG_CACHE_HOME", ".cache")?))
}

/// sonarless-mcp's config and cache dirs.
pub fn user_dirs() -> Result<(PathBuf, PathBuf)> {
    if let Some(d) = env_var(HOME_ENV).map(PathBuf::from) {
        let cache = d.join("cache");
        return Ok((d, cache));
    }
    let (config, cache) = os_dirs()?;
    Ok((config.join("sonarless-mcp"), cache.join("sonarless-mcp")))
}

impl Config {
    /// Resolves the configuration and its warnings. With a project root, its
    /// .sonarless.env is applied (scan keys only). An invalid port setting from
    /// any source is an error; another bad value is a warning and its default applies.
    pub fn load(project_root: Option<&Path>) -> Result<(Self, Vec<String>)> {
        let (c, found) = Self::load_for_repair(project_root)?;
        if !found.problems.is_empty() {
            bail!(
                "{}",
                found
                    .problems
                    .iter()
                    .map(PortError::to_string)
                    .collect::<Vec<_>>()
                    .join("\n")
            );
        }
        Ok((c, found.warnings))
    }

    /// `load` for the commands that show or repair the settings (config, doctor):
    /// an invalid port is kept as it is and returned as a problem instead of
    /// failing the load.
    pub fn load_for_repair(project_root: Option<&Path>) -> Result<(Self, Findings)> {
        let (config_dir, cache_dir) = user_dirs()?;
        let mut c = Self {
            config_dir,
            cache_dir,
            ..Self::default()
        };
        c.set_defaults();
        let mut found = Findings::default();

        let user_file = c.user_config_file();
        for (name, value) in read_env_file_if_any(&user_file)?.unwrap_or_default() {
            match lookup(&name) {
                Some(k) => c.set(k.name, value, user_file.display()),
                None => found
                    .warnings
                    .push(format!("{}: unknown key {name} ignored", user_file.display())),
            }
        }
        if let Some(root) = project_root {
            let file = root.join(".sonarless.env");
            for (name, value) in read_env_file_if_any(&file)?.unwrap_or_default() {
                let Some(k) = lookup(&name) else {
                    found
                        .warnings
                        .push(format!("{}: unknown key {name} ignored", file.display()));
                    continue;
                };
                if k.project {
                    c.set(k.name, value, file.display());
                    continue;
                }
                let m = MachineWide {
                    file: file.clone(),
                    name: k.name,
                    value,
                };
                if m.port() && !m.valid_port() {
                    // Ignored either way, but a typo meant to isolate an install
                    // must not leave it on the default port.
                    let source = file.display().to_string();
                    found.problems.push(PortError {
                        name: k.name.into(),
                        value: m.value,
                        source,
                    });
                } else {
                    found.warnings.push(m.warning());
                }
            }
        }
        for k in KEYS {
            if let Some(v) = env_var(k.name) {
                c.set(k.name, v, "env");
            }
        }
        // A bad port is a problem, kept as it is. Any other bad value must not
        // stop every command: say so and use the default instead.
        for k in KEYS {
            let Err(e) = c.check_key(k.name) else { continue };
            match e.downcast::<PortError>() {
                Ok(e) => found.problems.push(e),
                Err(e) => {
                    let default = if k.default.is_empty() { "(none)" } else { k.default };
                    found.warnings.push(format!("{e}; using the default {default}"));
                    c.values.remove(k.name);
                    c.sources.remove(k.name);
                    if !k.default.is_empty() {
                        c.set(k.name, k.default, "default");
                    }
                }
            }
        }
        Ok((c, found))
    }

    fn set_defaults(&mut self) {
        for k in KEYS.iter().filter(|k| !k.default.is_empty()) {
            self.set(k.name, k.default, "default");
        }
    }

    fn set(&mut self, name: &'static str, value: impl Into<String>, source: impl ToString) {
        self.values.insert(name, value.into());
        self.sources.insert(name, source.to_string());
    }

    /// Reports why a setting's value is unusable.
    fn check_key(&self, name: &str) -> Result<()> {
        let v = self.get(name);
        let bad = |why: &str| Err(anyhow!("{name}={v:?} (from {}) {why}", self.source(name)));
        if PORT_KEYS.contains(&name) && !valid_port(v) {
            return Err(PortError {
                name: name.into(),
                value: v.into(),
                source: self.source(name).into(),
            }
            .into());
        }
        if BOOL_KEYS.contains(&name) && !v.is_empty() && parse_bool(v).is_none() {
            return bad("is not true or false");
        }
        if HEAP_KEYS.contains(&name) && !v.is_empty() && !heap_size(v) {
            return bad("is not a heap size such as 256m or 1g");
        }
        if name == IDLE_TIMEOUT && self.idle_timeout().is_err() {
            return bad("is not a duration such as 30m or 1h (a bare number is minutes; 0 disables)");
        }
        if name == MCP_ENGINE && v != ENGINE_JAVA && v != ENGINE_NATIVE {
            return bad("is not java or native");
        }
        if name == SCANNER && !v.is_empty() && !SCANNERS.contains(&v) {
            return bad("is not cli, maven, gradle or dotnet (empty detects the build)");
        }
        Ok(())
    }

    /// Reports whether `name` is a known setting, allowed in a project file when
    /// `project`, and whether `value` passes the checks `load` runs. The value is
    /// checked against the defaults, not the files: a file that already holds a
    /// bad value elsewhere must not block fixing it.
    pub fn check_value(&self, name: &str, value: &str, project: bool) -> Result<()> {
        let k = lookup(name).ok_or_else(|| anyhow!("unknown setting {name}; `sonarless-mcp --help` lists them"))?;
        if project && !k.project {
            bail!("{name} is machine-wide (one shared server), so it can't be set per project; drop --project");
        }
        if value.is_empty() {
            return Ok(());
        }
        let mut trial = Self {
            config_dir: self.config_dir.clone(),
            cache_dir: self.cache_dir.clone(),
            ..Self::default()
        };
        trial.set_defaults();
        trial.set(k.name, value, "the new value");
        trial.check_key(k.name)
    }

    /// The path of the user-level config.env.
    pub fn user_config_file(&self) -> PathBuf {
        self.config_dir.join("config.env")
    }

    /// A setting's value ("" if unset).
    pub fn get(&self, name: &str) -> &str {
        self.values.get(name).map_or("", String::as_str)
    }

    /// Where a setting's value came from ("" if unset).
    pub fn source(&self, name: &str) -> &str {
        self.sources.get(name).map_or("", String::as_str)
    }

    pub fn port(&self, name: &str) -> u16 {
        self.get(name).parse().unwrap_or(0)
    }

    pub fn bool(&self, name: &str) -> bool {
        parse_bool(self.get(name)).unwrap_or(false)
    }

    /// SONARLESS_IDLE_TIMEOUT; none means never stop.
    pub fn idle_timeout(&self) -> Result<Option<Duration>> {
        let v = self.get(IDLE_TIMEOUT).trim();
        let d = match v.parse::<i64>() {
            _ if v.is_empty() => return Ok(None),
            Ok(minutes) => u64::try_from(minutes).map(|m| Duration::from_secs(m * 60)).ok(),
            Err(_) => crate::gofmt::parse_duration(v),
        };
        let d = d.with_context(|| {
            format!(
                "{IDLE_TIMEOUT}={v:?} (from {}): invalid duration",
                self.source(IDLE_TIMEOUT)
            )
        })?;
        Ok((!d.is_zero()).then_some(d))
    }

    /// The engine that answers the SonarQube MCP tools. A chosen
    /// SONARLESS_MCP_ENGINE is kept; the default is native unless
    /// SONARLESS_MCP_TOOLSETS asks for a toolset it has no tools for (`default`
    /// or empty brings back dependency-risks), which keeps the java container.
    pub fn engine(&self) -> &str {
        if self.source(MCP_ENGINE) == "default" && !self.native_lacks().is_empty() {
            return ENGINE_JAVA;
        }
        self.get(MCP_ENGINE)
    }

    /// Whether the SonarQube MCP tools are answered in-process.
    pub fn native(&self) -> bool {
        self.engine() == ENGINE_NATIVE
    }

    /// Why the default engine is java, or none.
    pub fn engine_reason(&self) -> Option<String> {
        let lacks = self.native_lacks();
        (self.source(MCP_ENGINE) == "default" && !lacks.is_empty()).then(|| {
            format!(
                "{MCP_TOOLSETS} asks for {}, which only the java engine serves",
                lacks.join(", ")
            )
        })
    }

    /// The toolsets SONARLESS_MCP_TOOLSETS asks for that the native engine has no tools for.
    fn native_lacks(&self) -> Vec<&str> {
        let spec = self.get(MCP_TOOLSETS).trim();
        if spec.is_empty() || spec.eq_ignore_ascii_case("default") {
            return vec!["dependency-risks"]; // the MCP server's own default has it
        }
        let mut out = vec![];
        for t in spec.split(',').map(str::trim).filter(|t| !t.is_empty()) {
            if !DEFAULT_MCP_TOOLSETS.split(',').any(|n| n == t) && !out.contains(&t) {
                out.push(t);
            }
        }
        out
    }

    // Docker resource names, all derived from SONARLESS_INSTANCE.

    pub fn server_container(&self) -> String {
        format!("{}-server", self.get(INSTANCE))
    }

    pub fn mcp_container(&self) -> String {
        format!("{}-mcp", self.get(INSTANCE))
    }

    /// The AppCDS archive volume of the shared MCP server and the one-off
    /// container that builds it. Not "<instance>-mcp-cds": that is the container
    /// of a remote named "cds".
    pub fn cds_name(&self) -> String {
        format!("{}-cds", self.get(INSTANCE))
    }

    /// The docker network shared by server, scanners and MCP.
    pub fn network(&self) -> &str {
        self.get(INSTANCE)
    }

    pub fn server_image(&self) -> String {
        format!("sonarqube:{}", self.get(SONARQUBE_VERSION))
    }

    /// The host dir of extra plugin jars, if there is one.
    pub fn plugins_dir(&self) -> Option<PathBuf> {
        let set = self.get(PLUGINS_DIR);
        let dir = if set.is_empty() {
            self.config_dir.join("plugins")
        } else {
            set.into()
        };
        dir.is_dir().then_some(dir)
    }

    /// The SonarQube URL as seen from the host.
    pub fn server_url(&self) -> String {
        format!("http://localhost:{}", self.port(SERVER_PORT))
    }

    /// The SonarQube URL as seen from containers on the network.
    pub fn server_url_in_network(&self) -> String {
        format!("http://{}:9000", self.server_container())
    }

    /// The shared MCP endpoint on the host.
    pub fn mcp_url(&self) -> String {
        format!("http://127.0.0.1:{}/mcp", self.port(MCP_PORT))
    }

    /// The gateway's MCP endpoint on the host.
    pub fn gateway_url(&self) -> String {
        format!("http://127.0.0.1:{}{GATEWAY_PATH}", self.port(GATEWAY_PORT))
    }

    /// Answers without a token once the gateway is up.
    pub fn gateway_health_url(&self) -> String {
        format!("http://127.0.0.1:{}/health", self.port(GATEWAY_PORT))
    }

    /// Holds the local secret clients send to the gateway.
    pub fn gateway_token_file(&self) -> PathBuf {
        self.config_dir.join("mcp-gateway-token")
    }

    /// The gateway token, created (random, owner-only, no trailing newline so
    /// file references read it verbatim) on first use.
    pub fn gateway_token(&self) -> Result<String> {
        let file = self.gateway_token_file();
        for _ in 0..=20 {
            match fs::read_to_string(&file) {
                Ok(t) if !t.trim().is_empty() => return Ok(t.trim().into()),
                Ok(_) => {} // another process is creating it right now
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    crate::files::create_private_dir(&self.config_dir)?;
                    let token = crate::files::random_hex(32)?;
                    match crate::files::create_private(&file, token.as_bytes()) {
                        Ok(()) => return Ok(token),
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                        Err(e) => return Err(e.into()),
                    }
                }
                Err(e) => return Err(e).with_context(|| file.display().to_string()),
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        bail!("{} is empty; delete it and retry", file.display())
    }

    /// Every key with its value and source, for `sonarless-mcp config`.
    pub fn describe(&self) -> Vec<String> {
        let line = |k: &Key| {
            let source = if self.source(k.name).is_empty() {
                "unset"
            } else {
                self.source(k.name)
            };
            format!("{:<28} {:<36} # {source}", k.name, self.get(k.name))
        };
        KEYS.iter().map(line).collect()
    }

    /// The SONAR_*_JAVAOPTS environment entries for the heaps set in the config,
    /// each replacing SonarQube's own options for that process (its defaults: web
    /// and compute engine -Xmx512m -Xms128m, Elasticsearch -Xmx512m -Xms512m
    /// -XX:MaxDirectMemorySize=256m).
    pub fn server_java_opts(&self) -> Vec<String> {
        let mut out = vec![];
        for (name, process) in [(WEB_HEAP, "WEB"), (CE_HEAP, "CE")] {
            let heap = self.get(name);
            if !heap.is_empty() {
                out.push(format!(
                    "SONAR_{process}_JAVAOPTS=-Xmx{heap} -Xms128m -XX:+HeapDumpOnOutOfMemoryError"
                ));
            }
        }
        let heap = self.get(SEARCH_HEAP);
        if !heap.is_empty() {
            // Elasticsearch wants its minimum and maximum heap equal.
            out.push(format!(
                "SONAR_SEARCH_JAVAOPTS=-Xmx{heap} -Xms{heap} -XX:MaxDirectMemorySize=256m -XX:+HeapDumpOnOutOfMemoryError"
            ));
        }
        out
    }
}

/// A machine-wide setting found in a project's .sonarless.env, where it is
/// ignored: one SonarQube server serves every project.
pub struct MachineWide {
    pub file: PathBuf,
    pub name: &'static str,
    pub value: String,
}

impl MachineWide {
    pub fn port(&self) -> bool {
        PORT_KEYS.contains(&self.name)
    }

    pub fn valid_port(&self) -> bool {
        self.port() && valid_port(&self.value)
    }

    /// Says it is ignored and how to set it machine-wide. Only a port's value is
    /// repeated; another setting may hold a secret.
    pub fn warning(&self) -> String {
        let (file, name, value, set) = (self.file.display(), self.name, &self.value, self.set_command());
        if !self.port() {
            return format!(
                "{file}: {name} is ignored: it is machine-wide (one server for every project); set it with `{set}`"
            );
        }
        if self.valid_port() {
            return format!(
                "{file}: {name}={value} is ignored: ports are machine-wide (one server for every project); set it with `{set}`"
            );
        }
        format!(
            "{file}: {name}={value:?} is ignored: ports are machine-wide (one server for every project), and it is not a port number; set one with `{set}`"
        )
    }

    /// Sets it machine-wide, in the user config.env.
    pub fn set_command(&self) -> String {
        let value = match (self.valid_port(), self.port()) {
            (true, _) => &self.value,
            (_, true) => "<port 1-65535>",
            _ => "<value>",
        };
        format!("sonarless-mcp config set {} {value}", self.name)
    }
}

/// The machine-wide settings in a project's .sonarless.env, sorted by name.
pub fn project_machine_wide(project_root: &Path) -> Result<Vec<MachineWide>> {
    let file = project_root.join(".sonarless.env");
    let found = read_env_file_if_any(&file)?.unwrap_or_default();
    let machine_wide = |(name, value): (String, String)| {
        lookup(&name).filter(|k| !k.project).map(|k| MachineWide {
            file: file.clone(),
            name: k.name,
            value,
        })
    };
    Ok(found.into_iter().filter_map(machine_wide).collect())
}

pub fn lookup(name: &str) -> Option<&'static Key> {
    KEYS.iter().find(|k| k.name == name)
}

fn valid_port(v: &str) -> bool {
    v.parse::<u16>().is_ok_and(|n| n > 0)
}

/// Go's strconv.ParseBool, which the files were written for.
fn parse_bool(v: &str) -> Option<bool> {
    match v {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Some(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Some(false),
        _ => None,
    }
}

/// A Java -Xmx value: a positive number of megabytes or gigabytes.
fn heap_size(v: &str) -> bool {
    Regex::new("^[1-9][0-9]*[mMgG]$").is_ok_and(|re| re.is_match(v))
}

fn read_env_file_if_any(path: &Path) -> Result<Option<BTreeMap<String, String>>> {
    match read_env_file(path) {
        Err(e)
            if e.downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        r => r.map(Some),
    }
}

/// Parses KEY=VALUE lines (optional `export `, quotes, # comments).
pub fn read_env_file(path: &Path) -> Result<BTreeMap<String, String>> {
    let text = fs::read(path)?;
    let mut vals = BTreeMap::new();
    for (i, line) in String::from_utf8_lossy(&text).lines().enumerate() {
        let s = line.trim_start_matches('\u{feff}').trim(); // BOM from Windows editors
        if s.is_empty() || s.starts_with('#') {
            continue;
        }
        let s = s.strip_prefix("export ").unwrap_or(s);
        let (k, v) = s
            .split_once('=')
            .ok_or_else(|| anyhow!("{}:{}: expected KEY=VALUE", path.display(), i + 1))?;
        vals.insert(k.trim().to_owned(), env_value(v.trim()).to_owned());
    }
    Ok(vals)
}

/// Quoted: the value ends at the matching quote; anything after (e.g. "#
/// comment") is ignored, and # inside quotes is kept.
fn env_value(v: &str) -> &str {
    match v.chars().next() {
        Some(q @ ('"' | '\'')) => v[1..].split_once(q).map_or(v, |(inside, _)| inside),
        _ => v.split_once(" #").map_or(v, |(value, _)| value.trim()),
    }
}

/// Sets name=value in a KEY=value file such as config.env: the key's existing
/// line is replaced in place, other lines and comments are kept, and a missing
/// key is appended. The file is replaced atomically.
pub fn set_in_file(path: &Path, name: &str, value: &str) -> Result<()> {
    edit_file(path, name, Some(format!("{name}={}", quote_value(value))))
}

/// Removes name's lines from the file and reports whether there were any.
pub fn unset_in_file(path: &Path, name: &str) -> Result<bool> {
    let text = match fs::read(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        r => r?,
    };
    if !String::from_utf8_lossy(&text)
        .split('\n')
        .any(|l| line_key(l) == Some(name))
    {
        return Ok(false);
    }
    edit_file(path, name, None)?;
    Ok(true)
}

fn edit_file(path: &Path, name: &str, mut line: Option<String>) -> Result<()> {
    let old = match fs::read(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => vec![],
        r => r?,
    };
    let old = String::from_utf8_lossy(&old).replace("\r\n", "\n");
    let mut out = String::new();
    let mut push = |l: &str| {
        out += l;
        out.push('\n');
    };
    if !old.is_empty() {
        for l in old.strip_suffix('\n').unwrap_or(&old).split('\n') {
            if line_key(l) != Some(name) {
                push(l);
            } else if let Some(new) = line.take() {
                push(&new);
            }
        }
    }
    if let Some(new) = line {
        push(&new);
    }
    crate::files::replace(path, out.as_bytes(), 0o644)?;
    Ok(())
}

/// The key a KEY=value line sets (none for comments, blanks and other lines), as
/// `read_env_file` reads it.
fn line_key(l: &str) -> Option<&str> {
    let s = l.trim_start_matches('\u{feff}').trim();
    if s.starts_with('#') {
        return None;
    }
    s.strip_prefix("export ")
        .unwrap_or(s)
        .split_once('=')
        .map(|(k, _)| k.trim())
}

/// Quotes a value `read_env_file` would otherwise read differently: surrounding
/// spaces, a " #" comment marker or a leading quote.
fn quote_value(v: &str) -> String {
    if v == v.trim() && !v.contains(" #") && !v.starts_with(['"', '\'']) {
        return v.into();
    }
    if v.contains('"') {
        format!("'{v}'")
    } else {
        format!("\"{v}\"")
    }
}

#[cfg(test)]
impl Config {
    /// The defaults, with both dirs under `dir`, whatever the environment says.
    pub fn for_test(dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        let mut c = Self {
            cache_dir: dir.join("cache"),
            config_dir: dir,
            ..Self::default()
        };
        c.set_defaults();
        c
    }

    pub fn set_for_test(&mut self, name: &str, value: &str) {
        self.set(lookup(name).expect("a known setting").name, value, "test");
    }
}
