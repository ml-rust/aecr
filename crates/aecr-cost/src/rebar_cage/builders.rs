use std::f64::consts::{FRAC_1_SQRT_2, FRAC_PI_2, FRAC_PI_4, PI, SQRT_2};

use crate::error::CostError;
use crate::rebar::{Bs8666ShapeCode, RebarGrade, ensure_positive_dim, validate_diameter_mm};

use super::splice::{StraightLayerSpec, emit_straight_or_hooked_layer};
use super::{
    M_TO_MM, MM_TO_M, RebarCage3D, RebarMemberKind, RebarPolyline3D, RebarSpec,
    centerline_bend_radius_mm, mandrel_diameter_mm, polyline_length_m, rebar_mass_kg,
};

const BEND_SEGMENTS_90: usize = 8;
const BEND_SEGMENTS_135: usize = 12;
const DEDUP_TOL_M: f64 = 1.0e-11;
const MIN_STRAIGHT_TOL_M: f64 = 1.0e-9;

pub(super) struct BarRunParams<'a> {
    pub bar_mark: &'a str,
    pub grade: RebarGrade,
    pub diameter_mm: u16,
    pub start: [f64; 3],
    pub end: [f64; 3],
    pub hook_dir: [f64; 3],
    pub bob_outer_m: Option<f64>,
    pub outer_web_mm: f64,
}

struct ClosedLinkPlane {
    width_u: f64,
    depth_v: f64,
    member_len_s: f64,
    cover: f64,
    link_dia_mm: u16,
    grade: RebarGrade,
    bar_mark: String,
    swap_beam_axes: bool,
}

