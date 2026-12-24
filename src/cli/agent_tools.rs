//! sonarless-mcp's own features exposed to AI agents next to the SonarQube tools,
//! so an agent can scan, check and sync without knowing the CLI.
use super::new_code::{self, Query, Remotes};
use super::status::{self, or_none, scan_line};
use super::{Env, scan as scan_command};
use crate::clients::shell_quote;
use crate::config::{self, AGENT_TOOLS, Config};
use crate::mcp::gateway::{GatewayState, since};
use crate::mcp::shim::LocalTool;
use crate::remote::{self, Found, LOCAL, Remote, Resolution};
use crate::scan::{GATE_FAILED, Options, run_gate};
use crate::sonar::Client;
use crate::sonar::api::status_of;
use crate::sonar::sync::{Pair, Report, sync_project};
use crate::{docker, gofmt, idle, process};
use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use std::fmt::Write;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime};

/// How token-bearing changes are made: by the user in a terminal (hidden prompt),
/// never through the chat.
const SECRETS_NOTE: &str = "Adding a remote or changing its token needs the user's token, so the user runs it in a \
                            terminal (the token prompt is hidden): `sonarless-mcp remote add <name> --url <url> \
                            [--branch <branch>]` or `sonarless-mcp remote update <name> --token|--url <url>|--branch \
                            <branch>`. Never ask for a token in chat.";

const REPOSITORY: &str = "https://github.com/BrainerVirus/sonarless-mcp";

const STATUS: &str = "sonarless_status";
const DOCTOR: &str = "sonarless_doctor";
const FEEDBACK: &str = "sonarless_feedback_draft";

/// `writeln!` to a String, which cannot fail.
macro_rules! line {
    ($out:expr, $($text:tt)*) => { writeln!($out, $($text)*).unwrap_or_default() };
}

