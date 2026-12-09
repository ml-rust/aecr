//! GPU-ready `SceneMesh<R>` extraction from `PigSnapshot`, `CadrGeometryCache`, `ifcr::geom::MeshBuffer`,
//! `SpatialDiffSession`, `VerificationPipeline`, and selection sets.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use aecr_ai::{DiffReviewStatus, SpatialDiffSession};
use aecr_pig::{
    CadrGeometryCache, Command, DiagnosticSeverity, Mat4, NodeId, NodePayload, PigError, PigNode,
    PigSnapshot, VerificationPipeline, VerificationState,
};
use cadr::brep::BrepModel;
use cadr::hlr::{Aabb3, tessellate_solid_occluders};
use ifcr::geom::MeshBuffer;
use numr::dtype::DType;
use numr::runtime::Runtime;
use numr::tensor::Tensor;
use serde::{Deserialize, Serialize};

use crate::error::ViewError;
use crate::math::{cross3, dot3, is_finite3, mul_mat4, sub3, transform_point3_f64};
use crate::picking::{SceneBvh, SceneTriangle};

const DEFAULT_CHORD_TOL_M: f64 = 0.01;
const IDENTITY_MAT4_F64: Mat4 = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];
const IDENTITY_FLAT_F32: [f32; 16] = [
    1.0, 0.0, 0.0, 0.0, //
    0.0, 1.0, 0.0, 0.0, //
    0.0, 0.0, 1.0, 0.0, //
    0.0, 0.0, 0.0, 1.0,
];

/// Bit 31 flag packed into [`SceneMesh::instance_states`] so hidden instances skip rasterization.
pub const INSTANCE_FLAG_HIDDEN: u32 = 1 << 31;

/// O(1) per-instance visibility filter applied during scene extraction, picking, and culling.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum VisibilityMode {
    /// All instances are visible.
    #[default]
    All,
    /// Only instances whose [`NodeId`] appears in the allow-list are visible (O(1) isolate).
    AllowList(HashSet<NodeId>),
    /// All instances except those whose [`NodeId`] appears in the deny-list are visible.
    DenyList(HashSet<NodeId>),
}

impl VisibilityMode {
    /// Returns `true` when `id` is visible under this filter in O(1) expected time.
    #[inline]
    pub fn is_visible(&self, id: NodeId) -> bool {
        match self {
            Self::All => true,
            Self::AllowList(allowed) => allowed.contains(&id),
            Self::DenyList(denied) => !denied.contains(&id),
        }
    }

    /// Returns `true` when `id` is hidden under this filter in O(1) expected time.
    #[inline]
    pub fn is_hidden(&self, id: NodeId) -> bool {
        !self.is_visible(id)
    }

    /// Returns [`INSTANCE_FLAG_HIDDEN`] when `id` is hidden, or `0` when visible.
    #[inline]
    pub fn hidden_flag(&self, id: NodeId) -> u32 {
        if self.is_visible(id) {
            0
        } else {
            INSTANCE_FLAG_HIDDEN
        }
    }
}

/// Returns `true` when `packed_state` (from [`SceneMesh::instance_states`]) carries [`INSTANCE_FLAG_HIDDEN`].
#[inline]
pub const fn is_hidden_flag(packed_state: i32) -> bool {
    ((packed_state as u32) & INSTANCE_FLAG_HIDDEN) != 0
}

#[inline]
fn pack_instance_state(
    overlay: OverlayState,
    node_id: NodeId,
    visibility: Option<&VisibilityMode>,
) -> i32 {
    let flag = visibility.map_or(0, |mode| mode.hidden_flag(node_id));
    ((overlay as u32) | flag) as i32
}

/// Visual overlay state assigned per element instance in [`SceneMesh`].
///
/// Priority order:
/// `Selected > FailingCheck > Deleted > Added > Modified > BorrowedByPeer > BorrowedBySelf > Unchanged`.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum OverlayState {
    /// Committed element with no pending diff, verification error, borrow lease, or selection.
    #[default]
    Unchanged = 0,
    /// Element newly proposed by an active staged spatial diff group.
    Added = 1,
    /// Existing element mutated by an active staged spatial diff group.
    Modified = 2,
    /// Existing element marked for removal by an active staged spatial diff group.
    Deleted = 3,
    /// Element currently selected in the viewport.
    Selected = 4,
    /// Element carrying an active unwaived `Error` diagnostic in [`VerificationPipeline`].
    FailingCheck = 5,
    /// Element leased by the active user (subtle emerald/teal ownership tint).
    BorrowedBySelf = 6,
    /// Element leased by a remote collaborator (warm amber/coral peer-lock tint).
    BorrowedByPeer = 7,
}

impl OverlayState {
    /// Returns the numeric display priority
    /// (`Selected > FailingCheck > Deleted > Added > Modified > BorrowedByPeer > BorrowedBySelf > Unchanged`).
    #[inline]
    pub const fn priority(self) -> u8 {
        match self {
            Self::Unchanged => 0,
            Self::BorrowedBySelf => 1,
            Self::BorrowedByPeer => 2,
            Self::Modified => 3,
            Self::Added => 4,
            Self::Deleted => 5,
            Self::FailingCheck => 6,
            Self::Selected => 7,
        }
    }

    /// Returns whichever of `self` and `other` has higher display priority.
    #[inline]
    pub const fn max_priority(self, other: Self) -> Self {
        if other.priority() > self.priority() {
            other
        } else {
            self
        }
    }
}

impl Ord for OverlayState {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        self.priority().cmp(&other.priority())
    }
}

impl PartialOrd for OverlayState {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Device-resident triangulated viewport scene backed by `numr::Tensor<R>` buffers.
#[derive(Debug, Clone)]
pub struct SceneMesh<R: Runtime> {
    /// Vertex positions `[N, 3]` (`DType::F32`), optionally shifted by `origin_shift_m`.
    pub positions: Tensor<R>,
    /// Outward unit vertex normals `[N, 3]` (`DType::F32`).
    pub normals: Tensor<R>,
    /// Triangle vertex indices `[M, 3]` (`DType::I32`).
    pub indices: Tensor<R>,
    /// Instance index in `0..K` owning each vertex (`[N]`, `DType::I32`).
    pub vertex_instance: Tensor<R>,
    /// Column-major 4x4 model-to-shifted-world matrices `[K, 4, 4]` (`DType::F32`).
    pub instance_transforms: Tensor<R>,
    /// Per-instance [`OverlayState`] discriminants `[K]` (`DType::I32`), with bit 31 ([`INSTANCE_FLAG_HIDDEN`]) set when hidden.
    pub instance_states: Tensor<R>,
    /// PIG node or IFC element identifier per instance (`K`).
    pub instance_nodes: Vec<NodeId>,
    /// Tight world-space bounding box across all instances in unshifted meters (`f64`).
    pub world_bounds: Aabb3,
    /// Geodetic origin shift subtracted in `f64` before uploading `F32` GPU coordinates.
    pub origin_shift_m: [f64; 3],
}

impl<R: Runtime> SceneMesh<R> {
    /// Returns the total vertex count `N`.
    #[inline]
    pub fn vertex_count(&self) -> usize {
        self.positions.shape().first().copied().unwrap_or(0)
    }

