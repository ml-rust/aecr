//! Civil engineering authoring: TIN/DEM terrain, 3D alignments, corridors, site grading,
//! gravity pipe networks, earthworks, and detention stormwater.

pub mod alignment;
pub mod corridor;
pub mod earthworks;
pub mod error;
pub mod grading;
pub mod landxml;
pub mod las;
pub mod pipe_network;
pub mod sewerage;
pub mod shortcut;
pub mod stormwater;
pub mod summary;
pub mod surface_dag;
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
pub use landxml::{LandXmlAlignment, LandXmlDocument, LandXmlSurface, parse_landxml};
pub use las::{
    LAS_GROUND_CLASS, LasFilter, LasHeader, LasPointCloud, parse_las_header, parse_las_points,
};
pub use pipe_network::{
    GravityPipe, Manhole, PipeCheckRule, PipeHydraulicResult, PipeNetwork, PipeNetworkReport,
    PipeViolation, PipeViolationKind,
};
pub use sewerage::{
    ManholeInflow, ManholeScheduleRow, PeakFlowFormula, PumpingStationReport, PumpingStationSpec,
    PumpingStationViolation, SewerDesignCode, SewerFlowConfig, SewerNetwork, SewerNetworkReport,
    SewerPipe, SewerPipeMaterial, SewerPipeScheduleRow, SewerViolation, SewerViolationKind,
    analyze_pumping_station,
};
pub use shortcut::{
    DATA_SHORTCUT_SCHEMA_VERSION, DataShortcutEntry, DataShortcutKind, DataShortcutManifest,
    compute_payload_hash_hex,
};
pub use stormwater::{
    CatchmentSpec, GreenAmptSoilSpec, HydraulicsCheckReport, IdfCurve, OsdEvaluationResult,
    OsdPondSpec, evaluate_detention_pond, run_hydraulics_drainage_check,
};
pub use summary::{CivilSewerageSummary, CivilSiteSummary, SewerCodePreset};
pub use surface_dag::{SurfaceDefinition, SurfaceEditOp};
pub use tin::{CivilDomain, DemGrid, GradingPad, TinSpatialIndex, TinSurface};
