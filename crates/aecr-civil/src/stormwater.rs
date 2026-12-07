//! Regional polynomial IDF storm curves, alternating-block hyetographs, and `hydr` detention routing.

use std::collections::BTreeSet;
use std::f64::consts::PI;

use aecr_pig::{
    CheckKind, Diagnostic, DiagnosticSeverity, NodeId, RevisionId, VerificationPipeline,
    VerificationResult, VerificationTier,
};
use hydr::coupling::{
    CoupledLevelPoolConfig, CoupledLevelPoolSetup, CoupledPoolAttachment, CoupledPoolConnection,
    CoupledPoolInflowBinding, CoupledPoolSupport, RunoffPoolBatch, RunoffPoolConfig,
    RunoffPoolForcingInterval, RunoffPoolInitialState, RunoffPoolMeteorology,
    RunoffPoolOutletBinding, RunoffPoolSetup,
};
use hydr::drainage::NativePipeNetwork;
use hydr::runoff::{
    ReservoirConfig, Subarea, SubcatchmentBatch, SubcatchmentConfig, SubcatchmentDefinition,
    SubcatchmentGeometry, SubcatchmentInput, SubcatchmentParameters, SubcatchmentRouting,
    SubcatchmentState,
};
use hydr::soil::ModifiedGreenAmptParameters;
use hydr::storage::{
    LevelPoolConfig, LevelPoolCurve, LevelPoolElement, LevelPoolKnot, LevelPoolState,
};
use hydr::structures::{
    DirectionPolicy, GateApplicability, GateParameters, StructureCondition, StructureElement,
    StructureLaw, StructureOperatingPoint, StructureOperation, SuppressedRectangularWeirParameters,
    WeirApplicability,
};
use numr::runtime::cpu::{CpuClient, CpuDevice, CpuRuntime, ParallelismConfig};
use serde::{Deserialize, Serialize};

use crate::error::CivilError;

const ORIFICE_CD: f64 = 0.62;
const WEIR_CW: f64 = 1.70;
const GRAVITY_M_PER_S2: f64 = 9.81;
const COMMON_DATUM_LABEL: &str = "Detention pond local invert datum";
const MAX_HYDR_STEP_S: f64 = 15.0;
const MIN_HYDR_STEP_S: f64 = 1e-4;
const MAX_SUBSTEPS_PER_BLOCK: usize = 50_000;
const MAX_CONTINUITY_ERROR_PCT: f64 = 1.0;

/// Regional polynomial Intensity-Duration-Frequency (IDF) storm curve.
///
/// Computes design rainfall intensity `i` in `mm/hr` from storm duration `t` in minutes:
/// `ln(i) = a + b * ln(t) + c * (ln(t))^2 + d * (ln(t))^3`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct IdfCurve {
    /// Constant polynomial term `a`.
    pub a: f64,
    /// Linear `ln(t)` coefficient `b`.
    pub b: f64,
    /// Quadratic `(ln(t))^2` coefficient `c`.
    pub c: f64,
    /// Cubic `(ln(t))^3` coefficient `d`.
    pub d: f64,
    /// Average Recurrence Interval (ARI) in years (for example, `10.0` or `100.0`).
    pub ari_years: f64,
}

/// Green-Ampt soil infiltration parameters for pervious subcatchment surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct GreenAmptSoilSpec {
    /// Wetting-front capillary suction head in meters (`m`, `>= 0.0`).
    pub suction_m: f64,
    /// Saturated hydraulic conductivity in meters per second (`m/s`, `> 0.0`).
    pub conductivity_m_per_s: f64,
    /// Initial/maximum soil moisture deficit (`0.0..=1.0`).
    pub moisture_deficit: f64,
}

/// Urban or rural drainage catchment specification routed via `hydr::runoff`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CatchmentSpec {
    /// Total catchment plan area in square meters (`m2`, `> 0.0`).
    pub area_m2: f64,
    /// Representative overland flow path length in meters (`m`, `> 0.0`).
    pub flow_length_m: f64,
    /// Average dimensionless overland slope (`m/m`, `> 0.0`).
    pub slope: f64,
    /// Impervious cover fraction (`0.0..=1.0`).
    pub impervious_fraction: f64,
    /// Overland Manning roughness coefficient (`n > 0.0`).
    pub manning_n: f64,
    /// Modified Green-Ampt soil parameters applied to pervious area (`1 - impervious_fraction`).
    pub soil: GreenAmptSoilSpec,
}

/// On-Site Stormwater Detention (OSD) pond geometry and two-stage outlet specification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OsdPondSpec {
    /// Strictly increasing `(stage_m, surface_area_m2)` pairs on the pond datum (`>= 2` entries).
    pub stage_area: Vec<(f64, f64)>,
    /// Primary low-level circular orifice diameter in meters (`m`, `> 0.0`).
    pub orifice_diameter_m: f64,
    /// Emergency suppressed rectangular spillway weir crest width in meters (`m`, `> 0.0`).
    pub emergency_weir_width_m: f64,
    /// Emergency weir crest elevation on the `stage_area` datum (`> stage_area[0].0`).
    pub emergency_weir_crest_m: f64,
}

/// Coupled runoff and stormwater detention pond routing verification result.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct OsdEvaluationResult {
    /// Peak pre-development catchment discharge in cubic meters per second (`m3/s`).
    pub q_pre_peak_m3s: f64,
    /// Peak undetained post-development catchment discharge in cubic meters per second (`m3/s`).
    pub q_post_undetained_peak_m3s: f64,
    /// Peak attenuated discharge leaving the detention pond outlet in cubic meters per second (`m3/s`).
    pub q_post_detained_peak_m3s: f64,
    /// Maximum water depth reached above the detention pond invert (`stage_area[0].0`) in meters (`m`).
    pub max_pond_depth_m: f64,
    /// Peak live stormwater storage detained above the detention pond invert in cubic meters (`m3`).
    pub peak_storage_m3: f64,
    /// `true` when `q_post_detained_peak_m3s <= q_pre_peak_m3s` under pre-development peak attenuation criteria.
    pub compliant: bool,
}

/// Pure-Rust stormwater drainage hydraulic check report for [`CheckKind::Hydraulics2d`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HydraulicsCheckReport {
    /// Verification check kind (`CheckKind::Hydraulics2d`).
    pub check: CheckKind,
    /// Total simulated duration in seconds (`s`).
    pub duration_s: f64,
    /// Number of reporting steps executed across the simulation horizon.
    pub steps: usize,
    /// Water-balance continuity error percentage (`100 * |residual| / (inflow + initial_storage)`).
    pub continuity_error_pct: f64,
    /// `true` when `continuity_error_pct < 1.0`.
    pub continuity_ok: bool,
    /// Peak surcharge depth above the highest connected closed-conduit crown (`m`).
    pub peak_surcharge_depth_m: f64,
    /// Sorted identifiers of nodes that entered pressurized surcharge during the run.
    pub surcharged_nodes: Vec<String>,
    /// Peak instantaneous surface flooding rate across all nodes (`m3/s`).
    pub peak_flooding_m3_per_s: f64,
    /// Peak step-averaged outfall discharge (`m3/s`).
    pub peak_outflow_m3_per_s: f64,
    /// Cumulative external lateral inflow volume (`m3`).
    pub total_inflow_m3: f64,
    /// Cumulative outfall outflow volume (`m3`).
    pub total_outflow_m3: f64,
    /// Cumulative unponded surface flooding volume (`m3`).
    pub total_flooding_m3: f64,
    /// Final water-balance mass residual (`m3`).
    pub residual_m3: f64,
    /// `true` when no [`DiagnosticSeverity::Error`] diagnostics were emitted.
    pub passed: bool,
    /// Structured verification diagnostics produced by this check run.
    pub diagnostics: Vec<Diagnostic>,
}

