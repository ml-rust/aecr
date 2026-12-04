//! Persistent `.aecr` JSON project container and deterministic `CommandBus` replay.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use aecr_codes::JurisdictionTrack;
use aecr_cost::MalaysianState;
use aecr_pig::{
    CommandBus, CommandRecord, ContentHash, NodeId, PigError, PigGraph, PigNode, PigSnapshot,
    RevisionId, VerificationRecord,
};
use aecr_sync::{ContainerId, ContainerMetadata};
use serde::{Deserialize, Serialize};

use crate::error::CliError;

/// Serialized `.aecr` project file combining CDE metadata, PIG state, history, and checks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectFile {
    /// Human-readable project display name.
    pub name: String,
    /// Active Malaysian state or Federal Territory for JKR / MyCESMM2 cost scaling.
    pub state: MalaysianState,
    /// Governing Malaysian statutory building-law track.
    pub jurisdiction: JurisdictionTrack,
    /// ISO 19650 Common Data Environment container metadata.
    pub container: ContainerMetadata,
    /// Latest Parametric Intent Graph snapshot.
    pub snapshot: PigSnapshot,
    /// Append-only Command Bus transaction history.
    pub history: Vec<CommandRecord>,
    /// Verification status records tracked for this project.
    pub verifications: Vec<VerificationRecord>,
}

impl ProjectFile {
    /// Initializes an empty WIP `.aecr` project with validated ISO 19650 container metadata.
    pub fn new_default(
        name: impl Into<String>,
        container_id: ContainerId,
        state: MalaysianState,
        jurisdiction: JurisdictionTrack,
    ) -> Self {
        let snapshot = PigGraph::new().snapshot();
        let container =
            ContainerMetadata::new_wip(container_id, "P01.01", RevisionId::ZERO, ContentHash::ZERO);
        Self {
            name: name.into(),
            state,
            jurisdiction,
            container,
            snapshot,
            history: Vec::new(),
            verifications: Vec::new(),
        }
    }

    /// Loads and validates a `.aecr` project JSON file from disk.
    pub fn load(path: &Path) -> Result<Self, CliError> {
        let raw = std::fs::read_to_string(path)?;
        Self::from_json_str(&raw)
    }

    /// Parses and validates a `.aecr` project from JSON text.
    pub fn from_json_str(raw: &str) -> Result<Self, CliError> {
        let project: Self = serde_json::from_str(raw)?;
        project.container.id.validate()?;
        project.container.validate_state_suitability()?;
        Ok(project)
    }

    /// Serializes this `.aecr` project to pretty-printed JSON at `path`.
    pub fn save(&self, path: &Path) -> Result<(), CliError> {
        ensure_parent_dir(path)?;
        let mut json = serde_json::to_string_pretty(self)?;
        json.push('\n');
        std::fs::write(path, json)?;
        Ok(())
    }

    /// Reconstructs a deterministic [`CommandBus`] from `history` (or `snapshot` if history is empty).
    pub fn to_command_bus(&self) -> Result<CommandBus, CliError> {
        if self.history.is_empty() {
            if self.snapshot.nodes.is_empty() {
                return Ok(CommandBus::new());
            }
            let graph = graph_from_snapshot_nodes(&self.snapshot.nodes)?;
            if graph.root_hash() != self.snapshot.root_hash {
                return Err(CliError::Pig(PigError::InvalidParameter(format!(
                    "snapshot root hash {} does not match recomputed hash {}",
                    self.snapshot.root_hash,
                    graph.root_hash()
                ))));
            }
            return Ok(CommandBus::with_graph(graph));
        }

        let mut bus = CommandBus::new();
        for record in &self.history {
            let applied = bus.apply_batch(
                record.actor.clone(),
                record.timestamp_utc_ns,
                record.commands.clone(),
            )?;
            if applied.seq != record.seq || applied.post_root_hash != record.post_root_hash {
                return Err(CliError::Pig(PigError::InvalidParameter(format!(
                    "history replay mismatch at seq {}: expected hash {}, got {}",
                    record.seq, record.post_root_hash, applied.post_root_hash
                ))));
            }
        }
        if bus.graph().root_hash() != self.snapshot.root_hash {
            return Err(CliError::Pig(PigError::InvalidParameter(format!(
                "replayed root hash {} does not match snapshot root hash {}",
                bus.graph().root_hash(),
                self.snapshot.root_hash
            ))));
        }
        Ok(bus)
    }

