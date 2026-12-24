//! Authenticated requests to one server, following its redirects as Go does: the
//! credentials go along to the same host or a host below it. ureq drops them on
//! every redirect, which looks like a rejected token.
use super::agent_for;
use std::fmt;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};
use ureq::http::{HeaderMap, Method, Request, Response, Uri};
use ureq::{Agent, Body, Error};

/// A server that redirects somewhere else each time must not fill the memory.
const KEPT_AGENTS: usize = 4;
/// How many requests one call makes when it is redirected, as in Go.
const MAX_REQUESTS: usize = 10;

/// A redirect that is not followed.
#[derive(Debug)]
struct BadRedirect(String);

impl fmt::Display for BadRedirect {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for BadRedirect {}

fn bad_redirect(why: String) -> Error {
    Error::Other(Box::new(BadRedirect(why)))
}

/// What to say when a request failed because of where the server redirects: it is
/// neither unreachable nor rejecting the token.
pub fn redirect_problem(e: &anyhow::Error) -> Option<String> {
    match e.downcast_ref() {
        Some(Error::Other(e)) => e.downcast_ref::<BadRedirect>().map(ToString::to_string),
        _ => None,
    }
}

pub struct Site {
    /// Bounds a request, its redirects and its answer.
    total: Option<Duration>,
    /// By server, this one and those it redirects to: each may have its own proxy.
    /// Made on the first call: building one reads the system's certificates.
    agents: Mutex<Vec<(String, Agent)>>,
}

impl Site {
    pub fn new(total: Option<Duration>) -> Self {
        Self {
            total,
            agents: Mutex::default(),
        }
    }

    /// GETs `url` on this site, with `authorization` unless it is empty.
    pub fn get(&self, url: &str, authorization: &str) -> Result<Response<Body>, Error> {
        self.request(Method::GET, url, authorization, None)
    }

    /// POSTs a body of a content type to `url` on this site.
    pub fn post(&self, url: &str, authorization: &str, body: (&str, &[u8])) -> Result<Response<Body>, Error> {
        self.request(Method::POST, url, authorization, Some(body))
    }

    fn agent(&self, at: &Uri) -> Agent {
        let part = |part: Option<&str>| part.unwrap_or_default().to_ascii_lowercase();
        let server = format!(
            "{}://{}",
            part(at.scheme_str()),
            part(at.authority().map(|a| a.as_str()))
        );
        let mut agents = self.agents.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, agent)) = agents.iter().find(|(of, _)| *of == server) {
            return agent.clone();
        }
        let agent = agent_for(&server, None);
        agents.truncate(KEPT_AGENTS - 1);
        agents.push((server, agent.clone()));
        agent
    }

    fn request(
        &self,
        mut method: Method,
        url: &str,
        authorization: &str,
        mut body: Option<(&str, &[u8])>,
    ) -> Result<Response<Body>, Error> {
        let until = self.total.map(|total| Instant::now() + total);
        let mut trusted = !authorization.is_empty();
        let first: Uri = url.parse().map_err(|_| Error::BadUri(url.into()))?;
        let mut at = first.clone();
        for _ in 0..MAX_REQUESTS {
            let mut request = Request::builder().method(&method).uri(&at);
            if trusted {
                request = request.header("Authorization", authorization);
            }
            if let Some((content_type, _)) = body {
                request = request.header("Content-Type", content_type);
            }
            let agent = self.agent(&at);
            let left = until.map(|until| {
                until
                    .saturating_duration_since(Instant::now())
                    .max(Duration::from_millis(1))
            });
            let answer = match body {
                Some((_, body)) => {
                    let request = agent.configure_request(request.body(body)?).timeout_global(left);
                    agent.run(request.build())?
                }
                None => {
                    let request = agent.configure_request(request.body(())?).timeout_global(left);
                    agent.run(request.build())?
                }
            };
            let status = answer.status().as_u16();
            let next = match status {
                301 | 302 | 303 | 307 | 308 => location(&at, answer.headers()),
                _ => None,
            };
            let Some(next) = next else {
                let to = answer
                    .headers()
                    .get("Location")
                    .filter(|_| (301..=308).contains(&status));
                return match to {
                    Some(to) => Err(bad_redirect(format!("{at} redirects to an unusable address: {to:?}"))),
                    None => Ok(answer),
                };
            };
            if status < 307 {
                (method, body) = (Method::GET, None);
            }
            trusted = trusted && keeps_credentials(&first, &next);
            // Refused without a token too, so that every question about a server gets
            // the same answer.
            if exposes(&at, &next) {
                let server = at.authority().map_or("", |a| a.as_str());
                return Err(bad_redirect(format!(
                    "{server} redirects from https to {next}, where a token would travel unencrypted; correct the \
                     server's redirect or the remote's URL"
                )));
            }
            at = next;
        }
        Err(bad_redirect(format!(
            "{first} redirects more than {} times",
            MAX_REQUESTS - 1
        )))
    }
}

