//! Structural FEA and code-check verification (`femr`) over [`PigSnapshot`] graphs.

use std::collections::{BTreeMap, BTreeSet};

use femr::core::{
    BeamDistributedLoad, BeamSection, DofMask, Element, ElementId, ElementKind, FemrError,
    LoadCase, LoadCaseId, Material, MaterialId, NodalLoad, Node, NodeId as FemrNodeId, Section,
    SectionId, StructuralModel,
};
use femr::design::{
    DesignCodePack, PileGroupInput, RcBeamInput, RcColumnInput, ShallowFootingInput,
    SteelMemberInput, check_rc_column_pm, check_steel_member, design_rc_beam,
};
use femr::elements::beam_local_frame;
use femr::solver::{
    GlobalDofMap, MassFormulation, ModalConfig, PDeltaConfig, SolverConfig, solve_modal_analysis,
    solve_pdelta, solve_static,
};
use numr::algorithm::iterative::IterativeSolvers;
use numr::algorithm::linalg::LinearAlgebraAlgorithms;
use numr::dtype::DType;
use numr::ops::{ScalarOps, TensorOps};
use numr::runtime::Runtime;

use crate::error::PigError;
use crate::graph::PigSnapshot;
use crate::ids::NodeId;
use crate::physics::schema::{
    PigBeamDistributedLoad, PigNodalLoad, PigPhysicsSpec, StructuralMaterialSpec,
    StructuralMemberDesign, StructuralSectionSpec, collect_anchor_target_ids, parse_physics_spec,
    resolve_node_position,
};
use crate::physics::structural_advanced::{
    AdvancedStructuralMetrics, ParsedPileFoundation, ParsedPushover, ParsedResponseSpectrum,
    ParsedShallowFoundation, StructuralKeyLookup, evaluate_foundations, evaluate_pushovers,
    evaluate_response_spectra, to_pile_coordinates,
};
use crate::verify::{Diagnostic, DiagnosticSeverity};

const DEFAULT_STEEL_S355_FY_PA: f64 = 355.0e6;

/// Configuration options controlling structural Tier 2 FEA and code checks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StructuralEvalConfig {
    /// Floating-point precision on `numr::Runtime` (`DType::F64` or `DType::F32`).
    pub dtype: DType,
    /// Fallback horizontal drift ratio limit (`delta_horiz / height`) when unspecified.
    pub default_max_drift_ratio: f64,
    /// Run P-Delta geometric nonlinear equilibrium in addition to linear static analysis.
    pub enable_pdelta: bool,
    /// Maximum P-Delta fixed-point iterations (`>= 1`).
    pub pdelta_max_iters: usize,
    /// Optional absolute equilibrium residual ceiling; `None` selects a dtype-scaled bound.
    pub equilibrium_residual_tol: Option<f64>,
    /// Number of lowest vibration modes to compute via modal eigenvalue analysis (`0` disables).
    pub modal_modes: usize,
    /// Optional minimum allowable fundamental natural frequency `f_1` in Hz.
    pub min_fundamental_freq_hz: Option<f64>,
}

impl Default for StructuralEvalConfig {
    fn default() -> Self {
        Self {
            dtype: DType::F64,
            default_max_drift_ratio: 1.0 / 300.0,
            enable_pdelta: false,
            pdelta_max_iters: 20,
            equilibrium_residual_tol: None,
            modal_modes: 0,
            min_fundamental_freq_hz: None,
        }
    }
}

/// Quantitative summary produced by a structural Tier 2 verification pass.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StructuralSummary {
    /// Maximum nodal translational displacement magnitude across all load cases in meters.
    pub max_displacement_m: f64,
    /// Maximum global equilibrium residual `||K u - F - R||_2` across evaluated solves.
    pub max_equilibrium_residual: f64,
    /// Maximum horizontal inter-story drift ratio observed across checked columns.
    pub max_drift_ratio: f64,
    /// Maximum member strength/interaction utilization ratio observed across checked members.
    pub max_utilization_ratio: f64,
    /// Number of load cases solved.
    pub load_cases_evaluated: usize,
    /// Number of beam-column design checks executed per load case.
    pub members_checked: usize,
    /// P-Delta convergence outcome (`None` when P-Delta was not executed).
    pub pdelta_converged: Option<bool>,
    /// Fundamental (lowest positive) natural vibration frequency `f_1` in Hz.
    pub fundamental_freq_hz: Option<f64>,
    /// Fundamental natural vibration period `T_1 = 1 / f_1` in seconds.
    pub fundamental_period_s: Option<f64>,
    /// Cumulative modal mass participation ratio along global X across extracted modes.
    pub modal_mass_participation_x: Option<f64>,
    /// Cumulative modal mass participation ratio along global Y across extracted modes.
    pub modal_mass_participation_y: Option<f64>,
    /// Peak combined seismic response-spectrum base shear magnitude in kN.
    pub seismic_base_shear_kn: Option<f64>,
    /// Minimum cumulative seismic effective modal mass participation ratio along excitation axis.
    pub seismic_effective_mass_ratio: Option<f64>,
    /// Peak resisting base shear reached during nonlinear pushover analysis in kN.
    pub pushover_peak_base_shear_kn: Option<f64>,
    /// Equivalent SDOF displacement ductility demand `mu` at the N2 performance point.
    pub pushover_ductility_demand: Option<f64>,
    /// Maximum governing utilization ratio across checked shallow and pile foundations.
    pub max_foundation_utilization: Option<f64>,
    /// Number of shallow footing and pile group foundations checked.
    pub foundations_checked: usize,
}

/// Internal shear and bending moment sampled at a local station along a beam or column.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MemberStationForce {
    /// Local station coordinate from the element start node in meters (`0 <= x_m <= L`).
    pub x_m: f64,
    /// Shear force `V_z` in N along local `z`.
    pub shear_z_n: f64,
    /// Bending moment `M_y` in N*m about local `y`.
    pub moment_y_nm: f64,
    /// Shear force `V_y` in N along local `y`.
    pub shear_y_n: f64,
    /// Bending moment `M_z` in N*m about local `z`.
    pub moment_z_nm: f64,
}

