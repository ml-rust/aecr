//! Sanitary sewerage longitudinal section (L-section) and manhole/pipe schedule sheets.
//!
//! Operates on decoupled DTOs so `aecr-draw` stays free of dependencies on `aecr-civil`,
//! while producing [`EvaluatedSheet`] instances compatible with `to_svg`, `to_pdf`, `to_pdf_a2b`,
//! and `to_dxf`.

use aecr_pig::RevisionId;
use serde::{Deserialize, Serialize};

use crate::civil_sheets::format_station;
use crate::error::DrawError;
use crate::layers::DrawingLayer;
use crate::paper::{
    DrawingScale, PaperOrientation, PaperSize, SheetPrimitive, TextAlign, TitleBlockSpec,
    generate_title_block,
};
use crate::sheet::{EvaluatedSheet, validate_evaluated_sheet};

const SHEET_LEFT_MARGIN_MM: f64 = 24.0;
const SHEET_RIGHT_MARGIN_MM: f64 = 14.0;
const SHEET_TOP_MARGIN_MM: f64 = 14.0;
const TITLE_BLOCK_CLEARANCE_Y_MM: f64 = 74.0;

/// Backdrop drop detail recorded when an incoming sewer invert sits significantly above the
/// manhole outgoing invert.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SewerBackdropDrop {
    /// Identifier of the incoming pipe requiring a backdrop drop.
    pub incoming_pipe_id: String,
    /// Incoming pipe invert elevation at the manhole in meters (`m`).
    pub incoming_invert_m: f64,
    /// Outgoing manhole invert elevation in meters (`m`).
    pub outgoing_invert_m: f64,
    /// Vertical drop `incoming_invert_m - outgoing_invert_m` in meters (`m`).
    pub drop_m: f64,
}

/// Decoupled manhole node DTO for sanitary sewerage L-sections and manhole schedules.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SewerManholeNode {
    /// Unique manhole identifier (for example, `"MH-1"`).
    pub manhole_id: String,
    /// Longitudinal trunk chainage in meters (`m`).
    pub chainage_m: f64,
    /// Plan Easting coordinate in meters (`m`).
    pub east_m: f64,
    /// Plan Northing coordinate in meters (`m`).
    pub north_m: f64,
    /// Finished ground / manhole rim elevation in meters (`m`).
    pub ground_level_m: f64,
    /// Manhole outgoing invert elevation in meters (`m`).
    pub invert_level_m: f64,
    /// Depth from ground level to invert (`ground_level_m - invert_level_m`) in meters (`m`).
    pub depth_m: f64,
    /// Internal manhole chamber diameter in meters (`m`).
    pub diameter_m: f64,
    /// Hydraulic Grade Line elevation at this manhole in meters (`m`).
    pub hgl_m: f64,
    /// Local tributary Population Equivalent (`PE`).
    pub local_pe: f64,
    /// Cumulative Population Equivalent passing through this manhole (`PE`).
    pub cumulative_pe: f64,
    /// Local direct point flow entering this manhole in liters per second (`L/s`).
    pub local_point_flow_l_s: f64,
    /// Optional backdrop drop detail when the manhole requires an internal/external backdrop.
    pub backdrop: Option<SewerBackdropDrop>,
}

/// Decoupled gravity sanitary sewer pipe span DTO for L-sections and pipe schedules.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SewerPipeSpan {
    /// Unique pipe identifier (for example, `"S-1"`).
    pub pipe_id: String,
    /// Upstream manhole identifier.
    pub from_manhole: String,
    /// Downstream manhole identifier.
    pub to_manhole: String,
    /// Concise pipe material label (for example, `"VCP"`, `"HDPE"`, `"RCP"`).
    pub material_label: String,
    /// Internal pipe diameter in meters (`m`).
    pub diameter_m: f64,
    /// Horizontal center-to-center length in meters (`m`).
    pub length_m: f64,
    /// Upstream pipe invert elevation in meters (`m`).
    pub upstream_invert_m: f64,
    /// Downstream pipe invert elevation in meters (`m`).
    pub downstream_invert_m: f64,
    /// Longitudinal slope `(upstream_invert - downstream_invert) / length_m` (`m/m`).
    pub slope: f64,
    /// Inverse slope `1:X` (for example, `200.0` for `1:200`), or `None` when non-positive.
    pub slope_one_in: Option<f64>,
    /// Cumulative upstream Population Equivalent carried by this pipe (`PE`).
    pub cumulative_pe: f64,
    /// Design Peak Wet Weather Flow in liters per second (`L/s`).
    pub pwwf_l_s: f64,
    /// Full-pipe Manning gravity capacity in liters per second (`L/s`).
    pub full_capacity_l_s: f64,
    /// Actual flow velocity at design flow in meters per second (`m/s`).
    pub velocity_ms: f64,
    /// Partially-full normal flow depth ratio `d/D` (dimensionless).
    pub depth_ratio_d_over_d: f64,
    /// Soil cover above pipe crown at upstream manhole in meters (`m`).
    pub upstream_cover_m: f64,
    /// Soil cover above pipe crown at downstream manhole in meters (`m`).
    pub downstream_cover_m: f64,
    /// Hydraulic Grade Line elevation at upstream end in meters (`m`).
    pub upstream_hgl_m: f64,
    /// Hydraulic Grade Line elevation at downstream end in meters (`m`).
    pub downstream_hgl_m: f64,
}

