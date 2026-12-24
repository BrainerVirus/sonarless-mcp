//! STUB: ported by its slice.
use crate::config::Config;
use anyhow::Result;
use std::collections::BTreeMap;

/// The reserved name of the built-in server.
pub const LOCAL: &str = "local";

/// One remote SonarQube server.
#[derive(Clone, Debug, Default)]
pub struct Remote {
    pub name: String,
    pub url: String,
    /// The default branch for tools that take one ("" = the server's main branch).
    pub branch: String,
    /// The host port of its shared MCP container.
    pub port: u16,
    /// Maps a workspace's detected (local) project key to the remote's, when they differ (`remote sync --key`).
    pub projects: BTreeMap<String, String>,
}

/// The configured remotes, sorted by name.
pub fn load(_cfg: &Config) -> Result<Vec<Remote>> {
    Ok(vec![])
}
