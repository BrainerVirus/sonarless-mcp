//! Every `sonarless-mcp …` command line in the README, docs/ (the HTML tour
//! included) and the agent skill must name real commands and flags: a renamed
//! or removed one fails here, with the file and line, not in a user's terminal.
use clap::Command;
use clap::error::ErrorKind;
use std::fs;
use std::path::{Path, PathBuf};

/// One line of code: from a block (fenced, `<pre>`) or an inline span.
struct Snippet {
    line: usize,
    text: String,
    in_block: bool,
}

/// How many command lines were checked, and a "file:line: …" per problem.
#[derive(Default)]
struct Report {
    checked: usize,
    problems: Vec<String>,
}

impl Report {
    fn check(&mut self, file: &str, snippets: &[Snippet]) {
        for s in snippets {
            let words = shell_words(&s.text);
            let problem = match command_start(&words) {
                Some(start) => {
                    self.checked += 1;
                    command_problem(&words[start..]).map(|p| format!("{}: {p}", words[start..].join(" ")))
                }
                // A flag named on its own in an inline span must exist on some command.
                None => match words.as_slice() {
                    [word] if !s.in_block && is_flag(word) && !any_has(&super::root(), flag_name(word)) => Some(
                        format!("{} is not a flag of any sonarless-mcp command", flag_name(word)),
                    ),
                    _ => None,
                },
            };
            self.problems.extend(problem.map(|p| format!("{file}:{}: {p}", s.line)));
        }
    }
}

fn markdown_snippets(text: &str) -> Vec<Snippet> {
    let mut in_block = false;
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let snippet = |text: &str, in_block| Snippet {
            line: i + 1,
            text: text.into(),
            in_block,
        };
        if line.trim_start().starts_with("```") {
            in_block = !in_block;
        } else if in_block {
            out.push(snippet(line, true));
        } else {
            let mut parts = line.split('`');
            parts.next();
            // A span needs its closing backtick, so the last part is never one.
            let parts: Vec<&str> = parts.collect();
            for span in parts[..parts.len().saturating_sub(1)].iter().step_by(2) {
                out.push(snippet(span, false));
            }
        }
    }
    out
}

/// The `<pre>` lines and the `<code>` elements outside them; prose, comments,
/// scripts and styles are not checked.
fn html_snippets(text: &str) -> Vec<Snippet> {
    let mut text = text.replace("\r\n", "\n");
    // Blanked parts keep their offsets, and so their line numbers.
    let blank = |text: &mut String, from: usize, to: usize| {
        let spaces: String = text[from..to]
            .bytes()
            .map(|b| if b == b'\n' { '\n' } else { ' ' })
            .collect();
        text.replace_range(from..to, &spaces);
    };
    while let Some(from) = text.find("<!--") {
        let to = text[from..].find("-->").map_or(text.len(), |n| from + n + 3);
        blank(&mut text, from, to);
    }
    for tag in ["script", "style"] {
        while let Some((from, _, _, to)) = element(&text, tag) {
            blank(&mut text, from, to);
        }
    }
    let mut out = Vec::new();
    let line_at = |text: &str, at: usize| text[..at].matches('\n').count() + 1;
    while let Some((from, inner, end, to)) = element(&text, "pre") {
        for (line, row) in (line_at(&text, inner)..).zip(text[inner..end].split('\n')) {
            for part in row.replace("<br/>", "<br>").replace("<br />", "<br>").split("<br>") {
                out.push(Snippet {
                    line,
                    text: shown(part),
                    in_block: true,
                });
            }
        }
        blank(&mut text, from, to);
    }
    while let Some((from, inner, end, to)) = element(&text, "code") {
        out.push(Snippet {
            line: line_at(&text, inner),
            text: shown(&text[inner..end])
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
            in_block: false,
        });
        blank(&mut text, from, to);
    }
    out.sort_by_key(|s| s.line);
    out
}

