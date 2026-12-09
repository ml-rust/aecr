//! Automated door and window schedules with deterministic type grouping and vector thumbnails
//! (elevation, horizontal plan section, and vertical section) in both sheet primitives and SVG.

use std::collections::BTreeMap;
use std::f64::consts::FRAC_PI_2;

use aecr_arch::{DoorSwing, OpeningKind, OpeningSpec, WallSpec};
use aecr_pig::RevisionId;
use serde::{Deserialize, Serialize};

use crate::error::DrawError;
use crate::export_svg::primitives_to_svg_fragment;
use crate::layers::DrawingLayer;
use crate::paper::{
    DrawingScale, PaperOrientation, PaperSize, SheetPrimitive, TextAlign, TitleBlockSpec,
    generate_title_block,
};
use crate::schedule::{ScheduleColumn, ScheduleRow, ScheduleTable, ScheduleValue};
use crate::sheet::{EvaluatedSheet, validate_evaluated_sheet};

const SHEET_LEFT_MARGIN_MM: f64 = 24.0;
const SHEET_RIGHT_MARGIN_MM: f64 = 14.0;
const SHEET_TOP_MARGIN_MM: f64 = 14.0;
const TITLE_BLOCK_CLEARANCE_Y_MM: f64 = 74.0;

/// Filter selecting which hosted wall opening categories are included in a compiled schedule.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub enum OpeningScheduleCategory {
    /// Include only doors (`OpeningKind::Door`).
    Doors,
    /// Include only windows (`OpeningKind::Window`).
    Windows,
    /// Include both doors and windows in one combined schedule.
    #[default]
    All,
}

/// Deterministic vector thumbnails (primitives and standalone SVG fragments) for one grouped
/// door or window type mark (for example, `"D-01"` or `"W-01"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpeningTypeThumbnail {
    /// Deterministic type mark identifier (for example, `"D-01"` or `"W-01"`).
    pub type_mark: String,
    /// Opening category (`Doors` or `Windows`).
    pub category: OpeningScheduleCategory,
    /// Structural opening width in meters (`m`).
    pub width_m: f64,
    /// Structural opening height (`head_m - sill_m`) in meters (`m`).
    pub height_m: f64,
    /// Sill elevation above host wall base in meters (`m`).
    pub sill_m: f64,
    /// Head elevation above host wall base in meters (`m`).
    pub head_m: f64,
    /// Frame depth across wall thickness in meters (`m`).
    pub frame_depth_m: f64,
    /// Number of instances sharing this opening type across all inspected walls.
    pub count: usize,
    /// Concise swing or glazing summary label.
    pub operation_label: String,
    /// Schedule rate code shared by this opening type.
    pub rate_code: String,
    /// Local thumbnail-space `[0..box_w, 0..box_h]` elevation vector primitives.
    pub elevation_prims: Vec<SheetPrimitive>,
    /// Local thumbnail-space `[0..box_w, 0..box_h]` horizontal plan section vector primitives.
    pub plan_section_prims: Vec<SheetPrimitive>,
    /// Local thumbnail-space `[0..box_w, 0..box_h]` vertical section vector primitives.
    pub vertical_section_prims: Vec<SheetPrimitive>,
    /// Standalone UTF-8 `<svg>` fragment for the elevation thumbnail.
    pub elevation_svg: String,
    /// Standalone UTF-8 `<svg>` fragment for the horizontal plan section thumbnail.
    pub plan_section_svg: String,
    /// Standalone UTF-8 `<svg>` fragment for the vertical section thumbnail.
    pub vertical_section_svg: String,
}

/// Configuration controlling opening type grouping and thumbnail synthesis.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpeningScheduleSpec {
    /// Schedule header title (for example, `"DOOR & WINDOW SCHEDULE"`).
    pub title: String,
    /// Opening category filter (`Doors`, `Windows`, or `All`).
    pub category: OpeningScheduleCategory,
    /// Prefix for grouped door type marks (for example, `"D-"` -> `"D-01"`).
    pub door_prefix: String,
    /// Prefix for grouped window type marks (for example, `"W-"` -> `"W-01"`).
    pub window_prefix: String,
    /// Nominal scale used when sizing vector thumbnails (for example, `1:50`).
    pub thumbnail_scale: DrawingScale,
    /// Thumbnail bounding box `[width_mm, height_mm]` for each standalone SVG fragment.
    pub thumbnail_box_mm: [f64; 2],
    /// When `true`, synthesizes horizontal plan section thumbnails.
    pub include_plan_section: bool,
    /// When `true`, synthesizes vertical section thumbnails.
    pub include_vertical_section: bool,
}

impl Default for OpeningScheduleSpec {
    fn default() -> Self {
        Self {
            title: "DOOR & WINDOW SCHEDULE".to_owned(),
            category: OpeningScheduleCategory::All,
            door_prefix: "D-".to_owned(),
            window_prefix: "W-".to_owned(),
            thumbnail_scale: DrawingScale::scale_1_50(),
            thumbnail_box_mm: [36.0, 36.0],
            include_plan_section: true,
            include_vertical_section: true,
        }
    }
}

/// Paper and grid layout settings for [`build_opening_schedule_sheet`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpeningScheduleSheetLayout {
    /// Target ISO paper size (typically [`PaperSize::IsoA1`] or [`PaperSize::IsoA3`]).
    pub paper: PaperSize,
    /// Sheet orientation (typically [`PaperOrientation::Landscape`]).
    pub orientation: PaperOrientation,
    /// ISO 7200 title block metadata.
    pub title_block: TitleBlockSpec,
    /// Number of thumbnail columns in the graphical legend below the schedule table.
    pub thumbnail_cols: usize,
    /// Schedule table row height in sheet millimeters.
    pub row_height_mm: f64,
}

