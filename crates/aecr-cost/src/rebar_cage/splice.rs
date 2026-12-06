//! Automatic BS 8666:2020 stock-length lap splice splitting for straight `Shape 00` longitudinal bars.

use crate::error::CostError;
use crate::rebar::RebarGrade;

use super::builders::{BarRunParams, add3, build_u_or_straight_bar, norm3, scale3, sub3};
use super::{DEFAULT_LAP_DIAMETER_MULTIPLIER, M_TO_MM, MM_TO_M, RebarPolyline3D};

const LAP_OFFSET_MULTIPLIER: f64 = 1.1;
const MIN_PIECE_GAP_TOL_M: f64 = 1.0e-9;
const MAX_SPLICE_PIECES: usize = 10_000;
const BOUNDS_TOL_M: f64 = 1.0e-12;
const EC2_STAGGER_FACTOR: f64 = 1.3;

pub(super) struct StraightLayerSpec<'a> {
    pub member_ref: &'a str,
    pub bar_mark: &'a str,
    pub grade: RebarGrade,
    pub diameter_mm: u16,
    pub runs: Vec<([f64; 3], [f64; 3])>,
    pub inward_dir: [f64; 3],
    pub layer_axis: [f64; 3],
    pub core_min: [f64; 3],
    pub core_max: [f64; 3],
    pub concrete_bounds_m: ([f64; 3], [f64; 3]),
    pub cover_m: f64,
    pub prefer_layer_axis: bool,
    pub parity_offset: usize,
    pub bob_outer_m: Option<f64>,
    pub outer_web_mm: f64,
    pub max_stock_length_m: Option<f64>,
}

pub(super) fn emit_straight_or_hooked_layer(
    bars: &mut Vec<RebarPolyline3D>,
    spec: StraightLayerSpec<'_>,
) -> Result<(), CostError> {
    if spec.bob_outer_m.is_some() || spec.max_stock_length_m.is_none() {
        for (start, end) in spec.runs {
            bars.push(build_u_or_straight_bar(BarRunParams {
                bar_mark: spec.bar_mark,
                grade: spec.grade,
                diameter_mm: spec.diameter_mm,
                start,
                end,
                hook_dir: spec.inward_dir,
                bob_outer_m: spec.bob_outer_m,
                outer_web_mm: spec.outer_web_mm,
            })?);
        }
        return Ok(());
    }

    let Some(max_len) = spec.max_stock_length_m else {
        return Ok(());
    };

    let needs_split = spec
        .runs
        .iter()
        .any(|&(s, e)| norm3(sub3(e, s)) > max_len + BOUNDS_TOL_M);
    if !needs_split {
        for (start, end) in spec.runs {
            bars.push(build_u_or_straight_bar(BarRunParams {
                bar_mark: spec.bar_mark,
                grade: spec.grade,
                diameter_mm: spec.diameter_mm,
                start,
                end,
                hook_dir: spec.inward_dir,
                bob_outer_m: None,
                outer_web_mm: spec.outer_web_mm,
            })?);
        }
        return Ok(());
    }

    let d_m = f64::from(spec.diameter_mm) * MM_TO_M;
    let lap_len = DEFAULT_LAP_DIAMETER_MULTIPLIER * d_m;
    let lap_offset = LAP_OFFSET_MULTIPLIER * d_m;
    let half_d = 0.5 * d_m;
    let cover_min = [
        spec.concrete_bounds_m.0[0] + spec.cover_m + half_d,
        spec.concrete_bounds_m.0[1] + spec.cover_m + half_d,
        spec.concrete_bounds_m.0[2] + spec.cover_m + half_d,
    ];
    let cover_max = [
        spec.concrete_bounds_m.1[0] - spec.cover_m - half_d,
        spec.concrete_bounds_m.1[1] - spec.cover_m - half_d,
        spec.concrete_bounds_m.1[2] - spec.cover_m - half_d,
    ];

    let offsets = choose_layer_offsets(
        spec.member_ref,
        spec.diameter_mm,
        &spec.runs,
        spec.inward_dir,
        spec.layer_axis,
        spec.core_min,
        spec.core_max,
        cover_min,
        cover_max,
        spec.prefer_layer_axis,
        d_m,
        lap_offset,
    )?;

    for (idx, (&(start, end), &lap_vec)) in spec.runs.iter().zip(&offsets).enumerate() {
        let delta = sub3(end, start);
        let total_len = norm3(delta);
        if total_len <= max_len + BOUNDS_TOL_M {
            bars.push(build_u_or_straight_bar(BarRunParams {
                bar_mark: spec.bar_mark,
                grade: spec.grade,
                diameter_mm: spec.diameter_mm,
                start,
                end,
                hook_dir: spec.inward_dir,
                bob_outer_m: None,
                outer_web_mm: spec.outer_web_mm,
            })?);
            continue;
        }

        let stagger_odd = (idx + spec.parity_offset) % 2 == 1;
        let pieces = plan_bar_pieces(
            spec.member_ref,
            spec.diameter_mm,
            total_len,
            max_len,
            lap_len,
            stagger_odd,
        )?;
        let axis = scale3(delta, 1.0 / total_len);

        let mut cursor = 0.0_f64;
        let mut prev_even_end = -1.0_f64;
        for (piece_idx, &piece_len) in pieces.iter().enumerate() {
            let is_last = piece_idx + 1 == pieces.len();
            let s_start = cursor;
            let s_end = if is_last {
                total_len
            } else {
                s_start + piece_len
            };

            let piece_offset = if piece_idx % 2 == 1 {
                lap_vec
            } else if piece_idx >= 2 && s_start < prev_even_end + MIN_PIECE_GAP_TOL_M {
                choose_non_clashing_even_offset(
                    start,
                    end,
                    lap_vec,
                    spec.inward_dir,
                    lap_offset,
                    spec.core_min,
                    spec.core_max,
                    cover_min,
                    cover_max,
                )
            } else {
                [0.0, 0.0, 0.0]
            };

            if piece_idx % 2 == 0 {
                prev_even_end = s_end;
            }

            let p_start = add3(add3(start, scale3(axis, s_start)), piece_offset);
            let p_end = if is_last {
                add3(end, piece_offset)
            } else {
                add3(add3(start, scale3(axis, s_end)), piece_offset)
            };
            let cut_mm = norm3(sub3(p_end, p_start)) * M_TO_MM;

            bars.push(build_u_or_straight_bar(BarRunParams {
                bar_mark: spec.bar_mark,
                grade: spec.grade,
                diameter_mm: spec.diameter_mm,
                start: p_start,
                end: p_end,
                hook_dir: spec.inward_dir,
                bob_outer_m: None,
                outer_web_mm: cut_mm,
            })?);

            cursor = s_end - lap_len;
        }
    }
    Ok(())
}

