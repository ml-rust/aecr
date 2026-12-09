//! Two-level instanced picking: world-space [`Tlas`] over a shared [`Blas`] pool.

use cadr::hlr::Aabb3;

use super::aabb_bvh::{
    FrustumRelation, TraversalStack, aabb_distance_sq, classify_aabb_frustum, planes_are_finite,
    ray_intersects_aabb, traverse_closest_bvh, traverse_ray_bvh,
};
use super::hit::{ClosestSurfaceHit, PickHit, norm_sq3, norm3};
use super::instance::{Blas, MeshProto, Tlas, TlasInstance};
use crate::camera::{OrbitCamera, Ray3};
use crate::error::ViewError;
use crate::math::{is_finite3, transform_point3_f64, transform_vector3_f64};
use crate::scene::VisibilityMode;
use crate::section::SectionBox;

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
        let mut scratch: Vec<usize> = Vec::new();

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
                        inst,
                        best_dist_sq,
                        &mut best_hit,
                        &mut scratch,
                    );
                    *found = best_hit.is_some();
                }
            },
        );

        best_hit
    }
}
