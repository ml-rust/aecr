//! Exact 3D narrow-phase intersection and minimum-clearance geometry kernels.
//!
//! Provides 15-axis OBB-OBB SAT, GJK/EPA convex separation and penetration for
//! cylinders and oriented boxes, Akenine-Moeller 13-axis Triangle-AABB/OBB SAT,
//! and Moeller Triangle-Triangle intersection and exact Euclidean distance.

use super::clash::ClashKind;
use super::links::{Cylinder, LinkedElement, NarrowGeometry, OrientedBox};

const DUPLICATE_MIN_TOL_M: f64 = 1e-4;
const EPS_PARALLEL: f64 = 1e-18;
const EPS_ZERO: f64 = 1e-12;
const MAX_GJK_ITERS: usize = 128;
const MAX_EPA_ITERS: usize = 64;
const MAX_EPA_FACES: usize = 256;

#[derive(Debug, Clone, Copy)]
enum ConvexShape<'a> {
    Obb(&'a OrientedBox),
    Cyl(&'a Cylinder),
    Tri([[f64; 3]; 3]),
}

impl ConvexShape<'_> {
    fn center(self) -> [f64; 3] {
        match self {
            Self::Obb(obb) => obb.center,
            Self::Cyl(cyl) => cyl.centroid(),
            Self::Tri([v0, v1, v2]) => [
                (v0[0] + v1[0] + v2[0]) / 3.0,
                (v0[1] + v1[1] + v2[1]) / 3.0,
                (v0[2] + v1[2] + v2[2]) / 3.0,
            ],
        }
    }

    fn support(self, dir: [f64; 3]) -> [f64; 3] {
        match self {
            Self::Obb(obb) => {
                let mut pt = obb.center;
                for k in 0..3 {
                    let sign = if dot3(dir, obb.axes[k]) >= 0.0 {
                        obb.half_extents[k]
                    } else {
                        -obb.half_extents[k]
                    };
                    pt = add3(pt, scale3(obb.axes[k], sign));
                }
                pt
            }
            Self::Cyl(cyl) => {
                let (axis, _) = cyl.axis_and_length();
                let d_dot_u = dot3(dir, axis);
                let axial = if d_dot_u >= 0.0 { cyl.p1 } else { cyl.p0 };
                let perp = sub3(dir, scale3(axis, d_dot_u));
                let plen = norm3(perp);
                if plen > 1e-15 {
                    add3(axial, scale3(perp, cyl.radius / plen))
                } else {
                    axial
                }
            }
            Self::Tri([v0, v1, v2]) => {
                let d0 = dot3(dir, v0);
                let d1 = dot3(dir, v1);
                let d2 = dot3(dir, v2);
                if d0 >= d1 && d0 >= d2 {
                    v0
                } else if d1 >= d2 {
                    v1
                } else {
                    v2
                }
            }
        }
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

    match (&a.narrow_geometry, &b.narrow_geometry) {
        (None, None) => evaluate_aabb_only(a, b, gx, gy, gz, clearance_m, tolerance_m),
        (Some(NarrowGeometry::OrientedBox(oa)), Some(NarrowGeometry::OrientedBox(ob))) => {
            eval_obb_obb(oa, ob, clearance_m, tolerance_m)
        }
        (Some(NarrowGeometry::OrientedBox(oa)), None) => {
            let ob = OrientedBox::from_aabb(b.aabb_min, b.aabb_max);
            eval_obb_obb(oa, &ob, clearance_m, tolerance_m)
        }
        (None, Some(NarrowGeometry::OrientedBox(ob))) => {
            let oa = OrientedBox::from_aabb(a.aabb_min, a.aabb_max);
            eval_obb_obb(&oa, ob, clearance_m, tolerance_m)
        }
        (Some(NarrowGeometry::Cylinder(ca)), Some(NarrowGeometry::Cylinder(cb))) => {
            eval_convex_pair(
                ConvexShape::Cyl(ca),
                ConvexShape::Cyl(cb),
                clearance_m,
                tolerance_m,
            )
        }
        (Some(NarrowGeometry::Cylinder(ca)), Some(NarrowGeometry::OrientedBox(ob))) => {
            eval_convex_pair(
                ConvexShape::Cyl(ca),
                ConvexShape::Obb(ob),
                clearance_m,
                tolerance_m,
            )
        }
        (Some(NarrowGeometry::OrientedBox(oa)), Some(NarrowGeometry::Cylinder(cb))) => {
            eval_convex_pair(
                ConvexShape::Obb(oa),
                ConvexShape::Cyl(cb),
                clearance_m,
                tolerance_m,
            )
        }
        (Some(NarrowGeometry::Cylinder(ca)), None) => {
            let ob = OrientedBox::from_aabb(b.aabb_min, b.aabb_max);
            eval_convex_pair(
                ConvexShape::Cyl(ca),
                ConvexShape::Obb(&ob),
                clearance_m,
                tolerance_m,
            )
        }
        (None, Some(NarrowGeometry::Cylinder(cb))) => {
            let oa = OrientedBox::from_aabb(a.aabb_min, a.aabb_max);
            eval_convex_pair(
                ConvexShape::Obb(&oa),
                ConvexShape::Cyl(cb),
                clearance_m,
                tolerance_m,
            )
        }
        (Some(NarrowGeometry::Triangles(ta)), Some(NarrowGeometry::Triangles(tb))) => {
            eval_tris_tris(ta, tb, a.centroid, b.centroid, clearance_m, tolerance_m)
        }
        (Some(NarrowGeometry::Triangles(ta)), Some(NarrowGeometry::OrientedBox(ob))) => {
            eval_tris_obb(ta, ob, clearance_m, tolerance_m)
        }
        (Some(NarrowGeometry::OrientedBox(oa)), Some(NarrowGeometry::Triangles(tb))) => {
            eval_tris_obb(tb, oa, clearance_m, tolerance_m)
        }
        (Some(NarrowGeometry::Triangles(ta)), None) => {
            let ob = OrientedBox::from_aabb(b.aabb_min, b.aabb_max);
            eval_tris_obb(ta, &ob, clearance_m, tolerance_m)
        }
        (None, Some(NarrowGeometry::Triangles(tb))) => {
            let oa = OrientedBox::from_aabb(a.aabb_min, a.aabb_max);
            eval_tris_obb(tb, &oa, clearance_m, tolerance_m)
        }
        (Some(NarrowGeometry::Triangles(ta)), Some(NarrowGeometry::Cylinder(cb))) => {
            eval_tris_cyl(ta, cb, clearance_m, tolerance_m)
        }
        (Some(NarrowGeometry::Cylinder(ca)), Some(NarrowGeometry::Triangles(tb))) => {
            eval_tris_cyl(tb, ca, clearance_m, tolerance_m)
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
// 15-Axis OBB vs OBB Separating Axis Theorem + Exact Euclidean Distance
// ---------------------------------------------------------------------------

enum ObbSatOutcome {
    Separated { lower_bound_dist: f64 },
    Overlapping { penetration_m: f64 },
}

fn eval_obb_obb(
    a: &OrientedBox,
    b: &OrientedBox,
    clearance_m: f64,
    tolerance_m: f64,
) -> Option<(ClashKind, [f64; 3])> {
    match obb_sat_test(a, b) {
        ObbSatOutcome::Overlapping { penetration_m } => {
            if penetration_m > tolerance_m {
                let pt = obb_overlap_midpoint(a, b);
                Some((ClashKind::Hard { penetration_m }, pt))
            } else {
                None
            }
        }
        ObbSatOutcome::Separated { lower_bound_dist } => {
            if clearance_m <= 0.0 || lower_bound_dist >= clearance_m - tolerance_m {
                return None;
            }
            let mut simplex = [MinkVertex::ZERO; 4];
            match gjk_closest_or_intersect(ConvexShape::Obb(a), ConvexShape::Obb(b), &mut simplex) {
                GjkOutcome::Disjoint {
                    distance,
                    point_a,
                    point_b,
                } => {
                    if distance < clearance_m - tolerance_m {
                        Some((
                            ClashKind::Clearance {
                                distance_m: distance,
                                required_clearance_m: clearance_m,
                            },
                            midpoint3(point_a, point_b),
                        ))
                    } else {
                        None
                    }
                }
                GjkOutcome::Intersecting(_) => None,
            }
        }
    }
}

fn obb_sat_test(a: &OrientedBox, b: &OrientedBox) -> ObbSatOutcome {
    let delta = sub3(b.center, a.center);
    let mut axes: [[f64; 3]; 15] = [[0.0; 3]; 15];
    let mut count = 0_usize;

    for ax in a.axes {
        axes[count] = ax;
        count += 1;
    }
    for ax in b.axes {
        axes[count] = ax;
        count += 1;
    }
    for ai in a.axes {
        for bj in b.axes {
            let c = cross3(ai, bj);
            let n2 = norm_sq3(c);
            if n2 > EPS_PARALLEL {
                let inv = 1.0 / n2.sqrt();
                axes[count] = scale3(c, inv);
                count += 1;
            }
        }
    }

    let mut max_sep = f64::NEG_INFINITY;
    let mut min_pen = f64::INFINITY;

    for &axis in &axes[..count] {
        let dist_proj = dot3(delta, axis).abs();
        let ra = a.half_extents[0] * dot3(a.axes[0], axis).abs()
            + a.half_extents[1] * dot3(a.axes[1], axis).abs()
            + a.half_extents[2] * dot3(a.axes[2], axis).abs();
        let rb = b.half_extents[0] * dot3(b.axes[0], axis).abs()
            + b.half_extents[1] * dot3(b.axes[1], axis).abs()
            + b.half_extents[2] * dot3(b.axes[2], axis).abs();
        let sep = dist_proj - (ra + rb);
        if sep > 0.0 {
            max_sep = max_sep.max(sep);
        } else {
            min_pen = min_pen.min(-sep);
        }
    }

    if max_sep > 0.0 {
        ObbSatOutcome::Separated {
            lower_bound_dist: max_sep,
        }
    } else {
        ObbSatOutcome::Overlapping {
            penetration_m: min_pen.max(0.0),
        }
    }
}

fn obb_overlap_midpoint(a: &OrientedBox, b: &OrientedBox) -> [f64; 3] {
    let mut pts = Vec::with_capacity(32);
    collect_obb_clipped_points(a, b, &mut pts);
    collect_obb_clipped_points(b, a, &mut pts);
    if pts.is_empty() {
        return midpoint3(a.closest_point(b.center), b.closest_point(a.center));
    }
    let mut sum = [0.0; 3];
    for p in &pts {
        sum = add3(sum, *p);
    }
    scale3(sum, 1.0 / (pts.len() as f64))
}

fn collect_obb_clipped_points(src: &OrientedBox, target: &OrientedBox, out: &mut Vec<[f64; 3]>) {
    const EDGES: [(usize, usize); 12] = [
        (0, 1),
        (2, 3),
        (4, 5),
        (6, 7),
        (0, 2),
        (1, 3),
        (4, 6),
        (5, 7),
        (0, 4),
        (1, 5),
        (2, 6),
        (3, 7),
    ];
    let corners = src.corners();
    let local_corners: [[f64; 3]; 8] = std::array::from_fn(|i| to_obb_local(target, corners[i]));
    for lc in local_corners {
        if lc[0].abs() <= target.half_extents[0] + 1e-9
            && lc[1].abs() <= target.half_extents[1] + 1e-9
            && lc[2].abs() <= target.half_extents[2] + 1e-9
        {
            out.push(from_obb_local(target, lc));
        }
    }
    for (i0, i1) in EDGES {
        if let Some((q0, q1)) =
            clip_segment_aabb(local_corners[i0], local_corners[i1], target.half_extents)
        {
            out.push(from_obb_local(target, q0));
            out.push(from_obb_local(target, q1));
        }
    }
}

fn clip_segment_aabb(
    p0: [f64; 3],
    p1: [f64; 3],
    half_extents: [f64; 3],
) -> Option<([f64; 3], [f64; 3])> {
    let mut t0 = 0.0_f64;
    let mut t1 = 1.0_f64;
    let d = sub3(p1, p0);
    for k in 0..3 {
        let min_b = -half_extents[k] - 1e-12;
        let max_b = half_extents[k] + 1e-12;
        if d[k].abs() <= 1e-15 {
            if p0[k] < min_b || p0[k] > max_b {
                return None;
            }
        } else {
            let inv = 1.0 / d[k];
            let mut enter = (min_b - p0[k]) * inv;
            let mut exit = (max_b - p0[k]) * inv;
            if enter > exit {
                std::mem::swap(&mut enter, &mut exit);
            }
            t0 = t0.max(enter);
            t1 = t1.min(exit);
            if t0 > t1 {
                return None;
            }
        }
    }
    Some((add3(p0, scale3(d, t0)), add3(p0, scale3(d, t1))))
}

// ---------------------------------------------------------------------------
// Unified GJK Distance + EPA Penetration (Cylinders, OBBs, Triangles)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct MinkVertex {
    v: [f64; 3],
    a: [f64; 3],
    b: [f64; 3],
}

impl MinkVertex {
    const ZERO: Self = Self {
        v: [0.0; 3],
        a: [0.0; 3],
        b: [0.0; 3],
    };
}

enum GjkOutcome {
    Disjoint {
        distance: f64,
        point_a: [f64; 3],
        point_b: [f64; 3],
    },
    Intersecting(usize),
}

fn support_mink(a: ConvexShape<'_>, b: ConvexShape<'_>, dir: [f64; 3]) -> MinkVertex {
    let pa = a.support(dir);
    let pb = b.support(scale3(dir, -1.0));
    MinkVertex {
        v: sub3(pa, pb),
        a: pa,
        b: pb,
    }
}

fn eval_convex_pair(
    a: ConvexShape<'_>,
    b: ConvexShape<'_>,
    clearance_m: f64,
    tolerance_m: f64,
) -> Option<(ClashKind, [f64; 3])> {
    let mut simplex = [MinkVertex::ZERO; 4];
    match gjk_closest_or_intersect(a, b, &mut simplex) {
        GjkOutcome::Disjoint {
            distance,
            point_a,
            point_b,
        } => {
            if clearance_m > 0.0 && distance < clearance_m - tolerance_m {
                Some((
                    ClashKind::Clearance {
                        distance_m: distance,
                        required_clearance_m: clearance_m,
                    },
                    midpoint3(point_a, point_b),
                ))
            } else {
                None
            }
        }
        GjkOutcome::Intersecting(len) => {
            let (penetration_m, clash_pt) = epa_penetration(a, b, simplex, len)?;
            if penetration_m > tolerance_m {
                Some((ClashKind::Hard { penetration_m }, clash_pt))
            } else {
                None
            }
        }
    }
}

fn gjk_closest_or_intersect(
    a: ConvexShape<'_>,
    b: ConvexShape<'_>,
    simplex: &mut [MinkVertex; 4],
) -> GjkOutcome {
    let init_dir = sub3(a.center(), b.center());
    let d0 = if norm_sq3(init_dir) > 1e-24 {
        init_dir
    } else {
        [1.0, 0.0, 0.0]
    };

    simplex[0] = support_mink(a, b, d0);
    let mut len = 1_usize;

    for _ in 0..MAX_GJK_ITERS {
        let (p, pa, pb, contains_origin) = reduce_simplex_and_closest(simplex, &mut len);
        let dist_sq = norm_sq3(p);
        if contains_origin || dist_sq <= 1e-24 {
            return GjkOutcome::Intersecting(len);
        }
        let dist = dist_sq.sqrt();
        let search_dir = scale3(p, -1.0 / dist);
        let w = support_mink(a, b, search_dir);

        let w_proj_along_p = dot3(w.v, p) / dist;
        let gap = dist - w_proj_along_p;
        if gap <= 1e-10 * (1.0 + dist) {
            return GjkOutcome::Disjoint {
                distance: dist,
                point_a: pa,
                point_b: pb,
            };
        }

        let dup = simplex[..len]
            .iter()
            .any(|s| norm_sq3(sub3(s.v, w.v)) <= 1e-22);
        if dup || len >= 4 {
            return GjkOutcome::Disjoint {
                distance: dist,
                point_a: pa,
                point_b: pb,
            };
        }

        simplex[len] = w;
        len += 1;
    }

    let (p, pa, pb, contains_origin) = reduce_simplex_and_closest(simplex, &mut len);
    if contains_origin || norm_sq3(p) <= 1e-24 {
        GjkOutcome::Intersecting(len)
    } else {
        GjkOutcome::Disjoint {
            distance: norm3(p),
            point_a: pa,
            point_b: pb,
        }
    }
}

fn reduce_simplex_and_closest(
    pts: &mut [MinkVertex; 4],
    len: &mut usize,
) -> ([f64; 3], [f64; 3], [f64; 3], bool) {
    match *len {
        0 => ([0.0; 3], [0.0; 3], [0.0; 3], false),
        1 => {
            let v0 = pts[0];
            let inside = norm_sq3(v0.v) <= 1e-24;
            (v0.v, v0.a, v0.b, inside)
        }
        2 => reduce_segment(pts, len),
        3 => reduce_triangle(pts, len),
        _ => reduce_tetrahedron(pts, len),
    }
}

fn reduce_segment(
    pts: &mut [MinkVertex; 4],
    len: &mut usize,
) -> ([f64; 3], [f64; 3], [f64; 3], bool) {
    let v0 = pts[0];
    let v1 = pts[1];
    let ab = sub3(v1.v, v0.v);
    let denom = dot3(ab, ab);
    if denom <= 1e-24 {
        *len = 1;
        return (v0.v, v0.a, v0.b, norm_sq3(v0.v) <= 1e-24);
    }
    let t = (-dot3(v0.v, ab) / denom).clamp(0.0, 1.0);
    if t <= 1e-12 {
        *len = 1;
        return (v0.v, v0.a, v0.b, norm_sq3(v0.v) <= 1e-24);
    }
    if t >= 1.0 - 1e-12 {
        pts[0] = v1;
        *len = 1;
        return (v1.v, v1.a, v1.b, norm_sq3(v1.v) <= 1e-24);
    }
    let w0 = 1.0 - t;
    let p = add3(scale3(v0.v, w0), scale3(v1.v, t));
    let pa = add3(scale3(v0.a, w0), scale3(v1.a, t));
    let pb = add3(scale3(v0.b, w0), scale3(v1.b, t));
    *len = 2;
    (p, pa, pb, norm_sq3(p) <= 1e-24)
}

fn reduce_triangle(
    pts: &mut [MinkVertex; 4],
    len: &mut usize,
) -> ([f64; 3], [f64; 3], [f64; 3], bool) {
    let v0 = pts[0];
    let v1 = pts[1];
    let v2 = pts[2];
    let (p, [u, v, w]) = closest_point_on_triangle_bary([0.0; 3], v0.v, v1.v, v2.v);
    let pa = add3(add3(scale3(v0.a, u), scale3(v1.a, v)), scale3(v2.a, w));
    let pb = add3(add3(scale3(v0.b, u), scale3(v1.b, v)), scale3(v2.b, w));

    let mut next_len = 0_usize;
    let mut kept = [v0; 4];
    for (weight, vert) in [(u, v0), (v, v1), (w, v2)] {
        if weight > 1e-12 {
            kept[next_len] = vert;
            next_len += 1;
        }
    }
    if next_len == 0 {
        kept[0] = v0;
        next_len = 1;
    }
    pts[..next_len].copy_from_slice(&kept[..next_len]);
    *len = next_len;
    (p, pa, pb, norm_sq3(p) <= 1e-24)
}

fn reduce_tetrahedron(
    pts: &mut [MinkVertex; 4],
    len: &mut usize,
) -> ([f64; 3], [f64; 3], [f64; 3], bool) {
    const FACES: [(usize, usize, usize, usize); 4] =
        [(0, 1, 2, 3), (0, 1, 3, 2), (0, 2, 3, 1), (1, 2, 3, 0)];
    let orig = *pts;
    let mut best_d2 = f64::INFINITY;
    let mut best_face: Option<(usize, [MinkVertex; 4])> = None;
    let mut best_result = ([0.0; 3], [0.0; 3], [0.0; 3]);
    let mut any_outside = false;
    let mut degenerate = false;

    for (i0, i1, i2, i_opp) in FACES {
        let a = orig[i0].v;
        let b = orig[i1].v;
        let c = orig[i2].v;
        let opp = orig[i_opp].v;
        let n = cross3(sub3(b, a), sub3(c, a));
        let side_opp = dot3(n, sub3(opp, a));
        let side_origin = dot3(n, scale3(a, -1.0));
        if side_opp.abs() <= 1e-18 * norm3(n).max(1.0) {
            degenerate = true;
        }
        let is_outside = if side_opp.abs() <= 1e-18 * norm3(n).max(1.0) {
            true
        } else {
            side_opp * side_origin < -1e-20 * norm_sq3(n).max(1.0)
        };
        if is_outside {
            if side_opp.abs() > 1e-18 * norm3(n).max(1.0) {
                any_outside = true;
            }
            let mut face_pts = [orig[i0], orig[i1], orig[i2], orig[i0]];
            let mut face_len = 3_usize;
            let (p, pa, pb, _) = reduce_triangle(&mut face_pts, &mut face_len);
            let d2 = norm_sq3(p);
            if d2 < best_d2 {
                best_d2 = d2;
                best_face = Some((face_len, face_pts));
                best_result = (p, pa, pb);
            }
        }
    }

    if !any_outside && !degenerate {
        return ([0.0; 3], [0.0; 3], [0.0; 3], true);
    }

    if let Some((face_len, face_pts)) = best_face {
        if !any_outside && best_d2 <= 1e-24 {
            return ([0.0; 3], [0.0; 3], [0.0; 3], true);
        }
        *pts = face_pts;
        *len = face_len;
        return (
            best_result.0,
            best_result.1,
            best_result.2,
            best_d2 <= 1e-24,
        );
    }

    ([0.0; 3], [0.0; 3], [0.0; 3], true)
}

#[derive(Debug, Clone, Copy)]
struct EpaFace {
    idx: [usize; 3],
    normal: [f64; 3],
    dist: f64,
}

fn epa_penetration(
    a: ConvexShape<'_>,
    b: ConvexShape<'_>,
    mut simplex: [MinkVertex; 4],
    mut len: usize,
) -> Option<(f64, [f64; 3])> {
    if !inflate_to_tetrahedron(a, b, &mut simplex, &mut len) {
        let (_, pa, pb, _) = reduce_simplex_and_closest(&mut simplex, &mut len);
        return Some((0.0, midpoint3(pa, pb)));
    }

    let mut verts = simplex.to_vec();
    let interior = scale3(
        add3(add3(verts[0].v, verts[1].v), add3(verts[2].v, verts[3].v)),
        0.25,
    );

    let mut faces = Vec::with_capacity(32);
    for (i0, i1, i2) in [(0, 1, 2), (0, 2, 3), (0, 3, 1), (1, 3, 2)] {
        if let Some(f) = make_epa_face(&verts, interior, i0, i1, i2) {
            faces.push(f);
        }
    }
    if faces.len() < 4 {
        return Some((0.0, midpoint3(verts[0].a, verts[0].b)));
    }

    for _ in 0..MAX_EPA_ITERS {
        let Some((best_idx, best)) = faces
            .iter()
            .enumerate()
            .min_by(|(_, f0), (_, f1)| f0.dist.total_cmp(&f1.dist))
            .map(|(idx, f)| (idx, *f))
        else {
            break;
        };

        let w = support_mink(a, b, best.normal);
        let w_dist = dot3(w.v, best.normal);
        let duplicate = verts.iter().any(|v| norm_sq3(sub3(v.v, w.v)) <= 1e-18);
        if duplicate || w_dist - best.dist <= 1e-7 || faces.len() >= MAX_EPA_FACES {
            return Some(epa_face_contact(&verts, best));
        }

        let mut visible = vec![false; faces.len()];
        let mut any_vis = false;
        for (idx, face) in faces.iter().enumerate() {
            let v0 = verts[face.idx[0]].v;
            if dot3(face.normal, sub3(w.v, v0)) > 1e-10 {
                visible[idx] = true;
                any_vis = true;
            }
        }
        if !any_vis {
            return Some(epa_face_contact(&verts, faces[best_idx]));
        }

        let mut edges: Vec<(usize, usize)> = Vec::new();
        let mut kept_faces = Vec::with_capacity(faces.len());
        for (idx, face) in faces.into_iter().enumerate() {
            if visible[idx] {
                for (ea, eb) in [
                    (face.idx[0], face.idx[1]),
                    (face.idx[1], face.idx[2]),
                    (face.idx[2], face.idx[0]),
                ] {
                    if let Some(pos) = edges.iter().position(|&(x, y)| x == eb && y == ea) {
                        edges.swap_remove(pos);
                    } else {
                        edges.push((ea, eb));
                    }
                }
            } else {
                kept_faces.push(face);
            }
        }
        faces = kept_faces;

        if edges.is_empty() {
            return Some(epa_face_contact(&verts, best));
        }

        let new_idx = verts.len();
        verts.push(w);
        for (ea, eb) in edges {
            if let Some(f) = make_epa_face(&verts, interior, ea, eb, new_idx) {
                faces.push(f);
            }
        }
        if faces.is_empty() {
            return Some(epa_face_contact(&verts, best));
        }
    }

    faces
        .iter()
        .min_by(|f0, f1| f0.dist.total_cmp(&f1.dist))
        .map(|&best| epa_face_contact(&verts, best))
}

fn inflate_to_tetrahedron(
    a: ConvexShape<'_>,
    b: ConvexShape<'_>,
    simplex: &mut [MinkVertex; 4],
    len: &mut usize,
) -> bool {
    const DIRS: [[f64; 3]; 6] = [
        [1.0, 0.0, 0.0],
        [-1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, -1.0, 0.0],
        [0.0, 0.0, 1.0],
        [0.0, 0.0, -1.0],
    ];

    if *len == 0 {
        return false;
    }
    if *len == 1 {
        for dir in DIRS {
            let w = support_mink(a, b, dir);
            if norm_sq3(sub3(w.v, simplex[0].v)) > 1e-16 {
                simplex[1] = w;
                *len = 2;
                break;
            }
        }
    }
    if *len == 2 {
        let edge = sub3(simplex[1].v, simplex[0].v);
        for dir in DIRS {
            let perp = cross3(edge, dir);
            if norm_sq3(perp) <= 1e-18 {
                continue;
            }
            for sgn in [1.0, -1.0] {
                let w = support_mink(a, b, scale3(perp, sgn));
                if norm_sq3(cross3(edge, sub3(w.v, simplex[0].v))) > 1e-14 {
                    simplex[2] = w;
                    *len = 3;
                    break;
                }
            }
            if *len == 3 {
                break;
            }
        }
    }
    if *len == 3 {
        let normal = cross3(
            sub3(simplex[1].v, simplex[0].v),
            sub3(simplex[2].v, simplex[0].v),
        );
        if norm_sq3(normal) <= 1e-20 {
            return false;
        }
        for sgn in [1.0, -1.0] {
            let w = support_mink(a, b, scale3(normal, sgn));
            let vol = dot3(normal, sub3(w.v, simplex[0].v)).abs();
            if vol > 1e-12 * norm3(normal) {
                simplex[3] = w;
                *len = 4;
                break;
            }
        }
    }
    *len == 4
}

fn make_epa_face(
    verts: &[MinkVertex],
    interior: [f64; 3],
    i0: usize,
    mut i1: usize,
    mut i2: usize,
) -> Option<EpaFace> {
    let v0 = verts.get(i0)?.v;
    let v1 = verts.get(i1)?.v;
    let v2 = verts.get(i2)?.v;
    let mut normal = cross3(sub3(v1, v0), sub3(v2, v0));
    let n_len = norm3(normal);
    if !n_len.is_finite() || n_len <= 1e-14 {
        return None;
    }
    normal = scale3(normal, 1.0 / n_len);
    if dot3(normal, sub3(v0, interior)) < 0.0 {
        std::mem::swap(&mut i1, &mut i2);
        normal = scale3(normal, -1.0);
    }
    let dist = dot3(normal, v0);
    Some(EpaFace {
        idx: [i0, i1, i2],
        normal,
        dist,
    })
}

fn epa_face_contact(verts: &[MinkVertex], face: EpaFace) -> (f64, [f64; 3]) {
    let v0 = verts[face.idx[0]];
    let v1 = verts[face.idx[1]];
    let v2 = verts[face.idx[2]];
    let (_, [u, v, w]) = closest_point_on_triangle_bary([0.0; 3], v0.v, v1.v, v2.v);
    let pa = add3(add3(scale3(v0.a, u), scale3(v1.a, v)), scale3(v2.a, w));
    let pb = add3(add3(scale3(v0.b, u), scale3(v1.b, v)), scale3(v2.b, w));
    (face.dist.max(0.0), midpoint3(pa, pb))
}

// ---------------------------------------------------------------------------
// Triangle-AABB / Triangle-OBB (13-axis SAT) & Triangle-Cylinder
// ---------------------------------------------------------------------------

fn eval_tris_obb(
    tris: &[[[f64; 3]; 3]],
    obb: &OrientedBox,
    clearance_m: f64,
    tolerance_m: f64,
) -> Option<(ClashKind, [f64; 3])> {
    if tris.is_empty() {
        return None;
    }
    let mut best_pen = 0.0_f64;
    let mut hit_pts = Vec::new();

    for &tri in tris {
        let local_tri = [
            to_obb_local(obb, tri[0]),
            to_obb_local(obb, tri[1]),
            to_obb_local(obb, tri[2]),
        ];
        if let Some((pen, local_pt)) = tri_local_aabb_sat(local_tri, obb.half_extents) {
            if pen > best_pen {
                best_pen = pen;
            }
            if pen > tolerance_m {
                hit_pts.push(from_obb_local(obb, local_pt));
            }
        }
    }

    if !hit_pts.is_empty() && best_pen > tolerance_m {
        return Some((
            ClashKind::Hard {
                penetration_m: best_pen,
            },
            average_points(&hit_pts),
        ));
    }
    if best_pen > 0.0 || clearance_m <= 0.0 {
        return None;
    }

    let (obb_min, obb_max) = obb.world_aabb();
    let mut min_dist = f64::INFINITY;
    let mut best_pt = [0.0; 3];

    for &tri in tris {
        let (tmin, tmax) = tri_aabb(tri);
        if aabb_distance(tmin, tmax, obb_min, obb_max) >= min_dist.min(clearance_m) {
            continue;
        }
        let mut simplex = [MinkVertex::ZERO; 4];
        if let GjkOutcome::Disjoint {
            distance,
            point_a,
            point_b,
        } = gjk_closest_or_intersect(ConvexShape::Tri(tri), ConvexShape::Obb(obb), &mut simplex)
            && distance < min_dist
        {
            min_dist = distance;
            best_pt = midpoint3(point_a, point_b);
        }
    }

    if min_dist < clearance_m - tolerance_m {
        Some((
            ClashKind::Clearance {
                distance_m: min_dist,
                required_clearance_m: clearance_m,
            },
            best_pt,
        ))
    } else {
        None
    }
}

fn tri_local_aabb_sat(tri: [[f64; 3]; 3], h: [f64; 3]) -> Option<(f64, [f64; 3])> {
    let [v0, v1, v2] = tri;
    let e0 = sub3(v1, v0);
    let e1 = sub3(v2, v1);
    let e2 = sub3(v0, v2);
    let mut min_pen = f64::INFINITY;

    // 9 edge x cardinal-axis cross tests.
    let cardinals = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    for edge in [e0, e1, e2] {
        for axis_c in cardinals {
            let raw = cross3(edge, axis_c);
            let n2 = norm_sq3(raw);
            if n2 <= EPS_PARALLEL {
                continue;
            }
            let axis = scale3(raw, 1.0 / n2.sqrt());
            let p0 = dot3(v0, axis);
            let p1 = dot3(v1, axis);
            let p2 = dot3(v2, axis);
            let t_min = p0.min(p1).min(p2);
            let t_max = p0.max(p1).max(p2);
            let r = h[0] * axis[0].abs() + h[1] * axis[1].abs() + h[2] * axis[2].abs();
            let pen = (r - t_min).min(t_max + r);
            if pen < 0.0 {
                return None;
            }
            min_pen = min_pen.min(pen);
        }
    }

    // 3 box face normals.
    for k in 0..3 {
        let t_min = v0[k].min(v1[k]).min(v2[k]);
        let t_max = v0[k].max(v1[k]).max(v2[k]);
        let pen = (h[k] - t_min).min(t_max + h[k]);
        if pen < 0.0 {
            return None;
        }
        min_pen = min_pen.min(pen);
    }

    // 1 triangle plane normal.
    let tri_n = cross3(e0, e1);
    let tri_n_len = norm3(tri_n);
    if tri_n_len > 1e-12 {
        let unit_n = scale3(tri_n, 1.0 / tri_n_len);
        let d = dot3(unit_n, v0);
        let r = h[0] * unit_n[0].abs() + h[1] * unit_n[1].abs() + h[2] * unit_n[2].abs();
        let pen = r - d.abs();
        if pen < 0.0 {
            return None;
        }
        min_pen = min_pen.min(pen);
    }

    let tri_center = scale3(add3(add3(v0, v1), v2), 1.0 / 3.0);
    let clamped = [
        tri_center[0].clamp(-h[0], h[0]),
        tri_center[1].clamp(-h[1], h[1]),
        tri_center[2].clamp(-h[2], h[2]),
    ];
    let (closest_tri, _) = closest_point_on_triangle_bary(clamped, v0, v1, v2);
    Some((min_pen.max(0.0), midpoint3(clamped, closest_tri)))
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
    let mut max_pen = 0.0_f64;
    let mut hit_pts = Vec::new();
    let mut min_dist = f64::INFINITY;
    let mut best_clear_pt = [0.0; 3];

    for &tri in tris {
        let (tmin, tmax) = tri_aabb(tri);
        let box_dist = aabb_distance(tmin, tmax, cyl_min, cyl_max);
        if box_dist >= clearance_m.max(0.0) && box_dist > 0.0 {
            continue;
        }
        let mut simplex = [MinkVertex::ZERO; 4];
        match gjk_closest_or_intersect(ConvexShape::Tri(tri), ConvexShape::Cyl(cyl), &mut simplex) {
            GjkOutcome::Intersecting(len) => {
                if let Some((pen, pt)) =
                    epa_penetration(ConvexShape::Tri(tri), ConvexShape::Cyl(cyl), simplex, len)
                {
                    if pen > max_pen {
                        max_pen = pen;
                    }
                    if pen > tolerance_m {
                        hit_pts.push(pt);
                    }
                }
            }
            GjkOutcome::Disjoint {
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
        return Some((
            ClashKind::Hard {
                penetration_m: max_pen,
            },
            average_points(&hit_pts),
        ));
    }
    if max_pen > 0.0 || clearance_m <= 0.0 {
        return None;
    }
    if min_dist < clearance_m - tolerance_m {
        Some((
            ClashKind::Clearance {
                distance_m: min_dist,
                required_clearance_m: clearance_m,
            },
            best_clear_pt,
        ))
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Moeller Triangle-Triangle Intersection & Exact Euclidean Distance
// ---------------------------------------------------------------------------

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

    let aabbs_a: Vec<([f64; 3], [f64; 3])> = tris_a.iter().map(|&t| tri_aabb(t)).collect();
    let aabbs_b: Vec<([f64; 3], [f64; 3])> = tris_b.iter().map(|&t| tri_aabb(t)).collect();

    let mut max_pen = 0.0_f64;
    let mut hit_pts = Vec::new();

    for (ia, &ta) in tris_a.iter().enumerate() {
        let (amin, amax) = aabbs_a[ia];
        for (ib, &tb) in tris_b.iter().enumerate() {
            let (bmin, bmax) = aabbs_b[ib];
            if aabb_distance(amin, amax, bmin, bmax) > 1e-12 {
                continue;
            }
            if let Some((pen, pt)) = moller_tri_tri_intersect(ta, tb) {
                if pen > max_pen {
                    max_pen = pen;
                }
                if pen > tolerance_m {
                    hit_pts.push(pt);
                }
            }
        }
    }

    if !hit_pts.is_empty() && max_pen > tolerance_m {
        return Some((
            ClashKind::Hard {
                penetration_m: max_pen,
            },
            average_points(&hit_pts),
        ));
    }

    if max_pen == 0.0 {
        if let Some(pen) = closed_mesh_containment_depth(centroid_b, tris_a)
            && pen > tolerance_m
        {
            return Some((ClashKind::Hard { penetration_m: pen }, centroid_b));
        }
        if let Some(pen) = closed_mesh_containment_depth(centroid_a, tris_b)
            && pen > tolerance_m
        {
            return Some((ClashKind::Hard { penetration_m: pen }, centroid_a));
        }
    }

    if max_pen > 0.0 || clearance_m <= 0.0 {
        return None;
    }

    let mut min_dist = f64::INFINITY;
    let mut best_pt = [0.0; 3];
    for (ia, &ta) in tris_a.iter().enumerate() {
        let (amin, amax) = aabbs_a[ia];
        for (ib, &tb) in tris_b.iter().enumerate() {
            let (bmin, bmax) = aabbs_b[ib];
            if aabb_distance(amin, amax, bmin, bmax) >= min_dist.min(clearance_m) {
                continue;
            }
            let (d, pa, pb) = exact_tri_tri_distance(ta, tb);
            if d < min_dist {
                min_dist = d;
                best_pt = midpoint3(pa, pb);
            }
        }
    }

    if min_dist < clearance_m - tolerance_m {
        Some((
            ClashKind::Clearance {
                distance_m: min_dist,
                required_clearance_m: clearance_m,
            },
            best_pt,
        ))
    } else {
        None
    }
}

/// Tomas Moeller (1997) Triangle-Triangle intersection test returning `(penetration_m, point)`.
fn moller_tri_tri_intersect(t1: [[f64; 3]; 3], t2: [[f64; 3]; 3]) -> Option<(f64, [f64; 3])> {
    let [v0, v1, v2] = t1;
    let [u0, u1, u2] = t2;

    let n2_raw = cross3(sub3(u1, u0), sub3(u2, u0));
    let n2_len = norm3(n2_raw);
    let n1_raw = cross3(sub3(v1, v0), sub3(v2, v0));
    let n1_len = norm3(n1_raw);
    if n1_len <= EPS_ZERO || n2_len <= EPS_ZERO {
        return None;
    }
    let n2 = scale3(n2_raw, 1.0 / n2_len);
    let n1 = scale3(n1_raw, 1.0 / n1_len);

    let d2 = -dot3(n2, u0);
    let dv = [
        clamp_zero_eps(dot3(n2, v0) + d2, 1e-11),
        clamp_zero_eps(dot3(n2, v1) + d2, 1e-11),
        clamp_zero_eps(dot3(n2, v2) + d2, 1e-11),
    ];
    if (dv[0] > 0.0 && dv[1] > 0.0 && dv[2] > 0.0) || (dv[0] < 0.0 && dv[1] < 0.0 && dv[2] < 0.0) {
        return None;
    }

    let d1 = -dot3(n1, v0);
    let du = [
        clamp_zero_eps(dot3(n1, u0) + d1, 1e-11),
        clamp_zero_eps(dot3(n1, u1) + d1, 1e-11),
        clamp_zero_eps(dot3(n1, u2) + d1, 1e-11),
    ];
    if (du[0] > 0.0 && du[1] > 0.0 && du[2] > 0.0) || (du[0] < 0.0 && du[1] < 0.0 && du[2] < 0.0) {
        return None;
    }

    let line_dir = cross3(n1, n2);
    if norm_sq3(line_dir) <= 1e-16 {
        return coplanar_tri_tri_intersect(t1, t2, n1);
    }

    let (t1_lo, t1_hi, p1_lo, p1_hi) = compute_interval_3d(t1, dv, line_dir)?;
    let (t2_lo, t2_hi, p2_lo, p2_hi) = compute_interval_3d(t2, du, line_dir)?;

    let lo = t1_lo.max(t2_lo);
    let hi = t1_hi.min(t2_hi);
    if lo > hi + 1e-11 {
        return None;
    }

    let overlap_mid = if t1_lo >= t2_lo && t1_hi <= t2_hi {
        midpoint3(p1_lo, p1_hi)
    } else if t2_lo >= t1_lo && t2_hi <= t1_hi {
        midpoint3(p2_lo, p2_hi)
    } else if t1_lo >= t2_lo {
        midpoint3(p1_lo, p2_hi)
    } else {
        midpoint3(p2_lo, p1_hi)
    };

    let pen_a = plane_penetration_extent(dv);
    let pen_b = plane_penetration_extent(du);
    let pen = pen_a.min(pen_b);
    Some((pen, overlap_mid))
}

fn plane_penetration_extent(dists: [f64; 3]) -> f64 {
    let max_pos = dists.iter().copied().fold(0.0_f64, f64::max);
    let max_neg = dists.iter().map(|d| (-d).max(0.0)).fold(0.0_f64, f64::max);
    max_pos.min(max_neg)
}

fn compute_interval_3d(
    tri: [[f64; 3]; 3],
    d: [f64; 3],
    line_dir: [f64; 3],
) -> Option<(f64, f64, [f64; 3], [f64; 3])> {
    // Choose the major axis of line_dir for numerically stable 1D projection.
    let axis = if line_dir[0].abs() >= line_dir[1].abs() && line_dir[0].abs() >= line_dir[2].abs() {
        0
    } else if line_dir[1].abs() >= line_dir[2].abs() {
        1
    } else {
        2
    };
    let sgn = if line_dir[axis] >= 0.0 { 1.0 } else { -1.0 };
    let pts = [(tri[0], d[0]), (tri[1], d[1]), (tri[2], d[2])];

    let mut cut_pts: Vec<(f64, [f64; 3])> = Vec::with_capacity(3);
    for &(p, dist) in &pts {
        if dist == 0.0 {
            cut_pts.push((p[axis] * sgn, p));
        }
    }
    for (i, j) in [(0, 1), (1, 2), (2, 0)] {
        let (pa, da) = pts[i];
        let (pb, db) = pts[j];
        if (da > 0.0 && db < 0.0) || (da < 0.0 && db > 0.0) {
            let alpha = da / (da - db);
            let p = add3(pa, scale3(sub3(pb, pa), alpha));
            cut_pts.push((p[axis] * sgn, p));
        }
    }
    if cut_pts.is_empty() {
        return None;
    }
    let mut lo = cut_pts[0];
    let mut hi = cut_pts[0];
    for item in cut_pts.into_iter().skip(1) {
        if item.0 < lo.0 {
            lo = item;
        }
        if item.0 > hi.0 {
            hi = item;
        }
    }
    Some((lo.0, hi.0, lo.1, hi.1))
}

fn coplanar_tri_tri_intersect(
    t1: [[f64; 3]; 3],
    t2: [[f64; 3]; 3],
    normal: [f64; 3],
) -> Option<(f64, [f64; 3])> {
    let drop_axis = if normal[0].abs() >= normal[1].abs() && normal[0].abs() >= normal[2].abs() {
        0
    } else if normal[1].abs() >= normal[2].abs() {
        1
    } else {
        2
    };
    let ax_u = (drop_axis + 1) % 3;
    let ax_v = (drop_axis + 2) % 3;
    let p1 = t1.map(|p| [p[ax_u], p[ax_v]]);
    let p2 = t2.map(|p| [p[ax_u], p[ax_v]]);

    let mut hits = Vec::new();
    for (idx, &q) in p1.iter().enumerate() {
        if point_in_tri_2d(q, p2) {
            hits.push(t1[idx]);
        }
    }
    for (idx, &q) in p2.iter().enumerate() {
        if point_in_tri_2d(q, p1) {
            hits.push(t2[idx]);
        }
    }
    for i in 0..3 {
        let a0 = p1[i];
        let a1 = p1[(i + 1) % 3];
        let w0 = t1[i];
        let w1 = t1[(i + 1) % 3];
        for j in 0..3 {
            let b0 = p2[j];
            let b1 = p2[(j + 1) % 3];
            if let Some(t) = seg_seg_2d_intersect(a0, a1, b0, b1) {
                hits.push(add3(w0, scale3(sub3(w1, w0), t)));
            }
        }
    }

    if hits.is_empty() {
        return None;
    }
    let avg = average_points(&hits);
    // Estimate coplanar overlap depth from spread of intersection points.
    let mut min_p = hits[0];
    let mut max_p = hits[0];
    for p in &hits {
        for k in 0..3 {
            min_p[k] = min_p[k].min(p[k]);
            max_p[k] = max_p[k].max(p[k]);
        }
    }
    let diag = norm3(sub3(max_p, min_p));
    Some((diag, avg))
}

fn point_in_tri_2d(p: [f64; 2], tri: [[f64; 2]; 3]) -> bool {
    let s0 = cross2(sub2(tri[1], tri[0]), sub2(p, tri[0]));
    let s1 = cross2(sub2(tri[2], tri[1]), sub2(p, tri[1]));
    let s2 = cross2(sub2(tri[0], tri[2]), sub2(p, tri[2]));
    let has_neg = s0 < -1e-12 || s1 < -1e-12 || s2 < -1e-12;
    let has_pos = s0 > 1e-12 || s1 > 1e-12 || s2 > 1e-12;
    !(has_neg && has_pos)
}

fn seg_seg_2d_intersect(a0: [f64; 2], a1: [f64; 2], b0: [f64; 2], b1: [f64; 2]) -> Option<f64> {
    let r = sub2(a1, a0);
    let s = sub2(b1, b0);
    let denom = cross2(r, s);
    if denom.abs() <= 1e-14 {
        return None;
    }
    let qmp = sub2(b0, a0);
    let t = cross2(qmp, s) / denom;
    let u = cross2(qmp, r) / denom;
    if (-1e-12..=1.0 + 1e-12).contains(&t) && (-1e-12..=1.0 + 1e-12).contains(&u) {
        Some(t.clamp(0.0, 1.0))
    } else {
        None
    }
}

fn closed_mesh_containment_depth(pt: [f64; 3], tris: &[[[f64; 3]; 3]]) -> Option<f64> {
    if tris.len() < 4 {
        return None;
    }
    let mut pos_x_hits = 0_usize;
    let mut neg_x_hits = 0_usize;
    let mut min_surf_dist = f64::INFINITY;

    for &tri in tris {
        if ray_tri_hit(pt, [1.0, 0.0, 0.0], tri) {
            pos_x_hits += 1;
        }
        if ray_tri_hit(pt, [-1.0, 0.0, 0.0], tri) {
            neg_x_hits += 1;
        }
        let (closest, _) = closest_point_on_triangle_bary(pt, tri[0], tri[1], tri[2]);
        min_surf_dist = min_surf_dist.min(norm3(sub3(pt, closest)));
    }
    if pos_x_hits % 2 == 1 && neg_x_hits % 2 == 1 {
        Some(min_surf_dist)
    } else {
        None
    }
}

fn ray_tri_hit(origin: [f64; 3], dir: [f64; 3], tri: [[f64; 3]; 3]) -> bool {
    let e1 = sub3(tri[1], tri[0]);
    let e2 = sub3(tri[2], tri[0]);
    let pvec = cross3(dir, e2);
    let det = dot3(e1, pvec);
    if det.abs() <= 1e-14 {
        return false;
    }
    let inv_det = 1.0 / det;
    let tvec = sub3(origin, tri[0]);
    let u = dot3(tvec, pvec) * inv_det;
    if !(0.0..=1.0).contains(&u) {
        return false;
    }
    let qvec = cross3(tvec, e1);
    let v = dot3(dir, qvec) * inv_det;
    if v < 0.0 || u + v > 1.0 {
        return false;
    }
    let t = dot3(e2, qvec) * inv_det;
    t > 1e-12
}

/// Exact minimum Euclidean distance between two 3D triangles `(t1, t2)` via
/// 9 edge-edge segment checks and 6 vertex-triangle checks.
fn exact_tri_tri_distance(t1: [[f64; 3]; 3], t2: [[f64; 3]; 3]) -> (f64, [f64; 3], [f64; 3]) {
    let mut best_d2 = f64::INFINITY;
    let mut best_a = t1[0];
    let mut best_b = t2[0];

    for i in 0..3 {
        let a0 = t1[i];
        let a1 = t1[(i + 1) % 3];
        for j in 0..3 {
            let b0 = t2[j];
            let b1 = t2[(j + 1) % 3];
            let (pa, pb) = closest_points_segments(a0, a1, b0, b1);
            let d2 = norm_sq3(sub3(pa, pb));
            if d2 < best_d2 {
                best_d2 = d2;
                best_a = pa;
                best_b = pb;
            }
        }
    }

    for &v in &t1 {
        let (pb, _) = closest_point_on_triangle_bary(v, t2[0], t2[1], t2[2]);
        let d2 = norm_sq3(sub3(v, pb));
        if d2 < best_d2 {
            best_d2 = d2;
            best_a = v;
            best_b = pb;
        }
    }

    for &v in &t2 {
        let (pa, _) = closest_point_on_triangle_bary(v, t1[0], t1[1], t1[2]);
        let d2 = norm_sq3(sub3(pa, v));
        if d2 < best_d2 {
            best_d2 = d2;
            best_a = pa;
            best_b = v;
        }
    }

    (best_d2.sqrt(), best_a, best_b)
}

fn closest_points_segments(
    p1: [f64; 3],
    q1: [f64; 3],
    p2: [f64; 3],
    q2: [f64; 3],
) -> ([f64; 3], [f64; 3]) {
    let d1 = sub3(q1, p1);
    let d2 = sub3(q2, p2);
    let r = sub3(p1, p2);
    let a = dot3(d1, d1);
    let e = dot3(d2, d2);
    let f = dot3(d2, r);

    let (s, t) = if a <= 1e-18 && e <= 1e-18 {
        (0.0, 0.0)
    } else if a <= 1e-18 {
        (0.0, (f / e).clamp(0.0, 1.0))
    } else {
        let c = dot3(d1, r);
        if e <= 1e-18 {
            ((-c / a).clamp(0.0, 1.0), 0.0)
        } else {
            let b = dot3(d1, d2);
            let denom = a * e - b * b;
            let mut s_val = if denom != 0.0 {
                ((b * f - c * e) / denom).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let mut t_val = (b * s_val + f) / e;
            if t_val < 0.0 {
                t_val = 0.0;
                s_val = (-c / a).clamp(0.0, 1.0);
            } else if t_val > 1.0 {
                t_val = 1.0;
                s_val = ((b - c) / a).clamp(0.0, 1.0);
            }
            (s_val, t_val)
        }
    };

    (add3(p1, scale3(d1, s)), add3(p2, scale3(d2, t)))
}

fn closest_point_on_triangle_bary(
    p: [f64; 3],
    a: [f64; 3],
    b: [f64; 3],
    c: [f64; 3],
) -> ([f64; 3], [f64; 3]) {
    let ab = sub3(b, a);
    let ac = sub3(c, a);
    let ap = sub3(p, a);

    let d1 = dot3(ab, ap);
    let d2 = dot3(ac, ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return (a, [1.0, 0.0, 0.0]);
    }

    let bp = sub3(p, b);
    let d3 = dot3(ab, bp);
    let d4 = dot3(ac, bp);
    if d3 >= 0.0 && d4 <= d3 {
        return (b, [0.0, 1.0, 0.0]);
    }

    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3);
        return (add3(a, scale3(ab, v)), [1.0 - v, v, 0.0]);
    }

    let cp = sub3(p, c);
    let d5 = dot3(ab, cp);
    let d6 = dot3(ac, cp);
    if d6 >= 0.0 && d5 <= d6 {
        return (c, [0.0, 0.0, 1.0]);
    }

    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6);
        return (add3(a, scale3(ac, w)), [1.0 - w, 0.0, w]);
    }

    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        return (add3(b, scale3(sub3(c, b), w)), [0.0, 1.0 - w, w]);
    }

    let denom = 1.0 / (va + vb + vc);
    let v = vb * denom;
    let w = vc * denom;
    let u = 1.0 - v - w;
    (add3(a, add3(scale3(ab, v), scale3(ac, w))), [u, v, w])
}

// ---------------------------------------------------------------------------
// Small Vector & Bounding Helpers
// ---------------------------------------------------------------------------

fn to_obb_local(obb: &OrientedBox, p: [f64; 3]) -> [f64; 3] {
    let d = sub3(p, obb.center);
    [
        dot3(d, obb.axes[0]),
        dot3(d, obb.axes[1]),
        dot3(d, obb.axes[2]),
    ]
}

fn from_obb_local(obb: &OrientedBox, q: [f64; 3]) -> [f64; 3] {
    add3(
        obb.center,
        add3(
            add3(scale3(obb.axes[0], q[0]), scale3(obb.axes[1], q[1])),
            scale3(obb.axes[2], q[2]),
        ),
    )
}

fn tri_aabb(tri: [[f64; 3]; 3]) -> ([f64; 3], [f64; 3]) {
    let min = [
        tri[0][0].min(tri[1][0]).min(tri[2][0]),
        tri[0][1].min(tri[1][1]).min(tri[2][1]),
        tri[0][2].min(tri[1][2]).min(tri[2][2]),
    ];
    let max = [
        tri[0][0].max(tri[1][0]).max(tri[2][0]),
        tri[0][1].max(tri[1][1]).max(tri[2][1]),
        tri[0][2].max(tri[1][2]).max(tri[2][2]),
    ];
    (min, max)
}

fn aabb_distance(a_min: [f64; 3], a_max: [f64; 3], b_min: [f64; 3], b_max: [f64; 3]) -> f64 {
    let gx = (a_min[0] - b_max[0]).max(b_min[0] - a_max[0]).max(0.0);
    let gy = (a_min[1] - b_max[1]).max(b_min[1] - a_max[1]).max(0.0);
    let gz = (a_min[2] - b_max[2]).max(b_min[2] - a_max[2]).max(0.0);
    (gx * gx + gy * gy + gz * gz).sqrt()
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
fn clamp_zero_eps(val: f64, eps: f64) -> f64 {
    if val.abs() < eps { 0.0 } else { val }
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
fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn norm_sq3(a: [f64; 3]) -> f64 {
    dot3(a, a)
}

#[inline]
fn norm3(a: [f64; 3]) -> f64 {
    norm_sq3(a).sqrt()
}

#[inline]
fn sub2(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    [a[0] - b[0], a[1] - b[1]]
}

#[inline]
fn cross2(a: [f64; 2], b: [f64; 2]) -> f64 {
    a[0] * b[1] - a[1] * b[0]
}