pub(super) fn build_beam(spec: &RebarSpec) -> Result<RebarCage3D, CostError> {
    let member_ref = validate_common(spec, RebarMemberKind::Beam)?;
    if spec.top_bar_count == 0 || spec.bottom_bar_count == 0 {
        return Err(CostError::InvalidGeometry {
            element_id: member_ref.to_owned(),
            reason: "beam top_bar_count and bottom_bar_count must both be > 0".to_owned(),
        });
    }

    validate_diameter_mm(spec.top_bar_dia_mm)?;
    validate_diameter_mm(spec.bottom_bar_dia_mm)?;
    if spec.side_bar_count > 0 {
        validate_diameter_mm(spec.side_bar_dia_mm)?;
    }
    validate_diameter_mm(spec.link_dia_mm)?;

    let c = spec.cover_m;
    let d_top = f64::from(spec.top_bar_dia_mm) * MM_TO_M;
    let d_bot = f64::from(spec.bottom_bar_dia_mm) * MM_TO_M;
    let d_link = f64::from(spec.link_dia_mm) * MM_TO_M;
    let r_link = centerline_bend_radius_mm(spec.link_dia_mm)? * MM_TO_M;

    ensure_link_fits(
        member_ref,
        spec.width_m,
        spec.depth_m,
        spec.length_m,
        c,
        d_link,
        r_link,
    )?;

    let core_y = spec.width_m - 2.0 * (c + d_link);
    let core_z = spec.depth_m - 2.0 * (c + d_link);
    ensure_positive_dim(member_ref, "core_width_m", core_y - d_top.max(d_bot))?;
    ensure_positive_dim(member_ref, "core_depth_m", core_z - d_top - d_bot)?;

    let z_bot = c + d_link + 0.5 * d_bot;
    let z_top = spec.depth_m - c - d_link - 0.5 * d_top;

    let default_end_zone = (2.0 * spec.depth_m).max(spec.link_spacing_mid_m);
    let link_xs = compute_link_stations(
        member_ref,
        c + 0.5 * d_link,
        spec.length_m - c - 0.5 * d_link,
        spec.length_m,
        default_end_zone,
        spec,
    )?;

    let mut bars = Vec::with_capacity(
        spec.top_bar_count as usize
            + spec.bottom_bar_count as usize
            + spec.side_bar_count as usize
            + link_xs.len(),
    );

    let outer_span_mm = (spec.length_m - 2.0 * c) * M_TO_MM;
    let concrete_bounds_m = ([0.0, 0.0, 0.0], [spec.length_m, spec.width_m, spec.depth_m]);

    // Top longitudinal bars (mark "01").
    let top_bob = if spec.end_hooks {
        Some(compute_hook_bob(
            member_ref,
            "top",
            spec.top_bar_dia_mm,
            core_z,
            spec.length_m - 2.0 * c,
        )?)
    } else {
        None
    };
    let y_top_min = c + d_link + 0.5 * d_top;
    let y_top_max = spec.width_m - c - d_link - 0.5 * d_top;
    let x_top_min = c + 0.5 * d_top;
    let x_top_max = spec.length_m - c - 0.5 * d_top;
    let top_runs: Vec<_> = distribute_positions(y_top_min, y_top_max, spec.top_bar_count)
        .into_iter()
        .map(|y| ([x_top_min, y, z_top], [x_top_max, y, z_top]))
        .collect();
    emit_straight_or_hooked_layer(
        &mut bars,
        StraightLayerSpec {
            member_ref,
            bar_mark: "01",
            grade: spec.grade,
            diameter_mm: spec.top_bar_dia_mm,
            runs: top_runs,
            inward_dir: [0.0, 0.0, -1.0],
            layer_axis: [0.0, 1.0, 0.0],
            core_min: [
                x_top_min,
                y_top_min,
                z_bot + 0.5 * d_bot + 0.5 * d_top + 0.05 * d_top,
            ],
            core_max: [x_top_max, y_top_max, z_top],
            concrete_bounds_m,
            cover_m: c,
            prefer_layer_axis: true,
            parity_offset: 0,
            bob_outer_m: top_bob,
            outer_web_mm: outer_span_mm,
            max_stock_length_m: spec.max_stock_length_m,
        },
    )?;

    // Bottom longitudinal bars (mark "02").
    let bot_bob = if spec.end_hooks {
        Some(compute_hook_bob(
            member_ref,
            "bottom",
            spec.bottom_bar_dia_mm,
            core_z,
            spec.length_m - 2.0 * c,
        )?)
    } else {
        None
    };
    let y_bot_min = c + d_link + 0.5 * d_bot;
    let y_bot_max = spec.width_m - c - d_link - 0.5 * d_bot;
    let x_bot_min = c + 0.5 * d_bot;
    let x_bot_max = spec.length_m - c - 0.5 * d_bot;
    let bot_runs: Vec<_> = distribute_positions(y_bot_min, y_bot_max, spec.bottom_bar_count)
        .into_iter()
        .map(|y| ([x_bot_min, y, z_bot], [x_bot_max, y, z_bot]))
        .collect();
    emit_straight_or_hooked_layer(
        &mut bars,
        StraightLayerSpec {
            member_ref,
            bar_mark: "02",
            grade: spec.grade,
            diameter_mm: spec.bottom_bar_dia_mm,
            runs: bot_runs,
            inward_dir: [0.0, 0.0, 1.0],
            layer_axis: [0.0, 1.0, 0.0],
            core_min: [x_bot_min, y_bot_min, z_bot],
            core_max: [
                x_bot_max,
                y_bot_max,
                z_top - 0.5 * d_top - 0.5 * d_bot - 0.05 * d_bot,
            ],
            concrete_bounds_m,
            cover_m: c,
            prefer_layer_axis: true,
            parity_offset: 0,
            bob_outer_m: bot_bob,
            outer_web_mm: outer_span_mm,
            max_stock_length_m: spec.max_stock_length_m,
        },
    )?;

    // Optional side-face longitudinal skin bars (mark "03").
    let link_mark = if spec.side_bar_count > 0 {
        let d_side = f64::from(spec.side_bar_dia_mm) * MM_TO_M;
        ensure_positive_dim(member_ref, "core_width_side_m", core_y - 2.0 * d_side)?;
        let z_lo = z_bot + 0.5 * d_bot + 0.5 * d_side;
        let z_hi = z_top - 0.5 * d_top - 0.5 * d_side;
        ensure_positive_dim(member_ref, "side_bar_vertical_clearance_m", z_hi - z_lo)?;

        let side_bob = if spec.end_hooks {
            Some(compute_hook_bob(
                member_ref,
                "side",
                spec.side_bar_dia_mm,
                core_y,
                spec.length_m - 2.0 * c,
            )?)
        } else {
            None
        };
        let x_s_min = c + 0.5 * d_side;
        let x_s_max = spec.length_m - c - 0.5 * d_side;
        let y_left = c + d_link + 0.5 * d_side;
        let y_right = spec.width_m - c - d_link - 0.5 * d_side;
        let y_mid = 0.5 * (y_left + y_right);

        let left_count = spec.side_bar_count.div_ceil(2);
        let right_count = spec.side_bar_count / 2;

        let left_runs: Vec<_> = distribute_interior(z_lo, z_hi, left_count)
            .into_iter()
            .map(|z| ([x_s_min, y_left, z], [x_s_max, y_left, z]))
            .collect();
        emit_straight_or_hooked_layer(
            &mut bars,
            StraightLayerSpec {
                member_ref,
                bar_mark: "03",
                grade: spec.grade,
                diameter_mm: spec.side_bar_dia_mm,
                runs: left_runs,
                inward_dir: [0.0, 1.0, 0.0],
                layer_axis: [0.0, 0.0, 1.0],
                core_min: [x_s_min, y_left, z_lo],
                core_max: [x_s_max, y_mid - 0.5 * d_side - 0.025 * d_side, z_hi],
                concrete_bounds_m,
                cover_m: c,
                prefer_layer_axis: false,
                parity_offset: 0,
                bob_outer_m: side_bob,
                outer_web_mm: outer_span_mm,
                max_stock_length_m: spec.max_stock_length_m,
            },
        )?;

        let right_runs: Vec<_> = distribute_interior(z_lo, z_hi, right_count)
            .into_iter()
            .map(|z| ([x_s_min, y_right, z], [x_s_max, y_right, z]))
            .collect();
        emit_straight_or_hooked_layer(
            &mut bars,
            StraightLayerSpec {
                member_ref,
                bar_mark: "03",
                grade: spec.grade,
                diameter_mm: spec.side_bar_dia_mm,
                runs: right_runs,
                inward_dir: [0.0, -1.0, 0.0],
                layer_axis: [0.0, 0.0, 1.0],
                core_min: [x_s_min, y_mid + 0.5 * d_side + 0.025 * d_side, z_lo],
                core_max: [x_s_max, y_right, z_hi],
                concrete_bounds_m,
                cover_m: c,
                prefer_layer_axis: false,
                parity_offset: left_count as usize,
                bob_outer_m: side_bob,
                outer_web_mm: outer_span_mm,
                max_stock_length_m: spec.max_stock_length_m,
            },
        )?;
        "04"
    } else {
        "03"
    };

    // Closed rectangular stirrups with 135-degree seismic hooks (Shape51).
    let plane = ClosedLinkPlane {
        width_u: spec.width_m,
        depth_v: spec.depth_m,
        member_len_s: spec.length_m,
        cover: c,
        link_dia_mm: spec.link_dia_mm,
        grade: spec.grade,
        bar_mark: link_mark.to_owned(),
        swap_beam_axes: true,
    };
    for s in link_xs {
        bars.push(build_closed_link(&plane, s)?);
    }

    Ok(RebarCage3D {
        kind: RebarMemberKind::Beam,
        member_ref: member_ref.to_owned(),
        width_m: spec.width_m,
        depth_m: spec.depth_m,
        length_m: spec.length_m,
        cover_m: c,
        grade: spec.grade,
        concrete_bounds_m: ([0.0, 0.0, 0.0], [spec.length_m, spec.width_m, spec.depth_m]),
        bars,
    })
}