impl Default for OpeningScheduleSheetLayout {
    fn default() -> Self {
        Self {
            paper: PaperSize::IsoA3,
            orientation: PaperOrientation::Landscape,
            title_block: TitleBlockSpec::default(),
            thumbnail_cols: 4,
            row_height_mm: 5.5,
        }
    }
}

/// Output of [`compile_opening_schedule`] combining tabular schedule rows with vector thumbnails.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompiledOpeningSchedule {
    /// Tabular schedule ready for CSV export or sheet rendering.
    pub table: ScheduleTable,
    /// Deterministic ordered vector thumbnails for every grouped opening type.
    pub thumbnails: Vec<OpeningTypeThumbnail>,
    /// Mapping from individual [`OpeningSpec::id`] to assigned deterministic type mark (`"D-01"`, `"W-01"`).
    pub instance_type_marks: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct OpeningTypeKey {
    is_window: bool,
    width_mm: i64,
    height_mm: i64,
    sill_mm: i64,
    frame_depth_mm: i64,
    operation_key: String,
    rate_code: String,
}

struct GroupedOpening<'a> {
    representative: &'a OpeningSpec,
    wall_thickness_m: f64,
    wall_height_m: f64,
    instance_ids: Vec<String>,
}

/// Groups all hosted openings across `walls` into deterministic type marks (`D-01`, `W-01`, ...),
/// synthesizes elevation/plan/section vector thumbnails + standalone SVG fragments, and compiles
/// a [`ScheduleTable`].
pub fn compile_opening_schedule(
    walls: &[WallSpec],
    spec: &OpeningScheduleSpec,
) -> Result<CompiledOpeningSchedule, DrawError> {
    let [box_w, box_h] = spec.thumbnail_box_mm;
    if !box_w.is_finite() || !box_h.is_finite() || box_w < 10.0 || box_h < 10.0 {
        return Err(DrawError::InvalidSheet(format!(
            "thumbnail_box_mm must be finite and >= 10 mm, got {box_w}x{box_h}"
        )));
    }

    let mut groups: BTreeMap<OpeningTypeKey, GroupedOpening<'_>> = BTreeMap::new();
    for wall in walls {
        let wall_t = wall.assembly.total_thickness_m().max(0.10);
        let wall_h = wall.height_m.max(2.40);
        for op in &wall.openings {
            let is_window = matches!(op.kind, OpeningKind::Window { .. } | OpeningKind::Skylight);
            match spec.category {
                OpeningScheduleCategory::Doors if is_window => continue,
                OpeningScheduleCategory::Windows if !is_window => continue,
                _ => {}
            }
            let height_m = (op.head_m - op.sill_m).max(0.0);
            let key = OpeningTypeKey {
                is_window,
                width_mm: (op.width_m * 1000.0).round() as i64,
                height_mm: (height_m * 1000.0).round() as i64,
                sill_mm: (op.sill_m * 1000.0).round() as i64,
                frame_depth_mm: (op.frame_depth_m * 1000.0).round() as i64,
                operation_key: opening_operation_label(&op.kind),
                rate_code: op.rate_code.clone(),
            };
            groups
                .entry(key)
                .and_modify(|g| g.instance_ids.push(op.id.clone()))
                .or_insert_with(|| GroupedOpening {
                    representative: op,
                    wall_thickness_m: wall_t,
                    wall_height_m: wall_h,
                    instance_ids: vec![op.id.clone()],
                });
        }
    }

    let columns = vec![
        ScheduleColumn {
            header: "MARK".to_owned(),
            field_key: "type_mark".to_owned(),
            formula: None,
            format_decimals: 0,
            show_total: false,
        },
        ScheduleColumn {
            header: "CATEGORY".to_owned(),
            field_key: "category".to_owned(),
            formula: None,
            format_decimals: 0,
            show_total: false,
        },
        ScheduleColumn {
            header: "WIDTH (mm)".to_owned(),
            field_key: "width_mm".to_owned(),
            formula: None,
            format_decimals: 0,
            show_total: false,
        },
        ScheduleColumn {
            header: "HEIGHT (mm)".to_owned(),
            field_key: "height_mm".to_owned(),
            formula: None,
            format_decimals: 0,
            show_total: false,
        },
        ScheduleColumn {
            header: "SILL (mm)".to_owned(),
            field_key: "sill_mm".to_owned(),
            formula: None,
            format_decimals: 0,
            show_total: false,
        },
        ScheduleColumn {
            header: "HEAD (mm)".to_owned(),
            field_key: "head_mm".to_owned(),
            formula: None,
            format_decimals: 0,
            show_total: false,
        },
        ScheduleColumn {
            header: "OPERATION".to_owned(),
            field_key: "operation".to_owned(),
            formula: None,
            format_decimals: 0,
            show_total: false,
        },
        ScheduleColumn {
            header: "RATE CODE".to_owned(),
            field_key: "rate_code".to_owned(),
            formula: None,
            format_decimals: 0,
            show_total: false,
        },
        ScheduleColumn {
            header: "QTY".to_owned(),
            field_key: "count".to_owned(),
            formula: None,
            format_decimals: 0,
            show_total: true,
        },
    ];

    let mut door_seq = 0_usize;
    let mut win_seq = 0_usize;
    let mut rows = Vec::with_capacity(groups.len());
    let mut thumbnails = Vec::with_capacity(groups.len());
    let mut instance_type_marks = BTreeMap::new();
    let mut total_count = 0_usize;

    for (key, group) in groups {
        let (type_mark, category, cat_str) = if key.is_window {
            win_seq += 1;
            (
                format!("{}{:02}", spec.window_prefix, win_seq),
                OpeningScheduleCategory::Windows,
                "Window",
            )
        } else {
            door_seq += 1;
            (
                format!("{}{:02}", spec.door_prefix, door_seq),
                OpeningScheduleCategory::Doors,
                "Door",
            )
        };

        let count = group.instance_ids.len();
        for inst_id in group.instance_ids {
            instance_type_marks.insert(inst_id, type_mark.clone());
        }

        let op = group.representative;
        let height_m = (op.head_m - op.sill_m).max(0.0);
        total_count += count;

        let elevation_prims = build_elevation_thumbnail(op, box_w, box_h);
        let plan_section_prims = if spec.include_plan_section {
            build_plan_section_thumbnail(op, group.wall_thickness_m, box_w, box_h)
        } else {
            Vec::new()
        };
        let vertical_section_prims = if spec.include_vertical_section {
            build_vertical_section_thumbnail(
                op,
                group.wall_thickness_m,
                group.wall_height_m,
                box_w,
                box_h,
            )
        } else {
            Vec::new()
        };

        let elevation_svg = primitives_to_svg_fragment(&elevation_prims, box_w, box_h)?;
        let plan_section_svg = if plan_section_prims.is_empty() {
            String::new()
        } else {
            primitives_to_svg_fragment(&plan_section_prims, box_w, box_h)?
        };
        let vertical_section_svg = if vertical_section_prims.is_empty() {
            String::new()
        } else {
            primitives_to_svg_fragment(&vertical_section_prims, box_w, box_h)?
        };

        let mut cells = BTreeMap::new();
        cells.insert(
            "type_mark".to_owned(),
            ScheduleValue::Text(type_mark.clone()),
        );
        cells.insert(
            "category".to_owned(),
            ScheduleValue::Text(cat_str.to_owned()),
        );
        cells.insert("width_mm".to_owned(), ScheduleValue::Integer(key.width_mm));
        cells.insert(
            "height_mm".to_owned(),
            ScheduleValue::Integer(key.height_mm),
        );
        cells.insert("sill_mm".to_owned(), ScheduleValue::Integer(key.sill_mm));
        cells.insert(
            "head_mm".to_owned(),
            ScheduleValue::Integer((op.head_m * 1000.0).round() as i64),
        );
        cells.insert(
            "operation".to_owned(),
            ScheduleValue::Text(key.operation_key.clone()),
        );
        cells.insert(
            "rate_code".to_owned(),
            ScheduleValue::Text(op.rate_code.clone()),
        );
        cells.insert("count".to_owned(), ScheduleValue::Integer(count as i64));

        rows.push(ScheduleRow {
            node_id: None,
            cells,
        });

        thumbnails.push(OpeningTypeThumbnail {
            type_mark,
            category,
            width_m: op.width_m,
            height_m,
            sill_m: op.sill_m,
            head_m: op.head_m,
            frame_depth_m: op.frame_depth_m,
            count,
            operation_label: key.operation_key,
            rate_code: op.rate_code.clone(),
            elevation_prims,
            plan_section_prims,
            vertical_section_prims,
            elevation_svg,
            plan_section_svg,
            vertical_section_svg,
        });
    }

    let mut totals = BTreeMap::new();
    if !rows.is_empty() {
        totals.insert("count".to_owned(), total_count as f64);
    }

    Ok(CompiledOpeningSchedule {
        table: ScheduleTable {
            title: spec.title.clone(),
            columns,
            rows,
            totals,
        },
        thumbnails,
        instance_type_marks,
    })
}

