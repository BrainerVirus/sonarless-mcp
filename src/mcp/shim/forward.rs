//! Sends a message to a backend and recovers from what can be recovered.
use super::message::{Message, decode_messages};
use super::{Backend, Endpoint, Shim, args, cache};
use crate::{http, native};
use anyhow::{Result, anyhow, bail};
use std::io;
use std::thread;
use std::time::{Duration, Instant};

/// The largest answer read from an MCP container.
const MAX_ANSWER: u64 = 64 << 20;

/// A backend's answer: its HTTP status and messages.
struct Answer {
    status: u16,
    messages: Vec<Message>,
    /// The MCP server is healthy but cannot take requests yet.
    starting: bool,
}

/// What sonarqube-mcp (since 1.35) answers for a moment after its first healthy
/// answer: the request found no handler, so nothing was done.
const NO_HANDLER: &[u8] = b"McpStatelessServerHandler.handleRequest(";
/// How long that may take.
const STARTING: Duration = Duration::from_secs(30);

/// A request that got no answer.
struct Lost {
    how: How,
    text: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum How {
    /// It never reached the server (refused, unreachable), so resending it can't
    /// duplicate an effect.
    NotSent,
    /// The connection failed after it was sent: the bridge reset or closed it
    /// (crashed, restarted, killed) before answering.
    Dropped,
    Other,
}

impl Lost {
    fn new(url: &str, e: ureq::Error) -> Self {
        use io::ErrorKind::*;
        let how = match &e {
            ureq::Error::HostNotFound | ureq::Error::ConnectionFailed => How::NotSent,
            ureq::Error::Timeout(ureq::Timeout::Connect | ureq::Timeout::Resolve) => How::NotSent,
            ureq::Error::Io(e) => match e.kind() {
                ConnectionRefused | HostUnreachable | NetworkUnreachable | AddrNotAvailable => How::NotSent,
                ConnectionReset | ConnectionAborted | BrokenPipe | UnexpectedEof => How::Dropped,
                _ => How::Other,
            },
            _ => How::Other,
        };
        Self {
            how,
            text: format!("Post {url:?}: {e}"),
        }
    }
}

impl Shim {
    /// Sends one message to a backend and returns the JSON-RPC replies. It recovers
    /// once from a rejected token, and once from a connection that failed:
    /// containers stopped (e.g. after the idle watcher ran), or a bridge that
    /// dropped the connection mid-request (crashed or restarting).
    pub(super) fn forward(&self, b: &Backend, msg: &Message, limit: Option<Duration>) -> Result<Vec<Message>> {
        let (mut first, mut rebooted) = (true, false);
        let asked = Instant::now();
        loop {
            let sent = self.post(b, msg, limit);
            if sent.as_ref().is_ok_and(|a| a.starting) && asked.elapsed() < limit.unwrap_or(STARTING).min(STARTING) {
                thread::sleep(Duration::from_millis(200));
                continue;
            }
            let first = std::mem::take(&mut first);
            let lost = match sent {
                Ok(a) if a.status == 401 && first => {
                    b.refresh(true)?;
                    continue;
                }
                Ok(a) if a.status == 401 => bail!("{} SonarQube rejected the token", b.name),
                // A failure may still carry a JSON-RPC error.
                Ok(a) if a.status / 100 == 2 || !a.messages.is_empty() => return Ok(a.messages),
                Ok(a) => bail!("{} MCP server returned HTTP {}", b.name, a.status),
                Err(lost) => lost,
            };
            let dropped = lost.how == How::Dropped;
            // Nothing was sent (containers stopped or restarting), or the request
            // reached a bridge that dropped it and sending it twice changes nothing
            // (a read-only tool): boot and send again, once. Other calls are not
            // resent: one that changes an issue may have happened.
            if !rebooted && (lost.how == How::NotSent || dropped && self.resendable(msg)) {
                rebooted = true;
                b.not_ready();
                match b.boot(self.project.as_ref()) {
                    Ok(()) => self.after_boot(),
                    Err(e) if dropped => return Err(self.dropped_error(b, msg, &lost.text, Some(e), false)),
                    Err(e) => return Err(e),
                }
                continue;
            }
            if dropped {
                b.not_ready(); // the next call checks the bridge (and restarts it) first
                return Err(self.dropped_error(b, msg, &lost.text, None, rebooted));
            }
            bail!(lost.text);
        }
    }

