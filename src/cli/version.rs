//! STUB: ported by its slice.
use super::Verb;
use clap::Command;

pub const VERB: Verb = Verb {
    command: || Command::new("version").about("Show the sonarless-mcp version, commit, build date and platform"),
    run: |_| todo!("version"),
};
