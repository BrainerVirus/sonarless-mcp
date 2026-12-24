//! Modeled on ytrack's `ytrack skill` (github.com/BrainerVirus/youtrack-cli,
//! pkg/cmd/skill): list, sync, install, uninstall and print.
use super::{Verb, text};
use crate::clients::skill::{self, Foreign, Registry, SkillCopy, State};
use crate::clients::{Client, Env, json};
use crate::files::Lock;
use anyhow::{Result, anyhow, bail};
use clap::{Arg, ArgAction, ArgMatches, Command};
use serde::Serialize;
use std::io::{Write, stderr, stdout};
use std::path::{Path, PathBuf};

pub const VERB: Verb = Verb {
    command,
    run: |args| {
        if args.subcommand().is_none() {
            return print_help(command());
        }
        let mut io = Io {
            out: &mut stdout(),
            err: &mut stderr(),
        };
        run(&Env::real(), crate::version(), args, &mut io)
    },
};

const NO_COPIES: &str =
    "No installed copies of the sonarless-mcp skill are recorded; run `sonarless-mcp skill install`.";

/// The help of a command that only groups others.
pub fn print_help(command: Command) -> Result<()> {
    let name = format!("sonarless-mcp {}", command.get_name());
    Ok(command.bin_name(name).max_term_width(100).print_long_help()?)
}

fn command() -> Command {
    let flag = |name: &'static str, help: &'static str| Arg::new(name).long(name).action(ArgAction::SetTrue).help(help);
    let dir = |help: &'static str| Arg::new("dir").long("dir").value_name("skills-dir").help(help);
    Command::new("skill")
        .about("Print, install and keep up to date the sonarless-mcp agent skill")
        .long_about(
            "\
Print, install and keep up to date the agent skill that teaches coding
agents (Claude Code, Codex, Grok Build, opencode, VS Code) how to use
sonarless-mcp. The
skill is built into this binary and stamped with its version. sonarless-mcp
remembers where it installed the skill and rewrites the copies in your home
directory when it upgrades, or when a newer sonarless-mcp first runs. These
commands work offline.",
        )
        .subcommand(
            Command::new("install")
                .about("Install the skill into agents' skills directories")
                .long_about(
                    "\
Write the skill to <skills-dir>/sonarless-mcp/SKILL.md, stamped with this
version. Without --dir, install into the skills directories the detected
clients read: ~/.claude/skills for Claude Code, and ~/.agents/skills for
Codex, Grok Build (Cursor), opencode and VS Code. A copy an older
sonarless-mcp put in one of those clients' own directories (~/.codex/skills,
~/.cursor/skills, ~/.config/opencode/skills) is then removed, so no client
loads the skill twice.

sonarless-mcp records every directory it installs into (see skill list) and
keeps the copies in your home directory at its own version. A copy in a
repository, such as --dir .claude/skills inside a git work tree, is recorded
but changes only when you run this command again there.

A same-named skill sonarless-mcp did not write is refused and left untouched.

Prints each SKILL.md written, one per line; --json prints {path, version}
objects, one per line.",
                )
                .after_help(
                    "Examples:\n  sonarless-mcp skill install\n  sonarless-mcp skill install --dir .claude/skills",
                )
                .arg(dir(
                    "agent skills directory to install into, e.g. ~/.claude/skills (default: every detected client's)",
                ))
                .arg(flag("json", "print {path, version} as JSON, one object per line")),
        )
        .subcommand(
            Command::new("list")
                .about("List the installed copies of the skill")
                .long_about(
                    "\
List the skills directories sonarless-mcp installed the skill into, with the
version each copy holds and its state:
  current  the version of this sonarless-mcp
  stale    an older version (or a copy written before versions were stamped)
  newer    a newer sonarless-mcp's version; this one leaves it alone
  missing  deleted, or replaced by a skill sonarless-mcp did not write

UPDATES says how a copy is kept at sonarless-mcp's version: auto for a copy in
your home directory, which sonarless-mcp rewrites when a newer release first
runs (or now, with skill sync); manual for a copy in a repository (a git work
tree), which changes only when you run skill install --dir there.

Every run also records sonarless-mcp copies it finds unrecorded in a home
skills directory: ~/.agents/skills and those of Claude Code, Grok Build
(Cursor), opencode and Codex (copies installed before sonarless-mcp kept a list, or by another
tool such as npx skills add).

JSON fields (--json), an array:
  dir      the skills directory, e.g. /home/me/.claude/skills
  path     the skill directory, dir/sonarless-mcp
  version  metadata.version of its SKILL.md; empty when missing or unstamped
  state    current, stale, newer or missing
  managed  true when sonarless-mcp keeps it up to date (UPDATES auto)",
                )
                .arg(flag("json", "print the copies as a JSON array")),
        )
        .subcommand(
            Command::new("print")
                .about("Print the skill's SKILL.md")
                .long_about("Print the skill's SKILL.md, with metadata.version set to this sonarless-mcp's version."),
        )
        .subcommand(
            Command::new("sync")
                .about("Update every installed copy of the skill now")
                .long_about(
                    "\
Rewrite every copy of the skill in your home directory (UPDATES auto in
skill list) at this sonarless-mcp's version, and forget every copy that is
missing; a missing copy is not re-created. A copy in a repository is left
for skill install --dir.

A copy a newer sonarless-mcp installed is kept (it is not downgraded);
--force rewrites it at this version too.

sonarless-mcp does this by itself when it upgrades, and the first time a newer
release runs. It first records copies it finds unrecorded in a home skills
directory, such as ~/.agents/skills.

Prints one line per recorded directory: the action (updated, kept, dropped,
manual or failed), the skill directory and the version it holds. Exits 1
when a copy could not be rewritten.",
                )
                .arg(flag("force", "also rewrite copies a newer sonarless-mcp installed")),
        )
        .subcommand(
            Command::new("uninstall")
                .about("Remove the skill from a skills directory")
                .long_about(
                    "\
Remove <skills-dir>/sonarless-mcp and stop keeping it up to date. A
same-named skill sonarless-mcp did not write is refused and left untouched.
A symlink there is removed, not its target.",
                )
                .after_help("Examples:\n  sonarless-mcp skill uninstall --dir ~/.cursor/skills")
                .arg(dir("agent skills directory to remove the skill from")),
        )
}

