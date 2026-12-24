//! Answers the SonarQube MCP server's default tools inside sonarless-mcp, from
//! the SonarQube Web API, so no sonarqube-mcp container (and no JVM) is needed. It
//! serves the upstream tools/list verbatim (tools.json, captured from
//! sonarqube-mcp) and mirrors each tool's output.
mod api;
mod args;
mod hotspots;
mod tools;
mod validate;

use crate::config::DEFAULT_MCP_TOOLSETS;
use api::{Server, ToolError};
use args::Args;
use hotspots::{Hotspots, Migration};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json, value::RawValue};
use std::sync::OnceLock;
use validate::{Schema, validation_error};

const TOOLS: &str = include_str!("tools.json");
/// What upstream (1.35, SonarQube Server, HTTP) sends at initialize, verbatim.
const INSTRUCTIONS: &str = include_str!("instructions.txt");
/// The sonarqube-mcp release tools.json and the tool outputs mirror.
pub const UPSTREAM_VERSION: &str = "1.35.0.6306";
/// The name upstream reports; agents and clients see the same server whichever
/// engine answers.
pub const SERVER_NAME: &str = "sonarqube-mcp-server";

const HOTSPOTS: &str = "security-hotspots";

/// The upstream toolset (ToolCategory) of each tool.
fn toolset(tool: &str) -> &'static str {
    match tool {
        "search_my_sonarqube_projects" | "list_branches" | "list_pull_requests" => "projects",
        "search_sonar_issues_in_projects" | "change_sonar_issue_status" => "issues",
        "get_project_quality_gate_status" | "list_quality_gates" => "quality-gates",
        "get_component_measures" | "search_metrics" => "measures",
        "show_rule" => "rules",
        "search_security_hotspots" | "show_security_hotspot" | "change_security_hotspot_status" => HOTSPOTS,
        "get_duplications" | "search_duplicated_files" => "duplications",
        "get_file_coverage_details" | "search_files_by_coverage" => "coverage",
        _ => "",
    }
}

/// The toolsets in `spec` the native engine has no tools for (they need the Java
/// engine), for a warning.
pub fn unsupported(spec: &str) -> Vec<&str> {
    let spec = spec.trim();
    if spec.is_empty() || spec.eq_ignore_ascii_case("default") {
        return vec![];
    }
    let known = |t: &str| DEFAULT_MCP_TOOLSETS.split(',').any(|k| k == t);
    spec.split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty() && !known(t))
        .collect()
}

struct Tool {
    name: String,
    raw: Box<RawValue>,
    schema: Schema,
}

/// Answers MCP requests for one SonarQube server.
pub struct Engine {
    server: Server,
    toolsets: String,
    read_only: bool,
    tools: OnceLock<Vec<Tool>>,
    migration: Migration,
}

/// The engine's answer to a request.
pub enum Answer {
    Result(Box<RawValue>),
    Error {
        code: i64,
        message: String,
    },
    /// SonarQube rejected the token: refresh it and ask again.
    Unauthorized,
}

fn raw(v: &impl Serialize) -> Box<RawValue> {
    serde_json::value::to_raw_value(v).expect("tool answers serialize to JSON")
}

impl Engine {
    /// `toolsets` is SONARLESS_MCP_TOOLSETS: comma-separated toolset names, or ""
    /// / "default" for every tool (projects is always on, like upstream).
    /// `read_only` drops the tools that change SonarQube.
    pub fn new(base_url: &str, toolsets: &str, read_only: bool) -> Self {
        Self {
            server: Server::new(base_url),
            toolsets: toolsets.into(),
            read_only,
            tools: OnceLock::new(),
            migration: Migration::default(),
        }
    }

    /// Whether SONARLESS_MCP_TOOLSETS asks for a toolset.
    fn has(&self, set: &str) -> bool {
        let spec = self.toolsets.trim();
        spec.is_empty()
            || spec.eq_ignore_ascii_case("default")
            || set == "projects"
            || spec.split(',').any(|s| s.trim() == set)
    }

    /// What the hotspot tools say on this server.
    fn hotspots(&self) -> Hotspots {
        if !self.migration.is_done(&self.server) {
            Hotspots::Kept
        } else if self.has("issues") {
            Hotspots::Issues
        } else {
            Hotspots::IssuesWithoutTools
        }
    }

    fn list(&self) -> Box<RawValue> {
        let is_about = |t: &Tool| toolset(&t.name) == HOTSPOTS;
        let hotspots = self.tools().iter().any(is_about).then(|| self.hotspots());
        let tools: Vec<_> = self
            .tools()
            .iter()
            .map(|t| match hotspots.filter(|_| is_about(t)) {
                Some(hotspots) => {
                    let mut tool = serde_json::from_str(t.raw.get()).expect("a tool of tools.json");
                    hotspots.describe(&mut tool);
                    raw(&tool)
                }
                None => t.raw.clone(),
            })
            .collect();
        raw(&json!({ "tools": tools }))
    }

