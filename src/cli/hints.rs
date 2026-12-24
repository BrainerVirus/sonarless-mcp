//! Usage errors, in the words the Go CLI (cobra) used, that name the flag you were
//! probably after. The hints are ported from ytrack
//! (github.com/BrainerVirus/youtrack-cli, pkg/cmd/root/root.go).
//!
//! clap says that a command line is wrong; what is wrong is read again here, by
//! cobra's rules, because scripts and agents know its messages.
use clap::{Arg, ArgAction, Command};
use std::any::TypeId;
use std::io::Write;

/// Prints a usage error (or the help asked for) with the flag it was probably after; returns the exit status.
pub fn usage_error(e: clap::Error) -> i32 {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let mut root = super::root();
    let Reading { path, found } = read(&root, &args);
    match found {
        Found::Help => {
            let _ = write!(std::io::stdout(), "{}", help(&mut root, &path));
            0
        }
        Found::Version => {
            println!("sonarless-mcp version {}", crate::version());
            0
        }
        Found::UnknownTopic(words) => {
            eprintln!("Unknown help topic [{words}]\n{}", root.render_usage());
            0
        }
        Found::Error { message, hint } => {
            eprint!("error: {message}\n{hint}");
            1
        }
        Found::Nothing => {
            let _ = e.print();
            i32::from(e.use_stderr())
        }
    }
}

/// The long help of the command at `path` ("sonarless-mcp remote add").
fn help(root: &mut Command, path: &str) -> String {
    root.build();
    let mut command = root;
    for name in path.split(' ').skip(1) {
        command = command.find_subcommand_mut(name).expect("a command that was found");
    }
    let command = std::mem::take(command).max_term_width(100);
    command.clone().render_long_help().to_string()
}

/// What cobra makes of a command line clap refused or answered itself.
#[derive(Debug, PartialEq)]
enum Found {
    Help,
    Version,
    /// `help` for a command there is not; the words, quoted.
    UnknownTopic(String),
    Error {
        message: String,
        /// The lines after the error, each with its line end.
        hint: String,
    },
    /// Nothing wrong: only clap knows better, or it printed what was asked.
    Nothing,
}

struct Reading {
    /// The command the line names, from the program's name on.
    path: String,
    found: Found,
}

fn read(root: &Command, args: &[String]) -> Reading {
    let mut rest: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut command = root;
    let mut path = root.get_name().to_owned();
    let mut unknown = None;
    while let Some(i) = first_word(&rest, &own_flags(command)) {
        let word = rest[i];
        if path == root.get_name() && word == "help" {
            return help_topic(root, &rest[i + 1..]);
        }
        let Some(sub) = command.find_subcommand(word) else {
            unknown = Some(word);
            break;
        };
        rest.remove(i);
        path += &format!(" {}", sub.get_name());
        command = sub;
    }
    let at_root = std::ptr::eq(command, root);
    let flags = all_flags(command, at_root);
    let usage = |message: String| {
        let hint = flag_hint(&flags, &message, args).map_or_else(String::new, |h| h + "\n");
        Found::Error {
            hint: format!("{hint}Run '{path} --help' for usage.\n"),
            message,
        }
    };
    let found = match unknown.filter(|_| at_root) {
        Some(word) => match (
            usage(format!("unknown command {word:?} for {path:?}{}", similar(root, word))),
            meant(root, word),
        ) {
            (Found::Error { message, hint }, Some(meant)) => Found::Error {
                message,
                hint: format!("{meant}\n{hint}"),
            },
            (found, _) => found,
        },
        None => match parse(command, &flags, &rest) {
            Err(message) => usage(message),
            Ok(line) if line.is_set("help") => Found::Help,
            Ok(line) if line.is_set("version") && at_root => Found::Version,
            Ok(_) if at_root => Found::Help,
            Ok(line) => match wrong_count(command, &path, &line.words) {
                Some((message, extra)) => match (usage(message), extra) {
                    // Go does not say which word is too many.
                    (Found::Error { message, hint }, Some(extra)) if hint.starts_with("Run ") => Found::Error {
                        message,
                        hint: format!("unexpected argument: {extra}\n{hint}"),
                    },
                    (found, _) => found,
                },
                None => wrong_flags(command, &line).map_or(Found::Nothing, |message| Found::Error {
                    message,
                    hint: String::new(),
                }),
            },
        },
    };
    Reading { path, found }
}

