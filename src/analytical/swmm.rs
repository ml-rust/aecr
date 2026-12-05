//! EPA SWMM 5.x `.inp` stormwater drainage bidirectional exchange bridge.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use crate::analytical::error::AnalyticalError;

/// Runoff subcatchment entry (`[SUBCATCHMENTS]`) in SI units.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SwmmSubcatchment {
    /// Unique subcatchment identifier.
    pub name: String,
    /// Assigned rain gage identifier.
    pub rain_gage: String,
    /// Receiving drainage node or subcatchment identifier.
    pub outlet: String,
    /// Subcatchment area in hectares (`> 0`).
    pub area_ha: f64,
    /// Percent impervious area (`0.0..=100.0`).
    pub impervious_pct: f64,
    /// Characteristic overland flow width in meters (`> 0`).
    pub width_m: f64,
    /// Average surface slope in percent (`>= 0`).
    pub slope_pct: f64,
    /// Curb length in meters (`>= 0`).
    pub curb_length_m: f64,
}

/// Stormwater drainage junction/manhole (`[JUNCTIONS]`) in SI units.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SwmmJunction {
    /// Unique junction identifier.
    pub name: String,
    /// Invert elevation above datum in meters.
    pub invert_elev_m: f64,
    /// Maximum depth from invert to rim in meters (`>= 0`).
    pub max_depth_m: f64,
    /// Initial water depth above invert in meters (`>= 0`).
    pub init_depth_m: f64,
    /// Additional surcharge depth above rim in meters (`>= 0`).
    pub surcharge_depth_m: f64,
    /// Surface ponded area in `m^2` (`>= 0`).
    pub ponded_area_m2: f64,
}

/// Boundary condition type for a SWMM terminal outfall (`[OUTFALLS]`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum SwmmOutfallType {
    /// Free outfall controlled by minimum of critical and normal depth.
    Free,
    /// Normal flow depth boundary condition.
    Normal,
    /// Fixed tailwater stage elevation in meters.
    Fixed(f64),
}

/// Terminal stormwater outfall node (`[OUTFALLS]`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SwmmOutfall {
    /// Unique outfall identifier.
    pub name: String,
    /// Invert elevation above datum in meters.
    pub invert_elev_m: f64,
    /// Outfall hydraulic boundary condition.
    pub outfall_type: SwmmOutfallType,
    /// `true` when a flap gate prevents backflow (`YES` / `NO`).
    pub gated: bool,
}

/// Detention/retention storage node (`[STORAGE]`) using SWMM `FUNCTIONAL` area-depth curve
/// `Area(depth) = functional_a * depth^functional_b + functional_c`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SwmmStorage {
    /// Unique storage unit identifier.
    pub name: String,
    /// Invert elevation above datum in meters.
    pub invert_elev_m: f64,
    /// Maximum storage depth in meters (`> 0`).
    pub max_depth_m: f64,
    /// Initial water depth above invert in meters (`>= 0`).
    pub init_depth_m: f64,
    /// Functional curve coefficient `A`.
    pub functional_a: f64,
    /// Functional curve exponent `B`.
    pub functional_b: f64,
    /// Functional curve constant surface area `C` in `m^2`.
    pub functional_c: f64,
}

/// Conduit cross-section shape (`[XSECTIONS]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SwmmXSectionShape {
    /// Circular pipe (`geom1_m` = diameter).
    Circular,
    /// Closed rectangular box culvert (`geom1_m` = height, `geom2_m` = width).
    RectClosed,
    /// Open rectangular channel (`geom1_m` = depth, `geom2_m` = width).
    RectOpen,
    /// Trapezoidal open channel (`geom1_m` = depth, `geom2_m` = bottom width, `geom3_m`/`geom4_m` = side slopes).
    Trapezoidal,
}