pub(super) fn build_column(spec: &RebarSpec) -> Result<RebarCage3D, CostError> {
    let member_ref = validate_common(spec, RebarMemberKind::Column)?;
    if spec.top_bar_count < 2 || spec.bottom_bar_count < 2 {
        return Err(CostError::InvalidGeometry {
            element_id: member_ref.to_owned(),
            reason: format!(
                "column requires top_bar_count >= 2 and bottom_bar_count >= 2 (got {}, {})",
                spec.top_bar_count, spec.bottom_bar_count
            ),
        });
    }

    validate_diameter_mm(spec.top_bar_dia_mm)?;
    validate_diameter_mm(spec.bottom_bar_dia_mm)?;
    if spec.side_bar_count > 0 {
        validate_diameter_mm(spec.side_bar_dia_mm)?;
    }
    validate_diameter_mm(spec.link_dia_mm)?;

    let c = spec.cover_m;
    let d_top = f64::from(spec.top_bar_dia_mm) * MM_TO_M;
    let d_bot = f64::from(spec.bottom_bar_dia_mm) * MM_TO_M;
    let d_link = f64::from(spec.link_dia_mm) * MM_TO_M;
    let r_link = centerline_bend_radius_mm(spec.link_dia_mm)? * MM_TO_M;

    ensure_link_fits(
        member_ref,
        spec.width_m,
        spec.depth_m,
        spec.length_m,
        c,
        d_link,
        r_link,
    )?;

    let core_x = spec.width_m - 2.0 * (c + d_link);
    let core_y = spec.depth_m - 2.0 * (c + d_link);
    ensure_positive_dim(member_ref, "core_width_m", core_x - d_top.max(d_bot))?;
    ensure_positive_dim(member_ref, "core_depth_m", core_y - d_top - d_bot)?;

    let default_end_zone = spec
        .width_m
        .max(spec.depth_m)
        .max(spec.length_m / 6.0)
        .max(spec.link_spacing_mid_m);
    let link_zs = compute_link_stations(
        member_ref,
        c + 0.5 * d_link,
        spec.length_m - c - 0.5 * d_link,
        spec.length_m,
        default_end_zone,
        spec,
    )?;

    let mut bars = Vec::with_capacity(
        spec.top_bar_count as usize
            + spec.bottom_bar_count as usize
            + spec.side_bar_count as usize
            + link_zs.len(),
    );

    let outer_height_mm = (spec.length_m - 2.0 * c) * M_TO_MM;
    let concrete_bounds_m = ([0.0, 0.0, 0.0], [spec.width_m, spec.depth_m, spec.length_m]);

    let top_bob = if spec.end_hooks {
        Some(compute_hook_bob(
            member_ref,
            "top-face",
            spec.top_bar_dia_mm,
            core_y,
            spec.length_m - 2.0 * c,
        )?)
    } else {
        None
    };
    let bot_bob = if spec.end_hooks {
        Some(compute_hook_bob(
            member_ref,
            "bottom-face",
            spec.bottom_bar_dia_mm,
            core_y,
            spec.length_m - 2.0 * c,
        )?)
    } else {
        None
    };

    let same_tb = spec.top_bar_dia_mm == spec.bottom_bar_dia_mm && top_bob == bot_bob;
    let top_mark = "01";
    let bot_mark = if same_tb { "01" } else { "02" };
    let mut next_mark_num: u8 = if same_tb { 2 } else { 3 };

    // +Y face longitudinal bars (including top corners).
    let y_top = spec.depth_m - c - d_link - 0.5 * d_top;
    let y_bot = c + d_link + 0.5 * d_bot;
    let y_mid_hi = 0.5 * (y_bot + y_top) + 0.5 * d_top + 0.025 * d_top;
    let y_mid_lo = 0.5 * (y_bot + y_top) - 0.5 * d_bot - 0.025 * d_bot;
    let x_top_min = c + d_link + 0.5 * d_top;
    let x_top_max = spec.width_m - c - d_link - 0.5 * d_top;
    let z_top_min = c + 0.5 * d_top;
    let z_top_max = spec.length_m - c - 0.5 * d_top;
    let top_runs: Vec<_> = distribute_positions(x_top_min, x_top_max, spec.top_bar_count)
        .into_iter()
        .map(|x| ([x, y_top, z_top_min], [x, y_top, z_top_max]))
        .collect();
    emit_straight_or_hooked_layer(
        &mut bars,
        StraightLayerSpec {
            member_ref,
            bar_mark: top_mark,
            grade: spec.grade,
            diameter_mm: spec.top_bar_dia_mm,
            runs: top_runs,
            inward_dir: [0.0, -1.0, 0.0],
            layer_axis: [1.0, 0.0, 0.0],
            core_min: [x_top_min, y_mid_hi, z_top_min],
            core_max: [x_top_max, y_top, z_top_max],
            concrete_bounds_m,
            cover_m: c,
            prefer_layer_axis: false,
            parity_offset: 0,
            bob_outer_m: top_bob,
            outer_web_mm: outer_height_mm,
            max_stock_length_m: spec.max_stock_length_m,
        },
    )?;

    // -Y face longitudinal bars (including bottom corners).
    let x_bot_min = c + d_link + 0.5 * d_bot;
    let x_bot_max = spec.width_m - c - d_link - 0.5 * d_bot;
    let z_bot_min = c + 0.5 * d_bot;
    let z_bot_max = spec.length_m - c - 0.5 * d_bot;
    let bot_runs: Vec<_> = distribute_positions(x_bot_min, x_bot_max, spec.bottom_bar_count)
        .into_iter()
        .map(|x| ([x, y_bot, z_bot_min], [x, y_bot, z_bot_max]))
        .collect();
    emit_straight_or_hooked_layer(
        &mut bars,
        StraightLayerSpec {
            member_ref,
            bar_mark: bot_mark,
            grade: spec.grade,
            diameter_mm: spec.bottom_bar_dia_mm,
            runs: bot_runs,
            inward_dir: [0.0, 1.0, 0.0],
            layer_axis: [1.0, 0.0, 0.0],
            core_min: [x_bot_min, y_bot, z_bot_min],
            core_max: [x_bot_max, y_mid_lo, z_bot_max],
            concrete_bounds_m,
            cover_m: c,
            prefer_layer_axis: false,
            parity_offset: 1,
            bob_outer_m: bot_bob,
            outer_web_mm: outer_height_mm,
            max_stock_length_m: spec.max_stock_length_m,
        },
    )?;

    // Optional intermediate side-face (-X/+X) bars strictly between corners.
    if spec.side_bar_count > 0 {
        let d_side = f64::from(spec.side_bar_dia_mm) * MM_TO_M;
        ensure_positive_dim(member_ref, "core_width_side_m", core_x - 2.0 * d_side)?;
        let y_lo = y_bot + 0.5 * d_bot + 0.5 * d_side;
        let y_hi = y_top - 0.5 * d_top - 0.5 * d_side;
        ensure_positive_dim(member_ref, "column_side_bar_clearance_m", y_hi - y_lo)?;

        let side_bob = if spec.end_hooks {
            Some(compute_hook_bob(
                member_ref,
                "side-face",
                spec.side_bar_dia_mm,
                core_x,
                spec.length_m - 2.0 * c,
            )?)
        } else {
            None
        };
        let same_side =
            same_tb && spec.side_bar_dia_mm == spec.top_bar_dia_mm && side_bob == top_bob;
        let side_mark_owned;
        let side_mark = if same_side {
            "01"
        } else {
            side_mark_owned = format!("{next_mark_num:02}");
            next_mark_num += 1;
            &side_mark_owned
        };

        let x_left = c + d_link + 0.5 * d_side;
        let x_right = spec.width_m - c - d_link - 0.5 * d_side;
        let x_mid = 0.5 * (x_left + x_right);
        let z_s_min = c + 0.5 * d_side;
        let z_s_max = spec.length_m - c - 0.5 * d_side;

        let left_count = spec.side_bar_count.div_ceil(2);
        let right_count = spec.side_bar_count / 2;

        let left_runs: Vec<_> = distribute_interior(y_lo, y_hi, left_count)
            .into_iter()
            .map(|y| ([x_left, y, z_s_min], [x_left, y, z_s_max]))
            .collect();
        emit_straight_or_hooked_layer(
            &mut bars,
            StraightLayerSpec {
                member_ref,
                bar_mark: side_mark,
                grade: spec.grade,
                diameter_mm: spec.side_bar_dia_mm,
                runs: left_runs,
                inward_dir: [1.0, 0.0, 0.0],
                layer_axis: [0.0, 1.0, 0.0],
                core_min: [x_left, y_lo, z_s_min],
                core_max: [x_mid - 0.5 * d_side - 0.025 * d_side, y_hi, z_s_max],
                concrete_bounds_m,
                cover_m: c,
                prefer_layer_axis: false,
                parity_offset: 0,
                bob_outer_m: side_bob,
                outer_web_mm: outer_height_mm,
                max_stock_length_m: spec.max_stock_length_m,
            },
        )?;

        let right_runs: Vec<_> = distribute_interior(y_lo, y_hi, right_count)
            .into_iter()
            .map(|y| ([x_right, y, z_s_min], [x_right, y, z_s_max]))
            .collect();
        emit_straight_or_hooked_layer(
            &mut bars,
            StraightLayerSpec {
                member_ref,
                bar_mark: side_mark,
                grade: spec.grade,
                diameter_mm: spec.side_bar_dia_mm,
                runs: right_runs,
                inward_dir: [-1.0, 0.0, 0.0],
                layer_axis: [0.0, 1.0, 0.0],
                core_min: [x_mid + 0.5 * d_side + 0.025 * d_side, y_lo, z_s_min],
                core_max: [x_right, y_hi, z_s_max],
                concrete_bounds_m,
                cover_m: c,
                prefer_layer_axis: false,
                parity_offset: left_count as usize,
                bob_outer_m: side_bob,
                outer_web_mm: outer_height_mm,
                max_stock_length_m: spec.max_stock_length_m,
            },
        )?;
    }

    let link_mark = format!("{next_mark_num:02}");
    let plane = ClosedLinkPlane {
        width_u: spec.width_m,
        depth_v: spec.depth_m,
        member_len_s: spec.length_m,
        cover: c,
        link_dia_mm: spec.link_dia_mm,
        grade: spec.grade,
        bar_mark: link_mark,
        swap_beam_axes: false,
    };
    for s in link_zs {
        bars.push(build_closed_link(&plane, s)?);
    }

    Ok(RebarCage3D {
        kind: RebarMemberKind::Column,
        member_ref: member_ref.to_owned(),
        width_m: spec.width_m,
        depth_m: spec.depth_m,
        length_m: spec.length_m,
        cover_m: c,
        grade: spec.grade,
        concrete_bounds_m: ([0.0, 0.0, 0.0], [spec.width_m, spec.depth_m, spec.length_m]),
        bars,
    })
}

