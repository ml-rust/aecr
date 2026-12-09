//! Pure-ASCII deterministic DXF R12 (`AC1009`), R2000 (`AC1015`), R2010 (`AC1024`), and R2018 (`AC1032`) CAD exporter.

use std::f64::consts::TAU;
use std::fmt::{self, Write as _};

use serde::{Deserialize, Serialize};

use crate::error::DrawError;
use crate::layers::{DrawingLayer, LineType};
use crate::paper::{SheetPrimitive, TextAlign, ccw_arc_sweep, revision_cloud_scallops};
use crate::sheet::{EvaluatedSheet, Fmt4, primitives_by_layer, validate_evaluated_sheet};

/// Supported AutoCAD ASCII DXF format versions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum DxfVersion {
    /// AutoCAD Release 12 (`AC1009`) using `POLYLINE` + `VERTEX` + `SEQEND`.
    R12,
    /// AutoCAD Release 2000 (`AC1015`) using `LWPOLYLINE`, entity handles, and `370` lineweights.
    R2000,
    /// AutoCAD Release 2010 (`AC1024`) using `LWPOLYLINE` with bulge segments for revision clouds and arcs.
    R2010,
    /// AutoCAD Release 2018 (`AC1032`) using `LWPOLYLINE` with bulge segments for revision clouds and arcs.
    R2018,
}

impl DxfVersion {
    /// Returns the `$ACADVER` header version string (`"AC1009"`, `"AC1015"`, `"AC1024"`, or `"AC1032"`).
    #[must_use]
    pub const fn acad_ver(self) -> &'static str {
        match self {
            Self::R12 => "AC1009",
            Self::R2000 => "AC1015",
            Self::R2010 => "AC1024",
            Self::R2018 => "AC1032",
        }
    }

    #[inline]
    const fn is_modern(self) -> bool {
        !matches!(self, Self::R12)
    }

    #[inline]
    const fn uses_bulge_arcs(self) -> bool {
        matches!(self, Self::R2010 | Self::R2018)
    }
}

struct HandleGen(u64);

impl HandleGen {
    const fn new() -> Self {
        Self(1)
    }

    fn next_hex(&mut self) -> Hex {
        let h = self.0;
        self.0 = self.0.saturating_add(1);
        Hex(h)
    }

    const fn peek_hex(&self) -> Hex {
        Hex(self.0)
    }
}

#[derive(Clone, Copy)]
struct Hex(u64);

impl fmt::Display for Hex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:X}", self.0)
    }
}

/// Exports `sheet` into a pure-ASCII deterministic DXF string for `version`.
pub fn to_dxf(sheet: &EvaluatedSheet, version: DxfVersion) -> Result<String, DrawError> {
    validate_evaluated_sheet(sheet)?;

    let mut handles = HandleGen::new();
    let tables = build_tables_section(version, &mut handles)?;
    let entities = build_entities_section(sheet, version, &mut handles)?;
    let header = build_header_section(sheet, version, &handles)?;

    let mut out = String::with_capacity(header.len() + tables.len() + entities.len() + 16);
    out.push_str(&header);
    out.push_str(&tables);
    out.push_str(&entities);
    dxf_pair(&mut out, 0, "EOF")?;

    if !out.is_ascii() {
        return Err(DrawError::Export(
            "DXF output contained unexpected non-ASCII bytes".to_owned(),
        ));
    }
    Ok(out)
}

