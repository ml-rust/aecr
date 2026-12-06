//! Error types for bounded MCP tool routing, schema parsing, and Spatial Diff Staging.

use thiserror::Error;

/// Errors returned by AI tool schema validation, read dispatch, and Spatial Diff Staging.
#[derive(Debug, Error)]
pub enum AiError {
    /// Tool call JSON or arguments failed semantic validation.
    #[error("invalid AI tool call: {0}")]
    InvalidToolCall(String),

    /// A mutation proposal tool was submitted to a read-only dispatch path.
    #[error("mutating tool '{0}' is not allowed in read-only dispatch")]
    MutatingToolNotAllowedInRead(String),

    /// A read-only query tool was submitted to the Spatial Diff Staging path.
    #[error("read-only tool '{0}' cannot be staged as a spatial diff")]
    ReadToolNotAllowedInStage(String),

    /// Referenced staged diff group identifier does not exist in the active session.
    #[error("staged diff group {0} not found")]
    GroupNotFound(u64),

    /// Attempted to accept or reject a staged diff group that is no longer pending.
    #[error("staged diff group {0} has already been decided")]
    GroupAlreadyDecided(u64),

    /// Underlying Parametric Intent Graph or Command Bus error.
    #[error("PIG error: {0}")]
    Pig(#[from] aecr_pig::PigError),

    /// Underlying cost estimation or rate book lookup error.
    #[error("cost error: {0}")]
    Cost(#[from] aecr_cost::CostError),

    /// Underlying statutory rule pack or compliance lookup error.
    #[error("statutory code error: {0}")]
    Code(#[from] aecr_codes::CodeError),

    /// JSON parsing or serialization error.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// SIMD JSON parsing or serialization error.
    #[error("SIMD JSON error: {0}")]
    SonicJson(#[from] sonic_rs::Error),
}

#[cfg(test)]
mod tests {
    use super::AiError;

    #[test]
    fn error_variants_format_cleanly() {
        let invalid = AiError::InvalidToolCall("inverted bbox".to_owned());
        assert!(invalid.to_string().contains("inverted bbox"));

        let mutating = AiError::MutatingToolNotAllowedInRead("propose_commands".to_owned());
        assert!(mutating.to_string().contains("propose_commands"));

        let read_in_stage = AiError::ReadToolNotAllowedInStage("query_by_bbox".to_owned());
        assert!(read_in_stage.to_string().contains("query_by_bbox"));

        let not_found = AiError::GroupNotFound(7);
        assert!(not_found.to_string().contains('7'));

        let decided = AiError::GroupAlreadyDecided(9);
        assert!(decided.to_string().contains('9'));
    }
}
