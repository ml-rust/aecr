//! Synchronized project room state bundling PIG Command Bus, workset leases, and CDE metadata.

use aecr_pig::CommandBus;
use serde::{Deserialize, Serialize};

use crate::iso19650::ContainerMetadata;
use crate::workset::WorksetRegistry;

/// Authoritative room state managed by the collaborative synchronization server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncRoomState {
    /// Authoritative Command Bus owning the Parametric Intent Graph and transaction history.
    pub bus: CommandBus,
    /// Exclusive single-writer element borrow lease registry and pending borrow request queue.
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
