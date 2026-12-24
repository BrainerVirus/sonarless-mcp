//! Finds releases: the GitHub REST API and, when its rate limit is spent, the
//! github.com releases page.
use super::Error;
use super::http::{API_JSON, Ask, Http, HttpError, Token, read_body};
use crate::gofmt::json_time;
use crate::http::escape;
use crate::http::location;
use serde::Deserialize;
use std::fmt;
use std::io::Read;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use ureq::Body;
use ureq::http::{Response, StatusCode};

/// The GitHub repository that publishes sonarless-mcp releases.
pub const REPO: &str = "BrainerVirus/sonarless-mcp";
/// The GitHub REST API root.
const API_URL: &str = "https://api.github.com";
/// The GitHub web root: its releases pages are the fallback when the REST API is
/// rate-limited.
const WEB_URL: &str = "https://github.com";

const MAX_RELEASE_JSON: u64 = 1 << 20;

/// A published GitHub release.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Release {
    #[serde(rename = "tag_name")]
    pub tag: String,
    #[serde(rename = "html_url")]
    pub url: String,
    pub prerelease: bool,
    pub draft: bool,
    /// The background upgrade waits `SOAK_PERIOD` after it.
    #[serde(deserialize_with = "json_time::deserialize")]
    pub published_at: Option<SystemTime>,
    pub assets: Vec<Asset>,

    /// Set on a release read from the github.com releases page instead of the
    /// API: it lists no assets, so `asset` names any file under this release
    /// download URL, and it has no publication time.
    #[serde(skip)]
    download_base: Option<String>,
}

/// A file attached to a release.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Asset {
    pub name: String,
    #[serde(rename = "browser_download_url")]
    pub url: String,
    /// The asset's REST API URL: with Accept application/octet-stream it serves
    /// the same bytes when the download CDN fails.
    #[serde(rename = "url")]
    pub api_url: String,
}

impl Release {
    /// The tag without its leading "v".
    pub fn version(&self) -> &str {
        self.tag.strip_prefix('v').unwrap_or(&self.tag)
    }

    pub fn stable(&self) -> bool {
        !self.draft && !self.prerelease
    }

    /// Whether it was read from the github.com releases page because the REST
    /// API was rate-limited.
    pub fn via_web(&self) -> bool {
        self.download_base.is_some()
    }

    /// The asset called `name`. A release `via_web` returns every name; whether
    /// the file exists shows when it is fetched.
    pub fn asset(&self, name: &str) -> Option<Asset> {
        let listed = self.assets.iter().find(|a| a.name == name).cloned();
        listed.or_else(|| {
            Some(Asset {
                name: name.into(),
                url: format!("{}{}", self.download_base.as_ref()?, escape_path(name)),
                api_url: String::new(),
            })
        })
    }
}

/// `s` as one segment of a URL path.
fn escape_path(s: &str) -> String {
    escape(s).replace('+', "%20")
}

/// Reads releases from the GitHub REST API. When the API answers that its rate
/// limit is spent, it reads the release from the github.com releases page.
#[derive(Clone)]
pub struct Client {
    pub http: Http,
    pub api_url: String,
    /// The web root of the fallback.
    pub web_url: String,
    pub token: Token,
}

/// The REST API refusing a request because its rate limit is spent, with the
/// releases page failing too.
#[derive(Debug)]
pub struct RateLimit {
    /// None when GitHub did not say.
    reset: Option<SystemTime>,
    web: String,
}

impl fmt::Display for RateLimit {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let until = self.reset.map(|t| format!(" until {}", super::local_time(t, "%H:%M")));
        write!(
            f,
            "checking releases: GitHub's API is rate-limited{}; set GH_TOKEN (or log in with gh) and retry \
             (the releases page failed too: {})",
            until.unwrap_or_default(),
            self.web
        )
    }
}

/// What the REST API answered.
enum Answer {
    Release(Release),
    RateLimited { reset: Option<SystemTime> },
}

impl Client {
    pub fn new(http: Http) -> Self {
        Self {
            http,
            api_url: API_URL.into(),
            web_url: WEB_URL.into(),
            token: Arc::new(super::token::default_token),
        }
    }

    /// The newest release that is neither a draft nor a prerelease. When the API
    /// is rate-limited, the tag comes from where github.com/<repo>/releases/latest
    /// redirects, and the release is `via_web`.
    pub fn latest(&self) -> Result<Release, Error> {
        match self.get("releases/latest")? {
            Answer::Release(rel) => Ok(rel),
            Answer::RateLimited { reset } => self.web_release(reset, self.latest_tag()),
        }
    }

    /// The release for `tag` (with or without the leading "v"). When the API is
    /// rate-limited, the release page only confirms that the tag exists.
    pub fn tag(&self, tag: &str) -> Result<Release, Error> {
        let tag = format!("v{}", tag.strip_prefix('v').unwrap_or(tag));
        match self.get(&format!("releases/tags/{}", escape_path(&tag)))? {
            Answer::Release(rel) => Ok(rel),
            Answer::RateLimited { reset } => self.web_release(reset, self.tag_exists(&tag).map(|()| tag)),
        }
    }