    fn tools(&self) -> &[Tool] {
        self.tools.get_or_init(|| {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Listed {
                name: String,
                #[serde(default)]
                input_schema: Schema,
                #[serde(default)]
                annotations: Map<String, Value>,
            }
            let all_tools: Vec<Value> = serde_json::from_str(TOOLS).expect("tools.json is a list");
            let mut tools = vec![];
            for tool in all_tools {
                let t: Listed = Listed::deserialize(&tool).expect("tools.json lists tools");
                if self.has(toolset(&t.name))
                    && (!self.read_only || t.annotations.get("readOnlyHint") == Some(&Value::Bool(true)))
                {
                    tools.push(Tool {
                        name: t.name,
                        raw: raw(&tool),
                        schema: t.input_schema,
                    });
                }
            }
            tools
        })
    }

    /// Answers one request with the caller's SonarQube token.
    pub fn answer(&self, token: &str, method: &str, params: Option<&RawValue>) -> Answer {
        let given = params.is_some();
        let params: Value = params
            .and_then(|p| serde_json::from_str(p.get()).ok())
            .unwrap_or_default();
        match method {
            "tools/call" if !given => invalid_params("params are missing"),
            "initialize" => {
                let note = self.has(HOTSPOTS).then(|| self.hotspots().instructions()).flatten();
                Answer::Result(raw(&initialize(&params, note.unwrap_or_default())))
            }
            "ping" => Answer::Result(raw(&json!({}))),
            "tools/list" => Answer::Result(self.list()),
            "tools/call" => self.call(token, params),
            m => Answer::Error {
                code: -32601,
                message: format!("Method not found: {m}"),
            },
        }
    }

    /// Runs one tools/call. A protocol problem (unknown tool) is a JSON-RPC
    /// error; everything else is a tool result, isError set on failure.
    fn call(&self, token: &str, mut params: Value) -> Answer {
        if !params.is_object() && !params.is_null() {
            return invalid_params("params must be an object");
        }
        let name = match params.get("name") {
            Some(Value::String(name)) => name.clone(),
            None | Some(Value::Null) => String::new(),
            Some(_) => return invalid_params("name must be a string"),
        };
        let args = match params.get_mut("arguments").map(Value::take) {
            Some(Value::Object(args)) => Args(args),
            _ => Args(Map::new()),
        };
        let unknown = || Answer::Error {
            code: -32601,
            message: format!("Tool not found: {name}"),
        };
        let Some(tool) = self.tools().iter().find(|t| t.name == name) else {
            return unknown();
        };
        let errs = tool.schema.validate(&args.0);
        if !errs.is_empty() {
            return tool_result(validation_error(&name, &errs), true);
        }
        match tools::run(&name, &self.server.with(token), &args, &|| self.hotspots()) {
            None => unknown(),
            Some(Ok(text)) => tool_result(text, false),
            Some(Err(ToolError::Unauthorized)) => Answer::Unauthorized,
            Some(Err(e)) => tool_result(e.message(), true),
        }
    }
}

fn invalid_params(why: &str) -> Answer {
    Answer::Error {
        code: -32602,
        message: format!("Invalid params: {why}"),
    }
}

