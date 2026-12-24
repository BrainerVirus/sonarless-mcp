//! `feedback`: drafts a GitHub issue, scrubbed, and sends it only after a yes.
use super::doctor::{self, confirm};
use super::scrub::{Known, Scrubber};
use super::{Env, Verb, text};
use crate::clients::{json, shell_quote};
use crate::config::{self, env_var, home_dir};
use crate::files;
use crate::http::encode;
use crate::process;
use crate::remote;
use crate::update::{self, ARCH, OS, REPO};
use anyhow::{Context, Result, bail};
use clap::{Arg, ArgAction, ArgMatches, Command};
use serde::Deserialize;
use serde_json::Value;
use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime};
use std::{fs, thread};

pub const VERB: Verb = Verb { command, run };

/// Security reports never go to a public issue.
const KINDS: [&str; 4] = ["bug", "question", "idea", "security"];

/// The longest prefilled issues/new URL feedback opens; longer ones are cut by
/// browsers or GitHub, so the body goes to a file.
const MAX_ISSUE_URL: usize = 8000;

/// Follows the printed body (which ends in a newline).
const END_OF_ISSUE: &str = "(end of the issue)";

fn repo_url() -> String {
    format!("https://github.com/{REPO}")
}

fn advisory_url() -> String {
    format!("{}/security/advisories/new", repo_url())
}

fn command() -> Command {
    let option = |name: &'static str, help: &'static str| Arg::new(name).long(name).value_name(name).help(help);
    let switch =
        |name: &'static str, help: &'static str| Arg::new(name).long(name).action(ArgAction::SetTrue).help(help);
    Command::new("feedback")
        .about("Report a bug, ask a question or suggest an idea on GitHub (shows exactly what is sent first)")
        .long_about(format!(
            "\
Draft a GitHub issue for {REPO}: a title, the kind, what
happened and what you expected, the sonarless-mcp version, OS and
architecture, and the `sonarless-mcp doctor --json` report. Without the flags it asks
for them in a terminal.

Before anything leaves the machine the draft is scrubbed: the home directory
becomes ~, your user and host names (in any case), the project's path, folder
and key, remote names in the doctor report, git remotes and the host of every
URL other than localhost and github.com become placeholders, and tokens,
passwords, e-mail addresses and IP addresses other than loopback are removed.
A host or remote name you type yourself is not recognized, so check the
printed title and body: they are exactly what is sent, then it asks y/N;
without a terminal --yes is required, and --dry-run only prints.

It posts with the GitHub CLI (`gh issue create`) when gh is installed and
logged in; otherwise it opens the prefilled issue page in the browser. A body
too long for a URL is saved to a file for you to paste.

Security problems are never posted publicly: --kind security prints the link
to report one privately instead."
        ))
        .after_long_help(
            "\
Examples:
  sonarless-mcp feedback
  sonarless-mcp feedback --kind bug --title \"scan fails on Gradle 9\" --actual \"...\" --expected \"...\"
  sonarless-mcp feedback --kind idea --title \"...\" --dry-run",
        )
        .arg(option(
            "actual",
            "what happened (bug), or the question or idea in detail",
        ))
        .arg(switch("dry-run", "print exactly what would be sent, send nothing"))
        .arg(option("expected", "what you expected to happen (bug)"))
        .arg(option(
            "kind",
            "bug, question or idea (security: prints the private advisory link)",
        ))
        .arg(option("title", "the issue title"))
        .arg(switch("yes", "send without asking (required without a terminal)").short('y'))
}

fn run(args: &ArgMatches) -> Result<()> {
    let given = |name| text(args, name).unwrap_or_default().to_owned();
    let said = Said {
        kind: given("kind"),
        title: given("title"),
        actual: given("actual"),
        expected: given("expected"),
    };
    let mut out = io::stdout();
    if said.kind == "security" {
        return refuse_security(&mut out);
    }
    let e = Env::project(None)?;
    Desk::real(&e).feedback(
        said,
        args.get_flag("yes"),
        args.get_flag("dry-run"),
        &mut io::stdin().lock(),
        &mut out,
    )
}

