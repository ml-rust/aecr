//! Axum HTTP and WebSocket synchronization server for ISO 19650 worksets and Merkle deltas.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::Path;
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::{Duration, Instant};

use aecr_pig::{ActorId, CommandBus, ContentHash, NodeId, PigGraph, PigSnapshot};
use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, FromRequestParts, Path as AxumPath, Query, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::{RwLock, broadcast};

use crate::chunk::{CHUNK_MAX_BYTES, ChunkedFrameAssembler, DEFAULT_RAM_BUDGET_BYTES, DeltaChunk};
use crate::delta::{DeltaEnvelope, apply_delta, collect_affected_nodes, export_delta};
use crate::error::SyncError;
use crate::gate::{archive_container, promote_to_published, promote_to_shared};
use crate::iso19650::{
    CdeState, ContainerId, ContainerMetadata, SuitabilityCode, TransitionRecord,
};
pub use crate::protocol::{
    AcquireWorksetRequest, AcquireWorksetResponse, CommitChunkedPushRequest, CreateProjectRequest,
    CreateRoomRequest, FlowControlWindow, ForceRelinquishRequest, ForceRelinquishResponse,
    GrantBorrowRequest, GrantBorrowResponse, HealthResponse, InitChunkedPushRequest,
    InitChunkedPushResponse, ListProjectsResponse, PresenceFrame, ProjectSummary,
    PromoteContainerRequest, PromoteContainerResponse, PushChunkResponse, PushDeltaRequest,
    PushDeltaResponse, ReleaseWorksetRequest, ReleaseWorksetResponse, RequestBorrowResponse,
    RoomStateResponse, ServerHealthResponse, SyncClientMessage, SyncEvent,
};
pub use crate::room::SyncRoomState;
#[cfg(feature = "store")]
use crate::store::SyncServerStore;
use crate::workset::{BorrowRequest, WorksetRegistry};

const EVENT_CHANNEL_CAPACITY: usize = 256;
const PRESENCE_CHANNEL_CAPACITY: usize = 256;
const PRESENCE_MIN_INTERVAL: Duration = Duration::from_millis(50);
const CHUNKED_BODY_LIMIT_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug)]
struct InFlightFrame {
    actor: ActorId,
    assembler: ChunkedFrameAssembler,
}

#[cfg(feature = "store")]
#[derive(Debug, Clone)]
struct RoomPersistence {
    project_id: String,
    store: Arc<SyncServerStore>,
}

/// Shared server state holding the synchronized room, authoritative event broadcast channel, and
/// separate lossy presence broadcast channel.
#[derive(Debug, Clone)]
pub struct SyncServerState {
    room: Arc<RwLock<SyncRoomState>>,
    events: broadcast::Sender<SyncEvent>,
    presence_tx: broadcast::Sender<PresenceFrame>,
    presence_throttle: Arc<StdRwLock<BTreeMap<ActorId, Instant>>>,
    in_flight_frames: Arc<RwLock<BTreeMap<[u8; 16], InFlightFrame>>>,
    max_ram_budget_bytes: u64,
    #[cfg(feature = "store")]
    persistence: Option<RoomPersistence>,
}

impl SyncServerState {
    /// Creates a new [`SyncServerState`] from an initial [`CommandBus`] and [`ContainerMetadata`].
    pub fn new(bus: CommandBus, metadata: ContainerMetadata) -> Self {
        Self::from_room(SyncRoomState::new(bus, metadata))
    }

