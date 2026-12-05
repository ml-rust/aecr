//! MEP thermal (`mepr-thermal`), pipe hydraulics (`mepr-fluid`), and fire sprinkler (`mepr-fire`) verification.

use std::collections::{BTreeMap, BTreeSet};

use mepr::core::FluidSpec;
use mepr::fire::{
    FireError, FireSolverConfig, HazardClassSpec, HazardPack, SprinklerHead, SprinklerSystem,
    SupplyEvaluation, evaluate_supply_curve, solve_sprinkler_system,
};
use mepr::fluid::{
    FluidError, GgaConfig, LinkId, LinkKind, NodeId as FluidNodeId, NodeKind as FluidNodeKind,
    PipeNetwork, solve_pipe_network,
};
use mepr::thermal::{OttvConfig, RtsConfig, ThermalZone, evaluate_ottv, solve_rts};
use numr::algorithm::linalg::LinearAlgebraAlgorithms;
use numr::dtype::DType;
use numr::ops::{ScalarOps, TensorOps};
use numr::runtime::Runtime;

use crate::error::PigError;
use crate::graph::PigSnapshot;
use crate::ids::NodeId;
use crate::physics::schema::{
    MepPipeLinkKindDto, MepPipeNodeKindDto, PigPhysicsSpec, collect_anchor_target_ids,
    parse_physics_spec,
};
use crate::verify::{Diagnostic, DiagnosticSeverity};

/// Quantitative summary produced by an MEP thermal Tier 2 verification pass.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MepThermalSummary {
    /// Number of thermal zones solved via ASHRAE RTS.
    pub zones_checked: usize,
    /// Maximum peak total cooling load across checked zones in Watts (`W`).
    pub max_peak_cooling_w: f64,
    /// Maximum steady-state design heating load across checked zones in Watts (`W`).
    pub max_heating_load_w: f64,
    /// Maximum Overall Thermal Transfer Value (OTTV) across zones checked (`W/m^2`).
    pub max_ottv_w_m2: Option<f64>,
}

/// Complete output of [`verify_mep_thermal`].
#[derive(Debug, Clone, PartialEq)]
pub struct MepThermalReport {
    /// `true` when the snapshot contains at least one MEP thermal spec node.
    pub active: bool,
    /// Sorted PIG [`NodeId`]s watched by [`crate::verify::CheckKind::MepThermal`].
    pub watched_nodes: Vec<NodeId>,
    /// Diagnostics emitted during RTS load and OTTV envelope checks.
    pub diagnostics: Vec<Diagnostic>,
    /// Quantitative summary when thermal zones were checked.
    pub summary: Option<MepThermalSummary>,
}

/// Configuration options controlling MEP pressurized pipe hydraulics Tier 2 verification.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MepHydraulicsEvalConfig {
    /// Floating-point precision on `numr::Runtime` (`DType::F64` or `DType::F32`).
    pub dtype: DType,
    /// Fallback minimum junction gauge pressure in pascals (`Pa`) when unconfigured.
    pub default_min_pressure_pa: Option<f64>,
    /// Fallback maximum pipe velocity magnitude in `m/s` when unconfigured.
    pub default_max_velocity_m_s: Option<f64>,
}

impl Default for MepHydraulicsEvalConfig {
    fn default() -> Self {
        Self {
            dtype: DType::F64,
            default_min_pressure_pa: None,
            default_max_velocity_m_s: None,
        }
    }
}

/// Quantitative summary produced by an MEP pipe hydraulics Tier 2 verification pass.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MepHydraulicsSummary {
    /// Minimum junction gauge pressure across the solved pipe network in pascals (`Pa`).
    pub min_junction_pressure_pa: f64,
    /// Maximum pipe flow velocity magnitude across the solved pipe network in `m/s`.
    pub max_velocity_m_s: f64,
    /// Final GGA maximum mass/energy residual.
    pub max_residual: f64,
}

/// Complete output of [`verify_mep_hydraulics`].
#[derive(Debug, Clone, PartialEq)]
pub struct MepHydraulicsReport {
    /// `true` when the snapshot contains general MEP hydraulic piping specs.
    pub active: bool,
    /// Sorted PIG [`NodeId`]s watched by [`crate::verify::CheckKind::MepHydraulics`].
    pub watched_nodes: Vec<NodeId>,
    /// Diagnostics emitted during hydraulic balancing, pressure, and velocity checks.
    pub diagnostics: Vec<Diagnostic>,
    /// Quantitative summary when the GGA pipe network solved cleanly.
    pub summary: Option<MepHydraulicsSummary>,
}

/// Configuration options controlling fire sprinkler Tier 2 hydraulic verification.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FireSprinklerEvalConfig {
    /// Floating-point precision on `numr::Runtime` (`DType::F64` or `DType::F32`).
    pub dtype: DType,
}

impl Default for FireSprinklerEvalConfig {
    fn default() -> Self {
        Self { dtype: DType::F64 }
    }
}

