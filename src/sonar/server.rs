use super::Client;
use super::api::status_of;
use crate::config::{self, Config};
use crate::{docker, files};
use anyhow::{Result, anyhow, bail};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const LABEL_MANAGED: &str = "sonarless-mcp.managed";
pub const LABEL_SPEC: &str = "sonarless-mcp.spec";
const TOKEN_NAME: &str = "sonarless-mcp";

/// Where progress lines go; never stdout in MCP mode.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

/// Manages the shared SonarQube container.
#[derive(Clone)]
pub struct Server {
    pub cfg: Arc<Config>,
    pub log: Log,
}

impl Server {
    pub(super) fn name(&self) -> String {
        self.cfg.server_container()
    }

    /// An admin API client for the host URL.
    pub fn admin(&self) -> Client {
        Client::with_password(
            &self.cfg.server_url(),
            self.cfg.get(config::ADMIN_USER),
            self.cfg.get(config::ADMIN_PASS),
        )
    }

    /// Hashes everything that requires recreating the container to change. The
    /// Go versions computed the same hash: a different one would recreate every
    /// user's container on the first start after an upgrade.
    pub(super) fn spec(&self) -> String {
        let plugins = self
            .cfg
            .plugins_dir()
            .map(|d| d.display().to_string())
            .unwrap_or_default();
        let mut parts = vec![
            self.cfg.server_image(),
            self.cfg.get(config::SERVER_PORT).into(),
            self.cfg.network().into(),
            plugins,
        ];
        parts.extend(self.cfg.server_java_opts());
        parts.extend(self.aot_spec());
        files::sha256_hex(parts.join("\0").as_bytes(), 8)
    }

    /// The named volume for one SonarQube dir (data, extensions, logs) of the
    /// configured version. Volumes are per version because SonarQube can't
    /// upgrade its embedded H2 database: a new version starts with fresh history,
    /// and switching back to an older version finds its data untouched.
    fn volume(&self, dir: &str) -> String {
        let safe = |c: char| {
            if c.is_ascii_alphanumeric() || "._-".contains(c) {
                c
            } else {
                '_'
            }
        };
        let version: String = self.cfg.get(config::SONARQUBE_VERSION).chars().map(safe).collect();
        format!("{}-{version}-{dir}", self.name())
    }

    pub fn running(&self) -> bool {
        docker::inspect(&self.name()).is_ok_and(|c| c.running())
    }

    /// Starts (or creates/recreates) the server and waits until it is UP with
    /// working admin credentials.
    pub fn ensure(&self) -> Result<()> {
        docker::available()?;
        let name = self.name();
        let _lock = files::lock(&self.cfg.cache_dir, &format!("{name}.lock"))?;
        docker::ensure_network(self.cfg.network())?;
        match docker::inspect(&name) {
            Err(e) if docker::is_not_found(&e) => {
                (self.log)(&format!(
                    "Creating SonarQube container {name} ({})...",
                    self.cfg.server_image()
                ));
                self.create()?;
            }
            Err(e) => return Err(e),
            Ok(c) if c.label(LABEL_SPEC) == self.spec() => {
                if !c.running() {
                    (self.log)(&format!("Starting SonarQube container {name}..."));
                    docker::start(&name)?;
                }
            }
            Ok(c) => {
                let image = self.cfg.server_image();
                if c.image == image {
                    (self.log)(&format!("SonarQube settings changed; recreating {name} (data kept)..."));
                } else {
                    let history = if docker::volume_exists(&self.volume("data")) {
                        "uses its saved history"
                    } else {
                        "starts with empty history (SonarQube can't upgrade its embedded database)"
                    };
                    (self.log)(&format!(
                        "SonarQube version changed ({} -> {image}); {history}, and {}'s data is kept for switching back.",
                        c.image, c.image
                    ));
                }
                docker::remove(&name)?;
                self.create()?;
            }
        }
        self.wait_ready()?;
        self.check_aot();
        Ok(())
    }

    fn create(&self) -> Result<()> {
        let port = self.cfg.get(config::SERVER_PORT);
        let mut args: Vec<String> = [
            "run",
            "-d",
            "--name",
            &self.name(),
            "--network",
            self.cfg.network(),
            "-p",
        ]
        .map(Into::into)
        .into();
        args.push(format!("127.0.0.1:{port}:9000"));
        for label in [format!("{LABEL_MANAGED}=true"), format!("{LABEL_SPEC}={}", self.spec())] {
            args.extend(["--label".into(), label]);
        }
        for dir in ["data", "extensions", "logs"] {
            args.extend(["-v".into(), format!("{}:/opt/sonarqube/{dir}", self.volume(dir))]);
        }
        if let Some(d) = self.cfg.plugins_dir() {
            args.extend([
                "-v".into(),
                format!("{}:/opt/sonarqube/extensions/plugins", d.display()),
            ]);
        }
        for env in self.cfg.server_java_opts() {
            args.extend(["-e".into(), env]);
        }
        let (before, after) = self.aot_run_args();
        args.extend(before);
        args.push(self.cfg.server_image());
        args.extend(after);
        docker::run(&args).map(drop).map_err(|e| {
            let taken = port_taken(&e);
            if taken {
                let _ = docker::remove(&self.name()); // don't leave a container that can never start
            }
            port_hint(e, port, config::SERVER_PORT)
        })
    }

