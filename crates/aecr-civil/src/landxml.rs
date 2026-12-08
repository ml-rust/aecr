//! Pure-Rust LandXML 1.2 importer for TIN terrain surfaces and horizontal alignments.
//!
//! Parses `<Surfaces>` (`<Pnts>` + `<Faces>`) into [`TinSurface`] meshes, mapping LandXML
//! `Northing Easting Elevation` (`N E Z`) point coordinates into world `[east, north, elev]`
//! (`[x, y, z]`) order, and parses `<Alignments>` (`<CoordGeom>` `<Line>` / `<Curve>`) into
//! validated `C1`-continuous [`HorizontalAlignment`] chains.

use std::collections::{HashMap, HashSet};
use std::f64::consts::TAU;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::alignment::{HorizontalAlignment, HorizontalElement, TurnSign};
use crate::error::CivilError;
use crate::tin::TinSurface;
use crate::xml::{XmlNode, local_name, parse_xml_document};

const GEOM_LEN_EPS: f64 = 1e-9;
const CONTINUITY_POS_TOL_M: f64 = 1e-6;
const CONTINUITY_ANG_TOL_RAD: f64 = 1e-6;
const LENGTH_MISMATCH_REL_TOL: f64 = 1e-4;
const LENGTH_MISMATCH_ABS_TOL_M: f64 = 1e-3;

/// Diagnostic details for a horizontal discontinuity between consecutive LandXML `<CoordGeom>` segments.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisconnectedSegmentDiagnostic {
    /// Alignment name from `<Alignment name="...">`.
    pub alignment_name: String,
    /// Zero-based index of the preceding segment.
    pub prev_index: usize,
    /// Zero-based index of the following segment.
    pub next_index: usize,
    /// Computed terminal `[east, north]` coordinate (meters) of `prev_index`.
    pub expected_end_xy: [f64; 2],
    /// Declared starting `[east, north]` coordinate (meters) of `next_index`.
    pub actual_start_xy: [f64; 2],
    /// Euclidean positional gap (meters) between `expected_end_xy` and `actual_start_xy`.
    pub gap_m: f64,
    /// Absolute angular tangent mismatch (radians) at the join.
    pub angular_err_rad: f64,
}

impl fmt::Display for DisconnectedSegmentDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "alignment '{}' disconnected between segment {} and segment {}: expected end [{:.6}, {:.6}], actual start [{:.6}, {:.6}], gap={:.6} m, angular_err={:.6} rad",
            self.alignment_name,
            self.prev_index,
            self.next_index,
            self.expected_end_xy[0],
            self.expected_end_xy[1],
            self.actual_start_xy[0],
            self.actual_start_xy[1],
            self.gap_m,
            self.angular_err_rad
        )
    }
}

/// Diagnostic details when a LandXML `<Line>` or `<Curve>` declared `length` disagrees with computed geometry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LengthMismatchDiagnostic {
    /// Alignment name from `<Alignment name="...">`.
    pub alignment_name: String,
    /// Zero-based index of the mismatched segment within `<CoordGeom>`.
    pub element_index: usize,
    /// Declared `length` attribute in meters.
    pub declared_m: f64,
    /// Computed geometric length in meters.
    pub computed_m: f64,
}

impl fmt::Display for LengthMismatchDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "alignment '{}' segment {} declared length {:.6} m mismatches computed length {:.6} m",
            self.alignment_name, self.element_index, self.declared_m, self.computed_m
        )
    }
}

/// Inspects consecutive horizontal elements and returns diagnostics for any positional or angular gaps.
pub fn inspect_alignment_continuity(
    alignment_name: &str,
    elements: &[HorizontalElement],
) -> Result<Vec<DisconnectedSegmentDiagnostic>, CivilError> {
    let mut diags = Vec::new();
    for pair_idx in 0..elements.len().saturating_sub(1) {
        let prev = &elements[pair_idx];
        let next = &elements[pair_idx + 1];
        let (expected_end_xy, expected_end_az) = prev.end_pose()?;
        let actual_start_xy = next.start_xy();
        let actual_start_az = next.start_azimuth_rad();
        let gap_m = (actual_start_xy[0] - expected_end_xy[0])
            .hypot(actual_start_xy[1] - expected_end_xy[1]);
        let diff = (actual_start_az - expected_end_az).rem_euclid(TAU);
        let angular_err_rad = diff.min(TAU - diff);
        if gap_m > CONTINUITY_POS_TOL_M || angular_err_rad > CONTINUITY_ANG_TOL_RAD {
            diags.push(DisconnectedSegmentDiagnostic {
                alignment_name: alignment_name.to_owned(),
                prev_index: pair_idx,
                next_index: pair_idx + 1,
                expected_end_xy,
                actual_start_xy,
                gap_m,
                angular_err_rad,
            });
        }
    }
    Ok(diags)
}

