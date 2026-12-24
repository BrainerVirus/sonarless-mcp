//! STUB: ported by its slice.
use super::Verb;
use clap::Command;

pub const VERB: Verb = Verb {
    command: || Command::new("skill").about("Manage the agent skill"),
    run: |_| todo!("skill"),
};