/// `help <words>`: the help of the command they name.
fn help_topic(root: &Command, words: &[&str]) -> Reading {
    let mut path = root.get_name().to_owned();
    let mut command = root;
    for word in words {
        match command.find_subcommand(word) {
            Some(sub) => {
                path += &format!(" {}", sub.get_name());
                command = sub;
            }
            None if std::ptr::eq(command, root) && !word.starts_with('-') && *word != "help" => {
                let words: Vec<_> = words.iter().map(|w| format!("`{w}`")).collect();
                let found = Found::UnknownTopic(words.join(" "));
                return Reading { path, found };
            }
            None => break,
        }
    }
    let found = Found::Help;
    Reading { path, found }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Switch,
    Number,
    Text,
}

struct Flag<'a> {
    name: &'a str,
    short: Option<char>,
    kind: Kind,
    hidden: bool,
}

/// The flags a command defines.
fn own_flags(command: &Command) -> Vec<Flag<'_>> {
    let flag = |a: &'_ Arg| -> Option<(Option<char>, Kind, bool)> {
        a.get_long()?;
        let switch = matches!(a.get_action(), ArgAction::SetTrue) || a.is_require_equals_set();
        let of = a.get_value_parser().type_id();
        let number = of == TypeId::of::<i64>() || of == TypeId::of::<u64>() || of == TypeId::of::<u32>();
        let kind = match (switch, number) {
            (true, _) => Kind::Switch,
            (_, true) => Kind::Number,
            _ => Kind::Text,
        };
        Some((a.get_short(), kind, a.is_hide_set()))
    };
    let named = |a| {
        let (short, kind, hidden) = flag(a)?;
        let name = a.get_long()?;
        Some(Flag {
            name,
            short,
            kind,
            hidden,
        })
    };
    command.get_arguments().filter_map(named).collect()
}

/// `own_flags` with the ones every command has, sorted by name.
fn all_flags(command: &Command, root: bool) -> Vec<Flag<'_>> {
    let given = |name, short| Flag {
        name,
        short: Some(short),
        kind: Kind::Switch,
        hidden: false,
    };
    let mut flags = own_flags(command);
    flags.push(given("help", 'h'));
    if root {
        flags.push(given("version", 'v'));
    }
    flags.sort_by_key(|f| f.name);
    flags
}

/// The first word that is neither a flag nor a flag's value: a flag that is not a
/// known switch takes the next word, unless that is the last one.
fn first_word(args: &[&str], flags: &[Flag]) -> Option<usize> {
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        let is_switch = |f: &Flag| {
            f.kind == Kind::Switch
                && match arg.strip_prefix("--") {
                    Some(name) => f.name == name,
                    None => f.short == arg.chars().nth(1),
                }
        };
        if *arg == "--" {
            return None;
        }
        let alone = !arg.contains('=') && (arg.starts_with("--") || (arg.starts_with('-') && arg.len() == 2));
        if alone && !flags.iter().any(is_switch) {
            if args.len() - i <= 2 {
                return None;
            }
            i += 1;
        } else if !arg.is_empty() && !arg.starts_with('-') {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// The flags and words of a command line below its command.
#[derive(Default)]
struct Line<'a> {
    /// Each flag given with its last value.
    given: Vec<(&'a str, &'a str)>,
    words: Vec<&'a str>,
}

impl Line<'_> {
    fn has(&self, name: &str) -> bool {
        self.given.iter().any(|(n, _)| *n == name)
    }

    fn is_set(&self, name: &str) -> bool {
        let last = self.given.iter().rfind(|(n, _)| *n == name);
        last.is_some_and(|(_, value)| parse_bool(value) == Some(true))
    }
}