fn refuse_security(out: &mut dyn Write) -> Result<()> {
    writeln!(
        out,
        "Security problems are reported privately, never in a public issue:\n  {}\n(see SECURITY.md). feedback does not post them.",
        advisory_url()
    )?;
    bail!("refusing to post a security report publicly; use the private advisory link above")
}

/// What the user says.
#[derive(Clone, Default)]
struct Said {
    kind: String,
    title: String,
    actual: String,
    expected: String,
}

/// The running build, as the issue names it.
struct Build {
    version: &'static str,
    commit: &'static str,
    date: &'static str,
    rust: &'static str,
}

type Open<'a> = Box<dyn Fn(&str) -> io::Result<()> + 'a>;

/// What feedback reaches outside itself; tests replace it.
struct Desk<'a> {
    /// The gh program, if installed.
    gh: Option<PathBuf>,
    /// Opens a URL in the browser.
    open: Open<'a>,
    /// The doctor report as JSON.
    doctor: Box<dyn Fn() -> Result<String> + 'a>,
    scrub: Scrubber,
    build: Build,
    /// Where a body too long for a URL is saved.
    save_dir: PathBuf,
    now: SystemTime,
    /// Whether a person can answer questions.
    tty: bool,
}

impl<'a> Desk<'a> {
    fn real(e: &'a Env) -> Self {
        Self {
            gh: files::look_path("gh"),
            open: Box::new(open_browser),
            doctor: Box::new(|| doctor::report_json(e)),
            scrub: Scrubber::new(known(e)),
            build: Build {
                version: crate::version(),
                commit: env!("SONARLESS_BUILD_COMMIT"),
                date: env!("SONARLESS_BUILD_DATE"),
                rust: env!("SONARLESS_BUILD_RUSTC"),
            },
            save_dir: e.cfg.cache_dir.clone(),
            now: SystemTime::now(),
            tty: io::stdin().is_terminal(),
        }
    }

    fn feedback(
        mut self,
        mut said: Said,
        yes: bool,
        dry_run: bool,
        input: &mut dyn BufRead,
        out: &mut dyn Write,
    ) -> Result<()> {
        ask(&mut said, self.tty, input, out)?;
        if said.kind == "security" {
            return refuse_security(out);
        }
        let (title, body) = self.draft(&said)?;
        writeln!(
            out,
            "This is exactly what would be sent to {} as a new issue:\n\nTitle: {title}\n\n{body}{END_OF_ISSUE}\n\n\
             Placeholders replace what was recognized; a host or remote name you typed may remain: \
             check the text above before sending.",
            repo_url()
        )?;
        if dry_run {
            writeln!(out, "--dry-run: nothing was sent.")?;
            return Ok(());
        }
        if !confirm(input, out, "Send it?", yes, self.tty)? {
            writeln!(out, "Nothing was sent.")?;
            return Ok(());
        }
        self.post(&title, &body, out)
    }

    /// The scrubbed title and body.
    fn draft(&mut self, said: &Said) -> Result<(String, String)> {
        let report = (self.doctor)()?;
        let or_none = |s: &str| match s.trim() {
            "" => "_not given_".to_owned(),
            s => s.into(),
        };
        let mut b = format!("**Kind:** {}\n\n", said.kind);
        if said.kind == "bug" {
            b += &format!(
                "### What happened\n\n{}\n\n### What I expected\n\n{}\n\n",
                or_none(&said.actual),
                or_none(&said.expected)
            );
        } else {
            b += &format!("### Details\n\n{}\n\n", or_none(&said.actual));
        }
        let Build {
            version,
            commit,
            date,
            rust,
        } = self.build;
        b += &format!("### Environment\n\n- sonarless-mcp {version}");
        if !commit.is_empty() {
            let date = if date.is_empty() {
                String::new()
            } else {
                format!(", {date}")
            };
            b += &format!(" (commit {commit}{date})");
        }
        b += &format!("\n- {OS}/{ARCH}, rust {rust}\n\n");
        let body = format!(
            "{}### `sonarless-mcp doctor --json`\n\n```json\n{}\n```\n\n\
             <sub>Drafted by `sonarless-mcp feedback`; paths, user and host names, remote URLs and tokens were \
             replaced by placeholders.</sub>\n",
            self.scrub.scrub(&b),
            self.scrub.scrub_report(&compact(&report))
        );
        Ok((self.scrub.scrub(&said.title), body))
    }

