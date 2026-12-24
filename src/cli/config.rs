//! `config`: shows the settings and edits the files they live in.
use super::{Env, Verb, dir_arg, join_problems, text};
use crate::config::{self, Config, env_var};
use crate::project::find_root;
use anyhow::{Result, anyhow};
use clap::{Arg, ArgAction, ArgMatches, Command};
use std::path::{Path, PathBuf};

pub const VERB: Verb = Verb {
    command,
    run: |args| match args.subcommand() {
        Some(("set", args)) => set(args),
        Some(("unset", args)) => unset(args),
        Some((_, args)) => get(args),
        None => show(text(args, "dir")),
    },
};

fn command() -> Command {
    let project = |help: &'static str| {
        Arg::new("project")
            .long("project")
            .action(ArgAction::SetTrue)
            .help(help)
    };
    let key = || Arg::new("KEY").value_name("KEY").required(true);
    Command::new("config")
        .about("Show, set or remove settings (effective values and where each comes from)")
        .long_about(
            "\
Show every setting's effective value and where it comes from: a default,
the user config.env, the project's .sonarless.env, or the environment.
Change one with `sonarless-mcp config set <KEY> <VALUE>` and remove it with
`sonarless-mcp config unset <KEY>`.",
        )
        .arg(dir_arg("dir"))
        .subcommand(
            Command::new("get")
                .about("Print a setting's effective value")
                .long_about(
                    "\
Print a setting's effective value for the current directory, after defaults,
config.env, the project's .sonarless.env and the environment. `sonarless-mcp config`
shows every setting and where each value comes from.",
                )
                .after_long_help("Examples:\n  sonarless-mcp config get SONARLESS_MCP_ENGINE")
                .arg(key()),
        )
        .subcommand(
            Command::new("set")
                .about("Set a setting in config.env (or the project's .sonarless.env)")
                .long_about(
                    "\
Set a setting in the user config.env, or with --project in the .sonarless.env
of the project in the current directory (only settings marked [project] in
--help). The key's line is replaced in place and the rest of the file is kept.
The value is checked as sonarless-mcp checks it on every start, and a bad one
is refused without changing the file. Running servers pick a change up the next
time they start; `sonarless-mcp config` shows the effective values.

Flags go before the key; everything after it is the value, as it is (quote a
value with spaces).",
                )
                .after_long_help(
                    "\
Examples:
  sonarless-mcp config set SONARLESS_MCP_ENGINE native
  sonarless-mcp config set SONARLESS_SONARQUBE_VERSION 26.12.0.136340-community
  sonarless-mcp config set SONARLESS_MCP_JAVA_OPTS \"-Xmx64m -XX:+UseSerialGC\"
  sonarless-mcp config set --project SONARLESS_PROJECT_KEY acme_web",
                )
                .arg(project("write the project's .sonarless.env instead of config.env"))
                // One argument of two values: flags end at the key, so a value such
                // as "-Xmx64m -XX:+UseSerialGC" is taken as it is.
                .arg(
                    Arg::new("setting")
                        .value_names(["KEY", "VALUE"])
                        .num_args(2)
                        .required(true)
                        .trailing_var_arg(true),
                ),
        )
        .subcommand(
            Command::new("unset")
                .about("Remove a setting from config.env (or the project's .sonarless.env)")
                .long_about(
                    "\
Remove a setting's line from the user config.env, or with --project from the
project's .sonarless.env, so its default (or a lower layer) applies again.",
                )
                .after_long_help("Examples:\n  sonarless-mcp config unset SONARLESS_MCP_ENGINE")
                .arg(project("edit the project's .sonarless.env instead of config.env"))
                .arg(key()),
        )
}

fn show(dir: Option<&str>) -> Result<()> {
    // An invalid port is shown as it is, then fails the command.
    let (e, problems) = Env::load_for_repair(Some(dir.filter(|d| !d.is_empty()).unwrap_or(".").as_ref()))?;
    println!(
        "# user config: {}\n# project config: {}",
        e.cfg.user_config_file().display(),
        e.project.root.join(".sonarless.env").display()
    );
    for line in e.cfg.describe() {
        println!("{line}");
    }
    join_problems(&problems)
}

fn get(args: &ArgMatches) -> Result<()> {
    let key = text(args, "KEY").unwrap_or_default();
    // An invalid port is printed as it is, then fails the command.
    let (e, problems) = Env::load_for_repair(Some(".".as_ref()))?;
    e.cfg.check_value(key, "", false)?;
    println!("{}", e.cfg.get(key));
    join_problems(&problems)
}

fn set(args: &ArgMatches) -> Result<()> {
    let mut setting = args.get_many::<String>("setting").into_iter().flatten();
    let mut next = || setting.next().map(String::as_str).unwrap_or_default();
    let (name, value) = (next(), next());
    let t = Target::find(args.get_flag("project"))?;
    t.set(name, value)?;
    println!("{name}={value} in {}", t.file.display());
    warn_env_override(name);
    Ok(())
}