/// Named TIN terrain surface extracted from a LandXML 1.2 `<Surface>` element.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LandXmlSurface {
    /// Surface name from the `<Surface name="...">` attribute.
    pub name: String,
    /// Validated TIN surface in world `[east, north, elev]` meters.
    pub surface: TinSurface,
}

/// Named horizontal alignment extracted from a LandXML 1.2 `<Alignment>` element.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LandXmlAlignment {
    /// Alignment name from the `<Alignment name="...">` attribute.
    pub name: String,
    /// Starting stationing (`staStart` attribute in meters, defaulting to `0.0`).
    pub sta_start_m: f64,
    /// Validated `C1`-continuous horizontal alignment geometry.
    pub alignment: HorizontalAlignment,
}

/// Parsed surfaces and horizontal alignments from a LandXML 1.2 document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LandXmlDocument {
    /// All TIN surfaces defined under `<Surfaces>`.
    pub surfaces: Vec<LandXmlSurface>,
    /// All horizontal alignments defined under `<Alignments>`.
    pub alignments: Vec<LandXmlAlignment>,
}

impl LandXmlDocument {
    /// Looks up the first surface matching `name`.
    #[must_use]
    pub fn surface(&self, name: &str) -> Option<&LandXmlSurface> {
        self.surfaces.iter().find(|s| s.name == name)
    }

    /// Looks up the first alignment matching `name`.
    #[must_use]
    pub fn alignment(&self, name: &str) -> Option<&LandXmlAlignment> {
        self.alignments.iter().find(|a| a.name == name)
    }
}

/// Parses a LandXML 1.2 XML string into a [`LandXmlDocument`].
///
/// Extracts:
/// - `<Surfaces><Surface name="..."><Definition><Pnts><P id="...">N E Z</P>...</Pnts><Faces><F>i j k</F>...</Faces>`
///   into [`TinSurface`], mapping LandXML `(Northing, Easting, Elevation)` to `[x, y, z] = [Easting, Northing, Elevation]`.
/// - `<Alignments><Alignment name="..."><CoordGeom><Line>/<Curve>` into [`HorizontalAlignment`].
///
/// Returns [`CivilError::InvalidLandXml`] on malformed XML, missing point/face references,
/// or unsupported/invalid geometry definitions, and propagates TIN or alignment validation errors.
pub fn parse_landxml(xml: &str) -> Result<LandXmlDocument, CivilError> {
    let root = parse_xml_document(xml).map_err(CivilError::InvalidLandXml)?;
    if local_name(&root.name) != "LandXML" {
        return Err(CivilError::InvalidLandXml(format!(
            "expected root <LandXML> element, found <{}>",
            root.name
        )));
    }

    let mut surfaces = Vec::new();
    let mut seen_surface_names = HashSet::new();
    let mut alignments = Vec::new();

    for child in &root.children {
        match local_name(&child.name) {
            "Surfaces" => {
                for surf_node in child.children_named("Surface") {
                    let surface = parse_surface_node(surf_node)?;
                    if !seen_surface_names.insert(surface.name.clone()) {
                        return Err(CivilError::InvalidLandXml(format!(
                            "duplicate <Surface name=\"{}\"> block in LandXML document",
                            surface.name
                        )));
                    }
                    surfaces.push(surface);
                }
            }
            "Alignments" => {
                for align_node in child.children_named("Alignment") {
                    alignments.push(parse_alignment_node(align_node)?);
                }
            }
            _ => {}
        }
    }

    Ok(LandXmlDocument {
        surfaces,
        alignments,
    })
}

