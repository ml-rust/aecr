//! Tier 2 background physics verification wiring (`femr`, `electr`, `mepr`) over PIG snapshots.

pub mod electrical;
pub mod mep;
pub mod runner;
pub mod schema;
pub mod structural;

pub use electrical::{
    ElectricalEvalConfig, ElectricalReport, ElectricalSummary, verify_electrical,
};
pub use mep::{
    FireSprinklerEvalConfig, FireSprinklerReport, FireSprinklerSummary, MepDuctEvalConfig,
    MepDuctReport, MepDuctSummary, MepHydraulicsEvalConfig, MepHydraulicsReport,
    MepHydraulicsSummary, MepThermalReport, MepThermalSummary, verify_fire_sprinkler,
    verify_mep_duct_tree, verify_mep_hydraulics, verify_mep_thermal,
};
pub use runner::{
    DisciplineRunReport, Tier2Config, Tier2Report, register_and_run_tier2,
    register_and_run_tier2_cpu, verify_snapshot_tier2, verify_snapshot_tier2_cpu,
};
pub use schema::{
    ElectricalGeneratorSpec, ElectricalVoltageFactor, FrictionFormulaDto, MepPipeLinkKindDto,
    MepPipeNodeKindDto, PigBeamDistributedLoad, PigNodalLoad, PigPhysicsSpec, PumpCurveDto,
    StructuralMaterialSpec, StructuralMemberDesign, StructuralSectionSpec,
    collect_anchor_target_ids, parse_physics_spec, resolve_grid_intersection_xy,
    resolve_grid_intersection_xyz, resolve_level_elevation, resolve_node_elevation,
    resolve_node_position,
};
pub use structural::{
    StructuralEvalConfig, StructuralReport, StructuralSummary, verify_structural,
};
