//! Instanced picking primitives: mesh prototypes, per-prototype [`Blas`], and the instance [`Tlas`].

use aecr_pig::{Mat4, NodeId};
use cadr::hlr::Aabb3;
use cadr::{BvhAabb, TriangleBvh};
use serde::{Deserialize, Serialize};

use super::aabb_bvh::{BvhItem, BvhNode, build_bvh, to_aabb3};
use super::hit::{ClosestSurfaceHit, PICK_RAY_OPTIONS, closest_point_on_triangle, norm_sq3};
use crate::error::ViewError;
use crate::math::{
    dot3, invert_mat4_f64, is_finite3, sub3, transform_aabb_f64, transform_point3_f64,
};

/// Relative slack on the local search box of [`Blas::closest_point_world`], absorbing rounding.
const SEARCH_BOX_SLACK: f64 = 1e-9;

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

/// Bottom-level [`TriangleBvh`] over a single [`MeshProto`]'s local-space triangles.
#[derive(Debug, Clone)]
pub struct Blas {
    /// Prototype identifier matching the source [`MeshProto`].
    pub proto_id: MeshProtoId,
    bvh: TriangleBvh,
    /// Prototype triangles in input order; `bvh` triangle indices index this vector.
    triangles: Vec<LocalTriangle>,
}

impl Blas {
    /// Builds a 12-bin SAH [`Blas`] over `proto.triangles`.
    pub fn build(proto: &MeshProto) -> Self {
        let corners: Vec<[[f64; 3]; 3]> = proto
            .triangles
            .iter()
            .map(|tri| [tri.v0, tri.v1, tri.v2])
            .collect();
        Self {
            proto_id: proto.id,
            bvh: TriangleBvh::build(&corners),
            triangles: proto.triangles.clone(),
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
        self.bvh.root_aabb().map(to_aabb3)
    }

    /// Closest two-sided hit `(t, prototype triangle index)` along the local-space ray.
    #[inline]
    pub(super) fn intersect_ray(
        &self,
        local_origin: [f64; 3],
        local_dir: [f64; 3],
        t_min: f64,
        t_max: f64,
    ) -> Option<(f64, u32)> {
        let hit = self.bvh.ray_intersect_filtered(
            local_origin,
            local_dir,
            t_min,
            t_max,
            PICK_RAY_OPTIONS,
            |_| true,
        )?;
        let tri = self.triangles.get(hit.triangle_index)?;
        Some((hit.t, tri.triangle_index))
    }

    /// Offers this instance's triangles to a world-space closest-point search, replacing
    /// `best_hit` when one is nearer than `best_dist_sq` (or within it while `best_hit` is empty).
    ///
    /// `model_to_world` may scale non-uniformly, so local distances do not order world
    /// distances. The local nearest triangle, mapped to world, bounds the world distance from
    /// above; every triangle that can match that bound overlaps the local box enclosing the
    /// world-space ball, and each one found there is measured exactly in world space.
    pub(super) fn closest_point_world(
        &self,
        point: [f64; 3],
        inst: &TlasInstance,
        best_dist_sq: &mut f64,
        best_hit: &mut Option<ClosestSurfaceHit>,
        scratch: &mut Vec<usize>,
    ) {
        let local_point = transform_point3_f64(inst.world_to_local, point);
        if !is_finite3(local_point) {
            return;
        }
        let Some(seed) = self.bvh.point_distance_sq(local_point) else {
            return;
        };
        let seed_world = transform_point3_f64(inst.model_to_world, seed.point);
        let radius = norm_sq3(sub3(point, seed_world)).min(*best_dist_sq).sqrt();
        let query = local_search_box(inst.world_to_local, local_point, radius);

        self.bvh.aabb_query_into(&query, scratch);
        for &idx in scratch.iter() {
            let Some(tri) = self.triangles.get(idx) else {
                continue;
            };
            let world = [
                transform_point3_f64(inst.model_to_world, tri.v0),
                transform_point3_f64(inst.model_to_world, tri.v1),
                transform_point3_f64(inst.model_to_world, tri.v2),
            ];
            let closest = closest_point_on_triangle(point, world[0], world[1], world[2]);
            let dist_sq = norm_sq3(sub3(point, closest));
            let is_better = if best_hit.is_some() {
                dist_sq < *best_dist_sq
            } else {
                dist_sq <= *best_dist_sq
            };
            if is_better {
                *best_dist_sq = dist_sq;
                *best_hit = Some(ClosestSurfaceHit::from_triangle(
                    point,
                    closest,
                    dist_sq,
                    world,
                    inst.node_id,
                    tri.triangle_index,
                ));
            }
        }
    }
}

/// Local-space box enclosing the image of the world ball of `world_radius` around the point
/// mapped to `local_point`: along local axis `k` the ball spans `world_radius` times the norm of
/// row `k` of the linear part of `world_to_local`.
fn local_search_box(world_to_local: Mat4, local_point: [f64; 3], world_radius: f64) -> BvhAabb {
    let [c0, c1, c2, _] = world_to_local;
    let half = |row: [f64; 3], centre: f64| {
        let h = world_radius * dot3(row, row).sqrt();
        h + SEARCH_BOX_SLACK * (h + centre.abs() + 1.0)
    };
    let h = [
        half([c0[0], c1[0], c2[0]], local_point[0]),
        half([c0[1], c1[1], c2[1]], local_point[1]),
        half([c0[2], c1[2], c2[2]], local_point[2]),
    ];
    BvhAabb {
        min: [
            local_point[0] - h[0],
            local_point[1] - h[1],
            local_point[2] - h[2],
        ],
        max: [
            local_point[0] + h[0],
            local_point[1] + h[1],
            local_point[2] + h[2],
        ],
    }
}

/// World-space instance entry referencing a shared [`Blas`] in [`TwoLevelBvh::blas_pool`](super::TwoLevelBvh::blas_pool).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TlasInstance {
    /// Owning PIG node or IFC element identifier.
    pub node_id: NodeId,
    /// Zero-based index into [`TwoLevelBvh::blas_pool`](super::TwoLevelBvh::blas_pool).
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
pub(super) struct TlasLeaf {
    pub(super) aabb: Aabb3,
    pub(super) node_id: NodeId,
    pub(super) orig_idx: u32,
}

/// Top-level 12-bin SAH BVH over world-space [`TlasInstance`] bounding boxes.
#[derive(Debug, Clone)]
pub struct Tlas {
    pub(super) nodes: Vec<BvhNode>,
    pub(super) leaves: Vec<TlasLeaf>,
    pub(super) instances: Vec<TlasInstance>,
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
