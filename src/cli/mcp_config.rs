//! STUB: ported by its slice.
use super::Verb;
use clap::Command;

pub const VERB: Verb = Verb {
    command: || {
        Command::new("mcp-config")
            .about("Print how to register sonarless-mcp in an AI client (direct HTTP or the stdio bridge)")
    },
    run: |_| todo!("mcp-config"),
};
