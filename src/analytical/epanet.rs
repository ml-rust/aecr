//! EPANET 2.2 `.inp` pressurized pipe network bidirectional exchange bridge over `aecr-pig`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use aecr_pig::physics::{
    FrictionFormulaDto, MepPipeLinkKindDto, MepPipeNodeKindDto, PigPhysicsSpec, PumpCurveDto,
    parse_physics_spec, resolve_node_elevation, resolve_node_position,
};
use aecr_pig::{ContentHash, ElementGuid, NodeId, NodeKind, PigGraph, PigNode, PigSnapshot};

use crate::analytical::error::AnalyticalError;

const DEFAULT_HW_C: f64 = 130.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EpanetFlowUnits {
    Lps,
    Cms,
    Lpm,
    Gpm,
}

impl EpanetFlowUnits {
    fn from_token(token: &str) -> Option<Self> {
        match token.to_ascii_uppercase().as_str() {
            "LPS" => Some(Self::Lps),
            "CMS" => Some(Self::Cms),
            "LPM" => Some(Self::Lpm),
            "GPM" => Some(Self::Gpm),
            _ => None,
        }
    }

    fn flow_to_m3_s(self, value: f64) -> f64 {
        match self {
            Self::Lps => value * 1.0e-3,
            Self::Cms => value,
            Self::Lpm => value / 60_000.0,
            Self::Gpm => value * 6.309_019_64e-5,
        }
    }

