//! The SonarQube MCP tools reject any argument their inputSchema doesn't declare,
//! and any value of the wrong JSON type, with a validator message agents misread.
//! Agents keep sending the same few shapes: an older or Web API name (`projects`,
//! `sinceLeakPeriod`, `ps`), an array as a JSON-encoded or comma-separated string,
//! a boolean or number as a string. The bridge rewrites those against the tool's
//! own schema before either engine sees the call; a call the schema already accepts
//! is forwarded unchanged.
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{Map, Number, Value, json};
use std::collections::BTreeMap;

/// The part of a tool's inputSchema the normalizer reads.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Schema {
    properties: BTreeMap<String, Property>,
    additional_properties: Option<bool>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Property {
    r#type: String,
    r#enum: Vec<String>,
    items: Option<Box<Property>>,
}

/// A tool in a tools/list result, its schema unread.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Listed<'a> {
    #[serde(default)]
    name: String,
    #[serde(borrow)]
    input_schema: Option<&'a RawValue>,
    #[serde(default)]
    annotations: Option<Annotations>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Annotations {
    #[serde(default)]
    read_only_hint: bool,
}

fn find<'a>(list: &'a RawValue, tool: &str) -> Option<Listed<'a>> {
    #[derive(Deserialize)]
    struct List<'a> {
        #[serde(borrow)]
        tools: Vec<Listed<'a>>,
    }
    let list: List = serde_json::from_str(list.get()).ok()?;
    list.tools.into_iter().find(|t| t.name == tool)
}

/// Whether a tools/list result has the tool.
pub fn lists(list: &RawValue, tool: &str) -> bool {
    find(list, tool).is_some()
}

/// Whether a tools/list result marks the tool read-only.
pub fn read_only(list: &RawValue, tool: &str) -> bool {
    find(list, tool)
        .and_then(|t| t.annotations)
        .is_some_and(|a| a.read_only_hint)
}

/// For each name a tool may declare, other names agents send for it: older MCP
/// server names, SonarQube Web API names and near misses. An alias is used only
/// when the tool doesn't declare it and declares the name it stands for. Sorted:
/// the first declared name wins.
const ALIASES: &[(&str, &[&str])] = &[
    ("branch", &["branchName"]),
    ("files", &["fileKeys", "file", "fileKey"]),
    ("hotspotKey", &["hotspotKeys", "hotspot"]),
    ("hotspotKeys", &["hotspotKey", "hotspots", "hotspot"]),
    (
        "impactSoftwareQualities",
        &[
            "impactSoftwareQuality",
            "softwareQualities",
            "softwareQuality",
            "qualities",
        ],
    ),
    (
        "inNewCodePeriod",
        &["sinceLeakPeriod", "newCode", "onlyNewCode", "inNewCode"],
    ),
    ("issueKey", &["issueKeys", "issues", "issue"]),
    ("issueStatuses", &["issueStatus", "statuses", "status"]),
    ("metricKeys", &["metricKey", "metrics", "metric"]),
    ("pageIndex", &["page", "p"]),
    ("pageSize", &["ps", "limit", "size"]),
    (
        "projectKey",
        &["projectKeys", "projects", "project", "component", "componentKey"],
    ),
    (
        "projectKeys",
        &["projects", "projectKey", "project", "componentKeys", "components"],
    ),
    (
        "projects",
        &["projectKeys", "projectKey", "project", "componentKeys", "components"],
    ),
    ("pullRequest", &["pullRequestKey", "pullRequestId", "pr"]),
    ("q", &["query", "search"]),
    ("severities", &["severity", "impactSeverities", "impactSeverity"]),
    (
        "sinceLeakPeriod",
        &["inNewCodePeriod", "newCode", "onlyNewCode", "inNewCode"],
    ),
    ("tags", &["tag"]),
];

/// Aliases for one tool only, where a name means something different elsewhere
/// (`key` is a rule, an issue or a file).
fn tool_alias(tool: &str, name: &str) -> Option<&'static str> {
    Some(match (tool, name) {
        ("show_rule", "rule" | "ruleKey") => "key",
        ("change_sonar_issue_status", "issue" | "issueKey") => "key",
        ("change_sonar_issue_status", "transition") => "status",
        ("get_file_coverage_details" | "get_duplications", "component" | "componentKey" | "file" | "fileKey") => "key",
        _ => return None,
    })
}

/// Legacy arguments that narrow a search; on a tool with no equivalent they are
/// dropped with a note rather than failing the call.
const DROPPABLE: &[&str] = &[
    "sinceLeakPeriod",
    "inNewCodePeriod",
    "newCode",
    "onlyNewCode",
    "inNewCode",
];

impl Schema {
    /// A tool's schema from a tools/list result.
    pub fn of(list: &RawValue, tool: &str) -> Option<Self> {
        match find(list, tool)?.input_schema {
            Some(schema) => serde_json::from_str(schema.get()).ok(),
            None => Some(Self::default()),
        }
    }

    pub fn has(&self, name: &str) -> bool {
        self.properties.contains_key(name)
    }