/// Quantitative summary produced by a fire sprinkler Tier 2 verification pass.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FireSprinklerSummary {
    /// Number of sprinkler systems evaluated.
    pub systems_checked: usize,
    /// Minimum active sprinkler head operating gauge pressure across evaluated systems in `bar`.
    pub min_head_pressure_bar: f64,
    /// Maximum total water demand across evaluated systems in `L/min`.
    pub max_total_demand_l_min: f64,
    /// Minimum required supply head across solved systems in meters (when solved directly).
    pub required_supply_head_m: Option<f64>,
}

/// Complete output of [`verify_fire_sprinkler`].
#[derive(Debug, Clone, PartialEq)]
pub struct FireSprinklerReport {
    /// `true` when the snapshot contains at least one fire sprinkler spec node.
    pub active: bool,
    /// Sorted PIG [`NodeId`]s watched by [`crate::verify::CheckKind::FireSprinkler`].
    pub watched_nodes: Vec<NodeId>,
    /// Diagnostics emitted during fire sprinkler pressure and coverage checks.
    pub diagnostics: Vec<Diagnostic>,
    /// Quantitative summary when at least one sprinkler system evaluated cleanly.
    pub summary: Option<FireSprinklerSummary>,
}

struct ParsedClimate {
    rts_config: RtsConfig,
    ottv_config: Option<OttvConfig>,
}

struct ParsedThermalZone {
    pig_id: NodeId,
    zone: ThermalZone,
    climate_node: Option<NodeId>,
    max_cooling_load_w: Option<f64>,
    max_heating_load_w: Option<f64>,
    check_ottv: bool,
}

struct ParsedFluidConfig {
    pig_id: NodeId,
    fluid: Option<FluidSpec>,
    max_iterations: usize,
    min_pressure_pa: Option<f64>,
    max_velocity_m_s: Option<f64>,
}

struct ParsedPipeNode {
    pig_id: NodeId,
    system: Option<NodeId>,
    kind: MepPipeNodeKindDto,
    min_pressure_pa: Option<f64>,
}

struct ParsedPipeLink {
    pig_id: NodeId,
    system: Option<NodeId>,
    from_node: NodeId,
    to_node: NodeId,
    kind: MepPipeLinkKindDto,
    max_velocity_m_s: Option<f64>,
}

struct ParsedSprinklerHead {
    pig_id: NodeId,
    system: Option<NodeId>,
    pipe_node: NodeId,
    k_factor_metric: f64,
    coverage_area_m2: f64,
    min_pressure_bar: f64,
}

struct ParsedSprinklerSystem {
    pig_id: NodeId,
    supply_node: NodeId,
    supply_head_m: Option<f64>,
    hazard_class_id: Option<String>,
    custom_hazard: Option<HazardClassSpec>,
    hose_allowance_node: Option<NodeId>,
    pipe_nodes: Vec<NodeId>,
    pipe_links: Vec<NodeId>,
    heads: Vec<NodeId>,
    fluid: Option<FluidSpec>,
}

struct PipeNetworkMaps {
    pig_to_fluid_node: BTreeMap<NodeId, FluidNodeId>,
    fluid_to_pig_node: BTreeMap<FluidNodeId, NodeId>,
    fluid_to_pig_link: BTreeMap<LinkId, NodeId>,
}

struct CollectedPiping {
    fluid_configs: Vec<ParsedFluidConfig>,
    pipe_nodes: BTreeMap<NodeId, ParsedPipeNode>,
    pipe_links: BTreeMap<NodeId, ParsedPipeLink>,
    heads: BTreeMap<NodeId, ParsedSprinklerHead>,
    systems: Vec<ParsedSprinklerSystem>,
}

