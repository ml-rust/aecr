//! Narrow-phase clash evaluation between linked elements.
//!
//! Exact geometry queries come from `cadr::brep::collision` (OBB SAT, triangle-OBB SAT,
//! Moeller triangle-triangle, exact triangle distance, GJK/EPA, closed-mesh containment) and
//! `cadr::brep::TriangleBvh`. This module keeps only the aecr clash policy: AABB fast-reject,
//! duplicate detection, tolerance and clearance thresholds, and clash-point reporting.

use cadr::brep::collision::{
    self, ConvexShape, DEFAULT_RAY_DIR, GjkResult, Obb, Triangle, closed_mesh_containment_depth,
    epa_penetration, gjk_distance, obb_obb_overlap, triangle_obb_overlap,
    triangle_triangle_distance, triangle_triangle_intersection,
};
use cadr::brep::{BvhAabb, TriangleBvh};

use super::clash::ClashKind;
use super::links::{Cylinder, LinkedElement, NarrowGeometry, OrientedBox};

const DUPLICATE_MIN_TOL_M: f64 = 1e-4;
/// Triangle-AABB gap at or below which a triangle pair is tested for intersection.
const TRI_TOUCH_GAP_M: f64 = 1e-12;
/// Padding added to BVH query boxes so the coarse query is a strict superset of the exact
/// per-pair AABB-gap filter that follows it.
const BVH_QUERY_PAD_M: f64 = 1e-9;
/// Relative padding (per unit of coordinate magnitude) that absorbs rounding in BVH queries.
const BVH_QUERY_PAD_REL: f64 = 1e-12;

fn to_cylinder(cyl: &Cylinder) -> collision::Cylinder {
    collision::Cylinder {
        p0: cyl.p0,
        p1: cyl.p1,
        radius: cyl.radius,
    }
}

fn to_obb(obb: &OrientedBox) -> Obb {
    Obb {
        center: obb.center,
        axes: obb.axes,
        half_extents: obb.half_extents,
    }
}

