//! `remote`: the remote SonarQube servers the MCP tools can also query.
use super::{Env, Verb, dir_arg, skill, text};
use crate::clients::{self, find_sonarqube_credentials};
use crate::config::{Config, env_var};
use crate::docker;
use crate::http;
use crate::project::Project;
use crate::remote::{self, Api, Found, Remote, Resolution};
use crate::sonar::Client;
use crate::sonar::api::Reach;
use crate::sonar::sync::{Pair, Report, sync_project};
use anyhow::{Context, Result, bail};
use clap::{Arg, ArgAction, ArgMatches, Command};
use std::fmt;
use std::io::{IsTerminal, Read};
use std::thread;
use std::time::{Duration, SystemTime};

pub const VERB: Verb = Verb {
    command,
    run: |args| match args.subcommand() {
        Some(("add", args)) => add(args),
        Some(("update", args)) => update(args),
        Some(("list", _)) => list(),
        Some(("remove", args)) => remove(args),
        Some(("import", args)) => import(args),
        Some((_, args)) => sync(args),
        None => skill::print_help(command()),
    },
};

fn command() -> Command {
    let name = || Arg::new("name").value_name("name").required(true);
    let option = |name: &'static str, help: &'static str| Arg::new(name).long(name).value_name(name).help(help);
    let switch =
        |name: &'static str, help: &'static str| Arg::new(name).long(name).action(ArgAction::SetTrue).help(help);
    const BRANCH: &str = "default branch for tools that take one (e.g. develop)";
    Command::new("remote")
        .about("Manage remote SonarQube servers the MCP tools can also query")
        .long_about(
            "\
Add remote SonarQube servers (e.g. your company's CI server) next to the local
one. Every tool that reads SonarQube then takes an optional \"server\" argument:
\"local\" (default, your working copy) or a remote's name (what CI found). Tools
default to the workspace's project key and the remote's branch.

Settings live in remotes.json in the config dir; each token in its own private
file (never in remotes.json).",
        )
        .subcommand(
            Command::new("add")
                .about("Add or update a remote (token from --token-stdin, $SONARLESS_REMOTE_TOKEN or a prompt)")
                .arg(name())
                .arg(option("url", "SonarQube URL, e.g. https://sonar.example.com").required(true))
                .arg(option("branch", BRANCH))
                .arg(switch("token-stdin", "read the token from stdin")),
        )
        .subcommand(
            Command::new("import")
                .about("Add a remote from a SonarQube MCP server already configured in an AI client")
                .long_about(
                    "\
Look for a SonarQube MCP entry in your AI clients that isn't sonarless-mcp but
has SONARQUBE_URL and SONARQUBE_TOKEN (for example a docker-based \"sonarqube\"
server in VS Code or Cursor) and add it as a remote. The client entry is left
as is.",
                )
                .arg(name())
                .arg(option("branch", BRANCH)),
        )
        .subcommand(
            Command::new("list")
                .about("List remotes")
                .arg(Arg::new("ignored").num_args(0..).hide(true)), // as the Go CLI did
        )
        .subcommand(
            Command::new("remove")
                .about("Remove a remote, its token and its MCP container")
                .arg(name()),
        )
        .subcommand(
            Command::new("sync")
                .about("Make local scans judge the project like the remote (quality gate, rule sets, new code)")
                .long_about(
                    "\
Copy the remote server's quality gate, the quality profiles (rule sets) the
project uses there and its new-code definition to the local server, and apply
them to the project. Local scans then pass or fail on the same conditions as CI.

Copies are named \"<remote>: <name>\" so nothing local or built-in is changed;
built-in profiles identical on both servers (same SonarQube version) are kept
as they are. Run it again any time to pick up changes on the remote.

When the remote knows the project under another key than the detected one,
--key <key> names it; the mapping is saved in remotes.json for this project
and remote, so later syncs and the MCP tools (server: <name>) use it too.
Without --key, a project the remote doesn't know is looked up among its
projects and nothing is applied: a single strong match is printed with the
--key command that confirms it, otherwise the closest keys are listed.",
                )
                .arg(name())
                .arg(dir_arg("dir"))
                .arg(option(
                    "key",
                    "the project's key on the remote, when it differs from the detected one (saved)",
                )),
        )
        .subcommand(
            Command::new("update")
                .about("Change a remote's URL, branch and/or token, keeping everything else")
                .long_about(
                    "\
Change only what you pass: --url (e.g. the server moved), --branch, and/or
--token (asks for the new token with hidden input; --token-stdin or
$SONARLESS_REMOTE_TOKEN also work). A changed URL or token is verified against
the server; if it's unreachable (VPN down) the change is saved with a warning.",
                )
                .arg(name())
                .arg(option("url", "new SonarQube URL"))
                .arg(option(
                    "branch",
                    "new default branch (\"\" for the server's main branch)",
                ))
                .arg(switch("token", "replace the token (hidden prompt)"))
                .arg(switch("token-stdin", "replace the token, read from stdin")),
        )
}