/// The sonarless_* MCP tools for `e`'s workspace; none with SONARLESS_MCP_AGENT_TOOLS=false.
pub fn agent_tools(e: &Env) -> Vec<LocalTool> {
    if !e.cfg.bool(AGENT_TOOLS) {
        return vec![];
    }
    let remotes: Vec<String> = remote::load(&e.cfg)
        .unwrap_or_default()
        .into_iter()
        .map(|r| r.name)
        .collect();
    let e = Arc::new(e.clone());
    let tool = |name: &str, description: &str, properties: Value, run: fn(&Env, &Value) -> Result<String>| {
        let e = e.clone();
        LocalTool {
            definition: json!({
                "description": description,
                "inputSchema": {"type": "object", "properties": properties},
                "name": name,
            }),
            run: Arc::new(move |args| run(&e, args)),
        }
    };
    let text = |description: &str| json!({"type": "string", "description": description});
    let one_of =
        |values: Value, description: &str| json!({"type": "string", "enum": values, "description": description});
    let require = |mut tool: LocalTool, name: &str| {
        tool.definition["inputSchema"]["required"] = json!([name]);
        tool
    };
    let servers: Vec<&str> = [LOCAL].into_iter().chain(remotes.iter().map(String::as_str)).collect();
    let mut tools = vec![
        tool(
            STATUS,
            "sonarless-mcp status: the local SonarQube and MCP containers and the remote MCP containers (with memory \
             in use), the gateway and its workspace sessions, running stdio bridges and scans, configured remote \
             SonarQube servers (and whether they are reachable right now), idle auto-stop and version. Use it to \
             diagnose problems, before starting a scan, or before suggesting remote changes.",
            json!({}),
            |e, _| Ok(status_text(e)),
        ),
        tool(
            DOCTOR,
            "sonarless-mcp doctor (read-only): checks the install, docker, containers, ports, gateway, stdio bridges, \
             tokens, remotes, the agent skill and each AI client's entry, and returns JSON: checks [{id, status \
             pass|warn|fail, summary, fix}] and overall. Use it when a tool fails or the setup seems broken; give the \
             user each fix command (`sonarless-mcp doctor --fix` applies the safe ones).",
            json!({}),
            |e, _| own_command(e, &["doctor", "--json"]),
        ),
        require(
            tool(
                FEEDBACK,
                "Draft a GitHub issue about sonarless-mcp (bug, question or idea) with the doctor report, scrubbed of \
                 paths, user and host names, remote URLs and tokens. It never posts: it returns the draft and the \
                 `sonarless-mcp feedback` command the user runs to send it. Offer it when doctor points at a bug, and \
                 only with the user's yes. A security problem gets the private advisory link instead.",
                json!({
                    "kind": one_of(json!(["bug", "question", "idea", "security"]), "Default bug."),
                    "title": text("Short issue title."),
                    "actual": text("What happened (bug), or the question or idea in detail."),
                    "expected": text("What should have happened (bug)."),
                }),
                feedback_text,
            ),
            "title",
        ),
        tool(
            "sonarless_project",
            "How sonarless-mcp sees this workspace: SonarQube project key and name, where they were detected \
             (sonar-project.properties, pom.xml, Gradle, CI pipeline, ...), the scanner it would use, and which \
             servers (local, remotes) know the project.",
            json!({}),
            |e, _| Ok(project_text(e)),
        ),
        tool(
            "sonarless_scan",
            "Scan this workspace with the local SonarQube (starting it if needed) and return the quality gate result. \
             Takes about 1-5 minutes. Use it after changing code to refresh what the SonarQube tools report for \
             server \"local\".",
            json!({
                "scanner": one_of(json!(["cli", "maven", "gradle", "dotnet"]), "Override the detected scanner (rarely needed)."),
                "tests": {"type": "boolean",
                          "description": "Run tests during maven/gradle/dotnet scans (needed for coverage; slower)."},
            }),
            scan_text,
        ),
        tool(
            "sonarless_new_code",
            "What \"new code\" means for a project on a server (read-only): the new code definition in force (type, \
             value, inherited or not), the date the new-code measures and the quality gate's new-code conditions count \
             from, and the latest analyses with their projectVersion. Use it before planning against new_coverage or \
             another new_* measure, or when new-code and overall measures disagree.",
            json!({
                "server": one_of(json!(servers), "Default local."),
                "projectKey": text("Default: this workspace's project."),
                "branch": text("Default: the main branch (a remote's default branch)."),
            }),
            new_code_text,
        ),
    ];
    if !remotes.is_empty() {
        tools.push(require(
            tool(
                "sonarless_remote_sync",
                "Make local scans judge this project like a remote server (typically CI): copy its quality gate, the \
                 rule sets the project uses there and its new-code definition to the local server. Run sonarless_scan \
                 afterwards to see the project through the remote's rules.",
                json!({
                    "remote": one_of(json!(remotes), "Remote to copy from."),
                    "key": text("The project's key on the remote, only when it differs from this workspace's (e.g. a \
                                 'not on server' error listed it); saved for later calls."),
                }),
                sync_text,
            ),
            "remote",
        ));
    }
    tools
}

/// Whether a client that named no workspace gets the tool.
pub fn needs_no_workspace(tool: &LocalTool) -> bool {
    [STATUS, DOCTOR, FEEDBACK]
        .iter()
        .any(|name| tool.definition["name"] == *name)
}

fn arg<'a>(args: &'a Value, name: &str) -> &'a str {
    args[name].as_str().unwrap_or_default().trim()
}

/// The output of this program run with `args` in the workspace. A failing `doctor`
/// still prints its report.
fn own_command(e: &Env, args: &[&str]) -> Result<String> {
    let mut cmd = process::command(process::current_exe()?);
    cmd.args(args);
    if !e.project.root.as_os_str().is_empty() {
        cmd.current_dir(&e.project.root);
    }
    let out = process::output_within(cmd, Duration::from_secs(60))?;
    let text = String::from_utf8_lossy(&out.stdout).trim_end().to_owned();
    if text.is_empty() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(text)
}

