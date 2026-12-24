//! One SonarQube server the bridge can query.
use super::lock;
use crate::native;
use crate::project::Project;
use crate::remote::{self, Found};
use crate::sonar::Client;
use crate::sonar::api::Reach;
use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// How a backend's MCP requests are answered.
pub enum Endpoint {
    /// POSTed to a shared MCP container.
    Http(String),
    /// In this process, from the server's Web API.
    Native(Box<native::Engine>),
}

/// Starts whatever the backend needs (containers); cheap when up.
pub type Ensure = Box<dyn Fn() -> Result<()> + Send + Sync>;
/// Returns a valid token; true means the last one was rejected.
pub type Token = Box<dyn Fn(bool) -> Result<String> + Send + Sync>;

/// One SonarQube server: the local one, or a configured remote one.
pub struct Backend {
    /// "local" or the remote's name; the agent passes it as `server`.
    pub name: String,
    /// One line for the agent, e.g. "remote CI server (branch develop)".
    pub about: String,
    /// SonarQube's base URL from the host, for project lookups.
    pub api_url: String,
    pub endpoint: Endpoint,
    pub ensure: Ensure,
    pub token: Token,
    /// The default for tools that take a branch ("" = the server's main branch).
    pub branch: String,
    /// Remote backends are optional: probed before use, never on the startup path.
    pub remote: bool,
    /// Maps a workspace's detected project key to its key on this server, as saved
    /// by `remote sync --key`.
    pub key_map: BTreeMap<String, String>,
    pub state: State,
}

/// What a backend learned while running.
#[derive(Default)]
pub struct State {
    /// How the server answered, and when it was asked. Held during the probe:
    /// concurrent calls share one.
    probe: Mutex<Option<(Instant, Reach)>>,
    /// Held during a boot: concurrent calls must not start the containers twice.
    boot: Mutex<()>,
    ready: AtomicBool,
    known: Mutex<Known>,
}

#[derive(Default)]
struct Known {
    token: String,
    /// The workspace's project here; tools default projectKey to it.
    project: Option<(String, Found)>,
    /// When the project was last looked up.
    checked: Option<Instant>,
    /// Said once with the next tool result (e.g. a key picked by closest match).
    note: Option<String>,
}

/// Caches reachability so an offline remote (VPN down) costs one quick check per
/// window instead of a hang per call.
const PROBE_TTL: Duration = Duration::from_secs(30);
/// How often a project not found on the local server is looked up again (it may
/// have been scanned since, e.g. by sonarless_scan).
const PROJECT_RECHECK: Duration = Duration::from_secs(15);
/// The same for a remote; each lookup may list its projects, so it is rarer.
const REMOTE_RECHECK: Duration = Duration::from_secs(5 * 60);