/// Where a command writes; tests read it back.
struct Io<'a> {
    out: &'a mut dyn Write,
    err: &'a mut dyn Write,
}

fn run(e: &Env, version: &str, args: &ArgMatches, io: &mut Io) -> Result<()> {
    match args.subcommand() {
        Some(("install", args)) => install(e, version, text(args, "dir"), args.get_flag("json"), io),
        Some(("list", args)) => list(e, version, args.get_flag("json"), io),
        Some(("sync", args)) => sync(e, version, args.get_flag("force"), io),
        Some(("uninstall", args)) => uninstall(e, text(args, "dir").unwrap_or_default(), io),
        _ => Ok(io.out.write_all(skill::render(version).as_bytes())?),
    }
}

/// Every error in one, a line each.
fn join(errors: &[String]) -> Result<()> {
    if errors.is_empty() {
        return Ok(());
    }
    Err(anyhow!(errors.join("\n")))
}

fn install(e: &Env, version: &str, dir: Option<&str>, json_out: bool, io: &mut Io) -> Result<()> {
    #[derive(Serialize)]
    struct Installed<'a> {
        path: &'a Path,
        version: &'a str,
    }
    let mut detected = vec![]; // without --dir: their legacy copies are retired
    let mut dirs = vec![];
    match dir {
        Some("") => bail!("--dir needs a directory, e.g. --dir ~/.claude/skills"),
        Some(dir) => dirs.push(skill::absolute(&expand_home(e, dir))?),
        None => {
            detected.extend(Client::ALL.into_iter().filter(|c| c.detected(e)));
            for dir in detected.iter().map(|c| c.skill_dir(e)) {
                if !dirs.contains(&dir) {
                    dirs.push(dir);
                }
            }
            if dirs.is_empty() {
                bail!("no AI client with a skills directory found; pass --dir <skills-dir>");
            }
        }
    }
    let (mut installed, mut failed) = (vec![], vec![]);
    for dir in dirs {
        let path = match skill::install_dir(&dir, version) {
            Ok(path) => path,
            Err(err) if err.is::<Foreign>() => {
                failed.push(format!("{err}; remove it or choose another --dir"));
                continue;
            }
            Err(err) => {
                failed.push(format!("installing the skill into {}: {err:#}", dir.display()));
                continue;
            }
        };
        installed.push(dir);
        if json_out {
            let path = &path;
            writeln!(io.out, "{}", json::to_string(&Installed { path, version }))?;
        } else {
            writeln!(io.out, "{}", path.display())?;
        }
    }
    skill::record(e, &installed, version);
    join(&failed)?;
    for c in detected {
        match c.retire_legacy_skill(e) {
            Err(err) => writeln!(
                io.err,
                "warning: could not remove the old copy for {}: {err:#}",
                c.label()
            )?,
            Ok(Some(gone)) => writeln!(
                io.err,
                "Removed the old copy {} ({} reads {})",
                gone.display(),
                c.label(),
                c.skill_dir(e).display()
            )?,
            Ok(None) => {}
        }
    }
    writeln!(
        io.err,
        "Installed the sonarless-mcp skill {version}; `sonarless-mcp skill list` shows every copy."
    )?;
    Ok(())
}

