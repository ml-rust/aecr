//! ISO 19650 Common Data Environment, promotion gates, workset borrow leases, and Merkle delta sync.

pub mod delta;
pub mod error;
pub mod gate;
pub mod iso19650;
#[cfg(feature = "server")]
pub mod server;
pub mod workset;

pub use delta::{ConflictEntry, DeltaEnvelope, SyncApplyOutcome, apply_delta, export_delta};
pub use error::SyncError;
pub use gate::{archive_container, promote_to_published, promote_to_shared};
pub use iso19650::{CdeState, ContainerId, ContainerMetadata, SuitabilityCode, TransitionRecord};
#[cfg(feature = "server")]
pub use server::{
    AcquireWorksetRequest, AcquireWorksetResponse, HealthResponse, PushDeltaRequest,
    PushDeltaResponse, ReleaseWorksetRequest, ReleaseWorksetResponse, RoomStateResponse, SyncEvent,
    SyncRoomState, SyncServerState, router, serve_bound,
};
pub use workset::{BorrowLease, BorrowRequest, WorksetRegistry};