fn feedback_text(e: &Env, args: &Value) -> Result<String> {
    let kind = Some(arg(args, "kind")).filter(|k| !k.is_empty()).unwrap_or("bug");
    let title = arg(args, "title");
    if kind == "security" {
        return Ok(format!(
            "Security problems are never posted publicly. Give the user this link to report it privately: \
             {REPOSITORY}/security/advisories/new (see SECURITY.md). Do not draft a public issue for it."
        ));
    }
    if !["bug", "question", "idea"].contains(&kind) || title.is_empty() {
        bail!("Needs a title and a kind (bug, question or idea).");
    }
    let mut command = vec!["feedback", "--kind", kind, "--title", title];
    for name in ["actual", "expected"] {
        let given = arg(args, name);
        if !given.is_empty() {
            command.extend([if name == "actual" { "--actual" } else { "--expected" }, given]);
        }
    }
    let shown = own_command(e, &[&command[..], &["--dry-run"]].concat())?;
    let draft = drafted(&shown).ok_or_else(|| anyhow!("no draft in: {shown}"))?;
    let command: Vec<_> = command.iter().map(|word| shell_quote(word)).collect();
    Ok(format!(
        "Draft issue for {REPOSITORY} (scrubbed; nothing was sent):\n\n{draft}\nShow it to the user: a host or remote \
         name they typed is not recognized, so they check the text before sending. Only with the user's yes: they run \
         this in a terminal, which shows the same payload and asks before posting:\n  sonarless-mcp {}\n",
        command.join(" ")
    ))
}

/// The title and body in what `feedback --dry-run` prints.
fn drafted(shown: &str) -> Option<&str> {
    let start = shown.find("Title: ")?;
    let end = shown.rfind("(end of the issue)")?;
    shown.get(start..end)
}

fn status_text(e: &Env) -> String {
    let r = status::collect(e, docker::available().err().map(|e| format!("{e:#}")));
    let mut b = format!("sonarless-mcp {}\n", crate::version());
    if let Some(why) = &r.docker {
        line!(b, "docker: {why}");
    }
    line!(b, "mcp engine: {}", r.engine);
    for c in &r.containers {
        let label = match c.role {
            "server" => "local server".into(),
            "mcp" => "local mcp".into(),
            role => format!("{role} mcp {}", c.name),
        };
        let mut state = match (&*c.state, &c.memory) {
            ("absent", _) => "not created yet (starts on first use)".into(),
            (state, Some(memory)) => format!("{state}, {memory} memory"),
            (state, None) => state.to_owned(),
        };
        if !c.url.is_empty() {
            state += &format!(" ({})", c.url);
        }
        // One line per container keeps the agent status compact.
        if let Some(aot) = r.server_aot.as_ref().filter(|_| c.role == "server") {
            state += &format!("; JDK AOT caches (faster restart): {aot}");
        }
        line!(b, "{label}: {state}");
    }
    if let Some(cds) = &r.appcds {
        line!(b, "local mcp class-data archive (AppCDS, faster start): {cds}");
    }
    b += &gateway_line(&r.gateway);
    let bridges = r
        .shims
        .iter()
        .map(|p| format!("pid {} {}", p.pid, or_none(&p.workspace)));
    line!(b, "stdio bridges: {}", counted(bridges.collect()));
    line!(b, "running scans: {}", counted(r.scans.iter().map(scan_line).collect()));
    if let Some(timeout) = e.cfg.idle_timeout().ok().flatten() {
        let timeout = gofmt::duration(timeout);
        line!(b, "idle auto-stop: after {timeout} unused (resumes on next use)");
    }
    let remotes = remote::load(&e.cfg).unwrap_or_default();
    if remotes.is_empty() {
        b += "remotes: none.\n";
    } else {
        b += "remotes (query with the `server` argument of the SonarQube tools):\n";
        for (r, reachable) in remotes.iter().zip(probe(&remotes)) {
            let branch = if r.branch.is_empty() { "main branch" } else { &r.branch };
            line!(b, "  {}: {}, {reachable}, default branch {branch}", r.name, r.url);
        }
    }
    b + SECRETS_NOTE + "\n"
}

fn gateway_line(g: &GatewayState) -> String {
    if !g.running {
        return format!("gateway: not running (port {})\n", g.port);
    }
    let mut sessions: Vec<_> = g.sessions.iter().collect();
    sessions.sort_by_key(|s| std::cmp::Reverse(s.last_request));
    let sessions: Vec<_> = sessions
        .iter()
        .map(|s| format!("{} (last request {} ago)", or_none(&s.workspace), since(s.last_request)))
        .collect();
    let uptime = if g.uptime.is_empty() { "-" } else { &g.uptime };
    let count = sessions.len();
    let mut line = format!(
        "gateway: running on port {}, pid {}, up {uptime}; {count} session(s)",
        g.port, g.pid
    );
    if count > 0 {
        line += &format!(": {}", capped(sessions));
    }
    line + "\n"
}