impl HydraulicsCheckReport {
    /// Returns verification diagnostics optionally bound to a specific PIG `node_id`.
    #[must_use]
    pub fn to_verification_diagnostics(&self, node_id: Option<NodeId>) -> Vec<Diagnostic> {
        self.diagnostics
            .iter()
            .cloned()
            .map(|mut diag| {
                if node_id.is_some() {
                    diag.node = node_id;
                }
                diag
            })
            .collect()
    }

    /// Converts this report into a [`VerificationResult`] compatible with [`CheckKind::Hydraulics2d`].
    #[must_use]
    pub fn to_verification_result(&self, revision: RevisionId) -> VerificationResult {
        VerificationResult::new(self.check, revision, self.diagnostics.clone())
    }

    /// Registers [`CheckKind::Hydraulics2d`] on `pipeline` and records this result at `result_revision`.
    ///
    /// Stale background results (`result_revision != current_revision`) are rejected cleanly without
    /// overwriting newer revisions or watched node sets.
    pub fn record_into_pipeline(
        &self,
        pipeline: &mut VerificationPipeline,
        result_revision: RevisionId,
        current_revision: RevisionId,
        watched_nodes: &[NodeId],
    ) -> bool {
        if result_revision == current_revision {
            pipeline.register_check_for_nodes(
                CheckKind::Hydraulics2d,
                VerificationTier::Tier2Background,
                watched_nodes,
            );
        }
        let result = self.to_verification_result(result_revision);
        pipeline.record_verification_result(&result, current_revision)
    }
}

impl IdfCurve {
    /// Constructs a regional polynomial [`IdfCurve`] from coefficients `(a, b, c, d)` and `ari_years`.
    pub const fn new(a: f64, b: f64, c: f64, d: f64, ari_years: f64) -> Self {
        Self {
            a,
            b,
            c,
            d,
            ari_years,
        }
    }

    /// Validates polynomial coefficients and ARI value.
    pub fn validate(&self) -> Result<(), CivilError> {
        if !self.a.is_finite()
            || !self.b.is_finite()
            || !self.c.is_finite()
            || !self.d.is_finite()
            || !self.ari_years.is_finite()
            || self.ari_years <= 0.0
        {
            return Err(CivilError::InvalidStormwater(
                "IDF curve requires finite coefficients and positive ari_years".to_owned(),
            ));
        }
        Ok(())
    }

    /// Computes design rainfall intensity (`mm/hr`) for `duration_min > 0.0`.
    pub fn intensity_mm_per_hr(&self, duration_min: f64) -> Result<f64, CivilError> {
        self.validate()?;
        if !duration_min.is_finite() || duration_min <= 0.0 {
            return Err(CivilError::InvalidStormwater(format!(
                "IDF duration_min must be finite and > 0 (got {duration_min})"
            )));
        }
        let u = duration_min.ln();
        let ln_i = self.a + self.b * u + self.c * u * u + self.d * u * u * u;
        let intensity = ln_i.exp();
        if !intensity.is_finite() || intensity <= 0.0 {
            return Err(CivilError::InvalidStormwater(format!(
                "IDF intensity overflow/underflow at duration_min={duration_min}: {intensity}"
            )));
        }
        Ok(intensity)
    }

    /// Synthesizes an alternating-block design storm hyetograph (`m/s` per time block).
    pub fn design_hyetograph_m_per_s(
        &self,
        duration_min: f64,
        dt_s: f64,
    ) -> Result<Vec<f64>, CivilError> {
        self.validate()?;
        if !duration_min.is_finite() || duration_min <= 0.0 || !dt_s.is_finite() || dt_s <= 0.0 {
            return Err(CivilError::InvalidStormwater(format!(
                "hyetograph requires finite positive duration_min ({duration_min}) and dt_s ({dt_s})"
            )));
        }

        let total_s = duration_min * 60.0;
        let n_blocks = ((total_s / dt_s).round() as usize).max(1);
        let block_dt_s = total_s / n_blocks as f64;
        let block_dt_min = block_dt_s / 60.0;

        let mut prev_depth_mm = 0.0;
        let mut sorted_rates_m_per_s = Vec::with_capacity(n_blocks);
        for k in 1..=n_blocks {
            let t_min = k as f64 * block_dt_min;
            let intensity = self.intensity_mm_per_hr(t_min)?;
            let cum_depth_mm = intensity * (t_min / 60.0);
            let inc_mm = cum_depth_mm - prev_depth_mm;
            if inc_mm < -1e-6 {
                return Err(CivilError::InvalidStormwater(format!(
                    "IDF curve yields decreasing cumulative depth at t={t_min} min (delta={inc_mm} mm)"
                )));
            }
            let rate_m_per_s = (inc_mm.max(0.0) / 1_000.0) / block_dt_s;
            sorted_rates_m_per_s.push(rate_m_per_s);
            prev_depth_mm = cum_depth_mm;
        }

        sorted_rates_m_per_s.sort_by(|a, b| b.total_cmp(a));

        let mut hyetograph = vec![0.0; n_blocks];
        let center = (n_blocks - 1) / 2;
        hyetograph[center] = sorted_rates_m_per_s[0];
        let mut left = center;
        let mut right = center;
        let mut put_right = true;

        for &rate in sorted_rates_m_per_s.iter().skip(1) {
            if put_right && right + 1 < n_blocks {
                right += 1;
                hyetograph[right] = rate;
            } else if left > 0 {
                left -= 1;
                hyetograph[left] = rate;
            } else if right + 1 < n_blocks {
                right += 1;
                hyetograph[right] = rate;
            }
            put_right = !put_right;
        }

        Ok(hyetograph)
    }
}

impl GreenAmptSoilSpec {
    /// Converts SI Green-Ampt soil parameters into `hydr::soil::ModifiedGreenAmptParameters`.
    pub fn to_hydr(&self) -> Result<ModifiedGreenAmptParameters, CivilError> {
        ModifiedGreenAmptParameters::from_si(
            self.suction_m,
            self.conductivity_m_per_s,
            self.moisture_deficit,
        )
        .map_err(|err| CivilError::Hydr(err.to_string()))
    }
}

impl CatchmentSpec {
    /// Validates physical parameters and builds checked `hydr::runoff::SubcatchmentParameters`.
    pub fn to_hydr_parameters(&self) -> Result<SubcatchmentParameters, CivilError> {
        let checks = [
            ("area_m2", self.area_m2, true),
            ("flow_length_m", self.flow_length_m, true),
            ("slope", self.slope, true),
            ("manning_n", self.manning_n, true),
            ("impervious_fraction", self.impervious_fraction, false),
        ];
        for (name, val, strictly_pos) in checks {
            if !val.is_finite() || (strictly_pos && val <= 0.0) || (!strictly_pos && val < 0.0) {
                return Err(CivilError::InvalidStormwater(format!(
                    "catchment {name} is invalid: {val}"
                )));
            }
        }
        if self.impervious_fraction > 1.0 {
            return Err(CivilError::InvalidStormwater(format!(
                "catchment impervious_fraction must be in [0, 1] (got {})",
                self.impervious_fraction
            )));
        }

        let width_m = self.area_m2 / self.flow_length_m;
        if !width_m.is_finite() || width_m <= 0.0 {
            return Err(CivilError::InvalidStormwater(
                "derived catchment overland width_m must be finite and positive".to_owned(),
            ));
        }

        let soil = if self.impervious_fraction < 1.0 {
            Some(self.soil.to_hydr()?)
        } else {
            None
        };

        SubcatchmentParameters::new(
            SubcatchmentGeometry {
                total_area_m2: self.area_m2,
                width_m,
                slope: self.slope,
                impervious_fraction: self.impervious_fraction,
                zero_storage_impervious_fraction: 1.0,
                impervious_manning: self.manning_n,
                pervious_manning: self.manning_n,
                impervious_depression_m: 0.0,
                pervious_depression_m: 0.0,
            },
            soil,
            SubcatchmentRouting::Direct,
        )
        .map_err(|err| CivilError::Hydr(err.to_string()))
    }
}