/// Evaluates ASHRAE RTS cooling/heating loads and OTTV envelope compliance across thermal zones.
pub fn verify_mep_thermal(snapshot: &PigSnapshot) -> Result<MepThermalReport, PigError> {
    let mut watched_nodes = BTreeSet::new();
    let mut climates: BTreeMap<NodeId, ParsedClimate> = BTreeMap::new();
    let mut zones: Vec<ParsedThermalZone> = Vec::new();
    let mut has_any = false;

    for (&id, node) in &snapshot.nodes {
        let Some(spec) = parse_physics_spec(node)? else {
            continue;
        };
        match spec {
            PigPhysicsSpec::MepClimate {
                rts_config,
                ottv_config,
            } => {
                has_any = true;
                collect_anchor_target_ids(node, &mut watched_nodes);
                climates.insert(
                    id,
                    ParsedClimate {
                        rts_config: *rts_config,
                        ottv_config: ottv_config.map(|cfg| *cfg),
                    },
                );
            }
            PigPhysicsSpec::MepThermalZone {
                zone,
                climate_node,
                max_cooling_load_w,
                max_heating_load_w,
                check_ottv,
            } => {
                has_any = true;
                collect_anchor_target_ids(node, &mut watched_nodes);
                if let Some(cid) = climate_node {
                    watched_nodes.insert(cid);
                }
                zones.push(ParsedThermalZone {
                    pig_id: id,
                    zone: *zone,
                    climate_node,
                    max_cooling_load_w,
                    max_heating_load_w,
                    check_ottv,
                });
            }
            _ => {}
        }
    }

    if !has_any {
        return Ok(MepThermalReport {
            active: false,
            watched_nodes: Vec::new(),
            diagnostics: Vec::new(),
            summary: None,
        });
    }

    let default_rts = RtsConfig::default();
    let first_climate = climates.values().next();
    let mut diagnostics = Vec::new();
    let mut max_peak_cooling_w = 0.0_f64;
    let mut max_heating_load_w = 0.0_f64;
    let mut max_ottv_w_m2: Option<f64> = None;

    for z in &zones {
        let (rts_cfg, ottv_cfg) = match z.climate_node {
            Some(cid) => {
                let c = climates.get(&cid).ok_or(PigError::NodeNotFound(cid))?;
                (&c.rts_config, c.ottv_config.as_ref())
            }
            None => match first_climate {
                Some(c) => (&c.rts_config, c.ottv_config.as_ref()),
                None => (&default_rts, None),
            },
        };

        let load_summary = solve_rts(&z.zone, rts_cfg)?;
        max_peak_cooling_w = max_peak_cooling_w.max(load_summary.peak_total_w);
        max_heating_load_w = max_heating_load_w.max(load_summary.design_heating_load_w);

        if let Some(limit_cool) = z.max_cooling_load_w
            && load_summary.peak_total_w > limit_cool
        {
            diagnostics.push(Diagnostic {
                node: Some(z.pig_id),
                code: "MEPR_COOLING_EXCEEDED".to_owned(),
                message: format!(
                    "zone '{}' peak cooling load {:.1} W exceeds plant capacity {:.1} W",
                    z.zone.name, load_summary.peak_total_w, limit_cool
                ),
                severity: DiagnosticSeverity::Error,
            });
        }

        if let Some(limit_heat) = z.max_heating_load_w
            && load_summary.design_heating_load_w > limit_heat
        {
            diagnostics.push(Diagnostic {
                node: Some(z.pig_id),
                code: "MEPR_HEATING_EXCEEDED".to_owned(),
                message: format!(
                    "zone '{}' design heating load {:.1} W exceeds plant capacity {:.1} W",
                    z.zone.name, load_summary.design_heating_load_w, limit_heat
                ),
                severity: DiagnosticSeverity::Error,
            });
        }

        if z.check_ottv
            && let Some(ottv_rule) = ottv_cfg
            && z.zone.envelope.gross_wall_area_m2()? > 0.0
        {
            let ottv = evaluate_ottv(&z.zone.envelope, ottv_rule)?;
            let prev = max_ottv_w_m2.unwrap_or(0.0);
            max_ottv_w_m2 = Some(prev.max(ottv.total_ottv_w_m2));
            if !ottv.passed {
                diagnostics.push(Diagnostic {
                    node: Some(z.pig_id),
                    code: "MEPR_OTTV_EXCEEDED".to_owned(),
                    message: format!(
                        "zone '{}' OTTV {:.2} W/m^2 exceeds limit {:.2} W/m^2",
                        z.zone.name, ottv.total_ottv_w_m2, ottv.max_ottv_w_m2
                    ),
                    severity: DiagnosticSeverity::Error,
                });
            }
        }
    }

    let summary = if !zones.is_empty() {
        Some(MepThermalSummary {
            zones_checked: zones.len(),
            max_peak_cooling_w,
            max_heating_load_w,
            max_ottv_w_m2,
        })
    } else {
        None
    };

    Ok(MepThermalReport {
        active: true,
        watched_nodes: watched_nodes.into_iter().collect(),
        diagnostics,
        summary,
    })
}

