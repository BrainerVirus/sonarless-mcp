use super::http::{End, accept};
use super::*;
use crate::config::{GATEWAY_PATH, GATEWAY_PORT, IDLE_TIMEOUT};
use crate::mcp::shim::testing::{Answer, Http, Request};
use crate::mcp::shim::{Backend, Endpoint};
use crate::project::Project;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::sync::mpsc::channel;
use tempfile::TempDir;

const TOKEN: &str = "test-gateway-token";

/// A SonarQube and its MCP server: every project exists, and tools/call echoes
/// the arguments it received.
fn sonar(r: &Request) -> Answer {
    if r.path() != "/mcp" {
        return Answer::json("{}");
    }
    let m: Value = serde_json::from_str(&r.body).unwrap();
    let property = json!({"type": "string"});
    let tool =
        |name: &str, properties| json!({"name": name, "inputSchema": {"type": "object", "properties": properties}});
    let result = match m["method"].as_str().unwrap() {
        _ if m.get("id").is_none() => return Answer::status(202, ""),
        "tools/list" => json!({"tools": [
            tool("get_component_measures", json!({"projectKey": property})),
            tool("show_rule", json!({"key": property})),
        ]}),
        "tools/call" => json!({"content": [{"type": "text", "text": m["params"]["arguments"].to_string()}]}),
        _ => json!({"protocolVersion": "2025-06-18", "serverInfo": {"name": "fake"}}),
    };
    Answer::json(json!({"jsonrpc": "2.0", "id": m["id"], "result": result}).to_string())
}

struct Served {
    cfg: Arc<Config>,
    url: String,
    /// The workspaces sessions were made for.
    workspaces: Arc<Mutex<Vec<String>>>,
    gateway: Arc<Gateway>,
    end: mpsc::Sender<End>,
    done: Option<thread::JoinHandle<End>>,
    dir: TempDir,
}

/// A served gateway whose sessions talk to `sonar`; `ensure` is each one's container start.
fn serve(ensure: impl Fn() -> Result<()> + Clone + Send + Sync + 'static) -> Served {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut cfg = Config::for_test(dir.path().join("home"));
    cfg.set_for_test(IDLE_TIMEOUT, "0");
    cfg.set_for_test(GATEWAY_PORT, &port.to_string());
    let cfg = Arc::new(cfg);
    let workspaces = Arc::new(Mutex::new(vec![]));
    let sonar = Http::serve(sonar).url;
    let new_session = {
        let (cfg, workspaces) = (cfg.clone(), workspaces.clone());
        move |ws: &str| {
            lock(&workspaces).push(ws.to_owned());
            let local = Backend {
                name: "local".into(),
                about: "the local SonarQube".into(),
                api_url: sonar.clone(),
                endpoint: Endpoint::Http(format!("{sonar}/mcp")),
                ensure: Box::new(ensure.clone()),
                token: Box::new(|_| Ok("sq-token".into())),
                branch: String::new(),
                remote: false,
                key_map: BTreeMap::new(),
                state: Default::default(),
            };
            let project = (!ws.is_empty()).then(|| Project {
                root: ws.into(),
                key: Path::new(ws).file_name().unwrap().to_string_lossy().into_owned(),
                key_source: "test".into(),
                ..Project::default()
            });
            Ok(Shim::new(cfg.clone(), vec![local], project, Arc::new(|_| {})))
        }
    };
    let gateway = Arc::new(Gateway::new(cfg.clone(), TOKEN.into(), "test", Box::new(new_session)));
    let (end, ended) = mpsc::channel(1);
    let g = gateway.clone();
    let done = thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            listener.set_nonblocking(true).unwrap();
            accept(g, tokio::net::TcpListener::from_std(listener).unwrap(), ended).await
        })
    });
    Served {
        cfg,
        url: format!("http://127.0.0.1:{port}"),
        workspaces,
        gateway,
        end,
        done: Some(done),
        dir,
    }
}

fn up() -> Result<()> {
    Ok(())
}

