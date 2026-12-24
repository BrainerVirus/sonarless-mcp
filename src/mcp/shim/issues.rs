//! The issue search passes its projectKeys and files together as the `components`
//! of SonarQube's /api/issues/search, which answers 400 ("All components must have
//! the same qualifier, found UTS,FIL,TRK") when they mix a project (TRK), source
//! files (FIL) and test files (UTS). The bridge then searches each component on its
//! own and merges the pages.
use super::message::{Raw, raw, result_text, tool_error, tool_result};
use super::{Backend, Message, NO_ANSWER, Shim, call_params};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

pub const SEARCH_TOOL: &str = "search_sonar_issues_in_projects";

/// Caps the searches one call fans out to.
const MAX_SPLIT: usize = 50;

/// Tells the agent why the result came from several searches.
const SPLIT_NOTE: &str = "sonarless-mcp: SonarQube can't search a project, source files and test files in one query, so \
                          each was searched on its own and the results merged in the order given.";

fn strings(v: Option<&Value>) -> Vec<String> {
    let items = v.and_then(Value::as_array).into_iter().flatten();
    items
        .filter_map(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(Into::into)
        .collect()
}

/// Drops project keys that only scope the files given with them (every project has
/// a file "<project>:<path>"): with files, a project in the same query means "all
/// of it" to SonarQube and mixes qualifiers.
pub fn scope_files_only(args: &mut Map<String, Value>) -> bool {
    let files = strings(args.get("files"));
    let given = |k: &&str| !strings(args.get(*k)).is_empty();
    let Some(k) = ["projectKeys", "projects"]
        .into_iter()
        .find(given)
        .filter(|_| !files.is_empty())
    else {
        return false;
    };
    let has_file = |p: &String| {
        files
            .iter()
            .any(|f| f.strip_prefix(&**p).is_some_and(|f| f.starts_with(':')))
    };
    let scopes = strings(args.get(k)).iter().all(has_file);
    if scopes {
        args.remove(k);
    }
    scopes
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct Page {
    issues: Vec<Raw>,
    paging: Paging,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct Paging {
    page_index: i64,
    page_size: i64,
    total: i64,
}

/// Why a split search ended early.
enum Stop {
    /// The answer for the client.
    Answer(Message),
    Failed(anyhow::Error),
}

impl Shim {
    /// Forwards a tools/call; an issue search SonarQube refuses for mixing component
    /// kinds is answered by one search per component.
    pub(super) fn call_tool(&self, b: &Backend, msg: &Message) -> Result<Vec<Message>> {
        let replies = self.forward(b, msg, None)?;
        let refused = |r: &Message| {
            let Some(result) = r.result.as_deref().filter(|_| r.answers(msg) && r.error.is_none()) else {
                return false;
            };
            let (text, failed) = result_text(result);
            let mixed = [
                "must have the same qualifier",
                "requires exactly one project key or file",
            ];
            failed && mixed.iter().any(|m| text.contains(m))
        };
        if !replies.iter().any(refused) {
            return Ok(replies);
        }
        let (name, args) = call_params(msg.params.as_deref());
        let split = (name == SEARCH_TOOL).then(|| Split::new(self, b, msg, args)).flatten();
        match split.map(Split::run) {
            None => Ok(replies),
            Some(Ok(answer) | Err(Stop::Answer(answer))) => Ok(vec![answer]),
            Some(Err(Stop::Failed(e))) => Err(e),
        }
    }
}

/// One search per project and file.
struct Split<'a> {
    shim: &'a Shim,
    b: &'a Backend,
    msg: &'a Message,
    /// The call's other arguments.
    args: Map<String, Value>,
    /// Argument name and component.
    groups: Vec<(&'static str, String)>,
    /// The page size asked for, or 0.
    page_size: i64,
    /// (group, page) -> answer
    pages: BTreeMap<(usize, i64), Page>,
}

impl<'a> Split<'a> {
    /// None when there is nothing to split (one component), so the original answer stands.
    fn new(shim: &'a Shim, b: &'a Backend, msg: &'a Message, mut args: Map<String, Value>) -> Option<Self> {
        let mut groups = vec![];
        for k in ["projectKeys", "projects", "files"] {
            groups.extend(strings(args.remove(k).as_ref()).into_iter().map(|v| (k, v)));
        }
        let page_size = args.get("pageSize").and_then(Value::as_f64).unwrap_or(0.0) as i64;
        (groups.len() > 1).then(|| Self {
            shim,
            b,
            msg,
            args,
            groups,
            page_size,
            pages: BTreeMap::new(),
        })
    }

    /// The requested page of the searches' concatenation.
    fn run(mut self) -> Result<Message, Stop> {
        let count = self.groups.len();
        if count > MAX_SPLIT {
            return Err(self.fail(&format!(
                "SonarQube can't search a project, source files and test files in one query, and {count} is too many to \
                 search one by one (at most {MAX_SPLIT}): pass fewer files per call, or only projectKeys."
            )));
        }
        // First pages: each component's total, and the page size in effect.
        let mut totals = vec![];
        let mut size = self.page_size;
        for g in 0..count {
            let paging = self.page(g, 1)?.paging;
            totals.push(paging.total);
            if size == 0 {
                size = paging.page_size;
            }
        }
        if size <= 0 {
            size = 100; // SonarQube's default
        }
        let index = self
            .args
            .get("pageIndex")
            .and_then(Value::as_f64)
            .map_or(1, |n| (n as i64).max(1));
        let start = (index - 1).saturating_mul(size);
        let end = index.saturating_mul(size);
        let mut issues = vec![];
        let mut offset: i64 = 0;
        for (g, total) in totals.iter().enumerate() {
            let mut i = start.max(offset) - offset;
            let to = end.min(offset.saturating_add(*total)) - offset;
            offset = offset.saturating_add(*total);
            while i < to {
                let page = self.page(g, i / size + 1)?;
                let rest = page.issues.get((i % size) as usize..).unwrap_or_default();
                let take = rest.len().min((to - i) as usize);
                if take == 0 {
                    break; // fewer issues than the total promised (changed meanwhile)
                }
                issues.extend_from_slice(&rest[..take]);
                i += take as i64;
            }
        }
        let merged = Page {
            issues,
            paging: Paging {
                page_index: index,
                page_size: size,
                total: offset,
            },
        };
        let mut answer = self.msg.reply(tool_result(raw(&merged).get(), false));
        answer.append(SPLIT_NOTE);
        Ok(answer)
    }

    fn fail(&self, text: &str) -> Stop {
        Stop::Answer(self.msg.reply(tool_error(text)))
    }

    fn page(&mut self, g: usize, page: i64) -> Result<&Page, Stop> {
        if !self.pages.contains_key(&(g, page)) {
            let fetched = self.fetch(g, page)?;
            self.pages.insert((g, page), fetched);
        }
        Ok(&self.pages[&(g, page)])
    }

    fn fetch(&self, g: usize, page: i64) -> Result<Page, Stop> {
        let (arg, component) = &self.groups[g];
        let mut args = self.args.clone();
        args.insert((*arg).into(), json!([component]));
        args.insert("pageIndex".into(), json!(page));
        if self.page_size > 0 {
            args.insert("pageSize".into(), json!(self.page_size));
        }
        let search = Message {
            id: self.msg.id.clone(),
            method: self.msg.method.clone(),
            params: Some(raw(&json!({"name": SEARCH_TOOL, "arguments": args}))),
            ..Message::default()
        };
        let replies = self.shim.forward(self.b, &search, None).map_err(Stop::Failed)?;
        let Some(reply) = replies.into_iter().find(|r| r.answers(self.msg)) else {
            return Err(self.fail(NO_ANSWER));
        };
        let Some(result) = reply.result.as_deref().filter(|_| reply.error.is_none()) else {
            return Err(Stop::Answer(reply));
        };
        let (text, failed) = result_text(result);
        match serde_json::from_str(&text) {
            Ok(page) if !failed => Ok(page),
            _ => Err(self.fail(&format!("searching {component} on its own: {text}"))),
        }
    }
}
