//! Deterministic SVG 1.1 vector exporter with layer grouping, even-odd fills, and XML escaping.

use std::collections::BTreeMap;
use std::f64::consts::{PI, TAU};
use std::fmt::{self, Write as _};

use crate::error::DrawError;
use crate::layers::DrawingLayer;
use crate::paper::{SheetPrimitive, TextAlign, ccw_arc_sweep, revision_cloud_scallops};
use crate::sheet::{EvaluatedSheet, Fmt4, primitives_by_layer, validate_evaluated_sheet};

/// Exports `sheet` to a deterministic UTF-8 SVG document with `viewBox="0 0 {w} {h}"` in mm.
pub fn to_svg(sheet: &EvaluatedSheet) -> Result<String, DrawError> {
    validate_evaluated_sheet(sheet)?;

    let w = Fmt4(sheet.width_mm);
    let h = Fmt4(sheet.height_mm);
    let mut out = String::with_capacity(sheet.primitives.len() * 96 + 512);

    writeln!(out, "<?xml version=\"1.0\" encoding=\"UTF-8\"?>").map_err(export_err)?;
    writeln!(
        out,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}mm\" height=\"{h}mm\" viewBox=\"0 0 {w} {h}\">"
    )
    .map_err(export_err)?;

    let to_svg_y = |y_mm: f64| -> f64 { sheet.height_mm - y_mm };

    if !sheet.clip_regions.is_empty() {
        writeln!(out, "  <defs>").map_err(export_err)?;
        for region in &sheet.clip_regions {
            if region.polygon_mm.len() < 3 {
                continue;
            }
            let clip_id = XmlEscaped(&region.clip_id);
            write!(out, "    <clipPath id=\"{clip_id}\"><polygon points=\"").map_err(export_err)?;
            for (idx, &[x, y]) in region.polygon_mm.iter().enumerate() {
                if idx > 0 {
                    out.push(' ');
                }
                write!(out, "{},{}", Fmt4(x), Fmt4(to_svg_y(y))).map_err(export_err)?;
            }
            writeln!(out, "\"/></clipPath>").map_err(export_err)?;
        }
        writeln!(out, "  </defs>").map_err(export_err)?;
    }

    writeln!(
        out,
        "  <rect x=\"0\" y=\"0\" width=\"{w}\" height=\"{h}\" fill=\"#ffffff\"/>"
    )
    .map_err(export_err)?;

    if sheet.clip_regions.is_empty() {
        for (layer, items) in primitives_by_layer(&sheet.primitives) {
            write_layer_group(&mut out, layer, &items, sheet.height_mm, "  ", None)?;
        }
    } else {
        let mut unclipped: Vec<&SheetPrimitive> = Vec::new();
        let mut by_clip: BTreeMap<usize, Vec<&SheetPrimitive>> = BTreeMap::new();
        for (idx, prim) in sheet.primitives.iter().enumerate() {
            if let Some(region_idx) = sheet
                .clip_regions
                .iter()
                .position(|r| r.primitive_range.contains(&idx))
            {
                by_clip.entry(region_idx).or_default().push(prim);
            } else {
                unclipped.push(prim);
            }
        }

        for (region_idx, prims) in by_clip {
            if let Some(region) = sheet.clip_regions.get(region_idx) {
                let clip_id = XmlEscaped(&region.clip_id);
                writeln!(out, "  <g clip-path=\"url(#{clip_id})\">").map_err(export_err)?;
                for (layer, items) in group_refs_by_layer(&prims) {
                    write_layer_group(&mut out, layer, &items, sheet.height_mm, "    ", None)?;
                }
                writeln!(out, "  </g>").map_err(export_err)?;
            }
        }

        for (layer, items) in group_refs_by_layer(&unclipped) {
            write_layer_group(&mut out, layer, &items, sheet.height_mm, "  ", None)?;
        }
    }

    writeln!(out, "</svg>").map_err(export_err)?;
    Ok(out)
}

