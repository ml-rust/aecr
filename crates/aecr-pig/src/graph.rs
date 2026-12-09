//! Parametric Intent Graph (PIG): typed DAG, cycle checks, dirty tracking, and SHA-256 hashing.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde::{Deserialize, Serialize};

use crate::bim_context::{
    DesignOption, NodeBimMeta, PhaseDefinition, PhaseGraphicStatus, ProjectBimContext,
    SharedCoordinates, ViewBimFilter, WorksetDefinition, evaluate_phase_status,
};
use crate::datum::{DatumAnchor, FaceSignatureRef, SurfaceKindRef};
use crate::error::PigError;
use crate::ids::{ContentHash, ElementGuid, NodeId, RevisionId, Sha256Hasher};
use crate::material::PbrMaterialSpec;
use crate::view::{LevelCutPlaneFilter, node_z_interval};

/// Semantic category of a node in a [`PigGraph`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum NodeKind {
    /// Reference datum (grid axis, storey level, or datum plane).
    Datum,
    /// Scalar engineering or dimensional parameter.
    Parameter,
    /// 2D/3D geometric sketch constraint relation.
    SketchConstraint,
    /// Solid B-Rep primitive or parametric feature body.
    SolidFeature,
    /// Hierarchical assembly or spatial transform group.
    Assembly,
    /// Hosted opening (door, window, penetration) associated with a host solid.
    Opening,
    /// Enclosed room, fire compartment, or MEP zone volume.
    Space,
}

/// Canonical structured payload carried by a [`PigNode`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum NodePayload {
    /// Infinite reference plane defined by origin and normal vector in meters.
    DatumPlane {
        /// Point lying on the datum plane in world meters.
        origin: [f64; 3],
        /// Plane normal vector.
        normal: [f64; 3],
    },
    /// 2D structural grid axis line segment in plan meters.
    GridAxis {
        /// Start point `[x, y]` in plan meters.
        start: [f64; 2],
        /// End point `[x, y]` in plan meters.
        end: [f64; 2],
        /// Grid bubble label (for example, `"A"` or `"1"`).
        label: String,
    },
    /// Horizontal building storey datum level.
    Level {
        /// Elevation above project datum in meters.
        elevation_m: f64,
        /// Human-readable storey name (for example, `"Level 01"`).
        name: String,
    },
    /// Named scalar parameter with explicit engineering unit.
    ScalarParam {
        /// Numeric parameter value.
        value: f64,
        /// Unit identifier (for example, `"m"`, `"mm"`, `"kPa"`, `"deg"`).
        unit: String,
    },
    /// Axis-aligned solid box primitive `[origin, origin + size]` in meters.
    BoxSolid {
        /// Minimum corner `[x, y, z]` in local meters.
        origin: [f64; 3],
        /// Box dimensions `[dx, dy, dz]` in meters.
        size: [f64; 3],
    },
    /// Closed circular cylinder solid primitive in meters.
    CylinderSolid {
        /// Base center `[x, y, z]` in local meters.
        origin: [f64; 3],
        /// Cylinder axis direction vector.
        axis: [f64; 3],
        /// Cylinder radius in meters.
        radius: f64,
        /// Cylinder height along `axis` in meters.
        height: f64,
    },
    /// Local rigid/affine placement transform (`matrix` stored column-major `matrix[col][row]`).
    Placement {
        /// Optional parent placement node identifier, or `None` for a root placement.
        parent: Option<NodeId>,
        /// Column-major 4x4 local transform matrix in meters (`matrix[3][0..3]` is translation).
        matrix: [[f64; 4]; 4],
    },
    /// Extensible domain-specific JSON payload for downstream discipline crates.
    CustomJson(serde_json::Value),
    /// Extensible domain-specific binary MessagePack payload encoded via `zerompk`.
    CustomMsgPack(Vec<u8>),
}

/// Encodes a typed value into binary MessagePack bytes via `zerompk`.
pub fn encode_msgpack<T: zerompk::ToMessagePack>(value: &T) -> Result<Vec<u8>, PigError> {
    Ok(zerompk::to_msgpack_vec(value)?)
}

/// Decodes a typed value from binary MessagePack bytes via `zerompk`.
///
/// Rejects empty buffers and inputs with trailing unconsumed bytes.
pub fn decode_msgpack<'a, T: zerompk::FromMessagePack<'a>>(bytes: &'a [u8]) -> Result<T, PigError> {
    if bytes.is_empty() {
        return Err(PigError::InvalidParameter(
            "MessagePack payload must not be empty".to_owned(),
        ));
    }
    let mut reader = zerompk::SliceReader::new(bytes);
    let value = T::read(&mut reader)?;
    if !matches!(
        zerompk::Read::peek_marker(&mut reader),
        Err(zerompk::Error::BufferTooSmall)
    ) {
        return Err(PigError::InvalidParameter(
            "MessagePack payload contains trailing bytes".to_owned(),
        ));
    }
    Ok(value)
}

/// Immutable node value stored in [`PigGraph`] with content-addressed digest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PigNode {
    /// Stable node identifier.
    pub id: NodeId,
    /// Persistent 22-character IFC GlobalId.
    pub guid: ElementGuid,
    /// Human-readable element name.
    pub name: String,
    /// Semantic node category.
    pub kind: NodeKind,
    /// Upstream dependency node identifiers evaluated before this node.
    pub inputs: Vec<NodeId>,
    /// Semantic datum anchors binding this node to datums or host B-Rep faces.
    pub anchors: Vec<DatumAnchor>,
    /// Structured parametric authoring payload.
    pub payload: NodePayload,
    /// Deterministic SHA-256 digest over this node and its upstream input hashes.
    pub content_hash: ContentHash,
}

/// Complete deterministic snapshot of a [`PigGraph`] at a specific [`RevisionId`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PigSnapshot {
    /// Graph revision counter at snapshot capture time.
    pub revision: RevisionId,
    /// Deterministic SHA-256 root hash across all nodes in the snapshot.
    pub root_hash: ContentHash,
    /// Ordered node map keyed by [`NodeId`].
    pub nodes: BTreeMap<NodeId, PigNode>,
    /// Project-wide BIM context (phases, design options, worksets, shared coordinates, node meta).
    #[serde(default)]
    pub bim_context: ProjectBimContext,
}

/// Directed acyclic Parametric Intent Graph with deterministic Merkle content addressing.
#[derive(Debug, Clone, Default)]
pub struct PigGraph {
    revision: RevisionId,
    root_hash: ContentHash,
    nodes: BTreeMap<NodeId, PigNode>,
    dirty_set: BTreeSet<NodeId>,
    bim_context: ProjectBimContext,
    dependents: BTreeMap<NodeId, BTreeSet<NodeId>>,
}

impl PartialEq for PigGraph {
    fn eq(&self, other: &Self) -> bool {
        self.revision == other.revision
            && self.root_hash == other.root_hash
            && self.nodes == other.nodes
            && self.dirty_set == other.dirty_set
            && self.bim_context == other.bim_context
    }
}

#[derive(Serialize, Deserialize)]
struct PersistedPigGraph {
    snapshot: PigSnapshot,
    dirty_set: BTreeSet<NodeId>,
}

impl Serialize for PigGraph {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let persisted = PersistedPigGraph {
            snapshot: self.snapshot(),
            dirty_set: self.dirty_set.clone(),
        };
        persisted.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for PigGraph {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let persisted = PersistedPigGraph::deserialize(deserializer)?;
        Ok(Self::from_persisted_parts_inner(
            persisted.snapshot.revision,
            persisted.snapshot.root_hash,
            persisted.snapshot.nodes,
            persisted.dirty_set,
            persisted.snapshot.bim_context,
        ))
    }
}

impl PigGraph {
    /// Creates an empty [`PigGraph`] at [`RevisionId::ZERO`] with [`ContentHash::ZERO`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts a new node, returning [`PigError::DuplicateNode`] if `node.id` already exists.
    pub fn insert_node(&mut self, node: PigNode) -> Result<(), PigError> {
        if self.nodes.contains_key(&node.id) {
            return Err(PigError::DuplicateNode(node.id));
        }
        self.upsert_node(node)
    }

    /// Inserts or replaces a node after validating its GUID, numeric payload, and DAG acyclicity.
    ///
    /// Recomputes deterministic SHA-256 hashes in topological order and marks the mutated node
    /// together with its transitive downstream closure as dirty.
    pub fn upsert_node(&mut self, node: PigNode) -> Result<(), PigError> {
        let id = node.id;
        self.upsert_node_deferred(node)?;
        self.mark_dirty_closure(&[id], &[]);
        self.recompute_dirty_hashes(&[id]);
        self.revision = self.revision.next();
        Ok(())
    }