    /// Returns the total triangle count `M`.
    #[inline]
    pub fn triangle_count(&self) -> usize {
        self.indices.shape().first().copied().unwrap_or(0)
    }

    /// Returns the total instance count `K`.
    #[inline]
    pub fn instance_count(&self) -> usize {
        self.instance_nodes.len()
    }

    /// Returns `true` when the mesh contains zero renderable triangles or instances.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.vertex_count() == 0 || self.triangle_count() == 0 || self.instance_count() == 0
    }
}

/// Builder assembling a [`SceneMesh`] (and optional [`SceneBvh`]) from PIG, B-Rep, IFC, diff,
/// verification, and selection sources.
#[derive(Debug, Clone, Copy)]
pub struct SceneBuilder<'a> {
    snapshot: &'a PigSnapshot,
    cadr_cache: &'a CadrGeometryCache,
    diff_session: Option<&'a SpatialDiffSession>,
    verification: Option<&'a VerificationPipeline>,
    selected: Option<&'a BTreeSet<NodeId>>,
    visibility: Option<&'a VisibilityMode>,
    ifcr_node_map: Option<&'a BTreeMap<u64, NodeId>>,
    origin_shift_m: [f64; 3],
    chord_tol_m: f64,
}

impl<'a> SceneBuilder<'a> {
    /// Creates a [`SceneBuilder`] over a committed [`PigSnapshot`] and [`CadrGeometryCache`].
    pub const fn new(snapshot: &'a PigSnapshot, cadr_cache: &'a CadrGeometryCache) -> Self {
        Self {
            snapshot,
            cadr_cache,
            diff_session: None,
            verification: None,
            selected: None,
            visibility: None,
            ifcr_node_map: None,
            origin_shift_m: [0.0; 3],
            chord_tol_m: DEFAULT_CHORD_TOL_M,
        }
    }

    /// Attaches an active [`SpatialDiffSession`] for `Added`/`Modified`/`Deleted` diff previews.
    #[must_use]
    pub const fn with_diff_session(mut self, session: &'a SpatialDiffSession) -> Self {
        self.diff_session = Some(session);
        self
    }

    /// Attaches a [`VerificationPipeline`] to highlight unwaived `Error` nodes as [`OverlayState::FailingCheck`].
    #[must_use]
    pub const fn with_verification(mut self, pipeline: &'a VerificationPipeline) -> Self {
        self.verification = Some(pipeline);
        self
    }

    /// Attaches the currently selected [`NodeId`] set (`OverlayState::Selected`).
    #[must_use]
    pub const fn with_selected(mut self, selected: &'a BTreeSet<NodeId>) -> Self {
        self.selected = Some(selected);
        self
    }

    /// Attaches an O(1) [`VisibilityMode`] filter setting [`INSTANCE_FLAG_HIDDEN`] on hidden instances.
    #[must_use]
    pub const fn with_visibility(mut self, mode: &'a VisibilityMode) -> Self {
        self.visibility = Some(mode);
        self
    }

    /// Sets the `f64` world origin shift subtracted before narrowing GPU coordinates to `F32`.
    #[must_use]
    pub const fn with_origin_shift(mut self, origin_shift_m: [f64; 3]) -> Self {
        self.origin_shift_m = origin_shift_m;
        self
    }

    /// Sets the B-Rep tessellation chord tolerance in meters (must be positive and finite).
    #[must_use]
    pub const fn with_chord_tol(mut self, chord_tol_m: f64) -> Self {
        self.chord_tol_m = chord_tol_m;
        self
    }

    /// Maps `ifcr::geom::MeshBuffer::element_ids` STEP `#id` values to PIG [`NodeId`]s.
    #[must_use]
    pub const fn with_ifcr_node_map(mut self, map: &'a BTreeMap<u64, NodeId>) -> Self {
        self.ifcr_node_map = Some(map);
        self
    }

    /// Attaches an `ifcr::geom::MeshBuffer` federated mesh batch to merge into the scene.
    #[must_use]
    pub const fn with_ifcr_mesh<R: Runtime<DType = DType>>(
        self,
        ifcr_mesh: &'a MeshBuffer<R>,
    ) -> SceneBuilderWithMesh<'a, R> {
        SceneBuilderWithMesh {
            inner: self,
            ifcr_mesh,
        }
    }

    /// Builds a [`SceneMesh`] on `device` from the configured PIG/B-Rep/diff/verification sources.
    pub fn build<R: Runtime<DType = DType>>(
        &self,
        device: &R::Device,
    ) -> Result<SceneMesh<R>, ViewError> {
        let (mesh, _) = build_internal::<R>(self, None, device, false)?;
        Ok(mesh)
    }

    /// Builds both [`SceneMesh`] and a world-space `f64` [`SceneBvh`] without GPU readback.
    pub fn build_with_bvh<R: Runtime<DType = DType>>(
        &self,
        device: &R::Device,
    ) -> Result<(SceneMesh<R>, SceneBvh), ViewError> {
        let (mesh, bvh) = build_internal::<R>(self, None, device, true)?;
        Ok((mesh, bvh.unwrap_or_else(|| SceneBvh::build(Vec::new()))))
    }
}

/// [`SceneBuilder`] bound to an explicit `ifcr::geom::MeshBuffer`.
#[derive(Debug, Clone, Copy)]
pub struct SceneBuilderWithMesh<'a, R: Runtime> {
    inner: SceneBuilder<'a>,
    ifcr_mesh: &'a MeshBuffer<R>,
}

impl<'a, R: Runtime<DType = DType>> SceneBuilderWithMesh<'a, R> {
    /// Builds a [`SceneMesh`] combining PIG solids and the attached [`MeshBuffer`].
    pub fn build(&self, device: &R::Device) -> Result<SceneMesh<R>, ViewError> {
        let (mesh, _) = build_internal::<R>(&self.inner, Some(self.ifcr_mesh), device, false)?;
        Ok(mesh)
    }

    /// Builds both [`SceneMesh`] and [`SceneBvh`] from PIG solids and the attached [`MeshBuffer`].
    pub fn build_with_bvh(
        &self,
        device: &R::Device,
    ) -> Result<(SceneMesh<R>, SceneBvh), ViewError> {
        let (mesh, bvh) = build_internal::<R>(&self.inner, Some(self.ifcr_mesh), device, true)?;
        Ok((mesh, bvh.unwrap_or_else(|| SceneBvh::build(Vec::new()))))
    }
}