    fn is_us_customary(self) -> bool {
        matches!(self, Self::Gpm)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EpanetHeadloss {
    HazenWilliams,
    DarcyWeisbach,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EpanetSection {
    None,
    Title,
    Junctions,
    Reservoirs,
    Tanks,
    Pipes,
    Pumps,
    Valves,
    Curves,
    Options,
    Coordinates,
    Other,
}

/// Parsed EPANET link ready for PIG node resolution.
#[derive(Debug)]
struct ParsedPipeLink {
    id: String,
    from_node: String,
    to_node: String,
    kind: MepPipeLinkKindDto,
}

/// Exports pressurized pipe network elements (`MepPipeNode`, `MepPipeLink`) in `snapshot`
/// to a valid EPANET 2.2 `.inp` text file in SI (`LPS`) units.
pub fn export_pig_to_epanet_inp(
    snapshot: &PigSnapshot,
    title: &str,
) -> Result<String, AnalyticalError> {
    let mut node_ids: BTreeMap<NodeId, String> = BTreeMap::new();
    let mut used_ids: BTreeSet<String> = BTreeSet::new();

    struct JunctionRow {
        id: String,
        elev_m: f64,
        demand_lps: f64,
    }
    struct ReservoirRow {
        id: String,
        head_m: f64,
    }
    struct TankRow {
        id: String,
        elev_m: f64,
        init_level_m: f64,
        min_level_m: f64,
        max_level_m: f64,
        diameter_m: f64,
    }
    struct PipeRow {
        id: String,
        from_id: String,
        to_id: String,
        length_m: f64,
        diameter_mm: f64,
        formula: FrictionFormulaDto,
        minor_loss_k: f64,
    }
    struct PumpRow {
        id: String,
        from_id: String,
        to_id: String,
        curve_id: String,
        points_lps_m: Vec<(f64, f64)>,
    }
    struct ValveRow {
        id: String,
        from_id: String,
        to_id: String,
        diameter_mm: f64,
        setting: f64,
        minor_loss_k: f64,
    }

    let mut junctions = Vec::new();
    let mut reservoirs = Vec::new();
    let mut tanks = Vec::new();
    let mut coordinates = Vec::new();
    let mut raw_links = Vec::new();

    for (idx, (id, node)) in snapshot.nodes.iter().enumerate() {
        let Some(spec) = parse_physics_spec(node)? else {
            continue;
        };
        match spec {
            PigPhysicsSpec::MepPipeNode { kind, .. } => {
                let prefix = match kind {
                    MepPipeNodeKindDto::Junction { .. } => "J",
                    MepPipeNodeKindDto::Reservoir { .. } => "R",
                    MepPipeNodeKindDto::Tank { .. } => "T",
                };
                let epanet_id = sanitize_unique_id(&node.name, prefix, *id, &mut used_ids);
                node_ids.insert(*id, epanet_id.clone());

                let (x_m, y_m) = match resolve_node_position(snapshot, node, None) {
                    Ok([x, y, _]) => (x, y),
                    Err(_) => ((idx as f64) * 10.0, 0.0),
                };
                coordinates.push((epanet_id.clone(), x_m, y_m));

                match kind {
                    MepPipeNodeKindDto::Junction {
                        elevation_m,
                        base_demand_m3_s,
                    } => {
                        let elev_m = resolve_node_elevation(snapshot, node, elevation_m)?;
                        junctions.push(JunctionRow {
                            id: epanet_id,
                            elev_m,
                            demand_lps: base_demand_m3_s * 1000.0,
                        });
                    }
                    MepPipeNodeKindDto::Reservoir { total_head_m } => {
                        reservoirs.push(ReservoirRow {
                            id: epanet_id,
                            head_m: total_head_m,
                        });
                    }
                    MepPipeNodeKindDto::Tank {
                        elevation_m,
                        initial_level_m,
                        min_level_m,
                        max_level_m,
                        diameter_m,
                    } => {
                        let elev_m = resolve_node_elevation(snapshot, node, elevation_m)?;
                        tanks.push(TankRow {
                            id: epanet_id,
                            elev_m,
                            init_level_m: initial_level_m,
                            min_level_m,
                            max_level_m,
                            diameter_m,
                        });
                    }
                }
            }
            PigPhysicsSpec::MepPipeLink {
                from_node,
                to_node,
                kind,
                ..
            } => {
                raw_links.push((*id, node.name.as_str(), from_node, to_node, kind));
            }
            _ => {}
        }
    }

    let mut pipes = Vec::new();
    let mut pumps = Vec::new();
    let mut valves = Vec::new();
    let mut used_link_ids: BTreeSet<String> = BTreeSet::new();

    for (id, name, from_node, to_node, kind) in raw_links {
        let from_id = node_ids.get(&from_node).ok_or_else(|| {
            AnalyticalError::InvalidModel(format!(
                "MEP pipe link {id} references missing from_node {from_node}"
            ))
        })?;
        let to_id = node_ids.get(&to_node).ok_or_else(|| {
            AnalyticalError::InvalidModel(format!(
                "MEP pipe link {id} references missing to_node {to_node}"
            ))
        })?;

        match kind {
            MepPipeLinkKindDto::Pipe {
                length_m,
                diameter_m,
                minor_loss_k,
                formula,
            } => {
                if !(length_m.is_finite() && length_m > 0.0) {
                    return Err(AnalyticalError::InvalidModel(format!(
                        "pipe {id} length_m must be positive"
                    )));
                }
                if !(diameter_m.is_finite() && diameter_m > 0.0) {
                    return Err(AnalyticalError::InvalidModel(format!(
                        "pipe {id} diameter_m must be positive"
                    )));
                }
                let link_id = sanitize_unique_id(name, "P", id, &mut used_link_ids);
                pipes.push(PipeRow {
                    id: link_id,
                    from_id: from_id.clone(),
                    to_id: to_id.clone(),
                    length_m,
                    diameter_mm: diameter_m * 1000.0,
                    formula,
                    minor_loss_k,
                });
            }
            MepPipeLinkKindDto::Pump { curve } => {
                let link_id = sanitize_unique_id(name, "PU", id, &mut used_link_ids);
                let curve_id = format!("C_{link_id}");
                let points_lps_m = pump_curve_points_lps_m(curve)?;
                pumps.push(PumpRow {
                    id: link_id,
                    from_id: from_id.clone(),
                    to_id: to_id.clone(),
                    curve_id,
                    points_lps_m,
                });
            }
            MepPipeLinkKindDto::Valve {
                diameter_m,
                minor_loss_k,
                setting,
            } => {
                let link_id = sanitize_unique_id(name, "V", id, &mut used_link_ids);
                valves.push(ValveRow {
                    id: link_id,
                    from_id: from_id.clone(),
                    to_id: to_id.clone(),
                    diameter_mm: diameter_m * 1000.0,
                    setting,
                    minor_loss_k,
                });
            }
        }
    }

    let all_dw = !pipes.is_empty()
        && pipes.iter().all(|p| {
            matches!(
                p.formula,
                FrictionFormulaDto::DarcyWeisbach { .. }
                    | FrictionFormulaDto::RoughnessDarcyWeisbach { .. }
            )
        });
    let headloss_mode = if all_dw { "D-W" } else { "H-W" };

    let mut out = String::new();
    let _ = writeln!(out, "[TITLE]");
    if title.trim().is_empty() {
        let _ = writeln!(out, "aecr EPANET 2.2 export");
    } else {
        let _ = writeln!(out, "{title}");
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "[JUNCTIONS]");
    let _ = writeln!(
        out,
        ";ID              \tElev        \tDemand      \tPattern"
    );
    for j in &junctions {
        let _ = writeln!(out, "{}\t{:.6}\t{:.6}\t;", j.id, j.elev_m, j.demand_lps);
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "[RESERVOIRS]");
    let _ = writeln!(out, ";ID              \tHead        \tPattern");
    for r in &reservoirs {
        let _ = writeln!(out, "{}\t{:.6}\t;", r.id, r.head_m);
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "[TANKS]");
    let _ = writeln!(
        out,
        ";ID              \tElevation   \tInitLevel   \tMinLevel    \tMaxLevel    \tDiameter    \tMinVol"
    );
    for t in &tanks {
        let _ = writeln!(
            out,
            "{}\t{:.6}\t{:.6}\t{:.6}\t{:.6}\t{:.6}\t0\t;",
            t.id, t.elev_m, t.init_level_m, t.min_level_m, t.max_level_m, t.diameter_m
        );
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "[PIPES]");
    let _ = writeln!(
        out,
        ";ID              \tNode1           \tNode2           \tLength      \tDiameter    \tRoughness   \tMinorLoss   \tStatus"
    );
    for p in &pipes {
        let roughness = if all_dw {
            match p.formula {
                FrictionFormulaDto::DarcyWeisbach { roughness_m } => roughness_m * 1000.0,
                FrictionFormulaDto::RoughnessDarcyWeisbach { roughness } => {
                    roughness.epsilon_m() * 1000.0
                }
                FrictionFormulaDto::HazenWilliams { .. }
                | FrictionFormulaDto::RoughnessHazenWilliams { .. } => 0.1,
            }
        } else {
            match p.formula {
                FrictionFormulaDto::HazenWilliams { c_factor } => c_factor,
                FrictionFormulaDto::RoughnessHazenWilliams { roughness }
                | FrictionFormulaDto::RoughnessDarcyWeisbach { roughness } => roughness.c_factor(),
                FrictionFormulaDto::DarcyWeisbach { .. } => DEFAULT_HW_C,
            }
        };
        let _ = writeln!(
            out,
            "{}\t{}\t{}\t{:.6}\t{:.6}\t{:.6}\t{:.6}\tOpen\t;",
            p.id, p.from_id, p.to_id, p.length_m, p.diameter_mm, roughness, p.minor_loss_k
        );
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "[PUMPS]");
    let _ = writeln!(
        out,
        ";ID              \tNode1           \tNode2           \tParameters"
    );
    for pu in &pumps {
        let _ = writeln!(
            out,
            "{}\t{}\t{}\tHEAD {}\t;",
            pu.id, pu.from_id, pu.to_id, pu.curve_id
        );
    }
    let _ = writeln!(out);

    if !valves.is_empty() {
        let _ = writeln!(out, "[VALVES]");
        let _ = writeln!(
            out,
            ";ID              \tNode1           \tNode2           \tDiameter    \tType\tSetting     \tMinorLoss"
        );
        for v in &valves {
            let _ = writeln!(
                out,
                "{}\t{}\t{}\t{:.6}\tTCV\t{:.6}\t{:.6}\t;",
                v.id, v.from_id, v.to_id, v.diameter_mm, v.setting, v.minor_loss_k
            );
        }
        let _ = writeln!(out);
    }

    let _ = writeln!(out, "[CURVES]");
    let _ = writeln!(out, ";ID              \tX-Value     \tY-Value");
    for pu in &pumps {
        for &(q_lps, h_m) in &pu.points_lps_m {
            let _ = writeln!(out, "{}\t{:.6}\t{:.6}", pu.curve_id, q_lps, h_m);
        }
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "[OPTIONS]");
    let _ = writeln!(out, "Units              \tLPS");
    let _ = writeln!(out, "Headloss           \t{headloss_mode}");
    let _ = writeln!(out);

    let _ = writeln!(out, "[COORDINATES]");
    let _ = writeln!(out, ";Node            \tX-Coord         \tY-Coord");
    for (id, x, y) in &coordinates {
        let _ = writeln!(out, "{id}\t{x:.6}\t{y:.6}");
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "[END]");
    Ok(out)
}

/// Parses an EPANET 2.2 `.inp` text file into a deterministic [`PigGraph`] containing
/// [`PigPhysicsSpec::MepPipeNode`] and [`PigPhysicsSpec::MepPipeLink`] nodes.
pub fn import_epanet_inp_to_pig(inp: &str) -> Result<PigGraph, AnalyticalError> {
    let mut section = EpanetSection::None;
    let mut flow_units = EpanetFlowUnits::Lps;
    let mut headloss = EpanetHeadloss::HazenWilliams;

    let mut raw_junctions: Vec<(String, f64, f64)> = Vec::new();
    let mut raw_reservoirs: Vec<(String, f64)> = Vec::new();
    let mut raw_tanks: Vec<(String, f64, f64, f64, f64, f64)> = Vec::new();
    let mut raw_pipes: Vec<(String, String, String, f64, f64, f64, f64)> = Vec::new();
    let mut raw_pumps: Vec<(String, String, String, String)> = Vec::new();
    let mut raw_valves: Vec<(String, String, String, f64, f64, f64)> = Vec::new();
    let mut raw_curves: BTreeMap<String, Vec<(f64, f64)>> = BTreeMap::new();
    let mut raw_coords: Vec<(usize, String, f64, f64)> = Vec::new();

    for (idx, raw_line) in inp.lines().enumerate() {
        let line_no = idx + 1;
        let stripped = strip_epanet_comment(raw_line).trim();
        if stripped.is_empty() {
            continue;
        }
        if let Some(inner) = stripped.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            let tag = inner.trim().to_ascii_uppercase();
            section = match tag.as_str() {
                "TITLE" => EpanetSection::Title,
                "JUNCTIONS" => EpanetSection::Junctions,
                "RESERVOIRS" => EpanetSection::Reservoirs,
                "TANKS" => EpanetSection::Tanks,
                "PIPES" => EpanetSection::Pipes,
                "PUMPS" => EpanetSection::Pumps,
                "VALVES" => EpanetSection::Valves,
                "CURVES" => EpanetSection::Curves,
                "OPTIONS" => EpanetSection::Options,
                "COORDINATES" => EpanetSection::Coordinates,
                "END" => break,
                _ => EpanetSection::Other,
            };
            continue;
        }

        let tokens: Vec<&str> = stripped.split_whitespace().collect();
        if tokens.is_empty() {
            continue;
        }

        match section {
            EpanetSection::Options => {
                if let [key, val, ..] = tokens.as_slice() {
                    match key.to_ascii_uppercase().as_str() {
                        "UNITS" => {
                            if let Some(u) = EpanetFlowUnits::from_token(val) {
                                flow_units = u;
                            }
                        }
                        "HEADLOSS" => match val.to_ascii_uppercase().as_str() {
                            "H-W" => headloss = EpanetHeadloss::HazenWilliams,
                            "D-W" => headloss = EpanetHeadloss::DarcyWeisbach,
                            _ => {}
                        },
                        _ => {}
                    }
                }
            }
            EpanetSection::Junctions => {
                let [id, elev_tok, rest @ ..] = tokens.as_slice() else {
                    return Err(epanet_parse_err(
                        line_no,
                        "junction row requires at least ID and elevation",
                    ));
                };
                let elev = parse_f64_token(elev_tok, line_no, "junction elevation")?;
                let demand = match rest.first() {
                    Some(tok) => parse_f64_token(tok, line_no, "junction demand")?,
                    None => 0.0,
                };
                raw_junctions.push(((*id).to_owned(), elev, demand));
            }
            EpanetSection::Reservoirs => {
                let [id, head_tok, ..] = tokens.as_slice() else {
                    return Err(epanet_parse_err(
                        line_no,
                        "reservoir row requires ID and total head",
                    ));
                };
                let head = parse_f64_token(head_tok, line_no, "reservoir head")?;
                raw_reservoirs.push(((*id).to_owned(), head));
            }
            EpanetSection::Tanks => {
                let [id, elev_tok, init_tok, min_tok, max_tok, dia_tok, ..] = tokens.as_slice()
                else {
                    return Err(epanet_parse_err(
                        line_no,
                        "tank row requires ID, elevation, init/min/max levels, and diameter",
                    ));
                };
                let elev = parse_f64_token(elev_tok, line_no, "tank elevation")?;
                let init_lvl = parse_f64_token(init_tok, line_no, "tank initial level")?;
                let min_lvl = parse_f64_token(min_tok, line_no, "tank min level")?;
                let max_lvl = parse_f64_token(max_tok, line_no, "tank max level")?;
                let dia = parse_f64_token(dia_tok, line_no, "tank diameter")?;
                raw_tanks.push(((*id).to_owned(), elev, init_lvl, min_lvl, max_lvl, dia));
            }
            EpanetSection::Pipes => {
                let [id, n1, n2, len_tok, dia_tok, rough_tok, rest @ ..] = tokens.as_slice() else {
                    return Err(epanet_parse_err(
                        line_no,
                        "pipe row requires ID, Node1, Node2, Length, Diameter, and Roughness",
                    ));
                };
                let length = parse_f64_token(len_tok, line_no, "pipe length")?;
                let diameter = parse_f64_token(dia_tok, line_no, "pipe diameter")?;
                let roughness = parse_f64_token(rough_tok, line_no, "pipe roughness")?;
                let minor_loss = match rest.first() {
                    Some(tok) => parse_f64_token(tok, line_no, "pipe minor loss")?,
                    None => 0.0,
                };
                raw_pipes.push((
                    (*id).to_owned(),
                    (*n1).to_owned(),
                    (*n2).to_owned(),
                    length,
                    diameter,
                    roughness,
                    minor_loss,
                ));
            }
            EpanetSection::Pumps => {
                let [id, n1, n2, rest @ ..] = tokens.as_slice() else {
                    return Err(epanet_parse_err(
                        line_no,
                        "pump row requires ID, Node1, Node2, and HEAD <curve_id>",
                    ));
                };
                if rest.len() < 2 {
                    return Err(epanet_parse_err(
                        line_no,
                        "pump row requires ID, Node1, Node2, and HEAD <curve_id>",
                    ));
                }
                let curve_id = rest
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .find_map(|[key, val]| {
                        key.eq_ignore_ascii_case("HEAD").then(|| (*val).to_owned())
                    })
                    .ok_or_else(|| {
                        epanet_parse_err(line_no, "pump row missing HEAD <curve_id> parameter")
                    })?;
                raw_pumps.push((
                    (*id).to_owned(),
                    (*n1).to_owned(),
                    (*n2).to_owned(),
                    curve_id,
                ));
            }
            EpanetSection::Valves => {
                let [id, n1, n2, dia_tok, _kind_tok, setting_tok, rest @ ..] = tokens.as_slice()
                else {
                    return Err(epanet_parse_err(
                        line_no,
                        "valve row requires ID, Node1, Node2, Diameter, Type, and Setting",
                    ));
                };
                let diameter = parse_f64_token(dia_tok, line_no, "valve diameter")?;
                let setting = parse_f64_token(setting_tok, line_no, "valve setting")?;
                let minor_loss = match rest.first() {
                    Some(tok) => parse_f64_token(tok, line_no, "valve minor loss")?,
                    None => 0.0,
                };
                raw_valves.push((
                    (*id).to_owned(),
                    (*n1).to_owned(),
                    (*n2).to_owned(),
                    diameter,
                    setting,
                    minor_loss,
                ));
            }
            EpanetSection::Curves => {
                let [id, x_tok, y_tok, ..] = tokens.as_slice() else {
                    return Err(epanet_parse_err(
                        line_no,
                        "curve row requires ID, X-Value, and Y-Value",
                    ));
                };
                let x = parse_f64_token(x_tok, line_no, "curve x-value")?;
                let y = parse_f64_token(y_tok, line_no, "curve y-value")?;
                raw_curves.entry((*id).to_owned()).or_default().push((x, y));
            }
            EpanetSection::Coordinates => {
                let [id, x_tok, y_tok, ..] = tokens.as_slice() else {
                    return Err(epanet_parse_err(
                        line_no,
                        "coordinate row requires Node, X-Coord, and Y-Coord",
                    ));
                };
                let x = parse_f64_token(x_tok, line_no, "x coordinate")?;
                let y = parse_f64_token(y_tok, line_no, "y coordinate")?;
                raw_coords.push((line_no, (*id).to_owned(), x, y));
            }
            EpanetSection::None | EpanetSection::Title | EpanetSection::Other => {}
        }
    }

    let len_scale = if flow_units.is_us_customary() {
        0.3048
    } else {
        1.0
    };
    let dia_scale = if flow_units.is_us_customary() {
        0.0254
    } else {
        1.0e-3
    };

    let mut graph = PigGraph::new();
    let mut next_id = 1_u64;
    let mut node_map: BTreeMap<String, NodeId> = BTreeMap::new();

    for (id, elev, demand) in raw_junctions {
        let spec = PigPhysicsSpec::MepPipeNode {
            system: None,
            kind: MepPipeNodeKindDto::Junction {
                elevation_m: Some(elev * len_scale),
                base_demand_m3_s: flow_units.flow_to_m3_s(demand),
            },
            min_pressure_pa: None,
        };
        insert_pipe_node(&mut graph, &mut next_id, &mut node_map, &id, &spec)?;
    }

    for (id, head) in raw_reservoirs {
        let spec = PigPhysicsSpec::MepPipeNode {
            system: None,
            kind: MepPipeNodeKindDto::Reservoir {
                total_head_m: head * len_scale,
            },
            min_pressure_pa: None,
        };
        insert_pipe_node(&mut graph, &mut next_id, &mut node_map, &id, &spec)?;
    }

    for (id, elev, init_lvl, min_lvl, max_lvl, dia) in raw_tanks {
        let spec = PigPhysicsSpec::MepPipeNode {
            system: None,
            kind: MepPipeNodeKindDto::Tank {
                elevation_m: Some(elev * len_scale),
                initial_level_m: init_lvl * len_scale,
                min_level_m: min_lvl * len_scale,
                max_level_m: max_lvl * len_scale,
                diameter_m: dia * len_scale,
            },
            min_pressure_pa: None,
        };
        insert_pipe_node(&mut graph, &mut next_id, &mut node_map, &id, &spec)?;
    }

    for (line_no, coord_node, _x, _y) in raw_coords {
        if !node_map.contains_key(&coord_node) {
            return Err(epanet_parse_err(
                line_no,
                &format!("coordinate references unknown node '{coord_node}'"),
            ));
        }
    }

    let mut parsed_links: Vec<ParsedPipeLink> = Vec::new();
    for (id, n1, n2, length, diameter, roughness, minor_loss) in raw_pipes {
        let formula = match headloss {
            EpanetHeadloss::HazenWilliams => FrictionFormulaDto::HazenWilliams {
                c_factor: roughness,
            },
            EpanetHeadloss::DarcyWeisbach => FrictionFormulaDto::DarcyWeisbach {
                roughness_m: roughness * 1.0e-3,
            },
        };
        parsed_links.push(ParsedPipeLink {
            id,
            from_node: n1,
            to_node: n2,
            kind: MepPipeLinkKindDto::Pipe {
                length_m: length * len_scale,
                diameter_m: diameter * dia_scale,
                minor_loss_k: minor_loss,
                formula,
            },
        });
    }

    for (id, n1, n2, curve_id) in raw_pumps {
        let pts = raw_curves.get(&curve_id).ok_or_else(|| {
            AnalyticalError::InvalidModel(format!(
                "EPANET pump '{id}' references missing curve '{curve_id}'"
            ))
        })?;
        let [pt1, pt2, pt3, ..] = pts.as_slice() else {
            return Err(AnalyticalError::InvalidModel(format!(
                "EPANET pump curve '{curve_id}' requires at least 3 points, got {}",
                pts.len()
            )));
        };
        let p1 = (flow_units.flow_to_m3_s(pt1.0), pt1.1 * len_scale);
        let p2 = (flow_units.flow_to_m3_s(pt2.0), pt2.1 * len_scale);
        let p3 = (flow_units.flow_to_m3_s(pt3.0), pt3.1 * len_scale);
        parsed_links.push(ParsedPipeLink {
            id,
            from_node: n1,
            to_node: n2,
            kind: MepPipeLinkKindDto::Pump {
                curve: PumpCurveDto::ThreePoint { p1, p2, p3 },
            },
        });
    }

    for (id, n1, n2, diameter, setting, minor_loss) in raw_valves {
        parsed_links.push(ParsedPipeLink {
            id,
            from_node: n1,
            to_node: n2,
            kind: MepPipeLinkKindDto::Valve {
                diameter_m: diameter * dia_scale,
                minor_loss_k: minor_loss,
                setting: setting.clamp(0.0, 1.0),
            },
        });
    }

    for link in parsed_links {
        let &from_id = node_map.get(&link.from_node).ok_or_else(|| {
            AnalyticalError::InvalidModel(format!(
                "EPANET link '{}' references unknown upstream node '{}'",
                link.id, link.from_node
            ))
        })?;
        let &to_id = node_map.get(&link.to_node).ok_or_else(|| {
            AnalyticalError::InvalidModel(format!(
                "EPANET link '{}' references unknown downstream node '{}'",
                link.id, link.to_node
            ))
        })?;
        let spec = PigPhysicsSpec::MepPipeLink {
            system: None,
            from_node: from_id,
            to_node: to_id,
            kind: link.kind,
            max_velocity_m_s: None,
        };
        let pig_id = NodeId::new(next_id);
        next_id += 1;
        graph.insert_node(PigNode {
            id: pig_id,
            guid: ElementGuid::from_seed(format!("epanet:link:{}", link.id).as_bytes()),
            name: link.id,
            kind: NodeKind::SolidFeature,
            inputs: vec![from_id, to_id],
            anchors: Vec::new(),
            payload: spec.to_payload()?,
            content_hash: ContentHash::ZERO,
        })?;
    }

    Ok(graph)
}

fn insert_pipe_node(
    graph: &mut PigGraph,
    next_id: &mut u64,
    node_map: &mut BTreeMap<String, NodeId>,
    epanet_id: &str,
    spec: &PigPhysicsSpec,
) -> Result<(), AnalyticalError> {
    if node_map.contains_key(epanet_id) {
        return Err(AnalyticalError::InvalidModel(format!(
            "duplicate EPANET node ID '{epanet_id}'"
        )));
    }
    let id = NodeId::new(*next_id);
    *next_id += 1;
    graph.insert_node(PigNode {
        id,
        guid: ElementGuid::from_seed(format!("epanet:node:{epanet_id}").as_bytes()),
        name: epanet_id.to_owned(),
        kind: NodeKind::Datum,
        inputs: Vec::new(),
        anchors: Vec::new(),
        payload: spec.to_payload()?,
        content_hash: ContentHash::ZERO,
    })?;
    node_map.insert(epanet_id.to_owned(), id);
    Ok(())
}

fn pump_curve_points_lps_m(curve: PumpCurveDto) -> Result<Vec<(f64, f64)>, AnalyticalError> {
    match curve {
        PumpCurveDto::ThreePoint { p1, p2, p3 } => Ok(vec![
            (p1.0 * 1000.0, p1.1),
            (p2.0 * 1000.0, p2.1),
            (p3.0 * 1000.0, p3.1),
        ]),
        PumpCurveDto::PowerLaw {
            shutoff_head_m,
            coeff,
            exponent,
        } => {
            if !(shutoff_head_m.is_finite()
                && shutoff_head_m > 0.0
                && coeff.is_finite()
                && coeff > 0.0
                && exponent.is_finite()
                && exponent > 0.0)
            {
                return Err(AnalyticalError::InvalidModel(
                    "pump power-law curve parameters must be finite and positive".to_owned(),
                ));
            }
            let q_max = (0.75 * shutoff_head_m / coeff).powf(1.0 / exponent);
            let q_mid = 0.5 * q_max;
            let h_mid = shutoff_head_m - coeff * q_mid.powf(exponent);
            let h_max = shutoff_head_m - coeff * q_max.powf(exponent);
            Ok(vec![
                (0.0, shutoff_head_m),
                (q_mid * 1000.0, h_mid),
                (q_max * 1000.0, h_max),
            ])
        }
    }
}

fn sanitize_unique_id(
    raw_name: &str,
    prefix: &str,
    id: NodeId,
    used: &mut BTreeSet<String>,
) -> String {
    let cleaned: String = raw_name
        .trim()
        .chars()
        .map(|c| {
            if c.is_whitespace() || c == ';' {
                '_'
            } else {
                c
            }
        })
        .collect();
    let base = if cleaned.is_empty() {
        format!("{prefix}{}", id.get())
    } else {
        cleaned
    };
    if used.insert(base.clone()) {
        return base;
    }
    let fallback = format!("{base}_{}", id.get());
    used.insert(fallback.clone());
    fallback
}

fn strip_epanet_comment(line: &str) -> &str {
    line.split(';').next().unwrap_or("")
}

fn parse_f64_token(token: &str, line: usize, label: &str) -> Result<f64, AnalyticalError> {
    let val = token
        .parse::<f64>()
        .map_err(|err| epanet_parse_err(line, &format!("invalid {label} '{token}': {err}")))?;
    if !val.is_finite() {
        return Err(epanet_parse_err(
            line,
            &format!("non-finite {label} '{token}'"),
        ));
    }
    Ok(val)
}

fn epanet_parse_err(line: usize, message: &str) -> AnalyticalError {
    AnalyticalError::ParseError {
        format: "EPANET".to_owned(),
        line,
        message: message.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use aecr_pig::physics::{
        FrictionFormulaDto, MepPipeLinkKindDto, MepPipeNodeKindDto, PigPhysicsSpec, PumpCurveDto,
        parse_physics_spec,
    };
    use aecr_pig::{ContentHash, ElementGuid, NodeId, NodeKind, PigGraph, PigNode};

    use super::{export_pig_to_epanet_inp, import_epanet_inp_to_pig};
    use crate::analytical::error::AnalyticalError;

    fn make_node(
        id: u64,
        name: &str,
        kind: NodeKind,
        inputs: Vec<NodeId>,
        spec: &PigPhysicsSpec,
    ) -> Result<PigNode, AnalyticalError> {
        Ok(PigNode {
            id: NodeId::new(id),
            guid: ElementGuid::from_seed(format!("test:epanet:{id}:{name}").as_bytes()),
            name: name.to_owned(),
            kind,
            inputs,
            anchors: Vec::new(),
            payload: spec.to_payload()?,
            content_hash: ContentHash::ZERO,
        })
    }

    #[test]
    fn epanet_reservoir_junction_tank_pipe_pump_roundtrip() -> Result<(), AnalyticalError> {
        let mut graph = PigGraph::new();

        graph.insert_node(make_node(
            1,
            "RES_1",
            NodeKind::Datum,
            Vec::new(),
            &PigPhysicsSpec::MepPipeNode {
                system: None,
                kind: MepPipeNodeKindDto::Reservoir { total_head_m: 45.0 },
                min_pressure_pa: None,
            },
        )?)?;
        graph.insert_node(make_node(
            2,
            "J_1",
            NodeKind::Datum,
            Vec::new(),
            &PigPhysicsSpec::MepPipeNode {
                system: None,
                kind: MepPipeNodeKindDto::Junction {
                    elevation_m: Some(12.5),
                    base_demand_m3_s: 0.015,
                },
                min_pressure_pa: None,
            },
        )?)?;
        graph.insert_node(make_node(
            3,
            "T_1",
            NodeKind::Datum,
            Vec::new(),
            &PigPhysicsSpec::MepPipeNode {
                system: None,
                kind: MepPipeNodeKindDto::Tank {
                    elevation_m: Some(30.0),
                    initial_level_m: 4.0,
                    min_level_m: 1.0,
                    max_level_m: 6.0,
                    diameter_m: 8.0,
                },
                min_pressure_pa: None,
            },
        )?)?;
        graph.insert_node(make_node(
            4,
            "P_1",
            NodeKind::SolidFeature,
            vec![NodeId::new(1), NodeId::new(2)],
            &PigPhysicsSpec::MepPipeLink {
                system: None,
                from_node: NodeId::new(1),
                to_node: NodeId::new(2),
                kind: MepPipeLinkKindDto::Pipe {
                    length_m: 250.0,
                    diameter_m: 0.20,
                    minor_loss_k: 1.5,
                    formula: FrictionFormulaDto::HazenWilliams { c_factor: 130.0 },
                },
                max_velocity_m_s: None,
            },
        )?)?;
        graph.insert_node(make_node(
            5,
            "PU_1",
            NodeKind::SolidFeature,
            vec![NodeId::new(2), NodeId::new(3)],
            &PigPhysicsSpec::MepPipeLink {
                system: None,
                from_node: NodeId::new(2),
                to_node: NodeId::new(3),
                kind: MepPipeLinkKindDto::Pump {
                    curve: PumpCurveDto::ThreePoint {
                        p1: (0.0, 35.0),
                        p2: (0.02, 28.0),
                        p3: (0.04, 15.0),
                    },
                },
                max_velocity_m_s: None,
            },
        )?)?;

        let inp = export_pig_to_epanet_inp(&graph.snapshot(), "Booster Network")?;
        assert!(inp.contains("[TITLE]"));
        assert!(inp.contains("[JUNCTIONS]"));
        assert!(inp.contains("[RESERVOIRS]"));
        assert!(inp.contains("[TANKS]"));
        assert!(inp.contains("[PIPES]"));
        assert!(inp.contains("[PUMPS]"));
        assert!(inp.contains("[CURVES]"));
        assert!(inp.contains("[OPTIONS]"));
        assert!(inp.contains("[COORDINATES]"));
        assert!(inp.contains("[END]"));

        let imported = import_epanet_inp_to_pig(&inp)?;
        assert_eq!(imported.nodes().len(), 5);

        let mut saw_pipe = false;
        let mut saw_junction = false;
        let mut saw_reservoir = false;
        let mut saw_tank = false;
        let mut saw_pump = false;

        for node in imported.nodes().values() {
            let Some(spec) = parse_physics_spec(node)? else {
                continue;
            };
            match spec {
                PigPhysicsSpec::MepPipeNode { kind, .. } => match kind {
                    MepPipeNodeKindDto::Junction {
                        elevation_m,
                        base_demand_m3_s,
                    } => {
                        saw_junction = true;
                        assert_eq!(elevation_m, Some(12.5));
                        assert!((base_demand_m3_s - 0.015).abs() <= 1e-9);
                    }
                    MepPipeNodeKindDto::Reservoir { total_head_m } => {
                        saw_reservoir = true;
                        assert!((total_head_m - 45.0).abs() <= 1e-9);
                    }
                    MepPipeNodeKindDto::Tank {
                        elevation_m,
                        initial_level_m,
                        diameter_m,
                        ..
                    } => {
                        saw_tank = true;
                        assert_eq!(elevation_m, Some(30.0));
                        assert!((initial_level_m - 4.0).abs() <= 1e-9);
                        assert!((diameter_m - 8.0).abs() <= 1e-9);
                    }
                },
                PigPhysicsSpec::MepPipeLink { kind, .. } => match kind {
                    MepPipeLinkKindDto::Pipe {
                        length_m,
                        diameter_m,
                        minor_loss_k,
                        formula,
                    } => {
                        saw_pipe = true;
                        assert!((length_m - 250.0).abs() <= 1e-9);
                        assert!((diameter_m - 0.20).abs() <= 1e-9);
                        assert!((minor_loss_k - 1.5).abs() <= 1e-9);
                        assert_eq!(
                            formula,
                            FrictionFormulaDto::HazenWilliams { c_factor: 130.0 }
                        );
                    }
                    MepPipeLinkKindDto::Pump { .. } => {
                        saw_pump = true;
                    }
                    MepPipeLinkKindDto::Valve { .. } => {}
                },
                _ => {}
            }
        }

        assert!(saw_junction && saw_reservoir && saw_tank && saw_pipe && saw_pump);
        Ok(())
    }

    #[test]
    fn epanet_import_rejects_malformed_pipe_row() {
        let bad = "[JUNCTIONS]\nJ1 10.0 0.0\n[PIPES]\nP1 J1\n[END]\n";
        let err = import_epanet_inp_to_pig(bad);
        assert!(matches!(
            err,
            Err(AnalyticalError::ParseError { line: 4, .. })
        ));
    }
}
