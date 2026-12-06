//! Transactional JSON Command Bus with atomic batches and exact bit-for-bit undo/redo.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::bim_context::SharedCoordinates;
use crate::datum::DatumAnchor;
use crate::error::PigError;
use crate::graph::{NodePayload, PigGraph, PigNode, PigSnapshot};
use crate::ids::{ActorId, ContentHash, NodeId, RevisionId};

/// Strategy for resolving an over-constrained or conflicting geometric sketch node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ConflictResolution {
    /// Mark the conflicting constraint relaxed so the solver drops hard enforcement.
    RelaxConstraint,
    /// Detach semantic datum anchors so the element keeps local coordinates without host binding.
    BreakAssociativity,
    /// Restore the conflicting node to its state prior to the previous committed transaction.
    Revert,
}

/// Schema-validated mutation command accepted by [`CommandBus`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Command {
    /// Insert a new node or replace an existing node with validated inputs and payload.
    UpsertNode {
        /// Complete node definition to insert or update.
        node: PigNode,
    },
    /// Remove an existing node from the graph.
    RemoveNode {
        /// Identifier of the node to remove.
        id: NodeId,
    },
    /// Replace the structured authoring payload of an existing node.
    SetPayload {
        /// Identifier of the node to update.
        id: NodeId,
        /// New canonical payload.
        payload: NodePayload,
    },
    /// Append a semantic datum anchor to an existing node.
    AttachAnchor {
        /// Target node identifier.
        id: NodeId,
        /// Semantic datum or face anchor to attach.
        anchor: DatumAnchor,
    },
    /// Replace an orphaned anchor at `anchor_index` with a newly resolved anchor.
    RehostOrphan {
        /// Target node identifier.
        id: NodeId,
        /// Zero-based index into `PigNode::anchors`.
        anchor_index: usize,
        /// Replacement datum anchor.
        new_anchor: DatumAnchor,
    },
    /// Resolve a constraint or associativity conflict on a node.
    ResolveConstraintConflict {
        /// Target node identifier.
        id: NodeId,
        /// Selected conflict resolution policy.
        resolution: ConflictResolution,
    },
    /// Update the project-wide shared coordinate system atomically.
    SetSharedCoordinates {
        /// Validated project-to-survey coordinate system definition.
        coords: SharedCoordinates,
    },
}

/// Immutable audit record emitted for every committed [`CommandBus`] transaction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommandRecord {
    /// Monotonic zero-based transaction sequence number.
    pub seq: u64,
    /// Resulting graph revision after applying `commands`.
    pub revision: RevisionId,
    /// Actor that submitted the transaction.
    pub actor: ActorId,
    /// UTC timestamp in nanoseconds supplied by the caller.
    pub timestamp_utc_ns: u64,
    /// Ordered list of commands executed atomically in this transaction.
    pub commands: Vec<Command>,
    /// Graph root hash immediately before this transaction executed.
    pub pre_root_hash: ContentHash,
    /// Graph root hash immediately after this transaction committed.
    pub post_root_hash: ContentHash,
    /// Sorted node identifiers directly modified or downstream-invalidated by this transaction.
    pub affected_nodes: Vec<NodeId>,
}

#[derive(Debug, Clone)]
struct UndoFrame {
    record: CommandRecord,
    pre_snapshot: PigSnapshot,
    post_snapshot: PigSnapshot,
}

/// Single deterministic mutation gate over a [`PigGraph`] with atomic batches and undo/redo.
#[derive(Debug, Clone, Default)]
pub struct CommandBus {
    graph: PigGraph,
    next_seq: u64,
    history: Vec<CommandRecord>,
    undo_stack: Vec<UndoFrame>,
    redo_stack: Vec<UndoFrame>,
}