/// Evaluates pressurized MEP pipe networks using `mepr::fluid::solve_pipe_network`.
pub fn verify_mep_hydraulics<R>(
    client: &R::Client,
    snapshot: &PigSnapshot,
    config: &MepHydraulicsEvalConfig,
) -> Result<MepHydraulicsReport, PigError>
where
    R: Runtime<DType = DType>,
    R::Client: TensorOps<R> + ScalarOps<R> + LinearAlgebraAlgorithms<R>,
{
    let piping = collect_piping_specs(snapshot)?;
    if piping.fluid_configs.len() > 1 {
        return Err(PigError::InvalidParameter(
            "snapshot contains multiple MepFluidConfig nodes".to_owned(),
        ));
    }
    let fluid_cfg_opt = piping.fluid_configs.first();
    let all_pipe_nodes = piping.pipe_nodes;
    let all_pipe_links = piping.pipe_links;
    let mut watched_nodes = BTreeSet::new();
    if let Some(cfg) = fluid_cfg_opt
        && let Some(node) = snapshot.nodes.get(&cfg.pig_id)
    {
        collect_anchor_target_ids(node, &mut watched_nodes);
    }

    let fire_claimed_nodes = collect_all_fire_claimed_nodes(
        &piping.systems,
        &piping.heads,
        &all_pipe_nodes,
        &all_pipe_links,
    );
    let hyd_nodes: Vec<&ParsedPipeNode> = all_pipe_nodes
        .values()
        .filter(|pn| pn.system.is_none() && !fire_claimed_nodes.contains(&pn.pig_id))
        .collect();
    let hyd_links: Vec<&ParsedPipeLink> = all_pipe_links
        .values()
        .filter(|pl| {
            pl.system.is_none()
                && !(fire_claimed_nodes.contains(&pl.from_node)
                    && fire_claimed_nodes.contains(&pl.to_node))
        })
        .collect();

    if hyd_nodes.is_empty() && hyd_links.is_empty() {
        return Ok(MepHydraulicsReport {
            active: false,
            watched_nodes: Vec::new(),
            diagnostics: Vec::new(),
            summary: None,
        });
    }

    if !matches!(config.dtype, DType::F64 | DType::F32) || !R::computes_float_dtype(config.dtype) {
        return Err(PigError::MeprFluid(FluidError::UnsupportedDType(
            config.dtype,
        )));
    }
    let mut gga_cfg = GgaConfig::for_dtype(config.dtype)?;
    let (default_min_p, default_max_v) = match fluid_cfg_opt {
        Some(cfg) => {
            if let Some(fl) = &cfg.fluid {
                gga_cfg.fluid = fl.clone();
            }
            gga_cfg.max_iterations = cfg.max_iterations;
            (
                cfg.min_pressure_pa.or(config.default_min_pressure_pa),
                cfg.max_velocity_m_s.or(config.default_max_velocity_m_s),
            )
        }
        None => (
            config.default_min_pressure_pa,
            config.default_max_velocity_m_s,
        ),
    };

    for pn in &hyd_nodes {
        if let Some(node) = snapshot.nodes.get(&pn.pig_id) {
            collect_anchor_target_ids(node, &mut watched_nodes);
        }
    }
    for pl in &hyd_links {
        if let Some(node) = snapshot.nodes.get(&pl.pig_id) {
            collect_anchor_target_ids(node, &mut watched_nodes);
        }
    }

    let (network, maps) = build_pipe_network(snapshot, &hyd_nodes, &hyd_links, &mut watched_nodes)?;
    let fallback_node = hyd_nodes
        .first()
        .map(|n| n.pig_id)
        .or_else(|| fluid_cfg_opt.map(|c| c.pig_id));

    let sol = match solve_pipe_network::<R>(client, &network, &gga_cfg) {
        Ok(sol) => sol,
        Err(FluidError::UnsupportedDType(d)) => {
            return Err(PigError::MeprFluid(FluidError::UnsupportedDType(d)));
        }
        Err(err @ FluidError::DisconnectedNode(fid)) => {
            let err_msg = err.to_string();
            let node = maps.fluid_to_pig_node.get(&fid).copied().or(fallback_node);
            return Ok(MepHydraulicsReport {
                active: true,
                watched_nodes: watched_nodes.into_iter().collect(),
                diagnostics: vec![Diagnostic {
                    node,
                    code: "MEPR_LOW_PRESSURE".to_owned(),
                    message: format!("pipe network hydraulic solve failed: {err_msg}"),
                    severity: DiagnosticSeverity::Error,
                }],
                summary: None,
            });
        }
        Err(
            err @ (FluidError::ConvergenceFailed { .. }
            | FluidError::SingularSystem(_)
            | FluidError::NoFixedHeadNode),
        ) => {
            return Ok(MepHydraulicsReport {
                active: true,
                watched_nodes: watched_nodes.into_iter().collect(),
                diagnostics: vec![Diagnostic {
                    node: fallback_node,
                    code: "MEPR_LOW_PRESSURE".to_owned(),
                    message: format!("pipe network hydraulic solve failed: {err}"),
                    severity: DiagnosticSeverity::Error,
                }],
                summary: None,
            });
        }
        Err(err) => return Err(PigError::MeprFluid(err)),
    };

    let mut diagnostics = Vec::new();
    let mut min_junction_pressure_pa = f64::INFINITY;

    for pn in &hyd_nodes {
        let Some(&fid) = maps.pig_to_fluid_node.get(&pn.pig_id) else {
            continue;
        };
        let p_pa = sol.node_pressure_pa(fid)?;
        let is_junction = matches!(pn.kind, MepPipeNodeKindDto::Junction { .. });
        if is_junction {
            min_junction_pressure_pa = min_junction_pressure_pa.min(p_pa);
        }
        let min_req = pn
            .min_pressure_pa
            .or_else(|| is_junction.then_some(default_min_p).flatten());
        if let Some(req_p) = min_req
            && p_pa < req_p
        {
            diagnostics.push(Diagnostic {
                node: Some(pn.pig_id),
                code: "MEPR_LOW_PRESSURE".to_owned(),
                message: format!(
                    "pipe node {} gauge pressure {:.1} Pa below minimum {:.1} Pa",
                    pn.pig_id, p_pa, req_p
                ),
                severity: DiagnosticSeverity::Error,
            });
        }
    }

    let mut max_velocity_m_s = 0.0_f64;
    for (&lid, &pig_id) in &maps.fluid_to_pig_link {
        let v_abs = sol.link_velocity_m_s(lid)?.abs();
        max_velocity_m_s = max_velocity_m_s.max(v_abs);
        let max_v = all_pipe_links
            .get(&pig_id)
            .and_then(|pl| pl.max_velocity_m_s)
            .or(default_max_v);
        if let Some(limit_v) = max_v
            && v_abs > limit_v
        {
            diagnostics.push(Diagnostic {
                node: Some(pig_id),
                code: "MEPR_HIGH_VELOCITY".to_owned(),
                message: format!(
                    "pipe link {pig_id} velocity {:.3} m/s exceeds maximum {:.3} m/s",
                    v_abs, limit_v
                ),
                severity: DiagnosticSeverity::Error,
            });
        }
    }

    Ok(MepHydraulicsReport {
        active: true,
        watched_nodes: watched_nodes.into_iter().collect(),
        diagnostics,
        summary: Some(MepHydraulicsSummary {
            min_junction_pressure_pa: if min_junction_pressure_pa.is_finite() {
                min_junction_pressure_pa
            } else {
                0.0
            },
            max_velocity_m_s,
            max_residual: sol.max_residual,
        }),
    })
}