impl SwmmXSectionShape {
    const fn as_swmm_str(self) -> &'static str {
        match self {
            Self::Circular => "CIRCULAR",
            Self::RectClosed => "RECT_CLOSED",
            Self::RectOpen => "RECT_OPEN",
            Self::Trapezoidal => "TRAPEZOIDAL",
        }
    }

    fn from_swmm_str(token: &str) -> Option<Self> {
        match token.to_ascii_uppercase().as_str() {
            "CIRCULAR" => Some(Self::Circular),
            "RECT_CLOSED" => Some(Self::RectClosed),
            "RECT_OPEN" => Some(Self::RectOpen),
            "TRAPEZOIDAL" => Some(Self::Trapezoidal),
            _ => None,
        }
    }
}

/// Stormwater drainage conduit (`[CONDUITS]` + `[XSECTIONS]`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SwmmConduit {
    /// Unique conduit identifier.
    pub name: String,
    /// Upstream drainage node identifier.
    pub from_node: String,
    /// Downstream drainage node identifier.
    pub to_node: String,
    /// Conduit length in meters (`> 0`).
    pub length_m: f64,
    /// Manning's roughness coefficient `n` (`> 0`).
    pub roughness: f64,
    /// Inlet offset above upstream node invert in meters.
    pub inlet_offset_m: f64,
    /// Outlet offset above downstream node invert in meters.
    pub outlet_offset_m: f64,
    /// Cross-section shape.
    pub shape: SwmmXSectionShape,
    /// Primary cross-section dimension in meters (`> 0`: diameter or max depth).
    pub geom1_m: f64,
    /// Secondary cross-section dimension in meters (width or bottom width).
    pub geom2_m: f64,
    /// Tertiary cross-section dimension (left side slope).
    pub geom3_m: f64,
    /// Quaternary cross-section dimension (right side slope).
    pub geom4_m: f64,
    /// Number of identical parallel barrels (`>= 1`).
    pub barrels: u32,
}

/// Complete EPA SWMM 5.x stormwater drainage model in SI (`CMS`) units.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SwmmModel {
    /// Project title (`[TITLE]`).
    pub title: String,
    /// Runoff subcatchments (`[SUBCATCHMENTS]`).
    pub subcatchments: Vec<SwmmSubcatchment>,
    /// Drainage junctions (`[JUNCTIONS]`).
    pub junctions: Vec<SwmmJunction>,
    /// Terminal outfalls (`[OUTFALLS]`).
    pub outfalls: Vec<SwmmOutfall>,
    /// Detention/retention storage units (`[STORAGE]`).
    pub storage_units: Vec<SwmmStorage>,
    /// Drainage conduits (`[CONDUITS]` and `[XSECTIONS]`).
    pub conduits: Vec<SwmmConduit>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SwmmSection {
    None,
    Title,
    Subcatchments,
    Junctions,
    Outfalls,
    Storage,
    Conduits,
    XSections,
    Other,
}