fn named(args: &ArgMatches) -> &str {
    text(args, "name").unwrap_or_default()
}

fn add(args: &ArgMatches) -> Result<()> {
    let cfg = Env::machine()?.cfg;
    let name = named(args);
    if remote::get(&cfg, name)?.is_some() {
        bail!(
            "remote {name:?} already exists; change it with `sonarless-mcp remote update {name} --url ... / --token / --branch ...`"
        );
    }
    let token = read_token(args.get_flag("token-stdin"))?;
    let given = |name| text(args, name).unwrap_or_default().to_owned();
    let r = Remote {
        name: name.into(),
        url: given("url"),
        branch: given("branch"),
        ..Remote::default()
    };
    println!("{}", save(&cfg, r, &token)?);
    Ok(())
}

fn update(args: &ArgMatches) -> Result<()> {
    let cfg = Env::machine()?.cfg;
    let name = named(args);
    let Some(mut r) = remote::get(&cfg, name)? else {
        bail!("no remote named {name:?}; add it with `sonarless-mcp remote add {name} --url ...`");
    };
    let (url, branch) = (text(args, "url"), text(args, "branch"));
    let stdin = args.get_flag("token-stdin");
    let new_token = stdin || args.get_flag("token");
    let token = if new_token {
        read_token(stdin)?
    } else {
        remote::token(&cfg, name)?
    };
    if url.is_none() && branch.is_none() && !new_token {
        bail!("nothing to update: pass --url, --branch and/or --token");
    }
    if let Some(url) = url {
        r.url = url.into();
    }
    if let Some(branch) = branch {
        r.branch = branch.into();
    }
    // The remote's MCP container points at the old URL; it is recreated on next use
    // (its spec includes the URL).
    println!("{}", save(&cfg, r, &token)?);
    Ok(())
}

/// Checks a remote with its token, saves both and says so.
fn save(cfg: &Config, r: Remote, token: &str) -> Result<String> {
    let client = Client::within(r.url.trim_end_matches('/'), token, "", Duration::from_secs(30));
    // Offline or VPN down: save now, verify on first use.
    let reachable = match client.reach() {
        Reach::Up => true,
        Reach::BadRedirect(why) => bail!(why),
        Reach::Down => false,
    };
    if reachable {
        match client.check_auth() {
            Ok(true) => {}
            Ok(false) => bail!("{} rejected the token", r.url),
            Err(e) => match http::redirect_problem(&e) {
                Some(why) => bail!(why),
                None => return Err(e.context(format!("could not check the token on {}", r.url))),
            },
        }
    }
    let existed = remote::get(cfg, &r.name).is_ok_and(|r| r.is_some());
    let url = r.url.clone();
    let saved = remote::add(cfg, r, token)?;
    let mut said = String::new();
    if !reachable {
        said = format!(
            "warning: {url} is unreachable right now (VPN or network down?); saved without verifying the token.\n"
        );
    }
    let verb = if existed { "Updated" } else { "Added" };
    said += &format!("{verb} remote {:?} ({}", saved.name, saved.url);
    if !saved.branch.is_empty() {
        said += &format!(", branch {}", saved.branch);
    }
    said += &format!(
        "). MCP tools now accept server: {:?}; running AI clients see it on their next request.",
        saved.name
    );
    Ok(said)
}

