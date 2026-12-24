//! The tools: the same Web API calls and the same answers, field by field, as
//! the upstream tool classes (sonarqube-mcp 1.35,
//! org.sonarsource.sonarqube.mcp.tools.*). A struct that only copies part of a SonarQube
//! answer is both read and written, so its field order is the tool's.
use super::api::{Query, Result, Session, ToolError, failure};
use super::args::{Args, Scope};
use super::hotspots::{Hotspots, or_gone};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, value::RawValue};
use serde_with::skip_serializing_none;

/// Runs one tool; none when there is no such tool. `on` tells what the hotspot tools
/// say on this server, and may have to ask it.
pub fn run(name: &str, s: &Session, a: &Args, on: &dyn Fn() -> Hotspots) -> Option<Result<String>> {
    Some(match name {
        "search_my_sonarqube_projects" => search_projects(s, a),
        "search_sonar_issues_in_projects" => search_issues(s, a),
        "change_sonar_issue_status" => change_issue(s, a),
        "get_project_quality_gate_status" => project_status(s, a),
        "list_quality_gates" => quality_gates(s),
        "get_component_measures" => component_measures(s, a),
        "search_metrics" => search_metrics(s, a),
        "show_rule" => show_rule(s, a),
        "search_security_hotspots" => search_hotspots(s, a, on).map_err(or_gone),
        "show_security_hotspot" => show_hotspot(s, a, on).map_err(or_gone),
        "change_security_hotspot_status" => change_hotspot(s, a, on).map_err(or_gone),
        "get_duplications" => duplications(s, a),
        "search_duplicated_files" => duplicated_files(s, a),
        "get_file_coverage_details" => file_coverage(s, a),
        "search_files_by_coverage" => files_by_coverage(s, a),
        "list_branches" => list_branches(s, a),
        "list_pull_requests" => list_pull_requests(s, a),
        _ => return None,
    })
}

fn write<T: Serialize>(out: &T) -> Result<String> {
    let text = serde_json::to_string(out).map_err(|e| ToolError::Failed(e.to_string()))?;
    // Go escapes these two even with HTML escaping off.
    if text.contains(['\u{2028}', '\u{2029}']) {
        return Ok(text.replace('\u{2028}', "\\u2028").replace('\u{2029}', "\\u2029"));
    }
    Ok(text)
}

/// Reads null as the zero value, like Go.
fn nullable<'de, D: Deserializer<'de>, T: Default + Deserialize<'de>>(d: D) -> std::result::Result<T, D::Error> {
    Ok(Option::deserialize(d)?.unwrap_or_default())
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct Paging {
    #[serde(deserialize_with = "nullable")]
    page_index: i64,
    #[serde(deserialize_with = "nullable")]
    page_size: i64,
    #[serde(deserialize_with = "nullable")]
    total: i64,
}

// --- projects ---

fn search_projects(s: &Session, a: &Args) -> Result<String> {
    let page = a.integer("pageIndex")?.unwrap_or(1);
    let size = a.integer("pageSize")?.unwrap_or(500);
    if !(1..=500).contains(&size) {
        return failure("Page size must be greater than 0 and less than or equal to 500");
    }
    #[skip_serializing_none]
    #[derive(Default, Deserialize, Serialize)]
    #[serde(default)]
    struct Project {
        key: Option<String>,
        name: Option<String>,
    }
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Answer {
        #[serde(deserialize_with = "nullable")]
        paging: Paging,
        #[serde(deserialize_with = "nullable")]
        components: Vec<Project>,
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct More {
        #[serde(flatten)]
        paging: Paging,
        has_next_page: bool,
    }
    #[derive(Serialize)]
    struct Out {
        projects: Vec<Project>,
        paging: More,
    }
    let q = Query::default()
        .opt("p", Some(page))
        .opt("ps", Some(size))
        .opt("q", a.text("q"))
        .val("qualifiers", "TRK");
    let r: Answer = s.get("/api/components/search", q)?;
    let has_next_page = r.paging.page_index.wrapping_mul(r.paging.page_size) < r.paging.total;
    write(&Out {
        projects: r.components,
        paging: More {
            paging: r.paging,
            has_next_page,
        },
    })
}

fn list_branches(s: &Session, a: &Args) -> Result<String> {
    let project_key = a.required("projectKey")?;
    #[derive(Default, Deserialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Status {
        quality_gate_status: Option<String>,
    }
    #[derive(Default, Deserialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Raw {
        name: Option<String>,
        #[serde(deserialize_with = "nullable")]
        is_main: bool,
        status: Option<Status>,
        analysis_date: Option<String>,
        branch_id: Option<String>,
    }
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Answer {
        #[serde(deserialize_with = "nullable")]
        branches: Vec<Raw>,
    }
    #[skip_serializing_none]
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Branch {
        name: Option<String>,
        is_main: bool,
        quality_gate_status: Option<String>,
        analysis_date: Option<String>,
        branch_id: Option<String>,
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Out {
        project_key: String,
        total_branches: usize,
        branches: Vec<Branch>,
    }
    let r: Answer = s.get(
        "/api/project_branches/list",
        Query::default().val("project", &project_key),
    )?;
    let known = |g: &String| ["OK", "ERROR", "WARN", "NONE"].contains(&g.as_str());
    let branches: Vec<_> = (r.branches.into_iter())
        .map(|b| Branch {
            name: b.name,
            is_main: b.is_main,
            quality_gate_status: b.status.and_then(|s| s.quality_gate_status).filter(known),
            analysis_date: b.analysis_date,
            branch_id: b.branch_id,
        })
        .collect();
    write(&Out {
        project_key,
        total_branches: branches.len(),
        branches,
    })
}