/// The first `tag` element: where it starts, its content starts and ends, and it ends.
fn element(text: &str, tag: &str) -> Option<(usize, usize, usize, usize)> {
    let lower = text.to_ascii_lowercase();
    let open = format!("<{tag}");
    let from = lower
        .match_indices(&open)
        .map(|(at, _)| at)
        .find(|at| lower[at + open.len()..].starts_with(['>', ' ', '\n']))?;
    let inner = from + lower[from..].find('>')? + 1;
    let end = inner + lower[inner..].find(&format!("</{tag}"))?;
    Some((from, inner, end, end + lower[end..].find('>')? + 1))
}

/// The shown text of an HTML fragment.
fn shown(fragment: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in fragment.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    let entities = [
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&#39;", "'"),
        ("&nbsp;", " "),
        ("&hellip;", "…"),
    ];
    entities
        .iter()
        .fold(out, |s, (from, to)| s.replace(from, to))
        .replace("&amp;", "&")
}

/// What the real parser says about a command line, `words[0]` being the program.
fn command_problem(words: &[String]) -> Option<String> {
    let root = super::root();
    let mut command = &root;
    let mut path = String::from("sonarless-mcp");
    for word in words[1..].iter().filter(|w| !w.starts_with('-')) {
        if let Some(sub) = command.find_subcommand(word) {
            command = sub;
            path = format!("{path} {word}");
            continue;
        }
        if command.has_subcommands() && is_placeholder(word) {
            // `sonarless-mcp <command> --help`: which command is open.
            let unknown = words.iter().find(|w| is_flag(w) && !any_has(command, flag_name(w)));
            return unknown.map(|w| format!("unknown flag: {}", flag_name(w)));
        }
        // `config [dir]` would take a made-up subcommand as its directory.
        let path_like = word.starts_with(['~', '$', '.']) || word.contains(['/', '\\']);
        if command.has_subcommands() && !path_like {
            return Some(format!("unknown command {word:?} for {path:?}"));
        }
        break;
    }
    // "…" stands for any number of arguments.
    let open_ended = words.iter().any(|w| is_ellipsis(w));
    let words = words.iter().filter(|w| !is_ellipsis(w)).map(Into::into).collect();
    let error = root
        .clone()
        .try_get_matches_from(super::go_switches(&root, words))
        .err()?;
    match error.kind() {
        ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => None,
        ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => None,
        ErrorKind::MissingRequiredArgument if open_ended => None,
        // `--port <port>`
        ErrorKind::ValueValidation if error.to_string().contains("'<") => None,
        _ => Some(error.to_string().lines().next().unwrap_or_default().to_owned()),
    }
}

/// Where a line runs sonarless-mcp: first, after a "$" prompt or after
/// VAR=value assignments.
fn command_start(words: &[String]) -> Option<usize> {
    let is_prefix = |w: &String| {
        let name = w.split_once('=').map(|(name, _)| name);
        w == "$"
            || name.is_some_and(|n| {
                n.chars()
                    .all(|c| c == '_' || c.is_ascii_uppercase() || c.is_ascii_digit())
            })
    };
    let at = words.iter().position(|w| !is_prefix(w))?;
    (words[at] == "sonarless-mcp").then_some(at)
}

fn is_ellipsis(word: &str) -> bool {
    word == "…" || word == "..."
}

fn is_placeholder(word: &str) -> bool {
    word.starts_with('<') || is_ellipsis(word)
}

fn is_flag(word: &str) -> bool {
    let name = flag_name(word);
    match name.strip_prefix("--") {
        Some(long) => {
            long.starts_with(|c: char| c.is_ascii_lowercase())
                && long
                    .chars()
                    .all(|c| c == '-' || c.is_ascii_lowercase() || c.is_ascii_digit())
        }
        None => name.len() == 2 && name.starts_with('-') && name.ends_with(|c: char| c.is_ascii_alphabetic()),
    }
}

fn flag_name(word: &str) -> &str {
    word.split_once('=').map_or(word, |(name, _)| name)
}