/// Exports a [`SwmmModel`] to a valid EPA SWMM 5.x `.inp` text file in SI (`CMS`) units.
pub fn export_swmm_inp(model: &SwmmModel) -> Result<String, AnalyticalError> {
    validate_swmm_model(model)?;

    let mut out = String::new();
    let _ = writeln!(out, "[TITLE]");
    if model.title.trim().is_empty() {
        let _ = writeln!(out, "aecr EPA SWMM 5.x export");
    } else {
        let _ = writeln!(out, "{}", model.title.trim());
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "[OPTIONS]");
    let _ = writeln!(out, "FLOW_UNITS           CMS");
    let _ = writeln!(out, "INFILTRATION         HORTON");
    let _ = writeln!(out, "FLOW_ROUTING         DYNWAVE");
    let _ = writeln!(out, "LINK_OFFSETS         DEPTH");
    let _ = writeln!(out);

    let _ = writeln!(out, "[SUBCATCHMENTS]");
    let _ = writeln!(
        out,
        ";;Name           Rain Gage        Outlet           Area     %Imperv  Width    %Slope   CurbLen"
    );
    for sc in &model.subcatchments {
        let _ = writeln!(
            out,
            "{}\t{}\t{}\t{:.6}\t{:.6}\t{:.6}\t{:.6}\t{:.6}",
            sc.name,
            sc.rain_gage,
            sc.outlet,
            sc.area_ha,
            sc.impervious_pct,
            sc.width_m,
            sc.slope_pct,
            sc.curb_length_m
        );
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "[JUNCTIONS]");
    let _ = writeln!(
        out,
        ";;Name           Elevation  MaxDepth   InitDepth  SurDepth   Aponded"
    );
    for j in &model.junctions {
        let _ = writeln!(
            out,
            "{}\t{:.6}\t{:.6}\t{:.6}\t{:.6}\t{:.6}",
            j.name,
            j.invert_elev_m,
            j.max_depth_m,
            j.init_depth_m,
            j.surcharge_depth_m,
            j.ponded_area_m2
        );
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "[OUTFALLS]");
    let _ = writeln!(
        out,
        ";;Name           Elevation  Type       Stage Data       Gated"
    );
    for o in &model.outfalls {
        let gated = if o.gated { "YES" } else { "NO" };
        match o.outfall_type {
            SwmmOutfallType::Free => {
                let _ = writeln!(out, "{}\t{:.6}\tFREE\t{gated}", o.name, o.invert_elev_m);
            }
            SwmmOutfallType::Normal => {
                let _ = writeln!(out, "{}\t{:.6}\tNORMAL\t{gated}", o.name, o.invert_elev_m);
            }
            SwmmOutfallType::Fixed(stage) => {
                let _ = writeln!(
                    out,
                    "{}\t{:.6}\tFIXED\t{:.6}\t{gated}",
                    o.name, o.invert_elev_m, stage
                );
            }
        }
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "[STORAGE]");
    let _ = writeln!(
        out,
        ";;Name           Elev.    MaxDepth   InitDepth  Shape      Curve Name/Params"
    );
    for st in &model.storage_units {
        let _ = writeln!(
            out,
            "{}\t{:.6}\t{:.6}\t{:.6}\tFUNCTIONAL\t{:.6}\t{:.6}\t{:.6}",
            st.name,
            st.invert_elev_m,
            st.max_depth_m,
            st.init_depth_m,
            st.functional_a,
            st.functional_b,
            st.functional_c
        );
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "[CONDUITS]");
    let _ = writeln!(
        out,
        ";;Name           From Node        To Node          Length     Roughness  InOffset   OutOffset  InitFlow   MaxFlow"
    );
    for c in &model.conduits {
        let _ = writeln!(
            out,
            "{}\t{}\t{}\t{:.6}\t{:.6}\t{:.6}\t{:.6}\t0\t0",
            c.name,
            c.from_node,
            c.to_node,
            c.length_m,
            c.roughness,
            c.inlet_offset_m,
            c.outlet_offset_m
        );
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "[XSECTIONS]");
    let _ = writeln!(
        out,
        ";;Link           Shape        Geom1            Geom2      Geom3      Geom4      Barrels"
    );
    for c in &model.conduits {
        let _ = writeln!(
            out,
            "{}\t{}\t{:.6}\t{:.6}\t{:.6}\t{:.6}\t{}",
            c.name,
            c.shape.as_swmm_str(),
            c.geom1_m,
            c.geom2_m,
            c.geom3_m,
            c.geom4_m,
            c.barrels
        );
    }

    Ok(out)
}