/// Renders a slice of 2D [`SheetPrimitive`]s into a standalone UTF-8 `<svg>` fragment
/// with `viewBox="0 0 {width_mm} {height_mm}"`.
pub fn primitives_to_svg_fragment(
    primitives: &[SheetPrimitive],
    width_mm: f64,
    height_mm: f64,
) -> Result<String, DrawError> {
    if !width_mm.is_finite() || !height_mm.is_finite() || width_mm <= 0.0 || height_mm <= 0.0 {
        return Err(DrawError::Export(format!(
            "SVG fragment dimensions must be finite and positive, got {width_mm}x{height_mm} mm"
        )));
    }
    let w = Fmt4(width_mm);
    let h = Fmt4(height_mm);
    let mut out = String::with_capacity(primitives.len() * 80 + 256);
    writeln!(
        out,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}mm\" height=\"{h}mm\" viewBox=\"0 0 {w} {h}\">"
    )
    .map_err(export_err)?;
    for (layer, items) in primitives_by_layer(primitives) {
        write_layer_group(&mut out, layer, &items, height_mm, "  ", None)?;
    }
    writeln!(out, "</svg>").map_err(export_err)?;
    Ok(out)
}

fn group_refs_by_layer<'a>(
    primitives: &[&'a SheetPrimitive],
) -> Vec<(DrawingLayer, Vec<&'a SheetPrimitive>)> {
    let mut grouped: BTreeMap<DrawingLayer, Vec<&'a SheetPrimitive>> = BTreeMap::new();
    for &prim in primitives {
        grouped.entry(prim.layer()).or_default().push(prim);
    }
    let mut ordered = Vec::with_capacity(grouped.len());
    for &layer in DrawingLayer::all() {
        if let Some(items) = grouped.remove(&layer) {
            ordered.push((layer, items));
        }
    }
    ordered
}