fn build_header_section(
    sheet: &EvaluatedSheet,
    version: DxfVersion,
    handles: &HandleGen,
) -> Result<String, DrawError> {
    let mut buf = String::with_capacity(512);
    dxf_pair(&mut buf, 0, "SECTION")?;
    dxf_pair(&mut buf, 2, "HEADER")?;

    dxf_pair(&mut buf, 9, "$ACADVER")?;
    dxf_pair(&mut buf, 1, version.acad_ver())?;

    dxf_pair(&mut buf, 9, "$MEASUREMENT")?;
    dxf_pair(&mut buf, 70, "1")?;

    if version.is_modern() {
        dxf_pair(&mut buf, 9, "$INSUNITS")?;
        dxf_pair(&mut buf, 70, "4")?;
        dxf_pair(&mut buf, 9, "$HANDSEED")?;
        dxf_pair(&mut buf, 5, handles.peek_hex())?;
    }

    dxf_pair(&mut buf, 9, "$EXTMIN")?;
    dxf_pair(&mut buf, 10, "0.0000")?;
    dxf_pair(&mut buf, 20, "0.0000")?;
    dxf_pair(&mut buf, 30, "0.0000")?;

    dxf_pair(&mut buf, 9, "$EXTMAX")?;
    dxf_pair(&mut buf, 10, Fmt4(sheet.width_mm))?;
    dxf_pair(&mut buf, 20, Fmt4(sheet.height_mm))?;
    dxf_pair(&mut buf, 30, "0.0000")?;

    dxf_pair(&mut buf, 0, "ENDSEC")?;
    Ok(buf)
}

fn build_tables_section(version: DxfVersion, handles: &mut HandleGen) -> Result<String, DrawError> {
    let mut buf = String::with_capacity(2048);
    dxf_pair(&mut buf, 0, "SECTION")?;
    dxf_pair(&mut buf, 2, "TABLES")?;

    // 1. LTYPE table
    write_ltype_table(&mut buf, version, handles)?;
    // 2. LAYER table (default "0" + all 12 ISO 13567 / AIA drawing layers)
    write_layer_table(&mut buf, version, handles)?;
    // 3. STYLE table ("STANDARD")
    write_style_table(&mut buf, version, handles)?;

    dxf_pair(&mut buf, 0, "ENDSEC")?;
    Ok(buf)
}

fn write_ltype_table(
    buf: &mut String,
    version: DxfVersion,
    handles: &mut HandleGen,
) -> Result<(), DrawError> {
    let ltypes: &[(LineType, &str, &[f64])] = &[
        (LineType::Continuous, "Solid line", &[]),
        (LineType::Dashed, "Dashed __ __ __", &[4.0, -2.0]),
        (
            LineType::Center,
            "Center ____ _ ____ _",
            &[8.0, -2.0, 2.0, -2.0],
        ),
        (
            LineType::DashDot,
            "Dash dot ____ . ____ .",
            &[6.0, -2.0, 1.0, -2.0],
        ),
    ];

    dxf_pair(buf, 0, "TABLE")?;
    dxf_pair(buf, 2, "LTYPE")?;
    if version.is_modern() {
        dxf_pair(buf, 5, handles.next_hex())?;
        dxf_pair(buf, 100, "AcDbSymbolTable")?;
    }
    dxf_pair(buf, 70, ltypes.len())?;

    for &(lt, desc, dashes) in ltypes {
        dxf_pair(buf, 0, "LTYPE")?;
        if version.is_modern() {
            dxf_pair(buf, 5, handles.next_hex())?;
            dxf_pair(buf, 100, "AcDbSymbolTableRecord")?;
            dxf_pair(buf, 100, "AcDbLinetypeTableRecord")?;
        }
        dxf_pair(buf, 2, lt.dxf_name())?;
        dxf_pair(buf, 70, "0")?;
        dxf_pair(buf, 3, desc)?;
        dxf_pair(buf, 72, "65")?;
        dxf_pair(buf, 73, dashes.len())?;
        let total_len: f64 = dashes.iter().map(|d| d.abs()).sum();
        dxf_pair(buf, 40, Fmt4(total_len))?;
        for &d in dashes {
            dxf_pair(buf, 49, Fmt4(d))?;
            if version.is_modern() {
                dxf_pair(buf, 74, "0")?;
            }
        }
    }

    dxf_pair(buf, 0, "ENDTAB")?;
    Ok(())
}