/// Input payload for [`build_sewer_long_section_sheet`] representing one continuous gravity sewer trunk.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SewerLongSectionInput {
    /// Sewer line or trunk identifier (for example, `"TRUNK SEWER LINE A"`).
    pub line_name: String,
    /// Governing sanitary design code label (for example, `"MSIG Vol. 3"` or `"EN 752"`).
    pub code_name: String,
    /// Ordered manholes from upstream to downstream with strictly increasing `chainage_m` (`>= 2`).
    pub manholes: Vec<SewerManholeNode>,
    /// Gravity pipes connecting consecutive manholes (`pipes.len() == manholes.len() - 1`).
    pub pipes: Vec<SewerPipeSpan>,
}

/// Input payload for [`build_sewer_schedule_sheet`] covering an entire sanitary sewer network.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SewerManholeScheduleInput {
    /// Project or catchment name displayed in the schedule header.
    pub project_name: String,
    /// Governing sanitary design code label.
    pub code_name: String,
    /// All manholes in the sanitary network (`>= 1`).
    pub manholes: Vec<SewerManholeNode>,
    /// All gravity sewer pipes in the sanitary network.
    pub pipes: Vec<SewerPipeSpan>,
    /// Total gravity sewer pipe length in meters (`m`).
    pub total_length_m: f64,
    /// Total Population Equivalent served by the network (`PE`).
    pub total_pe: f64,
    /// Total Peak Wet Weather Flow arriving at network outfalls in liters per second (`L/s`).
    pub outfall_pwwf_l_s: f64,
    /// `true` when all hydraulic and cover checks passed with zero violations.
    pub passes_all_checks: bool,
}

/// Paper, scale, and title-block specification for [`build_sewer_long_section_sheet`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SewerLongSectionSheetSpec {
    /// Target ISO paper size (typically [`PaperSize::IsoA1`] or [`PaperSize::IsoA3`]).
    pub paper: PaperSize,
    /// Sheet orientation (typically [`PaperOrientation::Landscape`]).
    pub orientation: PaperOrientation,
    /// Horizontal longitudinal scale (for example, `1:500` or `1:250`).
    pub horizontal_scale: DrawingScale,
    /// Vertical exaggeration factor (for example, `5.0` or `10.0`).
    pub vertical_exaggeration: f64,
    /// Horizontal elevation gridline spacing in meters (`m`, for example, `1.0` or `2.0`).
    pub elevation_grid_interval_m: f64,
    /// ISO 7200 title block metadata.
    pub title_block: TitleBlockSpec,
}