fn list() -> Result<()> {
    let cfg = Env::machine()?.cfg;
    let remotes = remote::load(&cfg)?;
    if remotes.is_empty() {
        println!("No remotes. Add one with `sonarless-mcp remote add <name> --url <url>`.");
        return Ok(());
    }
    for (r, reach) in remotes.iter().zip(reach(&remotes)) {
        let state = match reach {
            Reach::Up => "reachable",
            Reach::BadRedirect(_) => "bad redirect",
            Reach::Down => "unreachable",
        };
        let branch = if r.branch.is_empty() {
            "(main branch)"
        } else {
            &r.branch
        };
        println!("{:<12} {state:<12} {:<48} {branch}", r.name, r.url);
        if let Reach::BadRedirect(why) = reach {
            println!("{:<12} {why}", "");
        }
    }
    Ok(())
}

/// Whether each remote answers right now, asked at once with a short timeout:
/// offline remotes are normal.
pub fn reach(remotes: &[Remote]) -> Vec<Reach> {
    let probe = |r: &Remote| Client::within(&r.url, "", "", Duration::from_secs(3)).reach();
    thread::scope(|s| {
        let probes: Vec<_> = remotes.iter().map(|r| s.spawn(move || probe(r))).collect();
        probes.into_iter().map(|p| p.join().unwrap_or(Reach::Down)).collect()
    })
}

fn remove(args: &ArgMatches) -> Result<()> {
    let cfg = Env::machine()?.cfg;
    let name = named(args);
    remote::remove(&cfg, name)?;
    let _ = docker::remove(&format!("{}-{name}", cfg.mcp_container()));
    println!("Removed remote {name}.");
    Ok(())
}

fn import(args: &ArgMatches) -> Result<()> {
    let cfg = Env::machine()?.cfg;
    let Some(found) = find_sonarqube_credentials(&clients::Env::real()).into_iter().next() else {
        bail!("no SonarQube MCP entry with SONARQUBE_URL and SONARQUBE_TOKEN found in your AI clients");
    };
    println!("Found {} in {} ({})", found.url, found.client, found.file.display());
    let token = valid_token(&found.token)?;
    let r = Remote {
        name: named(args).into(),
        url: found.url,
        branch: text(args, "branch").unwrap_or_default().into(),
        ..Remote::default()
    };
    println!("{}", save(&cfg, r, token)?);
    Ok(())
}

fn sync(args: &ArgMatches) -> Result<()> {
    let e = Env::project(text(args, "dir").filter(|d| !d.is_empty()))?;
    let name = named(args);
    let r = remote::get(&e.cfg, name)?.with_context(|| format!("no remote named {name:?}"))?;
    let api = Api::new(&r.url, &remote::token(&e.cfg, name)?);
    let p = &e.project;
    let key = text(args, "key").unwrap_or_default();
    let fix = "pass the right one with --key <key> (saved for this project)";
    let (remote_key, note) = remote_project(&e.cfg, &r, &api, p, key, fix)?;
    if let Some(note) = note {
        println!("{note}");
    }
    e.server.ensure()?;
    let from = if remote_key == p.key {
        format!("{}) from {}", p.key_source, r.url)
    } else {
        format!("{}; {remote_key} on {})", p.key_source, r.url)
    };
    println!("Syncing {} ({from} to the local server...", p.key);
    let (rep, result) = apply(&e, &r, &api, &remote_key)?;
    print!("{}", describe(&rep));
    if let Err(err) = result {
        bail!("partly applied (above): {err:#}");
    }
    println!("Run `sonarless-mcp scan` to see the project through the remote's rules.");
    Ok(())
}

/// Syncs the workspace project from `remote_key` on `r` and records it. An error
/// means nothing was applied; the inner one goes with what was.
pub fn apply(e: &Env, r: &Remote, api: &Api, remote_key: &str) -> Result<(Report, Result<()>)> {
    let pair = Pair {
        remote: &api.client,
        local: &e.server.admin(),
        remote_key,
        local_key: &e.project.key,
        prefix: &r.name,
    };
    let (rep, result) = sync_project(&pair, &e.project.name);
    if let Err(err) = result {
        // The parts are independent, so their errors come with a report; any other
        // one ended the sync before the first part.
        let text = err.to_string();
        let parts = ["quality gate: ", "quality profiles: ", "new code definition: "];
        if !parts.iter().any(|part| text.starts_with(part)) {
            return Err(err);
        }
        if rep.gate.is_some() {
            mark_synced(e, &r.name);
        }
        return Ok((rep, Err(err)));
    }
    mark_synced(e, &r.name);
    Ok((rep, Ok(())))
}

