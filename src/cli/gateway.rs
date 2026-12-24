//! STUB: ported by its slice.
use super::Verb;
use clap::Command;

pub const SERVE: Verb = Verb {
    command: || Command::new("serve").about("Gateway"),
    run: |_| todo!("serve"),
};
pub const ENSURE: Verb = Verb {
    command: || Command::new("ensure").about("Ensure the gateway"),
    run: |_| todo!("ensure"),
};