/// Per-member internal force envelope and sampled diagram stations for one solved load case.
#[derive(Debug, Clone, PartialEq)]
pub struct MemberForceRecord {
    /// PIG node identifier of the beam or column element.
    pub pig_id: NodeId,
    /// Name of the solved load case.
    pub load_case: String,
    /// `true` for columns, `false` for beams.
    pub is_column: bool,
    /// Clear center-to-center element length in meters.
    pub length_m: f64,
    /// Axial force `N_Ed` in N (compression positive).
    pub n_ed_n: f64,
    /// Peak positive (sagging) bending moment `M_Ed,y+` in N*m (`>= 0`).
    pub m_ed_pos_nm: f64,
    /// Peak negative (hogging) bending moment `M_Ed,y-` in N*m (`<= 0`).
    pub m_ed_neg_nm: f64,
    /// Peak positive bending moment `M_Ed,z+` in N*m (`>= 0`).
    pub m_ed_z_pos_nm: f64,
    /// Peak negative bending moment `M_Ed,z-` in N*m (`<= 0`).
    pub m_ed_z_neg_nm: f64,
    /// Peak absolute shear force `V_Ed,y` in N.
    pub v_ed_y_n: f64,
    /// Peak absolute shear force `V_Ed,z` in N.
    pub v_ed_z_n: f64,
    /// Peak absolute torsional moment `T_Ed` in N*m.
    pub t_ed_nm: f64,
    /// Evenly spaced internal force stations along the member span (`0..=L`).
    pub stations: Vec<MemberStationForce>,
}

/// Per-node 6-DOF global displacement vector for one solved load case.
#[derive(Debug, Clone, PartialEq)]
pub struct NodalDisplacementRecord {
    /// PIG node identifier of the structural node.
    pub pig_id: NodeId,
    /// Name of the solved load case.
    pub load_case: String,
    /// Undeformed global node coordinates `[x, y, z]` in meters.
    pub coords_m: [f64; 3],
    /// Global nodal translations `[ux, uy, uz]` in meters.
    pub translation_m: [f64; 3],
    /// Global nodal rotations `[rx, ry, rz]` in radians.
    pub rotation_rad: [f64; 3],
}

/// Complete output of [`verify_structural`].
#[derive(Debug, Clone, PartialEq)]
pub struct StructuralReport {
    /// `true` when the snapshot contains at least one structural spec node.
    pub active: bool,
    /// Sorted PIG [`NodeId`]s watched by [`crate::verify::CheckKind::GlobalFea`].
    pub watched_nodes: Vec<NodeId>,
    /// Diagnostics emitted during FEA solving, drift checks, and member design checks.
    pub diagnostics: Vec<Diagnostic>,
    /// Quantitative summary when structural elements solved cleanly.
    pub summary: Option<StructuralSummary>,
    /// Per-member internal force envelopes and station diagrams across solved load cases.
    pub member_forces: Vec<MemberForceRecord>,
    /// Per-node global displacements across solved load cases.
    pub nodal_displacements: Vec<NodalDisplacementRecord>,
}

struct ParsedStructuralNode {
    pig_id: NodeId,
    name: String,
    coords_m: [f64; 3],
    restraint: DofMask,
    lumped_mass_kg: [f64; 6],
}

struct ParsedMemberSpec {
    pig_id: NodeId,
    name: String,
    is_column: bool,
    start_node: NodeId,
    end_node: NodeId,
    material: StructuralMaterialSpec,
    section: StructuralSectionSpec,
    member_design: Option<StructuralMemberDesign>,
    ref_vector: Option<[f64; 3]>,
    timoshenko: bool,
    story_drift_limit_ratio: Option<f64>,
}

struct ParsedSlabSpec {
    nodes: [NodeId; 4],
    thickness_m: f64,
    material: StructuralMaterialSpec,
}

struct ParsedLoadCaseSpec {
    pig_id: Option<NodeId>,
    name: String,
    nodal_loads: Vec<PigNodalLoad>,
    beam_loads: Vec<PigBeamDistributedLoad>,
    gravity_m_s2: Option<[f64; 3]>,
    load_factor: f64,
    pdelta: bool,
}

struct MemberRecord {
    pig_id: NodeId,
    elem_id: ElementId,
    is_column: bool,
    start_femr: FemrNodeId,
    end_femr: FemrNodeId,
    length_m: f64,
    beam_section: BeamSection,
    section_dims: Option<(f64, f64)>,
    is_steel_s355: bool,
    elastic_modulus_pa: f64,
    density_kg_m3: f64,
    member_design: Option<StructuralMemberDesign>,
    story_drift_limit_ratio: Option<f64>,
}

struct CollectedStructural {
    watched_nodes: BTreeSet<NodeId>,
    nodes: Vec<ParsedStructuralNode>,
    members: Vec<ParsedMemberSpec>,
    slabs: Vec<ParsedSlabSpec>,
    load_cases: Vec<ParsedLoadCaseSpec>,
    code_pack: Option<(NodeId, DesignCodePack, Option<f64>)>,
    response_spectra: Vec<ParsedResponseSpectrum>,
    pushovers: Vec<ParsedPushover>,
    shallow_foundations: Vec<ParsedShallowFoundation>,
    pile_foundations: Vec<ParsedPileFoundation>,
    has_any_spec: bool,
}