    pub(crate) fn upsert_node_deferred(&mut self, node: PigNode) -> Result<(), PigError> {
        self.upsert_node_deferred_tracked(node, None)
    }

    pub(crate) fn upsert_node_deferred_tracked(
        &mut self,
        node: PigNode,
        mut pre_dirty: Option<&mut BTreeMap<NodeId, bool>>,
    ) -> Result<(), PigError> {
        let _ = node.guid.to_ifc_guid()?;
        validate_payload(&node.payload)?;
        for anchor in &node.anchors {
            validate_anchor(anchor)?;
        }
        self.check_no_cycle(node.id, &node.inputs)?;

        let id = node.id;
        let new_inputs = node.inputs.clone();
        if self.nodes.contains_key(&id) {
            let old_dependents = self.transitive_downstream_from(&[id]);
            if let Some(old_node) = self.nodes.insert(id, node) {
                self.remove_reverse_edges(id, &old_node.inputs);
            }
            self.add_reverse_edges(id, &new_inputs);
            for dep_id in old_dependents {
                if self.nodes.contains_key(&dep_id) {
                    if let Some(pd) = pre_dirty.as_deref_mut() {
                        pd.entry(dep_id)
                            .or_insert_with(|| self.dirty_set.contains(&dep_id));
                    }
                    self.dirty_set.insert(dep_id);
                }
            }
        } else {
            self.nodes.insert(id, node);
            self.add_reverse_edges(id, &new_inputs);
        }
        Ok(())
    }

    /// Removes node `id`, returning [`PigError::NodeNotFound`] if absent.
    ///
    /// Marks remaining transitive downstream dependents dirty and recomputes hashes.
    pub fn remove_node(&mut self, id: NodeId) -> Result<PigNode, PigError> {
        let removed = self.remove_node_deferred(id)?;
        self.recompute_dirty_hashes(&[id]);
        self.revision = self.revision.next();
        Ok(removed)
    }

    pub(crate) fn remove_node_deferred(&mut self, id: NodeId) -> Result<PigNode, PigError> {
        self.remove_node_deferred_tracked(id, None)
    }

    pub(crate) fn remove_node_deferred_tracked(
        &mut self,
        id: NodeId,
        mut pre_dirty: Option<&mut BTreeMap<NodeId, bool>>,
    ) -> Result<PigNode, PigError> {
        if !self.nodes.contains_key(&id) {
            return Err(PigError::NodeNotFound(id));
        }
        let downstream = self.transitive_downstream_from(&[id]);
        let Some(removed) = self.nodes.remove(&id) else {
            return Err(PigError::NodeNotFound(id));
        };
        self.remove_reverse_edges(id, &removed.inputs);
        if let Some(pd) = pre_dirty.as_deref_mut() {
            pd.entry(id).or_insert_with(|| self.dirty_set.contains(&id));
        }
        self.dirty_set.remove(&id);
        self.bim_context.node_meta.remove(&id);
        self.bim_context.material_overrides.remove(&id);
        for dep_id in downstream {
            if dep_id != id && self.nodes.contains_key(&dep_id) {
                if let Some(pd) = pre_dirty.as_deref_mut() {
                    pd.entry(dep_id)
                        .or_insert_with(|| self.dirty_set.contains(&dep_id));
                }
                self.dirty_set.insert(dep_id);
            }
        }
        Ok(removed)
    }

    /// Updates the payload of an existing node, propagating dirty state and hashes downstream.
    pub fn set_payload(&mut self, id: NodeId, payload: NodePayload) -> Result<(), PigError> {
        self.set_payload_deferred(id, payload)?;
        self.mark_dirty_closure(&[id], &[]);
        self.recompute_dirty_hashes(&[id]);
        self.revision = self.revision.next();
        Ok(())
    }

    pub(crate) fn set_payload_deferred(
        &mut self,
        id: NodeId,
        payload: NodePayload,
    ) -> Result<(), PigError> {
        validate_payload(&payload)?;
        let Some(node) = self.nodes.get_mut(&id) else {
            return Err(PigError::NodeNotFound(id));
        };
        node.payload = payload;
        Ok(())
    }

    /// Appends a semantic [`DatumAnchor`] to an existing node, propagating dirty state and hashes.
    pub fn attach_anchor(&mut self, id: NodeId, anchor: DatumAnchor) -> Result<(), PigError> {
        self.attach_anchor_deferred(id, anchor)?;
        self.mark_dirty_closure(&[id], &[]);
        self.recompute_dirty_hashes(&[id]);
        self.revision = self.revision.next();
        Ok(())
    }

    pub(crate) fn attach_anchor_deferred(
        &mut self,
        id: NodeId,
        anchor: DatumAnchor,
    ) -> Result<(), PigError> {
        validate_anchor(&anchor)?;
        let Some(node) = self.nodes.get_mut(&id) else {
            return Err(PigError::NodeNotFound(id));
        };
        node.anchors.push(anchor);
        Ok(())
    }

    /// Replaces the anchor at `anchor_index` on node `id`, propagating dirty state and hashes.
    pub fn rehost_anchor(
        &mut self,
        id: NodeId,
        anchor_index: usize,
        new_anchor: DatumAnchor,
    ) -> Result<(), PigError> {
        self.rehost_anchor_deferred(id, anchor_index, new_anchor)?;
        self.mark_dirty_closure(&[id], &[]);
        self.recompute_dirty_hashes(&[id]);
        self.revision = self.revision.next();
        Ok(())
    }

    pub(crate) fn rehost_anchor_deferred(
        &mut self,
        id: NodeId,
        anchor_index: usize,
        new_anchor: DatumAnchor,
    ) -> Result<(), PigError> {
        validate_anchor(&new_anchor)?;
        let Some(node) = self.nodes.get_mut(&id) else {
            return Err(PigError::NodeNotFound(id));
        };
        let Some(slot) = node.anchors.get_mut(anchor_index) else {
            return Err(PigError::InvalidParameter(format!(
                "anchor_index {anchor_index} out of bounds for node {id} (len {})",
                node.anchors.len()
            )));
        };
        *slot = new_anchor;
        Ok(())
    }

    /// Returns a reference to node `id`, or `None` if absent.
    #[inline]
    pub fn get(&self, id: NodeId) -> Option<&PigNode> {
        self.nodes.get(&id)
    }

    /// Returns the ordered map of all nodes in the graph.
    #[inline]
    pub fn nodes(&self) -> &BTreeMap<NodeId, PigNode> {
        &self.nodes
    }

    /// Returns the current monotonic [`RevisionId`].
    #[inline]
    pub fn revision(&self) -> RevisionId {
        self.revision
    }

    /// Returns the deterministic root [`ContentHash`] across the entire graph.
    #[inline]
    pub fn root_hash(&self) -> ContentHash {
        self.root_hash
    }

    /// Returns the ordered set of dirty node identifiers awaiting Tier 1/2 evaluation.
    #[inline]
    pub fn dirty_nodes(&self) -> &BTreeSet<NodeId> {
        &self.dirty_set
    }

    /// Clears all dirty node flags after evaluation completes.
    #[inline]
    pub fn clear_dirty(&mut self) {
        self.dirty_set.clear();
    }

    /// Captures a complete [`PigSnapshot`] of the current graph state.
    pub fn snapshot(&self) -> PigSnapshot {
        PigSnapshot {
            revision: self.revision,
            root_hash: self.root_hash,
            nodes: self.nodes.clone(),
            bim_context: self.bim_context.clone(),
        }
    }

    /// Reconstructs a [`PigGraph`] from a [`PigSnapshot`] after validating acyclicity and root hash.
    pub fn from_snapshot(snapshot: PigSnapshot) -> Result<Self, PigError> {
        if !snapshot.nodes.is_empty() {
            let topo = kahn_topo_sort(&snapshot.nodes, None)?;
            for id in topo {
                if let Some(node) = snapshot.nodes.get(&id) {
                    let _ = node.guid.to_ifc_guid()?;
                    validate_payload(&node.payload)?;
                    for anchor in &node.anchors {
                        validate_anchor(anchor)?;
                    }
                    let expected = compute_node_hash(node, &snapshot.nodes);
                    if expected != node.content_hash {
                        return Err(PigError::InvalidParameter(format!(
                            "snapshot node {id} content_hash mismatch"
                        )));
                    }
                }
            }
        }
        for spec in snapshot.bim_context.material_overrides.values() {
            spec.validate()?;
        }
        let expected_root = compute_root_hash_with_bim(&snapshot.nodes, &snapshot.bim_context);
        if expected_root != snapshot.root_hash {
            return Err(PigError::InvalidParameter(format!(
                "snapshot root_hash mismatch: expected {expected_root}, got {}",
                snapshot.root_hash
            )));
        }
        Ok(Self::from_persisted_parts_inner(
            snapshot.revision,
            snapshot.root_hash,
            snapshot.nodes,
            BTreeSet::new(),
            snapshot.bim_context,
        ))
    }

