//! Pure-Rust engineering calculation dossier PDF/A-2b exporter and vector beam diagram renderer.
//!
//! Renders structural Shear Force $V(x)$ and Bending Moment $M(x)$ diagrams to deterministic SVG
//! and compiles multi-section ISO 19005-2 PDF/A-2b calculation dossiers reusing `aecr-draw`'s
//! archival writer (embedded sRGB ICC profile, Type3 vector font, `/ToUnicode` CMap, and XMP).

use std::fmt::Write as _;

use aecr_pig::RevisionId;
use serde::{Deserialize, Serialize};

use crate::error::DrawError;
use crate::export_pdf_a::{PdfA2bOptions, to_pdf_a2b};
use crate::export_svg::XmlEscaped;
use crate::layers::DrawingLayer;
use crate::paper::{PaperOrientation, PaperSize, SheetPrimitive, TextAlign, TitleBlockSpec};
use crate::sheet::EvaluatedSheet;

const A4_WIDTH_MM: f64 = 210.0;
const A4_HEIGHT_MM: f64 = 297.0;
const MARGIN_MM: f64 = 10.0;

/// Cover and identification metadata for an [`EngineeringDossier`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DossierHeader {
    /// Project display name.
    pub project_name: String,
    /// ISO 19650 container identifier.
    pub container_id: String,
    /// Revision tag (for example, `"R1"` or `"P01.01"`).
    pub revision: String,
    /// ISO 8601 issue date (`YYYY-MM-DD`).
    pub date_iso: String,
    /// Responsible engineer or author name.
    pub engineer: String,
    /// Governing regulatory authority or design standard reference.
    pub authority_ref: String,
}

/// Sampled shear force $V(x)$ and bending moment $M(x)$ series along a structural beam span.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BeamDiagramSeries {
    /// Structural member identifier and load description.
    pub label: String,
    /// Clear beam span length in meters.
    pub span_m: f64,
    /// Ordered longitudinal station coordinates in meters (`0..=span_m`).
    pub stations_m: Vec<f64>,
    /// Shear force $V(x)$ at each station in kilonewtons (`kN`).
    pub shear_kn: Vec<f64>,
    /// Bending moment $M(x)$ at each station in kilonewton-meters (`kN*m`).
    pub moment_knm: Vec<f64>,
    /// Peak design utilization ratio (`demand / capacity`, e.g. `0.72`).
    pub max_utilization: f64,
}

impl BeamDiagramSeries {
    /// Constructs an analytical simply-supported beam diagram under uniform distributed load `w_kn_m`.
    ///
    /// Computes $V(x) = w (L/2 - x)$ and $M(x) = \frac{w x (L - x)}{2}$ at `samples` stations.
    #[must_use]
    pub fn simply_supported_udl(
        label: impl Into<String>,
        span_m: f64,
        w_kn_m: f64,
        max_utilization: f64,
        samples: usize,
    ) -> Self {
        let count = samples.max(2);
        let l = if span_m.is_finite() && span_m > 0.0 {
            span_m
        } else {
            1.0
        };
        let w = if w_kn_m.is_finite() { w_kn_m } else { 0.0 };
        let mut stations_m = Vec::with_capacity(count);
        let mut shear_kn = Vec::with_capacity(count);
        let mut moment_knm = Vec::with_capacity(count);
        let denom = (count - 1) as f64;
        for idx in 0..count {
            let x = l * (idx as f64) / denom;
            let v = w * (0.5 * l - x);
            let m = 0.5 * w * x * (l - x);
            stations_m.push(x);
            shear_kn.push(v);
            moment_knm.push(m);
        }
        Self {
            label: label.into(),
            span_m: l,
            stations_m,
            shear_kn,
            moment_knm,
            max_utilization: if max_utilization.is_finite() {
                max_utilization.max(0.0)
            } else {
                0.0
            },
        }
    }
}

/// One deterministic compliance or physics audit row inside an [`EngineeringDossier`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckAuditRow {
    /// Engineering discipline (for example, `"Structural"`, `"MEP"`, `"Architecture"`).
    pub discipline: String,
    /// Verification check display name.
    pub check_name: String,
    /// Governing design code or clause reference.
    pub clause_ref: String,
    /// Verification outcome badge (`"PASS"`, `"FAIL"`, `"STALE"`, etc.).
    pub status: String,
    /// Concise engineering summary or diagnostic finding.
    pub summary: String,
}

/// Complete structured engineering calculation dossier ready for PDF/A-2b archival export.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EngineeringDossier {
    /// Cover and document identification metadata.
    pub header: DossierHeader,
    /// Deterministic compliance and physics verification rows.
    pub checks: Vec<CheckAuditRow>,
    /// Structural beam shear and bending moment diagram series.
    pub diagrams: Vec<BeamDiagramSeries>,
    /// Optional formatted 5D BOQ total cost label.
    pub boq_total_label: Option<String>,
}