/// Evaluates fire sprinkler remote-area hydraulics and water supply using `mepr::fire`.
pub fn verify_fire_sprinkler<R>(
    client: &R::Client,
    snapshot: &PigSnapshot,
    config: &FireSprinklerEvalConfig,
) -> Result<FireSprinklerReport, PigError>
where
    R: Runtime<DType = DType>,
    R::Client: TensorOps<R> + ScalarOps<R> + LinearAlgebraAlgorithms<R>,
{
    if !matches!(config.dtype, DType::F64 | DType::F32) || !R::computes_float_dtype(config.dtype) {
        return Err(PigError::MeprFire(FireError::Fluid(
            FluidError::UnsupportedDType(config.dtype),
        )));
    }
    let base_fire_cfg = FireSolverConfig::for_dtype(config.dtype)?;
    let piping = collect_piping_specs(snapshot)?;
    let all_pipe_nodes = piping.pipe_nodes;
    let all_pipe_links = piping.pipe_links;
    let all_heads = piping.heads;
    let systems = piping.systems;

    if systems.is_empty() && all_heads.is_empty() {
        return Ok(FireSprinklerReport {
            active: false,
            watched_nodes: Vec::new(),
            diagnostics: Vec::new(),
            summary: None,
        });
    }
    if systems.is_empty() {
        return Err(PigError::InvalidParameter(
            "snapshot contains MepSprinklerHead without any MepSprinklerSystem".to_owned(),
        ));
    }

    let mut watched_nodes = BTreeSet::new();
    let mut diagnostics = Vec::new();
    let hazard_pack = HazardPack::builtin_reference()?;
    let single_system = systems.len() == 1;

    let mut min_head_pressure_bar = f64::INFINITY;
    let mut max_total_demand_l_min = 0.0_f64;
    let mut required_supply_head_m: Option<f64> = None;
    let mut systems_evaluated = 0_usize;

    for sys in &systems {
        if let Some(node) = snapshot.nodes.get(&sys.pig_id) {
            collect_anchor_target_ids(node, &mut watched_nodes);
        }

        let sys_heads = collect_system_heads(sys, &all_heads, single_system, &mut watched_nodes);
        let sys_node_ids =
            collect_system_node_ids(sys, &all_pipe_nodes, &all_pipe_links, &sys_heads);

        let mut sys_nodes = Vec::with_capacity(sys_node_ids.len());
        for nid in &sys_node_ids {
            let pn = all_pipe_nodes
                .get(nid)
                .ok_or(PigError::NodeNotFound(*nid))?;
            if let Some(node) = snapshot.nodes.get(nid) {
                collect_anchor_target_ids(node, &mut watched_nodes);
            }
            sys_nodes.push(pn);
        }

        let sys_links = collect_system_links(
            sys,
            &all_pipe_links,
            &sys_node_ids,
            snapshot,
            &mut watched_nodes,
        );

        let (pipe_net, maps) =
            build_pipe_network(snapshot, &sys_nodes, &sys_links, &mut watched_nodes)?;

        let hazard = match (&sys.custom_hazard, &sys.hazard_class_id) {
            (Some(custom), _) => {
                custom.validate()?;
                custom.clone()
            }
            (None, Some(class_id)) => hazard_pack.require_class(class_id)?.clone(),
            (None, None) => hazard_pack.require_class("light_hazard")?.clone(),
        };

        let mut mepr_heads = Vec::with_capacity(sys_heads.len());
        let mut fluid_node_to_head_pig: BTreeMap<FluidNodeId, NodeId> = BTreeMap::new();
        for head in &sys_heads {
            if let Some(node) = snapshot.nodes.get(&head.pig_id) {
                collect_anchor_target_ids(node, &mut watched_nodes);
            }
            if head.coverage_area_m2 > hazard.max_coverage_per_head_m2 {
                diagnostics.push(Diagnostic {
                    node: Some(head.pig_id),
                    code: "MEPR_SPRINKLER_COVERAGE_EXCEEDED".to_owned(),
                    message: format!(
                        "sprinkler head {} coverage {:.2} m^2 exceeds hazard '{}' limit {:.2} m^2",
                        head.pig_id,
                        head.coverage_area_m2,
                        hazard.id,
                        hazard.max_coverage_per_head_m2
                    ),
                    severity: DiagnosticSeverity::Error,
                });
            }
            let fluid_node_id = *maps
                .pig_to_fluid_node
                .get(&head.pipe_node)
                .ok_or(PigError::NodeNotFound(head.pipe_node))?;
            fluid_node_to_head_pig.insert(fluid_node_id, head.pig_id);
            mepr_heads.push(SprinklerHead::new(
                fluid_node_id,
                head.k_factor_metric,
                head.coverage_area_m2,
                head.min_pressure_bar,
            )?);
        }

        let supply_fluid_id = *maps
            .pig_to_fluid_node
            .get(&sys.supply_node)
            .ok_or(PigError::NodeNotFound(sys.supply_node))?;

        let mut sprinkler_sys =
            SprinklerSystem::new(pipe_net, supply_fluid_id, mepr_heads, hazard)?;
        if let Some(hose_pig_id) = sys.hose_allowance_node {
            let hose_fluid_id = *maps
                .pig_to_fluid_node
                .get(&hose_pig_id)
                .ok_or(PigError::NodeNotFound(hose_pig_id))?;
            sprinkler_sys = sprinkler_sys.with_hose_allowance_node(hose_fluid_id)?;
        }

        let mut fire_cfg = base_fire_cfg.clone();
        if let Some(fl) = &sys.fluid {
            fire_cfg.gga.fluid = fl.clone();
        }

        let eval_opt: Option<SupplyEvaluation> = match sys.supply_head_m {
            Some(h_avail) => {
                match evaluate_supply_curve::<R>(client, &sprinkler_sys, h_avail, &fire_cfg) {
                    Ok(eval) => Some(eval),
                    Err(FireError::Fluid(FluidError::UnsupportedDType(d))) => {
                        return Err(PigError::MeprFire(FireError::Fluid(
                            FluidError::UnsupportedDType(d),
                        )));
                    }
                    Err(FireError::InsufficientPressure(msg) | FireError::DidNotConverge(msg)) => {
                        diagnostics.push(Diagnostic {
                            node: Some(sys.pig_id),
                            code: "MEPR_SPRINKLER_PRESSURE_FAIL".to_owned(),
                            message: msg,
                            severity: DiagnosticSeverity::Error,
                        });
                        None
                    }
                    Err(err) => return Err(PigError::MeprFire(err)),
                }
            }
            None => match solve_sprinkler_system::<R>(client, &sprinkler_sys, &fire_cfg) {
                Ok(sol) => {
                    required_supply_head_m = Some(
                        required_supply_head_m.map_or(sol.required_supply_head_m, |prev| {
                            prev.max(sol.required_supply_head_m)
                        }),
                    );
                    systems_evaluated += 1;
                    max_total_demand_l_min = max_total_demand_l_min.max(sol.total_demand_l_min);
                    for hr in &sol.head_results {
                        min_head_pressure_bar = min_head_pressure_bar.min(hr.pressure_bar);
                    }
                    None
                }
                Err(FireError::Fluid(FluidError::UnsupportedDType(d))) => {
                    return Err(PigError::MeprFire(FireError::Fluid(
                        FluidError::UnsupportedDType(d),
                    )));
                }
                Err(FireError::InsufficientPressure(msg) | FireError::DidNotConverge(msg)) => {
                    diagnostics.push(Diagnostic {
                        node: Some(sys.pig_id),
                        code: "MEPR_SPRINKLER_PRESSURE_FAIL".to_owned(),
                        message: msg,
                        severity: DiagnosticSeverity::Error,
                    });
                    None
                }
                Err(err) => return Err(PigError::MeprFire(err)),
            },
        };

        if let Some(eval) = eval_opt {
            systems_evaluated += 1;
            max_total_demand_l_min = max_total_demand_l_min.max(eval.total_demand_l_min);
            let mut emitted_head_fail = false;
            for hr in &eval.head_results {
                min_head_pressure_bar = min_head_pressure_bar.min(hr.pressure_bar);
                if !hr.meets_minimum {
                    let head_pig = fluid_node_to_head_pig
                        .get(&hr.node_id)
                        .copied()
                        .unwrap_or(sys.pig_id);
                    diagnostics.push(Diagnostic {
                        node: Some(head_pig),
                        code: "MEPR_SPRINKLER_PRESSURE_FAIL".to_owned(),
                        message: format!(
                            "sprinkler head {} pressure {:.3} bar (density {:.2} mm/min) below requirement at supply head {:.2} m",
                            head_pig, hr.pressure_bar, hr.delivered_density_mm_min, eval.supply_head_m
                        ),
                        severity: DiagnosticSeverity::Error,
                    });
                    emitted_head_fail = true;
                }
            }
            if !eval.passed && !emitted_head_fail {
                let limiting_pig = fluid_node_to_head_pig
                    .get(&eval.limiting_head)
                    .copied()
                    .unwrap_or(sys.pig_id);
                diagnostics.push(Diagnostic {
                    node: Some(limiting_pig),
                    code: "MEPR_SPRINKLER_PRESSURE_FAIL".to_owned(),
                    message: format!(
                        "sprinkler system {} fails at limiting head {} (margin {:.4} bar)",
                        sys.pig_id, limiting_pig, eval.pressure_margin_bar
                    ),
                    severity: DiagnosticSeverity::Error,
                });
            }
        }
    }

    let summary = if systems_evaluated > 0 {
        Some(FireSprinklerSummary {
            systems_checked: systems_evaluated,
            min_head_pressure_bar: if min_head_pressure_bar.is_finite() {
                min_head_pressure_bar
            } else {
                0.0
            },
            max_total_demand_l_min,
            required_supply_head_m,
        })
    } else {
        None
    };

    Ok(FireSprinklerReport {
        active: true,
        watched_nodes: watched_nodes.into_iter().collect(),
        diagnostics,
        summary,
    })
}

