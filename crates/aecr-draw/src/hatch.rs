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
    /// Thermal/acoustic batt insulation zigzag wave clipped inside the cut polygon.
    Insulation {
        /// Nominal batt band height and wave pitch in sheet millimeters.
        spacing_mm: f64,
    },
    /// Compacted earth / soil hatch with alternating 3-line 45-degree and 135-degree clusters.
    Earth {
        /// Nominal cluster grid spacing in sheet millimeters.
        spacing_mm: f64,
    },
    /// Structural steel section hatch with paired parallel 45-degree lines.
    Steel {
        /// Major spacing between line pairs in sheet millimeters.
        spacing_mm: f64,
    },
    /// Concrete masonry unit (CMU) running-bond blockwork hatch.
    Masonry {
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

    hatch_sheet_rings(&rings, pattern)
}

/// Generates clipped hatch primitives on [`DrawingLayer::Hatch`] inside pre-projected sheet `rings`.
pub(crate) fn hatch_sheet_rings(
    rings: &[Vec<[f64; 2]>],
    pattern: HatchPattern,
) -> Result<Vec<SheetPrimitive>, DrawError> {
    validate_pattern(pattern)?;

    for ring in rings {
        for &pt in ring {
            if !pt[0].is_finite() || !pt[1].is_finite() {
                return Err(DrawError::Export(
                    "hatch ring contains non-finite coordinates".to_owned(),
                ));
            }
        }
    }

    if !rings.iter().any(|r| r.len() >= 3) {
        return Ok(Vec::new());
    }

    let mut out = Vec::new();
    match pattern {
        HatchPattern::SolidFill => {
            out.push(SheetPrimitive::Polygon {
                rings: rings.to_vec(),
                layer: DrawingLayer::Hatch,
                fill: true,
            });
        }
        HatchPattern::Diagonal45 { spacing_mm } => {
            scanline_clip_rings_offset(rings, FRAC_PI_4, spacing_mm, 0.0, &mut out)?;
        }
        HatchPattern::CrossHatch { spacing_mm } => {
            scanline_clip_rings_offset(rings, FRAC_PI_4, spacing_mm, 0.0, &mut out)?;
            scanline_clip_rings_offset(rings, 3.0 * FRAC_PI_4, spacing_mm, 0.0, &mut out)?;
        }
        HatchPattern::Concrete { spacing_mm } => {
            scanline_clip_rings_offset(rings, FRAC_PI_4, spacing_mm, 0.0, &mut out)?;
            emit_concrete_aggregates(rings, spacing_mm, &mut out);
        }
        HatchPattern::Brick { spacing_mm } => {
            scanline_clip_rings_offset(rings, 0.0, spacing_mm, 0.0, &mut out)?;
            emit_running_bond_perpends(rings, spacing_mm, 2.0 * spacing_mm, 0.0, &mut out)?;
        }
        HatchPattern::Insulation { spacing_mm } => {
            emit_insulation_batt(rings, spacing_mm, &mut out)?;
        }
        HatchPattern::Earth { spacing_mm } => {
            emit_earth_clusters(rings, spacing_mm, &mut out)?;
        }
        HatchPattern::Steel { spacing_mm } => {
            scanline_clip_rings_offset(rings, FRAC_PI_4, spacing_mm, 0.0, &mut out)?;
            scanline_clip_rings_offset(rings, FRAC_PI_4, spacing_mm, 0.22 * spacing_mm, &mut out)?;
        }
        HatchPattern::Masonry { spacing_mm } => {
            scanline_clip_rings_offset(rings, 0.0, spacing_mm, 0.0, &mut out)?;
            scanline_clip_rings_offset(rings, 0.0, spacing_mm, 0.15 * spacing_mm, &mut out)?;
            emit_running_bond_perpends(
                rings,
                spacing_mm,
                2.5 * spacing_mm,
                0.15 * spacing_mm,
                &mut out,
            )?;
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
        | HatchPattern::Brick { spacing_mm }
        | HatchPattern::Insulation { spacing_mm }
        | HatchPattern::Earth { spacing_mm }
        | HatchPattern::Steel { spacing_mm }
        | HatchPattern::Masonry { spacing_mm } => spacing_mm,
    };
    if !spacing.is_finite() || spacing <= 0.0 {
        return Err(DrawError::InvalidDimension(format!(
            "hatch spacing_mm must be finite and positive, got {spacing}"
        )));
    }
    Ok(())
}

fn scanline_clip_rings_offset(
    rings: &[Vec<[f64; 2]>],
    angle_rad: f64,
    spacing_mm: f64,
    offset_mm: f64,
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

    let k_start = ((t_min - offset_mm) / spacing_mm).floor() as i64;
    let k_end = ((t_max - offset_mm) / spacing_mm).ceil() as i64;
    let mut crossings: Vec<f64> = Vec::new();

    for k in k_start..=k_end {
        let t_k = k as f64 * spacing_mm + offset_mm;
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

fn emit_running_bond_perpends(
    rings: &[Vec<[f64; 2]>],
    spacing_mm: f64,
    unit_len: f64,
    y_inset: f64,
    out: &mut Vec<SheetPrimitive>,
) -> Result<(), DrawError> {
    let Some((x_min, x_max, y_min, y_max)) = rings_bounds(rings) else {
        return Ok(());
    };
    let rows = ((y_max - y_min) / spacing_mm).ceil();
    let cols = ((x_max - x_min) / unit_len).ceil();
    if !rows.is_finite()
        || !cols.is_finite()
        || rows > MAX_SCANLINES_PER_PASS
        || cols > MAX_SCANLINES_PER_PASS
        || rows * cols > MAX_SCANLINES_PER_PASS
    {
        return Err(DrawError::InvalidDimension(format!(
            "running-bond hatch grid exceeds maximum cell budget for spacing {spacing_mm} mm"
        )));
    }

    let row_start = (y_min / spacing_mm).floor() as i64;
    let row_end = (y_max / spacing_mm).ceil() as i64;
    let half_unit = 0.5 * unit_len;
    let mut y_crossings: Vec<f64> = Vec::new();

    for row in row_start..row_end {
        let y_lo = row as f64 * spacing_mm + y_inset;
        let y_hi = (row + 1) as f64 * spacing_mm;
        if y_hi - y_lo <= 1e-6 {
            continue;
        }
        let phase = if (row & 1) == 0 { 0.0 } else { half_unit };
        let col_start = ((x_min - phase) / unit_len).floor() as i64;
        let col_end = ((x_max - phase) / unit_len).ceil() as i64;

        for col in col_start..=col_end {
            let x_m = phase + col as f64 * unit_len;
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

fn emit_insulation_batt(
    rings: &[Vec<[f64; 2]>],
    spacing_mm: f64,
    out: &mut Vec<SheetPrimitive>,
) -> Result<(), DrawError> {
    let u = dominant_ring_axis(rings);
    let n = [-u[1], u[0]];

    let mut s_min = f64::INFINITY;
    let mut s_max = f64::NEG_INFINITY;
    let mut t_min = f64::INFINITY;
    let mut t_max = f64::NEG_INFINITY;
    for ring in rings {
        for &p in ring {
            let s = p[0] * u[0] + p[1] * u[1];
            let t = p[0] * n[0] + p[1] * n[1];
            s_min = s_min.min(s);
            s_max = s_max.max(s);
            t_min = t_min.min(t);
            t_max = t_max.max(t);
        }
    }

    let s_span = s_max - s_min;
    let t_span = t_max - t_min;
    if !s_span.is_finite() || !t_span.is_finite() || s_span <= 1e-6 || t_span <= 1e-6 {
        return Ok(());
    }

    let (n_bands, band_h) = if t_span <= 1.5 * spacing_mm {
        (1_usize, t_span)
    } else {
        let count_f = (t_span / spacing_mm).ceil();
        if !count_f.is_finite() || count_f > MAX_SCANLINES_PER_PASS {
            return Err(DrawError::InvalidDimension(format!(
                "insulation hatch band count ({count_f}) exceeds limit for spacing {spacing_mm} mm"
            )));
        }
        (count_f as usize, spacing_mm)
    };

    let half_wave = (0.45 * band_h).clamp(0.25 * spacing_mm, spacing_mm);
    let n_steps_f = (s_span / half_wave).ceil();
    if !n_steps_f.is_finite() || (n_bands as f64) * n_steps_f > MAX_SCANLINES_PER_PASS {
        return Err(DrawError::InvalidDimension(format!(
            "insulation hatch wave count exceeds limit for spacing {spacing_mm} mm"
        )));
    }
    let n_steps = (n_steps_f as usize).max(1);

    let mut ts = Vec::new();
    for b in 0..n_bands {
        let raw_lo = t_min + (b as f64) * band_h;
        let raw_hi = (t_min + ((b + 1) as f64) * band_h).min(t_max);
        let pad = 0.08 * (raw_hi - raw_lo);
        let t_lo = raw_lo + pad;
        let t_hi = raw_hi - pad;
        if t_hi - t_lo <= 1e-6 {
            continue;
        }
        for i in 0..n_steps {
            let s0 = s_min + (i as f64) * half_wave;
            let s1 = (s_min + ((i + 1) as f64) * half_wave).min(s_max);
            if s1 - s0 <= 1e-6 {
                continue;
            }
            let (t0, t1) = if i.is_multiple_of(2) {
                (t_lo, t_hi)
            } else {
                (t_hi, t_lo)
            };
            let p0 = [u[0] * s0 + n[0] * t0, u[1] * s0 + n[1] * t0];
            let p1 = [u[0] * s1 + n[0] * t1, u[1] * s1 + n[1] * t1];
            clip_segment_to_rings(p0, p1, rings, &mut ts, out);
        }
    }

    Ok(())
}

fn emit_earth_clusters(
    rings: &[Vec<[f64; 2]>],
    spacing_mm: f64,
    out: &mut Vec<SheetPrimitive>,
) -> Result<(), DrawError> {
    let Some((x_min, x_max, y_min, y_max)) = rings_bounds(rings) else {
        return Ok(());
    };
    let cell = 2.0 * spacing_mm;
    let nx = ((x_max - x_min) / cell).ceil();
    let ny = ((y_max - y_min) / cell).ceil();
    if !nx.is_finite()
        || !ny.is_finite()
        || nx > MAX_SCANLINES_PER_PASS
        || ny > MAX_SCANLINES_PER_PASS
        || nx * ny > MAX_SCANLINES_PER_PASS
    {
        return Err(DrawError::InvalidDimension(format!(
            "earth hatch grid exceeds maximum cell budget for spacing {spacing_mm} mm"
        )));
    }

    let ix_start = (x_min / cell).floor() as i64 - 1;
    let ix_end = (x_max / cell).ceil() as i64 + 1;
    let iy_start = (y_min / cell).floor() as i64 - 1;
    let iy_end = (y_max / cell).ceil() as i64 + 1;

    let line_sep = 0.24 * cell;
    let half_len = 0.34 * cell;

    let mut ts = Vec::new();
    for iy in iy_start..=iy_end {
        let cy = (iy as f64 + 0.5) * cell;
        for ix in ix_start..=ix_end {
            let cx = (ix as f64 + 0.5) * cell;
            let ang = if ((ix + iy) & 1) == 0 {
                FRAC_PI_4
            } else {
                3.0 * FRAC_PI_4
            };
            let (sin_a, cos_a) = ang.sin_cos();
            let u = [cos_a, sin_a];
            let n = [-sin_a, cos_a];

            for k in -1_i8..=1_i8 {
                let off = f64::from(k) * line_sep;
                let base_x = cx + n[0] * off;
                let base_y = cy + n[1] * off;
                let p0 = [base_x - u[0] * half_len, base_y - u[1] * half_len];
                let p1 = [base_x + u[0] * half_len, base_y + u[1] * half_len];
                clip_segment_to_rings(p0, p1, rings, &mut ts, out);
            }
        }
    }

    Ok(())
}

fn dominant_ring_axis(rings: &[Vec<[f64; 2]>]) -> [f64; 2] {
    let mut best_len_sq = 0.0_f64;
    let mut best_dir = [1.0_f64, 0.0_f64];
    if let Some(outer) = rings.first() {
        let len = outer.len();
        for i in 0..len {
            let a = outer[i];
            let b = outer[(i + 1) % len];
            let dx = b[0] - a[0];
            let dy = b[1] - a[1];
            let l2 = dx * dx + dy * dy;
            if l2 > best_len_sq {
                best_len_sq = l2;
                let l = l2.sqrt();
                if l > 1e-9 {
                    let mut ux = dx / l;
                    let mut uy = dy / l;
                    if ux < -1e-9 || (ux.abs() <= 1e-9 && uy < 0.0) {
                        ux = -ux;
                        uy = -uy;
                    }
                    best_dir = [ux, uy];
                }
            }
        }
    }
    best_dir
}

fn clip_segment_to_rings(
    a: [f64; 2],
    b: [f64; 2],
    rings: &[Vec<[f64; 2]>],
    ts: &mut Vec<f64>,
    out: &mut Vec<SheetPrimitive>,
) {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    if dx * dx + dy * dy <= 1e-12 {
        return;
    }

    ts.clear();
    ts.push(0.0_f64);
    ts.push(1.0_f64);
    for ring in rings {
        let n = ring.len();
        for i in 0..n {
            let e0 = ring[i];
            let e1 = ring[(i + 1) % n];
            let ex = e1[0] - e0[0];
            let ey = e1[1] - e0[1];
            let denom = dx * ey - dy * ex;
            if denom.abs() <= 1e-12 {
                continue;
            }
            let rx = e0[0] - a[0];
            let ry = e0[1] - a[1];
            let t = (rx * ey - ry * ex) / denom;
            let u = (rx * dy - ry * dx) / denom;
            if t > 1e-9 && t < 1.0 - 1e-9 && (-1e-9..=1.0 + 1e-9).contains(&u) {
                ts.push(t);
            }
        }
    }

    ts.sort_by(f64::total_cmp);
    ts.dedup_by(|x, y| (*x - *y).abs() <= 1e-9);

    for pair in ts.windows(2) {
        let [t0, t1] = pair else {
            continue;
        };
        if t1 - t0 <= 1e-6 {
            continue;
        }
        let tm = 0.5 * (t0 + t1);
        let mid = [a[0] + tm * dx, a[1] + tm * dy];
        if point_strictly_inside_rings_even_odd(mid, rings) {
            out.push(SheetPrimitive::Line {
                a: [a[0] + t0 * dx, a[1] + t0 * dy],
                b: [a[0] + t1 * dx, a[1] + t1 * dy],
                layer: DrawingLayer::Hatch,
            });
        }
    }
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

        // 2. Diagonal45, CrossHatch, Concrete, Brick, Insulation, Earth, Steel, and Masonry
        //    clip cleanly around window hole [62..78] x [59..71].
        for pattern in [
            HatchPattern::Diagonal45 { spacing_mm: 2.0 },
            HatchPattern::CrossHatch { spacing_mm: 2.0 },
            HatchPattern::Concrete { spacing_mm: 2.5 },
            HatchPattern::Brick { spacing_mm: 2.0 },
            HatchPattern::Insulation { spacing_mm: 2.5 },
            HatchPattern::Earth { spacing_mm: 2.5 },
            HatchPattern::Steel { spacing_mm: 2.5 },
            HatchPattern::Masonry { spacing_mm: 2.5 },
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
        for pat in [
            HatchPattern::Diagonal45 { spacing_mm: 0.0 },
            HatchPattern::Insulation { spacing_mm: -1.0 },
            HatchPattern::Earth {
                spacing_mm: f64::NAN,
            },
            HatchPattern::Steel { spacing_mm: 0.0 },
            HatchPattern::Masonry { spacing_mm: -0.5 },
        ] {
            let err = hatch_cut_loops(&[], &view, DrawingScale::scale_1_100(), [0.0, 0.0], pat);
            assert!(matches!(err, Err(DrawError::InvalidDimension(_))));
        }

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

    #[test]
    fn new_architectural_hatch_patterns_stay_strictly_inside_rings() -> Result<(), DrawError> {
        use super::hatch_sheet_rings;

        let rings = vec![vec![[10.0, 10.0], [50.0, 10.0], [50.0, 30.0], [10.0, 30.0]]];

        // Steel emits paired 45-deg lines (twice as many lines as Diagonal45 at same spacing).
        let diag = hatch_sheet_rings(&rings, HatchPattern::Diagonal45 { spacing_mm: 4.0 })?;
        let steel = hatch_sheet_rings(&rings, HatchPattern::Steel { spacing_mm: 4.0 })?;
        assert!(steel.len() >= diag.len());

        // Earth emits both +45 deg and +135 deg clusters.
        let earth = hatch_sheet_rings(&rings, HatchPattern::Earth { spacing_mm: 3.0 })?;
        let mut has_pos_slope = false;
        let mut has_neg_slope = false;
        for prim in &earth {
            if let SheetPrimitive::Line { a, b, .. } = prim {
                let slope = (b[1] - a[1]) * (b[0] - a[0]);
                if slope > 1e-6 {
                    has_pos_slope = true;
                } else if slope < -1e-6 {
                    has_neg_slope = true;
                }
            }
        }
        assert!(has_pos_slope && has_neg_slope);

        // Insulation emits alternating zigzag segments inside bounds.
        let insul = hatch_sheet_rings(&rings, HatchPattern::Insulation { spacing_mm: 3.0 })?;
        assert!(!insul.is_empty());
        for prim in &insul {
            if let SheetPrimitive::Line { a, b, .. } = prim {
                assert!(a[0] >= 10.0 - 1e-6 && a[0] <= 50.0 + 1e-6);
                assert!(b[0] >= 10.0 - 1e-6 && b[0] <= 50.0 + 1e-6);
                assert!(a[1] >= 10.0 - 1e-6 && a[1] <= 30.0 + 1e-6);
                assert!(b[1] >= 10.0 - 1e-6 && b[1] <= 30.0 + 1e-6);
            }
        }

        // Masonry emits horizontal beds and vertical perpends.
        let masonry = hatch_sheet_rings(&rings, HatchPattern::Masonry { spacing_mm: 3.0 })?;
        let has_horiz = masonry
            .iter()
            .any(|p| matches!(p, SheetPrimitive::Line { a, b, .. } if (a[1] - b[1]).abs() < 1e-6));
        let has_vert = masonry
            .iter()
            .any(|p| matches!(p, SheetPrimitive::Line { a, b, .. } if (a[0] - b[0]).abs() < 1e-6));
        assert!(has_horiz && has_vert);
        Ok(())
    }
}