fn parse_surface_node(node: &XmlNode) -> Result<LandXmlSurface, CivilError> {
    let name = node
        .attr("name")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CivilError::InvalidLandXml("<Surface> requires a non-empty 'name' attribute".to_owned())
        })?
        .to_owned();

    let def_node = node.first_child_named("Definition").ok_or_else(|| {
        CivilError::InvalidLandXml(format!("surface '{name}' is missing <Definition> element"))
    })?;

    if let Some(surf_type) = def_node.attr("surfType")
        && !surf_type.eq_ignore_ascii_case("TIN")
    {
        return Err(CivilError::InvalidLandXml(format!(
            "surface '{name}' has unsupported surfType '{surf_type}' (only TIN is supported)"
        )));
    }

    let pnts_node = def_node.first_child_named("Pnts").ok_or_else(|| {
        CivilError::InvalidLandXml(format!("surface '{name}' is missing <Pnts> element"))
    })?;
    let faces_node = def_node.first_child_named("Faces").ok_or_else(|| {
        CivilError::InvalidLandXml(format!("surface '{name}' is missing <Faces> element"))
    })?;

    let mut id_to_idx: HashMap<String, usize> = HashMap::new();
    let mut vertices: Vec<[f64; 3]> = Vec::new();

    for p_node in pnts_node.children_named("P") {
        let pid = p_node
            .attr("id")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CivilError::InvalidLandXml(format!(
                    "surface '{name}' contains <P> element without non-empty 'id' attribute"
                ))
            })?;
        let [northing, easting, elev] = parse_nez_triple(&p_node.text, &name, pid)?;
        let idx = vertices.len();
        if id_to_idx.insert(pid.to_owned(), idx).is_some() {
            return Err(CivilError::InvalidLandXml(format!(
                "surface '{name}' defines duplicate point id '{pid}'"
            )));
        }
        // LandXML <P> order is Northing Easting Elevation -> world [x, y, z] = [Easting, Northing, Elevation].
        vertices.push([easting, northing, elev]);
    }

    let mut triangles: Vec<[usize; 3]> = Vec::new();
    for f_node in faces_node.children_named("F") {
        // LandXML 1.2 marks invisible/deleted faces with i="1".
        if f_node.attr("i").is_some_and(|v| v.trim() == "1") {
            continue;
        }
        let tokens: Vec<&str> = f_node.text.split_whitespace().collect();
        if tokens.len() != 3 {
            return Err(CivilError::InvalidLandXml(format!(
                "surface '{name}' <F> requires 3 point IDs, got {}",
                tokens.len()
            )));
        }
        let i0 = *id_to_idx.get(tokens[0]).ok_or_else(|| {
            CivilError::InvalidLandXml(format!(
                "surface '{name}' <F> references missing point id '{}'",
                tokens[0]
            ))
        })?;
        let i1 = *id_to_idx.get(tokens[1]).ok_or_else(|| {
            CivilError::InvalidLandXml(format!(
                "surface '{name}' <F> references missing point id '{}'",
                tokens[1]
            ))
        })?;
        let i2 = *id_to_idx.get(tokens[2]).ok_or_else(|| {
            CivilError::InvalidLandXml(format!(
                "surface '{name}' <F> references missing point id '{}'",
                tokens[2]
            ))
        })?;
        triangles.push([i0, i1, i2]);
    }

    if triangles.is_empty() {
        return Err(CivilError::InvalidLandXml(format!(
            "surface '{name}' has no visible <F> triangles"
        )));
    }

    let surface = TinSurface::from_mesh(vertices, triangles)?;
    Ok(LandXmlSurface { name, surface })
}

fn parse_alignment_node(node: &XmlNode) -> Result<LandXmlAlignment, CivilError> {
    let name = node
        .attr("name")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CivilError::InvalidLandXml(
                "<Alignment> requires a non-empty 'name' attribute".to_owned(),
            )
        })?
        .to_owned();

    let sta_start_m = match node.attr("staStart") {
        Some(raw) => parse_finite_f64(raw, &format!("alignment '{name}' staStart"))?,
        None => 0.0,
    };

    let coord_geom = node.first_child_named("CoordGeom").ok_or_else(|| {
        CivilError::InvalidLandXml(format!("alignment '{name}' is missing <CoordGeom> element"))
    })?;

    let mut elements = Vec::new();
    for (element_index, seg) in coord_geom.children.iter().enumerate() {
        match local_name(&seg.name) {
            "Line" => elements.push(parse_line_segment(seg, &name, element_index)?),
            "Curve" => elements.push(parse_curve_segment(seg, &name, element_index)?),
            other => {
                return Err(CivilError::InvalidLandXml(format!(
                    "alignment '{name}' segment {element_index} uses unsupported <CoordGeom> element <{other}>"
                )));
            }
        }
    }

    if elements.is_empty() {
        return Err(CivilError::InvalidLandXml(format!(
            "alignment '{name}' <CoordGeom> contains no segments"
        )));
    }

    let continuity_diags = inspect_alignment_continuity(&name, &elements)?;
    if let Some(first_diag) = continuity_diags.into_iter().next() {
        return Err(CivilError::InvalidLandXml(first_diag.to_string()));
    }

    let alignment = HorizontalAlignment::new(elements)?;
    Ok(LandXmlAlignment {
        name,
        sta_start_m,
        alignment,
    })
}

