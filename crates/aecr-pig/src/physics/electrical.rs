//! Electrical AC power flow, IEC 60909 short-circuit, and cable sizing verification (`electr`).

use std::collections::{BTreeMap, BTreeSet};

use electr::core::{
    Branch, BranchId, BranchKind, Bus, BusId, BusKind, Generator, GeneratorId, Load, LoadId,
    PowerNetwork,
};
use electr::fault::{FaultOptions, FaultResult, VoltageFactorMode, calculate_all_buses_3ph};
use electr::flow::{BranchFlowResult, FlowError, PowerFlowOptions, solve_newton_raphson};
use electr::protect::{
    CableCatalog, CableSizingInput, CableSpec, InstallationMethod, ProtectError, evaluate_cable,
};
use numr::algorithm::linalg::LinearAlgebraAlgorithms;
use numr::dtype::DType;
use numr::ops::{ScalarOps, TensorOps};
use numr::runtime::Runtime;

use crate::error::PigError;
use crate::graph::PigSnapshot;
use crate::ids::NodeId;
use crate::physics::schema::{
    ElectricalGeneratorSpec, ElectricalVoltageFactor, PigPhysicsSpec, collect_anchor_target_ids,
    derive_cable_line_pu, parse_physics_spec,
};
use crate::verify::{Diagnostic, DiagnosticSeverity};

/// Configuration options controlling electrical Tier 2 power flow, fault, and cable checks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ElectricalEvalConfig {
    /// Floating-point precision on `numr::Runtime` (`DType::F64` or `DType::F32`).
    pub dtype: DType,
    /// Fallback system MVA base when no [`PigPhysicsSpec::ElectricalNetworkConfig`] node exists.
    pub default_base_mva: f64,
    /// Fallback nominal system frequency in Hz when no config node exists.
    pub default_freq_hz: f64,
    /// Fallback maximum Newton-Raphson iterations.
    pub default_max_pf_iters: usize,
    /// Optional per-unit mismatch tolerance override (`None` selects `1e-8` for F64, `1e-5` for F32).
    pub default_pf_tol_pu: Option<f64>,
}

impl Default for ElectricalEvalConfig {
    fn default() -> Self {
        Self {
            dtype: DType::F64,
            default_base_mva: 10.0,
            default_freq_hz: 50.0,
            default_max_pf_iters: 50,
            default_pf_tol_pu: None,
        }
    }
}

/// Quantitative summary produced by an electrical Tier 2 verification pass.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ElectricalSummary {
    /// Minimum steady-state bus voltage magnitude in per-unit.
    pub min_v_mag_pu: f64,
    /// Maximum steady-state bus voltage magnitude in per-unit.
    pub max_v_mag_pu: f64,
    /// Maximum branch thermal loading percentage across all rated branches.
    pub max_branch_loading_pct: f64,
    /// Maximum three-phase initial symmetrical fault current `I''_k` in kA (when computed).
    pub max_fault_ka: Option<f64>,
    /// Maximum cable voltage drop percentage across evaluated feeders.
    pub max_cable_v_drop_pct: f64,
    /// Total active power losses across all in-service branches in MW.
    pub total_loss_mw: f64,
}

/// Complete output of [`verify_electrical`].
#[derive(Debug, Clone, PartialEq)]
pub struct ElectricalReport {
    /// `true` when the snapshot contains at least one electrical spec node.
    pub active: bool,
    /// Sorted PIG [`NodeId`]s watched by [`crate::verify::CheckKind::ElectricalPower`].
    pub watched_nodes: Vec<NodeId>,
    /// Diagnostics emitted during AC power flow, IEC 60909 fault, and cable sizing checks.
    pub diagnostics: Vec<Diagnostic>,
    /// Quantitative summary when AC power flow converged cleanly.
    pub summary: Option<ElectricalSummary>,
}

struct ParsedNetConfig {
    pig_id: NodeId,
    name: String,
    base_mva: f64,
    freq_hz: f64,
    max_iterations: usize,
    tolerance_pu: Option<f64>,
    enforce_q_limits: bool,
    voltage_factor: ElectricalVoltageFactor,
}

