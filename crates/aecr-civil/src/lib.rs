//! Civil engineering authoring: TIN/DEM terrain, 3D alignments, corridors, site grading,
//! gravity pipe networks, earthworks, and detention stormwater.

pub mod alignment;
pub mod corridor;
pub mod earthworks;
pub mod error;
pub mod grading;
pub mod pipe_network;
pub mod shortcut;
pub mod stormwater;
pub mod tin;

pub use alignment::{
    Alignment3D, AlignmentSample, HorizontalAlignment, HorizontalElement, TurnSign,
    VerticalElement, VerticalProfile,
};
pub use corridor::{
    Assembly, CorridorEngine, CorridorResult, CorridorSection, CorridorSpec, Subassembly,
    SuperelevationSchedule, SuperelevationStation,
};
pub use earthworks::{EarthworkSummary, compute_cut_fill_tin, earthwork_to_cost_inputs};
pub use error::CivilError;
pub use grading::{
    FeatureLine3D, GradingEngine, GradingResult, GradingSide, GradingSpec, GradingTarget,
};
pub use pipe_network::{
    GravityPipe, Manhole, PipeCheckRule, PipeHydraulicResult, PipeNetwork, PipeNetworkReport,
    PipeViolation, PipeViolationKind,
};
pub use shortcut::{
    DATA_SHORTCUT_SCHEMA_VERSION, DataShortcutEntry, DataShortcutKind, DataShortcutManifest,
    compute_payload_hash_hex,
};
pub use stormwater::{
    CatchmentSpec, GreenAmptSoilSpec, IdfCurve, OsdEvaluationResult, OsdPondSpec,
    evaluate_detention_pond,
};
pub use tin::{CivilDomain, DemGrid, GradingPad, TinSpatialIndex, TinSurface};