/// Parses an EPA SWMM 5.x `.inp` text file into a deterministic [`SwmmModel`].
pub fn import_swmm_inp(inp: &str) -> Result<SwmmModel, AnalyticalError> {
    let mut section = SwmmSection::None;
    let mut title_lines: Vec<String> = Vec::new();
    let mut subcatchments = Vec::new();
    let mut junctions = Vec::new();
    let mut outfalls = Vec::new();
    let mut storage_units = Vec::new();
    let mut conduits = Vec::new();
    let mut xsections: BTreeMap<String, (SwmmXSectionShape, f64, f64, f64, f64, u32)> =
        BTreeMap::new();

    for (idx, raw_line) in inp.lines().enumerate() {
        let line_no = idx + 1;
        let stripped = strip_swmm_comment(raw_line).trim();
        if stripped.is_empty() {
            continue;
        }
        if let Some(inner) = stripped.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            let tag = inner.trim().to_ascii_uppercase();
            section = match tag.as_str() {
                "TITLE" => SwmmSection::Title,
                "SUBCATCHMENTS" => SwmmSection::Subcatchments,
                "JUNCTIONS" => SwmmSection::Junctions,
                "OUTFALLS" => SwmmSection::Outfalls,
                "STORAGE" => SwmmSection::Storage,
                "CONDUITS" => SwmmSection::Conduits,
                "XSECTIONS" => SwmmSection::XSections,
                _ => SwmmSection::Other,
            };
            continue;
        }

        if section == SwmmSection::Title {
            title_lines.push(stripped.to_owned());
            continue;
        }

        let tokens: Vec<&str> = stripped.split_whitespace().collect();
        if tokens.is_empty() {
            continue;
        }

        match section {
            SwmmSection::Subcatchments => {
                let [
                    name,
                    rain_gage,
                    outlet,
                    area_tok,
                    imp_tok,
                    width_tok,
                    slope_tok,
                    rest @ ..,
                ] = tokens.as_slice()
                else {
                    return Err(swmm_parse_err(
                        line_no,
                        "subcatchment row requires Name, RainGage, Outlet, Area, %Imperv, Width, %Slope",
                    ));
                };
                let curb_length_m = opt_f64(rest, 0, line_no, "curb length")?;
                subcatchments.push(SwmmSubcatchment {
                    name: (*name).to_owned(),
                    rain_gage: (*rain_gage).to_owned(),
                    outlet: (*outlet).to_owned(),
                    area_ha: parse_swmm_f64(area_tok, line_no, "subcatchment area")?,
                    impervious_pct: parse_swmm_f64(imp_tok, line_no, "impervious percent")?,
                    width_m: parse_swmm_f64(width_tok, line_no, "subcatchment width")?,
                    slope_pct: parse_swmm_f64(slope_tok, line_no, "subcatchment slope")?,
                    curb_length_m,
                });
            }
            SwmmSection::Junctions => {
                let [name, elev_tok, rest @ ..] = tokens.as_slice() else {
                    return Err(swmm_parse_err(
                        line_no,
                        "junction row requires at least Name and Elevation",
                    ));
                };
                junctions.push(SwmmJunction {
                    name: (*name).to_owned(),
                    invert_elev_m: parse_swmm_f64(elev_tok, line_no, "junction invert")?,
                    max_depth_m: opt_f64(rest, 0, line_no, "max depth")?,
                    init_depth_m: opt_f64(rest, 1, line_no, "init depth")?,
                    surcharge_depth_m: opt_f64(rest, 2, line_no, "surcharge depth")?,
                    ponded_area_m2: opt_f64(rest, 3, line_no, "ponded area")?,
                });
            }
            SwmmSection::Outfalls => {
                let [name, elev_tok, kind_tok, rest @ ..] = tokens.as_slice() else {
                    return Err(swmm_parse_err(
                        line_no,
                        "outfall row requires Name, Elevation, and Type",
                    ));
                };
                let invert_elev_m = parse_swmm_f64(elev_tok, line_no, "outfall invert")?;
                let (outfall_type, gated_tok) = match kind_tok.to_ascii_uppercase().as_str() {
                    "FREE" => (SwmmOutfallType::Free, rest.first()),
                    "NORMAL" => (SwmmOutfallType::Normal, rest.first()),
                    "FIXED" => {
                        let [stage_tok, rest_after @ ..] = rest else {
                            return Err(swmm_parse_err(
                                line_no,
                                "FIXED outfall requires stage elevation",
                            ));
                        };
                        let stage = parse_swmm_f64(stage_tok, line_no, "fixed outfall stage")?;
                        (SwmmOutfallType::Fixed(stage), rest_after.first())
                    }
                    other => {
                        return Err(swmm_parse_err(
                            line_no,
                            &format!("unsupported outfall type '{other}'"),
                        ));
                    }
                };
                let gated = gated_tok.is_some_and(|tok| tok.eq_ignore_ascii_case("YES"));
                outfalls.push(SwmmOutfall {
                    name: (*name).to_owned(),
                    invert_elev_m,
                    outfall_type,
                    gated,
                });
            }
            SwmmSection::Storage => {
                let [
                    name,
                    elev_tok,
                    max_tok,
                    init_tok,
                    shape_tok,
                    a_tok,
                    b_tok,
                    c_tok,
                    ..,
                ] = tokens.as_slice()
                else {
                    return Err(swmm_parse_err(
                        line_no,
                        "storage row requires Name, Elev, MaxDepth, InitDepth, FUNCTIONAL, A, B, C",
                    ));
                };
                if !shape_tok.eq_ignore_ascii_case("FUNCTIONAL") {
                    return Err(swmm_parse_err(
                        line_no,
                        &format!("unsupported storage curve shape '{shape_tok}'"),
                    ));
                }
                storage_units.push(SwmmStorage {
                    name: (*name).to_owned(),
                    invert_elev_m: parse_swmm_f64(elev_tok, line_no, "storage invert")?,
                    max_depth_m: parse_swmm_f64(max_tok, line_no, "storage max depth")?,
                    init_depth_m: parse_swmm_f64(init_tok, line_no, "storage init depth")?,
                    functional_a: parse_swmm_f64(a_tok, line_no, "storage functional A")?,
                    functional_b: parse_swmm_f64(b_tok, line_no, "storage functional B")?,
                    functional_c: parse_swmm_f64(c_tok, line_no, "storage functional C")?,
                });
            }
            SwmmSection::Conduits => {
                let [name, from_tok, to_tok, len_tok, rough_tok, rest @ ..] = tokens.as_slice()
                else {
                    return Err(swmm_parse_err(
                        line_no,
                        "conduit row requires Name, FromNode, ToNode, Length, and Roughness",
                    ));
                };
                conduits.push(SwmmConduit {
                    name: (*name).to_owned(),
                    from_node: (*from_tok).to_owned(),
                    to_node: (*to_tok).to_owned(),
                    length_m: parse_swmm_f64(len_tok, line_no, "conduit length")?,
                    roughness: parse_swmm_f64(rough_tok, line_no, "conduit roughness")?,
                    inlet_offset_m: opt_f64(rest, 0, line_no, "inlet offset")?,
                    outlet_offset_m: opt_f64(rest, 1, line_no, "outlet offset")?,
                    shape: SwmmXSectionShape::Circular,
                    geom1_m: 1.0,
                    geom2_m: 0.0,
                    geom3_m: 0.0,
                    geom4_m: 0.0,
                    barrels: 1,
                });
            }
            SwmmSection::XSections => {
                let [link_tok, shape_tok, g1_tok, rest @ ..] = tokens.as_slice() else {
                    return Err(swmm_parse_err(
                        line_no,
                        "xsection row requires Link, Shape, and Geom1",
                    ));
                };
                let shape = SwmmXSectionShape::from_swmm_str(shape_tok).ok_or_else(|| {
                    swmm_parse_err(
                        line_no,
                        &format!("unsupported xsection shape '{shape_tok}'"),
                    )
                })?;
                let geom1 = parse_swmm_f64(g1_tok, line_no, "xsection geom1")?;
                let geom2 = opt_f64(rest, 0, line_no, "xsection geom2")?;
                let geom3 = opt_f64(rest, 1, line_no, "xsection geom3")?;
                let geom4 = opt_f64(rest, 2, line_no, "xsection geom4")?;
                let barrels = if let Some(tok) = rest.get(3) {
                    tok.parse::<u32>().map_err(|err| {
                        swmm_parse_err(line_no, &format!("invalid barrels '{tok}': {err}"))
                    })?
                } else {
                    1
                };
                xsections.insert(
                    (*link_tok).to_owned(),
                    (shape, geom1, geom2, geom3, geom4, barrels),
                );
            }
            SwmmSection::None | SwmmSection::Title | SwmmSection::Other => {}
        }
    }

    for conduit in &mut conduits {
        if let Some(&(shape, g1, g2, g3, g4, barrels)) = xsections.get(&conduit.name) {
            conduit.shape = shape;
            conduit.geom1_m = g1;
            conduit.geom2_m = g2;
            conduit.geom3_m = g3;
            conduit.geom4_m = g4;
            conduit.barrels = barrels;
        }
    }

    let model = SwmmModel {
        title: title_lines.join("\n"),
        subcatchments,
        junctions,
        outfalls,
        storage_units,
        conduits,
    };
    validate_swmm_model(&model)?;
    Ok(model)
}