impl OsdPondSpec {
    /// Validates stage-area knots, orifice diameter, and emergency weir geometry.
    pub fn validate(&self) -> Result<(), CivilError> {
        if self.stage_area.len() < 2 {
            return Err(CivilError::InvalidStormwater(
                "OSD pond stage_area curve requires at least 2 knots".to_owned(),
            ));
        }
        for (idx, &(stage_m, area_m2)) in self.stage_area.iter().enumerate() {
            if !stage_m.is_finite() || !area_m2.is_finite() || area_m2 <= 0.0 {
                return Err(CivilError::InvalidStormwater(format!(
                    "OSD stage_area knot {idx} invalid: stage={stage_m}, area={area_m2}"
                )));
            }
        }
        for pair in self.stage_area.windows(2) {
            if pair[1].0 <= pair[0].0 {
                return Err(CivilError::InvalidStormwater(format!(
                    "OSD stage_area stages must strictly increase: {} -> {}",
                    pair[0].0, pair[1].0
                )));
            }
        }
        if !self.orifice_diameter_m.is_finite() || self.orifice_diameter_m <= 0.0 {
            return Err(CivilError::InvalidStormwater(format!(
                "OSD orifice_diameter_m must be finite and > 0 (got {})",
                self.orifice_diameter_m
            )));
        }
        if !self.emergency_weir_width_m.is_finite() || self.emergency_weir_width_m <= 0.0 {
            return Err(CivilError::InvalidStormwater(format!(
                "OSD emergency_weir_width_m must be finite and > 0 (got {})",
                self.emergency_weir_width_m
            )));
        }
        let base_stage = self.stage_area[0].0;
        if !self.emergency_weir_crest_m.is_finite() || self.emergency_weir_crest_m <= base_stage {
            return Err(CivilError::InvalidStormwater(format!(
                "OSD emergency_weir_crest_m ({}) must exceed pond invert stage ({base_stage})",
                self.emergency_weir_crest_m
            )));
        }
        Ok(())
    }
}

impl OsdEvaluationResult {
    /// Emits `aecr-pig` verification diagnostics for detention pond peak attenuation compliance.
    pub fn to_verification_diagnostics(&self, node_id: Option<NodeId>) -> Vec<Diagnostic> {
        let mut diagnostics = Vec::new();
        if self.compliant {
            diagnostics.push(Diagnostic {
                node: node_id,
                code: "DETENTION_PEAK_COMPLIANT".to_owned(),
                message: format!(
                    "Detention pond peak {:.4} m3/s <= pre-development peak {:.4} m3/s \
                     (undetained {:.4} m3/s, max depth {:.3} m, peak storage {:.2} m3)",
                    self.q_post_detained_peak_m3s,
                    self.q_pre_peak_m3s,
                    self.q_post_undetained_peak_m3s,
                    self.max_pond_depth_m,
                    self.peak_storage_m3
                ),
                severity: DiagnosticSeverity::Info,
            });
        } else {
            diagnostics.push(Diagnostic {
                node: node_id,
                code: "DETENTION_PEAK_EXCEEDED".to_owned(),
                message: format!(
                    "Detention pond peak {:.4} m3/s exceeds pre-development peak {:.4} m3/s \
                     (max depth {:.3} m, peak storage {:.2} m3)",
                    self.q_post_detained_peak_m3s,
                    self.q_pre_peak_m3s,
                    self.max_pond_depth_m,
                    self.peak_storage_m3
                ),
                severity: DiagnosticSeverity::Error,
            });
        }

        if self.q_post_detained_peak_m3s >= self.q_post_undetained_peak_m3s
            && self.q_post_undetained_peak_m3s > 0.0
        {
            diagnostics.push(Diagnostic {
                node: node_id,
                code: "DETENTION_NO_ATTENUATION".to_owned(),
                message: format!(
                    "Detention pond outflow {:.4} m3/s did not attenuate undetained peak {:.4} m3/s",
                    self.q_post_detained_peak_m3s, self.q_post_undetained_peak_m3s
                ),
                severity: DiagnosticSeverity::Warning,
            });
        }
        diagnostics
    }
}

/// Evaluates pre-development vs post-development runoff and detention pond routing via `hydr`.
///
/// Builds and advances `SubcatchmentBatch` models for pre-development and undetained
/// post-development runoff, and a coupled `RunoffPoolBatch` routing post-development runoff
/// through a level-pool detention basin fitted with a primary invert orifice (`Cd = 0.62`,
/// area-equivalent aperture) and emergency suppressed rectangular spillway weir (`Cw = 1.70`).
pub fn evaluate_detention_pond(
    pre: &CatchmentSpec,
    post: &CatchmentSpec,
    pond: &OsdPondSpec,
    idf: &IdfCurve,
    duration_min: f64,
    dt_s: f64,
) -> Result<OsdEvaluationResult, CivilError> {
    pond.validate()?;
    let hyetograph = idf.design_hyetograph_m_per_s(duration_min, dt_s)?;
    let block_dt_s = (duration_min * 60.0) / hyetograph.len() as f64;

    let q_pre_peak_m3s = simulate_catchment_peak(pre, &hyetograph, block_dt_s, "pre-dev")?;
    let q_post_undetained_peak_m3s =
        simulate_catchment_peak(post, &hyetograph, block_dt_s, "post-dev")?;
    let (q_post_detained_peak_m3s, max_pond_depth_m, peak_storage_m3) =
        simulate_coupled_osd(post, pond, &hyetograph, block_dt_s)?;

    let compliant = q_post_detained_peak_m3s <= q_pre_peak_m3s + 1e-12;

    Ok(OsdEvaluationResult {
        q_pre_peak_m3s,
        q_post_undetained_peak_m3s,
        q_post_detained_peak_m3s,
        max_pond_depth_m,
        peak_storage_m3,
        compliant,
    })
}

fn hydr_cpu_client() -> CpuClient {
    CpuClient::new(CpuDevice::new()).with_parallelism(ParallelismConfig::new(Some(1), None))
}

fn subcatchment_config_for_area(area_m2: f64) -> SubcatchmentConfig {
    let tol_abs = 1e-9_f64.max(1e-11 * area_m2);
    let soil_budget = 1e-9_f64.max(1e-10 * area_m2);
    SubcatchmentConfig {
        reservoir: ReservoirConfig {
            volume_absolute: tol_abs,
            ..ReservoirConfig::default()
        },
        max_cumulative_water_adjustment_m3: soil_budget,
    }
}