fn collect_piping_specs(snapshot: &PigSnapshot) -> Result<CollectedPiping, PigError> {
    let mut fluid_configs = Vec::new();
    let mut pipe_nodes = BTreeMap::new();
    let mut pipe_links = BTreeMap::new();
    let mut heads = BTreeMap::new();
    let mut systems = Vec::new();

    for (&id, node) in &snapshot.nodes {
        let Some(spec) = parse_physics_spec(node)? else {
            continue;
        };
        match spec {
            PigPhysicsSpec::MepFluidConfig {
                fluid,
                max_iterations,
                min_pressure_pa,
                max_velocity_m_s,
            } => {
                fluid_configs.push(ParsedFluidConfig {
                    pig_id: id,
                    fluid,
                    max_iterations,
                    min_pressure_pa,
                    max_velocity_m_s,
                });
            }
            PigPhysicsSpec::MepPipeNode {
                system,
                kind,
                min_pressure_pa,
            } => {
                pipe_nodes.insert(
                    id,
                    ParsedPipeNode {
                        pig_id: id,
                        system,
                        kind,
                        min_pressure_pa,
                    },
                );
            }
            PigPhysicsSpec::MepPipeLink {
                system,
                from_node,
                to_node,
                kind,
                max_velocity_m_s,
            } => {
                pipe_links.insert(
                    id,
                    ParsedPipeLink {
                        pig_id: id,
                        system,
                        from_node,
                        to_node,
                        kind,
                        max_velocity_m_s,
                    },
                );
            }
            PigPhysicsSpec::MepSprinklerHead {
                system,
                pipe_node,
                k_factor_metric,
                coverage_area_m2,
                min_pressure_bar,
            } => {
                heads.insert(
                    id,
                    ParsedSprinklerHead {
                        pig_id: id,
                        system,
                        pipe_node,
                        k_factor_metric,
                        coverage_area_m2,
                        min_pressure_bar,
                    },
                );
            }
            PigPhysicsSpec::MepSprinklerSystem {
                supply_node,
                supply_head_m,
                hazard_class_id,
                custom_hazard,
                hose_allowance_node,
                pipe_nodes: sys_pipe_nodes,
                pipe_links: sys_pipe_links,
                heads: sys_heads,
                fluid,
            } => {
                systems.push(ParsedSprinklerSystem {
                    pig_id: id,
                    supply_node,
                    supply_head_m,
                    hazard_class_id,
                    custom_hazard,
                    hose_allowance_node,
                    pipe_nodes: sys_pipe_nodes,
                    pipe_links: sys_pipe_links,
                    heads: sys_heads,
                    fluid,
                });
            }
            _ => {}
        }
    }

    Ok(CollectedPiping {
        fluid_configs,
        pipe_nodes,
        pipe_links,
        heads,
        systems,
    })
}