/// Renders a [`CompiledOpeningSchedule`] onto an ISO [`EvaluatedSheet`] containing the tabular
/// schedule, embedded vector elevation/plan/section thumbnails, and ISO 7200 title block.
pub fn build_opening_schedule_sheet(
    compiled: &CompiledOpeningSchedule,
    layout: &OpeningScheduleSheetLayout,
) -> Result<EvaluatedSheet, DrawError> {
    if compiled.thumbnails.is_empty() {
        return Err(DrawError::EmptyDrawing);
    }
    if layout.thumbnail_cols == 0 {
        return Err(DrawError::InvalidSheet(
            "opening schedule thumbnail_cols must be >= 1".to_owned(),
        ));
    }
    if !layout.row_height_mm.is_finite() || layout.row_height_mm <= 2.0 {
        return Err(DrawError::InvalidSheet(format!(
            "opening schedule row_height_mm must be finite and > 2.0, got {}",
            layout.row_height_mm
        )));
    }

    let (width_mm, height_mm) = layout.paper.dimensions_mm(layout.orientation);
    let work_x0 = SHEET_LEFT_MARGIN_MM;
    let work_x1 = width_mm - SHEET_RIGHT_MARGIN_MM;
    let work_y0 = TITLE_BLOCK_CLEARANCE_Y_MM;
    let work_y1 = height_mm - SHEET_TOP_MARGIN_MM;

    if work_x1 - work_x0 < 120.0 || work_y1 - work_y0 < 90.0 {
        return Err(DrawError::InvalidSheet(format!(
            "paper {} ({:?}) is too small for opening schedule sheet",
            layout.paper.label(),
            layout.orientation
        )));
    }

    let mut primitives = Vec::with_capacity(compiled.thumbnails.len() * 48 + 128);

    // 1. Sheet banner title.
    primitives.push(SheetPrimitive::Text {
        pos: [work_x0, work_y1 - 4.5],
        height_mm: 3.6,
        content: compiled.table.title.clone(),
        layer: DrawingLayer::AnnoText,
        align: TextAlign::Left,
    });

    // 2. Tabular schedule at the top of the working area.
    let table_top = work_y1 - 9.0;
    let row_h = layout.row_height_mm;
    let total_rows = compiled.table.rows.len() + 2; // header + rows + total
    let max_table_h = (work_y1 - work_y0) * 0.44;
    let effective_row_h = (max_table_h / (total_rows as f64)).min(row_h).max(3.5);
    let table_h = effective_row_h * (total_rows as f64);
    let table_bottom = table_top - table_h;

    emit_schedule_table(
        &mut primitives,
        &compiled.table,
        [work_x0, table_bottom, work_x1, table_top],
        effective_row_h,
    );

    // 3. Graphical thumbnail grid below the schedule table.
    let grid_y1 = table_bottom - 6.0;
    let grid_y0 = work_y0;
    if grid_y1 - grid_y0 >= 25.0 {
        let cols = layout.thumbnail_cols;
        let rows_needed = compiled.thumbnails.len().div_ceil(cols).max(1);
        let gutter = 5.0;
        let cell_w = (work_x1 - work_x0 - gutter * (cols.saturating_sub(1) as f64)) / (cols as f64);
        let cell_h = (grid_y1 - grid_y0 - gutter * (rows_needed.saturating_sub(1) as f64))
            / (rows_needed as f64);

        if cell_w >= 20.0 && cell_h >= 20.0 {
            for (idx, thumb) in compiled.thumbnails.iter().enumerate() {
                let col = idx % cols;
                let row = idx / cols;
                let cx0 = work_x0 + (col as f64) * (cell_w + gutter);
                let cx1 = cx0 + cell_w;
                let cy1 = grid_y1 - (row as f64) * (cell_h + gutter);
                let cy0 = cy1 - cell_h;
                emit_thumbnail_cell(&mut primitives, thumb, [cx0, cy0, cx1, cy1]);
            }
        }
    }

    // 4. ISO 7200 border and title block.
    primitives.extend(generate_title_block(
        layout.paper,
        layout.orientation,
        DrawingScale::scale_1_50(),
        &layout.title_block,
    ));

    let evaluated = EvaluatedSheet {
        paper: layout.paper,
        orientation: layout.orientation,
        width_mm,
        height_mm,
        title_block: layout.title_block.clone(),
        primitives,
        revision: RevisionId::ZERO,
        clip_regions: Vec::new(),
    };
    validate_evaluated_sheet(&evaluated)?;
    Ok(evaluated)
}