/// Evaluates narrow-phase hard interference, duplicate overlap, or clearance violation
/// between two [`LinkedElement`]s using their exact [`NarrowGeometry`] when present.
pub(crate) fn evaluate_element_pair(
    a: &LinkedElement,
    b: &LinkedElement,
    clearance_m: f64,
    tolerance_m: f64,
) -> Option<(ClashKind, [f64; 3])> {
    let gx = (a.aabb_min[0] - b.aabb_max[0]).max(b.aabb_min[0] - a.aabb_max[0]);
    let gy = (a.aabb_min[1] - b.aabb_max[1]).max(b.aabb_min[1] - a.aabb_max[1]);
    let gz = (a.aabb_min[2] - b.aabb_max[2]).max(b.aabb_min[2] - a.aabb_max[2]);

    // Coarse AABB fast-reject: narrow shapes always lie inside their AABBs.
    if gx >= 0.0 || gy >= 0.0 || gz >= 0.0 {
        if clearance_m <= 0.0 {
            return None;
        }
        let dx = gx.max(0.0);
        let dy = gy.max(0.0);
        let dz = gz.max(0.0);
        let aabb_dist = (dx * dx + dy * dy + dz * dz).sqrt();
        if aabb_dist >= clearance_m - tolerance_m {
            return None;
        }
    }

    if is_narrow_duplicate(a, b, tolerance_m.max(DUPLICATE_MIN_TOL_M)) {
        let mid = [
            0.5 * (a.aabb_min[0].max(b.aabb_min[0]) + a.aabb_max[0].min(b.aabb_max[0])),
            0.5 * (a.aabb_min[1].max(b.aabb_min[1]) + a.aabb_max[1].min(b.aabb_max[1])),
            0.5 * (a.aabb_min[2].max(b.aabb_min[2]) + a.aabb_max[2].min(b.aabb_max[2])),
        ];
        return Some((ClashKind::Duplicate, mid));
    }

    let aabb_a = || OrientedBox::from_aabb(a.aabb_min, a.aabb_max);
    let aabb_b = || OrientedBox::from_aabb(b.aabb_min, b.aabb_max);
    let (clr, tol) = (clearance_m, tolerance_m);
    match (&a.narrow_geometry, &b.narrow_geometry) {
        (None, None) => evaluate_aabb_only(a, b, gx, gy, gz, clr, tol),
        (Some(NarrowGeometry::OrientedBox(oa)), Some(NarrowGeometry::OrientedBox(ob))) => {
            eval_obb_obb(&to_obb(oa), &to_obb(ob), clr, tol)
        }
        (Some(NarrowGeometry::OrientedBox(oa)), None) => {
            eval_obb_obb(&to_obb(oa), &to_obb(&aabb_b()), clr, tol)
        }
        (None, Some(NarrowGeometry::OrientedBox(ob))) => {
            eval_obb_obb(&to_obb(&aabb_a()), &to_obb(ob), clr, tol)
        }
        (Some(NarrowGeometry::Cylinder(ca)), Some(NarrowGeometry::Cylinder(cb))) => {
            eval_convex_pair(&to_cylinder(ca), &to_cylinder(cb), clr, tol)
        }
        (Some(NarrowGeometry::Cylinder(ca)), Some(NarrowGeometry::OrientedBox(ob))) => {
            eval_convex_pair(&to_cylinder(ca), &to_obb(ob), clr, tol)
        }
        (Some(NarrowGeometry::OrientedBox(oa)), Some(NarrowGeometry::Cylinder(cb))) => {
            eval_convex_pair(&to_obb(oa), &to_cylinder(cb), clr, tol)
        }
        (Some(NarrowGeometry::Cylinder(ca)), None) => {
            eval_convex_pair(&to_cylinder(ca), &to_obb(&aabb_b()), clr, tol)
        }
        (None, Some(NarrowGeometry::Cylinder(cb))) => {
            eval_convex_pair(&to_obb(&aabb_a()), &to_cylinder(cb), clr, tol)
        }
        (Some(NarrowGeometry::Triangles(ta)), Some(NarrowGeometry::Triangles(tb))) => {
            eval_tris_tris(ta, tb, a.centroid, b.centroid, clr, tol)
        }
        (Some(NarrowGeometry::Triangles(ta)), Some(NarrowGeometry::OrientedBox(ob))) => {
            eval_tris_obb(ta, ob, clr, tol)
        }
        (Some(NarrowGeometry::OrientedBox(oa)), Some(NarrowGeometry::Triangles(tb))) => {
            eval_tris_obb(tb, oa, clr, tol)
        }
        (Some(NarrowGeometry::Triangles(ta)), None) => eval_tris_obb(ta, &aabb_b(), clr, tol),
        (None, Some(NarrowGeometry::Triangles(tb))) => eval_tris_obb(tb, &aabb_a(), clr, tol),
        (Some(NarrowGeometry::Triangles(ta)), Some(NarrowGeometry::Cylinder(cb))) => {
            eval_tris_cyl(ta, cb, clr, tol)
        }
        (Some(NarrowGeometry::Cylinder(ca)), Some(NarrowGeometry::Triangles(tb))) => {
            eval_tris_cyl(tb, ca, clr, tol)
        }
    }
}

