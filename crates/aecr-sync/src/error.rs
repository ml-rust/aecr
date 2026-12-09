//! Error types for ISO 19650 CDE workflows, workset borrow leases, and delta synchronization.

use aecr_pig::{ActorId, ContentHash, Diagnostic, NodeId, PigError};
use thiserror::Error;

use crate::iso19650::{CdeState, SuitabilityCode};

/// Errors returned by ISO 19650 container validation, promotion gates, worksets, and delta sync.
#[derive(Debug, Error)]
pub enum SyncError {
    /// ISO 19650-2 container identifier failed token format validation.
    #[error("invalid ISO 19650 container id: {0}")]
    InvalidContainerId(String),

    /// Requested CDE state transition or suitability code violates the ISO 19650 lifecycle matrix.
    #[error("invalid CDE transition from {from} to {to} with suitability {suitability}")]
    InvalidTransition {
        /// Current container lifecycle state.
        from: CdeState,
        /// Requested target lifecycle state.
        to: CdeState,
        /// Suitability code supplied for the transition.
        suitability: SuitabilityCode,
    },

    /// Mutation or non-archival transition rejected because the container is immutable.
    #[error("container in state {0} is immutable")]
    ContainerLocked(CdeState),

    /// WIP-to-Shared promotion rejected by [`aecr_pig::VerificationPipeline`].
    #[error("promotion to Shared blocked: {0:?}")]
    PromotionBlocked(Vec<Diagnostic>),

    /// Node cannot be edited or acquired because another actor holds an exclusive borrow lease.
    #[error("element {node} is borrowed by actor '{owner}'")]
    ElementBorrowed {
        /// Contended PIG node identifier.
        node: NodeId,
        /// Actor currently holding the exclusive borrow lease.
        owner: ActorId,
    },

    /// No matching pending borrow request exists for the given requester and node.
    #[error("borrow request for element {node} by actor '{requester}' not found")]
    BorrowRequestNotFound {
        /// Target PIG node identifier.
        node: NodeId,
        /// Actor whose pending request was not found.
        requester: ActorId,
    },

    /// Administrative workset override failed validation (for example, empty actor or reason).
    #[error("invalid administrative workset action: {0}")]
    InvalidAdminAction(String),

    /// Project room identifier already exists on the synchronization server.
    #[error("project room '{0}' already exists")]
    RoomAlreadyExists(String),

    /// Requested project room identifier does not exist on the synchronization server.
    #[error("project room '{0}' not found")]
    RoomNotFound(String),

    /// Persistent `redb` synchronization store or serialization error.
    #[error("sync store error: {0}")]
    Storage(String),

    /// Delta base root hash does not match any active revision in local Command Bus history.
    #[error("unknown base root hash {0}")]
    UnknownBaseHash(ContentHash),

    /// Merkle root hash chain mismatch detected while validating or applying a delta envelope.
    #[error("root hash mismatch: expected {expected}, actual {actual}")]
    HashMismatch {
        /// Expected SHA-256 Merkle root hash.
        expected: ContentHash,
        /// Observed SHA-256 Merkle root hash.
        actual: ContentHash,
    },

    /// Compressed or uncompressed frame size exceeds the negotiated or configured RAM budget.
    #[error("frame payload size {requested} bytes exceeds RAM budget of {limit} bytes")]
    BudgetExceeded {
        /// Requested byte count exceeding the RAM or flow-control budget.
        requested: u64,
        /// Maximum permitted budget in bytes.
        limit: u64,
    },

    /// Chunked frame header, compression, digest, or Merkle verification failed.
    #[error("chunk integrity error: {0}")]
    ChunkIntegrity(String),

    /// Network transport (WebSocket, HTTP, or QUIC) connection or I/O error.
    #[error("transport error: {0}")]
    Transport(String),

    /// Underlying Parametric Intent Graph or Command Bus error.
    #[error("PIG error: {0}")]
    Pig(#[from] PigError),
}

#[cfg(test)]
mod tests {
    use aecr_pig::{ActorId, ContentHash, Diagnostic, DiagnosticSeverity, NodeId, PigError};

    use super::SyncError;
    use crate::iso19650::{CdeState, SuitabilityCode};

    #[test]
    fn sync_error_variants_format_cleanly() {
        let bad_id = SyncError::InvalidContainerId("bad-id".to_owned());
        assert!(bad_id.to_string().contains("bad-id"));

        let bad_tx = SyncError::InvalidTransition {
            from: CdeState::WorkInProgress,
            to: CdeState::Published,
            suitability: SuitabilityCode::A1,
        };
        assert!(bad_tx.to_string().contains("WorkInProgress"));
        assert!(bad_tx.to_string().contains("Published"));
        assert!(bad_tx.to_string().contains("A1"));

        let locked = SyncError::ContainerLocked(CdeState::Archived);
        assert!(locked.to_string().contains("Archived"));

        let blocked = SyncError::PromotionBlocked(vec![Diagnostic {
            node: Some(NodeId(4)),
            code: "CHECK_FAILED".to_owned(),
            message: "clash detected".to_owned(),
            severity: DiagnosticSeverity::Error,
        }]);
        assert!(blocked.to_string().contains("CHECK_FAILED"));

        let borrowed = SyncError::ElementBorrowed {
            node: NodeId(7),
            owner: ActorId::new("architect-1"),
        };
        assert!(borrowed.to_string().contains("7"));
        assert!(borrowed.to_string().contains("architect-1"));

        let missing_req = SyncError::BorrowRequestNotFound {
            node: NodeId(7),
            requester: ActorId::new("struct-1"),
        };
        assert!(missing_req.to_string().contains("struct-1"));

        let bad_admin = SyncError::InvalidAdminAction("reason required".to_owned());
        assert!(bad_admin.to_string().contains("reason required"));

        let dup_room = SyncError::RoomAlreadyExists("PRJ-1".to_owned());
        assert!(dup_room.to_string().contains("PRJ-1"));

        let missing_room = SyncError::RoomNotFound("PRJ-2".to_owned());
        assert!(missing_room.to_string().contains("PRJ-2"));

        let store_err = SyncError::Storage("disk i/o".to_owned());
        assert!(store_err.to_string().contains("disk i/o"));

        let unknown = SyncError::UnknownBaseHash(ContentHash::ZERO);
        assert!(unknown.to_string().contains(&ContentHash::ZERO.to_hex()));

        let mismatch = SyncError::HashMismatch {
            expected: ContentHash::ZERO,
            actual: ContentHash::from_bytes([1_u8; 32]),
        };
        assert!(mismatch.to_string().contains("mismatch"));

        let budget = SyncError::BudgetExceeded {
            requested: 512,
            limit: 256,
        };
        assert!(budget.to_string().contains("512"));
        assert!(budget.to_string().contains("256"));

        let chunk_err = SyncError::ChunkIntegrity("bad merkle root".to_owned());
        assert!(chunk_err.to_string().contains("bad merkle root"));

        let transport_err = SyncError::Transport("connection reset".to_owned());
        assert!(transport_err.to_string().contains("connection reset"));

        let pig_err = SyncError::from(PigError::NodeNotFound(NodeId(9)));
        assert!(matches!(pig_err, SyncError::Pig(_)));
        assert!(pig_err.to_string().contains("9"));
    }
}
