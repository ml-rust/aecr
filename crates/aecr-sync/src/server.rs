//! Axum HTTP and WebSocket synchronization server for ISO 19650 worksets and Merkle deltas.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::Arc;

use aecr_pig::{ActorId, CommandBus, ContentHash, NodeId, PigSnapshot, RevisionId};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::{RwLock, broadcast};

use crate::delta::{
    DeltaEnvelope, SyncApplyOutcome, apply_delta, collect_affected_nodes, export_delta,
};
use crate::error::SyncError;
use crate::iso19650::{CdeState, ContainerMetadata};
use crate::workset::{BorrowLease, WorksetRegistry};

const EVENT_CHANNEL_CAPACITY: usize = 256;

/// Authoritative room state managed by the collaborative synchronization server.
#[derive(Debug, Clone)]
pub struct SyncRoomState {
    /// Authoritative Command Bus owning the Parametric Intent Graph and transaction history.
    pub bus: CommandBus,
    /// Exclusive single-writer element borrow lease registry.
    pub worksets: WorksetRegistry,
    /// ISO 19650 Common Data Environment metadata for this container.
    pub metadata: ContainerMetadata,
}

impl SyncRoomState {
    /// Creates a new [`SyncRoomState`] synchronized with `bus` and `metadata`.
    pub fn new(bus: CommandBus, mut metadata: ContainerMetadata) -> Self {
        metadata.graph_revision = bus.graph().revision();
        metadata.root_hash = bus.graph().root_hash();
        Self {
            bus,
            worksets: WorksetRegistry::new(),
            metadata,
        }
    }
}

/// Shared server state holding the synchronized room and live event broadcast channel.
#[derive(Debug, Clone)]
pub struct SyncServerState {
    room: Arc<RwLock<SyncRoomState>>,
    events: broadcast::Sender<SyncEvent>,
}

impl SyncServerState {
    /// Creates a new [`SyncServerState`] from an initial [`CommandBus`] and [`ContainerMetadata`].
    pub fn new(bus: CommandBus, metadata: ContainerMetadata) -> Self {
        Self::from_room(SyncRoomState::new(bus, metadata))
    }

    /// Creates a new [`SyncServerState`] wrapping an existing [`SyncRoomState`].
    pub fn from_room(room: SyncRoomState) -> Self {
        let (events, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        Self {
            room: Arc::new(RwLock::new(room)),
            events,
        }
    }

    /// Returns the shared synchronized room handle.
    #[inline]
    pub fn room(&self) -> &Arc<RwLock<SyncRoomState>> {
        &self.room
    }

    /// Subscribes a receiver to live [`SyncEvent`] broadcasts.
    pub fn subscribe(&self) -> broadcast::Receiver<SyncEvent> {
        self.events.subscribe()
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
    /// Broadcast emitted when a pushed delta envelope is applied onto the authoritative room.
    DeltaApplied {
        /// Actor that pushed the delta envelope.
        actor: ActorId,
        /// Authoritative PIG graph revision after delta application.
        revision: RevisionId,
        /// Authoritative PIG Merkle root hash encoded as 64-hex after delta application.
        root_hash: String,
        /// Merge or fast-forward outcome returned by [`apply_delta`].
        outcome: SyncApplyOutcome,
    },
}

/// Response returned by `GET /health`.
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

/// Response returned by `GET /state`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoomStateResponse {
    /// ISO 19650 container metadata.
    pub metadata: ContainerMetadata,
    /// Complete deterministic PIG graph snapshot.
    pub snapshot: PigSnapshot,
    /// Active exclusive borrow leases keyed by [`NodeId`].
    pub leases: BTreeMap<NodeId, BorrowLease>,
}

/// Request payload for `POST /worksets/acquire`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcquireWorksetRequest {
    /// Actor requesting exclusive edit leases.
    pub actor: ActorId,
    /// Raw `u64` node identifiers to lock exclusively.
    pub nodes: Vec<u64>,
    /// UTC acquisition timestamp in nanoseconds.
    pub timestamp_utc_ns: u64,
}

/// Response returned by `POST /worksets/acquire`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcquireWorksetResponse {
    /// Actor holding the acquired borrow leases.
    pub actor: ActorId,
    /// Acquired node identifiers.
    pub nodes: Vec<NodeId>,
    /// UTC acquisition timestamp in nanoseconds.
    pub timestamp_utc_ns: u64,
}

/// Request payload for `POST /worksets/release`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseWorksetRequest {
    /// Actor releasing exclusive borrow leases.
    pub actor: ActorId,
    /// Specific node identifiers to release, or `None` to release every lease held by `actor`.
    pub nodes: Option<Vec<u64>>,
}

