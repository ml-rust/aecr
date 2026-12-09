//! Deterministic Merkle-DAG delta export, verification, merge, and conflict detection.

use std::collections::BTreeSet;

use aecr_pig::{
    Command, CommandBus, CommandRecord, ContentHash, DatumAnchor, ElementGuid, NodeId, NodeKind,
    NodePayload, PigError, PigGraph,
};
use serde::{Deserialize, Serialize};

use crate::error::SyncError;

/// Portable delta payload spanning transactions from `base_root_hash` to `target_root_hash`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeltaEnvelope {
    /// Merkle root hash from which `records` originate.
    pub base_root_hash: ContentHash,
    /// Expected Merkle root hash after replaying `records` onto `base_root_hash`.
    pub target_root_hash: ContentHash,
    /// Ordered sequence of Command Bus transactions linking `base_root_hash` to `target_root_hash`.
    pub records: Vec<CommandRecord>,
}

impl DeltaEnvelope {
    /// Serializes this delta envelope to a JSON string.
    pub fn to_json(&self) -> Result<String, SyncError> {
        serde_json::to_string(self)
            .map_err(PigError::from)
            .map_err(SyncError::from)
    }

    /// Deserializes a delta envelope from a JSON string.
    pub fn from_json(json: &str) -> Result<Self, SyncError> {
        serde_json::from_str(json)
            .map_err(PigError::from)
            .map_err(SyncError::from)
    }
}

/// Classification of a merge conflict detected between diverged branches.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ConflictKind {
    /// Both branches mutated or removed the same node identifier.
    #[default]
    NodeOverlap,
    /// Post-merge graph violates referential integrity (missing input, dangling anchor, or broken
    /// room boundary).
    ReferentialIntegrity {
        /// Human-readable description of the broken reference.
        detail: String,
        /// Missing or dangling target node identifier, if applicable.
        referenced_id: Option<NodeId>,
    },
}

/// Overlapping node or referential-integrity conflict detected while merging diverged branches.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ConflictEntry {
    /// Conflicting PIG node identifier modified or invalidated on both branches.
    pub node_id: NodeId,
    /// Content hash of `node_id` on the local branch, or `None` if locally removed/absent.
    pub local_hash: Option<ContentHash>,
    /// Content hash of `node_id` on the remote branch, or `None` if remotely removed/absent.
    pub remote_hash: Option<ContentHash>,
    /// Classification distinguishing direct node overlaps from referential-integrity violations.
    #[serde(default)]
    pub kind: ConflictKind,
}

/// Result returned by [`merge_three_way`] after 3-way Merkle merge and referential-integrity check.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MergeResult {
    /// Merged Command Bus containing all non-conflicting transactions.
    pub merged_bus: CommandBus,
    /// Overall merge outcome incorporating both overlap and referential-integrity conflicts.
    pub outcome: SyncApplyOutcome,
    /// Complete conflict list (direct node overlaps and post-merge referential-integrity findings).
    pub conflicts: Vec<ConflictEntry>,
}

impl MergeResult {
    /// Returns `true` when the merge completed with zero overlap or referential-integrity conflicts.
    #[inline]
    pub fn is_clean(&self) -> bool {
        self.conflicts.is_empty()
    }

    /// Returns `true` if any conflict in [`Self::conflicts`] is a [`ConflictKind::ReferentialIntegrity`].
    #[inline]
    pub fn has_referential_integrity_conflicts(&self) -> bool {
        self.conflicts
            .iter()
            .any(|c| matches!(c.kind, ConflictKind::ReferentialIntegrity { .. }))
    }
}

/// Outcome returned by [`apply_delta`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SyncApplyOutcome {
    /// Local graph already matches the remote delta state.
    AlreadyUpToDate,
    /// Local graph matched `base_root_hash` and fast-forwarded cleanly to `new_root_hash`.
    FastForwarded {
        /// Number of remote records replayed.
        applied_records: usize,
        /// Resulting PIG graph Merkle root hash.
        new_root_hash: ContentHash,
    },
    /// Diverged local and remote branches touched disjoint nodes and merged cleanly.
    MergedClean {
        /// Number of non-conflicting remote records merged onto local.
        applied_records: usize,
        /// Resulting PIG graph Merkle root hash.
        new_root_hash: ContentHash,
    },
    /// Diverged branches overlapped on one or more nodes; non-conflicting edits still merged.
    Conflicts {
        /// Conflicting node identifiers with local and remote content hashes.
        conflicts: Vec<ConflictEntry>,
        /// Count of disjoint remote records merged onto the local branch.
        merged_non_conflicting: usize,
    },
}