fn parse_line_segment(
    node: &XmlNode,
    align_name: &str,
    element_index: usize,
) -> Result<HorizontalElement, CivilError> {
    let start_node = node.first_child_named("Start").ok_or_else(|| {
        CivilError::InvalidLandXml(format!(
            "alignment '{align_name}' segment {element_index} <Line> is missing <Start> element"
        ))
    })?;
    let end_node = node.first_child_named("End").ok_or_else(|| {
        CivilError::InvalidLandXml(format!(
            "alignment '{align_name}' segment {element_index} <Line> is missing <End> element"
        ))
    })?;

    let start = parse_ne_pair(&start_node.text, align_name, "Line/Start")?;
    let end = parse_ne_pair(&end_node.text, align_name, "Line/End")?;

    let de = end[0] - start[0];
    let dn = end[1] - start[1];
    let length_m = de.hypot(dn);
    if !length_m.is_finite() || length_m <= GEOM_LEN_EPS {
        return Err(CivilError::InvalidLandXml(format!(
            "alignment '{align_name}' segment {element_index} <Line> has zero length"
        )));
    }

    if let Some(attr_len) = node.attr("length") {
        let declared =
            parse_finite_f64(attr_len, &format!("alignment '{align_name}' Line length"))?;
        if declared <= 0.0 {
            return Err(CivilError::InvalidLandXml(format!(
                "alignment '{align_name}' segment {element_index} <Line> length attribute must be positive (got {declared})"
            )));
        }
        if (declared - length_m).abs() > length_tolerance_m(length_m) {
            let diag = LengthMismatchDiagnostic {
                alignment_name: align_name.to_owned(),
                element_index,
                declared_m: declared,
                computed_m: length_m,
            };
            return Err(CivilError::InvalidLandXml(diag.to_string()));
        }
    }

    let azimuth_rad = de.atan2(dn).rem_euclid(TAU);
    Ok(HorizontalElement::Tangent {
        start,
        azimuth_rad,
        length_m,
    })
}

fn parse_curve_segment(
    node: &XmlNode,
    align_name: &str,
    element_index: usize,
) -> Result<HorizontalElement, CivilError> {
    let rot_raw = node.attr("rot").ok_or_else(|| {
        CivilError::InvalidLandXml(format!(
            "alignment '{align_name}' segment {element_index} <Curve> is missing 'rot' attribute ('cw' or 'ccw')"
        ))
    })?;
    let turn = match rot_raw.trim().to_ascii_lowercase().as_str() {
        "cw" => TurnSign::Right,
        "ccw" => TurnSign::Left,
        other => {
            return Err(CivilError::InvalidLandXml(format!(
                "alignment '{align_name}' segment {element_index} <Curve> has invalid rot '{other}' (expected 'cw' or 'ccw')"
            )));
        }
    };

    let start_node = node.first_child_named("Start").ok_or_else(|| {
        CivilError::InvalidLandXml(format!(
            "alignment '{align_name}' segment {element_index} <Curve> is missing <Start> element"
        ))
    })?;
    let end_node = node.first_child_named("End").ok_or_else(|| {
        CivilError::InvalidLandXml(format!(
            "alignment '{align_name}' segment {element_index} <Curve> is missing <End> element"
        ))
    })?;

    let start = parse_ne_pair(&start_node.text, align_name, "Curve/Start")?;
    let end = parse_ne_pair(&end_node.text, align_name, "Curve/End")?;

    let attr_radius = match node.attr("radius") {
        Some(raw) => {
            let r = parse_finite_f64(raw, &format!("alignment '{align_name}' Curve radius"))?;
            if r <= 0.0 {
                return Err(CivilError::InvalidLandXml(format!(
                    "alignment '{align_name}' <Curve> radius must be positive (got {r})"
                )));
            }
            Some(r)
        }
        None => None,
    };

    let attr_length = match node.attr("length") {
        Some(raw) => {
            let len = parse_finite_f64(raw, &format!("alignment '{align_name}' Curve length"))?;
            if len <= 0.0 {
                return Err(CivilError::InvalidLandXml(format!(
                    "alignment '{align_name}' <Curve> length must be positive (got {len})"
                )));
            }
            Some(len)
        }
        None => None,
    };

    let center = if let Some(center_node) = node.first_child_named("Center") {
        parse_ne_pair(&center_node.text, align_name, "Curve/Center")?
    } else if let Some(r) = attr_radius {
        derive_arc_center(start, end, r, turn, attr_length, align_name)?
    } else {
        return Err(CivilError::InvalidLandXml(format!(
            "alignment '{align_name}' <Curve> requires <Center> or 'radius' attribute"
        )));
    };

    let rs_e = start[0] - center[0];
    let rs_n = start[1] - center[1];
    let re_e = end[0] - center[0];
    let re_n = end[1] - center[1];
    let radius_start = rs_e.hypot(rs_n);
    let radius_end = re_e.hypot(re_n);
    if radius_start <= GEOM_LEN_EPS || radius_end <= GEOM_LEN_EPS {
        return Err(CivilError::InvalidLandXml(format!(
            "alignment '{align_name}' <Curve> has zero radius from <Center>"
        )));
    }
    let radius_m = attr_radius.unwrap_or(radius_start);
    if (radius_start - radius_end).abs() > 1e-3 * radius_m.max(1.0) {
        return Err(CivilError::InvalidLandXml(format!(
            "alignment '{align_name}' <Curve> start/end distances to <Center> disagree ({radius_start:.6} vs {radius_end:.6})"
        )));
    }

    // Tangent direction at start perpendicular to radius vector (center -> start).
    // CW (TurnSign::Right): rotate radius vector 90 deg clockwise -> (rs_n, -rs_e).
    // CCW (TurnSign::Left): rotate radius vector 90 deg counter-clockwise -> (-rs_n, rs_e).
    let (tan_e, tan_n) = match turn {
        TurnSign::Right => (rs_n, -rs_e),
        TurnSign::Left => (-rs_n, rs_e),
    };
    let azimuth_rad = tan_e.atan2(tan_n).rem_euclid(TAU);

    let ang_start = rs_n.atan2(rs_e);
    let ang_end = re_n.atan2(re_e);
    let sweep = match turn {
        TurnSign::Right => (ang_start - ang_end).rem_euclid(TAU),
        TurnSign::Left => (ang_end - ang_start).rem_euclid(TAU),
    };
    let length_m = if sweep <= 1e-12 {
        attr_length.ok_or_else(|| {
            CivilError::InvalidLandXml(format!(
                "alignment '{align_name}' segment {element_index} <Curve> has zero angular sweep and no length attribute"
            ))
        })?
    } else {
        let computed_length = radius_m * sweep;
        if let Some(declared) = attr_length
            && (declared - computed_length).abs() > length_tolerance_m(computed_length)
        {
            let diag = LengthMismatchDiagnostic {
                alignment_name: align_name.to_owned(),
                element_index,
                declared_m: declared,
                computed_m: computed_length,
            };
            return Err(CivilError::InvalidLandXml(diag.to_string()));
        }
        computed_length
    };

    Ok(HorizontalElement::CircularArc {
        start,
        azimuth_rad,
        radius_m,
        length_m,
        turn,
    })
}

