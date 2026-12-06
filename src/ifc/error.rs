//! Error types for `PigGraph` to IFC4.3 ADD2 export and import round-trips.

use thiserror::Error;

/// Errors returned while exporting [`aecr_pig::PigSnapshot`] models to IFC or importing STEP files.
#[derive(Debug, Error)]
pub enum AecrIfcError {
    /// Underlying Parametric Intent Graph (PIG) validation or command bus error.
    #[error("PIG graph error: {0}")]
    Pig(#[from] aecr_pig::PigError),

    /// Underlying architectural geometry or specification error.
    #[error("architectural error: {0}")]
    Arch(#[from] aecr_arch::ArchError),

    /// Underlying civil engineering alignment or terrain error.
    #[error("civil engineering error: {0}")]
    Civil(#[from] aecr_civil::CivilError),

    /// Underlying cost estimation or reinforcing cage validation error.
    #[error("cost/rebar error: {0}")]
    Cost(#[from] aecr_cost::CostError),

    /// Underlying STEP Part 21 lexing, indexing, or writing error.
    #[error("STEP Part 21 error: {0}")]
    Step(#[from] ifcr::step::StepError),

    /// Underlying IFC schema encoding or decoding error.
    #[error("IFC schema error: {0}")]
    Schema(#[from] ifcr::schema::SchemaError),

    /// Underlying IFC geometry tessellation error.
    #[error("IFC geometry error: {0}")]
    Geom(#[from] ifcr::geom::GeomError),

    /// Underlying CAD B-Rep modeling error.
    #[error("CAD B-Rep error: {0}")]
    Brep(#[from] cadr::brep::BrepError),

    /// Underlying CAD HLR or mesh tessellation error.
    #[error("CAD HLR error: {0}")]
    Hlr(#[from] cadr::hlr::HlrError),

    /// JSON serialization or deserialization error.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// Standard I/O error while streaming IFC output.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Semantic, topological, or geometric inconsistency in a PIG or IFC model.
    #[error("invalid IFC/PIG model: {0}")]
    InvalidModel(String),
}
