//! Wire DTOs and WebSocket event types for the `aecr-sync` HTTP/WebSocket server.

use std::collections::BTreeMap;

use aecr_pig::{ActorId, ContentHash, NodeId, PigSnapshot, RevisionId, VerificationPipeline};
use serde::{Deserialize, Serialize};

use crate::chunk::DeltaFrameHeader;
use crate::delta::{DeltaEnvelope, SyncApplyOutcome};
use crate::error::SyncError;
use crate::iso19650::{
    CdeState, ContainerId, ContainerMetadata, SuitabilityCode, TransitionRecord,
};
use crate::workset::{BorrowLease, BorrowRequest};

/// Ephemeral collaborator camera, cursor, and selection presence frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresenceFrame {
    /// Collaborator actor identifier publishing this presence update.
    pub actor_id: ActorId,
    /// Human-readable display name shown in collaborator overlays.
    pub display_name: String,
    /// RGBA highlight color `[r, g, b, a]` for this collaborator.
    pub color_rgba: [u8; 4],
    /// Camera eye position in world millimeters `[x, y, z]`.
    pub camera_eye_mm: [i64; 3],
    /// Active 3D cursor position in world millimeters `[x, y, z]`.
    pub cursor_world_mm: [i64; 3],
    /// Currently selected PIG node identifiers.
    pub selected_node_ids: Vec<NodeId>,
    /// Monotonic per-actor sequence number for latest-state ordering.
    pub seq: u64,
}

/// Client-to-server WebSocket control message for RAM-budget negotiation, flow control, and presence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SyncClientMessage {
    /// Handshake message proposing client per-frame RAM budget and flow-control window parameters.
    Hello {
        /// Maximum per-frame RAM budget in bytes proposed by the client.
        max_ram_budget_bytes: u64,
        /// Flow-control send/receive window size in bytes.
        window_bytes: u32,
    },
    /// Per-chunk acknowledgment returning flow-control byte credits to the sender.
    ChunkAck {
        /// Parent frame identifier of the acknowledged chunk.
        frame_id: [u8; 16],
        /// Sequence index of the acknowledged chunk.
        seq: u32,
        /// Number of in-flight payload bytes freed by this acknowledgment.
        credit_bytes: u32,
    },
    /// Ephemeral collaborator presence frame broadcast on the lossy presence channel.
    Presence(PresenceFrame),
}

/// Sliding byte-credit flow-control window enforcing `in_flight_bytes <= window_bytes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowControlWindow {
    window_bytes: u32,
    in_flight_bytes: u32,
}

impl FlowControlWindow {
    /// Creates a new [`FlowControlWindow`] with `window_bytes` capacity and zero bytes in flight.
    #[inline]
    pub const fn new(window_bytes: u32) -> Self {
        Self {
            window_bytes,
            in_flight_bytes: 0,
        }
    }

    /// Returns the configured maximum in-flight byte capacity of this window.
    #[inline]
    pub const fn window_bytes(&self) -> u32 {
        self.window_bytes
    }

    /// Returns the current unacknowledged byte count tracked in flight.
    #[inline]
    pub const fn in_flight_bytes(&self) -> u32 {
        self.in_flight_bytes
    }

    /// Returns remaining byte capacity available before hitting `window_bytes`.
    #[inline]
    pub const fn available_bytes(&self) -> u32 {
        self.window_bytes.saturating_sub(self.in_flight_bytes)
    }

    /// Returns `true` when sending `bytes` keeps `in_flight_bytes <= window_bytes`.
    #[inline]
    pub const fn can_send(&self, bytes: u32) -> bool {
        matches!(
            self.in_flight_bytes.checked_add(bytes),
            Some(next) if next <= self.window_bytes
        )
    }