/// The values pflag takes for a switch.
fn parse_bool(value: &str) -> Option<bool> {
    match value {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Some(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Some(false),
        _ => None,
    }
}

/// Reads flags the way pflag does; an error is its message.
fn parse<'a>(command: &Command, flags: &[Flag<'a>], args: &[&'a str]) -> Result<Line<'a>, String> {
    // Flags end at the first word (config set).
    let words_end_flags = command.get_positionals().any(Arg::is_trailing_var_arg_set);
    let mut line = Line::default();
    let mut args = args.iter().copied();
    while let Some(arg) = args.next() {
        if arg == "--" {
            line.words.extend(args);
            break;
        }
        if arg.len() < 2 || !arg.starts_with('-') {
            line.words.push(arg);
            if words_end_flags {
                line.words.extend(args);
                break;
            }
            continue;
        }
        if let Some(long) = arg.strip_prefix("--") {
            if long.starts_with(['-', '=']) {
                return Err(format!("bad flag syntax: {arg}"));
            }
            let (name, value) = match long.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (long, None),
            };
            let Some(flag) = flags.iter().find(|f| f.name == name) else {
                return Err(format!("unknown flag: --{name}"));
            };
            let value = match value {
                Some(value) => value,
                None if flag.kind == Kind::Switch => "true",
                None => args.next().ok_or_else(|| format!("flag needs an argument: --{name}"))?,
            };
            line.set(flag, value)?;
            continue;
        }
        let mut shorts = &arg[1..];
        while let Some(c) = shorts.chars().next() {
            let Some(flag) = flags.iter().find(|f| f.short == Some(c)) else {
                return Err(format!("unknown shorthand flag: {c:?} in -{shorts}"));
            };
            let after = &shorts[c.len_utf8()..];
            let (value, left) = match after.strip_prefix('=').filter(|v| !v.is_empty()) {
                Some(value) => (value, ""),
                None if flag.kind == Kind::Switch => ("true", after),
                None if !after.is_empty() => (after, ""),
                None => {
                    let next = args.next();
                    let missing = || format!("flag needs an argument: {c:?} in -{shorts}");
                    (next.ok_or_else(missing)?, "")
                }
            };
            line.set(flag, value)?;
            shorts = left;
        }
    }
    Ok(line)
}

impl<'a> Line<'a> {
    fn set(&mut self, flag: &Flag<'a>, value: &'a str) -> Result<(), String> {
        if flag.kind == Kind::Switch && parse_bool(value).is_none() {
            let short = flag.short.map_or_else(String::new, |s| format!("-{s}, "));
            return Err(format!(
                "invalid argument {value:?} for \"{short}--{}\" flag: must be true or false",
                flag.name
            ));
        }
        self.given.push((flag.name, value));
        Ok(())
    }
}

/// Says that the command takes another number of arguments, with the first one too
/// many when the message does not name it.
fn wrong_count<'a>(command: &Command, path: &str, words: &[&'a str]) -> Option<(String, Option<&'a str>)> {
    let (mut min, mut max) = (0, 0usize);
    for a in command.get_positionals() {
        let (low, high) = a.get_num_args().map_or((1, 1), |n| (n.min_values(), n.max_values()));
        min += if a.is_required_set() { low } else { 0 };
        max = max.saturating_add(high);
    }
    let received = words.len();
    if (min..=max).contains(&received) {
        return None;
    }
    let message = match (min, max) {
        (_, 0) => return Some((format!("unknown command {:?} for {path:?}", words[0]), None)),
        _ if min == max => format!("accepts {max} arg(s), received {received}"),
        (0, _) => format!("accepts at most {max} arg(s), received {received}"),
        _ => format!("accepts between {min} and {max} arg(s), received {received}"),
    };
    Some((message, words.get(max).copied()))
}