struct ParsedPanel {
    pig_id: NodeId,
    name: String,
    kind: BusKind,
    base_kv: f64,
    v_mag_pu: f64,
    v_ang_rad: f64,
    v_min_pu: f64,
    v_max_pu: f64,
    shunt_g_pu: f64,
    shunt_b_pu: f64,
    load_mw: f64,
    load_mvar: f64,
    diversity_factor: f64,
    breaking_capacity_ka: Option<f64>,
    generator: Option<ElectricalGeneratorSpec>,
}

struct ParsedTransformer {
    pig_id: NodeId,
    from_panel: NodeId,
    to_panel: NodeId,
    r_pu: f64,
    x_pu: f64,
    r0_pu: Option<f64>,
    x0_pu: Option<f64>,
    tap_ratio: f64,
    phase_shift_rad: f64,
    rating_mva: f64,
    vector_group: String,
    in_service: bool,
}

struct ParsedCircuit {
    pig_id: NodeId,
    from_panel: NodeId,
    to_panel: NodeId,
    length_m: f64,
    cable_spec: Option<CableSpec>,
    cable_code: Option<String>,
    n_parallel: usize,
    is_three_phase: bool,
    cos_phi: f64,
    k_temp: f64,
    k_group: f64,
    max_v_drop_pct: f64,
    installation: InstallationMethod,
    t_clear_s: Option<f64>,
    design_current_a: Option<f64>,
    r_pu: Option<f64>,
    x_pu: Option<f64>,
    b_charging_pu: f64,
    r0_pu: Option<f64>,
    x0_pu: Option<f64>,
    rating_mva: Option<f64>,
    in_service: bool,
}

struct ParsedLoad {
    panel: NodeId,
    p_mw: f64,
    q_mvar: f64,
    diversity_factor: f64,
}

struct CircuitCheckRecord {
    pig_id: NodeId,
    branch_id: BranchId,
    from_bus: BusId,
    to_bus: BusId,
    to_base_kv: f64,
    spec: CableSpec,
    length_m: f64,
    n_parallel: usize,
    is_three_phase: bool,
    cos_phi: f64,
    k_temp: f64,
    k_group: f64,
    max_v_drop_pct: f64,
    installation: InstallationMethod,
    t_clear_s: Option<f64>,
    design_current_a: Option<f64>,
    in_service: bool,
}

struct CollectedElectrical {
    watched_nodes: BTreeSet<NodeId>,
    net_cfg: Option<ParsedNetConfig>,
    panels: Vec<ParsedPanel>,
    transformers: Vec<ParsedTransformer>,
    circuits: Vec<ParsedCircuit>,
    loads: Vec<ParsedLoad>,
    has_any_spec: bool,
}