/// Builds a sanitary sewerage Longitudinal Section (L-section) sheet featuring ground profile,
/// manhole shafts, pipe crown/invert lines, HGL profile, backdrop callouts, and a 7-row data band.
pub fn build_sewer_long_section_sheet(
    spec: &SewerLongSectionSheetSpec,
    input: &SewerLongSectionInput,
) -> Result<EvaluatedSheet, DrawError> {
    validate_long_section_inputs(spec, input)?;

    let (width_mm, height_mm) = spec.paper.dimensions_mm(spec.orientation);
    let work_x0 = SHEET_LEFT_MARGIN_MM;
    let work_x1 = width_mm - SHEET_RIGHT_MARGIN_MM;
    let work_y0 = TITLE_BLOCK_CLEARANCE_Y_MM;
    let work_y1 = height_mm - SHEET_TOP_MARGIN_MM;

    if work_x1 - work_x0 < 140.0 || work_y1 - work_y0 < 100.0 {
        return Err(DrawError::InvalidSheet(format!(
            "paper {} ({:?}) is too small for a sewer longitudinal section",
            spec.paper.label(),
            spec.orientation
        )));
    }

    let mut primitives = Vec::with_capacity(input.manholes.len() * 32 + 128);
    push_rect(
        &mut primitives,
        work_x0,
        work_y0,
        work_x1,
        work_y1,
        DrawingLayer::WallElev,
    );

    let band_row_h = 5.2;
    let band_rows = 7_usize;
    let band_h = band_row_h * (band_rows as f64);
    let label_col_w = 42.0;
    let right_pad = 10.0;
    let header_h = 10.0;

    let plot_x0 = work_x0 + label_col_w;
    let plot_x1 = work_x1 - right_pad;
    let plot_y0 = work_y0 + band_h;
    let plot_y1 = work_y1 - header_h;

    if plot_x1 - plot_x0 < 60.0 || plot_y1 - plot_y0 < 30.0 {
        return Err(DrawError::InvalidSheet(
            "sewer L-section plot area is too small for 7-row data band".to_owned(),
        ));
    }

    let v_scale =
        DrawingScale::custom(spec.horizontal_scale.denominator() / spec.vertical_exaggeration)?;
    let title = format!(
        "SANITARY SEWER LONGITUDINAL SECTION - {} ({}, H {} / V {})",
        input.line_name.trim(),
        input.code_name.trim(),
        spec.horizontal_scale.label(),
        v_scale.label(),
    );
    primitives.push(SheetPrimitive::Text {
        pos: [work_x0 + 4.0, work_y1 - 6.0],
        height_mm: 2.8,
        content: title,
        layer: DrawingLayer::AnnoText,
        align: TextAlign::Left,
    });

    // Legend: GL (dashed), Pipe (solid heavy), HGL (DoorWind blue).
    let leg_y = work_y1 - 5.2;
    for (x_off, layer, lbl) in [
        (82.0, DrawingLayer::WallHidn, "GL"),
        (56.0, DrawingLayer::WallCut, "PIPE"),
        (28.0, DrawingLayer::DoorWind, "HGL"),
    ] {
        primitives.push(SheetPrimitive::Line {
            a: [work_x1 - x_off, leg_y],
            b: [work_x1 - x_off + 9.0, leg_y],
            layer,
        });
        primitives.push(SheetPrimitive::Text {
            pos: [work_x1 - x_off + 10.5, leg_y - 0.9],
            height_mm: 2.0,
            content: lbl.to_owned(),
            layer: DrawingLayer::AnnoText,
            align: TextAlign::Left,
        });
    }

    // Compute longitudinal chainage and elevation bounds.
    let ch_start = input.manholes.first().map_or(0.0, |m| m.chainage_m);
    let ch_end = input.manholes.last().map_or(1.0, |m| m.chainage_m);
    let ch_span = (ch_end - ch_start).max(1e-6);

    let mut min_z = f64::INFINITY;
    let mut max_z = f64::NEG_INFINITY;
    for mh in &input.manholes {
        min_z = min_z.min(mh.invert_level_m);
        max_z = max_z.max(mh.ground_level_m).max(mh.hgl_m);
    }
    for pipe in &input.pipes {
        min_z = min_z
            .min(pipe.upstream_invert_m)
            .min(pipe.downstream_invert_m);
        max_z = max_z
            .max(pipe.upstream_invert_m + pipe.diameter_m)
            .max(pipe.downstream_invert_m + pipe.diameter_m)
            .max(pipe.upstream_hgl_m)
            .max(pipe.downstream_hgl_m);
    }

    let step_z = spec.elevation_grid_interval_m;
    let z_lo = (min_z / step_z).floor() * step_z - step_z;
    let z_hi = (max_z / step_z).ceil() * step_z + step_z;
    let z_span = (z_hi - z_lo).max(step_z);

    let plot_w = plot_x1 - plot_x0;
    let plot_h = plot_y1 - plot_y0;
    let mm_per_m_x = plot_w / ch_span;
    let desired_mm_per_m_y = mm_per_m_x * spec.vertical_exaggeration;
    let mm_per_m_y = desired_mm_per_m_y.min(plot_h / z_span);
    let used_h = z_span * mm_per_m_y;
    let z_origin_y = plot_y0 + 0.5 * (plot_h - used_h);

    let to_prof = |ch: f64, z: f64| -> [f64; 2] {
        [
            plot_x0 + (ch - ch_start) * mm_per_m_x,
            z_origin_y + (z - z_lo) * mm_per_m_y,
        ]
    };

    push_rect(
        &mut primitives,
        plot_x0,
        plot_y0,
        plot_x1,
        plot_y1,
        DrawingLayer::WallElev,
    );

    // Horizontal elevation gridlines.
    let n_z_lines = ((z_hi - z_lo) / step_z).round().max(1.0) as usize;
    let z_stride = (n_z_lines / 12).max(1);
    for k in (0..=n_z_lines).step_by(z_stride) {
        let z = z_lo + (k as f64) * step_z;
        let y = z_origin_y + (z - z_lo) * mm_per_m_y;
        if y >= plot_y0 - 1e-6 && y <= plot_y1 + 1e-6 {
            primitives.push(SheetPrimitive::Line {
                a: [plot_x0, y],
                b: [plot_x1, y],
                layer: DrawingLayer::Hatch,
            });
            primitives.push(SheetPrimitive::Text {
                pos: [plot_x0 - 2.0, y - 0.8],
                height_mm: 1.9,
                content: format!("{z:.2} m"),
                layer: DrawingLayer::AnnoText,
                align: TextAlign::Right,
            });
        }
    }

    // Ground level (GL) polyline across manholes.
    for pair in input.manholes.windows(2) {
        primitives.push(SheetPrimitive::Line {
            a: to_prof(pair[0].chainage_m, pair[0].ground_level_m),
            b: to_prof(pair[1].chainage_m, pair[1].ground_level_m),
            layer: DrawingLayer::WallHidn,
        });
    }

    // Pipe crown, invert, and HGL lines across each span.
    for (mh_pair, pipe) in input.manholes.windows(2).zip(&input.pipes) {
        let mh_u = &mh_pair[0];
        let mh_d = &mh_pair[1];
        // Pipe invert.
        primitives.push(SheetPrimitive::Line {
            a: to_prof(mh_u.chainage_m, pipe.upstream_invert_m),
            b: to_prof(mh_d.chainage_m, pipe.downstream_invert_m),
            layer: DrawingLayer::WallCut,
        });
        // Pipe crown / soffit.
        primitives.push(SheetPrimitive::Line {
            a: to_prof(mh_u.chainage_m, pipe.upstream_invert_m + pipe.diameter_m),
            b: to_prof(mh_d.chainage_m, pipe.downstream_invert_m + pipe.diameter_m),
            layer: DrawingLayer::WallCut,
        });
        // Hydraulic Grade Line (HGL).
        primitives.push(SheetPrimitive::Line {
            a: to_prof(mh_u.chainage_m, pipe.upstream_hgl_m),
            b: to_prof(mh_d.chainage_m, pipe.downstream_hgl_m),
            layer: DrawingLayer::DoorWind,
        });
    }

    // Manhole vertical shafts, ID headers, and backdrop drop callouts.
    for mh in &input.manholes {
        let x = plot_x0 + (mh.chainage_m - ch_start) * mm_per_m_x;
        let y_inv = to_prof(mh.chainage_m, mh.invert_level_m)[1];
        let y_gl = to_prof(mh.chainage_m, mh.ground_level_m)[1];
        let half_w = (0.5 * mh.diameter_m * mm_per_m_x).clamp(1.2, 3.0);

        // Vertical station gridline through data band and plot.
        primitives.push(SheetPrimitive::Line {
            a: [x, work_y0],
            b: [x, plot_y1],
            layer: DrawingLayer::Hatch,
        });

        // Manhole barrel shaft.
        push_rect(
            &mut primitives,
            x - half_w,
            y_inv,
            x + half_w,
            y_gl,
            DrawingLayer::WallElev,
        );
        primitives.push(SheetPrimitive::Text {
            pos: [x, (y_gl + 2.2).min(plot_y1 - 2.5)],
            height_mm: 2.1,
            content: mh.manhole_id.clone(),
            layer: DrawingLayer::AnnoText,
            align: TextAlign::Center,
        });

        if let Some(ref bd) = mh.backdrop {
            let y_in = to_prof(mh.chainage_m, bd.incoming_invert_m)[1];
            let y_out = to_prof(mh.chainage_m, bd.outgoing_invert_m)[1];
            // External vertical backdrop drop pipe symbol on upstream side of shaft.
            let drop_x = x - half_w - 1.4;
            primitives.push(SheetPrimitive::Line {
                a: [drop_x, y_in],
                b: [drop_x, y_out],
                layer: DrawingLayer::Grid,
            });
            primitives.push(SheetPrimitive::Line {
                a: [drop_x, y_out],
                b: [x - half_w, y_out],
                layer: DrawingLayer::Grid,
            });
            let callout_y = (y_in + 4.5).min(plot_y1 - 3.0);
            primitives.push(SheetPrimitive::Line {
                a: [drop_x, y_in],
                b: [x + 3.0, callout_y],
                layer: DrawingLayer::Dim,
            });
            primitives.push(SheetPrimitive::Text {
                pos: [x + 3.5, callout_y - 0.6],
                height_mm: 1.9,
                content: format!("BACKDROP DROP {:.2}m ({})", bd.drop_m, bd.incoming_pipe_id),
                layer: DrawingLayer::AnnoText,
                align: TextAlign::Left,
            });
        }
    }

    // 7-row data band below profile (bottom to top: rows 0..7).
    let band_labels = [
        "GRADIENT / LENGTH",
        "PIPE DIA / MAT",
        "DEPTH TO INVERT (m)",
        "INVERT LEVEL (m)",
        "GROUND LEVEL (m)",
        "CHAINAGE (m)",
        "MANHOLE ID",
    ];
    for (row_idx, &label) in band_labels.iter().enumerate() {
        let ry0 = work_y0 + (row_idx as f64) * band_row_h;
        let ry1 = ry0 + band_row_h;
        primitives.push(SheetPrimitive::Line {
            a: [work_x0, ry1],
            b: [work_x1, ry1],
            layer: DrawingLayer::WallElev,
        });
        primitives.push(SheetPrimitive::Text {
            pos: [work_x0 + 2.0, ry0 + 1.6],
            height_mm: 1.8,
            content: label.to_owned(),
            layer: DrawingLayer::AnnoText,
            align: TextAlign::Left,
        });
    }
    primitives.push(SheetPrimitive::Line {
        a: [plot_x0, work_y0],
        b: [plot_x0, plot_y0],
        layer: DrawingLayer::WallElev,
    });

    // Per-manhole data band entries (rows 2..=6).
    for (idx, mh) in input.manholes.iter().enumerate() {
        let x = plot_x0 + (mh.chainage_m - ch_start) * mm_per_m_x;
        let (tx, align) = if idx == 0 {
            (x + 1.2, TextAlign::Left)
        } else if idx + 1 == input.manholes.len() {
            (x - 1.2, TextAlign::Right)
        } else {
            (x, TextAlign::Center)
        };
        let mh_rows = [
            (2, format!("{:.2}", mh.depth_m)),
            (3, format!("{:.2}", mh.invert_level_m)),
            (4, format!("{:.2}", mh.ground_level_m)),
            (5, format_station(mh.chainage_m)),
            (6, mh.manhole_id.clone()),
        ];
        for (row_idx, text) in mh_rows {
            let ry0 = work_y0 + (row_idx as f64) * band_row_h;
            primitives.push(SheetPrimitive::Text {
                pos: [tx, ry0 + 1.6],
                height_mm: 1.8,
                content: text,
                layer: DrawingLayer::AnnoText,
                align,
            });
        }
    }

    // Per-pipe span data band entries (rows 0 and 1, centered between consecutive manholes).
    for (mh_pair, pipe) in input.manholes.windows(2).zip(&input.pipes) {
        let x_u = plot_x0 + (mh_pair[0].chainage_m - ch_start) * mm_per_m_x;
        let x_d = plot_x0 + (mh_pair[1].chainage_m - ch_start) * mm_per_m_x;
        let x_mid = 0.5 * (x_u + x_d);

        let grad_text = match pipe.slope_one_in {
            Some(inv) if inv.is_finite() => format!("1:{inv:.0} / {:.1}m", pipe.length_m),
            _ => format!("{:.4} / {:.1}m", pipe.slope, pipe.length_m),
        };
        let pipe_text = format!(
            "DN{} {}",
            (pipe.diameter_m * 1000.0).round() as i64,
            pipe.material_label
        );
        primitives.push(SheetPrimitive::Text {
            pos: [x_mid, work_y0 + 1.6],
            height_mm: 1.8,
            content: grad_text,
            layer: DrawingLayer::AnnoText,
            align: TextAlign::Center,
        });
        primitives.push(SheetPrimitive::Text {
            pos: [x_mid, work_y0 + band_row_h + 1.6],
            height_mm: 1.8,
            content: pipe_text,
            layer: DrawingLayer::AnnoText,
            align: TextAlign::Center,
        });
    }

    primitives.extend(generate_title_block(
        spec.paper,
        spec.orientation,
        spec.horizontal_scale,
        &spec.title_block,
    ));

    let evaluated = EvaluatedSheet {
        paper: spec.paper,
        orientation: spec.orientation,
        width_mm,
        height_mm,
        title_block: spec.title_block.clone(),
        primitives,
        revision: RevisionId::ZERO,
        clip_regions: Vec::new(),
    };
    validate_evaluated_sheet(&evaluated)?;
    Ok(evaluated)
}

