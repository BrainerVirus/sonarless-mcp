//! Calls the SonarQube Web API.
use crate::http;
use anyhow::{Result, bail};
use base64::prelude::{BASE64_STANDARD, Engine};
use serde::Deserialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use serde_json::value::RawValue;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

/// A client for one server, with basic auth (a token is a user with no password).
#[derive(Clone)]
pub struct Client {
    pub base_url: String,
    /// The Authorization header; empty without credentials.
    auth: String,
    site: Arc<http::Site>,
}

/// A non-2xx answer.
#[derive(Debug)]
pub struct ApiError {
    pub status: u16,
    pub body: String,
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "sonarqube API {}: {}", self.status, self.body.trim())
    }
}

impl std::error::Error for ApiError {}

/// The HTTP status of an answer that was an error, if `e` is one.
pub fn status_of(e: &anyhow::Error) -> Option<u16> {
    e.downcast_ref::<ApiError>().map(|e| e.status)
}

/// Whether a server can be used from here.
#[derive(Clone, Debug, PartialEq)]
pub enum Reach {
    /// It answers; whatever it says, auth is checked separately.
    Up,
    /// It answers with a redirect that is not followed: what to tell the user.
    BadRedirect(String),
    /// No answer: offline, VPN down.
    Down,
}

type Params<'a> = &'a [(&'a str, &'a str)];

impl Client {
    pub fn with_password(base_url: &str, user: &str, pass: &str) -> Self {
        Self::within(base_url, user, pass, Duration::from_secs(30))
    }

    pub fn with_token(base_url: &str, token: &str) -> Self {
        Self::with_password(base_url, token, "")
    }

    /// A client whose requests take at most `limit`.
    pub fn within(base_url: &str, user: &str, pass: &str, limit: Duration) -> Self {
        let auth = match user {
            "" => String::new(),
            _ => format!("Basic {}", BASE64_STANDARD.encode(format!("{user}:{pass}"))),
        };
        Self {
            base_url: base_url.into(),
            auth,
            site: Arc::new(http::Site::new(Some(limit))),
        }
    }

    fn url(&self, path: &str, params: Params) -> String {
        let mark = if params.is_empty() { "" } else { "?" };
        format!("{}{path}{mark}{}", self.base_url, http::encode(params))
    }

    /// GETs a body as it is (e.g. a profile backup's XML).
    pub fn get_raw(&self, path: &str, params: Params) -> Result<Vec<u8>> {
        read(self.site.get(&self.url(path, params), &self.auth)?)
    }

    pub fn get<T: DeserializeOwned>(&self, path: &str, params: Params) -> Result<T> {
        Ok(serde_json::from_slice(&self.get_raw(path, params)?)?)
    }

    /// GETs an answer only its status matters of.
    pub fn check(&self, path: &str, params: Params) -> Result<()> {
        self.get_raw(path, params).map(drop)
    }

    /// POSTs a body of `content_type`.
    pub fn post_raw(&self, path: &str, content_type: &str, body: &[u8]) -> Result<Vec<u8>> {
        read(self.site.post(&self.url(path, &[]), &self.auth, (content_type, body))?)
    }

    /// POSTs a form.
    pub fn post(&self, path: &str, form: Params) -> Result<Vec<u8>> {
        self.post_raw(path, "application/x-www-form-urlencoded", http::encode(form).as_bytes())
    }

    /// /api/system/status (STARTING, UP, DB_MIGRATION_NEEDED, ...).
    pub fn status(&self) -> Result<String> {
        #[derive(Deserialize)]
        struct Answer {
            #[serde(default)]
            status: String,
        }
        Ok(self.get::<Answer>("/api/system/status", &[])?.status)
    }

    /// Asks for the status without needing a token.
    pub fn reach(&self) -> Reach {
        match self.status() {
            Err(e) if status_of(&e).is_none() => http::redirect_problem(&e).map_or(Reach::Down, Reach::BadRedirect),
            _ => Reach::Up,
        }
    }

    /// The server's version, if it says.
    pub fn version(&self) -> Option<String> {
        #[derive(Deserialize)]
        struct Answer {
            version: String,
        }
        self.get::<Answer>("/api/system/status", &[])
            .ok()
            .map(|r| r.version)
            .filter(|v| !v.is_empty())
    }