/// Renders a crisp vector SVG containing stacked Shear Force $V(x)$ and Bending Moment $M(x)$
/// diagrams with axes, zero lines, shaded areas, peak annotations, and a utilization badge.
#[must_use]
pub fn render_beam_diagram_svg(series: &BeamDiagramSeries, width: f64, height: f64) -> String {
    let w = if width.is_finite() && width >= 240.0 {
        width
    } else {
        640.0
    };
    let h = if height.is_finite() && height >= 180.0 {
        height
    } else {
        320.0
    };

    let pad_l = 52.0;
    let pad_r = 22.0;
    let header_h = 34.0;
    let gap = 22.0;
    let pad_b = 26.0;
    let plot_w = (w - pad_l - pad_r).max(80.0);
    let plot_h = ((h - header_h - gap - pad_b) * 0.5).max(48.0);

    let span = if series.span_m.is_finite() && series.span_m > 0.0 {
        series.span_m
    } else {
        1.0
    };

    let util = if series.max_utilization.is_finite() {
        series.max_utilization.max(0.0)
    } else {
        0.0
    };
    let util_pct = util * 100.0;
    let (badge_bg, badge_fg) = if util > 1.0 {
        ("#fee2e2", "#b91c1c")
    } else if util > 0.85 {
        ("#fef3c7", "#b45309")
    } else {
        ("#dcfce7", "#15803d")
    };

    let mut svg = String::with_capacity(4096);
    let _ = writeln!(
        svg,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w:.0}\" height=\"{h:.0}\" viewBox=\"0 0 {w:.2} {h:.2}\">"
    );
    let _ = writeln!(
        svg,
        "  <rect x=\"0\" y=\"0\" width=\"{w:.2}\" height=\"{h:.2}\" rx=\"8\" fill=\"#0f172a\" stroke=\"#334155\" stroke-width=\"1\"/>"
    );

    // Header label and utilization badge.
    let _ = writeln!(
        svg,
        "  <text x=\"14\" y=\"22\" fill=\"#f8fafc\" font-family=\"monospace\" font-size=\"12\" font-weight=\"700\">{} (L = {:.2} m)</text>",
        XmlEscaped(&series.label),
        span
    );
    let badge_w = 112.0;
    let badge_x = w - badge_w - 12.0;
    let _ = writeln!(
        svg,
        "  <rect x=\"{badge_x:.2}\" y=\"8\" width=\"{badge_w:.2}\" height=\"20\" rx=\"10\" fill=\"{badge_bg}\"/>"
    );
    let _ = writeln!(
        svg,
        "  <text x=\"{:.2}\" y=\"22\" text-anchor=\"middle\" fill=\"{badge_fg}\" font-family=\"monospace\" font-size=\"11\" font-weight=\"700\">UTIL {:.0}%</text>",
        badge_x + badge_w * 0.5,
        util_pct
    );

    // Upper panel: Shear Force V(x) (kN)
    let v_top = header_h + 6.0;
    append_svg_diagram_panel(
        &mut svg,
        SvgPanelSpec {
            title: "Shear Force V(x) [kN]",
            unit: "kN",
            x0: pad_l,
            y0: v_top,
            plot_w,
            plot_h,
            span_m: span,
            stations: &series.stations_m,
            values: &series.shear_kn,
            stroke_hex: "#38bdf8",
            fill_rgba: "rgba(56,189,248,0.22)",
            invert_positive_down: false,
        },
    );

    // Lower panel: Bending Moment M(x) (kN*m)
    let m_top = v_top + plot_h + gap;
    append_svg_diagram_panel(
        &mut svg,
        SvgPanelSpec {
            title: "Bending Moment M(x) [kN*m]",
            unit: "kN*m",
            x0: pad_l,
            y0: m_top,
            plot_w,
            plot_h,
            span_m: span,
            stations: &series.stations_m,
            values: &series.moment_knm,
            stroke_hex: "#f59e0b",
            fill_rgba: "rgba(245,158,11,0.22)",
            invert_positive_down: false,
        },
    );

    svg.push_str("</svg>\n");
    svg
}

struct SvgPanelSpec<'a> {
    title: &'a str,
    unit: &'a str,
    x0: f64,
    y0: f64,
    plot_w: f64,
    plot_h: f64,
    span_m: f64,
    stations: &'a [f64],
    values: &'a [f64],
    stroke_hex: &'a str,
    fill_rgba: &'a str,
    invert_positive_down: bool,
}

struct CurveStats {
    min_v: f64,
    max_v: f64,
    peak_abs: f64,
    peak_val: f64,
    peak_x: f64,
}

fn compute_curve_stats(stations: &[f64], values: &[f64]) -> CurveStats {
    let mut stats = CurveStats {
        min_v: 0.0,
        max_v: 0.0,
        peak_abs: 0.0,
        peak_val: 0.0,
        peak_x: 0.0,
    };
    for (&x, &v) in stations.iter().zip(values.iter()) {
        if v.is_finite() && x.is_finite() {
            stats.min_v = stats.min_v.min(v);
            stats.max_v = stats.max_v.max(v);
            if v.abs() >= stats.peak_abs {
                stats.peak_abs = v.abs();
                stats.peak_val = v;
                stats.peak_x = x;
            }
        }
    }
    stats
}

