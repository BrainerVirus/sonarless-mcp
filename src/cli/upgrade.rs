//! STUB: ported by its slice.
use super::Verb;
use crate::config::Config;
use clap::Command;

pub const VERB: Verb = Verb {
    command: || {
        Command::new("upgrade")
            .visible_alias("update")
            .about("Upgrade sonarless-mcp to the latest release and refresh the MCP image")
    },
    run: |_| todo!("upgrade"),
};

/// Starts the detached background run (`upgrade --background`) when one is due. It never blocks or fails the command
/// that triggered it.
pub fn auto_update(_cfg: &Config) {}

/// The first-run fallback that keeps the skill copies current, before the command `name` runs.
pub fn refresh_skills_before(_name: &str) {}
