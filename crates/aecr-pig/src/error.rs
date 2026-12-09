//! Error types for Parametric Intent Graph (PIG) operations, anchors, and bridges.

use thiserror::Error;

use crate::ids::NodeId;

/// Errors returned by PIG graph mutations, anchor resolution, Command Bus, and geometry bridges.
#[derive(Debug, Error)]
pub enum PigError {
    /// Referenced node does not exist in the graph.
    #[error("node {0} not found in graph")]
    NodeNotFound(NodeId),

    /// Attempted strict insertion for an existing node identifier.
    #[error("duplicate node {0} already exists in graph")]
    DuplicateNode(NodeId),

    /// Proposed dependency edge would introduce a cycle in the DAG.
    #[error("dependency cycle detected between node {from} and node {to}")]
    CycleDetected {
        /// Source node identifier in the closing edge.
        from: NodeId,
        /// Target node identifier in the closing edge.
        to: NodeId,
    },

    /// Invalid or non-finite parameter, anchor index, or command argument.
    #[error("invalid parameter: {0}")]
    InvalidParameter(String),

    /// Element GUID failed buildingSMART 22-character compressed GlobalId validation.
    #[error("invalid IFC GlobalId: {0}")]
    InvalidGuid(String),

    /// Semantic datum anchor could not resolve against evolved B-Rep topology.
    #[error("anchor on node {node} is orphaned: {reason}")]
    AnchorOrphaned {
        /// Owning node identifier whose anchor became orphaned.
        node: NodeId,
        /// Diagnostic reason explaining why binding failed.
        reason: String,
    },

    /// JSON command or payload serialization error.
    #[error("JSON serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    /// SIMD JSON command or payload serialization error.
    #[error("SIMD JSON error: {0}")]
    SonicJson(#[from] sonic_rs::Error),

    /// Binary MessagePack payload encoding, decoding, or validation error.
    #[error("MessagePack error: {0}")]
    MsgPack(#[from] zerompk::Error),

    /// Undo requested when the undo stack is empty.
    #[error("nothing to undo")]
    NothingToUndo,

    /// Redo requested when the redo stack is empty.
    #[error("nothing to redo")]
    NothingToRedo,

    /// Underlying CAD B-Rep modeling or topology error.
    #[error("CAD B-Rep error: {0}")]
    CadrBrep(#[from] cadr::brep::BrepError),

    /// Underlying CAD parametric constraint solver error.
    #[error("CAD constraint error: {0}")]
    CadrConstraints(#[from] cadr::constraints::ConstraintError),

    /// Underlying IFC geometry or GPU transform error.
    #[error("IFC geometry error: {0}")]
    IfcrGeom(#[from] ifcr::geom::GeomError),

    /// Underlying IFC schema decoding or GUID error.
    #[error("IFC schema error: {0}")]
    IfcrSchema(#[from] ifcr::schema::SchemaError),

    /// Underlying `numr` tensor runtime error.
    #[error("tensor runtime error: {0}")]
    Numr(#[from] numr::error::Error),

    /// Underlying structural FEA model or solver error.
    #[error("structural FEA error: {0}")]
    Femr(#[from] femr::core::FemrError),

    /// Underlying structural design code or member check error.
    #[error("structural design error: {0}")]
    FemrDesign(#[from] femr::design::DesignError),

    /// Underlying electrical power network model error.
    #[error("electrical network error: {0}")]
    Electr(#[from] electr::core::ElectrError),

    /// Underlying AC power flow solver error.
    #[error("electrical power flow error: {0}")]
    ElectrFlow(#[from] electr::flow::FlowError),

    /// Underlying IEC 60909 short-circuit fault analysis error.
    #[error("electrical fault error: {0}")]
    ElectrFault(#[from] electr::fault::FaultError),

    /// Underlying electrical cable sizing or protection coordination error.
    #[error("electrical protection error: {0}")]
    ElectrProtect(#[from] electr::protect::ProtectError),

    /// Underlying MEP thermal, psychrometric, or core validation error.
    #[error("MEP core/thermal error: {0}")]
    Mepr(#[from] mepr::core::MeprError),

    /// Underlying MEP pressurized pipe or duct network hydraulic error.
    #[error("MEP fluid network error: {0}")]
    MeprFluid(#[from] mepr::fluid::FluidError),

    /// Underlying fire sprinkler hydraulic or hazard criteria error.
    #[error("MEP fire sprinkler error: {0}")]
    MeprFire(#[from] mepr::fire::FireError),

    /// Underlying ISO 3382 room acoustics or IEC 60268-16 STI error.
    #[error("MEP acoustics error: {0}")]
    MeprAcoustics(#[from] mepr::acoustics::AcousticsError),

    /// Persistent `redb` + `rkyv` project store error.
    #[cfg(feature = "store")]
    #[error("project store error: {0}")]
    Store(#[from] PigStoreError),
}

/// Errors returned by the `redb` + `rkyv` persistent project store.
#[cfg(feature = "store")]
#[derive(Debug, Error)]
pub enum PigStoreError {
    /// Failed to open or initialize the underlying `redb` database.
    #[error("redb database error: {0}")]
    Database(#[from] redb::DatabaseError),

    /// Failed to begin or manage a `redb` transaction.
    #[error("redb transaction error: {0}")]
    Transaction(#[from] redb::TransactionError),

    /// Failed to open or delete a `redb` table.
    #[error("redb table error: {0}")]
    Table(#[from] redb::TableError),

    /// Failed to commit a `redb` write transaction.
    #[error("redb commit error: {0}")]
    Commit(#[from] redb::CommitError),

    /// Underlying `redb` storage error.
    #[error("redb storage error: {0}")]
    Storage(#[from] redb::StorageError),

    /// Failed to compact the `redb` database file.
    #[error("redb compaction error: {0}")]
    Compaction(#[from] redb::CompactionError),

    /// Failed to serialize, validate via bytecheck, or deserialize an `rkyv` archive.
    #[error("rkyv archive error: {0}")]
    Archive(String),

    /// Persisted store metadata, revision preconditions, or root hash integrity check failed.
    #[error("corrupt store state: {0}")]
    CorruptState(String),
}

#[cfg(feature = "store")]
impl From<rkyv::rancor::Error> for PigStoreError {
    fn from(err: rkyv::rancor::Error) -> Self {
        Self::Archive(err.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::PigError;
    use crate::ids::NodeId;

    #[test]
    fn error_variants_format_cleanly() {
        let missing = PigError::NodeNotFound(NodeId(42));
        assert!(missing.to_string().contains("42"));

        let cycle = PigError::CycleDetected {
            from: NodeId(1),
            to: NodeId(2),
        };
        assert!(cycle.to_string().contains("1"));
        assert!(cycle.to_string().contains("2"));

        let undo = PigError::NothingToUndo;
        assert_eq!(undo.to_string(), "nothing to undo");

        let redo = PigError::NothingToRedo;
        assert_eq!(redo.to_string(), "nothing to redo");
    }
}
