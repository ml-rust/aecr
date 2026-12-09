//! Error types and structured AXP diagnostics for `aecr-axp`.

use serde_json::{Value, json};
use thiserror::Error;

/// Errors returned by [`crate::BimSessionEngine`], [`crate::AecAxpHost`], workflows,
/// review auditors, and loopback routers.
#[derive(Debug, Error)]
pub enum AecrAxpError {
    /// Underlying AXP runtime or registry error.
    #[error("AXP runtime error: {0}")]
    Axp(#[from] axp_core::Error),

    /// Parametric Intent Graph (PIG) or Command Bus error.
    #[error("PIG error: {0}")]
    Pig(#[from] aecr_pig::PigError),

    /// Spatial Diff staging or AI tool schema error.
    #[error("AI staging error: {0}")]
    Ai(#[from] aecr_ai::AiError),

    /// 5D quantity takeoff or BOQ compiler error.
    #[error("cost error: {0}")]
    Cost(#[from] aecr_cost::CostError),

    /// Building code evaluation error.
    #[error("code compliance error: {0}")]
    Codes(#[from] aecr_codes::CodeError),

    /// Civil terrain, alignment, grading, or sewerage error.
    #[error("civil error: {0}")]
    Civil(#[from] aecr_civil::CivilError),

    /// 2D drawing sheet or export error.
    #[error("drawing error: {0}")]
    Draw(#[from] aecr_draw::DrawError),

    /// Multi-discipline coordination or clash error.
    #[error("coordination error: {0}")]
    Coordination(#[from] aecr::coordination::CoordinationError),

    /// 4D/5D construction schedule error.
    #[error("timeliner error: {0}")]
    TimeLiner(#[from] aecr::TimeLinerError),

    /// buildingSMART IDS parsing or validation error.
    #[error("IDS validation error: {0}")]
    Ids(#[from] ifcr::ids::IdsError),

    /// IFC STEP export or import error.
    #[error("IFC error: {0}")]
    Ifc(#[from] aecr::AecrIfcError),

    /// Optimistic concurrency check failed because document revision changed.
    #[error("revision conflict: expected {expected}, actual {actual}")]
    RevisionConflict {
        /// Revision expected by the caller.
        expected: u64,
        /// Authoritative revision currently held by the engine.
        actual: u64,
    },

    /// Structured engineering or schema validation error with actionable guidance.
    #[error("validation error [{code}]: {hint}")]
    StructuredValidation {
        /// Stable machine-readable validation code (for example `"HOST_NOT_FOUND"`).
        code: String,
        /// Optional element GUID or node identifier associated with the error.
        guid: Option<String>,
        /// Optional parameter or property field name that failed validation.
        field: Option<String>,
        /// Actionable remediation hint for callers and AI agents.
        hint: String,
    },

    /// Requested artifact or byte range could not be retrieved.
    #[error("artifact not found or invalid byte range: {0}")]
    ArtifactNotFound(String),

    /// Undo or redo stack was empty.
    #[error("history stack empty: {0}")]
    HistoryEmpty(String),

    /// Invalid capability input parameter or unsupported option.
    #[error("invalid input: {0}")]
    InvalidInput(String),

    /// Workspace path validation or filesystem I/O error.
    #[error("filesystem error: {0}")]
    Filesystem(String),

    /// Operation was cooperatively cancelled before completion.
    #[error("operation cancelled")]
    Cancelled,

    /// BYOK LLM transport, protocol, or harness error.
    #[error("LLM error: {0}")]
    Llm(String),
}

impl AecrAxpError {
    /// Converts this error into an [`axp_core::Error`] suitable for in-process capability handlers.
    #[must_use]
    pub fn into_axp_error(&self) -> axp_core::Error {
        match self {
            Self::RevisionConflict { expected, actual } => axp_core::Error::RevisionConflict {
                expected: format!("rev-{expected}"),
                current: Some(format!("rev-{actual}")),
            },
            Self::Cancelled => axp_core::Error::JobCancelled,
            Self::InvalidInput(reason) => axp_core::Error::InvalidParams {
                reason: reason.clone(),
            },
            Self::StructuredValidation { .. } => axp_core::Error::InvalidParams {
                reason: self.to_structured_json().to_string(),
            },
            other => axp_core::Error::JobSpawn {
                reason: other.to_string(),
            },
        }
    }

    /// Serializes this error into a deterministic machine-readable JSON object.
    #[must_use]
    pub fn to_structured_json(&self) -> Value {
        match self {
            Self::RevisionConflict { expected, actual } => json!({
                "error_kind": "revision_conflict",
                "message": self.to_string(),
                "expected_revision": expected,
                "actual_revision": actual,
            }),
            Self::StructuredValidation {
                code,
                guid,
                field,
                hint,
            } => json!({
                "error_kind": "structured_validation",
                "code": code,
                "guid": guid,
                "field": field,
                "hint": hint,
                "message": self.to_string(),
            }),
            Self::ArtifactNotFound(detail) => json!({
                "error_kind": "artifact_not_found",
                "message": detail,
            }),
            Self::HistoryEmpty(detail) => json!({
                "error_kind": "history_empty",
                "message": detail,
            }),
            Self::InvalidInput(detail) => json!({
                "error_kind": "invalid_input",
                "message": detail,
            }),
            Self::Filesystem(detail) => json!({
                "error_kind": "filesystem",
                "message": detail,
            }),
            Self::Cancelled => json!({
                "error_kind": "cancelled",
                "message": self.to_string(),
            }),
            Self::Llm(detail) => json!({
                "error_kind": "llm",
                "message": detail,
            }),
            other => json!({
                "error_kind": "domain_error",
                "message": other.to_string(),
            }),
        }
    }
}
