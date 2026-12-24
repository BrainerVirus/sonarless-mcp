//! STUB: ported by its slice.
use super::Verb;
use clap::Command;

pub const VERB: Verb = Verb {
    command: || Command::new("completion").about("Generate the autocompletion script for the specified shell"),
    run: |_| todo!("completion"),
};