/// Builds a sanitary sewerage schedule sheet containing both the **Manhole Schedule** and the
/// **Gravity Sewer Schedule** with network totals and ISO 7200 title block.
pub fn build_sewer_schedule_sheet(
    paper: PaperSize,
    orientation: PaperOrientation,
    title_block: &TitleBlockSpec,
    input: &SewerManholeScheduleInput,
) -> Result<EvaluatedSheet, DrawError> {
    if input.manholes.is_empty() {
        return Err(DrawError::InvalidSheet(
            "sewer schedule input requires at least 1 manhole".to_owned(),
        ));
    }

    let (width_mm, height_mm) = paper.dimensions_mm(orientation);
    let work_x0 = SHEET_LEFT_MARGIN_MM;
    let work_x1 = width_mm - SHEET_RIGHT_MARGIN_MM;
    let work_y0 = TITLE_BLOCK_CLEARANCE_Y_MM;
    let work_y1 = height_mm - SHEET_TOP_MARGIN_MM;

    if work_x1 - work_x0 < 140.0 || work_y1 - work_y0 < 90.0 {
        return Err(DrawError::InvalidSheet(format!(
            "paper {} ({:?}) is too small for a sewer schedule sheet",
            paper.label(),
            orientation
        )));
    }

    let mut primitives = Vec::with_capacity((input.manholes.len() + input.pipes.len()) * 16 + 128);

    // Header banner.
    primitives.push(SheetPrimitive::Text {
        pos: [work_x0, work_y1 - 4.5],
        height_mm: 3.4,
        content: format!(
            "SANITARY SEWERAGE SCHEDULES - {} ({})",
            input.project_name.trim(),
            input.code_name.trim()
        ),
        layer: DrawingLayer::AnnoText,
        align: TextAlign::Left,
    });

    let avail_h = work_y1 - work_y0 - 16.0;
    let mh_section_h = avail_h * 0.46;
    let mh_top = work_y1 - 10.0;
    let mh_bottom = mh_top - mh_section_h;

    // 1. Manhole Schedule Table.
    let mh_headers = [
        "MH ID",
        "EAST (m)",
        "NORTH (m)",
        "GL (m)",
        "IL (m)",
        "DEPTH (m)",
        "DIA (mm)",
        "CUM PE",
        "HGL (m)",
        "BACKDROP",
    ];
    let mh_weights = [0.10, 0.10, 0.10, 0.09, 0.09, 0.09, 0.09, 0.09, 0.09, 0.16];
    let mh_rows: Vec<Vec<String>> = input
        .manholes
        .iter()
        .map(|mh| {
            let bd = match &mh.backdrop {
                Some(b) => format!("YES ({:.2}m)", b.drop_m),
                None => "NO".to_owned(),
            };
            vec![
                mh.manhole_id.clone(),
                format!("{:.2}", mh.east_m),
                format!("{:.2}", mh.north_m),
                format!("{:.2}", mh.ground_level_m),
                format!("{:.2}", mh.invert_level_m),
                format!("{:.2}", mh.depth_m),
                format!("{}", (mh.diameter_m * 1000.0).round() as i64),
                format!("{:.0}", mh.cumulative_pe),
                format!("{:.2}", mh.hgl_m),
                bd,
            ]
        })
        .collect();
    emit_generic_table(
        &mut primitives,
        "MANHOLE SCHEDULE",
        &mh_headers,
        &mh_weights,
        &mh_rows,
        [work_x0, mh_bottom, work_x1, mh_top],
    );

    // 2. Gravity Sewer Schedule Table.
    let pipe_top = mh_bottom - 6.0;
    let pipe_bottom = work_y0 + 8.0;
    let pipe_headers = [
        "PIPE ID",
        "FROM",
        "TO",
        "MAT",
        "DN (mm)",
        "LEN (m)",
        "U/S IL",
        "D/S IL",
        "GRAD",
        "PWWF (L/s)",
        "VEL (m/s)",
        "d/D",
    ];
    let pipe_weights = [
        0.09, 0.08, 0.08, 0.07, 0.08, 0.08, 0.08, 0.08, 0.09, 0.10, 0.09, 0.08,
    ];
    let pipe_rows: Vec<Vec<String>> = input
        .pipes
        .iter()
        .map(|p| {
            let grad = match p.slope_one_in {
                Some(inv) if inv.is_finite() => format!("1:{inv:.0}"),
                _ => format!("{:.4}", p.slope),
            };
            vec![
                p.pipe_id.clone(),
                p.from_manhole.clone(),
                p.to_manhole.clone(),
                p.material_label.clone(),
                format!("{}", (p.diameter_m * 1000.0).round() as i64),
                format!("{:.1}", p.length_m),
                format!("{:.2}", p.upstream_invert_m),
                format!("{:.2}", p.downstream_invert_m),
                grad,
                format!("{:.2}", p.pwwf_l_s),
                format!("{:.2}", p.velocity_ms),
                format!("{:.2}", p.depth_ratio_d_over_d),
            ]
        })
        .collect();
    emit_generic_table(
        &mut primitives,
        "GRAVITY SEWER SCHEDULE",
        &pipe_headers,
        &pipe_weights,
        &pipe_rows,
        [work_x0, pipe_bottom, work_x1, pipe_top],
    );

    // Network summary line.
    let status = if input.passes_all_checks {
        "PASS"
    } else {
        "CHECK VIOLATIONS"
    };
    primitives.push(SheetPrimitive::Text {
        pos: [work_x0, work_y0 + 2.0],
        height_mm: 2.3,
        content: format!(
            "SUMMARY: TOTAL LENGTH {:.1} m | TOTAL PE {:.0} | OUTFALL PWWF {:.2} L/s | STATUS: {status}",
            input.total_length_m, input.total_pe, input.outfall_pwwf_l_s
        ),
        layer: DrawingLayer::AnnoText,
        align: TextAlign::Left,
    });

    primitives.extend(generate_title_block(
        paper,
        orientation,
        DrawingScale::scale_1_100(),
        title_block,
    ));

    let evaluated = EvaluatedSheet {
        paper,
        orientation,
        width_mm,
        height_mm,
        title_block: title_block.clone(),
        primitives,
        revision: RevisionId::ZERO,
        clip_regions: Vec::new(),
    };
    validate_evaluated_sheet(&evaluated)?;
    Ok(evaluated)
}