fn plan_bar_pieces(
    member_ref: &str,
    diameter_mm: u16,
    total_len: f64,
    max_len: f64,
    lap_len: f64,
    stagger_odd: bool,
) -> Result<Vec<f64>, CostError> {
    if !max_len.is_finite() || max_len <= lap_len + MIN_PIECE_GAP_TOL_M {
        return Err(CostError::InvalidGeometry {
            element_id: member_ref.to_owned(),
            reason: format!(
                "max_stock_length_m ({max_len:.4} m) must exceed 40d lap length ({lap_len:.4} m) for H{diameter_mm}"
            ),
        });
    }

    let even_pieces = split_greedy(total_len, max_len, lap_len, member_ref, diameter_mm)?;
    if !stagger_odd {
        return Ok(even_pieces);
    }

    let mut rev_pieces = even_pieces.clone();
    rev_pieces.reverse();
    let step = max_len - lap_len;
    let min_sep_rev = min_splice_center_separation(&even_pieces, &rev_pieces, lap_len);
    let target_sep = (EC2_STAGGER_FACTOR * lap_len).min(0.45 * step);
    if min_sep_rev >= target_sep - MIN_PIECE_GAP_TOL_M {
        return Ok(rev_pieces);
    }

    let p0 = (0.5 * step + lap_len).min(max_len);
    let rem_clear = total_len - (p0 - lap_len);
    let mut shifted = Vec::new();
    shifted.push(p0);
    if rem_clear <= max_len + BOUNDS_TOL_M {
        shifted.push(rem_clear.clamp(lap_len, max_len));
    } else {
        let tail_pieces = split_greedy(rem_clear, max_len, lap_len, member_ref, diameter_mm)?;
        shifted.extend(tail_pieces);
    }

    let all_valid = shifted
        .iter()
        .all(|&len| len > lap_len - MIN_PIECE_GAP_TOL_M && len <= max_len + BOUNDS_TOL_M);
    if all_valid {
        let min_sep_shifted = min_splice_center_separation(&even_pieces, &shifted, lap_len);
        if min_sep_shifted > min_sep_rev + MIN_PIECE_GAP_TOL_M {
            return Ok(shifted);
        }
    }

    Ok(rev_pieces)
}