/// Whether `command` or one below it takes `flag`.
fn any_has(command: &Command, flag: &str) -> bool {
    let named = |a: &clap::Arg| match flag.strip_prefix("--") {
        Some(long) => a.get_long() == Some(long),
        None => a.get_short() == flag.chars().nth(1),
    };
    matches!(flag, "--help" | "-h" | "--version" | "-V")
        || command.get_arguments().any(named)
        || command.get_subcommands().any(|c| any_has(c, flag))
}

/// Splits a command line into words as a POSIX shell would for quoting, drops
/// the [ ] around optional parts and the backticks around inline commands in
/// program output, and stops at a comment, pipe, list operator or redirection.
fn shell_words(line: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    let mut flush = |word: &mut Option<String>| {
        let done = word.take().unwrap_or_default();
        let done = done.trim_matches(['[', ']', '`']);
        if !done.is_empty() {
            words.push(done.into());
        }
    };
    for c in line.chars() {
        match c {
            _ if quote == Some(c) => quote = None,
            _ if quote.is_some() => word.get_or_insert_default().push(c),
            '\'' | '"' => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            // An input redirection, not a <placeholder>.
            ' ' | '\t' if word.as_deref() == Some("<") => {
                word = None;
                break;
            }
            ' ' | '\t' => flush(&mut word),
            '|' | ';' | '&' | '(' => break,
            '#' | '>' if word.is_none() => break,
            _ => word.get_or_insert_default().push(c),
        }
    }
    flush(&mut word);
    words
}

fn repo(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(path)
}

/// The files below `dir` with one of these extensions.
fn files(dir: &Path, extensions: &[&str]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(files(&path, extensions));
        } else if path.extension().is_some_and(|e| extensions.iter().any(|x| e == *x)) {
            out.push(path);
        }
    }
    out
}

#[test]
fn docs_name_only_real_commands_and_flags() {
    let mut docs = vec![repo("README.md"), repo("AGENTS.md"), repo("SECURITY.md")];
    docs.extend(files(&repo("docs"), &["md", "html"]));
    docs.extend(files(&repo("src/clients/skill"), &["md"]));
    let mut report = Report::default();
    for path in docs {
        let text = fs::read_to_string(&path).unwrap();
        let snippets = if path.extension().is_some_and(|e| e == "html") {
            html_snippets(&text)
        } else {
            markdown_snippets(&text)
        };
        report.check(&path.strip_prefix(repo("")).unwrap().display().to_string(), &snippets);
    }
    assert!(report.problems.is_empty(), "{}", report.problems.join("\n"));
    assert!(
        report.checked >= 60,
        "only {} command lines found: the scanner is broken",
        report.checked
    );
}

#[test]
fn root_help_lists_every_environment_variable() {
    let help = super::root().render_long_help().to_string();
    let listed: Vec<&str> = help.lines().map(str::trim).collect();
    let mut found = 0;
    for path in files(&repo("src"), &["rs"]) {
        if path.ends_with("parse_only.rs") {
            continue; // the bench's build
        }
        let text = fs::read_to_string(&path).unwrap();
        let code = text.split("#[cfg(test)]").next().unwrap();
        for part in code.split("\"SONARLESS_").skip(1) {
            let name = part.split('"').next().unwrap();
            if name.is_empty() || name.contains(|c: char| c != '_' && !c.is_ascii_uppercase() && !c.is_ascii_digit()) {
                continue;
            }
            // The build script's stamps are read at compile time.
            if name.starts_with("BUILD_") {
                continue;
            }
            found += 1;
            let name = format!("SONARLESS_{name}");
            assert!(
                listed.contains(&name.as_str()),
                "{}: --help does not list {name}",
                path.display()
            );
        }
    }
    assert!(found >= 25, "only {found} variables found: the scanner is broken");
}