fn write_layer_table(
    buf: &mut String,
    version: DxfVersion,
    handles: &mut HandleGen,
) -> Result<(), DrawError> {
    let layers = DrawingLayer::all();
    dxf_pair(buf, 0, "TABLE")?;
    dxf_pair(buf, 2, "LAYER")?;
    if version.is_modern() {
        dxf_pair(buf, 5, handles.next_hex())?;
        dxf_pair(buf, 100, "AcDbSymbolTable")?;
    }
    dxf_pair(buf, 70, layers.len() + 1)?;

    // Mandatory DXF layer "0"
    dxf_pair(buf, 0, "LAYER")?;
    if version.is_modern() {
        dxf_pair(buf, 5, handles.next_hex())?;
        dxf_pair(buf, 100, "AcDbSymbolTableRecord")?;
        dxf_pair(buf, 100, "AcDbLayerTableRecord")?;
    }
    dxf_pair(buf, 2, "0")?;
    dxf_pair(buf, 70, "0")?;
    dxf_pair(buf, 62, "7")?;
    dxf_pair(buf, 6, "CONTINUOUS")?;
    if version.is_modern() {
        dxf_pair(buf, 370, "25")?;
    }

    for &layer in layers {
        let style = layer.style();
        dxf_pair(buf, 0, "LAYER")?;
        if version.is_modern() {
            dxf_pair(buf, 5, handles.next_hex())?;
            dxf_pair(buf, 100, "AcDbSymbolTableRecord")?;
            dxf_pair(buf, 100, "AcDbLayerTableRecord")?;
        }
        dxf_pair(buf, 2, style.name)?;
        dxf_pair(buf, 70, "0")?;
        dxf_pair(buf, 62, style.aci_color)?;
        dxf_pair(buf, 6, style.linetype.dxf_name())?;
        if version.is_modern() {
            dxf_pair(buf, 370, style.dxf_lineweight_hundredths())?;
        }
    }

    dxf_pair(buf, 0, "ENDTAB")?;
    Ok(())
}

fn write_style_table(
    buf: &mut String,
    version: DxfVersion,
    handles: &mut HandleGen,
) -> Result<(), DrawError> {
    dxf_pair(buf, 0, "TABLE")?;
    dxf_pair(buf, 2, "STYLE")?;
    if version.is_modern() {
        dxf_pair(buf, 5, handles.next_hex())?;
        dxf_pair(buf, 100, "AcDbSymbolTable")?;
    }
    dxf_pair(buf, 70, "1")?;

    dxf_pair(buf, 0, "STYLE")?;
    if version.is_modern() {
        dxf_pair(buf, 5, handles.next_hex())?;
        dxf_pair(buf, 100, "AcDbSymbolTableRecord")?;
        dxf_pair(buf, 100, "AcDbTextStyleTableRecord")?;
    }
    dxf_pair(buf, 2, "STANDARD")?;
    dxf_pair(buf, 70, "0")?;
    dxf_pair(buf, 40, "0.0000")?;
    dxf_pair(buf, 41, "1.0000")?;
    dxf_pair(buf, 50, "0.0000")?;
    dxf_pair(buf, 71, "0")?;
    dxf_pair(buf, 42, "2.5000")?;
    dxf_pair(buf, 3, "txt")?;
    dxf_pair(buf, 4, "")?;

    dxf_pair(buf, 0, "ENDTAB")?;
    Ok(())
}