pub fn dir_name(p: Option<&Project>) -> String {
    p.and_then(|p| p.root.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

impl Backend {
    /// Checks that a remote server answers, with a short timeout.
    pub fn reachable(&self) -> Result<(), String> {
        let mut probe = lock(&self.state.probe);
        let reach = match &*probe {
            Some((at, reach)) if at.elapsed() < PROBE_TTL => reach.clone(),
            _ => {
                let reach = Client::within(&self.api_url, "", "", Duration::from_secs(3)).reach();
                *probe = Some((Instant::now(), reach.clone()));
                reach
            }
        };
        let why = match reach {
            Reach::Up => return Ok(()),
            Reach::BadRedirect(why) => format!("cannot be used: {why}"),
            Reach::Down => "is unreachable right now (VPN or network down?)".into(),
        };
        Err(format!(
            "server {:?} ({}) {why}; the local server still works",
            self.name, self.api_url
        ))
    }

    pub fn ready(&self) -> bool {
        self.state.ready.load(Ordering::SeqCst)
    }

    /// Makes the next call boot the backend (container, project check) first.
    pub fn not_ready(&self) {
        self.state.ready.store(false, Ordering::SeqCst);
    }

    pub fn current_token(&self) -> String {
        lock(&self.state.known).token.clone()
    }

    /// The workspace project's key here, when the server has it.
    pub fn project_key(&self) -> Option<String> {
        lock(&self.state.known).project.as_ref().map(|(key, _)| key.clone())
    }

    pub fn take_note(&self) -> Option<String> {
        lock(&self.state.known).note.take()
    }

    /// Makes the backend usable: containers up, token loaded, project known.
    pub fn boot(&self, p: Option<&Project>) -> Result<()> {
        let _booting = lock(&self.state.boot);
        (self.ensure)()?;
        if self.current_token().is_empty() {
            self.refresh(false)?;
        }
        self.check_project(p, true);
        self.state.ready.store(true, Ordering::SeqCst);
        Ok(())
    }

    pub fn refresh(&self, rejected: bool) -> Result<()> {
        let token = (self.token)(rejected).with_context(|| format!("{} SonarQube token", self.name))?;
        lock(&self.state.known).token = token;
        Ok(())
    }

    /// Decides whether projectKey defaults to the workspace's project on this server.
    pub fn check_project(&self, p: Option<&Project>, force: bool) {
        let Some(p) = p else { return };
        let every = if self.remote { REMOTE_RECHECK } else { PROJECT_RECHECK };
        {
            let known = lock(&self.state.known);
            if known.project.is_some() || (!force && known.checked.is_some_and(|at| at.elapsed() < every)) {
                return;
            }
        }
        if self.remote {
            return self.resolve_project(p);
        }
        let client = Client::with_token(&self.api_url, &self.current_token());
        let found = client.check("/api/components/show", &[("component", &p.key)]).is_ok();
        let mut known = lock(&self.state.known);
        known.project = found.then(|| (p.key.clone(), Found::Same));
        known.checked = Some(Instant::now());
    }

    /// Finds the workspace project on a remote: the saved key, the detected key, or
    /// the only strong match among the remote's projects, which is then announced
    /// once.
    fn resolve_project(&self, p: &Project) {
        let api = remote::Api::new(&self.api_url, &self.current_token());
        let mapped = self.key_map.get(&p.key).map(String::as_str);
        let res = api.resolve(mapped, &p.key, &dir_name(Some(p))).unwrap_or_default();
        let name = &self.name;
        let mut known = lock(&self.state.known);
        known.checked = Some(Instant::now());
        if let Some((key, found)) = &res.key {
            if *found == Found::Matched {
                known.note = Some(format!(
                    "note: server {name:?} has no project {:?} (this workspace's key, from {}); tools default to its \
                     only close match {key:?} there. If that is wrong, pass projectKey; the user can save the right key \
                     with `sonarless-mcp remote sync {name} --key <key>`.",
                    p.key, p.key_source
                ));
            } else if let Some(lost) = &res.mapped_missing {
                known.note = Some(format!(
                    "note: the saved key {lost:?} is no longer on server {name:?}; using {key:?}."
                ));
            }
        }
        known.project = res.key;
    }

    /// Drops the key this session found for the workspace, unless another call
    /// already did or the user saved it. Returns whether it was dropped.
    pub fn drop_project(&self, key: &str) -> bool {
        let mut known = lock(&self.state.known);
        known
            .project
            .take_if(|(k, found)| k == key && *found != Found::Mapped)
            .is_some()
    }

    /// Whether the user saved the workspace's key for this server.
    pub fn project_saved(&self) -> bool {
        matches!(lock(&self.state.known).project, Some((_, Found::Mapped)))
    }

    #[cfg(test)]
    pub fn set_project(&self, key: Option<&str>) {
        let mut known = lock(&self.state.known);
        known.project = key.map(|k| (k.into(), Found::Same));
        known.checked = None;
    }

    #[cfg(test)]
    pub fn set_ready(&self) {
        lock(&self.state.known).token = "t".into();
        self.state.ready.store(true, Ordering::SeqCst);
    }
}
