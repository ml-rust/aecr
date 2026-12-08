//! ISO 19650 Common Data Environment, promotion gates, workset borrow leases, and Merkle delta sync.

#![forbid(unsafe_code)]

pub mod chunk;
pub mod delta;
pub mod error;
pub mod gate;
pub mod iso19650;
pub mod protocol;
pub mod room;
#[cfg(feature = "server")]
pub mod server;
#[cfg(feature = "store")]
pub mod store;
pub mod workset;

pub use chunk::{
    CHUNK_MAX_BYTES, ChunkedFrameAssembler, ChunkedFrameEncoder, CompressionCodec,
    DEFAULT_RAM_BUDGET_BYTES, DeltaChunk, DeltaFrameHeader, compute_merkle_root,
};
pub use delta::{ConflictEntry, DeltaEnvelope, SyncApplyOutcome, apply_delta, export_delta};
pub use error::SyncError;
pub use gate::{archive_container, promote_to_published, promote_to_shared};
pub use iso19650::{CdeState, ContainerId, ContainerMetadata, SuitabilityCode, TransitionRecord};
pub use protocol::{
    CommitChunkedPushRequest, FlowControlWindow, InitChunkedPushRequest, InitChunkedPushResponse,
    PushChunkResponse, SyncClientMessage, SyncEvent,
};
pub use room::SyncRoomState;
#[cfg(feature = "server")]
pub use server::{
    AcquireWorksetRequest, AcquireWorksetResponse, CreateProjectRequest, CreateRoomRequest,
    ForceRelinquishRequest, ForceRelinquishResponse, GrantBorrowRequest, GrantBorrowResponse,
    HealthResponse, ListProjectsResponse, ProjectSummary, PromoteContainerRequest,
    PromoteContainerResponse, PushDeltaRequest, PushDeltaResponse, ReleaseWorksetRequest,
    ReleaseWorksetResponse, RequestBorrowResponse, RoomStateResponse, ServerHealthResponse,
    SyncServer, SyncServerState, router, serve_bound, server_router,
};
#[cfg(feature = "store")]
pub use store::SyncServerStore;
pub use workset::{BorrowLease, BorrowRequest, WorksetRegistry};