/// The registry, opened under its lock, with any copies adopted on the way saved.
fn open_registry(e: &Env) -> Result<(Registry, Option<Lock>)> {
    let lock = skill::lock(e, skill::LOCK_WAIT);
    let mut registry = Registry::open(e)?;
    if registry.dirty() {
        let _ = registry.save();
    }
    Ok((registry, lock))
}

fn list(e: &Env, version: &str, json_out: bool, io: &mut Io) -> Result<()> {
    #[derive(Serialize)]
    struct Row {
        dir: PathBuf,
        path: PathBuf,
        version: String,
        state: &'static str,
        managed: bool,
    }
    let copies = {
        let (registry, _lock) = open_registry(e)?;
        registry.copies(e, version)
    };
    if json_out {
        let row = |c: &SkillCopy| Row {
            dir: c.dir.clone(),
            path: c.path.clone(),
            version: c.version.clone(),
            state: c.state.name(),
            managed: c.managed,
        };
        writeln!(
            io.out,
            "{}",
            json::to_string(&copies.iter().map(row).collect::<Vec<_>>())
        )?;
        return Ok(());
    }
    if copies.is_empty() {
        writeln!(io.err, "{NO_COPIES}")?;
        return Ok(());
    }
    let mut rows = vec![["DIR", "VERSION", "STATE", "UPDATES"].map(String::from)];
    rows.extend(copies.iter().map(|c| {
        [
            c.dir.display().to_string(),
            if c.version.is_empty() {
                "-".into()
            } else {
                c.version.clone()
            },
            c.state.name().into(),
            if c.managed { "auto" } else { "manual" }.into(),
        ]
    }));
    let width = |column: usize| rows.iter().map(|r| r[column].chars().count()).max().unwrap_or(0) + 2;
    let (dir, found, state) = (width(0), width(1), width(2));
    for [a, b, c, d] in &rows {
        writeln!(io.out, "{a:<dir$}{b:<found$}{c:<state$}{d}")?;
    }
    hints(version, &copies, io.err)
}

/// Tells how to bring stale, newer and missing copies in line.
fn hints(version: &str, copies: &[SkillCopy], err: &mut dyn Write) -> Result<()> {
    for c in copies.iter().filter(|c| c.state == State::Stale && !c.managed) {
        let found = if c.version.is_empty() {
            "(unstamped)"
        } else {
            &c.version
        };
        let dir = c.dir.display();
        writeln!(
            err,
            "{dir} is in a repository and holds the skill {found}; update it with `sonarless-mcp skill install --dir {dir}`"
        )?;
    }
    if copies.iter().any(|c| c.state == State::Stale && c.managed) {
        writeln!(
            err,
            "Run `sonarless-mcp skill sync` to update the stale copies in your home directory now."
        )?;
    }
    if let Some(newer) = copies.iter().rfind(|c| c.state == State::Newer) {
        writeln!(
            err,
            "A newer sonarless-mcp ({}) installed some copies; this one ({version}) leaves them alone. Upgrade with `sonarless-mcp upgrade`.",
            newer.version
        )?;
    }
    if copies.iter().any(|c| c.state == State::Missing) {
        writeln!(
            err,
            "`sonarless-mcp skill sync` forgets the missing copies; `sonarless-mcp skill install --dir <dir>` puts one back."
        )?;
    }
    Ok(())
}

