//! STUB: ported by its slice.
use super::Verb;
use clap::Command;

pub const VERB: Verb = Verb {
    command: || Command::new("mcp").about("MCP stdio server for AI clients (shares one SonarQube MCP for all of them)"),
    run: |_| todo!("mcp"),
};
