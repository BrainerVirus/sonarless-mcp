//! Calls SonarQube's Web API and words failures like the upstream MCP server.
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::fmt::Write;

const UNAUTHORIZED: &str = "SonarQube answered with Not authorized. Please check server credentials.";

pub enum ToolError {
    /// SonarQube rejected the token: the caller refreshes it and resends.
    Unauthorized,
    /// Shown to the agent as is.
    Failure(String),
    /// Shown after "An error occurred during the tool execution: ".
    Failed(String),
    /// A failed Web API call.
    Api { status: u16, text: String },
}

pub type Result<T> = std::result::Result<T, ToolError>;

pub fn failure<T>(text: impl Into<String>) -> Result<T> {
    Err(ToolError::Failure(text.into()))
}

impl ToolError {
    /// The error's own words.
    pub fn detail(&self) -> &str {
        match self {
            Self::Unauthorized => UNAUTHORIZED,
            Self::Failure(text) | Self::Failed(text) | Self::Api { text, .. } => text,
        }
    }

    /// Upstream ToolExecutor.formatErrorMessage, or the tool's own text.
    pub fn message(&self) -> String {
        let hint = match self {
            Self::Failure(text) => return text.clone(),
            Self::Unauthorized => ". Please verify your token is valid and has the correct permissions.",
            Self::Api { status: 403, .. } => ". Please verify your token has the required permissions for this operation.",
            Self::Api { status: 404, .. } => ". Please verify your token is valid and the requested resource exists.",
            _ => "",
        };
        format!("An error occurred during the tool execution: {}{hint}", self.detail())
    }
}

/// Parameters in insertion order, absent values skipped, lists comma-joined.
#[derive(Default)]
pub struct Query(String);

/// Go's url.QueryEscape.
fn escape(out: &mut String, s: &str) {
    for b in s.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => write!(out, "%{b:02X}").expect("writing to a String"),
        }
    }
}

impl Query {
    fn begin(&mut self, name: &str) {
        if !self.0.is_empty() {
            self.0.push('&');
        }
        self.0.push_str(name);
        self.0.push('=');
    }

    pub fn val(mut self, name: &str, v: &str) -> Self {
        self.begin(name);
        escape(&mut self.0, v);
        self
    }

    pub fn opt<T: ToString>(self, name: &str, v: Option<T>) -> Self {
        match v {
            Some(v) => self.val(name, &v.to_string()),
            None => self,
        }
    }

    pub fn list<S: AsRef<str>>(mut self, name: &str, vs: &[S]) -> Self {
        if !vs.is_empty() {
            self.begin(name);
            for (i, v) in vs.iter().enumerate() {
                if i > 0 {
                    self.0.push(',');
                }
                escape(&mut self.0, v.as_ref());
            }
        }
        self
    }
}

pub struct Server {
    base: String,
    token: String,
    agent: ureq::Agent,
}

impl Server {
    pub fn new(base: &str, token: String) -> Self {
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .input_buffer_size(16 << 10)
            .output_buffer_size(16 << 10)
            .build();
        Self {
            base: base.strip_suffix('/').unwrap_or(base).into(),
            token,
            agent: config.into(),
        }
    }

    /// Fetches `path` and decodes its JSON answer.
    pub fn get<T: DeserializeOwned>(&self, path: &str, q: Query) -> Result<T> {
        let mark = if q.0.is_empty() { "" } else { "?" };
        let url = format!("{}{path}{mark}{}", self.base, q.0);
        let mut req = self.agent.get(&url);
        if !self.token.is_empty() {
            req = req.header("Authorization", format!("Bearer {}", self.token));
        }
        let body = answer(&url, req.call())?;
        serde_json::from_slice(&body).map_err(|e| ToolError::Failed(format!("unexpected answer from {url}: {e}")))
    }

    pub fn post(&self, path: &str, form: Query) -> Result<()> {
        let url = format!("{}{path}", self.base);
        let mut req = self.agent.post(&url).content_type("application/x-www-form-urlencoded");
        if !self.token.is_empty() {
            req = req.header("Authorization", format!("Bearer {}", self.token));
        }
        answer(&url, req.send(form.0)).map(drop)
    }
}

/// The body of a 2xx answer.
fn answer(url: &str, sent: std::result::Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Result<Vec<u8>> {
    let failed = |e| ToolError::Failed(format!("{url}: {e}"));
    let mut resp = sent.map_err(failed)?;
    let status = resp.status().as_u16();
    let body = resp.body_mut().with_config().read_to_vec().map_err(failed)?;
    if status / 100 == 2 {
        Ok(body)
    } else {
        Err(http_error(status, url, &body))
    }
}

/// Maps a failed answer the way upstream's ServerApiHelper.handleError does.
fn http_error(status: u16, url: &str, body: &[u8]) -> ToolError {
    let msg = json_error(body);
    let text = match status {
        401 => return ToolError::Unauthorized,
        403 => format!("SonarQube answered with {}", if msg.is_empty() { "Forbidden" } else { &msg }),
        404 | 500.. => format!("SonarQube answered with Error {status} on {url}"),
        _ if msg.is_empty() => format!("Error {status} on {url}"),
        _ => format!("Error {status} on {url}: {msg}"),
    };
    ToolError::Api { status, text }
}

/// SonarQube's {"errors":[{"msg":...}]} or {"message":...}.
fn json_error(body: &[u8]) -> String {
    let v: Value = serde_json::from_slice(body).unwrap_or_default();
    let msgs: Option<Vec<&str>> = v["errors"].as_array().and_then(|es| es.iter().map(|e| e["msg"].as_str()).collect());
    match msgs {
        Some(msgs) if !msgs.is_empty() => msgs.join(", "),
        _ => v["message"].as_str().unwrap_or_default().into(),
    }
}