/// Response returned by `POST /worksets/release`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseWorksetResponse {
    /// Actor whose leases were released.
    pub actor: ActorId,
    /// Node identifiers released by this operation.
    pub released: Vec<NodeId>,
}

/// Request payload for `POST /delta/push`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PushDeltaRequest {
    /// Actor pushing the delta envelope.
    pub actor: ActorId,
    /// Merkle-DAG delta envelope to validate and apply.
    pub envelope: DeltaEnvelope,
}

/// Response returned by `POST /delta/push`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushDeltaResponse {
    /// Outcome produced by [`apply_delta`].
    pub outcome: SyncApplyOutcome,
    /// Server PIG graph revision after applying the delta.
    pub revision: RevisionId,
    /// Server PIG Merkle root hash encoded as 64-character lowercase hex.
    pub root_hash: String,
}

#[derive(Debug, Deserialize)]
struct DeltaQuery {
    since: String,
}

#[derive(Debug, Serialize)]
struct ErrorBody {
    error: String,
}

/// Builds the Axum HTTP/WebSocket [`Router`] for collaborative workset and delta sync.
pub fn router(state: SyncServerState) -> Router {
    Router::new()
        .route("/health", get(health_handler))
        .route("/state", get(state_handler))
        .route("/worksets/acquire", post(acquire_worksets_handler))
        .route("/worksets/release", post(release_worksets_handler))
        .route("/delta", get(get_delta_handler))
        .route("/delta/push", post(push_delta_handler))
        .route("/ws", get(ws_handler))
        .with_state(state)
}

/// Serves the synchronization [`Router`] on an already-bound [`TcpListener`] until `shutdown`.
pub async fn serve_bound(
    listener: TcpListener,
    state: SyncServerState,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), std::io::Error> {
    let app = router(state);
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await
}

async fn health_handler(State(state): State<SyncServerState>) -> Json<HealthResponse> {
    let room = state.room.read().await;
    Json(HealthResponse {
        status: "ok".to_owned(),
        revision: room.bus.graph().revision(),
        root_hash: room.bus.graph().root_hash().to_hex(),
        cde_state: room.metadata.state,
    })
}

async fn state_handler(State(state): State<SyncServerState>) -> Json<RoomStateResponse> {
    let room = state.room.read().await;
    Json(RoomStateResponse {
        metadata: room.metadata.clone(),
        snapshot: room.bus.snapshot(),
        leases: room.worksets.leases().clone(),
    })
}

async fn acquire_worksets_handler(
    State(state): State<SyncServerState>,
    Json(req): Json<AcquireWorksetRequest>,
) -> Response {
    if req.actor.as_str().trim().is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "actor must not be empty");
    }

    let node_ids: Vec<NodeId> = req.nodes.into_iter().map(NodeId).collect();
    {
        let mut room = state.room.write().await;
        if room.metadata.is_immutable() {
            return sync_error_response(SyncError::ContainerLocked(room.metadata.state));
        }
        if let Err(err) = room
            .worksets
            .acquire_batch(&node_ids, &req.actor, req.timestamp_utc_ns)
        {
            return sync_error_response(err);
        }
    }

    let _ = state.events.send(SyncEvent::WorksetAcquired {
        actor: req.actor.clone(),
        nodes: node_ids.clone(),
        timestamp_utc_ns: req.timestamp_utc_ns,
    });

    (
        StatusCode::OK,
        Json(AcquireWorksetResponse {
            actor: req.actor,
            nodes: node_ids,
            timestamp_utc_ns: req.timestamp_utc_ns,
        }),
    )
        .into_response()
}

async fn release_worksets_handler(
    State(state): State<SyncServerState>,
    Json(req): Json<ReleaseWorksetRequest>,
) -> Response {
    if req.actor.as_str().trim().is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "actor must not be empty");
    }

    let released = {
        let mut room = state.room.write().await;
        match req.nodes {
            Some(raw_nodes) => {
                let unique: BTreeSet<NodeId> = raw_nodes.into_iter().map(NodeId).collect();
                let node_ids: Vec<NodeId> = unique.into_iter().collect();
                if let Err(err) = room.worksets.check_editable(&node_ids, &req.actor) {
                    return sync_error_response(err);
                }
                let mut released = Vec::new();
                for node in node_ids {
                    if room.worksets.owner_of(node) == Some(&req.actor)
                        && room.worksets.release(node, &req.actor).is_ok()
                    {
                        released.push(node);
                    }
                }
                released
            }
            None => room.worksets.release_all_for(&req.actor),
        }
    };

    let _ = state.events.send(SyncEvent::WorksetReleased {
        actor: req.actor.clone(),
        nodes: released.clone(),
    });

    (
        StatusCode::OK,
        Json(ReleaseWorksetResponse {
            actor: req.actor,
            released,
        }),
    )
        .into_response()
}