/// Whether a redirect leaves encryption behind.
fn exposes(from: &Uri, to: &Uri) -> bool {
    from.scheme_str() == Some("https") && to.scheme_str() != Some("https")
}

/// Whether credentials meant for `first` may go along to `to`: never to another
/// domain.
fn keeps_credentials(first: &Uri, to: &Uri) -> bool {
    let name = |uri: &Uri| uri.host().unwrap_or_default().to_ascii_lowercase();
    let (first, host) = (name(first), name(to));
    let is_name = !host.contains(':') && host.parse::<std::net::Ipv4Addr>().is_err();
    let below = || is_name && host.strip_suffix(&first).is_some_and(|sub| sub.ends_with('.'));
    !first.is_empty() && (host == first || below())
}

/// Where the Location header leads from `url`.
pub fn location(url: &Uri, headers: &HeaderMap) -> Option<Uri> {
    let to = headers.get("Location")?.to_str().ok()?;
    let to = to.split('#').next().unwrap_or_default();
    let (scheme, server) = (url.scheme_str()?, url.authority()?);
    let absolute = if to.is_empty() {
        return None;
    } else if to.starts_with("//") {
        format!("{scheme}:{to}")
    } else if to.starts_with('/') {
        format!("{scheme}://{server}{to}")
    } else if to.starts_with('?') {
        format!("{scheme}://{server}{}{to}", url.path())
    } else if to.split(['/', '?']).next().is_some_and(|start| start.contains(':')) {
        to.to_owned()
    } else {
        let dir = url.path().rsplit_once('/').map_or("", |(dir, _)| dir);
        format!("{scheme}://{server}{dir}/{to}")
    };
    let to: Uri = absolute.parse().ok().filter(|to: &Uri| to.host().is_some())?;
    let query = to.query().map(|q| format!("?{q}")).unwrap_or_default();
    let path = without_dots(to.path());
    format!("{}://{}{path}{query}", to.scheme_str()?, to.authority()?)
        .parse()
        .ok()
}