fn sync(e: &Env, version: &str, force: bool, io: &mut Io) -> Result<()> {
    let (mut registry, _lock) = open_registry(e)?;
    if registry.dirs.is_empty() {
        writeln!(io.err, "{NO_COPIES}")?;
        return Ok(());
    }
    let before = registry.clone();
    let results = registry.sync(e, version, force);
    if !registry.same_as(&before)
        && let Err(err) = registry.save()
    {
        writeln!(io.err, "warning: could not save the list of skill copies: {err:#}")?;
    }
    let mut failed = vec![];
    for r in &results {
        let holds = if r.action == skill::DROPPED {
            "(missing)"
        } else {
            &r.version
        };
        if let Some(why) = &r.error {
            failed.push(format!("updating {}: {why}", r.path));
        }
        writeln!(io.out, "{}\t{}\t{holds}", r.action, r.path)?;
    }
    join(&failed)
}

fn uninstall(e: &Env, dir: &str, io: &mut Io) -> Result<()> {
    if dir.is_empty() {
        bail!("--dir is required, e.g. --dir ~/.cursor/skills");
    }
    let dir = skill::absolute(&expand_home(e, dir))?;
    let removed = skill::uninstall_dir(&dir)?;
    let (mut registry, _lock) = open_registry(e)?;
    if registry.forget(&dir)
        && let Err(err) = registry.save()
    {
        bail!("forgetting {}: {err:#}", dir.display());
    }
    if removed {
        writeln!(io.err, "Removed {}", dir.join("sonarless-mcp").display())?;
    } else {
        writeln!(io.err, "No sonarless-mcp skill in {}", dir.display())?;
    }
    Ok(())
}