    /// Returns the project-wide [`ProjectBimContext`] for this graph.
    #[inline]
    pub fn bim_context(&self) -> &ProjectBimContext {
        &self.bim_context
    }

    /// Returns the [`NodeBimMeta`] for `id`, defaulting to [`NodeBimMeta::default`] when unset.
    #[inline]
    pub fn node_bim_meta(&self, id: NodeId) -> NodeBimMeta {
        self.bim_context
            .node_meta
            .get(&id)
            .copied()
            .unwrap_or_default()
    }

    /// Assigns [`NodeBimMeta`] to existing node `id`, updating hashes and revision.
    pub fn set_node_bim_meta(&mut self, id: NodeId, meta: NodeBimMeta) -> Result<(), PigError> {
        if !self.nodes.contains_key(&id) {
            return Err(PigError::NodeNotFound(id));
        }
        if meta == NodeBimMeta::default() {
            self.bim_context.node_meta.remove(&id);
        } else {
            self.bim_context.node_meta.insert(id, meta);
        }
        self.mark_dirty_closure(&[id], &[]);
        self.recompute_dirty_hashes(&[]);
        self.revision = self.revision.next();
        Ok(())
    }

    /// Returns the project construction [`PhaseDefinition`] list.
    #[inline]
    pub fn phases(&self) -> &[PhaseDefinition] {
        &self.bim_context.phases
    }

    /// Replaces the project construction [`PhaseDefinition`] list and updates hashes and revision.
    pub fn set_phases(&mut self, phases: Vec<PhaseDefinition>) {
        self.bim_context.phases = phases;
        self.recompute_dirty_hashes(&[]);
        self.revision = self.revision.next();
    }

    /// Returns the project [`DesignOption`] definitions.
    #[inline]
    pub fn design_options(&self) -> &[DesignOption] {
        &self.bim_context.design_options
    }

    /// Replaces the project [`DesignOption`] definitions and updates hashes and revision.
    pub fn set_design_options(&mut self, options: Vec<DesignOption>) {
        self.bim_context.design_options = options;
        self.recompute_dirty_hashes(&[]);
        self.revision = self.revision.next();
    }

    /// Returns the project named [`WorksetDefinition`] list.
    #[inline]
    pub fn worksets(&self) -> &[WorksetDefinition] {
        &self.bim_context.worksets
    }

    /// Replaces the project named [`WorksetDefinition`] list and updates hashes and revision.
    pub fn set_worksets(&mut self, worksets: Vec<WorksetDefinition>) {
        self.bim_context.worksets = worksets;
        self.recompute_dirty_hashes(&[]);
        self.revision = self.revision.next();
    }

    /// Returns the project [`SharedCoordinates`] definition.
    #[inline]
    pub fn shared_coords(&self) -> &SharedCoordinates {
        &self.bim_context.shared_coords
    }

    /// Validates and updates the project [`SharedCoordinates`], updating hashes and revision.
    pub fn set_shared_coords(&mut self, coords: SharedCoordinates) -> Result<(), PigError> {
        self.set_shared_coords_deferred(coords)?;
        self.recompute_dirty_hashes(&[]);
        self.revision = self.revision.next();
        Ok(())
    }

    pub(crate) fn set_shared_coords_deferred(
        &mut self,
        coords: SharedCoordinates,
    ) -> Result<(), PigError> {
        coords.validate()?;
        self.bim_context.shared_coords = coords;
        Ok(())
    }

    /// Returns the per-node [`PbrMaterialSpec`] override for `id`, if any.
    #[inline]
    pub fn material_override(&self, id: NodeId) -> Option<&PbrMaterialSpec> {
        self.bim_context.material_overrides.get(&id)
    }

    /// Sets or clears a validated per-node [`PbrMaterialSpec`] override, updating hashes and revision.
    pub fn set_material_override(
        &mut self,
        id: NodeId,
        spec: Option<PbrMaterialSpec>,
    ) -> Result<(), PigError> {
        self.set_material_override_deferred(id, spec)?;
        self.mark_dirty_closure(&[id], &[]);
        self.recompute_dirty_hashes(&[]);
        self.revision = self.revision.next();
        Ok(())
    }

    pub(crate) fn set_material_override_deferred(
        &mut self,
        id: NodeId,
        spec: Option<PbrMaterialSpec>,
    ) -> Result<(), PigError> {
        if let Some(ref mat) = spec {
            mat.validate()?;
        }
        if !self.nodes.contains_key(&id) {
            return Err(PigError::NodeNotFound(id));
        }
        self.apply_material_override_raw(id, spec);
        Ok(())
    }

    /// Filters all graph nodes for a phased/optioned/workset-filtered view or BOQ.
    ///
    /// Returns visible `(NodeId, PhaseGraphicStatus)` pairs in deterministic [`NodeId`] order.
    pub fn filter_nodes_for_view(
        &self,
        filter: &ViewBimFilter,
    ) -> Vec<(NodeId, PhaseGraphicStatus)> {
        let mut visible = Vec::new();
        for &id in self.nodes.keys() {
            let meta = self.node_bim_meta(id);
            if !filter
                .workset_filter
                .should_load(meta.workset, &self.bim_context.worksets)
            {
                continue;
            }
            if !filter
                .design_options
                .is_node_active(meta.design_option, &self.bim_context.design_options)
            {
                continue;
            }
            let status = evaluate_phase_status(
                &meta.phase,
                filter.view_phase,
                filter.phase_filter,
                &self.bim_context.phases,
            );
            if status.is_visible() {
                visible.push((id, status));
            }
        }
        visible
    }

    /// Filters graph nodes by BIM context (`filter`) and horizontal cut-plane range (`cut`).
    ///
    /// Returns visible [`NodeId`]s in deterministic ascending order, excluding elements whose
    /// vertical `[z_min, z_max]` interval does not intersect `cut`.
    pub fn filter_nodes_for_view_with_cut_plane(
        &self,
        filter: &ViewBimFilter,
        cut: &LevelCutPlaneFilter,
    ) -> Vec<NodeId> {
        self.filter_nodes_for_view(filter)
            .into_iter()
            .filter_map(|(id, _)| {
                let node = self.nodes.get(&id)?;
                match node_z_interval(node) {
                    Some((z_min, z_max)) if !cut.includes_z_interval(z_min, z_max) => None,
                    _ => Some(id),
                }
            })
            .collect()
    }

    /// Computes a deterministic Kahn topological evaluation order restricted to `dirty_nodes`.
    pub fn dirty_evaluation_order(&self) -> Result<Vec<NodeId>, PigError> {
        kahn_topo_sort(&self.nodes, Some(&self.dirty_set))
    }

    pub(crate) fn get_mut_internal(&mut self, id: NodeId) -> Option<&mut PigNode> {
        self.nodes.get_mut(&id)
    }

    pub(crate) fn finalize_mutation(&mut self, seeds: &[NodeId], new_revision: RevisionId) {
        self.mark_dirty_closure(seeds, &[]);
        self.recompute_dirty_hashes(seeds);
        self.revision = new_revision;
    }

    pub(crate) fn apply_node_delta_raw(&mut self, id: NodeId, target: Option<PigNode>) {
        if let Some(prev) = self.nodes.remove(&id) {
            self.remove_reverse_edges(id, &prev.inputs);
        }
        if let Some(node) = target {
            let inputs = node.inputs.clone();
            self.nodes.insert(id, node);
            self.add_reverse_edges(id, &inputs);
        }
    }

    pub(crate) fn apply_node_meta_raw(&mut self, id: NodeId, meta: Option<NodeBimMeta>) {
        match meta {
            Some(m) if m != NodeBimMeta::default() => {
                self.bim_context.node_meta.insert(id, m);
            }
            _ => {
                self.bim_context.node_meta.remove(&id);
            }
        }
    }

    pub(crate) fn apply_material_override_raw(
        &mut self,
        id: NodeId,
        spec: Option<PbrMaterialSpec>,
    ) {
        match spec {
            Some(mat) => {
                self.bim_context.material_overrides.insert(id, mat);
            }
            None => {
                self.bim_context.material_overrides.remove(&id);
            }
        }
    }

