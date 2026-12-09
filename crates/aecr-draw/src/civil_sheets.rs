//! Civil engineering plan-and-profile and multi-station cross-section production sheets.
//!
//! Operates on decoupled geometric DTOs so `aecr-draw` stays free of circular dependencies
//! on `aecr-civil`, while producing [`EvaluatedSheet`] instances compatible with `to_svg`,
//! `to_pdf`, `to_pdf_a2b`, and `to_dxf`.

use aecr_pig::RevisionId;
use serde::{Deserialize, Serialize};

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

/// Sampled alignment centerline and elevation data at a single longitudinal station.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ProfileSample {
    /// Longitudinal station chainage in meters (`m`).
    pub chainage_m: f64,
    /// Plan Easting coordinate of the centerline in meters (`m`).
    pub east_m: f64,
    /// Plan Northing coordinate of the centerline in meters (`m`).
    pub north_m: f64,
    /// Existing ground (EG) elevation at centerline in meters (`m`).
    pub existing_elev_m: f64,
    /// Proposed finished grade (PG) elevation at centerline in meters (`m`).
    pub proposed_elev_m: f64,
}

/// Geometric input payload for a civil plan-and-profile production sheet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanProfileInput {
    /// Alignment name displayed in the plan and profile view headers.
    pub alignment_name: String,
    /// Ordered longitudinal centerline samples (strictly increasing `chainage_m`, at least 2).
    pub samples: Vec<ProfileSample>,
    /// Optional left corridor edge polyline in plan `[east_m, north_m]`.
    pub left_corridor_edge: Vec<[f64; 2]>,
    /// Optional right corridor edge polyline in plan `[east_m, north_m]`.
    pub right_corridor_edge: Vec<[f64; 2]>,
}

/// Layout and annotation specification for a civil plan-and-profile production sheet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanProfileSheetSpec {
    /// Target ISO paper size (typically [`PaperSize::IsoA1`] or [`PaperSize::IsoA3`]).
    pub paper: PaperSize,
    /// Sheet orientation (typically [`PaperOrientation::Landscape`]).
    pub orientation: PaperOrientation,
    /// Horizontal plan and profile drawing scale (for example, `1:500` or `1:1000`).
    pub horizontal_scale: DrawingScale,
    /// Vertical exaggeration factor applied to the profile view (for example, `5.0` or `10.0`).
    pub vertical_exaggeration: f64,
    /// Major station tick and data-band interval in meters (for example, `100.0` or `50.0`).
    pub station_tick_interval_m: f64,
    /// Horizontal elevation gridline step in meters for the profile view (for example, `2.0`).
    pub elevation_grid_interval_m: f64,
    /// ISO 7200 title block metadata.
    pub title_block: TitleBlockSpec,
}

/// Cross-section profile data at a single corridor station.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SectionStationData {
    /// Station chainage in meters (`m`).
    pub chainage_m: f64,
    /// Existing ground cross-section vertices `[offset_m, elev_m]` ordered left-to-right.
    pub existing_ground: Vec<[f64; 2]>,
    /// Proposed assembly cross-section vertices `[offset_m, elev_m]` ordered left-to-right.
    pub proposed_section: Vec<[f64; 2]>,
    /// Excavation (cut) cross-sectional area at this station in square meters (`m2`).
    pub cut_area_m2: f64,
    /// Embankment (fill) cross-sectional area at this station in square meters (`m2`).
    pub fill_area_m2: f64,
}

/// Geometric input payload for a multi-station civil cross-section production sheet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrossSectionInput {
    /// Alignment or corridor name displayed in the sheet header.
    pub alignment_name: String,
    /// Ordered station cross-sections laid out across the sheet grid (at least 1).
    pub stations: Vec<SectionStationData>,
}

/// Layout and annotation specification for a multi-station civil cross-section sheet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrossSectionSheetSpec {
    /// Target ISO paper size (typically [`PaperSize::IsoA1`] or [`PaperSize::IsoA3`]).
    pub paper: PaperSize,
    /// Sheet orientation (typically [`PaperOrientation::Landscape`]).
    pub orientation: PaperOrientation,
    /// Nominal cross-section drawing scale (for example, `1:100` or `1:200`).
    pub scale: DrawingScale,
    /// Number of grid columns per sheet (must be `>= 1`).
    pub grid_cols: usize,
    /// Number of grid rows per sheet (must be `>= 1`).
    pub grid_rows: usize,
    /// Horizontal offset gridline interval in meters (for example, `5.0`).
    pub offset_grid_interval_m: f64,
    /// Vertical elevation gridline interval in meters (for example, `1.0` or `2.0`).
    pub elevation_grid_interval_m: f64,
    /// ISO 7200 title block metadata.
    pub title_block: TitleBlockSpec,
}

/// Formats a metric chainage in meters as civil station notation (for example, `0+000`, `0+100`, `1+250`).
#[must_use]
pub fn format_station(chainage_m: f64) -> String {
    if !chainage_m.is_finite() {
        return "0+000".to_owned();
    }
    let sign = if chainage_m < -1e-6 { "-" } else { "" };
    let abs_m = chainage_m.abs();
    let km = (abs_m / 1000.0).floor() as u64;
    let rem = abs_m - (km as f64) * 1000.0;
    let rounded_rem = rem.round();
    if (rem - rounded_rem).abs() < 1e-3 {
        let mut whole = rounded_rem as u64;
        let mut adj_km = km;
        if whole >= 1000 {
            adj_km += 1;
            whole -= 1000;
        }
        format!("{sign}{adj_km}+{whole:03}")
    } else {
        format!("{sign}{km}+{rem:05.1}")
    }
}

