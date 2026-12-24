//! STUB: ported by its slice.
use super::Verb;
use clap::Command;

pub const VERB: Verb = Verb {
    command: || Command::new("remote").about("Manage remote SonarQube servers the MCP tools can also query"),
    run: |_| todo!("remote"),
};
