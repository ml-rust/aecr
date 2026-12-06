//! Wire DTOs and WebSocket event types for the `aecr-sync` HTTP/WebSocket server.

use std::collections::BTreeMap;

use aecr_pig::{ActorId, NodeId, PigSnapshot, RevisionId, VerificationPipeline};
use serde::{Deserialize, Serialize};

use crate::delta::{DeltaEnvelope, SyncApplyOutcome};
use crate::iso19650::{
    CdeState, ContainerId, ContainerMetadata, SuitabilityCode, TransitionRecord,
};
use crate::workset::{BorrowLease, BorrowRequest};

/// Live WebSocket synchronization event streamed from the server to connected clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SyncEvent {
    /// Initial handshake snapshot emitted immediately when a WebSocket client connects.
    Welcome {
        /// Current authoritative PIG graph revision.
        revision: RevisionId,
        /// Current authoritative PIG Merkle root hash encoded as 64-hex.
        root_hash: String,
        /// Current ISO 19650 container lifecycle state.
        cde_state: CdeState,
    },
    /// Broadcast emitted when an actor acquires exclusive borrow leases on one or more nodes.
    WorksetAcquired {
        /// Actor that acquired the borrow leases.
        actor: ActorId,
        /// Node identifiers locked for exclusive editing.
        nodes: Vec<NodeId>,
        /// UTC acquisition timestamp in nanoseconds.
        timestamp_utc_ns: u64,
    },
    /// Broadcast emitted when an actor releases borrow leases.
    WorksetReleased {
        /// Actor that released the borrow leases.
        actor: ActorId,
        /// Node identifiers whose borrow leases were released.
        nodes: Vec<NodeId>,
    },
    /// Broadcast emitted when an actor queues a borrow request for a node.
    BorrowRequested {
        /// Actor requesting exclusive access.
        requester: ActorId,
        /// Target PIG node identifier.
        node_id: NodeId,
        /// Request timestamp in milliseconds.
        requested_at_ms: u64,
        /// Human-readable reason for the borrow request.
        reason: String,
    },
    /// Broadcast emitted when a pending borrow request is granted and ownership transfers.
    BorrowGranted {
        /// Current owner or granter approving the handoff.
        granter: ActorId,
        /// Actor receiving the exclusive borrow lease.
        requester: ActorId,
        /// Transferred PIG node identifier.
        node_id: NodeId,
        /// UTC grant timestamp in nanoseconds.
        timestamp_utc_ns: u64,
    },
    /// Broadcast emitted when an administrator forcibly relinquishes a node borrow lease.
    WorksetForceRelinquished {
        /// Administrator executing the override.
        admin: ActorId,
        /// Target PIG node identifier.
        node_id: NodeId,
        /// Previous lease owner evicted by the override, if any.
        previous_owner: Option<ActorId>,
        /// Recorded administrative reason.
        reason: String,
    },
    /// Broadcast emitted when a container transitions across ISO 19650 CDE states.
    ContainerPromoted {
        /// Actor authorizing or executing the transition.
        actor: ActorId,
        /// Prior CDE lifecycle state.
        from_state: CdeState,
        /// New CDE lifecycle state.
        to_state: CdeState,
        /// Suitability code assigned to the container.
        suitability: SuitabilityCode,
        /// Container revision string after transition.
        revision: String,
    },
    /// Broadcast emitted when a pushed delta envelope is applied onto the authoritative room.
    DeltaApplied {
        /// Actor that pushed the delta envelope.
        actor: ActorId,
        /// Authoritative PIG graph revision after delta application.
        revision: RevisionId,
        /// Authoritative PIG Merkle root hash encoded as 64-hex after delta application.
        root_hash: String,
        /// Merge or fast-forward outcome returned by [`crate::delta::apply_delta`].
        outcome: SyncApplyOutcome,
    },
}