fn list_pull_requests(s: &Session, a: &Args) -> Result<String> {
    let project_key = a.required("projectKey")?;
    #[skip_serializing_none]
    #[derive(Default, Deserialize, Serialize)]
    #[serde(default)]
    struct Pr {
        key: Option<String>,
        title: Option<String>,
        branch: Option<String>,
    }
    #[derive(Default, Deserialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Answer {
        #[serde(deserialize_with = "nullable")]
        pull_requests: Vec<Pr>,
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Out {
        project_key: String,
        total_pull_requests: usize,
        pull_requests: Vec<Pr>,
    }
    let r: Answer = s.get(
        "/api/project_pull_requests/list",
        Query::default().val("project", &project_key),
    )?;
    write(&Out {
        project_key,
        total_pull_requests: r.pull_requests.len(),
        pull_requests: r.pull_requests,
    })
}

// --- issues ---

/// A text range whose absent parts are left out.
#[skip_serializing_none]
#[derive(Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct TextRange {
    start_line: Option<i64>,
    end_line: Option<i64>,
    start_offset: Option<i64>,
    end_offset: Option<i64>,
}

/// An issue's range is only its lines, 0 when absent.
fn lines<S: serde::Serializer>(range: &Option<TextRange>, s: S) -> std::result::Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Lines {
        start_line: i64,
        end_line: i64,
    }
    let line = |n: fn(&TextRange) -> Option<i64>| range.as_ref().and_then(n).unwrap_or(0);
    Lines {
        start_line: line(|r| r.start_line),
        end_line: line(|r| r.end_line),
    }
    .serialize(s)
}

fn search_issues(s: &Session, a: &Args) -> Result<String> {
    let scope = a.scope()?;
    let mut components = a.list("projectKeys");
    components.extend(a.list("files"));
    let in_new = a.flag("inNewCodePeriod");
    if in_new == Some(true) && components.len() != 1 {
        return failure("'inNewCodePeriod' requires exactly one project key or file");
    }
    #[skip_serializing_none]
    #[derive(Default, Deserialize, Serialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Issue {
        key: Option<String>,
        rule: Option<String>,
        project: Option<String>,
        component: Option<String>,
        severity: Option<String>,
        status: Option<String>,
        message: Option<String>,
        clean_code_attribute: Option<String>,
        clean_code_attribute_category: Option<String>,
        author: Option<String>,
        creation_date: Option<String>,
        #[serde(serialize_with = "lines")]
        text_range: Option<TextRange>,
        issue_status: Option<String>,
        deferral_date: Option<String>,
        deferral_deadline: Option<String>,
        transitions: Option<Vec<String>>,
    }
    #[derive(Default, Deserialize, Serialize)]
    #[serde(default)]
    struct Answer {
        #[serde(deserialize_with = "nullable")]
        issues: Vec<Issue>,
        #[serde(deserialize_with = "nullable")]
        paging: Paging,
    }
    let q = Query::default()
        .list("components", &components)
        .opt("branch", scope.branch)
        .opt("pullRequest", scope.pr)
        .list(
            "impactSeverities",
            &a.each_of("severities", &["INFO", "LOW", "MEDIUM", "HIGH", "BLOCKER"])?,
        )
        .list(
            "impactSoftwareQualities",
            &a.each_of(
                "impactSoftwareQualities",
                &["MAINTAINABILITY", "RELIABILITY", "SECURITY"],
            )?,
        )
        .list(
            "issueStatuses",
            &a.each_of(
                "issueStatuses",
                &["OPEN", "CONFIRMED", "FALSE_POSITIVE", "ACCEPTED", "FIXED", "IN_SANDBOX"],
            )?,
        )
        .list("tags", &a.list("tags"))
        .opt("inNewCodePeriod", in_new)
        .list("issues", &a.list("issueKey"))
        .opt("p", a.integer("pageIndex")?)
        .opt("ps", a.integer("pageSize")?)
        .opt(
            "additionalFields",
            (a.flag("includeTransitions") == Some(true)).then_some("transitions"),
        );
    write(&s.get::<Answer>("/api/issues/search", q)?)
}