fn write_layer_group(
    out: &mut String,
    layer: DrawingLayer,
    items: &[&SheetPrimitive],
    height_mm: f64,
    indent: &str,
    clip_id: Option<&str>,
) -> Result<(), DrawError> {
    let to_svg_y = |y_mm: f64| -> f64 { height_mm - y_mm };
    let style = layer.style();
    let hex = HexRgb(style.rgb);
    let lw = Fmt4(style.lineweight_mm);
    let layer_id = XmlEscaped(style.name);

    write!(
        out,
        "{indent}<g id=\"layer-{layer_id}\" stroke=\"{hex}\" stroke-width=\"{lw}\" stroke-linecap=\"round\" stroke-linejoin=\"round\" fill=\"none\""
    )
    .map_err(export_err)?;
    if let Some(pattern) = style.linetype.svg_dasharray() {
        write!(out, " stroke-dasharray=\"{pattern}\"").map_err(export_err)?;
    }
    if let Some(cid) = clip_id {
        write!(out, " clip-path=\"url(#{})\"", XmlEscaped(cid)).map_err(export_err)?;
    }
    writeln!(out, ">").map_err(export_err)?;

    for prim in items {
        match prim {
            SheetPrimitive::Line { a, b, .. } => {
                writeln!(
                    out,
                    "{indent}  <line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\"/>",
                    Fmt4(a[0]),
                    Fmt4(to_svg_y(a[1])),
                    Fmt4(b[0]),
                    Fmt4(to_svg_y(b[1]))
                )
                .map_err(export_err)?;
            }
            SheetPrimitive::Polygon { rings, fill, .. } => {
                if !rings.iter().any(|r| r.len() >= 2) {
                    continue;
                }
                write!(out, "{indent}  <path d=\"").map_err(export_err)?;
                let mut wrote_any_ring = false;
                for ring in rings {
                    if ring.len() < 2 {
                        continue;
                    }
                    if wrote_any_ring {
                        out.push(' ');
                    }
                    wrote_any_ring = true;
                    let mut first = true;
                    for &[x, y] in ring {
                        if first {
                            write!(out, "M {} {}", Fmt4(x), Fmt4(to_svg_y(y)))
                                .map_err(export_err)?;
                            first = false;
                        } else {
                            write!(out, " L {} {}", Fmt4(x), Fmt4(to_svg_y(y)))
                                .map_err(export_err)?;
                        }
                    }
                    out.push_str(" Z");
                }
                if *fill {
                    writeln!(
                        out,
                        "\" fill=\"{hex}\" fill-rule=\"evenodd\" stroke=\"none\"/>"
                    )
                    .map_err(export_err)?;
                } else {
                    writeln!(out, "\" fill=\"none\" fill-rule=\"evenodd\"/>")
                        .map_err(export_err)?;
                }
            }
            SheetPrimitive::Circle { center, radius, .. } => {
                writeln!(
                    out,
                    "{indent}  <circle cx=\"{}\" cy=\"{}\" r=\"{}\"/>",
                    Fmt4(center[0]),
                    Fmt4(to_svg_y(center[1])),
                    Fmt4(*radius)
                )
                .map_err(export_err)?;
            }
            SheetPrimitive::Arc {
                center,
                radius,
                start_angle_rad,
                end_angle_rad,
                ..
            } => {
                let sweep = ccw_arc_sweep(*start_angle_rad, *end_angle_rad);
                if sweep <= 1e-9 {
                    continue;
                }
                let (s0, c0) = start_angle_rad.sin_cos();
                let p0 = [center[0] + radius * c0, to_svg_y(center[1] + radius * s0)];
                if sweep >= TAU - 1e-6 {
                    let mid_ang = *start_angle_rad + PI;
                    let (sm, cm) = mid_ang.sin_cos();
                    let pm = [center[0] + radius * cm, to_svg_y(center[1] + radius * sm)];
                    writeln!(
                        out,
                        "{indent}  <path d=\"M {} {} A {} {} 0 0 0 {} {} A {} {} 0 0 0 {} {}\"/>",
                        Fmt4(p0[0]),
                        Fmt4(p0[1]),
                        Fmt4(*radius),
                        Fmt4(*radius),
                        Fmt4(pm[0]),
                        Fmt4(pm[1]),
                        Fmt4(*radius),
                        Fmt4(*radius),
                        Fmt4(p0[0]),
                        Fmt4(p0[1]),
                    )
                    .map_err(export_err)?;
                } else {
                    let end_ang = *start_angle_rad + sweep;
                    let (s1, c1) = end_ang.sin_cos();
                    let p1 = [center[0] + radius * c1, to_svg_y(center[1] + radius * s1)];
                    let large_arc = u8::from(sweep > PI);
                    // Sheet +Y is up while SVG +Y is down, so sheet-CCW sweep maps to SVG sweep-flag=0.
                    writeln!(
                        out,
                        "{indent}  <path d=\"M {} {} A {} {} 0 {large_arc} 0 {} {}\"/>",
                        Fmt4(p0[0]),
                        Fmt4(p0[1]),
                        Fmt4(*radius),
                        Fmt4(*radius),
                        Fmt4(p1[0]),
                        Fmt4(p1[1]),
                    )
                    .map_err(export_err)?;
                }
            }
            SheetPrimitive::Text {
                pos,
                height_mm: text_h,
                content,
                align,
                ..
            } => {
                let anchor = match align {
                    TextAlign::Left => "start",
                    TextAlign::Center => "middle",
                    TextAlign::Right => "end",
                };
                let escaped = XmlEscaped(content);
                writeln!(
                    out,
                    "{indent}  <text x=\"{}\" y=\"{}\" font-family=\"Helvetica, Arial, sans-serif\" font-size=\"{}\" text-anchor=\"{anchor}\" fill=\"{hex}\" stroke=\"none\">{escaped}</text>",
                    Fmt4(pos[0]),
                    Fmt4(to_svg_y(pos[1])),
                    Fmt4(*text_h),
                )
                .map_err(export_err)?;
            }
            SheetPrimitive::RevisionCloud {
                polygon,
                arc_radius_mm,
                metadata,
                ..
            } => {
                let scallops = revision_cloud_scallops(polygon, *arc_radius_mm)?;
                if let Some(first) = scallops.first() {
                    write!(
                        out,
                        "{indent}  <path d=\"M {} {}",
                        Fmt4(first.start[0]),
                        Fmt4(to_svg_y(first.start[1]))
                    )
                    .map_err(export_err)?;
                    for arc in &scallops {
                        // Sheet-CCW 120-degree scallop maps to SVG large-arc=0, sweep=0.
                        write!(
                            out,
                            " A {} {} 0 0 0 {} {}",
                            Fmt4(arc.radius),
                            Fmt4(arc.radius),
                            Fmt4(arc.end[0]),
                            Fmt4(to_svg_y(arc.end[1]))
                        )
                        .map_err(export_err)?;
                    }
                    write!(out, " Z\" fill=\"none\"").map_err(export_err)?;
                    if !metadata.revision_id.trim().is_empty() {
                        write!(
                            out,
                            " data-revision-id=\"{}\"",
                            XmlEscaped(&metadata.revision_id)
                        )
                        .map_err(export_err)?;
                    }
                    if !metadata.date.trim().is_empty() {
                        write!(
                            out,
                            " data-revision-date=\"{}\"",
                            XmlEscaped(&metadata.date)
                        )
                        .map_err(export_err)?;
                    }
                    if !metadata.description.trim().is_empty() {
                        write!(
                            out,
                            " data-revision-description=\"{}\"",
                            XmlEscaped(&metadata.description)
                        )
                        .map_err(export_err)?;
                    }
                    writeln!(out, "/>").map_err(export_err)?;
                }
            }
        }
    }

    writeln!(out, "{indent}</g>").map_err(export_err)?;
    Ok(())
}