/// Evaluates all structural nodes, beams, columns, slabs, load cases, and code checks in `snapshot`.
pub fn verify_structural<R>(
    client: &R::Client,
    snapshot: &PigSnapshot,
    config: &StructuralEvalConfig,
) -> Result<StructuralReport, PigError>
where
    R: Runtime<DType = DType>,
    R::Client: TensorOps<R> + ScalarOps<R> + LinearAlgebraAlgorithms<R> + IterativeSolvers<R>,
{
    let collected = collect_structural(snapshot)?;
    if !collected.has_any_spec {
        return Ok(StructuralReport {
            active: false,
            watched_nodes: Vec::new(),
            diagnostics: Vec::new(),
            summary: None,
            member_forces: Vec::new(),
            nodal_displacements: Vec::new(),
        });
    }

    if !matches!(config.dtype, DType::F64 | DType::F32) || !R::computes_float_dtype(config.dtype) {
        return Err(PigError::Femr(FemrError::InvalidParameter(format!(
            "unsupported structural solver dtype {:?} for runtime {}",
            config.dtype,
            R::name()
        ))));
    }
    if !(config.default_max_drift_ratio.is_finite() && config.default_max_drift_ratio > 0.0) {
        return Err(PigError::InvalidParameter(format!(
            "default_max_drift_ratio must be finite and > 0, got {}",
            config.default_max_drift_ratio
        )));
    }
    if let Some(min_f) = config.min_fundamental_freq_hz
        && !(min_f.is_finite() && min_f > 0.0)
    {
        return Err(PigError::InvalidParameter(format!(
            "min_fundamental_freq_hz must be finite and > 0, got {min_f}"
        )));
    }

    let mut watched_nodes = collected.watched_nodes;
    let (pack, pack_drift) = match collected.code_pack {
        Some((_, pack, drift)) => (pack, drift),
        None => (DesignCodePack::builtin("iso-baseline")?, None),
    };
    let drift_limit_default = pack_drift.unwrap_or(config.default_max_drift_ratio);

    let (model, records, pig_to_femr_node, pig_to_femr_elem) = build_femr_model(
        &collected.nodes,
        &collected.members,
        &collected.slabs,
        &mut watched_nodes,
    )?;

    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    let mut adv_metrics = AdvancedStructuralMetrics::default();
    let has_foundations =
        !collected.shallow_foundations.is_empty() || !collected.pile_foundations.is_empty();

    if model.elements.is_empty() {
        if has_foundations
            && collected.nodes.is_empty()
            && collected.response_spectra.is_empty()
            && collected.pushovers.is_empty()
        {
            evaluate_foundations(
                &collected.shallow_foundations,
                &collected.pile_foundations,
                &pack,
                &mut diagnostics,
                &mut adv_metrics,
            )?;
            return Ok(StructuralReport {
                active: true,
                watched_nodes: watched_nodes.into_iter().collect(),
                diagnostics,
                summary: Some(StructuralSummary {
                    max_displacement_m: 0.0,
                    max_equilibrium_residual: 0.0,
                    max_drift_ratio: 0.0,
                    max_utilization_ratio: 0.0,
                    load_cases_evaluated: 0,
                    members_checked: 0,
                    pdelta_converged: None,
                    fundamental_freq_hz: None,
                    fundamental_period_s: None,
                    modal_mass_participation_x: None,
                    modal_mass_participation_y: None,
                    seismic_base_shear_kn: None,
                    seismic_effective_mass_ratio: None,
                    pushover_peak_base_shear_kn: None,
                    pushover_ductility_demand: None,
                    max_foundation_utilization: adv_metrics.max_foundation_utilization,
                    foundations_checked: adv_metrics.foundations_checked,
                }),
                member_forces: Vec::new(),
                nodal_displacements: Vec::new(),
            });
        }
        let diag = Diagnostic {
            node: collected.nodes.first().map(|n| n.pig_id),
            code: "FEMR_SOLVE_FAILED".to_owned(),
            message: "structural model contains no beam, column, or slab elements".to_owned(),
            severity: DiagnosticSeverity::Error,
        };
        return Ok(StructuralReport {
            active: true,
            watched_nodes: watched_nodes.into_iter().collect(),
            diagnostics: vec![diag],
            summary: None,
            member_forces: Vec::new(),
            nodal_displacements: Vec::new(),
        });
    }

    let load_cases = if collected.load_cases.is_empty() {
        vec![ParsedLoadCaseSpec {
            pig_id: None,
            name: "DefaultZeroLoad".to_owned(),
            nodal_loads: Vec::new(),
            beam_loads: Vec::new(),
            gravity_m_s2: None,
            load_factor: 1.0,
            pdelta: config.enable_pdelta,
        }]
    } else {
        collected.load_cases
    };

    let mut drift_failures: BTreeMap<NodeId, (f64, Diagnostic)> = BTreeMap::new();
    let mut member_failures: BTreeMap<NodeId, (f64, Diagnostic)> = BTreeMap::new();
    let mut member_forces: Vec<MemberForceRecord> =
        Vec::with_capacity(load_cases.len().saturating_mul(records.len()));
    let mut nodal_displacements: Vec<NodalDisplacementRecord> =
        Vec::with_capacity(load_cases.len().saturating_mul(collected.nodes.len()));

    let mut max_displacement_m = 0.0_f64;
    let mut max_equilibrium_residual = 0.0_f64;
    let mut max_drift_ratio = 0.0_f64;
    let mut max_utilization_ratio = 0.0_f64;
    let mut solved_cases = 0_usize;
    let mut pdelta_attempted = false;
    let mut pdelta_all_converged = true;

    let solver_cfg = SolverConfig {
        dtype: config.dtype,
        mass_formulation: MassFormulation::Consistent,
    };
    let pdelta_tol = match config.dtype {
        DType::F32 => 1.0e-3,
        _ => 1.0e-6,
    };

    let elem_len: BTreeMap<ElementId, f64> =
        records.iter().map(|r| (r.elem_id, r.length_m)).collect();

    for (idx, lc_spec) in load_cases.iter().enumerate() {
        let lc_id = LoadCaseId(u32::try_from(idx + 1).map_err(|_| {
            PigError::InvalidParameter("structural load case count exceeds u32".to_owned())
        })?);
        let lc = build_femr_load_case(
            lc_id,
            lc_spec,
            &pig_to_femr_node,
            &pig_to_femr_elem,
            &mut watched_nodes,
        )?;

        let load_norm = estimate_load_norm(&lc, &records, &elem_len);
        let resid_tol = config
            .equilibrium_residual_tol
            .unwrap_or_else(|| match config.dtype {
                DType::F32 => (load_norm * 1.0e-3).max(10.0),
                _ => (load_norm * 1.0e-6).max(1.0e-3),
            });

        let fallback_node = lc_spec
            .pig_id
            .or_else(|| records.first().map(|r| r.pig_id))
            .or_else(|| collected.nodes.first().map(|n| n.pig_id));

        let static_sol = match solve_static::<R>(client, &model, &lc, &solver_cfg) {
            Ok(sol) => sol,
            Err(err) => {
                diagnostics.push(solve_failed_diagnostic(
                    fallback_node,
                    &lc_spec.name,
                    &err.to_string(),
                ));
                continue;
            }
        };

        if !static_sol.equilibrium_residual.is_finite()
            || static_sol.equilibrium_residual > resid_tol
        {
            diagnostics.push(solve_failed_diagnostic(
                fallback_node,
                &lc_spec.name,
                &format!(
                    "static equilibrium residual {:.3e} exceeds tolerance {:.3e}",
                    static_sol.equilibrium_residual, resid_tol
                ),
            ));
            continue;
        }

        let governing_sol = if config.enable_pdelta && lc_spec.pdelta {
            pdelta_attempted = true;
            let pd_cfg = PDeltaConfig {
                dtype: config.dtype,
                max_iterations: config.pdelta_max_iters,
                displacement_tol: pdelta_tol,
            };
            match solve_pdelta::<R>(client, &model, &lc, &pd_cfg) {
                Ok(pd) => {
                    if !pd.static_solution.equilibrium_residual.is_finite()
                        || pd.static_solution.equilibrium_residual > resid_tol
                    {
                        pdelta_all_converged = false;
                        diagnostics.push(solve_failed_diagnostic(
                            fallback_node,
                            &lc_spec.name,
                            &format!(
                                "P-Delta equilibrium residual {:.3e} exceeds tolerance {:.3e}",
                                pd.static_solution.equilibrium_residual, resid_tol
                            ),
                        ));
                        static_sol
                    } else {
                        pd.static_solution
                    }
                }
                Err(err) => {
                    pdelta_all_converged = false;
                    diagnostics.push(solve_failed_diagnostic(
                        fallback_node,
                        &lc_spec.name,
                        &err.to_string(),
                    ));
                    static_sol
                }
            }
        } else {
            static_sol
        };

        solved_cases += 1;
        max_displacement_m = max_displacement_m.max(governing_sol.max_displacement_m);
        max_equilibrium_residual = max_equilibrium_residual.max(governing_sol.equilibrium_residual);

        for node in &collected.nodes {
            if let Some(&femr_node_id) = pig_to_femr_node.get(&node.pig_id) {
                let disp = governing_sol.displacement(femr_node_id)?;
                nodal_displacements.push(NodalDisplacementRecord {
                    pig_id: node.pig_id,
                    load_case: lc_spec.name.clone(),
                    coords_m: node.coords_m,
                    translation_m: [disp[0], disp[1], disp[2]],
                    rotation_rad: [disp[3], disp[4], disp[5]],
                });
            }
        }

        for rec in &records {
            let env = governing_sol.beam_span_envelope(&model, &lc, rec.elem_id)?;
            let end_forces = governing_sol.beam_end_force(rec.elem_id)?;
            let mut stations = Vec::with_capacity(9);
            for i in 0..=8 {
                let x_m = rec.length_m * (i as f64 / 8.0);
                let st = governing_sol.beam_station_forces(&model, &lc, rec.elem_id, x_m)?;
                stations.push(MemberStationForce {
                    x_m: st.x_m,
                    shear_z_n: st.shear_z_n,
                    moment_y_nm: st.moment_y_nm,
                    shear_y_n: st.shear_y_n,
                    moment_z_nm: st.moment_z_nm,
                });
            }
            member_forces.push(MemberForceRecord {
                pig_id: rec.pig_id,
                load_case: lc_spec.name.clone(),
                is_column: rec.is_column,
                length_m: rec.length_m,
                n_ed_n: 0.5 * (end_forces[0] - end_forces[6]),
                m_ed_pos_nm: env.moment_y_max_nm.max(0.0),
                m_ed_neg_nm: env.moment_y_min_nm.min(0.0),
                m_ed_z_pos_nm: env.moment_z_max_nm.max(0.0),
                m_ed_z_neg_nm: env.moment_z_min_nm.min(0.0),
                v_ed_y_n: env.shear_y_max_abs_n,
                v_ed_z_n: env.shear_z_max_abs_n,
                t_ed_nm: end_forces[3].abs().max(end_forces[9].abs()),
                stations,
            });

            if rec.is_column {
                let drift =
                    governing_sol.member_chord_drift_ratio(&model, rec.start_femr, rec.end_femr)?;
                max_drift_ratio = max_drift_ratio.max(drift);

                let limit = rec.story_drift_limit_ratio.unwrap_or(drift_limit_default);
                if drift > limit {
                    let diag = Diagnostic {
                        node: Some(rec.pig_id),
                        code: "FEMR_DRIFT_EXCEEDED".to_owned(),
                        message: format!(
                            "column {} drift ratio {:.5} exceeds limit {:.5} under load case '{}'",
                            rec.pig_id, drift, limit, lc_spec.name
                        ),
                        severity: DiagnosticSeverity::Error,
                    };
                    record_worst_diagnostic(&mut drift_failures, rec.pig_id, drift, diag);
                }
            }

            if let Some((ratio, diag)) =
                check_member_design(rec, &model, &lc, &governing_sol, &pack)?
            {
                max_utilization_ratio = max_utilization_ratio.max(ratio);
                if let Some(d) = diag {
                    record_worst_diagnostic(&mut member_failures, rec.pig_id, ratio, d);
                }
            }
        }
    }

    for (_, diag) in drift_failures.into_values() {
        diagnostics.push(diag);
    }
    for (_, diag) in member_failures.into_values() {
        diagnostics.push(diag);
    }

    let mut fundamental_freq_hz = None;
    let mut fundamental_period_s = None;
    let mut modal_mass_participation_x = None;
    let mut modal_mass_participation_y = None;
    let mut modal_solution = None;

    let effective_modal_modes = if config.modal_modes > 0 {
        config.modal_modes
    } else if !collected.response_spectra.is_empty() {
        GlobalDofMap::from_model(&model)
            .map(|dm| dm.n_free().min(6))
            .unwrap_or(0)
    } else {
        0
    };

    if effective_modal_modes > 0 {
        let modal_cfg = ModalConfig {
            dtype: config.dtype,
            num_modes: effective_modal_modes,
            mass_formulation: MassFormulation::Consistent,
        };
        let modal_fallback_node = records
            .first()
            .map(|r| r.pig_id)
            .or_else(|| collected.nodes.first().map(|n| n.pig_id));
        match solve_modal_analysis::<R>(client, &model, &modal_cfg) {
            Ok(modal_sol) => {
                if let Some(first_mode) = modal_sol.modes.first() {
                    fundamental_freq_hz = Some(first_mode.frequency_hz);
                    fundamental_period_s = Some(first_mode.period_s);
                    modal_mass_participation_x = Some(modal_sol.cumulative_mass_participation[0]);
                    modal_mass_participation_y = Some(modal_sol.cumulative_mass_participation[1]);

                    if let Some(min_f) = config.min_fundamental_freq_hz
                        && first_mode.frequency_hz < min_f
                    {
                        diagnostics.push(Diagnostic {
                            node: modal_fallback_node,
                            code: "FEMR_LOW_FUNDAMENTAL_FREQ".to_owned(),
                            message: format!(
                                "fundamental natural frequency {:.3} Hz is below minimum {:.3} Hz (T1 = {:.3} s)",
                                first_mode.frequency_hz, min_f, first_mode.period_s
                            ),
                            severity: DiagnosticSeverity::Warning,
                        });
                    }
                }
                modal_solution = Some(modal_sol);
            }
            Err(err) => {
                diagnostics.push(Diagnostic {
                    node: modal_fallback_node,
                    code: "FEMR_MODAL_FAILED".to_owned(),
                    message: format!("structural modal eigenvalue analysis failed: {err}"),
                    severity: DiagnosticSeverity::Error,
                });
            }
        }
    }

    let first_spectrum = if let Some(ref modal_sol) = modal_solution {
        evaluate_response_spectra(
            &model,
            modal_sol,
            &collected.response_spectra,
            &mut diagnostics,
            &mut adv_metrics,
        )
    } else {
        None
    };

    if !collected.pushovers.is_empty() {
        let node_name_to_femr: BTreeMap<String, FemrNodeId> = collected
            .nodes
            .iter()
            .filter_map(|n| {
                pig_to_femr_node
                    .get(&n.pig_id)
                    .map(|&fid| (n.name.clone(), fid))
            })
            .collect();
        let member_name_to_elem: BTreeMap<String, ElementId> = collected
            .members
            .iter()
            .filter_map(|m| {
                pig_to_femr_elem
                    .get(&m.pig_id)
                    .map(|&eid| (m.name.clone(), eid))
            })
            .collect();
        let lookup = StructuralKeyLookup {
            node_name_to_femr: &node_name_to_femr,
            pig_to_femr_node: &pig_to_femr_node,
            member_name_to_elem: &member_name_to_elem,
            pig_to_femr_elem: &pig_to_femr_elem,
        };
        let modal_and_spec = modal_solution.as_ref().zip(first_spectrum.as_ref());
        evaluate_pushovers(
            &model,
            &collected.pushovers,
            &lookup,
            modal_and_spec,
            &mut diagnostics,
            &mut adv_metrics,
        );
    }

    if has_foundations {
        evaluate_foundations(
            &collected.shallow_foundations,
            &collected.pile_foundations,
            &pack,
            &mut diagnostics,
            &mut adv_metrics,
        )?;
    }

    let summary = if solved_cases > 0 || adv_metrics.foundations_checked > 0 {
        Some(StructuralSummary {
            max_displacement_m,
            max_equilibrium_residual,
            max_drift_ratio,
            max_utilization_ratio,
            load_cases_evaluated: solved_cases,
            members_checked: records.len(),
            pdelta_converged: pdelta_attempted.then_some(pdelta_all_converged),
            fundamental_freq_hz,
            fundamental_period_s,
            modal_mass_participation_x,
            modal_mass_participation_y,
            seismic_base_shear_kn: adv_metrics.seismic_base_shear_kn,
            seismic_effective_mass_ratio: adv_metrics.seismic_effective_mass_ratio,
            pushover_peak_base_shear_kn: adv_metrics.pushover_peak_base_shear_kn,
            pushover_ductility_demand: adv_metrics.pushover_ductility_demand,
            max_foundation_utilization: adv_metrics.max_foundation_utilization,
            foundations_checked: adv_metrics.foundations_checked,
        })
    } else {
        None
    };

    Ok(StructuralReport {
        active: true,
        watched_nodes: watched_nodes.into_iter().collect(),
        diagnostics,
        summary,
        member_forces,
        nodal_displacements,
    })
}

