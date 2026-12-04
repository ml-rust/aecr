//! Architectural section cut-loop projection and exact 2D rotated scanline hatching.

use std::f64::consts::{FRAC_PI_4, TAU};

use cadr::hlr::{CutLoop, ViewProjection};
use serde::{Deserialize, Serialize};

use crate::error::DrawError;
use crate::layers::DrawingLayer;
use crate::paper::{DrawingScale, SheetPrimitive, world_2d_to_sheet_mm};

/// Standard architectural section hatch patterns.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum HatchPattern {
    /// Solid even-odd fill across the cut polygon (automatically skips interior holes).
    SolidFill,
    /// Parallel 45-degree diagonal hatch lines spaced by `spacing_mm` on sheet.
    Diagonal45 {
        /// Perpendicular spacing between hatch lines in sheet millimeters.
        spacing_mm: f64,
    },
    /// Orthogonal 45-degree and 135-degree cross-hatch lines spaced by `spacing_mm`.
    CrossHatch {
        /// Perpendicular spacing between parallel lines in sheet millimeters.
        spacing_mm: f64,
    },
    /// Reinforced concrete hatch combining 45-degree lines and clipped aggregate triangles.
    Concrete {
        /// Nominal hatch spacing in sheet millimeters.
        spacing_mm: f64,
    },
    /// Masonry brickwork running-bond hatch with horizontal beds and staggered vertical joints.
    Brick {
        /// Course height (bed-joint spacing) in sheet millimeters.
        spacing_mm: f64,
    },
}

/// Maximum number of scanlines generated per hatch pass to guard degenerate inputs.
const MAX_SCANLINES_PER_PASS: f64 = 100_000.0;

/// Projects `loops` into sheet space and generates clipped hatch primitives on [`DrawingLayer::Hatch`].
///
/// All outer and interior hole loops are evaluated together using the even-odd crossing rule so
/// solid fills and line hatches automatically clip cleanly around openings and voids.
pub fn hatch_cut_loops(
    loops: &[CutLoop],
    view: &ViewProjection,
    scale: DrawingScale,
    sheet_origin_mm: [f64; 2],
    pattern: HatchPattern,
) -> Result<Vec<SheetPrimitive>, DrawError> {
    if !sheet_origin_mm[0].is_finite() || !sheet_origin_mm[1].is_finite() {
        return Err(DrawError::InvalidSheet(
            "hatch sheet_origin_mm must be finite".to_owned(),
        ));
    }
    validate_pattern(pattern)?;

    if loops.is_empty() {
        return Ok(Vec::new());
    }

    let mut rings: Vec<Vec<[f64; 2]>> = Vec::with_capacity(loops.len());
    for cut_loop in loops {
        if cut_loop.world_points.len() < 3 {
            continue;
        }
        let mut ring = Vec::with_capacity(cut_loop.world_points.len());
        for &wp in &cut_loop.world_points {
            let (p2, _) = view.project_point(wp)?;
            let sheet_pt = world_2d_to_sheet_mm(p2, scale, sheet_origin_mm);
            ring.push(sheet_pt);
        }
        if ring.len() >= 3 {
            rings.push(ring);
        }
    }

    if rings.is_empty() {
        return Ok(Vec::new());
    }

    let mut out = Vec::new();
    match pattern {
        HatchPattern::SolidFill => {
            out.push(SheetPrimitive::Polygon {
                rings,
                layer: DrawingLayer::Hatch,
                fill: true,
            });
        }
        HatchPattern::Diagonal45 { spacing_mm } => {
            scanline_clip_rings(&rings, FRAC_PI_4, spacing_mm, &mut out)?;
        }
        HatchPattern::CrossHatch { spacing_mm } => {
            scanline_clip_rings(&rings, FRAC_PI_4, spacing_mm, &mut out)?;
            scanline_clip_rings(&rings, 3.0 * FRAC_PI_4, spacing_mm, &mut out)?;
        }
        HatchPattern::Concrete { spacing_mm } => {
            scanline_clip_rings(&rings, FRAC_PI_4, spacing_mm, &mut out)?;
            emit_concrete_aggregates(&rings, spacing_mm, &mut out);
        }
        HatchPattern::Brick { spacing_mm } => {
            scanline_clip_rings(&rings, 0.0, spacing_mm, &mut out)?;
            emit_brick_perpends(&rings, spacing_mm, &mut out)?;
        }
    }

    Ok(out)
}

