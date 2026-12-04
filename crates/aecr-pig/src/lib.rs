//! Parametric Intent Graph (PIG), semantic datum anchors, Command Bus, and 3-tier verification.

pub mod bridge;
pub mod command;
pub mod datum;
pub mod error;
pub mod graph;
pub mod ids;
pub mod verify;

pub use bridge::{CachedSolid, CadrGeometryCache, Mat4, eval_node_world_matrices};
pub use command::{Command, CommandBus, CommandRecord, ConflictResolution};
pub use datum::{
    AnchorStatus, DatumAnchor, FaceSignatureRef, OrphanReason, SurfaceKindRef, TopoTagRef,
    resolve_face_anchor,
};
pub use error::PigError;
pub use graph::{NodeKind, NodePayload, PigGraph, PigNode, PigSnapshot};
pub use ids::{ActorId, ContentHash, ElementGuid, NodeId, RevisionId, Sha256Hasher};
pub use verify::{
    CheckKind, Diagnostic, DiagnosticSeverity, VerificationPipeline, VerificationRecord,
    VerificationState, VerificationTier, WaiverRecord,
};
