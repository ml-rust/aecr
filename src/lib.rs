//! Unified pure-Rust open-source AEC/BIM platform facade.

pub mod analytical;
pub mod bundle;
pub mod civil_draw;
pub mod coordination;
pub mod ifc;
pub mod revit_bridge;
pub mod scan_to_bim;
pub mod script;
pub mod speckle;
pub mod timeliner;
pub(crate) mod xml;

pub use aecr_ai as ai;
pub use aecr_arch as arch;
pub use aecr_civil as civil;
pub use aecr_codes as codes;
pub use aecr_cost as cost;
pub use aecr_cost::rebar_cage;
pub use aecr_cost::rebar_cage::{
    DEFAULT_LAP_DIAMETER_MULTIPLIER, H10, H12, H16, H20, H25, REBAR_MASS_FACTOR_KG_PER_M_MM2,
    RebarCage3D, RebarMemberKind, RebarPolyline3D, RebarSpec, STANDARD_BS8666_STOCK_LENGTH_M,
    centerline_bend_radius_mm, mandrel_diameter_mm, polyline_length_m, rebar_mass_kg,
};
pub use aecr_draw as draw;
pub use aecr_pig as pig;
pub use aecr_sync as sync;
#[cfg(feature = "view")]
pub use aecr_view as view;
pub use bundle::{AecrbBundle, AecrbError, AecrbManifest, CURRENT_AECRB_SCHEMA_VERSION};
pub use coordination::federation;
pub use ifc::{
    AecrIfcError, IfcExportConfig, IfcImportConfig, IfcImportReport, append_rebar_cage_to_ifc,
    export_pig_to_ifc, export_rebar_cage_ifc43, export_rebar_cage_ifc43_with_config,
    import_ifc_bytes, import_ifc_into_bus, write_pig_to_ifc,
};
pub use matlr;
pub use revit_bridge::{
    AecrError, ElementDto, GridDto, LevelDto, ProjectInfo, REVIT_BRIDGE_SCHEMA_VERSION,
    RevitExchangePacket, RevitImportReport, SharedCoordinatesDto, UnmappedIntentWarning,
    export_revit_packet, import_revit_packet, revit_unique_id_to_guid,
};
pub use scan_to_bim::{
    ScanToBimConfig, ScanToBimError, ScanToBimProposal, ScanToBimSummary,
    extraction_to_proposal_batch,
};
pub use script::{
    DEFAULT_OUT_PORT, ScriptEdge, ScriptElementSpec, ScriptEngine, ScriptError, ScriptEvalResult,
    ScriptGraph, ScriptMathOp, ScriptNode, ScriptNodeKind, ScriptValue,
};
pub use speckle::{
    SpeckleBase, SpeckleError, SpeckleImportReport, SpeckleObjectStream, compute_speckle_hash,
    pig_to_speckle_stream, revit_packet_to_speckle, speckle_stream_to_pig,
};
pub use timeliner::{
    AutoAttachRule, CpmScheduleResult, CpmTaskResult, DependencyKind, DurationDistribution,
    ElementTimelineState, EvmSnapshot, MonteCarloConfig, MonteCarloResult, SCurvePoint,
    ScheduleTask, TaskDependency, TaskKind, TaskProgressRecord, TaskSensitivity, TimeLinerError,
    TimeLinerFrame, TimeLinerSchedule,
};
