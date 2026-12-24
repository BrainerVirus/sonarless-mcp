//! Agents that start a scan and query its project in the same turn (parallel tool
//! calls) read the previous analysis, then poll until it changes. A call to the
//! local server about a project being scanned waits for that scan instead.
use super::{Shim, call_params};
use crate::gofmt;
use crate::idle::procs::{self, Proc};
use serde_json::value::RawValue;
use serde_json::{Map, Value};
use std::thread;
use std::time::{Duration, Instant};

impl Shim {
    /// Waits while a scan of a project the call is about runs, and returns a note
    /// for the answer when it is still running after the wait.
    pub(super) fn wait_for_scan(&self, params: Option<&RawValue>) -> Option<String> {
        let mut keys = named(
            &call_params(params).1,
            &["projectKey", "projectKeys", "projects", "component"],
        );
        if keys.is_empty() {
            keys.extend(self.project.as_ref().map(|p| p.key.clone()));
        }
        let scanning = || -> Option<Proc> {
            let mut scans = procs::running(&self.cfg, &[procs::KIND_SCAN]).into_iter();
            scans.find(|p| keys.contains(&p.project))
        };
        let deadline = Instant::now() + self.waits.scan;
        let mut scan = scanning()?;
        while Instant::now() < deadline {
            thread::sleep(self.waits.scan_poll);
            scan = scanning()?;
        }
        let ran = scan.started.and_then(|at| at.elapsed().ok()).unwrap_or_default();
        let ran = gofmt::duration(Duration::from_secs(ran.as_secs_f64().round() as u64));
        Some(format!(
            "sonarless-mcp: a scan of {:?} (started {ran} ago) is still running, so this answer is from the previous \
             analysis. The scan returns only once its results are in: wait for it to return, then ask again, instead of \
             polling.",
            scan.project
        ))
    }
}

/// The non-empty strings in the arguments `names`, each a string or a list.
pub fn named(args: &Map<String, Value>, names: &[&str]) -> Vec<String> {
    let mut out = vec![];
    for v in names.iter().filter_map(|name| args.get(*name)) {
        let items = match v {
            Value::Array(xs) => &xs[..],
            v => std::slice::from_ref(v),
        };
        out.extend(
            items
                .iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(Into::into),
        );
    }
    out
}
