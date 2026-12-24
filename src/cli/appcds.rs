//! STUB: ported by its slice.
use super::Verb;
use clap::Command;

pub const VERB: Verb = Verb {
    command: || Command::new("appcds").about("Show or rebuild the class-data archive of the shared MCP server"),
    run: |_| todo!("appcds"),
};