fn simulate_catchment_peak(
    spec: &CatchmentSpec,
    hyetograph: &[f64],
    block_dt_s: f64,
    id: &str,
) -> Result<f64, CivilError> {
    let params = spec.to_hydr_parameters()?;
    let init_state =
        SubcatchmentState::initialized(&params).map_err(|err| CivilError::Hydr(err.to_string()))?;
    let config = subcatchment_config_for_area(spec.area_m2);
    let mut batch = SubcatchmentBatch::<CpuRuntime>::new(
        hydr_cpu_client(),
        vec![SubcatchmentDefinition {
            id: id.to_owned(),
            parameters: params,
        }],
        vec![init_state],
        0.0,
        config,
    )
    .map_err(|err| CivilError::Hydr(err.to_string()))?;

    let sub_steps = ((block_dt_s / MAX_HYDR_STEP_S).ceil() as usize).max(1);
    let sub_dt_s = block_dt_s / sub_steps as f64;
    let mut peak_q = 0.0_f64;

    for (block_idx, &rain_rate) in hyetograph.iter().enumerate() {
        let block_start = block_idx as f64 * block_dt_s;
        for s in 1..=sub_steps {
            let target_t = if s == sub_steps {
                (block_idx + 1) as f64 * block_dt_s
            } else {
                block_start + s as f64 * sub_dt_s
            };
            let actual_dt = target_t - batch.time();
            let trial = batch
                .trial_to(
                    target_t,
                    &[SubcatchmentInput {
                        rain_rate_m_per_s: rain_rate,
                        potential_evaporation_m_per_s: 0.0,
                        external_runon_volumes_m3: [0.0; 3],
                    }],
                )
                .map_err(|err| CivilError::Hydr(err.to_string()))?;
            let outputs = trial
                .outputs()
                .map_err(|err| CivilError::Hydr(err.to_string()))?;
            let out = outputs
                .first()
                .ok_or_else(|| CivilError::Hydr("missing subcatchment step output".to_owned()))?;
            if actual_dt > 0.0 {
                peak_q = peak_q.max(out.outlet_volume_m3 / actual_dt);
            }
            batch = trial.into_next();
        }
    }

    Ok(peak_q)
}

fn simulate_coupled_osd(
    post: &CatchmentSpec,
    pond: &OsdPondSpec,
    hyetograph: &[f64],
    block_dt_s: f64,
) -> Result<(f64, f64, f64), CivilError> {
    let (setup, initial, min_step, step_cap) = build_coupled_osd_setup(post, pond, block_dt_s)?;
    let batch = RunoffPoolBatch::<CpuRuntime>::new(hydr_cpu_client(), setup, initial)
        .map_err(|err| CivilError::Hydr(err.to_string()))?;
    run_coupled_osd_loop(batch, hyetograph, block_dt_s, min_step, step_cap)
}

const TAILWATER_FLOOR_STAGE_M: f64 = -10.0;

fn build_osd_curves(
    pond: &OsdPondSpec,
    post_area_m2: f64,
) -> Result<(LevelPoolCurve, LevelPoolCurve, f64), CivilError> {
    // Shift elevations onto a local invert datum (invert = 0.0 m) so small early-storm
    // midpoint stages stay strictly positive above origin even on high survey datums.
    let base_stage = pond.stage_area[0].0;
    let mut osd_knots = Vec::with_capacity(pond.stage_area.len() + 1);
    osd_knots.push(LevelPoolKnot {
        volume_m3: 0.0,
        stage_m: 0.0,
    });
    let mut cum_vol = 0.0;
    for pair in pond.stage_area.windows(2) {
        let dh = pair[1].0 - pair[0].0;
        let avg_area = 0.5 * (pair[0].1 + pair[1].1);
        cum_vol += avg_area * dh;
        osd_knots.push(LevelPoolKnot {
            volume_m3: cum_vol,
            stage_m: pair[1].0 - base_stage,
        });
    }
    let &(top_stage, top_area) = pond
        .stage_area
        .last()
        .ok_or_else(|| CivilError::InvalidStormwater("OSD stage_area curve is empty".to_owned()))?;
    let headroom_m = 20.0;
    let rel_top_stage = (top_stage - base_stage) + headroom_m;
    osd_knots.push(LevelPoolKnot {
        volume_m3: cum_vol + top_area * headroom_m,
        stage_m: rel_top_stage,
    });

    let osd_curve = LevelPoolCurve::new(
        osd_knots,
        COMMON_DATUM_LABEL.to_owned(),
        "Trapezoidal OSD detention pond stage-volume curve".to_owned(),
    )
    .map_err(|err| CivilError::Hydr(err.to_string()))?;

    // Receiving tailwater channel/drain modeled as a large constant-area pool below the pond invert
    // so the invert orifice drains freely across partial-opening and full-aperture regimes.
    let tail_area = (10.0 * post_area_m2).max(1.0e4);
    let tail_init_vol = tail_area * 1.0;
    let tail_top_vol = tail_area * (rel_top_stage - TAILWATER_FLOOR_STAGE_M);
    let outlet_curve = LevelPoolCurve::new(
        vec![
            LevelPoolKnot {
                volume_m3: 0.0,
                stage_m: TAILWATER_FLOOR_STAGE_M,
            },
            LevelPoolKnot {
                volume_m3: tail_top_vol,
                stage_m: rel_top_stage,
            },
        ],
        COMMON_DATUM_LABEL.to_owned(),
        "Receiving storm drain tailwater basin".to_owned(),
    )
    .map_err(|err| CivilError::Hydr(err.to_string()))?;

    Ok((osd_curve, outlet_curve, tail_init_vol))
}

fn build_osd_outlet_structures(
    pond: &OsdPondSpec,
    base_stage: f64,
) -> Result<(StructureElement, StructureElement, f64), CivilError> {
    // Area-equivalent hydrostatic aperture at the pond invert (`width * opening = pi * D^2 / 4`).
    // Using the continuous hydrostatic aperture avoids the infinite dQ/dh singularity of a doubly
    // flooded submerged-orifice connection at dh = 0 while preserving free/submerged orifice flow.
    let orifice_area_m2 = PI * (0.5 * pond.orifice_diameter_m).powi(2);
    let orifice_opening_m = pond.orifice_diameter_m;
    let orifice_width_m = orifice_area_m2 / orifice_opening_m;
    let orifice = StructureElement {
        id: "osd-primary-orifice".to_owned(),
        endpoint_a: "osd".to_owned(),
        endpoint_b: "outlet".to_owned(),
        datum: COMMON_DATUM_LABEL.to_owned(),
        direction: DirectionPolicy::AtoBOnly,
        law: StructureLaw::HydrostaticRectangularGate(
            GateParameters::new(
                orifice_width_m,
                0.0,
                orifice_opening_m,
                ORIFICE_CD,
                GRAVITY_M_PER_S2,
                GateApplicability {
                    coefficient_provenance: "Standard sharp-edged orifice Cd = 0.62".to_owned(),
                    hydrostatic_quiescent_pool_assertion:
                        "Quiescent OSD detention basin discharges to lower receiving drain"
                            .to_owned(),
                    free_submerged_aperture_applicability:
                        "Area-equivalent orifice aperture admits partial-head and full-head outflow"
                            .to_owned(),
                    unobstructed_aperture_assertion:
                        "Unobstructed pond invert outlet opening into receiving chamber".to_owned(),
                    symmetric_reversal: false,
                },
            )
            .map_err(|err| CivilError::Hydr(err.to_string()))?,
        ),
        condition: StructureCondition::AsBuilt,
    };

    let rel_weir_crest_m = pond.emergency_weir_crest_m - base_stage;
    let weir = StructureElement {
        id: "osd-emergency-weir".to_owned(),
        endpoint_a: "osd".to_owned(),
        endpoint_b: "outlet".to_owned(),
        datum: COMMON_DATUM_LABEL.to_owned(),
        direction: DirectionPolicy::AtoBOnly,
        law: StructureLaw::SuppressedRectangularWeir(
            SuppressedRectangularWeirParameters::new(
                pond.emergency_weir_width_m,
                rel_weir_crest_m,
                WEIR_CW,
                WeirApplicability {
                    coefficient_provenance: "Standard rectangular spillway weir Cw = 1.70"
                        .to_owned(),
                    free_nappe_and_approach_assertion:
                        "Emergency spillway crest discharges cleanly over OSD perimeter".to_owned(),
                    submergence_correction_assertion:
                        "Adopted Villemonte submergence correction where downstream rises"
                            .to_owned(),
                    symmetric_reversal: false,
                },
            )
            .map_err(|err| CivilError::Hydr(err.to_string()))?,
        ),
        condition: StructureCondition::AsBuilt,
    };

    Ok((orifice, weir, orifice_opening_m))
}