    fn post(&self, b: &Backend, msg: &Message, limit: Option<Duration>) -> Result<Answer, Lost> {
        let token = b.current_token();
        let url = match &b.endpoint {
            Endpoint::Http(url) => url,
            Endpoint::Native(engine) => return Ok(ask(engine, &token, msg)),
        };
        let agent = self.http.get_or_init(|| {
            // Every container listens on this machine. Tool calls (e.g. analysis) can be slow.
            http::agent_for(url, None)
        });
        let lost = |e| Lost::new(url, e);
        let mut resp = agent
            .post(url)
            .config()
            .timeout_global(limit)
            .build()
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("Authorization", format!("Bearer {token}"))
            .send(&msg.line()[..])
            .map_err(lost)?;
        let status = resp.status().as_u16();
        if status == 202 {
            return Ok(Answer {
                status,
                messages: vec![],
                starting: false,
            });
        }
        let events = resp.body().mime_type() == Some("text/event-stream");
        let body = resp
            .body_mut()
            .with_config()
            .limit(MAX_ANSWER)
            .read_to_vec()
            .map_err(lost)?;
        let messages = if events {
            read_events(&body)
        } else {
            decode_messages(&body)
        };
        let starting = status == 500 && body.windows(NO_HANDLER.len()).any(|part| part == NO_HANDLER);
        Ok(Answer {
            status,
            messages,
            starting,
        })
    }

    /// Whether sending `msg` twice has the same effect as once: any request but
    /// tools/call (initialize, tools/list, ping), and calls of tools the server
    /// marks read-only. A tool without the hint is assumed to change data.
    fn resendable(&self, msg: &Message) -> bool {
        if msg.method != "tools/call" {
            return true;
        }
        let (name, _) = super::call_params(msg.params.as_deref());
        cache::get(&self.cfg, "tools/list").is_some_and(|list| args::read_only(&list, &name))
    }

    /// Explains a connection the backend's MCP bridge dropped: what happened to the
    /// call, and how the agent (or user) checks the bridge.
    fn dropped_error(
        &self,
        b: &Backend,
        msg: &Message,
        why: &str,
        boot: Option<anyhow::Error>,
        resent: bool,
    ) -> anyhow::Error {
        let name = &b.name;
        let remote = if b.remote {
            ", `sonarless-mcp remote list` whether the remote answers; meanwhile server \"local\" still works"
        } else {
            ""
        };
        let check = format!(
            "Check: `sonarless-mcp status` (or the sonarless_status tool) shows whether its container runs{remote}."
        );
        if !self.resendable(msg) {
            return anyhow!(
                "the {name} MCP bridge dropped the connection during the call ({why}); it was not sent again because the \
                 tool can change data, so it may or may not have been applied: check before calling again. {check}"
            );
        }
        match boot {
            Some(e) => anyhow!(
                "the {name} MCP bridge dropped the connection ({why}) and could not be restarted: {e:#}. {check}"
            ),
            None if resent => anyhow!(
                "the {name} MCP bridge dropped the connection again after a restart ({why}); the call was tried twice. \
                 {check}"
            ),
            None => anyhow!("the {name} MCP bridge dropped the connection ({why}). {check}"),
        }
    }
}

fn ask(engine: &native::Engine, token: &str, msg: &Message) -> Answer {
    let ok = |messages| Answer {
        status: 200,
        messages,
        starting: false,
    };
    if !msg.is_request() {
        return ok(vec![]);
    }
    match engine.answer(token, &msg.method, msg.params.as_deref()) {
        native::Answer::Result(result) => ok(vec![msg.reply(result)]),
        native::Answer::Error { code, message } => ok(vec![msg.fail(code, message)]),
        native::Answer::Unauthorized => Answer {
            status: 401,
            messages: vec![],
            starting: false,
        },
    }
}

/// The JSON-RPC messages of a text/event-stream body.
fn read_events(body: &[u8]) -> Vec<Message> {
    let mut out = vec![];
    let mut data: Vec<u8> = vec![];
    for line in body.split(|b| *b == b'\n').chain([&b""[..]]) {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() {
            out.extend(decode_messages(&data));
            data.clear();
        } else if let Some(text) = line.strip_prefix(b"data:") {
            if !data.is_empty() {
                data.push(b'\n');
            }
            data.extend(text.strip_prefix(b" ").unwrap_or(text));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_carry_messages_over_several_lines() {
        let body = b"event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\r\ndata: \"result\":{}}\n\n: comment\n\
                     data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\n";
        let got = read_events(body);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].id.as_ref().unwrap().get(), "1");
        assert_eq!(got[1].method, "notifications/progress");
    }
}