/// Server-level health response returned by `GET /health` on [`crate::server::SyncServer`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerHealthResponse {
    /// Health status string (`"ok"`).
    pub status: String,
    /// Number of registered project rooms on the server.
    pub project_count: usize,
}

/// Summary metadata for a single project room returned in project listings and creation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectSummary {
    /// Server-scoped project room identifier.
    pub project_id: String,
    /// ISO 19650 container metadata for the room.
    pub metadata: ContainerMetadata,
}

/// Response returned by `GET /v1/projects`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListProjectsResponse {
    /// Registered project rooms in sorted order.
    pub projects: Vec<ProjectSummary>,
}

/// Request payload for `POST /v1/projects`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreateProjectRequest {
    /// Optional explicit server room identifier (defaults to `container_id.canonical_code()`).
    #[serde(default)]
    pub project_id: Option<String>,
    /// Validated ISO 19650-2 container identifier.
    pub container_id: ContainerId,
    /// Initial container revision string (defaults to `"P01.01"`).
    #[serde(default)]
    pub revision: Option<String>,
    /// Optional initial [`PigSnapshot`] seeding the room graph.
    #[serde(default)]
    pub snapshot: Option<PigSnapshot>,
}

/// Request payload for `POST /v1/projects/{id}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreateRoomRequest {
    /// Validated ISO 19650-2 container identifier.
    pub container_id: ContainerId,
    /// Initial container revision string (defaults to `"P01.01"`).
    #[serde(default)]
    pub revision: Option<String>,
    /// Optional initial [`PigSnapshot`] seeding the room graph.
    #[serde(default)]
    pub snapshot: Option<PigSnapshot>,
}

/// Response returned by `GET /health` or `GET /v1/projects/{id}/health`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthResponse {
    /// Health status string (`"ok"`).
    pub status: String,
    /// Current PIG graph revision counter.
    pub revision: RevisionId,
    /// Current PIG Merkle root hash encoded as 64-character lowercase hex.
    pub root_hash: String,
    /// Current ISO 19650 container lifecycle state.
    pub cde_state: CdeState,
}

/// Response returned by `GET /state` or `GET /v1/projects/{id}/state`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoomStateResponse {
    /// ISO 19650 container metadata.
    pub metadata: ContainerMetadata,
    /// Complete deterministic PIG graph snapshot.
    pub snapshot: PigSnapshot,
    /// Active exclusive borrow leases keyed by [`NodeId`].
    pub leases: BTreeMap<NodeId, BorrowLease>,
    /// Ordered pending borrow requests awaiting owner approval.
    #[serde(default)]
    pub pending_requests: Vec<BorrowRequest>,
}

/// Request payload for `POST /worksets/acquire` and `POST /v1/projects/{id}/worksets/acquire`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcquireWorksetRequest {
    /// Actor requesting exclusive edit leases.
    pub actor: ActorId,
    /// Raw `u64` node identifiers to lock exclusively.
    pub nodes: Vec<u64>,
    /// UTC acquisition timestamp in nanoseconds.
    pub timestamp_utc_ns: u64,
}

/// Response returned by `POST /worksets/acquire` and `POST /v1/projects/{id}/worksets/acquire`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcquireWorksetResponse {
    /// Actor holding the acquired borrow leases.
    pub actor: ActorId,
    /// Acquired node identifiers.
    pub nodes: Vec<NodeId>,
    /// UTC acquisition timestamp in nanoseconds.
    pub timestamp_utc_ns: u64,
}

/// Request payload for `POST /worksets/release` and `POST /v1/projects/{id}/worksets/release`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseWorksetRequest {
    /// Actor releasing exclusive borrow leases.
    pub actor: ActorId,
    /// Specific node identifiers to release, or `None` to release every lease held by `actor`.
    pub nodes: Option<Vec<u64>>,
}

/// Response returned by `POST /worksets/release` and `POST /v1/projects/{id}/worksets/release`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseWorksetResponse {
    /// Actor whose leases were released.
    pub actor: ActorId,
    /// Node identifiers released by this operation.
    pub released: Vec<NodeId>,
}