    /// Creates a new [`SyncServerState`] wrapping an existing [`SyncRoomState`].
    pub fn from_room(room: SyncRoomState) -> Self {
        let (events, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        let (presence_tx, _) = broadcast::channel(PRESENCE_CHANNEL_CAPACITY);
        Self {
            room: Arc::new(RwLock::new(room)),
            events,
            presence_tx,
            presence_throttle: Arc::new(StdRwLock::new(BTreeMap::new())),
            in_flight_frames: Arc::new(RwLock::new(BTreeMap::new())),
            max_ram_budget_bytes: DEFAULT_RAM_BUDGET_BYTES,
            #[cfg(feature = "store")]
            persistence: None,
        }
    }

    #[cfg(feature = "store")]
    fn with_persistence(
        room: SyncRoomState,
        project_id: String,
        store: Arc<SyncServerStore>,
    ) -> Self {
        let (events, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        let (presence_tx, _) = broadcast::channel(PRESENCE_CHANNEL_CAPACITY);
        Self {
            room: Arc::new(RwLock::new(room)),
            events,
            presence_tx,
            presence_throttle: Arc::new(StdRwLock::new(BTreeMap::new())),
            in_flight_frames: Arc::new(RwLock::new(BTreeMap::new())),
            max_ram_budget_bytes: DEFAULT_RAM_BUDGET_BYTES,
            persistence: Some(RoomPersistence { project_id, store }),
        }
    }

    /// Overrides the per-frame RAM budget ceiling enforced for chunked uploads in this room.
    #[inline]
    pub const fn with_max_ram_budget(mut self, max_ram_budget_bytes: u64) -> Self {
        self.max_ram_budget_bytes = max_ram_budget_bytes;
        self
    }

    /// Returns the per-frame RAM budget ceiling enforced by this room.
    #[inline]
    pub const fn max_ram_budget_bytes(&self) -> u64 {
        self.max_ram_budget_bytes
    }

    /// Returns the shared synchronized room handle.
    #[inline]
    pub fn room(&self) -> &Arc<RwLock<SyncRoomState>> {
        &self.room
    }

    /// Subscribes a receiver to live authoritative [`SyncEvent`] broadcasts.
    pub fn subscribe(&self) -> broadcast::Receiver<SyncEvent> {
        self.events.subscribe()
    }

    /// Subscribes a receiver to ephemeral lossy [`PresenceFrame`] broadcasts.
    pub fn subscribe_presence(&self) -> broadcast::Receiver<PresenceFrame> {
        self.presence_tx.subscribe()
    }

    /// Publishes an ephemeral [`PresenceFrame`] on the lossy presence channel with per-actor 20 Hz
    /// throttling and zero persistent store writes.
    ///
    /// Returns `true` when the frame was broadcast, or `false` if throttled.
    pub fn publish_presence(&self, frame: PresenceFrame) -> bool {
        let now = Instant::now();
        let allowed = match self.presence_throttle.write() {
            Ok(mut guard) => {
                let can_send = guard
                    .get(&frame.actor_id)
                    .is_none_or(|prev| now.duration_since(*prev) >= PRESENCE_MIN_INTERVAL);
                if can_send {
                    guard.insert(frame.actor_id.clone(), now);
                }
                can_send
            }
            Err(_) => false,
        };
        if allowed {
            let _ = self.presence_tx.send(frame);
        }
        allowed
    }

    #[cfg(feature = "store")]
    const fn has_persistence(&self) -> bool {
        self.persistence.is_some()
    }

    #[cfg(not(feature = "store"))]
    const fn has_persistence(&self) -> bool {
        false
    }

    fn persist_worksets(&self, worksets: &WorksetRegistry) -> Result<(), SyncError> {
        #[cfg(feature = "store")]
        if let Some(p) = &self.persistence {
            p.store.save_worksets(&p.project_id, worksets)?;
        }
        #[cfg(not(feature = "store"))]
        let _ = worksets;
        Ok(())
    }

    fn persist_metadata(&self, metadata: &ContainerMetadata) -> Result<(), SyncError> {
        #[cfg(feature = "store")]
        if let Some(p) = &self.persistence {
            p.store.save_metadata(&p.project_id, metadata)?;
        }
        #[cfg(not(feature = "store"))]
        let _ = metadata;
        Ok(())
    }

    fn persist_bus_and_metadata(
        &self,
        bus: &CommandBus,
        metadata: &ContainerMetadata,
    ) -> Result<(), SyncError> {
        #[cfg(feature = "store")]
        if let Some(p) = &self.persistence {
            p.store
                .save_bus_and_metadata(&p.project_id, bus, metadata)?;
        }
        #[cfg(not(feature = "store"))]
        let _ = (bus, metadata);
        Ok(())
    }
}

/// Multi-project synchronization server supporting in-memory and `redb`-backed durable rooms.
#[derive(Debug, Clone, Default)]
pub struct SyncServer {
    rooms: Arc<StdRwLock<BTreeMap<String, SyncServerState>>>,
    #[cfg(feature = "store")]
    store: Option<Arc<SyncServerStore>>,
}

impl SyncServer {
    /// Creates an empty in-memory [`SyncServer`] for fast ephemeral testing.
    pub fn new() -> Self {
        Self::default()
    }

    /// Opens or initializes a durable `redb`-backed [`SyncServer`] at `path`, restoring all
    /// persisted rooms, commits, workset borrow leases, borrow requests, and CDE metadata.
    #[cfg(feature = "store")]
    pub fn open(path: impl AsRef<Path>) -> Result<Self, SyncError> {
        let store = Arc::new(SyncServerStore::open(path)?);
        let persisted_rooms = store.load_all_rooms()?;
        let mut loaded = BTreeMap::new();
        for (project_id, room) in persisted_rooms {
            let state =
                SyncServerState::with_persistence(room, project_id.clone(), Arc::clone(&store));
            loaded.insert(project_id, state);
        }
        Ok(Self {
            rooms: Arc::new(StdRwLock::new(loaded)),
            store: Some(store),
        })
    }

    /// Creates and registers a new project room under `project_id`, persisting it if backed by
    /// `SyncServerStore`.
    pub fn create_room(
        &self,
        project_id: impl Into<String>,
        bus: CommandBus,
        metadata: ContainerMetadata,
    ) -> Result<SyncServerState, SyncError> {
        let project_id = normalize_project_id(&project_id.into())?;
        metadata.id.validate()?;

        let mut guard = self
            .rooms
            .write()
            .map_err(|_| SyncError::Storage("sync server room lock poisoned".to_owned()))?;
        if guard.contains_key(&project_id) {
            return Err(SyncError::RoomAlreadyExists(project_id));
        }

        let room = SyncRoomState::new(bus, metadata);
        #[cfg(feature = "store")]
        let state = if let Some(store) = &self.store {
            store.save_room(&project_id, &room)?;
            SyncServerState::with_persistence(room, project_id.clone(), Arc::clone(store))
        } else {
            SyncServerState::from_room(room)
        };
        #[cfg(not(feature = "store"))]
        let state = SyncServerState::from_room(room);

        guard.insert(project_id, state.clone());
        Ok(state)
    }

    /// Returns the [`SyncServerState`] handle for `project_id`, or `None` if absent.
    pub fn room(&self, project_id: &str) -> Result<Option<SyncServerState>, SyncError> {
        let guard = self
            .rooms
            .read()
            .map_err(|_| SyncError::Storage("sync server room lock poisoned".to_owned()))?;
        Ok(guard.get(project_id).cloned())
    }

    /// Lists all active project room identifiers sorted lexicographically.
    pub fn list_rooms(&self) -> Result<Vec<String>, SyncError> {
        let guard = self
            .rooms
            .read()
            .map_err(|_| SyncError::Storage("sync server room lock poisoned".to_owned()))?;
        Ok(guard.keys().cloned().collect())
    }

    /// Builds the multi-project Axum [`Router`] exposing `/v1/projects/{id}/...` endpoints.
    pub fn router(&self) -> Router {
        server_router(self.clone())
    }

    /// Serves this multi-project [`SyncServer`] on an already-bound [`TcpListener`] until
    /// `shutdown`.
    pub async fn serve_bound(
        &self,
        listener: TcpListener,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> Result<(), std::io::Error> {
        axum::serve(listener, self.router())
            .with_graceful_shutdown(shutdown)
            .await
    }
}

#[derive(Debug, Deserialize)]
struct DeltaQuery {
    since: String,
}

#[derive(Debug, Serialize)]
struct ErrorBody {
    error: String,
}

struct ResolvedRoom(SyncServerState);

impl FromRequestParts<SyncServerState> for ResolvedRoom {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &SyncServerState,
    ) -> Result<Self, Self::Rejection> {
        let params = AxumPath::<Vec<(String, String)>>::from_request_parts(parts, state)
            .await
            .map_err(IntoResponse::into_response)?;
        if let Some((_, id)) = params.iter().find(|(k, _)| k == "id") {
            let room = single_room_if_matches(state, id)
                .await
                .map_err(sync_error_response)?;
            Ok(Self(room))
        } else {
            Ok(Self(state.clone()))
        }
    }
}

impl FromRequestParts<SyncServer> for ResolvedRoom {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        server: &SyncServer,
    ) -> Result<Self, Self::Rejection> {
        let AxumPath(id) = AxumPath::<String>::from_request_parts(parts, server)
            .await
            .map_err(IntoResponse::into_response)?;
        let room = project_room(server, &id).map_err(sync_error_response)?;
        Ok(Self(room))
    }
}

fn chunked_push_routes<S>() -> Router<S>
where
    S: Clone + Send + Sync + 'static,
    ResolvedRoom: FromRequestParts<S>,
{
    Router::new()
        .route("/delta/push/init", post(room_push_chunked_init_ep))
        .route("/delta/push/chunk", post(room_push_chunked_chunk_ep))
        .route("/delta/push/commit", post(room_push_chunked_commit_ep))
        .layer(DefaultBodyLimit::max(CHUNKED_BODY_LIMIT_BYTES))
}

fn room_routes<S>() -> Router<S>
where
    S: Clone + Send + Sync + 'static,
    ResolvedRoom: FromRequestParts<S>,
{
    Router::new()
        .route("/health", get(room_health_ep))
        .route("/state", get(room_state_ep))
        .route("/worksets/acquire", post(room_acquire_ep))
        .route("/worksets/release", post(room_release_ep))
        .route("/worksets/request-borrow", post(room_request_borrow_ep))
        .route("/worksets/grant-borrow", post(room_grant_borrow_ep))
        .route("/worksets/force-relinquish", post(room_force_relinquish_ep))
        .route("/containers/promote", post(room_promote_ep))
        .route("/delta", get(room_get_delta_ep))
        .route("/delta/push", post(room_push_delta_ep))
        .merge(chunked_push_routes::<S>())
        .route("/ws", get(room_ws_ep))
}

/// Builds the Axum HTTP/WebSocket [`Router`] for collaborative workset and delta sync.
pub fn router(state: SyncServerState) -> Router {
    room_routes::<SyncServerState>()
        .nest("/v1/projects/{id}", room_routes::<SyncServerState>())
        .with_state(state)
}

/// Builds the Axum HTTP/WebSocket [`Router`] for a multi-project [`SyncServer`].
pub fn server_router(server: SyncServer) -> Router {
    Router::new()
        .route("/health", get(server_health_handler))
        .route(
            "/v1/projects",
            get(list_projects_handler).post(create_project_handler),
        )
        .route("/v1/projects/{id}", post(create_project_with_id_handler))
        .nest("/v1/projects/{id}", room_routes::<SyncServer>())
        .with_state(server)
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

async fn server_health_handler(State(server): State<SyncServer>) -> Response {
    match server.list_rooms() {
        Ok(rooms) => (
            StatusCode::OK,
            Json(ServerHealthResponse {
                status: "ok".to_owned(),
                project_count: rooms.len(),
            }),
        )
            .into_response(),
        Err(err) => sync_error_response(err),
    }
}

async fn list_projects_handler(State(server): State<SyncServer>) -> Response {
    let ids = match server.list_rooms() {
        Ok(ids) => ids,
        Err(err) => return sync_error_response(err),
    };
    let mut projects = Vec::with_capacity(ids.len());
    for project_id in ids {
        if let Ok(Some(state)) = server.room(&project_id) {
            let room = state.room.read().await;
            projects.push(ProjectSummary {
                project_id,
                metadata: room.metadata.clone(),
            });
        }
    }
    (StatusCode::OK, Json(ListProjectsResponse { projects })).into_response()
}

async fn create_project_handler(
    State(server): State<SyncServer>,
    Json(req): Json<CreateProjectRequest>,
) -> Response {
    let project_id = req
        .project_id
        .unwrap_or_else(|| req.container_id.canonical_code());
    create_room_response(
        &server,
        project_id,
        req.container_id,
        req.revision,
        req.snapshot,
    )
    .await
}

async fn create_project_with_id_handler(
    State(server): State<SyncServer>,
    AxumPath(project_id): AxumPath<String>,
    Json(req): Json<CreateRoomRequest>,
) -> Response {
    create_room_response(
        &server,
        project_id,
        req.container_id,
        req.revision,
        req.snapshot,
    )
    .await
}

async fn create_room_response(
    server: &SyncServer,
    project_id: String,
    container_id: ContainerId,
    revision: Option<String>,
    snapshot: Option<PigSnapshot>,
) -> Response {
    if let Err(err) = container_id.validate() {
        return sync_error_response(err);
    }
    let bus = match snapshot {
        Some(snap) => match PigGraph::from_snapshot(snap) {
            Ok(graph) => CommandBus::with_graph(graph),
            Err(err) => return sync_error_response(SyncError::Pig(err)),
        },
        None => CommandBus::new(),
    };
    let rev_str = revision.unwrap_or_else(|| "P01.01".to_owned());
    if rev_str.trim().is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "revision must not be empty");
    }
    let meta = ContainerMetadata::new_wip(
        container_id,
        rev_str,
        bus.graph().revision(),
        bus.graph().root_hash(),
    );
    let clean_id = match normalize_project_id(&project_id) {
        Ok(id) => id,
        Err(err) => return sync_error_response(err),
    };
    match server.create_room(clean_id.clone(), bus, meta) {
        Ok(state) => {
            let room = state.room.read().await;
            (
                StatusCode::CREATED,
                Json(ProjectSummary {
                    project_id: clean_id,
                    metadata: room.metadata.clone(),
                }),
            )
                .into_response()
        }
        Err(err) => sync_error_response(err),
    }
}

