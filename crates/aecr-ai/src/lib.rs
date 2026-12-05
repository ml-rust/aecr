//! Bounded spatial MCP tools, GBNF command schemas, and Spatial Diff Staging.

pub mod error;
pub mod router;
pub mod schema;
pub mod staging;

pub use error::AiError;
pub use router::{McpContext, McpRouter};
pub use schema::{
    AiToolCall, MAX_QUERY_LIMIT, McpToolDef, mcp_tool_definitions, parse_tool_call_json,
    tool_gbnf_grammar, tool_json_schema,
};
pub use staging::{DiffReviewStatus, SpatialDiffSession, StagedDiffGroup};