fn change_issue(s: &Session, a: &Args) -> Result<String> {
    let issue_key = a.required("key")?;
    let new_status = a.required_one_of("status", &["accept", "falsepositive", "reopen"])?;
    let changed = s.post(
        "/api/issues/do_transition",
        Query::default().val("issue", &issue_key).val("transition", &new_status),
    )?;
    if let Some(comment) = a.text("comment") {
        let added = s.post(
            "/api/issues/add_comment",
            Query::default().val("issue", &issue_key).val("text", comment),
        );
        if let Err(e) = added {
            return failure(format!(
                "The issue status was changed to '{new_status}', but the comment could not be added: {}",
                e.detail()
            ));
        }
    }
    /// What the issue became.
    #[skip_serializing_none]
    #[derive(Default, Deserialize, Serialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Issue {
        issue_status: Option<String>,
        deferral_date: Option<String>,
    }
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Changed {
        #[serde(deserialize_with = "nullable")]
        issue: Issue,
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Out {
        success: bool,
        message: &'static str,
        issue_key: String,
        new_status: String,
        #[serde(flatten)]
        issue: Issue,
    }
    write(&Out {
        success: true,
        message: "The issue status was successfully changed.",
        issue_key,
        new_status,
        issue: serde_json::from_slice::<Changed>(&changed).unwrap_or_default().issue,
    })
}

// --- quality gates ---

fn project_status(s: &Session, a: &Args) -> Result<String> {
    let (analysis, id, key) = (a.text("analysisId"), a.text("projectId"), a.text("projectKey"));
    if analysis.or(id).or(key).is_none() {
        return failure("Either 'analysisId', 'projectId' or 'projectKey' must be provided");
    }
    let scope = a.scope()?;
    if id.is_some() && scope.branch.or(scope.pr).is_some() {
        return failure("Project ID doesn't work with branches or pull requests");
    }
    #[skip_serializing_none]
    #[derive(Default, Deserialize, Serialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Condition {
        metric_key: Option<String>,
        status: Option<String>,
        error_threshold: Option<String>,
        actual_value: Option<String>,
    }
    #[skip_serializing_none]
    #[derive(Default, Deserialize, Serialize)]
    #[serde(default)]
    struct Status {
        status: Option<String>,
        #[serde(deserialize_with = "nullable")]
        conditions: Vec<Condition>,
    }
    #[derive(Default, Deserialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Answer {
        #[serde(deserialize_with = "nullable")]
        project_status: Status,
    }
    let q = Query::default()
        .opt("analysisId", analysis)
        .opt("branch", scope.branch)
        .opt("projectId", id)
        .opt("projectKey", key)
        .opt("pullRequest", scope.pr);
    write(&s.get::<Answer>("/api/qualitygates/project_status", q)?.project_status)
}

/// Reads a number or a numeric string, like Gson's int adapter.
fn flexible_int<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<i64, D::Error> {
    let raw = Value::deserialize(d)?;
    let text = match &raw {
        Value::Null => return Ok(0),
        Value::String(s) if s.is_empty() => return Ok(0),
        Value::String(s) => s.clone(),
        v => v.to_string(),
    };
    text.parse()
        .or_else(|_| text.parse::<f64>().map(|f| f as i64))
        .map_err(serde::de::Error::custom)
}

fn quality_gates(s: &Session) -> Result<String> {
    #[skip_serializing_none]
    #[derive(Default, Deserialize, Serialize)]
    #[serde(default)]
    struct Condition {
        metric: Option<String>,
        op: Option<String>,
        #[serde(deserialize_with = "flexible_int")]
        error: i64,
    }
    #[skip_serializing_none]
    #[derive(Default, Deserialize, Serialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Gate {
        id: Option<i64>,
        name: Option<String>,
        #[serde(deserialize_with = "nullable")]
        is_default: bool,
        #[serde(deserialize_with = "nullable")]
        is_built_in: bool,
        conditions: Option<Vec<Condition>>,
        cayc_status: Option<String>,
        has_standard_conditions: Option<bool>,
        #[serde(rename = "hasMQRConditions")]
        has_mqr_conditions: Option<bool>,
        is_ai_code_supported: Option<bool>,
    }
    #[derive(Default, Deserialize, Serialize)]
    #[serde(default)]
    struct Answer {
        #[serde(
            deserialize_with = "nullable",
            rename(deserialize = "qualitygates", serialize = "qualityGates")
        )]
        gates: Vec<Gate>,
    }
    write(&s.get::<Answer>("/api/qualitygates/list", Query::default())?)
}