struct OverlaySets {
    added: BTreeSet<NodeId>,
    modified: BTreeSet<NodeId>,
    removed: BTreeSet<NodeId>,
    failing: BTreeSet<NodeId>,
    diff_mutated: BTreeSet<NodeId>,
}

impl OverlaySets {
    fn classify(&self, node_id: NodeId, selected: Option<&BTreeSet<NodeId>>) -> OverlayState {
        let mut state = OverlayState::Unchanged;
        if self.modified.contains(&node_id) {
            state = state.max_priority(OverlayState::Modified);
        }
        if self.added.contains(&node_id) {
            state = state.max_priority(OverlayState::Added);
        }
        if self.removed.contains(&node_id) {
            state = state.max_priority(OverlayState::Deleted);
        }
        if self.failing.contains(&node_id) {
            state = state.max_priority(OverlayState::FailingCheck);
        }
        if selected.is_some_and(|s| s.contains(&node_id)) {
            state = state.max_priority(OverlayState::Selected);
        }
        state
    }
}

struct HostSceneBuffers {
    positions: Vec<f32>,
    normals: Vec<f32>,
    indices: Vec<i32>,
    vertex_instance: Vec<i32>,
    instance_transforms: Vec<f32>,
    instance_states: Vec<i32>,
    instance_nodes: Vec<NodeId>,
    world_bounds: Aabb3,
    bvh_tris: Vec<SceneTriangle>,
}

impl HostSceneBuffers {
    fn new() -> Self {
        Self {
            positions: Vec::new(),
            normals: Vec::new(),
            indices: Vec::new(),
            vertex_instance: Vec::new(),
            instance_transforms: Vec::new(),
            instance_states: Vec::new(),
            instance_nodes: Vec::new(),
            world_bounds: Aabb3::EMPTY,
            bvh_tris: Vec::new(),
        }
    }

    fn upload<R: Runtime<DType = DType>>(
        self,
        device: &R::Device,
        origin_shift_m: [f64; 3],
    ) -> Result<SceneMesh<R>, ViewError> {
        let n = self.positions.len() / 3;
        let m = self.indices.len() / 3;
        let k = self.instance_nodes.len();

        let (positions, normals, vertex_instance) = if n == 0 {
            (
                Tensor::<R>::empty(&[0, 3], DType::F32, device)?,
                Tensor::<R>::empty(&[0, 3], DType::F32, device)?,
                Tensor::<R>::empty(&[0], DType::I32, device)?,
            )
        } else {
            (
                Tensor::<R>::from_slice(&self.positions, &[n, 3], device)?,
                Tensor::<R>::from_slice(&self.normals, &[n, 3], device)?,
                Tensor::<R>::from_slice(&self.vertex_instance, &[n], device)?,
            )
        };

        let indices = if m == 0 {
            Tensor::<R>::empty(&[0, 3], DType::I32, device)?
        } else {
            Tensor::<R>::from_slice(&self.indices, &[m, 3], device)?
        };

        let (instance_transforms, instance_states) = if k == 0 {
            (
                Tensor::<R>::empty(&[0, 4, 4], DType::F32, device)?,
                Tensor::<R>::empty(&[0], DType::I32, device)?,
            )
        } else {
            (
                Tensor::<R>::from_slice(&self.instance_transforms, &[k, 4, 4], device)?,
                Tensor::<R>::from_slice(&self.instance_states, &[k], device)?,
            )
        };

        Ok(SceneMesh {
            positions,
            normals,
            indices,
            vertex_instance,
            instance_transforms,
            instance_states,
            instance_nodes: self.instance_nodes,
            world_bounds: self.world_bounds,
            origin_shift_m,
        })
    }
}

fn build_internal<R: Runtime<DType = DType>>(
    builder: &SceneBuilder<'_>,
    ifcr_mesh: Option<&MeshBuffer<R>>,
    device: &R::Device,
    build_bvh: bool,
) -> Result<(SceneMesh<R>, Option<SceneBvh>), ViewError> {
    if !is_finite3(builder.origin_shift_m) {
        return Err(ViewError::InvalidScene(
            "origin_shift_m must have finite coordinates".to_owned(),
        ));
    }
    if !builder.chord_tol_m.is_finite() || builder.chord_tol_m <= 0.0 {
        return Err(ViewError::InvalidScene(format!(
            "chord_tol_m must be positive and finite, got {}",
            builder.chord_tol_m
        )));
    }

    let (working_nodes, overlays) = collect_working_nodes_and_overlays(
        builder.snapshot,
        builder.diff_session,
        builder.verification,
    );
    let placement_mats = compute_world_placements_f64(working_nodes.as_ref())?;

    let mut host = HostSceneBuffers::new();
    append_pig_solids(
        builder,
        working_nodes.as_ref(),
        &placement_mats,
        &overlays,
        build_bvh,
        &mut host,
    )?;

    if let Some(mb) = ifcr_mesh {
        validate_mesh_buffer(mb)?;
        let zero_shift = builder.origin_shift_m == [0.0; 3];
        let zero_copy_eligible = host.instance_nodes.is_empty()
            && !build_bvh
            && !mb.is_empty()
            && mb.positions.dtype() == DType::F32
            && mb.normals.dtype() == DType::F32
            && zero_shift
            && mb.positions.is_contiguous()
            && mb.positions.offset() == 0
            && mb.normals.is_contiguous()
            && mb.normals.offset() == 0
            && mb.indices.is_contiguous()
            && mb.indices.offset() == 0
            && mb.vertex_element.is_contiguous()
            && mb.vertex_element.offset() == 0;

        if zero_copy_eligible {
            let mesh = build_zero_copy_ifcr_scene(
                mb,
                builder.ifcr_node_map,
                &overlays,
                builder.selected,
                builder.visibility,
                device,
            )?;
            return Ok((mesh, None));
        }

        append_ifcr_mesh(builder, mb, &overlays, build_bvh, &mut host)?;
    }

    let bvh = if build_bvh {
        Some(SceneBvh::build(std::mem::take(&mut host.bvh_tris)))
    } else {
        None
    };
    let mesh = host.upload(device, builder.origin_shift_m)?;
    Ok((mesh, bvh))
}

