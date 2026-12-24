//! STUB: ported by its slice.
use super::Verb;
use clap::Command;

pub const VERB: Verb = Verb {
    command: || {
        Command::new("config").about("Show, set or remove settings (effective values and where each comes from)")
    },
    run: |_| todo!("config"),
};