fn tool_result(text: String, is_error: bool) -> Answer {
    #[derive(Serialize)]
    struct Content {
        text: String,
        r#type: &'static str,
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Outcome {
        content: [Content; 1],
        is_error: bool,
    }
    Answer::Result(raw(&Outcome {
        content: [Content { text, r#type: "text" }],
        is_error,
    }))
}

fn initialize(params: &Value, note: &str) -> Value {
    let asked = params["protocolVersion"].as_str().unwrap_or_default();
    let known = ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];
    json!({
        "protocolVersion": known.iter().find(|v| **v == asked).unwrap_or(&"2025-06-18"),
        "capabilities": {"tools": {"listChanged": true}},
        "serverInfo": {"name": SERVER_NAME, "version": format!("{UPSTREAM_VERSION}+sonarless.{}", crate::version())},
        "instructions": format!("{INSTRUCTIONS}{note}"),
    })
}

#[cfg(test)]
mod tests {
    use crate::mcp::shim::testing::{Answer, Http};
    use serde_json::{Value, json};

    #[test]
    fn a_malformed_call_is_not_an_unknown_tool() {
        let engine = super::Engine::new("http://127.0.0.1:1", "", false);
        for (params, want) in [
            (Some(r#"{"name":5}"#), -32602),
            (Some("[1]"), -32602),
            (None, -32602),
            (Some("null"), -32601),
            (Some(r#"{"name":"nope"}"#), -32601),
        ] {
            let params = params.map(|p| serde_json::value::RawValue::from_string(p.into()).unwrap());
            match engine.answer("t", "tools/call", params.as_deref()) {
                super::Answer::Error { code, .. } => assert_eq!(code, want, "{params:?}"),
                _ => panic!("{params:?} was answered"),
            }
        }
    }

    /// A SonarQube of this version, and the engine that asks it.
    fn sonarqube(version: &'static str, toolsets: &str, answer: fn(&str) -> Option<Answer>) -> (super::Engine, Http) {
        let http = Http::serve(move |r| match r.target.split('?').next().unwrap() {
            "/api/server/version" if version.is_empty() => Answer::status(500, ""),
            "/api/server/version" => Answer::json(version),
            _ => answer(&r.target).unwrap_or_else(|| Answer::status(404, r#"{"errors":[{"msg":"Unknown url : /x"}]}"#)),
        });
        (super::Engine::new(&http.url, toolsets, false), http)
    }

    fn ask(engine: &super::Engine, method: &str, params: Value) -> Value {
        let params = serde_json::value::to_raw_value(&params).unwrap();
        match engine.answer("t", method, Some(&params)) {
            super::Answer::Result(r) => serde_json::from_str(r.get()).unwrap(),
            _ => panic!("{method} was not answered"),
        }
    }

    fn call(engine: &super::Engine, tool: &str, args: Value) -> String {
        let r = ask(engine, "tools/call", json!({"name": tool, "arguments": args}));
        r["content"][0]["text"].as_str().unwrap().to_owned()
    }

    fn no_hotspots(target: &str) -> Option<Answer> {
        target
            .starts_with("/api/hotspots/search")
            .then(|| Answer::json(r#"{"paging":{"pageIndex":1,"pageSize":100,"total":0},"hotspots":[]}"#))
    }

    /// Each user runs the SonarQube they chose: only one whose hotspots became issues
    /// makes the tools say so.
    #[test]
    fn hotspot_tools_follow_the_version_of_the_server() {
        for (version, toolsets, notice) in [
            ("26.6.0.123539", "", None),
            ("2026.4.1", "", None),
            ("", "", None),
            ("26.12.0.136340", "", Some("prefer search_sonar_issues_in_projects")),
            ("2026.5.0.1", "", Some("prefer search_sonar_issues_in_projects")),
            ("26.12.0.136340", "security-hotspots", Some("Enable the issues toolset")),
        ] {
            let (engine, _http) = sonarqube(version, toolsets, no_hotspots);
            let found = call(&engine, "search_security_hotspots", json!({"projectKey": "p"}));
            let tools = ask(&engine, "tools/list", json!({}))["tools"].clone();
            let about: Vec<_> = tools
                .as_array()
                .unwrap()
                .iter()
                .filter(|t| t["name"].as_str().unwrap().contains("hotspot"))
                .collect();
            let instructions = ask(&engine, "initialize", json!({}))["instructions"]
                .as_str()
                .unwrap()
                .to_owned();
            assert_eq!(about.len(), 3);
            let Some(notice) = notice else {
                assert_eq!(
                    found, r#"{"hotspots":[],"paging":{"pageIndex":1,"pageSize":100,"total":0}}"#,
                    "{version}"
                );
                assert!(
                    !tools.to_string().contains("Deprecated") && !instructions.contains("deprecated"),
                    "{version}"
                );
                continue;
            };
            let found: Value = serde_json::from_str(&found).unwrap();
            assert!(
                found["deprecationNotice"].as_str().unwrap().contains(notice),
                "{version}"
            );
            assert!(
                found["hint"]
                    .as_str()
                    .unwrap()
                    .starts_with("No Security Hotspots were found")
            );
            assert!(
                about
                    .iter()
                    .all(|t| t["description"].as_str().unwrap().contains(notice)),
                "{version}: {about:?}"
            );
            assert!(instructions.contains("\nNote: the `security-hotspots` toolset is deprecated."));
        }
    }

    #[test]
    fn a_server_that_hangs_does_not_hold_up_the_tools() {
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap(); // accepts, never answers
        let engine = super::Engine::new(&format!("http://{}", silent.local_addr().unwrap()), "", false);
        let start = std::time::Instant::now();
        for _ in 0..3 {
            let tools = ask(&engine, "tools/list", json!({}));
            assert!(!tools.to_string().contains("Deprecated"));
        }
        assert!(
            start.elapsed() < std::time::Duration::from_secs(6),
            "{:?}",
            start.elapsed()
        );
    }

    #[test]
    fn a_server_without_the_hotspot_api_points_to_the_issue_tools() {
        let gone = "Security Hotspots are no longer available on this server, use the issue tools";
        let (engine, _http) = sonarqube("26.12", "", |_| None);
        assert_eq!(call(&engine, "show_security_hotspot", json!({"hotspotKey": "h"})), gone);
        let (engine, _http) = sonarqube("26.12", "", |_| Some(Answer::status(410, "")));
        let change = json!({"hotspotKey": "h", "status": "TO_REVIEW"});
        assert_eq!(call(&engine, "change_security_hotspot_status", change), gone);
        let missing = |_: &str| {
            Some(Answer::status(
                404,
                r#"{"errors":[{"msg":"Hotspot 'h' does not exist"}]}"#,
            ))
        };
        let (engine, _http) = sonarqube("26.6", "", missing);
        let said = call(&engine, "show_security_hotspot", json!({"hotspotKey": "h"}));
        assert!(
            said.starts_with("An error occurred during the tool execution: SonarQube answered with Error 404"),
            "{said}"
        );
    }

    #[test]
    fn a_404_without_an_error_message_is_a_missing_hotspot_api() {
        let (engine, _http) = sonarqube("26.12", "", |_| Some(Answer::status(404, r#"{"message":"Not Found"}"#)));
        let said = call(&engine, "show_security_hotspot", json!({"hotspotKey": "h"}));
        assert!(said.starts_with("Security Hotspots are no longer available"), "{said}");
    }

    #[test]
    fn a_hotspot_shows_its_comments_under_either_name() {
        for body in [
            r#"{"key":"h","comment":[{"key":"c","markdown":"fine"}]}"#,
            r#"{"key":"h","comments":[{"key":"c","markdown":"fine"}]}"#,
            r#"{"key":"h","comment":[{"key":"c","markdown":"fine"}],"comments":[]}"#,
        ] {
            let http = Http::serve(move |r| {
                let version = r.target.starts_with("/api/server/version");
                Answer::json(if version { "26.6" } else { body })
            });
            let engine = super::Engine::new(&http.url, "", false);
            let shown = call(&engine, "show_security_hotspot", json!({"hotspotKey": "h"}));
            let shown: Value = serde_json::from_str(&shown).unwrap();
            assert_eq!(shown["comments"][0]["markdown"], "fine", "{body}");
            assert_eq!(shown["comment"], Value::Null, "{body}");
        }
    }

    #[test]
    fn only_a_search_without_hotspots_hints_at_the_issues() {
        let (engine, _http) = sonarqube("26.12", "", |target| {
            target
                .starts_with("/api/hotspots/search")
                .then(|| Answer::json(r#"{"paging":{"pageIndex":1,"total":1},"hotspots":[{"key":"h"}]}"#))
        });
        let found = call(&engine, "search_security_hotspots", json!({"projectKey": "p"}));
        let found: Value = serde_json::from_str(&found).unwrap();
        assert_eq!(found["hint"], Value::Null);
        assert!(found["deprecationNotice"].is_string());
    }

    #[test]
    fn without_the_hotspot_tools_nothing_is_said_about_them() {
        let (engine, _http) = sonarqube("26.12", "issues", |_| None);
        let init = ask(&engine, "initialize", json!({}));
        assert!(!init["instructions"].as_str().unwrap().contains("deprecated"));
    }

    #[test]
    fn issues_tell_their_status_and_on_request_their_transitions() {
        let (engine, _http) = sonarqube("26.6", "", |target| match target {
            t if t.starts_with("/api/issues/do_transition") => {
                Some(Answer::json(r#"{"issue":{"key":"k","issueStatus":"ACCEPTED"}}"#))
            }
            t if t.contains("additionalFields=transitions") => Some(Answer::json(
                r#"{"issues":[{"key":"k","issueStatus":"OPEN","transitions":["accept"]}]}"#,
            )),
            t if t.starts_with("/api/issues/search") => {
                Some(Answer::json(r#"{"issues":[{"key":"k","issueStatus":"OPEN"}]}"#))
            }
            _ => None,
        });
        let plain = call(&engine, "search_sonar_issues_in_projects", json!({}));
        assert!(plain.contains(r#""issueStatus":"OPEN"}"#), "{plain}");
        let more = call(
            &engine,
            "search_sonar_issues_in_projects",
            json!({"includeTransitions": true}),
        );
        assert!(
            more.contains(r#""issueStatus":"OPEN","transitions":["accept"]}"#),
            "{more}"
        );
        let changed = call(
            &engine,
            "change_sonar_issue_status",
            json!({"key": "k", "status": "accept"}),
        );
        assert!(
            changed.ends_with(r#""newStatus":"accept","issueStatus":"ACCEPTED"}"#),
            "{changed}"
        );
    }
}
