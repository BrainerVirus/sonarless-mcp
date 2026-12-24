//! The upgrade command and the background run other commands start. The wording
//! follows ytrack's `ytrack upgrade` (github.com/BrainerVirus/youtrack-cli).
use super::{Env, Verb, stderr_log, text};
use crate::clients::skill::refresh_skills;
use crate::config::{Config, MCP_IMAGE};
use crate::update::{self, Client, Done, Http, Outcome, Ran, Upgrader};
use crate::{docker, gofmt};
use anyhow::{Context, Result};
use clap::{Arg, ArgAction, ArgMatches, Command};
use std::path::Path;
use std::time::{Duration, SystemTime};

/// Bounds a whole upgrade: the release check and the downloads.
const UPGRADE_LIMIT: Duration = Duration::from_secs(10 * 60);
/// Bounds `upgrade --refresh`, which nobody waits for.
const REFRESH_LIMIT: Duration = Duration::from_secs(30);

pub const VERB: Verb = Verb {
    command: || {
        let flag = |name: &'static str| Arg::new(name).long(name).action(ArgAction::SetTrue);
        Command::new("upgrade")
            .visible_alias("update")
            .about("Upgrade sonarless-mcp to the latest release and refresh the MCP image")
            .long_about(LONG)
            .after_long_help(EXAMPLES)
            .arg(
                flag("check")
                    .conflicts_with("allow-unsigned")
                    .help("only report whether a newer release exists; change nothing"),
            )
            .arg(
                Arg::new("version")
                    .long("version")
                    .value_name("tag")
                    .help("install this release tag (e.g. v0.9.0) instead of the latest"),
            )
            .arg(
                flag("allow-unsigned")
                    .help("with --version: install an older release published before signing, on its checksum alone"),
            )
            .arg(
                flag("background")
                    .hide(true)
                    .conflicts_with_all(["check", "version", "allow-unsigned"])
                    .help("the daily background run: quiet, log-friendly, waits a day after a release"),
            )
            .arg(
                flag("refresh")
                    .hide(true)
                    .conflicts_with_all(["background", "check", "version", "allow-unsigned"])
                    .help("refresh the cached latest release (the notice's handed-off check)"),
            )
    },
    run,
};

const LONG: &str = "\
Upgrade sonarless-mcp to the latest release, or to the release named by --version,
then, with the java engine, pull the latest SonarQube MCP image (the shared
container picks it up the next time it starts from stopped).

The release's checksums file must carry a Sigstore (cosign keyless) signature
made by this repository's release workflow on GitHub Actions, and the archive
must match its SHA-256 in that file. The new binary must then run
`sonarless-mcp version`; only then is the running binary replaced, atomically.
Any failed check refuses the upgrade and changes nothing; the next start runs
the new binary. A binary built from source does not upgrade itself: reinstall it
with the installer, or name a release with --version.

Releases published before signing existed (v0.8.1 and older) carry no
signature. To go back to one of them, name it and pass --allow-unsigned: it is
then installed on its checksum alone. A later release without a signature, or
any release whose signature fails, is always refused.

sonarless-mcp also upgrades itself in the background, once a newer release is
a day old (checked daily); SONARLESS_AUTO_UPDATE=false turns that off. In a
terminal, a one-line notice on stderr names a newer release at most once a day;
SONARLESS_UPDATE_NOTICE=false turns it off.

GitHub's API allows 60 requests an hour per IP address without a token: set
GH_TOKEN (or GITHUB_TOKEN), or log in with gh, to raise that. When the API is
rate-limited anyway, releases are read from the github.com releases page.";

const EXAMPLES: &str = "\
Examples:
  sonarless-mcp upgrade
  sonarless-mcp upgrade --check
  sonarless-mcp upgrade --version v0.9.0
  sonarless-mcp upgrade --version v0.8.1 --allow-unsigned";

