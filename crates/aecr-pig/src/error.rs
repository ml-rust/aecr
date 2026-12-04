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
