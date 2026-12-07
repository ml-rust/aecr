//! ISO paper sizes, metric drawing scales, 2D sheet primitives, title blocks, and scale bars.

use std::f64::consts::{PI, TAU};

use serde::{Deserialize, Serialize};

use crate::error::DrawError;
use crate::layers::DrawingLayer;

/// Standard ISO 216 technical drawing paper sizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PaperSize {
    /// ISO A1 sheet (`594 mm x 841 mm`).
    IsoA1,
    /// ISO A3 sheet (`297 mm x 420 mm`).
    IsoA3,
    /// ISO A4 sheet (`210 mm x 297 mm`).
    IsoA4,
}

impl PaperSize {
    /// Returns `(width_mm, height_mm)` for the given [`PaperOrientation`].
    #[must_use]
    pub const fn dimensions_mm(self, orientation: PaperOrientation) -> (f64, f64) {
        let (short_mm, long_mm) = match self {
            Self::IsoA1 => (594.0, 841.0),
            Self::IsoA3 => (297.0, 420.0),
            Self::IsoA4 => (210.0, 297.0),
        };
        match orientation {
            PaperOrientation::Landscape => (long_mm, short_mm),
            PaperOrientation::Portrait => (short_mm, long_mm),
        }
    }

    /// Returns the short ISO designation string (`"A1"`, `"A3"`, `"A4"`).
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::IsoA1 => "A1",
            Self::IsoA3 => "A3",
            Self::IsoA4 => "A4",
        }
    }
}

/// Sheet orientation on the drawing board.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PaperOrientation {
    /// Long edge horizontal.
    Landscape,
    /// Short edge horizontal.
    Portrait,
}

/// Architectural drawing scale expressed as `1 : denominator` from world meters to sheet mm.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DrawingScale {
    denominator: f64,
}

impl DrawingScale {
    /// Standard architectural detail and floor plan scale (`1:50`).
    #[must_use]
    pub const fn scale_1_50() -> Self {
        Self { denominator: 50.0 }
    }

    /// Standard architectural plan and elevation scale (`1:100`).
    #[must_use]
    pub const fn scale_1_100() -> Self {
        Self { denominator: 100.0 }
    }

    /// Standard site plan and layout scale (`1:200`).
    #[must_use]
    pub const fn scale_1_200() -> Self {
        Self { denominator: 200.0 }
    }

    /// Constructs a validated custom drawing scale `1:denom`.
    pub fn custom(denom: f64) -> Result<Self, DrawError> {
        if !denom.is_finite() || denom <= 0.0 {
            return Err(DrawError::InvalidScale(denom));
        }
        Ok(Self { denominator: denom })
    }

    /// Returns the scale denominator `D` in `1:D`.
    #[must_use]
    pub const fn denominator(self) -> f64 {
        self.denominator
    }

    /// Returns plotted sheet millimeters per real-world meter (`1000.0 / denominator`).
    #[must_use]
    pub fn mm_per_meter(self) -> f64 {
        1000.0 / self.denominator
    }

    /// Returns the formatted scale label (`"1:100"`, `"1:50"`, etc.).
    #[must_use]
    pub fn label(self) -> String {
        let rounded = self.denominator.round();
        if (self.denominator - rounded).abs() < 1e-9 && (1.0..=1_000_000.0).contains(&rounded) {
            format!("1:{}", rounded as u64)
        } else {
            format!("1:{:.2}", self.denominator)
        }
    }
}

/// Converts a 2D projected world coordinate (in meters) to sheet millimeters.
#[inline]
#[must_use]
pub(crate) fn world_2d_to_sheet_mm(
    p2: [f64; 2],
    scale: DrawingScale,
    sheet_origin_mm: [f64; 2],
) -> [f64; 2] {
    let factor = scale.mm_per_meter();
    [
        sheet_origin_mm[0] + p2[0] * factor,
        sheet_origin_mm[1] + p2[1] * factor,
    ]
}

