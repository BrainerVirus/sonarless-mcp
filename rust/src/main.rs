//! Serves the native engine as an MCP server on stdin and stdout, like
//! internal/mcp/native/engine.go.
mod api;
mod args;
mod tools;
mod validate;

use api::{Server, ToolError};
use args::Args;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json, value::RawValue};
use std::io::{self, BufRead, Write};
use validate::{Schema, validation_error};

const TOOLS: &str = include_str!("../../internal/mcp/native/tools.json");
const INSTRUCTIONS: &str = include_str!("instructions.txt");

struct Tool {
    name: String,
    raw: Box<RawValue>,
    schema: Schema,
}

struct Engine {
    server: Server,
    tools: Vec<Tool>,
}

#[derive(Deserialize)]
struct Request<'a> {
    #[serde(borrow, default)]
    id: Option<&'a RawValue>,
    #[serde(default)]
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Serialize)]
struct Reply<'a, T> {
    jsonrpc: &'static str,
    id: Option<&'a RawValue>,
    #[serde(flatten)]
    body: Body<T>,
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum Body<T> {
    Result(T),
    Error { code: i32, message: String },
}

fn toolset(tool: &str) -> &'static str {
    match tool {
        "search_my_sonarqube_projects" | "list_branches" | "list_pull_requests" => "projects",
        "search_sonar_issues_in_projects" | "change_sonar_issue_status" => "issues",
        "get_project_quality_gate_status" | "list_quality_gates" => "quality-gates",
        "get_component_measures" | "search_metrics" => "measures",
        "show_rule" => "rules",
        "search_security_hotspots" | "show_security_hotspot" | "change_security_hotspot_status" => "security-hotspots",
        "get_duplications" | "search_duplicated_files" => "duplications",
        _ => "coverage",
    }
}

impl Engine {
    /// Loads the tools `toolsets` (comma-separated; "" or "default" is all) and `read_only` leave in.
    fn new(server: Server, toolsets: &str, read_only: bool) -> serde_json::Result<Self> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Listed {
            name: String,
            #[serde(default)]
            input_schema: Schema,
            #[serde(default)]
            annotations: Map<String, Value>,
        }
        let spec = toolsets.trim();
        let all = spec.is_empty() || spec.eq_ignore_ascii_case("default");
        let mut tools = vec![];
        for raw in serde_json::from_str::<Vec<&RawValue>>(TOOLS)? {
            let t: Listed = serde_json::from_str(raw.get())?;
            let set = toolset(&t.name);
            let wanted = all || set == "projects" || spec.split(',').any(|s| s.trim() == set);
            if wanted && (!read_only || t.annotations.get("readOnlyHint") == Some(&Value::Bool(true))) {
                // One message per line: the list's own line breaks have to go.
                let raw = RawValue::from_string(serde_json::from_str::<Value>(raw.get())?.to_string())?;
                tools.push(Tool {
                    name: t.name,
                    raw,
                    schema: t.input_schema,
                });
            }
        }
        Ok(Self { server, tools })
    }

    /// Answers one line; a notification gets no answer.
    fn answer(&self, line: &[u8], out: &mut impl Write) -> io::Result<()> {
        let req: Request = match serde_json::from_slice(line) {
            Ok(req) => req,
            Err(e) => {
                return reply::<()>(
                    out,
                    None,
                    Body::Error {
                        code: -32700,
                        message: format!("Parse error: {e}"),
                    },
                );
            }
        };
        let Some(id) = req.id.filter(|id| id.get() != "null") else {
            return Ok(());
        };
        match req.method.as_str() {
            "initialize" => reply(out, Some(id), Body::Result(initialize(&req.params))),
            "ping" => reply(out, Some(id), Body::Result(json!({}))),
            "tools/list" => {
                #[derive(Serialize)]
                struct List<'a> {
                    tools: Vec<&'a RawValue>,
                }
                reply(
                    out,
                    Some(id),
                    Body::Result(List {
                        tools: self.tools.iter().map(|t| &*t.raw).collect(),
                    }),
                )
            }
            "tools/call" => self.call(out, id, req.params),
            m => reply::<()>(
                out,
                Some(id),
                Body::Error {
                    code: -32601,
                    message: format!("Method not found: {m}"),
                },
            ),
        }
    }

    fn call(&self, out: &mut impl Write, id: &RawValue, mut params: Value) -> io::Result<()> {
        let name = params["name"].as_str().unwrap_or_default().to_owned();
        let args = match params.get_mut("arguments").map(Value::take) {
            Some(Value::Object(args)) => Args(args),
            _ => Args(Map::new()),
        };
        let unknown = || Body::<()>::Error {
            code: -32601,
            message: format!("Tool not found: {name}"),
        };
        let Some(tool) = self.tools.iter().find(|t| t.name == name) else {
            return reply(out, Some(id), unknown());
        };
        let errs = tool.schema.validate(&args.0);
        let (text, is_error) = if errs.is_empty() {
            match tools::run(&name, &self.server, &args) {
                None => return reply(out, Some(id), unknown()),
                Some(Ok(text)) => (text, false),
                // The real shim refreshes the token and resends here.
                Some(Err(ToolError::Unauthorized)) => return writeln!(out, "{{\"unauthorized\":true}}"),
                Some(Err(e)) => (e.message(), true),
            }
        } else {
            (validation_error(&name, &errs), true)
        };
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
        reply(
            out,
            Some(id),
            Body::Result(Outcome {
                content: [Content { text, r#type: "text" }],
                is_error,
            }),
        )
    }
}

fn reply<T: Serialize>(out: &mut impl Write, id: Option<&RawValue>, body: Body<T>) -> io::Result<()> {
    serde_json::to_writer(&mut *out, &Reply { jsonrpc: "2.0", id, body })?;
    out.write_all(b"\n")
}

fn initialize(params: &Value) -> Value {
    let asked = params["protocolVersion"].as_str().unwrap_or_default();
    let known = ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];
    json!({
        "protocolVersion": known.iter().find(|v| **v == asked).unwrap_or(&"2025-06-18"),
        "capabilities": {"tools": {"listChanged": true}},
        "serverInfo": {"name": "sonarqube-mcp-server", "version": "1.34.0.5518+sonarless.blood-experiment"},
        "instructions": INSTRUCTIONS,
    })
}

fn main() -> io::Result<()> {
    let env = |name| std::env::var(name).unwrap_or_default();
    let url = std::env::var("SONARLESS_URL").unwrap_or_else(|_| "http://localhost:9234".into());
    let server = Server::new(&url, env("SONARLESS_TOKEN"));
    let engine = Engine::new(server, &env("SONARLESS_MCP_TOOLSETS"), env("SONARLESS_MCP_READ_ONLY") == "true")?;
    let (mut input, mut output) = (io::stdin().lock(), io::BufWriter::new(io::stdout().lock()));
    let mut line = vec![];
    while input.read_until(b'\n', &mut line)? > 0 {
        if !line.trim_ascii().is_empty() {
            engine.answer(&line, &mut output)?;
            output.flush()?;
        }
        line.clear();
    }
    Ok(())
}