#[inline]
fn length_tolerance_m(computed_m: f64) -> f64 {
    (computed_m * LENGTH_MISMATCH_REL_TOL).max(LENGTH_MISMATCH_ABS_TOL_M)
}

fn derive_arc_center(
    start: [f64; 2],
    end: [f64; 2],
    radius: f64,
    turn: TurnSign,
    declared_length: Option<f64>,
    align_name: &str,
) -> Result<[f64; 2], CivilError> {
    let de = end[0] - start[0];
    let dn = end[1] - start[1];
    let chord = de.hypot(dn);
    if chord <= GEOM_LEN_EPS {
        return Err(CivilError::InvalidLandXml(format!(
            "alignment '{align_name}' <Curve> cannot derive <Center> when <Start> == <End>"
        )));
    }
    let half_chord = 0.5 * chord;
    if half_chord > radius + 1e-6 {
        return Err(CivilError::InvalidLandXml(format!(
            "alignment '{align_name}' <Curve> chord ({chord}) exceeds diameter ({})",
            2.0 * radius
        )));
    }
    let h = (radius * radius - half_chord * half_chord).max(0.0).sqrt();
    let mid_e = 0.5 * (start[0] + end[0]);
    let mid_n = 0.5 * (start[1] + end[1]);
    // Unit normal to the right of chord (start -> end): (dn / chord, -de / chord).
    let right_e = dn / chord;
    let right_n = -de / chord;

    let is_major = declared_length.is_some_and(|len| len > std::f64::consts::PI * radius);
    let side = match (turn, is_major) {
        (TurnSign::Right, false) | (TurnSign::Left, true) => 1.0,
        (TurnSign::Left, false) | (TurnSign::Right, true) => -1.0,
    };
    Ok([mid_e + side * h * right_e, mid_n + side * h * right_n])
}