/// Horizontal text anchor alignment in sheet space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum TextAlign {
    /// Text starts at `pos`.
    Left,
    /// Text is centered horizontally on `pos`.
    Center,
    /// Text ends at `pos`.
    Right,
}

/// Metadata rendered inside an ISO 7200 architectural drawing sheet title block.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TitleBlockSpec {
    /// Development or building project title.
    pub project_title: String,
    /// Specific view or sheet title (for example, `"GROUND FLOOR PLAN"`).
    pub drawing_title: String,
    /// Drawing sheet identifier (for example, `"A-101"`).
    pub drawing_no: String,
    /// Revision code (for example, `"P1"` or `"A"`).
    pub revision: String,
    /// Approving building authority or permitting jurisdiction (for example, `"CITY PLANNING"`).
    pub authority: String,
    /// Lead architect, engineer, or submitting designer name.
    pub designer_name: String,
    /// Professional licensing board registration number (for example, AIA, RIBA, LAM/BEM, or PE).
    pub designer_reg_no: String,
    /// Submission date in ISO 8601 `YYYY-MM-DD` format.
    pub date_iso: String,
    /// Client or developer name.
    pub client_name: String,
    /// Sheet position index (for example, `"1 OF 4"`).
    pub sheet_index: String,
}

/// Revision tracking metadata attached to a [`SheetPrimitive::RevisionCloud`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RevisionCloudMetadata {
    /// Revision identifier or code (for example, `"REV-A"` or `"P2"`).
    pub revision_id: String,
    /// Issue or revision date (for example, `"2026-12-07"`).
    pub date: String,
    /// Concise summary of the revised scope.
    pub description: String,
}

/// 2D vector drawing primitive expressed in sheet millimeters (`+X` right, `+Y` up from bottom-left).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SheetPrimitive {
    /// Straight vector line segment from `a` to `b`.
    Line {
        /// Start point `[x_mm, y_mm]`.
        a: [f64; 2],
        /// End point `[x_mm, y_mm]`.
        b: [f64; 2],
        /// Assigned drawing layer.
        layer: DrawingLayer,
    },
    /// Closed multi-ring polygon rendered with even-odd fill or outline stroke.
    Polygon {
        /// Ordered polygon rings (outer boundary + optional interior hole loops).
        rings: Vec<Vec<[f64; 2]>>,
        /// Assigned drawing layer.
        layer: DrawingLayer,
        /// When `true`, fills interior using the even-odd rule; when `false`, strokes outlines.
        fill: bool,
    },
    /// Circle centered at `center` with `radius` in millimeters.
    Circle {
        /// Center coordinates `[x_mm, y_mm]`.
        center: [f64; 2],
        /// Radius in millimeters.
        radius: f64,
        /// Assigned drawing layer.
        layer: DrawingLayer,
    },
    /// Counter-clockwise circular arc centered at `center` from `start_angle_rad` to `end_angle_rad`.
    Arc {
        /// Center coordinates `[x_mm, y_mm]`.
        center: [f64; 2],
        /// Radius in millimeters.
        radius: f64,
        /// Start angle in radians measured CCW from `+X`.
        start_angle_rad: f64,
        /// End angle in radians measured CCW from `+X`.
        end_angle_rad: f64,
        /// Assigned drawing layer.
        layer: DrawingLayer,
    },
    /// Text annotation placed at `pos` with cap height `height_mm`.
    Text {
        /// Anchor point `[x_mm, y_mm]`.
        pos: [f64; 2],
        /// Text height in millimeters.
        height_mm: f64,
        /// Text content string.
        content: String,
        /// Assigned drawing layer.
        layer: DrawingLayer,
        /// Horizontal text alignment relative to `pos`.
        align: TextAlign,
    },
    /// Scalloped revision cloud along a closed polygon boundary with revision metadata.
    RevisionCloud {
        /// Closed boundary polygon vertices `[x_mm, y_mm]` in sheet millimeters (at least 3 vertices).
        polygon: Vec<[f64; 2]>,
        /// Target arc chord radius in sheet millimeters (must be finite and positive).
        arc_radius_mm: f64,
        /// Revision tracking metadata (`revision_id`, `date`, `description`).
        metadata: RevisionCloudMetadata,
        /// Assigned drawing layer.
        layer: DrawingLayer,
    },
}

