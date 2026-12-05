//! Error types for multi-discipline model coordination, clash detection, and BCF 3.0 exchange.

use thiserror::Error;

/// Errors returned by linked-model ingestion, clash reconciliation, and BCF 3.0 archive I/O.
#[derive(Debug, Error)]
pub enum CoordinationError {
    /// Underlying Parametric Intent Graph validation or lookup error.
    #[error("PIG error: {0}")]
    Pig(#[from] aecr_pig::PigError),

    /// Underlying IFC4 / IFC4.3 import or export error.
    #[error("IFC error: {0}")]
    Ifc(#[from] crate::ifc::AecrIfcError),

    /// Corrupted, truncated, unsupported, or CRC-mismatched ZIP/BCF archive.
    #[error("invalid archive: {0}")]
    InvalidArchive(String),

    /// Malformed or schema-invalid BCF 3.0 XML payload.
    #[error("invalid XML: {0}")]
    InvalidXml(String),

    /// Invalid linked model, coordinate system, clash rule, or missing clash identifier.
    #[error("invalid coordination model: {0}")]
    InvalidModel(String),
}