/// Evaluates electrical panels, transformers, circuits, and loads in `snapshot`.
pub fn verify_electrical<R>(
    client: &R::Client,
    snapshot: &PigSnapshot,
    config: &ElectricalEvalConfig,
) -> Result<ElectricalReport, PigError>
where
    R: Runtime<DType = DType>,
    R::Client: TensorOps<R> + ScalarOps<R> + LinearAlgebraAlgorithms<R>,
{
    let mut collected = collect_electrical(snapshot)?;
    if !collected.has_any_spec {
        return Ok(ElectricalReport {
            active: false,
            watched_nodes: Vec::new(),
            diagnostics: Vec::new(),
            summary: None,
        });
    }

    if !matches!(config.dtype, DType::F64 | DType::F32) || !R::computes_float_dtype(config.dtype) {
        return Err(PigError::ElectrFlow(FlowError::UnsupportedDType(
            config.dtype,
        )));
    }

    let mut watched_nodes = std::mem::take(&mut collected.watched_nodes);
    let built = build_power_network(&collected, config, &mut watched_nodes)?;
    let fallback_node = collected
        .net_cfg
        .as_ref()
        .map(|c| c.pig_id)
        .or_else(|| collected.panels.first().map(|p| p.pig_id));

    let pf_res =
        match solve_newton_raphson::<R>(client, &built.network, config.dtype, &built.pf_options) {
            Ok(res) => res,
            Err(FlowError::UnsupportedDType(d)) => {
                return Err(PigError::ElectrFlow(FlowError::UnsupportedDType(d)));
            }
            Err(err) => {
                return Ok(ElectricalReport {
                    active: true,
                    watched_nodes: watched_nodes.into_iter().collect(),
                    diagnostics: vec![Diagnostic {
                        node: fallback_node,
                        code: "ELECTR_FLOW_DIVERGED".to_owned(),
                        message: format!("AC power flow failed: {err}"),
                        severity: DiagnosticSeverity::Error,
                    }],
                    summary: None,
                });
            }
        };

    if !pf_res.converged {
        return Ok(ElectricalReport {
            active: true,
            watched_nodes: watched_nodes.into_iter().collect(),
            diagnostics: vec![Diagnostic {
                node: fallback_node,
                code: "ELECTR_FLOW_DIVERGED".to_owned(),
                message: format!(
                    "AC power flow did not converge (mismatch {:.3e} pu)",
                    pf_res.max_mismatch_pu
                ),
                severity: DiagnosticSeverity::Error,
            }],
            summary: None,
        });
    }

    let mut diagnostics = Vec::new();
    let mut min_v_mag_pu = f64::INFINITY;
    let mut max_v_mag_pu = 0.0_f64;
    let mut bus_v_pu_map: BTreeMap<BusId, f64> = BTreeMap::new();

    for bus_res in &pf_res.buses {
        bus_v_pu_map.insert(bus_res.bus_id, bus_res.v_mag_pu);
        min_v_mag_pu = min_v_mag_pu.min(bus_res.v_mag_pu);
        max_v_mag_pu = max_v_mag_pu.max(bus_res.v_mag_pu);
        if let Some(panel) = built.bus_to_panel.get(&bus_res.bus_id)
            && (bus_res.v_mag_pu < panel.v_min_pu || bus_res.v_mag_pu > panel.v_max_pu)
        {
            diagnostics.push(Diagnostic {
                node: Some(panel.pig_id),
                code: "ELECTR_BUS_VOLTAGE_VIOLATION".to_owned(),
                message: format!(
                    "panel {} ({}) voltage {:.4} pu outside [{:.4}, {:.4}] pu",
                    panel.pig_id, panel.name, bus_res.v_mag_pu, panel.v_min_pu, panel.v_max_pu
                ),
                severity: DiagnosticSeverity::Error,
            });
        }
    }

    let mut max_branch_loading_pct = 0.0_f64;
    let mut branch_flow_map: BTreeMap<BranchId, BranchFlowResult> = BTreeMap::new();
    for &br_res in &pf_res.branches {
        branch_flow_map.insert(br_res.branch_id, br_res);
        max_branch_loading_pct = max_branch_loading_pct.max(br_res.loading_pct);
        if let Some(&(pig_id, rating_mva)) = built.branch_meta.get(&br_res.branch_id)
            && rating_mva > 0.0
            && (br_res.loading_pct > 100.0 + 1.0e-9
                || br_res.s_max_mva > rating_mva * (1.0 + 1.0e-9))
        {
            diagnostics.push(Diagnostic {
                node: Some(pig_id),
                code: "ELECTR_BRANCH_OVERLOAD".to_owned(),
                message: format!(
                    "branch {pig_id} loading {:.1}% ({:.4} MVA > {:.4} MVA rating)",
                    br_res.loading_pct, br_res.s_max_mva, rating_mva
                ),
                severity: DiagnosticSeverity::Error,
            });
        }
    }

    let needs_fault = built.any_breaking_check
        || built.circuit_checks.iter().any(|c| c.t_clear_s.is_some())
        || !built.network.generators.is_empty();
    let mut fault_by_bus: BTreeMap<BusId, FaultResult> = BTreeMap::new();
    let mut max_fault_ka: Option<f64> = None;

    if needs_fault {
        match calculate_all_buses_3ph::<R>(client, &built.network, &built.fault_options) {
            Ok(fault_results) => {
                let mut peak_ka = 0.0_f64;
                for fr in fault_results {
                    peak_ka = peak_ka.max(fr.i_k_double_prime_ka);
                    if let Some(panel) = built.bus_to_panel.get(&fr.bus_id)
                        && let Some(breaking_ka) = panel.breaking_capacity_ka
                        && fr.i_k_double_prime_ka > breaking_ka
                    {
                        diagnostics.push(Diagnostic {
                            node: Some(panel.pig_id),
                            code: "ELECTR_FAULT_EXCEEDS_BREAKING".to_owned(),
                            message: format!(
                                "panel {} ({}) 3-phase fault current {:.3} kA exceeds breaking capacity {:.3} kA",
                                panel.pig_id, panel.name, fr.i_k_double_prime_ka, breaking_ka
                            ),
                            severity: DiagnosticSeverity::Error,
                        });
                    }
                    fault_by_bus.insert(fr.bus_id, fr);
                }
                max_fault_ka = Some(peak_ka);
            }
            Err(electr::fault::FaultError::UnsupportedDType(d)) => {
                return Err(PigError::ElectrFault(
                    electr::fault::FaultError::UnsupportedDType(d),
                ));
            }
            Err(err) => {
                diagnostics.push(Diagnostic {
                    node: fallback_node,
                    code: "ELECTR_FLOW_DIVERGED".to_owned(),
                    message: format!("IEC 60909 short-circuit analysis failed: {err}"),
                    severity: DiagnosticSeverity::Error,
                });
            }
        }
    }

    let mut max_cable_v_drop_pct = 0.0_f64;
    for chk in &built.circuit_checks {
        if !chk.in_service {
            continue;
        }
        let Some(br_flow) = branch_flow_map.get(&chk.branch_id) else {
            continue;
        };
        let v_to_pu = bus_v_pu_map.get(&chk.to_bus).copied().unwrap_or(1.0);
        let v_ll_v = chk.to_base_kv * 1000.0;
        let s_mva = br_flow
            .p_to_mw
            .hypot(br_flow.q_to_mvar)
            .max(br_flow.p_from_mw.hypot(br_flow.q_from_mvar));
        let i_flow_a = if v_to_pu > 1.0e-6 && v_ll_v > 0.0 {
            let phase_denom = if chk.is_three_phase {
                3.0_f64.sqrt() * v_to_pu * v_ll_v
            } else {
                v_to_pu * v_ll_v
            };
            (s_mva * 1.0e6) / phase_denom
        } else {
            0.0
        };
        let i_b_a = chk.design_current_a.unwrap_or(i_flow_a);
        if i_b_a <= 1.0e-9 {
            continue;
        }

        let (i_sc_a, t_clear_s) = match chk.t_clear_s {
            Some(t_clear) => match fault_by_bus
                .get(&chk.from_bus)
                .or_else(|| fault_by_bus.get(&chk.to_bus))
            {
                Some(fr) => (Some(fr.i_k_double_prime_ka * 1000.0), Some(t_clear)),
                None => (None, None),
            },
            None => (None, None),
        };

        let sizing_input = CableSizingInput {
            i_b_a,
            length_m: chk.length_m,
            v_ll_v,
            is_three_phase: chk.is_three_phase,
            cos_phi: chk.cos_phi,
            k_temp: chk.k_temp,
            k_group: chk.k_group,
            max_v_drop_pct: chk.max_v_drop_pct,
            i_sc_a,
            t_clear_s,
            material: Some(chk.spec.material),
            insulation: Some(chk.spec.insulation),
            installation: chk.installation,
            max_parallel: chk.n_parallel,
        };
        let eval_res = evaluate_cable(&sizing_input, &chk.spec, chk.n_parallel)?;
        max_cable_v_drop_pct = max_cable_v_drop_pct.max(eval_res.v_drop_pct);
        if !eval_res.passed {
            diagnostics.push(Diagnostic {
                node: Some(chk.pig_id),
                code: "ELECTR_CABLE_FAIL".to_owned(),
                message: format!(
                    "circuit {} cable '{}' ({}x{:.1} mm^2) fails IEC 60364 check: I_b={:.1} A vs I_z={:.1} A, dV={:.2}% (limit {:.2}%)",
                    chk.pig_id,
                    chk.spec.code,
                    chk.n_parallel,
                    chk.spec.area_mm2,
                    i_b_a,
                    eval_res.i_z_derated_a,
                    eval_res.v_drop_pct,
                    chk.max_v_drop_pct
                ),
                severity: DiagnosticSeverity::Error,
            });
        }
    }

    let summary = Some(ElectricalSummary {
        min_v_mag_pu: if min_v_mag_pu.is_finite() {
            min_v_mag_pu
        } else {
            1.0
        },
        max_v_mag_pu,
        max_branch_loading_pct,
        max_fault_ka,
        max_cable_v_drop_pct,
        total_loss_mw: pf_res.total_loss_mw,
    });

    Ok(ElectricalReport {
        active: true,
        watched_nodes: watched_nodes.into_iter().collect(),
        diagnostics,
        summary,
    })
}

