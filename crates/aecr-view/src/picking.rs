//! 12-bin SAH BVH, two-level instanced TLAS/BLAS picking, frustum culling, and `SectionBox` filtering.

use aecr_pig::{Mat4, NodeId};
use cadr::hlr::Aabb3;
use numr::dtype::DType;
use numr::runtime::Runtime;
use serde::{Deserialize, Serialize};

use crate::camera::{OrbitCamera, Ray3};
use crate::error::ViewError;
use crate::math::{
    cross3, dot3, invert_mat4_f64, is_finite3, sub3, transform_aabb_f64, transform_point3_f64,
    transform_vector3_f64,
};
use crate::scene::{SceneMesh, VisibilityMode};
use crate::section::SectionBox;

const SAH_BINS: usize = 12;
const LEAF_MAX_TRIS: usize = 4;
const LEAF_FORCE_SPLIT_THRESHOLD: usize = 16;

/// Stable identifier of a [`MeshProto`] shared across [`TlasInstance`]s.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct MeshProtoId(
    /// Raw `u32` prototype identifier.
    pub u32,
);

/// Local-space `f64` triangle primitive stored inside a [`MeshProto`] and [`Blas`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LocalTriangle {
    /// First vertex in prototype-local meters.
    pub v0: [f64; 3],
    /// Second vertex in prototype-local meters.
    pub v1: [f64; 3],
    /// Third vertex in prototype-local meters.
    pub v2: [f64; 3],
    /// Zero-based triangle index inside the owning [`MeshProto`].
    pub triangle_index: u32,
    /// Triangle centroid `(v0 + v1 + v2) / 3.0` in prototype-local meters.
    pub centroid: [f64; 3],
    /// Tight prototype-local bounding box of this triangle.
    pub aabb: Aabb3,
}

impl LocalTriangle {
    /// Constructs a [`LocalTriangle`] and precomputes its centroid and bounding box.
    #[inline]
    pub fn new(v0: [f64; 3], v1: [f64; 3], v2: [f64; 3], triangle_index: u32) -> Self {
        let centroid = [
            (v0[0] + v1[0] + v2[0]) / 3.0,
            (v0[1] + v1[1] + v2[1]) / 3.0,
            (v0[2] + v1[2] + v2[2]) / 3.0,
        ];
        let aabb = Aabb3::from_points(&[v0, v1, v2]);
        Self {
            v0,
            v1,
            v2,
            triangle_index,
            centroid,
            aabb,
        }
    }
}

/// Reusable local-space triangle prototype shared across one or more [`TlasInstance`]s.
#[derive(Debug, Clone, PartialEq)]
pub struct MeshProto {
    /// Stable prototype identifier.
    pub id: MeshProtoId,
    /// Prototype-local triangles.
    pub triangles: Vec<LocalTriangle>,
}

impl MeshProto {
    /// Creates a [`MeshProto`] from an identifier and prototype-local triangles.
    pub fn new(id: MeshProtoId, triangles: Vec<LocalTriangle>) -> Self {
        Self { id, triangles }
    }

    /// Computes the tight prototype-local bounding box enclosing all triangles.
    pub fn local_aabb(&self) -> Aabb3 {
        let mut aabb = Aabb3::EMPTY;
        for tri in &self.triangles {
            aabb = aabb.union(tri.aabb);
        }
        aabb
    }
}

/// Bottom-level 12-bin SAH BVH over a single [`MeshProto`]'s local-space triangles.
#[derive(Debug, Clone)]
pub struct Blas {
    /// Prototype identifier matching the source [`MeshProto`].
    pub proto_id: MeshProtoId,
    nodes: Vec<BvhNode>,
    triangles: Vec<LocalTriangle>,
}

impl Blas {
    /// Builds a 12-bin SAH [`Blas`] over `proto.triangles`.
    pub fn build(proto: &MeshProto) -> Self {
        let mut triangles = proto.triangles.clone();
        let nodes = build_bvh(&mut triangles);
        Self {
            proto_id: proto.id,
            nodes,
            triangles,
        }
    }

    /// Returns the number of indexed local-space triangles.
    #[inline]
    pub fn triangle_count(&self) -> usize {
        self.triangles.len()
    }

    /// Returns the root prototype-local bounding box, or `None` when empty.
    #[inline]
    pub fn local_bounds(&self) -> Option<Aabb3> {
        self.nodes.first().map(|n| n.aabb)
    }

    #[inline]
    fn intersect_ray(
        &self,
        local_origin: [f64; 3],
        local_dir: [f64; 3],
        t_min: f64,
        t_max: f64,
    ) -> Option<(f64, u32)> {
        let mut best: Option<(f64, u32)> = None;
        traverse_ray_bvh(
            &self.nodes,
            local_origin,
            local_dir,
            t_min,
            t_max,
            |start, end, best_t| {
                for tri in &self.triangles[start..end] {
                    if let Some(t) = ray_triangle(
                        local_origin,
                        local_dir,
                        tri.v0,
                        tri.v1,
                        tri.v2,
                        t_min,
                        *best_t,
                    ) {
                        *best_t = t;
                        best = Some((t, tri.triangle_index));
                    }
                }
            },
        );
        best
    }

    fn closest_point_world(
        &self,
        point: [f64; 3],
        model_to_world: Mat4,
        node_id: NodeId,
        best_dist_sq: &mut f64,
        best_hit: &mut Option<ClosestSurfaceHit>,
    ) {
        if self.nodes.is_empty() {
            return;
        }
        let root_aabb = transform_aabb_f64(model_to_world, self.nodes[0].aabb);
        let root_dist_sq = aabb_distance_sq(&root_aabb, point);
        let root_ok = if best_hit.is_some() {
            root_dist_sq < *best_dist_sq
        } else {
            root_dist_sq <= *best_dist_sq
        };
        if !root_ok {
            return;
        }

        let mut stack = TraversalStack::new((0usize, root_dist_sq));
        while let Some((b_idx, b_dist_sq)) = stack.pop() {
            if best_hit.is_some() {
                if b_dist_sq >= *best_dist_sq {
                    continue;
                }
            } else if b_dist_sq > *best_dist_sq {
                continue;
            }

            let b_node = self.nodes[b_idx];
            if b_node.count > 0 {
                let start = b_node.right_or_first as usize;
                let end = start + b_node.count as usize;
                for tri in &self.triangles[start..end] {
                    let w0 = transform_point3_f64(model_to_world, tri.v0);
                    let w1 = transform_point3_f64(model_to_world, tri.v1);
                    let w2 = transform_point3_f64(model_to_world, tri.v2);
                    evaluate_triangle_closest(
                        point,
                        w0,
                        w1,
                        w2,
                        node_id,
                        tri.triangle_index,
                        best_dist_sq,
                        best_hit,
                    );
                }
            } else {
                let left = b_idx + 1;
                let right = b_node.right_or_first as usize;
                let left_aabb = transform_aabb_f64(model_to_world, self.nodes[left].aabb);
                let right_aabb = transform_aabb_f64(model_to_world, self.nodes[right].aabb);
                let dl = aabb_distance_sq(&left_aabb, point);
                let dr = aabb_distance_sq(&right_aabb, point);
                let keep_l = if best_hit.is_some() {
                    dl < *best_dist_sq
                } else {
                    dl <= *best_dist_sq
                };
                let keep_r = if best_hit.is_some() {
                    dr < *best_dist_sq
                } else {
                    dr <= *best_dist_sq
                };
                match (keep_l, keep_r) {
                    (true, true) => {
                        if dl <= dr {
                            stack.push((right, dr));
                            stack.push((left, dl));
                        } else {
                            stack.push((left, dl));
                            stack.push((right, dr));
                        }
                    }
                    (true, false) => stack.push((left, dl)),
                    (false, true) => stack.push((right, dr)),
                    (false, false) => {}
                }
            }
        }
    }
}

/// World-space instance entry referencing a shared [`Blas`] in [`TwoLevelBvh::blas_pool`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TlasInstance {
    /// Owning PIG node or IFC element identifier.
    pub node_id: NodeId,
    /// Zero-based index into [`TwoLevelBvh::blas_pool`].
    pub blas_idx: u32,
    /// Column-major `4x4` model-to-world transform in `f64`.
    pub model_to_world: [[f64; 4]; 4],
    /// Column-major `4x4` world-to-local inverse transform in `f64`.
    pub world_to_local: [[f64; 4]; 4],
    /// Tight world-space bounding box of this transformed instance.
    pub world_aabb: Aabb3,
}

impl TlasInstance {
    /// Constructs a [`TlasInstance`] by inverting `model_to_world` and transforming `local_aabb`.
    pub fn from_transform(
        node_id: NodeId,
        blas_idx: u32,
        model_to_world: Mat4,
        local_aabb: Aabb3,
    ) -> Result<Self, ViewError> {
        let world_to_local = invert_mat4_f64(model_to_world).ok_or_else(|| {
            ViewError::InvalidScene(format!(
                "singular or non-finite model_to_world transform for node {node_id}"
            ))
        })?;
        let world_aabb = transform_aabb_f64(model_to_world, local_aabb);
        Ok(Self {
            node_id,
            blas_idx,
            model_to_world,
            world_to_local,
            world_aabb,
        })
    }