#[derive(Clone, Copy)]
struct HexRgb([u8; 3]);

impl fmt::Display for HexRgb {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{:02x}{:02x}{:02x}", self.0[0], self.0[1], self.0[2])
    }
}

pub(crate) struct XmlEscaped<'a>(pub(crate) &'a str);

impl fmt::Display for XmlEscaped<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for ch in self.0.chars() {
            match ch {
                '&' => f.write_str("&amp;")?,
                '<' => f.write_str("&lt;")?,
                '>' => f.write_str("&gt;")?,
                '"' => f.write_str("&quot;")?,
                '\'' => f.write_str("&apos;")?,
                c => f.write_char(c)?,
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
    use std::f64::consts::{FRAC_PI_2, PI};

    use aecr_pig::RevisionId;

    use super::to_svg;
    use crate::error::DrawError;
    use crate::layers::DrawingLayer;
    use crate::paper::{PaperOrientation, PaperSize, SheetPrimitive, TextAlign, TitleBlockSpec};
    use crate::sheet::EvaluatedSheet;

    #[test]
    fn svg_export_produces_valid_grouped_xml_and_is_deterministic() -> Result<(), DrawError> {
        let sheet = EvaluatedSheet {
            paper: PaperSize::IsoA4,
            orientation: PaperOrientation::Landscape,
            width_mm: 297.0,
            height_mm: 210.0,
            title_block: TitleBlockSpec::default(),
            primitives: vec![
                SheetPrimitive::Polygon {
                    rings: vec![
                        vec![[10.0, 10.0], [100.0, 10.0], [100.0, 60.0], [10.0, 60.0]],
                        vec![[30.0, 20.0], [30.0, 45.0], [70.0, 45.0], [70.0, 20.0]],
                    ],
                    layer: DrawingLayer::Hatch,
                    fill: true,
                },
                SheetPrimitive::Line {
                    a: [10.0, 10.0],
                    b: [100.0, 10.0],
                    layer: DrawingLayer::WallCut,
                },
                SheetPrimitive::Circle {
                    center: [120.0, 80.0],
                    radius: 4.0,
                    layer: DrawingLayer::Grid,
                },
                SheetPrimitive::Arc {
                    center: [50.0, 50.0],
                    radius: 9.0,
                    start_angle_rad: 0.0,
                    end_angle_rad: FRAC_PI_2,
                    layer: DrawingLayer::DoorWind,
                },
                SheetPrimitive::Arc {
                    center: [70.0, 50.0],
                    radius: 9.0,
                    start_angle_rad: 0.0,
                    end_angle_rad: 1.5 * PI,
                    layer: DrawingLayer::DoorWind,
                },
                SheetPrimitive::Text {
                    pos: [120.0, 80.0],
                    height_mm: 3.0,
                    content: "WALL & <WINDOW> \"A\" '1'".to_owned(),
                    layer: DrawingLayer::AnnoText,
                    align: TextAlign::Center,
                },
            ],
            revision: RevisionId::new(1),
            clip_regions: Vec::new(),
        };

        let svg1 = to_svg(&sheet)?;
        let svg2 = to_svg(&sheet)?;
        assert_eq!(svg1, svg2);
        assert!(svg1.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n"));
        assert!(svg1.contains("viewBox=\"0 0 297.0000 210.0000\""));
        assert!(svg1.contains("id=\"layer-A-HATCH\""));
        assert!(svg1.contains("id=\"layer-A-WALL-CUT\""));
        assert!(svg1.contains("id=\"layer-A-DOOR-WIND\""));
        assert!(svg1.contains("id=\"layer-A-GRID\""));
        assert!(svg1.contains("id=\"layer-A-ANNO-TEXT\""));
        assert!(svg1.contains("fill-rule=\"evenodd\""));
        assert!(svg1.contains("<line "));
        assert!(svg1.contains("<circle "));
        assert!(
            svg1.contains(
                "<path d=\"M 59.0000 160.0000 A 9.0000 9.0000 0 0 0 50.0000 151.0000\"/>"
            )
        );
        assert!(svg1.contains("A 9.0000 9.0000 0 1 0 70.0000 169.0000\"/>"));
        assert!(svg1.contains("WALL &amp; &lt;WINDOW&gt; &quot;A&quot; &apos;1&apos;"));
        assert_eq!(svg1.matches("<g ").count(), svg1.matches("</g>").count());
        assert!(svg1.trim_end().ends_with("</svg>"));
        Ok(())
    }

    #[test]
    fn svg_export_renders_revision_cloud_scallop_arcs_and_metadata() -> Result<(), DrawError> {
        use crate::paper::RevisionCloudMetadata;

        let sheet = EvaluatedSheet {
            paper: PaperSize::IsoA4,
            orientation: PaperOrientation::Landscape,
            width_mm: 297.0,
            height_mm: 210.0,
            title_block: TitleBlockSpec::default(),
            primitives: vec![SheetPrimitive::RevisionCloud {
                polygon: vec![[20.0, 20.0], [80.0, 20.0], [80.0, 60.0], [20.0, 60.0]],
                arc_radius_mm: 7.5,
                metadata: RevisionCloudMetadata {
                    revision_id: "P2".to_owned(),
                    date: "2026-12-07".to_owned(),
                    description: "Updated slab edge".to_owned(),
                },
                layer: DrawingLayer::Grid,
            }],
            revision: RevisionId::new(2),
            clip_regions: Vec::new(),
        };

        let svg_a = to_svg(&sheet)?;
        let svg_b = to_svg(&sheet)?;
        assert_eq!(svg_a, svg_b);
        assert!(svg_a.contains("<path d=\"M "));
        assert!(svg_a.contains(" A "));
        assert!(svg_a.contains(" Z\" fill=\"none\""));
        assert!(svg_a.contains("data-revision-id=\"P2\""));
        assert!(svg_a.contains("data-revision-date=\"2026-12-07\""));
        assert!(svg_a.contains("data-revision-description=\"Updated slab edge\""));
        Ok(())
    }

    #[test]
    fn primitives_to_svg_fragment_renders_standalone_svg() -> Result<(), DrawError> {
        let frag = super::primitives_to_svg_fragment(
            &[SheetPrimitive::Line {
                a: [2.0, 2.0],
                b: [18.0, 2.0],
                layer: DrawingLayer::DoorWind,
            }],
            20.0,
            20.0,
        )?;
        assert!(frag.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\""));
        assert!(frag.contains("viewBox=\"0 0 20.0000 20.0000\""));
        assert!(frag.contains("<line "));
        assert!(frag.trim_end().ends_with("</svg>"));
        Ok(())
    }
}
