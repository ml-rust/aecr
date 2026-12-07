//! Exact TIN-to-TIN cut-and-fill earthworks integration and Civil Class E takeoff.

use aecr_cost::{EarthworkTakeoff, ElementInput, ElementKind};
use aecr_pig::{ElementGuid, NodeId};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::error::CivilError;
use crate::tin::{TinSurface, orient2d};

const CLIP_EPS: f64 = 1e-11;
const ZERO_DZ_EPS: f64 = 1e-13;
const MIN_AREA_M2: f64 = 1e-14;

/// Volumetric cut-and-fill balance computed over the planar overlap of two TIN surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EarthworkSummary {
    /// Total excavation (cut) volume where `proposed < existing`, in cubic meters (`m3`).
    pub cut_m3: f64,
    /// Total embankment (fill) volume where `proposed > existing`, in cubic meters (`m3`).
    pub fill_m3: f64,
    /// Net earthwork balance in cubic meters (`cut_m3 - fill_m3`; positive = surplus cut).
    pub net_m3: f64,
    /// Total 2D horizontal overlap area between existing and proposed TINs (`m2`).
    pub overlap_area_m2: f64,
}

/// Computes exact cut, fill, net volume, and overlap area between `existing` and `proposed` TINs.
///
/// Uses 2D Sutherland-Hodgman polygon intersection for every overlapping triangle pair and splits
/// zero-crossing overlap sub-triangles along the exact `dz = 0` contour line prior to integration.
pub fn compute_cut_fill_tin(
    existing: &TinSurface,
    proposed: &TinSurface,
) -> Result<EarthworkSummary, CivilError> {
    if existing.triangles.is_empty() || proposed.triangles.is_empty() {
        return Err(CivilError::InvalidTerrain(
            "existing and proposed TIN surfaces must contain at least one triangle".to_owned(),
        ));
    }

    if !aabbs_overlap(existing.bounds_xy, proposed.bounds_xy) {
        return Ok(EarthworkSummary {
            cut_m3: 0.0,
            fill_m3: 0.0,
            net_m3: 0.0,
            overlap_area_m2: 0.0,
        });
    }

    let ext_cache: Vec<TriCache> = existing
        .triangles
        .par_iter()
        .map(|&tri| build_tri_cache(&existing.vertices, tri))
        .collect::<Result<Vec<_>, _>>()?;
    let prop_cache: Vec<TriCache> = proposed
        .triangles
        .par_iter()
        .map(|&tri| build_tri_cache(&proposed.vertices, tri))
        .collect::<Result<Vec<_>, _>>()?;

    // Use the spatial index on `proposed` so each existing triangle only tests overlapping
    // candidate triangles instead of scanning all proposed triangles in O(T_ext * T_prop).
    let prop_index = proposed.spatial_index();

    let (cut_m3, fill_m3, overlap_area_m2) = ext_cache
        .par_iter()
        .fold(
            || {
                (
                    0.0_f64,
                    0.0_f64,
                    0.0_f64,
                    Vec::<[f64; 2]>::with_capacity(8),
                    Vec::<[f64; 2]>::with_capacity(8),
                    Vec::<usize>::with_capacity(16),
                )
            },
            |(mut cut, mut fill, mut area_sum, mut poly, mut scratch, mut candidates), te| {
                prop_index.query_aabb(te.bounds, &mut candidates);
                for &tp_idx in &candidates {
                    let Some(tp) = prop_cache.get(tp_idx) else {
                        continue;
                    };
                    if !aabbs_overlap(te.bounds, tp.bounds) {
                        continue;
                    }
                    clip_triangle_against_triangle(&tp.xy, &te.xy, &mut poly, &mut scratch);
                    if poly.len() < 3 {
                        continue;
                    }
                    for i in 1..(poly.len() - 1) {
                        let p0 = poly[0];
                        let p1 = poly[i];
                        let p2 = poly[i + 1];
                        let area = 0.5 * orient2d(p0, p1, p2).abs();
                        if area <= MIN_AREA_M2 {
                            continue;
                        }
                        area_sum += area;

                        let dz0 = snap_zero(eval_tri_z(tp, p0) - eval_tri_z(te, p0));
                        let dz1 = snap_zero(eval_tri_z(tp, p1) - eval_tri_z(te, p1));
                        let dz2 = snap_zero(eval_tri_z(tp, p2) - eval_tri_z(te, p2));
                        integrate_subtriangle([p0, p1, p2], [dz0, dz1, dz2], &mut cut, &mut fill);
                    }
                }
                (cut, fill, area_sum, poly, scratch, candidates)
            },
        )
        .map(|(cut, fill, area, _, _, _)| (cut, fill, area))
        .reduce(
            || (0.0, 0.0, 0.0),
            |(c0, f0, a0), (c1, f1, a1)| (c0 + c1, f0 + f1, a0 + a1),
        );

    Ok(EarthworkSummary {
        cut_m3,
        fill_m3,
        net_m3: cut_m3 - fill_m3,
        overlap_area_m2,
    })
}