fn run(args: &ArgMatches) -> Result<()> {
    let cfg = Env::machine()?.cfg;
    if args.get_flag("refresh") {
        let client = Client::new(Http::within(REFRESH_LIMIT));
        return update::refresh(&client, &update::state_path(&cfg.cache_dir), SystemTime::now())
            .context("release check");
    }
    let up = Upgrader::new(&cfg, UPGRADE_LIMIT, stderr_log())?;
    if args.get_flag("background") {
        run_background(&cfg, &up);
        return Ok(());
    }
    let tag = text(args, "version").filter(|t| !t.is_empty());
    if args.get_flag("check") {
        print!("{}", checked(&up.check(tag)?, tag));
        return Ok(());
    }
    let res = up.upgrade(tag, args.get_flag("allow-unsigned"));
    if let Ok(res) = &res {
        if matches!(res.done, Done::Installed { unsigned: true, .. }) {
            eprintln!(
                "warning: {} has no signature; it was installed on its checksum alone (--allow-unsigned)",
                res.latest
            );
        }
        print!("{}", upgraded(res, tag));
    }
    print!(
        "{}",
        skills_after(res.as_ref().ok(), refresh_skills_rows, sync_skills, "")
    );
    refresh_image(&cfg, "");
    Ok(res.map(drop)?)
}

/// What `upgrade --check` reports.
fn checked(res: &Outcome, tag: Option<&str>) -> String {
    let (current, latest) = (&res.current, &res.latest);
    if res.newer {
        format!(
            "sonarless-mcp {latest} is available (installed: {current})\n{}\n\
             Run `sonarless-mcp upgrade` to install it.\n",
            res.url
        )
    } else if !update::is_release(current) {
        format!("the latest release is {latest} (installed: {current}, a development build)\n")
    } else if tag.is_some() && latest != current {
        format!("sonarless-mcp {latest} is older than the installed {current}\n")
    } else {
        format!("sonarless-mcp {current} is up to date\n")
    }
}

/// What `upgrade` reports.
fn upgraded(res: &Outcome, tag: Option<&str>) -> String {
    let (current, latest) = (&res.current, &res.latest);
    match &res.done {
        Done::Installed { path, .. } => {
            // Not newer: an older release, named with --version.
            let verb = if res.newer { "Upgraded" } else { "Installed" };
            format!(
                "{verb} sonarless-mcp {current} to {latest} ({}); restart your AI clients to use it\n",
                path.display()
            )
        }
        _ if tag.is_some() => format!("sonarless-mcp {current} is already installed\n"),
        _ => format!("sonarless-mcp {current} is up to date\n"),
    }
}

/// `upgrade --background`, which `auto_update` starts: its output goes to
/// update.log, one timestamped line per event.
fn run_background(cfg: &Config, up: &Upgrader) {
    let stamp = format!("{} ", gofmt::rfc3339(up.now));
    // The state file replaced it.
    let _ = std::fs::remove_file(cfg.cache_dir.join("last-update-check"));
    let mut res = None;
    if update::is_release(&up.current) {
        match up.background() {
            Ok(done) => {
                print!("{}", background_line(&done, &stamp));
                res = Some(done);
            }
            Err(e) => eprintln!("{stamp}upgrade failed: {e}"),
        }
    }
    print!(
        "{}",
        skills_after(res.as_ref(), refresh_skills_rows, sync_skills, &stamp)
    );
    refresh_image(cfg, &stamp);
}

fn background_line(res: &Outcome, stamp: &str) -> String {
    let latest = &res.latest;
    match &res.done {
        Done::Nothing => String::new(),
        Done::Installed { path, .. } => format!(
            "{stamp}upgraded sonarless-mcp {} -> {latest} ({}); restart your AI clients to use it\n",
            res.current,
            path.display()
        ),
        Done::Waiting => {
            let published = res.published_at.and_then(|t| jiff::Timestamp::try_from(t).ok());
            format!(
                "{stamp}sonarless-mcp {latest} was published at {}; waiting {} before installing it\n",
                published.map_or("0001-01-01T00:00:00Z".into(), |t| t.to_string()),
                gofmt::duration(update::SOAK_PERIOD)
            )
        }
        Done::BackingOff(until) => format!(
            "{stamp}the last background upgrade failed; next attempt after {}\n",
            until.map(gofmt::rfc3339).unwrap_or_default()
        ),
    }
}