fn build_entities_section(
    sheet: &EvaluatedSheet,
    version: DxfVersion,
    handles: &mut HandleGen,
) -> Result<String, DrawError> {
    let mut buf = String::with_capacity(sheet.primitives.len() * 128 + 64);
    dxf_pair(&mut buf, 0, "SECTION")?;
    dxf_pair(&mut buf, 2, "ENTITIES")?;

    for (layer, items) in primitives_by_layer(&sheet.primitives) {
        let layer_name = layer.name();
        for prim in items {
            match prim {
                SheetPrimitive::Line { a, b, .. } => {
                    write_dxf_entity_header(
                        &mut buf, version, handles, "LINE", layer_name, "AcDbLine",
                    )?;
                    dxf_pair(&mut buf, 10, Fmt4(a[0]))?;
                    dxf_pair(&mut buf, 20, Fmt4(a[1]))?;
                    dxf_pair(&mut buf, 30, "0.0000")?;
                    dxf_pair(&mut buf, 11, Fmt4(b[0]))?;
                    dxf_pair(&mut buf, 21, Fmt4(b[1]))?;
                    dxf_pair(&mut buf, 31, "0.0000")?;
                }
                SheetPrimitive::Polygon { rings, .. } => {
                    for ring in rings {
                        if ring.len() < 2 {
                            continue;
                        }
                        if version.is_modern() {
                            write_dxf_entity_header(
                                &mut buf,
                                version,
                                handles,
                                "LWPOLYLINE",
                                layer_name,
                                "AcDbPolyline",
                            )?;
                            dxf_pair(&mut buf, 90, ring.len())?;
                            dxf_pair(&mut buf, 70, "1")?;
                            for &[x, y] in ring {
                                dxf_pair(&mut buf, 10, Fmt4(x))?;
                                dxf_pair(&mut buf, 20, Fmt4(y))?;
                            }
                        } else {
                            dxf_pair(&mut buf, 0, "POLYLINE")?;
                            dxf_pair(&mut buf, 8, layer_name)?;
                            dxf_pair(&mut buf, 66, "1")?;
                            dxf_pair(&mut buf, 70, "1")?;
                            dxf_pair(&mut buf, 10, "0.0000")?;
                            dxf_pair(&mut buf, 20, "0.0000")?;
                            dxf_pair(&mut buf, 30, "0.0000")?;
                            for &[x, y] in ring {
                                dxf_pair(&mut buf, 0, "VERTEX")?;
                                dxf_pair(&mut buf, 8, layer_name)?;
                                dxf_pair(&mut buf, 10, Fmt4(x))?;
                                dxf_pair(&mut buf, 20, Fmt4(y))?;
                                dxf_pair(&mut buf, 30, "0.0000")?;
                            }
                            dxf_pair(&mut buf, 0, "SEQEND")?;
                            dxf_pair(&mut buf, 8, layer_name)?;
                        }
                    }
                }
                SheetPrimitive::Circle { center, radius, .. } => {
                    write_dxf_circle(&mut buf, version, handles, layer_name, *center, *radius)?;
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
                    if sweep >= TAU - 1e-6 {
                        write_dxf_circle(&mut buf, version, handles, layer_name, *center, *radius)?;
                    } else if version.uses_bulge_arcs() {
                        let (s0, c0) = start_angle_rad.sin_cos();
                        let end_rad = *start_angle_rad + sweep;
                        let (s1, c1) = end_rad.sin_cos();
                        let p0 = [center[0] + radius * c0, center[1] + radius * s0];
                        let p1 = [center[0] + radius * c1, center[1] + radius * s1];
                        let bulge = (sweep * 0.25).tan();
                        write_dxf_entity_header(
                            &mut buf,
                            version,
                            handles,
                            "LWPOLYLINE",
                            layer_name,
                            "AcDbPolyline",
                        )?;
                        dxf_pair(&mut buf, 90, "2")?;
                        dxf_pair(&mut buf, 70, "0")?;
                        dxf_pair(&mut buf, 10, Fmt4(p0[0]))?;
                        dxf_pair(&mut buf, 20, Fmt4(p0[1]))?;
                        dxf_pair(&mut buf, 42, Fmt4(bulge))?;
                        dxf_pair(&mut buf, 10, Fmt4(p1[0]))?;
                        dxf_pair(&mut buf, 20, Fmt4(p1[1]))?;
                    } else {
                        let start_deg = start_angle_rad.to_degrees().rem_euclid(360.0);
                        let end_deg = (*start_angle_rad + sweep).to_degrees().rem_euclid(360.0);
                        write_dxf_entity_header(
                            &mut buf,
                            version,
                            handles,
                            "ARC",
                            layer_name,
                            "AcDbCircle",
                        )?;
                        dxf_pair(&mut buf, 10, Fmt4(center[0]))?;
                        dxf_pair(&mut buf, 20, Fmt4(center[1]))?;
                        dxf_pair(&mut buf, 30, "0.0000")?;
                        dxf_pair(&mut buf, 40, Fmt4(*radius))?;
                        if version.is_modern() {
                            dxf_pair(&mut buf, 100, "AcDbArc")?;
                        }
                        dxf_pair(&mut buf, 50, Fmt4(start_deg))?;
                        dxf_pair(&mut buf, 51, Fmt4(end_deg))?;
                    }
                }
                SheetPrimitive::Text {
                    pos,
                    height_mm,
                    content,
                    align,
                    ..
                } => {
                    let halign = match align {
                        TextAlign::Left => "0",
                        TextAlign::Center => "1",
                        TextAlign::Right => "2",
                    };
                    write_dxf_entity_header(
                        &mut buf, version, handles, "TEXT", layer_name, "AcDbText",
                    )?;
                    dxf_pair(&mut buf, 10, Fmt4(pos[0]))?;
                    dxf_pair(&mut buf, 20, Fmt4(pos[1]))?;
                    dxf_pair(&mut buf, 30, "0.0000")?;
                    dxf_pair(&mut buf, 40, Fmt4(*height_mm))?;
                    dxf_pair(&mut buf, 1, DxfAsciiText(content))?;
                    dxf_pair(&mut buf, 7, "STANDARD")?;
                    dxf_pair(&mut buf, 72, halign)?;
                    dxf_pair(&mut buf, 11, Fmt4(pos[0]))?;
                    dxf_pair(&mut buf, 21, Fmt4(pos[1]))?;
                    dxf_pair(&mut buf, 31, "0.0000")?;
                    if version.is_modern() {
                        dxf_pair(&mut buf, 100, "AcDbText")?;
                        dxf_pair(&mut buf, 73, "0")?;
                    }
                }
                SheetPrimitive::RevisionCloud {
                    polygon,
                    arc_radius_mm,
                    ..
                } => {
                    let scallops = revision_cloud_scallops(polygon, *arc_radius_mm)?;
                    if version.is_modern() {
                        write_dxf_entity_header(
                            &mut buf,
                            version,
                            handles,
                            "LWPOLYLINE",
                            layer_name,
                            "AcDbPolyline",
                        )?;
                        dxf_pair(&mut buf, 90, scallops.len())?;
                        dxf_pair(&mut buf, 70, "1")?;
                        for arc in &scallops {
                            dxf_pair(&mut buf, 10, Fmt4(arc.start[0]))?;
                            dxf_pair(&mut buf, 20, Fmt4(arc.start[1]))?;
                            dxf_pair(&mut buf, 42, Fmt4(arc.bulge))?;
                        }
                    } else {
                        dxf_pair(&mut buf, 0, "POLYLINE")?;
                        dxf_pair(&mut buf, 8, layer_name)?;
                        dxf_pair(&mut buf, 66, "1")?;
                        dxf_pair(&mut buf, 70, "1")?;
                        dxf_pair(&mut buf, 10, "0.0000")?;
                        dxf_pair(&mut buf, 20, "0.0000")?;
                        dxf_pair(&mut buf, 30, "0.0000")?;
                        for arc in &scallops {
                            dxf_pair(&mut buf, 0, "VERTEX")?;
                            dxf_pair(&mut buf, 8, layer_name)?;
                            dxf_pair(&mut buf, 10, Fmt4(arc.start[0]))?;
                            dxf_pair(&mut buf, 20, Fmt4(arc.start[1]))?;
                            dxf_pair(&mut buf, 30, "0.0000")?;
                            dxf_pair(&mut buf, 42, Fmt4(arc.bulge))?;
                        }
                        dxf_pair(&mut buf, 0, "SEQEND")?;
                        dxf_pair(&mut buf, 8, layer_name)?;
                    }
                }
            }
        }
    }

    dxf_pair(&mut buf, 0, "ENDSEC")?;
    Ok(buf)
}