    /// Whether the credentials authenticate; an error means the server couldn't
    /// be asked (network trouble), as opposed to a rejection.
    pub fn check_auth(&self) -> Result<bool> {
        #[derive(Deserialize)]
        struct Answer {
            #[serde(default)]
            valid: bool,
        }
        match self.get::<Answer>("/api/authentication/validate", &[]) {
            Ok(r) => Ok(r.valid),
            Err(e) if matches!(status_of(&e), Some(401 | 403)) => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub fn valid(&self) -> bool {
        self.check_auth().unwrap_or(false)
    }

    /// Triggers the database upgrade after a server version bump.
    pub fn migrate_db(&self) -> Result<()> {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Answer {
            state: String,
            message: String,
        }
        let r: Answer = serde_json::from_slice(&self.post("/api/system/migrate_db", &[])?).unwrap_or_default();
        if r.state == "NOT_SUPPORTED" || r.state == "MIGRATION_FAILED" {
            bail!("{}: {}", r.state, r.message);
        }
        Ok(())
    }

    /// Creates a user token with the given name.
    pub fn generate_token(&self, name: &str) -> Result<String> {
        #[derive(Deserialize)]
        struct Answer {
            token: String,
        }
        Ok(serde_json::from_slice::<Answer>(&self.post("/api/user_tokens/generate", &[("name", name)])?)?.token)
    }

    /// Revokes a token by name (missing is fine).
    pub fn revoke_token(&self, name: &str) -> Result<()> {
        match self.post("/api/user_tokens/revoke", &[("name", name)]) {
            Err(e) if status_of(&e) != Some(404) => Err(e),
            _ => Ok(()),
        }
    }

    /// Creates the project if it doesn't exist.
    pub fn ensure_project(&self, key: &str, name: &str) -> Result<()> {
        #[derive(Deserialize)]
        struct Answer {
            #[serde(default)]
            components: Vec<IgnoredAny>,
        }
        if let Ok(r) = self.get::<Answer>("/api/projects/search", &[("projects", key)])
            && !r.components.is_empty()
        {
            return Ok(());
        }
        let name = if name.is_empty() { key } else { name };
        self.post("/api/projects/create", &[("project", key), ("name", name)])
            .map(drop)
    }

    /// The project's quality gate status (OK, ERROR, NONE).
    pub fn quality_gate(&self, key: &str) -> Result<String> {
        #[derive(Default, Deserialize)]
        #[serde(default, rename_all = "camelCase")]
        struct Answer {
            project_status: Status,
        }
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Status {
            status: String,
        }
        Ok(self
            .get::<Answer>("/api/qualitygates/project_status", &[("projectKey", key)])?
            .project_status
            .status)
    }

    /// The number of queued or running analysis reports.
    pub fn pending_tasks(&self, key: &str) -> Result<usize> {
        #[derive(Deserialize)]
        struct Answer {
            #[serde(default)]
            queue: Vec<IgnoredAny>,
        }
        Ok(self
            .get::<Answer>("/api/ce/component", &[("component", key)])?
            .queue
            .len())
    }

    /// The raw JSON of the project's metrics.
    pub fn measures(&self, key: &str, metrics: &[&str]) -> Result<Box<RawValue>> {
        self.get(
            "/api/measures/component",
            &[("component", key), ("metricKeys", &metrics.join(","))],
        )
    }

    /// The projects the token can browse, at most `max` of them, and whether the
    /// server has more (paged; api/components/search needs no admin rights,
    /// unlike api/projects/search).
    pub fn projects(&self, max: usize) -> Result<(Vec<ProjectRef>, bool)> {
        const PAGE: usize = 500; // the API's maximum
        #[derive(Deserialize)]
        struct Answer {
            #[serde(default)]
            paging: Paging,
            #[serde(default)]
            components: Vec<ProjectRef>,
        }
        #[derive(Default, Deserialize)]
        struct Paging {
            #[serde(default)]
            total: usize,
        }
        let mut refs = vec![];
        for page in 1.. {
            if refs.len() >= max {
                break;
            }
            let (ps, p) = (PAGE.to_string(), page.to_string());
            let r: Answer = self.get(
                "/api/components/search",
                &[("qualifiers", "TRK"), ("ps", &ps), ("p", &p)],
            )?;
            let last = r.components.len() < PAGE || page * PAGE >= r.paging.total;
            refs.extend(r.components);
            if last {
                let more = refs.len() > max;
                refs.truncate(max);
                return Ok((refs, more));
            }
        }
        refs.truncate(max);
        Ok((refs, true))
    }

    /// Whether the server knows the project key. A 404 is a clean "no"; other
    /// failures (network, 401/403) are errors.
    pub fn has_project(&self, key: &str) -> Result<bool> {
        match self.check("/api/components/show", &[("component", key)]) {
            Ok(()) => Ok(true),
            Err(e) if status_of(&e) == Some(404) => Ok(false),
            Err(e) => Err(e),
        }
    }
}

/// One project a server lists.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ProjectRef {
    pub key: String,
    pub name: String,
}

fn read(mut resp: ureq::http::Response<ureq::Body>) -> Result<Vec<u8>> {
    let status = resp.status().as_u16();
    let body = resp.body_mut().with_config().read_to_vec()?;
    if status / 100 != 2 {
        return Err(ApiError {
            status,
            body: String::from_utf8_lossy(&body).into(),
        }
        .into());
    }
    Ok(body)
}