fn validate_swmm_model(model: &SwmmModel) -> Result<(), AnalyticalError> {
    for sc in &model.subcatchments {
        if !(sc.area_ha.is_finite() && sc.area_ha > 0.0) {
            return Err(AnalyticalError::InvalidModel(format!(
                "SWMM subcatchment '{}' area_ha must be positive",
                sc.name
            )));
        }
        if !(sc.width_m.is_finite() && sc.width_m > 0.0) {
            return Err(AnalyticalError::InvalidModel(format!(
                "SWMM subcatchment '{}' width_m must be positive",
                sc.name
            )));
        }
    }
    for c in &model.conduits {
        if !(c.length_m.is_finite() && c.length_m > 0.0) {
            return Err(AnalyticalError::InvalidModel(format!(
                "SWMM conduit '{}' length_m must be positive",
                c.name
            )));
        }
        if !(c.roughness.is_finite() && c.roughness > 0.0) {
            return Err(AnalyticalError::InvalidModel(format!(
                "SWMM conduit '{}' roughness must be positive",
                c.name
            )));
        }
        if !(c.geom1_m.is_finite() && c.geom1_m > 0.0) {
            return Err(AnalyticalError::InvalidModel(format!(
                "SWMM conduit '{}' geom1_m must be positive",
                c.name
            )));
        }
        if c.barrels == 0 {
            return Err(AnalyticalError::InvalidModel(format!(
                "SWMM conduit '{}' barrels must be >= 1",
                c.name
            )));
        }
    }
    Ok(())
}