/// What a sync did to one skill copy: action, directory and version.
type SkillRow = [String; 3];

fn refresh_skills_rows() -> Vec<SkillRow> {
    refresh_skills()
        .into_iter()
        .map(|r| [r.action, r.path, r.version])
        .collect()
}

fn sync_skills(exe: &Path) -> Ran {
    update::run_binary(exe, &["skill", "sync"])
}

/// Brings the agent skill copies in line after an upgrade run and returns one
/// line per copy. When a newer binary was installed, the running (old) one would
/// stamp its own version, so the new binary's `skill sync` rewrites them instead;
/// a release without that command (0.9.0 and older) refreshes them on its first
/// run. A downgrade leaves the copies alone (they are newer; the older binary
/// keeps them). Without an install, this binary's own refresh runs.
fn skills_after(
    res: Option<&Outcome>,
    refresh: impl FnOnce() -> Vec<SkillRow>,
    sync: impl FnOnce(&Path) -> Ran,
    stamp: &str,
) -> String {
    let home = crate::config::home_dir();
    let table = |rows: &[SkillRow]| skill_table(rows, home.as_deref(), stamp);
    let Some((res, path)) = res.and_then(|res| match &res.done {
        Done::Installed { path, .. } => Some((res, path)),
        _ => None,
    }) else {
        return table(&refresh());
    };
    if !res.newer {
        return String::new();
    }
    let ran = sync(path);
    let rows = parse_skill_sync(&String::from_utf8_lossy(&ran.output));
    let mut out = table(&rows);
    if ran.error.is_some() {
        out += &if rows.is_empty() {
            format!(
                "{stamp}the agent skill copies take sonarless-mcp {} the next time it runs\n",
                res.latest
            )
        } else {
            format!("{stamp}some agent skill copies were not updated; `sonarless-mcp skill list` shows them\n")
        };
    }
    out
}

/// Reads `skill sync` output: action, skill directory and version per line,
/// tab-separated. Other lines are skipped.
fn parse_skill_sync(output: &str) -> Vec<SkillRow> {
    let row = |line: &str| {
        let fields: Vec<String> = line.split('\t').map(Into::into).collect();
        fields.try_into().ok()
    };
    output.lines().filter_map(row).collect()
}

/// The rows aligned, the home directory as ~:
///
/// ```text
/// updated    ~/.claude/skills/sonarless-mcp    0.17.0
/// ```
fn skill_table(rows: &[SkillRow], home: Option<&Path>, stamp: &str) -> String {
    let tilde = |path: &str| {
        let rest = Path::new(path).strip_prefix(home?).ok()?;
        Some(Path::new("~").join(rest).display().to_string())
    };
    let rows: Vec<_> = rows
        .iter()
        .map(|[action, path, version]| (action, tilde(path).unwrap_or_else(|| path.clone()), version))
        .collect();
    let actions = rows.iter().map(|r| r.0.chars().count()).max().unwrap_or_default() + 4;
    let paths = rows.iter().map(|r| r.1.chars().count()).max().unwrap_or_default() + 4;
    rows.iter()
        .map(|(action, path, version)| format!("{stamp}{action:<actions$}{path:<paths$}{version}\n"))
        .collect()
}

/// Pulls the configured MCP image when Docker is available and the java engine
/// is in use (the native engine runs no MCP image).
fn refresh_image(cfg: &Config, stamp: &str) {
    if cfg.native() || docker::available().is_err() {
        return;
    }
    let image = cfg.get(MCP_IMAGE);
    let before = docker::image_id(image);
    if let Err(e) = docker::run_within(UPGRADE_LIMIT, &["pull", "-q", image]) {
        eprintln!("{stamp}pull {image}: {e}");
    } else if docker::image_id(image) != before {
        println!("{stamp}pulled a newer {image}; used from the next MCP start");
    }
}