async fn single_room_if_matches(
    state: &SyncServerState,
    id: &str,
) -> Result<SyncServerState, SyncError> {
    let matches = {
        let room = state.room.read().await;
        id == "default" || id == room.metadata.id.canonical_code()
    };
    if matches {
        Ok(state.clone())
    } else {
        Err(SyncError::RoomNotFound(id.to_owned()))
    }
}

fn project_room(server: &SyncServer, id: &str) -> Result<SyncServerState, SyncError> {
    server
        .room(id)?
        .ok_or_else(|| SyncError::RoomNotFound(id.to_owned()))
}

async fn room_health_ep(ResolvedRoom(state): ResolvedRoom) -> Json<HealthResponse> {
    let room = state.room.read().await;
    Json(HealthResponse {
        status: "ok".to_owned(),
        revision: room.bus.graph().revision(),
        root_hash: room.bus.graph().root_hash().to_hex(),
        cde_state: room.metadata.state,
    })
}

async fn room_state_ep(ResolvedRoom(state): ResolvedRoom) -> Json<RoomStateResponse> {
    let room = state.room.read().await;
    Json(RoomStateResponse {
        metadata: room.metadata.clone(),
        snapshot: room.bus.snapshot(),
        leases: room.worksets.leases().clone(),
        pending_requests: room.worksets.pending_requests().to_vec(),
    })
}

