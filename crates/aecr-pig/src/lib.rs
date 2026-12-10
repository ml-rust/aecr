//! Parametric Intent Graph (PIG), semantic datum anchors, Command Bus, and 3-tier verification.

#![forbid(unsafe_code)]

pub mod algebraic;
pub mod bim_context;
pub mod bridge;
pub mod command;
pub mod datum;
pub mod error;
pub mod family;
pub mod formula;
pub mod graph;
pub mod ids;
pub mod material;
pub mod migration;
pub mod modify;
pub mod physics;
pub mod sketch_family;
pub mod snap;
#[cfg(feature = "store")]
pub mod store;
pub mod template;
pub mod verify;
pub mod view;

pub use algebraic::{
    AlgebraicCheckConfig, AlgebraicCheckReport, evaluate_algebraic_code_checks,
    run_tier1_algebraic_code_check,
};
pub use bim_context::{
    DesignOption, DesignOptionFilter, DesignOptionId, DesignOptionSetId, ElementPhase, NodeBimMeta,
    NodePhase, PhaseDefinition, PhaseFilter, PhaseGraphicStatus, PhaseId, ProjectBimContext,
    SharedCoordinates, ViewBimFilter, WorksetDefinition, WorksetId, WorksetLoadFilter,
    default_phases, evaluate_phase_status, phases_overlap,
};
pub use bridge::{CachedSolid, CadrGeometryCache, Mat4, eval_node_world_matrices};
pub use command::{Command, CommandBus, CommandRecord, ConflictResolution};
pub use datum::{
    AnchorStatus, DatumAnchor, FaceSignatureRef, OrphanReason, SurfaceKindRef, TopoTagRef,
    resolve_face_anchor,
};
pub use error::PigError;
#[cfg(feature = "store")]
pub use error::PigStoreError;
pub use family::{
    AecrfPackage, CURRENT_AECRF_SCHEMA_VERSION, ElementGroup, FamilyCatalog, FamilyCategory,
    FamilyDefinition, FamilyInstance, FamilyParamKind, FamilyParamSpec, FamilyParamValue,
    FamilyType, GroupInstance, PlaceInstanceSpec, PurgeReport, TypePropagationReport,
    starter_family_ids,
};
pub use formula::{detect_formula_cycles, evaluate_param_formula, evaluate_param_formula_set};
pub use graph::{
    NodeKind, NodePayload, PigGraph, PigNode, PigSnapshot, decode_msgpack, encode_msgpack,
};
pub use ids::{ActorId, ContentHash, ElementGuid, NodeId, RevisionId, Sha256Hasher};
pub use material::{
    PbrMaterialSpec, aec_material_registry, material_pbr_rgba, material_thermal_conductivity_w_mk,
    resolve_aec_material, to_femr_material_kind,
};
pub use migration::{
    CURRENT_ELEMENT_SCHEMA_VERSION, SchemaAuditEntry, SchemaMigrationReport, migrate_graph_schema,
};
pub use modify::{
    AlignAxis, AlignmentConstraint, PinRegistry, align_nodes, copy_elements_to_level, copy_nodes,
    linear_array, match_wall_properties, mirror_nodes, move_nodes, offset_wall, radial_array,
    rotate_nodes, split_wall_at, trim_extend_wall_to_line,
};
pub use physics::{
    DisciplineRunReport, MemberForceRecord, MemberStationForce, MepAcousticsReport,
    MepAcousticsSummary, MepDuctEvalConfig, MepDuctReport, MepDuctSummary, NodalDisplacementRecord,
    PigPhysicsSpec, StructuralEvalConfig, StructuralReport, StructuralSummary, Tier2Config,
    Tier2Report, parse_physics_spec, register_and_run_tier2, register_and_run_tier2_cpu,
    verify_mep_acoustics, verify_mep_duct_tree, verify_snapshot_tier2, verify_snapshot_tier2_cpu,
    verify_structural,
};
pub use sketch_family::{
    BuiltFamilyForm, ConstraintSketch2D, SketchConstraint, SketchDofReport, SketchFormOp,
    SketchPoint2D, SolvedFamilyProfile,
};
pub use snap::{
    MeasureResult, SnapCandidate, SnapEngine, SnapKind, SnapMask, SnapQuery, measure_angle_deg,
    measure_between,
};
#[cfg(feature = "store")]
pub use store::{
    CURRENT_SCHEMA_VERSION, CompactionPolicy, EDGE_ANCHOR, EDGE_INPUT, EDGE_PLACEMENT_PARENT,
    InFlightDraft, MIN_SUPPORTED_SCHEMA_VERSION, MigrationReport, PigStore, StartupRecoveryReport,
};
pub use template::{
    CURRENT_TEMPLATE_SCHEMA_VERSION, ProjectTemplate, TemplateLevel, TemplateViewFilter,
};
pub use verify::{
    CheckKind, Diagnostic, DiagnosticSeverity, VerificationPipeline, VerificationRecord,
    VerificationResult, VerificationState, VerificationTier, WaiverRecord,
};
pub use view::{
    LevelCutPlaneFilter, PigViewKind, RoomBoundary, ViewAnnotation, WallBoundaryMode,
    extract_room_boundary, extract_room_boundary_filtered, filter_annotations_for_view,
    shoelace_polygon_area_m2, shoelace_signed_area_2d,
};
