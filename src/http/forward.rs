//! Requests for http:// servers through an HTTP proxy, as Go and browsers send
//! them: `GET http://server/path` to the proxy itself. ureq asks every proxy for
//! a CONNECT tunnel instead, which many allow only to port 443.
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use std::fmt;
use ureq::config::Config;
use ureq::unversioned::transport::{Buffers, ConnectionDetails, Connector, DefaultConnector, NextTimeout, Transport};
use ureq::{Error, Proxy, ProxyProtocol};

/// ureq's connector, except for http:// servers behind an HTTP proxy.
#[derive(Debug)]
pub struct Forward {
    ureqs: DefaultConnector,
    /// The agent's configuration without the proxy, to reach the proxy with.
    direct: Config,
}

impl Forward {
    pub fn new(direct: Config) -> Self {
        Self {
            ureqs: DefaultConnector::default(),
            direct,
        }
    }
}

impl Connector for Forward {
    type Out = Box<dyn Transport>;

    fn connect(&self, details: &ConnectionDetails, chained: Option<()>) -> Result<Option<Self::Out>, Error> {
        let http = |p: &&Proxy| matches!(p.protocol(), ProxyProtocol::Http | ProxyProtocol::Https);
        let Some(proxy) = details.config.proxy().filter(http) else {
            return self.ureqs.connect(details, chained);
        };
        let server = match details.uri.authority() {
            Some(a) if details.uri.scheme_str() == Some("http") => a.as_str().rsplit('@').next().unwrap_or_default(),
            _ => return self.ureqs.connect(details, chained),
        };
        let to_proxy = ConnectionDetails {
            uri: proxy.uri(),
            addrs: details.resolver.resolve(proxy.uri(), &self.direct, details.timeout)?,
            config: &self.direct,
            request_level: details.request_level,
            resolver: details.resolver,
            now: details.now,
            timeout: details.timeout,
            current_time: details.current_time.clone(),
            run_connector: details.run_connector.clone(),
            register_shutdown: details.register_shutdown.clone(),
        };
        let login = proxy.username().map(|user| {
            let login = BASE64_STANDARD.encode(format!("{user}:{}", proxy.password().unwrap_or_default()));
            format!("Proxy-Authorization: Basic {login}\r\n")
        });
        let connected = self.ureqs.connect(&to_proxy, chained)?;
        Ok(connected.map(|connection| {
            Box::new(Forwarded {
                connection,
                pending: Some((format!("http://{server}"), login.unwrap_or_default())),
            }) as _
        }))
    }
}

/// A connection to the proxy that carries one request.
struct Forwarded {
    connection: Box<dyn Transport>,
    /// What the request's head still needs: the server before its path, and the
    /// proxy's login.
    pending: Option<(String, String)>,
}

impl fmt::Debug for Forwarded {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Forwarded") // never the login
    }
}

impl Transport for Forwarded {
    fn buffers(&mut self) -> &mut dyn Buffers {
        self.connection.buffers()
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), Error> {
        let Some((server, login)) = self.pending.take() else {
            return self.connection.transmit_output(amount, timeout);
        };
        // The first write starts with the request line, `GET /path HTTP/1.1`.
        let text = self.connection.buffers().output()[..amount].to_vec();
        let head = for_proxy(&text, &server, &login).ok_or(Error::InvalidProxyUrl)?;
        let room = self.connection.buffers().output().len();
        for part in head.chunks(room) {
            self.connection.buffers().output()[..part.len()].copy_from_slice(part);
            self.connection.transmit_output(part.len(), timeout)?;
        }
        Ok(())
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, Error> {
        self.connection.await_input(timeout)
    }

    /// Never used again: a second request's head would need the same.
    fn is_open(&mut self) -> bool {
        false
    }

    fn is_tls(&self) -> bool {
        self.connection.is_tls()
    }
}

/// `text`, which starts with a request line, with `server` before its path and
/// `login`, a header line or nothing, after it.
fn for_proxy(text: &[u8], server: &str, login: &str) -> Option<Vec<u8>> {
    let path = text.iter().position(|b| *b == b' ')? + 1;
    let headers = text.windows(2).position(|w| w == b"\r\n")? + 2;
    let parts = [
        &text[..path],
        server.as_bytes(),
        &text[path..headers],
        login.as_bytes(),
        &text[headers..],
    ];
    Some(parts.concat())
}