    /// Sends the issue with gh when it is installed and logged in, or through the
    /// browser.
    fn post(&self, title: &str, body: &str, out: &mut dyn Write) -> Result<()> {
        if let Some(gh) = &self.gh
            && run_program(gh, &["auth", "status", "--hostname", "github.com"], "").is_ok()
        {
            let create = ["issue", "create", "-R", REPO, "--title", title, "--body-file", "-"];
            match run_program(gh, &create, body) {
                Ok(said) => {
                    let url = said.trim().lines().next_back().unwrap_or_default();
                    writeln!(out, "Sent: {}", url.trim())?;
                    return Ok(());
                }
                Err(e) => writeln!(out, "gh could not create the issue ({e:#}); using the browser instead.")?,
            }
        }
        let url = issue_url(title, body);
        if url.len() > MAX_ISSUE_URL {
            let name = format!("feedback-{}.md", update::local_time(self.now, "%Y%m%d-%H%M%S"));
            let file = self.save_dir.join(name);
            files::write_private(&file, body.as_bytes()).with_context(|| file.display().to_string())?;
            writeln!(
                out,
                "The body is too long for a link. It is saved in\n  {}\nOpen this page and paste the file's contents \
                 as the description:\n  {}",
                file.display(),
                issue_url(title, "")
            )?;
        } else if (self.open)(&url).is_err() {
            writeln!(out, "Open this page to post the issue:\n  {url}")?;
        } else {
            writeln!(
                out,
                "Opened the prefilled issue in your browser; check it and press Submit there."
            )?;
        }
        Ok(())
    }
}

/// Fills what the flags left out from a terminal, or fails without one.
fn ask(said: &mut Said, tty: bool, input: &mut dyn BufRead, out: &mut dyn Write) -> Result<()> {
    let mut ask = |question: &str| -> Result<String> {
        write!(out, "{question}")?;
        out.flush()?;
        let mut line = String::new();
        input.read_line(&mut line)?;
        Ok(line.trim().into())
    };
    if said.kind.is_empty() {
        said.kind = "bug".into();
        if tty {
            let kind = ask("Kind (bug, question, idea, security) [bug]: ")?.to_lowercase();
            if !kind.is_empty() {
                said.kind = kind;
            }
        }
    }
    if !KINDS.contains(&said.kind.as_str()) {
        bail!("unknown --kind {:?} (want {})", said.kind, KINDS.join(", "));
    }
    if said.kind == "security" {
        return Ok(());
    }
    if said.title.is_empty() {
        if !tty {
            bail!("--title is required without a terminal");
        }
        said.title = ask("Title: ")?;
        if said.title.is_empty() {
            bail!("a title is required");
        }
    }
    let bug = said.kind == "bug";
    if tty && said.actual.is_empty() {
        said.actual = ask(if bug { "What happened? " } else { "Details: " })?;
    }
    if tty && bug && said.expected.is_empty() {
        said.expected = ask("What did you expect? ")?;
    }
    Ok(())
}

/// The doctor report with one check per line, so it stays readable and short enough
/// for a prefilled issue URL more often.
fn compact(report: &str) -> String {
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Report {
        schema: u32,
        version: String,
        os: String,
        arch: String,
        checks: Vec<Value>,
        overall: String,
    }
    let Ok(r) = serde_json::from_str::<Report>(report) else {
        return report.trim().into();
    };
    let checks: Vec<_> = r.checks.iter().map(|c| format!("\n  {}", json::to_string(c))).collect();
    format!(
        r#"{{"schema":{},"version":{:?},"os":{:?},"arch":{:?},"overall":{:?},"checks":[{}{}]}}"#,
        r.schema,
        r.version,
        r.os,
        r.arch,
        r.overall,
        checks.join(","),
        "\n"
    )
}

