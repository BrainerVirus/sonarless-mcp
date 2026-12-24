//! Local SonarQube for any project, plus a shared MCP server for AI agents.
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
        .filter(|v| !v.is_empty())
        .unwrap_or("dev")
}

fn main() {
    cli::main();
}
