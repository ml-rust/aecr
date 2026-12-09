//! Advanced structural verification helpers: seismic response-spectrum analysis, nonlinear
//! plastic-hinge pushover with N2 performance point, and shallow/pile foundation checks.

use std::collections::BTreeMap;

use femr::core::{ElementId, NodeId as FemrNodeId, StructuralModel};
use femr::design::{
    DesignCodePack, PileCoordinate, PileGroupInput, ShallowFootingInput, check_pile_group,
    check_shallow_footing,
};
use femr::solver::{
    DesignSpectrum, ModalSolution, PlasticHingeSpec, PushoverConfig, ResponseSpectrumConfig,
    solve_pushover, solve_response_spectrum,
};

use crate::error::PigError;
use crate::ids::NodeId;
use crate::physics::schema::{
    DesignSpectrumSpec, ModalCombinationRuleSpec, PushoverHingeSpec, PushoverLateralLoadSpec,
};
use crate::verify::{Diagnostic, DiagnosticSeverity};

const DEFAULT_MIN_EFFECTIVE_MASS_RATIO: f64 = 0.90;
const PUSHOVER_MAX_NEWTON_ITERS: usize = 30;
const PUSHOVER_FORCE_TOL_N: f64 = 1.0;
const PUSHOVER_MAX_STEP_HALVINGS: usize = 8;

/// Parsed seismic response-spectrum specification collected from a PIG snapshot.
pub(crate) struct ParsedResponseSpectrum {
    pub(crate) pig_id: NodeId,
    pub(crate) spectrum: DesignSpectrumSpec,
    pub(crate) direction: [f64; 3],
    pub(crate) combination: ModalCombinationRuleSpec,
    pub(crate) max_base_shear_kn: Option<f64>,
    pub(crate) min_effective_mass_ratio: Option<f64>,
}

/// Parsed nonlinear pushover analysis specification collected from a PIG snapshot.
pub(crate) struct ParsedPushover {
    pub(crate) pig_id: NodeId,
    pub(crate) control_node_key: String,
    pub(crate) control_dof: usize,
    pub(crate) target_displacement_m: f64,
    pub(crate) initial_steps: usize,
    pub(crate) lateral_loads: Vec<PushoverLateralLoadSpec>,
    pub(crate) hinges: Vec<PushoverHingeSpec>,
    pub(crate) max_ductility_demand: Option<f64>,
}

/// Parsed shallow footing foundation check specification collected from a PIG snapshot.
pub(crate) struct ParsedShallowFoundation {
    pub(crate) pig_id: NodeId,
    pub(crate) input: ShallowFootingInput,
    pub(crate) code_pack_id: Option<String>,
}

/// Parsed pile group foundation check specification collected from a PIG snapshot.
pub(crate) struct ParsedPileFoundation {
    pub(crate) pig_id: NodeId,
    pub(crate) input: PileGroupInput,
}

/// Aggregated quantitative outcomes from advanced structural checks.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct AdvancedStructuralMetrics {
    pub(crate) seismic_base_shear_kn: Option<f64>,
    pub(crate) seismic_effective_mass_ratio: Option<f64>,
    pub(crate) pushover_peak_base_shear_kn: Option<f64>,
    pub(crate) pushover_ductility_demand: Option<f64>,
    pub(crate) max_foundation_utilization: Option<f64>,
    pub(crate) foundations_checked: usize,
}

/// Key-to-ID lookup tables for resolving pushover node and member references.
pub(crate) struct StructuralKeyLookup<'a> {
    pub(crate) node_name_to_femr: &'a BTreeMap<String, FemrNodeId>,
    pub(crate) pig_to_femr_node: &'a BTreeMap<NodeId, FemrNodeId>,
    pub(crate) member_name_to_elem: &'a BTreeMap<String, ElementId>,
    pub(crate) pig_to_femr_elem: &'a BTreeMap<NodeId, ElementId>,
}

