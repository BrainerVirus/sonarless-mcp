//! STUB: ported by its slice.
use super::Verb;
use clap::Command;

pub const VERB: Verb = Verb {
    command: || Command::new("doctor").about("Check the setup"),
    run: |_| todo!("doctor"),
};