fn collect_working_nodes_and_overlays<'a>(
    snapshot: &'a PigSnapshot,
    diff_session: Option<&SpatialDiffSession>,
    verification: Option<&VerificationPipeline>,
) -> (Cow<'a, BTreeMap<NodeId, PigNode>>, OverlaySets) {
    let mut working_nodes = Cow::Borrowed(&snapshot.nodes);

    let mut added = BTreeSet::new();
    let mut modified = BTreeSet::new();
    let mut removed = BTreeSet::new();
    let mut diff_mutated = BTreeSet::new();

    if let Some(session) = diff_session {
        for group in session.groups() {
            if group.status == DiffReviewStatus::Rejected {
                continue;
            }
            added.extend(group.added_nodes.iter().copied());
            modified.extend(group.modified_nodes.iter().copied());
            removed.extend(group.removed_nodes.iter().copied());
            diff_mutated.extend(group.added_nodes.iter().copied());
            diff_mutated.extend(group.modified_nodes.iter().copied());

            for cmd in &group.commands {
                match cmd {
                    Command::UpsertNode { node } => {
                        working_nodes.to_mut().insert(node.id, node.clone());
                        diff_mutated.insert(node.id);
                    }
                    Command::SetPayload { id, payload } => {
                        if working_nodes.contains_key(id)
                            && let Some(existing) = working_nodes.to_mut().get_mut(id)
                        {
                            existing.payload = payload.clone();
                            diff_mutated.insert(*id);
                        }
                    }
                    Command::RemoveNode { id } => {
                        if !snapshot.nodes.contains_key(id) && working_nodes.contains_key(id) {
                            working_nodes.to_mut().remove(id);
                        }
                    }
                    Command::AttachAnchor { .. }
                    | Command::RehostOrphan { .. }
                    | Command::ResolveConstraintConflict { .. }
                    | Command::SetSharedCoordinates { .. }
                    | Command::SetMaterialOverride { .. } => {}
                }
            }
        }
    }

    let mut failing = BTreeSet::new();
    if let Some(pipeline) = verification {
        for rec in pipeline.records().values() {
            let waived = matches!(&rec.waiver, Some(w) if w.revision == snapshot.revision);
            if rec.state == VerificationState::FreshFail && !waived {
                for diag in &rec.diagnostics {
                    if diag.severity == DiagnosticSeverity::Error
                        && let Some(node_id) = diag.node
                    {
                        failing.insert(node_id);
                    }
                }
            }
        }
    }

    (
        working_nodes,
        OverlaySets {
            added,
            modified,
            removed,
            failing,
            diff_mutated,
        },
    )
}

fn compute_world_placements_f64(
    nodes: &BTreeMap<NodeId, PigNode>,
) -> Result<BTreeMap<NodeId, Mat4>, ViewError> {
    let mut locals: BTreeMap<NodeId, (Option<NodeId>, Mat4)> = BTreeMap::new();
    for (&id, node) in nodes {
        if let NodePayload::Placement { parent, matrix } = node.payload {
            locals.insert(id, (parent, matrix));
        }
    }

    let mut resolved: BTreeMap<NodeId, Mat4> = BTreeMap::new();
    let mut visiting: HashSet<NodeId> = HashSet::new();
    for &id in locals.keys() {
        let _ = resolve_one_placement(id, &locals, nodes, &mut visiting, &mut resolved)?;
    }
    Ok(resolved)
}

fn resolve_one_placement(
    id: NodeId,
    locals: &BTreeMap<NodeId, (Option<NodeId>, Mat4)>,
    nodes: &BTreeMap<NodeId, PigNode>,
    visiting: &mut HashSet<NodeId>,
    resolved: &mut BTreeMap<NodeId, Mat4>,
) -> Result<Mat4, ViewError> {
    if let Some(&mat) = resolved.get(&id) {
        return Ok(mat);
    }
    let Some(&(parent_opt, local_mat)) = locals.get(&id) else {
        if nodes.contains_key(&id) {
            return Err(ViewError::Pig(PigError::InvalidParameter(format!(
                "placement node references non-Placement parent {id}"
            ))));
        }
        return Err(ViewError::Pig(PigError::NodeNotFound(id)));
    };

    visiting.insert(id);
    let world_mat = match parent_opt {
        None => local_mat,
        Some(parent_id) => {
            if visiting.contains(&parent_id) {
                return Err(ViewError::Pig(PigError::CycleDetected {
                    from: id,
                    to: parent_id,
                }));
            }
            let parent_world = resolve_one_placement(parent_id, locals, nodes, visiting, resolved)?;
            mul_mat4(parent_world, local_mat)
        }
    };
    visiting.remove(&id);
    resolved.insert(id, world_mat);
    Ok(world_mat)
}

fn append_pig_solids(
    builder: &SceneBuilder<'_>,
    working_nodes: &BTreeMap<NodeId, PigNode>,
    placement_mats: &BTreeMap<NodeId, Mat4>,
    overlays: &OverlaySets,
    build_bvh: bool,
    host: &mut HostSceneBuffers,
) -> Result<(), ViewError> {
    let cadr_cache = builder.cadr_cache;
    let selected = builder.selected;
    let origin_shift_m = builder.origin_shift_m;
    let chord_tol_m = builder.chord_tol_m;
    for (&node_id, node) in working_nodes {
        let is_solid = matches!(
            node.payload,
            NodePayload::BoxSolid { .. } | NodePayload::CylinderSolid { .. }
        );
        if !is_solid {
            continue;
        }

        let placement_mat = node
            .inputs
            .iter()
            .find_map(|input_id| placement_mats.get(input_id).copied());
        let has_placement = placement_mat.is_some();
        let world_mat = placement_mat.unwrap_or(IDENTITY_MAT4_F64);

        let mut temp_model = None;
        let (model_ref, solid_id) = if !overlays.diff_mutated.contains(&node_id)
            && node.content_hash != aecr_pig::ContentHash::ZERO
            && let Some(cached) = cadr_cache.get(node.content_hash)
        {
            (&cached.model, cached.solid)
        } else {
            let mut model = BrepModel::new();
            let sid = match &node.payload {
                NodePayload::BoxSolid { origin, size } => model.make_box(*origin, *size)?,
                NodePayload::CylinderSolid {
                    origin,
                    axis,
                    radius,
                    height,
                } => model.make_cylinder(*origin, *axis, *radius, *height)?,
                _ => continue,
            };
            let inserted = temp_model.insert(model);
            (&*inserted, sid)
        };

        let tris = tessellate_solid_occluders(model_ref, solid_id, chord_tol_m, None)?;
        let inst_idx_usize = host.instance_nodes.len();
        let inst_idx = i32::try_from(inst_idx_usize).map_err(|_| {
            ViewError::InvalidScene("instance count exceeds i32 capacity".to_owned())
        })?;
        host.instance_nodes.push(node_id);

        let state = overlays.classify(node_id, selected);
        host.instance_states
            .push(pack_instance_state(state, node_id, builder.visibility));

        if has_placement {
            let shifted_mat = shift_mat4_f64(world_mat, origin_shift_m);
            host.instance_transforms
                .extend_from_slice(&flatten_mat4_f32(shifted_mat));
        } else {
            host.instance_transforms
                .extend_from_slice(&IDENTITY_FLAT_F32);
        }

        for tri in tris {
            let e1 = sub3(tri.v1, tri.v0);
            let e2 = sub3(tri.v2, tri.v0);
            let n = cross3(e1, e2);
            let n_len = dot3(n, n).sqrt();
            if !n_len.is_finite() || n_len <= 1e-15 {
                continue;
            }
            let local_nrm = [
                (n[0] / n_len) as f32,
                (n[1] / n_len) as f32,
                (n[2] / n_len) as f32,
            ];

            let w0 = transform_point3_f64(world_mat, tri.v0);
            let w1 = transform_point3_f64(world_mat, tri.v1);
            let w2 = transform_point3_f64(world_mat, tri.v2);
            host.world_bounds.expand_point(w0);
            host.world_bounds.expand_point(w1);
            host.world_bounds.expand_point(w2);

            if build_bvh {
                let tri_idx = u32::try_from(host.bvh_tris.len()).map_err(|_| {
                    ViewError::InvalidScene("triangle count exceeds u32 capacity".to_owned())
                })?;
                host.bvh_tris
                    .push(SceneTriangle::new(w0, w1, w2, node_id, tri_idx));
            }

            let next_v = host.positions.len() / 3;
            if i32::try_from(next_v + 2).is_err() {
                return Err(ViewError::InvalidScene(
                    "vertex count exceeds i32 capacity".to_owned(),
                ));
            }
            let base_v = next_v as i32;
            for local_v in [tri.v0, tri.v1, tri.v2] {
                let gpu_v = if has_placement {
                    [local_v[0] as f32, local_v[1] as f32, local_v[2] as f32]
                } else {
                    [
                        (local_v[0] - origin_shift_m[0]) as f32,
                        (local_v[1] - origin_shift_m[1]) as f32,
                        (local_v[2] - origin_shift_m[2]) as f32,
                    ]
                };
                host.positions.extend_from_slice(&gpu_v);
                host.normals.extend_from_slice(&local_nrm);
                host.vertex_instance.push(inst_idx);
            }
            host.indices
                .extend_from_slice(&[base_v, base_v + 1, base_v + 2]);
        }
    }
    Ok(())
}