    /// Updates `snapshot`, `history`, and container revision/hash fields from `bus`.
    pub fn sync_from_bus(&mut self, bus: &CommandBus) {
        let snap = bus.snapshot();
        self.container.graph_revision = snap.revision;
        self.container.root_hash = snap.root_hash;
        self.snapshot = snap;
        self.history = bus.history().to_vec();
    }
}

pub(crate) fn ensure_parent_dir(path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    Ok(())
}

fn graph_from_snapshot_nodes(nodes: &BTreeMap<NodeId, PigNode>) -> Result<PigGraph, PigError> {
    let mut graph = PigGraph::new();
    let order = topo_order_snapshot(nodes)?;
    for id in order {
        if let Some(node) = nodes.get(&id) {
            graph.upsert_node(node.clone())?;
        }
    }
    Ok(graph)
}

fn topo_order_snapshot(nodes: &BTreeMap<NodeId, PigNode>) -> Result<Vec<NodeId>, PigError> {
    let mut in_degree: BTreeMap<NodeId, usize> = BTreeMap::new();
    let mut adj: BTreeMap<NodeId, Vec<NodeId>> = BTreeMap::new();

    for &id in nodes.keys() {
        in_degree.insert(id, 0);
    }

    for (&id, node) in nodes {
        let mut unique_deps = BTreeSet::new();
        for &dep in &node.inputs {
            if nodes.contains_key(&dep) {
                unique_deps.insert(dep);
            }
        }
        if let Some(deg) = in_degree.get_mut(&id) {
            *deg = unique_deps.len();
        }
        for dep in unique_deps {
            adj.entry(dep).or_default().push(id);
        }
    }

    let mut ready = BTreeSet::new();
    for (&id, &deg) in &in_degree {
        if deg == 0 {
            ready.insert(id);
        }
    }

    let mut order = Vec::with_capacity(nodes.len());
    while let Some(cur) = ready.pop_first() {
        order.push(cur);
        if let Some(children) = adj.get(&cur) {
            for &child in children {
                if let Some(deg) = in_degree.get_mut(&child) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        ready.insert(child);
                    }
                }
            }
        }
    }

    if order.len() != nodes.len() {
        let stuck = in_degree
            .iter()
            .find(|&(_, &deg)| deg > 0)
            .map_or(NodeId(0), |(&id, _)| id);
        return Err(PigError::CycleDetected {
            from: stuck,
            to: stuck,
        });
    }

    Ok(order)
}

#[cfg(test)]
mod tests {
    use aecr_codes::JurisdictionTrack;
    use aecr_cost::MalaysianState;
    use aecr_pig::{
        ActorId, Command, ContentHash, ElementGuid, NodeId, NodeKind, NodePayload, PigNode,
        RevisionId,
    };
    use aecr_sync::ContainerId;

    use super::ProjectFile;
    use crate::error::CliError;

    #[test]
    fn project_file_replays_history_and_roundtrips_json() -> Result<(), CliError> {
        let container_id = ContainerId::parse("PRJ1-ARC-ZZ-01-M3-A-0001")?;
        let mut project = ProjectFile::new_default(
            "Project Replay",
            container_id,
            MalaysianState::Selangor,
            JurisdictionTrack::PeninsularUbbl,
        );
        let mut bus = project.to_command_bus()?;
        assert_eq!(bus.graph().revision(), RevisionId::ZERO);

        let _ = bus.apply(
            ActorId::new("tester"),
            42,
            Command::UpsertNode {
                node: PigNode {
                    id: NodeId(1),
                    guid: ElementGuid::from_seed(b"box-1"),
                    name: "slab-1".to_owned(),
                    kind: NodeKind::SolidFeature,
                    inputs: Vec::new(),
                    anchors: Vec::new(),
                    payload: NodePayload::BoxSolid {
                        origin: [0.0, 0.0, 0.0],
                        size: [4.0, 3.0, 0.2],
                    },
                    content_hash: ContentHash::ZERO,
                },
            },
        )?;
        project.sync_from_bus(&bus);
        assert_eq!(project.snapshot.revision, RevisionId(1));
        assert_eq!(project.history.len(), 1);

        let json = serde_json::to_string_pretty(&project)?;
        let decoded: ProjectFile = serde_json::from_str(&json)?;
        let replayed = decoded.to_command_bus()?;
        assert_eq!(replayed.graph().root_hash(), project.snapshot.root_hash);
        assert_eq!(replayed.history().len(), 1);
        Ok(())
    }
}