async fn room_acquire_ep(
    ResolvedRoom(state): ResolvedRoom,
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
        let mut next_worksets = room.worksets.clone();
        if let Err(err) = next_worksets.acquire_batch(&node_ids, &req.actor, req.timestamp_utc_ns) {
            return sync_error_response(err);
        }
        if let Err(err) = state.persist_worksets(&next_worksets) {
            return sync_error_response(err);
        }
        room.worksets = next_worksets;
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

async fn room_release_ep(
    ResolvedRoom(state): ResolvedRoom,
    Json(req): Json<ReleaseWorksetRequest>,
) -> Response {
    if req.actor.as_str().trim().is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "actor must not be empty");
    }

    let released = {
        let mut room = state.room.write().await;
        let mut next_worksets = room.worksets.clone();
        let released = match req.nodes {
            Some(raw_nodes) => {
                let unique: BTreeSet<NodeId> = raw_nodes.into_iter().map(NodeId).collect();
                let node_ids: Vec<NodeId> = unique.into_iter().collect();
                if let Err(err) = next_worksets.check_editable(&node_ids, &req.actor) {
                    return sync_error_response(err);
                }
                let mut released = Vec::new();
                for node in node_ids {
                    if next_worksets.owner_of(node) == Some(&req.actor)
                        && next_worksets.release(node, &req.actor).is_ok()
                    {
                        released.push(node);
                    }
                }
                released
            }
            None => next_worksets.release_all_for(&req.actor),
        };
        if let Err(err) = state.persist_worksets(&next_worksets) {
            return sync_error_response(err);
        }
        room.worksets = next_worksets;
        released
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

async fn room_request_borrow_ep(
    ResolvedRoom(state): ResolvedRoom,
    Json(req): Json<BorrowRequest>,
) -> Response {
    if req.requester.as_str().trim().is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "requester must not be empty");
    }

    let (saved_req, pending_requests) = {
        let mut room = state.room.write().await;
        if room.metadata.is_immutable() {
            return sync_error_response(SyncError::ContainerLocked(room.metadata.state));
        }
        let mut next_worksets = room.worksets.clone();
        let saved = match next_worksets.request_borrow(
            req.requester,
            req.node_id,
            req.requested_at_ms,
            req.reason,
        ) {
            Ok(saved) => saved,
            Err(err) => return sync_error_response(err),
        };
        if let Err(err) = state.persist_worksets(&next_worksets) {
            return sync_error_response(err);
        }
        let pending = next_worksets.pending_requests().to_vec();
        room.worksets = next_worksets;
        (saved, pending)
    };

    let _ = state.events.send(SyncEvent::BorrowRequested {
        requester: saved_req.requester.clone(),
        node_id: saved_req.node_id,
        requested_at_ms: saved_req.requested_at_ms,
        reason: saved_req.reason.clone(),
    });

    (
        StatusCode::OK,
        Json(RequestBorrowResponse {
            request: saved_req,
            pending_requests,
        }),
    )
        .into_response()
}