    /// Constructs a [`TlasInstance`] for a pure world-space translation in meters.
    pub fn from_translation(
        node_id: NodeId,
        blas_idx: u32,
        translation_m: [f64; 3],
        local_aabb: Aabb3,
    ) -> Result<Self, ViewError> {
        if !is_finite3(translation_m) {
            return Err(ViewError::InvalidScene(format!(
                "translation must have finite coordinates for node {node_id}"
            )));
        }
        let [tx, ty, tz] = translation_m;
        let model_to_world = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [tx, ty, tz, 1.0],
        ];
        let world_to_local = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [-tx, -ty, -tz, 1.0],
        ];
        let world_aabb = if local_aabb.is_empty() {
            Aabb3::EMPTY
        } else {
            Aabb3 {
                min: [
                    local_aabb.min[0] + tx,
                    local_aabb.min[1] + ty,
                    local_aabb.min[2] + tz,
                ],
                max: [
                    local_aabb.max[0] + tx,
                    local_aabb.max[1] + ty,
                    local_aabb.max[2] + tz,
                ],
            }
        };
        Ok(Self {
            node_id,
            blas_idx,
            model_to_world,
            world_to_local,
            world_aabb,
        })
    }
}

#[derive(Debug, Clone, Copy)]
struct TlasLeaf {
    aabb: Aabb3,
    node_id: NodeId,
    orig_idx: u32,
}

/// Top-level 12-bin SAH BVH over world-space [`TlasInstance`] bounding boxes.
#[derive(Debug, Clone)]
pub struct Tlas {
    nodes: Vec<BvhNode>,
    leaves: Vec<TlasLeaf>,
    instances: Vec<TlasInstance>,
}

impl Tlas {
    /// Builds a 12-bin SAH [`Tlas`] over `instances`, retaining original instance order in [`Self::instances`].
    pub fn build(instances: Vec<TlasInstance>) -> Self {
        let mut leaves: Vec<TlasLeaf> = instances
            .iter()
            .enumerate()
            .filter(|(_, inst)| !inst.world_aabb.is_empty())
            .map(|(i, inst)| TlasLeaf {
                aabb: inst.world_aabb,
                node_id: inst.node_id,
                orig_idx: u32::try_from(i).unwrap_or(u32::MAX),
            })
            .collect();
        let nodes = build_bvh(&mut leaves);
        Self {
            nodes,
            leaves,
            instances,
        }
    }

    /// Returns the number of indexed instances.
    #[inline]
    pub fn instance_count(&self) -> usize {
        self.instances.len()
    }

    /// Returns the root world-space bounding box across all instances, or `None` when empty.
    #[inline]
    pub fn root_bounds(&self) -> Option<Aabb3> {
        self.nodes.first().map(|n| n.aabb)
    }

    /// Returns the slice of [`TlasInstance`] descriptors in original input order.
    #[inline]
    pub fn instances(&self) -> &[TlasInstance] {
        &self.instances
    }
}

/// Two-level acceleration structure combining a world-space [`Tlas`] with a shared [`Blas`] pool.
#[derive(Debug, Clone)]
pub struct TwoLevelBvh {
    /// Top-level BVH over instanced world-space bounding boxes.
    pub tlas: Tlas,
    /// Pool of bottom-level BVHs, one per unique [`MeshProto`].
    pub blas_pool: Vec<Blas>,
}

impl TwoLevelBvh {
    /// Builds one SAH [`Blas`] per [`MeshProto`] in `protos` and one SAH [`Tlas`] over `instances`.
    pub fn build(protos: &[MeshProto], instances: Vec<TlasInstance>) -> Self {
        let blas_pool = protos.iter().map(Blas::build).collect();
        let tlas = Tlas::build(instances);
        Self { tlas, blas_pool }
    }

    /// Returns the total instance count indexed by [`Self::tlas`].
    #[inline]
    pub fn instance_count(&self) -> usize {
        self.tlas.instance_count()
    }

    /// Returns the root world-space bounding box, or `None` when empty.
    #[inline]
    pub fn root_bounds(&self) -> Option<Aabb3> {
        self.tlas.root_bounds()
    }

    /// Traverses [`Self::tlas`] in world `f64`, transforms surviving rays into local space by
    /// `world_to_local` without normalizing `dir` (preserving `t`), and tests [`Blas`] triangles
    /// using exact `f64` Möller-Trumbore intersection.
    pub fn pick_ray(
        &self,
        origin: [f64; 3],
        dir: [f64; 3],
        section: Option<&SectionBox>,
        visibility: Option<&VisibilityMode>,
    ) -> Option<PickHit> {
        if self.tlas.nodes.is_empty()
            || !is_finite3(origin)
            || !is_finite3(dir)
            || norm_sq3(dir) == 0.0
        {
            return None;
        }
        if let Some(VisibilityMode::AllowList(allowed)) = visibility
            && allowed.is_empty()
        {
            return None;
        }

        let (eff_min, eff_max) = match section {
            Some(sbox) => {
                let (lo, hi) = sbox.clip_ray_raw(origin, dir, 0.0, f64::INFINITY)?;
                ((lo - 1e-11).max(0.0), hi + 1e-11)
            }
            None => (0.0, f64::INFINITY),
        };
        if eff_min > eff_max {
            return None;
        }

        let dir_eps = 1e-15 * norm3(dir);
        let mut best_hit: Option<PickHit> = None;

        traverse_ray_bvh(
            &self.tlas.nodes,
            origin,
            dir,
            eff_min,
            eff_max,
            |start, end, best_t| {
                for leaf in &self.tlas.leaves[start..end] {
                    if let Some(vis) = visibility
                        && !vis.is_visible(leaf.node_id)
                    {
                        continue;
                    }
                    if ray_intersects_aabb(origin, dir, dir_eps, &leaf.aabb, eff_min, *best_t)
                        .is_none()
                    {
                        continue;
                    }
                    let Some(inst) = self.tlas.instances.get(leaf.orig_idx as usize) else {
                        continue;
                    };
                    let Some(blas) = self.blas_pool.get(inst.blas_idx as usize) else {
                        continue;
                    };
                    let local_origin = transform_point3_f64(inst.world_to_local, origin);
                    let local_dir = transform_vector3_f64(inst.world_to_local, dir);
                    if !is_finite3(local_origin) || !is_finite3(local_dir) {
                        continue;
                    }
                    if let Some((t, tri_idx)) =
                        blas.intersect_ray(local_origin, local_dir, eff_min, *best_t)
                    {
                        *best_t = t;
                        best_hit = Some(PickHit {
                            node_id: inst.node_id,
                            hit_point: [
                                origin[0] + dir[0] * t,
                                origin[1] + dir[1] * t,
                                origin[2] + dir[2] * t,
                            ],
                            distance: t,
                            triangle_index: tri_idx,
                        });
                    }
                }
            },
        );

        best_hit
    }

    /// Picks the closest visible triangle along a unit [`Ray3`], filtered by `section` and `visibility`.
    pub fn pick(
        &self,
        ray: &Ray3,
        section: Option<&SectionBox>,
        visibility: Option<&VisibilityMode>,
    ) -> Option<PickHit> {
        self.pick_ray(ray.origin, ray.direction, section, visibility)
    }

    /// Casts a picking ray from pixel `(screen_x, screen_y)` and returns the closest visible hit.
    #[allow(clippy::too_many_arguments)]
    pub fn pick_from_screen(
        &self,
        camera: &OrbitCamera,
        screen_x: f64,
        screen_y: f64,
        viewport_w: f64,
        viewport_h: f64,
        section: Option<&SectionBox>,
        visibility: Option<&VisibilityMode>,
    ) -> Result<Option<PickHit>, ViewError> {
        let ray = camera.screen_to_world_ray(screen_x, screen_y, viewport_w, viewport_h)?;
        Ok(self.pick(&ray, section, visibility))
    }

    /// Returns original instance indices (`0..instance_count`) overlapping the 6 inward frustum
    /// `planes` (`nx*x + ny*y + nz*z + d >= 0`) and passing optional `visibility` filtering.
    pub fn cull_frustum(
        &self,
        planes: &[[f64; 4]; 6],
        visibility: Option<&VisibilityMode>,
    ) -> Vec<u32> {
        if self.tlas.nodes.is_empty() || !planes_are_finite(planes) {
            return Vec::new();
        }
        if let Some(VisibilityMode::AllowList(allowed)) = visibility
            && allowed.is_empty()
        {
            return Vec::new();
        }

        let mut visible = Vec::new();
        let mut stack = TraversalStack::new((0usize, false));

        while let Some((node_idx, inherited_inside)) = stack.pop() {
            let node = self.tlas.nodes[node_idx];
            let node_inside = if inherited_inside {
                true
            } else {
                match classify_aabb_frustum(&node.aabb, planes) {
                    FrustumRelation::Outside => continue,
                    FrustumRelation::Intersect => false,
                    FrustumRelation::Inside => true,
                }
            };

            if node.count > 0 {
                let start = node.right_or_first as usize;
                let end = start + node.count as usize;
                for leaf in &self.tlas.leaves[start..end] {
                    if let Some(vis) = visibility
                        && !vis.is_visible(leaf.node_id)
                    {
                        continue;
                    }
                    if !node_inside
                        && classify_aabb_frustum(&leaf.aabb, planes) == FrustumRelation::Outside
                    {
                        continue;
                    }
                    visible.push(leaf.orig_idx);
                }
            } else {
                let left = node_idx + 1;
                let right = node.right_or_first as usize;
                stack.push((right, node_inside));
                stack.push((left, node_inside));
            }
        }

        visible
    }