async fn get_delta_handler(
    State(state): State<SyncServerState>,
    Query(query): Query<DeltaQuery>,
) -> Response {
    let Some(since) = parse_hex_hash(&query.since) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "invalid 'since' query parameter: expected 64 hex characters",
        );
    };

    let room = state.room.read().await;
    match export_delta(&room.bus, since) {
        Ok(envelope) => (StatusCode::OK, Json(envelope)).into_response(),
        Err(err) => sync_error_response(err),
    }
}

async fn push_delta_handler(
    State(state): State<SyncServerState>,
    Json(req): Json<PushDeltaRequest>,
) -> Response {
    if req.actor.as_str().trim().is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "actor must not be empty");
    }

    let touched_nodes: Vec<NodeId> = collect_affected_nodes(&req.envelope.records)
        .into_iter()
        .collect();

    let (outcome, revision, root_hash_hex) = {
        let mut room = state.room.write().await;
        if room.metadata.is_immutable() {
            return sync_error_response(SyncError::ContainerLocked(room.metadata.state));
        }
        if let Err(err) = room.worksets.check_editable(&touched_nodes, &req.actor) {
            return sync_error_response(err);
        }
        let outcome = match apply_delta(&mut room.bus, &req.envelope) {
            Ok(outcome) => outcome,
            Err(err) => return sync_error_response(err),
        };
        let revision = room.bus.graph().revision();
        let root_hash = room.bus.graph().root_hash();
        room.metadata.graph_revision = revision;
        room.metadata.root_hash = root_hash;
        (outcome, revision, root_hash.to_hex())
    };

    let _ = state.events.send(SyncEvent::DeltaApplied {
        actor: req.actor,
        revision,
        root_hash: root_hash_hex.clone(),
        outcome: outcome.clone(),
    });

    (
        StatusCode::OK,
        Json(PushDeltaResponse {
            outcome,
            revision,
            root_hash: root_hash_hex,
        }),
    )
        .into_response()
}

async fn ws_handler(ws: WebSocketUpgrade, State(state): State<SyncServerState>) -> Response {
    let (rx, welcome) = {
        let room = state.room.read().await;
        let rx = state.events.subscribe();
        let welcome = SyncEvent::Welcome {
            revision: room.bus.graph().revision(),
            root_hash: room.bus.graph().root_hash().to_hex(),
            cde_state: room.metadata.state,
        };
        (rx, welcome)
    };
    ws.on_upgrade(move |socket| handle_ws(socket, rx, welcome))
}

async fn handle_ws(
    mut socket: WebSocket,
    mut rx: broadcast::Receiver<SyncEvent>,
    welcome: SyncEvent,
) {
    if !send_ws_event(&mut socket, &welcome).await {
        return;
    }

    loop {
        tokio::select! {
            recv = rx.recv() => {
                match recv {
                    Ok(event) => {
                        if !send_ws_event(&mut socket, &event).await {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    Some(Ok(_)) => {}
                }
            }
        }
    }
}

async fn send_ws_event(socket: &mut WebSocket, event: &SyncEvent) -> bool {
    let Ok(json) = serde_json::to_string(event) else {
        return false;
    };
    socket.send(Message::Text(json.into())).await.is_ok()
}

fn sync_error_response(err: SyncError) -> Response {
    let status = match &err {
        SyncError::ContainerLocked(_) => StatusCode::CONFLICT,
        SyncError::ElementBorrowed { .. } => StatusCode::LOCKED,
        SyncError::UnknownBaseHash(_) | SyncError::BorrowRequestNotFound { .. } => {
            StatusCode::NOT_FOUND
        }
        SyncError::HashMismatch { .. } | SyncError::Pig(_) => StatusCode::UNPROCESSABLE_ENTITY,
        SyncError::InvalidContainerId(_)
        | SyncError::InvalidTransition { .. }
        | SyncError::PromotionBlocked(_)
        | SyncError::InvalidAdminAction(_) => StatusCode::BAD_REQUEST,
    };
    error_response(status, err.to_string())
}

fn error_response(status: StatusCode, message: impl Into<String>) -> Response {
    (
        status,
        Json(ErrorBody {
            error: message.into(),
        }),
    )
        .into_response()
}

fn parse_hex_hash(hex: &str) -> Option<ContentHash> {
    let bytes = hex.trim().as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let mut out = [0_u8; 32];
    for (slot, &[hi, lo]) in out.iter_mut().zip(bytes.as_chunks::<2>().0) {
        *slot = (hex_nibble(hi)? << 4) | hex_nibble(lo)?;
    }
    Some(ContentHash::from_bytes(out))
}

const fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