/// Says that a required flag is missing or that two exclude each other.
fn wrong_flags(command: &Command, line: &Line) -> Option<String> {
    let options = || command.get_opts().filter_map(|a| Some((a, a.get_long()?)));
    let mut missing: Vec<_> = options()
        .filter(|(a, name)| a.is_required_set() && !line.has(name))
        .map(|(_, name)| format!("{name:?}"))
        .collect();
    if !missing.is_empty() {
        missing.sort();
        return Some(format!("required flag(s) {} not set", missing.join(", ")));
    }
    let excluded = |a| {
        let others = command.get_arg_conflicts_with(a).into_iter();
        others.filter_map(Arg::get_long).filter(|name| line.has(name))
    };
    let both = command.get_arguments().filter_map(|a| Some((a, a.get_long()?)));
    let (a, b) = both
        .filter(|(_, name)| line.has(name))
        .flat_map(|(a, name)| excluded(a).map(move |other| (name, other)))
        .min()?;
    let mut set = [a, b];
    set.sort_unstable();
    Some(format!(
        "if any flags in the group [{a} {b}] are set none of the others can be; [{}] were all set",
        set.join(" ")
    ))
}

/// The commands `word` may be a typo of.
fn similar(root: &Command, word: &str) -> String {
    let word = word.to_lowercase();
    let near = |name: &&str| levenshtein(&word, name) <= 2 || name.starts_with(&word);
    let names = root
        .get_subcommands()
        .filter(|c| !c.is_hide_set())
        .map(Command::get_name);
    let near: String = names.filter(near).map(|name| format!("\t{name}\n")).collect();
    if near.is_empty() {
        return near;
    }
    format!("\n\nDid you mean this?\n{near}")
}

/// What agents look for in the terminal although an MCP tool answers it.
const TOOLS: &[(&str, &str)] = &[
    ("issue", "search_sonar_issues_in_projects"),
    ("hotspot", "search_security_hotspots"),
    ("gate", "get_project_quality_gate_status"),
    ("rule", "show_rule"),
    ("duplication", "search_duplicated_files"),
    ("duplicate", "search_duplicated_files"),
    ("duplicated", "search_duplicated_files"),
    ("coverage", "search_files_by_coverage"),
    ("measure", "get_component_measures"),
    ("metric", "get_component_measures"),
    ("branch", "list_branches"),
];

/// What an unknown command that is no typo was after: a command below a group
/// written as one word (remote-sync), or an MCP tool.
fn meant(root: &Command, word: &str) -> Option<String> {
    let word = word.to_lowercase().replace('_', "-");
    let word = word.rsplit("sonarless-").next()?;
    let below = word
        .split_once('-')
        .and_then(|(group, name)| root.find_subcommand(group)?.find_subcommand(name));
    if below.is_some() || root.find_subcommand(word).is_some() {
        return Some(format!("did you mean `sonarless-mcp {}`?", word.replacen('-', " ", 1)));
    }
    let parts: Vec<_> = word.split('-').collect();
    if matches!(parts[..], ["report" | "create", "issue" | "bug"]) {
        return Some("did you mean `sonarless-mcp feedback`?".into());
    }
    let (_, tool) = TOOLS.iter().find(|(about, _)| {
        let is_about = |part: &&str| {
            part.strip_prefix(about)
                .is_some_and(|end| ["", "s", "es"].contains(&end))
        };
        parts.iter().any(is_about)
    })?;
    Some(format!(
        "no terminal command does this: call the `sonarqube` MCP server's tool {tool} directly, as a tool call"
    ))
}