fn build_coupled_osd_setup(
    post: &CatchmentSpec,
    pond: &OsdPondSpec,
    block_dt_s: f64,
) -> Result<(RunoffPoolSetup, RunoffPoolInitialState, f64, f64), CivilError> {
    let post_params = post.to_hydr_parameters()?;
    let post_state = SubcatchmentState::initialized(&post_params)
        .map_err(|err| CivilError::Hydr(err.to_string()))?;

    let base_stage = pond.stage_area[0].0;
    let (osd_curve, outlet_curve, tail_init_vol) = build_osd_curves(pond, post.area_m2)?;
    let (orifice, weir, orifice_opening_m) = build_osd_outlet_structures(pond, base_stage)?;

    let catchment_id = "post-dev-catchment".to_owned();
    let mut external_inflows = Vec::new();
    let mut outlets = Vec::new();
    for subarea in Subarea::ALL {
        if post_params.area_m2(subarea) > 0.0 && post_params.donor_fraction(subarea) < 1.0 {
            let boundary_id = format!("post-outlet-{}", subarea.index());
            external_inflows.push(CoupledPoolInflowBinding {
                boundary_id: boundary_id.clone(),
                pool_id: "osd".to_owned(),
                input_id: format!("post-export-{}", subarea.index()),
                physical_support_id: format!("post-subarea-{}", subarea.index()),
                boundary_assertion: "Post-development catchment runoff drains freely into OSD pond"
                    .to_owned(),
                ownership_assertion: "Catchment area is disjoint from OSD detention pond footprint"
                    .to_owned(),
            });
            outlets.push(RunoffPoolOutletBinding {
                subcatchment_id: catchment_id.clone(),
                subarea,
                boundary_id,
                free_outlet_assertion:
                    "Overland runoff discharges above pond invert with no backwater feedback"
                        .to_owned(),
                nonoverlap_assertion:
                    "Catchment hydrology excludes OSD basin storage and direct basin rainfall"
                        .to_owned(),
            });
        }
    }

    let step_cap = block_dt_s.min(MAX_HYDR_STEP_S);
    let min_step = MIN_HYDR_STEP_S.min(0.25 * step_cap).max(1e-9);
    let pond_area_scale = pond.stage_area[0].1.max(1.0);
    let transfer_tol = 1e-8_f64.max(1e-9 * pond_area_scale);
    let mass_tol = 1e-7_f64.max(1e-9 * (tail_init_vol + post.area_m2));
    let pool_config = CoupledLevelPoolConfig {
        storage: LevelPoolConfig {
            volume_absolute: 1e-8_f64.max(1e-10 * tail_init_vol),
            volume_relative: 1e-11,
        },
        head_absolute_m: 1e-6,
        transfer_absolute_m3: transfer_tol,
        mass_absolute_m3: mass_tol,
        mass_relative: 1e-10,
        minimum_step_s: min_step,
        maximum_step_s: step_cap,
        iteration_limit: 128,
        retry_limit: 16,
    };

    let pools_setup = CoupledLevelPoolSetup {
        source_policies: None,
        external_inflows,
        pools: vec![
            LevelPoolElement {
                id: "osd".to_owned(),
                curve: osd_curve,
                connected_pool_assertion: "Level-pool stormwater detention storage basin"
                    .to_owned(),
                storage_support_identity: "osd-pond-storage".to_owned(),
            },
            LevelPoolElement {
                id: "outlet".to_owned(),
                curve: outlet_curve,
                connected_pool_assertion: "Receiving drainage trunk tailwater pool".to_owned(),
                storage_support_identity: "receiving-drain-storage".to_owned(),
            },
        ],
        pool_support: vec![
            CoupledPoolSupport {
                pool_id: "osd".to_owned(),
                zero_volume_stage_m: 0.0,
                zero_volume_limit_assertion: "OSD detention basin invert floor datum".to_owned(),
            },
            CoupledPoolSupport {
                pool_id: "outlet".to_owned(),
                zero_volume_stage_m: TAILWATER_FLOOR_STAGE_M,
                zero_volume_limit_assertion: "Receiving outlet chamber floor datum".to_owned(),
            },
        ],
        structures: vec![orifice, weir],
        operations: vec![
            StructureOperation {
                structure_id: "osd-primary-orifice".to_owned(),
                operating_point: StructureOperatingPoint::GateOpening {
                    opening_m: orifice_opening_m,
                },
            },
            StructureOperation {
                structure_id: "osd-emergency-weir".to_owned(),
                operating_point: StructureOperatingPoint::Passive,
            },
        ],
        connections: vec![
            CoupledPoolConnection {
                structure_id: "osd-primary-orifice".to_owned(),
                endpoint_a: CoupledPoolAttachment {
                    pool_id: "osd".to_owned(),
                    bed_elevation_m: 0.0,
                    physical_connection_assertion: "Orifice sits flush on OSD invert".to_owned(),
                },
                endpoint_b: CoupledPoolAttachment {
                    pool_id: "outlet".to_owned(),
                    bed_elevation_m: TAILWATER_FLOOR_STAGE_M,
                    physical_connection_assertion: "Tailwater discharge chamber downstream"
                        .to_owned(),
                },
            },
            CoupledPoolConnection {
                structure_id: "osd-emergency-weir".to_owned(),
                endpoint_a: CoupledPoolAttachment {
                    pool_id: "osd".to_owned(),
                    bed_elevation_m: 0.0,
                    physical_connection_assertion: "Emergency spillway weir on OSD pond rim"
                        .to_owned(),
                },
                endpoint_b: CoupledPoolAttachment {
                    pool_id: "outlet".to_owned(),
                    bed_elevation_m: TAILWATER_FLOOR_STAGE_M,
                    physical_connection_assertion: "Spillway discharges to receiving drain"
                        .to_owned(),
                },
            },
        ],
        config: pool_config,
    };

    let setup = RunoffPoolSetup {
        subcatchments: vec![SubcatchmentDefinition {
            id: catchment_id,
            parameters: post_params,
        }],
        runoff_config: subcatchment_config_for_area(post.area_m2),
        pools: pools_setup,
        outlets,
        config: RunoffPoolConfig {
            minimum_step_s: min_step,
            maximum_step_s: step_cap,
            retry_limit: 16,
            mass_absolute_m3: mass_tol,
            mass_relative: 1e-10,
        },
    };

    let initial = RunoffPoolInitialState {
        time_s: 0.0,
        subcatchments: vec![post_state],
        pools: vec![
            LevelPoolState { volume_m3: 0.0 },
            LevelPoolState {
                volume_m3: tail_init_vol,
            },
        ],
    };

    Ok((setup, initial, min_step, step_cap))
}