fn opening_operation_label(kind: &OpeningKind) -> String {
    match kind {
        OpeningKind::Door { swing, .. } => match swing {
            DoorSwing::LeftIn => "Swing Left In".to_owned(),
            DoorSwing::LeftOut => "Swing Left Out".to_owned(),
            DoorSwing::RightIn => "Swing Right In".to_owned(),
            DoorSwing::RightOut => "Swing Right Out".to_owned(),
            DoorSwing::Double => "Double Swing".to_owned(),
            DoorSwing::Sliding => "Sliding".to_owned(),
        },
        OpeningKind::Window {
            glazing_ratio,
            openable_vent_ratio,
        } => format!(
            "Glazed {:.0}% / Vent {:.0}%",
            glazing_ratio * 100.0,
            openable_vent_ratio * 100.0
        ),
        OpeningKind::Skylight => "Skylight (Fixed Glazed)".to_owned(),
    }
}

fn build_elevation_thumbnail(op: &OpeningSpec, box_w: f64, box_h: f64) -> Vec<SheetPrimitive> {
    let mut out = Vec::with_capacity(24);
    let op_w = op.width_m.max(0.3);
    let op_h = (op.head_m - op.sill_m).max(0.3);

    let pad = 6.0;
    let avail_w = (box_w - 2.0 * pad).max(4.0);
    let avail_h = (box_h - 2.0 * pad).max(4.0);
    let k = (avail_w / op_w).min(avail_h / op_h);

    let draw_w = op_w * k;
    let draw_h = op_h * k;
    let x0 = 0.5 * (box_w - draw_w);
    let y0 = 0.5 * (box_h - draw_h);
    let x1 = x0 + draw_w;
    let y1 = y0 + draw_h;

    let frame = (0.05 * k).clamp(0.6, 0.14 * draw_w.min(draw_h));

    // Outer opening rectangle.
    push_rect(&mut out, x0, y0, x1, y1, DrawingLayer::DoorWind);

    match op.kind {
        OpeningKind::Door { swing, .. } => {
            // Inner frame (head + jambs, open at threshold).
            out.push(SheetPrimitive::Line {
                a: [x0 + frame, y0],
                b: [x0 + frame, y1 - frame],
                layer: DrawingLayer::DoorWind,
            });
            out.push(SheetPrimitive::Line {
                a: [x1 - frame, y0],
                b: [x1 - frame, y1 - frame],
                layer: DrawingLayer::DoorWind,
            });
            out.push(SheetPrimitive::Line {
                a: [x0 + frame, y1 - frame],
                b: [x1 - frame, y1 - frame],
                layer: DrawingLayer::DoorWind,
            });
            if matches!(swing, DoorSwing::Double | DoorSwing::Sliding) {
                let xm = 0.5 * (x0 + x1);
                out.push(SheetPrimitive::Line {
                    a: [xm, y0],
                    b: [xm, y1 - frame],
                    layer: DrawingLayer::DoorWind,
                });
            }
            // Dashed swing-direction triangle on elevation.
            let mid_y = 0.5 * (y0 + y1);
            match swing {
                DoorSwing::LeftIn | DoorSwing::LeftOut => {
                    out.push(SheetPrimitive::Line {
                        a: [x0 + frame, y0],
                        b: [x1 - frame, mid_y],
                        layer: DrawingLayer::WallHidn,
                    });
                    out.push(SheetPrimitive::Line {
                        a: [x0 + frame, y1 - frame],
                        b: [x1 - frame, mid_y],
                        layer: DrawingLayer::WallHidn,
                    });
                }
                DoorSwing::RightIn | DoorSwing::RightOut => {
                    out.push(SheetPrimitive::Line {
                        a: [x1 - frame, y0],
                        b: [x0 + frame, mid_y],
                        layer: DrawingLayer::WallHidn,
                    });
                    out.push(SheetPrimitive::Line {
                        a: [x1 - frame, y1 - frame],
                        b: [x0 + frame, mid_y],
                        layer: DrawingLayer::WallHidn,
                    });
                }
                DoorSwing::Double | DoorSwing::Sliding => {
                    let xm = 0.5 * (x0 + x1);
                    out.push(SheetPrimitive::Line {
                        a: [x0 + frame, y0],
                        b: [xm, mid_y],
                        layer: DrawingLayer::WallHidn,
                    });
                    out.push(SheetPrimitive::Line {
                        a: [x1 - frame, y0],
                        b: [xm, mid_y],
                        layer: DrawingLayer::WallHidn,
                    });
                }
            }
        }
        OpeningKind::Window { .. } | OpeningKind::Skylight => {
            // Inner sash rectangle + center mullion.
            push_rect(
                &mut out,
                x0 + frame,
                y0 + frame,
                x1 - frame,
                y1 - frame,
                DrawingLayer::DoorWind,
            );
            let xm = 0.5 * (x0 + x1);
            out.push(SheetPrimitive::Line {
                a: [xm, y0 + frame],
                b: [xm, y1 - frame],
                layer: DrawingLayer::DoorWind,
            });
            // Glazing diagonal sheen ticks.
            let gx = x0 + frame + 0.25 * (xm - x0 - frame);
            let gy = y0 + frame + 0.55 * (draw_h - 2.0 * frame);
            out.push(SheetPrimitive::Line {
                a: [gx, gy],
                b: [gx + 2.0, gy + 2.0],
                layer: DrawingLayer::Hatch,
            });
        }
    }

    // Compact width and height dimension text labels.
    out.push(SheetPrimitive::Text {
        pos: [0.5 * (x0 + x1), (y0 - 3.0).max(1.2)],
        height_mm: 1.8,
        content: format!("{} mm", (op_w * 1000.0).round() as i64),
        layer: DrawingLayer::Dim,
        align: TextAlign::Center,
    });
    out.push(SheetPrimitive::Text {
        pos: [0.5 * (x0 + x1), (y1 + 1.4).min(box_h - 1.5)],
        height_mm: 1.8,
        content: format!("H {} mm", (op_h * 1000.0).round() as i64),
        layer: DrawingLayer::Dim,
        align: TextAlign::Center,
    });

    out
}