impl SheetPrimitive {
    /// Returns the [`DrawingLayer`] assigned to this primitive.
    #[must_use]
    pub const fn layer(&self) -> DrawingLayer {
        match self {
            Self::Line { layer, .. }
            | Self::Polygon { layer, .. }
            | Self::Circle { layer, .. }
            | Self::Arc { layer, .. }
            | Self::Text { layer, .. }
            | Self::RevisionCloud { layer, .. } => *layer,
        }
    }
}

/// Single deterministic outward-bulging circular arc scallop on a [`SheetPrimitive::RevisionCloud`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ScallopArc {
    pub(crate) start: [f64; 2],
    pub(crate) end: [f64; 2],
    pub(crate) center: [f64; 2],
    pub(crate) radius: f64,
    pub(crate) start_angle_rad: f64,
    pub(crate) sweep_rad: f64,
    pub(crate) bulge: f64,
}

/// Subdivides a closed revision cloud polygon into deterministic CCW outward-bulging [`ScallopArc`]s.
pub(crate) fn revision_cloud_scallops(
    polygon: &[[f64; 2]],
    arc_radius_mm: f64,
) -> Result<Vec<ScallopArc>, DrawError> {
    if polygon.len() < 3 {
        return Err(DrawError::Export(
            "revision cloud polygon must contain at least 3 vertices".to_owned(),
        ));
    }
    if !arc_radius_mm.is_finite() || arc_radius_mm <= 0.0 {
        return Err(DrawError::Export(format!(
            "revision cloud arc_radius_mm must be finite and positive, got {arc_radius_mm}"
        )));
    }
    for &[x, y] in polygon {
        if !x.is_finite() || !y.is_finite() {
            return Err(DrawError::Export(
                "revision cloud polygon contains non-finite vertex".to_owned(),
            ));
        }
    }

    // Normalize polygon winding to CCW so outward scallops consistently bulge right of each edge.
    let mut signed_area2 = 0.0_f64;
    for i in 0..polygon.len() {
        let a = polygon[i];
        let b = polygon[(i + 1) % polygon.len()];
        signed_area2 += a[0] * b[1] - b[0] * a[1];
    }
    let mut pts: Vec<[f64; 2]> = polygon.to_vec();
    if signed_area2 < 0.0 {
        pts.reverse();
    }

    // 120-degree CCW circular arc per chord: R = chord / sqrt(3), bulge = tan(30 deg) = 1 / sqrt(3).
    let sweep_rad = (2.0 * PI) / 3.0;
    let sqrt3 = 3.0_f64.sqrt();
    let bulge = 1.0 / sqrt3;
    let target_chord = 2.0 * arc_radius_mm;

    let mut scallops = Vec::new();
    for i in 0..pts.len() {
        let p = pts[i];
        let q = pts[(i + 1) % pts.len()];
        let dx = q[0] - p[0];
        let dy = q[1] - p[1];
        let edge_len = dx.hypot(dy);
        if edge_len <= 1e-9 {
            continue;
        }
        let n_seg = (edge_len / target_chord).round().max(1.0) as usize;
        let chord = edge_len / (n_seg as f64);
        let radius = chord / sqrt3;
        let center_offset = chord / (2.0 * sqrt3);
        let n_left = [-dy / edge_len, dx / edge_len];

        for k in 0..n_seg {
            let t0 = (k as f64) / (n_seg as f64);
            let t1 = ((k + 1) as f64) / (n_seg as f64);
            let start = [p[0] + dx * t0, p[1] + dy * t0];
            let end = if k + 1 == n_seg {
                q
            } else {
                [p[0] + dx * t1, p[1] + dy * t1]
            };
            let mid = [0.5 * (start[0] + end[0]), 0.5 * (start[1] + end[1])];
            let center = [
                mid[0] + n_left[0] * center_offset,
                mid[1] + n_left[1] * center_offset,
            ];
            let start_angle_rad = (start[1] - center[1]).atan2(start[0] - center[0]);
            scallops.push(ScallopArc {
                start,
                end,
                center,
                radius,
                start_angle_rad,
                sweep_rad,
                bulge,
            });
        }
    }

    if scallops.is_empty() {
        return Err(DrawError::Export(
            "revision cloud polygon has zero perimeter".to_owned(),
        ));
    }

    Ok(scallops)
}

