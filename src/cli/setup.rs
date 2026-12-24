//! STUB: ported by its slice.
use super::Verb;
use clap::Command;

pub const VERB: Verb = Verb {
    command: || Command::new("setup").about("Register the MCP server in AI clients"),
    run: |_| todo!("setup"),
};
