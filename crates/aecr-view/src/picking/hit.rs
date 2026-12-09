//! Pick and closest-surface hit records and the shared ray-triangle test options.

use aecr_pig::NodeId;
use cadr::brep::collision;
use cadr::brep::{ParallelTest, RayCull, RayOptions};

use crate::math::{cross3, dot3, sub3};

/// Two-sided ray-triangle test with `1e-9` barycentric edge slack and a scale-relative `1e-12`
/// parallel check, so picking is independent of model units and ray length.
pub(super) const PICK_RAY_OPTIONS: RayOptions = RayOptions {
    cull: RayCull::None,
    bary_eps: 1e-9,
    parallel: ParallelTest::Relative(1e-12),
};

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

impl ClosestSurfaceHit {
    /// Builds the hit for query `point` whose closest point on world triangle `tri` is `closest`
    /// at squared distance `dist_sq`; the sign follows the `(v1 - v0) x (v2 - v0)` normal.
    pub(super) fn from_triangle(
        point: [f64; 3],
        closest: [f64; 3],
        dist_sq: f64,
        tri: [[f64; 3]; 3],
        node_id: NodeId,
        triangle_index: u32,
    ) -> Self {
        let [v0, v1, v2] = tri;
        let raw_n = cross3(sub3(v1, v0), sub3(v2, v0));
        let n_len = norm3(raw_n);
        let normal = if n_len > 1e-18 {
            [raw_n[0] / n_len, raw_n[1] / n_len, raw_n[2] / n_len]
        } else {
            [0.0, 0.0, 0.0]
        };
        let unsigned_distance_m = dist_sq.sqrt();
        let signed_distance_m = if dot3(sub3(point, closest), normal) < 0.0 {
            -unsigned_distance_m
        } else {
            unsigned_distance_m
        };
        Self {
            node_id,
            triangle_index,
            closest_point: closest,
            signed_distance_m,
            unsigned_distance_m,
            normal,
        }
    }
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

/// Computes the exact closest point on triangle `(a, b, c)` to query point `p` using Voronoi
/// region classification in `f64`.
#[inline]
pub fn closest_point_on_triangle(p: [f64; 3], a: [f64; 3], b: [f64; 3], c: [f64; 3]) -> [f64; 3] {
    collision::closest_point_on_triangle(p, &[a, b, c]).point
}

#[inline]
pub(super) fn norm_sq3(a: [f64; 3]) -> f64 {
    dot3(a, a)
}

#[inline]
pub(super) fn norm3(a: [f64; 3]) -> f64 {
    norm_sq3(a).sqrt()
}
