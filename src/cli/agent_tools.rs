//! STUB: ported by its slice.
use super::Env;
use crate::mcp::shim::LocalTool;

/// The sonarless_* MCP tools for `e`'s workspace; none with SONARLESS_MCP_AGENT_TOOLS=false.
pub fn agent_tools(_e: &Env) -> Vec<LocalTool> {
    vec![]
}