fn run_coupled_osd_loop(
    mut batch: RunoffPoolBatch<CpuRuntime>,
    hyetograph: &[f64],
    block_dt_s: f64,
    min_step: f64,
    step_cap: f64,
) -> Result<(f64, f64, f64), CivilError> {
    let mut q_peak = 0.0_f64;
    let mut max_depth_m = 0.0_f64;
    let mut peak_storage_m3 = 0.0_f64;
    let mut dt_guess = step_cap;

    for (block_idx, &rain_rate) in hyetograph.iter().enumerate() {
        let block_start = (block_idx as f64 * block_dt_s).min(batch.time());
        let block_end = (block_idx + 1) as f64 * block_dt_s;
        let forcing = RunoffPoolForcingInterval {
            start_s: block_start,
            end_s: block_end,
            subcatchments: vec![RunoffPoolMeteorology {
                rain_rate_m_per_s: rain_rate,
                potential_evaporation_m_per_s: 0.0,
            }],
            pool_sources: None,
        };

        let mut substeps = 0usize;
        while batch.time() + 1e-9 < block_end {
            substeps += 1;
            if substeps > MAX_SUBSTEPS_PER_BLOCK {
                return Err(CivilError::Hydr(format!(
                    "coupled runoff-pool routing exceeded {MAX_SUBSTEPS_PER_BLOCK} substeps in block {block_idx}"
                )));
            }
            let t_now = batch.time();
            let mut target = (t_now + dt_guess).min(block_end);
            if block_end - t_now <= step_cap && block_end - target < 0.05 * dt_guess {
                target = block_end;
            }
            let next = batch
                .trial_with_forcing_to(target, &forcing)
                .map_err(|err| CivilError::Hydr(err.to_string()))?
                .into_next();
            if !next.time().is_finite() || next.time() <= t_now {
                return Err(CivilError::Hydr(format!(
                    "coupled runoff-pool step failed to advance time beyond {t_now}s"
                )));
            }
            let step_diag = next
                .last_step()
                .map_err(|err| CivilError::Hydr(err.to_string()))?
                .ok_or_else(|| {
                    CivilError::Hydr("missing runoff-pool step diagnostics".to_owned())
                })?;
            let pool_step = next
                .pools()
                .last_step()
                .map_err(|err| CivilError::Hydr(err.to_string()))?
                .ok_or_else(|| {
                    CivilError::Hydr("missing coupled level pool step diagnostics".to_owned())
                })?;
            let sub_dt = pool_step.end_s - pool_step.start_s;
            if sub_dt > 0.0 {
                let outflow_vol: f64 = pool_step.transfers.iter().map(|t| t.signed_volume_m3).sum();
                q_peak = q_peak.max(outflow_vol / sub_dt);
            }
            let osd_out = next
                .pools()
                .pools()
                .outputs()
                .map_err(|err| CivilError::Hydr(err.to_string()))?;
            if let Some(osd) = osd_out.first() {
                if let Some(stage_m) = osd.stage_m {
                    max_depth_m = max_depth_m.max(stage_m.max(0.0));
                }
                peak_storage_m3 = peak_storage_m3.max(osd.volume_m3.max(0.0));
            }
            let actual_dt = next.time() - t_now;
            if next.time() + 1e-12 < target || step_diag.retries > 0 || pool_step.retries > 0 {
                dt_guess = actual_dt.max(min_step);
            } else {
                dt_guess = (dt_guess * 1.5).min(step_cap);
            }
            batch = next;
        }
    }

    Ok((q_peak, max_depth_m, peak_storage_m3))
}

