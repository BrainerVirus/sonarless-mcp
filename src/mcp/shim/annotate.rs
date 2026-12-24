//! Tells the agent about the workspace's project, the servers it can query and
//! sonarless-mcp's own tools, in initialize and tools/list results.
use super::message::{Fields, Raw, raw};
use super::{Shim, workspace};
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};

/// Follows the `server` choices in the instructions of a workspace with remotes.
/// The skill bench's fake server sends the same text.
const REMOTES_NOTE: &str = " Use the local server by default (the current working copy); query a remote one only when \
                            the user asks about CI or remote results. Remotes can be offline (e.g. VPN not connected): \
                            if one is unreachable, do not ask; in the same reply say it is unreachable and answer with \
                            the same tool on server \"local\".";

const LOCAL_TOOLS_NOTE: &str = "\n\nsonarless-mcp also provides its own tools (sonarless_status, sonarless_doctor, \
                                sonarless_feedback_draft, sonarless_project, sonarless_scan, sonarless_remote_sync \
                                when remotes exist) to check and diagnose the setup, scan this workspace and align \
                                local rules with CI.";

/// The object under `name`, put there when it is missing.
pub fn object<'a>(parent: &'a mut Map<String, Value>, name: &str) -> &'a mut Map<String, Value> {
    let slot = parent.entry(name).or_insert_with(|| json!({}));
    if !slot.is_object() {
        *slot = json!({});
    }
    slot.as_object_mut().expect("an object was just put there")
}

impl Shim {
    /// Tells the agent which project this workspace maps to and which servers it
    /// can query.
    pub(super) fn annotate_initialize(&self, result: &RawValue) -> Raw {
        let mut note = String::new();
        if let (Some(p), Some(_)) = (&self.project, self.default_backend().project_key()) {
            note += &format!(
                "\n\nThis workspace is SonarQube project {:?} (detected from {}); tools default projectKey to it.",
                p.key, p.key_source
            );
        }
        if let Some((_, help)) = self.servers() {
            note += &format!("\n\nEvery tool takes an optional `server` argument: {help}{REMOTES_NOTE}");
        }
        if self.ask_workspace {
            note += &workspace::note();
        }
        if !(self.local)().is_empty() {
            note += LOCAL_TOOLS_NOTE;
        }
        let Ok(mut r) = serde_json::from_str::<Map<String, Value>>(result.get()) else {
            return result.to_owned();
        };
        if note.is_empty() {
            return result.to_owned();
        }
        let given = r.get("instructions").and_then(Value::as_str).unwrap_or_default();
        r.insert("instructions".into(), json!(format!("{given}{note}")));
        raw(&r)
    }

    /// The servers' names and what each is, when there are several.
    fn servers(&self) -> Option<(Vec<String>, String)> {
        let backends = self.backends();
        if backends.len() < 2 {
            return None;
        }
        let about: Vec<_> = backends.iter().map(|b| format!("{:?} = {}", b.name, b.about)).collect();
        Some((
            backends.iter().map(|b| b.name.clone()).collect(),
            about.join("; ") + ".",
        ))
    }

    /// Makes projectKey optional (the bridge fills it in), documents the default,
    /// adds the `server` argument when remotes are configured and lists the bridge's
    /// own tools. One tool is in memory as a tree at a time.
    pub(super) fn annotate_tools(&self, result: &RawValue) -> Raw {
        let project = self
            .project
            .as_ref()
            .filter(|_| self.default_backend().project_key().is_some());
        let default = match project {
            Some(p) => Some(format!(" (Defaults to this workspace's project {:?}.)", p.key)),
            None if self.ask_workspace => Some(" (Defaults to the project in `workspace`.)".into()),
            None => None,
        };
        let server = self.servers().map(|(names, help)| {
            let default = &names[0];
            json!({
                "type": "string",
                "description": format!("Which SonarQube to query (default {default:?}): {help}"),
                "enum": names,
            })
        });
        let Ok(mut fields) = serde_json::from_str::<Fields>(result.get()) else {
            return result.to_owned();
        };
        let local = (self.local)();
        if default.is_none() && server.is_none() && !self.ask_workspace && local.is_empty() {
            return result.to_owned();
        }
        let listed: Vec<&RawValue> = fields
            .get("tools")
            .and_then(|t| serde_json::from_str(t.get()).ok())
            .unwrap_or_default();
        let mut tools: Vec<Raw> = vec![];
        for tool in listed {
            let Ok(mut t) = serde_json::from_str::<Map<String, Value>>(tool.get()) else {
                tools.push(tool.to_owned());
                continue;
            };
            if let Some(Value::Object(schema)) = t.get_mut("inputSchema") {
                if let Some(default) = &default {
                    make_project_optional(schema, default);
                }
                if let Some(server) = &server {
                    object(schema, "properties").insert("server".into(), server.clone());
                }
            }
            if self.ask_workspace {
                workspace::add_arg(&mut t);
            }
            tools.push(raw(&t));
        }
        for tool in &local {
            let Some(mut t) = tool.definition.as_object().cloned() else {
                continue;
            };
            if self.ask_workspace {
                workspace::add_arg(&mut t);
            }
            tools.push(raw(&t));
        }
        let tools = raw(&tools);
        fields.0.retain(|(name, _)| name != "tools");
        fields.0.push(("tools".into(), &tools));
        raw(&fields.0.into_iter().collect::<std::collections::BTreeMap<_, _>>())
    }
}

fn make_project_optional(schema: &mut Map<String, Value>, default: &str) {
    for name in ["projectKey", "projectKeys", "projects"] {
        let Some(Value::Object(property)) = object(schema, "properties").get_mut(name) else {
            continue;
        };
        let given = property.get("description").and_then(Value::as_str).unwrap_or_default();
        property.insert("description".into(), json!(format!("{given}{default}")));
        if let Some(Value::Array(required)) = schema.get_mut("required") {
            required.retain(|r| r != name);
        }
    }
}
