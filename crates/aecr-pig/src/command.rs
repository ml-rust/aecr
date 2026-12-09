//! Transactional JSON Command Bus with atomic batches and exact bit-for-bit undo/redo.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::bim_context::{NodeBimMeta, SharedCoordinates};
use crate::datum::DatumAnchor;
use crate::error::PigError;
use crate::graph::{NodePayload, PigGraph, PigNode, PigSnapshot};
use crate::ids::{ActorId, ContentHash, NodeId, RevisionId};
use crate::material::PbrMaterialSpec;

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
    /// Set or clear a per-node PBR material override (`None` clears the override).
    SetMaterialOverride {
        /// Target node identifier.
        id: NodeId,
        /// Replacement PBR material specification, or `None` to clear any existing override.
        spec: Option<PbrMaterialSpec>,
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct UndoDeltaFrame {
    seq: u64,
    pre_revision: RevisionId,
    post_revision: RevisionId,
    pre_root_hash: ContentHash,
    post_root_hash: ContentHash,
    old_shared_coords: SharedCoordinates,
    new_shared_coords: SharedCoordinates,
    node_deltas: Vec<(NodeId, Option<PigNode>, Option<PigNode>)>,
    #[serde(default)]
    node_meta_deltas: Vec<(NodeId, Option<NodeBimMeta>, Option<NodeBimMeta>)>,
    #[serde(default)]
    material_override_deltas: Vec<(NodeId, Option<PbrMaterialSpec>, Option<PbrMaterialSpec>)>,
    record: CommandRecord,
}

/// Single deterministic mutation gate over a [`PigGraph`] with atomic batches and undo/redo.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CommandBus {
    graph: PigGraph,
    next_seq: u64,
    history: Vec<CommandRecord>,
    undo_stack: Vec<UndoDeltaFrame>,
    redo_stack: Vec<UndoDeltaFrame>,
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
        self.apply_batch_with_meta(actor, timestamp_utc_ns, commands, Vec::new())
    }

    pub(crate) fn apply_batch_with_meta(
        &mut self,
        actor: ActorId,
        timestamp_utc_ns: u64,
        commands: Vec<Command>,
        meta_updates: Vec<(NodeId, NodeBimMeta)>,
    ) -> Result<CommandRecord, PigError> {
        if commands.is_empty() && meta_updates.is_empty() {
            return Err(PigError::InvalidParameter(
                "command batch must contain at least one command or metadata update".to_owned(),
            ));
        }

        let pre_revision = self.graph.revision();
        let pre_root_hash = self.graph.root_hash();
        let target_revision = pre_revision.next();
        let old_shared_coords = *self.graph.shared_coords();

        let mut pre_nodes: BTreeMap<NodeId, Option<PigNode>> = BTreeMap::new();
        let mut pre_node_meta: BTreeMap<NodeId, Option<NodeBimMeta>> = BTreeMap::new();
        let mut pre_material_overrides: BTreeMap<NodeId, Option<PbrMaterialSpec>> = BTreeMap::new();
        let mut pre_dirty: BTreeMap<NodeId, bool> = BTreeMap::new();
        let mut seeds: BTreeSet<NodeId> = BTreeSet::new();
        let mut affected: BTreeSet<NodeId> = BTreeSet::new();

        for (id, _) in &meta_updates {
            pre_node_meta
                .entry(*id)
                .or_insert_with(|| self.graph.bim_context().node_meta.get(id).copied());
            seeds.insert(*id);
            affected.insert(*id);
        }

        for cmd in &commands {
            if let Some(target_id) = command_target_id(cmd) {
                pre_nodes
                    .entry(target_id)
                    .or_insert_with(|| self.graph.get(target_id).cloned());
                pre_node_meta
                    .entry(target_id)
                    .or_insert_with(|| self.graph.bim_context().node_meta.get(&target_id).copied());
                pre_material_overrides
                    .entry(target_id)
                    .or_insert_with(|| self.graph.material_override(target_id).cloned());
                for downstream_id in self.graph.transitive_downstream_from(&[target_id]) {
                    affected.insert(downstream_id);
                }
                seeds.insert(target_id);
                affected.insert(target_id);
            }

            if let Err(err) = execute_one_in_place(
                &mut self.graph,
                &self.undo_stack,
                &pre_nodes,
                &mut pre_dirty,
                cmd,
            ) {
                rollback_batch(
                    &mut self.graph,
                    pre_nodes,
                    pre_node_meta,
                    pre_material_overrides,
                    pre_dirty,
                    old_shared_coords,
                );
                return Err(err);
            }

            if let Some(target_id) = command_target_id(cmd) {
                for downstream_id in self.graph.transitive_downstream_from(&[target_id]) {
                    affected.insert(downstream_id);
                }
            }
        }

        for (id, meta) in meta_updates {
            if self.graph.get(id).is_none() {
                rollback_batch(
                    &mut self.graph,
                    pre_nodes,
                    pre_node_meta,
                    pre_material_overrides,
                    pre_dirty,
                    old_shared_coords,
                );
                return Err(PigError::NodeNotFound(id));
            }
            self.graph.apply_node_meta_raw(id, Some(meta));
            for downstream_id in self.graph.transitive_downstream_from(&[id]) {
                affected.insert(downstream_id);
            }
        }

        let seed_vec: Vec<NodeId> = seeds.into_iter().collect();
        self.graph.finalize_mutation(&seed_vec, target_revision);

        let new_shared_coords = *self.graph.shared_coords();
        let post_root_hash = self.graph.root_hash();
        let post_revision = self.graph.revision();
        let seq = self.next_seq;

        let node_deltas: Vec<(NodeId, Option<PigNode>, Option<PigNode>)> = pre_nodes
            .into_iter()
            .map(|(id, before)| {
                let after = self.graph.get(id).cloned();
                (id, before, after)
            })
            .collect();

        let node_meta_deltas: Vec<(NodeId, Option<NodeBimMeta>, Option<NodeBimMeta>)> =
            pre_node_meta
                .into_iter()
                .filter_map(|(id, before)| {
                    let after = self.graph.bim_context().node_meta.get(&id).copied();
                    if before != after {
                        Some((id, before, after))
                    } else {
                        None
                    }
                })
                .collect();

        let material_override_deltas: Vec<(
            NodeId,
            Option<PbrMaterialSpec>,
            Option<PbrMaterialSpec>,
        )> = pre_material_overrides
            .into_iter()
            .filter_map(|(id, before)| {
                let after = self.graph.material_override(id).cloned();
                if before != after {
                    Some((id, before, after))
                } else {
                    None
                }
            })
            .collect();

        let record = CommandRecord {
            seq,
            revision: post_revision,
            actor,
            timestamp_utc_ns,
            commands,
            pre_root_hash,
            post_root_hash,
            affected_nodes: affected.into_iter().collect(),
        };

        self.next_seq = self.next_seq.saturating_add(1);
        self.redo_stack.clear();
        self.undo_stack.push(UndoDeltaFrame {
            seq,
            pre_revision,
            post_revision,
            pre_root_hash,
            post_root_hash,
            old_shared_coords,
            new_shared_coords,
            node_deltas,
            node_meta_deltas,
            material_override_deltas,
            record: record.clone(),
        });
        self.history.push(record.clone());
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
        let mut dirty_roots = Vec::with_capacity(frame.node_deltas.len());
        for (id, before, _) in &frame.node_deltas {
            self.graph.apply_node_delta_raw(*id, before.clone());
            dirty_roots.push(*id);
        }
        for (id, before_meta, _) in &frame.node_meta_deltas {
            self.graph.apply_node_meta_raw(*id, *before_meta);
        }
        for (id, before_mat, _) in &frame.material_override_deltas {
            self.graph
                .apply_material_override_raw(*id, before_mat.clone());
        }
        self.graph.set_shared_coords_raw(frame.old_shared_coords);
        self.graph.recompute_dirty_hashes(&dirty_roots);
        self.graph.set_revision_raw(frame.pre_revision);
        self.graph.reset_dirty_set(&frame.record.affected_nodes);
        let record = frame.record.clone();
        self.redo_stack.push(frame);
        Ok(record)
    }

    /// Re-applies the most recently undone transaction, restoring `post_root_hash` bit-for-bit.
    pub fn redo(&mut self) -> Result<CommandRecord, PigError> {
        let frame = self.redo_stack.pop().ok_or(PigError::NothingToRedo)?;
        let mut dirty_roots = Vec::with_capacity(frame.node_deltas.len());
        for (id, _, after) in &frame.node_deltas {
            self.graph.apply_node_delta_raw(*id, after.clone());
            dirty_roots.push(*id);
        }
        for (id, _, after_meta) in &frame.node_meta_deltas {
            self.graph.apply_node_meta_raw(*id, *after_meta);
        }
        for (id, _, after_mat) in &frame.material_override_deltas {
            self.graph
                .apply_material_override_raw(*id, after_mat.clone());
        }
        self.graph.set_shared_coords_raw(frame.new_shared_coords);
        self.graph.recompute_dirty_hashes(&dirty_roots);
        self.graph.set_revision_raw(frame.post_revision);
        self.graph.reset_dirty_set(&frame.record.affected_nodes);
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
}

