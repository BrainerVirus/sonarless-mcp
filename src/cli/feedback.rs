//! STUB: ported by its slice.
use super::Verb;
use clap::Command;

pub const VERB: Verb = Verb {
    command: || Command::new("feedback").about("Draft feedback"),
    run: |_| todo!("feedback"),
};