fn validate_pattern(pattern: HatchPattern) -> Result<(), DrawError> {
    let spacing = match pattern {
        HatchPattern::SolidFill => return Ok(()),
        HatchPattern::Diagonal45 { spacing_mm }
        | HatchPattern::CrossHatch { spacing_mm }
        | HatchPattern::Concrete { spacing_mm }
        | HatchPattern::Brick { spacing_mm } => spacing_mm,
    };
    if !spacing.is_finite() || spacing <= 0.0 {
        return Err(DrawError::InvalidDimension(format!(
            "hatch spacing_mm must be finite and positive, got {spacing}"
        )));
    }
    Ok(())
}

fn scanline_clip_rings(
    rings: &[Vec<[f64; 2]>],
    angle_rad: f64,
    spacing_mm: f64,
    out: &mut Vec<SheetPrimitive>,
) -> Result<(), DrawError> {
    let (sin_a, cos_a) = angle_rad.sin_cos();
    let u = [cos_a, sin_a];
    let n = [-sin_a, cos_a];

    let mut rotated_rings: Vec<Vec<(f64, f64)>> = Vec::with_capacity(rings.len());
    let mut t_min = f64::INFINITY;
    let mut t_max = f64::NEG_INFINITY;

    for ring in rings {
        let mut rot = Vec::with_capacity(ring.len());
        for &p in ring {
            let s = p[0] * u[0] + p[1] * u[1];
            let t = p[0] * n[0] + p[1] * n[1];
            t_min = t_min.min(t);
            t_max = t_max.max(t);
            rot.push((s, t));
        }
        rotated_rings.push(rot);
    }

    if !t_min.is_finite() || !t_max.is_finite() || t_max <= t_min {
        return Ok(());
    }

    let approx_lines = ((t_max - t_min) / spacing_mm).ceil();
    if !approx_lines.is_finite() || approx_lines > MAX_SCANLINES_PER_PASS {
        return Err(DrawError::InvalidDimension(format!(
            "hatch scanline count ({approx_lines}) exceeds limit for spacing {spacing_mm} mm"
        )));
    }

    let k_start = (t_min / spacing_mm).floor() as i64;
    let k_end = (t_max / spacing_mm).ceil() as i64;
    let mut crossings: Vec<f64> = Vec::new();

    for k in k_start..=k_end {
        let t_k = k as f64 * spacing_mm;
        crossings.clear();

        for rot in &rotated_rings {
            let len = rot.len();
            for i in 0..len {
                let (sa, ta) = rot[i];
                let (sb, tb) = rot[(i + 1) % len];
                let crosses = (ta <= t_k && tb > t_k) || (tb <= t_k && ta > t_k);
                if crosses {
                    let frac = ((t_k - ta) / (tb - ta)).clamp(0.0, 1.0);
                    crossings.push(sa + frac * (sb - sa));
                }
            }
        }

        if crossings.len() < 2 {
            continue;
        }
        crossings.sort_by(f64::total_cmp);

        for pair in crossings.as_chunks::<2>().0 {
            let s0 = pair[0];
            let s1 = pair[1];
            if s1 - s0 <= 1e-6 {
                continue;
            }
            let p0 = [u[0] * s0 + n[0] * t_k, u[1] * s0 + n[1] * t_k];
            let p1 = [u[0] * s1 + n[0] * t_k, u[1] * s1 + n[1] * t_k];
            let mid = [0.5 * (p0[0] + p1[0]), 0.5 * (p0[1] + p1[1])];
            if point_strictly_inside_rings_even_odd(mid, rings) {
                out.push(SheetPrimitive::Line {
                    a: p0,
                    b: p1,
                    layer: DrawingLayer::Hatch,
                });
            }
        }
    }

    Ok(())
}

