//! Answers the SonarQube MCP server's default tools inside sonarless-mcp, from
//! the SonarQube Web API, so no sonarqube-mcp container (and no JVM) is needed. It
//! serves the upstream tools/list verbatim (tools.json, captured from
//! sonarqube-mcp) and mirrors each tool's output.
mod api;
mod args;
mod tools;
mod validate;

use crate::config::DEFAULT_MCP_TOOLSETS;
use api::{Server, ToolError};
use args::Args;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json, value::RawValue};
use std::sync::OnceLock;
use validate::{Schema, validation_error};

const TOOLS: &str = include_str!("tools.json");
/// What upstream (1.34, SonarQube Server, HTTP) sends at initialize, verbatim.
const INSTRUCTIONS: &str = include_str!("instructions.txt");
/// The sonarqube-mcp release tools.json and the tool outputs mirror.
pub const UPSTREAM_VERSION: &str = "1.34.0.5518";
/// The name upstream reports; agents and clients see the same server whichever
/// engine answers.
pub const SERVER_NAME: &str = "sonarqube-mcp-server";

/// The upstream toolset (ToolCategory) of each tool.
fn toolset(tool: &str) -> &'static str {
    match tool {
        "search_my_sonarqube_projects" | "list_branches" | "list_pull_requests" => "projects",
        "search_sonar_issues_in_projects" | "change_sonar_issue_status" => "issues",
        "get_project_quality_gate_status" | "list_quality_gates" => "quality-gates",
        "get_component_measures" | "search_metrics" => "measures",
        "show_rule" => "rules",
        "search_security_hotspots" | "show_security_hotspot" | "change_security_hotspot_status" => "security-hotspots",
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
        }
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
            let spec = self.toolsets.trim();
            let all = spec.is_empty() || spec.eq_ignore_ascii_case("default");
            let all_tools: Vec<Value> = serde_json::from_str(TOOLS).expect("tools.json is a list");
            let mut tools = vec![];
            for tool in all_tools {
                let t: Listed = Listed::deserialize(&tool).expect("tools.json lists tools");
                let set = toolset(&t.name);
                let wanted = all || set == "projects" || spec.split(',').any(|s| s.trim() == set);
                if wanted && (!self.read_only || t.annotations.get("readOnlyHint") == Some(&Value::Bool(true))) {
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
            "initialize" => Answer::Result(raw(&initialize(&params))),
            "ping" => Answer::Result(raw(&json!({}))),
            "tools/list" => {
                let tools: Vec<&RawValue> = self.tools().iter().map(|t| &*t.raw).collect();
                Answer::Result(raw(&json!({ "tools": tools })))
            }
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
        match tools::run(&name, &self.server.with(token), &args) {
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

fn initialize(params: &Value) -> Value {
    let asked = params["protocolVersion"].as_str().unwrap_or_default();
    let known = ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];
    json!({
        "protocolVersion": known.iter().find(|v| **v == asked).unwrap_or(&"2025-06-18"),
        "capabilities": {"tools": {"listChanged": true}},
        "serverInfo": {"name": SERVER_NAME, "version": format!("{UPSTREAM_VERSION}+sonarless.{}", crate::version())},
        "instructions": INSTRUCTIONS,
    })
}

#[cfg(test)]
mod tests {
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
}