/// Exports the contiguous active Command Bus delta from `since_root` to the current graph tip.
pub fn export_delta(bus: &CommandBus, since_root: ContentHash) -> Result<DeltaEnvelope, SyncError> {
    let target_root = bus.graph().root_hash();
    if target_root == since_root {
        return Ok(DeltaEnvelope {
            base_root_hash: since_root,
            target_root_hash: target_root,
            records: Vec::new(),
        });
    }

    let mut cursor = target_root;
    let mut records = Vec::new();
    for rec in bus.history().iter().rev() {
        if rec.post_root_hash == cursor {
            records.push(rec.clone());
            cursor = rec.pre_root_hash;
            if cursor == since_root {
                records.reverse();
                return Ok(DeltaEnvelope {
                    base_root_hash: since_root,
                    target_root_hash: target_root,
                    records,
                });
            }
        }
    }

    Err(SyncError::UnknownBaseHash(since_root))
}

/// Verifies hash-chain integrity and applies `envelope` onto `bus` (fast-forward or 2-branch merge).
pub fn apply_delta(
    bus: &mut CommandBus,
    envelope: &DeltaEnvelope,
) -> Result<SyncApplyOutcome, SyncError> {
    verify_envelope_chain(envelope)?;
    let (mut remote_bus, local_records) = rewind_to_ancestor(bus, envelope.base_root_hash)?;

    if envelope.records.is_empty() {
        return Ok(SyncApplyOutcome::AlreadyUpToDate);
    }

    if local_records.is_empty() {
        replay_and_verify(&mut remote_bus, envelope)?;
        let new_root_hash = remote_bus.graph().root_hash();
        *bus = remote_bus;
        return Ok(SyncApplyOutcome::FastForwarded {
            applied_records: envelope.records.len(),
            new_root_hash,
        });
    }

    if bus.graph().root_hash() == envelope.target_root_hash {
        return Ok(SyncApplyOutcome::AlreadyUpToDate);
    }

    replay_and_verify(&mut remote_bus, envelope)?;
    merge_diverged_branches(bus, &remote_bus, &local_records, envelope)
}

fn merge_diverged_branches(
    bus: &mut CommandBus,
    remote_bus: &CommandBus,
    local_records: &[CommandRecord],
    envelope: &DeltaEnvelope,
) -> Result<SyncApplyOutcome, SyncError> {
    let local_affected = collect_affected_nodes(local_records);
    let remote_affected = collect_affected_nodes(&envelope.records);
    let overlap_nodes: Vec<NodeId> = local_affected
        .intersection(&remote_affected)
        .copied()
        .collect();

    let mut blocked_nodes = local_affected;
    let mut non_conflicting: Vec<&CommandRecord> = Vec::new();
    for rec in &envelope.records {
        if record_touches_any(rec, &blocked_nodes) {
            extend_record_affected_nodes(rec, &mut blocked_nodes);
        } else {
            non_conflicting.push(rec);
        }
    }

    non_conflicting.sort_by(|a, b| {
        a.timestamp_utc_ns
            .cmp(&b.timestamp_utc_ns)
            .then_with(|| a.actor.cmp(&b.actor))
            .then_with(|| a.seq.cmp(&b.seq))
    });

    let mut merged_bus = bus.clone();
    let mut merged_count = 0_usize;
    for rec in non_conflicting {
        let _ = merged_bus.apply_batch(
            rec.actor.clone(),
            rec.timestamp_utc_ns,
            rec.commands.clone(),
        )?;
        merged_count += 1;
    }

    let conflicts: Vec<ConflictEntry> = overlap_nodes
        .into_iter()
        .map(|node_id| ConflictEntry {
            node_id,
            local_hash: bus.graph().get(node_id).map(|n| n.content_hash),
            remote_hash: remote_bus.graph().get(node_id).map(|n| n.content_hash),
            kind: ConflictKind::NodeOverlap,
        })
        .collect();

    *bus = merged_bus;

    if conflicts.is_empty() {
        Ok(SyncApplyOutcome::MergedClean {
            applied_records: merged_count,
            new_root_hash: bus.graph().root_hash(),
        })
    } else {
        Ok(SyncApplyOutcome::Conflicts {
            conflicts,
            merged_non_conflicting: merged_count,
        })
    }
}

