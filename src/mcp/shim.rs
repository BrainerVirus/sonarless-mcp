//! STUB: ported by its slice.
use anyhow::Result;
use serde_json::Value;
use std::sync::Arc;

/// One of sonarless-mcp's own tools, answered by the bridge.
#[derive(Clone)]
pub struct LocalTool {
    /// The tool as tools/list shows it (name, description, inputSchema, annotations).
    pub definition: Value,
    /// Runs it with its arguments; the text goes to the agent.
    pub run: Arc<dyn Fn(&Value) -> Result<String> + Send + Sync>,
}
