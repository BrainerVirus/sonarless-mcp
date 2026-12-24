//! Requests to GitHub: https only, redirects included, and the token only on
//! the REST API.
use crate::http::{Limits, agent_for};
use std::fmt::Display;
use std::io::{self, Read};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use ureq::Body;
use ureq::http::{HeaderMap, Method, Request, Response, Uri};

pub(super) const API_JSON: &str = "application/vnd.github+json";
const MAX_REDIRECTS: usize = 10;

/// Bounds one request, redirects and body included.
const REQUEST_LIMIT: Duration = Duration::from_secs(5 * 60);

type Transport = dyn Fn(Request<()>, Duration) -> Result<Response<Body>, ureq::Error> + Send + Sync;

/// Gives the token for the REST API, or none to ask unauthenticated.
pub type Token = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// Sends the requests of one run, following redirects itself: every hop is
/// checked before it is made.
#[derive(Clone)]
pub struct Http {
    transport: Arc<Transport>,
    /// When the whole run gives up.
    deadline: Instant,
}

/// Why a request got no answer.
pub(super) enum HttpError {
    OffHttps { redirected: bool },
    Failed(String),
}

/// What to ask for.
pub(super) struct Ask<'a> {
    pub url: &'a str,
    pub accept: &'a str,
    /// The REST API root and its token, which goes along only when `url` is on
    /// that root's host.
    pub token: Option<(&'a str, &'a Token)>,
}

impl Http {
    /// A client for a run that may take `total`.
    pub fn within(total: Duration) -> Self {
        // One per server: each may have its own proxy.
        let agents = Mutex::new(Vec::<(String, ureq::Agent)>::new());
        Self {
            transport: Arc::new(move |req, limit| {
                let server = host(req.uri());
                let agent = {
                    let mut agents = agents.lock().unwrap_or_else(PoisonError::into_inner);
                    match agents.iter().find(|a| a.0 == server) {
                        Some((_, agent)) => agent.clone(),
                        None => {
                            let agent = agent_for(&req.uri().to_string(), Limits::default());
                            agents.push((server, agent.clone()));
                            agent
                        }
                    }
                };
                let req = agent.configure_request(req).timeout_global(Some(limit)).build();
                agent.run(req)
            }),
            deadline: Instant::now() + total,
        }
    }

    /// Answers requests with `serve` instead of the network.
    #[cfg(test)]
    pub fn fake(serve: impl Fn(Request<()>) -> Response<Body> + Send + Sync + 'static) -> Self {
        Self {
            transport: Arc::new(move |req, _| Ok(serve(req))),
            deadline: Instant::now() + Duration::from_secs(60),
        }
    }

    pub(super) fn expired(&self) -> bool {
        Instant::now() >= self.deadline
    }

    pub(super) fn get(&self, ask: &Ask) -> Result<Response<Body>, HttpError> {
        self.request(&Method::GET, ask, MAX_REDIRECTS)
    }

    pub(super) fn head(&self, url: &str) -> Result<Response<Body>, HttpError> {
        self.request(&Method::HEAD, &Ask::page(url), MAX_REDIRECTS)
    }

    /// The answer of `url` itself, a redirect included.
    pub(super) fn get_unfollowed(&self, url: &str) -> Result<Response<Body>, HttpError> {
        self.request(&Method::GET, &Ask::page(url), 0)
    }

    /// Makes one request. A redirect to another host (the object storage the API
    /// sends assets to) drops the token for good.
    fn request(&self, method: &Method, ask: &Ask, redirects: usize) -> Result<Response<Body>, HttpError> {
        let failed = |url: &dyn Display, e: &dyn Display| HttpError::Failed(format!("{url}: {e}"));
        let until = self.deadline.min(Instant::now() + REQUEST_LIMIT);
        let mut url: Uri = ask.url.parse().map_err(|e| failed(&ask.url, &e))?;
        let first = host(&url);
        let mut token = ask
            .token
            .filter(|(api, _)| is_https(&url) && api.parse().is_ok_and(|api: Uri| host(&api) == first))
            .and_then(|(_, token)| token());
        let mut hops = 0;
        loop {
            if !is_https(&url) {
                return Err(HttpError::OffHttps { redirected: hops > 0 });
            }
            if host(&url) != first {
                token = None;
            }
            let mut req = Request::builder().method(method).uri(&url);
            if !ask.accept.is_empty() {
                req = req.header("Accept", ask.accept);
            }
            if ask.accept == API_JSON {
                req = req.header("X-GitHub-Api-Version", "2022-11-28");
            }
            if let Some(token) = &token {
                req = req.header("Authorization", format!("Bearer {token}"));
            }
            let req = req.body(()).map_err(|e| failed(&url, &e))?;
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(failed(&url, &"timed out"));
            }
            let resp = (self.transport)(req, left).map_err(|e| failed(&url, &e))?;
            let redirected = matches!(resp.status().as_u16(), 301 | 302 | 303 | 307 | 308);
            match location(&url, resp.headers()) {
                Some(next) if redirected && hops < redirects => url = next,
                Some(_) if redirected && redirects > 0 => {
                    return Err(failed(&url, &format!("stopped after {redirects} redirects")));
                }
                _ => return Ok(resp),
            }
            hops += 1;
        }
    }
}

impl<'a> Ask<'a> {
    fn page(url: &'a str) -> Self {
        Self {
            url,
            accept: "",
            token: None,
        }
    }
}

fn is_https(url: &Uri) -> bool {
    url.scheme_str() == Some("https")
}

/// The host of `url`, port included.
fn host(url: &Uri) -> String {
    url.authority()
        .map(|a| a.as_str().to_ascii_lowercase())
        .unwrap_or_default()
}

/// Where the Location header leads: an absolute URL or a path on `url`'s host.
pub(super) fn location(url: &Uri, headers: &HeaderMap) -> Option<Uri> {
    let to = headers.get("Location")?.to_str().ok()?;
    if to.starts_with('/') && !to.starts_with("//") {
        return format!("{}://{}{to}", url.scheme_str()?, url.authority()?).parse().ok();
    }
    to.parse().ok().filter(|to: &Uri| to.scheme().is_some())
}

/// Reads a body; none when it is longer than `limit` bytes.
pub(super) fn read_body(resp: Response<Body>, limit: u64) -> io::Result<Option<Vec<u8>>> {
    let mut out = vec![];
    resp.into_body().into_reader().take(limit + 1).read_to_end(&mut out)?;
    Ok((out.len() as u64 <= limit).then_some(out))
}