pub(super) fn build_pad_footing(spec: &RebarSpec) -> Result<RebarCage3D, CostError> {
    let member_ref = validate_common(spec, RebarMemberKind::PadFooting)?;
    if spec.bottom_bar_count == 0 {
        return Err(CostError::InvalidGeometry {
            element_id: member_ref.to_owned(),
            reason: "pad footing bottom_bar_count must be > 0".to_owned(),
        });
    }

    validate_diameter_mm(spec.bottom_bar_dia_mm)?;
    let (y_count, y_dia_mm) = if spec.side_bar_count > 0 {
        validate_diameter_mm(spec.side_bar_dia_mm)?;
        (spec.side_bar_count, spec.side_bar_dia_mm)
    } else {
        (spec.bottom_bar_count, spec.bottom_bar_dia_mm)
    };
    if spec.top_bar_count > 0 {
        validate_diameter_mm(spec.top_bar_dia_mm)?;
    }

    let c = spec.cover_m;
    let d_x = f64::from(spec.bottom_bar_dia_mm) * MM_TO_M;
    let d_y = f64::from(y_dia_mm) * MM_TO_M;
    let d_top = f64::from(spec.top_bar_dia_mm) * MM_TO_M;

    let core_x = spec.width_m - 2.0 * c;
    let core_y = spec.length_m - 2.0 * c;
    let core_z = spec.depth_m - 2.0 * c;

    ensure_positive_dim(member_ref, "footing_core_x_m", core_x - 2.0 * d_x - d_y)?;
    ensure_positive_dim(member_ref, "footing_core_y_m", core_y - 2.0 * d_y - d_x)?;
    if spec.top_bar_count > 0 {
        ensure_positive_dim(
            member_ref,
            "footing_core_z_m",
            core_z - d_x - d_y - 2.0 * d_top,
        )?;
    } else {
        ensure_positive_dim(member_ref, "footing_core_z_m", core_z - d_x - d_y)?;
    }

    let mut bars = Vec::with_capacity(
        spec.bottom_bar_count as usize + y_count as usize + 2 * spec.top_bar_count as usize,
    );

    let bot_avail_z = if spec.top_bar_count > 0 {
        core_z - 2.0 * d_top
    } else {
        core_z
    };
    let concrete_bounds_m = ([0.0, 0.0, 0.0], [spec.width_m, spec.length_m, spec.depth_m]);

    // Bottom X-direction bars (mark "01").
    let z_bot_x = c + 0.5 * d_x;
    let x_min = c + 0.5 * d_x;
    let x_max = spec.width_m - c - 0.5 * d_x;
    let y_dist_min = c + d_y + 0.5 * d_x;
    let y_dist_max = spec.length_m - c - d_y - 0.5 * d_x;
    let bob_bot_x = if spec.end_hooks {
        Some(compute_hook_bob(
            member_ref,
            "footing-bottom-x",
            spec.bottom_bar_dia_mm,
            bot_avail_z,
            core_x,
        )?)
    } else {
        None
    };
    let outer_x_mm = core_x * M_TO_MM;
    let bot_x_runs: Vec<_> = distribute_positions(y_dist_min, y_dist_max, spec.bottom_bar_count)
        .into_iter()
        .map(|y| ([x_min, y, z_bot_x], [x_max, y, z_bot_x]))
        .collect();
    emit_straight_or_hooked_layer(
        &mut bars,
        StraightLayerSpec {
            member_ref,
            bar_mark: "01",
            grade: spec.grade,
            diameter_mm: spec.bottom_bar_dia_mm,
            runs: bot_x_runs,
            inward_dir: [0.0, 0.0, 1.0],
            layer_axis: [0.0, 1.0, 0.0],
            core_min: [x_min, y_dist_min, z_bot_x],
            core_max: [x_max, y_dist_max, z_bot_x],
            concrete_bounds_m,
            cover_m: c,
            prefer_layer_axis: true,
            parity_offset: 0,
            bob_outer_m: bob_bot_x,
            outer_web_mm: outer_x_mm,
            max_stock_length_m: spec.max_stock_length_m,
        },
    )?;

    // Bottom Y-direction bars sitting on top of X-bars (mark "02").
    let z_bot_y = c + d_x + 0.5 * d_y;
    let y_min = c + 0.5 * d_y;
    let y_max = spec.length_m - c - 0.5 * d_y;
    let x_dist_min = c + d_x + 0.5 * d_y;
    let x_dist_max = spec.width_m - c - d_x - 0.5 * d_y;
    let bob_bot_y = if spec.end_hooks {
        Some(compute_hook_bob(
            member_ref,
            "footing-bottom-y",
            y_dia_mm,
            bot_avail_z - d_x,
            core_y,
        )?)
    } else {
        None
    };
    let outer_y_mm = core_y * M_TO_MM;
    let bot_y_runs: Vec<_> = distribute_positions(x_dist_min, x_dist_max, y_count)
        .into_iter()
        .map(|x| ([x, y_min, z_bot_y], [x, y_max, z_bot_y]))
        .collect();
    emit_straight_or_hooked_layer(
        &mut bars,
        StraightLayerSpec {
            member_ref,
            bar_mark: "02",
            grade: spec.grade,
            diameter_mm: y_dia_mm,
            runs: bot_y_runs,
            inward_dir: [0.0, 0.0, 1.0],
            layer_axis: [1.0, 0.0, 0.0],
            core_min: [x_dist_min, y_min, z_bot_y],
            core_max: [x_dist_max, y_max, z_bot_y],
            concrete_bounds_m,
            cover_m: c,
            prefer_layer_axis: true,
            parity_offset: 0,
            bob_outer_m: bob_bot_y,
            outer_web_mm: outer_y_mm,
            max_stock_length_m: spec.max_stock_length_m,
        },
    )?;

    // Optional top orthogonal mat (marks "03" and "04").
    if spec.top_bar_count > 0 {
        let top_avail_z = core_z - d_x - d_y;
        let z_top_x = spec.depth_m - c - 0.5 * d_top;
        let x_t_min = c + 0.5 * d_top;
        let x_t_max = spec.width_m - c - 0.5 * d_top;
        let y_tdist_min = c + d_top + 0.5 * d_top;
        let y_tdist_max = spec.length_m - c - d_top - 0.5 * d_top;
        let bob_top_x = if spec.end_hooks {
            Some(compute_hook_bob(
                member_ref,
                "footing-top-x",
                spec.top_bar_dia_mm,
                top_avail_z,
                core_x,
            )?)
        } else {
            None
        };
        let top_x_runs: Vec<_> = distribute_positions(y_tdist_min, y_tdist_max, spec.top_bar_count)
            .into_iter()
            .map(|y| ([x_t_min, y, z_top_x], [x_t_max, y, z_top_x]))
            .collect();
        emit_straight_or_hooked_layer(
            &mut bars,
            StraightLayerSpec {
                member_ref,
                bar_mark: "03",
                grade: spec.grade,
                diameter_mm: spec.top_bar_dia_mm,
                runs: top_x_runs,
                inward_dir: [0.0, 0.0, -1.0],
                layer_axis: [0.0, 1.0, 0.0],
                core_min: [x_t_min, y_tdist_min, z_top_x],
                core_max: [x_t_max, y_tdist_max, z_top_x],
                concrete_bounds_m,
                cover_m: c,
                prefer_layer_axis: true,
                parity_offset: 0,
                bob_outer_m: bob_top_x,
                outer_web_mm: outer_x_mm,
                max_stock_length_m: spec.max_stock_length_m,
            },
        )?;

        let z_top_y = spec.depth_m - c - d_top - 0.5 * d_top;
        let y_t_min = c + 0.5 * d_top;
        let y_t_max = spec.length_m - c - 0.5 * d_top;
        let x_tdist_min = c + d_top + 0.5 * d_top;
        let x_tdist_max = spec.width_m - c - d_top - 0.5 * d_top;
        let bob_top_y = if spec.end_hooks {
            Some(compute_hook_bob(
                member_ref,
                "footing-top-y",
                spec.top_bar_dia_mm,
                top_avail_z - d_top,
                core_y,
            )?)
        } else {
            None
        };
        let top_y_runs: Vec<_> = distribute_positions(x_tdist_min, x_tdist_max, spec.top_bar_count)
            .into_iter()
            .map(|x| ([x, y_t_min, z_top_y], [x, y_t_max, z_top_y]))
            .collect();
        emit_straight_or_hooked_layer(
            &mut bars,
            StraightLayerSpec {
                member_ref,
                bar_mark: "04",
                grade: spec.grade,
                diameter_mm: spec.top_bar_dia_mm,
                runs: top_y_runs,
                inward_dir: [0.0, 0.0, -1.0],
                layer_axis: [1.0, 0.0, 0.0],
                core_min: [x_tdist_min, y_t_min, z_top_y],
                core_max: [x_tdist_max, y_t_max, z_top_y],
                concrete_bounds_m,
                cover_m: c,
                prefer_layer_axis: true,
                parity_offset: 0,
                bob_outer_m: bob_top_y,
                outer_web_mm: outer_y_mm,
                max_stock_length_m: spec.max_stock_length_m,
            },
        )?;
    }

    Ok(RebarCage3D {
        kind: RebarMemberKind::PadFooting,
        member_ref: member_ref.to_owned(),
        width_m: spec.width_m,
        depth_m: spec.depth_m,
        length_m: spec.length_m,
        cover_m: c,
        grade: spec.grade,
        concrete_bounds_m: ([0.0, 0.0, 0.0], [spec.width_m, spec.length_m, spec.depth_m]),
        bars,
    })
}

