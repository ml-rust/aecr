//! Pure-Rust minimal vector PDF 1.4 exporter with byte-accurate `xref` offsets.

use std::f64::consts::{FRAC_PI_2, TAU};
use std::fmt::{self, Write as _};

use crate::error::DrawError;
use crate::paper::{SheetPrimitive, TextAlign, ccw_arc_sweep, revision_cloud_scallops};
use crate::sheet::{EvaluatedSheet, Fmt4, primitives_by_layer, validate_evaluated_sheet};

/// Conversion factor from millimeters to PDF postscript points (`72 / 25.4`).
pub(crate) const PT_PER_MM: f64 = 72.0 / 25.4;

/// Exports `sheet` into a pure-Rust PDF 1.4 binary vector document.
pub fn to_pdf(sheet: &EvaluatedSheet) -> Result<Vec<u8>, DrawError> {
    use std::io::Write as _;

    validate_evaluated_sheet(sheet)?;

    let w_pt = sheet.width_mm * PT_PER_MM;
    let h_pt = sheet.height_mm * PT_PER_MM;
    let stream_text = build_content_stream(sheet)?;
    let stream_bytes = stream_text.as_bytes();

    let mut out = Vec::with_capacity(stream_bytes.len() + 1024);
    out.extend_from_slice(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n");

    let mut offsets: Vec<usize> = Vec::with_capacity(5);

    // Object 1: Document Catalog
    offsets.push(out.len());
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

    // Object 2: Pages Tree
    offsets.push(out.len());
    out.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");

    // Object 3: Single Sheet Page with ISO MediaBox in exact points
    offsets.push(out.len());
    writeln!(
        out,
        "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj",
        Fmt4(w_pt),
        Fmt4(h_pt)
    )
    .map_err(io_export_err)?;

    // Object 4: Standard Type1 Helvetica Font
    offsets.push(out.len());
    out.extend_from_slice(
        b"4 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>\nendobj\n",
    );

    // Object 5: Vector Graphics Content Stream
    offsets.push(out.len());
    writeln!(out, "5 0 obj\n<< /Length {} >>\nstream", stream_bytes.len())
        .map_err(io_export_err)?;
    out.extend_from_slice(stream_bytes);
    out.extend_from_slice(b"\nendstream\nendobj\n");

    // Cross-reference table (each entry strictly 20 bytes)
    let xref_offset = write_xref_table(&mut out, &offsets)?;

    writeln!(
        out,
        "trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF"
    )
    .map_err(io_export_err)?;

    Ok(out)
}

pub(crate) fn write_xref_table(out: &mut Vec<u8>, offsets: &[usize]) -> Result<usize, DrawError> {
    use std::io::Write as _;

    let xref_offset = out.len();
    let size = offsets.len() + 1;
    writeln!(out, "xref\n0 {size}\n0000000000 65535 f ").map_err(io_export_err)?;
    for &offset in offsets {
        writeln!(out, "{offset:010} 00000 n ").map_err(io_export_err)?;
    }
    Ok(xref_offset)
}

fn io_export_err(err: std::io::Error) -> DrawError {
    DrawError::Export(err.to_string())
}

fn build_content_stream(sheet: &EvaluatedSheet) -> Result<String, DrawError> {
    build_content_stream_with_width(sheet, |content, h_pt| {
        content.chars().count() as f64 * h_pt * 0.52
    })
}

pub(crate) fn build_content_stream_with_width(
    sheet: &EvaluatedSheet,
    text_width_pt: impl Fn(&str, f64) -> f64,
) -> Result<String, DrawError> {
    let mut buf = String::with_capacity(sheet.primitives.len() * 64 + 128);
    writeln!(buf, "q\n1 J\n1 j").map_err(export_err)?;

    for (layer, items) in primitives_by_layer(&sheet.primitives) {
        let style = layer.style();
        let lw_pt = style.lineweight_mm * PT_PER_MM;
        let r = Fmt4(f64::from(style.rgb[0]) / 255.0);
        let g = Fmt4(f64::from(style.rgb[1]) / 255.0);
        let b = Fmt4(f64::from(style.rgb[2]) / 255.0);

        writeln!(buf, "q").map_err(export_err)?;
        writeln!(buf, "{} w", Fmt4(lw_pt)).map_err(export_err)?;
        writeln!(buf, "{}", style.linetype.pdf_dash_operator()).map_err(export_err)?;
        writeln!(buf, "{r} {g} {b} RG").map_err(export_err)?;
        writeln!(buf, "{r} {g} {b} rg").map_err(export_err)?;

        for prim in items {
            match prim {
                SheetPrimitive::Line { a, b, .. } => {
                    writeln!(
                        buf,
                        "{} {} m\n{} {} l\nS",
                        Fmt4(a[0] * PT_PER_MM),
                        Fmt4(a[1] * PT_PER_MM),
                        Fmt4(b[0] * PT_PER_MM),
                        Fmt4(b[1] * PT_PER_MM)
                    )
                    .map_err(export_err)?;
                }
                SheetPrimitive::Polygon { rings, fill, .. } => {
                    let mut wrote_subpath = false;
                    for ring in rings {
                        let Some((first_pt, rest_pts)) = ring.split_first() else {
                            continue;
                        };
                        if rest_pts.is_empty() {
                            continue;
                        }
                        wrote_subpath = true;
                        writeln!(
                            buf,
                            "{} {} m",
                            Fmt4(first_pt[0] * PT_PER_MM),
                            Fmt4(first_pt[1] * PT_PER_MM)
                        )
                        .map_err(export_err)?;
                        for pt in rest_pts {
                            writeln!(
                                buf,
                                "{} {} l",
                                Fmt4(pt[0] * PT_PER_MM),
                                Fmt4(pt[1] * PT_PER_MM)
                            )
                            .map_err(export_err)?;
                        }
                        writeln!(buf, "h").map_err(export_err)?;
                    }
                    if wrote_subpath {
                        let op = if *fill { "f*" } else { "S" };
                        writeln!(buf, "{op}").map_err(export_err)?;
                    }
                }
                SheetPrimitive::Circle { center, radius, .. } => {
                    write_pdf_arc_beziers(
                        &mut buf,
                        center[0] * PT_PER_MM,
                        center[1] * PT_PER_MM,
                        *radius * PT_PER_MM,
                        0.0,
                        TAU,
                        true,
                    )?;
                }
                SheetPrimitive::Arc {
                    center,
                    radius,
                    start_angle_rad,
                    end_angle_rad,
                    ..
                } => {
                    let sweep = ccw_arc_sweep(*start_angle_rad, *end_angle_rad);
                    write_pdf_arc_beziers(
                        &mut buf,
                        center[0] * PT_PER_MM,
                        center[1] * PT_PER_MM,
                        *radius * PT_PER_MM,
                        *start_angle_rad,
                        sweep,
                        false,
                    )?;
                }
                SheetPrimitive::Text {
                    pos,
                    height_mm,
                    content,
                    align,
                    ..
                } => {
                    let h_pt = *height_mm * PT_PER_MM;
                    let escaped = PdfAsciiEscaped(content);
                    let est_w_pt = text_width_pt(content, h_pt);
                    let px_pt = pos[0] * PT_PER_MM;
                    let py_pt = pos[1] * PT_PER_MM;
                    let tx = match align {
                        TextAlign::Left => px_pt,
                        TextAlign::Center => px_pt - 0.5 * est_w_pt,
                        TextAlign::Right => px_pt - est_w_pt,
                    };
                    writeln!(
                        buf,
                        "BT\n/F1 {} Tf\n1 0 0 1 {} {} Tm\n({escaped}) Tj\nET",
                        Fmt4(h_pt),
                        Fmt4(tx),
                        Fmt4(py_pt),
                    )
                    .map_err(export_err)?;
                }
                SheetPrimitive::RevisionCloud {
                    polygon,
                    arc_radius_mm,
                    ..
                } => {
                    let scallops = revision_cloud_scallops(polygon, *arc_radius_mm)?;
                    if let Some(first) = scallops.first() {
                        writeln!(
                            buf,
                            "{} {} m",
                            Fmt4(first.start[0] * PT_PER_MM),
                            Fmt4(first.start[1] * PT_PER_MM)
                        )
                        .map_err(export_err)?;
                        for arc in &scallops {
                            write_pdf_arc_beziers_segment(
                                &mut buf,
                                arc.center[0] * PT_PER_MM,
                                arc.center[1] * PT_PER_MM,
                                arc.radius * PT_PER_MM,
                                arc.start_angle_rad,
                                arc.sweep_rad,
                            )?;
                        }
                        writeln!(buf, "h\nS").map_err(export_err)?;
                    }
                }
            }
        }

        writeln!(buf, "Q").map_err(export_err)?;
    }

    write!(buf, "Q").map_err(export_err)?;
    Ok(buf)
}

fn write_pdf_arc_beziers(
    buf: &mut String,
    cx: f64,
    cy: f64,
    rad: f64,
    start_rad: f64,
    sweep: f64,
    close_path: bool,
) -> Result<(), DrawError> {
    if sweep <= 1e-9 {
        return Ok(());
    }

    let (s_start, c_start) = start_rad.sin_cos();
    writeln!(
        buf,
        "{} {} m",
        Fmt4(cx + rad * c_start),
        Fmt4(cy + rad * s_start)
    )
    .map_err(export_err)?;

    write_pdf_arc_beziers_segment(buf, cx, cy, rad, start_rad, sweep)?;

    if close_path {
        writeln!(buf, "h\nS").map_err(export_err)?;
    } else {
        writeln!(buf, "S").map_err(export_err)?;
    }
    Ok(())
}

fn write_pdf_arc_beziers_segment(
    buf: &mut String,
    cx: f64,
    cy: f64,
    rad: f64,
    start_rad: f64,
    sweep: f64,
) -> Result<(), DrawError> {
    if sweep <= 1e-9 {
        return Ok(());
    }
    let n = ((sweep / FRAC_PI_2).ceil() as usize).max(1);
    let dtheta = sweep / (n as f64);
    let k = (4.0 / 3.0) * (0.25 * dtheta).tan();

    for i in 0..n {
        let a0 = start_rad + (i as f64) * dtheta;
        let a1 = if i + 1 == n {
            start_rad + sweep
        } else {
            a0 + dtheta
        };
        let (s0, c0) = a0.sin_cos();
        let (s1, c1) = a1.sin_cos();
        let x0 = cx + rad * c0;
        let y0 = cy + rad * s0;
        let x3 = cx + rad * c1;
        let y3 = cy + rad * s1;
        let x1 = x0 - k * rad * s0;
        let y1 = y0 + k * rad * c0;
        let x2 = x3 + k * rad * s1;
        let y2 = y3 - k * rad * c1;
        writeln!(
            buf,
            "{} {} {} {} {} {} c",
            Fmt4(x1),
            Fmt4(y1),
            Fmt4(x2),
            Fmt4(y2),
            Fmt4(x3),
            Fmt4(y3)
        )
        .map_err(export_err)?;
    }
    Ok(())
}

pub(crate) struct PdfAsciiEscaped<'a>(pub(crate) &'a str);