fn append_svg_diagram_panel(out: &mut String, spec: SvgPanelSpec<'_>) {
    let x1 = spec.x0 + spec.plot_w;
    let y1 = spec.y0 + spec.plot_h;

    let _ = writeln!(
        out,
        "  <rect x=\"{:.2}\" y=\"{:.2}\" width=\"{:.2}\" height=\"{:.2}\" fill=\"#1e293b\" stroke=\"#334155\" stroke-width=\"1\"/>",
        spec.x0, spec.y0, spec.plot_w, spec.plot_h
    );
    let _ = writeln!(
        out,
        "  <text x=\"{:.2}\" y=\"{:.2}\" fill=\"#cbd5e1\" font-family=\"monospace\" font-size=\"10\">{}</text>",
        spec.x0 + 6.0,
        spec.y0 + 13.0,
        XmlEscaped(spec.title)
    );

    let count = spec.stations.len().min(spec.values.len());
    let stats = compute_curve_stats(spec.stations, spec.values);

    let inner_top = spec.y0 + 18.0;
    let inner_bottom = y1 - 8.0;
    let inner_h = (inner_bottom - inner_top).max(16.0);
    let abs_bound = stats.peak_abs.max(1e-6);
    let (v_lo, v_hi) = if stats.min_v < 0.0 && stats.max_v > 0.0 {
        (-abs_bound * 1.1, abs_bound * 1.1)
    } else if stats.min_v < 0.0 {
        (-abs_bound * 1.15, abs_bound * 0.15)
    } else {
        (-abs_bound * 0.15, abs_bound * 1.15)
    };
    let v_span = (v_hi - v_lo).max(1e-6);

    let map_x = |x_m: f64| -> f64 {
        let t = (x_m / spec.span_m).clamp(0.0, 1.0);
        spec.x0 + t * spec.plot_w
    };
    let map_y = |val: f64| -> f64 {
        let norm = ((val - v_lo) / v_span).clamp(0.0, 1.0);
        if spec.invert_positive_down {
            inner_top + norm * inner_h
        } else {
            inner_bottom - norm * inner_h
        }
    };

    let y_zero = map_y(0.0);
    // Zero axis line.
    let _ = writeln!(
        out,
        "  <line x1=\"{:.2}\" y1=\"{y_zero:.2}\" x2=\"{x1:.2}\" y2=\"{y_zero:.2}\" stroke=\"#64748b\" stroke-width=\"1\" stroke-dasharray=\"4,3\"/>",
        spec.x0
    );
    // Left Y-axis ticks.
    let _ = writeln!(
        out,
        "  <text x=\"{:.2}\" y=\"{:.2}\" text-anchor=\"end\" fill=\"#94a3b8\" font-family=\"monospace\" font-size=\"9\">0</text>",
        spec.x0 - 6.0,
        y_zero + 3.0
    );

    let mut pts = spec.stations.iter().zip(spec.values.iter());
    if count >= 2
        && let Some((&first_station, &first_val)) = pts.next()
    {
        let mut poly_pts = String::with_capacity(count * 16);
        let mut area_pts = String::with_capacity((count + 2) * 16);
        let first_x = map_x(first_station);
        let first_y = map_y(first_val);
        let _ = write!(
            area_pts,
            "{first_x:.2},{y_zero:.2} {first_x:.2},{first_y:.2}"
        );
        let _ = write!(poly_pts, "{first_x:.2},{first_y:.2}");
        let mut last_x = first_x;
        for (&station, &val) in pts {
            let sx = map_x(station);
            let sy = map_y(val);
            last_x = sx;
            let _ = write!(poly_pts, " {sx:.2},{sy:.2}");
            let _ = write!(area_pts, " {sx:.2},{sy:.2}");
        }
        let _ = write!(area_pts, " {last_x:.2},{y_zero:.2}");

        let _ = writeln!(
            out,
            "  <polygon points=\"{area_pts}\" fill=\"{}\" stroke=\"none\"/>",
            spec.fill_rgba
        );
        let _ = writeln!(
            out,
            "  <polyline points=\"{poly_pts}\" fill=\"none\" stroke=\"{}\" stroke-width=\"2\" stroke-linejoin=\"round\" stroke-linecap=\"round\"/>",
            spec.stroke_hex
        );

        // Peak annotation marker.
        let px = map_x(stats.peak_x);
        let py = map_y(stats.peak_val);
        let _ = writeln!(
            out,
            "  <circle cx=\"{px:.2}\" cy=\"{py:.2}\" r=\"3.2\" fill=\"{}\"/>",
            spec.stroke_hex
        );
        let _ = writeln!(
            out,
            "  <text x=\"{:.2}\" y=\"{:.2}\" text-anchor=\"end\" fill=\"#f8fafc\" font-family=\"monospace\" font-size=\"10\" font-weight=\"600\">Peak: {:+.1} {} @ {:.2}m</text>",
            x1 - 6.0,
            spec.y0 + 13.0,
            stats.peak_val,
            spec.unit,
            stats.peak_x
        );
    }

    // Span end labels along bottom axis.
    let _ = writeln!(
        out,
        "  <text x=\"{:.2}\" y=\"{:.2}\" fill=\"#94a3b8\" font-family=\"monospace\" font-size=\"9\">0.00m</text>",
        spec.x0,
        y1 + 11.0
    );
    let _ = writeln!(
        out,
        "  <text x=\"{x1:.2}\" y=\"{:.2}\" text-anchor=\"end\" fill=\"#94a3b8\" font-family=\"monospace\" font-size=\"9\">{:.2}m</text>",
        y1 + 11.0,
        spec.span_m
    );
}

