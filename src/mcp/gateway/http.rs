//! The gateway's HTTP server: connections are tasks on one thread, and the
//! blocking work of a request runs on a pool thread that ends soon after.
use super::{Gateway, InFlight, Reply, Session, alive, event, log, pid, status};
use crate::config::{GATEWAY_PATH, GATEWAY_PORT};
use crate::mcp::shim::Message;
use anyhow::{Result, anyhow};
use http_body_util::{BodyExt, Either, Full, LengthLimitError, Limited};
use hyper::body::{Body, Bytes, Frame, Incoming};
use hyper::header::{ACCEPT, ALLOW, AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, HOST, HeaderName, ORIGIN};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use std::convert::Infallible;
use std::fmt;
use std::future::{Future, poll_fn};
use std::io::ErrorKind;
use std::path::Path;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::task::{JoinSet, spawn_blocking};
use tokio::time::{Instant, Interval, interval, interval_at, sleep, timeout};

/// The longest message a client may POST.
const MAX_BODY: usize = 32 << 20;
/// How often an idle event stream gets a comment line.
const PING: Duration = Duration::from_secs(25);
/// How often the binary on disk is compared with the running one.
const WATCH: Duration = Duration::from_secs(60);
const SWEEP: Duration = Duration::from_secs(10 * 60);
const DAILY: Duration = Duration::from_secs(60 * 60);
/// How long a stopping gateway waits for the requests it is serving; tool calls can be slow.
const DRAIN: Duration = Duration::from_secs(2 * 60);
/// How long it waits for connections that ask for nothing.
const DRAIN_UNUSED: Duration = Duration::from_secs(5);
/// How long a new connection may take to send its first request.
const FIRST_REQUEST: Duration = Duration::from_secs(10);
const MAX_CONNECTIONS: usize = 8192;
/// How long a pool thread waits for more work before it ends.
const KEPT_THREAD: Duration = Duration::from_secs(2);

/// Another gateway already serves the port.
#[derive(Debug)]
pub struct AlreadyRunning;

impl fmt::Display for AlreadyRunning {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a sonarless-mcp gateway is already running")
    }
}

impl std::error::Error for AlreadyRunning {}

/// Why the gateway stopped serving.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// It was asked to.
    Stopped,
    /// An upgrade replaced its binary.
    Replaced,
}

impl Gateway {
    /// Serves on 127.0.0.1 until the process is told to stop or `exe` is another
    /// file, then drains in-flight requests. `hourly` runs at the start and every
    /// hour.
    pub fn serve(self, exe: &Path, hourly: impl Fn() + Send + Sync + 'static) -> Result<End> {
        let g = Arc::new(self);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .thread_keep_alive(KEPT_THREAD)
            .build()?;
        let end = runtime.block_on(async {
            let (ended, end) = mpsc::channel(1);
            on_signals(&ended)?;
            let listener = listen(&g).await?;
            let recorded = pid::Recorded::new(&g.cfg);
            if let Err(e) = &recorded {
                log(&format!(
                    "gateway pid file not written (setup --remove can't stop it): {e:#}"
                ));
            }
            log(&format!(
                "gateway listening on {} (pid {})",
                g.cfg.gateway_url(),
                std::process::id()
            ));
            tokio::spawn(watch_binary(g.clone(), exe.to_owned(), ended));
            tokio::spawn(sweep(g.clone()));
            tokio::spawn(every_hour(Arc::new(hourly)));
            anyhow::Ok(accept(g.clone(), listener, end).await)
        });
        // Whatever still runs (a container's start) must not hold the process.
        runtime.shutdown_background();
        end
    }
}

async fn listen(g: &Arc<Gateway>) -> Result<TcpListener> {
    let port = g.cfg.port(GATEWAY_PORT);
    let e = match TcpListener::bind(("127.0.0.1", port)).await {
        Ok(listener) => return Ok(listener),
        Err(e) => e,
    };
    let cfg = g.cfg.clone();
    if spawn_blocking(move || alive(&cfg)).await.unwrap_or(false) {
        return Err(AlreadyRunning.into());
    }
    let why = if e.kind() == ErrorKind::AddrInUse {
        "address already in use".into()
    } else {
        e.to_string()
    };
    Err(anyhow!(
        "gateway: listen tcp 127.0.0.1:{port}: bind: {why} (set {GATEWAY_PORT} to a free port)"
    ))
}

/// Ends the gateway on an interrupt or SIGTERM.
fn on_signals(ended: &mpsc::Sender<End>) -> Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        for kind in [SignalKind::interrupt(), SignalKind::terminate()] {
            let (mut received, ended) = (signal(kind)?, ended.clone());
            tokio::spawn(async move {
                received.recv().await;
                let _ = ended.send(End::Stopped).await;
            });
        }
    }
    #[cfg(not(unix))]
    {
        let ended = ended.clone();
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                let _ = ended.send(End::Stopped).await;
            }
        });
    }
    Ok(())
}

