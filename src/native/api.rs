//! Calls SonarQube's Web API and words failures like the upstream MCP server.
use crate::http::{self, push_escaped};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::time::Duration;

const UNAUTHORIZED: &str = "SonarQube answered with Not authorized. Please check server credentials.";

pub enum ToolError {
    /// SonarQube rejected the token: the caller refreshes it and resends.
    Unauthorized,
    /// Shown to the agent as is.
    Failure(String),
    /// Shown after "An error occurred during the tool execution: ".
    Failed(String),
    /// A failed Web API call.
    Api {
        status: u16,
        text: String,
        /// SonarQube does not know the URL, rather than what was asked for.
        no_such_url: bool,
    },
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
            Self::Api { status: 403, .. } => {
                ". Please verify your token has the required permissions for this operation."
            }
            Self::Api { status: 404, .. } => ". Please verify your token is valid and the requested resource exists.",
            _ => "",
        };
        format!("An error occurred during the tool execution: {}{hint}", self.detail())
    }
}

/// Parameters in insertion order, absent values skipped, lists comma-joined.
#[derive(Default)]
pub struct Query(String);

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
        push_escaped(&mut self.0, v);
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
                push_escaped(&mut self.0, v.as_ref());
            }
        }
        self
    }
}

/// A SonarQube server, asked as the holder of one token.
pub struct Server {
    base: String,
    site: http::Site,
    /// For what a tool can do without: it must not wait for a server that hangs.
    quick: http::Site,
}

const QUICK: Duration = Duration::from_secs(3);

pub struct Session<'a> {
    server: &'a Server,
    token: &'a str,
}

impl Server {
    pub fn new(base: &str) -> Self {
        let base = base.strip_suffix('/').unwrap_or(base);
        Self {
            base: base.into(),
            site: http::Site::new(None),
            quick: http::Site::new(Some(QUICK)),
        }
    }

    pub fn with<'a>(&'a self, token: &'a str) -> Session<'a> {
        Session { server: self, token }
    }

    /// The version the server runs, which it tells without a token.
    pub fn version(&self) -> Option<String> {
        let url = format!("{}/api/server/version", self.base);
        let body = answer(&url, self.quick.get(&url, "")).ok()?;
        String::from_utf8(body).ok()
    }
}

impl Session<'_> {
    fn authorization(&self) -> String {
        match self.token {
            "" => String::new(),
            token => format!("Bearer {token}"),
        }
    }

    /// Fetches `path` and decodes its JSON answer.
    pub fn get<T: DeserializeOwned>(&self, path: &str, q: Query) -> Result<T> {
        let mark = if q.0.is_empty() { "" } else { "?" };
        let url = format!("{}{path}{mark}{}", self.server.base, q.0);
        let body = answer(&url, self.server.site.get(&url, &self.authorization()))?;
        serde_json::from_slice(&body).map_err(|e| ToolError::Failed(format!("unexpected answer from {url}: {e}")))
    }

    /// Sends a form and returns what SonarQube answers.
    pub fn post(&self, path: &str, form: Query) -> Result<Vec<u8>> {
        let url = format!("{}{path}", self.server.base);
        let form = ("application/x-www-form-urlencoded", form.0.as_bytes());
        answer(&url, self.server.site.post(&url, &self.authorization(), form))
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
    let errors = error_messages(body);
    let no_such_url =
        status == 404 && (errors.trim().is_empty() || errors.trim_start().to_lowercase().starts_with("unknown url"));
    let msg = if errors.is_empty() {
        let v: Value = serde_json::from_slice(body).unwrap_or_default();
        v["message"].as_str().unwrap_or_default().into()
    } else {
        errors
    };
    let text = match status {
        401 => return ToolError::Unauthorized,
        403 => format!(
            "SonarQube answered with {}",
            if msg.is_empty() { "Forbidden" } else { &msg }
        ),
        404 | 500.. => format!("SonarQube answered with Error {status} on {url}"),
        _ if msg.is_empty() => format!("Error {status} on {url}"),
        _ => format!("Error {status} on {url}: {msg}"),
    };
    ToolError::Api {
        status,
        text,
        no_such_url,
    }
}

/// The messages of SonarQube's {"errors":[{"msg":...}]}.
fn error_messages(body: &[u8]) -> String {
    let v: Value = serde_json::from_slice(body).unwrap_or_default();
    let msgs: Option<Vec<&str>> = v["errors"]
        .as_array()
        .and_then(|es| es.iter().map(|e| e["msg"].as_str()).collect());
    msgs.unwrap_or_default().join(", ")
}