/// Exports an [`EngineeringDossier`] to a deterministic ISO 19005-2 PDF/A-2b archival document.
///
/// Reuses `aecr-draw`'s PDF/A-2b writer (embedded sRGB ICC profile, Type3 vector font with
/// `/ToUnicode` CMap, and XMP metadata) over a structured ISO A4 Portrait calculation sheet
/// containing the header block, compliance audit table, vector shear/moment plots, and sign-off.
pub fn export_dossier_pdf_a2b(dossier: &EngineeringDossier) -> Result<Vec<u8>, DrawError> {
    validate_dossier(dossier)?;

    let mut prims: Vec<SheetPrimitive> = Vec::with_capacity(256);
    let x_left = MARGIN_MM;
    let x_right = A4_WIDTH_MM - MARGIN_MM;
    let content_w = x_right - x_left;

    // Outer sheet border.
    push_rect_stroke(
        &mut prims,
        x_left,
        MARGIN_MM,
        content_w,
        A4_HEIGHT_MM - 2.0 * MARGIN_MM,
        DrawingLayer::WallCut,
    );

    append_dossier_header(&mut prims, dossier, x_left, x_right, content_w);
    append_dossier_audit_table(&mut prims, &dossier.checks, x_left, x_right);
    append_dossier_diagrams(&mut prims, &dossier.diagrams, x_left, content_w);
    append_dossier_signoff(&mut prims, &dossier.header, x_left, x_right, content_w);

    let sheet = EvaluatedSheet {
        paper: PaperSize::IsoA4,
        orientation: PaperOrientation::Portrait,
        width_mm: A4_WIDTH_MM,
        height_mm: A4_HEIGHT_MM,
        title_block: TitleBlockSpec {
            project_title: dossier.header.project_name.clone(),
            drawing_title: format!("Engineering Dossier - {}", dossier.header.project_name),
            drawing_no: dossier.header.container_id.clone(),
            revision: dossier.header.revision.clone(),
            authority: dossier.header.authority_ref.clone(),
            designer_name: dossier.header.engineer.clone(),
            designer_reg_no: dossier.header.container_id.clone(),
            date_iso: dossier.header.date_iso.clone(),
            client_name: dossier.header.project_name.clone(),
            sheet_index: "1 OF 1".to_owned(),
        },
        primitives: prims,
        revision: RevisionId::ZERO,
        clip_regions: Vec::new(),
    };

    let artifact = to_pdf_a2b(&sheet, &PdfA2bOptions::default())?;
    Ok(artifact.bytes)
}

fn append_dossier_header(
    prims: &mut Vec<SheetPrimitive>,
    dossier: &EngineeringDossier,
    x_left: f64,
    x_right: f64,
    content_w: f64,
) {
    // 1. Vector Header Block (y = 254..287 mm)
    let hdr_bottom = 254.0;
    let hdr_top = A4_HEIGHT_MM - MARGIN_MM;
    push_line(
        prims,
        [x_left, hdr_bottom],
        [x_right, hdr_bottom],
        DrawingLayer::WallCut,
    );
    push_line(
        prims,
        [x_left, hdr_top - 10.0],
        [x_right, hdr_top - 10.0],
        DrawingLayer::Dim,
    );

    push_text(
        prims,
        [x_left + 3.0, hdr_top - 6.5],
        3.6,
        "ENGINEERING CALCULATION DOSSIER",
        DrawingLayer::WallCut,
        TextAlign::Left,
    );
    push_text(
        prims,
        [x_right - 3.0, hdr_top - 6.5],
        2.6,
        &truncate_ascii(&dossier.header.authority_ref, 32),
        DrawingLayer::AnnoText,
        TextAlign::Right,
    );

    let col_mid = x_left + content_w * 0.52;
    push_line(
        prims,
        [col_mid, hdr_bottom],
        [col_mid, hdr_top - 10.0],
        DrawingLayer::Dim,
    );

    let left_meta = [
        format!(
            "PROJECT: {}",
            truncate_ascii(&dossier.header.project_name, 34)
        ),
        format!(
            "CONTAINER: {}",
            truncate_ascii(&dossier.header.container_id, 30)
        ),
        format!("ENGINEER: {}", truncate_ascii(&dossier.header.engineer, 32)),
    ];
    let boq_line = dossier.boq_total_label.as_deref().map_or_else(
        || "5D BOQ: N/A".to_owned(),
        |v| format!("5D BOQ: {}", truncate_ascii(v, 26)),
    );
    let right_meta = [
        format!("REVISION: {}", truncate_ascii(&dossier.header.revision, 22)),
        format!("DATE: {}", truncate_ascii(&dossier.header.date_iso, 22)),
        boq_line,
    ];

    for (idx, line) in left_meta.iter().enumerate() {
        let y = hdr_top - 15.5 - (idx as f64) * 6.5;
        push_text(
            prims,
            [x_left + 3.0, y],
            2.3,
            line,
            DrawingLayer::AnnoText,
            TextAlign::Left,
        );
    }
    for (idx, line) in right_meta.iter().enumerate() {
        let y = hdr_top - 15.5 - (idx as f64) * 6.5;
        push_text(
            prims,
            [col_mid + 3.0, y],
            2.3,
            line,
            DrawingLayer::AnnoText,
            TextAlign::Left,
        );
    }
}