fn split_greedy(
    span_len: f64,
    max_len: f64,
    lap_len: f64,
    member_ref: &str,
    diameter_mm: u16,
) -> Result<Vec<f64>, CostError> {
    let step = max_len - lap_len;
    let raw_n = (((span_len - lap_len) / step) - BOUNDS_TOL_M)
        .ceil()
        .max(2.0);
    if !raw_n.is_finite() || raw_n > MAX_SPLICE_PIECES as f64 {
        return Err(CostError::InvalidGeometry {
            element_id: member_ref.to_owned(),
            reason: format!(
                "computed lap splice piece count {raw_n} for H{diameter_mm} exceeds limit {MAX_SPLICE_PIECES}"
            ),
        });
    }
    let mut n = raw_n as usize;
    let mut rem = span_len - ((n - 1) as f64) * step;
    if rem > max_len + BOUNDS_TOL_M {
        n += 1;
        rem = span_len - ((n - 1) as f64) * step;
    }
    if n > MAX_SPLICE_PIECES {
        return Err(CostError::InvalidGeometry {
            element_id: member_ref.to_owned(),
            reason: format!(
                "computed lap splice piece count {n} for H{diameter_mm} exceeds limit {MAX_SPLICE_PIECES}"
            ),
        });
    }
    let mut pieces = vec![max_len; n - 1];
    pieces.push(rem.clamp(lap_len, max_len));
    Ok(pieces)
}

fn splice_centers(lengths: &[f64], lap_len: f64) -> Vec<f64> {
    let mut centers = Vec::with_capacity(lengths.len().saturating_sub(1));
    let mut cursor = 0.0_f64;
    for (idx, &len) in lengths.iter().enumerate() {
        let end = cursor + len;
        if idx + 1 < lengths.len() {
            centers.push(end - 0.5 * lap_len);
            cursor = end - lap_len;
        }
    }
    centers
}

fn min_splice_center_separation(a: &[f64], b: &[f64], lap_len: f64) -> f64 {
    let ca = splice_centers(a, lap_len);
    let cb = splice_centers(b, lap_len);
    let mut min_dist = f64::INFINITY;
    for &x in &ca {
        for &y in &cb {
            min_dist = min_dist.min((x - y).abs());
        }
    }
    min_dist
}

#[allow(clippy::too_many_arguments)]
fn choose_layer_offsets(
    member_ref: &str,
    diameter_mm: u16,
    runs: &[([f64; 3], [f64; 3])],
    inward_dir: [f64; 3],
    layer_axis: [f64; 3],
    core_min: [f64; 3],
    core_max: [f64; 3],
    cover_min: [f64; 3],
    cover_max: [f64; 3],
    prefer_layer_axis: bool,
    d_m: f64,
    lap_offset: f64,
) -> Result<Vec<[f64; 3]>, CostError> {
    if prefer_layer_axis {
        if let Some(offs) =
            try_layer_axis_offsets(runs, layer_axis, core_min, core_max, lap_offset, 1.05 * d_m)
        {
            return Ok(offs);
        }
        if let Some(offs) = try_inward_offsets(runs, inward_dir, core_min, core_max, lap_offset) {
            return Ok(offs);
        }
        if let Some(offs) =
            try_layer_axis_offsets(runs, layer_axis, core_min, core_max, lap_offset, d_m)
        {
            return Ok(offs);
        }
        if let Some(offs) = try_layer_axis_offsets(
            runs,
            layer_axis,
            cover_min,
            cover_max,
            lap_offset,
            1.05 * d_m,
        ) {
            return Ok(offs);
        }
    } else {
        if let Some(offs) = try_inward_offsets(runs, inward_dir, core_min, core_max, lap_offset) {
            return Ok(offs);
        }
        if let Some(offs) =
            try_layer_axis_offsets(runs, layer_axis, core_min, core_max, lap_offset, 1.05 * d_m)
        {
            return Ok(offs);
        }
        let safe_cover_min = [
            cover_min[0].max(core_min[0].min(cover_max[0])),
            cover_min[1].max(core_min[1].min(cover_max[1])),
            cover_min[2].max(core_min[2].min(cover_max[2])),
        ];
        let safe_cover_max = [
            cover_max[0].min(core_max[0].max(cover_min[0])),
            cover_max[1].min(core_max[1].max(cover_min[1])),
            cover_max[2].min(core_max[2].max(cover_min[2])),
        ];
        if let Some(offs) =
            try_inward_offsets(runs, inward_dir, safe_cover_min, safe_cover_max, lap_offset)
        {
            return Ok(offs);
        }
    }

    Err(CostError::InvalidGeometry {
        element_id: member_ref.to_owned(),
        reason: format!(
            "section cannot accommodate {lap_offset:.4} m lateral lap offset for H{diameter_mm} within cover bounds"
        ),
    })
}