/// Evaluates seismic response-spectrum specs against a converged [`ModalSolution`].
pub(crate) fn evaluate_response_spectra(
    model: &StructuralModel,
    modal: &ModalSolution,
    specs: &[ParsedResponseSpectrum],
    diagnostics: &mut Vec<Diagnostic>,
    metrics: &mut AdvancedStructuralMetrics,
) -> Option<DesignSpectrum> {
    let mut first_spectrum: Option<DesignSpectrum> = None;

    for spec in specs {
        let femr_spectrum = spec.spectrum.to_femr();
        if first_spectrum.is_none() {
            first_spectrum = Some(femr_spectrum);
        }
        let rs_cfg = ResponseSpectrumConfig {
            spectrum: femr_spectrum,
            direction: spec.direction,
            combination: spec.combination.to_femr(),
        };

        match solve_response_spectrum(model, modal, &rs_cfg) {
            Ok(rs_sol) => {
                let shear_n = rs_sol.base_shear_n[0]
                    .hypot(rs_sol.base_shear_n[1])
                    .hypot(rs_sol.base_shear_n[2]);
                let shear_kn = shear_n / 1000.0;

                metrics.seismic_base_shear_kn = Some(
                    metrics
                        .seismic_base_shear_kn
                        .map_or(shear_kn, |prev| prev.max(shear_kn)),
                );
                metrics.seismic_effective_mass_ratio = Some(
                    metrics
                        .seismic_effective_mass_ratio
                        .map_or(rs_sol.effective_mass_ratio, |prev| {
                            prev.min(rs_sol.effective_mass_ratio)
                        }),
                );

                let min_mass_ratio = spec
                    .min_effective_mass_ratio
                    .unwrap_or(DEFAULT_MIN_EFFECTIVE_MASS_RATIO);
                if rs_sol.effective_mass_ratio < min_mass_ratio {
                    diagnostics.push(Diagnostic {
                        node: Some(spec.pig_id),
                        code: "FEMR_SEISMIC_MASS_LOW".to_owned(),
                        message: format!(
                            "seismic effective modal mass ratio {:.3} is below required {:.3}",
                            rs_sol.effective_mass_ratio, min_mass_ratio
                        ),
                        severity: DiagnosticSeverity::Error,
                    });
                }

                if let Some(limit_kn) = spec.max_base_shear_kn
                    && shear_kn > limit_kn
                {
                    diagnostics.push(Diagnostic {
                        node: Some(spec.pig_id),
                        code: "FEMR_SEISMIC_SHEAR_EXCEEDED".to_owned(),
                        message: format!(
                            "seismic combined base shear {:.2} kN exceeds limit {:.2} kN",
                            shear_kn, limit_kn
                        ),
                        severity: DiagnosticSeverity::Error,
                    });
                }
            }
            Err(err) => {
                diagnostics.push(Diagnostic {
                    node: Some(spec.pig_id),
                    code: "FEMR_SOLVE_FAILED".to_owned(),
                    message: format!("seismic response-spectrum analysis failed: {err}"),
                    severity: DiagnosticSeverity::Error,
                });
            }
        }
    }

    first_spectrum
}

/// Evaluates nonlinear plastic-hinge pushover analyses and optional N2 performance points.
pub(crate) fn evaluate_pushovers(
    model: &StructuralModel,
    specs: &[ParsedPushover],
    lookup: &StructuralKeyLookup<'_>,
    modal_and_spectrum: Option<(&ModalSolution, &DesignSpectrum)>,
    diagnostics: &mut Vec<Diagnostic>,
    metrics: &mut AdvancedStructuralMetrics,
) {
    for spec in specs {
        let cfg = match build_pushover_config(spec, lookup) {
            Ok(c) => c,
            Err(err) => {
                diagnostics.push(Diagnostic {
                    node: Some(spec.pig_id),
                    code: "FEMR_PUSHOVER_FAILED".to_owned(),
                    message: format!("pushover configuration invalid: {err}"),
                    severity: DiagnosticSeverity::Error,
                });
                continue;
            }
        };

        match solve_pushover(model, &cfg, modal_and_spectrum) {
            Ok(sol) => {
                let peak_kn = sol.peak_base_shear_n / 1000.0;
                metrics.pushover_peak_base_shear_kn = Some(
                    metrics
                        .pushover_peak_base_shear_kn
                        .map_or(peak_kn, |prev| prev.max(peak_kn)),
                );

                if let Some(pp) = sol.performance_point {
                    metrics.pushover_ductility_demand = Some(
                        metrics
                            .pushover_ductility_demand
                            .map_or(pp.ductility_demand, |prev| prev.max(pp.ductility_demand)),
                    );

                    if let Some(limit) = spec.max_ductility_demand
                        && pp.ductility_demand > limit
                    {
                        diagnostics.push(Diagnostic {
                            node: Some(spec.pig_id),
                            code: "FEMR_PUSHOVER_DUCTILITY_EXCEEDED".to_owned(),
                            message: format!(
                                "pushover N2 ductility demand {:.3} exceeds limit {:.3}",
                                pp.ductility_demand, limit
                            ),
                            severity: DiagnosticSeverity::Error,
                        });
                    }
                }
            }
            Err(err) => {
                diagnostics.push(Diagnostic {
                    node: Some(spec.pig_id),
                    code: "FEMR_PUSHOVER_FAILED".to_owned(),
                    message: format!("nonlinear pushover analysis failed: {err}"),
                    severity: DiagnosticSeverity::Error,
                });
            }
        }
    }
}