fn append_dossier_audit_table(
    prims: &mut Vec<SheetPrimitive>,
    checks: &[CheckAuditRow],
    x_left: f64,
    x_right: f64,
) {
    // 2. Compliance & Physics Audit Table (y = 174..250 mm)
    let table_top = 248.0;
    push_text(
        prims,
        [x_left + 3.0, table_top],
        2.8,
        "1. COMPLIANCE & PHYSICS VERIFICATION AUDIT",
        DrawingLayer::WallCut,
        TextAlign::Left,
    );

    let cols = [
        x_left + 2.0,
        x_left + 28.0,
        x_left + 64.0,
        x_left + 94.0,
        x_left + 112.0,
    ];
    let tbl_y_hdr = table_top - 5.5;
    push_line(
        prims,
        [x_left + 2.0, tbl_y_hdr + 3.5],
        [x_right - 2.0, tbl_y_hdr + 3.5],
        DrawingLayer::WallElev,
    );
    push_line(
        prims,
        [x_left + 2.0, tbl_y_hdr - 1.5],
        [x_right - 2.0, tbl_y_hdr - 1.5],
        DrawingLayer::WallElev,
    );

    let col_titles = ["DISCIPLINE", "CHECK", "CLAUSE", "STATUS", "SUMMARY"];
    for (&cx, title) in cols.iter().zip(col_titles.iter()) {
        push_text(
            prims,
            [cx + 1.0, tbl_y_hdr],
            2.0,
            title,
            DrawingLayer::WallCut,
            TextAlign::Left,
        );
    }

    let max_rows = 11_usize;
    let row_h = 5.4;
    if checks.is_empty() {
        push_text(
            prims,
            [x_left + 3.0, tbl_y_hdr - 6.5],
            2.1,
            "No verification checks recorded for this revision.",
            DrawingLayer::AnnoText,
            TextAlign::Left,
        );
    } else {
        for (idx, row) in checks.iter().take(max_rows).enumerate() {
            let ry = tbl_y_hdr - 5.2 - (idx as f64) * row_h;
            push_text(
                prims,
                [cols[0] + 1.0, ry],
                1.9,
                &truncate_ascii(&row.discipline, 13),
                DrawingLayer::AnnoText,
                TextAlign::Left,
            );
            push_text(
                prims,
                [cols[1] + 1.0, ry],
                1.9,
                &truncate_ascii(&row.check_name, 19),
                DrawingLayer::AnnoText,
                TextAlign::Left,
            );
            push_text(
                prims,
                [cols[2] + 1.0, ry],
                1.9,
                &truncate_ascii(&row.clause_ref, 15),
                DrawingLayer::AnnoText,
                TextAlign::Left,
            );
            push_text(
                prims,
                [cols[3] + 1.0, ry],
                1.9,
                &truncate_ascii(&row.status, 8),
                DrawingLayer::WallCut,
                TextAlign::Left,
            );
            push_text(
                prims,
                [cols[4] + 1.0, ry],
                1.85,
                &truncate_ascii(&row.summary, 42),
                DrawingLayer::AnnoText,
                TextAlign::Left,
            );
            push_line(
                prims,
                [x_left + 2.0, ry - 1.4],
                [x_right - 2.0, ry - 1.4],
                DrawingLayer::Grid,
            );
        }
    }
}

fn append_dossier_diagrams(
    prims: &mut Vec<SheetPrimitive>,
    diagrams: &[BeamDiagramSeries],
    x_left: f64,
    content_w: f64,
) {
    // 3. Vector Shear & Bending Moment Diagrams (y = 44..170 mm)
    let diag_section_top = 169.0;
    push_text(
        prims,
        [x_left + 3.0, diag_section_top],
        2.8,
        "2. STRUCTURAL SHEAR FORCE V(x) & BENDING MOMENT M(x) DIAGRAMS",
        DrawingLayer::WallCut,
        TextAlign::Left,
    );

    if diagrams.is_empty() {
        push_text(
            prims,
            [x_left + 3.0, diag_section_top - 8.0],
            2.1,
            "No structural beam diagrams attached.",
            DrawingLayer::AnnoText,
            TextAlign::Left,
        );
    } else {
        let shown = diagrams.len().min(2);
        let avail_h = 116.0;
        let slot_h = (avail_h - 4.0 * ((shown - 1) as f64)) / (shown as f64);
        for (idx, series) in diagrams.iter().take(shown).enumerate() {
            let box_top = diag_section_top - 5.0 - (idx as f64) * (slot_h + 4.0);
            let box_bottom = box_top - slot_h;
            append_pdf_beam_diagram(
                prims,
                series,
                x_left + 2.0,
                box_bottom,
                content_w - 4.0,
                slot_h,
            );
        }
    }
}