    /// Reserves `bytes` in the flow-control window, failing with [`SyncError::BudgetExceeded`]
    /// if `in_flight_bytes + bytes > window_bytes`.
    pub fn on_send(&mut self, bytes: u32) -> Result<(), SyncError> {
        let requested = u64::from(self.in_flight_bytes) + u64::from(bytes);
        let limit = u64::from(self.window_bytes);
        if requested > limit {
            return Err(SyncError::BudgetExceeded { requested, limit });
        }
        self.in_flight_bytes = self.in_flight_bytes.saturating_add(bytes);
        Ok(())
    }

    /// Credits `credit_bytes` acknowledged by the receiver, saturating at zero in flight.
    pub fn on_ack(&mut self, credit_bytes: u32) {
        self.in_flight_bytes = self.in_flight_bytes.saturating_sub(credit_bytes);
    }
}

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
    /// Server handshake acknowledgment emitted in response to [`SyncClientMessage::Hello`].
    Negotiated {
        /// Accepted per-frame RAM budget in bytes enforced for this session.
        accepted_ram_budget_bytes: u64,
        /// Maximum permitted single-chunk payload size in bytes.
        max_chunk_bytes: u32,
        /// Accepted flow-control window size in bytes.
        window_bytes: u32,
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
    /// Ephemeral collaborator presence broadcast delivered over the lossy presence channel.
    Presence(PresenceFrame),
    /// Signal emitted when a client lagged behind the authoritative event stream and must resync.
    ResyncRequired {
        /// Current authoritative PIG graph revision to synchronize against.
        revision: RevisionId,
        /// Current authoritative PIG Merkle root hash to synchronize against.
        root_hash: ContentHash,
    },
}

/// Server-level health response returned by `GET /health` on `SyncServer`.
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

/// Request payload for `POST /delta/push/init` and `POST /v1/projects/{id}/delta/push/init`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitChunkedPushRequest {
    /// Actor pushing the chunked delta frame.
    pub actor: ActorId,
    /// Chunked frame header describing total sizes, digests, and chunk count.
    pub header: DeltaFrameHeader,
    /// Optional per-frame RAM budget override clamped to the server ceiling.
    #[serde(default)]
    pub max_ram_budget_bytes: Option<u64>,
}

/// Response returned by `POST /delta/push/init` and `POST /v1/projects/{id}/delta/push/init`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitChunkedPushResponse {
    /// Frame identifier registered for incoming chunks.
    pub frame_id: [u8; 16],
    /// Accepted per-frame RAM budget in bytes.
    pub accepted_ram_budget_bytes: u64,
    /// Maximum single-chunk payload size in bytes.
    pub max_chunk_bytes: u32,
}

/// Response returned by `POST /delta/push/chunk` and `POST /v1/projects/{id}/delta/push/chunk`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushChunkResponse {
    /// Frame identifier that accepted the chunk.
    pub frame_id: [u8; 16],
    /// Sequence index of the accepted chunk.
    pub seq: u32,
    /// Number of verified chunks stored so far for this frame.
    pub received_chunks: u32,
    /// Number of chunks still outstanding before commit.
    pub remaining_chunks: u32,
}

/// Request payload for `POST /delta/push/commit` and `POST /v1/projects/{id}/delta/push/commit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitChunkedPushRequest {
    /// Frame identifier to verify, reassemble, and commit onto the room Command Bus.
    pub frame_id: [u8; 16],
    /// Optional actor asserting ownership of the initiated chunked transfer.
    #[serde(default)]
    pub actor: Option<ActorId>,
}

#[cfg(test)]
mod tests {
    use aecr_pig::{ActorId, ContentHash, NodeId, RevisionId};

    use super::{FlowControlWindow, PresenceFrame, SyncClientMessage, SyncEvent};
    use crate::error::SyncError;

