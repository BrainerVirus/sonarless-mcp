//! Local SonarQube for any project, plus a shared MCP server for AI agents.
#![cfg_attr(feature = "parse-only", allow(dead_code))] // it parses commands and runs none

mod cli;
mod clients;
mod config;
mod docker;
mod files;
mod gofmt;
mod http;
mod idle;
mod mcp;
mod native;
mod process;
mod project;
mod remote;
mod scan;
mod sonar;
mod update;

/// The running version: a release's, or "dev".
pub fn version() -> &'static str {
    env!("SONARLESS_BUILD_VERSION")
}

#[cfg(not(feature = "parse-only"))]
fn main() {
    cli::main();
}

#[cfg(feature = "parse-only")]
fn main() -> anyhow::Result<()> {
    cli::parse_only::main()
}