/// Records a sync that applied at least the quality gate, so `scan` stops
/// suggesting one.
fn mark_synced(e: &Env, name: &str) {
    if let Err(err) = remote::mark_synced(&e.cfg, name, &e.project.key, SystemTime::now()) {
        eprintln!("warning: could not record the sync: {err:#}");
    }
}

fn describe(rep: &Report) -> String {
    let mut s = format!("  quality gate:  {}\n", rep.gate.as_deref().unwrap_or_default());
    for skipped in &rep.gate_skipped {
        s += &format!("    skipped condition: {skipped}\n");
    }
    if !rep.profiles.is_empty() {
        s += &format!("  rule sets:     {}\n", rep.profiles.join(", "));
    }
    if !rep.profiles_same.is_empty() {
        s += &format!(
            "  rule sets already identical (built-in, SonarQube {}): {} languages\n",
            rep.local_version,
            rep.profiles_same.len()
        );
    }
    for failure in &rep.rule_failures {
        s += &format!("    {failure}\n");
    }
    if let Some(new_code) = &rep.new_code {
        s += &format!("  new code:      {new_code}\n");
    }
    if rep.remote_version != rep.local_version {
        s += &format!(
            "  note: remote runs SonarQube {}, local {}; set SONARLESS_SONARQUBE_VERSION to match for identical analyzers\n",
            rep.remote_version, rep.local_version
        );
    }
    for skipped in &rep.profiles_skipped {
        s += &format!("    rule set not copied: {skipped}\n");
    }
    s
}

/// A key only guessed by closest match, which the user has to confirm.
#[derive(Debug)]
pub struct Unconfirmed {
    message: String,
    pub key: String,
}

