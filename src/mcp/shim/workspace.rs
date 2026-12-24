//! The tool argument a client without a workspace header names its project
//! directory with. MCP deprecates roots (2026-07-28) in favour of passing
//! directories as tool parameters, and VS Code's Copilot harness and Grok Build's
//! terminal UI cannot put the workspace in a header.
use super::Message;
use super::annotate::object;
use super::message::raw;
use serde_json::{Map, Value, json};

pub const WORKSPACE_ARG: &str = "workspace";

const HELP: &str = "Absolute path of the project directory you are working in. sonarless-mcp uses its SonarQube \
                    project (projectKey defaults to it) and scans it. Pass it on every call.";

/// Follows the error of a call that named no project.
pub const REMINDER: &str = "this call named no project: pass `workspace`, the absolute path of the project directory \
                            you are working in, and projectKey defaults to its project.";

/// Tells such a client to pass the argument.
pub fn note() -> String {
    format!(
        "\n\nThis connection did not say which project it is working in: pass `{WORKSPACE_ARG}` (the absolute path of \
         the project directory) on every tool call, and the tools default projectKey to that project's SonarQube key."
    )
}

/// Removes the workspace a tools/call names from its arguments (servers reject
/// arguments they don't know) and returns it.
pub fn take_workspace_arg(m: &mut Message) -> Option<String> {
    if m.method != "tools/call" {
        return None;
    }
    let mut params: Map<String, Value> = serde_json::from_str(m.params.as_ref()?.get()).ok()?;
    let ws = params.get_mut("arguments")?.as_object_mut()?.remove(WORKSPACE_ARG)?;
    m.params = Some(raw(&params));
    Some(ws.as_str().unwrap_or_default().trim().into())
}

/// Adds the argument to a listed tool.
pub fn add_arg(tool: &mut Map<String, Value>) {
    let schema = tool.entry("inputSchema").or_insert_with(|| json!({"type": "object"}));
    if let Value::Object(schema) = schema {
        object(schema, "properties").insert(WORKSPACE_ARG.into(), json!({"type": "string", "description": HELP}));
    }
}