fn collect_electrical(snapshot: &PigSnapshot) -> Result<CollectedElectrical, PigError> {
    let mut watched_nodes = BTreeSet::new();
    let mut net_cfg: Option<ParsedNetConfig> = None;
    let mut panels = Vec::new();
    let mut transformers = Vec::new();
    let mut circuits = Vec::new();
    let mut loads = Vec::new();
    let mut has_any_spec = false;

    for (&id, node) in &snapshot.nodes {
        let Some(spec) = parse_physics_spec(node)? else {
            continue;
        };
        match spec {
            PigPhysicsSpec::ElectricalNetworkConfig {
                name,
                base_mva,
                freq_hz,
                max_iterations,
                tolerance_pu,
                enforce_q_limits,
                voltage_factor,
            } => {
                has_any_spec = true;
                collect_anchor_target_ids(node, &mut watched_nodes);
                if net_cfg.is_some() {
                    return Err(PigError::InvalidParameter(
                        "snapshot contains multiple ElectricalNetworkConfig nodes".to_owned(),
                    ));
                }
                net_cfg = Some(ParsedNetConfig {
                    pig_id: id,
                    name,
                    base_mva,
                    freq_hz,
                    max_iterations,
                    tolerance_pu,
                    enforce_q_limits,
                    voltage_factor,
                });
            }
            PigPhysicsSpec::ElectricalPanel {
                kind,
                base_kv,
                v_mag_pu,
                v_ang_rad,
                v_min_pu,
                v_max_pu,
                shunt_g_pu,
                shunt_b_pu,
                load_mw,
                load_mvar,
                diversity_factor,
                breaking_capacity_ka,
                generator,
            } => {
                has_any_spec = true;
                collect_anchor_target_ids(node, &mut watched_nodes);
                if let Some(cap) = breaking_capacity_ka
                    && (!cap.is_finite() || cap <= 0.0)
                {
                    return Err(PigError::InvalidParameter(format!(
                        "panel {id} breaking_capacity_ka must be finite and > 0, got {cap}"
                    )));
                }
                panels.push(ParsedPanel {
                    pig_id: id,
                    name: node.name.clone(),
                    kind,
                    base_kv,
                    v_mag_pu,
                    v_ang_rad,
                    v_min_pu,
                    v_max_pu,
                    shunt_g_pu,
                    shunt_b_pu,
                    load_mw,
                    load_mvar,
                    diversity_factor,
                    breaking_capacity_ka,
                    generator,
                });
            }
            PigPhysicsSpec::ElectricalTransformer {
                from_panel,
                to_panel,
                r_pu,
                x_pu,
                r0_pu,
                x0_pu,
                tap_ratio,
                phase_shift_rad,
                rating_mva,
                vector_group,
                in_service,
            } => {
                has_any_spec = true;
                collect_anchor_target_ids(node, &mut watched_nodes);
                transformers.push(ParsedTransformer {
                    pig_id: id,
                    from_panel,
                    to_panel,
                    r_pu,
                    x_pu,
                    r0_pu,
                    x0_pu,
                    tap_ratio,
                    phase_shift_rad,
                    rating_mva,
                    vector_group,
                    in_service,
                });
            }
            PigPhysicsSpec::ElectricalCircuit {
                from_panel,
                to_panel,
                length_m,
                cable_spec,
                cable_code,
                n_parallel,
                is_three_phase,
                cos_phi,
                k_temp,
                k_group,
                max_v_drop_pct,
                installation,
                t_clear_s,
                design_current_a,
                r_pu,
                x_pu,
                b_charging_pu,
                r0_pu,
                x0_pu,
                rating_mva,
                in_service,
            } => {
                has_any_spec = true;
                collect_anchor_target_ids(node, &mut watched_nodes);
                circuits.push(ParsedCircuit {
                    pig_id: id,
                    from_panel,
                    to_panel,
                    length_m,
                    cable_spec,
                    cable_code,
                    n_parallel,
                    is_three_phase,
                    cos_phi,
                    k_temp,
                    k_group,
                    max_v_drop_pct,
                    installation,
                    t_clear_s,
                    design_current_a,
                    r_pu,
                    x_pu,
                    b_charging_pu,
                    r0_pu,
                    x0_pu,
                    rating_mva,
                    in_service,
                });
            }
            PigPhysicsSpec::ElectricalLoad {
                panel,
                p_mw,
                q_mvar,
                diversity_factor,
            } => {
                has_any_spec = true;
                collect_anchor_target_ids(node, &mut watched_nodes);
                loads.push(ParsedLoad {
                    panel,
                    p_mw,
                    q_mvar,
                    diversity_factor,
                });
            }
            _ => {}
        }
    }

    Ok(CollectedElectrical {
        watched_nodes,
        net_cfg,
        panels,
        transformers,
        circuits,
        loads,
        has_any_spec,
    })
}