/// Converts positive cut and fill volumes from [`EarthworkSummary`] into Civil Class E
/// [`aecr_cost::ElementInput`] items for Bill of Quantities compilation.
pub fn earthwork_to_cost_inputs(
    summary: &EarthworkSummary,
    element_id: &str,
    cut_rate_code: &str,
    fill_rate_code: &str,
    node_id: Option<NodeId>,
    global_id: Option<ElementGuid>,
) -> Vec<ElementInput> {
    let mut inputs = Vec::new();
    if summary.cut_m3.is_finite() && summary.cut_m3 > 1e-9 {
        inputs.push(ElementInput {
            element_id: format!("{element_id}-cut"),
            node_id,
            global_id: global_id.clone(),
            rate_code: cut_rate_code.to_owned(),
            description: String::new(),
            kind: ElementKind::Earthwork(EarthworkTakeoff {
                is_cut: true,
                volume_m3: summary.cut_m3,
            }),
        });
    }
    if summary.fill_m3.is_finite() && summary.fill_m3 > 1e-9 {
        inputs.push(ElementInput {
            element_id: format!("{element_id}-fill"),
            node_id,
            global_id,
            rate_code: fill_rate_code.to_owned(),
            description: String::new(),
            kind: ElementKind::Earthwork(EarthworkTakeoff {
                is_cut: false,
                volume_m3: summary.fill_m3,
            }),
        });
    }
    inputs
}

struct TriCache {
    xy: [[f64; 2]; 3],
    z: [f64; 3],
    bounds: ([f64; 2], [f64; 2]),
    det: f64,
}

fn build_tri_cache(vertices: &[[f64; 3]], tri: [usize; 3]) -> Result<TriCache, CivilError> {
    let mut v = [
        vertices.get(tri[0]).copied().ok_or_else(|| {
            CivilError::InvalidTerrain(format!("triangle vertex index {} out of bounds", tri[0]))
        })?,
        vertices.get(tri[1]).copied().ok_or_else(|| {
            CivilError::InvalidTerrain(format!("triangle vertex index {} out of bounds", tri[1]))
        })?,
        vertices.get(tri[2]).copied().ok_or_else(|| {
            CivilError::InvalidTerrain(format!("triangle vertex index {} out of bounds", tri[2]))
        })?,
    ];
    let s2 = orient2d([v[0][0], v[0][1]], [v[1][0], v[1][1]], [v[2][0], v[2][1]]);
    if s2.abs() <= MIN_AREA_M2 {
        return Err(CivilError::InvalidTerrain(format!(
            "triangle {tri:?} is degenerate in XY plane"
        )));
    }
    if s2 < 0.0 {
        v.swap(1, 2);
    }

    let xy = [[v[0][0], v[0][1]], [v[1][0], v[1][1]], [v[2][0], v[2][1]]];
    let z = [v[0][2], v[1][2], v[2][2]];
    let min_x = xy[0][0].min(xy[1][0]).min(xy[2][0]);
    let min_y = xy[0][1].min(xy[1][1]).min(xy[2][1]);
    let max_x = xy[0][0].max(xy[1][0]).max(xy[2][0]);
    let max_y = xy[0][1].max(xy[1][1]).max(xy[2][1]);
    let det = (xy[1][0] - xy[0][0]) * (xy[2][1] - xy[0][1])
        - (xy[1][1] - xy[0][1]) * (xy[2][0] - xy[0][0]);

    Ok(TriCache {
        xy,
        z,
        bounds: ([min_x, min_y], [max_x, max_y]),
        det,
    })
}

#[inline]
fn eval_tri_z(tri: &TriCache, p: [f64; 2]) -> f64 {
    let wx = p[0] - tri.xy[0][0];
    let wy = p[1] - tri.xy[0][1];
    let ux = tri.xy[1][0] - tri.xy[0][0];
    let uy = tri.xy[1][1] - tri.xy[0][1];
    let vx = tri.xy[2][0] - tri.xy[0][0];
    let vy = tri.xy[2][1] - tri.xy[0][1];
    let s = (wx * vy - wy * vx) / tri.det;
    let t = (ux * wy - uy * wx) / tri.det;
    tri.z[0] + s * (tri.z[1] - tri.z[0]) + t * (tri.z[2] - tri.z[0])
}

