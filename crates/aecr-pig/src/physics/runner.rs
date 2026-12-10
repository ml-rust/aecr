//! Unified Tier 2 multi-physics verification orchestrator over [`PigSnapshot`] and
//! [`VerificationPipeline`].

use numr::algorithm::iterative::IterativeSolvers;
use numr::algorithm::linalg::LinearAlgebraAlgorithms;
use numr::dtype::DType;
use numr::ops::{ScalarOps, TensorOps};
use numr::runtime::Runtime;
use numr::runtime::cpu::{CpuDevice, CpuRuntime};

use crate::error::PigError;
use crate::graph::PigSnapshot;
use crate::ids::{NodeId, RevisionId};
use crate::physics::acoustics::{MepAcousticsSummary, verify_mep_acoustics};
use crate::physics::electrical::{ElectricalEvalConfig, ElectricalSummary, verify_electrical};
use crate::physics::mep::{
    FireSprinklerEvalConfig, FireSprinklerSummary, MepHydraulicsEvalConfig, MepHydraulicsSummary,
    MepThermalSummary, verify_fire_sprinkler, verify_mep_hydraulics, verify_mep_thermal,
};
use crate::physics::structural::{
    MemberForceRecord, NodalDisplacementRecord, StructuralEvalConfig, StructuralSummary,
    verify_structural,
};
use crate::verify::{
    CheckKind, Diagnostic, DiagnosticSeverity, VerificationPipeline, VerificationTier,
};

/// Configuration parameters for Tier 2 multi-physics verification across all disciplines.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tier2Config {
    /// Floating-point precision on `numr::Runtime` (`DType::F64` or `DType::F32`).
    pub dtype: DType,
    /// Fallback horizontal inter-story drift ratio limit (`delta_horiz / height`) for columns.
    pub default_max_drift_ratio: f64,
    /// Run P-Delta geometric nonlinear analysis in addition to linear static FEA.
    pub structural_pdelta: bool,
    /// Maximum P-Delta fixed-point iterations (`>= 1`).
    pub structural_pdelta_max_iters: usize,
    /// Optional structural equilibrium residual tolerance override (`None` = dtype-scaled).
    pub structural_equilibrium_tol: Option<f64>,
    /// Number of lowest vibration modes to compute in structural modal analysis (`0` disables).
    pub structural_modal_modes: usize,
    /// Optional minimum allowable fundamental natural frequency `f_1` in Hz.
    pub structural_min_fundamental_freq_hz: Option<f64>,
    /// Fallback electrical system MVA base when no `ElectricalNetworkConfig` node exists.
    pub electrical_base_mva: f64,
    /// Fallback electrical system frequency in Hz when no `ElectricalNetworkConfig` node exists.
    pub electrical_freq_hz: f64,
    /// Fallback maximum Newton-Raphson power flow iterations.
    pub electrical_max_pf_iters: usize,
    /// Optional electrical power-flow mismatch tolerance override (`None` = dtype-scaled).
    pub electrical_pf_tol_pu: Option<f64>,
    /// Fallback minimum junction gauge pressure in pascals (`Pa`) for MEP pipe networks.
    pub mep_default_min_pressure_pa: Option<f64>,
    /// Fallback maximum pipe velocity in `m/s` for MEP pipe networks.
    pub mep_default_max_velocity_m_s: Option<f64>,
}

impl Default for Tier2Config {
    fn default() -> Self {
        Self {
            dtype: DType::F64,
            default_max_drift_ratio: 1.0 / 300.0,
            structural_pdelta: true,
            structural_pdelta_max_iters: 20,
            structural_equilibrium_tol: None,
            structural_modal_modes: 0,
            structural_min_fundamental_freq_hz: None,
            electrical_base_mva: 10.0,
            electrical_freq_hz: 50.0,
            electrical_max_pf_iters: 50,
            electrical_pf_tol_pu: None,
            mep_default_min_pressure_pa: None,
            mep_default_max_velocity_m_s: None,
        }
    }
}

/// Per-discipline verification outcome and watched PIG node scope.
#[derive(Debug, Clone, PartialEq)]
pub struct DisciplineRunReport {
    /// Verification check classification.
    pub check: CheckKind,
    /// `true` when the snapshot contains engineering specs for this discipline.
    pub active: bool,
    /// Sorted PIG [`NodeId`]s watched by this check for scoped stale invalidation.
    pub watched_nodes: Vec<NodeId>,
    /// Diagnostics produced by this discipline's verification pass.
    pub diagnostics: Vec<Diagnostic>,
}