fn write_dxf_entity_header(
    buf: &mut String,
    version: DxfVersion,
    handles: &mut HandleGen,
    entity_type: &str,
    layer_name: &str,
    subclass: &str,
) -> Result<(), DrawError> {
    dxf_pair(buf, 0, entity_type)?;
    if version.is_modern() {
        dxf_pair(buf, 5, handles.next_hex())?;
        dxf_pair(buf, 100, "AcDbEntity")?;
    }
    dxf_pair(buf, 8, layer_name)?;
    if version.is_modern() {
        dxf_pair(buf, 100, subclass)?;
    }
    Ok(())
}

fn write_dxf_circle(
    buf: &mut String,
    version: DxfVersion,
    handles: &mut HandleGen,
    layer_name: &str,
    center: [f64; 2],
    radius: f64,
) -> Result<(), DrawError> {
    write_dxf_entity_header(buf, version, handles, "CIRCLE", layer_name, "AcDbCircle")?;
    dxf_pair(buf, 10, Fmt4(center[0]))?;
    dxf_pair(buf, 20, Fmt4(center[1]))?;
    dxf_pair(buf, 30, "0.0000")?;
    dxf_pair(buf, 40, Fmt4(radius))
}

fn dxf_pair(buf: &mut String, code: i32, value: impl fmt::Display) -> Result<(), DrawError> {
    writeln!(buf, "{code}\n{value}").map_err(|e| DrawError::Export(e.to_string()))
}