    #[test]
    fn flow_control_window_enforces_backpressure_and_credit_release() -> Result<(), SyncError> {
        let mut window = FlowControlWindow::new(1024);
        assert_eq!(window.window_bytes(), 1024);
        assert_eq!(window.in_flight_bytes(), 0);
        assert_eq!(window.available_bytes(), 1024);
        assert!(window.can_send(1024));
        assert!(!window.can_send(1025));

        window.on_send(600)?;
        assert_eq!(window.in_flight_bytes(), 600);
        assert_eq!(window.available_bytes(), 424);
        assert!(window.can_send(424));
        assert!(!window.can_send(425));

        // Attempting to exceed window returns BudgetExceeded without mutating in_flight_bytes.
        assert!(matches!(
            window.on_send(425),
            Err(SyncError::BudgetExceeded {
                requested: 1025,
                limit: 1024,
            })
        ));
        assert_eq!(window.in_flight_bytes(), 600);

        // Overflowing u32 sum is safely rejected.
        assert!(!window.can_send(u32::MAX));
        assert!(matches!(
            window.on_send(u32::MAX),
            Err(SyncError::BudgetExceeded { .. })
        ));

        window.on_send(424)?;
        assert_eq!(window.in_flight_bytes(), 1024);
        assert_eq!(window.available_bytes(), 0);
        assert!(!window.can_send(1));

        // Partial ACK frees exact credit_bytes; excess ACK saturates cleanly at zero.
        window.on_ack(300);
        assert_eq!(window.in_flight_bytes(), 724);
        assert!(window.can_send(300));
        window.on_ack(10_000);
        assert_eq!(window.in_flight_bytes(), 0);
        assert_eq!(window.available_bytes(), 1024);
        Ok(())
    }

    #[test]
    fn client_message_and_negotiated_event_serde_roundtrip() -> Result<(), serde_json::Error> {
        let hello = SyncClientMessage::Hello {
            max_ram_budget_bytes: 64 * 1024 * 1024,
            window_bytes: 8 * 1024 * 1024,
        };
        let hello_json = serde_json::to_string(&hello)?;
        assert_eq!(
            serde_json::from_str::<SyncClientMessage>(&hello_json)?,
            hello
        );

        let ack = SyncClientMessage::ChunkAck {
            frame_id: [7_u8; 16],
            seq: 3,
            credit_bytes: 1024 * 1024,
        };
        let ack_json = serde_json::to_string(&ack)?;
        assert_eq!(serde_json::from_str::<SyncClientMessage>(&ack_json)?, ack);

        let neg = SyncEvent::Negotiated {
            accepted_ram_budget_bytes: 64 * 1024 * 1024,
            max_chunk_bytes: 4 * 1024 * 1024,
            window_bytes: 8 * 1024 * 1024,
        };
        let neg_json = serde_json::to_string(&neg)?;
        assert_eq!(serde_json::from_str::<SyncEvent>(&neg_json)?, neg);

        let frame = PresenceFrame {
            actor_id: ActorId::new("alice"),
            display_name: "Alice".to_owned(),
            color_rgba: [32, 160, 255, 255],
            camera_eye_mm: [1_000, 2_000, 3_000],
            cursor_world_mm: [500, 750, 0],
            selected_node_ids: vec![NodeId(1), NodeId(2)],
            seq: 42,
        };
        let pres_msg = SyncClientMessage::Presence(frame.clone());
        let pres_msg_json = serde_json::to_string(&pres_msg)?;
        assert_eq!(
            serde_json::from_str::<SyncClientMessage>(&pres_msg_json)?,
            pres_msg
        );

        let pres_ev = SyncEvent::Presence(frame);
        let pres_ev_json = serde_json::to_string(&pres_ev)?;
        assert_eq!(serde_json::from_str::<SyncEvent>(&pres_ev_json)?, pres_ev);

        let resync = SyncEvent::ResyncRequired {
            revision: RevisionId(9),
            root_hash: ContentHash::from_bytes([0xAB; 32]),
        };
        let resync_json = serde_json::to_string(&resync)?;
        assert_eq!(serde_json::from_str::<SyncEvent>(&resync_json)?, resync);
        Ok(())
    }
}