fn evaluate_aabb_only(
    a: &LinkedElement,
    b: &LinkedElement,
    gx: f64,
    gy: f64,
    gz: f64,
    clearance_m: f64,
    tolerance_m: f64,
) -> Option<(ClashKind, [f64; 3])> {
    if gx < 0.0 && gy < 0.0 && gz < 0.0 {
        let pen = (-gx).min(-gy).min(-gz);
        if pen > tolerance_m {
            let overlap_mid = [
                0.5 * (a.aabb_min[0].max(b.aabb_min[0]) + a.aabb_max[0].min(b.aabb_max[0])),
                0.5 * (a.aabb_min[1].max(b.aabb_min[1]) + a.aabb_max[1].min(b.aabb_max[1])),
                0.5 * (a.aabb_min[2].max(b.aabb_min[2]) + a.aabb_max[2].min(b.aabb_max[2])),
            ];
            return Some((ClashKind::Hard { penetration_m: pen }, overlap_mid));
        }
        return None;
    }

    if clearance_m <= 0.0 {
        return None;
    }
    let dx = gx.max(0.0);
    let dy = gy.max(0.0);
    let dz = gz.max(0.0);
    let dist = (dx * dx + dy * dy + dz * dz).sqrt();
    if dist < clearance_m - tolerance_m {
        let mut pt = [0.0; 3];
        for k in 0..3 {
            let ca = if a.aabb_max[k] < b.aabb_min[k] {
                a.aabb_max[k]
            } else if b.aabb_max[k] < a.aabb_min[k] {
                a.aabb_min[k]
            } else {
                0.5 * (a.aabb_min[k].max(b.aabb_min[k]) + a.aabb_max[k].min(b.aabb_max[k]))
            };
            let cb = if b.aabb_max[k] < a.aabb_min[k] {
                b.aabb_max[k]
            } else if a.aabb_max[k] < b.aabb_min[k] {
                b.aabb_min[k]
            } else {
                ca
            };
            pt[k] = 0.5 * (ca + cb);
        }
        return Some((
            ClashKind::Clearance {
                distance_m: dist,
                required_clearance_m: clearance_m,
            },
            pt,
        ));
    }
    None
}