fn validate_common(spec: &RebarSpec, expected_kind: RebarMemberKind) -> Result<&str, CostError> {
    if spec.kind != expected_kind {
        return Err(CostError::InvalidGeometry {
            element_id: spec.member_ref.clone(),
            reason: format!(
                "RebarSpec kind {:?} does not match generator for {:?}",
                spec.kind, expected_kind
            ),
        });
    }
    let member_ref = spec.member_ref.trim();
    if member_ref.is_empty() {
        return Err(CostError::InvalidGeometry {
            element_id: "rebar-spec".to_owned(),
            reason: "member_ref must be non-empty".to_owned(),
        });
    }
    let w = ensure_positive_dim(member_ref, "width_m", spec.width_m)?;
    let d = ensure_positive_dim(member_ref, "depth_m", spec.depth_m)?;
    let l = ensure_positive_dim(member_ref, "length_m", spec.length_m)?;
    let c = ensure_positive_dim(member_ref, "cover_m", spec.cover_m)?;

    ensure_positive_dim(member_ref, "width_m - 2*cover_m", w - 2.0 * c)?;
    ensure_positive_dim(member_ref, "depth_m - 2*cover_m", d - 2.0 * c)?;
    ensure_positive_dim(member_ref, "length_m - 2*cover_m", l - 2.0 * c)?;
    if let Some(max_len) = spec.max_stock_length_m {
        ensure_positive_dim(member_ref, "max_stock_length_m", max_len)?;
    }
    Ok(member_ref)
}