fn validate_long_section_inputs(
    spec: &SewerLongSectionSheetSpec,
    input: &SewerLongSectionInput,
) -> Result<(), DrawError> {
    if !spec.vertical_exaggeration.is_finite() || spec.vertical_exaggeration <= 0.0 {
        return Err(DrawError::InvalidSheet(format!(
            "vertical_exaggeration must be finite and positive, got {}",
            spec.vertical_exaggeration
        )));
    }
    if !spec.elevation_grid_interval_m.is_finite() || spec.elevation_grid_interval_m <= 0.0 {
        return Err(DrawError::InvalidSheet(format!(
            "elevation_grid_interval_m must be finite and positive, got {}",
            spec.elevation_grid_interval_m
        )));
    }
    if input.manholes.len() < 2 {
        return Err(DrawError::InvalidSheet(
            "sewer longitudinal section requires at least 2 manholes".to_owned(),
        ));
    }
    if input.pipes.len() + 1 != input.manholes.len() {
        return Err(DrawError::InvalidSheet(format!(
            "sewer longitudinal section requires {} pipes for {} manholes, got {}",
            input.manholes.len() - 1,
            input.manholes.len(),
            input.pipes.len()
        )));
    }
    let mut prev_ch: Option<f64> = None;
    for (idx, mh) in input.manholes.iter().enumerate() {
        if !mh.chainage_m.is_finite()
            || !mh.ground_level_m.is_finite()
            || !mh.invert_level_m.is_finite()
            || !mh.hgl_m.is_finite()
            || !mh.diameter_m.is_finite()
            || mh.diameter_m <= 0.0
        {
            return Err(DrawError::InvalidSheet(format!(
                "sewer manhole {idx} ('{}') contains invalid geometry",
                mh.manhole_id
            )));
        }
        if let Some(prev) = prev_ch
            && mh.chainage_m <= prev
        {
            return Err(DrawError::InvalidSheet(format!(
                "sewer manhole chainages must strictly increase ({prev} >= {})",
                mh.chainage_m
            )));
        }
        prev_ch = Some(mh.chainage_m);
    }
    for (idx, pipe) in input.pipes.iter().enumerate() {
        if !pipe.diameter_m.is_finite()
            || pipe.diameter_m <= 0.0
            || !pipe.length_m.is_finite()
            || pipe.length_m <= 0.0
            || !pipe.upstream_invert_m.is_finite()
            || !pipe.downstream_invert_m.is_finite()
            || !pipe.upstream_hgl_m.is_finite()
            || !pipe.downstream_hgl_m.is_finite()
        {
            return Err(DrawError::InvalidSheet(format!(
                "sewer pipe {idx} ('{}') contains invalid geometry",
                pipe.pipe_id
            )));
        }
    }
    Ok(())
}

