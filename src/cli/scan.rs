//! STUB: ported by its slice.
use super::Verb;
use clap::Command;

pub const VERB: Verb = Verb {
    command: || Command::new("scan").about("Scan a project"),
    run: |_| todo!("scan"),
};