/// Computes the positive CCW angular sweep in `[0, TAU]` from `start_rad` to `end_rad`.
#[inline]
#[must_use]
pub(crate) fn ccw_arc_sweep(start_rad: f64, end_rad: f64) -> f64 {
    let raw = end_rad - start_rad;
    if raw.abs() <= 1e-12 {
        return 0.0;
    }
    if raw > 0.0 {
        if raw >= TAU - 1e-12 { TAU } else { raw }
    } else {
        let wrapped = raw.rem_euclid(TAU);
        if wrapped <= 1e-12 { 0.0 } else { wrapped }
    }
}

/// Generates an ISO 5457 sheet border (20 mm left filing margin, 10 mm margins) and ISO 7200 title block.
#[must_use]
pub fn generate_title_block(
    paper: PaperSize,
    orientation: PaperOrientation,
    scale: DrawingScale,
    spec: &TitleBlockSpec,
) -> Vec<SheetPrimitive> {
    let (w, h) = paper.dimensions_mm(orientation);
    let left = 20.0;
    let right = w - 10.0;
    let bottom = 10.0;
    let top = h - 10.0;

    let mut out = Vec::with_capacity(48);

    // Inner ISO drawing border (20 mm left binding margin, 10 mm top/right/bottom margins).
    push_rect(&mut out, left, bottom, right, top, DrawingLayer::Border);

    // Filing margin marker ticks along left edge at mid-height.
    let mid_y = 0.5 * (bottom + top);
    out.push(SheetPrimitive::Line {
        a: [5.0, mid_y],
        b: [left, mid_y],
        layer: DrawingLayer::Border,
    });

    // ISO 7200 title block anchored at bottom-right inside border.
    let tb_w = (right - left).min(180.0);
    let tb_h = 60.0;
    let x0 = right - tb_w;
    let x1 = right;
    let y0 = bottom;
    let y1 = bottom + tb_h;

    push_rect(&mut out, x0, y0, x1, y1, DrawingLayer::TitleBlk);

    // Split left approval stamp zone (62 mm) and right metadata table (up to 118 mm).
    let stamp_w = (tb_w * (62.0 / 180.0)).min(62.0);
    let x_split = x0 + stamp_w;
    out.push(SheetPrimitive::Line {
        a: [x_split, y0],
        b: [x_split, y1],
        layer: DrawingLayer::TitleBlk,
    });

    // Stamp box horizontal dividers: header band [y=62..70], stamp body [y=26..62], client [y=10..26].
    let y_stamp_hdr = y1 - 8.0;
    let y_row3 = y0 + 16.0;
    let y_row2 = y0 + 30.0;
    let y_row1 = y0 + 44.0;

    out.push(SheetPrimitive::Line {
        a: [x0, y_stamp_hdr],
        b: [x_split, y_stamp_hdr],
        layer: DrawingLayer::TitleBlk,
    });
    out.push(SheetPrimitive::Line {
        a: [x0, y_row3],
        b: [x1, y_row3],
        layer: DrawingLayer::TitleBlk,
    });

    // Right metadata horizontal rows.
    out.push(SheetPrimitive::Line {
        a: [x_split, y_row1],
        b: [x1, y_row1],
        layer: DrawingLayer::TitleBlk,
    });
    out.push(SheetPrimitive::Line {
        a: [x_split, y_row2],
        b: [x1, y_row2],
        layer: DrawingLayer::TitleBlk,
    });

    // Bottom right metadata sub-cells: SCALE | DATE | DWG NO | REV/SHEET.
    let right_w = x1 - x_split;
    let col1 = x_split + right_w * 0.24;
    let col2 = x_split + right_w * 0.48;
    let col3 = x_split + right_w * 0.76;
    for cx in [col1, col2, col3] {
        out.push(SheetPrimitive::Line {
            a: [cx, y0],
            b: [cx, y_row3],
            layer: DrawingLayer::TitleBlk,
        });
    }

    // Stamp box text placements.
    let stamp_cx = 0.5 * (x0 + x_split);
    push_anno_text(
        &mut out,
        [stamp_cx, y_stamp_hdr + 2.5],
        2.5,
        format!("AUTHORITY: {}", spec.authority),
        TextAlign::Center,
    );
    push_anno_text(
        &mut out,
        [stamp_cx, 0.5 * (y_row3 + y_stamp_hdr) + 3.0],
        2.5,
        "PERMIT SUBMISSION",
        TextAlign::Center,
    );
    push_anno_text(
        &mut out,
        [stamp_cx, 0.5 * (y_row3 + y_stamp_hdr) - 3.0],
        2.2,
        format!("ISO {} / APPROVAL STAMP", paper.label()),
        TextAlign::Center,
    );
    push_anno_text(
        &mut out,
        [x0 + 2.5, y0 + 9.5],
        2.0,
        "CLIENT",
        TextAlign::Left,
    );
    push_anno_text(
        &mut out,
        [x0 + 2.5, y0 + 3.5],
        2.5,
        spec.client_name.clone(),
        TextAlign::Left,
    );

    // Right metadata text placements.
    push_anno_text(
        &mut out,
        [x_split + 2.5, y_row1 + 10.5],
        2.0,
        "PROJECT",
        TextAlign::Left,
    );
    push_anno_text(
        &mut out,
        [x_split + 2.5, y_row1 + 4.0],
        3.2,
        spec.project_title.clone(),
        TextAlign::Left,
    );
    push_anno_text(
        &mut out,
        [x_split + 2.5, y_row2 + 9.0],
        2.0,
        "DRAWING TITLE",
        TextAlign::Left,
    );
    push_anno_text(
        &mut out,
        [x_split + 2.5, y_row2 + 3.0],
        3.0,
        spec.drawing_title.clone(),
        TextAlign::Left,
    );
    push_anno_text(
        &mut out,
        [x_split + 2.5, y_row3 + 9.0],
        2.0,
        format!("DESIGNER: {}", spec.designer_name),
        TextAlign::Left,
    );
    push_anno_text(
        &mut out,
        [x_split + 2.5, y_row3 + 3.0],
        2.2,
        format!("REG NO: {}", spec.designer_reg_no),
        TextAlign::Left,
    );

    // Bottom sub-cells.
    for (cx, hdr, val, val_h) in [
        (x_split + 2.0, "SCALE".to_owned(), scale.label(), 2.5),
        (col1 + 2.0, "DATE".to_owned(), spec.date_iso.clone(), 2.2),
        (
            col2 + 2.0,
            "DRAWING NO".to_owned(),
            spec.drawing_no.clone(),
            2.5,
        ),
        (
            col3 + 2.0,
            format!("REV {}", spec.revision),
            spec.sheet_index.clone(),
            2.2,
        ),
    ] {
        push_anno_text(&mut out, [cx, y0 + 10.0], 1.8, hdr, TextAlign::Left);
        push_anno_text(&mut out, [cx, y0 + 3.5], val_h, val, TextAlign::Left);
    }

    out
}