/// What tells one file at a path from the next.
#[cfg(unix)]
fn identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    path.metadata().ok().map(|m| (m.dev(), m.ino()))
}

#[cfg(not(unix))]
fn identity(path: &Path) -> Option<impl PartialEq + use<>> {
    path.metadata()
        .ok()
        .map(|m| (m.len(), m.created().ok(), m.modified().ok()))
}

/// Ends the gateway once `exe` is a different file (an upgrade) and no request is
/// in flight.
async fn watch_binary(g: Arc<Gateway>, exe: std::path::PathBuf, ended: mpsc::Sender<End>) {
    let Some(running) = identity(&exe) else { return };
    let mut ticks = interval_at(Instant::now() + WATCH, WATCH);
    loop {
        ticks.tick().await;
        if identity(&exe).is_some_and(|now| now != running) && !g.busy() {
            log("binary updated; restarting");
            let _ = ended.send(End::Replaced).await;
            return;
        }
    }
}

async fn sweep(g: Arc<Gateway>) {
    let mut ticks = interval_at(Instant::now() + SWEEP, SWEEP);
    loop {
        ticks.tick().await;
        g.sweep();
    }
}

async fn every_hour(run: Arc<impl Fn() + Send + Sync + 'static>) {
    let mut ticks = interval(DAILY);
    loop {
        ticks.tick().await;
        let run = run.clone();
        let _ = spawn_blocking(move || run()).await;
    }
}

/// Serves connections until `end` says to stop, then drains them.
pub(super) async fn accept(g: Arc<Gateway>, listener: TcpListener, mut end: mpsc::Receiver<End>) -> End {
    let most = (raise_file_limit() / 2).min(MAX_CONNECTIONS);
    let (stop, stopping) = watch::channel(false);
    let mut connections = JoinSet::new();
    let why = loop {
        let next = poll_fn(|cx| match end.poll_recv(cx) {
            Poll::Ready(why) => Poll::Ready(Err(why.unwrap_or(End::Stopped))),
            Poll::Pending => listener.poll_accept(cx).map(Ok),
        });
        match next.await {
            Err(why) => break why,
            Ok(Ok((stream, _))) => {
                while connections.try_join_next().is_some() {}
                if connections.len() >= most {
                    continue; // closed at once: files and programs need descriptors too
                }
                connections.spawn(connection(g.clone(), stream, stopping.clone()));
            }
            // Out of file descriptors, most likely: some may be free soon.
            Ok(Err(_)) => sleep(Duration::from_millis(50)).await,
        }
    };
    drop(listener); // the next gateway takes the port while this one drains
    let _ = stop.send(true);
    g.close_streams();
    let started = Instant::now();
    while started.elapsed() < DRAIN && (g.busy() || started.elapsed() < DRAIN_UNUSED) {
        if let Ok(None) = timeout(Duration::from_millis(100), connections.join_next()).await {
            break;
        }
    }
    why
}

/// Lets the gateway hold more open files than the usual 1024 or 256, each
/// connection being one, and returns how many.
#[cfg(unix)]
fn raise_file_limit() -> usize {
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
    // macOS refuses more than OPEN_MAX.
    const WANTED: u64 = if cfg!(target_os = "macos") { 10_240 } else { 65_536 };
    let now = getrlimit(Resource::Nofile);
    let wanted = now.maximum.map_or(WANTED, |most| most.min(WANTED));
    let current = now.current.unwrap_or(u64::MAX);
    let raised = Rlimit {
        current: Some(wanted),
        maximum: now.maximum,
    };
    let limit = if current < wanted && setrlimit(Resource::Nofile, raised).is_ok() {
        wanted
    } else {
        current
    };
    usize::try_from(limit).unwrap_or(usize::MAX)
}

#[cfg(not(unix))]
fn raise_file_limit() -> usize {
    usize::MAX
}

async fn connection(g: Arc<Gateway>, stream: TcpStream, mut stopping: watch::Receiver<bool>) {
    let _ = stream.set_nodelay(true);
    let stopped = stopping.clone();
    let used = Arc::new(AtomicBool::new(false));
    let unused = used.clone();
    let service = service_fn(move |r| {
        used.store(true, Ordering::Relaxed);
        let (g, stopped) = (g.clone(), stopped.clone());
        async move { Ok::<_, Infallible>(respond(g, r, &stopped).await) }
    });
    // Only the first request has to come soon. hyper's own limit would also close
    // connections kept alive between requests, under a client about to use one.
    let mut served = pin!(http1::Builder::new().serve_connection(TokioIo::new(stream), service));
    let mut stop = pin!(async move { drop(stopping.wait_for(|s| *s).await) });
    let mut first_request = pin!(sleep(FIRST_REQUEST));
    let mut waiting = true;
    let mut asked = false;
    let _ = poll_fn(|cx| {
        if waiting && first_request.as_mut().poll(cx).is_ready() {
            waiting = false;
            if !unused.load(Ordering::Relaxed) {
                return Poll::Ready(Ok(()));
            }
        }
        if !asked && stop.as_mut().poll(cx).is_ready() {
            asked = true;
            served.as_mut().graceful_shutdown();
        }
        served.as_mut().poll(cx)
    })
    .await;
}