#[inline]
fn aabbs_overlap(a: ([f64; 2], [f64; 2]), b: ([f64; 2], [f64; 2])) -> bool {
    a.0[0] <= b.1[0] + CLIP_EPS
        && a.1[0] >= b.0[0] - CLIP_EPS
        && a.0[1] <= b.1[1] + CLIP_EPS
        && a.1[1] >= b.0[1] - CLIP_EPS
}

fn clip_triangle_against_triangle(
    subject: &[[f64; 2]; 3],
    clipper: &[[f64; 2]; 3],
    poly: &mut Vec<[f64; 2]>,
    scratch: &mut Vec<[f64; 2]>,
) {
    poly.clear();
    poly.extend_from_slice(subject);
    for edge_idx in 0..3 {
        if poly.is_empty() {
            return;
        }
        let a = clipper[edge_idx];
        let b = clipper[(edge_idx + 1) % 3];
        clip_polygon_half_plane(poly, a, b, scratch);
        std::mem::swap(poly, scratch);
    }
}

fn clip_polygon_half_plane(
    poly: &[[f64; 2]],
    edge_a: [f64; 2],
    edge_b: [f64; 2],
    out: &mut Vec<[f64; 2]>,
) {
    out.clear();
    let m = poly.len();
    for i in 0..m {
        let s = poly[i];
        let e = poly[(i + 1) % m];
        let ds = orient2d(edge_a, edge_b, s);
        let de = orient2d(edge_a, edge_b, e);
        let s_in = ds >= -CLIP_EPS;
        let e_in = de >= -CLIP_EPS;

        match (s_in, e_in) {
            (true, true) => {
                push_dedup(out, e);
            }
            (true, false) => {
                let hit = intersect_edge(s, e, ds, de);
                push_dedup(out, hit);
            }
            (false, true) => {
                let hit = intersect_edge(s, e, ds, de);
                push_dedup(out, hit);
                push_dedup(out, e);
            }
            (false, false) => {}
        }
    }
    if out.len() >= 2
        && let (Some(&first), Some(&last)) = (out.first(), out.last())
        && dist2(first, last) <= CLIP_EPS * CLIP_EPS
    {
        out.pop();
    }
}

#[inline]
fn intersect_edge(s: [f64; 2], e: [f64; 2], ds: f64, de: f64) -> [f64; 2] {
    let denom = ds - de;
    if denom.abs() <= 1e-24 {
        return s;
    }
    let t = (ds / denom).clamp(0.0, 1.0);
    [s[0] + t * (e[0] - s[0]), s[1] + t * (e[1] - s[1])]
}

#[inline]
fn push_dedup(out: &mut Vec<[f64; 2]>, p: [f64; 2]) {
    if let Some(&last) = out.last()
        && dist2(last, p) <= CLIP_EPS * CLIP_EPS
    {
        return;
    }
    out.push(p);
}

#[inline]
fn dist2(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)
}

#[inline]
fn snap_zero(v: f64) -> f64 {
    if v.abs() <= ZERO_DZ_EPS { 0.0 } else { v }
}