/// Builds a civil Plan-and-Profile production sheet with upper plan view, lower exaggerated
/// vertical profile, and a 4-row station/EG/PG/cut-fill data band.
pub fn build_plan_profile_sheet(
    spec: &PlanProfileSheetSpec,
    input: &PlanProfileInput,
) -> Result<EvaluatedSheet, DrawError> {
    validate_plan_profile_inputs(spec, input)?;

    let (width_mm, height_mm) = spec.paper.dimensions_mm(spec.orientation);
    let work_x0 = SHEET_LEFT_MARGIN_MM;
    let work_x1 = width_mm - SHEET_RIGHT_MARGIN_MM;
    let work_y0 = TITLE_BLOCK_CLEARANCE_Y_MM;
    let work_y1 = height_mm - SHEET_TOP_MARGIN_MM;

    if work_x1 - work_x0 < 120.0 || work_y1 - work_y0 < 100.0 {
        return Err(DrawError::InvalidSheet(format!(
            "paper {} ({:?}) is too small for a plan-and-profile layout",
            spec.paper.label(),
            spec.orientation
        )));
    }

    let work_h = work_y1 - work_y0;
    let gap_mm = 6.0;
    let profile_total_h = work_h * 0.52;
    let plan_y0 = work_y0 + profile_total_h + gap_mm;
    let plan_y1 = work_y1;
    let prof_frame_y0 = work_y0;
    let prof_frame_y1 = work_y0 + profile_total_h;

    let mut primitives = Vec::with_capacity(256);

    emit_plan_view(
        &mut primitives,
        spec,
        input,
        [work_x0, plan_y0, work_x1, plan_y1],
    );
    emit_profile_view_and_band(
        &mut primitives,
        spec,
        input,
        [work_x0, prof_frame_y0, work_x1, prof_frame_y1],
    )?;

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

/// Builds a multi-station civil Cross-Section production sheet laid out in a `grid_cols x grid_rows`
/// cell matrix with offset/elevation grids, dashed EG, solid proposed section, and cut/fill callouts.
pub fn build_cross_section_sheet(
    spec: &CrossSectionSheetSpec,
    input: &CrossSectionInput,
) -> Result<EvaluatedSheet, DrawError> {
    validate_cross_section_inputs(spec, input)?;

    let (width_mm, height_mm) = spec.paper.dimensions_mm(spec.orientation);
    let work_x0 = SHEET_LEFT_MARGIN_MM;
    let work_x1 = width_mm - SHEET_RIGHT_MARGIN_MM;
    let work_y0 = TITLE_BLOCK_CLEARANCE_Y_MM;
    let work_y1 = height_mm - SHEET_TOP_MARGIN_MM;

    let header_h = 8.0;
    let grid_y1 = work_y1 - header_h;
    let grid_y0 = work_y0;

    if work_x1 - work_x0 < 100.0 || grid_y1 - grid_y0 < 80.0 {
        return Err(DrawError::InvalidSheet(format!(
            "paper {} ({:?}) is too small for a cross-section grid",
            spec.paper.label(),
            spec.orientation
        )));
    }

    let mut primitives = Vec::with_capacity(input.stations.len() * 64 + 64);

    // Sheet-level cross-section header banner.
    let header_title = if input.alignment_name.trim().is_empty() {
        format!("CROSS SECTIONS - SCALE {}", spec.scale.label())
    } else {
        format!(
            "CROSS SECTIONS - {} (SCALE {})",
            input.alignment_name.trim(),
            spec.scale.label()
        )
    };
    primitives.push(SheetPrimitive::Text {
        pos: [work_x0, work_y1 - 4.5],
        height_mm: 3.4,
        content: header_title,
        layer: DrawingLayer::AnnoText,
        align: TextAlign::Left,
    });

    let gutter_mm = 6.0;
    let cols = spec.grid_cols;
    let rows = spec.grid_rows;
    let cell_w = (work_x1 - work_x0 - gutter_mm * (cols.saturating_sub(1) as f64)) / (cols as f64);
    let cell_h = (grid_y1 - grid_y0 - gutter_mm * (rows.saturating_sub(1) as f64)) / (rows as f64);
    if cell_w < 30.0 || cell_h < 25.0 {
        return Err(DrawError::InvalidSheet(format!(
            "grid {cols}x{rows} produces cells ({cell_w:.1}x{cell_h:.1} mm) too small to legibly plot"
        )));
    }

    for (idx, station) in input.stations.iter().enumerate() {
        let col = idx % cols;
        let row_from_top = idx / cols;
        let cx0 = work_x0 + (col as f64) * (cell_w + gutter_mm);
        let cx1 = cx0 + cell_w;
        let cy1 = grid_y1 - (row_from_top as f64) * (cell_h + gutter_mm);
        let cy0 = cy1 - cell_h;

        emit_cross_section_cell(&mut primitives, spec, station, [cx0, cy0, cx1, cy1]);
    }

    primitives.extend(generate_title_block(
        spec.paper,
        spec.orientation,
        spec.scale,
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

fn validate_plan_profile_inputs(
    spec: &PlanProfileSheetSpec,
    input: &PlanProfileInput,
) -> Result<(), DrawError> {
    if !spec.vertical_exaggeration.is_finite() || spec.vertical_exaggeration <= 0.0 {
        return Err(DrawError::InvalidSheet(format!(
            "vertical_exaggeration must be finite and positive (got {})",
            spec.vertical_exaggeration
        )));
    }
    if !spec.station_tick_interval_m.is_finite() || spec.station_tick_interval_m <= 0.0 {
        return Err(DrawError::InvalidSheet(format!(
            "station_tick_interval_m must be finite and positive (got {})",
            spec.station_tick_interval_m
        )));
    }
    if !spec.elevation_grid_interval_m.is_finite() || spec.elevation_grid_interval_m <= 0.0 {
        return Err(DrawError::InvalidSheet(format!(
            "elevation_grid_interval_m must be finite and positive (got {})",
            spec.elevation_grid_interval_m
        )));
    }
    if input.samples.len() < 2 {
        return Err(DrawError::InvalidSheet(
            "plan-and-profile input requires at least 2 profile samples".to_owned(),
        ));
    }

    let mut prev_ch: Option<f64> = None;
    for (idx, s) in input.samples.iter().enumerate() {
        if !s.chainage_m.is_finite()
            || !s.east_m.is_finite()
            || !s.north_m.is_finite()
            || !s.existing_elev_m.is_finite()
            || !s.proposed_elev_m.is_finite()
        {
            return Err(DrawError::InvalidSheet(format!(
                "profile sample {idx} contains non-finite values"
            )));
        }
        if let Some(prev) = prev_ch
            && s.chainage_m <= prev
        {
            return Err(DrawError::InvalidSheet(format!(
                "profile samples must have strictly increasing chainage_m ({prev} >= {})",
                s.chainage_m
            )));
        }
        prev_ch = Some(s.chainage_m);
    }

    for (name, edge) in [
        ("left_corridor_edge", &input.left_corridor_edge),
        ("right_corridor_edge", &input.right_corridor_edge),
    ] {
        for &[e, n] in edge {
            if !e.is_finite() || !n.is_finite() {
                return Err(DrawError::InvalidSheet(format!(
                    "{name} contains non-finite coordinate"
                )));
            }
        }
    }

    Ok(())
}

fn validate_cross_section_inputs(
    spec: &CrossSectionSheetSpec,
    input: &CrossSectionInput,
) -> Result<(), DrawError> {
    if spec.grid_cols == 0 || spec.grid_rows == 0 {
        return Err(DrawError::InvalidSheet(
            "cross-section grid_cols and grid_rows must be >= 1".to_owned(),
        ));
    }
    if !spec.offset_grid_interval_m.is_finite() || spec.offset_grid_interval_m <= 0.0 {
        return Err(DrawError::InvalidSheet(format!(
            "offset_grid_interval_m must be finite and positive (got {})",
            spec.offset_grid_interval_m
        )));
    }
    if !spec.elevation_grid_interval_m.is_finite() || spec.elevation_grid_interval_m <= 0.0 {
        return Err(DrawError::InvalidSheet(format!(
            "elevation_grid_interval_m must be finite and positive (got {})",
            spec.elevation_grid_interval_m
        )));
    }
    if input.stations.is_empty() {
        return Err(DrawError::InvalidSheet(
            "cross-section input requires at least 1 station".to_owned(),
        ));
    }
    let capacity = spec.grid_cols.saturating_mul(spec.grid_rows);
    if input.stations.len() > capacity {
        return Err(DrawError::InvalidSheet(format!(
            "cross-section input has {} stations, exceeding {}x{} grid capacity ({capacity})",
            input.stations.len(),
            spec.grid_cols,
            spec.grid_rows
        )));
    }
    for (idx, st) in input.stations.iter().enumerate() {
        if !st.chainage_m.is_finite()
            || !st.cut_area_m2.is_finite()
            || st.cut_area_m2 < 0.0
            || !st.fill_area_m2.is_finite()
            || st.fill_area_m2 < 0.0
        {
            return Err(DrawError::InvalidSheet(format!(
                "cross-section station {idx} has invalid chainage or negative/non-finite cut/fill area"
            )));
        }
        if st.existing_ground.len() < 2 || st.proposed_section.len() < 2 {
            return Err(DrawError::InvalidSheet(format!(
                "cross-section station {idx} requires at least 2 existing_ground and 2 proposed_section points"
            )));
        }
        for &[off, elev] in st.existing_ground.iter().chain(st.proposed_section.iter()) {
            if !off.is_finite() || !elev.is_finite() {
                return Err(DrawError::InvalidSheet(format!(
                    "cross-section station {idx} contains non-finite vertex"
                )));
            }
        }
    }
    Ok(())
}

fn emit_plan_view(
    out: &mut Vec<SheetPrimitive>,
    spec: &PlanProfileSheetSpec,
    input: &PlanProfileInput,
    frame: [f64; 4],
) {
    let [fx0, fy0, fx1, fy1] = frame;
    push_rect(out, fx0, fy0, fx1, fy1, DrawingLayer::WallElev);

    let title = if input.alignment_name.trim().is_empty() {
        "PLAN VIEW".to_owned()
    } else {
        format!("PLAN VIEW - {}", input.alignment_name.trim())
    };
    out.push(SheetPrimitive::Text {
        pos: [fx0 + 4.0, fy1 - 5.5],
        height_mm: 3.0,
        content: title,
        layer: DrawingLayer::AnnoText,
        align: TextAlign::Left,
    });
    out.push(SheetPrimitive::Text {
        pos: [fx0 + 4.0, fy0 + 3.0],
        height_mm: 2.3,
        content: format!("SCALE {}", spec.horizontal_scale.label()),
        layer: DrawingLayer::AnnoText,
        align: TextAlign::Left,
    });

    // Compute world bounding box across centerline and optional corridor edges.
    let mut min_e = f64::INFINITY;
    let mut max_e = f64::NEG_INFINITY;
    let mut min_n = f64::INFINITY;
    let mut max_n = f64::NEG_INFINITY;
    for s in &input.samples {
        min_e = min_e.min(s.east_m);
        max_e = max_e.max(s.east_m);
        min_n = min_n.min(s.north_m);
        max_n = max_n.max(s.north_m);
    }
    for &[e, n] in input
        .left_corridor_edge
        .iter()
        .chain(input.right_corridor_edge.iter())
    {
        min_e = min_e.min(e);
        max_e = max_e.max(e);
        min_n = min_n.min(n);
        max_n = max_n.max(n);
    }

    let pad_x = 12.0;
    let pad_bottom = 10.0;
    let pad_top = 12.0;
    let plot_w = (fx1 - fx0 - 2.0 * pad_x).max(10.0);
    let plot_h = (fy1 - fy0 - pad_bottom - pad_top).max(10.0);
    let span_e = (max_e - min_e).max(1.0);
    let span_n = (max_n - min_n).max(1.0);

    // Uniform scale so plan geometry keeps true aspect ratio; cap to fit frame cleanly.
    let nominal_mm_per_m = spec.horizontal_scale.mm_per_meter();
    let fit_mm_per_m = (plot_w / span_e).min(plot_h / span_n);
    let mm_per_m = nominal_mm_per_m.min(fit_mm_per_m);

    let mid_e = 0.5 * (min_e + max_e);
    let mid_n = 0.5 * (min_n + max_n);
    let center_x = 0.5 * (fx0 + fx1);
    let center_y = fy0 + pad_bottom + 0.5 * plot_h;

    let to_sheet = |e: f64, n: f64| -> [f64; 2] {
        [
            center_x + (e - mid_e) * mm_per_m,
            center_y + (n - mid_n) * mm_per_m,
        ]
    };

    // Corridor edges.
    for edge in [&input.left_corridor_edge, &input.right_corridor_edge] {
        for pair in edge.windows(2) {
            out.push(SheetPrimitive::Line {
                a: to_sheet(pair[0][0], pair[0][1]),
                b: to_sheet(pair[1][0], pair[1][1]),
                layer: DrawingLayer::WallElev,
            });
        }
    }

    // Alignment centerline (Center linetype via DrawingLayer::Grid).
    for pair in input.samples.windows(2) {
        out.push(SheetPrimitive::Line {
            a: to_sheet(pair[0].east_m, pair[0].north_m),
            b: to_sheet(pair[1].east_m, pair[1].north_m),
            layer: DrawingLayer::Grid,
        });
    }

    // Station ticks and labels along centerline.
    let ticks = collect_station_ticks(&input.samples, spec.station_tick_interval_m);
    for ch in ticks {
        if let Some((e, n, de, dn)) = interpolate_plan_pose(&input.samples, ch) {
            let p = to_sheet(e, n);
            let len = de.hypot(dn);
            let (nx, ny) = if len > 1e-12 {
                (-dn / len, de / len)
            } else {
                (0.0, 1.0)
            };
            let tick_half_mm = 2.4;
            out.push(SheetPrimitive::Line {
                a: [p[0] - nx * tick_half_mm, p[1] - ny * tick_half_mm],
                b: [p[0] + nx * tick_half_mm, p[1] + ny * tick_half_mm],
                layer: DrawingLayer::Dim,
            });
            let label_pos = [p[0] + nx * 5.0, p[1] + ny * 5.0];
            out.push(SheetPrimitive::Text {
                pos: [
                    label_pos[0].clamp(fx0 + 10.0, fx1 - 10.0),
                    label_pos[1].clamp(fy0 + 4.0, fy1 - 8.0),
                ],
                height_mm: 2.1,
                content: format_station(ch),
                layer: DrawingLayer::AnnoText,
                align: TextAlign::Center,
            });
        }
    }

    // North arrow in top-right corner of plan frame.
    emit_north_arrow(out, [fx1 - 14.0, fy1 - 15.0], 6.5);
}

fn emit_north_arrow(out: &mut Vec<SheetPrimitive>, center: [f64; 2], radius_mm: f64) {
    let [cx, cy] = center;
    out.push(SheetPrimitive::Circle {
        center,
        radius: radius_mm,
        layer: DrawingLayer::Dim,
    });
    // Shaft.
    out.push(SheetPrimitive::Line {
        a: [cx, cy - radius_mm * 0.85],
        b: [cx, cy + radius_mm * 0.85],
        layer: DrawingLayer::AnnoText,
    });
    // Filled north arrowhead triangle.
    let tip = [cx, cy + radius_mm * 0.85];
    let left_wing = [cx - radius_mm * 0.35, cy + radius_mm * 0.15];
    let right_wing = [cx + radius_mm * 0.35, cy + radius_mm * 0.15];
    out.push(SheetPrimitive::Polygon {
        rings: vec![vec![tip, left_wing, right_wing]],
        layer: DrawingLayer::AnnoText,
        fill: true,
    });
    out.push(SheetPrimitive::Text {
        pos: [cx, cy + radius_mm + 1.8],
        height_mm: 2.6,
        content: "N".to_owned(),
        layer: DrawingLayer::AnnoText,
        align: TextAlign::Center,
    });
}

fn emit_profile_view_and_band(
    out: &mut Vec<SheetPrimitive>,
    spec: &PlanProfileSheetSpec,
    input: &PlanProfileInput,
    frame: [f64; 4],
) -> Result<(), DrawError> {
    let [fx0, fy0, fx1, fy1] = frame;
    push_rect(out, fx0, fy0, fx1, fy1, DrawingLayer::WallElev);

    let band_row_h = 5.5;
    let band_h = band_row_h * 4.0; // Station, EG, PG, Cut/Fill
    let label_col_w = 34.0;
    let right_pad = 8.0;
    let header_h = 9.0;

    let plot_x0 = fx0 + label_col_w;
    let plot_x1 = fx1 - right_pad;
    let plot_y0 = fy0 + band_h;
    let plot_y1 = fy1 - header_h;

    if plot_x1 - plot_x0 < 40.0 || plot_y1 - plot_y0 < 20.0 {
        return Err(DrawError::InvalidSheet(
            "profile frame is too small for plot area and data band".to_owned(),
        ));
    }

    let v_scale_denom = spec.horizontal_scale.denominator() / spec.vertical_exaggeration;
    let v_scale = DrawingScale::custom(v_scale_denom)?;
    let prof_title = format!(
        "PROFILE VIEW - {} (H {} / V {}, {:.1}x VERT EXAG)",
        input.alignment_name.trim(),
        spec.horizontal_scale.label(),
        v_scale.label(),
        spec.vertical_exaggeration
    );
    out.push(SheetPrimitive::Text {
        pos: [fx0 + 4.0, fy1 - 5.5],
        height_mm: 2.8,
        content: prof_title,
        layer: DrawingLayer::AnnoText,
        align: TextAlign::Left,
    });

    // Legend in top-right of profile header.
    let leg_y = fy1 - 4.5;
    out.push(SheetPrimitive::Line {
        a: [fx1 - 68.0, leg_y],
        b: [fx1 - 58.0, leg_y],
        layer: DrawingLayer::WallHidn,
    });
    out.push(SheetPrimitive::Text {
        pos: [fx1 - 56.5, leg_y - 1.0],
        height_mm: 2.0,
        content: "EG".to_owned(),
        layer: DrawingLayer::AnnoText,
        align: TextAlign::Left,
    });
    out.push(SheetPrimitive::Line {
        a: [fx1 - 42.0, leg_y],
        b: [fx1 - 32.0, leg_y],
        layer: DrawingLayer::WallCut,
    });
    out.push(SheetPrimitive::Text {
        pos: [fx1 - 30.5, leg_y - 1.0],
        height_mm: 2.0,
        content: "PG".to_owned(),
        layer: DrawingLayer::AnnoText,
        align: TextAlign::Left,
    });

    let ch_start = input.samples.first().map_or(0.0, |s| s.chainage_m);
    let ch_end = input.samples.last().map_or(1.0, |s| s.chainage_m);
    let ch_span = (ch_end - ch_start).max(1e-6);

    let mut min_elev = f64::INFINITY;
    let mut max_elev = f64::NEG_INFINITY;
    for s in &input.samples {
        min_elev = min_elev.min(s.existing_elev_m).min(s.proposed_elev_m);
        max_elev = max_elev.max(s.existing_elev_m).max(s.proposed_elev_m);
    }

    let step_z = spec.elevation_grid_interval_m;
    let z_lo = (min_elev / step_z).floor() * step_z - step_z;
    let z_hi = (max_elev / step_z).ceil() * step_z + step_z;
    let z_span = (z_hi - z_lo).max(step_z);

    let plot_w = plot_x1 - plot_x0;
    let plot_h = plot_y1 - plot_y0;
    let mm_per_m_x = plot_w / ch_span;
    let desired_mm_per_m_y = mm_per_m_x * spec.vertical_exaggeration;
    let max_fit_mm_per_m_y = plot_h / z_span;
    let mm_per_m_y = desired_mm_per_m_y.min(max_fit_mm_per_m_y);
    let used_h = z_span * mm_per_m_y;
    let z_origin_y = plot_y0 + 0.5 * (plot_h - used_h);

    let to_prof = |ch: f64, z: f64| -> [f64; 2] {
        [
            plot_x0 + (ch - ch_start) * mm_per_m_x,
            z_origin_y + (z - z_lo) * mm_per_m_y,
        ]
    };

    // Plot area border.
    push_rect(
        out,
        plot_x0,
        plot_y0,
        plot_x1,
        plot_y1,
        DrawingLayer::WallElev,
    );

    // Horizontal elevation gridlines and labels.
    let n_z_lines = ((z_hi - z_lo) / step_z).round().max(1.0) as usize;
    let z_stride = (n_z_lines / 12).max(1);
    let needs_two_decimals = (step_z * 10.0 - (step_z * 10.0).round()).abs() > 1e-6;
    for k in (0..=n_z_lines).step_by(z_stride) {
        let z = z_lo + (k as f64) * step_z;
        let y = z_origin_y + (z - z_lo) * mm_per_m_y;
        if y >= plot_y0 - 1e-6 && y <= plot_y1 + 1e-6 {
            out.push(SheetPrimitive::Line {
                a: [plot_x0, y],
                b: [plot_x1, y],
                layer: DrawingLayer::Hatch,
            });
            let z_label = if needs_two_decimals {
                format!("{z:.2} m")
            } else {
                format!("{z:.1} m")
            };
            out.push(SheetPrimitive::Text {
                pos: [plot_x0 - 2.0, y - 0.8],
                height_mm: 2.0,
                content: z_label,
                layer: DrawingLayer::AnnoText,
                align: TextAlign::Right,
            });
        }
    }

    // Vertical station gridlines.
    let ticks = collect_station_ticks(&input.samples, spec.station_tick_interval_m);
    for &ch in &ticks {
        let x = plot_x0 + (ch - ch_start) * mm_per_m_x;
        out.push(SheetPrimitive::Line {
            a: [x, plot_y0],
            b: [x, plot_y1],
            layer: DrawingLayer::Hatch,
        });
    }

    // Existing Ground (EG) dashed line (WallHidn has LineType::Dashed).
    for pair in input.samples.windows(2) {
        out.push(SheetPrimitive::Line {
            a: to_prof(pair[0].chainage_m, pair[0].existing_elev_m),
            b: to_prof(pair[1].chainage_m, pair[1].existing_elev_m),
            layer: DrawingLayer::WallHidn,
        });
    }

    // Proposed Grade (PG) solid heavy line (WallCut has LineType::Continuous 0.50 mm).
    for pair in input.samples.windows(2) {
        out.push(SheetPrimitive::Line {
            a: to_prof(pair[0].chainage_m, pair[0].proposed_elev_m),
            b: to_prof(pair[1].chainage_m, pair[1].proposed_elev_m),
            layer: DrawingLayer::WallCut,
        });
    }

    // Bottom 4-row data band: STATION | EG ELEV | PG ELEV | CUT/FILL.
    let row_labels = ["CUT/FILL (m)", "PG ELEV (m)", "EG ELEV (m)", "STATION"];
    for (row_idx, &label) in row_labels.iter().enumerate() {
        let ry0 = fy0 + (row_idx as f64) * band_row_h;
        let ry1 = ry0 + band_row_h;
        out.push(SheetPrimitive::Line {
            a: [fx0, ry1],
            b: [fx1, ry1],
            layer: DrawingLayer::WallElev,
        });
        out.push(SheetPrimitive::Text {
            pos: [fx0 + 2.5, ry0 + 1.8],
            height_mm: 1.9,
            content: label.to_owned(),
            layer: DrawingLayer::AnnoText,
            align: TextAlign::Left,
        });
    }
    // Divider between label column and data columns.
    out.push(SheetPrimitive::Line {
        a: [plot_x0, fy0],
        b: [plot_x0, plot_y0],
        layer: DrawingLayer::WallElev,
    });

    // Populate data band entries at station ticks, skipping ticks closer than 14 mm to prevent overlap.
    let mut last_label_x = f64::NEG_INFINITY;
    for &ch in &ticks {
        let x = plot_x0 + (ch - ch_start) * mm_per_m_x;
        if x - last_label_x < 14.0 && (ch - ch_end).abs() > 1e-6 {
            continue;
        }
        last_label_x = x;

        out.push(SheetPrimitive::Line {
            a: [x, fy0],
            b: [x, plot_y0],
            layer: DrawingLayer::Hatch,
        });

        if let Some((eg, pg)) = interpolate_profile_elevations(&input.samples, ch) {
            let delta = pg - eg;
            let values = [
                format!("{delta:+.2}"),
                format!("{pg:.2}"),
                format!("{eg:.2}"),
                format_station(ch),
            ];
            let (text_x, align) = if (ch - ch_start).abs() <= 1e-6 {
                (x + 1.5, TextAlign::Left)
            } else if (ch - ch_end).abs() <= 1e-6 {
                (x - 1.5, TextAlign::Right)
            } else {
                (x, TextAlign::Center)
            };
            for (row_idx, val) in values.into_iter().enumerate() {
                let ry = fy0 + (row_idx as f64) * band_row_h + 1.8;
                out.push(SheetPrimitive::Text {
                    pos: [text_x, ry],
                    height_mm: 1.8,
                    content: val,
                    layer: DrawingLayer::AnnoText,
                    align,
                });
            }
        }
    }

    Ok(())
}

fn emit_cross_section_cell(
    out: &mut Vec<SheetPrimitive>,
    spec: &CrossSectionSheetSpec,
    station: &SectionStationData,
    cell: [f64; 4],
) {
    let [cx0, cy0, cx1, cy1] = cell;
    push_rect(out, cx0, cy0, cx1, cy1, DrawingLayer::WallElev);

    let header_h = 6.5;
    let footer_h = 9.5;
    let left_pad = 13.0;
    let right_pad = 4.0;

    let plot_x0 = cx0 + left_pad;
    let plot_x1 = cx1 - right_pad;
    let plot_y0 = cy0 + footer_h;
    let plot_y1 = cy1 - header_h;

    // Station title at top of cell.
    out.push(SheetPrimitive::Text {
        pos: [0.5 * (cx0 + cx1), cy1 - 4.5],
        height_mm: 2.5,
        content: format!("STA {}", format_station(station.chainage_m)),
        layer: DrawingLayer::AnnoText,
        align: TextAlign::Center,
    });

    // Cut/Fill area callout at bottom of cell.
    out.push(SheetPrimitive::Text {
        pos: [0.5 * (cx0 + cx1), cy0 + 2.2],
        height_mm: 2.0,
        content: format!(
            "CUT: {:.2} m2   FILL: {:.2} m2",
            station.cut_area_m2, station.fill_area_m2
        ),
        layer: DrawingLayer::AnnoText,
        align: TextAlign::Center,
    });

    let mut min_off = f64::INFINITY;
    let mut max_off = f64::NEG_INFINITY;
    let mut min_z = f64::INFINITY;
    let mut max_z = f64::NEG_INFINITY;
    for &[off, z] in station
        .existing_ground
        .iter()
        .chain(station.proposed_section.iter())
    {
        min_off = min_off.min(off);
        max_off = max_off.max(off);
        min_z = min_z.min(z);
        max_z = max_z.max(z);
    }

    let step_x = spec.offset_grid_interval_m;
    let step_z = spec.elevation_grid_interval_m;
    let off_lo = (min_off / step_x).floor() * step_x;
    let off_hi = (max_off / step_x).ceil() * step_x;
    let z_lo = (min_z / step_z).floor() * step_z;
    let z_hi = (max_z / step_z).ceil() * step_z + step_z;

    let off_span = (off_hi - off_lo).max(step_x);
    let z_span = (z_hi - z_lo).max(step_z);

    let plot_w = (plot_x1 - plot_x0).max(10.0);
    let plot_h = (plot_y1 - plot_y0).max(10.0);
    let sx = plot_w / off_span;
    let sy = plot_h / z_span;

    let to_cell = |off: f64, z: f64| -> [f64; 2] {
        [plot_x0 + (off - off_lo) * sx, plot_y0 + (z - z_lo) * sy]
    };

    push_rect(
        out,
        plot_x0,
        plot_y0,
        plot_x1,
        plot_y1,
        DrawingLayer::WallElev,
    );

    // Offset gridlines and axis labels.
    let n_x = ((off_hi - off_lo) / step_x).round().max(1.0) as usize;
    let x_stride = (n_x / 8).max(1);
    for k in (0..=n_x).step_by(x_stride) {
        let off = off_lo + (k as f64) * step_x;
        let x = plot_x0 + (off - off_lo) * sx;
        let layer = if off.abs() < 1e-6 {
            DrawingLayer::Grid
        } else {
            DrawingLayer::Hatch
        };
        out.push(SheetPrimitive::Line {
            a: [x, plot_y0],
            b: [x, plot_y1],
            layer,
        });
        let lbl = if off.abs() < 1e-6 {
            "CL".to_owned()
        } else {
            format!("{off:+.0}")
        };
        out.push(SheetPrimitive::Text {
            pos: [x, plot_y0 - 3.3],
            height_mm: 1.7,
            content: lbl,
            layer: DrawingLayer::AnnoText,
            align: TextAlign::Center,
        });
    }

    // Elevation gridlines and axis labels.
    let n_z = ((z_hi - z_lo) / step_z).round().max(1.0) as usize;
    let z_stride = (n_z / 6).max(1);
    for k in (0..=n_z).step_by(z_stride) {
        let z = z_lo + (k as f64) * step_z;
        let y = plot_y0 + (z - z_lo) * sy;
        out.push(SheetPrimitive::Line {
            a: [plot_x0, y],
            b: [plot_x1, y],
            layer: DrawingLayer::Hatch,
        });
        out.push(SheetPrimitive::Text {
            pos: [plot_x0 - 1.5, y - 0.7],
            height_mm: 1.7,
            content: format!("{z:.1}"),
            layer: DrawingLayer::AnnoText,
            align: TextAlign::Right,
        });
    }

    // Dashed Existing Ground (EG) cross-section.
    for pair in station.existing_ground.windows(2) {
        out.push(SheetPrimitive::Line {
            a: to_cell(pair[0][0], pair[0][1]),
            b: to_cell(pair[1][0], pair[1][1]),
            layer: DrawingLayer::WallHidn,
        });
    }

    // Solid Proposed Assembly cross-section.
    for pair in station.proposed_section.windows(2) {
        out.push(SheetPrimitive::Line {
            a: to_cell(pair[0][0], pair[0][1]),
            b: to_cell(pair[1][0], pair[1][1]),
            layer: DrawingLayer::WallCut,
        });
    }
}

fn collect_station_ticks(samples: &[ProfileSample], interval_m: f64) -> Vec<f64> {
    let Some(first) = samples.first() else {
        return Vec::new();
    };
    let Some(last) = samples.last() else {
        return Vec::new();
    };
    let start = first.chainage_m;
    let end = last.chainage_m;
    let mut ticks = vec![start];
    let first_mult = ((start / interval_m).floor() + 1.0) * interval_m;
    let mut ch = first_mult;
    while ch < end - 1e-6 {
        ticks.push(ch);
        ch += interval_m;
    }
    if (end - *ticks.last().unwrap_or(&start)).abs() > 1e-6 {
        ticks.push(end);
    }
    ticks
}

fn interpolate_plan_pose(samples: &[ProfileSample], ch: f64) -> Option<(f64, f64, f64, f64)> {
    let first = samples.first()?;
    if samples.len() == 1 || ch <= first.chainage_m {
        let next = samples.get(1).unwrap_or(first);
        return Some((
            first.east_m,
            first.north_m,
            next.east_m - first.east_m,
            next.north_m - first.north_m,
        ));
    }
    let last = samples.last()?;
    if ch >= last.chainage_m {
        let prev = samples.get(samples.len().saturating_sub(2)).unwrap_or(last);
        return Some((
            last.east_m,
            last.north_m,
            last.east_m - prev.east_m,
            last.north_m - prev.north_m,
        ));
    }
    let idx = samples.partition_point(|s| s.chainage_m < ch);
    let a = samples.get(idx.saturating_sub(1))?;
    let b = samples.get(idx)?;
    let span = (b.chainage_m - a.chainage_m).max(1e-12);
    let t = ((ch - a.chainage_m) / span).clamp(0.0, 1.0);
    Some((
        a.east_m + t * (b.east_m - a.east_m),
        a.north_m + t * (b.north_m - a.north_m),
        b.east_m - a.east_m,
        b.north_m - a.north_m,
    ))
}

fn interpolate_profile_elevations(samples: &[ProfileSample], ch: f64) -> Option<(f64, f64)> {
    let first = samples.first()?;
    if samples.len() == 1 || ch <= first.chainage_m {
        return Some((first.existing_elev_m, first.proposed_elev_m));
    }
    let last = samples.last()?;
    if ch >= last.chainage_m {
        return Some((last.existing_elev_m, last.proposed_elev_m));
    }
    let idx = samples.partition_point(|s| s.chainage_m < ch);
    let a = samples.get(idx.saturating_sub(1))?;
    let b = samples.get(idx)?;
    let span = (b.chainage_m - a.chainage_m).max(1e-12);
    let t = ((ch - a.chainage_m) / span).clamp(0.0, 1.0);
    Some((
        a.existing_elev_m + t * (b.existing_elev_m - a.existing_elev_m),
        a.proposed_elev_m + t * (b.proposed_elev_m - a.proposed_elev_m),
    ))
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
        CrossSectionInput, CrossSectionSheetSpec, PlanProfileInput, PlanProfileSheetSpec,
        ProfileSample, SectionStationData, build_cross_section_sheet, build_plan_profile_sheet,
        format_station,
    };
    use crate::error::DrawError;
    use crate::export_dxf::{DxfVersion, to_dxf};
    use crate::export_pdf::to_pdf;
    use crate::export_svg::to_svg;
    use crate::layers::DrawingLayer;
    use crate::paper::{DrawingScale, PaperOrientation, PaperSize, SheetPrimitive, TitleBlockSpec};

    fn civil_title_block(title: &str, drawing_no: &str) -> TitleBlockSpec {
        TitleBlockSpec {
            project_title: "HIGHWAY CORRIDOR UPGRADE".to_owned(),
            drawing_title: title.to_owned(),
            drawing_no: drawing_no.to_owned(),
            revision: "P1".to_owned(),
            authority: "PUBLIC WORKS DEPT".to_owned(),
            designer_name: "A. RAHMAN, PE".to_owned(),
            designer_reg_no: "PE-9012".to_owned(),
            date_iso: "2026-12-07".to_owned(),
            client_name: "INFRASTRUCTURE AUTHORITY".to_owned(),
            sheet_index: "1 OF 4".to_owned(),
        }
    }

    #[test]
    fn format_station_handles_zero_major_and_fractional_chainages() {
        assert_eq!(format_station(0.0), "0+000");
        assert_eq!(format_station(100.0), "0+100");
        assert_eq!(format_station(1250.0), "1+250");
        assert_eq!(format_station(50.5), "0+050.5");
    }

    #[test]
    fn plan_profile_sheet_builds_and_exports_svg_pdf_and_dxf_r2018() -> Result<(), DrawError> {
        let samples = vec![
            ProfileSample {
                chainage_m: 0.0,
                east_m: 1000.0,
                north_m: 2000.0,
                existing_elev_m: 25.0,
                proposed_elev_m: 25.5,
            },
            ProfileSample {
                chainage_m: 100.0,
                east_m: 1100.0,
                north_m: 2010.0,
                existing_elev_m: 26.8,
                proposed_elev_m: 26.2,
            },
            ProfileSample {
                chainage_m: 200.0,
                east_m: 1200.0,
                north_m: 2035.0,
                existing_elev_m: 28.1,
                proposed_elev_m: 27.4,
            },
            ProfileSample {
                chainage_m: 300.0,
                east_m: 1295.0,
                north_m: 2070.0,
                existing_elev_m: 27.2,
                proposed_elev_m: 28.0,
            },
        ];

        let left_edge: Vec<[f64; 2]> = samples
            .iter()
            .map(|s| [s.east_m, s.north_m + 7.0])
            .collect();
        let right_edge: Vec<[f64; 2]> = samples
            .iter()
            .map(|s| [s.east_m, s.north_m - 7.0])
            .collect();

        let input = PlanProfileInput {
            alignment_name: "MAIN ACCESS ROAD".to_owned(),
            samples,
            left_corridor_edge: left_edge,
            right_corridor_edge: right_edge,
        };
        let spec = PlanProfileSheetSpec {
            paper: PaperSize::IsoA1,
            orientation: PaperOrientation::Landscape,
            horizontal_scale: DrawingScale::custom(500.0)?,
            vertical_exaggeration: 10.0,
            station_tick_interval_m: 100.0,
            elevation_grid_interval_m: 1.0,
            title_block: civil_title_block("PLAN AND PROFILE CH 0+000 TO 0+300", "C-101"),
        };

        let sheet = build_plan_profile_sheet(&spec, &input)?;
        assert_eq!(sheet.paper, PaperSize::IsoA1);

        // Check EG dashed (WallHidn), PG solid (WallCut), centerline (Grid), station labels, and North arrow.
        assert!(sheet.primitives.iter().any(|p| matches!(
            p,
            SheetPrimitive::Line {
                layer: DrawingLayer::WallHidn,
                ..
            }
        )));
        assert!(sheet.primitives.iter().any(|p| matches!(
            p,
            SheetPrimitive::Line {
                layer: DrawingLayer::WallCut,
                ..
            }
        )));
        assert!(sheet.primitives.iter().any(|p| matches!(
            p,
            SheetPrimitive::Line {
                layer: DrawingLayer::Grid,
                ..
            }
        )));
        assert!(
            sheet.primitives.iter().any(|p| {
                matches!(p, SheetPrimitive::Text { content, .. } if content == "0+100")
            })
        );
        assert!(
            sheet
                .primitives
                .iter()
                .any(|p| { matches!(p, SheetPrimitive::Text { content, .. } if content == "N") })
        );
        assert!(sheet.primitives.iter().any(|p| {
            matches!(p, SheetPrimitive::Text { content, .. } if content == "CUT/FILL (m)")
        }));

        let svg = to_svg(&sheet)?;
        assert!(svg.contains("<svg"));
        assert!(svg.contains("0+100"));
        assert!(svg.contains("10.0x VERT EXAG"));

        let pdf = to_pdf(&sheet)?;
        assert!(pdf.starts_with(b"%PDF-1.4\n"));

        let dxf = to_dxf(&sheet, DxfVersion::R2018)?;
        assert!(dxf.contains("AC1032"));
        assert!(dxf.contains("0+100"));
        Ok(())
    }

    #[test]
    fn cross_section_sheet_builds_grid_and_exports_svg_pdf_and_dxf_r2018() -> Result<(), DrawError>
    {
        let make_station = |ch: f64, base_z: f64, cut: f64, fill: f64| SectionStationData {
            chainage_m: ch,
            existing_ground: vec![
                [-12.0, base_z + 0.8],
                [-6.0, base_z + 0.3],
                [0.0, base_z],
                [6.0, base_z - 0.2],
                [12.0, base_z - 0.5],
            ],
            proposed_section: vec![
                [-10.0, base_z + 0.5],
                [-3.5, base_z + 0.4],
                [0.0, base_z + 0.5],
                [3.5, base_z + 0.4],
                [10.0, base_z - 0.3],
            ],
            cut_area_m2: cut,
            fill_area_m2: fill,
        };

        let input = CrossSectionInput {
            alignment_name: "MAIN ACCESS ROAD".to_owned(),
            stations: vec![
                make_station(0.0, 25.0, 1.25, 3.40),
                make_station(50.0, 25.6, 2.10, 2.85),
                make_station(100.0, 26.2, 4.50, 0.90),
                make_station(150.0, 26.8, 0.75, 5.10),
                make_station(200.0, 27.1, 1.80, 2.20),
                make_station(250.0, 27.5, 3.00, 1.40),
            ],
        };
        let spec = CrossSectionSheetSpec {
            paper: PaperSize::IsoA3,
            orientation: PaperOrientation::Landscape,
            scale: DrawingScale::scale_1_100(),
            grid_cols: 3,
            grid_rows: 2,
            offset_grid_interval_m: 5.0,
            elevation_grid_interval_m: 1.0,
            title_block: civil_title_block("CROSS SECTIONS CH 0+000 TO 0+250", "C-201"),
        };

        let sheet = build_cross_section_sheet(&spec, &input)?;
        assert_eq!(sheet.paper, PaperSize::IsoA3);

        assert!(sheet.primitives.iter().any(|p| {
            matches!(p, SheetPrimitive::Text { content, .. } if content == "STA 0+250")
        }));
        assert!(sheet.primitives.iter().any(|p| {
            matches!(p, SheetPrimitive::Text { content, .. } if content.contains("CUT: 4.50 m2"))
        }));

        let svg = to_svg(&sheet)?;
        assert!(svg.contains("<svg"));
        assert!(svg.contains("STA 0+000"));
        assert!(svg.contains("STA 0+250"));

        let pdf = to_pdf(&sheet)?;
        assert!(pdf.starts_with(b"%PDF-1.4\n"));

        let dxf = to_dxf(&sheet, DxfVersion::R2018)?;
        assert!(dxf.contains("AC1032"));
        assert!(dxf.contains("STA 0+150"));
        Ok(())
    }

    #[test]
    fn civil_sheet_builders_reject_invalid_inputs() -> Result<(), DrawError> {
        let bad_pp_spec = PlanProfileSheetSpec {
            paper: PaperSize::IsoA3,
            orientation: PaperOrientation::Landscape,
            horizontal_scale: DrawingScale::custom(500.0)?,
            vertical_exaggeration: 0.0,
            station_tick_interval_m: 100.0,
            elevation_grid_interval_m: 1.0,
            title_block: civil_title_block("BAD", "C-000"),
        };
        let pp_input = PlanProfileInput {
            alignment_name: "TEST".to_owned(),
            samples: vec![ProfileSample {
                chainage_m: 0.0,
                east_m: 0.0,
                north_m: 0.0,
                existing_elev_m: 10.0,
                proposed_elev_m: 10.0,
            }],
            left_corridor_edge: Vec::new(),
            right_corridor_edge: Vec::new(),
        };
        assert!(matches!(
            build_plan_profile_sheet(&bad_pp_spec, &pp_input),
            Err(DrawError::InvalidSheet(_))
        ));

        let cs_spec = CrossSectionSheetSpec {
            paper: PaperSize::IsoA3,
            orientation: PaperOrientation::Landscape,
            scale: DrawingScale::scale_1_100(),
            grid_cols: 2,
            grid_rows: 2,
            offset_grid_interval_m: 5.0,
            elevation_grid_interval_m: 1.0,
            title_block: civil_title_block("BAD CS", "C-001"),
        };
        let empty_cs = CrossSectionInput {
            alignment_name: "TEST".to_owned(),
            stations: Vec::new(),
        };
        assert!(matches!(
            build_cross_section_sheet(&cs_spec, &empty_cs),
            Err(DrawError::InvalidSheet(_))
        ));
        Ok(())
    }
}