    pub(crate) fn set_shared_coords_raw(&mut self, coords: SharedCoordinates) {
        self.bim_context.shared_coords = coords;
    }

    pub(crate) fn set_revision_raw(&mut self, revision: RevisionId) {
        self.revision = revision;
    }

    pub(crate) fn restore_dirty_flags(&mut self, pre_dirty: BTreeMap<NodeId, bool>) {
        for (id, was_dirty) in pre_dirty {
            if was_dirty {
                self.dirty_set.insert(id);
            } else {
                self.dirty_set.remove(&id);
            }
        }
    }

    pub(crate) fn reset_dirty_set(&mut self, dirty_seeds: &[NodeId]) {
        self.dirty_set.clear();
        self.mark_dirty_closure(dirty_seeds, &[]);
    }

    fn from_persisted_parts_inner(
        revision: RevisionId,
        root_hash: ContentHash,
        nodes: BTreeMap<NodeId, PigNode>,
        dirty_set: BTreeSet<NodeId>,
        bim_context: ProjectBimContext,
    ) -> Self {
        let mut graph = Self {
            revision,
            root_hash,
            nodes,
            dirty_set,
            bim_context,
            dependents: BTreeMap::new(),
        };
        graph.rebuild_dependents();
        graph
    }

    #[cfg(feature = "store")]
    pub(crate) fn from_persisted_parts(
        revision: RevisionId,
        root_hash: ContentHash,
        nodes: BTreeMap<NodeId, PigNode>,
        dirty_set: BTreeSet<NodeId>,
        bim_context: ProjectBimContext,
    ) -> Self {
        Self::from_persisted_parts_inner(revision, root_hash, nodes, dirty_set, bim_context)
    }

    pub(crate) fn transitive_downstream_from(&self, seeds: &[NodeId]) -> Vec<NodeId> {
        if seeds.is_empty() {
            return Vec::new();
        }

        let mut visited: BTreeSet<NodeId> = BTreeSet::new();
        let mut stack: Vec<NodeId> = Vec::new();
        for &seed in seeds {
            if visited.insert(seed) {
                stack.push(seed);
            }
        }
        while let Some(cur) = stack.pop() {
            if let Some(children) = self.dependents.get(&cur) {
                for &child in children {
                    if visited.insert(child) {
                        stack.push(child);
                    }
                }
            }
        }
        visited.into_iter().collect()
    }

    fn remove_reverse_edges(&mut self, child_id: NodeId, inputs: &[NodeId]) {
        for &dep in inputs {
            if let Some(children) = self.dependents.get_mut(&dep) {
                children.remove(&child_id);
                if children.is_empty() {
                    self.dependents.remove(&dep);
                }
            }
        }
    }

    fn add_reverse_edges(&mut self, child_id: NodeId, inputs: &[NodeId]) {
        for &dep in inputs {
            self.dependents.entry(dep).or_default().insert(child_id);
        }
    }

    fn rebuild_dependents(&mut self) {
        self.dependents.clear();
        for (&uid, node) in &self.nodes {
            for &dep in &node.inputs {
                self.dependents.entry(dep).or_default().insert(uid);
            }
        }
    }

    fn check_no_cycle(&self, target_id: NodeId, new_inputs: &[NodeId]) -> Result<(), PigError> {
        if new_inputs.contains(&target_id) {
            return Err(PigError::CycleDetected {
                from: target_id,
                to: target_id,
            });
        }
        if new_inputs.is_empty() {
            return Ok(());
        }

        let input_set: HashSet<NodeId> = new_inputs.iter().copied().collect();
        let mut visited: HashSet<NodeId> = HashSet::new();
        let mut stack: Vec<NodeId> = vec![target_id];
        visited.insert(target_id);

        while let Some(cur) = stack.pop() {
            if let Some(children) = self.dependents.get(&cur) {
                for &child in children {
                    if input_set.contains(&child) {
                        return Err(PigError::CycleDetected {
                            from: child,
                            to: target_id,
                        });
                    }
                    if visited.insert(child) {
                        stack.push(child);
                    }
                }
            }
        }
        Ok(())
    }

    fn mark_dirty_closure(&mut self, seeds: &[NodeId], extra: &[NodeId]) {
        for &id in extra {
            if self.nodes.contains_key(&id) {
                self.dirty_set.insert(id);
            }
        }
        for id in self.transitive_downstream_from(seeds) {
            if self.nodes.contains_key(&id) {
                self.dirty_set.insert(id);
            }
        }
    }

    /// Incrementally updates `content_hash` only for `dirty_roots` and their topological
    /// descendants, then recomputes `root_hash` to match full graph hashing bit-for-bit.
    pub fn recompute_dirty_hashes(&mut self, dirty_roots: &[NodeId]) {
        if !dirty_roots.is_empty() && !self.nodes.is_empty() {
            let mut visited: BTreeSet<NodeId> = BTreeSet::new();
            let mut stack: Vec<NodeId> = Vec::with_capacity(dirty_roots.len());
            let mut closure: BTreeSet<NodeId> = BTreeSet::new();

            for &root in dirty_roots {
                if visited.insert(root) {
                    stack.push(root);
                }
            }

            while let Some(cur) = stack.pop() {
                if self.nodes.contains_key(&cur) {
                    closure.insert(cur);
                }
                if let Some(children) = self.dependents.get(&cur) {
                    for &child in children {
                        if visited.insert(child) {
                            stack.push(child);
                        }
                    }
                }
            }

            if !closure.is_empty() {
                let topo_order = kahn_topo_sort(&self.nodes, Some(&closure))
                    .unwrap_or_else(|_| closure.iter().copied().collect());

                for id in topo_order {
                    if let Some(node) = self.nodes.get(&id) {
                        let hash = compute_node_hash(node, &self.nodes);
                        if let Some(mut_node) = self.nodes.get_mut(&id) {
                            mut_node.content_hash = hash;
                        }
                    }
                }
            }
        }

        self.root_hash = compute_root_hash_with_bim(&self.nodes, &self.bim_context);
    }

    #[cfg(test)]
    pub(crate) fn recompute_hashes(&mut self) {
        if !self.nodes.is_empty() {
            let topo_order = kahn_topo_sort(&self.nodes, None)
                .unwrap_or_else(|_| self.nodes.keys().copied().collect());

            for id in topo_order {
                if let Some(node) = self.nodes.get(&id) {
                    let hash = compute_node_hash(node, &self.nodes);
                    if let Some(mut_node) = self.nodes.get_mut(&id) {
                        mut_node.content_hash = hash;
                    }
                }
            }
        }

        self.root_hash = compute_root_hash_with_bim(&self.nodes, &self.bim_context);
    }
}

pub(crate) fn compute_root_hash_with_bim(
    nodes: &BTreeMap<NodeId, PigNode>,
    bim: &ProjectBimContext,
) -> ContentHash {
    let bim_is_default = bim.is_default();
    if nodes.is_empty() && bim_is_default {
        return ContentHash::ZERO;
    }
    let mut root_hasher = Sha256Hasher::new();
    root_hasher.update(b"aecr-pig-root-v1");
    hash_u64(&mut root_hasher, nodes.len() as u64);
    for (&id, node) in nodes {
        hash_u64(&mut root_hasher, id.0);
        root_hasher.update(node.content_hash.as_bytes());
    }
    if !bim_is_default {
        hash_bim_context(&mut root_hasher, bim);
    }
    root_hasher.finalize()
}