fn collect_structural(snapshot: &PigSnapshot) -> Result<CollectedStructural, PigError> {
    let mut watched_nodes = BTreeSet::new();
    let mut nodes = Vec::new();
    let mut members = Vec::new();
    let mut slabs = Vec::new();
    let mut load_cases = Vec::new();
    let mut code_pack: Option<(NodeId, DesignCodePack, Option<f64>)> = None;
    let mut response_spectra = Vec::new();
    let mut pushovers = Vec::new();
    let mut shallow_foundations = Vec::new();
    let mut pile_foundations = Vec::new();
    let mut has_any_spec = false;

    for (&id, node) in &snapshot.nodes {
        let Some(spec) = parse_physics_spec(node)? else {
            continue;
        };
        match spec {
            PigPhysicsSpec::StructuralNode {
                coords_m,
                restraint,
                lumped_mass_kg,
            } => {
                has_any_spec = true;
                collect_anchor_target_ids(node, &mut watched_nodes);
                let resolved_coords = resolve_node_position(snapshot, node, coords_m)?;
                nodes.push(ParsedStructuralNode {
                    pig_id: id,
                    name: node.name.clone(),
                    coords_m: resolved_coords,
                    restraint,
                    lumped_mass_kg,
                });
            }
            PigPhysicsSpec::StructuralColumn {
                start_node,
                end_node,
                material,
                section,
                member_design,
                ref_vector,
                timoshenko,
                story_drift_limit_ratio,
            } => {
                has_any_spec = true;
                collect_anchor_target_ids(node, &mut watched_nodes);
                if let Some(lim) = story_drift_limit_ratio
                    && (!lim.is_finite() || lim <= 0.0)
                {
                    return Err(PigError::InvalidParameter(format!(
                        "column {id} story_drift_limit_ratio must be finite and > 0, got {lim}"
                    )));
                }
                members.push(ParsedMemberSpec {
                    pig_id: id,
                    name: node.name.clone(),
                    is_column: true,
                    start_node,
                    end_node,
                    material,
                    section,
                    member_design,
                    ref_vector,
                    timoshenko,
                    story_drift_limit_ratio,
                });
            }
            PigPhysicsSpec::StructuralBeam {
                start_node,
                end_node,
                material,
                section,
                member_design,
                ref_vector,
                timoshenko,
            } => {
                has_any_spec = true;
                collect_anchor_target_ids(node, &mut watched_nodes);
                members.push(ParsedMemberSpec {
                    pig_id: id,
                    name: node.name.clone(),
                    is_column: false,
                    start_node,
                    end_node,
                    material,
                    section,
                    member_design,
                    ref_vector,
                    timoshenko,
                    story_drift_limit_ratio: None,
                });
            }
            PigPhysicsSpec::StructuralSlab {
                nodes: corner_nodes,
                thickness_m,
                material,
            } => {
                has_any_spec = true;
                collect_anchor_target_ids(node, &mut watched_nodes);
                slabs.push(ParsedSlabSpec {
                    nodes: corner_nodes,
                    thickness_m,
                    material,
                });
            }
            PigPhysicsSpec::StructuralLoadCase {
                name,
                nodal_loads,
                beam_loads,
                gravity_m_s2,
                load_factor,
                pdelta,
            } => {
                has_any_spec = true;
                collect_anchor_target_ids(node, &mut watched_nodes);
                if !load_factor.is_finite() {
                    return Err(PigError::InvalidParameter(format!(
                        "load case {id} load_factor must be finite, got {load_factor}"
                    )));
                }
                load_cases.push(ParsedLoadCaseSpec {
                    pig_id: Some(id),
                    name,
                    nodal_loads,
                    beam_loads,
                    gravity_m_s2,
                    load_factor,
                    pdelta,
                });
            }
            PigPhysicsSpec::StructuralCodePack {
                pack_id,
                custom_pack,
                max_drift_ratio,
            } => {
                has_any_spec = true;
                collect_anchor_target_ids(node, &mut watched_nodes);
                if code_pack.is_some() {
                    return Err(PigError::InvalidParameter(
                        "snapshot contains multiple StructuralCodePack nodes".to_owned(),
                    ));
                }
                if let Some(lim) = max_drift_ratio
                    && (!lim.is_finite() || lim <= 0.0)
                {
                    return Err(PigError::InvalidParameter(format!(
                        "code pack {id} max_drift_ratio must be finite and > 0, got {lim}"
                    )));
                }
                let resolved_pack = match (custom_pack, pack_id) {
                    (Some(custom), _) => {
                        custom.validate()?;
                        custom
                    }
                    (None, Some(pid)) => DesignCodePack::builtin(&pid)?,
                    (None, None) => DesignCodePack::builtin("iso-baseline")?,
                };
                code_pack = Some((id, resolved_pack, max_drift_ratio));
            }
            PigPhysicsSpec::StructuralResponseSpectrum {
                spectrum,
                direction,
                combination,
                max_base_shear_kn,
                min_effective_mass_ratio,
            } => {
                has_any_spec = true;
                collect_anchor_target_ids(node, &mut watched_nodes);
                response_spectra.push(ParsedResponseSpectrum {
                    pig_id: id,
                    spectrum,
                    direction,
                    combination,
                    max_base_shear_kn,
                    min_effective_mass_ratio,
                });
            }
            PigPhysicsSpec::StructuralPushover {
                control_node_key,
                control_dof,
                target_displacement_m,
                initial_steps,
                lateral_loads,
                hinges,
                max_ductility_demand,
            } => {
                has_any_spec = true;
                collect_anchor_target_ids(node, &mut watched_nodes);
                pushovers.push(ParsedPushover {
                    pig_id: id,
                    control_node_key,
                    control_dof,
                    target_displacement_m,
                    initial_steps,
                    lateral_loads,
                    hinges,
                    max_ductility_demand,
                });
            }
            PigPhysicsSpec::StructuralShallowFoundation {
                width_bx_m,
                length_ly_m,
                thickness_h_m,
                embedment_d_m,
                column_cx_m,
                column_cy_m,
                effective_depth_d_m,
                cohesion_kpa,
                friction_angle_deg,
                unit_weight_kn_m3,
                base_friction_coeff,
                bearing_safety_factor,
                axial_n_kn,
                shear_vx_kn,
                shear_vy_kn,
                moment_mx_knm,
                moment_my_knm,
                fck_mpa,
                code_pack_id,
            } => {
                has_any_spec = true;
                collect_anchor_target_ids(node, &mut watched_nodes);
                shallow_foundations.push(ParsedShallowFoundation {
                    pig_id: id,
                    input: ShallowFootingInput {
                        width_bx_m,
                        length_ly_m,
                        thickness_h_m,
                        embedment_d_m,
                        column_cx_m,
                        column_cy_m,
                        effective_depth_d_m,
                        cohesion_kpa,
                        friction_angle_deg,
                        unit_weight_kn_m3,
                        base_friction_coeff,
                        bearing_safety_factor,
                        axial_n_kn,
                        shear_vx_kn,
                        shear_vy_kn,
                        moment_mx_knm,
                        moment_my_knm,
                        fck_mpa,
                    },
                    code_pack_id,
                });
            }
            PigPhysicsSpec::StructuralPileFoundation {
                piles,
                axial_capacity_kn,
                tension_capacity_kn,
                lateral_capacity_kn,
                pile_axial_stiffness_kn_m,
                group_efficiency,
                axial_n_kn,
                shear_vx_kn,
                shear_vy_kn,
                moment_mx_knm,
                moment_my_knm,
            } => {
                has_any_spec = true;
                collect_anchor_target_ids(node, &mut watched_nodes);
                pile_foundations.push(ParsedPileFoundation {
                    pig_id: id,
                    input: PileGroupInput {
                        piles: to_pile_coordinates(&piles),
                        axial_capacity_kn,
                        tension_capacity_kn,
                        lateral_capacity_kn,
                        pile_axial_stiffness_kn_m,
                        group_efficiency,
                        axial_n_kn,
                        shear_vx_kn,
                        shear_vy_kn,
                        moment_mx_knm,
                        moment_my_knm,
                    },
                });
            }
            _ => {}
        }
    }

    Ok(CollectedStructural {
        watched_nodes,
        nodes,
        members,
        slabs,
        load_cases,
        code_pack,
        response_spectra,
        pushovers,
        shallow_foundations,
        pile_foundations,
        has_any_spec,
    })
}