struct DxfAsciiText<'a>(&'a str);

impl fmt::Display for DxfAsciiText<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for ch in self.0.chars() {
            let out = match ch {
                '\r' | '\n' | '\t' => ' ',
                c if c.is_ascii() && !c.is_ascii_control() => c,
                _ => '?',
            };
            f.write_char(out)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::f64::consts::FRAC_PI_2;

    use aecr_pig::RevisionId;

    use super::{DxfVersion, to_dxf};
    use crate::error::DrawError;
    use crate::layers::DrawingLayer;
    use crate::paper::{PaperOrientation, PaperSize, SheetPrimitive, TextAlign, TitleBlockSpec};
    use crate::sheet::EvaluatedSheet;

    #[test]
    fn dxf_export_supports_r12_and_r2000_with_drawing_layers_and_determinism()
    -> Result<(), DrawError> {
        let sheet = EvaluatedSheet {
            paper: PaperSize::IsoA3,
            orientation: PaperOrientation::Landscape,
            width_mm: 420.0,
            height_mm: 297.0,
            title_block: TitleBlockSpec::default(),
            primitives: vec![
                SheetPrimitive::Line {
                    a: [20.0, 10.0],
                    b: [410.0, 10.0],
                    layer: DrawingLayer::Border,
                },
                SheetPrimitive::Polygon {
                    rings: vec![vec![[50.0, 50.0], [90.0, 50.0], [90.0, 80.0], [50.0, 80.0]]],
                    layer: DrawingLayer::WallCut,
                    fill: false,
                },
                SheetPrimitive::Circle {
                    center: [120.0, 120.0],
                    radius: 4.0,
                    layer: DrawingLayer::Grid,
                },
                SheetPrimitive::Arc {
                    center: [80.0, 80.0],
                    radius: 9.0,
                    start_angle_rad: 0.0,
                    end_angle_rad: FRAC_PI_2,
                    layer: DrawingLayer::DoorWind,
                },
                SheetPrimitive::Text {
                    pos: [120.0, 120.0],
                    height_mm: 3.0,
                    content: "GRID A — PLAN".to_owned(),
                    layer: DrawingLayer::Grid,
                    align: TextAlign::Center,
                },
            ],
            revision: RevisionId::new(3),
            clip_regions: Vec::new(),
        };

        let r12_a = to_dxf(&sheet, DxfVersion::R12)?;
        let r12_b = to_dxf(&sheet, DxfVersion::R12)?;
        assert_eq!(r12_a, r12_b);
        assert!(r12_a.is_ascii());
        assert!(r12_a.contains("$ACADVER\n1\nAC1009\n"));
        assert!(r12_a.contains("2\nHEADER\n"));
        assert!(r12_a.contains("2\nTABLES\n"));
        assert!(r12_a.contains("2\nLTYPE\n"));
        assert!(r12_a.contains("2\nLAYER\n"));
        assert!(r12_a.contains("2\nSTYLE\n"));
        assert!(r12_a.contains("2\nENTITIES\n"));
        assert!(r12_a.contains("0\nPOLYLINE\n"));
        assert!(r12_a.contains("0\nVERTEX\n"));
        assert!(r12_a.contains("0\nSEQEND\n"));
        assert!(r12_a.contains("0\nLINE\n"));
        assert!(r12_a.contains("0\nCIRCLE\n"));
        assert!(r12_a.contains("0\nARC\n"));
        assert!(r12_a.contains("0\nTEXT\n"));
        assert!(r12_a.ends_with("0\nEOF\n"));

        let r2000_a = to_dxf(&sheet, DxfVersion::R2000)?;
        let r2000_b = to_dxf(&sheet, DxfVersion::R2000)?;
        assert_eq!(r2000_a, r2000_b);
        assert!(r2000_a.is_ascii());
        assert!(r2000_a.contains("$ACADVER\n1\nAC1015\n"));
        assert!(r2000_a.contains("0\nLWPOLYLINE\n"));
        assert!(r2000_a.contains("0\nARC\n"));
        assert!(r2000_a.contains("100\nAcDbArc\n"));
        assert!(r2000_a.contains("370\n50\n"));
        assert!(r2000_a.contains("370\n13\n"));
        assert!(r2000_a.ends_with("0\nEOF\n"));

        for layer in DrawingLayer::all() {
            let entry = format!("2\n{}\n", layer.name());
            assert!(r12_a.contains(&entry), "R12 missing layer {}", layer.name());
            assert!(
                r2000_a.contains(&entry),
                "R2000 missing layer {}",
                layer.name()
            );
        }
        Ok(())
    }