type Answer = Response<Either<Full<Bytes>, EventStream>>;

async fn respond(g: Arc<Gateway>, r: Request<Incoming>, stopping: &watch::Receiver<bool>) -> Answer {
    let local = local_host(&host(&r));
    match r.uri().path() {
        "/health" if !local => error(StatusCode::FORBIDDEN, "forbidden host"),
        "/health" => json(serde_json::json!({"status": "ok", "version": g.version}).to_string() + "\n"),
        path @ (status::PATH | GATEWAY_PATH | "/mcp") => {
            // DNS rebinding and browser pages: only local hosts and local (or no) origins.
            if !local || !local_origin(&header(&r, &ORIGIN)) {
                return error(StatusCode::FORBIDDEN, "forbidden origin");
            }
            let authorized = authorized(&header(&r, &AUTHORIZATION), &g.token);
            if path == status::PATH {
                return if authorized {
                    let report = serde_json::to_string(&g.report()).unwrap_or_default();
                    json(report + "\n")
                } else {
                    error(StatusCode::UNAUTHORIZED, "missing or wrong bearer token")
                };
            }
            if !authorized {
                let mut answer = json(UNAUTHORIZED);
                *answer.status_mut() = StatusCode::UNAUTHORIZED;
                return answer;
            }
            serve_mcp(g, r, stopping).await
        }
        _ => error(StatusCode::NOT_FOUND, "404 page not found"),
    }
}

const UNAUTHORIZED: &str =
    r#"{"error":"sonarless-mcp gateway: missing or wrong bearer token; re-run `sonarless-mcp setup`"}"#;