fn parse_nez_triple(text: &str, surface_name: &str, pid: &str) -> Result<[f64; 3], CivilError> {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    if tokens.len() != 3 {
        return Err(CivilError::InvalidLandXml(format!(
            "surface '{surface_name}' point '{pid}' requires 3 coordinates (N E Z), got {}",
            tokens.len()
        )));
    }
    let n = parse_finite_f64(
        tokens[0],
        &format!("surface '{surface_name}' point '{pid}' northing"),
    )?;
    let e = parse_finite_f64(
        tokens[1],
        &format!("surface '{surface_name}' point '{pid}' easting"),
    )?;
    let z = parse_finite_f64(
        tokens[2],
        &format!("surface '{surface_name}' point '{pid}' elevation"),
    )?;
    Ok([n, e, z])
}

/// Parses a LandXML `Northing Easting` coordinate pair into `[east, north]`.
fn parse_ne_pair(text: &str, align_name: &str, label: &str) -> Result<[f64; 2], CivilError> {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    if tokens.len() < 2 || tokens.len() > 3 {
        return Err(CivilError::InvalidLandXml(format!(
            "alignment '{align_name}' <{label}> requires 2 (or 3) coordinates (N E [Z]), got {}",
            tokens.len()
        )));
    }
    let northing = parse_finite_f64(
        tokens[0],
        &format!("alignment '{align_name}' <{label}> northing"),
    )?;
    let easting = parse_finite_f64(
        tokens[1],
        &format!("alignment '{align_name}' <{label}> easting"),
    )?;
    Ok([easting, northing])
}

fn parse_finite_f64(raw: &str, label: &str) -> Result<f64, CivilError> {
    let val: f64 = raw.trim().parse().map_err(|_| {
        CivilError::InvalidLandXml(format!("invalid floating-point number '{raw}' for {label}"))
    })?;
    if !val.is_finite() {
        return Err(CivilError::InvalidLandXml(format!(
            "non-finite floating-point value '{raw}' for {label}"
        )));
    }
    Ok(val)
}

#[cfg(test)]
mod tests {
    use std::f64::consts::FRAC_PI_2;

    use super::parse_landxml;
    use crate::error::CivilError;

    const SAMPLE_LANDXML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!-- Sample LandXML 1.2 Surface and Alignment -->
<LandXML xmlns="http://www.landxml.org/schema/LandXML-1.2" version="1.2">
  <Surfaces>
    <Surface name="ExistingGround">
      <Definition surfType="TIN">
        <Pnts>
          <P id="1">100.0 500.0 10.0</P>
          <P id="2">100.0 600.0 14.0</P>
          <P id="3">200.0 600.0 17.0</P>
          <P id="4">200.0 500.0 13.0</P>
        </Pnts>
        <Faces>
          <F>1 2 3</F>
          <F>1 3 4</F>
          <F i="1">1 2 4</F>
        </Faces>
      </Definition>
    </Surface>
  </Surfaces>
  <Alignments>
    <Alignment name="MainRoad" staStart="1000.0">
      <CoordGeom>
        <Line length="100.0">
          <Start>0.0 0.0</Start>
          <End>100.0 0.0</End>
        </Line>
        <Curve rot="cw" radius="50.0">
          <Start>100.0 0.0</Start>
          <Center>100.0 50.0</Center>
          <End>150.0 50.0</End>
        </Curve>
        <Line length="80.0">
          <Start>150.0 50.0</Start>
          <End>150.0 130.0</End>
        </Line>
      </CoordGeom>
    </Alignment>
  </Alignments>
</LandXML>"#;

    #[test]
    fn parses_landxml_surface_nez_to_xyz_and_alignment_line_curve_line() -> Result<(), CivilError> {
        let doc = parse_landxml(SAMPLE_LANDXML)?;
        assert_eq!(doc.surfaces.len(), 1);
        assert_eq!(doc.alignments.len(), 1);

        let eg = doc
            .surface("ExistingGround")
            .ok_or_else(|| CivilError::InvalidLandXml("missing ExistingGround".to_owned()))?;
        assert_eq!(eg.surface.vertices.len(), 4);
        assert_eq!(eg.surface.triangles.len(), 2);
        // Verify N E Z -> [E, N, Z] mapping: P id="2" is N=100, E=600, Z=14 -> [600, 100, 14].
        assert_eq!(eg.surface.vertices[1], [600.0, 100.0, 14.0]);
        assert_eq!(eg.surface.bounds_xy, ([500.0, 100.0], [600.0, 200.0]));

        // Plane z = 10.0 + 0.04*(E-500) + 0.03*(N-100). At (E=550, N=150): z = 10 + 2 + 1.5 = 13.5.
        let z_mid = eg
            .surface
            .sample_elevation(550.0, 150.0)
            .ok_or_else(|| CivilError::InvalidTerrain("midpoint sample missed".to_owned()))?;
        assert!((z_mid - 13.5).abs() < 1e-10);

        let road = doc
            .alignment("MainRoad")
            .ok_or_else(|| CivilError::InvalidLandXml("missing MainRoad".to_owned()))?;
        assert!((road.sta_start_m - 1000.0).abs() < 1e-12);
        assert_eq!(road.alignment.elements().len(), 3);
        let expected_len = 100.0 + 50.0 * FRAC_PI_2 + 80.0;
        assert!((road.alignment.total_length_m() - expected_len).abs() < 1e-9);

        let (end_xy, end_az) = road.alignment.sample_at(road.alignment.total_length_m())?;
        assert!((end_xy[0] - 130.0).abs() < 1e-6);
        assert!((end_xy[1] - 150.0).abs() < 1e-6);
        assert!((end_az - FRAC_PI_2).abs() < 1e-6);
        Ok(())
    }