fn rollback_batch(
    graph: &mut PigGraph,
    pre_nodes: BTreeMap<NodeId, Option<PigNode>>,
    pre_node_meta: BTreeMap<NodeId, Option<NodeBimMeta>>,
    pre_material_overrides: BTreeMap<NodeId, Option<PbrMaterialSpec>>,
    pre_dirty: BTreeMap<NodeId, bool>,
    old_shared_coords: SharedCoordinates,
) {
    for (id, before) in pre_nodes {
        graph.apply_node_delta_raw(id, before);
    }
    for (id, meta) in pre_node_meta {
        graph.apply_node_meta_raw(id, meta);
    }
    for (id, spec) in pre_material_overrides {
        graph.apply_material_override_raw(id, spec);
    }
    graph.restore_dirty_flags(pre_dirty);
    graph.set_shared_coords_raw(old_shared_coords);
}

fn execute_one_in_place(
    graph: &mut PigGraph,
    undo_stack: &[UndoDeltaFrame],
    pre_nodes: &BTreeMap<NodeId, Option<PigNode>>,
    pre_dirty: &mut BTreeMap<NodeId, bool>,
    command: &Command,
) -> Result<(), PigError> {
    match command {
        Command::UpsertNode { node } => {
            graph.upsert_node_deferred_tracked(node.clone(), Some(pre_dirty))
        }
        Command::RemoveNode { id } => {
            let _ = graph.remove_node_deferred_tracked(*id, Some(pre_dirty))?;
            Ok(())
        }
        Command::SetPayload { id, payload } => graph.set_payload_deferred(*id, payload.clone()),
        Command::AttachAnchor { id, anchor } => graph.attach_anchor_deferred(*id, anchor.clone()),
        Command::RehostOrphan {
            id,
            anchor_index,
            new_anchor,
        } => graph.rehost_anchor_deferred(*id, *anchor_index, new_anchor.clone()),
        Command::ResolveConstraintConflict { id, resolution } => {
            let Some(existing) = graph.get_mut_internal(*id) else {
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
                    if let Some(prev_frame) = undo_stack.last() {
                        if let Some((_, before, _)) = prev_frame
                            .node_deltas
                            .iter()
                            .find(|(node_id, _, _)| node_id == id)
                        {
                            if let Some(prev_node) = before {
                                graph.upsert_node_deferred_tracked(
                                    prev_node.clone(),
                                    Some(pre_dirty),
                                )
                            } else {
                                let _ = graph.remove_node_deferred_tracked(*id, Some(pre_dirty))?;
                                Ok(())
                            }
                        } else {
                            let pre_batch = pre_nodes
                                .get(id)
                                .map_or_else(|| graph.get(*id), Option::as_ref);
                            if let Some(prev_node) = pre_batch {
                                graph.upsert_node_deferred_tracked(
                                    prev_node.clone(),
                                    Some(pre_dirty),
                                )
                            } else {
                                let _ = graph.remove_node_deferred_tracked(*id, Some(pre_dirty))?;
                                Ok(())
                            }
                        }
                    } else {
                        let pre_batch = pre_nodes
                            .get(id)
                            .map_or_else(|| graph.get(*id), Option::as_ref);
                        if let Some(prev_node) = pre_batch {
                            graph.upsert_node_deferred_tracked(prev_node.clone(), Some(pre_dirty))
                        } else {
                            Err(PigError::NothingToUndo)
                        }
                    }
                }
            }
        }
        Command::SetSharedCoordinates { coords } => graph.set_shared_coords_deferred(*coords),
        Command::SetMaterialOverride { id, spec } => {
            graph.set_material_override_deferred(*id, spec.clone())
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
        | Command::ResolveConstraintConflict { id, .. }
        | Command::SetMaterialOverride { id, .. } => Some(*id),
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

    #[test]
    fn delta_undo_and_dirty_merkle_parity_across_100_multi_node_edits() -> Result<(), PigError> {
        use crate::bim_context::SharedCoordinates;

        let mut bus = CommandBus::new();
        let actor = ActorId::new("scale-tester");

        // Build a 120-node graph: 10 root datums (1..=10), 40 intermediate nodes (11..=50),
        // 40 leaf nodes (51..=90), and 30 independent nodes (91..=120).
        let mut seed_cmds = Vec::with_capacity(120);
        for id in 1..=10_u64 {
            seed_cmds.push(Command::UpsertNode {
                node: sample_box_node(id, vec![], id as f64),
            });
        }
        for id in 11..=50_u64 {
            let parent = ((id - 11) % 10) + 1;
            seed_cmds.push(Command::UpsertNode {
                node: sample_box_node(id, vec![NodeId(parent)], id as f64),
            });
        }
        for id in 51..=90_u64 {
            let parent = ((id - 51) % 40) + 11;
            seed_cmds.push(Command::UpsertNode {
                node: sample_box_node(id, vec![NodeId(parent)], id as f64),
            });
        }
        for id in 91..=120_u64 {
            seed_cmds.push(Command::UpsertNode {
                node: sample_box_node(id, vec![], id as f64),
            });
        }
        let seed_rec = bus.apply_batch(actor.clone(), 1_000, seed_cmds)?;
        assert_eq!(bus.graph().nodes().len(), 120);

        let assert_full_merkle_parity = |g: &crate::graph::PigGraph| -> Result<(), PigError> {
            let mut full = g.clone();
            full.recompute_hashes();
            assert_eq!(g.root_hash(), full.root_hash());
            for (&id, node) in g.nodes() {
                let full_node = full.get(id).ok_or(PigError::NodeNotFound(id))?;
                assert_eq!(node.content_hash, full_node.content_hash);
            }
            Ok(())
        };
        assert_full_merkle_parity(bus.graph())?;

        // Track expected root hashes after seed + 100 multi-node edits.
        let mut expected_roots = vec![seed_rec.post_root_hash];

        for step in 0..100_u64 {
            let ts = 2_000 + step * 10;
            let a = NodeId((step % 10) + 1);
            let b = NodeId(91 + (step % 25));

            let mut cmds = vec![
                Command::SetPayload {
                    id: a,
                    payload: NodePayload::BoxSolid {
                        origin: [step as f64 * 0.1, 0.0, 0.0],
                        size: [3.0 + (step % 7) as f64, 0.25, 3.0],
                    },
                },
                Command::SetPayload {
                    id: b,
                    payload: NodePayload::BoxSolid {
                        origin: [0.0, step as f64 * 0.05, 0.0],
                        size: [2.0 + (step % 5) as f64, 0.2, 2.8],
                    },
                },
            ];

            if step % 10 == 0 {
                cmds.push(Command::AttachAnchor {
                    id: b,
                    anchor: DatumAnchor::LevelDatum {
                        level_id: NodeId(1),
                        elevation_offset_m: step as f64 * 0.01,
                    },
                });
            }
            if step % 20 == 5 {
                let temp_id = NodeId(1_000 + step);
                cmds.push(Command::UpsertNode {
                    node: sample_box_node(temp_id.0, vec![a], 1.5),
                });
            }
            if step % 20 == 15 {
                let prev_temp = NodeId(1_000 + step - 10);
                cmds.push(Command::RemoveNode { id: prev_temp });
            }
            if step % 25 == 0 {
                cmds.push(Command::SetSharedCoordinates {
                    coords: SharedCoordinates {
                        crs_epsg: Some(32632),
                        project_base_point_m: [step as f64, 0.0, 0.0],
                        survey_point_m: [500_000.0, 4_500_000.0, 10.0],
                        true_north_rad: 0.01 * (step as f64),
                    },
                });
            }

            // Periodically inject a failing batch between valid commits to confirm delta rollback
            // leaves the graph and dirty set 100% untouched.
            if step % 30 == 7 {
                let graph_before_fail = bus.graph().clone();
                let fail_batch = vec![
                    Command::SetPayload {
                        id: b,
                        payload: NodePayload::BoxSolid {
                            origin: [99.0, 99.0, 99.0],
                            size: [1.0, 1.0, 1.0],
                        },
                    },
                    Command::UpsertNode {
                        node: sample_box_node(1, vec![NodeId(51)], 1.0),
                    },
                ];
                let res = bus.apply_batch(actor.clone(), ts, fail_batch);
                assert!(matches!(res, Err(PigError::CycleDetected { .. })));
                assert_eq!(bus.graph(), &graph_before_fail);
            }

            let rec = bus.apply_batch(actor.clone(), ts, cmds)?;
            expected_roots.push(rec.post_root_hash);

            // Verify UndoDeltaFrame stores ONLY touched nodes (<= 3), never the full 120+ graph.
            let frame = bus.undo_stack.last().ok_or(PigError::NothingToUndo)?;
            assert!(
                frame.node_deltas.len() <= 3,
                "expected compact delta (<= 3 touched nodes), got {}",
                frame.node_deltas.len()
            );
            assert_eq!(frame.seq, rec.seq);
            assert_eq!(frame.pre_revision.next(), frame.post_revision);
            assert_eq!(frame.post_root_hash, bus.graph().root_hash());

            assert_full_merkle_parity(bus.graph())?;
        }

        assert_eq!(expected_roots.len(), 101);

        // Undo 50 steps -> verify exact bit-for-bit root_hash and node hash parity at every step.
        for idx in (51..=100).rev() {
            let _ = bus.undo()?;
            assert_eq!(bus.graph().root_hash(), expected_roots[idx - 1]);
            assert_full_merkle_parity(bus.graph())?;
        }

        // Redo 25 steps -> verify exact parity.
        for &expected_root in &expected_roots[51..=75] {
            let _ = bus.redo()?;
            assert_eq!(bus.graph().root_hash(), expected_root);
            assert_full_merkle_parity(bus.graph())?;
        }

        // Undo all the way back to seed (index 0).
        for &expected_root in expected_roots[..75].iter().rev() {
            let _ = bus.undo()?;
            assert_eq!(bus.graph().root_hash(), expected_root);
            assert_full_merkle_parity(bus.graph())?;
        }

        // Redo all 100 steps back to tip.
        for &expected_root in &expected_roots[1..=100] {
            let _ = bus.redo()?;
            assert_eq!(bus.graph().root_hash(), expected_root);
            assert_full_merkle_parity(bus.graph())?;
        }

        Ok(())
    }

    #[test]
    fn set_material_override_undo_redo_and_json_roundtrip() -> Result<(), PigError> {
        use crate::material::PbrMaterialSpec;

        let mut bus = CommandBus::new();
        let actor = ActorId::new("material-designer");

        let rec_insert = bus.apply(
            actor.clone(),
            100,
            Command::UpsertNode {
                node: sample_box_node(7, vec![], 5.0),
            },
        )?;
        let hash_base = rec_insert.post_root_hash;
        assert!(bus.graph().material_override(NodeId(7)).is_none());

        let spec = PbrMaterialSpec {
            base_color_rgba: [0.72, 0.35, 0.22, 1.0],
            roughness: 0.42,
            metallic: 0.05,
            normal_strength: 1.25,
            texture_atlas_tag: Some("brick_running_bond".to_owned()),
        };
        let cmd = Command::SetMaterialOverride {
            id: NodeId(7),
            spec: Some(spec.clone()),
        };
        let json = serde_json::to_string(&cmd)?;
        assert!(json.contains("\"op\":\"set_material_override\""));
        let decoded: Command = serde_json::from_str(&json)?;
        assert_eq!(decoded, cmd);

        let rec_set = bus.apply_json(actor.clone(), 200, &json)?;
        let hash_with_override = rec_set.post_root_hash;
        assert_eq!(rec_set.affected_nodes, vec![NodeId(7)]);
        assert_ne!(hash_with_override, hash_base);
        assert_eq!(bus.graph().root_hash(), hash_with_override);
        assert_eq!(bus.graph().material_override(NodeId(7)), Some(&spec));

        // Undo restores exact pre_root_hash and removes override.
        let _ = bus.undo()?;
        assert_eq!(bus.graph().root_hash(), hash_base);
        assert!(bus.graph().material_override(NodeId(7)).is_none());

        // Redo restores exact override and post_root_hash.
        let _ = bus.redo()?;
        assert_eq!(bus.graph().root_hash(), hash_with_override);
        assert_eq!(bus.graph().material_override(NodeId(7)), Some(&spec));

        // Clearing override via None restores base hash parity.
        let rec_clear = bus.apply(
            actor,
            300,
            Command::SetMaterialOverride {
                id: NodeId(7),
                spec: None,
            },
        )?;
        assert_eq!(rec_clear.affected_nodes, vec![NodeId(7)]);
        assert_eq!(bus.graph().root_hash(), hash_base);
        assert!(bus.graph().material_override(NodeId(7)).is_none());

        // Undo clear restores override again.
        let _ = bus.undo()?;
        assert_eq!(bus.graph().root_hash(), hash_with_override);
        assert_eq!(bus.graph().material_override(NodeId(7)), Some(&spec));

        // Canonical -0.0 vs +0.0 produces identical root_hash.
        let neg_zero_spec = PbrMaterialSpec {
            base_color_rgba: [-0.0, 0.5, 0.5, 1.0],
            roughness: -0.0,
            metallic: -0.0,
            normal_strength: -0.0,
            texture_atlas_tag: None,
        };
        let pos_zero_spec = PbrMaterialSpec {
            base_color_rgba: [0.0, 0.5, 0.5, 1.0],
            roughness: 0.0,
            metallic: 0.0,
            normal_strength: 0.0,
            texture_atlas_tag: None,
        };
        let rec_neg = bus.apply(
            ActorId::new("canonical-check"),
            400,
            Command::SetMaterialOverride {
                id: NodeId(7),
                spec: Some(neg_zero_spec),
            },
        )?;
        let rec_pos = bus.apply(
            ActorId::new("canonical-check"),
            500,
            Command::SetMaterialOverride {
                id: NodeId(7),
                spec: Some(pos_zero_spec),
            },
        )?;
        assert_eq!(rec_neg.post_root_hash, rec_pos.post_root_hash);

        Ok(())
    }
}