fn emit_concrete_aggregates(
    rings: &[Vec<[f64; 2]>],
    spacing_mm: f64,
    out: &mut Vec<SheetPrimitive>,
) {
    let Some((x_min, x_max, y_min, y_max)) = rings_bounds(rings) else {
        return;
    };
    let step = 1.5 * spacing_mm;
    let nx = ((x_max - x_min) / step).ceil();
    let ny = ((y_max - y_min) / step).ceil();
    if !nx.is_finite() || !ny.is_finite() || nx * ny > 25_000.0 {
        return;
    }

    let radius = 0.22 * spacing_mm;
    let ix_start = (x_min / step).floor() as i64;
    let ix_end = (x_max / step).ceil() as i64;
    let iy_start = (y_min / step).floor() as i64;
    let iy_end = (y_max / step).ceil() as i64;

    for iy in iy_start..=iy_end {
        let stagger = if (iy & 1) == 0 { 0.25 } else { 0.75 };
        let cy = (iy as f64 + 0.5) * step;
        for ix in ix_start..=ix_end {
            let cx = (ix as f64 + stagger) * step;
            let center = [cx, cy];
            if !point_strictly_inside_rings_even_odd(center, rings) {
                continue;
            }
            let base_angle = ((ix.wrapping_mul(37) ^ iy.wrapping_mul(17)).rem_euclid(6) as f64)
                * (TAU / 6.0)
                + 0.2;
            let mut verts = [[0.0_f64; 2]; 3];
            let mut all_inside = true;
            for (k, vert) in verts.iter_mut().enumerate() {
                let ang = base_angle + (k as f64) * (TAU / 3.0);
                let (sa, ca) = ang.sin_cos();
                let pt = [cx + radius * ca, cy + radius * sa];
                if !point_strictly_inside_rings_even_odd(pt, rings) {
                    all_inside = false;
                    break;
                }
                *vert = pt;
            }
            if !all_inside {
                continue;
            }
            for k in 0..3 {
                let a = verts[k];
                let b = verts[(k + 1) % 3];
                let mid = [0.5 * (a[0] + b[0]), 0.5 * (a[1] + b[1])];
                if !point_strictly_inside_rings_even_odd(mid, rings) {
                    all_inside = false;
                    break;
                }
            }
            if all_inside {
                for k in 0..3 {
                    out.push(SheetPrimitive::Line {
                        a: verts[k],
                        b: verts[(k + 1) % 3],
                        layer: DrawingLayer::Hatch,
                    });
                }
            }
        }
    }
}

fn emit_brick_perpends(
    rings: &[Vec<[f64; 2]>],
    spacing_mm: f64,
    out: &mut Vec<SheetPrimitive>,
) -> Result<(), DrawError> {
    let Some((x_min, x_max, y_min, y_max)) = rings_bounds(rings) else {
        return Ok(());
    };
    let brick_len = 2.0 * spacing_mm;
    let rows = ((y_max - y_min) / spacing_mm).ceil();
    let cols = ((x_max - x_min) / brick_len).ceil();
    if !rows.is_finite()
        || !cols.is_finite()
        || rows > MAX_SCANLINES_PER_PASS
        || cols > MAX_SCANLINES_PER_PASS
        || rows * cols > MAX_SCANLINES_PER_PASS
    {
        return Err(DrawError::InvalidDimension(format!(
            "brick hatch grid exceeds maximum cell budget for spacing {spacing_mm} mm"
        )));
    }

    let row_start = (y_min / spacing_mm).floor() as i64;
    let row_end = (y_max / spacing_mm).ceil() as i64;
    let mut y_crossings: Vec<f64> = Vec::new();

    for row in row_start..row_end {
        let y_lo = row as f64 * spacing_mm;
        let y_hi = (row + 1) as f64 * spacing_mm;
        let phase = if (row & 1) == 0 { 0.0 } else { spacing_mm };
        let col_start = ((x_min - phase) / brick_len).floor() as i64;
        let col_end = ((x_max - phase) / brick_len).ceil() as i64;

        for col in col_start..=col_end {
            let x_m = phase + col as f64 * brick_len;
            y_crossings.clear();

            for ring in rings {
                let len = ring.len();
                for i in 0..len {
                    let a = ring[i];
                    let b = ring[(i + 1) % len];
                    let crosses = (a[0] <= x_m && b[0] > x_m) || (b[0] <= x_m && a[0] > x_m);
                    if crosses {
                        let frac = ((x_m - a[0]) / (b[0] - a[0])).clamp(0.0, 1.0);
                        y_crossings.push(a[1] + frac * (b[1] - a[1]));
                    }
                }
            }

            if y_crossings.len() < 2 {
                continue;
            }
            y_crossings.sort_by(f64::total_cmp);

            for pair in y_crossings.as_chunks::<2>().0 {
                let ca = pair[0].max(y_lo);
                let cb = pair[1].min(y_hi);
                if cb - ca <= 1e-6 {
                    continue;
                }
                let mid = [x_m, 0.5 * (ca + cb)];
                if point_strictly_inside_rings_even_odd(mid, rings) {
                    out.push(SheetPrimitive::Line {
                        a: [x_m, ca],
                        b: [x_m, cb],
                        layer: DrawingLayer::Hatch,
                    });
                }
            }
        }
    }

    Ok(())
}

