//! Picks the backend of a tools/call and fills in that backend's defaults.
use super::message::{Message, Raw, raw};
use super::{Backend, Shim, args, cache, issues, lock};
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Bounds the tools/list a call fetches when its schema is unknown.
const SCHEMA_WAIT: Duration = Duration::from_secs(10);

pub struct Routed {
    pub backend: Arc<Backend>,
    pub params: Option<Raw>,
    /// For the agent, with the result.
    pub notes: Vec<String>,
}

/// Why a call isn't sent.
#[derive(Debug, PartialEq)]
pub enum Refusal {
    /// The agent sees a failed tool call: it can recover, e.g. by using the local server.
    Tool(String),
    /// A JSON-RPC error.
    Protocol(String),
}

impl Shim {
    /// Picks the backend for a tools/call (its `server` argument, default local),
    /// boots it if needed, and fills in that backend's defaults.
    pub(super) fn route(&self, params: Option<Raw>) -> Result<Routed, Refusal> {
        let (tool, args) = super::call_params(params.as_deref());
        let backends = self.backends();
        let name = args.get("server").and_then(Value::as_str).unwrap_or_default();
        let b = if name.is_empty() {
            &backends[0]
        } else {
            backends.iter().find(|b| b.name == name).ok_or_else(|| {
                let known: Vec<_> = backends.iter().map(|b| &*b.name).collect();
                Refusal::Protocol(format!("unknown server {name:?} (known: {})", known.join(", ")))
            })?
        };
        if b.remote
            && let Err(e) = b.reachable()
        {
            b.not_ready(); // boot again (container, project check) once it is back
            return Err(Refusal::Tool(e));
        }
        if !b.ready() {
            b.boot(self.project.as_ref())
                .map_err(|e| Refusal::Tool(format!("{e:#}")))?;
            self.after_boot();
        }
        b.check_project(self.project.as_ref(), false);
        self.ensure_schema(b, &tool);
        let (params, notes) = self.fill_defaults(b, params).map_err(Refusal::Tool)?;
        Ok(Routed {
            backend: b.clone(),
            params,
            notes,
        })
    }

    /// Makes sure the cached tools/list has the tool's schema, which `fill_defaults`
    /// reads to know where the project goes. A call sent right after initialize
    /// (before the client's tools/list was answered, or with no tools/list at all)
    /// would otherwise go out without the project default. A tool still unknown
    /// after a fresh list is not fetched again for a minute.
    fn ensure_schema(&self, b: &Backend, tool: &str) {
        let known = || cache::get(&self.cfg, "tools/list").map(|list| args::lists(&list, tool));
        if tool.is_empty() || known() == Some(true) {
            return;
        }
        // Held during the fetch: calls with unknown schemas share one tools/list.
        let mut fetched = lock(&self.schemas_at);
        let lately = fetched.is_some_and(|at| at.elapsed() < Duration::from_secs(60));
        match known() {
            Some(true) => return,
            Some(false) if lately => return,
            _ => {}
        }
        let list = Message {
            id: Some(raw(&"sonarless-schemas")),
            method: "tools/list".into(),
            ..Message::default()
        };
        let replies = self.forward(b, &list, Some(SCHEMA_WAIT)).unwrap_or_default();
        for r in replies.into_iter().filter(|r| r.answers(&list) && r.error.is_none()) {
            if let Some(result) = r.result {
                cache::put(&self.cfg, "tools/list", result);
                *fetched = Some(Instant::now());
            }
        }
    }

    /// Removes the bridge's `server` argument, normalizes the arguments to the
    /// tool's schema and fills in the backend's defaults the agent didn't give: the
    /// workspace's project (only where it exists on that server) and the backend's
    /// branch. A call that needs none of that is returned byte for byte; the notes
    /// go to the agent with the result, and an error fails the call before it is
    /// sent.
    pub(super) fn fill_defaults(&self, b: &Backend, params: Option<Raw>) -> Result<(Option<Raw>, Vec<String>), String> {
        let Some(Ok(mut call)) = params
            .as_deref()
            .map(|p| serde_json::from_str::<Map<String, Value>>(p.get()))
        else {
            return Ok((params, vec![]));
        };
        let mut args = match call.get_mut("arguments").map(Value::take) {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(args)) => args,
            Some(_) => return Ok((params, vec![])),
        };
        let name = call.get("name").and_then(Value::as_str).unwrap_or_default();
        let mut changed = args.remove("server").is_some();
        let schema = cache::get(&self.cfg, "tools/list").and_then(|list| args::Schema::of(&list, name));
        let mut notes = vec![];
        if let Some(schema) = &schema {
            changed |= schema.normalize(name, &mut args, &mut notes)?;
        }
        if name == issues::SEARCH_TOOL {
            changed |= issues::scope_files_only(&mut args);
        }
        let empty = |args: &Map<String, Value>, k: &str| match args.get(k) {
            None | Some(Value::Null) => true,
            Some(Value::String(s)) => s.is_empty(),
            Some(Value::Array(xs)) => xs.is_empty(),
            Some(_) => false,
        };
        let missing = |args: &Map<_, _>, k: &str| schema.as_ref().is_some_and(|s| s.has(k)) && empty(args, k);
        if let Some(key) = b.project_key().filter(|_| self.project.is_some()) {
            let default = if missing(&args, "projectKey") {
                Some(("projectKey", json!(key)))
            } else if !empty(&args, "files") {
                None // files already name their project; adding it would mix qualifiers
            } else {
                let list = ["projectKeys", "projects"].into_iter().find(|k| missing(&args, k));
                list.map(|k| (k, json!([key])))
            };
            if let Some((k, v)) = default {
                args.insert(k.into(), v);
                changed = true;
            }
        }
        if !b.branch.is_empty() && missing(&args, "branch") {
            args.insert("branch".into(), json!(b.branch));
            changed = true;
        }
        if !changed {
            return Ok((params, notes));
        }
        call.insert("arguments".into(), Value::Object(args));
        Ok((Some(raw(&call)), notes))
    }
}