fn append_dossier_signoff(
    prims: &mut Vec<SheetPrimitive>,
    header: &DossierHeader,
    x_left: f64,
    x_right: f64,
    content_w: f64,
) {
    // 4. Sign-Off Block (y = 10..38 mm)
    let sign_top = 38.0;
    let sign_bottom = MARGIN_MM;
    push_line(
        prims,
        [x_left, sign_top],
        [x_right, sign_top],
        DrawingLayer::WallCut,
    );
    let col_w = content_w / 3.0;
    push_line(
        prims,
        [x_left + col_w, sign_bottom],
        [x_left + col_w, sign_top],
        DrawingLayer::Dim,
    );
    push_line(
        prims,
        [x_left + 2.0 * col_w, sign_bottom],
        [x_left + 2.0 * col_w, sign_top],
        DrawingLayer::Dim,
    );

    push_text(
        prims,
        [x_left + 3.0, sign_top - 5.0],
        2.0,
        "PREPARED BY",
        DrawingLayer::WallCut,
        TextAlign::Left,
    );
    push_text(
        prims,
        [x_left + 3.0, sign_top - 12.0],
        2.2,
        &truncate_ascii(&header.engineer, 24),
        DrawingLayer::AnnoText,
        TextAlign::Left,
    );
    push_text(
        prims,
        [x_left + 3.0, sign_bottom + 4.0],
        1.8,
        &format!("DATE: {}", truncate_ascii(&header.date_iso, 16)),
        DrawingLayer::AnnoText,
        TextAlign::Left,
    );

    push_text(
        prims,
        [x_left + col_w + 3.0, sign_top - 5.0],
        2.0,
        "CHECKED / APPROVED",
        DrawingLayer::WallCut,
        TextAlign::Left,
    );
    push_line(
        prims,
        [x_left + col_w + 3.0, sign_bottom + 10.0],
        [x_left + 2.0 * col_w - 4.0, sign_bottom + 10.0],
        DrawingLayer::Dim,
    );
    push_text(
        prims,
        [x_left + col_w + 3.0, sign_bottom + 4.0],
        1.8,
        "SIGN & REG. NO.",
        DrawingLayer::AnnoText,
        TextAlign::Left,
    );

    push_text(
        prims,
        [x_left + 2.0 * col_w + 3.0, sign_top - 5.0],
        2.0,
        "ARCHIVAL COMPLIANCE",
        DrawingLayer::WallCut,
        TextAlign::Left,
    );
    push_text(
        prims,
        [x_left + 2.0 * col_w + 3.0, sign_top - 12.0],
        2.0,
        "ISO 19005-2 PDF/A-2b",
        DrawingLayer::AnnoText,
        TextAlign::Left,
    );
    push_text(
        prims,
        [x_left + 2.0 * col_w + 3.0, sign_bottom + 4.0],
        1.8,
        "AECR DETERMINISTIC ENGINE",
        DrawingLayer::AnnoText,
        TextAlign::Left,
    );
}

fn validate_dossier(dossier: &EngineeringDossier) -> Result<(), DrawError> {
    for series in &dossier.diagrams {
        if !series.span_m.is_finite() || series.span_m <= 0.0 {
            return Err(DrawError::Export(format!(
                "beam diagram '{}' has invalid span_m {}",
                series.label, series.span_m
            )));
        }
        if !series.max_utilization.is_finite() || series.max_utilization < 0.0 {
            return Err(DrawError::Export(format!(
                "beam diagram '{}' has invalid max_utilization {}",
                series.label, series.max_utilization
            )));
        }
        if series.stations_m.len() != series.shear_kn.len()
            || series.stations_m.len() != series.moment_knm.len()
        {
            return Err(DrawError::Export(format!(
                "beam diagram '{}' has mismatched station/shear/moment lengths",
                series.label
            )));
        }
        if series
            .stations_m
            .iter()
            .chain(series.shear_kn.iter())
            .chain(series.moment_knm.iter())
            .any(|v| !v.is_finite())
        {
            return Err(DrawError::Export(format!(
                "beam diagram '{}' contains non-finite numeric values",
                series.label
            )));
        }
    }
    Ok(())
}