impl Served {
    /// POSTs `body` with the token and these headers over it ("" removes one).
    fn post(&self, body: &str, headers: &[(&str, &str)]) -> (u16, String) {
        let mut request = client::within(&self.url, Duration::from_secs(20))
            .post(format!("{}{GATEWAY_PATH}", self.url))
            .header("Accept", "application/json, text/event-stream");
        if !headers.iter().any(|(name, _)| *name == "Authorization") {
            request = request.header("Authorization", format!("Bearer {TOKEN}"));
        }
        for (name, value) in headers.iter().filter(|(_, v)| !v.is_empty()) {
            request = request.header(*name, *value);
        }
        let mut answer = request.send(body).unwrap();
        (answer.status().as_u16(), answer.body_mut().read_to_string().unwrap())
    }

    fn call(&self, args: Value, headers: &[(&str, &str)]) -> Value {
        let call = json!({"jsonrpc": "2.0", "id": 9, "method": "tools/call",
                          "params": {"name": "get_component_measures", "arguments": args}});
        serde_json::from_str(&self.post(&call.to_string(), headers).1).unwrap()
    }

    /// The arguments a call reached SonarQube with.
    fn reached(&self, args: Value, headers: &[(&str, &str)]) -> Value {
        let answer = self.call(args, headers);
        serde_json::from_str(answer["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    /// A project directory called acme_web.
    fn workspace(&self) -> String {
        let ws: PathBuf = self.dir.path().join("acme_web");
        std::fs::create_dir_all(ws.join(".git")).unwrap();
        project::clean(&ws).to_string_lossy().into_owned()
    }

    /// Opens the GET event stream; its data lines arrive on the channel, which
    /// closes with the stream.
    fn stream(&self) -> std::sync::mpsc::Receiver<String> {
        let answer = client::within(&self.url, Duration::from_secs(60))
            .get(format!("{}{GATEWAY_PATH}", self.url))
            .header("Accept", "text/event-stream")
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap();
        assert_eq!(answer.headers()["content-type"], "text/event-stream");
        let (found, lines) = channel();
        thread::spawn(move || {
            for line in BufReader::new(answer.into_body().into_reader())
                .lines()
                .map_while(Result::ok)
            {
                if let Some(data) = line.strip_prefix("data: ") {
                    let _ = found.send(data.to_owned());
                }
            }
        });
        lines
    }
}

const LIST: &str = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
const SOON: Duration = Duration::from_secs(10);

#[test]
fn requests_without_the_token_or_from_browsers_are_refused() {
    let s = serve(up);
    for (headers, want) in [
        (&[("Authorization", "")][..], 401),
        (&[("Authorization", "Bearer nope")], 401),
        (&[("Origin", "https://evil.example")], 403),
        (&[("Origin", "null")], 403),
        (&[("Host", "attacker.example")], 403),
        (&[("Origin", "http://localhost:3000")], 200),
        (&[], 200),
    ] {
        assert_eq!(s.post(LIST, headers).0, want, "{headers:?}");
    }
    assert!(alive(&s.cfg), "readiness needs no token");
    let notification = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
    assert_eq!(s.post(notification, &[]), (202, String::new()));
}

#[test]
fn broken_messages_and_batches_are_answered() {
    let s = serve(up);
    let parse_error = "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32700,\"message\":\"parse error\"}}\n";
    for broken in ["", "nope", "[]"] {
        assert_eq!(s.post(broken, &[]), (200, parse_error.into()), "{broken:?}");
    }
    let batch =
        format!(r#"[{LIST},{{"jsonrpc":"2.0","method":"notifications/initialized"}},{{"id":7,"result":{{}}}}]"#);
    let (status, body) = s.post(&batch, &[]);
    let answers: Vec<Value> = serde_json::from_str(&body).unwrap();
    assert_eq!((status, answers.len()), (200, 1));
    assert_eq!(answers[0]["id"], 1);
}

#[test]
fn a_huge_batch_is_answered_by_a_few_threads() {
    let busy = Arc::new(AtomicUsize::new(0));
    let most = Arc::new(AtomicUsize::new(0));
    let s = serve({
        let (busy, most) = (busy.clone(), most.clone());
        move || {
            most.fetch_max(busy.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            thread::sleep(Duration::from_millis(5));
            busy.fetch_sub(1, Ordering::SeqCst);
            Ok(())
        }
    });
    let call = |id| json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "show_rule"}});
    let batch = Value::Array((0..3000).map(call).collect());
    let (status, body) = s.post(&batch.to_string(), &[]);
    let answers: Vec<Value> = serde_json::from_str(&body).unwrap();
    assert_eq!((status, answers.len()), (200, 3000));
    assert!(most.load(Ordering::SeqCst) <= BATCH_THREADS);
}

#[test]
fn each_workspace_has_its_own_session_and_project() {
    let s = serve(up);
    let ws = s.workspace();
    let header = [(WORKSPACE_HEADER, ws.as_str())];
    s.post(LIST, &header);
    assert_eq!(s.reached(json!({}), &header)["projectKey"], "acme_web");
    // An unexpanded placeholder (client without the variable) means no workspace.
    assert_eq!(s.reached(json!({}), &[(WORKSPACE_HEADER, "${PWD}")]), json!({}));
    s.call(json!({}), &header);
    assert_eq!(*lock(&s.workspaces), [ws.as_str(), ""], "one per workspace, reused");
}

/// A client that can't send the workspace header (VS Code's Copilot harness) names
/// its project in a `workspace` argument.
#[test]
fn a_call_is_routed_on_its_workspace_argument() {
    let s = serve(up);
    let ws = s.workspace();
    let list = s.post(LIST, &[]).1;
    assert!(
        list.contains("Absolute path of the project directory you are working in"),
        "{list}"
    );
    let init = s
        .post(r#"{"jsonrpc":"2.0","id":2,"method":"initialize","params":{}}"#, &[])
        .1;
    assert!(init.contains("pass `workspace`"), "{init}");
    assert_eq!(
        s.reached(json!({"workspace": ws}), &[]),
        json!({"projectKey": "acme_web"})
    );
    assert_eq!(
        s.reached(json!({"workspace": ws, "projectKey": "other"}), &[]),
        json!({"projectKey": "other"})
    );
    assert_eq!(*lock(&s.workspaces), ["", ws.as_str()]);
    // A bad path is a tool error the agent can fix, not a silent fallback.
    let bad = &s.call(json!({"workspace": "relative/dir"}), &[])["result"];
    let text = bad["content"][0]["text"].as_str().unwrap();
    assert!(
        bad["isError"] == true && text.contains("\"relative/dir\" is not an existing absolute directory"),
        "{bad}"
    );
    let list = s.post(LIST, &[(WORKSPACE_HEADER, &ws)]).1;
    assert!(!list.contains("Absolute path of the project directory"), "{list}");
}

#[test]
fn a_client_started_outside_any_project_is_asked_for_one() {
    let s = serve(up);
    let ws = s.workspace();
    let disk = s.dir.path().ancestors().last().unwrap().to_string_lossy().into_owned();
    let header = [(WORKSPACE_HEADER, disk.as_str())];
    let list = s.post(LIST, &header).1;
    assert!(list.contains("Defaults to the project in `workspace`"), "{list}");
    let list: Value = serde_json::from_str(&list).unwrap();
    assert!(list["result"]["tools"][0]["inputSchema"]["properties"]["workspace"].is_object());
    assert_eq!(
        s.reached(json!({"workspace": ws}), &header),
        json!({"projectKey": "acme_web"})
    );
    let refused = s.call(json!({"workspace": disk}), &header).to_string();
    assert!(refused.contains("a whole disk, not a project"), "{refused}");
    assert_eq!(*lock(&s.workspaces), ["", ws.as_str()]);
}

#[test]
fn a_request_counts_as_activity() {
    let s = serve(up);
    s.post(LIST, &[]);
    let last = idle::last(&s.cfg).unwrap().elapsed().unwrap_or_default();
    assert!(last < Duration::from_secs(60), "{last:?} ago");
}

#[test]
fn a_stream_gets_what_was_sent_before_and_after_it_opened() {
    let s = serve(up);
    let session = s.gateway.session("").unwrap();
    session.events.notify(Message::list_changed());
    session.events.notify(Message::list_changed()); // kept once per method
    let stream = s.stream();
    let list_changed = r#"{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}"#;
    assert_eq!(stream.recv_timeout(SOON).unwrap(), list_changed);
    assert!(stream.recv_timeout(Duration::from_millis(200)).is_err());
    session.events.notify(Message::list_changed());
    assert_eq!(stream.recv_timeout(SOON).unwrap(), list_changed);
}

#[test]
fn status_lists_the_sessions_to_who_has_the_token() {
    let s = serve(up);
    let ws = s.workspace();
    s.post(LIST, &[(WORKSPACE_HEADER, &ws)]);
    s.post(LIST, &[]);
    // No token file: it runs, sessions unknown, and status never creates the token.
    let st = state(&s.cfg);
    let file = s.cfg.gateway_token_file();
    let note = format!("sessions unknown: no gateway token in {}", file.display());
    assert!(st.running && st.sessions.is_empty() && !file.exists());
    assert_eq!(st.note, note);
    crate::files::write_private(&file, b"nope").unwrap();
    assert_eq!(
        state(&s.cfg).note,
        "sessions unknown: gateway /status: 401 Unauthorized"
    );

    crate::files::write_private(&file, TOKEN.as_bytes()).unwrap();
    let _stream = s.stream();
    let st = state(&s.cfg);
    assert_eq!(
        (st.running, st.pid, &*st.version, &*st.note),
        (true, std::process::id(), "test", "")
    );
    assert!(st.uptime.ends_with('s'), "{}", st.uptime);
    let sessions: Vec<_> = st.sessions.iter().map(|s| (&*s.workspace, s.streams)).collect();
    assert_eq!(sessions, [("", 1), (&*ws, 0)]);
    assert!(
        st.sessions
            .iter()
            .all(|s| s.last_request.unwrap().elapsed().unwrap_or_default() < SOON)
    );
}

#[test]
fn a_gateway_that_does_not_answer_is_known_by_its_process() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::for_test(dir.path());
    let closed = Http::closed();
    cfg.set_for_test(GATEWAY_PORT, closed.rsplit(':').next().unwrap());
    let seen = |line: &'static str| status::state_among(&cfg, move |pid| (pid == 4242).then(|| line.into()));
    assert!(!seen("/opt/bin/sonarless-mcp serve").running, "nothing recorded");
    std::fs::create_dir_all(&cfg.cache_dir).unwrap();
    let record = r#"{"pid":4242,"exe":"/opt/bin/sonarless-mcp","started":"2026-12-24T00:10:28.123456789-03:00"}"#;
    std::fs::write(cfg.cache_dir.join("gateway.pid"), record).unwrap();
    let st = seen("/opt/bin/sonarless-mcp serve");
    assert_eq!((st.running, st.pid, st.uptime.is_empty()), (true, 4242, false));
    assert_eq!(st.note, format!("not answering on {}", cfg.gateway_url()));
    let st = seen("/usr/bin/vim notes.txt");
    assert_eq!((st.running, st.pid), (false, 0), "a reused pid");
}

#[test]
fn a_stopping_gateway_ends_streams_and_finishes_requests() {
    let (started, starts) = channel();
    let mut s = serve(move || {
        let _ = started.send(());
        thread::sleep(Duration::from_millis(500));
        Ok(())
    });
    let stream = s.stream();
    let unused = std::net::TcpStream::connect(s.url.strip_prefix("http://").unwrap()).unwrap();
    starts.recv_timeout(SOON).unwrap();
    let done = s.done.take().unwrap();
    thread::scope(|scope| {
        let call = scope.spawn(|| s.reached(json!({"key": "k"}), &[]));
        while !s.gateway.busy() {
            thread::yield_now();
        }
        s.end.blocking_send(End::Replaced).unwrap();
        assert_eq!(call.join().unwrap(), json!({"key": "k"}));
    });
    let at = Instant::now();
    assert_eq!(done.join().unwrap(), End::Replaced);
    assert!(at.elapsed() < SOON, "waited for a connection that asks for nothing");
    assert!(stream.recv_timeout(SOON).is_err());
    assert!(!alive(&s.cfg));
    drop(unused);
}

#[test]
fn unused_sessions_are_forgotten() {
    let s = serve(up);
    let ws = s.workspace();
    let old = s.gateway.session("").unwrap();
    s.gateway.session(&ws).unwrap();
    *lock(&old.used) = SystemTime::now() - SESSION_TTL - Duration::from_secs(1);
    s.gateway.sweep();
    assert_eq!(lock(&s.gateway.sessions).keys().collect::<Vec<_>>(), [&ws]);
}