impl fmt::Display for Unconfirmed {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Unconfirmed {}

/// Finds the workspace project `p` on remote `r` and returns its key there, with a
/// note for the user when something needs saying. `explicit` (--key) must exist on
/// the remote and is saved for `p`; otherwise the saved key or the detected key must
/// exist there. A key only guessed by closest match is never synced from: the error
/// names the command that confirms it. `fix` tells the user how to
/// name the key when the project isn't found.
pub fn remote_project(
    cfg: &Config,
    r: &Remote,
    api: &Api,
    p: &Project,
    explicit: &str,
    fix: &str,
) -> Result<(String, Option<String>)> {
    let dir = p.root.file_name().unwrap_or_default().to_string_lossy();
    let looked_up = |key: &str| format!("look up {key:?} on {}", r.url);
    if !explicit.is_empty() {
        if !api.client.has_project(explicit).with_context(|| looked_up(explicit))? {
            let near = Resolution {
                suggestions: api.suggest(explicit, &dir).unwrap_or_default(),
                ..Resolution::default()
            };
            bail!(remote::not_found(&r.name, explicit, &near));
        }
        if explicit == r.project_key(&p.key) {
            return Ok((explicit.into(), None));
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
        return Ok((explicit.into(), Some(note)));
    }
    let mapped = r.projects.get(&p.key).map(String::as_str);
    let res = api.resolve(mapped, &p.key, &dir).with_context(|| looked_up(&p.key))?;
    match &res.key {
        None => bail!("{}; {fix}", remote::not_found(&r.name, &p.key, &res)),
        // A close match is only good enough to read from; copying a gate and rule
        // sets from another org's same-named project needs a yes first.
        Some((key, Found::Matched)) => bail!(Unconfirmed {
            message: format!(
                "{0} has no project {1:?} (detected from {2}); its only close match {key:?} was not synced. \
                 If it is this project, confirm it with `sonarless-mcp remote sync {0} --key {key}` (saved for this project)",
                r.name, p.key, p.key_source
            ),
            key: key.clone(),
        }),
        Some((key, _)) => {
            let note = res.mapped_missing.as_ref().map(|gone| {
                format!(
                    "note: the saved key {gone:?} is no longer on {}; using {key:?}.",
                    r.name
                )
            });
            Ok((key.clone(), note))
        }
    }
}

/// A token from stdin, $SONARLESS_REMOTE_TOKEN or a hidden prompt. Ctrl+C at the
/// prompt cancels cleanly: the terminal's echo is restored and nothing is saved.
fn read_token(from_stdin: bool) -> Result<String> {
    const MAX: u64 = 1 << 20;
    let token = if from_stdin {
        let mut token = vec![];
        std::io::stdin().lock().take(MAX).read_to_end(&mut token)?;
        String::from_utf8_lossy(&token).into_owned()
    } else if let Some(token) = env_var("SONARLESS_REMOTE_TOKEN") {
        token
    } else if std::io::stdin().is_terminal() {
        #[cfg(unix)]
        let _interrupt = catch_interrupt()?;
        eprint!("SonarQube token (input hidden, Ctrl+C to cancel): ");
        match rpassword::read_password() {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => bail!("cancelled; nothing was saved"),
            token => token?,
        }
    } else {
        bail!("no token: use --token-stdin, $SONARLESS_REMOTE_TOKEN or run in a terminal");
    };
    valid_token(&token).map(Into::into)
}

/// Keeps Ctrl+C from ending the process while the result lives, so the prompt can
/// say that nothing was saved.
#[cfg(unix)]
fn catch_interrupt() -> Result<impl Sized> {
    use tokio::signal::unix::{SignalKind, signal};
    let runtime = tokio::runtime::Builder::new_current_thread().enable_io().build()?;
    let interrupt = {
        let _inside = runtime.enter();
        signal(SignalKind::interrupt())?
    };
    Ok((interrupt, runtime))
}

/// Rejects empty or mangled input (whitespace, control characters, too short)
/// before anything is saved.
fn valid_token(token: &str) -> Result<&str> {
    let token = token.trim();
    if token.is_empty() {
        bail!("empty token; nothing was saved");
    }
    if token.contains(|c| c <= ' ' || c == '\x7f') {
        bail!("token contains spaces or control characters; nothing was saved");
    }
    if token.starts_with("sqa_") || token.starts_with("sqp_") {
        bail!(
            "that's an analysis token (sqa_/sqp_): it can only submit scans, not read results; \
             create a User token (squ_) under My Account > Security instead; nothing was saved"
        );
    }
    if token.len() < 16 {
        bail!(
            "token is too short ({} characters) to be a SonarQube token; nothing was saved",
            token.len()
        );
    }
    Ok(token)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::shim::testing::{Answer, Http};
    use serde_json::json;

    const TOKEN: &str = "squ_0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn only_a_user_token_is_taken() {
        for bad in [
            "",
            "   ",
            "work",
            "abc def ghi jkl mno",
            "squ_abcdef\x03ghijklmnop",
            "short-token",
            "sqa_0123456789abcdef0123456789abcdef01234567",
            "sqp_0123456789abcdef0123456789abcdef01234567",
        ] {
            assert!(valid_token(bad).is_err(), "{bad:?}");
        }
        assert_eq!(valid_token(&format!("  {TOKEN}\n")).unwrap(), TOKEN);
    }

    const KEYS: &[&str] = &["com.acme:billing-service", "com.acme:billing-ui", "com.acme:ledger"];

    /// A remote SonarQube that knows `KEYS`, saved as "work".
    fn work(dir: &tempfile::TempDir) -> (Config, Remote, Api) {
        let http = Http::serve(|r| match r.path() {
            "/api/components/show" if KEYS.contains(&&*r.query("component")) => Answer::json("{}"),
            "/api/components/search" => {
                let refs: Vec<_> = KEYS.iter().map(|k| json!({"key": k, "name": k})).collect();
                Answer::json(json!({"paging": {"total": KEYS.len()}, "components": refs}).to_string())
            }
            _ => Answer::status(404, r#"{"errors":[{"msg":"not found"}]}"#),
        });
        let cfg = Config::for_test(dir.path());
        let r = Remote {
            name: "work".into(),
            url: http.url.clone(),
            port: 42300,
            ..Remote::default()
        };
        let r = remote::add(&cfg, r, TOKEN).unwrap();
        (cfg, r, Api::new(&http.url, "t"))
    }

    fn project(name: &str) -> Project {
        Project {
            root: format!("/ws/{name}").into(),
            key: name.into(),
            key_source: "directory name".into(),
            ..Project::default()
        }
    }

    #[test]
    fn a_guessed_key_is_never_synced_from() {
        let dir = tempfile::tempdir().unwrap();
        let (cfg, r, api) = work(&dir);
        let e = remote_project(&cfg, &r, &api, &project("billing-service"), "", "fix").unwrap_err();
        assert_eq!(
            e.to_string(),
            "work has no project \"billing-service\" (detected from directory name); its only close match \
             \"com.acme:billing-service\" was not synced. If it is this project, confirm it with `sonarless-mcp \
             remote sync work --key com.acme:billing-service` (saved for this project)"
        );
        let e = remote_project(&cfg, &r, &api, &project("billing"), "", "pass --key").unwrap_err();
        assert!(
            e.to_string()
                .contains("closest keys there: com.acme:billing-ui, com.acme:billing-service; pass --key"),
            "{e}"
        );
        assert!(remote::get(&cfg, "work").unwrap().unwrap().projects.is_empty());
    }

    #[test]
    fn a_named_key_is_checked_saved_and_used_again() {
        let dir = tempfile::tempdir().unwrap();
        let (cfg, r, api) = work(&dir);
        let p = project("billing");
        let e = remote_project(&cfg, &r, &api, &p, "com.acme:legder", "fix").unwrap_err();
        assert!(
            e.to_string()
                .contains("\"com.acme:legder\" is not on server \"work\"; closest keys there: com.acme:ledger"),
            "{e}"
        );
        assert!(remote::get(&cfg, "work").unwrap().unwrap().projects.is_empty());

        let (key, note) = remote_project(&cfg, &r, &api, &p, "com.acme:billing-ui", "fix").unwrap();
        assert_eq!(key, "com.acme:billing-ui");
        assert!(
            note.unwrap()
                .starts_with("Saved: on work this project (billing here) is")
        );
        let r = remote::get(&cfg, "work").unwrap().unwrap();
        let again = remote_project(&cfg, &r, &api, &p, "", "fix").unwrap();
        assert_eq!(again, ("com.acme:billing-ui".into(), None));
    }

    #[test]
    fn a_remote_is_verified_when_it_answers_and_saved_when_it_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::for_test(dir.path());
        let sonar = |valid: bool| {
            Http::serve(move |r| match r.path() {
                "/api/system/status" => Answer::json(r#"{"status":"UP"}"#),
                _ => Answer::json(format!(r#"{{"valid":{valid}}}"#)),
            })
            .url
        };
        let remote = |url: &str| Remote {
            name: "ci".into(),
            url: url.into(),
            branch: "develop".into(),
            port: 42301,
            ..Remote::default()
        };
        let bad = sonar(false);
        let e = save(&cfg, remote(&bad), TOKEN).unwrap_err();
        assert_eq!(e.to_string(), format!("{bad} rejected the token"));
        assert!(remote::get(&cfg, "ci").unwrap().is_none());

        let good = sonar(true);
        assert_eq!(
            save(&cfg, remote(&good), TOKEN).unwrap(),
            format!(
                "Added remote \"ci\" ({good}, branch develop). MCP tools now accept server: \"ci\"; \
                 running AI clients see it on their next request."
            )
        );
        let offline = Http::closed();
        let said = save(&cfg, remote(&offline), TOKEN).unwrap();
        assert!(
            said.starts_with(&format!("warning: {offline} is unreachable")),
            "{said}"
        );
        assert!(said.contains("\nUpdated remote \"ci\""), "{said}");
        let nowhere = Http::serve(|_| Answer::Redirect("http:///x")).url;
        let e = save(&cfg, remote(&nowhere), TOKEN).unwrap_err().to_string();
        assert!(e.contains("redirects to an unusable address"), "{e}");
        let states = reach(&[remote(&good), remote(&offline), remote(&nowhere)]);
        assert!(
            matches!(&states[..], [Reach::Up, Reach::Down, Reach::BadRedirect(why)] if *why == e),
            "{states:?}"
        );
    }
}