impl CommandBus {
    /// Creates a [`CommandBus`] owning an empty [`PigGraph`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a [`CommandBus`] initialized with an existing [`PigGraph`].
    pub fn with_graph(graph: PigGraph) -> Self {
        Self {
            graph,
            next_seq: 0,
            history: Vec::new(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    #[cfg(feature = "store")]
    pub(crate) fn from_persisted(
        graph: PigGraph,
        next_seq: u64,
        history: Vec<CommandRecord>,
    ) -> Self {
        Self {
            graph,
            next_seq,
            history,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    #[cfg(feature = "store")]
    #[inline]
    pub(crate) fn next_seq(&self) -> u64 {
        self.next_seq
    }

    /// Applies a single [`Command`] atomically and commits a [`CommandRecord`].
    pub fn apply(
        &mut self,
        actor: ActorId,
        timestamp_utc_ns: u64,
        command: Command,
    ) -> Result<CommandRecord, PigError> {
        self.apply_batch(actor, timestamp_utc_ns, vec![command])
    }

    /// Applies a non-empty batch of [`Command`]s atomically.
    ///
    /// If any command in `commands` fails, the graph, revision, history, and undo/redo stacks
    /// remain completely untouched. A successful commit clears the redo stack.
    pub fn apply_batch(
        &mut self,
        actor: ActorId,
        timestamp_utc_ns: u64,
        commands: Vec<Command>,
    ) -> Result<CommandRecord, PigError> {
        if commands.is_empty() {
            return Err(PigError::InvalidParameter(
                "command batch must contain at least one command".to_owned(),
            ));
        }

        let pre_snapshot = self.graph.snapshot();
        let pre_root_hash = pre_snapshot.root_hash;
        let target_revision = pre_snapshot.revision.next();

        let mut working = self.graph.clone();
        let mut seeds: BTreeSet<NodeId> = BTreeSet::new();
        let mut affected: BTreeSet<NodeId> = BTreeSet::new();

        for cmd in &commands {
            if let Some(target_id) = command_target_id(cmd) {
                for downstream_id in working.transitive_downstream_from(&[target_id]) {
                    affected.insert(downstream_id);
                }
                seeds.insert(target_id);
                affected.insert(target_id);
            }

            self.execute_one(&mut working, &pre_snapshot, cmd)?;

            if let Some(target_id) = command_target_id(cmd) {
                for downstream_id in working.transitive_downstream_from(&[target_id]) {
                    affected.insert(downstream_id);
                }
            }
        }

        let seed_vec: Vec<NodeId> = seeds.into_iter().collect();
        working.finalize_mutation(&seed_vec, target_revision);

        let post_snapshot = working.snapshot();
        let post_root_hash = post_snapshot.root_hash;
        let record = CommandRecord {
            seq: self.next_seq,
            revision: post_snapshot.revision,
            actor,
            timestamp_utc_ns,
            commands,
            pre_root_hash,
            post_root_hash,
            affected_nodes: affected.into_iter().collect(),
        };

        self.next_seq = self.next_seq.saturating_add(1);
        self.redo_stack.clear();
        self.undo_stack.push(UndoFrame {
            record: record.clone(),
            pre_snapshot,
            post_snapshot,
        });
        self.history.push(record.clone());
        self.graph = working;
        Ok(record)
    }

    /// Parses JSON representing either a single [`Command`] or a JSON array of [`Command`]s and
    /// applies it atomically.
    pub fn apply_json(
        &mut self,
        actor: ActorId,
        timestamp_utc_ns: u64,
        json: &str,
    ) -> Result<CommandRecord, PigError> {
        if json.trim_start().starts_with('[') {
            let commands: Vec<Command> = sonic_rs::from_str(json)?;
            self.apply_batch(actor, timestamp_utc_ns, commands)
        } else {
            let command: Command = sonic_rs::from_str(json)?;
            self.apply(actor, timestamp_utc_ns, command)
        }
    }

    /// Reverts the most recent committed transaction, restoring `pre_root_hash` bit-for-bit.
    pub fn undo(&mut self) -> Result<CommandRecord, PigError> {
        let frame = self.undo_stack.pop().ok_or(PigError::NothingToUndo)?;
        self.graph
            .restore_snapshot(frame.pre_snapshot.clone(), &frame.record.affected_nodes);
        let record = frame.record.clone();
        self.redo_stack.push(frame);
        Ok(record)
    }

    /// Re-applies the most recently undone transaction, restoring `post_root_hash` bit-for-bit.
    pub fn redo(&mut self) -> Result<CommandRecord, PigError> {
        let frame = self.redo_stack.pop().ok_or(PigError::NothingToRedo)?;
        self.graph
            .restore_snapshot(frame.post_snapshot.clone(), &frame.record.affected_nodes);
        let record = frame.record.clone();
        self.undo_stack.push(frame);
        Ok(record)
    }

    /// Returns the immutable append-only log of committed [`CommandRecord`]s.
    #[inline]
    pub fn history(&self) -> &[CommandRecord] {
        &self.history
    }

    /// Returns a read-only reference to the managed [`PigGraph`].
    #[inline]
    pub fn graph(&self) -> &PigGraph {
        &self.graph
    }

    /// Captures a complete [`PigSnapshot`] of the current graph state.
    pub fn snapshot(&self) -> PigSnapshot {
        self.graph.snapshot()
    }

    /// Returns `true` if at least one committed transaction can be undone.
    #[inline]
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    /// Returns `true` if at least one undone transaction can be redone.
    #[inline]
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    fn execute_one(
        &self,
        working: &mut PigGraph,
        batch_pre_snapshot: &PigSnapshot,
        command: &Command,
    ) -> Result<(), PigError> {
        match command {
            Command::UpsertNode { node } => working.upsert_node_deferred(node.clone()),
            Command::RemoveNode { id } => {
                let _ = working.remove_node_deferred(*id)?;
                Ok(())
            }
            Command::SetPayload { id, payload } => {
                working.set_payload_deferred(*id, payload.clone())
            }
            Command::AttachAnchor { id, anchor } => {
                working.attach_anchor_deferred(*id, anchor.clone())
            }
            Command::RehostOrphan {
                id,
                anchor_index,
                new_anchor,
            } => working.rehost_anchor_deferred(*id, *anchor_index, new_anchor.clone()),
            Command::ResolveConstraintConflict { id, resolution } => {
                let Some(existing) = working.get_mut_internal(*id) else {
                    return Err(PigError::NodeNotFound(*id));
                };
                match resolution {
                    ConflictResolution::RelaxConstraint => {
                        if let NodePayload::CustomJson(serde_json::Value::Object(map)) =
                            &mut existing.payload
                        {
                            map.insert("relaxed".to_owned(), serde_json::Value::Bool(true));
                        }
                        Ok(())
                    }
                    ConflictResolution::BreakAssociativity => {
                        existing.anchors.clear();
                        Ok(())
                    }
                    ConflictResolution::Revert => {
                        if let Some(prev_frame) = self.undo_stack.last() {
                            if let Some(prev_node) = prev_frame.pre_snapshot.nodes.get(id) {
                                working.upsert_node_deferred(prev_node.clone())
                            } else {
                                let _ = working.remove_node_deferred(*id)?;
                                Ok(())
                            }
                        } else if let Some(prev_node) = batch_pre_snapshot.nodes.get(id) {
                            working.upsert_node_deferred(prev_node.clone())
                        } else {
                            Err(PigError::NothingToUndo)
                        }
                    }
                }
            }
            Command::SetSharedCoordinates { coords } => working.set_shared_coords_deferred(*coords),
        }
    }
}

pub(crate) const fn command_target_id(command: &Command) -> Option<NodeId> {
    match command {
        Command::UpsertNode { node } => Some(node.id),
        Command::RemoveNode { id }
        | Command::SetPayload { id, .. }
        | Command::AttachAnchor { id, .. }
        | Command::RehostOrphan { id, .. }
        | Command::ResolveConstraintConflict { id, .. } => Some(*id),
        Command::SetSharedCoordinates { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{Command, CommandBus, ConflictResolution};
    use crate::datum::DatumAnchor;
    use crate::error::PigError;
    use crate::graph::{NodeKind, NodePayload, PigNode};
    use crate::ids::{ActorId, ContentHash, ElementGuid, NodeId, RevisionId};

    fn sample_box_node(id: u64, inputs: Vec<NodeId>, width: f64) -> PigNode {
        PigNode {
            id: NodeId(id),
            guid: ElementGuid::from_seed(&id.to_le_bytes()),
            name: format!("elem_{id}"),
            kind: NodeKind::SolidFeature,
            inputs,
            anchors: Vec::new(),
            payload: NodePayload::BoxSolid {
                origin: [0.0, 0.0, 0.0],
                size: [width, 0.2, 3.0],
            },
            content_hash: ContentHash::ZERO,
        }
    }

    #[test]
    fn json_roundtrip_and_undo_redo_restore_exact_root_hashes() -> Result<(), PigError> {
        let mut bus = CommandBus::new();
        let actor = ActorId::new("architect-1");
        assert!(matches!(bus.undo(), Err(PigError::NothingToUndo)));
        assert!(matches!(bus.redo(), Err(PigError::NothingToRedo)));

        let root_0 = bus.graph().root_hash();
        let upsert_cmd = Command::UpsertNode {
            node: sample_box_node(1, vec![], 4.0),
        };
        let json = serde_json::to_string(&upsert_cmd)?;
        assert!(json.contains("\"op\":\"upsert_node\""));

        let rec1 = bus.apply_json(actor.clone(), 1_000, &json)?;
        assert_eq!(rec1.seq, 0);
        assert_eq!(rec1.revision, RevisionId(1));
        assert_eq!(rec1.pre_root_hash, root_0);
        assert_eq!(rec1.post_root_hash, bus.graph().root_hash());
        assert_ne!(rec1.pre_root_hash, rec1.post_root_hash);

        let rec2 = bus.apply(
            actor.clone(),
            2_000,
            Command::SetPayload {
                id: NodeId(1),
                payload: NodePayload::BoxSolid {
                    origin: [0.0, 0.0, 0.0],
                    size: [6.0, 0.25, 3.0],
                },
            },
        )?;
        assert_eq!(rec2.pre_root_hash, rec1.post_root_hash);
        assert_eq!(rec2.post_root_hash, bus.graph().root_hash());

        // Undo rec2 -> exact bit-for-bit rec1.post_root_hash.
        let undone2 = bus.undo()?;
        assert_eq!(undone2.seq, rec2.seq);
        assert_eq!(bus.graph().root_hash(), rec2.pre_root_hash);
        assert_eq!(bus.graph().root_hash(), rec1.post_root_hash);
        assert_eq!(bus.graph().revision(), RevisionId(1));
        assert!(bus.can_redo());

        // Undo rec1 -> exact bit-for-bit initial empty root_0.
        let _ = bus.undo()?;
        assert_eq!(bus.graph().root_hash(), root_0);
        assert_eq!(bus.graph().revision(), RevisionId::ZERO);

        // Redo rec1 & rec2 -> exact bit-for-bit post hashes.
        let _ = bus.redo()?;
        assert_eq!(bus.graph().root_hash(), rec1.post_root_hash);
        let _ = bus.redo()?;
        assert_eq!(bus.graph().root_hash(), rec2.post_root_hash);

        // New commit clears redo stack.
        let _ = bus.undo()?;
        assert!(bus.can_redo());
        let _ = bus.apply(
            actor,
            3_000,
            Command::AttachAnchor {
                id: NodeId(1),
                anchor: DatumAnchor::GridLine {
                    grid_id: NodeId(99),
                    offset_m: 0.0,
                },
            },
        )?;
        assert!(!bus.can_redo());
        assert_eq!(bus.history().len(), 3);
        Ok(())
    }

    #[test]
    fn batch_is_atomic_on_error_and_supports_rehost_and_conflict_resolution() -> Result<(), PigError>
    {
        let mut bus = CommandBus::new();
        let actor = ActorId::new("engineer-1");

        let _ = bus.apply(
            actor.clone(),
            100,
            Command::UpsertNode {
                node: sample_box_node(1, vec![], 2.0),
            },
        )?;
        let snapshot_before_bad_batch = bus.snapshot();
        let history_len_before = bus.history().len();

        // A batch with one valid upsert followed by a failing cycle must roll back cleanly.
        let bad_batch = vec![
            Command::UpsertNode {
                node: sample_box_node(2, vec![NodeId(1)], 3.0),
            },
            Command::UpsertNode {
                node: sample_box_node(1, vec![NodeId(2)], 2.0),
            },
        ];
        let err = bus.apply_batch(actor.clone(), 200, bad_batch);
        assert!(matches!(err, Err(PigError::CycleDetected { .. })));
        assert_eq!(bus.snapshot(), snapshot_before_bad_batch);
        assert_eq!(bus.history().len(), history_len_before);

        // Atomic batch with anchor attach, rehost, and conflict resolution commits cleanly.
        let ok_batch = vec![
            Command::AttachAnchor {
                id: NodeId(1),
                anchor: DatumAnchor::LevelDatum {
                    level_id: NodeId(10),
                    elevation_offset_m: 0.0,
                },
            },
            Command::RehostOrphan {
                id: NodeId(1),
                anchor_index: 0,
                new_anchor: DatumAnchor::LevelDatum {
                    level_id: NodeId(20),
                    elevation_offset_m: 0.15,
                },
            },
            Command::ResolveConstraintConflict {
                id: NodeId(1),
                resolution: ConflictResolution::BreakAssociativity,
            },
        ];
        let rec = bus.apply_batch(actor, 300, ok_batch)?;
        assert_eq!(rec.affected_nodes, vec![NodeId(1)]);
        assert!(
            bus.graph()
                .get(NodeId(1))
                .ok_or(PigError::NodeNotFound(NodeId(1)))?
                .anchors
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn custom_msgpack_command_bus_undo_redo_and_apply_json() -> Result<(), PigError> {
        #[derive(Debug, Clone, PartialEq, zerompk::ToMessagePack, zerompk::FromMessagePack)]
        struct RebarSpec {
            bar_dia_mm: u16,
            spacing_mm: f64,
        }

        let initial_bytes = crate::graph::encode_msgpack(&RebarSpec {
            bar_dia_mm: 16,
            spacing_mm: 200.0,
        })?;
        let updated_bytes = crate::graph::encode_msgpack(&RebarSpec {
            bar_dia_mm: 20,
            spacing_mm: 150.0,
        })?;

        let actor = ActorId::new("struct-eng");
        let mut bus = CommandBus::new();

        let insert_cmd = Command::UpsertNode {
            node: PigNode {
                id: NodeId(50),
                guid: ElementGuid::from_seed(b"slab-rebar-50"),
                name: "SlabRebar".to_owned(),
                kind: NodeKind::Parameter,
                inputs: Vec::new(),
                anchors: Vec::new(),
                payload: NodePayload::CustomMsgPack(initial_bytes.clone()),
                content_hash: ContentHash::ZERO,
            },
        };
        let insert_json = sonic_rs::to_string(&insert_cmd)?;
        let rec1 = bus.apply_json(actor.clone(), 10, &insert_json)?;
        let hash_after_insert = rec1.post_root_hash;
        assert_eq!(bus.graph().root_hash(), hash_after_insert);

        let update_cmd = Command::SetPayload {
            id: NodeId(50),
            payload: NodePayload::CustomMsgPack(updated_bytes.clone()),
        };
        let update_json = sonic_rs::to_string(&vec![update_cmd])?;
        let rec2 = bus.apply_json(actor, 20, &update_json)?;
        let hash_after_update = rec2.post_root_hash;
        assert_ne!(hash_after_update, hash_after_insert);

        // Undo restores initial CustomMsgPack payload and root_hash bit-for-bit.
        bus.undo()?;
        assert_eq!(bus.graph().root_hash(), hash_after_insert);
        let node = bus
            .graph()
            .get(NodeId(50))
            .ok_or(PigError::NodeNotFound(NodeId(50)))?;
        assert_eq!(node.payload, NodePayload::CustomMsgPack(initial_bytes));

        // Redo restores updated CustomMsgPack payload and root_hash bit-for-bit.
        bus.redo()?;
        assert_eq!(bus.graph().root_hash(), hash_after_update);
        let node_after_redo = bus
            .graph()
            .get(NodeId(50))
            .ok_or(PigError::NodeNotFound(NodeId(50)))?;
        assert_eq!(
            node_after_redo.payload,
            NodePayload::CustomMsgPack(updated_bytes)
        );
        Ok(())
    }
}
