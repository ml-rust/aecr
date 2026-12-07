//! Pure-Rust LandXML 1.2 importer for TIN terrain surfaces and horizontal alignments.
//!
//! Parses `<Surfaces>` (`<Pnts>` + `<Faces>`) into [`TinSurface`] meshes, mapping LandXML
//! `Northing Easting Elevation` (`N E Z`) point coordinates into world `[east, north, elev]`
//! (`[x, y, z]`) order, and parses `<Alignments>` (`<CoordGeom>` `<Line>` / `<Curve>`) into
//! validated `C1`-continuous [`HorizontalAlignment`] chains.

use std::collections::HashMap;
use std::f64::consts::TAU;

use serde::{Deserialize, Serialize};

use crate::alignment::{HorizontalAlignment, HorizontalElement, TurnSign};
use crate::error::CivilError;
use crate::tin::TinSurface;

const MAX_XML_DEPTH: usize = 256;
const GEOM_LEN_EPS: f64 = 1e-9;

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
    let root = parse_xml_document(xml)?;
    if local_name(&root.name) != "LandXML" {
        return Err(CivilError::InvalidLandXml(format!(
            "expected root <LandXML> element, found <{}>",
            root.name
        )));
    }

    let mut surfaces = Vec::new();
    let mut alignments = Vec::new();

    for child in &root.children {
        match local_name(&child.name) {
            "Surfaces" => {
                for surf_node in child.children_named("Surface") {
                    surfaces.push(parse_surface_node(surf_node)?);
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
    for seg in &coord_geom.children {
        match local_name(&seg.name) {
            "Line" => elements.push(parse_line_segment(seg, &name)?),
            "Curve" => elements.push(parse_curve_segment(seg, &name)?),
            other => {
                return Err(CivilError::InvalidLandXml(format!(
                    "alignment '{name}' contains unsupported <CoordGeom> element <{other}>"
                )));
            }
        }
    }

    if elements.is_empty() {
        return Err(CivilError::InvalidLandXml(format!(
            "alignment '{name}' <CoordGeom> contains no segments"
        )));
    }

    let alignment = HorizontalAlignment::new(elements)?;
    Ok(LandXmlAlignment {
        name,
        sta_start_m,
        alignment,
    })
}

fn parse_line_segment(node: &XmlNode, align_name: &str) -> Result<HorizontalElement, CivilError> {
    let start_node = node.first_child_named("Start").ok_or_else(|| {
        CivilError::InvalidLandXml(format!(
            "alignment '{align_name}' <Line> is missing <Start> element"
        ))
    })?;
    let end_node = node.first_child_named("End").ok_or_else(|| {
        CivilError::InvalidLandXml(format!(
            "alignment '{align_name}' <Line> is missing <End> element"
        ))
    })?;

    let start = parse_ne_pair(&start_node.text, align_name, "Line/Start")?;
    let end = parse_ne_pair(&end_node.text, align_name, "Line/End")?;

    let de = end[0] - start[0];
    let dn = end[1] - start[1];
    let length_m = de.hypot(dn);
    if !length_m.is_finite() || length_m <= GEOM_LEN_EPS {
        return Err(CivilError::InvalidLandXml(format!(
            "alignment '{align_name}' <Line> has zero length"
        )));
    }

    if let Some(attr_len) = node.attr("length") {
        let declared =
            parse_finite_f64(attr_len, &format!("alignment '{align_name}' Line length"))?;
        if declared <= 0.0 {
            return Err(CivilError::InvalidLandXml(format!(
                "alignment '{align_name}' <Line> length attribute must be positive (got {declared})"
            )));
        }
    }

    let azimuth_rad = de.atan2(dn).rem_euclid(TAU);
    Ok(HorizontalElement::Tangent {
        start,
        azimuth_rad,
        length_m,
    })
}

fn parse_curve_segment(node: &XmlNode, align_name: &str) -> Result<HorizontalElement, CivilError> {
    let rot_raw = node.attr("rot").ok_or_else(|| {
        CivilError::InvalidLandXml(format!(
            "alignment '{align_name}' <Curve> is missing 'rot' attribute ('cw' or 'ccw')"
        ))
    })?;
    let turn = match rot_raw.trim().to_ascii_lowercase().as_str() {
        "cw" => TurnSign::Right,
        "ccw" => TurnSign::Left,
        other => {
            return Err(CivilError::InvalidLandXml(format!(
                "alignment '{align_name}' <Curve> has invalid rot '{other}' (expected 'cw' or 'ccw')"
            )));
        }
    };

    let start_node = node.first_child_named("Start").ok_or_else(|| {
        CivilError::InvalidLandXml(format!(
            "alignment '{align_name}' <Curve> is missing <Start> element"
        ))
    })?;
    let end_node = node.first_child_named("End").ok_or_else(|| {
        CivilError::InvalidLandXml(format!(
            "alignment '{align_name}' <Curve> is missing <End> element"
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
    let computed_length = if sweep <= 1e-12 {
        attr_length.ok_or_else(|| {
            CivilError::InvalidLandXml(format!(
                "alignment '{align_name}' <Curve> has zero angular sweep and no length attribute"
            ))
        })?
    } else {
        radius_m * sweep
    };
    let length_m = attr_length.unwrap_or(computed_length);

    Ok(HorizontalElement::CircularArc {
        start,
        azimuth_rad,
        radius_m,
        length_m,
        turn,
    })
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

fn local_name(tag: &str) -> &str {
    match tag.rsplit_once(':') {
        Some((_, local)) => local,
        None => tag,
    }
}

// ---------------------------------------------------------------------------
// Minimal pure-Rust strict XML DOM parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct XmlNode {
    name: String,
    attrs: Vec<(String, String)>,
    children: Vec<XmlNode>,
    text: String,
}

impl XmlNode {
    fn attr(&self, key: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| local_name(k) == key)
            .map(|(_, v)| v.as_str())
    }

    fn first_child_named(&self, name: &str) -> Option<&XmlNode> {
        self.children.iter().find(|c| local_name(&c.name) == name)
    }

    fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a XmlNode> {
        self.children
            .iter()
            .filter(move |c| local_name(&c.name) == name)
    }
}

struct XmlParser<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> XmlParser<'a> {
    fn new(src: &'a str) -> Self {
        let trimmed = src.strip_prefix('\u{feff}').unwrap_or(src);
        Self {
            src: trimmed,
            pos: 0,
        }
    }

    fn remaining(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.src.len()
    }

    fn skip_whitespace(&mut self) {
        while let Some(ch) = self.remaining().chars().next() {
            if ch.is_ascii_whitespace() {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
    }

    fn starts_with(&self, pat: &str) -> bool {
        self.remaining().starts_with(pat)
    }

    fn skip_prolog_misc(&mut self) -> Result<(), CivilError> {
        loop {
            self.skip_whitespace();
            if self.starts_with("<!--") {
                self.consume_until("-->", "unterminated XML comment")?;
            } else if self.starts_with("<?") {
                self.consume_until("?>", "unterminated XML processing instruction")?;
            } else if self.starts_with("<!DOCTYPE") {
                self.consume_until(">", "unterminated DOCTYPE declaration")?;
            } else {
                break;
            }
        }
        Ok(())
    }

    fn consume_until(&mut self, delim: &str, err_msg: &str) -> Result<&'a str, CivilError> {
        let rem = self.remaining();
        let found = rem
            .find(delim)
            .ok_or_else(|| CivilError::InvalidLandXml(err_msg.to_owned()))?;
        let slice = &rem[..found];
        self.pos += found + delim.len();
        Ok(slice)
    }

    fn parse_name(&mut self) -> Result<&'a str, CivilError> {
        let start = self.pos;
        for (offset, ch) in self.remaining().char_indices() {
            let valid = if offset == 0 {
                ch.is_ascii_alphabetic() || ch == '_' || ch == ':'
            } else {
                ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | ':')
            };
            if !valid {
                break;
            }
            self.pos = start + offset + ch.len_utf8();
        }
        if self.pos == start {
            return Err(CivilError::InvalidLandXml(format!(
                "expected XML identifier at byte offset {}",
                self.pos
            )));
        }
        Ok(&self.src[start..self.pos])
    }

    fn parse_attr_value(&mut self) -> Result<String, CivilError> {
        let quote = self
            .remaining()
            .chars()
            .next()
            .filter(|&c| c == '"' || c == '\'')
            .ok_or_else(|| {
                CivilError::InvalidLandXml(format!(
                    "expected quoted attribute value at byte offset {}",
                    self.pos
                ))
            })?;
        self.pos += quote.len_utf8();
        let start = self.pos;
        let rem = self.remaining();
        let end_rel = rem.find(quote).ok_or_else(|| {
            CivilError::InvalidLandXml(format!(
                "unterminated attribute value starting at byte offset {start}"
            ))
        })?;
        let raw = &rem[..end_rel];
        self.pos += end_rel + quote.len_utf8();
        unescape_xml(raw)
    }

    fn parse_element(&mut self, depth: usize) -> Result<XmlNode, CivilError> {
        if depth > MAX_XML_DEPTH {
            return Err(CivilError::InvalidLandXml(
                "XML nesting exceeds maximum allowed depth".to_owned(),
            ));
        }
        if !self.starts_with("<") {
            return Err(CivilError::InvalidLandXml(format!(
                "expected '<' at byte offset {}",
                self.pos
            )));
        }
        self.pos += 1;
        let name = self.parse_name()?.to_owned();
        let mut attrs = Vec::new();

        loop {
            self.skip_whitespace();
            if self.starts_with("/>") {
                self.pos += 2;
                return Ok(XmlNode {
                    name,
                    attrs,
                    children: Vec::new(),
                    text: String::new(),
                });
            }
            if self.starts_with(">") {
                self.pos += 1;
                break;
            }
            if self.is_eof() {
                return Err(CivilError::InvalidLandXml(format!(
                    "unterminated opening tag <{name}>"
                )));
            }
            let attr_name = self.parse_name()?.to_owned();
            self.skip_whitespace();
            if !self.starts_with("=") {
                return Err(CivilError::InvalidLandXml(format!(
                    "expected '=' after attribute '{attr_name}' in <{name}>"
                )));
            }
            self.pos += 1;
            self.skip_whitespace();
            let attr_val = self.parse_attr_value()?;
            attrs.push((attr_name, attr_val));
        }

        let mut children = Vec::new();
        let mut text = String::new();

        loop {
            if self.is_eof() {
                return Err(CivilError::InvalidLandXml(format!(
                    "unexpected EOF before closing tag </{name}>"
                )));
            }
            if self.starts_with("</") {
                self.pos += 2;
                let close_name = self.parse_name()?;
                self.skip_whitespace();
                if !self.starts_with(">") {
                    return Err(CivilError::InvalidLandXml(format!(
                        "expected '>' in closing tag </{close_name}>"
                    )));
                }
                self.pos += 1;
                if close_name != name {
                    return Err(CivilError::InvalidLandXml(format!(
                        "mismatched closing tag </{close_name}> for opening tag <{name}>"
                    )));
                }
                break;
            } else if self.starts_with("<!--") {
                self.consume_until("-->", "unterminated XML comment")?;
            } else if self.starts_with("<![CDATA[") {
                self.pos += "<![CDATA[".len();
                let cdata = self.consume_until("]]>", "unterminated CDATA section")?;
                text.push_str(cdata);
            } else if self.starts_with("<?") {
                self.consume_until("?>", "unterminated XML processing instruction")?;
            } else if self.starts_with("<") {
                children.push(self.parse_element(depth + 1)?);
            } else {
                let rem = self.remaining();
                let next_lt = rem.find('<').unwrap_or(rem.len());
                let raw_chunk = &rem[..next_lt];
                self.pos += next_lt;
                text.push_str(&unescape_xml(raw_chunk)?);
            }
        }

        Ok(XmlNode {
            name,
            attrs,
            children,
            text,
        })
    }
}

fn parse_xml_document(xml: &str) -> Result<XmlNode, CivilError> {
    let mut parser = XmlParser::new(xml);
    parser.skip_prolog_misc()?;
    if parser.is_eof() {
        return Err(CivilError::InvalidLandXml(
            "empty LandXML document".to_owned(),
        ));
    }
    let root = parser.parse_element(0)?;
    parser.skip_prolog_misc()?;
    if !parser.is_eof() {
        return Err(CivilError::InvalidLandXml(format!(
            "unexpected trailing content after </{}> at byte offset {}",
            root.name, parser.pos
        )));
    }
    Ok(root)
}

fn unescape_xml(raw: &str) -> Result<String, CivilError> {
    if !raw.contains('&') {
        return Ok(raw.to_owned());
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp_idx) = rest.find('&') {
        out.push_str(&rest[..amp_idx]);
        let after = &rest[amp_idx + 1..];
        let semi_idx = after.find(';').ok_or_else(|| {
            CivilError::InvalidLandXml(format!("unterminated XML entity in '{raw}'"))
        })?;
        let entity = &after[..semi_idx];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            num if num.starts_with('#') => {
                let code = if let Some(hex) =
                    num.strip_prefix("#x").or_else(|| num.strip_prefix("#X"))
                {
                    u32::from_str_radix(hex, 16).map_err(|_| {
                        CivilError::InvalidLandXml(format!("invalid hex XML entity '&{entity};'"))
                    })?
                } else {
                    num[1..].parse::<u32>().map_err(|_| {
                        CivilError::InvalidLandXml(format!(
                            "invalid decimal XML entity '&{entity};'"
                        ))
                    })?
                };
                let ch = char::from_u32(code).ok_or_else(|| {
                    CivilError::InvalidLandXml(format!(
                        "invalid Unicode scalar value in XML entity '&{entity};'"
                    ))
                })?;
                out.push(ch);
            }
            other => {
                return Err(CivilError::InvalidLandXml(format!(
                    "unknown XML entity '&{other};'"
                )));
            }
        }
        rest = &after[semi_idx + 1..];
    }
    out.push_str(rest);
    Ok(out)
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
}