/// Checks every node in `graph` for missing `inputs`, dangling [`DatumAnchor`] references, and
/// broken [`NodeKind::Space`] room boundaries.
pub fn verify_referential_integrity(graph: &PigGraph) -> Vec<ConflictEntry> {
    let mut live_guids: Option<BTreeSet<&ElementGuid>> = None;
    let mut violations = Vec::new();

    for (&node_id, node) in graph.nodes() {
        let mut reported_refs: BTreeSet<NodeId> = BTreeSet::new();

        for &input_id in &node.inputs {
            record_missing_ref(
                graph,
                node_id,
                node.content_hash,
                input_id,
                || format!("node {node_id} references missing input {input_id}"),
                &mut reported_refs,
                &mut violations,
            );
        }

        for anchor in &node.anchors {
            check_anchor_references(
                graph,
                &mut live_guids,
                node_id,
                node.content_hash,
                anchor,
                &mut reported_refs,
                &mut violations,
            );
        }

        if let NodePayload::Placement {
            parent: Some(parent_id),
            ..
        } = node.payload
        {
            record_missing_ref(
                graph,
                node_id,
                node.content_hash,
                parent_id,
                || format!("placement node {node_id} references missing parent {parent_id}"),
                &mut reported_refs,
                &mut violations,
            );
        }

        if node.kind == NodeKind::Space {
            check_space_boundaries(
                graph,
                node_id,
                node.content_hash,
                &node.payload,
                &mut reported_refs,
                &mut violations,
            );
        }
    }

    violations
}

fn record_missing_ref(
    graph: &PigGraph,
    node_id: NodeId,
    content_hash: ContentHash,
    target_id: NodeId,
    detail: impl FnOnce() -> String,
    reported_refs: &mut BTreeSet<NodeId>,
    violations: &mut Vec<ConflictEntry>,
) {
    if graph.get(target_id).is_none() && reported_refs.insert(target_id) {
        violations.push(ConflictEntry {
            node_id,
            local_hash: Some(content_hash),
            remote_hash: None,
            kind: ConflictKind::ReferentialIntegrity {
                detail: detail(),
                referenced_id: Some(target_id),
            },
        });
    }
}

fn check_anchor_references<'a>(
    graph: &'a PigGraph,
    live_guids: &mut Option<BTreeSet<&'a ElementGuid>>,
    node_id: NodeId,
    content_hash: ContentHash,
    anchor: &DatumAnchor,
    reported_refs: &mut BTreeSet<NodeId>,
    violations: &mut Vec<ConflictEntry>,
) {
    match anchor {
        DatumAnchor::GridLine { grid_id, .. } => {
            record_missing_ref(
                graph,
                node_id,
                content_hash,
                *grid_id,
                || format!("node {node_id} GridLine anchor references missing grid {grid_id}"),
                reported_refs,
                violations,
            );
        }
        DatumAnchor::GridIntersection {
            grid_u,
            grid_v,
            level,
        } => {
            for (label, target) in [("grid_u", *grid_u), ("grid_v", *grid_v), ("level", *level)] {
                record_missing_ref(
                    graph,
                    node_id,
                    content_hash,
                    target,
                    || {
                        format!(
                            "node {node_id} GridIntersection anchor references missing {label} {target}"
                        )
                    },
                    reported_refs,
                    violations,
                );
            }
        }
        DatumAnchor::LevelDatum { level_id, .. } => {
            record_missing_ref(
                graph,
                node_id,
                content_hash,
                *level_id,
                || format!("node {node_id} LevelDatum anchor references missing level {level_id}"),
                reported_refs,
                violations,
            );
        }
        DatumAnchor::CenterlineParam { host_id, .. } => {
            record_missing_ref(
                graph,
                node_id,
                content_hash,
                *host_id,
                || {
                    format!(
                        "node {node_id} CenterlineParam anchor references missing host {host_id}"
                    )
                },
                reported_refs,
                violations,
            );
        }
        DatumAnchor::FaceAnchor { host_id, .. } => {
            record_missing_ref(
                graph,
                node_id,
                content_hash,
                *host_id,
                || format!("node {node_id} FaceAnchor references missing host {host_id}"),
                reported_refs,
                violations,
            );
        }
        DatumAnchor::OpeningAnchor { opening_guid } => {
            let guids =
                live_guids.get_or_insert_with(|| graph.nodes().values().map(|n| &n.guid).collect());
            if !guids.contains(&opening_guid) {
                violations.push(ConflictEntry {
                    node_id,
                    local_hash: Some(content_hash),
                    remote_hash: None,
                    kind: ConflictKind::ReferentialIntegrity {
                        detail: format!(
                            "node {node_id} OpeningAnchor references missing opening GUID"
                        ),
                        referenced_id: None,
                    },
                });
            }
        }
    }
}