type StructuralBuildResult = (
    StructuralModel,
    Vec<MemberRecord>,
    BTreeMap<NodeId, FemrNodeId>,
    BTreeMap<NodeId, ElementId>,
);

fn build_femr_model(
    nodes: &[ParsedStructuralNode],
    members: &[ParsedMemberSpec],
    slabs: &[ParsedSlabSpec],
    watched_nodes: &mut BTreeSet<NodeId>,
) -> Result<StructuralBuildResult, PigError> {
    let mut model = StructuralModel::new();
    let mut pig_to_femr_node: BTreeMap<NodeId, FemrNodeId> = BTreeMap::new();
    let mut pig_coords: BTreeMap<NodeId, [f64; 3]> = BTreeMap::new();

    for (idx, n) in nodes.iter().enumerate() {
        let fid = FemrNodeId(u32::try_from(idx + 1).map_err(|_| {
            PigError::InvalidParameter("structural node count exceeds u32".to_owned())
        })?);
        let mut femr_node = Node::with_restraint(fid, n.coords_m, n.restraint);
        femr_node.lumped_mass_kg = n.lumped_mass_kg;
        model.add_node(femr_node)?;
        pig_to_femr_node.insert(n.pig_id, fid);
        pig_coords.insert(n.pig_id, n.coords_m);
    }

    let mut next_mat_id = 1_u32;
    let mut next_sec_id = 1_u32;
    let mut next_elem_id = 1_u32;

    let mut pig_to_femr_elem: BTreeMap<NodeId, ElementId> = BTreeMap::new();
    let mut records = Vec::with_capacity(members.len());

    for m in members {
        watched_nodes.insert(m.start_node);
        watched_nodes.insert(m.end_node);

        let start_femr = *pig_to_femr_node
            .get(&m.start_node)
            .ok_or(PigError::NodeNotFound(m.start_node))?;
        let end_femr = *pig_to_femr_node
            .get(&m.end_node)
            .ok_or(PigError::NodeNotFound(m.end_node))?;
        let start_coords = *pig_coords
            .get(&m.start_node)
            .ok_or(PigError::NodeNotFound(m.start_node))?;
        let end_coords = *pig_coords
            .get(&m.end_node)
            .ok_or(PigError::NodeNotFound(m.end_node))?;

        let mat_id = MaterialId(next_mat_id);
        next_mat_id = next_mat_id.saturating_add(1);
        let mat: Material = m.material.to_material(mat_id)?;
        let density_kg_m3 = mat.density_kg_m3();
        model.add_material(mat)?;

        let sec_id = SectionId(next_sec_id);
        next_sec_id = next_sec_id.saturating_add(1);
        let beam_section = m.section.to_beam_section()?;
        model.add_section(Section::beam(
            sec_id,
            format!("sec_{}", m.pig_id),
            beam_section,
        )?)?;

        let (_frame, length_m) = beam_local_frame(start_coords, end_coords, m.ref_vector)?;

        let elem_id = ElementId(next_elem_id);
        next_elem_id = next_elem_id.saturating_add(1);
        model.add_element(Element::new(
            elem_id,
            ElementKind::Beam2 {
                nodes: [start_femr, end_femr],
                section: sec_id,
                material: mat_id,
                ref_vector: m.ref_vector,
                timoshenko: m.timoshenko,
            },
        ))?;
        pig_to_femr_elem.insert(m.pig_id, elem_id);

        records.push(MemberRecord {
            pig_id: m.pig_id,
            elem_id,
            is_column: m.is_column,
            start_femr,
            end_femr,
            length_m,
            beam_section,
            section_dims: m.section.dimensions_m(),
            is_steel_s355: matches!(m.material, StructuralMaterialSpec::SteelS355),
            elastic_modulus_pa: m.material.elastic_modulus_pa(),
            density_kg_m3,
            member_design: m.member_design,
            story_drift_limit_ratio: m.story_drift_limit_ratio,
        });
    }

    for slab in slabs {
        let mut corner_ids = [FemrNodeId(0); 4];
        for (slot, &nid) in corner_ids.iter_mut().zip(slab.nodes.iter()) {
            watched_nodes.insert(nid);
            *slot = *pig_to_femr_node
                .get(&nid)
                .ok_or(PigError::NodeNotFound(nid))?;
        }
        let mat_id = MaterialId(next_mat_id);
        next_mat_id = next_mat_id.saturating_add(1);
        model.add_material(slab.material.to_material(mat_id)?)?;

        let sec_id = SectionId(next_sec_id);
        next_sec_id = next_sec_id.saturating_add(1);
        model.add_section(Section::shell(sec_id, "SlabShell", slab.thickness_m)?)?;

        let elem_id = ElementId(next_elem_id);
        next_elem_id = next_elem_id.saturating_add(1);
        model.add_element(Element::new(
            elem_id,
            ElementKind::Shell4 {
                nodes: corner_ids,
                section: sec_id,
                material: mat_id,
            },
        ))?;
    }

    Ok((model, records, pig_to_femr_node, pig_to_femr_elem))
}

