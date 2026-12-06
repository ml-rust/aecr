//! Deterministic Merkle-DAG delta export, verification, merge, and conflict detection.

use std::collections::BTreeSet;

use aecr_pig::{Command, CommandBus, CommandRecord, ContentHash, NodeId, PigError};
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

/// Overlapping node conflict detected while merging diverged branches.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ConflictEntry {
    /// Conflicting PIG node identifier modified or invalidated on both branches.
    pub node_id: NodeId,
    /// Content hash of `node_id` on the local branch, or `None` if locally removed/absent.
    pub local_hash: Option<ContentHash>,
    /// Content hash of `node_id` on the remote branch, or `None` if remotely removed/absent.
    pub remote_hash: Option<ContentHash>,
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
        | Command::ResolveConstraintConflict { id, .. } => Some(*id),
        Command::SetSharedCoordinates { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use aecr_pig::{
        ActorId, Command, CommandBus, ContentHash, ElementGuid, NodeId, NodeKind, NodePayload,
        PigNode, Sha256Hasher,
    };

    use super::{DeltaEnvelope, SyncApplyOutcome, apply_delta, export_delta};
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
}