fn is_narrow_duplicate(a: &LinkedElement, b: &LinkedElement, dup_tol: f64) -> bool {
    if a.kind != b.kind {
        return false;
    }
    let aabb_match = (0..3).all(|k| {
        (a.aabb_min[k] - b.aabb_min[k]).abs() <= dup_tol
            && (a.aabb_max[k] - b.aabb_max[k]).abs() <= dup_tol
    });
    if !aabb_match {
        return false;
    }
    match (&a.narrow_geometry, &b.narrow_geometry) {
        (None, None) => true,
        (Some(NarrowGeometry::OrientedBox(oa)), Some(NarrowGeometry::OrientedBox(ob))) => {
            let a_in_b = oa
                .corners()
                .iter()
                .all(|&c| norm3(sub3(c, ob.closest_point(c))) <= dup_tol);
            let b_in_a = ob
                .corners()
                .iter()
                .all(|&c| norm3(sub3(c, oa.closest_point(c))) <= dup_tol);
            a_in_b && b_in_a
        }
        (Some(NarrowGeometry::Cylinder(ca)), Some(NarrowGeometry::Cylinder(cb))) => {
            if (ca.radius - cb.radius).abs() > dup_tol {
                return false;
            }
            let same_dir =
                norm3(sub3(ca.p0, cb.p0)) <= dup_tol && norm3(sub3(ca.p1, cb.p1)) <= dup_tol;
            let flip_dir =
                norm3(sub3(ca.p0, cb.p1)) <= dup_tol && norm3(sub3(ca.p1, cb.p0)) <= dup_tol;
            same_dir || flip_dir
        }
        (Some(NarrowGeometry::Triangles(ta)), Some(NarrowGeometry::Triangles(tb))) => {
            ta.len() == tb.len()
                && norm3(sub3(a.centroid, b.centroid)) <= dup_tol
                && (a.volume_m3 - b.volume_m3).abs() <= dup_tol
        }
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Clash policy over cadr collision queries
// ---------------------------------------------------------------------------

/// Reports a clearance violation when `distance_m` is inside the required clearance band.
fn clearance_hit(
    distance_m: f64,
    clearance_m: f64,
    tolerance_m: f64,
    point: [f64; 3],
) -> Option<(ClashKind, [f64; 3])> {
    (clearance_m > 0.0 && distance_m < clearance_m - tolerance_m).then_some((
        ClashKind::Clearance {
            distance_m,
            required_clearance_m: clearance_m,
        },
        point,
    ))
}

/// Reports a hard clash when `penetration_m` exceeds the tolerance.
fn hard_hit(
    penetration_m: f64,
    tolerance_m: f64,
    point: [f64; 3],
) -> Option<(ClashKind, [f64; 3])> {
    (penetration_m > tolerance_m).then_some((ClashKind::Hard { penetration_m }, point))
}

fn eval_obb_obb(
    a: &Obb,
    b: &Obb,
    clearance_m: f64,
    tolerance_m: f64,
) -> Option<(ClashKind, [f64; 3])> {
    if let Some(overlap) = obb_obb_overlap(a, b) {
        return hard_hit(overlap.depth, tolerance_m, overlap.point);
    }
    if clearance_m <= 0.0 {
        return None;
    }
    match gjk_distance(a, b) {
        GjkResult::Separated {
            distance,
            point_a,
            point_b,
        } => clearance_hit(
            distance,
            clearance_m,
            tolerance_m,
            midpoint3(point_a, point_b),
        ),
        GjkResult::Intersecting(_) => None,
    }
}

fn eval_convex_pair<A: ConvexShape, B: ConvexShape>(
    a: &A,
    b: &B,
    clearance_m: f64,
    tolerance_m: f64,
) -> Option<(ClashKind, [f64; 3])> {
    match gjk_distance(a, b) {
        GjkResult::Separated {
            distance,
            point_a,
            point_b,
        } => clearance_hit(
            distance,
            clearance_m,
            tolerance_m,
            midpoint3(point_a, point_b),
        ),
        GjkResult::Intersecting(simplex) => {
            let pen = epa_penetration(a, b, &simplex)?;
            hard_hit(pen.depth, tolerance_m, pen.contact_point())
        }
    }
}

fn eval_tris_obb(
    tris: &[[[f64; 3]; 3]],
    obb: &OrientedBox,
    clearance_m: f64,
    tolerance_m: f64,
) -> Option<(ClashKind, [f64; 3])> {
    if tris.is_empty() {
        return None;
    }
    let box_shape = to_obb(obb);
    let mut best_pen = 0.0_f64;
    let mut hit_pts = Vec::new();

    for tri in tris {
        if let Some(overlap) = triangle_obb_overlap(tri, &box_shape) {
            if overlap.depth > best_pen {
                best_pen = overlap.depth;
            }
            if overlap.depth > tolerance_m {
                hit_pts.push(overlap.point);
            }
        }
    }

    if !hit_pts.is_empty() && best_pen > tolerance_m {
        return hard_hit(best_pen, tolerance_m, average_points(&hit_pts));
    }
    if best_pen > 0.0 || clearance_m <= 0.0 {
        return None;
    }

    let (obb_min, obb_max) = obb.world_aabb();
    let obb_box = BvhAabb {
        min: obb_min,
        max: obb_max,
    };
    let mut min_dist = f64::INFINITY;
    let mut best_pt = [0.0; 3];

    for tri in tris {
        if aabb_gap(&tri_box(tri), &obb_box) >= min_dist.min(clearance_m) {
            continue;
        }
        if let GjkResult::Separated {
            distance,
            point_a,
            point_b,
        } = gjk_distance(&Triangle(*tri), &box_shape)
            && distance < min_dist
        {
            min_dist = distance;
            best_pt = midpoint3(point_a, point_b);
        }
    }

    clearance_hit(min_dist, clearance_m, tolerance_m, best_pt)
}

fn eval_tris_cyl(
    tris: &[[[f64; 3]; 3]],
    cyl: &Cylinder,
    clearance_m: f64,
    tolerance_m: f64,
) -> Option<(ClashKind, [f64; 3])> {
    if tris.is_empty() {
        return None;
    }
    let (cyl_min, cyl_max) = cyl.world_aabb();
    let cyl_box = BvhAabb {
        min: cyl_min,
        max: cyl_max,
    };
    let cyl_shape = to_cylinder(cyl);
    let mut max_pen = 0.0_f64;
    let mut hit_pts = Vec::new();
    let mut min_dist = f64::INFINITY;
    let mut best_clear_pt = [0.0; 3];

    for tri in tris {
        let box_dist = aabb_gap(&tri_box(tri), &cyl_box);
        if box_dist >= clearance_m.max(0.0) && box_dist > 0.0 {
            continue;
        }
        let tri_shape = Triangle(*tri);
        match gjk_distance(&tri_shape, &cyl_shape) {
            GjkResult::Intersecting(simplex) => {
                if let Some(pen) = epa_penetration(&tri_shape, &cyl_shape, &simplex) {
                    if pen.depth > max_pen {
                        max_pen = pen.depth;
                    }
                    if pen.depth > tolerance_m {
                        hit_pts.push(pen.contact_point());
                    }
                }
            }
            GjkResult::Separated {
                distance,
                point_a,
                point_b,
            } => {
                if distance < min_dist {
                    min_dist = distance;
                    best_clear_pt = midpoint3(point_a, point_b);
                }
            }
        }
    }

    if !hit_pts.is_empty() && max_pen > tolerance_m {
        return hard_hit(max_pen, tolerance_m, average_points(&hit_pts));
    }
    if max_pen > 0.0 || clearance_m <= 0.0 {
        return None;
    }
    clearance_hit(min_dist, clearance_m, tolerance_m, best_clear_pt)
}

/// Triangle soup vs triangle soup: Moeller intersection, closed-mesh containment, then exact
/// triangle distance for clearance.
///
/// Candidate pairs come from a [`TriangleBvh`] over `tris_b`. Its AABB query is padded to a
/// superset of the exact per-pair AABB-gap filter and returns ascending triangle indices, so
/// pairs are visited in the same order as a full `tris_a x tris_b` scan.
fn eval_tris_tris(
    tris_a: &[[[f64; 3]; 3]],
    tris_b: &[[[f64; 3]; 3]],
    centroid_a: [f64; 3],
    centroid_b: [f64; 3],
    clearance_m: f64,
    tolerance_m: f64,
) -> Option<(ClashKind, [f64; 3])> {
    if tris_a.is_empty() || tris_b.is_empty() {
        return None;
    }

    let bvh_b = TriangleBvh::build(tris_b);
    let boxes_a: Vec<BvhAabb> = tris_a.iter().map(tri_box).collect();
    let boxes_b: Vec<BvhAabb> = tris_b.iter().map(tri_box).collect();

    let mut max_pen = 0.0_f64;
    let mut hit_pts = Vec::new();
    let mut scratch: Vec<usize> = Vec::new();

    for (ta, box_a) in tris_a.iter().zip(&boxes_a) {
        for (ib, gap) in bvh_candidates(&bvh_b, &boxes_b, box_a, TRI_TOUCH_GAP_M, &mut scratch) {
            let Some(tb) = tris_b.get(ib) else {
                continue;
            };
            if gap > TRI_TOUCH_GAP_M {
                continue;
            }
            if let Some(contact) = triangle_triangle_intersection(ta, tb) {
                if contact.depth > max_pen {
                    max_pen = contact.depth;
                }
                if contact.depth > tolerance_m {
                    hit_pts.push(contact.point);
                }
            }
        }
    }

    if !hit_pts.is_empty() && max_pen > tolerance_m {
        return hard_hit(max_pen, tolerance_m, average_points(&hit_pts));
    }

    if max_pen == 0.0 {
        if let Some(pen) = closed_mesh_containment_depth(centroid_b, tris_a, DEFAULT_RAY_DIR)
            && pen > tolerance_m
        {
            return hard_hit(pen, tolerance_m, centroid_b);
        }
        if let Some(pen) = closed_mesh_containment_depth(centroid_a, tris_b, DEFAULT_RAY_DIR)
            && pen > tolerance_m
        {
            return hard_hit(pen, tolerance_m, centroid_a);
        }
    }

    if max_pen > 0.0 || clearance_m <= 0.0 {
        return None;
    }

    let mut min_dist = f64::INFINITY;
    let mut best_pt = [0.0; 3];
    for (ta, box_a) in tris_a.iter().zip(&boxes_a) {
        for (ib, gap) in bvh_candidates(&bvh_b, &boxes_b, box_a, clearance_m, &mut scratch) {
            let Some(tb) = tris_b.get(ib) else {
                continue;
            };
            if gap >= min_dist.min(clearance_m) {
                continue;
            }
            let dist = triangle_triangle_distance(ta, tb);
            let d = dist.distance_sq.sqrt();
            if d < min_dist {
                min_dist = d;
                best_pt = midpoint3(dist.point_a, dist.point_b);
            }
        }
    }

    clearance_hit(min_dist, clearance_m, tolerance_m, best_pt)
}

// ---------------------------------------------------------------------------
// Bounding-box and small vector helpers
// ---------------------------------------------------------------------------

/// Ascending indices of the triangles in `bvh` whose boxes may lie within `gap_m` of `box_a`,
/// each with its exact Euclidean box gap to `box_a`.
///
/// `scratch` is overwritten with the query indices and borrowed by the returned iterator, so one
/// buffer serves every call; drop the iterator before the next call.
fn bvh_candidates<'a>(
    bvh: &TriangleBvh,
    boxes: &'a [BvhAabb],
    box_a: &'a BvhAabb,
    gap_m: f64,
    scratch: &'a mut Vec<usize>,
) -> impl Iterator<Item = (usize, f64)> + 'a {
    let query = box_a.expanded(query_pad(gap_m, box_a));
    bvh.aabb_query_into(&query, scratch);
    scratch
        .iter()
        .filter_map(move |&ib| Some((ib, aabb_gap(box_a, boxes.get(ib)?))))
}