/// Expands a leading "~" (as in --dir=~/.claude/skills, which most shells leave alone)
/// to the home directory.
fn expand_home(e: &Env, dir: &str) -> PathBuf {
    match dir.strip_prefix('~') {
        Some(rest) if (rest.is_empty() || rest.starts_with(['/', std::path::MAIN_SEPARATOR])) && e.home.has_root() => {
            crate::clients::at(&e.home, rest.trim_start_matches(['/', std::path::MAIN_SEPARATOR]))
        }
        _ => dir.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clients::tests::Home;
    use std::fs;

    /// Runs `skill args...` as release 2.0.0: stdout, stderr and the error.
    fn call(h: &Home, args: &[&str]) -> (String, String, Option<String>) {
        let matches = command().try_get_matches_from([&["skill"], args].concat()).unwrap();
        let (mut out, mut err) = (vec![], vec![]);
        let result = run(
            &h.env,
            "2.0.0",
            &matches,
            &mut Io {
                out: &mut out,
                err: &mut err,
            },
        );
        let text = |b| String::from_utf8(b).unwrap();
        (text(out), text(err), result.err().map(|e| e.to_string()))
    }

    /// Copies at the same, an older and a newer version, and a deleted one.
    fn home_with_copies() -> (Home, [String; 4]) {
        let h = Home::new("linux");
        let dirs = [
            ".agents/skills",
            ".claude/skills",
            ".cursor/skills",
            ".config/opencode/skills",
        ]
        .map(|d| crate::clients::at(&h.env.home, d));
        for (dir, version) in dirs.iter().zip(["2.0.0", "1.0.0", "3.0.0", "2.0.0"]) {
            skill::install_dir(dir, version).unwrap();
        }
        skill::record(&h.env, &dirs, "2.0.0");
        fs::remove_dir_all(dirs[3].join("sonarless-mcp")).unwrap();
        let dirs = dirs.map(|d| d.display().to_string());
        (h, dirs)
    }

    /// The copy in a skills directory, as it is printed.
    fn copy(dir: &str) -> String {
        std::path::Path::new(dir).join("sonarless-mcp").display().to_string()
    }

    #[test]
    fn list_shows_each_state_and_what_to_do_about_it() {
        let (h, [current, stale, newer, missing]) = home_with_copies();
        let (out, err, failed) = call(&h, &["list"]);
        assert_eq!(failed, None);
        let w = missing.len() + 2;
        let want = format!(
            "{:<w$}VERSION  STATE    UPDATES\n{current:<w$}2.0.0    current  auto\n{stale:<w$}1.0.0    stale    auto\n\
             {newer:<w$}3.0.0    newer    auto\n{missing:<w$}-        missing  auto\n",
            "DIR"
        );
        assert_eq!(out, want);
        for hint in [
            "sonarless-mcp skill sync` to update the stale copies",
            "A newer sonarless-mcp (3.0.0)",
            "forgets the missing copies",
        ] {
            assert!(err.contains(hint), "{hint} not in {err}");
        }
        let (out, ..) = call(&h, &["list", "--json"]);
        let path = serde_json::to_string(&copy(&current)).unwrap();
        let current = serde_json::to_string(&current).unwrap();
        let first =
            format!(r#"[{{"dir":{current},"path":{path},"version":"2.0.0","state":"current","managed":true}},"#);
        assert!(out.starts_with(&first), "{out}");
    }

    #[test]
    fn list_says_how_to_update_a_copy_in_a_repository() {
        let h = Home::new("linux");
        fs::create_dir_all(h.env.home.join("app/.git")).unwrap();
        let dir = h.env.home.join("app").join("skills");
        skill::install_dir(&dir, "1.0.0").unwrap();
        skill::record(&h.env, std::slice::from_ref(&dir), "1.0.0");
        let (out, err, _) = call(&h, &["list"]);
        assert!(out.contains("manual") && err.contains(&format!("skill install --dir {}`", dir.display())));
    }

    #[test]
    fn sync_keeps_a_newer_copy_unless_forced() {
        let (h, [current, stale, newer, missing]) = home_with_copies();
        let (out, ..) = call(&h, &["sync"]);
        assert_eq!(
            out,
            format!(
                "updated\t{}\t2.0.0\nupdated\t{}\t2.0.0\nkept\t{}\t3.0.0\ndropped\t{}\t(missing)\n",
                copy(&current),
                copy(&stale),
                copy(&newer),
                copy(&missing)
            )
        );
        let (out, ..) = call(&h, &["sync", "--force"]);
        assert!(out.contains(&format!("updated\t{}\t2.0.0", copy(&newer))) && !out.contains("dropped"));
    }

    #[test]
    fn install_print_and_uninstall() {
        let mut h = Home::new("linux");
        let file = h.env.home.join("skills").join("sonarless-mcp").join("SKILL.md");
        let (out, err, failed) = call(&h, &["install", "--dir", "~/x/../skills"]);
        assert_eq!((out, failed), (format!("{}\n", file.display()), None));
        assert!(err.contains("`sonarless-mcp skill list` shows every copy"));
        let (printed, ..) = call(&h, &["print"]);
        assert_eq!(fs::read_to_string(&file).unwrap(), printed);
        assert!(printed.contains("version: \"2.0.0\""));

        let dir = h.env.home.join("skills").display().to_string();
        let (_, err, failed) = call(&h, &["uninstall", "--dir", &dir]);
        assert_eq!((err, failed), (format!("Removed {}\n", copy(&dir)), None));
        assert!(!file.exists());
        assert_eq!(call(&h, &["list", "--json"]).0, "[]\n");
        assert!(call(&h, &["uninstall"]).2.unwrap().starts_with("--dir is required"));

        h.env.look = Box::new(|_| None);
        assert!(
            call(&h, &["install"])
                .2
                .unwrap()
                .starts_with("no AI client with a skills directory")
        );

        h.write("skills/sonarless-mcp/SKILL.md", "mine");
        let foreign = format!("{dir}/sonarless-mcp holds a skill sonarless-mcp did not install");
        let refused = format!("{foreign}; remove it or choose another --dir");
        assert_eq!(call(&h, &["install", "--dir", &dir]).2, Some(refused));
        assert_eq!(call(&h, &["uninstall", "--dir", &dir]).2, Some(foreign));
        assert_eq!(fs::read_to_string(&file).unwrap(), "mine");
    }
}