fn collect_all_fire_claimed_nodes(
    systems: &[ParsedSprinklerSystem],
    heads: &BTreeMap<NodeId, ParsedSprinklerHead>,
    all_pipe_nodes: &BTreeMap<NodeId, ParsedPipeNode>,
    all_pipe_links: &BTreeMap<NodeId, ParsedPipeLink>,
) -> BTreeSet<NodeId> {
    let mut claimed = BTreeSet::new();
    for sys in systems {
        claimed.insert(sys.supply_node);
        if let Some(hose) = sys.hose_allowance_node {
            claimed.insert(hose);
        }
        claimed.extend(sys.pipe_nodes.iter().copied());
        for lid in &sys.pipe_links {
            if let Some(pl) = all_pipe_links.get(lid) {
                claimed.insert(pl.from_node);
                claimed.insert(pl.to_node);
            }
        }
    }
    for pn in all_pipe_nodes.values() {
        if pn.system.is_some() {
            claimed.insert(pn.pig_id);
        }
    }
    for pl in all_pipe_links.values() {
        if pl.system.is_some() {
            claimed.insert(pl.from_node);
            claimed.insert(pl.to_node);
        }
    }
    for h in heads.values() {
        if h.system.is_some() || systems.len() == 1 {
            claimed.insert(h.pipe_node);
        }
    }
    claimed
}