    /// Polls until the server is UP, then checks the admin credentials.
    /// DB_MIGRATION_NEEDED is only upgradable on external databases; with
    /// per-version volumes it means the volume holds another version's data.
    fn wait_ready(&self) -> Result<()> {
        let admin = self.admin();
        let deadline = Instant::now() + Duration::from_secs(5 * 60);
        loop {
            let status = admin.status().unwrap_or_default();
            match status.as_str() {
                "UP" => break,
                "DB_MIGRATION_NEEDED" => admin.migrate_db().map_err(|e| {
                    anyhow!("SonarQube needs a database upgrade it can't do: {e}; start this version fresh with `sonarless-mcp reset --yes`")
                })?,
                _ => {}
            }
            if Instant::now() > deadline {
                let logs = docker::run(&["logs", "--tail", "30", &self.name()]).unwrap_or_default();
                bail!("SonarQube not UP after 5m (last status {status:?})\n{logs}");
            }
            std::thread::sleep(Duration::from_secs(2));
        }
        if !admin.valid() {
            bail!(
                "admin login {} failed on {}; fix {}/{} or run `sonarless-mcp reset --yes`",
                self.cfg.get(config::ADMIN_USER),
                self.cfg.server_url(),
                config::ADMIN_USER,
                config::ADMIN_PASS
            );
        }
        Ok(())
    }

    pub fn stop(&self) -> Result<()> {
        docker::stop(&self.name())
    }

    /// Deletes the container and the current version's data, then starts fresh.
    pub fn reset(&self) -> Result<()> {
        docker::remove(&self.name())?;
        for volume in ["data", "extensions", "logs"].map(|dir| self.volume(dir)) {
            if docker::volume_exists(&volume) {
                docker::run(&["volume", "rm", &volume])?;
            }
        }
        let _ = fs::remove_file(self.token_file());
        self.ensure()
    }

    fn token_file(&self) -> PathBuf {
        self.cfg.config_dir.join("token")
    }

    /// The stored token, not validated.
    pub fn stored_token(&self) -> Option<String> {
        let t = fs::read_to_string(self.token_file()).ok()?;
        Some(t.trim().to_owned()).filter(|t| !t.is_empty())
    }

    /// A valid user token, created if needed. Regeneration is serialized with a
    /// file lock and re-checked after locking, so concurrent clients never revoke
    /// a token another client just created.
    pub fn token(&self) -> Result<String> {
        let current = || {
            self.stored_token()
                .filter(|t| Client::with_token(&self.cfg.server_url(), t).valid())
        };
        if let Some(t) = current() {
            return Ok(t);
        }
        let _lock = files::lock(&self.cfg.cache_dir, "token.lock")?;
        if let Some(t) = current() {
            return Ok(t);
        }
        let admin = self.admin();
        admin.revoke_token(TOKEN_NAME)?;
        let t = admin.generate_token(TOKEN_NAME)?;
        files::write_private(&self.token_file(), t.as_bytes())?;
        Ok(t)
    }

    /// Whether the server answers at all, whatever it says.
    pub fn answers(&self) -> bool {
        self.admin().status().map_or_else(|e| status_of(&e).is_some(), |_| true)
    }
}

fn port_taken(e: &anyhow::Error) -> bool {
    let text = e.to_string();
    text.contains("address already in use") || text.contains("port is already allocated")
}

/// Turns Docker's "address already in use" into an actionable error.
pub fn port_hint(e: anyhow::Error, port: &str, key: &str) -> anyhow::Error {
    if !port_taken(&e) {
        return e;
    }
    anyhow!(
        "port {port} is already in use by another program; stop it or set {key} to a free port (e.g. in config.env)"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hashes the Go sonarless-mcp 0.24.1 labels its container with, for the
    /// default settings with and without the AOT caches (internal/sonar,
    /// Server.spec). A change here recreates every user's container.
    #[test]
    fn the_container_spec_is_the_one_go_computed() {
        let golden: serde_json::Value = serde_json::from_str(include_str!("testdata/spec.json")).unwrap();
        for case in golden.as_array().unwrap() {
            let mut cfg = Config::for_test("/nonexistent");
            for (name, value) in case["settings"].as_object().unwrap() {
                cfg.set_for_test(name, value.as_str().unwrap());
            }
            let s = Server {
                cfg: Arc::new(cfg),
                log: Arc::new(|_| {}),
            };
            assert_eq!(s.spec(), case["spec"].as_str().unwrap(), "{}", case["settings"]);
            assert_eq!(s.volume("data"), case["volume"].as_str().unwrap());
        }
    }
}