/// Generates an alternating filled/open metric scale bar at `origin_mm` for `scale`.
#[must_use]
pub fn generate_scale_bar(origin_mm: [f64; 2], scale: DrawingScale) -> Vec<SheetPrimitive> {
    let ox = origin_mm[0];
    let oy = origin_mm[1];
    let mm_per_m = scale.mm_per_meter();

    // Select a standard metric step in meters so 5 segments span roughly 40..100 mm on paper.
    const CANDIDATE_STEPS_M: [f64; 10] = [0.1, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 20.0, 50.0, 100.0];
    let mut step_m = 1.0_f64;
    for candidate in CANDIDATE_STEPS_M {
        let total_mm = candidate * 5.0 * mm_per_m;
        step_m = candidate;
        if total_mm >= 40.0 {
            break;
        }
    }

    let seg_mm = step_m * mm_per_m;
    let bar_h = 2.5_f64;
    let n_segs = 5_usize;
    let mut out = Vec::with_capacity(28);

    // Header label above scale bar.
    push_anno_text(
        &mut out,
        [ox, oy + bar_h + 4.5],
        2.4,
        format!("GRAPHIC SCALE {} (METERS)", scale.label()),
        TextAlign::Left,
    );

    // Alternating filled/open main segments.
    for i in 0..n_segs {
        let x0 = ox + i as f64 * seg_mm;
        let x1 = ox + (i + 1) as f64 * seg_mm;
        let ring = vec![[x0, oy], [x1, oy], [x1, oy + bar_h], [x0, oy + bar_h]];
        if i.is_multiple_of(2) {
            out.push(SheetPrimitive::Polygon {
                rings: vec![ring.clone()],
                layer: DrawingLayer::TitleBlk,
                fill: true,
            });
        }
        out.push(SheetPrimitive::Polygon {
            rings: vec![ring],
            layer: DrawingLayer::TitleBlk,
            fill: false,
        });
    }

    // Exact millimeter sub-ticks on the first segment (5 subdivisions).
    let sub_divs = 5_usize;
    let sub_mm = seg_mm / sub_divs as f64;
    for s in 1..sub_divs {
        let sx = ox + s as f64 * sub_mm;
        out.push(SheetPrimitive::Line {
            a: [sx, oy - 1.0],
            b: [sx, oy + bar_h],
            layer: DrawingLayer::Dim,
        });
    }

    // Major vertical tick lines and numeric labels.
    for i in 0..=n_segs {
        let tx = ox + i as f64 * seg_mm;
        out.push(SheetPrimitive::Line {
            a: [tx, oy - 1.5],
            b: [tx, oy + bar_h + 1.5],
            layer: DrawingLayer::Dim,
        });

        let meters = i as f64 * step_m;
        let tick_label = if (meters - meters.round()).abs() < 1e-9 {
            if i == n_segs {
                format!("{} m", meters.round() as i64)
            } else {
                format!("{}", meters.round() as i64)
            }
        } else if i == n_segs {
            format!("{meters:.1} m")
        } else {
            format!("{meters:.1}")
        };
        push_anno_text(&mut out, [tx, oy - 4.2], 2.0, tick_label, TextAlign::Center);
    }

    out
}

