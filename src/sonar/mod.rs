//! The shared local SonarQube server: its container, readiness, admin API and the
//! token sonarless-mcp uses for scans and MCP.
mod aot;
pub mod api;
mod server;
pub mod sync;

pub use api::Client;
pub use server::{LABEL_MANAGED, LABEL_SPEC, Log, Server, port_hint};