fn ensure_link_fits(
    member_ref: &str,
    width_u: f64,
    depth_v: f64,
    length_s: f64,
    cover: f64,
    d_link: f64,
    r_link: f64,
) -> Result<(), CostError> {
    let a_cl = width_u - 2.0 * cover - d_link;
    let b_cl = depth_v - 2.0 * cover - d_link;
    let s_cl = length_s - 2.0 * cover - d_link;
    if !a_cl.is_finite() || a_cl < 2.0 * r_link {
        return Err(CostError::InvalidGeometry {
            element_id: member_ref.to_owned(),
            reason: format!(
                "section width cannot accommodate cover + BS 8666 link bends (core={a_cl:.4} m < {:.4} m)",
                2.0 * r_link
            ),
        });
    }
    if !b_cl.is_finite() || b_cl < 2.0 * r_link {
        return Err(CostError::InvalidGeometry {
            element_id: member_ref.to_owned(),
            reason: format!(
                "section depth cannot accommodate cover + BS 8666 link bends (core={b_cl:.4} m < {:.4} m)",
                2.0 * r_link
            ),
        });
    }
    if !s_cl.is_finite() || s_cl < 2.0 * d_link {
        return Err(CostError::InvalidGeometry {
            element_id: member_ref.to_owned(),
            reason: format!(
                "member length cannot accommodate cover + link lap offset (clear={s_cl:.4} m < {:.4} m)",
                2.0 * d_link
            ),
        });
    }
    Ok(())
}

fn compute_hook_bob(
    member_ref: &str,
    role: &str,
    dia_mm: u16,
    avail_transverse_outer_m: f64,
    web_outer_m: f64,
) -> Result<f64, CostError> {
    let d_m = f64::from(dia_mm) * MM_TO_M;
    let r_cl = centerline_bend_radius_mm(dia_mm)? * MM_TO_M;
    let min_bob_outer = r_cl + d_m;
    if !avail_transverse_outer_m.is_finite() || avail_transverse_outer_m < min_bob_outer {
        return Err(CostError::InvalidGeometry {
            element_id: member_ref.to_owned(),
            reason: format!(
                "{role} bar H{dia_mm} 90-degree BS 8666 hook requires >= {min_bob_outer:.4} m core depth (got {avail_transverse_outer_m:.4} m)"
            ),
        });
    }
    let min_web_outer = 2.0 * r_cl + d_m;
    if !web_outer_m.is_finite() || web_outer_m < min_web_outer {
        return Err(CostError::InvalidGeometry {
            element_id: member_ref.to_owned(),
            reason: format!(
                "{role} bar H{dia_mm} U-bar requires >= {min_web_outer:.4} m web length (got {web_outer_m:.4} m)"
            ),
        });
    }
    Ok((12.0 * d_m)
        .max(min_bob_outer)
        .min(avail_transverse_outer_m))
}

fn compute_link_stations(
    member_ref: &str,
    min_s: f64,
    max_s: f64,
    member_len: f64,
    default_end_zone: f64,
    spec: &RebarSpec,
) -> Result<Vec<f64>, CostError> {
    let s_mid = ensure_positive_dim(member_ref, "link_spacing_mid_m", spec.link_spacing_mid_m)?;
    let clear = ensure_positive_dim(member_ref, "clear_link_span_m", max_s - min_s)?;

    let Some(raw_s_end) = spec.link_spacing_end_m else {
        let n_bays = bay_count(member_ref, clear, s_mid)?;
        let mut xs = Vec::with_capacity(n_bays as usize + 1);
        for i in 0..=n_bays {
            let t = f64::from(i) / f64::from(n_bays);
            xs.push(min_s + t * clear);
        }
        return Ok(xs);
    };

    let s_end = ensure_positive_dim(member_ref, "link_spacing_end_m", raw_s_end)?;
    let zone_len = if let Some(z) = spec.end_zone_length_m {
        let z_pos = ensure_positive_dim(member_ref, "end_zone_length_m", z)?;
        if 2.0 * z_pos >= member_len {
            return Err(CostError::InvalidGeometry {
                element_id: member_ref.to_owned(),
                reason: format!(
                    "combined end_zone_length_m ({:.4} m) must be < member length_m ({member_len:.4} m)",
                    2.0 * z_pos
                ),
            });
        }
        z_pos.min(0.45 * clear)
    } else {
        default_end_zone.min(0.35 * clear)
    };

    let left_end = min_s + zone_len;
    let right_start = max_s - zone_len;
    let mid_len = (right_start - left_end).max(0.0);

    let n_end = bay_count(member_ref, zone_len, s_end)?;
    let n_mid = if mid_len > MIN_STRAIGHT_TOL_M {
        bay_count(member_ref, mid_len, s_mid)?
    } else {
        0
    };

    let mut xs = Vec::with_capacity(2 * (n_end as usize + 1) + n_mid as usize);
    for i in 0..=n_end {
        let t = f64::from(i) / f64::from(n_end);
        xs.push(min_s + t * zone_len);
    }
    if n_mid > 1 {
        for i in 1..n_mid {
            let t = f64::from(i) / f64::from(n_mid);
            xs.push(left_end + t * mid_len);
        }
    }
    let start_right = u32::from(n_mid == 0 && (right_start - left_end).abs() <= MIN_STRAIGHT_TOL_M);
    for i in start_right..=n_end {
        let t = f64::from(i) / f64::from(n_end);
        xs.push(right_start + t * zone_len);
    }

    Ok(xs)
}