fn build_femr_load_case(
    id: LoadCaseId,
    spec: &ParsedLoadCaseSpec,
    pig_to_femr_node: &BTreeMap<NodeId, FemrNodeId>,
    pig_to_femr_elem: &BTreeMap<NodeId, ElementId>,
    watched_nodes: &mut BTreeSet<NodeId>,
) -> Result<LoadCase, PigError> {
    let mut lc = LoadCase::new(id, spec.name.clone());
    let f = spec.load_factor;

    for nl in &spec.nodal_loads {
        watched_nodes.insert(nl.node);
        let femr_node = *pig_to_femr_node
            .get(&nl.node)
            .ok_or(PigError::NodeNotFound(nl.node))?;
        lc.nodal_loads.push(NodalLoad {
            node: femr_node,
            forces_nm: nl.forces_nm.map(|v| v * f),
        });
    }

    for bl in &spec.beam_loads {
        watched_nodes.insert(bl.member);
        let femr_elem = *pig_to_femr_elem
            .get(&bl.member)
            .ok_or(PigError::NodeNotFound(bl.member))?;
        lc.beam_loads.push(BeamDistributedLoad {
            element: femr_elem,
            local_force_n_per_m: bl.local_force_n_per_m.map(|v| v * f),
        });
    }

    lc.gravity_m_s2 = spec.gravity_m_s2.map(|g| g.map(|v| v * f));
    Ok(lc)
}