// --- measures ---

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Period {
    index: Option<i64>,
    value: Option<String>,
    best_value: Option<bool>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Measure {
    metric: Option<String>,
    value: Option<String>,
    best_value: Option<bool>,
    #[serde(deserialize_with = "nullable")]
    periods: Vec<Period>,
    period: Option<Period>,
}

impl Measure {
    /// `period`, else the one of `periods` with index 1, else the only one.
    fn new_code_period(self) -> Option<Period> {
        let only = self.periods.len() == 1;
        self.period
            .or_else(|| self.periods.into_iter().find(|p| only || p.index == Some(1)))
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Component {
    key: Option<String>,
    name: Option<String>,
    description: Option<String>,
    qualifier: Option<String>,
    language: Option<String>,
    path: Option<String>,
    measures: Option<Vec<Measure>>,
}

impl Component {
    fn value(&self, metric: &str) -> Option<&str> {
        self.measures
            .iter()
            .flatten()
            .find(|m| m.metric.as_deref() == Some(metric))?
            .value
            .as_deref()
    }
}

#[skip_serializing_none]
#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct Metric {
    id: Option<String>,
    key: Option<String>,
    name: Option<String>,
    description: Option<String>,
    domain: Option<String>,
    r#type: Option<String>,
    #[serde(deserialize_with = "nullable")]
    hidden: bool,
    #[serde(deserialize_with = "nullable")]
    custom: bool,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Measures {
    component: Option<Component>,
    metrics: Option<Vec<Metric>>,
}

fn measures_for<S: AsRef<str>>(s: &Session, key: &str, scope: &Scope, metrics: &[S]) -> Result<Measures> {
    let q = Query::default()
        .val("component", key)
        .opt("branch", scope.branch)
        .list("metricKeys", metrics)
        .opt("pullRequest", scope.pr)
        .val("additionalFields", "metrics");
    s.get("/api/measures/component", q)
}

fn component_measures(s: &Session, a: &Args) -> Result<String> {
    let key = a.required("projectKey")?;
    #[skip_serializing_none]
    #[derive(Default, Serialize)]
    struct About {
        key: Option<String>,
        name: Option<String>,
        qualifier: Option<String>,
        description: Option<String>,
        language: Option<String>,
        path: Option<String>,
    }
    #[skip_serializing_none]
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Shown {
        metric: Option<String>,
        value: Option<String>,
        period: Option<i64>,
        best_value: Option<bool>,
    }
    #[skip_serializing_none]
    #[derive(Default, Serialize)]
    struct Out {
        component: About,
        measures: Vec<Shown>,
        metrics: Option<Vec<Metric>>,
    }
    let r = measures_for(s, &key, &a.scope()?, &a.list("metricKeys"))?;
    let Some(c) = r.component else {
        let empty = || Some(String::new());
        return write(&Out {
            component: About {
                key: empty(),
                name: empty(),
                qualifier: empty(),
                ..About::default()
            },
            ..Out::default()
        });
    };
    let measures = (c.measures.into_iter().flatten())
        .map(|mut m| {
            let metric = m.metric.take();
            if m.value.is_some() {
                return Shown {
                    metric,
                    value: m.value,
                    period: None,
                    best_value: m.best_value,
                };
            }
            let p = m.new_code_period().unwrap_or_default();
            Shown {
                metric,
                value: p.value,
                period: p.index,
                best_value: p.best_value,
            }
        })
        .collect();
    let mut metrics = r.metrics;
    metrics.iter_mut().flatten().for_each(|m| m.id = None); // this tool leaves the id out
    write(&Out {
        component: About {
            key: c.key,
            name: c.name,
            qualifier: c.qualifier,
            description: c.description,
            language: c.language,
            path: c.path,
        },
        measures,
        metrics,
    })
}

fn search_metrics(s: &Session, a: &Args) -> Result<String> {
    #[derive(Default, Deserialize, Serialize)]
    #[serde(default)]
    struct Answer {
        #[serde(deserialize_with = "nullable")]
        metrics: Vec<Metric>,
        #[serde(deserialize_with = "nullable")]
        total: i64,
        #[serde(deserialize_with = "nullable", rename(serialize = "page"))]
        p: i64,
        #[serde(deserialize_with = "nullable", rename(serialize = "pageSize"))]
        ps: i64,
    }
    let q = Query::default()
        .opt("p", a.integer("pageIndex")?)
        .opt("ps", a.integer("pageSize")?);
    write(&s.get::<Answer>("/api/metrics/search", q)?)
}

// --- rules ---

fn show_rule(s: &Session, a: &Args) -> Result<String> {
    #[skip_serializing_none]
    #[derive(Default, Deserialize, Serialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Impact {
        software_quality: Option<String>,
        severity: Option<String>,
    }
    #[skip_serializing_none]
    #[derive(Default, Deserialize, Serialize)]
    #[serde(default)]
    struct Section {
        content: Option<String>,
    }
    #[skip_serializing_none]
    #[derive(Default, Deserialize, Serialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Rule {
        key: Option<String>,
        name: Option<String>,
        severity: Option<String>,
        r#type: Option<String>,
        lang: Option<String>,
        lang_name: Option<String>,
        html_desc: Option<String>,
        #[serde(deserialize_with = "nullable")]
        impacts: Vec<Impact>,
        #[serde(deserialize_with = "nullable")]
        description_sections: Vec<Section>,
    }
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Answer {
        #[serde(deserialize_with = "nullable")]
        rule: Rule,
    }
    write(
        &s.get::<Answer>("/api/rules/show", Query::default().val("key", &a.required("key")?))?
            .rule,
    )
}

// --- security hotspots ---

const HOTSPOT_STATUSES: [&str; 2] = ["TO_REVIEW", "REVIEWED"];
const RESOLUTIONS: [&str; 3] = ["FIXED", "SAFE", "ACKNOWLEDGED"];

fn search_hotspots(s: &Session, a: &Args, on: &dyn Fn() -> Hotspots) -> Result<String> {
    let (project, keys) = (a.text("projectKey"), a.list("hotspotKeys"));
    if project.is_none() && keys.is_empty() {
        return failure("Either 'projectKey' or 'hotspotKeys' must be provided");
    }
    #[skip_serializing_none]
    #[derive(Default, Deserialize, Serialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Hotspot {
        key: Option<String>,
        component: Option<String>,
        project: Option<String>,
        security_category: Option<String>,
        vulnerability_probability: Option<String>,
        status: Option<String>,
        resolution: Option<String>,
        line: Option<i64>,
        message: Option<String>,
        assignee: Option<String>,
        author: Option<String>,
        creation_date: Option<String>,
        update_date: Option<String>,
        text_range: Option<TextRange>,
        rule_key: Option<String>,
    }
    #[skip_serializing_none]
    #[derive(Default, Deserialize, Serialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Page {
        page_index: Option<i64>,
        page_size: Option<i64>,
        total: Option<i64>,
    }
    #[skip_serializing_none]
    #[derive(Default, Deserialize, Serialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Answer {
        #[serde(deserialize_with = "nullable")]
        hotspots: Vec<Hotspot>,
        #[serde(deserialize_with = "nullable")]
        paging: Page,
        #[serde(skip_deserializing)]
        deprecation_notice: Option<&'static str>,
        #[serde(skip_deserializing)]
        hint: Option<&'static str>,
    }
    let scope = a.scope()?;
    let q = Query::default()
        .opt("project", project)
        .opt("branch", scope.branch)
        .opt("pullRequest", scope.pr)
        .list("files", &a.list("files"))
        .list("hotspots", &keys)
        .opt("status", a.one_of("status", &HOTSPOT_STATUSES)?)
        .opt("resolution", a.one_of("resolution", &RESOLUTIONS)?)
        .opt("sinceLeakPeriod", a.flag("sinceLeakPeriod"))
        .opt("onlyMine", a.flag("onlyMine"))
        .opt("p", a.integer("pageIndex")?)
        .opt("ps", a.integer("pageSize")?);
    let mut found: Answer = s.get("/api/hotspots/search", q)?;
    let page = &found.paging;
    let none = found.hotspots.is_empty() && page.total.map_or(page.page_index.unwrap_or(0) <= 1, |total| total == 0);
    let on = on();
    found.deprecation_notice = on.notice();
    found.hint = on.when_empty().filter(|_| none);
    write(&found)
}

