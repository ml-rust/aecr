//! Pure-Rust minimal vector PDF 1.4 exporter with byte-accurate `xref` offsets.

use std::fmt::{self, Write as _};

use crate::error::DrawError;
use crate::paper::{SheetPrimitive, TextAlign};
use crate::sheet::{EvaluatedSheet, Fmt4, primitives_by_layer, validate_evaluated_sheet};

/// Conversion factor from millimeters to PDF postscript points (`72 / 25.4`).
const PT_PER_MM: f64 = 72.0 / 25.4;

/// Cubic Bezier circle handle constant `4 * (sqrt(2) - 1) / 3`.
const CIRCLE_KAPPA: f64 = 0.552_284_749_830_793_6;

/// Exports `sheet` into a pure-Rust PDF 1.4 binary vector document.
pub fn to_pdf(sheet: &EvaluatedSheet) -> Result<Vec<u8>, DrawError> {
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
    let page_obj = format!(
        "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj\n",
        Fmt4(w_pt),
        Fmt4(h_pt)
    );
    out.extend_from_slice(page_obj.as_bytes());

    // Object 4: Standard Type1 Helvetica Font
    offsets.push(out.len());
    out.extend_from_slice(
        b"4 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>\nendobj\n",
    );

    // Object 5: Vector Graphics Content Stream
    offsets.push(out.len());
    let stream_hdr = format!("5 0 obj\n<< /Length {} >>\nstream\n", stream_bytes.len());
    out.extend_from_slice(stream_hdr.as_bytes());
    out.extend_from_slice(stream_bytes);
    out.extend_from_slice(b"\nendstream\nendobj\n");

    // Cross-reference table (each entry strictly 20 bytes)
    let xref_offset = out.len();
    out.extend_from_slice(b"xref\n0 6\n0000000000 65535 f \n");
    for offset in offsets {
        let entry = format!("{offset:010} 00000 n \n");
        out.extend_from_slice(entry.as_bytes());
    }

    let trailer = format!("trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n");
    out.extend_from_slice(trailer.as_bytes());

    Ok(out)
}

fn build_content_stream(sheet: &EvaluatedSheet) -> Result<String, DrawError> {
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
                    let cx = center[0] * PT_PER_MM;
                    let cy = center[1] * PT_PER_MM;
                    let rad = *radius * PT_PER_MM;
                    let kr = rad * CIRCLE_KAPPA;
                    writeln!(buf, "{} {} m", Fmt4(cx + rad), Fmt4(cy)).map_err(export_err)?;
                    writeln!(
                        buf,
                        "{} {} {} {} {} {} c",
                        Fmt4(cx + rad),
                        Fmt4(cy + kr),
                        Fmt4(cx + kr),
                        Fmt4(cy + rad),
                        Fmt4(cx),
                        Fmt4(cy + rad)
                    )
                    .map_err(export_err)?;
                    writeln!(
                        buf,
                        "{} {} {} {} {} {} c",
                        Fmt4(cx - kr),
                        Fmt4(cy + rad),
                        Fmt4(cx - rad),
                        Fmt4(cy + kr),
                        Fmt4(cx - rad),
                        Fmt4(cy)
                    )
                    .map_err(export_err)?;
                    writeln!(
                        buf,
                        "{} {} {} {} {} {} c",
                        Fmt4(cx - rad),
                        Fmt4(cy - kr),
                        Fmt4(cx - kr),
                        Fmt4(cy - rad),
                        Fmt4(cx),
                        Fmt4(cy - rad)
                    )
                    .map_err(export_err)?;
                    writeln!(
                        buf,
                        "{} {} {} {} {} {} c\nh\nS",
                        Fmt4(cx + kr),
                        Fmt4(cy - rad),
                        Fmt4(cx + rad),
                        Fmt4(cy - kr),
                        Fmt4(cx + rad),
                        Fmt4(cy)
                    )
                    .map_err(export_err)?;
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
                    let est_w_pt = content.chars().count() as f64 * h_pt * 0.52;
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
            }
        }

        writeln!(buf, "Q").map_err(export_err)?;
    }

    write!(buf, "Q").map_err(export_err)?;
    Ok(buf)
}

struct PdfAsciiEscaped<'a>(&'a str);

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
                    SheetPrimitive::Text {
                        pos: [50.0, 75.0],
                        height_mm: 3.0,
                        content: "CAD (TEST) \\OK".to_owned(),
                        layer: DrawingLayer::AnnoText,
                        align: TextAlign::Left,
                    },
                ],
                revision: RevisionId::new(2),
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
                "\nf*\n", "\nS\n", " RG\n", " rg\n", "BT\n", "Tf\n", "Tm\n", "Tj\n", "ET\n",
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
}