fn emit_generic_table(
    out: &mut Vec<SheetPrimitive>,
    title: &str,
    headers: &[&str],
    weights: &[f64],
    rows: &[Vec<String>],
    frame: [f64; 4],
) {
    let [x0, y0, x1, y1] = frame;
    out.push(SheetPrimitive::Text {
        pos: [x0, y1 - 2.5],
        height_mm: 2.5,
        content: title.to_owned(),
        layer: DrawingLayer::AnnoText,
        align: TextAlign::Left,
    });

    let tbl_y1 = y1 - 4.5;
    let total_rows = rows.len() + 1;
    let row_h = ((tbl_y1 - y0) / (total_rows as f64)).clamp(3.2, 5.5);
    let tbl_y0 = tbl_y1 - row_h * (total_rows as f64);

    let total_w = x1 - x0;
    let mut col_x = Vec::with_capacity(headers.len() + 1);
    col_x.push(x0);
    let mut acc = x0;
    for (idx, _) in headers.iter().enumerate() {
        let w = weights.get(idx).copied().unwrap_or(0.08) * total_w;
        acc += w;
        col_x.push(if idx + 1 == headers.len() { x1 } else { acc });
    }

    push_rect(out, x0, tbl_y0, x1, tbl_y1, DrawingLayer::WallElev);
    let hdr_y0 = tbl_y1 - row_h;
    out.push(SheetPrimitive::Line {
        a: [x0, hdr_y0],
        b: [x1, hdr_y0],
        layer: DrawingLayer::WallCut,
    });

    for (idx, &hdr) in headers.iter().enumerate() {
        let cx0 = col_x[idx];
        let cx1 = col_x[idx + 1];
        if idx > 0 {
            out.push(SheetPrimitive::Line {
                a: [cx0, tbl_y0],
                b: [cx0, tbl_y1],
                layer: DrawingLayer::WallElev,
            });
        }
        out.push(SheetPrimitive::Text {
            pos: [0.5 * (cx0 + cx1), hdr_y0 + 0.28 * row_h],
            height_mm: (0.40 * row_h).clamp(1.4, 2.0),
            content: hdr.to_owned(),
            layer: DrawingLayer::AnnoText,
            align: TextAlign::Center,
        });
    }

    for (r_idx, row) in rows.iter().enumerate() {
        let ry1 = hdr_y0 - (r_idx as f64) * row_h;
        let ry0 = ry1 - row_h;
        out.push(SheetPrimitive::Line {
            a: [x0, ry0],
            b: [x1, ry0],
            layer: DrawingLayer::Hatch,
        });
        for (c_idx, cell) in row.iter().enumerate() {
            if c_idx + 1 >= col_x.len() {
                break;
            }
            let cx0 = col_x[c_idx];
            let cx1 = col_x[c_idx + 1];
            out.push(SheetPrimitive::Text {
                pos: [0.5 * (cx0 + cx1), ry0 + 0.26 * row_h],
                height_mm: (0.36 * row_h).clamp(1.3, 1.9),
                content: cell.clone(),
                layer: DrawingLayer::AnnoText,
                align: TextAlign::Center,
            });
        }
    }
}