    /// Finds the closest visible surface point within `max_dist` meters of `point` using
    /// branch-and-bound traversal over [`Self::tlas`] and world-transformed [`Blas`] triangles.
    pub fn closest_point(
        &self,
        point: [f64; 3],
        max_dist: f64,
        visibility: Option<&VisibilityMode>,
    ) -> Option<ClosestSurfaceHit> {
        if self.tlas.nodes.is_empty() || !is_finite3(point) || max_dist.is_nan() || max_dist < 0.0 {
            return None;
        }
        if let Some(VisibilityMode::AllowList(allowed)) = visibility
            && allowed.is_empty()
        {
            return None;
        }

        let max_dist_sq = if max_dist.is_infinite() {
            f64::INFINITY
        } else {
            max_dist * max_dist
        };
        let mut best_hit: Option<ClosestSurfaceHit> = None;

        traverse_closest_bvh(
            &self.tlas.nodes,
            point,
            max_dist_sq,
            |start, end, best_dist_sq, found| {
                for leaf in &self.tlas.leaves[start..end] {
                    if let Some(vis) = visibility
                        && !vis.is_visible(leaf.node_id)
                    {
                        continue;
                    }
                    let leaf_dist_sq = aabb_distance_sq(&leaf.aabb, point);
                    if *found {
                        if leaf_dist_sq >= *best_dist_sq {
                            continue;
                        }
                    } else if leaf_dist_sq > *best_dist_sq {
                        continue;
                    }
                    let Some(inst) = self.tlas.instances.get(leaf.orig_idx as usize) else {
                        continue;
                    };
                    let Some(blas) = self.blas_pool.get(inst.blas_idx as usize) else {
                        continue;
                    };
                    blas.closest_point_world(
                        point,
                        inst.model_to_world,
                        inst.node_id,
                        best_dist_sq,
                        &mut best_hit,
                    );
                    *found = best_hit.is_some();
                }
            },
        );

        best_hit
    }
}

/// World-space closest-point surface query result.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClosestSurfaceHit {
    /// Identifier of the owning PIG node or IFC element.
    pub node_id: NodeId,
    /// Zero-based triangle index in the scene mesh or prototype.
    pub triangle_index: u32,
    /// Exact closest point `[x, y, z]` on the triangle in world meters.
    pub closest_point: [f64; 3],
    /// Signed distance in meters (`+` on the outward normal side, `-` on the inward side).
    pub signed_distance_m: f64,
    /// Non-negative Euclidean distance from the query point to `closest_point` in meters.
    pub unsigned_distance_m: f64,
    /// Unit outward triangle normal `[nx, ny, nz]` in world space (`[0.0, 0.0, 0.0]` if degenerate).
    pub normal: [f64; 3],
}

/// World-space ray picking intersection result.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PickHit {
    /// Identifier of the intersected PIG node or IFC element.
    pub node_id: NodeId,
    /// Exact world-space intersection coordinates `[x, y, z]` in meters.
    pub hit_point: [f64; 3],
    /// Ray parameter `t >= 0.0` from `ray.origin` along unit `ray.direction`.
    pub distance: f64,
    /// Zero-based global triangle index in the scene mesh.
    pub triangle_index: u32,
}

/// World-space `f64` triangle primitive stored inside [`SceneBvh`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SceneTriangle {
    /// First vertex in world meters.
    pub v0: [f64; 3],
    /// Second vertex in world meters.
    pub v1: [f64; 3],
    /// Third vertex in world meters.
    pub v2: [f64; 3],
    /// Owning PIG node or IFC element identifier.
    pub node_id: NodeId,
    /// Global triangle index in the source scene mesh.
    pub triangle_index: u32,
    /// Triangle centroid `(v0 + v1 + v2) / 3.0`.
    pub centroid: [f64; 3],
    /// Tight world-space bounding box of this triangle.
    pub aabb: Aabb3,
}

