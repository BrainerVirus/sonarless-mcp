//! An HTTP server for tests: SonarQube, or an MCP container.
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;

pub struct Http {
    pub url: String,
}

pub struct Request {
    pub target: String,
    pub headers: BTreeMap<String, String>,
    pub body: String,
}

impl Request {
    pub fn path(&self) -> &str {
        self.target.split('?').next().unwrap()
    }

    /// The unescaped value of a query parameter, or "".
    pub fn query(&self, name: &str) -> String {
        let query = self.target.split_once('?').map_or("", |(_, q)| q);
        let value = query.split('&').find_map(|p| p.strip_prefix(name)?.strip_prefix('='));
        value
            .unwrap_or_default()
            .replace("%3A", ":")
            .replace("%2C", ",")
            .replace("%2F", "/")
    }

    pub fn token(&self) -> &str {
        self.headers
            .get("authorization")
            .map_or("", |a| a.trim_start_matches("Bearer "))
    }
}

pub enum Answer {
    Body(u16, &'static str, String),
    Redirect(&'static str),
    /// Closes the connection without an answer.
    Drop,
}

impl Answer {
    pub fn json(body: impl Into<String>) -> Self {
        Self::Body(200, "application/json", body.into())
    }

    pub fn status(status: u16, body: &str) -> Self {
        Self::Body(status, "application/json", body.into())
    }
}

impl Http {
    /// Serves until the test process ends.
    pub fn serve(handler: impl Fn(&Request) -> Answer + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let handler = Arc::new(handler);
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let handler = handler.clone();
                thread::spawn(move || answer(stream, &*handler));
            }
        });
        Self { url }
    }

    /// A URL nothing listens on.
    pub fn closed() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", listener.local_addr().unwrap())
    }
}

fn answer(stream: TcpStream, handler: &dyn Fn(&Request) -> Answer) -> Option<()> {
    let mut input = BufReader::new(stream.try_clone().ok()?);
    let mut output = stream;
    loop {
        let mut line = String::new();
        input.read_line(&mut line).ok()?;
        let target = line.split(' ').nth(1)?.to_owned();
        let mut headers = BTreeMap::new();
        loop {
            let mut line = String::new();
            input.read_line(&mut line).ok()?;
            let Some((name, value)) = line.split_once(':') else {
                break;
            };
            headers.insert(name.to_lowercase(), value.trim().to_owned());
        }
        let mut body = vec![0; headers.get("content-length").map_or(0, |n| n.parse().unwrap())];
        input.read_exact(&mut body).ok()?;
        let request = Request {
            target,
            headers,
            body: String::from_utf8(body).unwrap(),
        };
        let (status, kind, body) = match handler(&request) {
            Answer::Body(status, kind, body) => (status, kind, body),
            Answer::Redirect(to) => {
                write!(output, "HTTP/1.1 302 X\r\nLocation: {to}\r\nContent-Length: 0\r\n\r\n").ok()?;
                continue;
            }
            Answer::Drop => return None,
        };
        write!(
            output,
            "HTTP/1.1 {status} X\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .ok()?;
    }
}