fn unset(args: &ArgMatches) -> Result<()> {
    let name = text(args, "KEY").unwrap_or_default();
    let t = Target::find(args.get_flag("project"))?;
    if t.unset(name)? {
        println!("removed {name} from {}", t.file.display());
    } else {
        println!("{name} is not set in {}", t.file.display());
    }
    warn_env_override(name);
    Ok(())
}

/// The file `config set` and `config unset` edit: the user config.env, or with
/// --project the project's .sonarless.env.
struct Target {
    file: PathBuf,
    project: bool,
    cfg: Config,
}

impl Target {
    fn find(project: bool) -> Result<Self> {
        let root = project.then(|| find_root(".".as_ref()));
        Self::of(root.as_deref(), config::user_dirs)
    }

    fn of(root: Option<&Path>, dirs: impl Fn() -> Result<(PathBuf, PathBuf)>) -> Result<Self> {
        // Only the dirs: the values are checked against the defaults, so an invalid
        // one already in a file stays fixable from here.
        let mut cfg = Config::default();
        (cfg.config_dir, cfg.cache_dir) = dirs()?;
        Ok(Self {
            file: root.map_or_else(|| cfg.user_config_file(), |root| root.join(".sonarless.env")),
            project: root.is_some(),
            cfg,
        })
    }

    fn set(&self, name: &str, value: &str) -> Result<()> {
        self.cfg.check_value(name, value, self.project)?;
        config::set_in_file(&self.file, name, value).map_err(|e| self.failed(&e))
    }

    fn unset(&self, name: &str) -> Result<bool> {
        self.cfg.check_value(name, "", self.project)?;
        config::unset_in_file(&self.file, name).map_err(|e| self.failed(&e))
    }

    fn failed(&self, e: &anyhow::Error) -> anyhow::Error {
        anyhow!("{}: {e:#}", self.file.display())
    }
}

/// Says when an environment variable hides the file's value.
fn warn_env_override(name: &str) {
    if let Some(v) = env_var(name) {
        eprintln!("note: {name} is also set in your environment ({v:?}), which overrides the file");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn target(home: &Path, root: Option<&Path>) -> Target {
        Target::of(root, || Ok((home.into(), home.join("cache")))).unwrap()
    }

    #[test]
    fn a_setting_is_set_and_removed_in_its_file() {
        let home = tempfile::tempdir().unwrap();
        let t = target(home.path(), None);
        t.set("SONARLESS_IDLE_TIMEOUT", "45m").unwrap();
        t.set("SONARLESS_MCP_JAVA_OPTS", "-Xmx64m -XX:+UseSerialGC").unwrap();
        let text = || fs::read_to_string(home.path().join("config.env")).unwrap();
        let both = "SONARLESS_IDLE_TIMEOUT=45m\nSONARLESS_MCP_JAVA_OPTS=-Xmx64m -XX:+UseSerialGC\n";
        assert_eq!(text(), both);
        assert!(t.set("SONARLESS_SERVER_PORT", "eighty").is_err());
        assert!(t.set("SONARLESS_TYPO", "1").is_err());
        let project = target(home.path(), Some(home.path()));
        assert!(project.set("SONARLESS_SERVER_PORT", "9100").is_err());
        assert_eq!(text(), both, "a refused value changed the file");
        assert!(!home.path().join(".sonarless.env").exists());
        assert!(t.unset("SONARLESS_IDLE_TIMEOUT").unwrap());
        assert!(!t.unset("SONARLESS_IDLE_TIMEOUT").unwrap());
        project.set("SONARLESS_PROJECT_KEY", "acme").unwrap();
        assert!(home.path().join(".sonarless.env").exists());
    }

    #[test]
    fn a_bad_value_already_in_the_file_can_be_fixed() {
        let home = tempfile::tempdir().unwrap();
        let file = home.path().join("config.env");
        fs::write(&file, "SONARLESS_SERVER_PORT=99999\nSONARLESS_IDLE_TIMEOUT=bogus\n").unwrap();
        let t = target(home.path(), None);
        t.set("SONARLESS_WEB_HEAP", "192m").unwrap();
        t.set("SONARLESS_IDLE_TIMEOUT", "10m").unwrap();
        assert!(t.unset("SONARLESS_SERVER_PORT").unwrap());
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "SONARLESS_IDLE_TIMEOUT=10m\nSONARLESS_WEB_HEAP=192m\n"
        );
    }

    #[test]
    fn everything_after_the_key_is_the_value() {
        let parse = |line: &[&str]| command().try_get_matches_from([&["config", "set"], line].concat());
        let given = |line: &[&str]| {
            let m = parse(line).unwrap();
            let (_, m) = m.subcommand().unwrap();
            let words: Vec<_> = m.get_many::<String>("setting").unwrap().cloned().collect();
            (m.get_flag("project"), words)
        };
        assert_eq!(
            given(&["K", "-Xmx64m -X"]),
            (false, vec!["K".into(), "-Xmx64m -X".into()])
        );
        assert_eq!(
            given(&["K", "--project"]),
            (false, vec!["K".into(), "--project".into()])
        );
        assert!(given(&["--project", "K", "v"]).0);
        assert!(parse(&["K"]).is_err());
        assert!(parse(&["K", "a", "b"]).is_err());
    }
}