/// How many sessions, bridges or scans the agent status names; the rest are
/// counted, so the tool result stays small on a busy machine.
const LISTED: usize = 5;

fn capped(mut items: Vec<String>) -> String {
    let more = items.len().saturating_sub(LISTED);
    if more > 0 {
        items.truncate(LISTED);
        items.push(format!("+{more} more"));
    }
    items.join("; ")
}

/// "2 (a; b)", or "0".
fn counted(items: Vec<String>) -> String {
    match items.len() {
        0 => "0".into(),
        n => format!("{n} ({})", capped(items)),
    }
}

/// Checks all remotes in parallel with a short timeout.
fn probe(remotes: &[Remote]) -> Vec<&'static str> {
    let reachable = |r: &Remote| {
        let asked = Client::within(&r.url, "", "", Duration::from_secs(3)).status();
        if asked.map_or_else(|e| status_of(&e).is_some(), |_| true) {
            "reachable"
        } else {
            "UNREACHABLE right now (VPN/network down?)"
        }
    };
    thread::scope(|s| {
        let probes: Vec<_> = remotes.iter().map(|r| s.spawn(move || reachable(r))).collect();
        probes
            .into_iter()
            .map(|p| p.join().unwrap_or("UNREACHABLE right now (VPN/network down?)"))
            .collect()
    })
}

fn project_text(e: &Env) -> String {
    let p = &e.project;
    let mut b = format!(
        "workspace root: {}\nproject key: {} (from {})\nproject name: {}\nscanner: {}\n",
        p.root.display(),
        p.key,
        p.key_source,
        p.name,
        p.build.name()
    );
    let has = |url: &str, token: &str, key: &str| {
        let c = Client::within(url, token, "", Duration::from_secs(5));
        match c.check("/api/components/show", &[("component", key)]) {
            Ok(()) => "has it",
            Err(e) if status_of(&e).is_some() => "doesn't have it (scan it / not analyzed there)",
            Err(_) => "unknown (server not running or unreachable)",
        }
    };
    let token = e.server.stored_token().unwrap_or_default();
    line!(b, "local server: {}", has(&e.cfg.server_url(), &token, &p.key));
    for r in remote::load(&e.cfg).unwrap_or_default() {
        let token = remote::token(&e.cfg, &r.name).unwrap_or_default();
        let key = r.project_key(&p.key);
        let has = has(&r.url, &token, key);
        if key == p.key {
            line!(b, "remote {}: {has}", r.name);
        } else {
            line!(b, "remote {}: {has} (as {key:?}, saved with remote sync --key)", r.name);
        }
    }
    b
}

fn scan_text(e: &Env, args: &Value) -> Result<String> {
    let scanner = Some(args["scanner"].as_str().unwrap_or_default()).filter(|s| !s.is_empty());
    let mut log = vec![];
    idle::touch(&e.cfg);
    let options = Options {
        scanner: scanner.unwrap_or_else(|| e.cfg.get(config::SCANNER)),
        tests: args["tests"]
            .as_bool()
            .unwrap_or_else(|| e.cfg.bool(config::SCAN_TESTS)),
        extra_args: &[],
        verbose: false,
        scanner_pid: None,
        out: &mut log,
    };
    let key = &e.project.key;
    if let Err(err) = run_gate(&e.cfg, &e.server, &e.project, options) {
        let log = String::from_utf8_lossy(&log);
        bail!("Scan of {key} failed: {err:#}\n\nLast output:\n{}", tail(&log, 40));
    }
    let admin = e.server.admin();
    let (mut summary, gate) = gate_summary(&admin, key);
    if let Some(new_code) = new_code::scan_line(&admin, key) {
        summary += &format!("\n{new_code}");
    }
    if gate == GATE_FAILED {
        let unsynced = scan_command::unsynced_remotes(&e.cfg, key, SystemTime::now());
        if let Some(first) = unsynced.first() {
            summary += &format!(
                "\nCI may judge this project with another gate or rule sets: sonarless_remote_sync with remote {:?} \
                 copies them ({}); offer it to the user, then scan again.{}",
                first.name,
                first.why,
                scan_command::also_unsynced(&unsynced)
            );
        }
    }
    Ok(format!(
        "Scanned {key}.\n{summary}\nThe SonarQube tools (server \"local\") now reflect this scan."
    ))
}