struct BuiltPowerNetwork<'a> {
    network: PowerNetwork,
    pf_options: PowerFlowOptions,
    fault_options: FaultOptions,
    bus_to_panel: BTreeMap<BusId, &'a ParsedPanel>,
    branch_meta: BTreeMap<BranchId, (NodeId, f64)>,
    circuit_checks: Vec<CircuitCheckRecord>,
    any_breaking_check: bool,
}

fn build_power_network<'a>(
    collected: &'a CollectedElectrical,
    config: &ElectricalEvalConfig,
    watched_nodes: &mut BTreeSet<NodeId>,
) -> Result<BuiltPowerNetwork<'a>, PigError> {
    let (net_name, base_mva, freq_hz, max_iters, tol_opt, enforce_q, vf_mode) =
        match &collected.net_cfg {
            Some(cfg) => (
                cfg.name.as_str(),
                cfg.base_mva,
                cfg.freq_hz,
                cfg.max_iterations,
                cfg.tolerance_pu,
                cfg.enforce_q_limits,
                VoltageFactorMode::from(cfg.voltage_factor),
            ),
            None => (
                "PIG Electrical Network",
                config.default_base_mva,
                config.default_freq_hz,
                config.default_max_pf_iters,
                config.default_pf_tol_pu,
                true,
                VoltageFactorMode::Max,
            ),
        };

    let tolerance_pu = tol_opt.unwrap_or(match config.dtype {
        DType::F32 => 1.0e-5,
        _ => 1.0e-8,
    });
    let pf_options = PowerFlowOptions {
        max_iterations: max_iters,
        tolerance_pu,
        enforce_q_limits: enforce_q,
    };
    let fault_options = FaultOptions {
        voltage_factor: vf_mode,
        fault_impedance_ohm: electr::core::Complex64::ZERO,
        dtype: config.dtype,
    };

    let mut network = PowerNetwork::new(net_name, base_mva, freq_hz);
    let mut pig_to_bus: BTreeMap<NodeId, BusId> = BTreeMap::new();
    let mut bus_to_panel: BTreeMap<BusId, &'a ParsedPanel> = BTreeMap::new();
    let mut pig_base_kv: BTreeMap<NodeId, f64> = BTreeMap::new();
    let mut next_gen_id = 1_u32;
    let mut next_load_id = 1_u32;
    let mut any_breaking_check = false;

    for (idx, panel) in collected.panels.iter().enumerate() {
        let bus_id = BusId(u32::try_from(idx + 1).map_err(|_| {
            PigError::InvalidParameter("electrical panel count exceeds u32".to_owned())
        })?);
        network.add_bus(Bus {
            id: bus_id,
            name: panel.name.clone(),
            kind: panel.kind,
            base_kv: panel.base_kv,
            v_mag_pu: panel.v_mag_pu,
            v_ang_rad: panel.v_ang_rad,
            v_min_pu: panel.v_min_pu,
            v_max_pu: panel.v_max_pu,
            shunt_g_pu: panel.shunt_g_pu,
            shunt_b_pu: panel.shunt_b_pu,
        })?;
        pig_to_bus.insert(panel.pig_id, bus_id);
        bus_to_panel.insert(bus_id, panel);
        pig_base_kv.insert(panel.pig_id, panel.base_kv);
        if panel.breaking_capacity_ka.is_some() {
            any_breaking_check = true;
        }

        if panel.load_mw != 0.0 || panel.load_mvar != 0.0 {
            let load_id = LoadId(next_load_id);
            next_load_id = next_load_id.saturating_add(1);
            network.add_load(Load {
                id: load_id,
                bus: bus_id,
                p_mw: panel.load_mw,
                q_mvar: panel.load_mvar,
                diversity_factor: panel.diversity_factor,
            })?;
        }

        if let Some(g) = panel.generator {
            let gen_id = GeneratorId(next_gen_id);
            next_gen_id = next_gen_id.saturating_add(1);
            network.add_generator(Generator {
                id: gen_id,
                bus: bus_id,
                p_mw: g.p_mw,
                q_mvar: g.q_mvar,
                q_min_mvar: g.q_min_mvar,
                q_max_mvar: g.q_max_mvar,
                v_set_pu: g.v_set_pu,
                xd_subtransient_pu: g.xd_subtransient_pu,
                x2_pu: g.x2_pu,
                x0_pu: g.x0_pu,
                s_rated_mva: g.s_rated_mva,
            })?;
        }
    }

    for load in &collected.loads {
        watched_nodes.insert(load.panel);
        let bus_id = *pig_to_bus
            .get(&load.panel)
            .ok_or(PigError::NodeNotFound(load.panel))?;
        let load_id = LoadId(next_load_id);
        next_load_id = next_load_id.saturating_add(1);
        network.add_load(Load {
            id: load_id,
            bus: bus_id,
            p_mw: load.p_mw,
            q_mvar: load.q_mvar,
            diversity_factor: load.diversity_factor,
        })?;
    }

    let mut next_branch_id = 1_u32;
    let mut branch_meta: BTreeMap<BranchId, (NodeId, f64)> = BTreeMap::new();
    let mut circuit_checks = Vec::new();

    for xfmr in &collected.transformers {
        watched_nodes.insert(xfmr.from_panel);
        watched_nodes.insert(xfmr.to_panel);
        let from_bus = *pig_to_bus
            .get(&xfmr.from_panel)
            .ok_or(PigError::NodeNotFound(xfmr.from_panel))?;
        let to_bus = *pig_to_bus
            .get(&xfmr.to_panel)
            .ok_or(PigError::NodeNotFound(xfmr.to_panel))?;
        let branch_id = BranchId(next_branch_id);
        next_branch_id = next_branch_id.saturating_add(1);
        network.add_branch(Branch {
            id: branch_id,
            from: from_bus,
            to: to_bus,
            kind: BranchKind::Transformer {
                r_pu: xfmr.r_pu,
                x_pu: xfmr.x_pu,
                r0_pu: xfmr.r0_pu.unwrap_or(xfmr.r_pu),
                x0_pu: xfmr.x0_pu.unwrap_or(xfmr.x_pu),
                tap_ratio: xfmr.tap_ratio,
                phase_shift_rad: xfmr.phase_shift_rad,
                rating_mva: xfmr.rating_mva,
                vector_group: xfmr.vector_group.clone(),
            },
            in_service: xfmr.in_service,
        })?;
        branch_meta.insert(branch_id, (xfmr.pig_id, xfmr.rating_mva));
    }

    let mut catalog: Option<CableCatalog> = None;
    for circ in &collected.circuits {
        watched_nodes.insert(circ.from_panel);
        watched_nodes.insert(circ.to_panel);
        let from_bus = *pig_to_bus
            .get(&circ.from_panel)
            .ok_or(PigError::NodeNotFound(circ.from_panel))?;
        let to_bus = *pig_to_bus
            .get(&circ.to_panel)
            .ok_or(PigError::NodeNotFound(circ.to_panel))?;
        let from_kv = *pig_base_kv
            .get(&circ.from_panel)
            .ok_or(PigError::NodeNotFound(circ.from_panel))?;
        let to_kv = *pig_base_kv
            .get(&circ.to_panel)
            .ok_or(PigError::NodeNotFound(circ.to_panel))?;

        let resolved_spec = resolve_circuit_cable(circ, &mut catalog)?;
        let (r_pu, x_pu) = match (circ.r_pu, circ.x_pu) {
            (Some(r), Some(x)) => (r, x),
            (None, None) => {
                let spec = resolved_spec.as_ref().ok_or_else(|| {
                    PigError::InvalidParameter(format!(
                        "circuit {} requires either (r_pu, x_pu) or (cable_spec / cable_code)",
                        circ.pig_id
                    ))
                })?;
                if (from_kv - to_kv).abs() > 1.0e-6 * from_kv.max(1.0) {
                    return Err(PigError::InvalidParameter(format!(
                        "circuit {} connects panels at mismatched voltages ({from_kv} kV vs {to_kv} kV) without a transformer",
                        circ.pig_id
                    )));
                }
                derive_cable_line_pu(&network, from_kv, circ.length_m, spec, circ.n_parallel)?
            }
            _ => {
                return Err(PigError::InvalidParameter(format!(
                    "circuit {} must provide both r_pu and x_pu or neither",
                    circ.pig_id
                )));
            }
        };

        let rating_mva = circ.rating_mva.unwrap_or(0.0);
        let branch_id = BranchId(next_branch_id);
        next_branch_id = next_branch_id.saturating_add(1);
        network.add_branch(Branch {
            id: branch_id,
            from: from_bus,
            to: to_bus,
            kind: BranchKind::Line {
                r_pu,
                x_pu,
                b_charging_pu: circ.b_charging_pu,
                r0_pu: circ.r0_pu.unwrap_or(r_pu),
                x0_pu: circ.x0_pu.unwrap_or(3.0 * x_pu),
                rating_mva,
            },
            in_service: circ.in_service,
        })?;
        branch_meta.insert(branch_id, (circ.pig_id, rating_mva));

        if let Some(spec) = resolved_spec {
            circuit_checks.push(CircuitCheckRecord {
                pig_id: circ.pig_id,
                branch_id,
                from_bus,
                to_bus,
                to_base_kv: to_kv,
                spec,
                length_m: circ.length_m,
                n_parallel: circ.n_parallel,
                is_three_phase: circ.is_three_phase,
                cos_phi: circ.cos_phi,
                k_temp: circ.k_temp,
                k_group: circ.k_group,
                max_v_drop_pct: circ.max_v_drop_pct,
                installation: circ.installation,
                t_clear_s: circ.t_clear_s,
                design_current_a: circ.design_current_a,
                in_service: circ.in_service,
            });
        }
    }

    Ok(BuiltPowerNetwork {
        network,
        pf_options,
        fault_options,
        bus_to_panel,
        branch_meta,
        circuit_checks,
        any_breaking_check,
    })
}

fn resolve_circuit_cable(
    circ: &ParsedCircuit,
    catalog: &mut Option<CableCatalog>,
) -> Result<Option<CableSpec>, PigError> {
    if let Some(spec) = &circ.cable_spec {
        spec.validate()?;
        return Ok(Some(spec.clone()));
    }
    if let Some(code) = &circ.cable_code {
        let cat = catalog.get_or_insert_with(CableCatalog::iec_standard);
        let found = cat
            .as_slice()
            .iter()
            .find(|c| c.code == *code)
            .cloned()
            .ok_or_else(|| {
                PigError::ElectrProtect(ProtectError::NoSuitableCable(format!(
                    "cable_code '{code}' not found in IEC standard catalog"
                )))
            })?;
        return Ok(Some(found));
    }
    Ok(None)
}