fn hash_bim_context(hasher: &mut Sha256Hasher, bim: &ProjectBimContext) {
    hasher.update(b"aecr-pig-bim-v1");

    hash_u64(hasher, bim.node_meta.len() as u64);
    for (&id, meta) in &bim.node_meta {
        hash_u64(hasher, id.0);
        hasher.update(&meta.phase.created.0.to_le_bytes());
        match meta.phase.demolished {
            Some(demo) => {
                hasher.update(&[1]);
                hasher.update(&demo.0.to_le_bytes());
            }
            None => hasher.update(&[0]),
        }
        match meta.design_option {
            Some(opt) => {
                hasher.update(&[1]);
                hasher.update(&opt.0.to_le_bytes());
            }
            None => hasher.update(&[0]),
        }
        hasher.update(&meta.workset.0.to_le_bytes());
    }

    hash_u64(hasher, bim.phases.len() as u64);
    for phase in &bim.phases {
        hasher.update(&phase.id.0.to_le_bytes());
        hash_str(hasher, &phase.name);
        hasher.update(&phase.sequence.to_le_bytes());
    }

    hash_u64(hasher, bim.design_options.len() as u64);
    for opt in &bim.design_options {
        hasher.update(&opt.id.0.to_le_bytes());
        hasher.update(&opt.set_id.0.to_le_bytes());
        hash_str(hasher, &opt.name);
        hasher.update(&[u8::from(opt.is_primary)]);
    }

    hash_u64(hasher, bim.worksets.len() as u64);
    for ws in &bim.worksets {
        hasher.update(&ws.id.0.to_le_bytes());
        hash_str(hasher, &ws.name);
        hasher.update(&[u8::from(ws.open_by_default)]);
        match &ws.editable_by {
            Some(actor) => {
                hasher.update(&[1]);
                hash_str(hasher, actor.as_str());
            }
            None => hasher.update(&[0]),
        }
    }

    match bim.shared_coords.crs_epsg {
        Some(epsg) => {
            hasher.update(&[1]);
            hasher.update(&epsg.to_le_bytes());
        }
        None => hasher.update(&[0]),
    }
    hash_f64_slice(hasher, &bim.shared_coords.project_base_point_m);
    hash_f64_slice(hasher, &bim.shared_coords.survey_point_m);
    hash_f64(hasher, bim.shared_coords.true_north_rad);

    if !bim.material_overrides.is_empty() {
        hasher.update(b"aecr-pig-mat-v1");
        hash_u64(hasher, bim.material_overrides.len() as u64);
        for (&id, spec) in &bim.material_overrides {
            hash_u64(hasher, id.0);
            for &channel in &spec.base_color_rgba {
                hash_f32(hasher, channel);
            }
            hash_f32(hasher, spec.roughness);
            hash_f32(hasher, spec.metallic);
            hash_f32(hasher, spec.normal_strength);
            match &spec.texture_atlas_tag {
                Some(tag) => {
                    hasher.update(&[1]);
                    hash_str(hasher, tag);
                }
                None => hasher.update(&[0]),
            }
        }
    }
}