fn push_rect(
    out: &mut Vec<SheetPrimitive>,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    layer: DrawingLayer,
) {
    out.push(SheetPrimitive::Line {
        a: [x0, y0],
        b: [x1, y0],
        layer,
    });
    out.push(SheetPrimitive::Line {
        a: [x1, y0],
        b: [x1, y1],
        layer,
    });
    out.push(SheetPrimitive::Line {
        a: [x1, y1],
        b: [x0, y1],
        layer,
    });
    out.push(SheetPrimitive::Line {
        a: [x0, y1],
        b: [x0, y0],
        layer,
    });
}

#[cfg(test)]
mod tests {
    use super::{
        SewerBackdropDrop, SewerLongSectionInput, SewerLongSectionSheetSpec, SewerManholeNode,
        SewerManholeScheduleInput, SewerPipeSpan, build_sewer_long_section_sheet,
        build_sewer_schedule_sheet,
    };
    use crate::error::DrawError;
    use crate::export_svg::to_svg;
    use crate::paper::{DrawingScale, PaperOrientation, PaperSize, TitleBlockSpec};

    fn sample_manholes_and_pipes() -> (Vec<SewerManholeNode>, Vec<SewerPipeSpan>) {
        let manholes = vec![
            SewerManholeNode {
                manhole_id: "MH-1".to_owned(),
                chainage_m: 0.0,
                east_m: 100.0,
                north_m: 200.0,
                ground_level_m: 15.0,
                invert_level_m: 13.2,
                depth_m: 1.8,
                diameter_m: 1.2,
                hgl_m: 13.32,
                local_pe: 120.0,
                cumulative_pe: 120.0,
                local_point_flow_l_s: 0.0,
                backdrop: None,
            },
            SewerManholeNode {
                manhole_id: "MH-2".to_owned(),
                chainage_m: 50.0,
                east_m: 150.0,
                north_m: 200.0,
                ground_level_m: 14.5,
                invert_level_m: 11.8,
                depth_m: 2.7,
                diameter_m: 1.2,
                hgl_m: 11.96,
                local_pe: 80.0,
                cumulative_pe: 200.0,
                local_point_flow_l_s: 0.0,
                backdrop: Some(SewerBackdropDrop {
                    incoming_pipe_id: "S-1".to_owned(),
                    incoming_invert_m: 12.7,
                    outgoing_invert_m: 11.8,
                    drop_m: 0.9,
                }),
            },
            SewerManholeNode {
                manhole_id: "MH-3".to_owned(),
                chainage_m: 100.0,
                east_m: 200.0,
                north_m: 200.0,
                ground_level_m: 14.0,
                invert_level_m: 11.3,
                depth_m: 2.7,
                diameter_m: 1.5,
                hgl_m: 11.48,
                local_pe: 50.0,
                cumulative_pe: 250.0,
                local_point_flow_l_s: 0.0,
                backdrop: None,
            },
        ];

        let pipes = vec![
            SewerPipeSpan {
                pipe_id: "S-1".to_owned(),
                from_manhole: "MH-1".to_owned(),
                to_manhole: "MH-2".to_owned(),
                material_label: "VCP".to_owned(),
                diameter_m: 0.225,
                length_m: 50.0,
                upstream_invert_m: 13.2,
                downstream_invert_m: 12.7,
                slope: 0.01,
                slope_one_in: Some(100.0),
                cumulative_pe: 120.0,
                pwwf_l_s: 1.47,
                full_capacity_l_s: 45.0,
                velocity_ms: 0.92,
                depth_ratio_d_over_d: 0.14,
                upstream_cover_m: 1.575,
                downstream_cover_m: 1.575,
                upstream_hgl_m: 13.32,
                downstream_hgl_m: 12.82,
            },
            SewerPipeSpan {
                pipe_id: "S-2".to_owned(),
                from_manhole: "MH-2".to_owned(),
                to_manhole: "MH-3".to_owned(),
                material_label: "VCP".to_owned(),
                diameter_m: 0.225,
                length_m: 50.0,
                upstream_invert_m: 11.8,
                downstream_invert_m: 11.3,
                slope: 0.01,
                slope_one_in: Some(100.0),
                cumulative_pe: 200.0,
                pwwf_l_s: 2.38,
                full_capacity_l_s: 45.0,
                velocity_ms: 1.05,
                depth_ratio_d_over_d: 0.18,
                upstream_cover_m: 2.475,
                downstream_cover_m: 2.475,
                upstream_hgl_m: 11.96,
                downstream_hgl_m: 11.48,
            },
        ];

        (manholes, pipes)
    }