    #[test]
    fn parses_ccw_curve_without_explicit_center() -> Result<(), CivilError> {
        let xml = r#"
<LandXML version="1.2">
  <Alignments>
    <Alignment name="LeftTurn">
      <CoordGeom>
        <Line>
          <Start>0.0 0.0</Start>
          <End>50.0 0.0</End>
        </Line>
        <Curve rot="ccw" radius="40.0">
          <Start>50.0 0.0</Start>
          <End>90.0 -40.0</End>
        </Curve>
      </CoordGeom>
    </Alignment>
  </Alignments>
</LandXML>"#;
        let doc = parse_landxml(xml)?;
        let align = doc
            .alignment("LeftTurn")
            .ok_or_else(|| CivilError::InvalidLandXml("missing LeftTurn".to_owned()))?;
        let (end_xy, _) = align
            .alignment
            .sample_at(align.alignment.total_length_m())?;
        assert!((end_xy[0] - (-40.0)).abs() < 1e-6);
        assert!((end_xy[1] - 90.0).abs() < 1e-6);
        Ok(())
    }

    #[test]
    fn rejects_malformed_xml_and_missing_face_indices() {
        // Mismatched closing tag.
        let bad_xml = "<LandXML><Surfaces></Alignments></LandXML>";
        assert!(matches!(
            parse_landxml(bad_xml),
            Err(CivilError::InvalidLandXml(_))
        ));

        // Unclosed tag.
        let unclosed = "<LandXML><Surfaces><Surface name=\"S1\">";
        assert!(matches!(
            parse_landxml(unclosed),
            Err(CivilError::InvalidLandXml(_))
        ));

        // Wrong root tag.
        let wrong_root = "<NotLandXML/>";
        assert!(matches!(
            parse_landxml(wrong_root),
            Err(CivilError::InvalidLandXml(_))
        ));

        // Missing point ID referenced by face.
        let missing_face_id = r#"
<LandXML version="1.2">
  <Surfaces>
    <Surface name="Broken">
      <Definition>
        <Pnts>
          <P id="1">0 0 1</P>
          <P id="2">0 10 1</P>
          <P id="3">10 10 1</P>
        </Pnts>
        <Faces>
          <F>1 2 99</F>
        </Faces>
      </Definition>
    </Surface>
  </Surfaces>
</LandXML>"#;
        assert!(matches!(
            parse_landxml(missing_face_id),
            Err(CivilError::InvalidLandXml(_))
        ));
    }

