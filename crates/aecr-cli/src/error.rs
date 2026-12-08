//! Unified error type for the `aecr` CLI binary.

use thiserror::Error;

/// Errors returned while parsing CLI arguments, loading projects, or executing subcommands.
#[derive(Debug, Error)]
pub enum CliError {
    /// Invalid or missing CLI subcommand, flag, or positional argument.
    #[error("usage error: {0}")]
    Usage(String),

    /// Filesystem or standard stream I/O error.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// JSON parsing or serialization error.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// SIMD JSON parsing or serialization error.
    #[error("SIMD JSON error: {0}")]
    SonicJson(#[from] sonic_rs::Error),

    /// STEP Part 21 lexing or indexing error.
    #[error("IFC STEP error: {0}")]
    IfcrStep(#[from] ifcr::step::StepError),

    /// IFC schema, spatial tree, or georeferencing decoding error.
    #[error("IFC schema error: {0}")]
    IfcrSchema(#[from] ifcr::schema::SchemaError),

    /// IDS XML parsing or validation error.
    #[error("IDS error: {0}")]
    IfcrIds(#[from] ifcr::ids::IdsError),

    /// Parametric Intent Graph or Command Bus error.
    #[error("PIG error: {0}")]
    Pig(#[from] aecr_pig::PigError),

    /// Quantity takeoff, rate book, or BOQ compilation error.
    #[error("cost error: {0}")]
    Cost(#[from] aecr_cost::CostError),

    /// Statutory compliance rule evaluation error.
    #[error("statutory code error: {0}")]
    Code(#[from] aecr_codes::CodeError),

    /// 2D drawing sheet compilation or vector export error.
    #[error("drawing error: {0}")]
    Draw(#[from] aecr_draw::DrawError),

    /// ISO 19650 CDE container or promotion gate error.
    #[error("sync error: {0}")]
    Sync(#[from] aecr_sync::SyncError),

    /// AI tool call parsing, dispatch, or Spatial Diff Staging error.
    #[error("AI tool error: {0}")]
    Ai(#[from] aecr_ai::AiError),

    /// CAD B-Rep geometry construction or topology error.
    #[error("CAD B-Rep error: {0}")]
    CadrBrep(#[from] cadr::brep::BrepError),

    /// CAD HLR projection or section slicing error.
    #[error("CAD HLR error: {0}")]
    CadrHlr(#[from] cadr::hlr::HlrError),

    /// IFC4 / IFC4.3 STEP Part 21 import or export error.
    #[error("IFC export error: {0}")]
    Ifc(#[from] aecr::AecrIfcError),

    /// Analytical exchange (`SAF`, `EPANET`, `SWMM`) error.
    #[error("analytical exchange error: {0}")]
    Analytical(#[from] aecr::analytical::AnalyticalError),

    /// Multi-discipline linked-model coordination, clash detection, or BCF 3.0 error.
    #[error("coordination error: {0}")]
    Coordination(#[from] aecr::coordination::CoordinationError),

    /// Headless AXP host, rendering, audit, or loopback server error.
    #[error("AXP error: {0}")]
    Axp(#[from] aecr_axp::AecrAxpError),
}