fn show_hotspot(s: &Session, a: &Args, on: &dyn Fn() -> Hotspots) -> Result<String> {
    #[skip_serializing_none]
    #[derive(Default, Deserialize, Serialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Location {
        component: Option<String>,
        #[serde(deserialize_with = "nullable")]
        text_range: TextRange,
        msg: Option<String>,
    }
    #[derive(Default, Deserialize, Serialize)]
    #[serde(default)]
    struct Flow {
        #[serde(deserialize_with = "nullable")]
        locations: Vec<Location>,
    }
    #[skip_serializing_none]
    #[derive(Default, Deserialize, Serialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Comment {
        key: Option<String>,
        login: Option<String>,
        html_text: Option<String>,
        markdown: Option<String>,
        #[serde(deserialize_with = "nullable")]
        updatable: bool,
        created_at: Option<String>,
    }
    #[skip_serializing_none]
    #[derive(Default, Deserialize, Serialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Rule {
        key: Option<String>,
        name: Option<String>,
        security_category: Option<String>,
        vulnerability_probability: Option<String>,
        risk_description: Option<String>,
        vulnerability_description: Option<String>,
        fix_recommendations: Option<String>,
    }
    /// Reads {"key": ...} as the key.
    fn key_of<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<Option<String>, D::Error> {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Keyed {
            key: Option<String>,
        }
        Ok(nullable::<D, Keyed>(d)?.key)
    }
    #[skip_serializing_none]
    #[derive(Default, Deserialize, Serialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Hotspot {
        key: Option<String>,
        #[serde(deserialize_with = "key_of")]
        component: Option<String>,
        #[serde(deserialize_with = "key_of")]
        project: Option<String>,
        security_category: Option<String>,
        vulnerability_probability: Option<String>,
        status: Option<String>,
        resolution: Option<String>,
        line: Option<i64>,
        message: Option<String>,
        assignee: Option<String>,
        author: Option<String>,
        creation_date: Option<String>,
        update_date: Option<String>,
        text_range: Option<TextRange>,
        #[serde(deserialize_with = "nullable")]
        flows: Vec<Flow>,
        #[serde(deserialize_with = "nullable")]
        comments: Vec<Comment>,
        /// What SonarQube calls the comments.
        #[serde(deserialize_with = "nullable", skip_serializing)]
        comment: Vec<Comment>,
        #[serde(deserialize_with = "nullable")]
        rule: Rule,
        #[serde(deserialize_with = "nullable")]
        can_change_status: bool,
        #[serde(skip_deserializing)]
        deprecation_notice: Option<&'static str>,
    }
    let mut h: Hotspot = s.get(
        "/api/hotspots/show",
        Query::default().val("hotspot", &a.required("hotspotKey")?),
    )?;
    if h.comments.is_empty() {
        h.comments = std::mem::take(&mut h.comment);
    }
    h.security_category = h.security_category.or_else(|| h.rule.security_category.clone());
    h.vulnerability_probability = h
        .vulnerability_probability
        .or_else(|| h.rule.vulnerability_probability.clone());
    h.deprecation_notice = on().notice();
    write(&h)
}

