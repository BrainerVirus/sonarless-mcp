//! What the bridge adds to a remote tool call's answer: which project key it used
//! and, when the call failed on a key the remote doesn't know, the closest ones.
use super::backend::dir_name;
use super::scan_wait::named;
use super::{Backend, Message, Shim, call_params};
use crate::remote::{self, Api, Resolution};
use serde_json::{Map, Value};
use std::time::Duration;

const PROJECT_ARGS: &[&str] = &["projectKey", "projectKeys", "projects"];

impl Shim {
    /// Adds a pending note (a key picked by closest match) and hints for a failure.
    /// They go into the reply (and the log), never to stdout on their own.
    pub(super) fn remote_notes(&self, b: &Backend, req: &Message, replies: &mut [Message]) {
        for r in replies.iter_mut().filter(|r| r.answers(req)) {
            let mut texts = vec![];
            if let Some(note) = b.take_note() {
                (self.log)(&format!("sonarless-mcp: {note}"));
                texts.push(note);
            }
            if !r.failed() {
                texts.iter().for_each(|t| r.append(&format!("sonarless-mcp: {t}")));
                continue;
            }
            let (_, args) = call_params(req.params.as_deref());
            let (gone, found_again) = self.recheck_key(b, &args);
            texts.extend(gone);
            if !found_again {
                texts.extend(self.project_hint(b, &args));
            }
            // Before the raw "Error 404 on <url>": a client or an agent that
            // shortens a long error still reads why it failed.
            texts
                .iter()
                .rev()
                .for_each(|t| r.prepend(&format!("sonarless-mcp: {t}")));
        }
    }

    fn api(b: &Backend) -> Api {
        Api::within(&b.api_url, &b.current_token(), Duration::from_secs(15))
    }

    /// Handles a failed call on the key this session found for the workspace (not
    /// one the user saved): when the remote no longer has it, the key is dropped and
    /// the project resolved once more, on a fresh project list. It says what
    /// happened (none when the key still exists, was saved, or wasn't used) and
    /// whether a new default was found.
    fn recheck_key(&self, b: &Backend, args: &Map<String, Value>) -> (Option<String>, bool) {
        let nothing = (None, false);
        let (Some(p), Some(old)) = (&self.project, b.project_key()) else {
            return nothing;
        };
        if b.project_saved() || !named(args, PROJECT_ARGS).contains(&old) {
            return nothing;
        }
        let api = Self::api(b);
        // Another call may have dropped it already.
        if !matches!(api.client.has_project(&old), Ok(false)) || !b.drop_project(&old) {
            return nothing;
        }
        api.forget_projects();
        b.check_project(Some(p), true);
        let text = format!("{old:?} is no longer on server {:?}", b.name);
        let Some(key) = b.project_key() else {
            let text = format!("{text}; projectKey is no longer filled in for this workspace there.");
            return (Some(text), false);
        };
        let now = b
            .take_note()
            .unwrap_or_else(|| format!("tools now default to {key:?} there."));
        (Some(format!("{text}; {now}")), true)
    }

    /// Explains a failed call whose project key (given, or the workspace's when it
    /// wasn't defaulted) is not on the remote, naming the closest keys there; none
    /// when the key exists or can't be checked.
    fn project_hint(&self, b: &Backend, args: &Map<String, Value>) -> Option<String> {
        let mut keys = named(args, PROJECT_ARGS);
        if keys.is_empty() && b.project_key().is_none() {
            keys.extend(self.project.as_ref().map(|p| p.key.clone()));
        }
        let api = Self::api(b);
        let missing = |k: &&String| matches!(api.client.has_project(k), Ok(false));
        let key = keys.iter().take(3).find(missing)?;
        let res = Resolution {
            suggestions: api.suggest(key, &dir_name(self.project.as_ref())).ok()?,
            ..Resolution::default()
        };
        let mut text = remote::not_found(&b.name, key, &res) + ". Pass the right one as projectKey";
        if self.project.is_some() {
            text += &format!(
                "; to make it this workspace's default on {0}, the user runs `sonarless-mcp remote sync {0} --key <key>` \
                 (or sonarless_remote_sync with key)",
                b.name
            );
        }
        Some(text + ".")
    }
}