fn build_plan_section_thumbnail(
    op: &OpeningSpec,
    wall_t_m: f64,
    box_w: f64,
    box_h: f64,
) -> Vec<SheetPrimitive> {
    let mut out = Vec::with_capacity(20);
    let op_w = op.width_m.max(0.3);
    let stub = 0.25_f64;
    let total_w = op_w + 2.0 * stub;
    let total_d = match op.kind {
        OpeningKind::Door { .. } => wall_t_m + op_w,
        OpeningKind::Window { .. } | OpeningKind::Skylight => wall_t_m * 2.5,
    };

    let pad = 4.0;
    let k = ((box_w - 2.0 * pad) / total_w).min((box_h - 2.0 * pad) / total_d);
    let draw_w = op_w * k;
    let stub_mm = stub * k;
    let wall_mm = (wall_t_m * k).max(2.0);
    let x0 = 0.5 * (box_w - draw_w);
    let x1 = x0 + draw_w;
    let wy0 = 0.30 * box_h;
    let wy1 = wy0 + wall_mm;

    // Left and right cut wall stubs.
    push_rect(&mut out, x0 - stub_mm, wy0, x0, wy1, DrawingLayer::WallCut);
    push_rect(&mut out, x1, wy0, x1 + stub_mm, wy1, DrawingLayer::WallCut);

    match op.kind {
        OpeningKind::Door { swing, .. } => match swing {
            DoorSwing::Double => {
                let r = 0.5 * draw_w;
                out.push(SheetPrimitive::Line {
                    a: [x0, wy1],
                    b: [x0, wy1 + r],
                    layer: DrawingLayer::DoorWind,
                });
                out.push(SheetPrimitive::Arc {
                    center: [x0, wy1],
                    radius: r,
                    start_angle_rad: 0.0,
                    end_angle_rad: FRAC_PI_2,
                    layer: DrawingLayer::DoorWind,
                });
                out.push(SheetPrimitive::Line {
                    a: [x1, wy1],
                    b: [x1, wy1 + r],
                    layer: DrawingLayer::DoorWind,
                });
                out.push(SheetPrimitive::Arc {
                    center: [x1, wy1],
                    radius: r,
                    start_angle_rad: FRAC_PI_2,
                    end_angle_rad: std::f64::consts::PI,
                    layer: DrawingLayer::DoorWind,
                });
            }
            DoorSwing::Sliding => {
                let ym = 0.5 * (wy0 + wy1);
                out.push(SheetPrimitive::Line {
                    a: [x0, ym - 0.6],
                    b: [x0 + 0.55 * draw_w, ym - 0.6],
                    layer: DrawingLayer::DoorWind,
                });
                out.push(SheetPrimitive::Line {
                    a: [x0 + 0.45 * draw_w, ym + 0.6],
                    b: [x1, ym + 0.6],
                    layer: DrawingLayer::DoorWind,
                });
            }
            _ => {
                let r = draw_w.min(box_h - wy1 - 2.0).max(2.0);
                out.push(SheetPrimitive::Line {
                    a: [x0, wy1],
                    b: [x0, wy1 + r],
                    layer: DrawingLayer::DoorWind,
                });
                out.push(SheetPrimitive::Arc {
                    center: [x0, wy1],
                    radius: r,
                    start_angle_rad: 0.0,
                    end_angle_rad: FRAC_PI_2,
                    layer: DrawingLayer::DoorWind,
                });
            }
        },
        OpeningKind::Window { .. } | OpeningKind::Skylight => {
            // Sill lines + double glazing.
            out.push(SheetPrimitive::Line {
                a: [x0, wy0],
                b: [x1, wy0],
                layer: DrawingLayer::DoorWind,
            });
            out.push(SheetPrimitive::Line {
                a: [x0, wy1],
                b: [x1, wy1],
                layer: DrawingLayer::DoorWind,
            });
            let ym = 0.5 * (wy0 + wy1);
            let off = (0.18 * wall_mm).max(0.5);
            out.push(SheetPrimitive::Line {
                a: [x0, ym - off],
                b: [x1, ym - off],
                layer: DrawingLayer::DoorWind,
            });
            out.push(SheetPrimitive::Line {
                a: [x0, ym + off],
                b: [x1, ym + off],
                layer: DrawingLayer::DoorWind,
            });
        }
    }

    out
}

