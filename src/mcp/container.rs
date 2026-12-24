//! STUB: ported by its slice.
use crate::config::Config;
use crate::sonar::Log;
use anyhow::Result;
use std::sync::Arc;

/// The `key=value` label of cfg's instance on its MCP containers.
pub fn instance_label(_cfg: &Config) -> String {
    todo!()
}

/// One shared MCP server container: the local one (talking to the local SonarQube) or one per remote server.
#[derive(Clone)]
pub struct Container {
    pub cfg: Arc<Config>,
    pub log: Log,
    pub port: u16,
    name: String,
}

impl Container {
    pub fn local(cfg: Arc<Config>, log: Log) -> Self {
        Self {
            name: cfg.mcp_container(),
            port: cfg.port(crate::config::MCP_PORT),
            cfg,
            log,
        }
    }
    pub fn remote(cfg: Arc<Config>, log: Log, name: &str, _url: &str, port: u16) -> Self {
        Self {
            name: format!("{}-{name}", cfg.mcp_container()),
            port,
            cfg,
            log,
        }
    }
    pub fn name(&self) -> String {
        self.name.clone()
    }
    /// The MCP endpoint on the host.
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/mcp", self.port)
    }
    pub fn running_image_id(&self) -> Option<String> {
        todo!()
    }
    /// Starts (or creates/recreates) the container and waits until it answers.
    pub fn ensure(&self) -> Result<()> {
        todo!()
    }
    /// Whether its /health answers now.
    pub fn alive(&self) -> bool {
        todo!()
    }
    pub fn running(&self) -> bool {
        todo!()
    }
    pub fn stop(&self) -> Result<()> {
        crate::docker::stop(&self.name)
    }
}