/// Describes the project's quality gate and returns its status ("" when unreadable).
fn gate_summary(c: &Client, key: &str) -> (String, String) {
    #[derive(Default, Deserialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Gate {
        project_status: Status,
    }
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Status {
        status: String,
        conditions: Vec<Condition>,
    }
    #[derive(Default, Deserialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Condition {
        metric_key: String,
        status: String,
        actual_value: String,
        error_threshold: String,
        comparator: String,
    }
    let gate: Gate = match c.get("/api/qualitygates/project_status", &[("projectKey", key)]) {
        Ok(gate) => gate,
        Err(e) => return (format!("Quality gate: unknown ({e:#})"), String::new()),
    };
    let gate = gate.project_status;
    let mut b = format!("Quality gate: {}", gate.status);
    for c in gate.conditions.iter().filter(|c| c.status == GATE_FAILED) {
        b += &format!(
            "\n  failing: {} = {} (threshold {} {})",
            c.metric_key, c.actual_value, c.comparator, c.error_threshold
        );
    }
    (b, gate.status)
}

fn new_code_text(e: &Env, args: &Value) -> Result<String> {
    let query = Query {
        server: arg(args, "server"),
        key: arg(args, "projectKey"),
        branch: arg(args, "branch"),
    };
    let remotes = Remotes {
        token: remote::token,
        not_found: |c, name, key, dir| {
            // The client keeps its token to itself: read the stored one again.
            let token = Config::load(None).and_then(|(cfg, _)| remote::token(&cfg, name));
            let api = remote::Api::new(&c.base_url, &token.unwrap_or_default());
            let suggestions = api.suggest(key, dir).unwrap_or_default();
            remote::not_found(
                name,
                key,
                &Resolution {
                    suggestions,
                    ..Resolution::default()
                },
            )
        },
    };
    new_code::answer(e, query, &remotes).map_err(|text| anyhow!(text))
}

/// What the workspace project is on a remote.
enum RemoteKey {
    /// Its key there, and what to tell the user about it.
    Known(String, Option<String>),
    /// Only a close match, which is good enough to read from; copying a gate and
    /// rule sets from another org's same-named project needs a yes first.
    Guessed(String),
}

/// Finds the workspace project on `r`. An `explicit` key must exist there and is
/// saved for the project; otherwise the saved key or the detected key must exist.
/// `fix` tells the user how to name the key when the project isn't found.
fn remote_key(cfg: &Config, r: &Remote, api: &remote::Api, e: &Env, explicit: &str, fix: &str) -> Result<RemoteKey> {
    let p = &e.project;
    let dir = p.root.file_name().unwrap_or_default().to_string_lossy();
    if explicit.is_empty() {
        let mapped = r.projects.get(&p.key).map(String::as_str);
        let res = api
            .resolve(mapped, &p.key, &dir)
            .with_context(|| format!("look up {:?} on {}", p.key, r.url))?;
        let note = |key: &str| {
            let lost = res.mapped_missing.as_ref()?;
            Some(format!(
                "note: the saved key {lost:?} is no longer on {}; using {key:?}.",
                r.name
            ))
        };
        return match &res.key {
            None => bail!("{}; {fix}", remote::not_found(&r.name, &p.key, &res)),
            Some((key, Found::Matched)) => Ok(RemoteKey::Guessed(key.clone())),
            Some((key, _)) => Ok(RemoteKey::Known(key.clone(), note(key))),
        };
    }
    let known = api
        .client
        .has_project(explicit)
        .with_context(|| format!("look up {explicit:?} on {}", r.url))?;
    if !known {
        let suggestions = api.suggest(explicit, &dir).unwrap_or_default();
        let res = Resolution {
            suggestions,
            ..Resolution::default()
        };
        bail!("{}", remote::not_found(&r.name, explicit, &res));
    }
    if explicit == r.project_key(&p.key) {
        return Ok(RemoteKey::Known(explicit.into(), None));
    }
    remote::set_project_key(cfg, &r.name, &p.key, explicit)?;
    let note = if explicit == p.key {
        format!(
            "Saved: on {} this project is {explicit:?} again, like here (mapping removed from remotes.json).",
            r.name
        )
    } else {
        format!(
            "Saved: on {} this project ({} here) is {explicit:?} (remotes.json); later syncs and the MCP tools use it.",
            r.name, p.key
        )
    };
    Ok(RemoteKey::Known(explicit.into(), Some(note)))
}