fn validate_mesh_buffer<R: Runtime<DType = DType>>(mb: &MeshBuffer<R>) -> Result<(), ViewError> {
    let n = mb.vertex_count();
    let m = mb.triangle_count();
    let k = mb.element_count();
    let dtype = mb.positions.dtype();
    if !matches!(dtype, DType::F32 | DType::F64) {
        return Err(ViewError::InvalidScene(format!(
            "MeshBuffer positions dtype must be F32 or F64, got {dtype}"
        )));
    }
    if mb.positions.shape() != [n, 3] || mb.normals.shape() != [n, 3] || mb.normals.dtype() != dtype
    {
        return Err(ViewError::InvalidScene(
            "MeshBuffer positions and normals must have matching [N, 3] shape and dtype".to_owned(),
        ));
    }
    if mb.indices.shape() != [m, 3] || mb.indices.dtype() != DType::I32 {
        return Err(ViewError::InvalidScene(
            "MeshBuffer indices must have shape [M, 3] and dtype I32".to_owned(),
        ));
    }
    if mb.vertex_element.shape() != [n] || mb.vertex_element.dtype() != DType::I32 {
        return Err(ViewError::InvalidScene(
            "MeshBuffer vertex_element must have shape [N] and dtype I32".to_owned(),
        ));
    }
    if mb.aabbs.shape() != [k, 6] || mb.aabbs.dtype() != dtype {
        return Err(ViewError::InvalidScene(
            "MeshBuffer aabbs must have shape [K, 6] and matching float dtype".to_owned(),
        ));
    }
    Ok(())
}

fn build_zero_copy_ifcr_scene<R: Runtime<DType = DType>>(
    mb: &MeshBuffer<R>,
    node_map: Option<&BTreeMap<u64, NodeId>>,
    overlays: &OverlaySets,
    selected: Option<&BTreeSet<NodeId>>,
    visibility: Option<&VisibilityMode>,
    device: &R::Device,
) -> Result<SceneMesh<R>, ViewError> {
    let k = mb.element_count();
    let mut instance_nodes = Vec::with_capacity(k);
    let mut instance_states = Vec::with_capacity(k);
    let mut instance_transforms = Vec::with_capacity(k * 16);

    for &elem_id in &mb.element_ids {
        let node_id = node_map
            .and_then(|map| map.get(&elem_id).copied())
            .unwrap_or(NodeId(elem_id));
        let state = overlays.classify(node_id, selected);
        instance_nodes.push(node_id);
        instance_states.push(pack_instance_state(state, node_id, visibility));
        instance_transforms.extend_from_slice(&IDENTITY_FLAT_F32);
    }

    let aabbs_f32: Vec<f32> = mb.aabbs.try_to_vec()?;
    let mut world_bounds = Aabb3::EMPTY;
    for chunk in aabbs_f32.as_chunks::<6>().0 {
        world_bounds.expand_point([
            f64::from(chunk[0]),
            f64::from(chunk[1]),
            f64::from(chunk[2]),
        ]);
        world_bounds.expand_point([
            f64::from(chunk[3]),
            f64::from(chunk[4]),
            f64::from(chunk[5]),
        ]);
    }

    let instance_transforms_t = Tensor::<R>::from_slice(&instance_transforms, &[k, 4, 4], device)?;
    let instance_states_t = Tensor::<R>::from_slice(&instance_states, &[k], device)?;

    Ok(SceneMesh {
        positions: mb.positions.clone(),
        normals: mb.normals.clone(),
        indices: mb.indices.clone(),
        vertex_instance: mb.vertex_element.clone(),
        instance_transforms: instance_transforms_t,
        instance_states: instance_states_t,
        instance_nodes,
        world_bounds,
        origin_shift_m: [0.0; 3],
    })
}