/// Evaluates shallow footing and rigid-cap pile group foundation checks.
pub(crate) fn evaluate_foundations(
    shallow_specs: &[ParsedShallowFoundation],
    pile_specs: &[ParsedPileFoundation],
    default_pack: &DesignCodePack,
    diagnostics: &mut Vec<Diagnostic>,
    metrics: &mut AdvancedStructuralMetrics,
) -> Result<(), PigError> {
    for spec in shallow_specs {
        let override_pack = match &spec.code_pack_id {
            Some(pid) => Some(DesignCodePack::builtin(pid)?),
            None => None,
        };
        let active_pack = override_pack.as_ref().unwrap_or(default_pack);
        let res = check_shallow_footing(&spec.input, active_pack)?;

        metrics.foundations_checked += 1;
        metrics.max_foundation_utilization = Some(
            metrics
                .max_foundation_utilization
                .map_or(res.overall_utilization, |prev| {
                    prev.max(res.overall_utilization)
                }),
        );

        if !res.passed {
            diagnostics.push(Diagnostic {
                node: Some(spec.pig_id),
                code: "FEMR_FOUNDATION_FAILED".to_owned(),
                message: format!(
                    "shallow footing {} failed (overall utilization {:.3}, bearing {:.3}, sliding {:.3}, overturning {:.3}, punching {:.3}, in_kernel={})",
                    spec.pig_id,
                    res.overall_utilization,
                    res.bearing_utilization,
                    res.sliding_utilization,
                    res.overturning_utilization,
                    res.punching_shear_utilization,
                    res.in_kernel
                ),
                severity: DiagnosticSeverity::Error,
            });
        }
    }

    for spec in pile_specs {
        let res = check_pile_group(&spec.input)?;
        metrics.foundations_checked += 1;
        metrics.max_foundation_utilization = Some(
            metrics
                .max_foundation_utilization
                .map_or(res.overall_utilization, |prev| {
                    prev.max(res.overall_utilization)
                }),
        );

        if !res.passed {
            diagnostics.push(Diagnostic {
                node: Some(spec.pig_id),
                code: "FEMR_FOUNDATION_FAILED".to_owned(),
                message: format!(
                    "pile group {} failed (overall utilization {:.3}, compression {:.3}, tension {:.3}, lateral {:.3})",
                    spec.pig_id,
                    res.overall_utilization,
                    res.max_compression_utilization,
                    res.max_tension_utilization,
                    res.max_lateral_utilization
                ),
                severity: DiagnosticSeverity::Error,
            });
        }
    }

    Ok(())
}

/// Converts raw `[x_m, y_m]` pile plan pairs into [`PileCoordinate`] entries.
pub(crate) fn to_pile_coordinates(piles: &[[f64; 2]]) -> Vec<PileCoordinate> {
    piles
        .iter()
        .map(|&[x_m, y_m]| PileCoordinate { x_m, y_m })
        .collect()
}

fn build_pushover_config(
    spec: &ParsedPushover,
    lookup: &StructuralKeyLookup<'_>,
) -> Result<PushoverConfig, PigError> {
    let control_node = resolve_femr_node(&spec.control_node_key, lookup)?;

    let mut lateral_pattern: BTreeMap<FemrNodeId, [f64; 6]> = BTreeMap::new();
    for load in &spec.lateral_loads {
        let fid = resolve_femr_node(&load.node_key, lookup)?;
        let entry = lateral_pattern.entry(fid).or_insert([0.0_f64; 6]);
        entry[0] += load.fx_n;
        entry[1] += load.fy_n;
        entry[2] += load.fz_n;
    }

    let mut hinges = Vec::with_capacity(spec.hinges.len());
    for h in &spec.hinges {
        let element_id = resolve_femr_element(&h.member_key, lookup)?;
        hinges.push(PlasticHingeSpec {
            element_id,
            yield_moment_n_m: h.yield_moment_n_m,
            post_yield_hardening_alpha: h.post_yield_hardening_alpha,
            ultimate_rotation_rad: h.ultimate_rotation_rad,
        });
    }

    Ok(PushoverConfig {
        control_node,
        control_dof: spec.control_dof,
        target_displacement_m: spec.target_displacement_m,
        initial_steps: spec.initial_steps,
        max_newton_iters: PUSHOVER_MAX_NEWTON_ITERS,
        force_tol_n: PUSHOVER_FORCE_TOL_N,
        max_step_halvings: PUSHOVER_MAX_STEP_HALVINGS,
        lateral_pattern,
        hinges,
    })
}

fn resolve_femr_node(key: &str, lookup: &StructuralKeyLookup<'_>) -> Result<FemrNodeId, PigError> {
    if let Some(&fid) = lookup.node_name_to_femr.get(key) {
        return Ok(fid);
    }
    if let Ok(raw_id) = key.parse::<u64>()
        && let Some(&fid) = lookup.pig_to_femr_node.get(&NodeId(raw_id))
    {
        return Ok(fid);
    }
    Err(PigError::InvalidParameter(format!(
        "pushover node_key '{key}' does not match any structural node"
    )))
}

fn resolve_femr_element(
    key: &str,
    lookup: &StructuralKeyLookup<'_>,
) -> Result<ElementId, PigError> {
    if let Some(&eid) = lookup.member_name_to_elem.get(key) {
        return Ok(eid);
    }
    if let Ok(raw_id) = key.parse::<u64>()
        && let Some(&eid) = lookup.pig_to_femr_elem.get(&NodeId(raw_id))
    {
        return Ok(eid);
    }
    Err(PigError::InvalidParameter(format!(
        "pushover member_key '{key}' does not match any structural member"
    )))
}