    /// The declared name an undeclared argument stands for.
    fn target(&self, tool: &str, name: &str) -> Option<&'static str> {
        let alias = |(to, names): &&(&'static str, &[&str])| self.has(to) && names.contains(&name);
        tool_alias(tool, name)
            .filter(|to| self.has(to))
            .or_else(|| ALIASES.iter().find(alias).map(|(to, _)| *to))
    }

    /// Rewrites `args` to the schema. It returns whether anything changed and adds
    /// notes to show the agent with the result; an error is a call the agent has to
    /// fix.
    pub fn normalize(
        &self,
        tool: &str,
        args: &mut Map<String, Value>,
        notes: &mut Vec<String>,
    ) -> Result<bool, String> {
        let mut changed = false;
        let mut undeclared: Vec<String> = args.keys().filter(|k| !self.has(k)).cloned().collect();
        undeclared.sort();
        let mut unknown = vec![];
        for k in undeclared {
            if let Some(to) = self.target(tool, &k) {
                let value = args.remove(&k).unwrap_or_default();
                if args.contains_key(to) {
                    notes.push(format!("ignored {k:?}: {to:?} is the same argument and was given too."));
                } else {
                    args.insert(to.into(), value);
                    notes.push(format!("read {k:?} as {to:?}; {tool} takes {to:?}."));
                }
                changed = true;
            } else if self.additional_properties != Some(false) {
                // The server accepts arguments it doesn't declare: pass it on.
            } else if DROPPABLE.contains(&&*k) {
                args.remove(&k);
                notes.push(format!("ignored {k:?}: {tool} has no new-code filter."));
                changed = true;
            } else {
                unknown.push(format!("{k:?}"));
            }
        }
        if !unknown.is_empty() {
            let known: Vec<_> = self.properties.keys().map(String::as_str).collect();
            return Err(format!(
                "{tool} has no argument {}. Its arguments are: {}.",
                unknown.join(", "),
                known.join(", ")
            ));
        }
        for (k, v) in args.iter_mut() {
            if let Some(fixed) = self.properties.get(k).and_then(|p| p.coerce(v)) {
                *v = fixed;
                changed = true;
            }
        }
        Ok(changed)
    }
}

impl Property {
    /// Converts a value of the wrong JSON type to the property's type when the
    /// intent is unambiguous; none when it stays as it is.
    fn coerce(&self, v: &Value) -> Option<Value> {
        match (&*self.r#type, v) {
            ("array", _) => self.coerce_list(v),
            ("string", Value::Array(xs)) => match &xs[..] {
                [Value::String(s)] => Some(json!(self.enum_or(s))),
                _ => None,
            },
            ("string", Value::String(s)) => match singleton(s) {
                Some(one) => Some(json!(self.enum_or(&one))),
                None => self.enum_case(s).map(|e| json!(e)),
            },
            ("string", Value::Number(n)) => Some(json!(n.to_string())),
            ("boolean", Value::String(s)) => s.trim().to_lowercase().parse().ok().map(Value::Bool),
            ("number" | "integer", Value::String(s)) => s.trim().parse().ok().map(|n: Number| Value::Number(n)),
            _ => None,
        }
    }

    fn coerce_list(&self, v: &Value) -> Option<Value> {
        let (mut items, mut changed) = match v {
            Value::Array(xs) => (xs.clone(), false),
            Value::String(s) => (split_list(s), true),
            Value::Number(_) | Value::Bool(_) => (vec![v.clone()], true),
            _ => return None,
        };
        for item in &mut items {
            let fixed = item.as_str().and_then(|s| self.items.as_ref()?.enum_case(s));
            if let Some(fixed) = fixed.map(|e| json!(e)) {
                *item = fixed;
                changed = true;
            }
        }
        changed.then_some(Value::Array(items))
    }

    /// The enum value `s` is ignoring case, when it isn't one already.
    fn enum_case(&self, s: &str) -> Option<&str> {
        if self.r#enum.iter().any(|e| e == s) {
            return None;
        }
        let same = |e: &&String| e.eq_ignore_ascii_case(s.trim());
        self.r#enum.iter().find(same).map(String::as_str)
    }

    fn enum_or<'a>(&'a self, s: &'a str) -> &'a str {
        self.enum_case(s).unwrap_or(s)
    }
}

/// Reads an array sent as a string: a JSON array, else a comma list.
fn split_list(s: &str) -> Vec<Value> {
    let s = s.trim();
    if s.starts_with('[')
        && let Ok(items) = serde_json::from_str(s)
    {
        return items;
    }
    s.split(',')
        .map(|part| part.trim().trim_matches(['"', '\'']))
        .filter(|part| !part.is_empty())
        .map(|part| json!(part))
        .collect()
}

/// Unwraps a JSON array of one string sent as a string.
fn singleton(s: &str) -> Option<String> {
    let s = s.trim();
    if !s.starts_with('[') {
        return None;
    }
    let [one]: [String; 1] = serde_json::from_str(s).ok()?;
    Some(one)
}
