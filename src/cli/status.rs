//! STUB: ported by its slice.
use super::Verb;
use clap::Command;

pub const STATUS: Verb = Verb {
    command: || Command::new("status").about("Status"),
    run: |_| todo!("status"),
};
pub const STOP: Verb = Verb {
    command: || Command::new("stop").about("Stop"),
    run: |_| todo!("stop"),
};