fn bay_count(member_ref: &str, span_m: f64, spacing_m: f64) -> Result<u32, CostError> {
    let raw = (span_m / spacing_m).ceil().max(1.0);
    if !raw.is_finite() || raw > 100_000.0 {
        return Err(CostError::InvalidGeometry {
            element_id: member_ref.to_owned(),
            reason: format!("computed transverse link count {raw} exceeds limit"),
        });
    }
    Ok(raw as u32)
}

pub(super) fn build_u_or_straight_bar(
    params: BarRunParams<'_>,
) -> Result<RebarPolyline3D, CostError> {
    let delta = sub3(params.end, params.start);
    let web_cl = norm3(delta);
    let Some(bob_outer_m) = params.bob_outer_m else {
        return make_polyline(
            params.bar_mark,
            params.grade,
            params.diameter_mm,
            Bs8666ShapeCode::Shape00 {
                a_mm: web_cl * M_TO_MM,
            },
            vec![params.start, params.end],
        );
    };

    let axis = scale3(delta, 1.0 / web_cl);
    let d_m = f64::from(params.diameter_mm) * MM_TO_M;
    let r_cl = centerline_bend_radius_mm(params.diameter_mm)? * MM_TO_M;
    let bob_cl = bob_outer_m - d_m;

    let mut pts = Vec::with_capacity(4 + 2 * BEND_SEGMENTS_90);
    pts.push(add3(params.start, scale3(params.hook_dir, bob_cl)));

    // Start 90-degree bend from hook leg onto longitudinal web.
    let c0 = add3(
        params.start,
        add3(scale3(axis, r_cl), scale3(params.hook_dir, r_cl)),
    );
    for step in 0..=BEND_SEGMENTS_90 {
        let phi = FRAC_PI_2 * (step as f64 / BEND_SEGMENTS_90 as f64);
        let offset = if step == 0 {
            scale3(axis, -r_cl)
        } else if step == BEND_SEGMENTS_90 {
            scale3(params.hook_dir, -r_cl)
        } else {
            add3(
                scale3(axis, -r_cl * phi.cos()),
                scale3(params.hook_dir, -r_cl * phi.sin()),
            )
        };
        pts.push(add3(c0, offset));
    }

    // End 90-degree bend from longitudinal web onto return hook leg.
    let c1 = add3(
        params.end,
        add3(scale3(axis, -r_cl), scale3(params.hook_dir, r_cl)),
    );
    for step in 0..=BEND_SEGMENTS_90 {
        let phi = FRAC_PI_2 * (step as f64 / BEND_SEGMENTS_90 as f64);
        let offset = if step == 0 {
            scale3(params.hook_dir, -r_cl)
        } else if step == BEND_SEGMENTS_90 {
            scale3(axis, r_cl)
        } else {
            add3(
                scale3(params.hook_dir, -r_cl * phi.cos()),
                scale3(axis, r_cl * phi.sin()),
            )
        };
        pts.push(add3(c1, offset));
    }

    pts.push(add3(params.end, scale3(params.hook_dir, bob_cl)));

    let bob_mm = bob_outer_m * M_TO_MM;
    make_polyline(
        params.bar_mark,
        params.grade,
        params.diameter_mm,
        Bs8666ShapeCode::Shape21 {
            a_mm: bob_mm,
            b_mm: params.outer_web_mm,
            c_mm: bob_mm,
        },
        pts,
    )
}