    fn get(&self, path: &str) -> Result<Answer, Error> {
        let failed = |e: &dyn fmt::Display| Error::Other(format!("checking releases: {e}"));
        let ask = Ask {
            url: &format!("{}/repos/{REPO}/{path}", self.api_url),
            accept: API_JSON,
            token: Some((&self.api_url, &self.token)),
        };
        let resp = self.http.get(&ask).map_err(|e| match e {
            HttpError::OffHttps { .. } => Error::refused("checking releases: the API redirected off https"),
            HttpError::Failed(e) => failed(&e),
        })?;
        let status = resp.status();
        if status == StatusCode::NOT_FOUND {
            return Err(Error::NotFound);
        }
        if status != StatusCode::OK {
            return match rate_limited(resp, SystemTime::now()) {
                Some(limited) => Ok(limited),
                None => Err(failed(&format!("GitHub answered HTTP {}", status.as_u16()))),
            };
        }
        let body = read_body(resp, MAX_RELEASE_JSON)
            .map_err(|e| failed(&e))?
            .ok_or_else(|| failed(&"the answer is too long"))?;
        let rel: Release = serde_json::from_slice(&body).map_err(|e| failed(&e))?;
        if rel.tag.is_empty() {
            return Err(failed(&"the answer has no tag"));
        }
        Ok(Answer::Release(rel))
    }

    /// Reads the latest release's tag from the Location that
    /// github.com/<repo>/releases/latest redirects to (.../releases/tag/<tag>),
    /// without following it: no HTML is downloaded. A redirect anywhere else (the
    /// releases list, when there is no release) means there is none.
    fn latest_tag(&self) -> Result<String, Error> {
        let url = format!("{}/{REPO}/releases/latest", self.web_url);
        let failed = |e: String| Error::Other(format!("{url}: {e}"));
        let resp = self.http.get_unfollowed(&url).map_err(page_error)?;
        let status = resp.status();
        if status == StatusCode::NOT_FOUND {
            return Err(Error::NotFound);
        }
        if !status.is_redirection() {
            return Err(failed(format!("HTTP {}, not a redirect", status.as_u16())));
        }
        let from = url.parse().map_err(|e| failed(format!("{e}")))?;
        let to = location(&from, resp.headers()).ok_or_else(|| failed("no usable Location header".into()))?;
        let tag = to
            .path()
            .strip_prefix(&format!("/{REPO}/releases/tag/"))
            .ok_or(Error::NotFound)?;
        if tag.is_empty() || tag.contains(['/', '%']) {
            return Err(failed(format!("no tag in the redirect to {to}")));
        }
        Ok(tag.into())
    }

    /// Asks github.com whether release `tag` exists (HEAD of its page).
    fn tag_exists(&self, tag: &str) -> Result<(), Error> {
        let url = format!("{}/{REPO}/releases/tag/{}", self.web_url, escape_path(tag));
        match self.http.head(&url).map_err(page_error)?.status() {
            StatusCode::OK => Ok(()),
            StatusCode::NOT_FOUND => Err(Error::NotFound),
            status => Err(Error::Other(format!("{url}: HTTP {}", status.as_u16()))),
        }
    }

    /// The release the github.com releases page serves for `tag`, once the API
    /// was rate-limited until `reset`.
    fn web_release(&self, reset: Option<SystemTime>, tag: Result<String, Error>) -> Result<Release, Error> {
        let tag = tag.map_err(|e| match e {
            Error::NotFound => e,
            e => Error::RateLimited(RateLimit {
                reset,
                web: e.to_string(),
            }),
        })?;
        let base = format!("{}/{REPO}/releases", self.web_url);
        let escaped = escape_path(&tag);
        Ok(Release {
            tag,
            url: format!("{base}/tag/{escaped}"),
            download_base: Some(format!("{base}/download/{escaped}/")),
            ..Release::default()
        })
    }
}

fn page_error(e: HttpError) -> Error {
    Error::Other(match e {
        HttpError::OffHttps { .. } => "the releases page is not https".into(),
        HttpError::Failed(e) => e,
    })
}

/// Whether an answer is a spent rate limit: HTTP 403 or 429 with no requests
/// left (X-RateLimit-Remaining 0), a Retry-After, or a body naming a (secondary)
/// rate limit.
fn rate_limited(resp: Response<Body>, now: SystemTime) -> Option<Answer> {
    if !matches!(resp.status(), StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS) {
        return None;
    }
    let header = |name: &str| resp.headers().get(name)?.to_str().ok().map(str::to_owned);
    let seconds = |name: &str| header(name)?.parse().ok().map(Duration::from_secs);
    let exhausted = header("X-RateLimit-Remaining").as_deref() == Some("0");
    let retry_after = header("Retry-After").is_some();
    let reset = match seconds("Retry-After") {
        Some(wait) => now.checked_add(wait),
        None if exhausted => seconds("X-RateLimit-Reset").and_then(|at| UNIX_EPOCH.checked_add(at)),
        None => None,
    };
    let named = || {
        let mut body = vec![];
        let _ = resp.into_body().into_reader().take(4 << 10).read_to_end(&mut body);
        String::from_utf8_lossy(&body).to_lowercase().contains("rate limit")
    };
    (exhausted || retry_after || named()).then_some(Answer::RateLimited { reset })
}