fn change_hotspot(s: &Session, a: &Args, on: &dyn Fn() -> Hotspots) -> Result<String> {
    let hotspot_key = a.required("hotspotKey")?;
    let new_status = a.required_one_of("status", &HOTSPOT_STATUSES)?;
    let new_resolution = a.one_of("resolution", &RESOLUTIONS)?;
    if new_status == "REVIEWED" && new_resolution.is_none() {
        return failure(format!(
            "Resolution is required when status is REVIEWED. Valid resolutions: {}",
            RESOLUTIONS.join(", ")
        ));
    }
    if new_status == "TO_REVIEW" && new_resolution.is_some() {
        return failure("Resolution should not be provided when status is TO_REVIEW");
    }
    let form = Query::default()
        .val("hotspot", &hotspot_key)
        .val("status", &new_status)
        .opt("resolution", new_resolution.as_ref())
        .opt("comment", a.text("comment"));
    s.post("/api/hotspots/change_status", form)?;
    #[skip_serializing_none]
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Out {
        success: bool,
        message: &'static str,
        hotspot_key: String,
        new_status: String,
        new_resolution: Option<String>,
        deprecation_notice: Option<&'static str>,
    }
    let message = "The Security Hotspot status was successfully changed.";
    write(&Out {
        success: true,
        message,
        hotspot_key,
        new_status,
        new_resolution,
        deprecation_notice: on().notice(),
    })
}

// --- duplications ---