/// Starts the detached background run (`upgrade --background`) when one is due:
/// once a day (release check, MCP image refresh) and once a newer release has
/// soaked a day. It never blocks or fails the command that triggered it.
pub fn auto_update(cfg: &Config) {
    // A new release may carry a new skill text: keep installed copies current.
    refresh_skills();
    if background_due(cfg, crate::version(), SystemTime::now()) {
        let _ = crate::idle::spawn::detached(cfg, "update.log", &["upgrade", "--background"]);
    }
}

/// Whether to start a background run now, recorded as started.
fn background_due(cfg: &Config, version: &str, now: SystemTime) -> bool {
    if !update::enabled(cfg, version) {
        return false;
    }
    let path = update::state_path(&cfg.cache_dir);
    let due = update::read_state(&path).run_due(version, now);
    if due {
        update::update_state(&path, |s| s.auto.started_at = Some(now));
    }
    due
}

/// The first-run fallback that keeps the skill copies current after an upgrade
/// the new binary did not sync (one run by an older sonarless-mcp, a package
/// manager or a manual copy): before the command `name` it silently runs the
/// refresh, which does nothing unless a sync is due.
pub fn refresh_skills_before(name: &str) {
    if refreshes_skills(name) {
        refresh_skills();
    }
}

/// The skill commands manage the copies themselves; upgrade reports its own
/// refresh; version is the upgrade's smoke test of a binary not yet in place.
fn refreshes_skills(name: &str) -> bool {
    !["skill", "upgrade", "version", "doctor", "help", "completion"].contains(&name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AUTO_UPDATE;
    use crate::update::fake::{FakeRelease, Fixture, hours, now};

    fn parses(args: &[&str]) -> bool {
        let line = [&["sonarless-mcp"], args].concat();
        super::super::root().try_get_matches_from(line).is_ok()
    }

    #[test]
    fn flags_that_contradict_each_other_are_refused() {
        for args in [
            &["upgrade", "--check", "--version", "v1.0.0"][..],
            &["update", "--version", "v0.8.1", "--allow-unsigned"],
            &["upgrade", "--background"],
        ] {
            assert!(parses(args), "{args:?}");
        }
        for args in [
            &["upgrade", "--check", "--allow-unsigned"][..],
            &["upgrade", "--refresh", "--check"],
            &["upgrade", "--refresh", "--background"],
            &["upgrade", "--background", "--version", "v1.0.0"],
            &["upgrade", "extra"],
        ] {
            assert!(!parses(args), "{args:?}");
        }
    }

    #[test]
    fn a_check_reports_both_versions() {
        let fx = Fixture::new("1.0.0", &[FakeRelease::new("0.9.0"), FakeRelease::new("1.1.0")]);
        let check = |tag| checked(&fx.up.check(tag).unwrap(), tag);
        assert_eq!(
            check(None),
            "sonarless-mcp 1.1.0 is available (installed: 1.0.0)\n\
             https://github.com/BrainerVirus/sonarless-mcp/releases/tag/v1.1.0\n\
             Run `sonarless-mcp upgrade` to install it.\n"
        );
        assert_eq!(
            check(Some("v0.9.0")),
            "sonarless-mcp 0.9.0 is older than the installed 1.0.0\n"
        );
        let mut res = fx.up.check(None).unwrap();
        (res.current, res.newer) = ("1.1.0".into(), false);
        assert_eq!(checked(&res, None), "sonarless-mcp 1.1.0 is up to date\n");
        res.current = "dev".into();
        assert_eq!(
            checked(&res, None),
            "the latest release is 1.1.0 (installed: dev, a development build)\n"
        );
    }

    fn row(action: &str, path: &str, version: &str) -> SkillRow {
        [action.into(), path.into(), version.into()]
    }

    fn after(res: Option<&Outcome>, output: &str, fails: bool) -> String {
        let sync = |_: &Path| Ran {
            output: output.into(),
            error: fails.then(|| "exit status 1".into()),
        };
        skills_after(res, || vec![row("own", "/x", "1.0.0")], sync, "T ")
    }

    #[test]
    fn a_new_binary_syncs_the_skill_copies() {
        let fx = Fixture::new("1.0.0", &[FakeRelease::new("0.9.0"), FakeRelease::new("1.1.0")]);
        let own = "T own    /x    1.0.0\n";
        assert_eq!(after(None, "", false), own);

        let newer = fx.up.upgrade(None, false).unwrap();
        let path = fx.up.exe.display();
        assert_eq!(
            upgraded(&newer, None),
            format!("Upgraded sonarless-mcp 1.0.0 to 1.1.0 ({path}); restart your AI clients to use it\n")
        );
        let output = "updated\t/h/.claude/s\t1.1.0\nnoise\nkept\t/h/.agents/skills\t9.0.0\r\n";
        let table = "T updated    /h/.claude/s         1.1.0\nT kept       /h/.agents/skills    9.0.0\n";
        assert_eq!(after(Some(&newer), output, false), table);
        assert_eq!(
            after(Some(&newer), "error: unknown command", true),
            "T the agent skill copies take sonarless-mcp 1.1.0 the next time it runs\n"
        );
        assert!(after(Some(&newer), output, true).ends_with("`sonarless-mcp skill list` shows them\n"));

        let older = fx.up.upgrade(Some("v0.9.0"), false).unwrap();
        assert!(upgraded(&older, Some("v0.9.0")).starts_with("Installed sonarless-mcp 1.0.0 to 0.9.0"));
        assert_eq!(after(Some(&older), output, false), "", "a downgrade leaves the copies");
    }

    #[cfg(unix)]
    #[test]
    fn the_home_directory_prints_as_a_tilde() {
        let rows = [
            row("updated", "/home/me/.claude/s", "1"),
            row("kept", "/home/meg/s", "2"),
        ];
        assert_eq!(
            skill_table(&rows, Some(Path::new("/home/me")), ""),
            "updated    ~/.claude/s    1\nkept       /home/meg/s    2\n"
        );
    }

    #[test]
    fn the_background_log_says_what_happened() {
        let fresh = FakeRelease {
            published_at: Some(now() - hours(2)),
            ..FakeRelease::new("1.1.0")
        };
        let fx = Fixture::new("1.0.0", &[fresh]);
        let mut res = fx.up.background().unwrap();
        assert_eq!(
            background_line(&res, "T "),
            "T sonarless-mcp 1.1.0 was published at 2026-11-21T10:00:00Z; waiting 24h0m0s before installing it\n"
        );
        res.done = Done::BackingOff(Some(now()));
        let until = gofmt::rfc3339(now());
        assert_eq!(
            background_line(&res, "T "),
            format!("T the last background upgrade failed; next attempt after {until}\n")
        );
        res.done = Done::Nothing;
        assert_eq!(background_line(&res, "T "), "");
    }

    #[test]
    fn a_background_run_starts_once_when_due() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config::for_test(dir.path());
        cfg.set_for_test(AUTO_UPDATE, "true");
        for version in ["dev", "1.0.0-SNAPSHOT-abc"] {
            assert!(!background_due(&cfg, version, now()), "{version}");
        }
        assert!(background_due(&cfg, "1.0.0", now()));
        assert!(!background_due(&cfg, "1.0.0", now()), "started again at once");
        assert!(background_due(&cfg, "1.0.0", now() + hours(24)));
        cfg.set_for_test(AUTO_UPDATE, "false");
        assert!(!background_due(&cfg, "1.0.0", now() + hours(72)));
    }

    #[test]
    fn only_other_commands_refresh_the_skill_first() {
        for (name, want) in [("status", true), ("remote", true), ("skill", false), ("version", false)] {
            assert_eq!(refreshes_skills(name), want, "{name}");
        }
    }
}
