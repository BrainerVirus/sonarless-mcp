//! The version command.
use super::Verb;
use crate::update::{ARCH, OS};
use clap::{Arg, ArgAction, Command};
use serde::Serialize;

pub const VERB: Verb = Verb {
    command: || {
        Command::new("version")
            .about("Show the sonarless-mcp version, commit, build date, Rust version and platform")
            .arg(
                Arg::new("json")
                    .long("json")
                    .action(ArgAction::SetTrue)
                    .help("print the version information as JSON"),
            )
    },
    run: |args| {
        if args.get_flag("json") {
            println!("{}", serde_json::to_string_pretty(&BUILD)?);
        } else {
            print!("{}", BUILD.text());
        }
        Ok(())
    },
};

const BUILD: Build = Build {
    version: env!("SONARLESS_BUILD_VERSION"),
    commit: env!("SONARLESS_BUILD_COMMIT"),
    date: env!("SONARLESS_BUILD_DATE"),
    rust: env!("SONARLESS_BUILD_RUSTC"),
    os: OS,
    arch: ARCH,
};

#[derive(Serialize)]
struct Build {
    version: &'static str,
    commit: &'static str,
    /// The commit's date (YYYY-MM-DD).
    date: &'static str,
    rust: &'static str,
    os: &'static str,
    arch: &'static str,
}

impl Build {
    /// "sonarless-mcp version 0.9.0 (2026-11-21)\ncommit abc1234\nrust 1.100.1 linux/amd64\n".
    /// An upgrade from any older release looks for the version in it.
    fn text(&self) -> String {
        let mut s = format!("sonarless-mcp version {}", self.version);
        if !self.date.is_empty() {
            s += &format!(" ({})", self.date);
        }
        if !self.commit.is_empty() {
            s += &format!("\ncommit {}", self.commit);
        }
        s += "\nrust ";
        if !self.rust.is_empty() {
            s += &format!("{} ", self.rust);
        }
        s + &format!("{}/{}\n", self.os, self.arch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_parts_are_left_out() {
        let full = Build {
            version: "1.2.3",
            commit: "abc1234",
            date: "2026-11-21",
            rust: "1.100.1",
            os: "linux",
            arch: "amd64",
        };
        assert_eq!(
            full.text(),
            "sonarless-mcp version 1.2.3 (2026-11-21)\ncommit abc1234\nrust 1.100.1 linux/amd64\n"
        );
        let bare = Build {
            commit: "",
            date: "",
            rust: "",
            ..full
        };
        assert_eq!(bare.text(), "sonarless-mcp version 1.2.3\nrust linux/amd64\n");
    }
}
