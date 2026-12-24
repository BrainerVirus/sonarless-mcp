//! The MCP side: the shared MCP containers of the java engine, the stdio bridge (proxy, cache, per-server routing and
//! defaults) and the HTTP gateway that serves the same bridge per workspace to direct clients.
pub mod cds;
mod container;
pub mod gateway;
pub mod shim;

pub use container::{Container, instance_label};