/// The prefilled issues/new page.
fn issue_url(title: &str, body: &str) -> String {
    let mut params = vec![("title", title)];
    if !body.is_empty() {
        params.push(("body", body));
    }
    format!("{}/issues/new?{}", repo_url(), encode(&params))
}

/// Runs a program with `input` on its stdin and returns what it printed, stdout and
/// stderr together.
fn run_program(program: &Path, args: &[&str], input: &str) -> Result<String> {
    const MAX_OUTPUT: u64 = 1 << 20;
    let (output, stdout) = io::pipe()?;
    let mut child = {
        let mut cmd = process::command(program);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stderr(stdout.try_clone()?)
            .stdout(stdout);
        cmd.spawn().with_context(|| program.display().to_string())?
    };
    let stdin = child.stdin.take();
    let mut said = vec![];
    thread::scope(|s| {
        // A program that does not read its stdin closes it: not an error.
        s.spawn(move || stdin.map(|mut stdin| stdin.write_all(input.as_bytes())));
        output.take(MAX_OUTPUT).read_to_end(&mut said)
    })?;
    let status = child.wait()?;
    let said = String::from_utf8_lossy(&said).into_owned();
    if status.success() {
        return Ok(said);
    }
    let why = status
        .code()
        .map_or_else(|| status.to_string(), |code| format!("exit status {code}"));
    let name = program.file_name().unwrap_or_default().to_string_lossy();
    bail!("{name} {}: {why}: {}", args.join(" "), said.trim())
}

fn open_browser(url: &str) -> io::Result<()> {
    let mut cmd = match OS {
        "darwin" => process::command("open"),
        "windows" => process::command("rundll32"),
        _ => process::command("xdg-open"),
    };
    if OS == "windows" {
        cmd.arg("url.dll,FileProtocolHandler");
    }
    cmd.arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(drop)
}

/// This machine's home, user and host names, the local and remote tokens, the
/// project and the remotes.
fn known(e: &Env) -> Known {
    let cfg = &e.cfg;
    let mut k = Known {
        home: home_dir().map(|h| h.display().to_string()).unwrap_or_default(),
        user: user_name(),
        hostname: host_name(),
        secrets: vec![
            e.server.stored_token().unwrap_or_default(),
            fs::read_to_string(cfg.gateway_token_file()).unwrap_or_default(),
            env_var(config::GATEWAY_TOKEN_ENV).unwrap_or_default(),
        ],
        ..Known::default()
    };
    let password = cfg.get(config::ADMIN_PASS);
    if password != "admin" {
        k.secrets.push(password.into());
    }
    for r in remote::load(cfg).unwrap_or_default() {
        k.secrets.push(remote::token(cfg, &r.name).unwrap_or_default());
        k.remote_names.push(r.name);
        if let Some(host) = r.url.parse::<ureq::http::Uri>().ok().as_ref().and_then(|u| u.host()) {
            k.remote_hosts.push(host.into());
        }
    }
    let p = &e.project;
    if !p.root.as_os_str().is_empty() {
        k.project_roots.push(p.root.display().to_string());
        k.project_keys = vec![p.key.clone(), p.name.clone()];
    }
    k
}

/// What a small system command prints, or "".
fn ask_system(program: &str, args: &[&str]) -> String {
    let mut cmd = process::command(program);
    cmd.args(args);
    let out = process::output_within(cmd, Duration::from_secs(2)).ok();
    let said = out.filter(|o| o.status.success()).map(|o| o.stdout).unwrap_or_default();
    String::from_utf8_lossy(&said).trim().into()
}

/// The login name, from the system: a service or `su` may leave USER unset or
/// another user's.
fn user_name() -> String {
    let from_system = if cfg!(unix) {
        ask_system("id", &["-un"])
    } else {
        String::new()
    };
    Some(from_system)
        .filter(|name| !name.is_empty())
        .or_else(|| env_var("USER"))
        .or_else(|| env_var("USERNAME"))
        .unwrap_or_default()
}