/// A path with its `.` and `..` segments resolved (RFC 3986, 5.2.4).
fn without_dots(path: &str) -> String {
    let mut kept: Vec<&str> = vec![];
    let segments: Vec<&str> = path.split('/').skip(1).collect();
    for (i, segment) in segments.iter().enumerate() {
        let last = i + 1 == segments.len();
        match *segment {
            "." | ".." => {
                if *segment == ".." {
                    kept.pop();
                }
                if last {
                    kept.push(""); // the directory keeps its slash
                }
            }
            segment => kept.push(segment),
        }
    }
    format!("/{}", kept.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc::{Receiver, channel};

    /// A server that answers each request by its path, and what it was asked.
    fn serve(answer: fn(&str) -> String) -> (String, Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (asked, requests) = channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = BufReader::new(stream.unwrap());
                let mut head = String::new();
                while !head.ends_with("\r\n\r\n") && stream.read_line(&mut head).unwrap() > 0 {}
                let lines = head.to_lowercase();
                let header = |name: &str| lines.lines().find_map(|l| l.strip_prefix(name).map(str::to_owned));
                let length = header("content-length: ").and_then(|n| n.parse().ok()).unwrap_or(0);
                let mut body = vec![0; length];
                stream.read_exact(&mut body).unwrap();
                let line = head.lines().next().unwrap_or_default().replace(" HTTP/1.1", "");
                let login = header("authorization: ").unwrap_or_default();
                let _ = asked.send(format!("{line} [{login}] {}", String::from_utf8(body).unwrap()));
                let path = line.split(' ').nth(1).unwrap_or_default();
                let reply = format!(
                    "HTTP/1.1 {}Connection: close\r\nContent-Length: 0\r\n\r\n",
                    answer(path)
                );
                stream.get_mut().write_all(reply.as_bytes()).unwrap();
            }
        });
        (url, requests)
    }

    #[test]
    fn redirects_on_the_same_host_keep_the_credentials() {
        let (url, asked) = serve(|path| match path {
            "/a?x=1" => "302 F\r\nLocation: /sq/a?x=1\r\n".into(),
            "/moved" => "301 M\r\nLocation: new\r\n".into(),
            "/kept" => "307 T\r\nLocation: /new\r\n".into(),
            "/loop" => "302 F\r\nLocation: /loop\r\n".into(),
            "/nowhere" => "302 F\r\n".into(),
            "/broken" => "302 F\r\nLocation: http://\r\n".into(),
            _ => "200 OK\r\n".into(),
        });
        let site = Site::new(Some(Duration::from_secs(20)));
        let form = ("application/x-www-form-urlencoded", &b"k=v"[..]);
        assert_eq!(site.get(&format!("{url}/a?x=1"), "Bearer t").unwrap().status(), 200);
        site.post(&format!("{url}/moved"), "Bearer t", form).unwrap();
        site.post(&format!("{url}/kept"), "Bearer t", form).unwrap();
        assert_eq!(site.get(&format!("{url}/nowhere"), "").unwrap().status(), 302);
        let asked: Vec<_> = asked.try_iter().collect();
        assert_eq!(
            asked,
            [
                "GET /a?x=1 [bearer t] ",
                "GET /sq/a?x=1 [bearer t] ",
                "POST /moved [bearer t] k=v",
                "GET /new [bearer t] ",
                "POST /kept [bearer t] k=v",
                "POST /new [bearer t] k=v",
                "GET /nowhere [] ",
            ]
        );
        let broken = site.get(&format!("{url}/broken"), "Bearer t").unwrap_err();
        let broken = redirect_problem(&broken.into()).unwrap();
        assert!(broken.contains("redirects to an unusable address"), "{broken}");
        let looped = site.get(&format!("{url}/loop"), "Bearer t").unwrap_err();
        let looped = redirect_problem(&looped.into()).unwrap();
        assert!(looped.ends_with("/loop redirects more than 9 times"), "{looped}");
    }

    #[test]
    fn credentials_stay_with_the_host_they_are_for() {
        let uri = |s: &str| s.parse::<Uri>().unwrap();
        for (first, to, kept) in [
            ("http://sonar.corp", "https://sonar.corp/x", true),
            ("http://sonar.corp", "http://Sonar.corp:9000/x", true),
            ("http://corp.test", "https://sonar.corp.test", true),
            ("http://corp.test", "https://evilcorp.test", false),
            ("https://sonar.corp", "https://sso.corp", false),
            ("http://0.0.1", "http://10.0.0.1", false),
        ] {
            assert_eq!(keeps_credentials(&uri(first), &uri(to)), kept, "{first} -> {to}");
        }
        for (from, to, exposed) in [
            ("https://a.test", "http://a.test", true),
            ("https://a.test", "https://a.test", false),
            ("http://a.test", "http://a.test", false),
        ] {
            assert_eq!(exposes(&uri(from), &uri(to)), exposed, "{from} -> {to}");
        }
    }

    #[test]
    fn locations_are_resolved() {
        let from: Uri = "https://a.test/dir/page?q".parse().unwrap();
        for (to, want) in [
            ("https://b.test/x", "https://b.test/x"),
            ("//b.test/x", "https://b.test/x"),
            ("/x?y#z", "https://a.test/x?y"),
            ("x/y", "https://a.test/dir/x/y"),
            ("?n=1", "https://a.test/dir/page?n=1"),
            ("../x/./y?a=../b", "https://a.test/x/y?a=../b"),
            ("/../a/b/..", "https://a.test/a/"),
            ("https://b.test", "https://b.test/"),
        ] {
            let headers = HeaderMap::from_iter([(ureq::http::header::LOCATION, to.parse().unwrap())]);
            assert_eq!(location(&from, &headers).unwrap().to_string(), want);
        }
        assert!(location(&from, &HeaderMap::new()).is_none());
    }
}