async fn serve_mcp(g: Arc<Gateway>, r: Request<Incoming>, stopping: &watch::Receiver<bool>) -> Answer {
    let workspace = header(&r, &HeaderName::from_static(HEADER));
    if r.method() == Method::GET && header(&r, &ACCEPT).contains("text/event-stream") {
        return stream(g, workspace, stopping).await;
    }
    if r.method() != Method::POST {
        let mut answer = error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
        answer
            .headers_mut()
            .insert(ALLOW, hyper::header::HeaderValue::from_static("GET, POST"));
        return answer;
    }
    let serving = InFlight::new(&g);
    let body = match Limited::new(r.into_body(), MAX_BODY).collect().await {
        Ok(body) => body.to_bytes(),
        Err(e) if e.is::<LengthLimitError>() => Bytes::new(), // a parse error, as any broken message
        Err(e) => return error(StatusCode::BAD_REQUEST, &e.to_string()),
    };
    let answered = spawn_blocking(move || {
        let reply = g.answer(&workspace, &body);
        drop(serving); // also when the client is gone by now
        reply
    });
    match answered.await {
        Ok(Reply::Accepted) => {
            let mut answer = Response::new(Either::Left(Full::default()));
            *answer.status_mut() = StatusCode::ACCEPTED;
            answer
        }
        Ok(Reply::Json(body)) => json(body),
        Ok(Reply::Events(body)) => events(Either::Left(body.into())),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

/// `WORKSPACE_HEADER` as HTTP/1 compares it.
const HEADER: &str = "x-sonarless-workspace";

/// Serves the optional GET event stream of Streamable HTTP: server notifications
/// (tools/list_changed after a cold start) for the workspace the client names.
/// Clients that never open it still work: they just reconnect to see tools that
/// came up late.
async fn stream(g: Arc<Gateway>, workspace: String, stopping: &watch::Receiver<bool>) -> Answer {
    let session = match spawn_blocking(move || g.session(&workspace)).await {
        Ok(Ok(session)) => session,
        Ok(Err(e)) => return error(StatusCode::INTERNAL_SERVER_ERROR, &format!("{e:#}")),
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };
    let messages = session.events.subscribe();
    if *stopping.borrow() {
        session.events.close(); // it opened after the others were closed
    }
    events(Either::Right(EventStream {
        messages,
        ping: interval_at(Instant::now() + PING, PING),
        session,
    }))
}

struct EventStream {
    messages: mpsc::Receiver<Message>,
    ping: Interval,
    session: Arc<Session>,
}

impl Body for EventStream {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        let data = |d: Bytes| Poll::Ready(Some(Ok(Frame::data(d))));
        match self.messages.poll_recv(cx) {
            Poll::Ready(Some(m)) => data(event(&m).into()),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending if self.ping.poll_tick(cx).is_ready() => {
                self.session.touch(); // an open stream keeps its session
                data(Bytes::from_static(b": ping\n\n")) // keeps proxies and idle timeouts away
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

fn answer(kind: &'static str, body: Either<Full<Bytes>, EventStream>) -> Answer {
    let mut answer = Response::new(body);
    let kind = hyper::header::HeaderValue::from_static(kind);
    answer.headers_mut().insert(CONTENT_TYPE, kind);
    answer
}

fn json(body: impl Into<Bytes>) -> Answer {
    answer("application/json", Either::Left(Full::new(body.into())))
}

fn events(body: Either<Full<Bytes>, EventStream>) -> Answer {
    let mut answer = answer("text/event-stream", body);
    let value = hyper::header::HeaderValue::from_static("no-cache");
    answer.headers_mut().insert(CACHE_CONTROL, value);
    answer
}

/// A plain-text error, as Go's http.Error writes it.
fn error(status: StatusCode, text: &str) -> Answer {
    let mut answer = answer(
        "text/plain; charset=utf-8",
        Either::Left(Full::new(format!("{text}\n").into())),
    );
    *answer.status_mut() = status;
    answer.headers_mut().insert(
        hyper::header::X_CONTENT_TYPE_OPTIONS,
        hyper::header::HeaderValue::from_static("nosniff"),
    );
    answer
}

/// A header's (first) value, or ""; a workspace path may hold any UTF-8.
fn header(r: &Request<Incoming>, name: &HeaderName) -> String {
    let value = r.headers().get(name).map(|v| v.as_bytes());
    String::from_utf8_lossy(value.unwrap_or_default()).into_owned()
}

fn host(r: &Request<Incoming>) -> String {
    match r.uri().authority() {
        Some(a) => a.as_str().into(),
        None => header(r, &HOST),
    }
}

/// Whether the bearer token is the gateway's, compared in constant time.
fn authorized(header: &str, token: &str) -> bool {
    let Some(got) = header.strip_prefix("Bearer ").map(str::trim) else {
        return false;
    };
    let differ = |acc, (a, b): (u8, u8)| std::hint::black_box(acc | (a ^ b));
    !token.is_empty() && got.len() == token.len() && got.bytes().zip(token.bytes()).fold(0, differ) == 0
}

/// Accepts the Host header of a request made to 127.0.0.1/localhost.
fn local_host(host_port: &str) -> bool {
    let whole = |h: &str| !h.contains(':') || (h.starts_with('[') && h.ends_with(']'));
    let host = match host_port.rsplit_once(':') {
        Some((host, _)) if whole(host) => host,
        _ => host_port,
    };
    ["127.0.0.1", "localhost", "::1"].contains(&host.trim_matches(['[', ']']))
}

fn local_origin(origin: &str) -> bool {
    if origin.is_empty() {
        return true; // not a browser; "null" (sandboxed page, file://) is refused below
    }
    let authority = origin
        .split_once("://")
        .and_then(|(_, rest)| rest.split(['/', '?', '#']).next()?.rsplit('@').next());
    authority.is_some_and(local_host)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_local_hosts_and_origins_are_let_in() {
        for (host, want) in [
            ("127.0.0.1:9233", true),
            ("localhost", true),
            ("[::1]:9233", true),
            ("::1", true),
            ("attacker.example", false),
            ("localhost.attacker.example:9233", false),
            ("127.0.0.1.attacker.example", false),
            ("", false),
        ] {
            assert_eq!(local_host(host), want, "{host}");
        }
        for (origin, want) in [
            ("", true),
            ("http://localhost:3000", true),
            ("http://127.0.0.1", true),
            ("null", false),
            ("https://evil.example", false),
            ("https://localhost@evil.example", false),
            ("https://evil.example#@localhost", false),
            ("https://evil.example/?://localhost", false),
        ] {
            assert_eq!(local_origin(origin), want, "{origin}");
        }
    }

    #[test]
    fn the_token_must_match_and_exist() {
        assert!(authorized("Bearer abc", "abc") && authorized("Bearer  abc ", "abc"));
        for (header, token) in [
            ("", "abc"),
            ("abc", "abc"),
            ("Bearer abd", "abc"),
            ("Bearer ab", "abc"),
            ("Bearer ", ""),
        ] {
            assert!(!authorized(header, token), "{header:?} for {token:?}");
        }
        assert!(HEADER.eq_ignore_ascii_case(super::super::WORKSPACE_HEADER));
    }
}