pub(crate) fn kahn_topo_sort(
    nodes: &BTreeMap<NodeId, PigNode>,
    subset: Option<&BTreeSet<NodeId>>,
) -> Result<Vec<NodeId>, PigError> {
    let mut in_degree: BTreeMap<NodeId, usize> = BTreeMap::new();
    let mut adj: BTreeMap<NodeId, Vec<NodeId>> = BTreeMap::new();

    match subset {
        Some(keys) => {
            for &id in keys {
                if nodes.contains_key(&id) {
                    in_degree.insert(id, 0);
                }
            }
        }
        None => {
            for &id in nodes.keys() {
                in_degree.insert(id, 0);
            }
        }
    }

    if in_degree.is_empty() {
        return Ok(Vec::new());
    }

    let node_count = in_degree.len();
    for (&id, deg) in &mut in_degree {
        let Some(node) = nodes.get(&id) else {
            continue;
        };
        let mut unique_deps: BTreeSet<NodeId> = BTreeSet::new();
        for &dep in &node.inputs {
            let in_scope =
                nodes.contains_key(&dep) && subset.is_none_or(|keys| keys.contains(&dep));
            if in_scope {
                unique_deps.insert(dep);
            }
        }
        *deg = unique_deps.len();
        for dep in unique_deps {
            adj.entry(dep).or_default().push(id);
        }
    }

    let mut ready: BTreeSet<NodeId> = BTreeSet::new();
    for (&id, &deg) in &in_degree {
        if deg == 0 {
            ready.insert(id);
        }
    }

    let mut order = Vec::with_capacity(node_count);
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

    if order.len() != node_count {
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

pub(crate) fn validate_payload(payload: &NodePayload) -> Result<(), PigError> {
    match payload {
        NodePayload::DatumPlane { origin, normal } => {
            check_finite_slice(origin, "DatumPlane.origin")?;
            check_finite_slice(normal, "DatumPlane.normal")?;
        }
        NodePayload::GridAxis { start, end, .. } => {
            check_finite_slice(start, "GridAxis.start")?;
            check_finite_slice(end, "GridAxis.end")?;
        }
        NodePayload::Level { elevation_m, .. } => {
            check_finite(*elevation_m, "Level.elevation_m")?;
        }
        NodePayload::ScalarParam { value, .. } => {
            check_finite(*value, "ScalarParam.value")?;
        }
        NodePayload::BoxSolid { origin, size } => {
            check_finite_slice(origin, "BoxSolid.origin")?;
            check_finite_slice(size, "BoxSolid.size")?;
        }
        NodePayload::CylinderSolid {
            origin,
            axis,
            radius,
            height,
        } => {
            check_finite_slice(origin, "CylinderSolid.origin")?;
            check_finite_slice(axis, "CylinderSolid.axis")?;
            check_finite(*radius, "CylinderSolid.radius")?;
            check_finite(*height, "CylinderSolid.height")?;
        }
        NodePayload::Placement { matrix, .. } => {
            for col in matrix {
                check_finite_slice(col, "Placement.matrix")?;
            }
        }
        NodePayload::CustomJson(value) => {
            check_json_finite(value)?;
        }
        NodePayload::CustomMsgPack(bytes) => {
            validate_msgpack_bytes(bytes)?;
        }
    }
    Ok(())
}

pub(crate) fn validate_anchor(anchor: &DatumAnchor) -> Result<(), PigError> {
    match anchor {
        DatumAnchor::GridLine { offset_m, .. } => check_finite(*offset_m, "GridLine.offset_m"),
        DatumAnchor::GridIntersection { .. } => Ok(()),
        DatumAnchor::LevelDatum {
            elevation_offset_m, ..
        } => check_finite(*elevation_offset_m, "LevelDatum.elevation_offset_m"),
        DatumAnchor::CenterlineParam {
            t,
            lateral_offset_m,
            ..
        } => {
            check_finite(*t, "CenterlineParam.t")?;
            check_finite(*lateral_offset_m, "CenterlineParam.lateral_offset_m")
        }
        DatumAnchor::OpeningAnchor { opening_guid } => {
            let _ = opening_guid.to_ifc_guid()?;
            Ok(())
        }
        DatumAnchor::FaceAnchor {
            fallback_signature, ..
        } => {
            check_finite_slice(&fallback_signature.normal, "FaceSignatureRef.normal")?;
            check_finite_slice(&fallback_signature.centroid, "FaceSignatureRef.centroid")?;
            check_finite(fallback_signature.area, "FaceSignatureRef.area")
        }
    }
}

fn check_finite(v: f64, label: &str) -> Result<(), PigError> {
    if v.is_finite() {
        Ok(())
    } else {
        Err(PigError::InvalidParameter(format!(
            "{label} must be finite, got {v}"
        )))
    }
}

fn check_finite_slice(values: &[f64], label: &str) -> Result<(), PigError> {
    for &v in values {
        check_finite(v, label)?;
    }
    Ok(())
}

fn check_json_finite(value: &serde_json::Value) -> Result<(), PigError> {
    match value {
        serde_json::Value::Number(n) => {
            let Some(f) = n.as_f64() else {
                return Err(PigError::InvalidParameter(
                    "JSON number exceeds finite f64 range".to_owned(),
                ));
            };
            check_finite(f, "CustomJson.number")
        }
        serde_json::Value::Array(items) => {
            for item in items {
                check_json_finite(item)?;
            }
            Ok(())
        }
        serde_json::Value::Object(map) => {
            for item in map.values() {
                check_json_finite(item)?;
            }
            Ok(())
        }
        serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::String(_) => {
            Ok(())
        }
    }
}

fn validate_msgpack_bytes(bytes: &[u8]) -> Result<(), PigError> {
    let value: zerompk::Value<'_> = decode_msgpack(bytes)?;
    check_msgpack_finite(&value)
}

fn check_msgpack_finite(value: &zerompk::Value<'_>) -> Result<(), PigError> {
    match value {
        zerompk::Value::Float32(f) => check_finite(f64::from(*f), "CustomMsgPack.f32"),
        zerompk::Value::Float64(f) => check_finite(*f, "CustomMsgPack.f64"),
        zerompk::Value::Array(items) => {
            for item in items {
                check_msgpack_finite(item)?;
            }
            Ok(())
        }
        zerompk::Value::Map(entries) => {
            for (k, v) in entries {
                check_msgpack_finite(k)?;
                check_msgpack_finite(v)?;
            }
            Ok(())
        }
        zerompk::Value::Nil
        | zerompk::Value::Boolean(_)
        | zerompk::Value::Unsigned(_)
        | zerompk::Value::Signed(_)
        | zerompk::Value::String(_)
        | zerompk::Value::Binary(_)
        | zerompk::Value::Extension(_, _) => Ok(()),
    }
}

pub(crate) fn compute_node_hash(
    node: &PigNode,
    all_nodes: &BTreeMap<NodeId, PigNode>,
) -> ContentHash {
    let mut hasher = Sha256Hasher::new();
    hasher.update(b"aecr-pig-node-v1");
    hash_u64(&mut hasher, node.id.0);
    hash_str(&mut hasher, node.guid.as_str());
    hash_str(&mut hasher, &node.name);
    hasher.update(&[node_kind_tag(node.kind)]);

    hash_u64(&mut hasher, node.inputs.len() as u64);
    for &dep in &node.inputs {
        hash_u64(&mut hasher, dep.0);
        let dep_hash = all_nodes
            .get(&dep)
            .map_or(ContentHash::ZERO, |n| n.content_hash);
        hasher.update(dep_hash.as_bytes());
    }

    hash_u64(&mut hasher, node.anchors.len() as u64);
    for anchor in &node.anchors {
        hash_anchor(&mut hasher, anchor);
    }

    hash_payload(&mut hasher, &node.payload);
    hasher.finalize()
}

const fn node_kind_tag(kind: NodeKind) -> u8 {
    match kind {
        NodeKind::Datum => 0,
        NodeKind::Parameter => 1,
        NodeKind::SketchConstraint => 2,
        NodeKind::SolidFeature => 3,
        NodeKind::Assembly => 4,
        NodeKind::Opening => 5,
        NodeKind::Space => 6,
    }
}

const fn surface_kind_tag(kind: SurfaceKindRef) -> u8 {
    match kind {
        SurfaceKindRef::Plane => 0,
        SurfaceKindRef::Cylinder => 1,
        SurfaceKindRef::Cone => 2,
        SurfaceKindRef::Sphere => 3,
        SurfaceKindRef::Torus => 4,
        SurfaceKindRef::Nurbs => 5,
    }
}

fn hash_anchor(hasher: &mut Sha256Hasher, anchor: &DatumAnchor) {
    match anchor {
        DatumAnchor::GridLine { grid_id, offset_m } => {
            hasher.update(&[0]);
            hash_u64(hasher, grid_id.0);
            hash_f64(hasher, *offset_m);
        }
        DatumAnchor::GridIntersection {
            grid_u,
            grid_v,
            level,
        } => {
            hasher.update(&[1]);
            hash_u64(hasher, grid_u.0);
            hash_u64(hasher, grid_v.0);
            hash_u64(hasher, level.0);
        }
        DatumAnchor::LevelDatum {
            level_id,
            elevation_offset_m,
        } => {
            hasher.update(&[2]);
            hash_u64(hasher, level_id.0);
            hash_f64(hasher, *elevation_offset_m);
        }
        DatumAnchor::CenterlineParam {
            host_id,
            t,
            lateral_offset_m,
        } => {
            hasher.update(&[3]);
            hash_u64(hasher, host_id.0);
            hash_f64(hasher, *t);
            hash_f64(hasher, *lateral_offset_m);
        }
        DatumAnchor::OpeningAnchor { opening_guid } => {
            hasher.update(&[4]);
            hash_str(hasher, opening_guid.as_str());
        }
        DatumAnchor::FaceAnchor {
            host_id,
            topo_tag,
            fallback_signature,
        } => {
            hasher.update(&[5]);
            hash_u64(hasher, host_id.0);
            hasher.update(&topo_tag.source.to_le_bytes());
            hasher.update(&topo_tag.index.to_le_bytes());
            hasher.update(&topo_tag.generation.to_le_bytes());
            hash_face_signature(hasher, fallback_signature);
        }
    }
}

fn hash_face_signature(hasher: &mut Sha256Hasher, sig: &FaceSignatureRef) {
    hasher.update(&[surface_kind_tag(sig.kind)]);
    hash_f64_slice(hasher, &sig.normal);
    hash_f64_slice(hasher, &sig.centroid);
    hash_f64(hasher, sig.area);
}

fn hash_payload(hasher: &mut Sha256Hasher, payload: &NodePayload) {
    match payload {
        NodePayload::DatumPlane { origin, normal } => {
            hasher.update(&[0]);
            hash_f64_slice(hasher, origin);
            hash_f64_slice(hasher, normal);
        }
        NodePayload::GridAxis { start, end, label } => {
            hasher.update(&[1]);
            hash_f64_slice(hasher, start);
            hash_f64_slice(hasher, end);
            hash_str(hasher, label);
        }
        NodePayload::Level { elevation_m, name } => {
            hasher.update(&[2]);
            hash_f64(hasher, *elevation_m);
            hash_str(hasher, name);
        }
        NodePayload::ScalarParam { value, unit } => {
            hasher.update(&[3]);
            hash_f64(hasher, *value);
            hash_str(hasher, unit);
        }
        NodePayload::BoxSolid { origin, size } => {
            hasher.update(&[4]);
            hash_f64_slice(hasher, origin);
            hash_f64_slice(hasher, size);
        }
        NodePayload::CylinderSolid {
            origin,
            axis,
            radius,
            height,
        } => {
            hasher.update(&[5]);
            hash_f64_slice(hasher, origin);
            hash_f64_slice(hasher, axis);
            hash_f64(hasher, *radius);
            hash_f64(hasher, *height);
        }
        NodePayload::Placement { parent, matrix } => {
            hasher.update(&[6]);
            match parent {
                Some(pid) => {
                    hasher.update(&[1]);
                    hash_u64(hasher, pid.0);
                }
                None => hasher.update(&[0]),
            }
            for col in matrix {
                hash_f64_slice(hasher, col);
            }
        }
        NodePayload::CustomJson(val) => {
            hasher.update(&[7]);
            hash_json_value(hasher, val);
        }
        NodePayload::CustomMsgPack(bytes) => {
            hasher.update(&[8]);
            hash_u64(hasher, bytes.len() as u64);
            hasher.update(bytes);
        }
    }
}

fn hash_json_value(hasher: &mut Sha256Hasher, val: &serde_json::Value) {
    match val {
        serde_json::Value::Null => hasher.update(&[0]),
        serde_json::Value::Bool(b) => hasher.update(&[1, u8::from(*b)]),
        serde_json::Value::Number(n) => {
            hasher.update(&[2]);
            if let Some(i) = n.as_i64() {
                hasher.update(&[0]);
                hasher.update(&i.to_le_bytes());
            } else if let Some(u) = n.as_u64() {
                hasher.update(&[1]);
                hash_u64(hasher, u);
            } else if let Some(f) = n.as_f64() {
                hasher.update(&[2]);
                hash_f64(hasher, f);
            } else {
                hash_str(hasher, &n.to_string());
            }
        }
        serde_json::Value::String(s) => {
            hasher.update(&[3]);
            hash_str(hasher, s);
        }
        serde_json::Value::Array(items) => {
            hasher.update(&[4]);
            hash_u64(hasher, items.len() as u64);
            for item in items {
                hash_json_value(hasher, item);
            }
        }
        serde_json::Value::Object(map) => {
            hasher.update(&[5]);
            let mut sorted: Vec<(&str, &serde_json::Value)> =
                map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            sorted.sort_unstable_by_key(|&(k, _)| k);
            hash_u64(hasher, sorted.len() as u64);
            for (k, v) in sorted {
                hash_str(hasher, k);
                hash_json_value(hasher, v);
            }
        }
    }
}

#[inline]
fn hash_u64(hasher: &mut Sha256Hasher, v: u64) {
    hasher.update(&v.to_le_bytes());
}

#[inline]
fn hash_str(hasher: &mut Sha256Hasher, s: &str) {
    hash_u64(hasher, s.len() as u64);
    hasher.update(s.as_bytes());
}

#[inline]
fn hash_f32(hasher: &mut Sha256Hasher, v: f32) {
    let canonical = if v == 0.0 { 0.0_f32 } else { v };
    hasher.update(&canonical.to_bits().to_le_bytes());
}

#[inline]
fn hash_f64(hasher: &mut Sha256Hasher, v: f64) {
    let canonical = if v == 0.0 { 0.0_f64 } else { v };
    hasher.update(&canonical.to_le_bytes());
}

#[inline]
fn hash_f64_slice(hasher: &mut Sha256Hasher, vals: &[f64]) {
    for &v in vals {
        hash_f64(hasher, v);
    }
}

#[cfg(test)]
mod tests {
    use super::{NodeKind, NodePayload, PigGraph, PigNode};
    use crate::error::PigError;
    use crate::ids::{ContentHash, ElementGuid, NodeId, RevisionId};

    fn make_param_node(id: u64, value: f64, inputs: Vec<NodeId>) -> PigNode {
        PigNode {
            id: NodeId(id),
            guid: ElementGuid::from_seed(&id.to_le_bytes()),
            name: format!("node_{id}"),
            kind: NodeKind::Parameter,
            inputs,
            anchors: Vec::new(),
            payload: NodePayload::ScalarParam {
                value,
                unit: "m".to_owned(),
            },
            content_hash: ContentHash::ZERO,
        }
    }

    #[test]
    fn rejects_direct_and_indirect_cycles_before_mutation() -> Result<(), PigError> {
        let mut graph = PigGraph::new();
        graph.upsert_node(make_param_node(1, 1.0, vec![]))?;
        graph.upsert_node(make_param_node(2, 2.0, vec![NodeId(1)]))?;
        graph.upsert_node(make_param_node(3, 3.0, vec![NodeId(2)]))?;

        let pre_root = graph.root_hash();
        let pre_rev = graph.revision();

        // Self-loop must be rejected.
        let self_loop = graph.upsert_node(make_param_node(2, 2.0, vec![NodeId(2)]));
        assert!(matches!(self_loop, Err(PigError::CycleDetected { .. })));

        // Indirect cycle 1 <- 3 <- 2 <- 1 must be rejected without mutating node 1.
        let indirect = graph.upsert_node(make_param_node(1, 9.0, vec![NodeId(3)]));
        assert!(matches!(indirect, Err(PigError::CycleDetected { .. })));
        assert_eq!(graph.root_hash(), pre_root);
        assert_eq!(graph.revision(), pre_rev);
        assert_eq!(
            graph.get(NodeId(1)).map(|n| &n.payload),
            Some(&NodePayload::ScalarParam {
                value: 1.0,
                unit: "m".to_owned(),
            })
        );
        Ok(())
    }

    #[test]
    fn dirty_propagation_topological_order_and_merkle_hashing() -> Result<(), PigError> {
        let mut graph = PigGraph::new();
        // Use descending NodeIds along the dependency chain (30 -> 10 -> 20) plus unrelated 40.
        graph.upsert_node(make_param_node(30, 3.0, vec![]))?;
        graph.upsert_node(make_param_node(10, 4.0, vec![NodeId(30)]))?;
        graph.upsert_node(make_param_node(20, 5.0, vec![NodeId(10)]))?;
        graph.upsert_node(make_param_node(40, 9.0, vec![]))?;
        graph.clear_dirty();
        assert!(graph.dirty_nodes().is_empty());

        let hash_20_before = graph
            .get(NodeId(20))
            .ok_or(PigError::NodeNotFound(NodeId(20)))?
            .content_hash;
        let hash_40_before = graph
            .get(NodeId(40))
            .ok_or(PigError::NodeNotFound(NodeId(40)))?
            .content_hash;
        let root_before = graph.root_hash();

        // Mutate upstream root 30; downstream closure {30, 10, 20} becomes dirty, 40 stays clean.
        graph.set_payload(
            NodeId(30),
            NodePayload::ScalarParam {
                value: 3.5,
                unit: "m".to_owned(),
            },
        )?;
        assert_eq!(graph.dirty_nodes().len(), 3);
        assert!(!graph.dirty_nodes().contains(&NodeId(40)));

        let order = graph.dirty_evaluation_order()?;
        assert_eq!(order, vec![NodeId(30), NodeId(10), NodeId(20)]);

        let hash_20_after = graph
            .get(NodeId(20))
            .ok_or(PigError::NodeNotFound(NodeId(20)))?
            .content_hash;
        let hash_40_after = graph
            .get(NodeId(40))
            .ok_or(PigError::NodeNotFound(NodeId(40)))?
            .content_hash;
        assert_ne!(hash_20_after, hash_20_before);
        assert_eq!(hash_40_after, hash_40_before);
        assert_ne!(graph.root_hash(), root_before);

        // Restoring original payload on 30 must reproduce the exact deterministic content hashes.
        graph.set_payload(
            NodeId(30),
            NodePayload::ScalarParam {
                value: 3.0,
                unit: "m".to_owned(),
            },
        )?;
        assert_eq!(
            graph
                .get(NodeId(20))
                .ok_or(PigError::NodeNotFound(NodeId(20)))?
                .content_hash,
            hash_20_before
        );
        assert_eq!(graph.root_hash(), root_before);
        assert_eq!(graph.revision(), RevisionId(6));
        Ok(())
    }

    #[test]
    fn rejects_non_finite_parameters_and_invalid_guids() {
        let mut graph = PigGraph::new();
        let bad_param = make_param_node(1, f64::NAN, vec![]);
        assert!(matches!(
            graph.upsert_node(bad_param),
            Err(PigError::InvalidParameter(_))
        ));

        let mut bad_guid_node = make_param_node(2, 1.0, vec![]);
        bad_guid_node.guid = ElementGuid("invalid".to_owned());
        assert!(matches!(
            graph.upsert_node(bad_guid_node),
            Err(PigError::InvalidGuid(_))
        ));
    }

    #[test]
    fn bim_context_view_filter_and_root_hash_tracking() -> Result<(), PigError> {
        use crate::bim_context::{
            DesignOption, DesignOptionFilter, DesignOptionId, DesignOptionSetId, NodeBimMeta,
            NodePhase, PhaseFilter, PhaseGraphicStatus, PhaseId, SharedCoordinates, ViewBimFilter,
            WorksetDefinition, WorksetId, WorksetLoadFilter, default_phases,
        };

        let mut graph = PigGraph::new();
        graph.set_phases(default_phases());
        let set_id = DesignOptionSetId(1);
        let opt_a = DesignOptionId(10);
        let opt_b = DesignOptionId(11);
        graph.set_design_options(vec![
            DesignOption {
                id: opt_a,
                set_id,
                name: "Option A".to_owned(),
                is_primary: true,
            },
            DesignOption {
                id: opt_b,
                set_id,
                name: "Option B".to_owned(),
                is_primary: false,
            },
        ]);
        graph.set_worksets(vec![
            WorksetDefinition {
                id: WorksetId::DEFAULT,
                name: "Default".to_owned(),
                open_by_default: true,
                editable_by: None,
            },
            WorksetDefinition {
                id: WorksetId(2),
                name: "Heavy Link".to_owned(),
                open_by_default: false,
                editable_by: None,
            },
        ]);

        graph.upsert_node(make_param_node(1, 1.0, vec![]))?;
        graph.upsert_node(make_param_node(2, 2.0, vec![]))?;
        graph.upsert_node(make_param_node(3, 3.0, vec![]))?;
        graph.upsert_node(make_param_node(4, 4.0, vec![]))?;

        // Node 1: Existing, Main Model, Default workset
        graph.set_node_bim_meta(
            NodeId(1),
            NodeBimMeta {
                phase: NodePhase {
                    created: PhaseId::EXISTING,
                    demolished: None,
                },
                design_option: None,
                workset: WorksetId::DEFAULT,
            },
        )?;
        // Node 2: Existing -> Demolished in New Construction, Main Model
        graph.set_node_bim_meta(
            NodeId(2),
            NodeBimMeta {
                phase: NodePhase {
                    created: PhaseId::EXISTING,
                    demolished: Some(PhaseId::NEW_CONSTRUCTION),
                },
                design_option: None,
                workset: WorksetId::DEFAULT,
            },
        )?;
        // Node 3: New, Option B, Default workset
        graph.set_node_bim_meta(
            NodeId(3),
            NodeBimMeta {
                phase: NodePhase::default(),
                design_option: Some(opt_b),
                workset: WorksetId::DEFAULT,
            },
        )?;
        // Node 4: New, Main Model, Workset 2 (not open by default)
        graph.set_node_bim_meta(
            NodeId(4),
            NodeBimMeta {
                phase: NodePhase::default(),
                design_option: None,
                workset: WorksetId(2),
            },
        )?;

        let filter = ViewBimFilter {
            view_phase: PhaseId::NEW_CONSTRUCTION,
            phase_filter: PhaseFilter::ShowAll,
            design_options: DesignOptionFilter::new().with_active(set_id, opt_b),
            workset_filter: WorksetLoadFilter::OpenByDefault,
        };
        let visible = graph.filter_nodes_for_view(&filter);
        assert_eq!(
            visible,
            vec![
                (NodeId(1), PhaseGraphicStatus::Existing),
                (NodeId(2), PhaseGraphicStatus::Demolished),
                (NodeId(3), PhaseGraphicStatus::New),
            ]
        );

        let hash_before = graph.root_hash();
        graph.set_shared_coords(SharedCoordinates {
            crs_epsg: Some(32632),
            project_base_point_m: [10.0, 20.0, 0.0],
            survey_point_m: [500_000.0, 4_500_000.0, 12.0],
            true_north_rad: 0.25,
        })?;
        assert_ne!(graph.root_hash(), hash_before);
        Ok(())
    }

    #[test]
    fn custom_msgpack_encode_decode_validation_and_deterministic_hash() -> Result<(), PigError> {
        #[derive(Debug, Clone, PartialEq, zerompk::ToMessagePack, zerompk::FromMessagePack)]
        struct BeamProfile {
            designation: String,
            depth_mm: f64,
            flange_mm: f64,
            grade: u32,
        }

        let spec = BeamProfile {
            designation: "IPE300".to_owned(),
            depth_mm: 300.0,
            flange_mm: 150.0,
            grade: 355,
        };
        let encoded = super::encode_msgpack(&spec)?;
        let decoded: BeamProfile = super::decode_msgpack(&encoded)?;
        assert_eq!(decoded, spec);

        let make_node = |bytes: Vec<u8>| PigNode {
            id: NodeId(77),
            guid: ElementGuid::from_seed(b"beam-ipe300-77"),
            name: "Beam-IPE300".to_owned(),
            kind: NodeKind::SolidFeature,
            inputs: Vec::new(),
            anchors: Vec::new(),
            payload: NodePayload::CustomMsgPack(bytes),
            content_hash: ContentHash::ZERO,
        };

        let mut g1 = PigGraph::new();
        g1.upsert_node(make_node(encoded.clone()))?;
        let mut g2 = PigGraph::new();
        g2.upsert_node(make_node(encoded.clone()))?;
        assert_eq!(g1.root_hash(), g2.root_hash());
        let h1 = g1
            .get(NodeId(77))
            .ok_or(PigError::NodeNotFound(NodeId(77)))?
            .content_hash;
        let h2 = g2
            .get(NodeId(77))
            .ok_or(PigError::NodeNotFound(NodeId(77)))?
            .content_hash;
        assert_eq!(h1, h2);

        // Mutating a single field changes both node content_hash and graph root_hash.
        let updated = BeamProfile { grade: 460, ..spec };
        let updated_bytes = super::encode_msgpack(&updated)?;
        g1.set_payload(NodeId(77), NodePayload::CustomMsgPack(updated_bytes))?;
        assert_ne!(g1.root_hash(), g2.root_hash());

        // Reject empty, truncated, trailing-byte, and non-finite payloads.
        assert!(
            g1.set_payload(NodeId(77), NodePayload::CustomMsgPack(Vec::new()))
                .is_err()
        );
        assert!(
            g1.set_payload(NodeId(77), NodePayload::CustomMsgPack(vec![0x93, 0x01]))
                .is_err()
        );
        assert!(
            g1.set_payload(NodeId(77), NodePayload::CustomMsgPack(vec![0x01, 0x02]))
                .is_err()
        );
        let nan_bytes = super::encode_msgpack(&f64::NAN)?;
        assert!(
            g1.set_payload(NodeId(77), NodePayload::CustomMsgPack(nan_bytes))
                .is_err()
        );
        let inf_bytes = super::encode_msgpack(&f64::INFINITY)?;
        assert!(
            g1.set_payload(NodeId(77), NodePayload::CustomMsgPack(inf_bytes))
                .is_err()
        );

        Ok(())
    }

    #[test]
    fn incremental_dirty_hashes_match_full_recompute_on_diamond_and_removals()
    -> Result<(), PigError> {
        let mut graph = PigGraph::new();
        // Diamond DAG: 1 -> {2, 3} -> 4 -> 5, plus dangling input 99 on 6, plus unrelated 7..=20.
        graph.upsert_node(make_param_node(1, 1.0, vec![]))?;
        graph.upsert_node(make_param_node(2, 2.0, vec![NodeId(1)]))?;
        graph.upsert_node(make_param_node(3, 3.0, vec![NodeId(1)]))?;
        graph.upsert_node(make_param_node(4, 4.0, vec![NodeId(2), NodeId(3)]))?;
        graph.upsert_node(make_param_node(5, 5.0, vec![NodeId(4)]))?;
        graph.upsert_node(make_param_node(6, 6.0, vec![NodeId(99)]))?;
        for id in 7..=20 {
            graph.upsert_node(make_param_node(id, id as f64, vec![]))?;
        }

        let assert_parity = |g: &PigGraph| -> Result<(), PigError> {
            let mut full = g.clone();
            full.recompute_hashes();
            assert_eq!(g.root_hash(), full.root_hash());
            for (&id, node) in g.nodes() {
                let full_node = full.get(id).ok_or(PigError::NodeNotFound(id))?;
                assert_eq!(node.content_hash, full_node.content_hash);
            }
            Ok(())
        };

        assert_parity(&graph)?;

        // Mutate root 1 -> updates 1, 2, 3, 4, 5 via dirty closure.
        graph.set_payload(
            NodeId(1),
            NodePayload::ScalarParam {
                value: 11.5,
                unit: "m".to_owned(),
            },
        )?;
        assert_parity(&graph)?;

        // Materialize previously dangling input 99 -> updates 99 and descendant 6.
        graph.upsert_node(make_param_node(99, 99.0, vec![]))?;
        assert_parity(&graph)?;

        // Remove 99 -> updates descendant 6 back to zero input hash.
        let _ = graph.remove_node(NodeId(99))?;
        assert_parity(&graph)?;

        // Remove branch 3 in diamond -> 4 and 5 recompute cleanly.
        let _ = graph.remove_node(NodeId(3))?;
        assert_parity(&graph)?;
        Ok(())
    }

    #[test]
    fn filter_nodes_for_view_with_cut_plane_excludes_raised_and_upper_walls() -> Result<(), PigError>
    {
        use crate::bim_context::{ViewBimFilter, default_phases};
        use crate::view::LevelCutPlaneFilter;

        let mut graph = PigGraph::new();
        graph.set_phases(default_phases());

        let make_wall = |id: u64, base_z: f64, height: f64| PigNode {
            id: NodeId(id),
            guid: ElementGuid::from_seed(format!("cut-wall-{id}").as_bytes()),
            name: format!("Wall-{id}"),
            kind: NodeKind::SolidFeature,
            inputs: Vec::new(),
            anchors: Vec::new(),
            payload: NodePayload::CustomJson(serde_json::json!({
                "start": [0.0, 0.0],
                "end": [5.0, 0.0],
                "base_elevation_m": base_z,
                "height_m": height,
                "thickness_m": 0.2,
            })),
            content_hash: ContentHash::ZERO,
        };

        // Node 1: Level 01 full wall [0.0, 3.0]
        // Node 2: Level 01 raised bulkhead wall [2.0, 3.0] (above 1.2m cut plane)
        // Node 3: Level 02 wall [3.2, 6.2]
        // Node 4: Floor furniture [0.0, 0.75] (below 1.2m cut plane)
        graph.upsert_node(make_wall(1, 0.0, 3.0))?;
        graph.upsert_node(make_wall(2, 2.0, 1.0))?;
        graph.upsert_node(make_wall(3, 3.2, 3.0))?;
        graph.upsert_node(PigNode {
            id: NodeId(4),
            guid: ElementGuid::from_seed(b"cut-desk-4"),
            name: "Desk".to_owned(),
            kind: NodeKind::SolidFeature,
            inputs: Vec::new(),
            anchors: Vec::new(),
            payload: NodePayload::BoxSolid {
                origin: [1.0, 1.0, 0.0],
                size: [1.6, 0.8, 0.75],
            },
            content_hash: ContentHash::ZERO,
        })?;

        let filter = ViewBimFilter::default();
        let fp_cut = LevelCutPlaneFilter::for_floor_plan(0.0);
        assert_eq!(
            graph.filter_nodes_for_view_with_cut_plane(&filter, &fp_cut),
            vec![NodeId(1), NodeId(4)]
        );

        let rcp_cut = LevelCutPlaneFilter {
            level_elevation_m: 0.0,
            cut_offset_m: 1.5,
            top_offset_m: 3.1,
            bottom_offset_m: 1.5,
            look_up: true,
        };
        assert_eq!(
            graph.filter_nodes_for_view_with_cut_plane(&filter, &rcp_cut),
            vec![NodeId(1), NodeId(2)]
        );
        Ok(())
    }
}