/// Complete Tier 2 multi-physics verification report across structural, electrical, and MEP.
#[derive(Debug, Clone, PartialEq)]
pub struct Tier2Report {
    /// Revision of the evaluated [`PigSnapshot`].
    pub revision: RevisionId,
    /// Structural global FEA and code-check outcome (`CheckKind::GlobalFea`).
    pub structural: DisciplineRunReport,
    /// Quantitative structural summary when structural FEA solved cleanly.
    pub structural_summary: Option<StructuralSummary>,
    /// Per-member internal force envelopes and station diagrams across solved load cases.
    pub member_forces: Vec<MemberForceRecord>,
    /// Per-node global displacements across solved load cases.
    pub nodal_displacements: Vec<NodalDisplacementRecord>,
    /// Electrical AC power flow, fault, and cable check outcome (`CheckKind::ElectricalPower`).
    pub electrical: DisciplineRunReport,
    /// Quantitative electrical summary when AC power flow converged cleanly.
    pub electrical_summary: Option<ElectricalSummary>,
    /// MEP ASHRAE RTS and OTTV outcome (`CheckKind::MepThermal`).
    pub mep_thermal: DisciplineRunReport,
    /// Quantitative MEP thermal summary when thermal zones were evaluated.
    pub mep_thermal_summary: Option<MepThermalSummary>,
    /// MEP pressurized pipe hydraulics outcome (`CheckKind::MepHydraulics`).
    pub mep_hydraulics: DisciplineRunReport,
    /// Quantitative MEP hydraulic summary when GGA balanced cleanly.
    pub mep_hydraulics_summary: Option<MepHydraulicsSummary>,
    /// Fire sprinkler remote-area hydraulic outcome (`CheckKind::FireSprinkler`).
    pub fire_sprinkler: DisciplineRunReport,
    /// Quantitative fire sprinkler summary when sprinkler systems evaluated cleanly.
    pub fire_sprinkler_summary: Option<FireSprinklerSummary>,
    /// ISO 3382 room acoustics and IEC 60268-16 STI outcome (`CheckKind::MepAcoustics`).
    pub mep_acoustics: DisciplineRunReport,
    /// Quantitative room acoustics summary when acoustic rooms were evaluated.
    pub mep_acoustics_summary: Option<MepAcousticsSummary>,
}

impl Tier2Report {
    /// Returns references to all six discipline reports in canonical order.
    pub fn disciplines(&self) -> [&DisciplineRunReport; 6] {
        [
            &self.structural,
            &self.electrical,
            &self.mep_thermal,
            &self.mep_hydraulics,
            &self.fire_sprinkler,
            &self.mep_acoustics,
        ]
    }

    /// Collects all diagnostics across all five Tier 2 disciplines.
    pub fn all_diagnostics(&self) -> Vec<Diagnostic> {
        let total = self.disciplines().iter().map(|d| d.diagnostics.len()).sum();
        let mut out = Vec::with_capacity(total);
        for disc in self.disciplines() {
            out.extend(disc.diagnostics.iter().cloned());
        }
        out
    }

    /// Returns `true` when no discipline reported a [`DiagnosticSeverity::Error`].
    pub fn is_passed(&self) -> bool {
        self.disciplines().iter().all(|d| {
            !d.diagnostics
                .iter()
                .any(|diag| diag.severity == DiagnosticSeverity::Error)
        })
    }

    /// Looks up the discipline report matching `check`, if covered by Tier 2 physics.
    pub fn discipline(&self, check: CheckKind) -> Option<&DisciplineRunReport> {
        match check {
            CheckKind::GlobalFea => Some(&self.structural),
            CheckKind::ElectricalPower => Some(&self.electrical),
            CheckKind::MepThermal => Some(&self.mep_thermal),
            CheckKind::MepHydraulics => Some(&self.mep_hydraulics),
            CheckKind::FireSprinkler => Some(&self.fire_sprinkler),
            CheckKind::MepAcoustics => Some(&self.mep_acoustics),
            _ => None,
        }
    }
}