fn append_ifcr_mesh<R: Runtime<DType = DType>>(
    builder: &SceneBuilder<'_>,
    mb: &MeshBuffer<R>,
    overlays: &OverlaySets,
    build_bvh: bool,
    host: &mut HostSceneBuffers,
) -> Result<(), ViewError> {
    let node_map = builder.ifcr_node_map;
    let selected = builder.selected;
    let origin_shift_m = builder.origin_shift_m;
    let k = mb.element_count();
    if k == 0 && mb.vertex_count() == 0 {
        return Ok(());
    }

    let base_instance = host.instance_nodes.len();
    let base_vertex = host.positions.len() / 3;
    let n = mb.vertex_count();
    let m = mb.triangle_count();

    let mut elem_nodes = Vec::with_capacity(k);
    for &elem_id in &mb.element_ids {
        let node_id = node_map
            .and_then(|map| map.get(&elem_id).copied())
            .unwrap_or(NodeId(elem_id));
        elem_nodes.push(node_id);
        host.instance_nodes.push(node_id);
        let state = overlays.classify(node_id, selected);
        host.instance_states
            .push(pack_instance_state(state, node_id, builder.visibility));
        host.instance_transforms
            .extend_from_slice(&IDENTITY_FLAT_F32);
    }

    enum HostPositions {
        F32(Vec<f32>),
        F64(Vec<f64>),
    }

    impl HostPositions {
        fn len(&self) -> usize {
            match self {
                Self::F32(v) => v.len(),
                Self::F64(v) => v.len(),
            }
        }

        #[inline]
        fn point(&self, vertex_idx: usize) -> [f64; 3] {
            let off = vertex_idx * 3;
            match self {
                Self::F32(v) => [
                    f64::from(v[off]),
                    f64::from(v[off + 1]),
                    f64::from(v[off + 2]),
                ],
                Self::F64(v) => [v[off], v[off + 1], v[off + 2]],
            }
        }
    }

    let positions = match mb.positions.dtype() {
        DType::F32 => HostPositions::F32(mb.positions.try_to_vec::<f32>()?),
        DType::F64 => HostPositions::F64(mb.positions.try_to_vec::<f64>()?),
        other => {
            return Err(ViewError::InvalidScene(format!(
                "unsupported MeshBuffer positions dtype {other}"
            )));
        }
    };
    let nrm_f32: Vec<f32> = match mb.normals.dtype() {
        DType::F32 => mb.normals.try_to_vec::<f32>()?,
        DType::F64 => mb
            .normals
            .try_to_vec::<f64>()?
            .into_iter()
            .map(|v| v as f32)
            .collect(),
        other => {
            return Err(ViewError::InvalidScene(format!(
                "unsupported MeshBuffer normals dtype {other}"
            )));
        }
    };
    let idx_i32: Vec<i32> = mb.indices.try_to_vec()?;
    let v_elem_i32: Vec<i32> = mb.vertex_element.try_to_vec()?;

    if positions.len() != n * 3
        || nrm_f32.len() != n * 3
        || v_elem_i32.len() != n
        || idx_i32.len() != m * 3
    {
        return Err(ViewError::InvalidScene(
            "MeshBuffer tensor readback lengths do not match declared dimensions".to_owned(),
        ));
    }

    let mut world_pos = Vec::with_capacity(if build_bvh { n } else { 0 });
    for (v_idx, &raw_el) in v_elem_i32.iter().enumerate().take(n) {
        let p = positions.point(v_idx);
        host.world_bounds.expand_point(p);
        if build_bvh {
            world_pos.push(p);
        }
        host.positions.push((p[0] - origin_shift_m[0]) as f32);
        host.positions.push((p[1] - origin_shift_m[1]) as f32);
        host.positions.push((p[2] - origin_shift_m[2]) as f32);

        let n_off = v_idx * 3;
        host.normals.extend_from_slice(&nrm_f32[n_off..n_off + 3]);

        let el = usize::try_from(raw_el).map_err(|_| {
            ViewError::InvalidScene(format!("negative MeshBuffer vertex_element {raw_el}"))
        })?;
        if el >= k {
            return Err(ViewError::InvalidScene(format!(
                "MeshBuffer vertex_element {el} out of bounds for {k} elements"
            )));
        }
        let global_inst = i32::try_from(base_instance + el).map_err(|_| {
            ViewError::InvalidScene("combined instance count exceeds i32 capacity".to_owned())
        })?;
        host.vertex_instance.push(global_inst);
    }

    let base_v_i32 = i32::try_from(base_vertex)
        .map_err(|_| ViewError::InvalidScene("vertex count exceeds i32 capacity".to_owned()))?;
    if n > 0 && i32::try_from(base_vertex + n - 1).is_err() {
        return Err(ViewError::InvalidScene(
            "vertex count exceeds i32 capacity".to_owned(),
        ));
    }
    for (tri_i, tri_idx) in idx_i32.as_chunks::<3>().0.iter().enumerate() {
        let l0 = usize::try_from(tri_idx[0]).map_err(|_| {
            ViewError::InvalidScene(format!("negative MeshBuffer index {}", tri_idx[0]))
        })?;
        let l1 = usize::try_from(tri_idx[1]).map_err(|_| {
            ViewError::InvalidScene(format!("negative MeshBuffer index {}", tri_idx[1]))
        })?;
        let l2 = usize::try_from(tri_idx[2]).map_err(|_| {
            ViewError::InvalidScene(format!("negative MeshBuffer index {}", tri_idx[2]))
        })?;
        if l0 >= n || l1 >= n || l2 >= n {
            return Err(ViewError::InvalidScene(format!(
                "MeshBuffer triangle {tri_i} index out of bounds for {n} vertices"
            )));
        }
        host.indices.extend_from_slice(&[
            base_v_i32 + tri_idx[0],
            base_v_i32 + tri_idx[1],
            base_v_i32 + tri_idx[2],
        ]);

        if build_bvh && tri_i < m {
            let el = usize::try_from(v_elem_i32[l0]).map_err(|_| {
                ViewError::InvalidScene(format!(
                    "negative MeshBuffer vertex_element {}",
                    v_elem_i32[l0]
                ))
            })?;
            let node_id = elem_nodes[el];
            let global_tri = u32::try_from(host.bvh_tris.len()).map_err(|_| {
                ViewError::InvalidScene("triangle count exceeds u32 capacity".to_owned())
            })?;
            host.bvh_tris.push(SceneTriangle::new(
                world_pos[l0],
                world_pos[l1],
                world_pos[l2],
                node_id,
                global_tri,
            ));
        }
    }

    Ok(())
}

#[inline]
fn shift_mat4_f64(mut m: Mat4, origin_shift_m: [f64; 3]) -> Mat4 {
    m[3][0] -= origin_shift_m[0];
    m[3][1] -= origin_shift_m[1];
    m[3][2] -= origin_shift_m[2];
    m
}