impl fmt::Display for PdfAsciiEscaped<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for ch in self.0.chars() {
            match ch {
                '\\' => f.write_str("\\\\")?,
                '(' => f.write_str("\\(")?,
                ')' => f.write_str("\\)")?,
                '\r' | '\n' | '\t' => f.write_char(' ')?,
                c if c.is_ascii() && !c.is_ascii_control() => f.write_char(c)?,
                _ => f.write_char('?')?,
            }
        }
        Ok(())
    }
}

fn export_err(err: fmt::Error) -> DrawError {
    DrawError::Export(err.to_string())
}

#[cfg(test)]
mod tests {
    use std::f64::consts::PI;

    use aecr_pig::RevisionId;

    use super::{PT_PER_MM, to_pdf};
    use crate::error::DrawError;
    use crate::layers::DrawingLayer;
    use crate::paper::{PaperOrientation, PaperSize, SheetPrimitive, TextAlign, TitleBlockSpec};
    use crate::sheet::{EvaluatedSheet, Fmt4};

    #[test]
    fn pdf_export_resolves_iso_mediabox_sizes_and_byte_accurate_xref() -> Result<(), DrawError> {
        for (paper, orientation) in [
            (PaperSize::IsoA1, PaperOrientation::Landscape),
            (PaperSize::IsoA3, PaperOrientation::Landscape),
            (PaperSize::IsoA4, PaperOrientation::Portrait),
        ] {
            let (width_mm, height_mm) = paper.dimensions_mm(orientation);
            let sheet = EvaluatedSheet {
                paper,
                orientation,
                width_mm,
                height_mm,
                title_block: TitleBlockSpec::default(),
                primitives: vec![
                    SheetPrimitive::Polygon {
                        rings: vec![
                            vec![[20.0, 20.0], [80.0, 20.0], [80.0, 60.0], [20.0, 60.0]],
                            vec![[35.0, 30.0], [35.0, 50.0], [65.0, 50.0], [65.0, 30.0]],
                        ],
                        layer: DrawingLayer::Hatch,
                        fill: true,
                    },
                    SheetPrimitive::Line {
                        a: [20.0, 10.0],
                        b: [100.0, 10.0],
                        layer: DrawingLayer::WallCut,
                    },
                    SheetPrimitive::Circle {
                        center: [90.0, 90.0],
                        radius: 4.0,
                        layer: DrawingLayer::Grid,
                    },
                    SheetPrimitive::Arc {
                        center: [40.0, 40.0],
                        radius: 10.0,
                        start_angle_rad: 0.0,
                        end_angle_rad: 1.5 * PI,
                        layer: DrawingLayer::DoorWind,
                    },
                    SheetPrimitive::Text {
                        pos: [50.0, 75.0],
                        height_mm: 3.0,
                        content: "CAD (TEST) \\OK".to_owned(),
                        layer: DrawingLayer::AnnoText,
                        align: TextAlign::Left,
                    },
                ],
                revision: RevisionId::new(2),
                clip_regions: Vec::new(),
            };

            let pdf_a = to_pdf(&sheet)?;
            let pdf_b = to_pdf(&sheet)?;
            assert_eq!(pdf_a, pdf_b);
            assert!(pdf_a.starts_with(b"%PDF-1.4\n"));
            assert!(pdf_a.ends_with(b"%%EOF\n"));

            let pdf_lossy = String::from_utf8_lossy(&pdf_a);
            let expected_mb = format!(
                "/MediaBox [0 0 {} {}]",
                Fmt4(width_mm * PT_PER_MM),
                Fmt4(height_mm * PT_PER_MM)
            );
            assert!(
                pdf_lossy.contains(&expected_mb),
                "missing MediaBox {expected_mb}"
            );

            for op in [
                "\nf*\n", "\nS\n", " c\n", " RG\n", " rg\n", "BT\n", "Tf\n", "Tm\n", "Tj\n", "ET\n",
            ] {
                assert!(pdf_lossy.contains(op), "missing PDF operator {op:?}");
            }

            // Verify startxref and every byte offset in xref resolves to `N 0 obj`.
            let needle = b"startxref\n";
            let startxref_pos = pdf_a
                .windows(needle.len())
                .rposition(|w| w == needle)
                .ok_or_else(|| DrawError::Export("missing startxref".to_owned()))?;
            let after_startxref = pdf_a
                .get(startxref_pos + needle.len()..)
                .and_then(|b| std::str::from_utf8(b).ok())
                .ok_or_else(|| DrawError::Export("invalid startxref slice".to_owned()))?;
            let xref_line = after_startxref
                .lines()
                .next()
                .ok_or_else(|| DrawError::Export("missing xref offset line".to_owned()))?;
            let xref_off: usize = xref_line
                .trim()
                .parse()
                .map_err(|_| DrawError::Export("invalid xref offset integer".to_owned()))?;
            assert!(
                pdf_a
                    .get(xref_off..)
                    .is_some_and(|b| b.starts_with(b"xref\n0 6\n"))
            );

            let xref_bytes = pdf_a
                .get(xref_off..startxref_pos)
                .ok_or_else(|| DrawError::Export("invalid xref offset range".to_owned()))?;
            let xref_text =
                std::str::from_utf8(xref_bytes).map_err(|e| DrawError::Export(e.to_string()))?;
            let mut obj_lines = xref_text.lines().skip(2);
            let free_entry = obj_lines
                .next()
                .ok_or_else(|| DrawError::Export("missing free xref entry".to_owned()))?;
            assert_eq!(free_entry, "0000000000 65535 f ");

            for obj_num in 1_usize..=5 {
                let line = obj_lines
                    .next()
                    .ok_or_else(|| DrawError::Export("missing object xref entry".to_owned()))?;
                let off_str = line
                    .get(0..10)
                    .ok_or_else(|| DrawError::Export("short xref entry".to_owned()))?;
                let off: usize = off_str
                    .parse()
                    .map_err(|_| DrawError::Export("non-numeric xref offset".to_owned()))?;
                let prefix = format!("{obj_num} 0 obj\n");
                assert!(
                    pdf_a
                        .get(off..)
                        .is_some_and(|b| b.starts_with(prefix.as_bytes())),
                    "xref entry {obj_num} at {off} did not resolve to {prefix:?}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn pdf_export_renders_revision_cloud_as_closed_bezier_curves() -> Result<(), DrawError> {
        use crate::paper::RevisionCloudMetadata;

        let sheet = EvaluatedSheet {
            paper: PaperSize::IsoA4,
            orientation: PaperOrientation::Landscape,
            width_mm: 297.0,
            height_mm: 210.0,
            title_block: TitleBlockSpec::default(),
            primitives: vec![SheetPrimitive::RevisionCloud {
                polygon: vec![[30.0, 30.0], [90.0, 30.0], [90.0, 70.0], [30.0, 70.0]],
                arc_radius_mm: 7.5,
                metadata: RevisionCloudMetadata {
                    revision_id: "REV-B".to_owned(),
                    date: "2026-12-07".to_owned(),
                    description: "MEP riser shift".to_owned(),
                },
                layer: DrawingLayer::Grid,
            }],
            revision: RevisionId::new(3),
            clip_regions: Vec::new(),
        };

        let pdf_a = to_pdf(&sheet)?;
        let pdf_b = to_pdf(&sheet)?;
        assert_eq!(pdf_a, pdf_b);
        let pdf_text = String::from_utf8_lossy(&pdf_a);
        assert!(pdf_text.contains(" c\n"));
        assert!(pdf_text.contains("\nh\nS\n"));
        Ok(())
    }
}