/// Names the flag a usage error was probably after (weak models guess flags).
fn flag_hint(flags: &[Flag], message: &str, args: &[String]) -> Option<String> {
    if let Some(name) = message.strip_prefix("unknown flag: --") {
        let near = near_flags(flags, name);
        return (!near.is_empty()).then(|| format!("did you mean --{}?", near.join(" or --")));
    }
    let lookup = |name: &str| flags.iter().find(|f| f.name == name);
    let is_number = |s: &str| s.parse::<i64>().is_ok();
    // A number given to a flag that takes no value: `--tests 12` (12 became a
    // stray argument) or `--tests=12` (not a switch's value).
    for (i, arg) in args.iter().enumerate() {
        if arg == "--" {
            break; // the rest are arguments
        }
        let before = i.checked_sub(1).map(|i| args[i].as_str());
        let takes_this = |b: &str| lookup(b.strip_prefix("--").unwrap_or(b)).is_some_and(|f| f.kind != Kind::Switch);
        if before.is_some_and(takes_this) {
            continue; // this word is the previous flag's value
        }
        let Some(name) = arg.strip_prefix("--") else { continue };
        let (name, number) = match name.split_once('=') {
            Some(parts) => parts,
            None => (name, args.get(i + 1).map_or("", String::as_str)),
        };
        if !is_number(number) || lookup(name).is_none_or(|f| f.kind != Kind::Switch) {
            continue;
        }
        let mut hint = format!("--{name} takes no value");
        let for_numbers =
            |f: &&Flag| f.kind == Kind::Number && f.name.strip_prefix(name).is_some_and(|rest| rest.starts_with('-'));
        for f in flags.iter().filter(for_numbers) {
            hint += &format!("; for a number use --{} {number}", f.name);
        }
        return Some(hint);
    }
    None
}

/// Up to three flags that start with `name` (two letters or more), contain it or
/// are contained in it (three or more), or are a few edits from it (one edit per
/// three letters, at most two), so a one-letter guess matches nothing.
fn near_flags<'a>(flags: &[Flag<'a>], name: &str) -> Vec<&'a str> {
    let near = |n: &&str| {
        let edits = (name.len().min(n.len()) / 3).min(2);
        (name.len() >= 2 && n.starts_with(name))
            || (name.len() >= 3 && n.contains(name))
            || (n.len() >= 3 && name.contains(n))
            || (edits > 0 && edit_distance(n, name) <= edits)
    };
    let shown = flags.iter().filter(|f| !f.hidden).map(|f| f.name);
    shown.filter(near).take(3).collect()
}

/// The optimal string alignment distance: Levenshtein, plus a swap of two adjacent
/// letters as one edit (--tets).
fn edit_distance(a: &str, b: &str) -> usize {
    distance(a.as_bytes(), b.as_bytes(), true)
}

fn levenshtein(a: &str, b: &str) -> usize {
    distance(a.as_bytes(), b.as_bytes(), false)
}