fn append_pdf_beam_diagram(
    prims: &mut Vec<SheetPrimitive>,
    series: &BeamDiagramSeries,
    x0: f64,
    y0: f64,
    w: f64,
    h: f64,
) {
    push_rect_stroke(prims, x0, y0, w, h, DrawingLayer::WallElev);

    let header_y = y0 + h - 4.5;
    push_text(
        prims,
        [x0 + 2.5, header_y],
        2.1,
        &format!(
            "{}  (L={:.2}m)",
            truncate_ascii(&series.label, 38),
            series.span_m
        ),
        DrawingLayer::WallCut,
        TextAlign::Left,
    );
    push_text(
        prims,
        [x0 + w - 2.5, header_y],
        2.1,
        &format!("UTIL: {:.0}%", series.max_utilization * 100.0),
        DrawingLayer::WallCut,
        TextAlign::Right,
    );

    let gap = 6.0;
    let panel_w = (w - 8.0 - gap) * 0.5;
    let panel_h = (h - 14.0).max(18.0);
    let panel_y = y0 + 5.0;

    append_pdf_curve_panel(
        prims,
        PdfCurvePanelSpec {
            title: "SHEAR V(x) [kN]",
            unit: "kN",
            x0: x0 + 4.0,
            y0: panel_y,
            w: panel_w,
            h: panel_h,
            span_m: series.span_m,
            stations: &series.stations_m,
            values: &series.shear_kn,
            curve_layer: DrawingLayer::WallCut,
        },
    );

    append_pdf_curve_panel(
        prims,
        PdfCurvePanelSpec {
            title: "MOMENT M(x) [kN*m]",
            unit: "kN*m",
            x0: x0 + 4.0 + panel_w + gap,
            y0: panel_y,
            w: panel_w,
            h: panel_h,
            span_m: series.span_m,
            stations: &series.stations_m,
            values: &series.moment_knm,
            curve_layer: DrawingLayer::Roof,
        },
    );
}

struct PdfCurvePanelSpec<'a> {
    title: &'a str,
    unit: &'a str,
    x0: f64,
    y0: f64,
    w: f64,
    h: f64,
    span_m: f64,
    stations: &'a [f64],
    values: &'a [f64],
    curve_layer: DrawingLayer,
}

fn append_pdf_curve_panel(prims: &mut Vec<SheetPrimitive>, spec: PdfCurvePanelSpec<'_>) {
    push_rect_stroke(prims, spec.x0, spec.y0, spec.w, spec.h, DrawingLayer::Dim);
    push_text(
        prims,
        [spec.x0 + 2.0, spec.y0 + spec.h - 3.5],
        1.8,
        spec.title,
        DrawingLayer::AnnoText,
        TextAlign::Left,
    );

    let count = spec.stations.len().min(spec.values.len());
    let mut pts = spec.stations.iter().zip(spec.values.iter());
    let Some((&x_first, &v_first)) = pts.next() else {
        return;
    };
    if count < 2 {
        return;
    }

    let stats = compute_curve_stats(spec.stations, spec.values);

    let abs_bound = stats.peak_abs.max(1e-6);
    let (v_lo, v_hi) = if stats.min_v < 0.0 && stats.max_v > 0.0 {
        (-abs_bound * 1.15, abs_bound * 1.15)
    } else if stats.min_v < 0.0 {
        (-abs_bound * 1.2, abs_bound * 0.15)
    } else {
        (-abs_bound * 0.15, abs_bound * 1.2)
    };
    let v_span = (v_hi - v_lo).max(1e-6);

    let plot_x0 = spec.x0 + 3.0;
    let plot_w = (spec.w - 6.0).max(10.0);
    let plot_y0 = spec.y0 + 3.5;
    let plot_h = (spec.h - 9.5).max(8.0);

    let map_x = |x_m: f64| plot_x0 + (x_m / spec.span_m).clamp(0.0, 1.0) * plot_w;
    let map_y = |v: f64| plot_y0 + ((v - v_lo) / v_span).clamp(0.0, 1.0) * plot_h;
    let y_zero = map_y(0.0);

    // Zero baseline.
    push_line(
        prims,
        [plot_x0, y_zero],
        [plot_x0 + plot_w, y_zero],
        DrawingLayer::Grid,
    );

    // Shaded area polygon and stroked polyline segments.
    let mut ring = Vec::with_capacity(count + 2);
    ring.push([map_x(x_first), y_zero]);
    let mut prev = [map_x(x_first), map_y(v_first)];
    ring.push(prev);
    for (&x, &v) in pts {
        let pt = [map_x(x), map_y(v)];
        push_line(prims, prev, pt, spec.curve_layer);
        ring.push(pt);
        prev = pt;
    }
    ring.push([prev[0], y_zero]);

    prims.push(SheetPrimitive::Polygon {
        rings: vec![ring],
        layer: DrawingLayer::Hatch,
        fill: false,
    });

    push_text(
        prims,
        [spec.x0 + spec.w - 2.0, spec.y0 + spec.h - 3.5],
        1.8,
        &format!("PEAK {:+.1} {}", stats.peak_val, spec.unit),
        DrawingLayer::WallCut,
        TextAlign::Right,
    );
}

fn push_line(prims: &mut Vec<SheetPrimitive>, a: [f64; 2], b: [f64; 2], layer: DrawingLayer) {
    prims.push(SheetPrimitive::Line { a, b, layer });
}

fn push_rect_stroke(
    prims: &mut Vec<SheetPrimitive>,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    layer: DrawingLayer,
) {
    let p0 = [x, y];
    let p1 = [x + w, y];
    let p2 = [x + w, y + h];
    let p3 = [x, y + h];
    push_line(prims, p0, p1, layer);
    push_line(prims, p1, p2, layer);
    push_line(prims, p2, p3, layer);
    push_line(prims, p3, p0, layer);
}