#[inline]
fn flatten_mat4_f32(m: Mat4) -> [f32; 16] {
    [
        m[0][0] as f32,
        m[0][1] as f32,
        m[0][2] as f32,
        m[0][3] as f32,
        m[1][0] as f32,
        m[1][1] as f32,
        m[1][2] as f32,
        m[1][3] as f32,
        m[2][0] as f32,
        m[2][1] as f32,
        m[2][2] as f32,
        m[2][3] as f32,
        m[3][0] as f32,
        m[3][1] as f32,
        m[3][2] as f32,
        m[3][3] as f32,
    ]
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet, HashSet};

    use aecr_ai::SpatialDiffSession;
    use aecr_pig::{
        ActorId, CadrGeometryCache, CheckKind, Command, CommandBus, ContentHash, Diagnostic,
        DiagnosticSeverity, ElementGuid, NodeId, NodeKind, NodePayload, PigNode,
        VerificationPipeline, VerificationTier,
    };
    use ifcr::geom::HostMeshChunk;
    use numr::dtype::DType;
    use numr::runtime::cpu::{CpuDevice, CpuRuntime};

    use super::{INSTANCE_FLAG_HIDDEN, OverlayState, SceneBuilder, VisibilityMode, is_hidden_flag};
    use crate::error::ViewError;
    use crate::section::SectionBox;

    fn box_node(id: u64, origin: [f64; 3], size: [f64; 3]) -> PigNode {
        PigNode {
            id: NodeId(id),
            guid: ElementGuid::from_seed(&id.to_le_bytes()),
            name: format!("box_{id}"),
            kind: NodeKind::SolidFeature,
            inputs: Vec::new(),
            anchors: Vec::new(),
            payload: NodePayload::BoxSolid { origin, size },
            content_hash: ContentHash::ZERO,
        }
    }

    #[test]
    fn scene_builder_cpu_tensors_overlay_priority_and_world_bounds() -> Result<(), ViewError> {
        // Priority check: Selected > FailingCheck > Deleted > Added > Modified > Unchanged.
        assert!(OverlayState::Selected > OverlayState::FailingCheck);
        assert!(OverlayState::FailingCheck > OverlayState::Deleted);
        assert!(OverlayState::Deleted > OverlayState::Added);
        assert!(OverlayState::Added > OverlayState::Modified);
        assert!(OverlayState::Modified > OverlayState::Unchanged);

        let mut bus = CommandBus::new();
        // Committed boxes 1..=6 covering every overlay priority tier:
        // 1 -> Unchanged
        // 2 -> Modified
        // 3 -> Deleted (also modified earlier, Deleted must win)
        // 4 -> FailingCheck (also modified, FailingCheck must win)
        // 5 -> Selected (also FailingCheck + Deleted, Selected must win)
        for id in 1_u64..=5 {
            let x0 = (id - 1) as f64 * 3.0;
            let _ = bus.apply(
                ActorId::new("eng"),
                id * 10,
                Command::UpsertNode {
                    node: box_node(id, [x0, 0.0, 0.0], [1.0, 1.0, 1.0]),
                },
            )?;
        }

        let snapshot = bus.snapshot();
        let mut cache = CadrGeometryCache::new();
        let _ = cache.eval_dirty(bus.graph())?;

        // Stage diffs: modify 2 and 4; remove 3 and 5; add 6.
        let mut diff = SpatialDiffSession::new();
        let _ = diff.stage_commands(
            "modify-and-add".to_owned(),
            vec![
                Command::SetPayload {
                    id: NodeId(2),
                    payload: NodePayload::BoxSolid {
                        origin: [3.0, 0.0, 0.0],
                        size: [2.0, 1.0, 1.0],
                    },
                },
                Command::SetPayload {
                    id: NodeId(4),
                    payload: NodePayload::BoxSolid {
                        origin: [9.0, 0.0, 0.0],
                        size: [1.0, 1.0, 1.0],
                    },
                },
                Command::RemoveNode { id: NodeId(3) },
                Command::RemoveNode { id: NodeId(5) },
                Command::UpsertNode {
                    node: box_node(6, [15.0, 0.0, 0.0], [2.0, 2.0, 3.0]),
                },
            ],
            &bus,
            None,
            None,
        )?;

        // Rejected group must NOT pollute the overlay.
        let rejected_id = diff
            .stage_commands(
                "rejected-change".to_owned(),
                vec![Command::RemoveNode { id: NodeId(1) }],
                &bus,
                None,
                None,
            )?
            .id;
        diff.reject_group(rejected_id)
            .map_err(|e| ViewError::InvalidScene(e.to_string()))?;

        // Failing verification diagnostics on NodeId(4) and NodeId(5).
        let mut pipeline = VerificationPipeline::new();
        pipeline.register_check(CheckKind::BrepRebuild, VerificationTier::Tier1Commit);
        assert!(pipeline.record_result(
            CheckKind::BrepRebuild,
            snapshot.revision,
            snapshot.revision,
            vec![
                Diagnostic {
                    node: Some(NodeId(4)),
                    code: "FAIL_4".to_owned(),
                    message: "clash".to_owned(),
                    severity: DiagnosticSeverity::Error,
                },
                Diagnostic {
                    node: Some(NodeId(5)),
                    code: "FAIL_5".to_owned(),
                    message: "clash".to_owned(),
                    severity: DiagnosticSeverity::Error,
                },
            ],
        ));

        let mut selected = BTreeSet::new();
        selected.insert(NodeId(5));

        let device = CpuDevice::new();
        let (scene, bvh) = SceneBuilder::new(&snapshot, &cache)
            .with_diff_session(&diff)
            .with_verification(&pipeline)
            .with_selected(&selected)
            .build_with_bvh::<CpuRuntime>(&device)?;

        assert_eq!(scene.instance_count(), 6);
        assert_eq!(
            scene.instance_nodes,
            vec![
                NodeId(1),
                NodeId(2),
                NodeId(3),
                NodeId(4),
                NodeId(5),
                NodeId(6),
            ]
        );

        let n = scene.vertex_count();
        let m = scene.triangle_count();
        let k = scene.instance_count();
        assert_eq!(scene.positions.shape(), &[n, 3]);
        assert_eq!(scene.positions.dtype(), DType::F32);
        assert_eq!(scene.normals.shape(), &[n, 3]);
        assert_eq!(scene.normals.dtype(), DType::F32);
        assert_eq!(scene.indices.shape(), &[m, 3]);
        assert_eq!(scene.indices.dtype(), DType::I32);
        assert_eq!(scene.vertex_instance.shape(), &[n]);
        assert_eq!(scene.vertex_instance.dtype(), DType::I32);
        assert_eq!(scene.instance_transforms.shape(), &[k, 4, 4]);
        assert_eq!(scene.instance_transforms.dtype(), DType::F32);
        assert_eq!(scene.instance_states.shape(), &[k]);
        assert_eq!(scene.instance_states.dtype(), DType::I32);

        let states: Vec<i32> = scene.instance_states.try_to_vec()?;
        assert_eq!(
            states,
            vec![
                OverlayState::Unchanged as u32 as i32,
                OverlayState::Modified as u32 as i32,
                OverlayState::Deleted as u32 as i32,
                OverlayState::FailingCheck as u32 as i32,
                OverlayState::Selected as u32 as i32,
                OverlayState::Added as u32 as i32,
            ]
        );

        // Box 6 reaches x = 17.0, y = 2.0, z = 3.0.
        assert!((scene.world_bounds.min[0] - 0.0).abs() < 1e-9);
        assert!((scene.world_bounds.max[0] - 17.0).abs() < 1e-9);
        assert!((scene.world_bounds.max[1] - 2.0).abs() < 1e-9);
        assert!((scene.world_bounds.max[2] - 3.0).abs() < 1e-9);
        assert_eq!(bvh.triangle_count(), m);

        // Verify zero-copy / merged MeshBuffer support too.
        let chunk = HostMeshChunk {
            positions_f32: vec![
                20.0, 0.0, 0.0, //
                21.0, 0.0, 0.0, //
                20.0, 1.0, 0.0,
            ],
            normals_f32: vec![0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0],
            indices_i32: vec![0, 1, 2],
            aabbs_f32: vec![20.0, 0.0, 0.0, 21.0, 1.0, 0.0],
            element_ids: vec![77],
            vertex_element: vec![0, 0, 0],
            placement_slots: vec![u32::MAX],
        };
        let mb = chunk.upload::<CpuRuntime>(&device)?;
        let mut ifcr_map = BTreeMap::new();
        ifcr_map.insert(77, NodeId(77));

        let empty_bus = CommandBus::new();
        let empty_snap = empty_bus.snapshot();
        let empty_cache = CadrGeometryCache::new();
        let ifcr_only = SceneBuilder::new(&empty_snap, &empty_cache)
            .with_ifcr_node_map(&ifcr_map)
            .with_ifcr_mesh(&mb)
            .build(&device)?;
        assert_eq!(ifcr_only.instance_nodes, vec![NodeId(77)]);
        assert!(ifcr_only.positions.shares_storage_with(&mb.positions));
        assert!(SectionBox::from_aabb(scene.world_bounds).is_ok());
        Ok(())
    }

    #[test]
    fn visibility_mode_allow_deny_and_scene_builder_hidden_flag() -> Result<(), ViewError> {
        let mut bus = CommandBus::new();
        for id in 1_u64..=3 {
            let x0 = (id - 1) as f64 * 2.0;
            let _ = bus.apply(
                ActorId::new("eng"),
                id,
                Command::UpsertNode {
                    node: box_node(id, [x0, 0.0, 0.0], [1.0, 1.0, 1.0]),
                },
            )?;
        }
        let snapshot = bus.snapshot();
        let mut cache = CadrGeometryCache::new();
        let _ = cache.eval_dirty(bus.graph())?;

        let mut selected = BTreeSet::new();
        selected.insert(NodeId(1));

        let allow = VisibilityMode::AllowList(HashSet::from([NodeId(2)]));
        assert!(!allow.is_visible(NodeId(1)));
        assert!(allow.is_visible(NodeId(2)));
        assert!(!allow.is_visible(NodeId(3)));
        assert_eq!(allow.hidden_flag(NodeId(1)), INSTANCE_FLAG_HIDDEN);
        assert_eq!(allow.hidden_flag(NodeId(2)), 0);

        let deny = VisibilityMode::DenyList(HashSet::from([NodeId(2)]));
        assert!(deny.is_visible(NodeId(1)));
        assert!(!deny.is_visible(NodeId(2)));
        assert!(VisibilityMode::All.is_visible(NodeId(2)));

        let device = CpuDevice::new();
        let scene = SceneBuilder::new(&snapshot, &cache)
            .with_selected(&selected)
            .with_visibility(&allow)
            .build::<CpuRuntime>(&device)?;

        let states: Vec<i32> = scene.instance_states.try_to_vec()?;
        assert_eq!(states.len(), 3);
        assert!(is_hidden_flag(states[0]));
        assert!(!is_hidden_flag(states[1]));
        assert!(is_hidden_flag(states[2]));

        // Overlay bits remain intact underneath bit 31 hidden flag.
        assert_eq!(
            (states[0] as u32) & !INSTANCE_FLAG_HIDDEN,
            OverlayState::Selected as u32
        );
        assert_eq!(
            (states[1] as u32) & !INSTANCE_FLAG_HIDDEN,
            OverlayState::Unchanged as u32
        );

        // Zero-copy IFCR path also respects with_visibility.
        let chunk = HostMeshChunk {
            positions_f32: vec![
                0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, //
                5.0, 0.0, 0.0, 6.0, 0.0, 0.0, 5.0, 1.0, 0.0,
            ],
            normals_f32: [0.0_f32, 0.0, 1.0].repeat(6),
            indices_i32: vec![0, 1, 2, 3, 4, 5],
            aabbs_f32: vec![
                0.0, 0.0, 0.0, 1.0, 1.0, 0.0, //
                5.0, 0.0, 0.0, 6.0, 1.0, 0.0,
            ],
            element_ids: vec![2, 99],
            vertex_element: vec![0, 0, 0, 1, 1, 1],
            placement_slots: vec![u32::MAX, u32::MAX],
        };
        let mb = chunk.upload::<CpuRuntime>(&device)?;
        let empty_bus = CommandBus::new();
        let empty_snap = empty_bus.snapshot();
        let empty_cache = CadrGeometryCache::new();
        let ifcr_scene = SceneBuilder::new(&empty_snap, &empty_cache)
            .with_visibility(&allow)
            .with_ifcr_mesh(&mb)
            .build(&device)?;
        let ifcr_states: Vec<i32> = ifcr_scene.instance_states.try_to_vec()?;
        assert!(!is_hidden_flag(ifcr_states[0]));
        assert!(is_hidden_flag(ifcr_states[1]));

        let wgsl = include_str!("shaders/aecr.wgsl");
        assert!(wgsl.contains("0x80000000u"));
        assert!(wgsl.contains("vec4<f32>(2.0, 2.0, 2.0, 1.0)"));
        Ok(())
    }

    #[test]
    fn borrow_overlay_states_discriminants_and_priority() {
        assert_eq!(OverlayState::BorrowedBySelf as u32, 6);
        assert_eq!(OverlayState::BorrowedByPeer as u32, 7);

        assert!(OverlayState::Selected > OverlayState::FailingCheck);
        assert!(OverlayState::FailingCheck > OverlayState::BorrowedByPeer);
        assert!(OverlayState::FailingCheck > OverlayState::BorrowedBySelf);
        assert!(OverlayState::Selected > OverlayState::BorrowedByPeer);
        assert!(OverlayState::Selected > OverlayState::BorrowedBySelf);
        assert!(OverlayState::Modified > OverlayState::BorrowedByPeer);
        assert!(OverlayState::BorrowedByPeer > OverlayState::BorrowedBySelf);
        assert!(OverlayState::BorrowedBySelf > OverlayState::Unchanged);
        assert!(OverlayState::BorrowedByPeer > OverlayState::Unchanged);

        assert_eq!(
            OverlayState::Unchanged.max_priority(OverlayState::BorrowedBySelf),
            OverlayState::BorrowedBySelf
        );
        assert_eq!(
            OverlayState::BorrowedBySelf.max_priority(OverlayState::BorrowedByPeer),
            OverlayState::BorrowedByPeer
        );
        assert_eq!(
            OverlayState::BorrowedByPeer.max_priority(OverlayState::FailingCheck),
            OverlayState::FailingCheck
        );
        assert_eq!(
            OverlayState::BorrowedByPeer.max_priority(OverlayState::Selected),
            OverlayState::Selected
        );

        let wgsl = include_str!("shaders/aecr.wgsl");
        assert!(wgsl.contains("case 6u:"));
        assert!(wgsl.contains("case 7u:"));
    }
}