fn build_closed_link(plane: &ClosedLinkPlane, s_body: f64) -> Result<RebarPolyline3D, CostError> {
    let d_link = f64::from(plane.link_dia_mm) * MM_TO_M;
    let r_cl = centerline_bend_radius_mm(plane.link_dia_mm)? * MM_TO_M;
    let c = plane.cover;

    let u_min = c + 0.5 * d_link;
    let u_max = plane.width_u - c - 0.5 * d_link;
    let v_min = c + 0.5 * d_link;
    let v_max = plane.depth_v - c - 0.5 * d_link;
    let a_cl = u_max - u_min;
    let b_cl = v_max - v_min;

    let s_max = plane.member_len_s - c - 0.5 * d_link;
    let s_hook2 = if s_body + d_link <= s_max {
        s_body + d_link
    } else {
        s_body - d_link
    };

    let max_tail = SQRT_2 * (a_cl.min(b_cl) - r_cl * (1.0 + FRAC_1_SQRT_2));
    let hook_tail = (10.0 * d_link).min(max_tail.max(0.0));

    let map_pt = |u: f64, v: f64, s: f64| -> [f64; 3] {
        if plane.swap_beam_axes {
            [s, u, v]
        } else {
            [u, v, s]
        }
    };

    let c4 = (u_max - r_cl, v_max - r_cl);
    let c1 = (u_min + r_cl, v_max - r_cl);
    let c2 = (u_min + r_cl, v_min + r_cl);
    let c3 = (u_max - r_cl, v_min + r_cl);

    let mut pts = Vec::with_capacity(2 + 2 * BEND_SEGMENTS_135 + 3 * BEND_SEGMENTS_90 + 4);

    // Hook 1 tail entering top-right corner at 135 degrees inward.
    let hook1_arc_start = (c4.0 + r_cl * FRAC_1_SQRT_2, c4.1 - r_cl * FRAC_1_SQRT_2);
    pts.push(map_pt(
        hook1_arc_start.0 - hook_tail * FRAC_1_SQRT_2,
        hook1_arc_start.1 - hook_tail * FRAC_1_SQRT_2,
        s_body,
    ));

    // Arc 1: -PI/4 -> +PI/2 around c4 (135-degree bend onto top leg).
    for step in 0..=BEND_SEGMENTS_135 {
        let t = step as f64 / BEND_SEGMENTS_135 as f64;
        let (u, v) = if step == 0 {
            hook1_arc_start
        } else if step == BEND_SEGMENTS_135 {
            (u_max - r_cl, v_max)
        } else {
            let ang = -FRAC_PI_4 + t * (3.0 * FRAC_PI_4);
            (c4.0 + r_cl * ang.cos(), c4.1 + r_cl * ang.sin())
        };
        pts.push(map_pt(u, v, s_body));
    }

    // Arc 2: PI/2 -> PI around c1 (top-left 90-degree corner).
    for step in 0..=BEND_SEGMENTS_90 {
        let t = step as f64 / BEND_SEGMENTS_90 as f64;
        let (u, v) = if step == 0 {
            (u_min + r_cl, v_max)
        } else if step == BEND_SEGMENTS_90 {
            (u_min, v_max - r_cl)
        } else {
            let ang = FRAC_PI_2 + t * FRAC_PI_2;
            (c1.0 + r_cl * ang.cos(), c1.1 + r_cl * ang.sin())
        };
        pts.push(map_pt(u, v, s_body));
    }

    // Arc 3: PI -> 3*PI/2 around c2 (bottom-left 90-degree corner).
    for step in 0..=BEND_SEGMENTS_90 {
        let t = step as f64 / BEND_SEGMENTS_90 as f64;
        let (u, v) = if step == 0 {
            (u_min, v_min + r_cl)
        } else if step == BEND_SEGMENTS_90 {
            (u_min + r_cl, v_min)
        } else {
            let ang = PI + t * FRAC_PI_2;
            (c2.0 + r_cl * ang.cos(), c2.1 + r_cl * ang.sin())
        };
        pts.push(map_pt(u, v, s_body));
    }

    // Arc 4: 3*PI/2 -> 2*PI around c3 (bottom-right 90-degree corner).
    for step in 0..=BEND_SEGMENTS_90 {
        let t = step as f64 / BEND_SEGMENTS_90 as f64;
        let (u, v) = if step == 0 {
            (u_max - r_cl, v_min)
        } else if step == BEND_SEGMENTS_90 {
            (u_max, v_min + r_cl)
        } else {
            let ang = 3.0 * FRAC_PI_2 + t * FRAC_PI_2;
            (c3.0 + r_cl * ang.cos(), c3.1 + r_cl * ang.sin())
        };
        pts.push(map_pt(u, v, s_body));
    }

    // Arc 5: 0 -> 3*PI/4 around c4 (135-degree closing hook with longitudinal separation d_link).
    let hook2_arc_end = (c4.0 - r_cl * FRAC_1_SQRT_2, c4.1 + r_cl * FRAC_1_SQRT_2);
    for step in 0..=BEND_SEGMENTS_135 {
        let t = step as f64 / BEND_SEGMENTS_135 as f64;
        let (u, v) = if step == 0 {
            (u_max, v_max - r_cl)
        } else if step == BEND_SEGMENTS_135 {
            hook2_arc_end
        } else {
            let ang = t * (3.0 * FRAC_PI_4);
            (c4.0 + r_cl * ang.cos(), c4.1 + r_cl * ang.sin())
        };
        let s = s_body + t * (s_hook2 - s_body);
        pts.push(map_pt(u, v, s));
    }

    // Hook 2 tail extending diagonally inward at 135 degrees.
    pts.push(map_pt(
        hook2_arc_end.0 - hook_tail * FRAC_1_SQRT_2,
        hook2_arc_end.1 - hook_tail * FRAC_1_SQRT_2,
        s_hook2,
    ));

    make_polyline(
        &plane.bar_mark,
        plane.grade,
        plane.link_dia_mm,
        Bs8666ShapeCode::Shape51 {
            a_mm: (plane.width_u - 2.0 * c) * M_TO_MM,
            b_mm: (plane.depth_v - 2.0 * c) * M_TO_MM,
        },
        pts,
    )
}

fn make_polyline(
    bar_mark: &str,
    grade: RebarGrade,
    diameter_mm: u16,
    shape: Bs8666ShapeCode,
    raw_points: Vec<[f64; 3]>,
) -> Result<RebarPolyline3D, CostError> {
    let mut points_m: Vec<[f64; 3]> = Vec::with_capacity(raw_points.len());
    for pt in raw_points {
        if let Some(&prev) = points_m.last()
            && norm3(sub3(pt, prev)) <= DEDUP_TOL_M
        {
            continue;
        }
        points_m.push(pt);
    }

    let mandrel_diameter_mm = mandrel_diameter_mm(diameter_mm)?;
    let centerline_bend_radius_mm = centerline_bend_radius_mm(diameter_mm)?;
    let cut_length_m = polyline_length_m(&points_m);
    let mass_kg = rebar_mass_kg(diameter_mm, cut_length_m)?;

    Ok(RebarPolyline3D {
        bar_mark: bar_mark.to_owned(),
        shape_code: shape.code().to_owned(),
        shape,
        grade,
        diameter_mm,
        mandrel_diameter_mm,
        centerline_bend_radius_mm,
        points_m,
        cut_length_m,
        mass_kg,
    })
}

fn distribute_positions(min_v: f64, max_v: f64, count: u32) -> Vec<f64> {
    match count {
        0 => Vec::new(),
        1 => vec![0.5 * (min_v + max_v)],
        _ => (0..count)
            .map(|i| {
                let t = f64::from(i) / f64::from(count - 1);
                min_v + t * (max_v - min_v)
            })
            .collect(),
    }
}

fn distribute_interior(min_v: f64, max_v: f64, count: u32) -> Vec<f64> {
    if count == 0 {
        return Vec::new();
    }
    (1..=count)
        .map(|i| {
            let t = f64::from(i) / f64::from(count + 1);
            min_v + t * (max_v - min_v)
        })
        .collect()
}

#[inline]
pub(super) const fn sub3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
pub(super) const fn add3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
pub(super) const fn scale3(v: [f64; 3], s: f64) -> [f64; 3] {
    [v[0] * s, v[1] * s, v[2] * s]
}

#[inline]
pub(super) fn norm3(v: [f64; 3]) -> f64 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}