fn push_anno_text(
    out: &mut Vec<SheetPrimitive>,
    pos: [f64; 2],
    height_mm: f64,
    content: impl Into<String>,
    align: TextAlign,
) {
    out.push(SheetPrimitive::Text {
        pos,
        height_mm,
        content: content.into(),
        layer: DrawingLayer::AnnoText,
        align,
    });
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
        DrawingScale, PaperOrientation, PaperSize, SheetPrimitive, TitleBlockSpec,
        generate_scale_bar, generate_title_block,
    };
    use crate::error::DrawError;
    use crate::layers::DrawingLayer;

    #[test]
    fn paper_sizes_and_scales_match_iso_standards() -> Result<(), DrawError> {
        assert_eq!(
            PaperSize::IsoA1.dimensions_mm(PaperOrientation::Landscape),
            (841.0, 594.0)
        );
        assert_eq!(
            PaperSize::IsoA3.dimensions_mm(PaperOrientation::Landscape),
            (420.0, 297.0)
        );
        assert_eq!(
            PaperSize::IsoA4.dimensions_mm(PaperOrientation::Portrait),
            (210.0, 297.0)
        );

        let s100 = DrawingScale::scale_1_100();
        assert!((s100.mm_per_meter() - 10.0).abs() < 1e-12);
        assert_eq!(s100.label(), "1:100");

        let s50 = DrawingScale::scale_1_50();
        assert!((s50.mm_per_meter() - 20.0).abs() < 1e-12);
        assert_eq!(s50.label(), "1:50");

        let s200 = DrawingScale::scale_1_200();
        assert!((s200.mm_per_meter() - 5.0).abs() < 1e-12);
        assert_eq!(s200.label(), "1:200");

        let custom = DrawingScale::custom(25.0)?;
        assert!((custom.mm_per_meter() - 40.0).abs() < 1e-12);
        assert!(matches!(
            DrawingScale::custom(0.0),
            Err(DrawError::InvalidScale(_))
        ));
        assert!(matches!(
            DrawingScale::custom(f64::NAN),
            Err(DrawError::InvalidScale(_))
        ));
        Ok(())
    }

    #[test]
    fn title_block_and_scale_bar_fit_inside_iso_margins() {
        let spec = TitleBlockSpec {
            project_title: "PROPOSED OFFICE BUILDING".to_owned(),
            drawing_title: "GROUND FLOOR PLAN".to_owned(),
            drawing_no: "A-101".to_owned(),
            revision: "P1".to_owned(),
            authority: "CITY PLANNING".to_owned(),
            designer_name: "J. SMITH, AIA".to_owned(),
            designer_reg_no: "AIA-1234".to_owned(),
            date_iso: "2026-12-04".to_owned(),
            client_name: "ACME DEVELOPMENT CORP".to_owned(),
            sheet_index: "1 OF 5".to_owned(),
        };

        for (paper, orient) in [
            (PaperSize::IsoA1, PaperOrientation::Landscape),
            (PaperSize::IsoA3, PaperOrientation::Landscape),
            (PaperSize::IsoA4, PaperOrientation::Portrait),
        ] {
            let (w, h) = paper.dimensions_mm(orient);
            let prims = generate_title_block(paper, orient, DrawingScale::scale_1_100(), &spec);
            assert!(!prims.is_empty());
            assert!(prims.iter().any(|p| p.layer() == DrawingLayer::Border));
            assert!(prims.iter().any(|p| p.layer() == DrawingLayer::TitleBlk));
            assert!(prims.iter().any(|p| {
                matches!(
                    p,
                    SheetPrimitive::Text { content, .. } if content.contains("CITY PLANNING")
                )
            }));
            assert!(prims.iter().any(|p| {
                matches!(
                    p,
                    SheetPrimitive::Text { content, .. } if content.contains("J. SMITH, AIA")
                )
            }));
            assert!(prims.iter().any(|p| {
                matches!(
                    p,
                    SheetPrimitive::Text { content, .. } if content.contains("AIA-1234")
                )
            }));

            // Ensure border lines respect 20 mm left margin and 10 mm right/top/bottom margins.
            let has_left_margin = prims.iter().any(|p| {
                matches!(
                    p,
                    SheetPrimitive::Line { a, b, layer: DrawingLayer::Border }
                    if (a[0] - 20.0).abs() < 1e-9 && (b[0] - 20.0).abs() < 1e-9 && (b[1] - a[1]).abs() > 100.0
                )
            });
            assert!(has_left_margin);
            let has_right_margin = prims.iter().any(|p| {
                matches!(
                    p,
                    SheetPrimitive::Line { a, b, layer: DrawingLayer::Border }
                    if (a[0] - (w - 10.0)).abs() < 1e-9 && (b[0] - (w - 10.0)).abs() < 1e-9 && (a[1] - 10.0).abs() < 1e-9 && (b[1] - (h - 10.0)).abs() < 1e-9
                )
            });
            assert!(has_right_margin);
        }

        let bar = generate_scale_bar([30.0, 22.0], DrawingScale::scale_1_100());
        let filled_count = bar
            .iter()
            .filter(|p| matches!(p, SheetPrimitive::Polygon { fill: true, .. }))
            .count();
        let open_count = bar
            .iter()
            .filter(|p| matches!(p, SheetPrimitive::Polygon { fill: false, .. }))
            .count();
        assert_eq!(filled_count, 3);
        assert_eq!(open_count, 5);
    }
}