fn distance(a: &[u8], b: &[u8], swaps: bool) -> usize {
    let mut d: Vec<Vec<usize>> = (0..=a.len()).map(|i| (i..=i + b.len()).collect()).collect();
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            d[i][j] = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + cost);
            if swaps && i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d[i][j] = d[i][j].min(d[i - 2][j - 2] + 1);
            }
        }
    }
    d[a.len()][b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(root: &Command, line: &str) -> Reading {
        let args: Vec<String> = line.split_whitespace().map(Into::into).collect();
        read(root, &args)
    }

    /// What follows "error: ".
    fn said(root: &Command, line: &str) -> String {
        match found(root, line).found {
            Found::Error { message, hint } => format!("{message}\n{hint}"),
            other => format!("{other:?}"),
        }
    }

    /// Answers of the Go CLI (v0.24) to the same command lines, which did not name an
    /// unexpected argument.
    #[test]
    fn errors_read_as_the_go_ones() {
        let root = crate::cli::root();
        let usage = |path: &str| format!("Run 'sonarless-mcp{path} --help' for usage.\n");
        for (line, message, path) in [
            ("bogus", "unknown command \"bogus\" for \"sonarless-mcp\"", ""),
            (
                "scna",
                "unknown command \"scna\" for \"sonarless-mcp\"\n\nDid you mean this?\n\tscan\n",
                "",
            ),
            ("daemn", "unknown command \"daemn\" for \"sonarless-mcp\"", ""),
            ("--bogus scan", "unknown flag: --bogus", ""),
            (
                "--help=3",
                "invalid argument \"3\" for \"-h, --help\" flag: must be true or false\n--help takes no value",
                "",
            ),
            ("remote --bogus", "unknown flag: --bogus", " remote"),
            ("remote -x add", "unknown shorthand flag: 'x' in -x", " remote"),
            ("remote add", "accepts 1 arg(s), received 0", " remote add"),
            (
                "remote add x y",
                "accepts 1 arg(s), received 2\nunexpected argument: y",
                " remote add",
            ),
            ("remote add --url", "flag needs an argument: --url", " remote add"),
            (
                "remote add x --token-stdin 12",
                "accepts 1 arg(s), received 2\n--token-stdin takes no value",
                " remote add",
            ),
            (
                "remote sync a b c",
                "accepts between 1 and 2 arg(s), received 3\nunexpected argument: c",
                " remote sync",
            ),
            (
                "doctor x",
                "unknown command \"x\" for \"sonarless-mcp doctor\"",
                " doctor",
            ),
            ("doctor -yz", "unknown shorthand flag: 'z' in -z", " doctor"),
            (
                "doctor -y=3",
                "invalid argument \"3\" for \"-y, --yes\" flag: must be true or false",
                " doctor",
            ),
            ("doctor --=x", "bad flag syntax: --=x", " doctor"),
            ("doctor --help --bogus", "unknown flag: --bogus", " doctor"),
            (
                "scan a b",
                "accepts at most 1 arg(s), received 2\nunexpected argument: b",
                " scan",
            ),
            ("scan -D", "flag needs an argument: 'D' in -D", " scan"),
            (
                "scan --tests=12",
                "invalid argument \"12\" for \"--tests\" flag: must be true or false\n--tests takes no value",
                " scan",
            ),
            (
                "config a b",
                "accepts at most 1 arg(s), received 2\nunexpected argument: b",
                " config",
            ),
            ("config set A", "accepts 2 arg(s), received 1", " config set"),
            (
                "config set A --project B",
                "accepts 2 arg(s), received 3\nunexpected argument: B",
                " config set",
            ),
            (
                "config set --projct A B",
                "unknown flag: --projct\ndid you mean --project?",
                " config set",
            ),
        ] {
            assert_eq!(said(&root, line), format!("{message}\n{}", usage(path)), "{line}");
        }
        for (line, message) in [
            ("remote add x", "required flag(s) \"url\" not set\n"),
            (
                "upgrade --check --allow-unsigned",
                "if any flags in the group [check allow-unsigned] are set none of the others can be; \
                 [allow-unsigned check] were all set\n",
            ),
            (
                "upgrade --background --check --version x",
                "if any flags in the group [background check] are set none of the others can be; \
                 [background check] were all set\n",
            ),
        ] {
            assert_eq!(said(&root, line), message, "{line}");
        }
    }

    #[test]
    fn help_and_version_are_found_where_cobra_finds_them() {
        let root = crate::cli::root();
        for (line, path) in [
            ("", ""),
            ("-- scan", ""),
            ("-h bogus", ""),
            ("doctor x --help", " doctor"),
            ("help remote add", " remote add"),
            ("help remote bogus", " remote"),
        ] {
            let r = found(&root, line);
            assert_eq!(
                (r.found, r.path),
                (Found::Help, format!("sonarless-mcp{path}")),
                "{line}"
            );
        }
        assert_eq!(found(&root, "-v").found, Found::Version);
        assert_eq!(found(&root, "--version=true").found, Found::Version);
        assert_eq!(found(&root, "help a b").found, Found::UnknownTopic("`a` `b`".into()));
        assert!(help(&mut crate::cli::root(), "sonarless-mcp remote add").contains("Usage: sonarless-mcp remote add"));
    }

    #[test]
    fn a_wrong_command_below_a_group_is_an_error() {
        let root = crate::cli::root();
        assert!(said(&root, "skill lst").starts_with("unknown command \"lst\" for \"sonarless-mcp skill\"\n"));
    }

    #[test]
    fn a_guessed_command_names_the_real_one_or_the_tool() {
        let root = crate::cli::root();
        for (line, hint) in [
            ("remote-sync work", "did you mean `sonarless-mcp remote sync`?"),
            ("sonarless_remote_sync", "did you mean `sonarless-mcp remote sync`?"),
            ("mcp__sonarqube__sonarless_scan", "did you mean `sonarless-mcp scan`?"),
            (
                "search-issues --server local",
                "tool search_sonar_issues_in_projects directly",
            ),
            ("issues", "tool search_sonar_issues_in_projects directly"),
            (
                "mcp__sonarqube__search_security_hotspots",
                "tool search_security_hotspots directly",
            ),
            ("quality-gate", "tool get_project_quality_gate_status directly"),
        ] {
            let said = said(&root, line);
            assert!(
                said.contains(hint) && said.ends_with("--help' for usage.\n"),
                "{line}: {said}"
            );
        }
        assert!(said(&root, "report-issue").contains("did you mean `sonarless-mcp feedback`?"));
        for line in ["gateway status", "start-gateway", "investigate", "delegate", "bogus"] {
            assert!(!said(&root, line).contains("MCP server's tool"), "{line}");
        }
        // Each tool named exists.
        let tools = include_str!("../native/tools.json");
        for (_, tool) in TOOLS {
            assert!(tools.contains(&format!("\"{tool}\"")), "{tool}");
        }
    }

    #[test]
    fn an_unknown_flag_names_the_closest_flag() {
        let root = crate::cli::root();
        assert!(said(&root, "scan --tets").contains("did you mean --tests?"));
        assert!(said(&root, "scan --scaner").contains("did you mean --scanner?"));
        for line in ["scan --t", "scan -t", "scan --zzzz"] {
            let got = said(&root, line);
            assert!(
                !got.contains("did you mean") && got.contains("--help' for usage"),
                "{line}: {got}"
            );
        }
    }

    /// A switch with a number sibling, a text flag and no arguments, like ytrack's
    /// issue view.
    fn numbered() -> Command {
        let switch = |name| Arg::new(name).long(name).action(ArgAction::SetTrue);
        let view = Command::new("view")
            .arg(switch("comments"))
            .arg(
                Arg::new("comments-limit")
                    .long("comments-limit")
                    .value_parser(clap::value_parser!(u32)),
            )
            .arg(Arg::new("name").long("name"))
            .arg(switch("json"));
        Command::new("ytrack").subcommand(view)
    }

    #[test]
    fn a_number_after_a_switch_names_the_flag_for_numbers() {
        let want = "--comments takes no value; for a number use --comments-limit 12\n";
        assert!(said(&numbered(), "view --comments 12").contains(want));
        assert!(said(&numbered(), "view --comments=12").contains(want));
        assert!(said(&numbered(), "view --json 3").contains("--json takes no value\n"));
        // After --, and as another flag's value, it is no flag.
        for line in ["view -- --comments 12", "view --name --comments 12"] {
            assert!(!said(&numbered(), line).contains("takes no value"), "{line}");
        }
    }

    #[test]
    fn edit_distances() {
        for (a, b, want) in [
            ("tests", "tets", 1),
            ("hots", "host", 1),
            ("scanner", "scaner", 1),
            ("abc", "abc", 0),
            ("", "ab", 2),
            ("define", "tests", 5),
        ] {
            assert_eq!(edit_distance(a, b), want, "{a} {b}");
        }
        assert_eq!(levenshtein("hots", "host"), 2);
    }
}