fn sync_text(e: &Env, args: &Value) -> Result<String> {
    let name = args["remote"].as_str().unwrap_or_default();
    let Ok(Some(r)) = remote::get(&e.cfg, name) else {
        bail!("No remote named {name:?}. {SECRETS_NOTE}");
    };
    let token = remote::token(&e.cfg, name)?;
    let p = &e.project;
    let api = remote::Api::new(&r.url, &token);
    let fix = "pass the right one as key (it is saved for this project)";
    let given = args["key"].as_str().unwrap_or_default();
    let (key, note) = match remote_key(&e.cfg, &r, &api, e, given, fix)? {
        RemoteKey::Known(key, note) => (key, note),
        RemoteKey::Guessed(key) => bail!(
            "{name} has no project {:?} (detected from {}); its only close match {key:?} was not synced. If it is this \
             project, confirm it with `sonarless-mcp remote sync {name} --key {key}` (saved for this project), or call \
             sonarless_remote_sync with key {key:?} once the user confirms it. Nothing was applied.",
            p.key,
            p.key_source
        ),
    };
    e.server
        .ensure()
        .map_err(|e| anyhow!("Local SonarQube didn't start: {e:#}"))?;
    let pair = Pair {
        remote: &Client::with_token(&r.url, &token),
        local: &e.server.admin(),
        remote_key: &key,
        local_key: &p.key,
        prefix: &r.name,
    };
    let (rep, result) = sync_project(&pair, &p.name);
    if let Err(err) = &result
        && nothing_applied(&rep)
    {
        bail!("Sync from {name} failed: {err:#}");
    }
    // Recorded once at least the quality gate was applied, so a scan stops
    // suggesting a sync.
    if (result.is_ok() || rep.gate.is_some())
        && let Err(err) = remote::mark_synced(&e.cfg, name, &p.key, SystemTime::now())
    {
        eprintln!("warning: could not record the sync: {err:#}");
    }
    let text = format!(
        "{}Synced {} from {name} ({}).\n{}",
        note.map(|n| n + "\n").unwrap_or_default(),
        p.key,
        r.url,
        report_text(&rep)
    );
    match result {
        Ok(()) => Ok(text + "Run sonarless_scan to see the project through these rules."),
        Err(err) => bail!("{text}Partly applied; problems: {err:#}\n"),
    }
}

fn nothing_applied(rep: &Report) -> bool {
    rep.gate.is_none() && rep.profiles.is_empty() && rep.profiles_same.is_empty() && rep.new_code.is_none()
}

fn report_text(rep: &Report) -> String {
    let mut b = format!("quality gate: {}\n", rep.gate.as_deref().unwrap_or_default());
    for s in &rep.gate_skipped {
        line!(b, "  skipped condition: {s}");
    }
    if !rep.profiles.is_empty() {
        line!(b, "rule sets: {}", rep.profiles.join(", "));
    }
    if !rep.profiles_same.is_empty() {
        line!(
            b,
            "rule sets already identical for {} languages",
            rep.profiles_same.len()
        );
    }
    for f in &rep.rule_failures {
        line!(b, "  {f}");
    }
    if let Some(new_code) = &rep.new_code {
        line!(b, "new code: {new_code}");
    }
    for s in &rep.profiles_skipped {
        line!(b, "  rule set not copied: {s}");
    }
    b
}