async fn room_grant_borrow_ep(
    ResolvedRoom(state): ResolvedRoom,
    Json(req): Json<GrantBorrowRequest>,
) -> Response {
    if req.granter.as_str().trim().is_empty() || req.requester.as_str().trim().is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "granter and requester must not be empty",
        );
    }

    let lease = {
        let mut room = state.room.write().await;
        if room.metadata.is_immutable() {
            return sync_error_response(SyncError::ContainerLocked(room.metadata.state));
        }
        let mut next_worksets = room.worksets.clone();
        let lease = match next_worksets.grant_request(
            &req.granter,
            &req.requester,
            req.node_id,
            req.timestamp_utc_ns,
        ) {
            Ok(lease) => lease,
            Err(err) => return sync_error_response(err),
        };
        if let Err(err) = state.persist_worksets(&next_worksets) {
            return sync_error_response(err);
        }
        room.worksets = next_worksets;
        lease
    };

    let _ = state.events.send(SyncEvent::BorrowGranted {
        granter: req.granter,
        requester: req.requester,
        node_id: req.node_id,
        timestamp_utc_ns: req.timestamp_utc_ns,
    });

    (
        StatusCode::OK,
        Json(GrantBorrowResponse {
            node_id: req.node_id,
            lease,
        }),
    )
        .into_response()
}

async fn room_force_relinquish_ep(
    ResolvedRoom(state): ResolvedRoom,
    Json(req): Json<ForceRelinquishRequest>,
) -> Response {
    let evicted = {
        let mut room = state.room.write().await;
        let mut next_worksets = room.worksets.clone();
        let evicted =
            match next_worksets.admin_force_relinquish(&req.admin, req.node_id, &req.reason) {
                Ok(evicted) => evicted,
                Err(err) => return sync_error_response(err),
            };
        if let Err(err) = state.persist_worksets(&next_worksets) {
            return sync_error_response(err);
        }
        room.worksets = next_worksets;
        evicted
    };

    let _ = state.events.send(SyncEvent::WorksetForceRelinquished {
        admin: req.admin.clone(),
        node_id: req.node_id,
        previous_owner: evicted.as_ref().map(|l| l.owner.clone()),
        reason: req.reason,
    });

    (
        StatusCode::OK,
        Json(ForceRelinquishResponse {
            admin: req.admin,
            node_id: req.node_id,
            evicted,
        }),
    )
        .into_response()
}