/// Query-box padding covering `gap_m` plus rounding at the magnitude of `bounds`.
fn query_pad(gap_m: f64, bounds: &BvhAabb) -> f64 {
    let magnitude = bounds
        .min
        .iter()
        .chain(&bounds.max)
        .fold(0.0_f64, |acc, v| acc.max(v.abs()));
    gap_m.max(0.0) + BVH_QUERY_PAD_M + BVH_QUERY_PAD_REL * magnitude
}

fn tri_box(tri: &[[f64; 3]; 3]) -> BvhAabb {
    BvhAabb::from_triangle(tri[0], tri[1], tri[2])
}

/// Euclidean gap between two boxes (`0.0` when they overlap or touch).
fn aabb_gap(a: &BvhAabb, b: &BvhAabb) -> f64 {
    a.distance_sq(b).sqrt()
}

fn average_points(pts: &[[f64; 3]]) -> [f64; 3] {
    if pts.is_empty() {
        return [0.0; 3];
    }
    let mut sum = [0.0; 3];
    for p in pts {
        sum = add3(sum, *p);
    }
    scale3(sum, 1.0 / (pts.len() as f64))
}

#[inline]
fn add3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
fn sub3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
fn scale3(a: [f64; 3], s: f64) -> [f64; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

#[inline]
fn midpoint3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        0.5 * (a[0] + b[0]),
        0.5 * (a[1] + b[1]),
        0.5 * (a[2] + b[2]),
    ]
}

#[inline]
fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn norm3(a: [f64; 3]) -> f64 {
    dot3(a, a).sqrt()
}