fn host_name() -> String {
    let from_kernel = fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    Some(from_kernel.trim().to_owned())
        .filter(|name| !name.is_empty())
        .or_else(|| Some(ask_system("hostname", &[])).filter(|name| !name.is_empty()))
        .or_else(|| env_var("COMPUTERNAME"))
        .unwrap_or_default()
}

/// The sonarless_feedback_draft tool's answer: the scrubbed draft and the command
/// the user runs to send it. It sends nothing.
#[allow(dead_code)] // called by cli/agent_tools.rs
pub fn draft_text(e: &Env, args: &Value) -> Result<String> {
    draft_for_agent(Desk::real(e), args)
}

fn draft_for_agent(mut desk: Desk, args: &Value) -> Result<String> {
    let given = |name: &str| args[name].as_str().unwrap_or_default().trim().to_owned();
    let mut said = Said {
        kind: given("kind"),
        title: given("title"),
        actual: given("actual"),
        expected: given("expected"),
    };
    if said.kind.is_empty() {
        said.kind = "bug".into();
    }
    if said.kind == "security" {
        return Ok(format!(
            "Security problems are never posted publicly. Give the user this link to report it privately: {} \
             (see SECURITY.md). Do not draft a public issue for it.",
            advisory_url()
        ));
    }
    if !KINDS.contains(&said.kind.as_str()) || said.title.is_empty() {
        bail!("Needs a title and a kind (bug, question or idea).");
    }
    let (title, body) = desk.draft(&said)?;
    let mut command = format!(
        "sonarless-mcp feedback --kind {} --title {}",
        said.kind,
        shell_quote(&title)
    );
    for (flag, value) in [("--actual", &said.actual), ("--expected", &said.expected)] {
        if !value.is_empty() {
            command += &format!(" {flag} {}", shell_quote(&desk.scrub.scrub(value)));
        }
    }
    Ok(format!(
        "Draft issue for {} (scrubbed; nothing was sent):\n\nTitle: {title}\n\n{body}\n\
         Show it to the user: a host or remote name they typed is not recognized, so they check the text before sending. \
         Only with the user's yes: they run this in a terminal, which shows the same payload and asks before posting:\n  \
         {command}\n",
        repo_url()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const REPORT: &str = r#"{"schema":1,"overall":"warn","checks":[{"id":"binary","status":"warn","summary":"/home/alice/bin/sonarless-mcp"}]}"#;

    fn desk(dir: &Path) -> Desk<'static> {
        Desk {
            gh: None,
            open: Box::new(|url| panic!("opened {url}")),
            doctor: Box::new(|| Ok(REPORT.into())),
            scrub: Scrubber::new(Known {
                home: "/home/alice".into(),
                user: "alice".into(),
                hostname: "alice-laptop".into(),
                ..Known::default()
            }),
            build: Build {
                version: "2.0.0",
                commit: "",
                date: "",
                rust: "1.100.1",
            },
            save_dir: dir.into(),
            now: SystemTime::now(),
            tty: false,
        }
    }

    fn bug() -> Said {
        Said {
            kind: "bug".into(),
            title: "scan fails in /home/alice/app".into(),
            actual: "exit 1".into(),
            expected: "a scan".into(),
        }
    }

    fn run(d: Desk, said: Said, input: &str, yes: bool, dry_run: bool) -> (String, Result<()>) {
        let mut out = vec![];
        let result = d.feedback(said, yes, dry_run, &mut input.as_bytes(), &mut out);
        (String::from_utf8(out).unwrap(), result)
    }

    /// The title and body feedback printed.
    fn printed(out: &str) -> (&str, &str) {
        let (_, rest) = out.split_once("as a new issue:\n\nTitle: ").unwrap();
        let (title, rest) = rest.split_once("\n\n").unwrap();
        (title, rest.split_once(&format!("{END_OF_ISSUE}\n")).unwrap().0)
    }

    #[test]
    fn without_a_terminal_it_prints_the_payload_and_needs_yes() {
        let dir = tempfile::tempdir().unwrap();
        let (out, result) = run(desk(dir.path()), bug(), "y\n", false, false);
        assert!(result.unwrap_err().to_string().contains("--yes"));
        assert!(out.contains("Title: scan fails in ~/app"), "{out}");
        assert!(out.contains("check the text above before sending"), "{out}");
        let untitled = Said {
            kind: "bug".into(),
            ..Said::default()
        };
        let (_, result) = run(desk(dir.path()), untitled, "", true, false);
        assert!(result.unwrap_err().to_string().contains("--title"));
    }

    #[test]
    fn a_dry_run_prints_the_scrubbed_issue() {
        let dir = tempfile::tempdir().unwrap();
        let (out, result) = run(desk(dir.path()), bug(), "", false, true);
        result.unwrap();
        let (_, body) = printed(&out);
        for want in [
            "**Kind:** bug\n\n### What happened\n\nexit 1\n\n### What I expected\n\na scan\n\n",
            "- sonarless-mcp 2.0.0\n",
            &format!("- {OS}/{ARCH}, rust 1.100.1\n"),
            "```json\n{\"schema\":1,\"version\":\"\",\"os\":\"\",\"arch\":\"\",\"overall\":\"warn\",\"checks\":[\n  \
             {\"id\":\"binary\",\"status\":\"warn\",\"summary\":\"~/bin/sonarless-mcp\"}\n]}\n```",
        ] {
            assert!(body.contains(want), "no {want:?} in\n{body}");
        }
        assert!(!out.contains("/home/alice"), "{out}");
        assert!(out.ends_with("--dry-run: nothing was sent.\n"), "{out}");
    }

    /// A gh that logs its arguments and stdin.
    #[cfg(unix)]
    fn fake_gh(dir: &Path, logged_in: bool) -> PathBuf {
        let (gh, log) = (dir.join("gh"), dir.join("gh.log"));
        let script = format!(
            "#!/bin/sh\nprintf 'ARGS:%s\\n' \"$*\" >> '{log}'\ncase \"$1 $2\" in\n  'auth status') exit {} ;;\n  \
             'issue create') printf 'STDIN:' >> '{log}'; cat >> '{log}'; echo 'https://github.com/{REPO}/issues/99' ;;\nesac\n",
            u8::from(!logged_in),
            log = log.display()
        );
        fs::write(&gh, script).unwrap();
        files::chmod(&gh, 0o755).unwrap();
        gh
    }

    #[cfg(unix)]
    #[test]
    fn gh_receives_exactly_what_was_printed() {
        let dir = tempfile::tempdir().unwrap();
        let mut d = desk(dir.path());
        d.gh = Some(fake_gh(dir.path(), true));
        let (out, result) = run(d, bug(), "", true, false);
        result.unwrap();
        let (title, body) = printed(&out);
        let log = fs::read_to_string(dir.path().join("gh.log")).unwrap();
        let (calls, sent) = log.split_once("STDIN:").unwrap();
        assert_eq!(
            calls,
            format!(
                "ARGS:auth status --hostname github.com\nARGS:issue create -R {REPO} --title {title} --body-file -\n"
            )
        );
        assert_eq!(sent, body);
        assert!(
            out.ends_with(&format!("Sent: https://github.com/{REPO}/issues/99\n")),
            "{out}"
        );
    }

    #[test]
    fn identifiers_in_the_users_text_are_scrubbed() {
        let dir = tempfile::tempdir().unwrap();
        for (title, actual) in [
            ("fails on ALICE-LAPTOP.corp.acme.io for Alice", r"C:\Users\Alice\x"),
            (
                "clone of git@corp.acme.io:payments/x.git fails",
                "origin git@corp.acme.io:payments/x.git",
            ),
            ("/HOME/ALICE/app on fe80::1ff:fe23:4567:890a", "Alice-Laptop at 8.8.4.4"),
        ] {
            let said = Said {
                kind: "bug".into(),
                title: title.into(),
                actual: actual.into(),
                expected: String::new(),
            };
            let (out, _) = run(desk(dir.path()), said, "", false, true);
            for leak in ["alice", "corp", "acme", "payments", "fe80", "8.8.4.4"] {
                assert!(!out.to_lowercase().contains(leak), "{leak} in\n{out}");
            }
        }
    }

    #[test]
    fn a_terminal_is_asked_for_what_is_missing_and_may_say_no() {
        let dir = tempfile::tempdir().unwrap();
        let at_terminal = || Desk {
            tty: true,
            ..desk(dir.path())
        };
        let (out, result) = run(at_terminal(), bug(), "n\n", false, false);
        result.unwrap();
        assert!(out.ends_with("Send it? [y/N] Nothing was sent.\n"), "{out}");
        let answers = "idea\nA dark mode\nfor the status table\nn\n";
        let (out, _) = run(at_terminal(), Said::default(), answers, false, false);
        assert!(out.contains("Title: A dark mode"), "{out}");
        assert!(out.contains("### Details\n\nfor the status table"), "{out}");
        assert!(!out.contains("What did you expect?"), "{out}");
    }

    #[cfg(unix)]
    #[test]
    fn without_a_login_the_browser_gets_the_issue() {
        let dir = tempfile::tempdir().unwrap();
        let opened = RefCell::new(vec![]);
        let mut d = Desk {
            open: Box::new(|url| {
                opened.borrow_mut().push(url.to_owned());
                Ok(())
            }),
            ..desk(dir.path())
        };
        d.gh = Some(fake_gh(dir.path(), false));
        let (out, result) = run(d, bug(), "", true, false);
        result.unwrap();
        let (title, body) = printed(&out);
        assert_eq!(*opened.borrow(), [issue_url(title, body)]);
        assert!(
            !fs::read_to_string(dir.path().join("gh.log"))
                .unwrap()
                .contains("issue create")
        );
        assert!(issue_url("a b", "").ends_with("/sonarless-mcp/issues/new?title=a+b"));
    }

    #[test]
    fn a_body_too_long_for_a_link_is_saved() {
        let dir = tempfile::tempdir().unwrap();
        let d = desk(dir.path());
        let now = d.now;
        let said = Said {
            actual: "a long log line\n".repeat(600),
            ..bug()
        };
        let (out, result) = run(d, said, "", true, false);
        result.unwrap();
        let (title, body) = printed(&out);
        let name = format!("feedback-{}.md", update::local_time(now, "%Y%m%d-%H%M%S"));
        let file = dir.path().join(name);
        assert_eq!(fs::read_to_string(&file).unwrap(), body);
        assert!(out.contains(&file.display().to_string()), "{out}");
        assert!(out.ends_with(&format!("{}\n", issue_url(title, ""))), "{out}");
    }

    #[test]
    fn a_security_report_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let said = Said {
            kind: "security".into(),
            title: "token leak".into(),
            ..Said::default()
        };
        let (out, result) = run(desk(dir.path()), said, "", true, false);
        assert!(result.is_err());
        assert!(out.contains(&advisory_url()) && !out.contains("token leak"), "{out}");
    }

    #[test]
    fn an_agent_gets_the_draft_and_the_command_that_sends_it() {
        let dir = tempfile::tempdir().unwrap();
        let draft = |args: Value| draft_for_agent(desk(dir.path()), &args);
        let text = draft(serde_json::json!({"title": "scan hangs", "actual": "it hangs"})).unwrap();
        assert!(text.contains("Title: scan hangs"), "{text}");
        assert!(text.contains("### `sonarless-mcp doctor --json`"), "{text}");
        assert!(
            text.contains("sonarless-mcp feedback --kind bug --title 'scan hangs' --actual 'it hangs'"),
            "{text}"
        );
        let security = draft(serde_json::json!({"kind": "security", "title": "x"})).unwrap();
        assert!(security.contains(&advisory_url()));
        assert!(draft(serde_json::json!({"kind": "bug"})).is_err());
    }
}