async fn room_promote_ep(
    ResolvedRoom(state): ResolvedRoom,
    Json(req): Json<PromoteContainerRequest>,
) -> Response {
    if req.actor.as_str().trim().is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "actor must not be empty");
    }

    let (transition, updated_meta) = {
        let mut room = state.room.write().await;
        let mut next_meta = room.metadata.clone();
        let current_revision = room.bus.graph().revision();
        let root_hash = room.bus.graph().root_hash();

        let transition = match req.target_state {
            CdeState::Shared => {
                let pipeline = req.pipeline.unwrap_or_default();
                match promote_to_shared(
                    &mut next_meta,
                    &pipeline,
                    current_revision,
                    req.orphaned_anchors,
                    root_hash,
                    req.actor.clone(),
                    req.suitability,
                    req.timestamp_utc_ns,
                    req.note,
                ) {
                    Ok(tx) => tx,
                    Err(err) => return sync_error_response(err),
                }
            }
            CdeState::Published => {
                let rev = req.published_revision.unwrap_or_default();
                match promote_to_published(
                    &mut next_meta,
                    req.actor.clone(),
                    req.suitability,
                    rev,
                    req.timestamp_utc_ns,
                    req.note,
                ) {
                    Ok(tx) => tx,
                    Err(err) => return sync_error_response(err),
                }
            }
            CdeState::Archived => {
                if req.suitability != SuitabilityCode::Cr {
                    return sync_error_response(SyncError::InvalidTransition {
                        from: next_meta.state,
                        to: CdeState::Archived,
                        suitability: req.suitability,
                    });
                }
                match archive_container(
                    &mut next_meta,
                    req.actor.clone(),
                    req.timestamp_utc_ns,
                    req.note,
                ) {
                    Ok(tx) => tx,
                    Err(err) => return sync_error_response(err),
                }
            }
            CdeState::WorkInProgress => {
                if let Err(err) = next_meta.id.validate() {
                    return sync_error_response(err);
                }
                if let Err(err) =
                    next_meta.validate_transition(CdeState::WorkInProgress, req.suitability)
                {
                    return sync_error_response(err);
                }
                let from_state = next_meta.state;
                next_meta.state = CdeState::WorkInProgress;
                next_meta.suitability = req.suitability;
                next_meta.graph_revision = current_revision;
                next_meta.root_hash = root_hash;
                let tx = TransitionRecord {
                    from_state,
                    to_state: CdeState::WorkInProgress,
                    suitability: req.suitability,
                    revision: next_meta.revision.clone(),
                    actor: req.actor.clone(),
                    timestamp_utc_ns: req.timestamp_utc_ns,
                    root_hash,
                    note: req.note,
                };
                next_meta.audit_trail.push(tx.clone());
                tx
            }
        };

        if let Err(err) = state.persist_metadata(&next_meta) {
            return sync_error_response(err);
        }
        room.metadata = next_meta.clone();
        (transition, next_meta)
    };

    let _ = state.events.send(SyncEvent::ContainerPromoted {
        actor: req.actor,
        from_state: transition.from_state,
        to_state: transition.to_state,
        suitability: transition.suitability,
        revision: transition.revision.clone(),
    });

    (
        StatusCode::OK,
        Json(PromoteContainerResponse {
            transition,
            metadata: updated_meta,
        }),
    )
        .into_response()
}

async fn room_get_delta_ep(
    ResolvedRoom(state): ResolvedRoom,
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

async fn room_push_delta_ep(
    ResolvedRoom(state): ResolvedRoom,
    Json(req): Json<PushDeltaRequest>,
) -> Response {
    apply_room_delta(&state, req.actor, &req.envelope).await
}

async fn room_push_chunked_init_ep(
    ResolvedRoom(state): ResolvedRoom,
    Json(req): Json<InitChunkedPushRequest>,
) -> Response {
    if req.actor.as_str().trim().is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "actor must not be empty");
    }

    {
        let room = state.room.read().await;
        if room.metadata.is_immutable() {
            return sync_error_response(SyncError::ContainerLocked(room.metadata.state));
        }
    }

    let accepted_ram_budget_bytes = req
        .max_ram_budget_bytes
        .map_or(state.max_ram_budget_bytes, |requested| {
            requested.min(state.max_ram_budget_bytes)
        });

    let frame_id = req.header.frame_id;
    let assembler = match ChunkedFrameAssembler::new(req.header, accepted_ram_budget_bytes) {
        Ok(assembler) => assembler,
        Err(err) => return sync_error_response(err),
    };

    {
        let mut frames = state.in_flight_frames.write().await;
        if frames.contains_key(&frame_id) {
            return sync_error_response(SyncError::ChunkIntegrity(
                "frame_id already in flight".to_owned(),
            ));
        }
        frames.insert(
            frame_id,
            InFlightFrame {
                actor: req.actor,
                assembler,
            },
        );
    }

    (
        StatusCode::OK,
        Json(InitChunkedPushResponse {
            frame_id,
            accepted_ram_budget_bytes,
            max_chunk_bytes: u32::try_from(CHUNK_MAX_BYTES).unwrap_or(u32::MAX),
        }),
    )
        .into_response()
}

