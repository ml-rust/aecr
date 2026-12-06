//! Error types for analytical exchange bridges (`SAF`, `EPANET 2.2`, `EPA SWMM 5.x`).

use thiserror::Error;

/// Errors returned while exporting or importing analytical solver exchange formats.
#[derive(Debug, Error)]
pub enum AnalyticalError {
    /// Underlying Parametric Intent Graph (PIG) validation or lookup error.
    #[error("PIG graph error: {0}")]
    Pig(#[from] aecr_pig::PigError),

    /// JSON serialization or deserialization error.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// SIMD JSON serialization or deserialization error.
    #[error("SIMD JSON error: {0}")]
    SonicJson(#[from] sonic_rs::Error),

    /// Text format parsing error with format label and 1-based line number.
    #[error("{format} parse error at line {line}: {message}")]
    ParseError {
        /// Analytical format identifier (for example, `"EPANET"` or `"SWMM"`).
        format: String,
        /// 1-based line number in the source text (`0` when line-independent).
        line: usize,
        /// Specific diagnostic message explaining the parse error.
        message: String,
    },

    /// Semantic, topological, or numerical inconsistency in an analytical model.
    #[error("invalid analytical model: {0}")]
    InvalidModel(String),
}