    #[test]
    fn dxf_r2010_and_r2018_emit_acadver_and_lwpolyline_bulges_for_revision_clouds_and_arcs()
    -> Result<(), DrawError> {
        use crate::paper::RevisionCloudMetadata;

        let sheet = EvaluatedSheet {
            paper: PaperSize::IsoA3,
            orientation: PaperOrientation::Landscape,
            width_mm: 420.0,
            height_mm: 297.0,
            title_block: TitleBlockSpec::default(),
            primitives: vec![
                SheetPrimitive::RevisionCloud {
                    polygon: vec![[40.0, 40.0], [100.0, 40.0], [100.0, 80.0], [40.0, 80.0]],
                    arc_radius_mm: 8.0,
                    metadata: RevisionCloudMetadata {
                        revision_id: "REV-A".to_owned(),
                        date: "2026-12-07".to_owned(),
                        description: "Revised core wall opening".to_owned(),
                    },
                    layer: DrawingLayer::Grid,
                },
                SheetPrimitive::Arc {
                    center: [160.0, 100.0],
                    radius: 12.0,
                    start_angle_rad: 0.0,
                    end_angle_rad: FRAC_PI_2,
                    layer: DrawingLayer::DoorWind,
                },
            ],
            revision: RevisionId::new(4),
            clip_regions: Vec::new(),
        };

        let r2010 = to_dxf(&sheet, DxfVersion::R2010)?;
        let r2018 = to_dxf(&sheet, DxfVersion::R2018)?;
        let r12 = to_dxf(&sheet, DxfVersion::R12)?;

        assert!(r2010.contains("$ACADVER\n1\nAC1024\n"));
        assert!(r2018.contains("$ACADVER\n1\nAC1032\n"));
        assert!(r2010.contains("0\nLWPOLYLINE\n"));
        assert!(r2018.contains("0\nLWPOLYLINE\n"));
        // Scallop bulge tan(30 deg) = 0.5774 and 90-degree arc bulge tan(22.5 deg) = 0.4142.
        assert!(r2010.contains("42\n0.5774\n"));
        assert!(r2010.contains("42\n0.4142\n"));
        assert!(r2018.contains("42\n0.5774\n"));
        assert!(r2018.contains("42\n0.4142\n"));
        // R12 still emits POLYLINE/VERTEX with bulge 42 for revision cloud.
        assert!(r12.contains("0\nPOLYLINE\n"));
        assert!(r12.contains("42\n0.5774\n"));
        Ok(())
    }
}