fn duplications(s: &Session, a: &Args) -> Result<String> {
    let key = a.required("key")?;
    let scope = a.scope()?;
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct RawBlock {
        #[serde(deserialize_with = "nullable")]
        from: i64,
        #[serde(deserialize_with = "nullable")]
        size: i64,
        #[serde(deserialize_with = "nullable", rename = "_ref")]
        file: String,
    }
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct RawDuplication {
        #[serde(deserialize_with = "nullable")]
        blocks: Vec<RawBlock>,
    }
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Answer {
        #[serde(deserialize_with = "nullable")]
        duplications: Vec<RawDuplication>,
        #[serde(deserialize_with = "nullable")]
        files: Map<String, Value>, // keeps SonarQube's order
    }
    #[skip_serializing_none]
    #[derive(Default, Deserialize, Serialize)]
    #[serde(default)]
    struct File {
        key: Option<String>,
        name: Option<String>,
    }
    #[skip_serializing_none]
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Block {
        from: i64,
        size: i64,
        file_name: Option<String>,
        file_key: Option<String>,
    }
    #[derive(Serialize)]
    struct Duplication {
        blocks: Vec<Block>,
    }
    #[derive(Serialize)]
    struct Out {
        duplications: Vec<Duplication>,
        files: Vec<File>,
    }
    let q = Query::default()
        .val("key", &key)
        .opt("branch", scope.branch)
        .opt("pullRequest", scope.pr);
    let r: Answer = s.get("/api/duplications/show", q)?;
    let file = |v: &Value| Option::<File>::deserialize(v).map(Option::unwrap_or_default);
    let read = |e: serde_json::Error| ToolError::Failed(format!("unexpected answer from SonarQube: {e}"));
    let block = |b: RawBlock| {
        let f = match r.files.get(&b.file) {
            Some(v) => file(v).map_err(read)?,
            None => File {
                key: Some(String::new()),
                name: Some(String::new()),
            },
        };
        Ok(Block {
            from: b.from,
            size: b.size,
            file_name: f.name,
            file_key: f.key,
        })
    };
    let duplications = (r.duplications.into_iter())
        .map(|d| {
            Ok(Duplication {
                blocks: d.blocks.into_iter().map(block).collect::<Result<_>>()?,
            })
        })
        .collect::<Result<_>>()?;
    write(&Out {
        duplications,
        files: r.files.values().map(|v| file(v).map_err(read)).collect::<Result<_>>()?,
    })
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Tree {
    #[serde(deserialize_with = "nullable")]
    components: Vec<Component>,
    #[serde(deserialize_with = "nullable")]
    paging: Paging,
}

/// Lists a project's files with their measures (MeasuresApi.getComponentTree).
fn tree(
    s: &Session,
    key: &str,
    scope: &Scope,
    metrics: &[&str],
    page: i64,
    size: i64,
    by_coverage: bool,
) -> Result<Tree> {
    let q = Query::default()
        .val("component", key)
        .opt("branch", scope.branch)
        .list("metricKeys", metrics)
        .opt("pullRequest", scope.pr)
        .val("qualifiers", "FIL")
        .opt("ps", Some(size))
        .opt("p", Some(page));
    let q = if by_coverage {
        q.val("strategy", "all")
            .val("s", "metric")
            .val("metricSort", "coverage")
            .val("asc", "true")
    } else {
        q.val("strategy", "leaves").val("additionalFields", "metrics")
    };
    s.get("/api/measures/component_tree", q)
}

fn int(v: Option<&str>) -> Option<i64> {
    v?.parse::<i32>().ok().map(Into::into)
}

fn duplicated_files(s: &Session, a: &Args) -> Result<String> {
    const METRICS: [&str; 3] = ["duplicated_lines", "duplicated_blocks", "duplicated_lines_density"];
    let key = a.required("projectKey")?;
    let scope = a.scope()?;
    #[skip_serializing_none]
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct File {
        key: Option<String>,
        name: Option<String>,
        path: Option<String>,
        duplicated_lines: Option<i64>,
        duplicated_blocks: Option<i64>,
        duplicated_lines_density: Option<String>,
    }
    #[skip_serializing_none]
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Summary {
        total_duplicated_lines: Option<i64>,
        total_duplicated_blocks: Option<i64>,
        overall_duplication_density: Option<String>,
    }
    #[skip_serializing_none]
    #[derive(Serialize)]
    struct Out {
        files: Vec<File>,
        paging: Paging,
        summary: Option<Summary>,
    }
    let (size, page) = (a.integer("pageSize")?, a.integer("pageIndex")?);
    let one_page = size.or(page).is_some();
    let (size, mut page) = (size.unwrap_or(500), page.unwrap_or(1));
    if !(1..=500).contains(&size) {
        return failure("Page size must be between 1 and 500");
    }
    if page <= 0 {
        return failure("Page index must be greater than 0");
    }
    let summary = measures_for(s, &key, &scope, &METRICS)?.component.and_then(|c| {
        let [lines, blocks, density] = METRICS.map(|m| c.value(m));
        let (lines, blocks) = (int(lines), int(blocks));
        (lines.or(blocks).is_some() || density.is_some()).then(|| Summary {
            total_duplicated_lines: lines,
            total_duplicated_blocks: blocks,
            overall_duplication_density: density.map(Into::into),
        })
    });
    let mut files = vec![];
    let paging = loop {
        let t = tree(s, &key, &scope, &METRICS, page, size, false)?;
        let last = t.components.is_empty() || page * size >= t.paging.total || page == 20;
        files.extend(
            t.components
                .into_iter()
                .filter(|c| !matches!(c.value(METRICS[0]), None | Some("0" | "0.0")))
                .map(|c| {
                    let [lines, blocks, density] = METRICS.map(|m| c.value(m));
                    let (lines, blocks, density) = (int(lines), int(blocks), density.map(Into::into));
                    File {
                        key: c.key,
                        name: c.name,
                        path: c.path,
                        duplicated_lines: lines,
                        duplicated_blocks: blocks,
                        duplicated_lines_density: density,
                    }
                }),
        );
        if one_page {
            break t.paging;
        }
        if last {
            let n = files.len() as i64;
            break Paging {
                page_index: 1,
                page_size: n,
                total: n,
            };
        }
        page += 1;
    };
    write(&Out { files, paging, summary })
}

// --- coverage ---

/// A number as Java's Double.toString prints it in Jackson output: 100.0, 85.7, 1.0E7, 1.0E-4.
pub fn java_double(f: f64) -> String {
    let point = |s: String| if s.contains('.') { s } else { s + ".0" };
    if f != 0.0 && !(1e-3..1e7).contains(&f.abs()) {
        let text = format!("{f:e}");
        let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
        return format!("{}E{exponent}", point(mantissa.into()));
    }
    point(f.to_string())
}

fn double(f: f64) -> Box<RawValue> {
    RawValue::from_string(java_double(f)).expect("a finite double is valid JSON")
}

fn parse_double(v: Option<&str>) -> Option<f64> {
    v?.parse().ok().filter(|f: &f64| f.is_finite())
}

fn file_coverage(s: &Session, a: &Args) -> Result<String> {
    let file_key = a.required("key")?;
    let scope = a.scope()?;
    #[derive(Default, Deserialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Line {
        #[serde(deserialize_with = "nullable")]
        line: i64,
        line_hits: Option<i64>,
        conditions: Option<i64>,
        covered_conditions: Option<i64>,
    }
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Answer {
        #[serde(deserialize_with = "nullable")]
        sources: Vec<Line>,
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Uncovered {
        line_number: i64,
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Partial {
        line_number: i64,
        total_conditions: i64,
        covered_conditions: i64,
        uncovered_conditions: i64,
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Summary {
        total_lines: usize,
        coverable_lines: i64,
        covered_lines: i64,
        uncovered_lines: i64,
        line_coverage_percent: Box<RawValue>,
        total_conditions: i64,
        covered_conditions: i64,
        uncovered_conditions: i64,
        branch_coverage_percent: Box<RawValue>,
    }
    #[skip_serializing_none]
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Out<'a> {
        file_key: &'a str,
        file_path: Option<&'a str>,
        summary: Summary,
        uncovered_lines: Vec<Uncovered>,
        partially_conditional_lines: Vec<Partial>,
    }
    let q = Query::default()
        .val("key", &file_key)
        .opt("branch", scope.branch)
        .opt("pullRequest", scope.pr);
    let r: Answer = s.get("/api/sources/lines", q).map_err(|e| match e {
        ToolError::Unauthorized => e,
        e => ToolError::Failure(format!("Failed to retrieve coverage details: {}", e.detail())),
    })?;
    let (mut coverable, mut covered, mut conditions, mut met) = (0, 0, 0, 0);
    let (mut uncovered_lines, mut partially_conditional_lines) = (vec![], vec![]);
    for l in &r.sources {
        if let Some(hits) = l.line_hits {
            coverable += 1;
            if hits != 0 {
                covered += 1
            } else {
                uncovered_lines.push(Uncovered { line_number: l.line })
            }
        }
        let (total, ok) = (l.conditions.unwrap_or(0), l.covered_conditions.unwrap_or(0));
        conditions += total;
        met += ok;
        if total > 0 && (0..total).contains(&ok) {
            partially_conditional_lines.push(Partial {
                line_number: l.line,
                total_conditions: total,
                covered_conditions: ok,
                uncovered_conditions: total - ok,
            });
        }
    }
    let percent = |part: i64, whole: i64| {
        double(if whole > 0 {
            part as f64 * 100.0 / whole as f64
        } else {
            100.0
        })
    };
    write(&Out {
        file_key: &file_key,
        file_path: file_key.split_once(':').map(|(_, path)| path),
        summary: Summary {
            total_lines: r.sources.len(),
            coverable_lines: coverable,
            covered_lines: covered,
            uncovered_lines: coverable - covered,
            line_coverage_percent: percent(covered, coverable),
            total_conditions: conditions,
            covered_conditions: met,
            uncovered_conditions: conditions - met,
            branch_coverage_percent: percent(met, conditions),
        },
        uncovered_lines,
        partially_conditional_lines,
    })
}

fn files_by_coverage(s: &Session, a: &Args) -> Result<String> {
    let project_key = a.required("projectKey")?;
    let scope = a.scope()?;
    let max = a.double("maxCoverage")?;
    let page_index = a.integer("pageIndex")?.filter(|p| *p > 0).unwrap_or(1);
    let page_size = a.integer("pageSize")?.filter(|p| *p > 0).unwrap_or(100).min(500);
    if max.is_some_and(|m| !(0.0..=100.0).contains(&m)) {
        return failure("maxCoverage must be between 0 and 100");
    }
    #[skip_serializing_none]
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Summary {
        coverage: Option<Box<RawValue>>,
        lines_to_cover: Option<i64>,
        uncovered_lines: Option<i64>,
    }
    #[skip_serializing_none]
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct File {
        key: Option<String>,
        path: Option<String>,
        coverage: Box<RawValue>,
        line_coverage: Option<Box<RawValue>>,
        branch_coverage: Option<Box<RawValue>>,
        lines_to_cover: Option<i64>,
        uncovered_lines: Option<i64>,
        conditions_to_cover: Option<i64>,
        uncovered_conditions: Option<i64>,
    }
    #[skip_serializing_none]
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Out {
        project_key: String,
        total_files: i64,
        files_returned: usize,
        page_index: i64,
        page_size: i64,
        project_summary: Option<Summary>,
        files: Vec<File>,
    }
    let project = measures_for(
        s,
        &project_key,
        &scope,
        &["coverage", "lines_to_cover", "uncovered_lines"],
    )?;
    let metrics = [
        "coverage",
        "line_coverage",
        "branch_coverage",
        "lines_to_cover",
        "uncovered_lines",
        "conditions_to_cover",
        "uncovered_conditions",
    ];
    let t = tree(s, &project_key, &scope, &metrics, page_index, page_size, true)?;
    let files: Vec<_> = (t.components.into_iter())
        .filter_map(|c| {
            let coverage = parse_double(c.value("coverage")).filter(|cov| max.is_none_or(|m| *cov <= m))?;
            let (percent, count) = (|m| parse_double(c.value(m)).map(double), |m| int(c.value(m)));
            Some(File {
                coverage: double(coverage),
                line_coverage: percent("line_coverage"),
                branch_coverage: percent("branch_coverage"),
                lines_to_cover: count("lines_to_cover"),
                uncovered_lines: count("uncovered_lines"),
                conditions_to_cover: count("conditions_to_cover"),
                uncovered_conditions: count("uncovered_conditions"),
                key: c.key,
                path: c.path.or(c.name),
            })
        })
        .collect();
    let project_summary = project.component.filter(|c| c.measures.is_some()).map(|c| Summary {
        coverage: parse_double(c.value("coverage")).map(double),
        lines_to_cover: int(c.value("lines_to_cover")),
        uncovered_lines: int(c.value("uncovered_lines")),
    });
    write(&Out {
        project_key,
        total_files: t.paging.total,
        files_returned: files.len(),
        page_index,
        page_size,
        project_summary,
        files,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn java_doubles() {
        for (f, want) in [
            (100.0, "100.0"),
            (66.66666666666667, "66.66666666666667"),
            (0.0, "0.0"),
            (0.5, "0.5"),
            (1e7, "1.0E7"),
            (0.0001, "1.0E-4"),
            (12345678.9, "1.23456789E7"),
        ] {
            assert_eq!(super::java_double(f), want);
        }
    }
}