fn rings_bounds(rings: &[Vec<[f64; 2]>]) -> Option<(f64, f64, f64, f64)> {
    let mut x_min = f64::INFINITY;
    let mut x_max = f64::NEG_INFINITY;
    let mut y_min = f64::INFINITY;
    let mut y_max = f64::NEG_INFINITY;
    for ring in rings {
        for &[x, y] in ring {
            x_min = x_min.min(x);
            x_max = x_max.max(x);
            y_min = y_min.min(y);
            y_max = y_max.max(y);
        }
    }
    if x_min.is_finite() && x_max.is_finite() && y_min.is_finite() && y_max.is_finite() {
        Some((x_min, x_max, y_min, y_max))
    } else {
        None
    }
}

/// Evaluates whether `pt` lies strictly inside `rings` under the even-odd rule,
/// returning `false` on any boundary edge within tolerance.
pub(crate) fn point_strictly_inside_rings_even_odd(pt: [f64; 2], rings: &[Vec<[f64; 2]>]) -> bool {
    const BOUNDARY_EPS_SQ: f64 = 1e-14;
    let mut crossings = 0_usize;

    for ring in rings {
        let n = ring.len();
        if n < 3 {
            continue;
        }
        for i in 0..n {
            let a = ring[i];
            let b = ring[(i + 1) % n];
            if point_segment_distance_sq(pt, a, b) <= BOUNDARY_EPS_SQ {
                return false;
            }
            let crosses_y = (a[1] <= pt[1] && b[1] > pt[1]) || (b[1] <= pt[1] && a[1] > pt[1]);
            if crosses_y {
                let x_int = a[0] + ((pt[1] - a[1]) / (b[1] - a[1])) * (b[0] - a[0]);
                if x_int > pt[0] {
                    crossings += 1;
                }
            }
        }
    }

    !crossings.is_multiple_of(2)
}

#[inline]
fn point_segment_distance_sq(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let abx = b[0] - a[0];
    let aby = b[1] - a[1];
    let len_sq = abx * abx + aby * aby;
    if len_sq <= 1e-24 {
        let dx = p[0] - a[0];
        let dy = p[1] - a[1];
        return dx * dx + dy * dy;
    }
    let t = (((p[0] - a[0]) * abx + (p[1] - a[1]) * aby) / len_sq).clamp(0.0, 1.0);
    let dx = p[0] - (a[0] + t * abx);
    let dy = p[1] - (a[1] + t * aby);
    dx * dx + dy * dy
}

#[cfg(test)]
mod tests {
    use cadr::brep::{BooleanOp, BrepModel, boolean_solids};
    use cadr::hlr::{SectionPlane, ViewProjection, slice_solid};

    use super::{HatchPattern, hatch_cut_loops};
    use crate::error::DrawError;
    use crate::layers::DrawingLayer;
    use crate::paper::{DrawingScale, SheetPrimitive};