fn try_layer_axis_offsets(
    runs: &[([f64; 3], [f64; 3])],
    layer_axis: [f64; 3],
    box_min: [f64; 3],
    box_max: [f64; 3],
    lap_offset: f64,
    min_neighbor_gap: f64,
) -> Option<Vec<[f64; 3]>> {
    let mut base_coords = Vec::with_capacity(runs.len());
    let mut shifted_coords = Vec::with_capacity(runs.len());
    let mut offsets = Vec::with_capacity(runs.len());

    let c_min = dot3(box_min, layer_axis);
    let c_max = dot3(box_max, layer_axis);

    for &(start, end) in runs {
        let base_c = dot3(start, layer_axis);
        base_coords.push(base_c);

        let pos_off = scale3(layer_axis, lap_offset);
        let neg_off = scale3(layer_axis, -lap_offset);
        let pos_c = base_c + lap_offset;
        let neg_c = base_c - lap_offset;

        let chosen = if pos_c <= c_max + BOUNDS_TOL_M
            && point_in_box(add3(start, pos_off), box_min, box_max)
            && point_in_box(add3(end, pos_off), box_min, box_max)
        {
            shifted_coords.push(pos_c);
            pos_off
        } else if neg_c >= c_min - BOUNDS_TOL_M
            && point_in_box(add3(start, neg_off), box_min, box_max)
            && point_in_box(add3(end, neg_off), box_min, box_max)
        {
            shifted_coords.push(neg_c);
            neg_off
        } else {
            return None;
        };
        offsets.push(chosen);
    }

    for (i, &sh_i) in shifted_coords.iter().enumerate() {
        for (j, (&base_j, &sh_j)) in base_coords.iter().zip(&shifted_coords).enumerate() {
            if i == j {
                continue;
            }
            if (sh_i - base_j).abs() + BOUNDS_TOL_M < min_neighbor_gap
                || (sh_i - sh_j).abs() + BOUNDS_TOL_M < min_neighbor_gap
            {
                return None;
            }
        }
    }

    Some(offsets)
}

fn try_inward_offsets(
    runs: &[([f64; 3], [f64; 3])],
    inward_dir: [f64; 3],
    box_min: [f64; 3],
    box_max: [f64; 3],
    lap_offset: f64,
) -> Option<Vec<[f64; 3]>> {
    let off = scale3(inward_dir, lap_offset);
    for &(start, end) in runs {
        if !point_in_box(add3(start, off), box_min, box_max)
            || !point_in_box(add3(end, off), box_min, box_max)
        {
            return None;
        }
    }
    Some(vec![off; runs.len()])
}

#[allow(clippy::too_many_arguments)]
fn choose_non_clashing_even_offset(
    start: [f64; 3],
    end: [f64; 3],
    lap_vec: [f64; 3],
    inward_dir: [f64; 3],
    lap_offset: f64,
    core_min: [f64; 3],
    core_max: [f64; 3],
    cover_min: [f64; 3],
    cover_max: [f64; 3],
) -> [f64; 3] {
    let candidates = [
        scale3(lap_vec, -1.0),
        scale3(inward_dir, lap_offset),
        scale3(inward_dir, -lap_offset),
    ];
    for cand in candidates {
        if norm3(sub3(cand, lap_vec)) >= 0.9 * lap_offset
            && point_in_box(add3(start, cand), core_min, core_max)
            && point_in_box(add3(end, cand), core_min, core_max)
        {
            return cand;
        }
    }
    for cand in candidates {
        if norm3(sub3(cand, lap_vec)) >= 0.9 * lap_offset
            && point_in_box(add3(start, cand), cover_min, cover_max)
            && point_in_box(add3(end, cand), cover_min, cover_max)
        {
            return cand;
        }
    }
    [0.0, 0.0, 0.0]
}

#[inline]
fn point_in_box(pt: [f64; 3], min_b: [f64; 3], max_b: [f64; 3]) -> bool {
    (0..3).all(|axis| {
        pt[axis] >= min_b[axis] - BOUNDS_TOL_M && pt[axis] <= max_b[axis] + BOUNDS_TOL_M
    })
}

#[inline]
const fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