fn build_vertical_section_thumbnail(
    op: &OpeningSpec,
    wall_t_m: f64,
    wall_h_m: f64,
    box_w: f64,
    box_h: f64,
) -> Vec<SheetPrimitive> {
    let mut out = Vec::with_capacity(20);
    let pad = 4.0;
    let h_total = wall_h_m.max(op.head_m + 0.3).max(1.0);
    let k = (box_h - 2.0 * pad) / h_total;
    let wall_mm = (wall_t_m * k).clamp(3.0, 0.35 * box_w);
    let wx0 = 0.5 * (box_w - wall_mm);
    let wx1 = wx0 + wall_mm;
    let y_base = pad;
    let y_sill = y_base + op.sill_m * k;
    let y_head = y_base + op.head_m * k;
    let y_top = y_base + h_total * k;

    // Wall section below sill (for windows).
    if y_sill - y_base > 0.5 {
        push_rect(&mut out, wx0, y_base, wx1, y_sill, DrawingLayer::WallCut);
    }
    // Wall section above head (lintel/spandrel).
    if y_top - y_head > 0.5 {
        push_rect(&mut out, wx0, y_head, wx1, y_top, DrawingLayer::WallCut);
    }

    // Opening frame and centerline leaf/glazing.
    let frame_h = 1.2_f64.min(0.15 * (y_head - y_sill).max(1.0));
    push_rect(
        &mut out,
        wx0 + 0.4,
        y_head - frame_h,
        wx1 - 0.4,
        y_head,
        DrawingLayer::DoorWind,
    );
    if matches!(op.kind, OpeningKind::Window { .. } | OpeningKind::Skylight) {
        push_rect(
            &mut out,
            wx0 + 0.4,
            y_sill,
            wx1 - 0.4,
            y_sill + frame_h,
            DrawingLayer::DoorWind,
        );
    }
    let xm = 0.5 * (wx0 + wx1);
    out.push(SheetPrimitive::Line {
        a: [xm, y_sill],
        b: [xm, y_head - frame_h],
        layer: DrawingLayer::DoorWind,
    });

    // Floor datum line.
    out.push(SheetPrimitive::Line {
        a: [wx0 - 4.0, y_base],
        b: [wx1 + 4.0, y_base],
        layer: DrawingLayer::Grid,
    });

    out
}

fn emit_schedule_table(
    out: &mut Vec<SheetPrimitive>,
    table: &ScheduleTable,
    frame: [f64; 4],
    row_h: f64,
) {
    let [x0, y0, x1, y1] = frame;
    let total_w = x1 - x0;
    let weights = [0.09, 0.10, 0.10, 0.10, 0.09, 0.09, 0.21, 0.14, 0.08];
    let mut col_x = Vec::with_capacity(table.columns.len() + 1);
    col_x.push(x0);
    let mut acc = x0;
    for (idx, _) in table.columns.iter().enumerate() {
        let w = weights.get(idx).copied().unwrap_or(0.10) * total_w;
        acc += w;
        col_x.push(if idx + 1 == table.columns.len() {
            x1
        } else {
            acc
        });
    }

    push_rect(out, x0, y0, x1, y1, DrawingLayer::WallElev);

    // Header row.
    let hdr_y0 = y1 - row_h;
    out.push(SheetPrimitive::Line {
        a: [x0, hdr_y0],
        b: [x1, hdr_y0],
        layer: DrawingLayer::WallCut,
    });
    for (idx, col) in table.columns.iter().enumerate() {
        let cx0 = col_x[idx];
        let cx1 = col_x[idx + 1];
        if idx > 0 {
            out.push(SheetPrimitive::Line {
                a: [cx0, y0],
                b: [cx0, y1],
                layer: DrawingLayer::WallElev,
            });
        }
        out.push(SheetPrimitive::Text {
            pos: [0.5 * (cx0 + cx1), hdr_y0 + 0.30 * row_h],
            height_mm: (0.42 * row_h).clamp(1.6, 2.3),
            content: col.header.clone(),
            layer: DrawingLayer::AnnoText,
            align: TextAlign::Center,
        });
    }

    // Data rows.
    for (r_idx, row) in table.rows.iter().enumerate() {
        let ry1 = hdr_y0 - (r_idx as f64) * row_h;
        let ry0 = ry1 - row_h;
        out.push(SheetPrimitive::Line {
            a: [x0, ry0],
            b: [x1, ry0],
            layer: DrawingLayer::Hatch,
        });
        for (c_idx, col) in table.columns.iter().enumerate() {
            let cx0 = col_x[c_idx];
            let cx1 = col_x[c_idx + 1];
            let text = row
                .cells
                .get(&col.field_key)
                .map(|v| v.format_cell(col.format_decimals))
                .unwrap_or_default();
            out.push(SheetPrimitive::Text {
                pos: [0.5 * (cx0 + cx1), ry0 + 0.28 * row_h],
                height_mm: (0.38 * row_h).clamp(1.5, 2.1),
                content: text,
                layer: DrawingLayer::AnnoText,
                align: TextAlign::Center,
            });
        }
    }

    // Totals footer row.
    let tot_y0 = y0;
    for (c_idx, col) in table.columns.iter().enumerate() {
        let cx0 = col_x[c_idx];
        let cx1 = col_x[c_idx + 1];
        let text = if c_idx == 0 {
            "TOTAL".to_owned()
        } else if let Some(val) = table.totals.get(&col.field_key) {
            format!("{:.*}", col.format_decimals, val)
        } else {
            String::new()
        };
        if !text.is_empty() {
            out.push(SheetPrimitive::Text {
                pos: [0.5 * (cx0 + cx1), tot_y0 + 0.28 * row_h],
                height_mm: (0.40 * row_h).clamp(1.6, 2.2),
                content: text,
                layer: DrawingLayer::AnnoText,
                align: TextAlign::Center,
            });
        }
    }
}