/// Runs a pure-Rust stormwater drainage hydraulic check over an SI-unit `.inp` network string.
///
/// Parses and advances [`hydr::drainage::NativePipeNetwork`] from `0.0` to `duration_s` in
/// reporting increments of `dt_s`, checking mass-balance continuity (`< 1%`), peak pressurized
/// surcharge depth above closed-conduit crowns, and peak outfall discharge.
pub fn run_hydraulics_drainage_check(
    inp_str: &str,
    duration_s: f64,
    dt_s: f64,
) -> Result<HydraulicsCheckReport, CivilError> {
    if inp_str.trim().is_empty() {
        return Err(CivilError::InvalidStormwater(
            "drainage .inp input must not be empty".to_owned(),
        ));
    }
    if !duration_s.is_finite() || duration_s <= 0.0 {
        return Err(CivilError::InvalidStormwater(format!(
            "drainage simulation duration_s must be finite and > 0 (got {duration_s})"
        )));
    }
    if !dt_s.is_finite() || dt_s <= 0.0 {
        return Err(CivilError::InvalidStormwater(format!(
            "drainage reporting dt_s must be finite and > 0 (got {dt_s})"
        )));
    }

    let mut network = NativePipeNetwork::from_inp_str(inp_str)
        .map_err(|err| CivilError::Hydr(err.to_string()))?;

    // Compute per-node closed-conduit crown elevation matching `NativePipeNetwork` surcharge logic.
    let spec = network.spec();
    let mut node_crown_m: Vec<f64> = spec.nodes.iter().map(|n| n.invert_m).collect();
    for conduit in &spec.conduits {
        if conduit.section.is_closed() {
            let d_full = conduit.section.full_depth_m();
            if let Some(from_idx) = network.node_index(&conduit.from_node) {
                let crown = spec.nodes[from_idx].invert_m + conduit.in_offset_m + d_full;
                node_crown_m[from_idx] = node_crown_m[from_idx].max(crown);
            }
            if let Some(to_idx) = network.node_index(&conduit.to_node) {
                let crown = spec.nodes[to_idx].invert_m + conduit.out_offset_m + d_full;
                node_crown_m[to_idx] = node_crown_m[to_idx].max(crown);
            }
        }
    }

    let mut prev_t = network.time_s();
    let mut prev_outflow_m3 = network.state().ledger.outfall_outflow_m3;
    let mut steps = 0usize;
    let mut peak_surcharge_depth_m = 0.0_f64;
    let mut peak_flooding_m3_per_s = 0.0_f64;
    let mut peak_outflow_m3_per_s = 0.0_f64;
    let mut surcharged_nodes = BTreeSet::new();

    while prev_t + 1e-9 < duration_s {
        let mut target_t = (prev_t + dt_s).min(duration_s);
        if duration_s - target_t < 1e-9 * dt_s {
            target_t = duration_s;
        }
        let state = network
            .run_to(target_t)
            .map_err(|err| CivilError::Hydr(err.to_string()))?;
        steps += 1;

        let step_dt = state.time_s - prev_t;
        if step_dt > 0.0 {
            let step_outflow_m3 = (state.ledger.outfall_outflow_m3 - prev_outflow_m3).max(0.0);
            peak_outflow_m3_per_s = peak_outflow_m3_per_s.max(step_outflow_m3 / step_dt);
        }

        for (idx, node) in state.nodes.iter().enumerate() {
            if node.surcharged {
                let crown = node_crown_m.get(idx).copied().unwrap_or(node.invert_m);
                let surcharge_depth = (node.head_m - crown).max(0.0);
                peak_surcharge_depth_m = peak_surcharge_depth_m.max(surcharge_depth);
                surcharged_nodes.insert(node.id.clone());
            }
            peak_flooding_m3_per_s = peak_flooding_m3_per_s.max(node.flooding_m3_per_s.max(0.0));
        }

        prev_t = state.time_s;
        prev_outflow_m3 = state.ledger.outfall_outflow_m3;
    }

    let final_state = network.state();
    let ledger = final_state.ledger;
    let mass_scale_m3 = ledger.lateral_inflow_m3.abs() + ledger.initial_storage_m3.abs();
    let continuity_error_pct = if mass_scale_m3 > 1e-12 {
        (ledger.residual_m3.abs() / mass_scale_m3) * 100.0
    } else {
        0.0
    };
    let continuity_ok =
        continuity_error_pct.is_finite() && continuity_error_pct < MAX_CONTINUITY_ERROR_PCT;

    let surcharged_list: Vec<String> = surcharged_nodes.into_iter().collect();
    let mut diagnostics = Vec::new();
    if continuity_ok {
        diagnostics.push(Diagnostic {
            node: None,
            code: "HYDRAULICS_CONTINUITY_OK".to_owned(),
            message: format!(
                "Drainage continuity error {:.4}% < {:.1}% (inflow {:.2} m3, outflow {:.2} m3, \
                 peak outflow {:.4} m3/s, peak surcharge {:.3} m)",
                continuity_error_pct,
                MAX_CONTINUITY_ERROR_PCT,
                ledger.lateral_inflow_m3,
                ledger.outfall_outflow_m3,
                peak_outflow_m3_per_s,
                peak_surcharge_depth_m
            ),
            severity: DiagnosticSeverity::Info,
        });
    } else {
        diagnostics.push(Diagnostic {
            node: None,
            code: "HYDRAULICS_CONTINUITY_EXCEEDED".to_owned(),
            message: format!(
                "Drainage continuity error {:.4}% >= {:.1}% (residual {:.6} m3, inflow {:.2} m3)",
                continuity_error_pct,
                MAX_CONTINUITY_ERROR_PCT,
                ledger.residual_m3,
                ledger.lateral_inflow_m3
            ),
            severity: DiagnosticSeverity::Error,
        });
    }

    if !surcharged_list.is_empty() {
        diagnostics.push(Diagnostic {
            node: None,
            code: "HYDRAULICS_PIPE_SURCHARGE".to_owned(),
            message: format!(
                "Pressurized surcharge detected at {} node(s) ({}): peak surcharge depth {:.3} m, \
                 peak outflow {:.4} m3/s",
                surcharged_list.len(),
                surcharged_list.join(", "),
                peak_surcharge_depth_m,
                peak_outflow_m3_per_s
            ),
            severity: DiagnosticSeverity::Warning,
        });
    }

    if ledger.flooding_loss_m3 > 1e-6 || peak_flooding_m3_per_s > 0.0 {
        diagnostics.push(Diagnostic {
            node: None,
            code: "HYDRAULICS_SURFACE_FLOODING".to_owned(),
            message: format!(
                "Unponded surface flooding detected: peak rate {:.4} m3/s, total volume {:.2} m3",
                peak_flooding_m3_per_s, ledger.flooding_loss_m3
            ),
            severity: DiagnosticSeverity::Warning,
        });
    }

    let passed = !diagnostics
        .iter()
        .any(|diag| diag.severity == DiagnosticSeverity::Error);

    Ok(HydraulicsCheckReport {
        check: CheckKind::Hydraulics2d,
        duration_s: final_state.time_s,
        steps,
        continuity_error_pct,
        continuity_ok,
        peak_surcharge_depth_m,
        surcharged_nodes: surcharged_list,
        peak_flooding_m3_per_s,
        peak_outflow_m3_per_s,
        total_inflow_m3: ledger.lateral_inflow_m3,
        total_outflow_m3: ledger.outfall_outflow_m3,
        total_flooding_m3: ledger.flooding_loss_m3,
        residual_m3: ledger.residual_m3,
        passed,
        diagnostics,
    })
}

#[cfg(test)]
mod tests {
    use aecr_pig::{
        CheckKind, DiagnosticSeverity, NodeId, RevisionId, VerificationPipeline, VerificationState,
        VerificationTier,
    };

    use super::{
        CatchmentSpec, GreenAmptSoilSpec, IdfCurve, OsdPondSpec, evaluate_detention_pond,
        run_hydraulics_drainage_check,
    };
    use crate::error::CivilError;

    #[test]
    fn idf_and_alternating_block_hyetograph_conserve_storm_depth() -> Result<(), CivilError> {
        let idf = IdfCurve::new(5.1462, 0.0644, -0.0887, 0.0044, 10.0);
        let i5 = idf.intensity_mm_per_hr(5.0)?;
        let i60 = idf.intensity_mm_per_hr(60.0)?;
        let i180 = idf.intensity_mm_per_hr(180.0)?;
        assert!(i5 > i60 && i60 > i180 && i180 > 0.0);

        let dt_s = 300.0;
        let duration_min = 60.0;
        let hyetograph = idf.design_hyetograph_m_per_s(duration_min, dt_s)?;
        assert_eq!(hyetograph.len(), 12);

        // Peak block must be near the storm center.
        let peak_idx = hyetograph
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .map(|(i, _)| i)
            .ok_or_else(|| CivilError::InvalidStormwater("empty hyetograph".to_owned()))?;
        assert!(peak_idx == 5 || peak_idx == 6);

        // Total storm depth from hyetograph must match IDF 60-minute total depth.
        let total_m: f64 = hyetograph.iter().map(|&r| r * dt_s).sum();
        let expected_m = (i60 * (duration_min / 60.0)) / 1_000.0;
        assert!((total_m - expected_m).abs() < 1e-9);
        Ok(())
    }

