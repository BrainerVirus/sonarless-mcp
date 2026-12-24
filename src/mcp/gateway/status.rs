//! What the gateway is doing, for `status`: the gateway's side (/status, token
//! required: it names the workspaces in use) and the command's.
use super::{Gateway, alive, lock, pid};
use crate::config::{self, Config};
use crate::idle::procs;
use crate::{gofmt, http};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Read;
use std::time::{Duration, SystemTime};

pub const PATH: &str = "/status";
/// The longest /status answer that is read.
const MAX_REPORT: u64 = 4 << 20;

/// One workspace the gateway serves.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GatewaySession {
    /// "" = the client sent none.
    pub workspace: String,
    #[serde(with = "gofmt::json_time")]
    pub last_request: Option<SystemTime>,
    /// Open GET event streams.
    pub streams: usize,
}

/// What `status` shows about the gateway.
#[derive(Debug, Default, Serialize)]
pub struct GatewayState {
    pub running: bool,
    #[serde(skip_serializing_if = "is_zero")]
    pub pid: u32,
    pub port: u16,
    pub url: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none", with = "gofmt::json_time")]
    pub started: Option<SystemTime>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub uptime: String,
    pub sessions: Vec<GatewaySession>,
    /// Why sessions are unknown while it runs (no token, an older gateway without
    /// /status, ...).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub note: String,
}

/// How long ago `t` was, to the second.
pub fn since(t: Option<SystemTime>) -> String {
    let ago = t.and_then(|t| t.elapsed().ok()).unwrap_or_default();
    gofmt::duration(Duration::from_secs((ago + Duration::from_millis(500)).as_secs()))
}

fn is_zero(pid: &u32) -> bool {
    *pid == 0
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Report {
    pid: u32,
    version: String,
    #[serde(with = "gofmt::json_time")]
    started: Option<SystemTime>,
    sessions: Option<Vec<GatewaySession>>,
}

impl Gateway {
    pub(super) fn report(&self) -> Report {
        let sessions = lock(&self.sessions);
        let session = |(workspace, s): (&String, &std::sync::Arc<super::Session>)| GatewaySession {
            workspace: workspace.clone(),
            last_request: Some(*lock(&s.used)),
            streams: s.events.count(),
        };
        Report {
            pid: std::process::id(),
            version: self.version.into(),
            started: Some(self.started),
            sessions: Some(sessions.iter().map(session).collect()),
        }
    }
}

/// The gateway on this machine: whether it runs (it answers on its port, or its
/// recorded pid still runs `serve`), its pid and uptime, and the workspace sessions
/// it holds. It never starts anything.
pub fn state(cfg: &Config) -> GatewayState {
    state_among(cfg, procs::command_line)
}

pub(super) fn state_among(cfg: &Config, command_line: impl Fn(u32) -> Option<String>) -> GatewayState {
    let mut st = GatewayState {
        port: cfg.port(config::GATEWAY_PORT),
        url: cfg.gateway_url(),
        ..GatewayState::default()
    };
    if let Some(r) = pid::read(cfg).filter(|r| r.runs(command_line)) {
        (st.running, st.pid, st.started) = (true, r.pid, r.started);
    }
    match fetch(cfg) {
        Ok(r) => {
            (st.running, st.pid, st.version, st.started) = (true, r.pid, r.version, r.started);
            st.sessions = r.sessions.unwrap_or_default();
        }
        Err(e) if alive(cfg) => {
            st.running = true;
            st.note = format!("sessions unknown: {e:#}");
        }
        Err(_) if st.running => st.note = format!("not answering on {}", st.url),
        Err(_) => {}
    }
    if let Some(started) = st.started.filter(|_| st.running) {
        st.uptime = since(Some(started));
    }
    st
}

/// Asks the gateway for its sessions with the token from the token file; it never
/// creates the token.
fn fetch(cfg: &Config) -> Result<Report> {
    let file = cfg.gateway_token_file();
    let token = fs::read_to_string(&file).unwrap_or_default();
    let token = token.trim();
    if token.is_empty() {
        bail!("no gateway token in {}", file.display());
    }
    let url = format!("http://127.0.0.1:{}{PATH}", cfg.port(config::GATEWAY_PORT));
    let answer = http::within(&url, Duration::from_secs(1))
        .get(&url)
        .header("Authorization", format!("Bearer {token}"))
        .call()?;
    if answer.status() != 200 {
        bail!("gateway {PATH}: {}", answer.status());
    }
    let mut text = vec![];
    answer
        .into_body()
        .into_reader()
        .take(MAX_REPORT)
        .read_to_end(&mut text)?;
    serde_json::from_slice(&text).with_context(|| format!("gateway {PATH}"))
}