fn integrate_subtriangle(pts: [[f64; 2]; 3], dz: [f64; 3], cut_m3: &mut f64, fill_m3: &mut f64) {
    let area = 0.5 * orient2d(pts[0], pts[1], pts[2]).abs();
    if area <= MIN_AREA_M2 {
        return;
    }

    if dz[0] >= 0.0 && dz[1] >= 0.0 && dz[2] >= 0.0 {
        *fill_m3 += area * (dz[0] + dz[1] + dz[2]) / 3.0;
        return;
    }
    if dz[0] <= 0.0 && dz[1] <= 0.0 && dz[2] <= 0.0 {
        *cut_m3 += area * (-(dz[0] + dz[1] + dz[2])) / 3.0;
        return;
    }

    // Handle 1 exact-zero vertex and 2 strictly opposite-sign vertices cleanly.
    for z_idx in 0..3 {
        if dz[z_idx] == 0.0 {
            let i_a = (z_idx + 1) % 3;
            let i_b = (z_idx + 2) % 3;
            let t = dz[i_a] / (dz[i_a] - dz[i_b]);
            let mid = [
                pts[i_a][0] + t * (pts[i_b][0] - pts[i_a][0]),
                pts[i_a][1] + t * (pts[i_b][1] - pts[i_a][1]),
            ];
            let area_a = 0.5 * orient2d(pts[z_idx], pts[i_a], mid).abs();
            let area_b = 0.5 * orient2d(pts[z_idx], mid, pts[i_b]).abs();
            accumulate_signed(area_a * dz[i_a] / 3.0, cut_m3, fill_m3);
            accumulate_signed(area_b * dz[i_b] / 3.0, cut_m3, fill_m3);
            return;
        }
    }

    // Standard zero-crossing: 1 solo vertex on one side of dz = 0, 2 vertices on the other side.
    let pos_count = dz.iter().filter(|&&d| d > 0.0).count();
    let solo_idx = if pos_count == 1 {
        dz.iter().position(|&d| d > 0.0).unwrap_or(0)
    } else {
        dz.iter().position(|&d| d < 0.0).unwrap_or(0)
    };
    let i_a = (solo_idx + 1) % 3;
    let i_b = (solo_idx + 2) % 3;

    let ps = pts[solo_idx];
    let pa = pts[i_a];
    let pb = pts[i_b];
    let ds = dz[solo_idx];
    let da = dz[i_a];
    let db = dz[i_b];

    let ta = ds / (ds - da);
    let tb = ds / (ds - db);
    let ma = [ps[0] + ta * (pa[0] - ps[0]), ps[1] + ta * (pa[1] - ps[1])];
    let mb = [ps[0] + tb * (pb[0] - ps[0]), ps[1] + tb * (pb[1] - ps[1])];

    let area_solo = 0.5 * orient2d(ps, ma, mb).abs();
    let area_q1 = 0.5 * orient2d(pa, pb, mb).abs();
    let area_q2 = 0.5 * orient2d(pa, mb, ma).abs();

    accumulate_signed(area_solo * ds / 3.0, cut_m3, fill_m3);
    accumulate_signed(area_q1 * (da + db) / 3.0, cut_m3, fill_m3);
    accumulate_signed(area_q2 * da / 3.0, cut_m3, fill_m3);
}

#[inline]
fn accumulate_signed(vol_signed: f64, cut_m3: &mut f64, fill_m3: &mut f64) {
    if vol_signed >= 0.0 {
        *fill_m3 += vol_signed;
    } else {
        *cut_m3 += -vol_signed;
    }
}

#[cfg(test)]
mod tests {
    use aecr_cost::{BoqCompiler, CivilClass, RateBook, RegionCode, measure_civil};
    use aecr_pig::{ElementGuid, NodeId};

    use super::{compute_cut_fill_tin, earthwork_to_cost_inputs};
    use crate::error::CivilError;
    use crate::tin::TinSurface;