#[test]
fn drift_is_reported_with_file_and_line() {
    let problems = |text: &str| {
        let mut r = Report::default();
        r.check("x.md", &markdown_snippets(text));
        r.problems
    };
    for (text, want) in [
        (
            "# x\n\n```sh\nsonarless-mcp scan --tets\n```\n",
            "x.md:4: sonarless-mcp scan --tets: ",
        ),
        (
            "# x\r\n\r\n```sh\r\nsonarless-mcp scan --tets\r\n```\r\n",
            "x.md:4: sonarless-mcp scan --tets: ",
        ),
        (
            "one\ntwo `sonarless-mcp remote lst` three\n",
            "x.md:2: sonarless-mcp remote lst: unknown command \"lst\" for \"sonarless-mcp remote\"",
        ),
        (
            "```\nok\n```\n\nRun `sonarless-mcp stats`.\n",
            "x.md:5: sonarless-mcp stats: unknown command \"stats\" for \"sonarless-mcp\"",
        ),
        (
            "Use `--no-such-flag`.\n",
            "x.md:1: --no-such-flag is not a flag of any sonarless-mcp command",
        ),
        (
            "```sh\nsonarless-mcp skill install --dir x --jsn  # comment\n```\n",
            "x.md:2: sonarless-mcp skill install --dir x --jsn: ",
        ),
        (
            "Run `sonarless-mcp config frob`.\n",
            "x.md:1: sonarless-mcp config frob: unknown command \"frob\" for \"sonarless-mcp config\"",
        ),
        ("`sonarless-mcp status now`\n", "x.md:1: sonarless-mcp status now: "),
        (
            "`sonarless-mcp config get A B`\n",
            "x.md:1: sonarless-mcp config get A B: ",
        ),
        (
            "`sonarless-mcp remote remove <name> x`\n",
            "x.md:1: sonarless-mcp remote remove <name> x: ",
        ),
    ] {
        let got = problems(text);
        assert!(got.len() == 1 && got[0].starts_with(want), "{text:?}: {got:?}");
    }

    let real = "```sh\n\
        sonarless-mcp remote add <name> --url <url> [--branch <branch>]   # --bogus in a comment\n\
        sonarless-mcp scan -D sonar.exclusions=**/gen/** --tests\n\
        sonarless-mcp remote add work --url https://sonar.example.test --token-stdin < token.txt\n\
        cosign verify-blob --bundle checksums.txt.sigstore.json checksums.txt\n\
        ```\n\
        `sonarless-mcp <command> --help`, `sonarless-mcp status [--json]`, `--allow-unsigned`, \
        `claude mcp add -s user sonarqube -- /bin/sonarless-mcp mcp`, `sonarless-mcp remote list|remove <name>`\n\
        `sonarless-mcp config ./web`, `sonarless-mcp config <dir>`, `sonarless-mcp config ~/src/app`, \
        `sonarless-mcp config set --project SONARLESS_PROJECT_KEY acme_web`, `sonarless-mcp scan …`\n";
    let mut r = Report::default();
    r.check("x.md", &markdown_snippets(real));
    assert_eq!((r.checked, r.problems), (11, vec![]));
}

#[test]
fn html_is_read_like_markdown_code() {
    let text = "<!doctype html>\n\
        <p>Run <code>sonarless-mcp setup</code> first; sonarless-mcp stats in prose is not checked.</p>\n\
        <p><code>sonarless-mcp <span class=\"k\">stats</span></code> and <code>--no-such-flag</code></p>\n\
        <!-- <code>sonarless-mcp frob</code> -->\n\
        <script>const s = \"<code>sonarless-mcp frob</code>\";</script>\n\
        <pre class=\"sh\"><code>$ sonarless-mcp scan --tests\n\
        sonarless-mcp scan --tets<br>sonarless-mcp remote add &lt;name&gt; --url &lt;url&gt;\n\
        </code></pre>\n\
        <p>Then <code>sonarless-mcp\n  remote lst</code>.</p>\n\
        <P><CODE>sonarless-mcp status --json &amp;&amp; echo ok</CODE></P>\n";
    let mut r = Report::default();
    r.check("x.html", &html_snippets(text));
    let at = |p: &String| p.splitn(3, ':').take(2).collect::<Vec<_>>().join(":");
    assert_eq!(r.checked, 7);
    assert_eq!(
        r.problems.iter().map(at).collect::<Vec<_>>(),
        ["x.html:3", "x.html:3", "x.html:7", "x.html:9"]
    );
}