/// Runs all Tier 2 physics solvers (`femr`, `electr`, `mepr`) against `snapshot` on `client`.
pub fn verify_snapshot_tier2<R>(
    client: &R::Client,
    snapshot: &PigSnapshot,
    config: &Tier2Config,
) -> Result<Tier2Report, PigError>
where
    R: Runtime<DType = DType>,
    R::Client: TensorOps<R> + ScalarOps<R> + LinearAlgebraAlgorithms<R> + IterativeSolvers<R>,
{
    let structural_cfg = StructuralEvalConfig {
        dtype: config.dtype,
        default_max_drift_ratio: config.default_max_drift_ratio,
        enable_pdelta: config.structural_pdelta,
        pdelta_max_iters: config.structural_pdelta_max_iters,
        equilibrium_residual_tol: config.structural_equilibrium_tol,
        modal_modes: config.structural_modal_modes,
        min_fundamental_freq_hz: config.structural_min_fundamental_freq_hz,
    };
    let electrical_cfg = ElectricalEvalConfig {
        dtype: config.dtype,
        default_base_mva: config.electrical_base_mva,
        default_freq_hz: config.electrical_freq_hz,
        default_max_pf_iters: config.electrical_max_pf_iters,
        default_pf_tol_pu: config.electrical_pf_tol_pu,
    };
    let hyd_cfg = MepHydraulicsEvalConfig {
        dtype: config.dtype,
        default_min_pressure_pa: config.mep_default_min_pressure_pa,
        default_max_velocity_m_s: config.mep_default_max_velocity_m_s,
    };
    let fire_cfg = FireSprinklerEvalConfig {
        dtype: config.dtype,
    };

    let s_rep = verify_structural::<R>(client, snapshot, &structural_cfg)?;
    let e_rep = verify_electrical::<R>(client, snapshot, &electrical_cfg)?;
    let t_rep = verify_mep_thermal(snapshot)?;
    let h_rep = verify_mep_hydraulics::<R>(client, snapshot, &hyd_cfg)?;
    let f_rep = verify_fire_sprinkler::<R>(client, snapshot, &fire_cfg)?;
    let a_rep = verify_mep_acoustics(snapshot)?;

    Ok(Tier2Report {
        revision: snapshot.revision,
        structural: DisciplineRunReport {
            check: CheckKind::GlobalFea,
            active: s_rep.active,
            watched_nodes: s_rep.watched_nodes,
            diagnostics: s_rep.diagnostics,
        },
        structural_summary: s_rep.summary,
        member_forces: s_rep.member_forces,
        nodal_displacements: s_rep.nodal_displacements,
        electrical: DisciplineRunReport {
            check: CheckKind::ElectricalPower,
            active: e_rep.active,
            watched_nodes: e_rep.watched_nodes,
            diagnostics: e_rep.diagnostics,
        },
        electrical_summary: e_rep.summary,
        mep_thermal: DisciplineRunReport {
            check: CheckKind::MepThermal,
            active: t_rep.active,
            watched_nodes: t_rep.watched_nodes,
            diagnostics: t_rep.diagnostics,
        },
        mep_thermal_summary: t_rep.summary,
        mep_hydraulics: DisciplineRunReport {
            check: CheckKind::MepHydraulics,
            active: h_rep.active,
            watched_nodes: h_rep.watched_nodes,
            diagnostics: h_rep.diagnostics,
        },
        mep_hydraulics_summary: h_rep.summary,
        fire_sprinkler: DisciplineRunReport {
            check: CheckKind::FireSprinkler,
            active: f_rep.active,
            watched_nodes: f_rep.watched_nodes,
            diagnostics: f_rep.diagnostics,
        },
        fire_sprinkler_summary: f_rep.summary,
        mep_acoustics: DisciplineRunReport {
            check: CheckKind::MepAcoustics,
            active: a_rep.active,
            watched_nodes: a_rep.watched_nodes,
            diagnostics: a_rep.diagnostics,
        },
        mep_acoustics_summary: a_rep.summary,
    })
}

/// Runs [`verify_snapshot_tier2`] on the default [`CpuRuntime`] client.
pub fn verify_snapshot_tier2_cpu(
    snapshot: &PigSnapshot,
    config: &Tier2Config,
) -> Result<Tier2Report, PigError> {
    let device = CpuDevice::new();
    let client = CpuRuntime::default_client(&device);
    verify_snapshot_tier2::<CpuRuntime>(&client, snapshot, config)
}

/// Evaluates `snapshot`, registers watched [`NodeId`]s per active discipline on `pipeline` when
/// `snapshot.revision == current_revision`, and records revision-matched check results.
///
/// Stale background snapshots (`snapshot.revision != current_revision`) are rejected cleanly by
/// [`VerificationPipeline::record_result`] without overwriting newer graph revisions or watches.
pub fn register_and_run_tier2<R>(
    client: &R::Client,
    snapshot: &PigSnapshot,
    current_revision: RevisionId,
    pipeline: &mut VerificationPipeline,
    config: &Tier2Config,
) -> Result<Tier2Report, PigError>
where
    R: Runtime<DType = DType>,
    R::Client: TensorOps<R> + ScalarOps<R> + LinearAlgebraAlgorithms<R> + IterativeSolvers<R>,
{
    let report = verify_snapshot_tier2::<R>(client, snapshot, config)?;
    let revision_matches = snapshot.revision == current_revision;

    for disc in report.disciplines() {
        let should_record = if disc.active && !disc.watched_nodes.is_empty() {
            if revision_matches {
                pipeline.register_check_for_nodes(
                    disc.check,
                    VerificationTier::Tier2Background,
                    &disc.watched_nodes,
                );
            }
            true
        } else {
            pipeline.get(disc.check).is_some()
        };
        if should_record {
            let _ = pipeline.record_result(
                disc.check,
                snapshot.revision,
                current_revision,
                disc.diagnostics.clone(),
            );
        }
    }

    Ok(report)
}

/// Runs [`register_and_run_tier2`] on the default [`CpuRuntime`] client.
pub fn register_and_run_tier2_cpu(
    snapshot: &PigSnapshot,
    current_revision: RevisionId,
    pipeline: &mut VerificationPipeline,
    config: &Tier2Config,
) -> Result<Tier2Report, PigError> {
    let device = CpuDevice::new();
    let client = CpuRuntime::default_client(&device);
    register_and_run_tier2::<CpuRuntime>(&client, snapshot, current_revision, pipeline, config)
}