fn collect_system_heads<'a>(
    sys: &ParsedSprinklerSystem,
    all_heads: &'a BTreeMap<NodeId, ParsedSprinklerHead>,
    single_system: bool,
    watched_nodes: &mut BTreeSet<NodeId>,
) -> Vec<&'a ParsedSprinklerHead> {
    let explicit: BTreeSet<NodeId> = sys.heads.iter().copied().collect();
    let mut out = Vec::new();
    for head in all_heads.values() {
        let belongs = head.system == Some(sys.pig_id)
            || explicit.contains(&head.pig_id)
            || (single_system && head.system.is_none());
        if belongs {
            watched_nodes.insert(head.pig_id);
            out.push(head);
        }
    }
    out
}

fn collect_system_node_ids(
    sys: &ParsedSprinklerSystem,
    all_pipe_nodes: &BTreeMap<NodeId, ParsedPipeNode>,
    all_pipe_links: &BTreeMap<NodeId, ParsedPipeLink>,
    sys_heads: &[&ParsedSprinklerHead],
) -> BTreeSet<NodeId> {
    let mut ids = BTreeSet::new();
    ids.insert(sys.supply_node);
    if let Some(hose) = sys.hose_allowance_node {
        ids.insert(hose);
    }
    ids.extend(sys.pipe_nodes.iter().copied());
    for lid in &sys.pipe_links {
        if let Some(pl) = all_pipe_links.get(lid) {
            ids.insert(pl.from_node);
            ids.insert(pl.to_node);
        }
    }
    for h in sys_heads {
        ids.insert(h.pipe_node);
    }
    for pn in all_pipe_nodes.values() {
        if pn.system == Some(sys.pig_id) {
            ids.insert(pn.pig_id);
        }
    }
    for pl in all_pipe_links.values() {
        if pl.system == Some(sys.pig_id) {
            ids.insert(pl.from_node);
            ids.insert(pl.to_node);
        }
    }
    ids
}

fn collect_system_links<'a>(
    sys: &ParsedSprinklerSystem,
    all_pipe_links: &'a BTreeMap<NodeId, ParsedPipeLink>,
    sys_node_ids: &BTreeSet<NodeId>,
    snapshot: &PigSnapshot,
    watched_nodes: &mut BTreeSet<NodeId>,
) -> Vec<&'a ParsedPipeLink> {
    let explicit: BTreeSet<NodeId> = sys.pipe_links.iter().copied().collect();
    let mut out = Vec::new();
    for pl in all_pipe_links.values() {
        let belongs = pl.system == Some(sys.pig_id)
            || explicit.contains(&pl.pig_id)
            || (pl.system.is_none()
                && sys_node_ids.contains(&pl.from_node)
                && sys_node_ids.contains(&pl.to_node));
        if belongs {
            if let Some(node) = snapshot.nodes.get(&pl.pig_id) {
                collect_anchor_target_ids(node, watched_nodes);
            }
            out.push(pl);
        }
    }
    out
}

fn build_pipe_network(
    snapshot: &PigSnapshot,
    pipe_nodes: &[&ParsedPipeNode],
    pipe_links: &[&ParsedPipeLink],
    watched_nodes: &mut BTreeSet<NodeId>,
) -> Result<(PipeNetwork, PipeNetworkMaps), PigError> {
    let mut network = PipeNetwork::new();
    let mut pig_to_fluid_node = BTreeMap::new();
    let mut fluid_to_pig_node = BTreeMap::new();
    let mut fluid_to_pig_link = BTreeMap::new();

    for (idx, pn) in pipe_nodes.iter().enumerate() {
        let fid = FluidNodeId(u32::try_from(idx + 1).map_err(|_| {
            PigError::InvalidParameter("MEP pipe node count exceeds u32".to_owned())
        })?);
        let pig_node = snapshot
            .nodes
            .get(&pn.pig_id)
            .ok_or(PigError::NodeNotFound(pn.pig_id))?;
        let kind: FluidNodeKind = pn.kind.resolve_to_mepr(snapshot, pig_node)?;
        network.add_node(fid, kind)?;
        pig_to_fluid_node.insert(pn.pig_id, fid);
        fluid_to_pig_node.insert(fid, pn.pig_id);
    }

    for (idx, pl) in pipe_links.iter().enumerate() {
        watched_nodes.insert(pl.from_node);
        watched_nodes.insert(pl.to_node);
        let lid = LinkId(u32::try_from(idx + 1).map_err(|_| {
            PigError::InvalidParameter("MEP pipe link count exceeds u32".to_owned())
        })?);
        let from_fid = *pig_to_fluid_node
            .get(&pl.from_node)
            .ok_or(PigError::NodeNotFound(pl.from_node))?;
        let to_fid = *pig_to_fluid_node
            .get(&pl.to_node)
            .ok_or(PigError::NodeNotFound(pl.to_node))?;
        let link_kind: LinkKind = pl.kind.try_into()?;
        network.add_link(lid, from_fid, to_fid, link_kind)?;
        fluid_to_pig_link.insert(lid, pl.pig_id);
    }

    Ok((
        network,
        PipeNetworkMaps {
            pig_to_fluid_node,
            fluid_to_pig_node,
            fluid_to_pig_link,
        },
    ))
}
