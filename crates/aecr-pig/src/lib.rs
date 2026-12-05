//! Parametric Intent Graph (PIG), semantic datum anchors, Command Bus, and 3-tier verification.

pub mod bim_context;
pub mod bridge;
pub mod command;
pub mod datum;
pub mod error;
pub mod graph;
pub mod ids;
pub mod physics;
#[cfg(feature = "store")]
pub mod store;
pub mod verify;

pub use bim_context::{
    DesignOption, DesignOptionFilter, DesignOptionId, DesignOptionSetId, NodeBimMeta, NodePhase,
    PhaseDefinition, PhaseFilter, PhaseGraphicStatus, PhaseId, ProjectBimContext,
    SharedCoordinates, ViewBimFilter, WorksetDefinition, WorksetId, WorksetLoadFilter,
    default_phases, evaluate_phase_status,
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
pub use graph::{NodeKind, NodePayload, PigGraph, PigNode, PigSnapshot};
pub use ids::{ActorId, ContentHash, ElementGuid, NodeId, RevisionId, Sha256Hasher};
pub use physics::{
    DisciplineRunReport, MepDuctEvalConfig, MepDuctReport, MepDuctSummary, PigPhysicsSpec,
    StructuralEvalConfig, StructuralReport, StructuralSummary, Tier2Config, Tier2Report,
    parse_physics_spec, register_and_run_tier2, register_and_run_tier2_cpu, verify_mep_duct_tree,
    verify_snapshot_tier2, verify_snapshot_tier2_cpu, verify_structural,
};
#[cfg(feature = "store")]
pub use store::{
    CURRENT_SCHEMA_VERSION, CompactionPolicy, EDGE_ANCHOR, EDGE_INPUT, EDGE_PLACEMENT_PARENT,
    InFlightDraft, MIN_SUPPORTED_SCHEMA_VERSION, MigrationReport, PigStore, StartupRecoveryReport,
};
pub use verify::{
    CheckKind, Diagnostic, DiagnosticSeverity, VerificationPipeline, VerificationRecord,
    VerificationState, VerificationTier, WaiverRecord,
};