fn strip_swmm_comment(line: &str) -> &str {
    line.split(';').next().unwrap_or("")
}

fn opt_f64(
    tokens: &[&str],
    index: usize,
    line: usize,
    label: &str,
) -> Result<f64, AnalyticalError> {
    match tokens.get(index) {
        Some(tok) => parse_swmm_f64(tok, line, label),
        None => Ok(0.0),
    }
}

fn parse_swmm_f64(token: &str, line: usize, label: &str) -> Result<f64, AnalyticalError> {
    let val = token
        .parse::<f64>()
        .map_err(|err| swmm_parse_err(line, &format!("invalid {label} '{token}': {err}")))?;
    if !val.is_finite() {
        return Err(swmm_parse_err(
            line,
            &format!("non-finite {label} '{token}'"),
        ));
    }
    Ok(val)
}

fn swmm_parse_err(line: usize, message: &str) -> AnalyticalError {
    AnalyticalError::ParseError {
        format: "SWMM".to_owned(),
        line,
        message: message.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        SwmmConduit, SwmmJunction, SwmmModel, SwmmOutfall, SwmmOutfallType, SwmmStorage,
        SwmmSubcatchment, SwmmXSectionShape, export_swmm_inp, import_swmm_inp,
    };
    use crate::analytical::error::AnalyticalError;

    #[test]
    fn swmm_subcatchment_junction_storage_outfall_conduit_roundtrip() -> Result<(), AnalyticalError>
    {
        let model = SwmmModel {
            title: "Urban Detention Basin Verification".to_owned(),
            subcatchments: vec![SwmmSubcatchment {
                name: "S1".to_owned(),
                rain_gage: "RG1".to_owned(),
                outlet: "J1".to_owned(),
                area_ha: 2.5,
                impervious_pct: 65.0,
                width_m: 120.0,
                slope_pct: 1.5,
                curb_length_m: 0.0,
            }],
            junctions: vec![SwmmJunction {
                name: "J1".to_owned(),
                invert_elev_m: 10.0,
                max_depth_m: 3.0,
                init_depth_m: 0.0,
                surcharge_depth_m: 0.5,
                ponded_area_m2: 25.0,
            }],
            outfalls: vec![SwmmOutfall {
                name: "OUT1".to_owned(),
                invert_elev_m: 7.5,
                outfall_type: SwmmOutfallType::Fixed(8.0),
                gated: true,
            }],
            storage_units: vec![SwmmStorage {
                name: "DET1".to_owned(),
                invert_elev_m: 8.5,
                max_depth_m: 2.5,
                init_depth_m: 0.2,
                functional_a: 100.0,
                functional_b: 1.0,
                functional_c: 250.0,
            }],
            conduits: vec![
                SwmmConduit {
                    name: "C1".to_owned(),
                    from_node: "J1".to_owned(),
                    to_node: "DET1".to_owned(),
                    length_m: 85.0,
                    roughness: 0.013,
                    inlet_offset_m: 0.0,
                    outlet_offset_m: 0.1,
                    shape: SwmmXSectionShape::Circular,
                    geom1_m: 0.60,
                    geom2_m: 0.0,
                    geom3_m: 0.0,
                    geom4_m: 0.0,
                    barrels: 1,
                },
                SwmmConduit {
                    name: "C2".to_owned(),
                    from_node: "DET1".to_owned(),
                    to_node: "OUT1".to_owned(),
                    length_m: 60.0,
                    roughness: 0.015,
                    inlet_offset_m: 0.0,
                    outlet_offset_m: 0.0,
                    shape: SwmmXSectionShape::RectClosed,
                    geom1_m: 1.2,
                    geom2_m: 1.8,
                    geom3_m: 0.0,
                    geom4_m: 0.0,
                    barrels: 2,
                },
            ],
        };

        let inp = export_swmm_inp(&model)?;
        assert!(inp.contains("[TITLE]"));
        assert!(inp.contains("[OPTIONS]"));
        assert!(inp.contains("[SUBCATCHMENTS]"));
        assert!(inp.contains("[JUNCTIONS]"));
        assert!(inp.contains("[OUTFALLS]"));
        assert!(inp.contains("[STORAGE]"));
        assert!(inp.contains("[CONDUITS]"));
        assert!(inp.contains("[XSECTIONS]"));

        let parsed = import_swmm_inp(&inp)?;
        assert_eq!(parsed, model);
        Ok(())
    }

    #[test]
    fn swmm_import_rejects_malformed_conduit_row() {
        let bad = "[CONDUITS]\nC1 J1 OUT1\n";
        let err = import_swmm_inp(bad);
        assert!(matches!(
            err,
            Err(AnalyticalError::ParseError { line: 2, .. })
        ));
    }
}