fn estimate_load_norm(
    lc: &LoadCase,
    records: &[MemberRecord],
    elem_len: &BTreeMap<ElementId, f64>,
) -> f64 {
    let mut sq = 0.0_f64;
    for nl in &lc.nodal_loads {
        for val in nl.forces_nm {
            sq += val * val;
        }
    }
    for bl in &lc.beam_loads {
        let len = elem_len.get(&bl.element).copied().unwrap_or(1.0);
        for q in bl.local_force_n_per_m {
            let total = q * len;
            sq += total * total;
        }
    }
    if let Some(g) = lc.gravity_m_s2 {
        let g_mag = (g[0] * g[0] + g[1] * g[1] + g[2] * g[2]).sqrt();
        for rec in records {
            let wt = rec.density_kg_m3 * rec.beam_section.area_m2 * rec.length_m * g_mag;
            sq += wt * wt;
        }
    }
    sq.sqrt()
}

fn check_member_design(
    rec: &MemberRecord,
    model: &StructuralModel,
    lc: &LoadCase,
    sol: &femr::solver::StaticSolution,
    pack: &DesignCodePack,
) -> Result<Option<(f64, Option<Diagnostic>)>, PigError> {
    let design = match rec.member_design {
        Some(d) => d,
        None => {
            if rec.is_steel_s355 {
                StructuralMemberDesign::Steel {
                    fy_pa: DEFAULT_STEEL_S355_FY_PA,
                    effective_length_factor_y: 1.0,
                    effective_length_factor_z: 1.0,
                }
            } else {
                return Ok(None);
            }
        }
    };

    let end_forces = sol.beam_end_force(rec.elem_id)?;

    // `beam_end_forces` follows [Fx1, Fy1, Fz1, Mx1, My1, Mz1, Fx2, Fy2, Fz2, Mx2, My2, Mz2].
    // Positive compression axial force corresponds to +Fx1 / -Fx2.
    let n_ed_n = 0.5 * (end_forces[0] - end_forces[6]);
    let vy_ed_n = end_forces[1].abs().max(end_forces[7].abs());
    let vz_ed_n = end_forces[2].abs().max(end_forces[8].abs());
    let spans = sol.beam_span_moments(model, lc, rec.elem_id)?;
    let my_ed_nm = spans.moment_y_max_abs_nm;
    let mz_ed_nm = spans.moment_z_max_abs_nm;

    match design {
        StructuralMemberDesign::Steel {
            fy_pa,
            effective_length_factor_y,
            effective_length_factor_z,
        } => {
            let input = SteelMemberInput {
                section: rec.beam_section,
                fy_pa,
                elastic_modulus_pa: rec.elastic_modulus_pa,
                length_m: rec.length_m,
                effective_length_factor_y,
                effective_length_factor_z,
                n_ed_n,
                my_ed_nm,
                mz_ed_nm,
                vy_ed_n,
                vz_ed_n,
            };
            let res = check_steel_member(&input, pack)?;
            let gov_ratio = res
                .combined_interaction_ratio
                .max(res.axial_buckling_ratio)
                .max(res.bending_y_ratio)
                .max(res.bending_z_ratio)
                .max(res.shear_ratio);
            let diag = (!res.passed).then(|| Diagnostic {
                node: Some(rec.pig_id),
                code: "FEMR_MEMBER_OVERSTRESSED".to_owned(),
                message: format!(
                    "steel member {} exceeds resistance (interaction {:.3}, shear {:.3}) in '{}'",
                    rec.pig_id, res.combined_interaction_ratio, res.shear_ratio, lc.name
                ),
                severity: DiagnosticSeverity::Error,
            });
            Ok(Some((gov_ratio, diag)))
        }
        StructuralMemberDesign::RcColumn {
            fck_pa,
            fyk_pa,
            cover_m,
            as_total_m2,
            width_m,
            depth_m,
        } => {
            let (w, d) = resolve_rc_dims(rec, width_m, depth_m)?;
            let input = RcColumnInput {
                width_m: w,
                depth_m: d,
                cover_m,
                fck_pa,
                fyk_pa,
                as_total_m2,
                n_ed_n,
                m_ed_nm: my_ed_nm.hypot(mz_ed_nm),
            };
            let res = check_rc_column_pm(&input, pack)?;
            let diag = (!res.passed).then(|| Diagnostic {
                node: Some(rec.pig_id),
                code: "FEMR_MEMBER_OVERSTRESSED".to_owned(),
                message: format!(
                    "RC column {} fails P-M / rebar check (interaction {:.3}) in '{}'",
                    rec.pig_id, res.interaction_ratio, lc.name
                ),
                severity: DiagnosticSeverity::Error,
            });
            Ok(Some((res.interaction_ratio, diag)))
        }
        StructuralMemberDesign::RcBeam {
            fck_pa,
            fyk_pa,
            cover_m,
            link_dia_mm,
            main_bar_dia_mm,
            width_m,
            depth_m,
        } => {
            let (w, d) = resolve_rc_dims(rec, width_m, depth_m)?;
            let input = RcBeamInput {
                width_m: w,
                depth_m: d,
                cover_m,
                fck_pa,
                fyk_pa,
                m_ed_nm: my_ed_nm.hypot(mz_ed_nm),
                v_ed_n: vy_ed_n.hypot(vz_ed_n),
                link_dia_mm,
                main_bar_dia_mm,
            };
            let res = design_rc_beam(&input, pack)?;
            let diag = (!res.passed).then(|| Diagnostic {
                node: Some(rec.pig_id),
                code: "FEMR_MEMBER_OVERSTRESSED".to_owned(),
                message: format!(
                    "RC beam {} fails flexure/shear design (utilization {:.3}) in '{}'",
                    rec.pig_id, res.utilization_flexure, lc.name
                ),
                severity: DiagnosticSeverity::Error,
            });
            Ok(Some((res.utilization_flexure, diag)))
        }
    }
}

