//! Tells the agent about the workspace's project, the servers it can query and
//! sonarless-mcp's own tools, in initialize and tools/list results.
use super::message::{Fields, Raw, raw};
use super::{Shim, workspace};
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};

// What every agent reads at the start of a session, most important first: clients cut
// long instructions (Claude Code after 4,096 characters, 2,048 before v2.1.296). The
// skill bench's fake server sends the same texts (a test in bench/ compares them).

const LEAD: &str = "SonarQube issues, security hotspots, coverage, duplications, measures and quality gates, through \
                    sonarless-mcp. These are tools, not shell commands: call them directly. No terminal command lists \
                    issues, hotspots or a remote server's results.";

/// Follows the `server` choices in the instructions of a workspace with remotes.
const REMOTES_NOTE: &str = " Use the local server by default (the current working copy); query a remote one only when \
                            the user asks about CI or remote results. Remotes can be offline (e.g. VPN not connected): \
                            if one is unreachable, do not ask; in the same reply say it is unreachable and answer with \
                            the same tool on server \"local\".";

const SCAN_NOTE: &str = "\n\nThe local server knows the code as last scanned: after changes run sonarless_scan (1-5 \
                         minutes; the results are ready when it returns, so never poll). If a tool fails or the setup \
                         seems broken, call sonarless_doctor.";

const SYNC_NOTE: &str = " To see whether code will pass a remote's quality gate, run sonarless_remote_sync, then \
                         sonarless_scan.";

const TOKEN_NOTE: &str = "\n\nNever put a SonarQube token in a command, a file or an answer, even when the user pastes \
                          one, and never run `sonarless-mcp remote add` yourself. To add a remote, give the user \
                          `sonarless-mcp remote add <name> --url <url>` to run in their own terminal; it asks for the \
                          token.";

const TERMINAL_NOTE: &str = "\n\nFor the terminal, correct as written: `sonarless-mcp stop` frees SonarQube's memory \
                             (never stop its containers with docker), `sonarless-mcp upgrade --check` looks for a newer \
                             sonarless-mcp, `sonarless-mcp skill list` shows which installed copies of its agent skill \
                             are out of date. When the user names a command, run that one.";

/// The tools Claude Code loads at the start of a session; it finds the others with a
/// search first, after which small models often type a tool's name into the shell.
/// Each costs context in every session, so only what most tasks begin with.
const UPFRONT: [&str; 3] = [
    "sonarless_scan",
    "sonarless_remote_sync",
    "search_sonar_issues_in_projects",
];

/// The part of SonarQube's own instructions that tells the agent to look for the
/// project key in the project's files.
const KEY_SECTION: &str = "## Project Key Resolution";

/// What sonarqube-mcp says of hotspots when the server it asks turned them into
/// issues. The texts come from the default server.
const HOTSPOTS_MOVED: &str = "Security Hotspots are being migrated to issues";

/// Goes with it when there are other servers, which may be older.
fn only_of(server: &str) -> String {
    format!(
        " This is about server {server:?}: on another one try the hotspot tools first, their answers say if it applies \
         there."
    )
}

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
        let mut fills_key = self.ask_workspace;
        if let (Some(p), Some(_)) = (&self.project, self.default_backend().project_key()) {
            fills_key = true;
            note += &format!(
                "\n\nThis workspace is SonarQube project {:?} (detected from {}); tools default projectKey to it, so there is nothing to look up first.",
                p.key, p.key_source
            );
        }
        if self.ask_workspace {
            note += &workspace::note();
        }
        if let Some((_, help)) = self.servers() {
            note += &format!("\n\nTools that read SonarQube take an optional `server` argument: {help}{REMOTES_NOTE}");
        }
        let local = (self.local)();
        if !local.is_empty() {
            note += SCAN_NOTE;
            if local.iter().any(|t| t.definition["name"] == "sonarless_remote_sync") {
                note += SYNC_NOTE;
            }
            note += TOKEN_NOTE;
            note += TERMINAL_NOTE;
        }
        let Ok(mut r) = serde_json::from_str::<Map<String, Value>>(result.get()) else {
            return result.to_owned();
        };
        if note.is_empty() {
            return result.to_owned();
        }
        let given = r.get("instructions").and_then(Value::as_str).unwrap_or_default();
        let given = if fills_key {
            without_section(given, KEY_SECTION)
        } else {
            given.to_owned()
        };
        let mut text = format!("{LEAD}{note}\n\n{given}").trim_end().to_owned();
        if given.contains(HOTSPOTS_MOVED)
            && let Some((names, _)) = self.servers()
        {
            text += &only_of(&names[0]);
        }
        r.insert("instructions".into(), json!(text));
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
            let argument = json!({
                "type": "string",
                "description": format!("Which SonarQube to query (default {default:?}): {help}"),
                "enum": names,
            });
            (argument, only_of(default))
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
                if let Some((argument, _)) = &server {
                    object(schema, "properties").insert("server".into(), argument.clone());
                }
            }
            if let (Some((_, only)), Some(Value::String(about))) = (&server, t.get_mut("description"))
                && about.contains(HOTSPOTS_MOVED)
            {
                about.push_str(only);
            }
            if self.ask_workspace {
                workspace::add_arg(&mut t);
            }
            load_upfront(&mut t);
            tools.push(raw(&t));
        }
        for tool in &local {
            let Some(mut t) = tool.definition.as_object().cloned() else {
                continue;
            };
            if self.ask_workspace {
                workspace::add_arg(&mut t);
            }
            load_upfront(&mut t);
            tools.push(raw(&t));
        }
        let tools = raw(&tools);
        fields.0.retain(|(name, _)| name != "tools");
        fields.0.push(("tools".into(), &tools));
        raw(&fields.0.into_iter().collect::<std::collections::BTreeMap<_, _>>())
    }
}

fn load_upfront(tool: &mut Map<String, Value>) {
    if UPFRONT.iter().any(|name| tool.get("name").is_some_and(|n| n == name)) {
        object(tool, "_meta").insert("anthropic/alwaysLoad".into(), json!(true));
    }
}

/// An initialize result whose instructions start with `text`.
pub fn instruct_first(result: &RawValue, text: &str) -> Raw {
    let mut r: Map<String, Value> = serde_json::from_str(result.get()).unwrap_or_default();
    let given = r.get("instructions").and_then(Value::as_str).unwrap_or_default();
    r.insert("instructions".into(), json!(format!("{text}\n\n{given}").trim_end()));
    raw(&r)
}

/// Markdown text without the section under `heading`.
fn without_section(text: &str, heading: &str) -> String {
    let Some((before, section)) = text.split_once(heading) else {
        return text.to_owned();
    };
    // It ends at the next one, or at a note about the whole server.
    let next = ["\n## ", "\nNote: "]
        .iter()
        .filter_map(|start| section.find(start))
        .min();
    let after = next.map_or("", |next| &section[next + 1..]);
    format!("{before}{after}")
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