    #[test]
    fn exact_cut_fill_between_two_tilted_planes_with_zero_crossing_and_class_e_boq()
    -> Result<(), CivilError> {
        // Domain [0, 10] x [0, 10] (area = 100 m2).
        // Existing: z_ext = 10.0 + 0.1 * x
        // Proposed: z_prop = 11.0 - 0.1 * y
        // Signed dz = 1.0 - 0.1 * (x + y) crosses dz = 0 along diagonal x + y = 10.
        // Lower-left fill pyramid: (1/3) * 50 m2 * 1.0 m = 50/3 m3.
        // Upper-right cut pyramid: (1/3) * 50 m2 * 1.0 m = 50/3 m3.
        let ext_verts = vec![
            [0.0, 0.0, 10.0],
            [10.0, 0.0, 11.0],
            [10.0, 10.0, 11.0],
            [0.0, 10.0, 10.0],
        ];
        let prop_verts = vec![
            [0.0, 0.0, 11.0],
            [10.0, 0.0, 11.0],
            [10.0, 10.0, 10.0],
            [0.0, 10.0, 10.0],
        ];
        // Use opposite diagonals on the two meshes so every triangle pair crosses diagonally.
        let existing = TinSurface::from_mesh(ext_verts, vec![[0, 1, 2], [0, 2, 3]])?;
        let proposed = TinSurface::from_mesh(prop_verts, vec![[0, 1, 3], [1, 2, 3]])?;

        let summary = compute_cut_fill_tin(&existing, &proposed)?;
        let expected_vol = 50.0 / 3.0;
        assert!((summary.overlap_area_m2 - 100.0).abs() < 1e-9);
        assert!(
            (summary.cut_m3 - expected_vol).abs() < 1e-9,
            "cut mismatch: {} vs {expected_vol}",
            summary.cut_m3
        );
        assert!(
            (summary.fill_m3 - expected_vol).abs() < 1e-9,
            "fill mismatch: {} vs {expected_vol}",
            summary.fill_m3
        );
        assert!(summary.net_m3.abs() < 1e-9);

        // Unbalanced case: existing z = 10 + 0.2*x, proposed z = 10.8 -> cut = 36 m3, fill = 16 m3.
        let ext_unbal = TinSurface::from_points_delaunay(&[
            [0.0, 0.0, 10.0],
            [10.0, 0.0, 12.0],
            [10.0, 10.0, 12.0],
            [0.0, 10.0, 10.0],
            [5.0, 5.0, 11.0],
        ])?;
        let prop_unbal = TinSurface::from_points_delaunay(&[
            [0.0, 0.0, 10.8],
            [10.0, 0.0, 10.8],
            [10.0, 10.0, 10.8],
            [0.0, 10.0, 10.8],
        ])?;
        let unbal = compute_cut_fill_tin(&ext_unbal, &prop_unbal)?;
        assert!((unbal.cut_m3 - 36.0).abs() < 1e-9);
        assert!((unbal.fill_m3 - 16.0).abs() < 1e-9);
        assert!((unbal.net_m3 - 20.0).abs() < 1e-9);

        // Feed into Civil Class E BOQ compilation.
        let inputs = earthwork_to_cost_inputs(
            &unbal,
            "site-earthworks",
            "ISO-CIV-E-CUT",
            "ISO-CIV-E-FILL",
            Some(NodeId(12)),
            Some(ElementGuid::from_seed(b"site-earthworks")),
        );
        assert_eq!(inputs.len(), 2);
        assert_eq!(measure_civil(&inputs[0])?.civil_class, CivilClass::ClassE);
        assert_eq!(measure_civil(&inputs[1])?.civil_class, CivilClass::ClassE);

        let book = RateBook::builtin_pack("iso/generic")?;
        let boq = BoqCompiler::new(book, RegionCode::default_region())
            .compile("Earthworks Pkg", &inputs)?;
        assert_eq!(boq.lines.len(), 2);
        // Cut: 36 * 1200 minor = 43_200; Fill: 16 * 1950 minor = 31_200; total = 74_400.
        assert_eq!(boq.lines[0].amount_minor, 43_200);
        assert_eq!(boq.lines[1].amount_minor, 31_200);
        assert_eq!(boq.total_minor, 74_400);
        Ok(())
    }

    #[test]
    fn parallel_spatial_cut_fill_matches_analytical_volume_on_dense_tins() -> Result<(), CivilError>
    {
        // Domain [0, 100] x [0, 100], 50x50 = 2,500 vertices (~4,802 triangles) per TIN.
        // Existing: z = 10.0 + 0.02 * x (range 10..12)
        // Proposed: z = 11.0 (constant) -> dz = 1.0 - 0.02 * x, zero at x = 50.
        // Fill on [0, 50]: 0.5 * 50 * 1.0 * 100 = 2500 m3.
        // Cut on [50, 100]: 0.5 * 50 * 1.0 * 100 = 2500 m3.
        let build_grid = |n: usize, z_fn: fn(f64, f64) -> f64| -> Result<TinSurface, CivilError> {
            let mut verts = Vec::with_capacity(n * n);
            let step = 100.0 / (n - 1) as f64;
            for iy in 0..n {
                for ix in 0..n {
                    let x = ix as f64 * step;
                    let y = iy as f64 * step;
                    verts.push([x, y, z_fn(x, y)]);
                }
            }
            let mut tris = Vec::with_capacity(2 * (n - 1) * (n - 1));
            for iy in 0..(n - 1) {
                for ix in 0..(n - 1) {
                    let a = iy * n + ix;
                    let b = a + 1;
                    let c = a + n;
                    let d = c + 1;
                    tris.push([a, b, d]);
                    tris.push([a, d, c]);
                }
            }
            TinSurface::from_mesh(verts, tris)
        };

        let existing = build_grid(50, |x, _y| 10.0 + 0.02 * x)?;
        let proposed = build_grid(45, |_x, _y| 11.0)?;

        let summary = compute_cut_fill_tin(&existing, &proposed)?;
        assert!((summary.overlap_area_m2 - 10_000.0).abs() < 1e-6);
        assert!((summary.cut_m3 - 2_500.0).abs() < 1e-6);
        assert!((summary.fill_m3 - 2_500.0).abs() < 1e-6);
        assert!(summary.net_m3.abs() < 1e-6);
        Ok(())
    }
}