async fn room_push_chunked_chunk_ep(
    ResolvedRoom(state): ResolvedRoom,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let is_binary = headers
        .get(header::CONTENT_TYPE)
        .and_then(|val| val.to_str().ok())
        .is_some_and(|ct| {
            ct.trim()
                .to_ascii_lowercase()
                .starts_with("application/octet-stream")
        });

    let chunk = if is_binary {
        match DeltaChunk::from_wire_bytes(body) {
            Ok(chunk) => chunk,
            Err(err) => return sync_error_response(err),
        }
    } else {
        match serde_json::from_slice::<DeltaChunk>(&body) {
            Ok(chunk) => chunk,
            Err(err) => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    format!("invalid chunk JSON payload: {err}"),
                );
            }
        }
    };

    let frame_id = chunk.frame_id;
    let seq = chunk.seq;
    let (received_chunks, remaining_chunks) = {
        let mut frames = state.in_flight_frames.write().await;
        let Some(in_flight) = frames.get_mut(&frame_id) else {
            return sync_error_response(SyncError::ChunkIntegrity(
                "unknown or uncommitted frame_id".to_owned(),
            ));
        };
        if let Err(err) = in_flight.assembler.push_chunk(chunk) {
            return sync_error_response(err);
        }
        let received = in_flight.assembler.received_chunks();
        let remaining = in_flight
            .assembler
            .header()
            .chunk_count
            .saturating_sub(received);
        (received, remaining)
    };

    (
        StatusCode::OK,
        Json(PushChunkResponse {
            frame_id,
            seq,
            received_chunks,
            remaining_chunks,
        }),
    )
        .into_response()
}

async fn room_push_chunked_commit_ep(
    ResolvedRoom(state): ResolvedRoom,
    Json(req): Json<CommitChunkedPushRequest>,
) -> Response {
    let in_flight = {
        let mut frames = state.in_flight_frames.write().await;
        let Some(existing) = frames.get(&req.frame_id) else {
            return sync_error_response(SyncError::ChunkIntegrity(
                "unknown or uncommitted frame_id".to_owned(),
            ));
        };
        if let Some(ref actor) = req.actor
            && *actor != existing.actor
        {
            return error_response(
                StatusCode::BAD_REQUEST,
                "commit actor does not match chunked init actor",
            );
        }
        if !existing.assembler.is_complete() {
            return sync_error_response(SyncError::ChunkIntegrity(format!(
                "incomplete chunked frame: received {} of {} chunks",
                existing.assembler.received_chunks(),
                existing.assembler.header().chunk_count
            )));
        }
        let Some(removed) = frames.remove(&req.frame_id) else {
            return sync_error_response(SyncError::ChunkIntegrity(
                "unknown or uncommitted frame_id".to_owned(),
            ));
        };
        removed
    };

    let raw_bytes = match in_flight.assembler.finish() {
        Ok(bytes) => bytes,
        Err(err) => return sync_error_response(err),
    };
    let envelope: DeltaEnvelope = match serde_json::from_slice(&raw_bytes) {
        Ok(envelope) => envelope,
        Err(err) => {
            return sync_error_response(SyncError::ChunkIntegrity(format!(
                "invalid reassembled delta envelope JSON: {err}"
            )));
        }
    };

    apply_room_delta(&state, in_flight.actor, &envelope).await
}