fn tail(text: &str, lines: usize) -> String {
    let all: Vec<_> = text.trim_end_matches('\n').split('\n').collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::Container;
    use crate::mcp::gateway::GatewaySession;
    use crate::mcp::shim::testing::{Answer, Http};
    use crate::project::Project;
    use crate::sonar::Server;

    fn env(dir: &std::path::Path, server: &str) -> Env {
        let mut cfg = Config::for_test(dir);
        cfg.set_for_test(config::SERVER_PORT, server.rsplit(':').next().unwrap());
        let (cfg, log): (_, crate::sonar::Log) = (Arc::new(cfg), Arc::new(|_| {}));
        Env {
            project: Project {
                root: "/src/billing".into(),
                key: "billing".into(),
                name: "Billing".into(),
                key_source: "pom.xml".into(),
                ..Project::default()
            },
            server: Server {
                cfg: cfg.clone(),
                log: log.clone(),
            },
            mcp: Container::local(cfg.clone(), log),
            cfg,
        }
    }

    /// A SonarQube that knows the project acme:billing.
    fn remote_sonar() -> Http {
        Http::serve(|r| match r.path() {
            "/api/components/show" if r.query("component") == "acme:billing" => Answer::json("{}"),
            "/api/components/search" => {
                Answer::json(r#"{"paging":{"total":1},"components":[{"key":"acme:billing","name":"Billing"}]}"#)
            }
            _ => Answer::status(404, "{}"),
        })
    }

    fn add_remote(e: &Env, url: &str) {
        let work = Remote {
            name: "work".into(),
            url: url.into(),
            port: 42300,
            ..Remote::default()
        };
        remote::add(&e.cfg, work, "tok").unwrap();
    }

    #[test]
    fn tools_depend_on_the_settings_remotes_and_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let mut e = env(dir.path(), "x:1");
        let names = |e: &Env| -> Vec<String> {
            let tools = agent_tools(e);
            tools
                .iter()
                .map(|t| t.definition["name"].as_str().unwrap().into())
                .collect()
        };
        assert_eq!(names(&e).len(), 6);
        add_remote(&e, "http://127.0.0.1:1");
        assert_eq!(names(&e)[6], "sonarless_remote_sync");
        let tools = agent_tools(&e);
        let schema = &tools[5].definition["inputSchema"];
        assert_eq!(schema["properties"]["server"]["enum"], json!(["local", "work"]));
        assert_eq!(tools[6].definition["inputSchema"]["required"], json!(["remote"]));
        assert_eq!(tools.iter().filter(|t| needs_no_workspace(t)).count(), 3);
        Arc::make_mut(&mut e.cfg).set_for_test(AGENT_TOOLS, "false");
        assert!(agent_tools(&e).is_empty());
    }

    #[test]
    fn a_close_key_is_never_synced_from_without_a_yes() {
        let dir = tempfile::tempdir().unwrap();
        let sonar = remote_sonar();
        let e = env(dir.path(), "x:1");
        add_remote(&e, &sonar.url);
        let refused = sync_text(&e, &json!({"remote": "work"})).unwrap_err().to_string();
        assert!(
            refused.contains("its only close match \"acme:billing\" was not synced"),
            "{refused}"
        );
        assert!(refused.contains("remote sync work --key acme:billing`"), "{refused}");
        assert!(refused.ends_with("Nothing was applied."), "{refused}");

        let r = remote::get(&e.cfg, "work").unwrap().unwrap();
        let api = remote::Api::new(&r.url, "tok");
        let find = |r: &Remote, key: &str| {
            remote_key(&e.cfg, r, &api, &e, key, "FIX").map(|k| match k {
                RemoteKey::Known(key, note) => (key, note),
                RemoteKey::Guessed(key) => panic!("guessed {key}"),
            })
        };
        let (key, note) = find(&r, "acme:billing").unwrap();
        assert_eq!(key, "acme:billing");
        assert_eq!(
            note.unwrap(),
            "Saved: on work this project (billing here) is \"acme:billing\" (remotes.json); later syncs and the MCP \
             tools use it."
        );
        let r = remote::get(&e.cfg, "work").unwrap().unwrap();
        assert_eq!(find(&r, "").unwrap(), ("acme:billing".into(), None));
        assert_eq!(find(&r, "acme:billing").unwrap(), ("acme:billing".into(), None));
        let missing = find(&r, "acme:biling").unwrap_err().to_string();
        assert_eq!(
            missing,
            "project \"acme:biling\" is not on server \"work\"; closest keys there: acme:billing"
        );
        let unknown = sync_text(&e, &json!({"remote": "ci"})).unwrap_err().to_string();
        assert!(
            unknown.starts_with("No remote named \"ci\". Adding a remote"),
            "{unknown}"
        );
    }

    #[test]
    fn a_project_is_looked_up_on_every_server() {
        let dir = tempfile::tempdir().unwrap();
        let (sonar, closed) = (remote_sonar(), Http::closed());
        let e = env(dir.path(), &closed);
        add_remote(&e, &sonar.url);
        let start = "workspace root: /src/billing\nproject key: billing (from pom.xml)\nproject name: Billing\n\
                     scanner: cli\nlocal server: unknown (server not running or unreachable)\nremote work: ";
        let missing = "doesn't have it (scan it / not analyzed there)\n";
        assert_eq!(project_text(&e), format!("{start}{missing}"));
        remote::set_project_key(&e.cfg, "work", "billing", "acme:billing").unwrap();
        let mapped = "has it (as \"acme:billing\", saved with remote sync --key)\n";
        assert_eq!(project_text(&e), format!("{start}{mapped}"));
        let remotes = remote::load(&e.cfg).unwrap();
        assert_eq!(probe(&remotes), ["reachable"]);
    }

    #[test]
    fn a_failing_gate_names_its_conditions() {
        let sonar = Http::serve(|_| {
            Answer::json(
                r#"{"projectStatus":{"status":"ERROR","conditions":[
                {"metricKey":"new_coverage","status":"ERROR","actualValue":"10","errorThreshold":"80","comparator":"LT"},
                {"metricKey":"ncloc","status":"OK"}]}}"#,
            )
        });
        let (text, status) = gate_summary(&Client::with_token(&sonar.url, "t"), "k");
        assert_eq!(status, "ERROR");
        assert_eq!(
            text,
            "Quality gate: ERROR\n  failing: new_coverage = 10 (threshold LT 80)"
        );
        let (text, status) = gate_summary(&Client::with_token(&Http::closed(), "t"), "k");
        assert!(text.starts_with("Quality gate: unknown (") && status.is_empty());
    }

    #[test]
    fn long_lists_name_the_latest_and_count_the_rest() {
        let now = SystemTime::now();
        let sessions = (0..9).map(|i| GatewaySession {
            workspace: format!("/ws/s{}", 8 - i),
            last_request: Some(now - Duration::from_secs(60 * (8 - i))),
            streams: 0,
        });
        let mut g = GatewayState {
            running: true,
            port: 9,
            pid: 7,
            sessions: sessions.collect(),
            ..GatewayState::default()
        };
        let line = gateway_line(&g);
        assert!(
            line.starts_with("gateway: running on port 9, pid 7, up -; 9 session(s): /ws/s0 (last request 0s ago); "),
            "{line}"
        );
        assert!(
            line.contains("/ws/s4 (") && line.ends_with(" ago); +4 more\n"),
            "{line}"
        );
        g.running = false;
        assert_eq!(gateway_line(&g), "gateway: not running (port 9)\n");
        assert_eq!(counted(vec![]), "0");
        assert_eq!(counted(vec!["a".into(), "b".into()]), "2 (a; b)");
        assert_eq!(tail("1\n2\n3\n", 2), "2\n3");
    }

    #[test]
    fn a_draft_is_taken_from_what_feedback_shows() {
        let shown =
            "This is exactly what would be sent to X as a new issue:\n\nTitle: T\n\nbody\n(end of the issue)\n\nNote";
        assert_eq!(drafted(shown), Some("Title: T\n\nbody\n"));
        assert_eq!(drafted("error"), None);
        let dir = tempfile::tempdir().unwrap();
        let e = env(dir.path(), "x:1");
        let security = feedback_text(&e, &json!({"kind": "security"})).unwrap();
        assert!(security.contains("sonarless-mcp/security/advisories/new (see SECURITY.md)"));
        assert!(feedback_text(&e, &json!({"title": " "})).is_err());
    }
}
