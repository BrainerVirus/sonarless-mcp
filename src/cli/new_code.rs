//! What "new code" means for a project on a server, for the agent tools
//! sonarless_new_code and sonarless_scan.
#![allow(dead_code)] // called by agent_tools (the gateway slice)
use super::Env;
use crate::config::Config;
use crate::remote::{self, LOCAL};
use crate::sonar::Client;
use anyhow::Result;
use serde::Deserialize;
use std::fmt::Write;

/// How many of the latest analyses sonarless_new_code lists.
const MAX_ANALYSES: &str = "10";

/// The projectVersion SonarQube records when a scan sets none.
const NO_VERSION: &str = "not provided";

/// A project's new code on one server: the setting in force, the baseline it
/// resolves to and the latest analyses, whose versions explain a PREVIOUS_VERSION
/// baseline.
#[derive(Debug, Default)]
pub struct NewCode {
    definition: Definition,
    baseline_date: String,
    analyses: Vec<Analysis>,
    total: usize,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Definition {
    r#type: String,
    value: String,
    inherited: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Analysis {
    date: String,
    project_version: String,
    events: Vec<Event>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Event {
    category: String,
    name: String,
}

/// Reads the new code of `key` (on `branch`, "" for the main one). None: the
/// server doesn't know the key, for which api/new_code_periods/show would answer
/// the server's default.
pub fn read<'a>(c: &Client, key: &'a str, branch: &'a str) -> Result<Option<NewCode>> {
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Measures {
        period: Option<Period>,
        periods: Vec<Period>,
    }
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Period {
        date: String,
    }
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct History {
        paging: Paging,
        analyses: Vec<Analysis>,
    }
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Paging {
        total: usize,
    }
    if !c.has_project(key)? {
        return Ok(None);
    }
    let on_branch = |mut params: Vec<(&'a str, &'a str)>| {
        if !branch.is_empty() {
            params.push(("branch", branch));
        }
        params
    };
    let definition = c.get("/api/new_code_periods/show", &on_branch(vec![("project", key)]))?;
    // The baseline date; absent before the first analysis.
    let params = on_branch(vec![
        ("component", key),
        ("metricKeys", "new_lines"),
        ("additionalFields", "period"),
    ]);
    let measures: Measures = c.get("/api/measures/component", &params).unwrap_or_default();
    let baseline = measures.period.or_else(|| measures.periods.into_iter().next());
    let params = on_branch(vec![("project", key), ("ps", MAX_ANALYSES)]);
    let history: History = c.get("/api/project_analyses/search", &params)?;
    Ok(Some(NewCode {
        definition,
        baseline_date: baseline.unwrap_or_default().date,
        analyses: history.analyses,
        total: history.paging.total,
    }))
}

impl NewCode {
    /// A PREVIOUS_VERSION new code that never moves: no listed analysis set
    /// sonar.projectVersion, so new code is everything since the baseline (the
    /// first analysis), however old.
    fn unversioned(&self) -> bool {
        self.definition.r#type == "PREVIOUS_VERSION"
            && !self.analyses.is_empty()
            && self
                .analyses
                .iter()
                .all(|a| ["", NO_VERSION].contains(&a.project_version.as_str()))
    }

    fn definition(&self) -> String {
        let Definition {
            r#type,
            value,
            inherited,
        } = &self.definition;
        let mut s = r#type.clone();
        if !value.is_empty() {
            s += &format!(" {value}");
        }
        if *inherited {
            s += " (inherited from the server's default)";
        }
        s
    }

    /// Explains an unversioned baseline.
    fn warning(&self) -> Option<String> {
        if !self.unversioned() {
            return None;
        }
        let mut since = "the first analysis".to_owned();
        if !self.baseline_date.is_empty() {
            since += &format!(" ({})", self.baseline_date);
        }
        let listed = self.analyses.len();
        let which = if self.total > listed {
            format!("None of the latest {listed} analyses sets")
        } else {
            "No analysis sets".into()
        };
        Some(format!(
            "{which} sonar.projectVersion (all {NO_VERSION:?}), so under PREVIOUS_VERSION new code is everything \
             since {since}. New-code measures (new_coverage, new_duplicated_lines_density, the gate's conditions on \
             new code) then cover only the work since then; check the overall ones (coverage, \
             duplicated_lines_density) before planning against them. To move the baseline, set sonar.projectVersion \
             when scanning, or copy CI's definition with sonarless_remote_sync."
        ))
    }

    fn text(&self, server: &str, key: &str, branch: &str) -> String {
        let branch = if branch.is_empty() { "main branch" } else { branch };
        let since = if self.baseline_date.is_empty() {
            "no baseline yet (not analyzed)"
        } else {
            &self.baseline_date
        };
        let mut b = format!(
            "new code of {key} on server {server:?} ({branch})\ndefinition: {}\nmeasured since: {since}\n\
             analyses: {} in total{}\n",
            self.definition(),
            self.total,
            if self.analyses.is_empty() {
                ""
            } else {
                ", newest first:"
            }
        );
        for a in &self.analyses {
            let _ = write!(b, "  {} version {:?}", a.date, a.project_version);
            if !a.events.is_empty() {
                let events: Vec<_> = a.events.iter().map(|e| format!("{} {}", e.category, e.name)).collect();
                let _ = write!(b, " events: {}", events.join("; "));
            }
            b.push('\n');
        }
        if let Some(w) = self.warning() {
            let _ = writeln!(b, "warning: {w}");
        }
        b
    }
}

/// The new-code line of sonarless_scan's reply, if it can be read.
pub fn scan_line(c: &Client, key: &str) -> Option<String> {
    let n = read(c, key, "").ok()??;
    let mut s = format!("New code: {}", n.definition());
    if !n.baseline_date.is_empty() {
        s += &format!(", measured since {}", n.baseline_date);
    }
    if let Some(w) = n.warning() {
        s += &format!(".\n{w}");
    }
    Some(s)
}

/// What sonarless_new_code was asked; empty means the default.
#[derive(Clone, Copy, Default)]
pub struct Query<'a> {
    pub server: &'a str,
    pub key: &'a str,
    pub branch: &'a str,
}

/// What this needs of the remote module.
pub struct Remotes {
    /// The remote's stored token.
    pub token: fn(&Config, name: &str) -> Result<String>,
    /// Says that a remote doesn't know a key, naming the closest ones there. `dir`
    /// is the project directory's name, a second hint.
    pub not_found: fn(&Client, name: &str, key: &str, dir: &str) -> String,
}

/// The answer of sonarless_new_code; an error is the text of a failed call.
pub fn answer(e: &Env, query: Query, remotes: &Remotes) -> Result<String, String> {
    let Query {
        server,
        mut key,
        mut branch,
    } = query;
    if server.is_empty() || server == LOCAL {
        if key.is_empty() {
            key = &e.project.key;
        }
        e.server
            .ensure()
            .map_err(|err| format!("Local SonarQube didn't start: {err:#}"))?;
        return match read(&e.server.admin(), key, branch) {
            Ok(Some(n)) => Ok(n.text(LOCAL, key, branch)),
            Ok(None) => Err(format!(
                "project {key:?} is not on the local server yet; run sonarless_scan first."
            )),
            Err(err) => Err(format!("Reading the new code failed: {err:#}")),
        };
    }
    let known = remote::load(&e.cfg).unwrap_or_default();
    let Some(r) = known.iter().find(|r| r.name == server) else {
        return Err(format!("No server {server:?}: use \"local\" or a remote's name."));
    };
    let token = (remotes.token)(&e.cfg, &r.name).map_err(|err| format!("{err:#}"))?;
    if key.is_empty() {
        let mapped = r.projects.get(&e.project.key).filter(|k| !k.is_empty());
        key = mapped.unwrap_or(&e.project.key);
    }
    if branch.is_empty() {
        branch = &r.branch;
    }
    let c = Client::with_token(&r.url, &token);
    match read(&c, key, branch) {
        Ok(Some(n)) => Ok(n.text(&r.name, key, branch)),
        Ok(None) => {
            let root = e.project.root.to_string_lossy();
            let dir = root.rsplit(['/', '\\']).next().unwrap_or_default();
            let missing = (remotes.not_found)(&c, &r.name, key, dir);
            Err(format!("{missing}. Pass the right one as projectKey."))
        }
        Err(err) => Err(format!("Reading the new code on {} failed: {err:#}", r.name)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::scan::tests::serve;
    use std::sync::{Arc, Mutex};

    const INHERITED: &str = r#"{"projectKey":"billing","type":"PREVIOUS_VERSION","inherited":true}"#;

    /// A SonarQube that knows project "billing", with this new-code definition and
    /// these analysis versions (newest first), and the requests it got.
    fn sonar(definition: &'static str, versions: &'static [&'static str]) -> (Client, Arc<Mutex<Vec<String>>>) {
        let asked = Arc::new(Mutex::new(vec![]));
        let seen = asked.clone();
        let port = serve(Box::new(move |url| {
            seen.lock().unwrap().push(url.to_owned());
            if !url.contains("=billing") {
                return (404, r#"{"errors":[{"msg":"not found"}]}"#.into());
            }
            let body = match url.split('?').next().unwrap() {
                "/api/components/show" => "{}".into(),
                "/api/new_code_periods/show" => definition.into(),
                "/api/measures/component" if url.contains("additionalFields=period") => {
                    r#"{"component":{"measures":[]},"period":{"index":1,"date":"2026-12-09T18:31:15+0000"}}"#.into()
                }
                "/api/project_analyses/search" => {
                    let analyses: Vec<_> = versions
                        .iter()
                        .map(|v| {
                            format!(
                                r#"{{"date":"2026-12-19T10:00:00+0000","projectVersion":"{v}","events":[{{"category":"VERSION","name":"{v}"}}]}}"#
                            )
                        })
                        .collect();
                    format!(
                        r#"{{"paging":{{"total":{}}},"analyses":[{}]}}"#,
                        versions.len(),
                        analyses.join(",")
                    )
                }
                _ => return (404, String::new()),
            };
            (200, body)
        }));
        (Client::with_token(&format!("http://127.0.0.1:{port}"), "t"), asked)
    }

    fn text(definition: &'static str, versions: &'static [&'static str]) -> String {
        let (c, _) = sonar(definition, versions);
        read(&c, "billing", "").unwrap().unwrap().text("local", "billing", "")
    }

    #[test]
    fn a_baseline_that_never_moves_is_explained() {
        let got = text(INHERITED, &[NO_VERSION, NO_VERSION]);
        let start = "new code of billing on server \"local\" (main branch)\n\
             definition: PREVIOUS_VERSION (inherited from the server's default)\n\
             measured since: 2026-12-09T18:31:15+0000\n\
             analyses: 2 in total, newest first:\n  \
             2026-12-19T10:00:00+0000 version \"not provided\" events: VERSION not provided\n";
        assert!(got.starts_with(start), "{got}");
        assert!(got.contains("\nwarning: No analysis sets sonar.projectVersion (all \"not provided\")"));
        assert!(got.contains("everything since the first analysis (2026-12-09T18:31:15+0000)."));
    }

    #[test]
    fn versions_or_another_definition_give_no_warning() {
        assert!(!text(INHERITED, &["1.2.0", NO_VERSION]).contains("warning"));
        let days = text(
            r#"{"type":"NUMBER_OF_DAYS","value":"30","inherited":false}"#,
            &[NO_VERSION],
        );
        assert!(days.contains("definition: NUMBER_OF_DAYS 30\n") && !days.contains("warning"));
    }

    #[test]
    fn the_warning_speaks_only_of_the_listed_analyses() {
        let mut n = NewCode {
            total: 25,
            analyses: vec![Analysis::default(), Analysis::default()],
            ..NewCode::default()
        };
        n.definition.r#type = "PREVIOUS_VERSION".into();
        assert!(n.warning().unwrap().starts_with("None of the latest 2 analyses sets "));
    }

    #[test]
    fn a_scan_says_where_new_code_starts() {
        let (c, _) = sonar(INHERITED, &[NO_VERSION]);
        let line = scan_line(&c, "billing").unwrap();
        let start = "New code: PREVIOUS_VERSION (inherited from the server's default), measured since \
             2026-12-09T18:31:15+0000.\nNo analysis sets";
        assert!(line.starts_with(start), "{line}");
        assert_eq!(scan_line(&c, "nope"), None);
    }

    #[test]
    fn an_unknown_key_is_not_given_the_servers_default() {
        let (c, asked) = sonar(INHERITED, &[]);
        assert!(read(&c, "nope", "").unwrap().is_none());
        assert_eq!(asked.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_branch_is_asked_for_everywhere() {
        let (c, asked) = sonar(r#"{"type":"REFERENCE_BRANCH","value":"main"}"#, &["2.0"]);
        let n = read(&c, "billing", "develop").unwrap().unwrap();
        assert!(
            n.text("work", "billing", "develop")
                .contains("on server \"work\" (develop)\n")
        );
        let asked = asked.lock().unwrap();
        assert!(asked[1..].iter().all(|url| url.contains("branch=develop")), "{asked:?}");
    }

    #[test]
    fn an_unknown_server_is_refused() {
        let cfg = Arc::new(Config::for_test("/nonexistent"));
        let log: crate::sonar::Log = Arc::new(|_| {});
        let e = Env {
            cfg: cfg.clone(),
            project: Default::default(),
            server: crate::sonar::Server {
                cfg: cfg.clone(),
                log: log.clone(),
            },
            mcp: crate::mcp::Container::local(cfg, log),
        };
        let remotes = Remotes {
            token: |_, _| unreachable!(),
            not_found: |_, _, _, _| unreachable!(),
        };
        let query = Query {
            server: "ci",
            ..Query::default()
        };
        let refused = answer(&e, query, &remotes).unwrap_err();
        assert_eq!(refused, "No server \"ci\": use \"local\" or a remote's name.");
    }
}
