//! The bridge as a client sees it, against fake servers.
use super::testing::{Answer, Http, Request};
use super::*;
use crate::config;
use crate::files::replace;
#[cfg(unix)]
use crate::idle::procs::{KIND_SCAN, Proc};
use crate::native::{self, Engine};
use serde_json::Map;
use std::collections::BTreeMap;
use std::io;
use std::io::BufReader;
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc::{Receiver, Sender, channel};
use tempfile::TempDir;

const TOOLS: &str = r#"{"tools":[
 {"name":"get_component_measures","annotations":{"readOnlyHint":true},"inputSchema":{"type":"object","properties":{"projectKey":{"type":"string","description":"The project key"},"branch":{"type":"string"}},"required":["projectKey"]}},
 {"name":"search_sonar_issues_in_projects","inputSchema":{"type":"object","properties":{"projects":{"type":"array","items":{"type":"string"}}}}},
 {"name":"show_rule","inputSchema":{"type":"object","properties":{"key":{"type":"string"}},"required":["key"]}},
 {"name":"change_sonar_issue_status","annotations":{"readOnlyHint":false},"inputSchema":{"type":"object","properties":{"key":{"type":"string"}}}},
 {"name":"search_new_issues","inputSchema":{"type":"object","properties":{"projectKeys":{"type":"array","items":{"type":"string"}}}}}
]}"#;