impl SceneTriangle {
    /// Constructs a [`SceneTriangle`] and precomputes its centroid and bounding box.
    #[inline]
    pub fn new(
        v0: [f64; 3],
        v1: [f64; 3],
        v2: [f64; 3],
        node_id: NodeId,
        triangle_index: u32,
    ) -> Self {
        let centroid = [
            (v0[0] + v1[0] + v2[0]) / 3.0,
            (v0[1] + v1[1] + v2[1]) / 3.0,
            (v0[2] + v1[2] + v2[2]) / 3.0,
        ];
        let aabb = Aabb3::from_points(&[v0, v1, v2]);
        Self {
            v0,
            v1,
            v2,
            node_id,
            triangle_index,
            centroid,
            aabb,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct BvhNode {
    aabb: Aabb3,
    right_or_first: u32,
    count: u32,
}

/// Zero-`unsafe` flat-array 12-bin SAH BVH over world-space `f64` scene triangles.
#[derive(Debug, Clone)]
pub struct SceneBvh {
    nodes: Vec<BvhNode>,
    triangles: Vec<SceneTriangle>,
}

impl SceneBvh {
    /// Builds a 12-bin SAH [`SceneBvh`] over `triangles`.
    pub fn build(mut triangles: Vec<SceneTriangle>) -> Self {
        let nodes = build_bvh(&mut triangles);
        Self { nodes, triangles }
    }

    /// Reconstructs world-space `f64` triangles from a [`SceneMesh`] and builds a [`SceneBvh`].
    ///
    /// Note: on `wasm32`, tensor readback is unavailable synchronously; prefer
    /// `SceneBuilder::build_with_bvh` when constructing on WebAssembly.
    pub fn from_scene_mesh<R: Runtime<DType = DType>>(
        mesh: &SceneMesh<R>,
    ) -> Result<Self, ViewError> {
        if mesh.is_empty() {
            return Ok(Self::build(Vec::new()));
        }

        let pos: Vec<f32> = mesh.positions.try_to_vec()?;
        let idx: Vec<i32> = mesh.indices.try_to_vec()?;
        let v_inst: Vec<i32> = mesh.vertex_instance.try_to_vec()?;
        let transforms: Vec<f32> = mesh.instance_transforms.try_to_vec()?;

        let n = mesh.vertex_count();
        let m = mesh.triangle_count();
        let k = mesh.instance_count();
        if pos.len() != n * 3
            || v_inst.len() != n
            || idx.len() != m * 3
            || transforms.len() != k * 16
            || mesh.instance_nodes.len() != k
        {
            return Err(ViewError::InvalidScene(
                "SceneMesh tensor sizes do not align for BVH extraction".to_owned(),
            ));
        }

        let mut world_pos = Vec::with_capacity(n);
        for (v, &inst_raw) in v_inst.iter().enumerate().take(n) {
            let inst = usize::try_from(inst_raw).map_err(|_| {
                ViewError::InvalidScene(format!("negative vertex_instance {inst_raw}"))
            })?;
            if inst >= k {
                return Err(ViewError::InvalidScene(format!(
                    "vertex_instance {inst} out of bounds for {k} instances"
                )));
            }
            let m_off = inst * 16;
            let p_off = v * 3;
            let lx = f64::from(pos[p_off]);
            let ly = f64::from(pos[p_off + 1]);
            let lz = f64::from(pos[p_off + 2]);

            let wx = f64::from(transforms[m_off]) * lx
                + f64::from(transforms[m_off + 4]) * ly
                + f64::from(transforms[m_off + 8]) * lz
                + f64::from(transforms[m_off + 12])
                + mesh.origin_shift_m[0];
            let wy = f64::from(transforms[m_off + 1]) * lx
                + f64::from(transforms[m_off + 5]) * ly
                + f64::from(transforms[m_off + 9]) * lz
                + f64::from(transforms[m_off + 13])
                + mesh.origin_shift_m[1];
            let wz = f64::from(transforms[m_off + 2]) * lx
                + f64::from(transforms[m_off + 6]) * ly
                + f64::from(transforms[m_off + 10]) * lz
                + f64::from(transforms[m_off + 14])
                + mesh.origin_shift_m[2];
            world_pos.push([wx, wy, wz]);
        }

        let mut triangles = Vec::with_capacity(m);
        for (tri_i, chunk) in idx.as_chunks::<3>().0.iter().enumerate() {
            let i0 = usize::try_from(chunk[0]).map_err(|_| {
                ViewError::InvalidScene(format!("negative triangle index {}", chunk[0]))
            })?;
            let i1 = usize::try_from(chunk[1]).map_err(|_| {
                ViewError::InvalidScene(format!("negative triangle index {}", chunk[1]))
            })?;
            let i2 = usize::try_from(chunk[2]).map_err(|_| {
                ViewError::InvalidScene(format!("negative triangle index {}", chunk[2]))
            })?;
            if i0 >= n || i1 >= n || i2 >= n {
                return Err(ViewError::InvalidScene(format!(
                    "triangle {tri_i} index out of bounds for {n} vertices"
                )));
            }
            let inst = usize::try_from(v_inst[i0]).map_err(|_| {
                ViewError::InvalidScene(format!("negative vertex_instance {}", v_inst[i0]))
            })?;
            let node_id = mesh.instance_nodes[inst];
            let tri_u32 = u32::try_from(tri_i).map_err(|_| {
                ViewError::InvalidScene("triangle index exceeds u32 capacity".to_owned())
            })?;
            triangles.push(SceneTriangle::new(
                world_pos[i0],
                world_pos[i1],
                world_pos[i2],
                node_id,
                tri_u32,
            ));
        }

        Ok(Self::build(triangles))
    }

    /// Returns the number of indexed world-space triangles.
    #[inline]
    pub fn triangle_count(&self) -> usize {
        self.triangles.len()
    }

    /// Returns the root world-space bounding box, or `None` if the BVH is empty.
    #[inline]
    pub fn root_bounds(&self) -> Option<Aabb3> {
        self.nodes.first().map(|n| n.aabb)
    }

    /// Picks the closest triangle along `ray` (`t >= 0`), filtering out clipped regions via `section`.
    pub fn pick(&self, ray: &Ray3, section: Option<&SectionBox>) -> Option<PickHit> {
        self.pick_in_range_filtered(ray, 0.0, f64::INFINITY, section, None)
    }

    /// Picks the closest visible triangle along `ray` (`t >= 0`), filtered by `section` and `visibility`.
    pub fn pick_filtered(
        &self,
        ray: &Ray3,
        section: Option<&SectionBox>,
        visibility: Option<&VisibilityMode>,
    ) -> Option<PickHit> {
        self.pick_in_range_filtered(ray, 0.0, f64::INFINITY, section, visibility)
    }

    /// Picks the closest triangle along `ray` within `[t_min, t_max]` and optional `section`.
    pub fn pick_in_range(
        &self,
        ray: &Ray3,
        t_min: f64,
        t_max: f64,
        section: Option<&SectionBox>,
    ) -> Option<PickHit> {
        self.pick_in_range_filtered(ray, t_min, t_max, section, None)
    }

    /// Picks the closest visible triangle along `ray` within `[t_min, t_max]`, filtered by `section`
    /// and `visibility`.
    pub fn pick_in_range_filtered(
        &self,
        ray: &Ray3,
        t_min: f64,
        t_max: f64,
        section: Option<&SectionBox>,
        visibility: Option<&VisibilityMode>,
    ) -> Option<PickHit> {
        if self.nodes.is_empty()
            || !is_finite3(ray.origin)
            || !is_finite3(ray.direction)
            || t_min > t_max
            || norm_sq3(ray.direction) == 0.0
        {
            return None;
        }
        if let Some(VisibilityMode::AllowList(allowed)) = visibility
            && allowed.is_empty()
        {
            return None;
        }

        let (eff_min, eff_max) = match section {
            Some(sbox) => {
                let (lo, hi) = sbox.clip_ray(ray, t_min, t_max)?;
                ((lo - 1e-11).max(t_min), (hi + 1e-11).min(t_max))
            }
            None => (t_min, t_max),
        };
        if eff_min > eff_max {
            return None;
        }

        let mut best_hit: Option<PickHit> = None;
        traverse_ray_bvh(
            &self.nodes,
            ray.origin,
            ray.direction,
            eff_min,
            eff_max,
            |start, end, best_t| {
                for tri in &self.triangles[start..end] {
                    if let Some(vis) = visibility
                        && !vis.is_visible(tri.node_id)
                    {
                        continue;
                    }
                    if let Some(t) = ray_triangle(
                        ray.origin,
                        ray.direction,
                        tri.v0,
                        tri.v1,
                        tri.v2,
                        eff_min,
                        *best_t,
                    ) {
                        *best_t = t;
                        best_hit = Some(PickHit {
                            node_id: tri.node_id,
                            hit_point: ray.point_at(t),
                            distance: t,
                            triangle_index: tri.triangle_index,
                        });
                    }
                }
            },
        );

        best_hit
    }

    /// Casts a picking ray from viewport pixel `(screen_x, screen_y)` and returns the closest hit.
    pub fn pick_from_screen(
        &self,
        camera: &OrbitCamera,
        screen_x: f64,
        screen_y: f64,
        viewport_w: f64,
        viewport_h: f64,
        section: Option<&SectionBox>,
    ) -> Result<Option<PickHit>, ViewError> {
        self.pick_from_screen_filtered(
            camera, screen_x, screen_y, viewport_w, viewport_h, section, None,
        )
    }

    /// Casts a picking ray from viewport pixel `(screen_x, screen_y)` and returns the closest
    /// visible hit matching `section` and `visibility`.
    #[allow(clippy::too_many_arguments)]
    pub fn pick_from_screen_filtered(
        &self,
        camera: &OrbitCamera,
        screen_x: f64,
        screen_y: f64,
        viewport_w: f64,
        viewport_h: f64,
        section: Option<&SectionBox>,
        visibility: Option<&VisibilityMode>,
    ) -> Result<Option<PickHit>, ViewError> {
        let ray = camera.screen_to_world_ray(screen_x, screen_y, viewport_w, viewport_h)?;
        Ok(self.pick_filtered(&ray, section, visibility))
    }

    /// Finds the closest visible surface point within `max_dist` meters of `point` using
    /// branch-and-bound BVH traversal (nearer child first, pruning subtrees at or beyond best).
    pub fn closest_point(
        &self,
        point: [f64; 3],
        max_dist: f64,
        visibility: Option<&VisibilityMode>,
    ) -> Option<ClosestSurfaceHit> {
        if self.nodes.is_empty() || !is_finite3(point) || max_dist.is_nan() || max_dist < 0.0 {
            return None;
        }
        if let Some(VisibilityMode::AllowList(allowed)) = visibility
            && allowed.is_empty()
        {
            return None;
        }

        let max_dist_sq = if max_dist.is_infinite() {
            f64::INFINITY
        } else {
            max_dist * max_dist
        };
        let mut best_hit: Option<ClosestSurfaceHit> = None;

        traverse_closest_bvh(
            &self.nodes,
            point,
            max_dist_sq,
            |start, end, best_dist_sq, found| {
                for tri in &self.triangles[start..end] {
                    if let Some(vis) = visibility
                        && !vis.is_visible(tri.node_id)
                    {
                        continue;
                    }
                    evaluate_triangle_closest(
                        point,
                        tri.v0,
                        tri.v1,
                        tri.v2,
                        tri.node_id,
                        tri.triangle_index,
                        best_dist_sq,
                        &mut best_hit,
                    );
                    *found = best_hit.is_some();
                }
            },
        );

        best_hit
    }
}

trait BvhItem {
    fn bounds(&self) -> Aabb3;
    fn centroid(&self) -> [f64; 3];
}

impl BvhItem for SceneTriangle {
    #[inline]
    fn bounds(&self) -> Aabb3 {
        self.aabb
    }

    #[inline]
    fn centroid(&self) -> [f64; 3] {
        self.centroid
    }
}

impl BvhItem for LocalTriangle {
    #[inline]
    fn bounds(&self) -> Aabb3 {
        self.aabb
    }

    #[inline]
    fn centroid(&self) -> [f64; 3] {
        self.centroid
    }
}

impl BvhItem for TlasLeaf {
    #[inline]
    fn bounds(&self) -> Aabb3 {
        self.aabb
    }

    #[inline]
    fn centroid(&self) -> [f64; 3] {
        self.aabb.centroid()
    }
}

struct TraversalStack<T: Copy> {
    inline: [T; 64],
    len: usize,
    spill: Vec<T>,
}

impl<T: Copy> TraversalStack<T> {
    #[inline]
    fn new(root: T) -> Self {
        let mut inline = [root; 64];
        inline[0] = root;
        Self {
            inline,
            len: 1,
            spill: Vec::new(),
        }
    }

    #[inline]
    fn push(&mut self, val: T) {
        if self.len < 64 {
            self.inline[self.len] = val;
            self.len += 1;
        } else {
            self.spill.push(val);
        }
    }

    #[inline]
    fn pop(&mut self) -> Option<T> {
        if let Some(v) = self.spill.pop() {
            return Some(v);
        }
        if self.len == 0 {
            None
        } else {
            self.len -= 1;
            Some(self.inline[self.len])
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrustumRelation {
    Outside,
    Intersect,
    Inside,
}

#[inline]
fn planes_are_finite(planes: &[[f64; 4]; 6]) -> bool {
    planes
        .iter()
        .all(|p| p[0].is_finite() && p[1].is_finite() && p[2].is_finite() && p[3].is_finite())
}

#[inline]
fn classify_aabb_frustum(aabb: &Aabb3, planes: &[[f64; 4]; 6]) -> FrustumRelation {
    if aabb.is_empty() {
        return FrustumRelation::Outside;
    }
    let mut all_inside = true;
    for &[nx, ny, nz, d] in planes {
        let px = if nx >= 0.0 { aabb.max[0] } else { aabb.min[0] };
        let py = if ny >= 0.0 { aabb.max[1] } else { aabb.min[1] };
        let pz = if nz >= 0.0 { aabb.max[2] } else { aabb.min[2] };
        if nx * px + ny * py + nz * pz + d < 0.0 {
            return FrustumRelation::Outside;
        }

        let qx = if nx >= 0.0 { aabb.min[0] } else { aabb.max[0] };
        let qy = if ny >= 0.0 { aabb.min[1] } else { aabb.max[1] };
        let qz = if nz >= 0.0 { aabb.min[2] } else { aabb.max[2] };
        if nx * qx + ny * qy + nz * qz + d < 0.0 {
            all_inside = false;
        }
    }
    if all_inside {
        FrustumRelation::Inside
    } else {
        FrustumRelation::Intersect
    }
}

fn build_bvh<T: BvhItem>(items: &mut [T]) -> Vec<BvhNode> {
    if items.is_empty() {
        return Vec::new();
    }
    let mut nodes = Vec::with_capacity(items.len().saturating_mul(2));
    build_recursive(items, 0, &mut nodes);
    nodes
}

fn traverse_ray_bvh(
    nodes: &[BvhNode],
    origin: [f64; 3],
    dir: [f64; 3],
    t_min: f64,
    t_max: f64,
    mut on_leaf: impl FnMut(usize, usize, &mut f64),
) {
    if nodes.is_empty() || t_min > t_max {
        return;
    }
    let dir_len = norm3(dir);
    if !dir_len.is_finite() || dir_len == 0.0 {
        return;
    }
    let dir_eps = 1e-15 * dir_len;
    if ray_intersects_aabb(origin, dir, dir_eps, &nodes[0].aabb, t_min, t_max).is_none() {
        return;
    }

    let mut best_t = t_max;
    let mut stack = TraversalStack::new(0usize);

    while let Some(node_idx) = stack.pop() {
        let node = nodes[node_idx];
        if ray_intersects_aabb(origin, dir, dir_eps, &node.aabb, t_min, best_t).is_none() {
            continue;
        }
        if node.count > 0 {
            let start = node.right_or_first as usize;
            let end = start + node.count as usize;
            on_leaf(start, end, &mut best_t);
        } else {
            let left = node_idx + 1;
            let right = node.right_or_first as usize;
            let t_left =
                ray_intersects_aabb(origin, dir, dir_eps, &nodes[left].aabb, t_min, best_t);
            let t_right =
                ray_intersects_aabb(origin, dir, dir_eps, &nodes[right].aabb, t_min, best_t);
            match (t_left, t_right) {
                (Some(tl), Some(tr)) => {
                    if tl <= tr {
                        stack.push(right);
                        stack.push(left);
                    } else {
                        stack.push(left);
                        stack.push(right);
                    }
                }
                (Some(_), None) => stack.push(left),
                (None, Some(_)) => stack.push(right),
                (None, None) => {}
            }
        }
    }
}

/// Computes the exact squared Euclidean distance from point `p` to `aabb` (`0.0` when inside or on
/// the boundary, `f64::INFINITY` when `aabb` is empty).
#[inline]
pub fn aabb_distance_sq(aabb: &Aabb3, p: [f64; 3]) -> f64 {
    if aabb.is_empty() {
        return f64::INFINITY;
    }
    let dx = if p[0] < aabb.min[0] {
        aabb.min[0] - p[0]
    } else if p[0] > aabb.max[0] {
        p[0] - aabb.max[0]
    } else {
        0.0
    };
    let dy = if p[1] < aabb.min[1] {
        aabb.min[1] - p[1]
    } else if p[1] > aabb.max[1] {
        p[1] - aabb.max[1]
    } else {
        0.0
    };
    let dz = if p[2] < aabb.min[2] {
        aabb.min[2] - p[2]
    } else if p[2] > aabb.max[2] {
        p[2] - aabb.max[2]
    } else {
        0.0
    };
    dx * dx + dy * dy + dz * dz
}

/// Computes the exact closest point on triangle `(a, b, c)` to query point `p` using Ericson's
/// Voronoi region classification in `f64`.
#[inline]
pub fn closest_point_on_triangle(p: [f64; 3], a: [f64; 3], b: [f64; 3], c: [f64; 3]) -> [f64; 3] {
    let ab = sub3(b, a);
    let ac = sub3(c, a);
    let ap = sub3(p, a);
    let d1 = dot3(ab, ap);
    let d2 = dot3(ac, ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return a;
    }

    let bp = sub3(p, b);
    let d3 = dot3(ab, bp);
    let d4 = dot3(ac, bp);
    if d3 >= 0.0 && d4 <= d3 {
        return b;
    }

    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let denom = d1 - d3;
        if denom > 0.0 {
            let v = d1 / denom;
            return [a[0] + v * ab[0], a[1] + v * ab[1], a[2] + v * ab[2]];
        }
        return a;
    }

    let cp = sub3(p, c);
    let d5 = dot3(ab, cp);
    let d6 = dot3(ac, cp);
    if d6 >= 0.0 && d5 <= d6 {
        return c;
    }

    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let denom = d2 - d6;
        if denom > 0.0 {
            let w = d2 / denom;
            return [a[0] + w * ac[0], a[1] + w * ac[1], a[2] + w * ac[2]];
        }
        return a;
    }

    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let denom = (d4 - d3) + (d5 - d6);
        if denom > 0.0 {
            let w = (d4 - d3) / denom;
            return [
                b[0] + w * (c[0] - b[0]),
                b[1] + w * (c[1] - b[1]),
                b[2] + w * (c[2] - b[2]),
            ];
        }
        return b;
    }

    let denom_sum = va + vb + vc;
    if denom_sum > 0.0 {
        let denom = 1.0 / denom_sum;
        let v = vb * denom;
        let w = vc * denom;
        [
            a[0] + v * ab[0] + w * ac[0],
            a[1] + v * ab[1] + w * ac[1],
            a[2] + v * ab[2] + w * ac[2],
        ]
    } else {
        a
    }
}

fn traverse_closest_bvh(
    nodes: &[BvhNode],
    point: [f64; 3],
    max_dist_sq: f64,
    mut on_leaf: impl FnMut(usize, usize, &mut f64, &mut bool),
) {
    if nodes.is_empty() {
        return;
    }
    let root_dist_sq = aabb_distance_sq(&nodes[0].aabb, point);
    if root_dist_sq > max_dist_sq {
        return;
    }

    let mut best_dist_sq = max_dist_sq;
    let mut found = false;
    let mut stack = TraversalStack::new((0usize, root_dist_sq));

    while let Some((node_idx, node_dist_sq)) = stack.pop() {
        if found {
            if node_dist_sq >= best_dist_sq {
                continue;
            }
        } else if node_dist_sq > best_dist_sq {
            continue;
        }

        let node = nodes[node_idx];
        if node.count > 0 {
            let start = node.right_or_first as usize;
            let end = start + node.count as usize;
            on_leaf(start, end, &mut best_dist_sq, &mut found);
        } else {
            let left = node_idx + 1;
            let right = node.right_or_first as usize;
            let dl = aabb_distance_sq(&nodes[left].aabb, point);
            let dr = aabb_distance_sq(&nodes[right].aabb, point);
            let keep_l = if found {
                dl < best_dist_sq
            } else {
                dl <= best_dist_sq
            };
            let keep_r = if found {
                dr < best_dist_sq
            } else {
                dr <= best_dist_sq
            };
            match (keep_l, keep_r) {
                (true, true) => {
                    if dl <= dr {
                        stack.push((right, dr));
                        stack.push((left, dl));
                    } else {
                        stack.push((left, dl));
                        stack.push((right, dr));
                    }
                }
                (true, false) => stack.push((left, dl)),
                (false, true) => stack.push((right, dr)),
                (false, false) => {}
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn evaluate_triangle_closest(
    point: [f64; 3],
    v0: [f64; 3],
    v1: [f64; 3],
    v2: [f64; 3],
    node_id: NodeId,
    triangle_index: u32,
    best_dist_sq: &mut f64,
    best_hit: &mut Option<ClosestSurfaceHit>,
) {
    let cp = closest_point_on_triangle(point, v0, v1, v2);
    let diff = sub3(point, cp);
    let dist_sq = norm_sq3(diff);
    let is_better = if best_hit.is_some() {
        dist_sq < *best_dist_sq
    } else {
        dist_sq <= *best_dist_sq
    };
    if !is_better {
        return;
    }

    let raw_n = cross3(sub3(v1, v0), sub3(v2, v0));
    let n_len = norm3(raw_n);
    let normal = if n_len > 1e-18 {
        [raw_n[0] / n_len, raw_n[1] / n_len, raw_n[2] / n_len]
    } else {
        [0.0, 0.0, 0.0]
    };
    let unsigned_distance_m = dist_sq.sqrt();
    let signed_distance_m = if dot3(diff, normal) < 0.0 {
        -unsigned_distance_m
    } else {
        unsigned_distance_m
    };

    *best_dist_sq = dist_sq;
    *best_hit = Some(ClosestSurfaceHit {
        node_id,
        triangle_index,
        closest_point: cp,
        signed_distance_m,
        unsigned_distance_m,
        normal,
    });
}

#[derive(Debug, Clone, Copy)]
struct SahBin {
    aabb: Aabb3,
    count: usize,
}

impl Default for SahBin {
    fn default() -> Self {
        Self {
            aabb: Aabb3::EMPTY,
            count: 0,
        }
    }
}

fn build_recursive<T: BvhItem>(
    items: &mut [T],
    first_index: usize,
    nodes: &mut Vec<BvhNode>,
) -> usize {
    let mut node_aabb = Aabb3::EMPTY;
    let mut centroid_aabb = Aabb3::EMPTY;
    for item in items.iter() {
        node_aabb = node_aabb.union(item.bounds());
        centroid_aabb.expand_point(item.centroid());
    }

    let node_idx = nodes.len();
    let count = items.len();
    nodes.push(BvhNode {
        aabb: node_aabb,
        right_or_first: first_index as u32,
        count: count as u32,
    });

    if count <= LEAF_MAX_TRIS {
        return node_idx;
    }

    let mut best_axis = None;
    let mut best_split_pos = 0.0_f64;
    let mut best_cost = f64::INFINITY;
    let parent_area = node_aabb.surface_area().max(1e-18);

    for axis in 0..3 {
        let c_min = centroid_aabb.min[axis];
        let c_max = centroid_aabb.max[axis];
        let span = c_max - c_min;
        if !span.is_finite() || span <= 1e-12 {
            continue;
        }

        let mut bins = [SahBin::default(); SAH_BINS];
        let scale = (SAH_BINS as f64) / span;
        for item in items.iter() {
            let b = (((item.centroid()[axis] - c_min) * scale) as usize).min(SAH_BINS - 1);
            bins[b].count += 1;
            bins[b].aabb = bins[b].aabb.union(item.bounds());
        }

        let mut left_area = [0.0_f64; SAH_BINS - 1];
        let mut left_count = [0_usize; SAH_BINS - 1];
        let mut cur_box = Aabb3::EMPTY;
        let mut cur_cnt = 0usize;
        for i in 0..(SAH_BINS - 1) {
            cur_box = cur_box.union(bins[i].aabb);
            cur_cnt += bins[i].count;
            left_area[i] = cur_box.surface_area();
            left_count[i] = cur_cnt;
        }

        let mut right_box = Aabb3::EMPTY;
        let mut right_cnt = 0usize;
        for i in (1..SAH_BINS).rev() {
            right_box = right_box.union(bins[i].aabb);
            right_cnt += bins[i].count;
            let lc = left_count[i - 1];
            if lc == 0 || right_cnt == 0 {
                continue;
            }
            let cost = 1.0
                + (lc as f64 * left_area[i - 1] + right_cnt as f64 * right_box.surface_area())
                    / parent_area;
            if cost < best_cost {
                best_cost = cost;
                best_axis = Some(axis);
                best_split_pos = c_min + (i as f64) / scale;
            }
        }
    }

    let leaf_cost = count as f64;
    let mid = match best_axis {
        Some(axis) if best_cost < leaf_cost || count > LEAF_FORCE_SPLIT_THRESHOLD => {
            partition_slice(items, |item| item.centroid()[axis] < best_split_pos)
        }
        _ if count > LEAF_FORCE_SPLIT_THRESHOLD => {
            let axis = centroid_aabb.longest_axis();
            let mid_idx = count / 2;
            items.select_nth_unstable_by(mid_idx, |a, b| {
                a.centroid()[axis].total_cmp(&b.centroid()[axis])
            });
            mid_idx
        }
        _ => return node_idx,
    };

    let split = if mid == 0 || mid == count {
        if count <= LEAF_FORCE_SPLIT_THRESHOLD {
            return node_idx;
        }
        count / 2
    } else {
        mid
    };

    let (left_items, right_items) = items.split_at_mut(split);
    nodes[node_idx].count = 0;
    let _ = build_recursive(left_items, first_index, nodes);
    let right_idx = build_recursive(right_items, first_index + split, nodes);
    nodes[node_idx].right_or_first = right_idx as u32;
    node_idx
}

fn partition_slice<T>(slice: &mut [T], mut pred: impl FnMut(&T) -> bool) -> usize {
    let mut left = 0usize;
    let mut right = slice.len();
    while left < right {
        if pred(&slice[left]) {
            left += 1;
        } else {
            right -= 1;
            slice.swap(left, right);
        }
    }
    left
}

#[inline]
fn ray_intersects_aabb(
    origin: [f64; 3],
    dir: [f64; 3],
    dir_eps: f64,
    aabb: &Aabb3,
    t_min: f64,
    t_max: f64,
) -> Option<f64> {
    let mut t0 = t_min;
    let mut t1 = t_max;
    for axis in 0..3 {
        let d = dir[axis];
        let o = origin[axis];
        if d.abs() <= dir_eps {
            if o < aabb.min[axis] || o > aabb.max[axis] {
                return None;
            }
            continue;
        }
        let inv_d = 1.0 / d;
        let a = (aabb.min[axis] - o) * inv_d;
        let b = (aabb.max[axis] - o) * inv_d;
        let (near_t, far_t) = if a <= b { (a, b) } else { (b, a) };
        t0 = t0.max(near_t);
        t1 = t1.min(far_t);
        if t1 < t0 {
            return None;
        }
    }
    Some(t0)
}

#[inline]
fn ray_triangle(
    origin: [f64; 3],
    dir: [f64; 3],
    v0: [f64; 3],
    v1: [f64; 3],
    v2: [f64; 3],
    t_min: f64,
    t_max: f64,
) -> Option<f64> {
    const EDGE_EPS: f64 = 1e-9;
    let e1 = sub3(v1, v0);
    let e2 = sub3(v2, v0);
    let pvec = cross3(dir, e2);
    let det = dot3(e1, pvec);
    let scale = norm3(e1) * norm3(e2) * norm3(dir);
    if scale == 0.0 || det.abs() <= 1e-12 * scale {
        return None;
    }
    let inv_det = 1.0 / det;
    let tvec = sub3(origin, v0);
    let u = dot3(tvec, pvec) * inv_det;
    if !(-EDGE_EPS..=1.0 + EDGE_EPS).contains(&u) {
        return None;
    }
    let qvec = cross3(tvec, e1);
    let v = dot3(dir, qvec) * inv_det;
    if v < -EDGE_EPS || u + v > 1.0 + EDGE_EPS {
        return None;
    }
    let t = dot3(e2, qvec) * inv_det;
    if t >= t_min && t <= t_max {
        Some(t)
    } else {
        None
    }
}

#[inline]
fn norm_sq3(a: [f64; 3]) -> f64 {
    dot3(a, a)
}

#[inline]
fn norm3(a: [f64; 3]) -> f64 {
    norm_sq3(a).sqrt()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::f64::consts::FRAC_PI_4;
    use std::time::Instant;

    use aecr_pig::NodeId;
    use cadr::hlr::Aabb3;

    use super::{
        LocalTriangle, MeshProto, MeshProtoId, SceneBvh, SceneTriangle, TlasInstance, TwoLevelBvh,
        aabb_distance_sq, closest_point_on_triangle,
    };
    use crate::camera::{OrbitCamera, ProjectionMode, Ray3};
    use crate::error::ViewError;
    use crate::math::transform_point3_f64;
    use crate::scene::VisibilityMode;
    use crate::section::{FACE_MAX_Z, SectionBox};

    fn push_box_tris(tris: &mut Vec<SceneTriangle>, min: [f64; 3], max: [f64; 3], node_id: NodeId) {
        let p = [
            [min[0], min[1], min[2]],
            [max[0], min[1], min[2]],
            [max[0], max[1], min[2]],
            [min[0], max[1], min[2]],
            [min[0], min[1], max[2]],
            [max[0], min[1], max[2]],
            [max[0], max[1], max[2]],
            [min[0], max[1], max[2]],
        ];
        let faces = [
            [0, 2, 1],
            [0, 3, 2], // bottom -Z
            [4, 5, 6],
            [4, 6, 7], // top +Z
            [0, 1, 5],
            [0, 5, 4], // -Y
            [2, 3, 7],
            [2, 7, 6], // +Y
            [1, 2, 6],
            [1, 6, 5], // +X
            [3, 0, 4],
            [3, 4, 7], // -X
        ];
        for [a, b, c] in faces {
            let idx = u32::try_from(tris.len()).unwrap_or(0);
            tris.push(SceneTriangle::new(p[a], p[b], p[c], node_id, idx));
        }
    }

    #[test]
    fn bvh_picks_stacked_boxes_and_section_box_exposes_interior() -> Result<(), ViewError> {
        let mut tris = Vec::new();
        // Outer enclosing box [0, 10]^3 (top face at z = 10).
        push_box_tris(&mut tris, [0.0, 0.0, 0.0], [10.0, 10.0, 10.0], NodeId(100));
        // Interior box [3, 7] x [3, 7] x [2, 5] (top face at z = 5).
        push_box_tris(&mut tris, [3.0, 3.0, 2.0], [7.0, 7.0, 5.0], NodeId(200));

        let bvh = SceneBvh::build(tris);
        assert_eq!(bvh.triangle_count(), 24);

        let ray = Ray3::new([5.0, 5.0, 20.0], [0.0, 0.0, -1.0])?;

        // Without section clipping, the outer shell top face at z = 10 occludes NodeId(200).
        let unclipped = bvh
            .pick(&ray, None)
            .ok_or_else(|| ViewError::InvalidScene("expected outer box hit".to_owned()))?;
        assert_eq!(unclipped.node_id, NodeId(100));
        assert!((unclipped.hit_point[2] - 10.0).abs() < 1e-9);
        assert!((unclipped.distance - 10.0).abs() < 1e-9);

        // Clipping +Z at z = 6.5 removes the outer shell top face and exposes interior NodeId(200).
        let mut sbox = SectionBox::from_aabb(Aabb3 {
            min: [-1.0, -1.0, -1.0],
            max: [11.0, 11.0, 11.0],
        })?;
        sbox.set_face_offset(FACE_MAX_Z, 6.5)?;

        let clipped = bvh
            .pick(&ray, Some(&sbox))
            .ok_or_else(|| ViewError::InvalidScene("expected interior box hit".to_owned()))?;
        assert_eq!(clipped.node_id, NodeId(200));
        assert!((clipped.hit_point[2] - 5.0).abs() < 1e-9);
        assert!((clipped.distance - 15.0).abs() < 1e-9);

        // Screen-space center ray from top-down plan camera hits the same interior box when clipped.
        let plan_cam = OrbitCamera::plan_2d([5.0, 5.0, 0.0], 20.0, 8.0)?;
        let screen_hit = plan_cam_pick(&bvh, &plan_cam, &sbox)?;
        assert_eq!(screen_hit.node_id, NodeId(200));

        // Perspective corner miss returns None.
        let persp = OrbitCamera::new(
            [5.0, 5.0, 5.0],
            0.0,
            0.3,
            30.0,
            ProjectionMode::Perspective {
                fov_y_rad: FRAC_PI_4,
            },
        )?;
        assert!(
            bvh.pick_from_screen(&persp, 0.0, 0.0, 800.0, 600.0, Some(&sbox))?
                .is_none()
        );
        Ok(())
    }

    fn plan_cam_pick(
        bvh: &SceneBvh,
        cam: &OrbitCamera,
        sbox: &SectionBox,
    ) -> Result<super::PickHit, ViewError> {
        bvh.pick_from_screen(cam, 400.0, 300.0, 800.0, 600.0, Some(sbox))?
            .ok_or_else(|| ViewError::InvalidScene("expected screen center hit".to_owned()))
    }

    fn box_local_tris(min: [f64; 3], max: [f64; 3]) -> Vec<LocalTriangle> {
        let p = [
            [min[0], min[1], min[2]],
            [max[0], min[1], min[2]],
            [max[0], max[1], min[2]],
            [min[0], max[1], min[2]],
            [min[0], min[1], max[2]],
            [max[0], min[1], max[2]],
            [max[0], max[1], max[2]],
            [min[0], max[1], max[2]],
        ];
        let faces = [
            [0, 2, 1],
            [0, 3, 2],
            [4, 5, 6],
            [4, 6, 7],
            [0, 1, 5],
            [0, 5, 4],
            [2, 3, 7],
            [2, 7, 6],
            [1, 2, 6],
            [1, 6, 5],
            [3, 0, 4],
            [3, 4, 7],
        ];
        faces
            .into_iter()
            .enumerate()
            .map(|(i, [a, b, c])| LocalTriangle::new(p[a], p[b], p[c], i as u32))
            .collect()
    }

    #[test]
    fn scene_bvh_pick_filtered_respects_allow_and_deny_lists() -> Result<(), ViewError> {
        let mut tris = Vec::new();
        push_box_tris(&mut tris, [0.0, 0.0, 0.0], [10.0, 10.0, 10.0], NodeId(100));
        push_box_tris(&mut tris, [3.0, 3.0, 2.0], [7.0, 7.0, 5.0], NodeId(200));
        let bvh = SceneBvh::build(tris);
        let ray = Ray3::new([5.0, 5.0, 20.0], [0.0, 0.0, -1.0])?;

        let deny = VisibilityMode::DenyList(HashSet::from([NodeId(100)]));
        let denied_hit = bvh.pick_filtered(&ray, None, Some(&deny)).ok_or_else(|| {
            ViewError::InvalidScene("expected inner hit when outer denied".to_owned())
        })?;
        assert_eq!(denied_hit.node_id, NodeId(200));
        assert!((denied_hit.distance - 15.0).abs() < 1e-9);

        let allow = VisibilityMode::AllowList(HashSet::from([NodeId(200)]));
        let allowed_hit = bvh
            .pick_filtered(&ray, None, Some(&allow))
            .ok_or_else(|| ViewError::InvalidScene("expected isolated inner hit".to_owned()))?;
        assert_eq!(allowed_hit.node_id, NodeId(200));
        assert!((allowed_hit.distance - 15.0).abs() < 1e-9);

        let empty_allow = VisibilityMode::AllowList(HashSet::new());
        assert!(bvh.pick_filtered(&ray, None, Some(&empty_allow)).is_none());
        Ok(())
    }

    #[test]
    fn two_level_bvh_100k_bolts_pick_under_2ms_and_isolate_under_1ms() -> Result<(), ViewError> {
        let bolt_proto = MeshProto::new(
            MeshProtoId(1),
            box_local_tris([0.0, 0.0, 0.0], [0.1, 0.1, 0.2]),
        );
        let local_aabb = bolt_proto.local_aabb();

        let nx = 100usize;
        let ny = 100usize;
        let nz = 10usize;
        let mut instances = Vec::with_capacity(nx * ny * nz);
        for iz in 0..nz {
            for iy in 0..ny {
                for ix in 0..nx {
                    let idx = (iz * ny + iy) * nx + ix;
                    let node_id = NodeId((idx + 1) as u64);
                    instances.push(TlasInstance::from_translation(
                        node_id,
                        0,
                        [ix as f64, iy as f64, iz as f64 * 0.5],
                        local_aabb,
                    )?);
                }
            }
        }
        assert_eq!(instances.len(), 100_000);

        let bvh = TwoLevelBvh::build(&[bolt_proto], instances);
        assert_eq!(bvh.blas_pool.len(), 1);
        assert_eq!(bvh.instance_count(), 100_000);

        // Column (ix=42, iy=73) has 10 stacked bolts; iz=9 top face is at z = 4.7.
        let top_idx = (9 * ny + 73) * nx + 42;
        let top_node = NodeId((top_idx + 1) as u64);
        let ray_origin = [42.05, 73.05, 10.0];
        let ray_dir = [0.0, 0.0, -1.0];

        let t0 = Instant::now();
        let hit = bvh
            .pick_ray(ray_origin, ray_dir, None, None)
            .ok_or_else(|| ViewError::InvalidScene("expected 100k bolt hit".to_owned()))?;
        let pick_ms = t0.elapsed().as_secs_f64() * 1e3;
        assert_eq!(hit.node_id, top_node);
        assert!((hit.distance - 5.3).abs() < 1e-12);
        assert!(
            pick_ms < 2.0,
            "100k bolt pick_ray took {pick_ms:.3} ms (limit 2.0 ms)"
        );

        // Isolate buried bolt iz=4 (top face z = 2.2, t = 7.8) in <1 ms via O(1) AllowList.
        let buried_idx = (4 * ny + 73) * nx + 42;
        let buried_node = NodeId((buried_idx + 1) as u64);
        let allow = VisibilityMode::AllowList(HashSet::from([buried_node]));

        let t1 = Instant::now();
        let isolated = bvh
            .pick_ray(ray_origin, ray_dir, None, Some(&allow))
            .ok_or_else(|| ViewError::InvalidScene("expected isolated bolt hit".to_owned()))?;
        let isolate_ms = t1.elapsed().as_secs_f64() * 1e3;
        assert_eq!(isolated.node_id, buried_node);
        assert!((isolated.distance - 7.8).abs() < 1e-12);
        assert!(
            isolate_ms < 1.0,
            "AllowList 1-of-100k isolate took {isolate_ms:.3} ms (limit 1.0 ms)"
        );

        // Unnormalized direction preserves exact ray parameter t and scales world_to_local cleanly.
        let scaled_hit = bvh
            .pick_ray(ray_origin, [0.0, 0.0, -2.0], None, Some(&allow))
            .ok_or_else(|| ViewError::InvalidScene("expected scaled ray hit".to_owned()))?;
        assert_eq!(scaled_hit.node_id, buried_node);
        assert!((scaled_hit.distance - 3.9).abs() < 1e-12);
        assert!((scaled_hit.hit_point[2] - 2.2).abs() < 1e-12);

        Ok(())
    }

    #[test]
    fn two_level_bvh_scaled_rotated_transform_preserves_t_and_cull_frustum_rejects_behind()
    -> Result<(), ViewError> {
        let proto = MeshProto::new(
            MeshProtoId(7),
            box_local_tris([-0.5, -0.5, 0.0], [0.5, 0.5, 1.0]),
        );
        let local_aabb = proto.local_aabb();

        // Instance 0: inside frustum, rotated 45 deg around Z, scaled (2, 2, 3), translated to (0, 12, 0).
        let (s, c) = FRAC_PI_4.sin_cos();
        let xform_in = [
            [2.0 * c, 2.0 * s, 0.0, 0.0],
            [-2.0 * s, 2.0 * c, 0.0, 0.0],
            [0.0, 0.0, 3.0, 0.0],
            [0.0, 12.0, 0.0, 1.0],
        ];
        // Instance 1: behind camera at (0, -20, 0).
        let inst_in = TlasInstance::from_transform(NodeId(10), 0, xform_in, local_aabb)?;
        let inst_behind =
            TlasInstance::from_translation(NodeId(20), 0, [0.0, -20.0, 0.0], local_aabb)?;
        // Instance 2: in frustum at (2, 16, 0) but hidden via DenyList.
        let inst_denied =
            TlasInstance::from_translation(NodeId(30), 0, [2.0, 16.0, 0.0], local_aabb)?;

        let bvh = TwoLevelBvh::build(&[proto], vec![inst_in, inst_behind, inst_denied]);

        // Unnormalized vertical ray from z=10 downwards with speed 2 m/unit hits top z=3 at t=3.5.
        let hit = bvh
            .pick_ray([0.0, 12.0, 10.0], [0.0, 0.0, -2.0], None, None)
            .ok_or_else(|| {
                ViewError::InvalidScene("expected transformed instance hit".to_owned())
            })?;
        assert_eq!(hit.node_id, NodeId(10));
        assert!((hit.distance - 3.5).abs() < 1e-12);
        assert!((hit.hit_point[2] - 3.0).abs() < 1e-12);

        // Clipping +Z at z=2.0 skips the z=3 top face and hits the bottom z=0 face at t=5.0.
        let mut sbox = SectionBox::unbounded();
        sbox.set_face_offset(FACE_MAX_Z, 2.0)?;
        sbox.set_face_active(FACE_MAX_Z, true)?;
        let clipped_hit = bvh
            .pick_ray([0.0, 12.0, 10.0], [0.0, 0.0, -2.0], Some(&sbox), None)
            .ok_or_else(|| ViewError::InvalidScene("expected sectioned instance hit".to_owned()))?;
        assert_eq!(clipped_hit.node_id, NodeId(10));
        assert!((clipped_hit.distance - 5.0).abs() < 1e-12);
        assert!(clipped_hit.hit_point[2].abs() < 1e-12);

        // Camera at (0, -2, 1.5) looking toward target (0, 12, 1.5) along +Y.
        let cam = OrbitCamera::new(
            [0.0, 12.0, 1.5],
            0.0,
            0.0,
            14.0,
            ProjectionMode::Perspective {
                fov_y_rad: FRAC_PI_4,
            },
        )?
        .with_clip_planes(1.0, 100.0)?;
        let planes = cam.frustum_planes_f64(16.0 / 9.0)?;

        let visible_all = bvh.cull_frustum(&planes, None);
        assert!(visible_all.contains(&0));
        assert!(!visible_all.contains(&1));
        assert!(visible_all.contains(&2));

        let deny = VisibilityMode::DenyList(HashSet::from([NodeId(30)]));
        let visible_filtered = bvh.cull_frustum(&planes, Some(&deny));
        assert_eq!(visible_filtered, vec![0]);

        Ok(())
    }

    #[test]
    fn closest_point_analytical_slab_and_signed_inside_outside() -> Result<(), ViewError> {
        let mut tris = Vec::new();
        push_box_tris(&mut tris, [0.0, 0.0, 0.0], [10.0, 10.0, 2.0], NodeId(10));
        let bvh = SceneBvh::build(tris);

        // Direct AABB distance check.
        let slab_aabb = Aabb3 {
            min: [0.0, 0.0, 0.0],
            max: [10.0, 10.0, 2.0],
        };
        assert!(aabb_distance_sq(&slab_aabb, [5.0, 5.0, 1.0]).abs() < 1e-12);
        assert!((aabb_distance_sq(&slab_aabb, [13.0, 14.0, 2.0]) - 25.0).abs() < 1e-12);
        assert!(aabb_distance_sq(&Aabb3::EMPTY, [0.0, 0.0, 0.0]).is_infinite());

        // Direct triangle Voronoi check (face interior and vertex).
        let cp_face = closest_point_on_triangle(
            [0.25, 0.25, 3.0],
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
        );
        assert!((cp_face[0] - 0.25).abs() < 1e-12);
        assert!((cp_face[1] - 0.25).abs() < 1e-12);
        assert!(cp_face[2].abs() < 1e-12);

        // Above top face: positive signed distance, +Z outward normal.
        let above = bvh
            .closest_point([5.0, 5.0, 5.5], 10.0, None)
            .ok_or_else(|| ViewError::InvalidScene("expected hit above slab".to_owned()))?;
        assert_eq!(above.node_id, NodeId(10));
        assert!((above.closest_point[0] - 5.0).abs() < 1e-12);
        assert!((above.closest_point[1] - 5.0).abs() < 1e-12);
        assert!((above.closest_point[2] - 2.0).abs() < 1e-12);
        assert!((above.unsigned_distance_m - 3.5).abs() < 1e-12);
        assert!((above.signed_distance_m - 3.5).abs() < 1e-12);
        assert!(above.normal[0].abs() < 1e-12);
        assert!(above.normal[1].abs() < 1e-12);
        assert!((above.normal[2] - 1.0).abs() < 1e-12);

        // Off corner (13, 14, 2) -> distance 5.0 to corner (10, 10, 2).
        let corner = bvh
            .closest_point([13.0, 14.0, 2.0], 10.0, None)
            .ok_or_else(|| ViewError::InvalidScene("expected corner hit".to_owned()))?;
        assert!((corner.closest_point[0] - 10.0).abs() < 1e-12);
        assert!((corner.closest_point[1] - 10.0).abs() < 1e-12);
        assert!((corner.closest_point[2] - 2.0).abs() < 1e-12);
        assert!((corner.unsigned_distance_m - 5.0).abs() < 1e-12);
        assert!((corner.signed_distance_m - 5.0).abs() < 1e-12);

        // Inside slab at z = 1.75 (0.25 m below top face): negative signed distance.
        let inside = bvh
            .closest_point([5.0, 5.0, 1.75], 10.0, None)
            .ok_or_else(|| ViewError::InvalidScene("expected inside hit".to_owned()))?;
        assert!((inside.closest_point[2] - 2.0).abs() < 1e-12);
        assert!((inside.unsigned_distance_m - 0.25).abs() < 1e-12);
        assert!((inside.signed_distance_m + 0.25).abs() < 1e-12);
        assert!((inside.normal[2] - 1.0).abs() < 1e-12);

        // Exact surface contact with max_dist = 0.0.
        let on_surf = bvh
            .closest_point([5.0, 5.0, 2.0], 0.0, None)
            .ok_or_else(|| ViewError::InvalidScene("expected surface contact".to_owned()))?;
        assert!(on_surf.unsigned_distance_m.abs() < 1e-12);
        assert!(on_surf.signed_distance_m.abs() < 1e-12);

        // Beyond max_dist returns None.
        assert!(bvh.closest_point([5.0, 5.0, 5.5], 3.0, None).is_none());

        Ok(())
    }

    #[test]
    fn closest_point_respects_allow_and_deny_visibility() -> Result<(), ViewError> {
        let mut tris = Vec::new();
        push_box_tris(&mut tris, [0.0, 0.0, 0.0], [2.0, 2.0, 2.0], NodeId(100));
        push_box_tris(&mut tris, [5.0, 0.0, 0.0], [7.0, 2.0, 2.0], NodeId(200));
        let bvh = SceneBvh::build(tris);

        let query = [3.0, 1.0, 1.0];
        let unfiltered = bvh
            .closest_point(query, 10.0, None)
            .ok_or_else(|| ViewError::InvalidScene("expected unfiltered hit".to_owned()))?;
        assert_eq!(unfiltered.node_id, NodeId(100));
        assert!((unfiltered.unsigned_distance_m - 1.0).abs() < 1e-12);

        let deny = VisibilityMode::DenyList(HashSet::from([NodeId(100)]));
        let denied = bvh
            .closest_point(query, 10.0, Some(&deny))
            .ok_or_else(|| ViewError::InvalidScene("expected denied fallback hit".to_owned()))?;
        assert_eq!(denied.node_id, NodeId(200));
        assert!((denied.unsigned_distance_m - 2.0).abs() < 1e-12);

        let allow = VisibilityMode::AllowList(HashSet::from([NodeId(200)]));
        let allowed = bvh
            .closest_point(query, 10.0, Some(&allow))
            .ok_or_else(|| ViewError::InvalidScene("expected allow-list hit".to_owned()))?;
        assert_eq!(allowed.node_id, NodeId(200));
        assert!((allowed.unsigned_distance_m - 2.0).abs() < 1e-12);

        let empty_allow = VisibilityMode::AllowList(HashSet::new());
        assert!(bvh.closest_point(query, 10.0, Some(&empty_allow)).is_none());
        Ok(())
    }

    #[test]
    fn two_level_bvh_closest_point_rotated_scaled_matches_scene_bvh() -> Result<(), ViewError> {
        let local_tris = box_local_tris([-0.5, -0.5, 0.0], [0.5, 0.5, 1.0]);
        let proto = MeshProto::new(MeshProtoId(9), local_tris.clone());
        let local_aabb = proto.local_aabb();

        // Rotated 45 deg around Z, non-uniformly scaled (2, 3, 4), translated to (10, -5, 2).
        let (s, c) = FRAC_PI_4.sin_cos();
        let xform_a = [
            [2.0 * c, 2.0 * s, 0.0, 0.0],
            [-3.0 * s, 3.0 * c, 0.0, 0.0],
            [0.0, 0.0, 4.0, 0.0],
            [10.0, -5.0, 2.0, 1.0],
        ];
        let xform_b = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [-10.0, 0.0, 0.0, 1.0],
        ];

        let inst_a = TlasInstance::from_transform(NodeId(10), 0, xform_a, local_aabb)?;
        let inst_b = TlasInstance::from_transform(NodeId(20), 0, xform_b, local_aabb)?;
        let two_level = TwoLevelBvh::build(&[proto], vec![inst_a, inst_b]);

        // Build exact world-space SceneBvh reference from transformed triangles.
        let mut world_tris = Vec::with_capacity(local_tris.len() * 2);
        for (node_id, xform) in [(NodeId(10), xform_a), (NodeId(20), xform_b)] {
            for tri in &local_tris {
                world_tris.push(SceneTriangle::new(
                    transform_point3_f64(xform, tri.v0),
                    transform_point3_f64(xform, tri.v1),
                    transform_point3_f64(xform, tri.v2),
                    node_id,
                    tri.triangle_index,
                ));
            }
        }
        let scene_bvh = SceneBvh::build(world_tris);

        let queries = [
            [12.5, -3.2, 4.0],  // outside rotated/scaled side face
            [10.0, -5.0, 8.25], // above top face
            [10.1, -4.9, 5.6],  // inside rotated/scaled box
            [14.0, -1.0, 9.0],  // outside corner
        ];
        for q in queries {
            let ref_hit = scene_bvh
                .closest_point(q, 25.0, None)
                .ok_or_else(|| ViewError::InvalidScene("expected SceneBvh hit".to_owned()))?;
            let inst_hit = two_level
                .closest_point(q, 25.0, None)
                .ok_or_else(|| ViewError::InvalidScene("expected TwoLevelBvh hit".to_owned()))?;

            assert_eq!(inst_hit.node_id, ref_hit.node_id);
            assert!((inst_hit.unsigned_distance_m - ref_hit.unsigned_distance_m).abs() < 1e-9);
            assert!((inst_hit.signed_distance_m - ref_hit.signed_distance_m).abs() < 1e-9);
            for axis in 0..3 {
                assert!((inst_hit.closest_point[axis] - ref_hit.closest_point[axis]).abs() < 1e-9);
                assert!((inst_hit.normal[axis] - ref_hit.normal[axis]).abs() < 1e-9);
            }
        }

        // VisibilityMode::DenyList skips NodeId(10) and finds NodeId(20).
        let deny = VisibilityMode::DenyList(HashSet::from([NodeId(10)]));
        let fallback = two_level
            .closest_point([10.0, -5.0, 4.0], 50.0, Some(&deny))
            .ok_or_else(|| ViewError::InvalidScene("expected fallback instance hit".to_owned()))?;
        assert_eq!(fallback.node_id, NodeId(20));

        Ok(())
    }
}