fn emit_thumbnail_cell(
    out: &mut Vec<SheetPrimitive>,
    thumb: &OpeningTypeThumbnail,
    frame: [f64; 4],
) {
    let [cx0, cy0, cx1, cy1] = frame;
    push_rect(out, cx0, cy0, cx1, cy1, DrawingLayer::WallElev);

    let header_h = 5.0;
    out.push(SheetPrimitive::Line {
        a: [cx0, cy1 - header_h],
        b: [cx1, cy1 - header_h],
        layer: DrawingLayer::WallElev,
    });
    out.push(SheetPrimitive::Text {
        pos: [0.5 * (cx0 + cx1), cy1 - 3.6],
        height_mm: 2.3,
        content: format!("{} (QTY {})", thumb.type_mark, thumb.count),
        layer: DrawingLayer::AnnoText,
        align: TextAlign::Center,
    });

    // Embed scaled elevation primitives in the left 60% and plan+section in the right 40%.
    let body_y0 = cy0 + 2.0;
    let body_y1 = cy1 - header_h - 1.5;
    let body_h = (body_y1 - body_y0).max(6.0);
    let body_w = (cx1 - cx0 - 4.0).max(8.0);
    let elev_w = body_w * 0.58;
    let side_w = body_w * 0.38;

    emit_fitted_primitives(
        out,
        &thumb.elevation_prims,
        [cx0 + 2.0, body_y0, cx0 + 2.0 + elev_w, body_y1],
    );
    if !thumb.plan_section_prims.is_empty() {
        emit_fitted_primitives(
            out,
            &thumb.plan_section_prims,
            [
                cx0 + 3.0 + elev_w,
                body_y0 + 0.52 * body_h,
                cx0 + 3.0 + elev_w + side_w,
                body_y1,
            ],
        );
    }
    if !thumb.vertical_section_prims.is_empty() {
        emit_fitted_primitives(
            out,
            &thumb.vertical_section_prims,
            [
                cx0 + 3.0 + elev_w,
                body_y0,
                cx0 + 3.0 + elev_w + side_w,
                body_y0 + 0.48 * body_h,
            ],
        );
    }
}