fn push_text(
    prims: &mut Vec<SheetPrimitive>,
    pos: [f64; 2],
    height_mm: f64,
    content: &str,
    layer: DrawingLayer,
    align: TextAlign,
) {
    prims.push(SheetPrimitive::Text {
        pos,
        height_mm,
        content: content.to_owned(),
        layer,
        align,
    });
}

fn truncate_ascii(raw: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(max_chars.min(raw.len()));
    for ch in raw.chars().take(max_chars) {
        let safe = if ch.is_ascii_graphic() || ch == ' ' {
            ch
        } else {
            '-'
        };
        out.push(safe);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{
        BeamDiagramSeries, CheckAuditRow, DossierHeader, EngineeringDossier,
        export_dossier_pdf_a2b, render_beam_diagram_svg,
    };
    use crate::error::DrawError;

    fn sample_dossier() -> EngineeringDossier {
        let beam = BeamDiagramSeries::simply_supported_udl(
            "BM-01 Roof Beam (w = 18.0 kN/m)",
            6.0,
            18.0,
            0.72,
            25,
        );
        EngineeringDossier {
            header: DossierHeader {
                project_name: "AECR Studio Pavilion".to_owned(),
                container_id: "AECR-STR-ZZ-00-CA-S-0001".to_owned(),
                revision: "R2".to_owned(),
                date_iso: "2026-12-05".to_owned(),
                engineer: "Ir. A. Rahman".to_owned(),
                authority_ref: "EN 1992-1-1 / ISO 19650".to_owned(),
            },
            checks: vec![
                CheckAuditRow {
                    discipline: "Structural".to_owned(),
                    check_name: "Beam Flexure ULS".to_owned(),
                    clause_ref: "EN 1992 Cl. 6.1".to_owned(),
                    status: "PASS".to_owned(),
                    summary: "M_Ed = 81.0 kN*m <= M_Rd = 112.5 kN*m (72%)".to_owned(),
                },
                CheckAuditRow {
                    discipline: "Structural".to_owned(),
                    check_name: "Beam Shear ULS".to_owned(),
                    clause_ref: "EN 1992 Cl. 6.2".to_owned(),
                    status: "PASS".to_owned(),
                    summary: "V_Ed = 54.0 kN <= V_Rd = 95.0 kN (57%)".to_owned(),
                },
            ],
            diagrams: vec![beam],
            boq_total_label: Some("USD 48,250.00".to_owned()),
        }
    }

    #[test]
    fn simply_supported_udl_matches_closed_form_peaks() {
        let beam = BeamDiagramSeries::simply_supported_udl("BM-01", 6.0, 18.0, 0.72, 25);
        assert_eq!(beam.stations_m.len(), 25);
        // V_max = w*L/2 = 54.0 kN at x = 0, -54.0 kN at x = L
        assert!((beam.shear_kn[0] - 54.0).abs() < 1e-9);
        assert!((beam.shear_kn[24] + 54.0).abs() < 1e-9);
        // M_max = w*L^2/8 = 81.0 kN*m at midspan (index 12)
        assert!((beam.moment_knm[12] - 81.0).abs() < 1e-9);
    }

    #[test]
    fn render_beam_diagram_svg_emits_polylines_shaded_areas_and_utilization() {
        let beam =
            BeamDiagramSeries::simply_supported_udl("BM-01 <Roof> & Beam", 6.0, 18.0, 0.72, 25);
        let svg = render_beam_diagram_svg(&beam, 680.0, 340.0);
        assert!(svg.starts_with("<svg "));
        assert!(svg.contains("</svg>"));
        assert!(svg.contains("BM-01 &lt;Roof&gt; &amp; Beam"));
        assert!(svg.contains("UTIL 72%"));
        assert!(svg.contains("<polyline "));
        assert!(svg.contains("<polygon "));
        assert!(svg.contains("Shear Force V(x) [kN]"));
        assert!(svg.contains("Bending Moment M(x) [kN*m]"));
        assert!(svg.contains("+54.0 kN") || svg.contains("-54.0 kN"));
        assert!(svg.contains("+81.0 kN*m"));
    }

    #[test]
    fn export_dossier_pdf_a2b_produces_valid_archival_pdf_with_vector_geometry()
    -> Result<(), DrawError> {
        let dossier = sample_dossier();
        let pdf = export_dossier_pdf_a2b(&dossier)?;
        assert!(pdf.starts_with(b"%PDF-1.7\n"));
        assert!(pdf.len() > 8192);

        let text = String::from_utf8_lossy(&pdf);
        assert!(text.contains("pdfaid:part=\"2\""));
        assert!(text.contains("pdfaid:conformance=\"B\""));
        assert!(text.contains("/ICCBased"));
        assert!(text.contains("/ToUnicode"));
        assert!(text.contains("ENGINEERING CALCULATION DOSSIER"));
        assert!(text.contains("BM-01 Roof Beam"));
        assert!(text.contains("%%EOF"));
        Ok(())
    }

    #[test]
    fn export_dossier_rejects_mismatched_series_lengths() {
        let mut dossier = sample_dossier();
        dossier.diagrams[0].moment_knm.pop();
        assert!(export_dossier_pdf_a2b(&dossier).is_err());
    }
}