fn check_space_boundaries(
    graph: &PigGraph,
    node_id: NodeId,
    content_hash: ContentHash,
    payload: &NodePayload,
    reported_refs: &mut BTreeSet<NodeId>,
    violations: &mut Vec<ConflictEntry>,
) {
    let NodePayload::CustomJson(serde_json::Value::Object(map)) = payload else {
        return;
    };
    if let Some(level_raw) = map.get("level_id").and_then(serde_json::Value::as_u64) {
        let level_id = NodeId::new(level_raw);
        record_missing_ref(
            graph,
            node_id,
            content_hash,
            level_id,
            || format!("space {node_id} references missing level {level_id}"),
            reported_refs,
            violations,
        );
    }
    if let Some(arr) = map
        .get("bounding_wall_ids")
        .and_then(serde_json::Value::as_array)
    {
        for item in arr {
            if let Some(raw_id) = item.as_u64() {
                let wall_id = NodeId::new(raw_id);
                record_missing_ref(
                    graph,
                    node_id,
                    content_hash,
                    wall_id,
                    || format!("space {node_id} room boundary references missing wall {wall_id}"),
                    reported_refs,
                    violations,
                );
            }
        }
    }
}

/// Runs a 3-way Merkle merge of `local_bus` and `remote_bus` against common ancestor `base_bus`,
/// followed by a post-merge [`verify_referential_integrity`] pass that promotes dangling-host
/// mutations to [`ConflictKind::ReferentialIntegrity`].
pub fn merge_three_way(
    base_bus: &CommandBus,
    local_bus: &CommandBus,
    remote_bus: &CommandBus,
) -> Result<MergeResult, SyncError> {
    let base_root = base_bus.graph().root_hash();
    if !has_ancestor_root(local_bus, base_root) {
        return Err(SyncError::UnknownBaseHash(base_root));
    }
    let remote_envelope = export_delta(remote_bus, base_root)?;

    let mut merged_bus = local_bus.clone();
    let raw_outcome = apply_delta(&mut merged_bus, &remote_envelope)?;

    let mut conflicts = match &raw_outcome {
        SyncApplyOutcome::Conflicts { conflicts, .. } => conflicts.clone(),
        SyncApplyOutcome::AlreadyUpToDate
        | SyncApplyOutcome::FastForwarded { .. }
        | SyncApplyOutcome::MergedClean { .. } => Vec::new(),
    };

    let mut ri_conflicts = verify_referential_integrity(merged_bus.graph());
    for entry in &mut ri_conflicts {
        entry.local_hash = local_bus.graph().get(entry.node_id).map(|n| n.content_hash);
        entry.remote_hash = remote_bus
            .graph()
            .get(entry.node_id)
            .map(|n| n.content_hash);
    }

    if !ri_conflicts.is_empty() {
        let ri_nodes: BTreeSet<NodeId> = ri_conflicts.iter().map(|c| c.node_id).collect();
        conflicts.retain(|c| {
            !(matches!(c.kind, ConflictKind::NodeOverlap) && ri_nodes.contains(&c.node_id))
        });
        conflicts.extend(ri_conflicts);
    }

    let outcome = if conflicts.is_empty() {
        raw_outcome
    } else {
        let merged_non_conflicting = match raw_outcome {
            SyncApplyOutcome::FastForwarded {
                applied_records, ..
            }
            | SyncApplyOutcome::MergedClean {
                applied_records, ..
            } => applied_records,
            SyncApplyOutcome::Conflicts {
                merged_non_conflicting,
                ..
            } => merged_non_conflicting,
            SyncApplyOutcome::AlreadyUpToDate => 0,
        };
        SyncApplyOutcome::Conflicts {
            conflicts: conflicts.clone(),
            merged_non_conflicting,
        }
    };

    Ok(MergeResult {
        merged_bus,
        outcome,
        conflicts,
    })
}