fn emit_fitted_primitives(
    out: &mut Vec<SheetPrimitive>,
    prims: &[SheetPrimitive],
    target: [f64; 4],
) {
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for p in prims {
        match p {
            SheetPrimitive::Line { a, b, .. } => {
                min_x = min_x.min(a[0]).min(b[0]);
                max_x = max_x.max(a[0]).max(b[0]);
                min_y = min_y.min(a[1]).min(b[1]);
                max_y = max_y.max(a[1]).max(b[1]);
            }
            SheetPrimitive::Arc { center, radius, .. }
            | SheetPrimitive::Circle { center, radius, .. } => {
                min_x = min_x.min(center[0] - radius);
                max_x = max_x.max(center[0] + radius);
                min_y = min_y.min(center[1] - radius);
                max_y = max_y.max(center[1] + radius);
            }
            SheetPrimitive::Text { pos, .. } => {
                min_x = min_x.min(pos[0]);
                max_x = max_x.max(pos[0]);
                min_y = min_y.min(pos[1]);
                max_y = max_y.max(pos[1]);
            }
            SheetPrimitive::Polygon { rings, .. } => {
                for r in rings {
                    for pt in r {
                        min_x = min_x.min(pt[0]);
                        max_x = max_x.max(pt[0]);
                        min_y = min_y.min(pt[1]);
                        max_y = max_y.max(pt[1]);
                    }
                }
            }
            SheetPrimitive::RevisionCloud { .. } => {}
        }
    }
    if !min_x.is_finite() || !max_x.is_finite() || !min_y.is_finite() || !max_y.is_finite() {
        return;
    }
    let src_w = (max_x - min_x).max(1.0);
    let src_h = (max_y - min_y).max(1.0);
    let dst_w = (target[2] - target[0]).max(2.0);
    let dst_h = (target[3] - target[1]).max(2.0);
    let s = (dst_w / src_w).min(dst_h / src_h);
    let ox = target[0] + 0.5 * (dst_w - src_w * s) - min_x * s;
    let oy = target[1] + 0.5 * (dst_h - src_h * s) - min_y * s;
    let xf = |p: [f64; 2]| [ox + p[0] * s, oy + p[1] * s];

    for p in prims {
        match p {
            SheetPrimitive::Line { a, b, layer } => out.push(SheetPrimitive::Line {
                a: xf(*a),
                b: xf(*b),
                layer: *layer,
            }),
            SheetPrimitive::Circle {
                center,
                radius,
                layer,
            } => out.push(SheetPrimitive::Circle {
                center: xf(*center),
                radius: (radius * s).max(0.2),
                layer: *layer,
            }),
            SheetPrimitive::Arc {
                center,
                radius,
                start_angle_rad,
                end_angle_rad,
                layer,
            } => out.push(SheetPrimitive::Arc {
                center: xf(*center),
                radius: (radius * s).max(0.2),
                start_angle_rad: *start_angle_rad,
                end_angle_rad: *end_angle_rad,
                layer: *layer,
            }),
            SheetPrimitive::Text {
                pos,
                height_mm,
                content,
                layer,
                align,
            } => out.push(SheetPrimitive::Text {
                pos: xf(*pos),
                height_mm: (height_mm * s).clamp(1.2, 2.2),
                content: content.clone(),
                layer: *layer,
                align: *align,
            }),
            SheetPrimitive::Polygon { rings, layer, fill } => out.push(SheetPrimitive::Polygon {
                rings: rings
                    .iter()
                    .map(|r| r.iter().map(|&pt| xf(pt)).collect())
                    .collect(),
                layer: *layer,
                fill: *fill,
            }),
            SheetPrimitive::RevisionCloud { .. } => {}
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
    use aecr_arch::{
        DoorSwing, LayerFunction, OpeningKind, OpeningSpec, WallAssembly, WallLayer, WallSpec,
    };
    use aecr_cost::WorkSection;
    use aecr_pig::{DatumAnchor, ElementGuid, NodeId};

    use super::{
        OpeningScheduleCategory, OpeningScheduleSheetLayout, OpeningScheduleSpec,
        build_opening_schedule_sheet, compile_opening_schedule,
    };
    use crate::error::DrawError;
    use crate::export_svg::to_svg;

    #[test]
    fn compiles_deterministic_door_window_schedule_with_svg_thumbnails_and_sheet()
    -> Result<(), DrawError> {
        let wall = WallSpec {
            id: "W-01".to_owned(),
            guid: ElementGuid::from_seed(b"w-sched-01"),
            start: [0.0, 0.0],
            end: [10.0, 0.0],
            base_anchor: DatumAnchor::LevelDatum {
                level_id: NodeId(1),
                elevation_offset_m: 0.0,
            },
            top_anchor: None,
            start_grid: None,
            end_grid: None,
            base_elevation_m: 0.0,
            height_m: 3.0,
            assembly: WallAssembly {
                name: "200mm Wall".to_owned(),
                layers: vec![WallLayer::new("Core", LayerFunction::Core, 0.20, "Brick")],
            },
            openings: vec![
                OpeningSpec {
                    id: "DR-A".to_owned(),
                    guid: ElementGuid::from_seed(b"dr-a"),
                    host_wall_id: "W-01".to_owned(),
                    kind: OpeningKind::Door {
                        swing: DoorSwing::LeftIn,
                        is_main_entrance: true,
                        leaf_clear_width_mm: 900.0,
                    },
                    offset_along_m: 1.0,
                    width_m: 0.95,
                    sill_m: 0.0,
                    head_m: 2.1,
                    frame_depth_m: 0.15,
                    rate_code: "DR-900".to_owned(),
                    phase: None,
                },
                OpeningSpec {
                    id: "DR-B".to_owned(),
                    guid: ElementGuid::from_seed(b"dr-b"),
                    host_wall_id: "W-01".to_owned(),
                    kind: OpeningKind::Door {
                        swing: DoorSwing::LeftIn,
                        is_main_entrance: true,
                        leaf_clear_width_mm: 900.0,
                    },
                    offset_along_m: 3.0,
                    width_m: 0.95,
                    sill_m: 0.0,
                    head_m: 2.1,
                    frame_depth_m: 0.15,
                    rate_code: "DR-900".to_owned(),
                    phase: None,
                },
                OpeningSpec {
                    id: "WN-A".to_owned(),
                    guid: ElementGuid::from_seed(b"wn-a"),
                    host_wall_id: "W-01".to_owned(),
                    kind: OpeningKind::Window {
                        glazing_ratio: 0.85,
                        openable_vent_ratio: 0.50,
                    },
                    offset_along_m: 6.0,
                    width_m: 1.5,
                    sill_m: 0.9,
                    head_m: 2.1,
                    frame_depth_m: 0.12,
                    rate_code: "WN-1500".to_owned(),
                    phase: None,
                },
            ],
            work_section: WorkSection::BrickworkAndBlockwork,
            rate_code: "ISO-BRK".to_owned(),
            phase: None,
        };

        let compiled = compile_opening_schedule(&[wall], &OpeningScheduleSpec::default())?;
        assert_eq!(compiled.thumbnails.len(), 2);
        assert_eq!(compiled.thumbnails[0].type_mark, "D-01");
        assert_eq!(
            compiled.thumbnails[0].category,
            OpeningScheduleCategory::Doors
        );
        assert_eq!(compiled.thumbnails[0].count, 2);
        assert_eq!(compiled.thumbnails[1].type_mark, "W-01");
        assert_eq!(
            compiled.thumbnails[1].category,
            OpeningScheduleCategory::Windows
        );
        assert_eq!(compiled.thumbnails[1].count, 1);

        assert_eq!(
            compiled.instance_type_marks.get("DR-A").map(String::as_str),
            Some("D-01")
        );
        assert_eq!(
            compiled.instance_type_marks.get("DR-B").map(String::as_str),
            Some("D-01")
        );
        assert_eq!(
            compiled.instance_type_marks.get("WN-A").map(String::as_str),
            Some("W-01")
        );

        for thumb in &compiled.thumbnails {
            assert!(!thumb.elevation_prims.is_empty());
            assert!(!thumb.plan_section_prims.is_empty());
            assert!(!thumb.vertical_section_prims.is_empty());
            assert!(thumb.elevation_svg.contains("<svg "));
            assert!(thumb.plan_section_svg.contains("<svg "));
            assert!(thumb.vertical_section_svg.contains("<svg "));
        }

        let csv = compiled.table.to_csv();
        assert!(csv.contains("D-01"));
        assert!(csv.contains("W-01"));
        assert!(csv.contains("TOTAL"));

        let sheet =
            build_opening_schedule_sheet(&compiled, &OpeningScheduleSheetLayout::default())?;
        let svg = to_svg(&sheet)?;
        assert!(svg.contains("D-01"));
        assert!(svg.contains("W-01"));
        Ok(())
    }
}