    #[test]
    fn hydr_detention_pond_attenuates_post_development_peak_and_emits_diagnostics()
    -> Result<(), CivilError> {
        let sandy_clay = GreenAmptSoilSpec {
            suction_m: 0.11,
            conductivity_m_per_s: 3.0e-6,
            moisture_deficit: 0.25,
        };
        let pre = CatchmentSpec {
            area_m2: 10_000.0,
            flow_length_m: 100.0,
            slope: 0.01,
            impervious_fraction: 0.10,
            manning_n: 0.15,
            soil: sandy_clay,
        };
        let post = CatchmentSpec {
            area_m2: 10_000.0,
            flow_length_m: 100.0,
            slope: 0.015,
            impervious_fraction: 0.85,
            manning_n: 0.015,
            soil: sandy_clay,
        };
        let pond = OsdPondSpec {
            stage_area: vec![(125.0, 220.0), (126.0, 260.0), (127.0, 300.0)],
            orifice_diameter_m: 0.20,
            emergency_weir_width_m: 2.0,
            emergency_weir_crest_m: 126.5,
        };
        let idf = IdfCurve::new(5.1462, 0.0644, -0.0887, 0.0044, 10.0);

        let res = evaluate_detention_pond(&pre, &post, &pond, &idf, 30.0, 120.0)?;
        assert!(res.q_pre_peak_m3s > 0.0);
        assert!(res.q_post_undetained_peak_m3s > res.q_pre_peak_m3s);
        assert!(
            res.q_post_detained_peak_m3s < res.q_post_undetained_peak_m3s,
            "detained {} must be below undetained {}",
            res.q_post_detained_peak_m3s,
            res.q_post_undetained_peak_m3s
        );
        assert!(res.compliant);
        assert!(res.max_pond_depth_m > 0.0 && res.max_pond_depth_m < 2.0);
        assert!(res.peak_storage_m3 > 0.0);

        let diags = res.to_verification_diagnostics(Some(NodeId(99)));
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].node, Some(NodeId(99)));
        assert_eq!(diags[0].severity, DiagnosticSeverity::Info);
        assert_eq!(diags[0].code, "DETENTION_PEAK_COMPLIANT");

        // Verify undersized pond / huge orifice fails compliance with Error diagnostic.
        let oversized_orifice = OsdPondSpec {
            stage_area: vec![(0.0, 20.0), (2.0, 25.0)],
            orifice_diameter_m: 0.80,
            emergency_weir_width_m: 3.0,
            emergency_weir_crest_m: 0.8,
        };
        let fail_res = evaluate_detention_pond(&pre, &post, &oversized_orifice, &idf, 30.0, 120.0)?;
        assert!(!fail_res.compliant);
        let fail_diags = fail_res.to_verification_diagnostics(Some(NodeId(100)));
        assert_eq!(fail_diags[0].severity, DiagnosticSeverity::Error);
        assert_eq!(fail_diags[0].code, "DETENTION_PEAK_EXCEEDED");
        Ok(())
    }

    #[test]
    fn hydraulics_drainage_check_mixed_network_passes_and_records_in_pipeline()
    -> Result<(), CivilError> {
        let inp = r#"
[OPTIONS]
FLOW_UNITS           CMS
ROUTING_STEP         0.25
MIN_SURFAREA         2.0

[JUNCTIONS]
;Name  Elev  MaxDepth  InitDepth  SurDepth  Aponded
J1     12.0  3.0       0.0        0.0       0.0
J2     11.5  3.0       0.0        0.0       0.0
J3     11.0  3.0       0.0        0.0       0.0
J4     10.5  3.0       0.0        0.0       0.0

[OUTFALLS]
;Name  Elev  Type
OUT1   10.0  FREE
OUT2   10.0  FREE

[CONDUITS]
;Name  From  To    Length  Roughness  InOffset  OutOffset  InitFlow
CH1    J1    J2    60.0    0.020      0.0       0.0        0.0
CH2    J2    J3    60.0    0.015      0.0       0.0        0.0
P1     J3    J4    50.0    0.013      0.0       0.0        0.0

[XSECTIONS]
;Link  Shape        Geom1  Geom2  Geom3  Geom4
CH1    TRAPEZOIDAL  2.0    1.5    1.5    1.5
CH2    RECT_OPEN    2.0    1.5    0      0
P1     CIRCULAR     0.8    0      0      0
W1     RECT_OPEN    1.0    1.5    0      0
O1     CIRCULAR     0.4    0      0      0

[WEIRS]
;Name  From  To    Type        CrestHt  Qcoeff  Gated  EndCon
W1     J4    OUT1  TRANSVERSE  0.4      1.70    NO     0

[ORIFICES]
;Name  From  To    Type    Offset  Qcoeff  Gated
O1     J4    OUT2  BOTTOM  0.0     0.62    NO

[INFLOWS]
;Node  Constituent  TimeSeries  Type  Mfactor  Sfactor  Baseline
J1     FLOW         STORM_TS    FLOW  1.0      1.0      0.05

[TIMESERIES]
;Name      Time   Value
STORM_TS   00:00  0.0
STORM_TS   00:02  0.45
STORM_TS   00:04  0.10
STORM_TS   00:06  0.0
"#;

        let report = run_hydraulics_drainage_check(inp, 360.0, 30.0)?;
        assert_eq!(report.check, CheckKind::Hydraulics2d);
        assert_eq!(report.steps, 12);
        assert!(report.continuity_ok);
        assert!(
            report.continuity_error_pct < 1.0,
            "continuity error {:.4}% >= 1%",
            report.continuity_error_pct
        );
        assert!(report.total_inflow_m3 > 50.0);
        assert!(report.total_outflow_m3 > 30.0);
        assert!(report.peak_outflow_m3_per_s > 0.1);
        assert!(report.passed);

        let rev = RevisionId(7);
        let vr = report.to_verification_result(rev);
        assert_eq!(vr.check, CheckKind::Hydraulics2d);
        assert_eq!(vr.tier, VerificationTier::Tier2Background);
        assert_eq!(vr.state, VerificationState::FreshPass);
        assert!(vr.is_passed());

        let mut pipeline = VerificationPipeline::new();
        assert!(report.record_into_pipeline(&mut pipeline, rev, rev, &[NodeId(10)]));
        assert!(pipeline.can_promote_to_shared(rev, 0).is_ok());

        let node_diags = report.to_verification_diagnostics(Some(NodeId(10)));
        assert!(!node_diags.is_empty());
        assert_eq!(node_diags[0].node, Some(NodeId(10)));
        assert_eq!(node_diags[0].code, "HYDRAULICS_CONTINUITY_OK");
        Ok(())
    }

    #[test]
    fn hydraulics_drainage_check_detects_pressurized_surcharge_and_rejects_bad_inputs()
    -> Result<(), CivilError> {
        let inp = r#"
[OPTIONS]
FLOW_UNITS           LPS
ROUTING_STEP         0.20
MIN_SURFAREA         2.0

[JUNCTIONS]
J1     10.0  1.5  0.0  4.0  0.0
J2     9.5   1.5  0.0  4.0  0.0

[OUTFALLS]
OUT1   9.0   FIXED  9.8

[CONDUITS]
C1     J1    J2    40.0  0.013  0.0  0.0  0.0
C2     J2    OUT1  40.0  0.013  0.0  0.0  0.0

[XSECTIONS]
C1     CIRCULAR  0.5  0  0  0
C2     CIRCULAR  0.5  0  0  0

[INFLOWS]
J1     FLOW  SURGE_TS  FLOW  1.0  1.0  0.0

[TIMESERIES]
SURGE_TS  0.0     1200.0
SURGE_TS  0.05    1200.0
"#;

        let report = run_hydraulics_drainage_check(inp, 120.0, 20.0)?;
        assert!(report.continuity_ok);
        assert!(report.continuity_error_pct < 1.0);
        assert!(report.peak_surcharge_depth_m > 0.0);
        assert!(report.surcharged_nodes.iter().any(|id| id == "J1"));
        assert!(report.peak_outflow_m3_per_s > 0.0);
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.code == "HYDRAULICS_PIPE_SURCHARGE"
                    && d.severity == DiagnosticSeverity::Warning)
        );

        assert!(matches!(
            run_hydraulics_drainage_check("   ", 60.0, 10.0),
            Err(CivilError::InvalidStormwater(_))
        ));
        assert!(matches!(
            run_hydraulics_drainage_check(inp, 0.0, 10.0),
            Err(CivilError::InvalidStormwater(_))
        ));
        assert!(matches!(
            run_hydraulics_drainage_check(inp, 60.0, -1.0),
            Err(CivilError::InvalidStormwater(_))
        ));
        assert!(matches!(
            run_hydraulics_drainage_check(
                "[OPTIONS]\nFLOW_UNITS CFS\n[OUTFALLS]\nOUT 0.0 FREE\n",
                60.0,
                10.0
            ),
            Err(CivilError::Hydr(_))
        ));
        Ok(())
    }
}