fn has_ancestor_root(bus: &CommandBus, since_root: ContentHash) -> bool {
    let mut cursor = bus.graph().root_hash();
    if cursor == since_root {
        return true;
    }
    for rec in bus.history().iter().rev() {
        if rec.post_root_hash == cursor {
            cursor = rec.pre_root_hash;
            if cursor == since_root {
                return true;
            }
        }
    }
    false
}

fn verify_envelope_chain(envelope: &DeltaEnvelope) -> Result<(), SyncError> {
    if envelope.records.is_empty() {
        if envelope.base_root_hash != envelope.target_root_hash {
            return Err(SyncError::HashMismatch {
                expected: envelope.target_root_hash,
                actual: envelope.base_root_hash,
            });
        }
        return Ok(());
    }

    let mut expected_prev = envelope.base_root_hash;
    for rec in &envelope.records {
        if rec.pre_root_hash != expected_prev {
            return Err(SyncError::HashMismatch {
                expected: expected_prev,
                actual: rec.pre_root_hash,
            });
        }
        expected_prev = rec.post_root_hash;
    }

    if expected_prev != envelope.target_root_hash {
        return Err(SyncError::HashMismatch {
            expected: envelope.target_root_hash,
            actual: expected_prev,
        });
    }
    Ok(())
}

fn rewind_to_ancestor(
    bus: &CommandBus,
    base_root: ContentHash,
) -> Result<(CommandBus, Vec<CommandRecord>), SyncError> {
    let mut ancestor_bus = bus.clone();
    let mut local_records = Vec::new();
    while ancestor_bus.graph().root_hash() != base_root {
        match ancestor_bus.undo() {
            Ok(rec) => local_records.push(rec),
            Err(PigError::NothingToUndo) => return Err(SyncError::UnknownBaseHash(base_root)),
            Err(err) => return Err(SyncError::Pig(err)),
        }
    }
    local_records.reverse();
    Ok((ancestor_bus, local_records))
}

fn replay_and_verify(bus: &mut CommandBus, envelope: &DeltaEnvelope) -> Result<(), SyncError> {
    for rec in &envelope.records {
        let applied = bus.apply_batch(
            rec.actor.clone(),
            rec.timestamp_utc_ns,
            rec.commands.clone(),
        )?;
        if applied.post_root_hash != rec.post_root_hash {
            return Err(SyncError::HashMismatch {
                expected: rec.post_root_hash,
                actual: applied.post_root_hash,
            });
        }
    }
    let actual_target = bus.graph().root_hash();
    if actual_target != envelope.target_root_hash {
        return Err(SyncError::HashMismatch {
            expected: envelope.target_root_hash,
            actual: actual_target,
        });
    }
    Ok(())
}

pub(crate) fn collect_affected_nodes(records: &[CommandRecord]) -> BTreeSet<NodeId> {
    let mut nodes = BTreeSet::new();
    for rec in records {
        extend_record_affected_nodes(rec, &mut nodes);
    }
    nodes
}

fn extend_record_affected_nodes(rec: &CommandRecord, out: &mut BTreeSet<NodeId>) {
    out.extend(rec.affected_nodes.iter().copied());
    for cmd in &rec.commands {
        if let Some(id) = command_target_id(cmd) {
            out.insert(id);
        }
    }
}

fn record_touches_any(rec: &CommandRecord, blocked: &BTreeSet<NodeId>) -> bool {
    rec.affected_nodes.iter().any(|id| blocked.contains(id))
        || rec
            .commands
            .iter()
            .filter_map(command_target_id)
            .any(|id| blocked.contains(&id))
}