    #[test]
    fn builds_sewer_long_section_and_schedule_sheets_with_backdrop_and_7_row_band()
    -> Result<(), DrawError> {
        let (manholes, pipes) = sample_manholes_and_pipes();
        let lsec_spec = SewerLongSectionSheetSpec {
            paper: PaperSize::IsoA1,
            orientation: PaperOrientation::Landscape,
            horizontal_scale: DrawingScale::custom(500.0)?,
            vertical_exaggeration: 5.0,
            elevation_grid_interval_m: 1.0,
            title_block: TitleBlockSpec {
                project_title: "TOWNSHIP SEWERAGE".to_owned(),
                drawing_title: "TRUNK A L-SECTION".to_owned(),
                drawing_no: "C-201".to_owned(),
                revision: "P1".to_owned(),
                ..TitleBlockSpec::default()
            },
        };
        let lsec_input = SewerLongSectionInput {
            line_name: "TRUNK LINE A".to_owned(),
            code_name: "MSIG Vol. 3".to_owned(),
            manholes: manholes.clone(),
            pipes: pipes.clone(),
        };

        let lsec_sheet = build_sewer_long_section_sheet(&lsec_spec, &lsec_input)?;
        let lsec_svg = to_svg(&lsec_sheet)?;
        for expected in [
            "MANHOLE ID",
            "CHAINAGE (m)",
            "GROUND LEVEL (m)",
            "INVERT LEVEL (m)",
            "DEPTH TO INVERT (m)",
            "PIPE DIA / MAT",
            "GRADIENT / LENGTH",
            "BACKDROP DROP 0.90m (S-1)",
            "MH-1",
            "MH-2",
            "MH-3",
        ] {
            assert!(
                lsec_svg.contains(expected),
                "L-section SVG missing expected text '{expected}'"
            );
        }

        let sched_input = SewerManholeScheduleInput {
            project_name: "TOWNSHIP SEWERAGE".to_owned(),
            code_name: "MSIG Vol. 3".to_owned(),
            manholes,
            pipes,
            total_length_m: 100.0,
            total_pe: 250.0,
            outfall_pwwf_l_s: 2.38,
            passes_all_checks: true,
        };
        let sched_sheet = build_sewer_schedule_sheet(
            PaperSize::IsoA3,
            PaperOrientation::Landscape,
            &TitleBlockSpec::default(),
            &sched_input,
        )?;
        let sched_svg = to_svg(&sched_sheet)?;
        assert!(sched_svg.contains("MANHOLE SCHEDULE"));
        assert!(sched_svg.contains("GRAVITY SEWER SCHEDULE"));
        assert!(sched_svg.contains("YES (0.90m)"));
        assert!(sched_svg.contains("STATUS: PASS"));
        Ok(())
    }
}