    fn seg_intersects_open_rect(
        a: [f64; 2],
        b: [f64; 2],
        x_min: f64,
        x_max: f64,
        y_min: f64,
        y_max: f64,
    ) -> bool {
        // Sample 9 interior points along segment to confirm zero leakage into window void.
        for i in 1..10 {
            let t = i as f64 / 10.0;
            let px = a[0] + (b[0] - a[0]) * t;
            let py = a[1] + (b[1] - a[1]) * t;
            if px > x_min + 1e-5 && px < x_max - 1e-5 && py > y_min + 1e-5 && py < y_max - 1e-5 {
                return true;
            }
        }
        false
    }

    #[test]
    fn vertical_wall_with_window_hole_hatches_skip_window_opening() -> Result<(), DrawError> {
        // Wall 4.0 m wide x 0.4 m thick x 3.0 m high with centered 1.6 m x 1.2 m window hole.
        let mut wall_model = BrepModel::new();
        let wall = wall_model
            .make_box([0.0, 0.0, 0.0], [4.0, 0.4, 3.0])
            .map_err(cadr::hlr::HlrError::from)?;
        let mut win_model = BrepModel::new();
        let window = win_model
            .make_box([1.2, -0.5, 0.9], [1.6, 1.4, 1.2])
            .map_err(cadr::hlr::HlrError::from)?;
        let (out_model, _) =
            boolean_solids(&wall_model, wall, &win_model, window, BooleanOp::Difference)
                .map_err(cadr::hlr::HlrError::from)?;
        let (sid, _) = out_model
            .solids
            .iter()
            .next()
            .ok_or_else(|| DrawError::InvalidSheet("missing boolean wall solid".to_owned()))?;

        let plane = SectionPlane::vertical([0.0, 0.2, 0.0], [0.0, 1.0, 0.0])?;
        let sec = slice_solid(&out_model, sid, &plane, 1e-3)?;
        assert_eq!(sec.loops.len(), 2);

        let view = ViewProjection::section(&plane, 20.0)?;
        let scale = DrawingScale::scale_1_100(); // 10 mm per meter -> wall [0..40] x [0..30], window [12..28] x [9..21]
        let origin = [50.0, 50.0];

        // 1. SolidFill emits one Polygon with 2 rings (outer + inner hole).
        let solid_prims =
            hatch_cut_loops(&sec.loops, &view, scale, origin, HatchPattern::SolidFill)?;
        assert_eq!(solid_prims.len(), 1);
        assert!(matches!(
            &solid_prims[0],
            SheetPrimitive::Polygon { rings, layer: DrawingLayer::Hatch, fill: true } if rings.len() == 2
        ));

        // 2. Diagonal45, CrossHatch, Concrete, and Brick clip cleanly around window hole [62..78] x [59..71].
        for pattern in [
            HatchPattern::Diagonal45 { spacing_mm: 2.0 },
            HatchPattern::CrossHatch { spacing_mm: 2.0 },
            HatchPattern::Concrete { spacing_mm: 2.5 },
            HatchPattern::Brick { spacing_mm: 2.0 },
        ] {
            let prims = hatch_cut_loops(&sec.loops, &view, scale, origin, pattern)?;
            assert!(!prims.is_empty());
            for prim in &prims {
                assert_eq!(prim.layer(), DrawingLayer::Hatch);
                if let SheetPrimitive::Line { a, b, .. } = prim {
                    assert!(
                        !seg_intersects_open_rect(*a, *b, 62.0, 78.0, 59.0, 71.0),
                        "hatch line leaked into window hole: a={a:?}, b={b:?}"
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn rejects_invalid_spacing_and_handles_empty_loops() -> Result<(), DrawError> {
        let view = ViewProjection::plan([0.0, 0.0, 0.0], 10.0)?;
        let err = hatch_cut_loops(
            &[],
            &view,
            DrawingScale::scale_1_100(),
            [0.0, 0.0],
            HatchPattern::Diagonal45 { spacing_mm: 0.0 },
        );
        assert!(matches!(err, Err(DrawError::InvalidDimension(_))));

        let empty = hatch_cut_loops(
            &[],
            &view,
            DrawingScale::scale_1_100(),
            [0.0, 0.0],
            HatchPattern::SolidFill,
        )?;
        assert!(empty.is_empty());
        Ok(())
    }
}