const fn command_target_id(cmd: &Command) -> Option<NodeId> {
    match cmd {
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
    use aecr_pig::{
        ActorId, Command, CommandBus, ContentHash, DatumAnchor, ElementGuid, NodeId, NodeKind,
        NodePayload, PigNode, Sha256Hasher,
    };

    use super::{
        ConflictKind, DeltaEnvelope, SyncApplyOutcome, apply_delta, export_delta, merge_three_way,
        verify_referential_integrity,
    };
    use crate::error::SyncError;

    fn sample_box(id: u64, inputs: Vec<NodeId>, width: f64) -> PigNode {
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

    fn seeded_common_ancestor() -> Result<(CommandBus, ContentHash), SyncError> {
        let mut bus = CommandBus::new();
        let lead = ActorId::new("lead");
        let _ = bus.apply_batch(
            lead,
            100,
            vec![
                Command::UpsertNode {
                    node: sample_box(1, vec![], 3.0),
                },
                Command::UpsertNode {
                    node: sample_box(2, vec![], 4.0),
                },
            ],
        )?;
        let root = bus.graph().root_hash();
        Ok((bus, root))
    }

    #[test]
    fn fast_forward_and_already_up_to_date_exact_root_hash_parity() -> Result<(), SyncError> {
        let (mut remote, base_root) = seeded_common_ancestor()?;
        let mut local = remote.clone();
        let alice = ActorId::new("alice");

        let _ = remote.apply(
            alice.clone(),
            200,
            Command::SetPayload {
                id: NodeId(1),
                payload: NodePayload::BoxSolid {
                    origin: [0.0, 0.0, 0.0],
                    size: [5.0, 0.25, 3.0],
                },
            },
        )?;
        let _ = remote.apply(
            alice,
            300,
            Command::UpsertNode {
                node: sample_box(3, vec![NodeId(1)], 2.0),
            },
        )?;

        let envelope = export_delta(&remote, base_root)?;
        let encoded = envelope.to_json()?;
        let decoded = DeltaEnvelope::from_json(&encoded)?;
        assert_eq!(decoded, envelope);

        let outcome = apply_delta(&mut local, &decoded)?;
        assert_eq!(
            outcome,
            SyncApplyOutcome::FastForwarded {
                applied_records: 2,
                new_root_hash: remote.graph().root_hash(),
            }
        );
        assert_eq!(local.graph().root_hash(), remote.graph().root_hash());

        // Re-applying the same envelope reports AlreadyUpToDate without mutation.
        let replay = apply_delta(&mut local, &decoded)?;
        assert_eq!(replay, SyncApplyOutcome::AlreadyUpToDate);
        assert_eq!(local.graph().root_hash(), remote.graph().root_hash());
        Ok(())
    }

    #[test]
    fn clean_non_overlapping_two_branch_merge_converges_symmetrically() -> Result<(), SyncError> {
        let (base_bus, base_root) = seeded_common_ancestor()?;
        let mut branch_a = base_bus.clone();
        let mut branch_b = base_bus;

        let alice = ActorId::new("alice");
        let bob = ActorId::new("bob");

        // Branch A edits NodeId(1); Branch B edits NodeId(2) and adds NodeId(3).
        let _ = branch_a.apply(
            alice,
            250,
            Command::SetPayload {
                id: NodeId(1),
                payload: NodePayload::BoxSolid {
                    origin: [0.0, 0.0, 0.0],
                    size: [6.0, 0.2, 3.0],
                },
            },
        )?;
        let _ = branch_b.apply(
            bob.clone(),
            200,
            Command::SetPayload {
                id: NodeId(2),
                payload: NodePayload::BoxSolid {
                    origin: [1.0, 0.0, 0.0],
                    size: [4.5, 0.2, 3.0],
                },
            },
        )?;
        let _ = branch_b.apply(
            bob,
            300,
            Command::UpsertNode {
                node: sample_box(3, vec![], 1.5),
            },
        )?;

        let delta_a = export_delta(&branch_a, base_root)?;
        let delta_b = export_delta(&branch_b, base_root)?;

        let out_a = apply_delta(&mut branch_a, &delta_b)?;
        let out_b = apply_delta(&mut branch_b, &delta_a)?;

        let (merged_a, merged_b) = match (out_a, out_b) {
            (
                SyncApplyOutcome::MergedClean {
                    applied_records: count_a,
                    new_root_hash: hash_a,
                },
                SyncApplyOutcome::MergedClean {
                    applied_records: count_b,
                    new_root_hash: hash_b,
                },
            ) => {
                assert_eq!(count_a, 2);
                assert_eq!(count_b, 1);
                (hash_a, hash_b)
            }
            _ => {
                return Err(SyncError::UnknownBaseHash(base_root));
            }
        };

        assert_eq!(merged_a, merged_b);
        assert_eq!(branch_a.graph().root_hash(), branch_b.graph().root_hash());
        assert!(branch_a.graph().get(NodeId(3)).is_some());
        Ok(())
    }

    #[test]
    fn overlapping_node_conflict_detected_while_merging_disjoint_records() -> Result<(), SyncError>
    {
        let (base_bus, base_root) = seeded_common_ancestor()?;
        let mut local = base_bus.clone();
        let mut remote = base_bus;

        let alice = ActorId::new("alice");
        let bob = ActorId::new("bob");

        // Both branches mutate NodeId(1); remote also adds disjoint NodeId(4).
        let _ = local.apply(
            alice,
            200,
            Command::SetPayload {
                id: NodeId(1),
                payload: NodePayload::BoxSolid {
                    origin: [0.0, 0.0, 0.0],
                    size: [7.0, 0.2, 3.0],
                },
            },
        )?;
        let expected_local_node1_hash = local.graph().get(NodeId(1)).map(|n| n.content_hash);

        let _ = remote.apply(
            bob.clone(),
            210,
            Command::SetPayload {
                id: NodeId(1),
                payload: NodePayload::BoxSolid {
                    origin: [0.0, 0.0, 0.0],
                    size: [8.0, 0.2, 3.0],
                },
            },
        )?;
        let _ = remote.apply(
            bob,
            220,
            Command::UpsertNode {
                node: sample_box(4, vec![], 2.5),
            },
        )?;
        let expected_remote_node1_hash = remote.graph().get(NodeId(1)).map(|n| n.content_hash);

        let delta = export_delta(&remote, base_root)?;
        let outcome = apply_delta(&mut local, &delta)?;

        match outcome {
            SyncApplyOutcome::Conflicts {
                conflicts,
                merged_non_conflicting,
            } => {
                assert_eq!(merged_non_conflicting, 1);
                assert_eq!(conflicts.len(), 1);
                assert_eq!(conflicts.first().map(|c| c.node_id), Some(NodeId(1)));
                assert_eq!(
                    conflicts.first().and_then(|c| c.local_hash),
                    expected_local_node1_hash
                );
                assert_eq!(
                    conflicts.first().and_then(|c| c.remote_hash),
                    expected_remote_node1_hash
                );
                // Local NodeId(1) is preserved while disjoint NodeId(4) merged cleanly.
                assert_eq!(
                    local.graph().get(NodeId(1)).map(|n| n.content_hash),
                    expected_local_node1_hash
                );
                assert!(local.graph().get(NodeId(4)).is_some());
            }
            _ => {
                return Err(SyncError::UnknownBaseHash(base_root));
            }
        }
        Ok(())
    }

    #[test]
    fn rejects_unknown_base_hash_and_corrupted_hash_chains() -> Result<(), SyncError> {
        let (mut bus, base_root) = seeded_common_ancestor()?;
        let bogus = Sha256Hasher::digest(b"nonexistent-root");
        assert!(matches!(
            export_delta(&bus, bogus),
            Err(SyncError::UnknownBaseHash(hash)) if hash == bogus
        ));

        let mut remote = bus.clone();
        let _ = remote.apply(
            ActorId::new("carol"),
            500,
            Command::UpsertNode {
                node: sample_box(9, vec![], 1.0),
            },
        )?;
        let mut bad_envelope = export_delta(&remote, base_root)?;
        bad_envelope.target_root_hash = bogus;

        assert!(matches!(
            apply_delta(&mut bus, &bad_envelope),
            Err(SyncError::HashMismatch { .. })
        ));
        Ok(())
    }

    #[test]
    fn deterministic_ordering_and_delete_vs_modify_conflict() -> Result<(), SyncError> {
        let (base_bus, base_root) = seeded_common_ancestor()?;
        let mut local = base_bus.clone();
        let mut remote = base_bus;

        // Local modifies NodeId(1).
        let _ = local.apply(
            ActorId::new("alice"),
            200,
            Command::SetPayload {
                id: NodeId(1),
                payload: NodePayload::BoxSolid {
                    origin: [0.0, 0.0, 0.0],
                    size: [9.0, 0.2, 3.0],
                },
            },
        )?;
        let expected_local_hash = local.graph().get(NodeId(1)).map(|n| n.content_hash);

        // Remote removes NodeId(1) and creates two disjoint nodes with out-of-order timestamps.
        let _ = remote.apply(
            ActorId::new("bob"),
            300,
            Command::RemoveNode { id: NodeId(1) },
        )?;
        let _ = remote.apply(
            ActorId::new("zoe"),
            500,
            Command::UpsertNode {
                node: sample_box(10, vec![], 1.0),
            },
        )?;
        let _ = remote.apply(
            ActorId::new("amy"),
            400,
            Command::UpsertNode {
                node: sample_box(11, vec![], 1.5),
            },
        )?;

        let delta = export_delta(&remote, base_root)?;
        let local_history_before = local.history().len();
        let outcome = apply_delta(&mut local, &delta)?;

        match outcome {
            SyncApplyOutcome::Conflicts {
                conflicts,
                merged_non_conflicting,
            } => {
                assert_eq!(merged_non_conflicting, 2);
                assert_eq!(conflicts.len(), 1);
                assert_eq!(conflicts.first().map(|c| c.node_id), Some(NodeId(1)));
                assert_eq!(
                    conflicts.first().and_then(|c| c.local_hash),
                    expected_local_hash
                );
                assert_eq!(conflicts.first().and_then(|c| c.remote_hash), None);
            }
            _ => {
                return Err(SyncError::UnknownBaseHash(base_root));
            }
        }

        // Merged non-conflicting records must be ordered by (timestamp_utc_ns, actor, seq).
        assert_eq!(local.history().len(), local_history_before + 2);
        assert_eq!(
            local
                .history()
                .get(local_history_before)
                .map(|r| r.timestamp_utc_ns),
            Some(400)
        );
        assert_eq!(
            local
                .history()
                .get(local_history_before + 1)
                .map(|r| r.timestamp_utc_ns),
            Some(500)
        );
        Ok(())
    }

    #[test]
    fn three_way_merge_flags_referential_integrity_when_host_wall_deleted_vs_opening_moved()
    -> Result<(), SyncError> {
        let mut base = CommandBus::new();
        let lead = ActorId::new("lead");
        let wall_id = NodeId(100);
        let window_id = NodeId(101);
        let space_id = NodeId(102);

        let wall = sample_box(wall_id.0, vec![], 6.0);
        let window = PigNode {
            id: window_id,
            guid: ElementGuid::from_seed(b"window-101"),
            name: "Window-101".to_owned(),
            kind: NodeKind::Opening,
            inputs: vec![wall_id],
            anchors: vec![DatumAnchor::CenterlineParam {
                host_id: wall_id,
                t: 0.4,
                lateral_offset_m: 0.0,
            }],
            payload: NodePayload::BoxSolid {
                origin: [2.0, 0.0, 1.0],
                size: [1.2, 0.25, 1.4],
            },
            content_hash: ContentHash::ZERO,
        };
        let space = PigNode {
            id: space_id,
            guid: ElementGuid::from_seed(b"space-102"),
            name: "Room-102".to_owned(),
            kind: NodeKind::Space,
            inputs: vec![],
            anchors: vec![],
            payload: NodePayload::CustomJson(serde_json::json!({
                "bounding_wall_ids": [wall_id.0]
            })),
            content_hash: ContentHash::ZERO,
        };

        let _ = base.apply_batch(
            lead,
            100,
            vec![
                Command::UpsertNode { node: wall },
                Command::UpsertNode { node: window },
                Command::UpsertNode { node: space },
            ],
        )?;

        assert!(verify_referential_integrity(base.graph()).is_empty());

        let mut branch_a = base.clone();
        let mut branch_b = base.clone();

        // Branch A deletes the host wall.
        let _ = branch_a.apply(
            ActorId::new("alice"),
            200,
            Command::RemoveNode { id: wall_id },
        )?;

        // Branch B moves the hosted window along the wall.
        let _ = branch_b.apply(
            ActorId::new("bob"),
            250,
            Command::SetPayload {
                id: window_id,
                payload: NodePayload::BoxSolid {
                    origin: [3.0, 0.0, 1.0],
                    size: [1.2, 0.25, 1.4],
                },
            },
        )?;

        let merged = merge_three_way(&base, &branch_a, &branch_b)?;
        assert!(!merged.is_clean());
        assert!(merged.has_referential_integrity_conflicts());
        assert!(matches!(merged.outcome, SyncApplyOutcome::Conflicts { .. }));

        let window_ri = merged.conflicts.iter().any(|c| {
            c.node_id == window_id
                && matches!(
                    &c.kind,
                    ConflictKind::ReferentialIntegrity {
                        referenced_id: Some(ref_id),
                        ..
                    } if *ref_id == wall_id
                )
        });
        assert!(window_ri);

        let space_ri = merged.conflicts.iter().any(|c| {
            c.node_id == space_id
                && matches!(
                    &c.kind,
                    ConflictKind::ReferentialIntegrity {
                        referenced_id: Some(ref_id),
                        ..
                    } if *ref_id == wall_id
                )
        });
        assert!(space_ri);
        Ok(())
    }
}