async fn apply_room_delta(
    state: &SyncServerState,
    actor: ActorId,
    envelope: &DeltaEnvelope,
) -> Response {
    if actor.as_str().trim().is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "actor must not be empty");
    }

    let touched_nodes: Vec<NodeId> = collect_affected_nodes(&envelope.records)
        .into_iter()
        .collect();

    let (outcome, revision, root_hash_hex) = {
        let mut room = state.room.write().await;
        if room.metadata.is_immutable() {
            return sync_error_response(SyncError::ContainerLocked(room.metadata.state));
        }
        if let Err(err) = room.worksets.check_editable(&touched_nodes, &actor) {
            return sync_error_response(err);
        }
        if state.has_persistence() {
            let mut next_bus = room.bus.clone();
            let outcome = match apply_delta(&mut next_bus, envelope) {
                Ok(outcome) => outcome,
                Err(err) => return sync_error_response(err),
            };
            let revision = next_bus.graph().revision();
            let root_hash = next_bus.graph().root_hash();
            let mut next_meta = room.metadata.clone();
            next_meta.graph_revision = revision;
            next_meta.root_hash = root_hash;
            if let Err(err) = state.persist_bus_and_metadata(&next_bus, &next_meta) {
                return sync_error_response(err);
            }
            room.bus = next_bus;
            room.metadata = next_meta;
            (outcome, revision, root_hash.to_hex())
        } else {
            let outcome = match apply_delta(&mut room.bus, envelope) {
                Ok(outcome) => outcome,
                Err(err) => return sync_error_response(err),
            };
            let revision = room.bus.graph().revision();
            let root_hash = room.bus.graph().root_hash();
            room.metadata.graph_revision = revision;
            room.metadata.root_hash = root_hash;
            (outcome, revision, root_hash.to_hex())
        }
    };

    let _ = state.events.send(SyncEvent::DeltaApplied {
        actor,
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

async fn room_ws_ep(ResolvedRoom(state): ResolvedRoom, ws: WebSocketUpgrade) -> Response {
    let (rx, presence_rx, welcome) = {
        let room = state.room.read().await;
        let rx = state.events.subscribe();
        let presence_rx = state.presence_tx.subscribe();
        let welcome = SyncEvent::Welcome {
            revision: room.bus.graph().revision(),
            root_hash: room.bus.graph().root_hash().to_hex(),
            cde_state: room.metadata.state,
        };
        (rx, presence_rx, welcome)
    };
    ws.on_upgrade(move |socket| handle_ws(socket, state, rx, presence_rx, welcome))
}

async fn handle_ws(
    mut socket: WebSocket,
    state: SyncServerState,
    mut rx: broadcast::Receiver<SyncEvent>,
    mut presence_rx: broadcast::Receiver<PresenceFrame>,
    welcome: SyncEvent,
) {
    if !send_ws_event(&mut socket, &welcome).await {
        return;
    }

    let mut flow_window: Option<FlowControlWindow> = None;

    loop {
        tokio::select! {
            recv = rx.recv() => {
                match recv {
                    Ok(event) => {
                        if !send_ws_event(&mut socket, &event).await {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        let resync = {
                            let room = state.room.read().await;
                            SyncEvent::ResyncRequired {
                                revision: room.bus.graph().revision(),
                                root_hash: room.bus.graph().root_hash(),
                            }
                        };
                        if !send_ws_event(&mut socket, &resync).await {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            pres = presence_rx.recv() => {
                match pres {
                    Ok(frame) => {
                        if !send_ws_event(&mut socket, &SyncEvent::Presence(frame)).await {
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
                    Some(Ok(Message::Text(text))) => {
                        if !handle_ws_client_bytes(
                            text.as_bytes(),
                            &mut socket,
                            &state,
                            &mut flow_window,
                        ).await {
                            break;
                        }
                    }
                    Some(Ok(Message::Binary(bin))) => {
                        if !handle_ws_client_bytes(
                            &bin,
                            &mut socket,
                            &state,
                            &mut flow_window,
                        ).await {
                            break;
                        }
                    }
                    Some(Ok(_)) => {}
                }
            }
        }
    }
}

async fn handle_ws_client_bytes(
    raw: &[u8],
    socket: &mut WebSocket,
    state: &SyncServerState,
    flow_window: &mut Option<FlowControlWindow>,
) -> bool {
    let Ok(msg) = serde_json::from_slice::<SyncClientMessage>(raw) else {
        return true;
    };
    match msg {
        SyncClientMessage::Hello {
            max_ram_budget_bytes: requested_budget,
            window_bytes: requested_window,
        } => {
            let accepted_ram_budget_bytes = requested_budget.min(state.max_ram_budget_bytes);
            let max_window = u32::try_from(accepted_ram_budget_bytes).unwrap_or(u32::MAX);
            let accepted_window = requested_window.min(max_window);
            *flow_window = Some(FlowControlWindow::new(accepted_window));
            let negotiated = SyncEvent::Negotiated {
                accepted_ram_budget_bytes,
                max_chunk_bytes: u32::try_from(CHUNK_MAX_BYTES).unwrap_or(u32::MAX),
                window_bytes: accepted_window,
            };
            send_ws_event(socket, &negotiated).await
        }
        SyncClientMessage::ChunkAck {
            frame_id: _,
            seq: _,
            credit_bytes,
        } => {
            if let Some(window) = flow_window.as_mut() {
                window.on_ack(credit_bytes);
            }
            true
        }
        SyncClientMessage::Presence(frame) => {
            let _ = state.publish_presence(frame);
            true
        }
    }
}

async fn send_ws_event(socket: &mut WebSocket, event: &SyncEvent) -> bool {
    let Ok(json) = serde_json::to_string(event) else {
        return false;
    };
    socket.send(Message::Text(json.into())).await.is_ok()
}

fn normalize_project_id(raw: &str) -> Result<String, SyncError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('/') {
        return Err(SyncError::InvalidAdminAction(format!(
            "invalid project room id '{raw}'"
        )));
    }
    Ok(trimmed.to_owned())
}

fn sync_error_response(err: SyncError) -> Response {
    let status = match &err {
        SyncError::ContainerLocked(_) | SyncError::RoomAlreadyExists(_) => StatusCode::CONFLICT,
        SyncError::ElementBorrowed { .. } => StatusCode::LOCKED,
        SyncError::UnknownBaseHash(_)
        | SyncError::BorrowRequestNotFound { .. }
        | SyncError::RoomNotFound(_) => StatusCode::NOT_FOUND,
        SyncError::HashMismatch { .. } | SyncError::ChunkIntegrity(_) | SyncError::Pig(_) => {
            StatusCode::UNPROCESSABLE_ENTITY
        }
        SyncError::BudgetExceeded { .. } => StatusCode::PAYLOAD_TOO_LARGE,
        SyncError::InvalidContainerId(_)
        | SyncError::InvalidTransition { .. }
        | SyncError::PromotionBlocked(_)
        | SyncError::InvalidAdminAction(_) => StatusCode::BAD_REQUEST,
        SyncError::Storage(_) => StatusCode::INTERNAL_SERVER_ERROR,
        SyncError::Transport(_) => StatusCode::BAD_GATEWAY,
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
