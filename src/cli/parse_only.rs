//! The skill bench's parser (bench/fake.go): reads its command line as the real
//! binary does and prints what it understood as one JSON object, without running
//! any command. Only in builds with the `parse-only` feature.
use super::{go_switches, hints, root};
use anyhow::Result;
use clap::error::ErrorKind;
use clap::parser::ValueSource;
use clap::{ArgMatches, Command};
use serde::Serialize;
use std::collections::BTreeMap;
use std::ffi::OsString;

/// Set for the second run of this binary, which prints a usage error or the help
/// itself, so the first can capture what the user would see.
const PRINT: &str = "SONARLESS_PARSE_ONLY_PRINT";

/// `path` is empty when the binary answers by itself (a usage error, --help or
/// --version): then stdout, stderr and exit are its answer.
#[derive(Default, Serialize)]
struct Parsed {
    /// The command below the root, by its real name: "remote add".
    path: String,
    /// The options given, by long name. A switch is "true".
    flags: BTreeMap<String, String>,
    args: Vec<String>,
    help: bool,
    stdout: String,
    stderr: String,
    exit: i32,
}

pub fn main() -> Result<()> {
    let argv: Vec<OsString> = std::env::args_os().collect();
    let root = root();
    let args = go_switches(&root, argv.clone());
    let parsed = match root.clone().try_get_matches_from(args) {
        Ok(matches) => understood(&root, &matches),
        Err(e) if std::env::var_os(PRINT).is_some() => std::process::exit(hints::usage_error(e)),
        Err(e) => {
            let out = std::process::Command::new(crate::process::current_exe()?)
                .args(&argv[1..])
                .env(PRINT, "1")
                .output()?;
            Parsed {
                help: e.kind() == ErrorKind::DisplayHelp,
                stdout: String::from_utf8_lossy(&out.stdout).into(),
                stderr: String::from_utf8_lossy(&out.stderr).into(),
                exit: out.status.code().unwrap_or(1),
                ..Parsed::default()
            }
        }
    };
    println!("{}", serde_json::to_string(&parsed)?);
    Ok(())
}

fn understood(root: &Command, matches: &ArgMatches) -> Parsed {
    let mut parsed = Parsed::default();
    let mut path = vec![];
    let (mut command, mut matches) = (root, matches);
    loop {
        for arg in command.get_arguments() {
            let id = arg.get_id().as_str();
            if matches.value_source(id) != Some(ValueSource::CommandLine) {
                continue;
            }
            let values = matches.get_raw(id).into_iter().flatten();
            let values: Vec<String> = values.map(|v| v.to_string_lossy().into()).collect();
            match arg.get_long() {
                Some(long) => {
                    parsed.flags.insert(long.into(), values.join(","));
                }
                None => parsed.args.extend(values),
            }
        }
        let Some((name, below)) = matches.subcommand() else {
            break;
        };
        let Some(sub) = command.find_subcommand(name) else {
            break;
        };
        path.push(name);
        (command, matches) = (sub, below);
    }
    parsed.path = path.join(" ");
    parsed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_line_is_named_by_its_real_command_and_long_flags() {
        let root = root();
        let line = "sonarless-mcp scan --fail-on-gate=true -D a=b -D c=d --scanner=cli sub/dir";
        let args = go_switches(&root, line.split(' ').map(Into::into).collect());
        let p = understood(&root, &root.clone().try_get_matches_from(args).unwrap());
        assert_eq!(p.path, "scan");
        assert_eq!(p.args, ["sub/dir"]);
        assert_eq!(p.flags["fail-on-gate"], "true");
        assert_eq!(p.flags["scanner"], "cli");
        assert_eq!(p.flags.len(), 3, "{:?}", p.flags);

        let update = root.clone().try_get_matches_from(["sonarless-mcp", "update"]).unwrap();
        assert_eq!(understood(&root, &update).path, "upgrade");
    }
}