fn value(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

fn parse(text: &str) -> Raw {
    serde_json::from_str(text).unwrap()
}

/// A backend that is up, whose MCP endpoint is `url`/mcp.
fn backend(name: &str, url: &str) -> Backend {
    Backend {
        name: name.into(),
        about: format!("the {name} server"),
        api_url: url.into(),
        endpoint: Endpoint::Http(format!("{url}/mcp")),
        ensure: Box::new(|| Ok(())),
        token: Box::new(|_| Ok("t".into())),
        branch: String::new(),
        remote: name != "local",
        key_map: BTreeMap::new(),
        state: Default::default(),
    }
}

fn in_process(url: &str) -> Endpoint {
    Endpoint::Native(Box::new(Engine::new(url, "", false)))
}

fn project(key: &str) -> Project {
    Project {
        root: format!("/src/{key}").into(),
        key: key.into(),
        key_source: "sonar-project.properties".into(),
        ..Project::default()
    }
}

/// A shim for project acme_web that knows TOOLS and never starts a watcher.
fn shim(backends: Vec<Backend>) -> (Shim, TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::for_test(dir.path());
    cfg.set_for_test(config::IDLE_TIMEOUT, "0");
    let s = Shim::new(Arc::new(cfg), backends, Some(project("acme_web")), Arc::new(|_| {}));
    cache::put(&s.cfg, "tools/list", parse(TOOLS));
    (s, dir)
}

/// A shim whose local server is up, knows the project and is not reached.
fn offline() -> (Shim, TempDir) {
    let (s, dir) = shim(vec![backend("local", "http://127.0.0.1:1")]);
    s.default_backend().set_project(Some("acme_web"));
    s.default_backend().set_ready();
    *lock(&s.booted) = Some(Ok(()));
    (s, dir)
}

fn push(s: &Shim, b: Backend) -> Arc<Backend> {
    let b = Arc::new(b);
    let mut all = s.backends().to_vec();
    all.push(b.clone());
    *s.backends.write().unwrap() = all.into();
    b
}

fn call_message(id: i64, tool: &str, args: Value) -> Message {
    let call = json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": tool, "arguments": args}});
    Message::parse(call.to_string().as_bytes()).unwrap()
}

/// The answers to one message.
fn answers(s: &Shim, m: Message) -> Vec<Value> {
    let got = Mutex::new(vec![]);
    s.handle(m, &|m| {
        got.lock().unwrap().push(value(std::str::from_utf8(&m.line()).unwrap()))
    });
    got.into_inner().unwrap()
}

/// A tool call's joined text and isError; a JSON-RPC error's message.
fn call(s: &Shim, tool: &str, args: Value) -> (String, bool) {
    let got = answers(s, call_message(1, tool, args));
    assert_eq!(got.len(), 1, "{got:?}");
    text_of(&got[0])
}

fn text_of(answer: &Value) -> (String, bool) {
    if let Some(e) = answer["error"]["message"].as_str() {
        return (e.into(), true);
    }
    let content = answer["result"]["content"].as_array().unwrap();
    let texts: Vec<_> = content.iter().filter_map(|c| c["text"].as_str()).collect();
    (texts.join("\n"), answer["result"]["isError"] == true)
}

/// A client on the other end of `run`.
struct Client {
    input: Option<io::PipeWriter>,
    answers: Receiver<Value>,
    done: Option<thread::JoinHandle<Result<()>>>,
}

impl Client {
    fn new(s: Shim) -> Self {
        let (input, to_shim) = io::pipe().map(|(r, w)| (w, r)).unwrap();
        let (from_shim, output) = io::pipe().unwrap();
        let done = thread::spawn(move || s.run(BufReader::new(to_shim), output));
        let (tx, answers) = channel();
        thread::spawn(move || {
            for line in BufReader::new(from_shim).lines() {
                let _ = tx.send(value(&line.unwrap()));
            }
        });
        Self {
            input: Some(input),
            answers,
            done: Some(done),
        }
    }

    fn send(&mut self, line: &str) {
        writeln!(self.input.as_mut().unwrap(), "{line}").unwrap();
    }

    fn next(&self) -> Value {
        self.answers
            .recv_timeout(Duration::from_secs(10))
            .expect("a message from the shim")
    }

    fn close(mut self) {
        self.input.take();
        self.done.take().unwrap().join().unwrap().unwrap();
    }
}

/// An MCP container that answers tools/call with the arguments it got, and a
/// SonarQube that knows `project`.
fn echo(r: &Request, project: &str) -> Answer {
    match r.path() {
        "/api/system/status" => Answer::json(r#"{"status":"UP"}"#),
        "/api/components/show" if r.query("component") == project => Answer::json("{}"),
        "/mcp" => {
            let m = value(&r.body);
            let result = match m["method"].as_str().unwrap() {
                "tools/list" => value(TOOLS),
                "tools/call" => json!({"content": [{"type": "text", "text": m["params"]["arguments"].to_string()}]}),
                _ => json!({"protocolVersion": "2025-06-18", "instructions": "Base."}),
            };
            // Indented, as a server may: stdio must still get one line.
            let answer = json!({"jsonrpc": "2.0", "id": m["id"], "result": result});
            Answer::json(serde_json::to_string_pretty(&answer).unwrap())
        }
        _ => Answer::status(404, "{}"),
    }
}

fn filled(s: &Shim, b: &Backend, params: &str) -> Value {
    value(s.fill_defaults(b, Some(parse(params))).unwrap().0.unwrap().get())["arguments"].clone()
}

#[test]
fn missing_arguments_default_to_the_workspace() {
    let (s, _dir) = offline();
    let local = s.default_backend();
    for (params, want) in [
        (
            r#"{"name":"get_component_measures","arguments":{"branch":"main"}}"#,
            json!({"projectKey": "acme_web", "branch": "main"}),
        ),
        (
            r#"{"name":"get_component_measures","arguments":{"projectKey":""}}"#,
            json!({"projectKey": "acme_web"}),
        ),
        (
            r#"{"name":"get_component_measures","arguments":{"projectKey":"other"}}"#,
            json!({"projectKey": "other"}),
        ),
        (
            r#"{"name":"search_sonar_issues_in_projects"}"#,
            json!({"projects": ["acme_web"]}),
        ),
        (
            r#"{"name":"search_sonar_issues_in_projects","arguments":{"projects":["x"]}}"#,
            json!({"projects": ["x"]}),
        ),
        (r#"{"name":"search_new_issues"}"#, json!({"projectKeys": ["acme_web"]})),
        (
            r#"{"name":"search_new_issues","arguments":{"projects":["x"]}}"#,
            json!({"projectKeys": ["x"]}),
        ),
        (
            r#"{"name":"show_rule","arguments":{"key":"k","server":"local"}}"#,
            json!({"key": "k"}),
        ),
    ] {
        assert_eq!(filled(&s, &local, params), want, "{params}");
    }
    let mut work = backend("work", "http://127.0.0.1:1");
    work.branch = "develop".into();
    work.set_project(Some("acme_web"));
    let params = r#"{"name":"get_component_measures","arguments":{"server":"work"}}"#;
    assert_eq!(
        filled(&s, &work, params),
        json!({"projectKey": "acme_web", "branch": "develop"})
    );
    let params = r#"{"name":"get_component_measures","arguments":{"branch":"feature/x"}}"#;
    assert_eq!(filled(&s, &work, params)["branch"], "feature/x");
    // A project the server doesn't know is never guessed.
    local.set_project(None);
    let params = r#"{"name":"get_component_measures","arguments":{}}"#;
    assert_eq!(filled(&s, &local, params), json!({}));
}

/// A shim that knows the native engine's tools and has no project.
fn upstream(b: Backend) -> (Shim, TempDir) {
    let (mut s, dir) = shim(vec![b]);
    s.project = None;
    let native::Answer::Result(list) = Engine::new("", "", false).answer("", "tools/list", None) else {
        panic!("no tools")
    };
    cache::put(&s.cfg, "tools/list", list);
    *lock(&s.booted) = Some(Ok(()));
    (s, dir)
}

#[test]
fn wrong_argument_shapes_are_rewritten_to_the_schema() {
    let (s, _dir) = upstream(backend("local", ""));
    let local = s.default_backend();
    let issues = "search_sonar_issues_in_projects";
    for (tool, args, want, note) in [
        (
            issues,
            json!({"projects": "[\"b\"]", "sinceLeakPeriod": "true"}),
            json!({"projectKeys": ["b"], "inNewCodePeriod": true}),
            r#"read "projects" as "projectKeys""#,
        ),
        (
            issues,
            json!({"projectKeys": "b", "issueStatuses": "OPEN, CONFIRMED"}),
            json!({"projectKeys": ["b"], "issueStatuses": ["OPEN", "CONFIRMED"]}),
            "",
        ),
        (
            issues,
            json!({"projectKeys": ["b"], "severities": ["high", "Blocker"]}),
            json!({"projectKeys": ["b"], "severities": ["HIGH", "BLOCKER"]}),
            "",
        ),
        (
            issues,
            json!({"projectKeys": ["b"], "ps": "20", "p": 2}),
            json!({"projectKeys": ["b"], "pageSize": 20, "pageIndex": 2}),
            r#"read "ps" as "pageSize""#,
        ),
        (
            "search_security_hotspots",
            json!({"projectKey": "b", "inNewCodePeriod": true, "status": "[\"to_review\"]", "onlyMine": "false"}),
            json!({"projectKey": "b", "sinceLeakPeriod": true, "status": "TO_REVIEW", "onlyMine": false}),
            r#"read "inNewCodePeriod" as "sinceLeakPeriod""#,
        ),
        (
            "show_rule",
            json!({"rule": "java:S1"}),
            json!({"key": "java:S1"}),
            r#"read "rule" as "key""#,
        ),
        (
            "get_component_measures",
            json!({"projectKey": "b", "sinceLeakPeriod": true, "metrics": "coverage,bugs"}),
            json!({"projectKey": "b", "metricKeys": ["coverage", "bugs"]}),
            r#"ignored "sinceLeakPeriod": get_component_measures has no new-code filter"#,
        ),
        (
            issues,
            json!({"projects": ["other"], "projectKeys": ["b"]}),
            json!({"projectKeys": ["b"]}),
            r#"ignored "projects""#,
        ),
        // The project only scopes its files; one they aren't in was asked for.
        (
            issues,
            json!({"projectKeys": ["b"], "files": ["b:a.ts"]}),
            json!({"files": ["b:a.ts"]}),
            "",
        ),
        (
            issues,
            json!({"projectKeys": ["w"], "files": ["b:a.ts"]}),
            json!({"projectKeys": ["w"], "files": ["b:a.ts"]}),
            "",
        ),
    ] {
        let params = raw(&json!({"name": tool, "arguments": args}));
        let (got, notes) = s.fill_defaults(&local, Some(params)).unwrap();
        assert_eq!(value(got.unwrap().get())["arguments"], want, "{args}");
        assert!(notes.join(" ").contains(note), "{notes:?}");
    }
}

#[test]
fn a_valid_call_is_forwarded_byte_for_byte() {
    let (s, _dir) = upstream(backend("local", ""));
    for params in [
        r#"{"name":"search_security_hotspots", "arguments":{"status":"TO_REVIEW","projectKey":"b","sinceLeakPeriod":false}}"#,
        r#"{"name":"search_files_by_coverage","arguments":{"projectKey":"b","maxCoverage":80.50,"pageIndex":1}}"#,
        r#"{"name":"list_quality_gates"}"#,
    ] {
        let (got, notes) = s.fill_defaults(&s.default_backend(), Some(parse(params))).unwrap();
        assert_eq!((got.unwrap().get(), notes.len()), (params, 0));
    }
}

#[test]
fn an_unknown_argument_is_refused_with_the_known_ones() {
    let (s, _dir) = upstream(backend("local", ""));
    let local = s.default_backend();
    let params = parse(r#"{"name":"get_file_coverage_details","arguments":{"key":"k","from":"425","to":"845"}}"#);
    assert_eq!(
        s.fill_defaults(&local, Some(params)).unwrap_err(),
        r#"get_file_coverage_details has no argument "from", "to". Its arguments are: branch, key, pullRequest."#
    );
    // A schema that allows extra arguments gets them unchanged.
    cache::put(&s.cfg, "tools/list", parse(TOOLS));
    let extra = r#"{"name":"show_rule","arguments":{"key":"k","extra":1}}"#;
    assert_eq!(filled(&s, &local, extra)["extra"], 1);
}

#[test]
fn listed_tools_document_the_default_and_the_servers() {
    let (mut s, _dir) = offline();
    let listed = |s: &Shim| value(s.annotate_tools(&parse(TOOLS)).get())["tools"].clone();
    let tools = listed(&s);
    let schema = &tools[0]["inputSchema"];
    assert_eq!(schema["required"], json!([]));
    assert_eq!(
        schema["properties"]["projectKey"]["description"],
        "The project key (Defaults to this workspace's project \"acme_web\".)"
    );
    assert_eq!(schema["properties"]["server"], Value::Null);
    assert_eq!(tools[2]["inputSchema"]["required"], json!(["key"]));

    push(&s, backend("work", "http://127.0.0.1:1"));
    s.ask_workspace = true;
    let tool = LocalTool {
        definition: json!({"name": "sonarless_status", "inputSchema": {"type": "object"}}),
        run: Arc::new(|_| Ok("all good".into())),
    };
    s.local = Box::new(move || vec![tool.clone()]);
    let tools = listed(&s);
    assert_eq!(
        tools[1]["inputSchema"]["properties"]["server"]["enum"],
        json!(["local", "work"])
    );
    let own = &tools[5]["inputSchema"]["properties"];
    assert_eq!((&own["server"], own["workspace"].is_object()), (&Value::Null, true));

    let init = value(
        s.annotate_initialize(&parse(r#"{"protocolVersion":"x","instructions":"Base."}"#))
            .get(),
    );
    let text = init["instructions"].as_str().unwrap();
    let project = text
        .find("\n\nThis workspace is SonarQube project \"acme_web\"")
        .unwrap();
    assert!(project < 300 && text.ends_with("\n\nBase."), "{text}");
    assert!(text.contains(r#""work" = the work server."#), "{text}");
    assert_eq!(init["protocolVersion"], "x");
}

#[test]
fn only_what_most_tasks_begin_with_is_loaded_upfront() {
    let (mut s, _dir) = offline();
    s.local = Box::new(|| {
        let tool = |name| LocalTool {
            definition: json!({"name": name}),
            run: Arc::new(|_| Ok(String::new())),
        };
        vec![tool("sonarless_scan"), tool("sonarless_status")]
    });
    let tools = value(s.annotate_tools(&parse(TOOLS)).get())["tools"].clone();
    let upfront = |name: &str| {
        let tool = tools.as_array().unwrap().iter().find(|t| t["name"] == name).unwrap();
        tool["_meta"]["anthropic/alwaysLoad"].clone()
    };
    assert_eq!(upfront("sonarless_scan"), true);
    assert_eq!(upfront("sonarless_status"), Value::Null);
    assert_eq!(upfront("show_rule"), Value::Null);
}

/// SonarQube's own instructions send the agent through the project's files for the
/// key; that contradicts a bridge that fills it in.
#[test]
fn instructions_are_short_and_do_not_contradict_themselves() {
    let native = json!({"instructions": include_str!("../../native/instructions.txt")}).to_string();
    let text = |s: &Shim| {
        let init = value(s.annotate_initialize(&parse(&native)).get());
        init["instructions"].as_str().unwrap().to_owned()
    };
    let (mut s, _dir) = offline();
    push(&s, backend("work", "http://127.0.0.1:1"));
    s.local = Box::new(|| {
        let tool = |name| LocalTool {
            definition: json!({"name": name}),
            run: Arc::new(|_| Ok(String::new())),
        };
        vec![tool("sonarless_scan"), tool("sonarless_remote_sync")]
    });
    let known = text(&s);
    assert!(
        !known.contains("Project Key Resolution") && !known.contains("connectedMode"),
        "{known}"
    );
    assert!(known.contains("Never provide both branch and pullRequest"), "{known}");
    let own = known.find("Transform your code quality").unwrap();
    assert!(own < 2048 && known.len() < 4096, "{own} of {}: {known}", known.len());
    s.project = None;
    assert!(
        text(&s).contains("Project Key Resolution"),
        "nothing else says how to find the key"
    );
    s.ask_workspace = true;
    let asking = text(&s);
    assert!(
        asking.contains("pass `workspace`") && !asking.contains("Project Key Resolution"),
        "{asking}"
    );
    assert!(asking.len() < 4096);
}

/// The hotspot notices come from the local server; a remote can be older.
#[test]
fn a_notice_about_hotspots_names_its_server_when_there_are_several() {
    let moved = "Security Hotspots are being migrated to issues.";
    let init = parse(
        &json!({"instructions": format!("Intro.\n## Project Key Resolution\nLook it up.\nNote: {moved}")}).to_string(),
    );
    let list = json!({"tools": [
        {"name": "search_security_hotspots", "description": format!("Search. Deprecated: {moved}"), "inputSchema": {}},
        {"name": "show_rule", "description": "Shows a rule.", "inputSchema": {}},
    ]});
    let list = parse(&list.to_string());
    let (s, _dir) = offline();
    let texts = || {
        let tools = value(s.annotate_tools(&list).get())["tools"].clone();
        let init = value(s.annotate_initialize(&init).get())["instructions"].clone();
        [&init, &tools[0]["description"], &tools[1]["description"]].map(|t| t.as_str().unwrap().to_owned())
    };
    let alone = texts();
    assert!(
        alone[0].ends_with(&format!("Intro.\n\nNote: {moved}"))
            || alone[0].ends_with(&format!("Intro.\nNote: {moved}")),
        "{}",
        alone[0]
    );
    assert!(!alone.iter().any(|t| t.contains("This is about server")), "{alone:?}");
    push(&s, backend("work", "http://127.0.0.1:1"));
    let several = texts();
    let only = format!("{moved} This is about server \"local\": on another one try the hotspot tools first");
    assert!(several[0].contains(&only) && several[1].contains(&only), "{several:?}");
    assert_eq!(several[2], alone[2]);
}

#[test]
fn local_tools_answer_while_sonarqube_starts() {
    let (mut s, _dir) = shim(vec![backend("local", "http://127.0.0.1:1")]); // never booted
    let tool = LocalTool {
        definition: json!({"name": "sonarless_scan"}),
        run: Arc::new(|args| {
            if args["ok"] == true {
                Ok("done".into())
            } else {
                bail!("no")
            }
        }),
    };
    s.local = Box::new(move || vec![tool.clone()]);
    assert_eq!(call(&s, "sonarless_scan", json!({"ok": true})), ("done".into(), false));
    assert_eq!(call(&s, "sonarless_scan", json!({})), ("no".into(), true));
}

#[test]
fn the_workspace_argument_is_taken_out_of_a_call() {
    let mut m = call_message(1, "show_rule", json!({"key": "k", "workspace": " /w "}));
    assert_eq!(take_workspace_arg(&mut m).as_deref(), Some("/w"));
    assert_eq!(
        call_params(m.params.as_deref()).1,
        *json!({"key": "k"}).as_object().unwrap()
    );
    assert_eq!(take_workspace_arg(&mut m), None);
}

#[test]
fn an_unreachable_remote_fails_fast_and_is_not_started() {
    let (s, _dir) = offline();
    let started = Arc::new(AtomicUsize::new(0));
    let count = started.clone();
    let mut work = backend("work", &Http::closed());
    work.ensure = Box::new(move || {
        count.fetch_add(1, Ordering::SeqCst);
        Ok(())
    });
    push(&s, work);
    let (text, failed) = call(&s, "show_rule", json!({"server": "work"}));
    assert!(failed && text.contains("is unreachable right now"), "{text}");
    assert_eq!(started.load(Ordering::SeqCst), 0);
    let got = answers(&s, call_message(1, "show_rule", json!({"server": "nope"})));
    assert_eq!(
        got[0]["error"],
        json!({"code": -32602, "message": "sonarless-mcp: unknown server \"nope\" (known: local, work)"})
    );
}

#[test]
fn a_remote_that_redirects_nowhere_is_not_called_unreachable() {
    let (s, _dir) = offline();
    let http = Http::serve(|_| Answer::Redirect("http:///x"));
    push(&s, backend("work", &http.url));
    let (text, failed) = call(&s, "show_rule", json!({"server": "work"}));
    assert!(failed && text.contains("redirects to an unusable address"), "{text}");
    assert!(!text.contains("unreachable"), "{text}");
}

/// A remote behind an MCP container that drops the first `drops` connections. It
/// counts the requests seen and the restarts.
fn dropping(drops: usize) -> (Shim, TempDir, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let (seen, restarts) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (count, restarted) = (seen.clone(), restarts.clone());
    let http = Http::serve(move |r| {
        if r.path() == "/mcp" && count.fetch_add(1, Ordering::SeqCst) < drops {
            return Answer::Drop;
        }
        echo(r, "acme_web")
    });
    let (s, dir) = offline();
    let mut work = backend("work", &http.url);
    work.ensure = Box::new(move || {
        restarted.fetch_add(1, Ordering::SeqCst);
        Ok(())
    });
    work.set_project(Some("acme_web"));
    work.set_ready();
    push(&s, work);
    (s, dir, seen, restarts)
}

#[test]
fn a_dropped_read_only_call_is_sent_again_once() {
    let (s, _dir, seen, restarts) = dropping(1);
    let (text, failed) = call(&s, "get_component_measures", json!({"server": "work"}));
    assert!(!failed, "{text}");
    assert_eq!((seen.load(Ordering::SeqCst), restarts.load(Ordering::SeqCst)), (2, 1));

    let (s, _dir, seen, _) = dropping(1000);
    let (text, failed) = call(&s, "get_component_measures", json!({"server": "work"}));
    assert!(failed);
    assert_eq!(seen.load(Ordering::SeqCst), 2);
    for want in [
        "dropped the connection again",
        "sonarless-mcp status",
        "sonarless-mcp remote list",
        r#"server "local""#,
    ] {
        assert!(text.contains(want), "{text}");
    }
}

#[test]
fn a_dropped_call_that_may_change_data_is_not_sent_again() {
    for tool in ["change_sonar_issue_status", "show_rule"] {
        let (s, _dir, seen, _) = dropping(1);
        let (text, failed) = call(&s, tool, json!({"server": "work", "key": "k"}));
        assert!(failed && text.contains("may or may not have been applied"), "{text}");
        assert_eq!(seen.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn an_answer_that_is_not_json_rpc_still_answers_the_client() {
    let http = Http::serve(|_| Answer::Body(200, "text/html", "<html>proxy says hi</html>".into()));
    let (s, _dir) = shim(vec![backend("local", &http.url)]);
    let mut c = Client::new(s);
    c.send(r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"show_rule","arguments":{"key":"x"}}}"#);
    let got = c.next();
    assert_eq!(
        (&got["id"], text_of(&got)),
        (&json!(7), (format!("sonarless-mcp: {NO_ANSWER}"), true))
    );
    c.close();
}

#[test]
fn a_slow_first_start_is_answered_and_the_list_change_told() {
    let (go, wait) = channel::<()>();
    let wait = Mutex::new(wait);
    let mut local = backend("local", "http://127.0.0.1:1");
    local.ensure = Box::new(move || {
        let _ = lock(&wait).recv();
        Ok(())
    });
    let (mut s, _dir) = shim(vec![local]);
    let _ = fs::remove_file(s.cfg.cache_dir.join("mcp-cache.json"));
    cache::forget(&s.cfg);
    s.waits.start = Duration::from_millis(50);
    let mut c = Client::new(s);
    c.send(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#);
    assert_eq!(c.next()["result"], json!({"tools": []}));
    c.send(r#"{"jsonrpc":"2.0","id":2,"method":"initialize"}"#);
    let init = c.next();
    assert!(
        init["result"]["instructions"]
            .as_str()
            .unwrap()
            .starts_with("SonarQube is starting")
    );
    drop::<Sender<()>>(go);
    assert_eq!(c.next()["method"], "notifications/tools/list_changed");
    c.close();
}

/// Lists `tools` and says which version it is in its instructions.
fn versioned(tools: &'static str) -> Http {
    Http::serve(move |r| {
        let result = if r.body.contains("initialize") {
            json!({"instructions": "the new version"})
        } else {
            value(tools)
        };
        Answer::json(json!({"jsonrpc": "2.0", "id": "again", "result": result}).to_string())
    })
}

const OTHER_TOOLS: &str = r#"{"tools":[{"name":"new_tool"}]}"#;

/// The user can have picked another SonarQube version since the list was cached.
#[test]
fn a_cached_list_that_is_outdated_is_told_once_sonarqube_is_up() {
    for (listed, changed) in [(TOOLS, false), (OTHER_TOOLS, true)] {
        let http = versioned(listed);
        let (go, wait) = channel::<()>();
        let wait = Mutex::new(wait);
        let mut local = backend("local", &http.url);
        local.ensure = Box::new(move || {
            let _ = lock(&wait).recv();
            Ok(())
        });
        let (mut s, _dir) = shim(vec![local]);
        cache::put(&s.cfg, "tools/list", raw(&value(TOOLS)));
        s.waits.start = Duration::from_millis(50);
        let cfg = s.cfg.clone();
        let mut c = Client::new(s);
        c.send(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#);
        assert_eq!(c.next()["result"]["tools"].as_array().unwrap().len(), 5);
        drop::<Sender<()>>(go);
        if changed {
            assert_eq!(c.next()["method"], "notifications/tools/list_changed");
            let saved = |method| cache::get(&cfg, method).unwrap().get().to_owned();
            assert!(saved("tools/list").contains("new_tool"), "the next cold start");
            assert!(saved("initialize").contains("the new version"), "the next cold start");
        } else {
            let told = c.answers.recv_timeout(Duration::from_millis(500));
            assert!(told.is_err(), "{told:?}");
        }
        c.close();
    }
}

/// How often a client that got the cached list is told that it changed.
fn told_after_a_cold_list(s: &mut Shim, after: impl FnOnce(&Shim)) -> usize {
    let told = Arc::new(AtomicUsize::new(0));
    let count = told.clone();
    s.notify = Some(Box::new(move |_| {
        count.fetch_add(1, Ordering::SeqCst);
    }));
    let list = Message::parse(br#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#).unwrap();
    s.answer_cold(&list, "starting", &|_| {});
    after(s);
    told.load(Ordering::SeqCst)
}

#[test]
fn a_saved_initialize_keeps_the_protocol_version_the_client_asks_for() {
    let (s, _dir) = shim(vec![backend("local", "http://127.0.0.1:1")]);
    let saved = r#"{"protocolVersion":"2025-11-25","serverInfo":{"name":"n"},"instructions":"Saved."}"#;
    cache::put(&s.cfg, "initialize", parse(saved));
    for (params, want) in [
        (r#"{"protocolVersion":"2025-06-18"}"#, "2025-06-18"),
        ("{}", "2025-11-25"),
    ] {
        let ask = format!(r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{params}}}"#);
        let got = Mutex::new(Value::Null);
        s.answer_cold(&Message::parse(ask.as_bytes()).unwrap(), "starting", &|m| {
            *lock(&got) = value(std::str::from_utf8(&m.line()).unwrap());
        });
        let init = lock(&got)["result"].clone();
        assert_eq!(init["protocolVersion"], want);
        assert!(init["instructions"].as_str().unwrap().contains("Saved."));
    }
}

#[test]
fn a_boot_that_ended_during_a_cold_answer_is_noticed() {
    let http = versioned(OTHER_TOOLS);
    let (mut s, _dir) = shim(vec![backend("local", &http.url)]);
    s.default_backend().set_ready();
    *lock(&s.booted) = Some(Ok(()));
    assert_eq!(told_after_a_cold_list(&mut s, |_| {}), 1);
}

#[test]
fn a_remote_that_comes_up_says_nothing_about_the_local_tools() {
    let http = versioned(OTHER_TOOLS);
    let (mut s, _dir) = shim(vec![backend("local", &http.url)]);
    *lock(&s.booted) = Some(Err("Docker is down".into()));
    assert_eq!(told_after_a_cold_list(&mut s, |s| s.after_boot()), 0);
    // The local one can still come up later.
    s.default_backend().set_ready();
    s.after_boot();
    assert!(cache::get(&s.cfg, "tools/list").unwrap().get().contains("new_tool"));
}

#[test]
fn a_call_right_after_initialize_gets_the_project_default() {
    let http = Http::serve(|r| echo(r, "acme_web"));
    let (s, _dir) = shim(vec![backend("local", &http.url)]);
    let _ = fs::remove_file(s.cfg.cache_dir.join("mcp-cache.json"));
    cache::forget(&s.cfg);
    let mut c = Client::new(s);
    c.send("not json");
    assert_eq!(c.next()["error"]["code"], -32700);
    c.send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
    c.send(
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"get_component_measures","arguments":{}}}"#,
    );
    assert_eq!(text_of(&c.next()).0, r#"{"projectKey":"acme_web"}"#);
    c.close();
}

/// sonarqube-mcp 1.35 is healthy a moment before it can take a request.
#[test]
fn a_server_that_is_not_up_yet_is_asked_again() {
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    let http = Http::serve(move |r| {
        if count.fetch_add(1, Ordering::SeqCst) < 2 {
            let cause = "Cannot invoke \\\"McpStatelessServerHandler.handleRequest()\\\"";
            return Answer::status(
                500,
                &format!(r#"{{"jsonRpcError":{{"code":-32603,"message":"{cause}"}}}}"#),
            );
        }
        echo(r, "acme_web")
    });
    let (s, _dir) = shim(vec![backend("local", &http.url)]);
    s.default_backend().set_ready();
    *lock(&s.booted) = Some(Ok(()));
    let (text, failed) = call(&s, "show_rule", json!({"key": "k"}));
    assert!(!failed, "{text}");
    assert!(asked.load(Ordering::SeqCst) > 2);
}

#[test]
fn the_native_engine_gets_a_fresh_token_when_one_is_rejected() {
    let seen = Arc::new(Mutex::new(vec![]));
    let log = seen.clone();
    let http = Http::serve(move |r| match r.path() {
        "/api/measures/component" => {
            lock(&log).push(format!("{} {}", r.query("component"), r.token()));
            if r.token() == "old" {
                return Answer::status(401, "");
            }
            Answer::json(
                r#"{"component":{"key":"acme_web","name":"A","qualifier":"TRK","measures":[{"metric":"ncloc","value":"7"}]}}"#,
            )
        }
        _ => echo(r, "acme_web"),
    });
    let mut local = backend("local", &http.url);
    local.endpoint = in_process(&http.url);
    local.token = Box::new(|rejected| Ok(if rejected { "new" } else { "old" }.into()));
    let (s, _dir) = shim(vec![local]);
    s.default_backend().boot(s.project.as_ref()).unwrap();
    *lock(&s.booted) = Some(Ok(()));
    let list = answers(&s, Message::parse(br#"{"id":2,"method":"tools/list"}"#).unwrap());
    assert_eq!(list[0]["result"]["tools"].as_array().unwrap().len(), 17);
    let (text, failed) = call(&s, "get_component_measures", json!({"metricKeys": ["ncloc"]}));
    assert!(!failed && text.contains(r#""value":"7""#), "{text}");
    assert_eq!(*lock(&seen), ["acme_web old", "acme_web new"]);
}

#[test]
fn a_project_scanned_later_becomes_the_default() {
    let known = Arc::new(AtomicBool::new(false));
    let scanned = known.clone();
    let http = Http::serve(move |r| echo(r, if known.load(Ordering::SeqCst) { "acme_web" } else { "" }));
    let b = backend("local", &http.url);
    let p = project("acme_web");
    b.check_project(Some(&p), true);
    assert_eq!(b.project_key(), None);
    scanned.store(true, Ordering::SeqCst);
    b.check_project(Some(&p), false);
    assert_eq!(b.project_key(), None, "not asked again at once");
    b.set_project(None); // as after the recheck interval
    b.check_project(Some(&p), false);
    assert_eq!(b.project_key().as_deref(), Some("acme_web"));
}

fn write_remotes(cfg: &Config, text: &str) {
    replace(&cfg.config_dir.join("remotes.json"), text.as_bytes(), 0o644).unwrap();
}

#[test]
fn remotes_changed_under_a_running_bridge_are_reloaded() {
    let local = Http::serve(|r| echo(r, "acme_web"));
    let ci = Http::serve(|r| echo(r, "acme_web"));
    let (mut s, _dir) = shim(vec![backend("local", &local.url)]);
    let cfg = s.cfg.clone();
    let from = cfg.clone();
    s.reload = Some(Box::new(move || {
        let mut all = vec![backend("local", "http://never.used")];
        for r in crate::remote::load(&from)? {
            let mut b = backend(&r.name, &r.url);
            b.branch = r.branch;
            all.push(b);
        }
        Ok(all)
    }));
    let mut c = Client::new(s);
    let measures = |id: i64| {
        json!({"id": id, "method": "tools/call", "params": {"name": "get_component_measures", "arguments": {"server": "work"}}})
            .to_string()
    };
    c.send(&measures(1));
    assert!(
        c.next()["error"]["message"]
            .as_str()
            .unwrap()
            .contains("unknown server \"work\"")
    );
    write_remotes(
        &cfg,
        &json!([{"name": "work", "url": ci.url, "branch": "develop", "port": 1}]).to_string(),
    );
    c.send(&measures(2));
    assert_eq!(c.next()["method"], "notifications/tools/list_changed");
    assert_eq!(
        value(&text_of(&c.next()).0),
        json!({"projectKey": "acme_web", "branch": "develop"})
    );
    c.send(r#"{"id":3,"method":"tools/list"}"#);
    let list = c.next();
    let server = &list["result"]["tools"][0]["inputSchema"]["properties"]["server"];
    assert_eq!(server["enum"], json!(["local", "work"]));
    // A token written on its own counts too; so does a removed file.
    replace(&cfg.config_dir.join("remotes/work.token"), b"t2", 0o600).unwrap();
    c.send(r#"{"id":4,"method":"ping"}"#);
    assert_eq!(c.next()["method"], "notifications/tools/list_changed");
    assert_eq!(c.next()["id"], 4);
    fs::remove_file(cfg.config_dir.join("remotes.json")).unwrap();
    c.send(&measures(5));
    assert_eq!(c.next()["method"], "notifications/tools/list_changed");
    assert!(c.next()["error"].is_object());
    c.close();
}

#[test]
fn a_failed_reload_is_tried_again_after_a_pause() {
    let (mut s, _dir) = offline();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    s.waits.reload_retry = Duration::from_millis(200);
    s.reload = Some(Box::new(move || {
        if count.fetch_add(1, Ordering::SeqCst) == 0 {
            bail!("remotes.json is being written");
        }
        Ok(vec![backend("local", ""), backend("work", "")])
    }));
    write_remotes(&s.cfg, "[]");
    let state = || (calls.load(Ordering::SeqCst), s.backends().len());
    s.reload_remotes();
    assert_eq!(state(), (1, 1));
    s.reload_remotes();
    assert_eq!(state(), (1, 1), "not on every request");
    thread::sleep(Duration::from_millis(250));
    s.reload_remotes();
    assert_eq!(state(), (2, 2));
    s.reload_remotes();
    assert_eq!(state(), (2, 2), "nothing to do after a success");
}

/// A process that runs for `secs`, recorded as a scan of `project`.
#[cfg(unix)]
fn scan(cfg: &Config, project: &str, secs: &str) -> std::process::Child {
    let mut child = std::process::Command::new("sleep").arg(secs).spawn().unwrap();
    crate::idle::procs::await_program(child.id(), "sleep", secs);
    let record = Proc {
        kind: KIND_SCAN.into(),
        pid: child.id(),
        exe: "sleep".into(),
        verb: secs.into(),
        project: project.into(),
        started: Some(SystemTime::now()),
        ..Proc::default()
    };
    let dir = cfg.cache_dir.join("procs");
    let file = dir.join(format!("scan-{}-1.json", child.id()));
    replace(&file, &serde_json::to_vec(&record).unwrap(), 0o600).unwrap();
    assert!(child.try_wait().unwrap().is_none());
    child
}

#[cfg(unix)]
#[test]
fn a_call_about_a_project_being_scanned_waits_for_the_scan() {
    let http = Http::serve(|r| echo(r, "acme_web"));
    let measures = |project: &str, wait: Duration| {
        let (mut s, dir) = shim(vec![backend("local", &http.url)]);
        *lock(&s.booted) = Some(Ok(()));
        s.waits.scan = wait;
        s.waits.scan_poll = Duration::from_millis(10);
        let mut child = scan(&s.cfg, project, "1");
        // Reaped, the process is gone for the OS too.
        let reaper = thread::spawn(move || child.wait());
        let start = Instant::now();
        let (text, _) = call(&s, "get_component_measures", json!({}));
        let took = start.elapsed();
        reaper.join().unwrap().unwrap();
        drop(dir);
        (text, took)
    };
    let (text, took) = measures("acme_web", Duration::from_secs(20));
    assert!(
        !text.contains("still running") && took > Duration::from_millis(500),
        "{took:?} {text}"
    );
    let (text, _) = measures("acme_web", Duration::from_millis(50));
    assert!(
        text.contains(r#"a scan of "acme_web" (started "#) && text.contains("instead of polling"),
        "{text}"
    );
    let (text, took) = measures("other", Duration::from_secs(20));
    assert!(
        !text.contains("still running") && took < Duration::from_millis(500),
        "{took:?} {text}"
    );
}

/// A remote that knows `keys`, whose get_component_measures fails on others like
/// the real server. It records the projectKey of each call.
#[derive(Clone, Default)]
struct RemoteSonar {
    keys: Arc<Mutex<Vec<&'static str>>>,
    calls: Arc<Mutex<Vec<String>>>,
}

impl RemoteSonar {
    fn new(keys: &[&'static str]) -> Self {
        let s = Self::default();
        *lock(&s.keys) = keys.to_vec();
        s
    }

    fn serve(&self) -> Http {
        let s = self.clone();
        Http::serve(move |r| {
            let keys = lock(&s.keys).clone();
            match r.path() {
                "/api/components/show" if keys.contains(&&*r.query("component")) => Answer::json("{}"),
                "/api/components/search" => {
                    let all: Vec<_> = keys.iter().map(|k| json!({"key": k, "name": k})).collect();
                    Answer::json(json!({"paging": {"total": keys.len()}, "components": all}).to_string())
                }
                "/mcp" => {
                    let m = value(&r.body);
                    let key = m["params"]["arguments"]["projectKey"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned();
                    let known = keys.contains(&&*key);
                    let text = if known {
                        format!("measures of {key}")
                    } else {
                        "Error 404".into()
                    };
                    lock(&s.calls).push(key);
                    let result = parse(tool_result(&text, !known).get());
                    Answer::json(json!({"jsonrpc": "2.0", "id": m["id"], "result": result}).to_string())
                }
                "/api/system/status" => Answer::json(r#"{"status":"UP"}"#),
                _ => Answer::status(404, r#"{"errors":[{"msg":"not found"}]}"#),
            }
        })
    }

    /// Measures from this remote for the workspace `dir`.
    fn shim(&self, dir: &str, mapped: Option<&str>) -> (Shim, TempDir) {
        let (mut s, tmp) = offline();
        s.project = Some(Project {
            key_source: "directory name".into(),
            ..project(dir)
        });
        let mut work = backend("work", &self.serve().url);
        work.key_map = mapped.map(|m| (dir.into(), m.into())).into_iter().collect();
        push(&s, work);
        (s, tmp)
    }

    fn last_call(&self) -> String {
        lock(&self.calls).last().unwrap().clone()
    }
}

fn from_work(s: &Shim, key: Option<&str>) -> (String, bool) {
    let mut args = Map::from_iter([("server".into(), json!("work"))]);
    args.extend(key.map(|k| ("projectKey".into(), json!(k))));
    call(s, "get_component_measures", Value::Object(args))
}

const KEYS: &[&str] = &["com.acme:billing-service", "com.acme:billing-ui", "com.acme:ledger"];

#[test]
fn the_only_close_match_on_a_remote_is_used_and_announced_once() {
    let (s, _dir) = RemoteSonar::new(KEYS).shim("billing-service", None);
    let (text, failed) = from_work(&s, None);
    assert!(
        !failed && text.starts_with("measures of com.acme:billing-service"),
        "{text}"
    );
    assert!(
        text.contains(r#"only close match "com.acme:billing-service""#),
        "{text}"
    );
    assert_eq!(
        from_work(&s, None),
        ("measures of com.acme:billing-service".into(), false)
    );
}

#[test]
fn a_failed_call_names_the_closest_keys_before_the_error() {
    let sonar = RemoteSonar::new(KEYS);
    let (s, _dir) = sonar.shim("billing", None);
    let (text, failed) = from_work(&s, None);
    let want = r#"sonarless-mcp: project "billing" is not on server "work"; closest keys there: com.acme:billing-ui, com.acme:billing-service. Pass"#;
    assert!(
        failed && text.starts_with(want) && text.ends_with("Error 404"),
        "{text}"
    );
    assert_eq!(sonar.last_call(), "", "a key was guessed");
    let (text, _) = from_work(&s, Some("com.acme:legder"));
    assert!(
        text.contains(r#""com.acme:legder" is not on server "work"; closest keys there: com.acme:ledger"#),
        "{text}"
    );
}

#[test]
fn a_key_found_for_the_session_is_dropped_when_it_is_gone() {
    let sonar = RemoteSonar::new(&["com.acme:billing-service", "com.acme:ledger"]);
    let (s, _dir) = sonar.shim("billing-service", None);
    from_work(&s, None);
    *lock(&sonar.keys) = vec!["org2:billing-service", "com.acme:ledger"];
    let (text, failed) = from_work(&s, None);
    assert!(
        failed && text.contains(r#""com.acme:billing-service" is no longer on server "work"; note:"#),
        "{text}"
    );
    assert!(
        text.contains(r#"only close match "org2:billing-service""#) && !text.contains("closest keys"),
        "{text}"
    );
    assert_eq!(from_work(&s, None), ("measures of org2:billing-service".into(), false));
    *lock(&sonar.keys) = vec!["com.acme:ledger"];
    let (text, _) = from_work(&s, None);
    assert!(text.contains("projectKey is no longer filled in"), "{text}");
    from_work(&s, None);
    assert_eq!(sonar.last_call(), "");
}

#[test]
fn a_key_the_user_saved_is_kept() {
    let sonar = RemoteSonar::new(KEYS);
    let (s, _dir) = sonar.shim("billing", Some("com.acme:billing-ui"));
    assert_eq!(from_work(&s, None), ("measures of com.acme:billing-ui".into(), false));
    *lock(&sonar.keys) = vec!["com.acme:billing-service"];
    let (text, failed) = from_work(&s, None);
    assert!(failed && !text.contains("no longer on server"), "{text}");
    from_work(&s, None);
    assert_eq!(sonar.last_call(), "com.acme:billing-ui");
}

/// A SonarQube whose issue search refuses components of different kinds, as the
/// real one does. It counts the searches.
fn issue_sonar(issues: &'static [(&'static str, usize)]) -> (Http, Arc<AtomicUsize>) {
    let searches = Arc::new(AtomicUsize::new(0));
    let count = searches.clone();
    let http = Http::serve(move |r| {
        if r.path() != "/api/issues/search" {
            return Answer::status(404, "{}");
        }
        count.fetch_add(1, Ordering::SeqCst);
        let components = r.query("components");
        let kind = |c: &str| (c.contains(':'), c.contains(":test/"));
        let mut kinds: Vec<_> = components.split(',').map(kind).collect();
        kinds.sort();
        kinds.dedup();
        if kinds.len() > 1 {
            let e = r#"{"errors":[{"msg":"All components must have the same qualifier, found UTS,FIL"}]}"#;
            return Answer::status(400, e);
        }
        let of = |c: &str| issues.iter().find(|(name, _)| *name == c).map_or(0, |(_, n)| *n);
        let all: Vec<_> = components
            .split(',')
            .flat_map(|c| (1..=of(c)).map(move |i| json!({"key": format!("{c}#{i}"), "component": c})))
            .collect();
        let number = |name, default: usize| r.query(name).parse().unwrap_or(default);
        let (p, ps) = (number("p", 1), number("ps", 100));
        let page: Vec<_> = all.iter().skip((p - 1) * ps).take(ps).collect();
        let paging = json!({"pageIndex": p, "pageSize": ps, "total": all.len()});
        Answer::json(json!({"paging": paging, "issues": page}).to_string())
    });
    (http, searches)
}

#[test]
fn source_and_test_files_are_searched_apart_and_merged() {
    let (http, searches) = issue_sonar(&[("b:src/a.ts", 3), ("b:src/b.ts", 4)]);
    let mut local = backend("local", &http.url);
    local.endpoint = in_process(&http.url);
    let (s, _dir) = upstream(local);
    let files = json!(["b:src/a.ts", "b:test/a.spec.ts", "b:src/b.ts"]);
    let search = |args: Value| {
        let got = answers(&s, call_message(1, issues::SEARCH_TOOL, args));
        let content = &got[0]["result"]["content"];
        let page = value(content[0]["text"].as_str().unwrap());
        let keys: Vec<_> = page["issues"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["key"].as_str().unwrap())
            .collect();
        let note = content[1]["text"].as_str().unwrap_or_default().to_owned();
        (keys.join(" "), page["paging"]["total"].as_i64().unwrap(), note)
    };
    let (keys, total, note) = search(json!({"projectKeys": ["b"], "files": files}));
    assert_eq!(
        keys,
        "b:src/a.ts#1 b:src/a.ts#2 b:src/a.ts#3 b:src/b.ts#1 b:src/b.ts#2 b:src/b.ts#3 b:src/b.ts#4"
    );
    assert!(total == 7 && note.contains("searched on its own"), "{total} {note}");
    for (page, want) in [(2, "b:src/a.ts#3 b:src/b.ts#1"), (4, "b:src/b.ts#4"), (9, "")] {
        let (keys, total, _) = search(json!({"files": files, "pageSize": 2, "pageIndex": page}));
        assert_eq!((&*keys, total), (want, 7), "page {page}");
    }
    let before = searches.load(Ordering::SeqCst);
    let (_, total, note) = search(json!({"files": ["b:src/a.ts", "b:src/b.ts"]}));
    assert_eq!((total, &*note, searches.load(Ordering::SeqCst) - before), (7, "", 1));

    let many: Vec<_> = (0..51)
        .map(|i| format!("b:src/{i}.ts"))
        .chain(["b:test/x.ts".into()])
        .collect();
    let (text, failed) = call(&s, issues::SEARCH_TOOL, json!({"files": many}));
    assert!(failed && text.contains("pass fewer files per call"), "{text}");
}