fn resolve_rc_dims(
    rec: &MemberRecord,
    width_override: Option<f64>,
    depth_override: Option<f64>,
) -> Result<(f64, f64), PigError> {
    let width = width_override
        .or_else(|| rec.section_dims.map(|(w, _)| w))
        .ok_or_else(|| {
            PigError::InvalidParameter(format!(
                "RC member {} requires explicit width_m when using a custom BeamSection",
                rec.pig_id
            ))
        })?;
    let depth = depth_override
        .or_else(|| rec.section_dims.map(|(_, d)| d))
        .ok_or_else(|| {
            PigError::InvalidParameter(format!(
                "RC member {} requires explicit depth_m when using a custom BeamSection",
                rec.pig_id
            ))
        })?;
    Ok((width, depth))
}

fn solve_failed_diagnostic(node: Option<NodeId>, lc_name: &str, detail: &str) -> Diagnostic {
    Diagnostic {
        node,
        code: "FEMR_SOLVE_FAILED".to_owned(),
        message: format!("structural FEA solve failed for load case '{lc_name}': {detail}"),
        severity: DiagnosticSeverity::Error,
    }
}

fn record_worst_diagnostic(
    map: &mut BTreeMap<NodeId, (f64, Diagnostic)>,
    node: NodeId,
    metric: f64,
    diag: Diagnostic,
) {
    match map.get_mut(&node) {
        Some((prev, prev_diag)) => {
            if metric > *prev {
                *prev = metric;
                *prev_diag = diag;
            }
        }
        None => {
            map.insert(node, (metric, diag));
        }
    }
}