    #[test]
    fn preserves_multiple_tins_and_rejects_duplicate_surface_names() -> Result<(), CivilError> {
        let multi_tin = r#"
<LandXML version="1.2">
  <Surfaces>
    <Surface name="ExistingGround">
      <Definition surfType="TIN">
        <Pnts>
          <P id="1">0 0 10</P>
          <P id="2">0 100 10</P>
          <P id="3">100 100 10</P>
        </Pnts>
        <Faces><F>1 2 3</F></Faces>
      </Definition>
    </Surface>
    <Surface name="ProposedGrade">
      <Definition surfType="TIN">
        <Pnts>
          <P id="1">0 0 25</P>
          <P id="2">0 100 25</P>
          <P id="3">100 100 25</P>
        </Pnts>
        <Faces><F>1 2 3</F></Faces>
      </Definition>
    </Surface>
  </Surfaces>
</LandXML>"#;
        let doc = parse_landxml(multi_tin)?;
        assert_eq!(doc.surfaces.len(), 2);
        let eg = doc
            .surface("ExistingGround")
            .ok_or_else(|| CivilError::InvalidLandXml("missing ExistingGround".to_owned()))?;
        let pg = doc
            .surface("ProposedGrade")
            .ok_or_else(|| CivilError::InvalidLandXml("missing ProposedGrade".to_owned()))?;
        assert_eq!(eg.surface.sample_elevation(50.0, 20.0), Some(10.0));
        assert_eq!(pg.surface.sample_elevation(50.0, 20.0), Some(25.0));

        // Duplicate surface name across <Surfaces> blocks must be rejected.
        let dup_surface = r#"
<LandXML version="1.2">
  <Surfaces>
    <Surface name="ExistingGround">
      <Definition><Pnts><P id="1">0 0 1</P><P id="2">0 10 1</P><P id="3">10 10 1</P></Pnts><Faces><F>1 2 3</F></Faces></Definition>
    </Surface>
    <Surface name="ExistingGround">
      <Definition><Pnts><P id="1">0 0 9</P><P id="2">0 10 9</P><P id="3">10 10 9</P></Pnts><Faces><F>1 2 3</F></Faces></Definition>
    </Surface>
  </Surfaces>
</LandXML>"#;
        let err = match parse_landxml(dup_surface) {
            Err(CivilError::InvalidLandXml(msg)) => msg,
            other => {
                return Err(CivilError::InvalidLandXml(format!(
                    "expected duplicate surface error, got {other:?}"
                )));
            }
        };
        assert!(err.contains("duplicate"));
        assert!(err.contains("ExistingGround"));
        Ok(())
    }

    #[test]
    fn reports_disconnected_segment_and_length_mismatch_diagnostics() -> Result<(), CivilError> {
        // Segment 0 ends at (E=0, N=100); segment 1 starts at (E=12.5, N=103.0).
        let disconnected_xml = r#"
<LandXML version="1.2">
  <Alignments>
    <Alignment name="AccessRoad">
      <CoordGeom>
        <Line length="100.0">
          <Start>0.0 0.0</Start>
          <End>100.0 0.0</End>
        </Line>
        <Line length="50.0">
          <Start>103.0 12.5</Start>
          <End>153.0 12.5</End>
        </Line>
      </CoordGeom>
    </Alignment>
  </Alignments>
</LandXML>"#;
        let disc_err = match parse_landxml(disconnected_xml) {
            Err(CivilError::InvalidLandXml(msg)) => msg,
            other => {
                return Err(CivilError::InvalidLandXml(format!(
                    "expected disconnected segment error, got {other:?}"
                )));
            }
        };
        assert!(disc_err.contains("AccessRoad"));
        assert!(disc_err.contains("segment 0"));
        assert!(disc_err.contains("segment 1"));
        assert!(disc_err.contains("[0.000000, 100.000000]"));
        assert!(disc_err.contains("[12.500000, 103.000000]"));

        // Direct continuity helper check.
        let elems = vec![
            crate::alignment::HorizontalElement::Tangent {
                start: [0.0, 0.0],
                azimuth_rad: 0.0,
                length_m: 100.0,
            },
            crate::alignment::HorizontalElement::Tangent {
                start: [12.5, 103.0],
                azimuth_rad: 0.0,
                length_m: 50.0,
            },
        ];
        let diags = super::inspect_alignment_continuity("AccessRoad", &elems)?;
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].prev_index, 0);
        assert_eq!(diags[0].next_index, 1);
        assert_eq!(diags[0].expected_end_xy, [0.0, 100.0]);
        assert_eq!(diags[0].actual_start_xy, [12.5, 103.0]);
        assert!((diags[0].gap_m - 12.5f64.hypot(3.0)).abs() < 1e-12);

        // Declared length mismatch check.
        let bad_len_xml = r#"
<LandXML version="1.2">
  <Alignments>
    <Alignment name="BypassLane">
      <CoordGeom>
        <Line length="100.0">
          <Start>0.0 0.0</Start>
          <End>100.0 0.0</End>
        </Line>
        <Line length="95.0">
          <Start>100.0 0.0</Start>
          <End>150.0 0.0</End>
        </Line>
      </CoordGeom>
    </Alignment>
  </Alignments>
</LandXML>"#;
        let len_err = match parse_landxml(bad_len_xml) {
            Err(CivilError::InvalidLandXml(msg)) => msg,
            other => {
                return Err(CivilError::InvalidLandXml(format!(
                    "expected length mismatch error, got {other:?}"
                )));
            }
        };
        assert!(len_err.contains("BypassLane"));
        assert!(len_err.contains("segment 1"));
        assert!(len_err.contains("95.000000"));
        assert!(len_err.contains("50.000000"));
        Ok(())
    }
}