/// Response returned by `POST /v1/projects/{id}/worksets/request-borrow`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestBorrowResponse {
    /// Enqueued or updated borrow request entry.
    pub request: BorrowRequest,
    /// Full ordered pending borrow request queue after this call.
    pub pending_requests: Vec<BorrowRequest>,
}

/// Request payload for `POST /v1/projects/{id}/worksets/grant-borrow`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantBorrowRequest {
    /// Current owner or granter approving the handoff.
    pub granter: ActorId,
    /// Actor whose queued borrow request is being granted.
    pub requester: ActorId,
    /// Target PIG node identifier.
    pub node_id: NodeId,
    /// UTC grant timestamp in nanoseconds.
    pub timestamp_utc_ns: u64,
}

/// Response returned by `POST /v1/projects/{id}/worksets/grant-borrow`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantBorrowResponse {
    /// Target PIG node identifier.
    pub node_id: NodeId,
    /// Newly granted exclusive [`BorrowLease`].
    pub lease: BorrowLease,
}

/// Request payload for `POST /v1/projects/{id}/worksets/force-relinquish`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForceRelinquishRequest {
    /// Administrator identifier performing the forced relinquish.
    pub admin: ActorId,
    /// Target PIG node identifier.
    pub node_id: NodeId,
    /// Audit reason explaining why the lease is forcibly relinquished.
    pub reason: String,
}

/// Response returned by `POST /v1/projects/{id}/worksets/force-relinquish`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForceRelinquishResponse {
    /// Administrator identifier performing the override.
    pub admin: ActorId,
    /// Target PIG node identifier.
    pub node_id: NodeId,
    /// Evicted [`BorrowLease`], or `None` if `node_id` was unborrowed.
    pub evicted: Option<BorrowLease>,
}

/// Request payload for `POST /v1/projects/{id}/containers/promote`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromoteContainerRequest {
    /// Target ISO 19650 lifecycle state (`Shared`, `Published`, `Archived`, or `WorkInProgress`).
    pub target_state: CdeState,
    /// Actor authorizing or executing the CDE promotion.
    pub actor: ActorId,
    /// ISO 19650 suitability code for `target_state`.
    pub suitability: SuitabilityCode,
    /// UTC transition timestamp in nanoseconds.
    pub timestamp_utc_ns: u64,
    /// Human-readable audit trail note or transmittal summary.
    pub note: String,
    /// Verification pipeline checks evaluated against the active graph revision (for `Shared`).
    #[serde(default)]
    pub pipeline: Option<VerificationPipeline>,
    /// Unresolved orphaned datum anchor count (for `Shared`, defaults to `0`).
    #[serde(default)]
    pub orphaned_anchors: usize,
    /// Published container revision string (for example, `"C01"`, used for `Published`).
    #[serde(default)]
    pub published_revision: Option<String>,
}

/// Response returned by `POST /v1/projects/{id}/containers/promote`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromoteContainerResponse {
    /// Recorded CDE lifecycle transition audit entry.
    pub transition: TransitionRecord,
    /// Updated [`ContainerMetadata`] after the promotion.
    pub metadata: ContainerMetadata,
}

/// Request payload for `POST /delta/push` and `POST /v1/projects/{id}/delta/push`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PushDeltaRequest {
    /// Actor pushing the delta envelope.
    pub actor: ActorId,
    /// Merkle-DAG delta envelope to validate and apply.
    pub envelope: DeltaEnvelope,
}

/// Response returned by `POST /delta/push` and `POST /v1/projects/{id}/delta/push`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushDeltaResponse {
    /// Outcome produced by [`crate::delta::apply_delta`].
    pub outcome: SyncApplyOutcome,
    /// Server PIG graph revision after applying the delta.
    pub revision: RevisionId,
    /// Server PIG Merkle root hash encoded as 64-character lowercase hex.
    pub root_hash: String,
}
