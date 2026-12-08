//! Serializable civil site and sanitary sewerage KPI summary types shared across
//! `aecr-civil`, `aecr-axp`, and UI clients.

use serde::{Deserialize, Serialize};

use crate::pipe_network::PipeNetworkReport;
use crate::sewerage::{PumpingStationReport, SewerDesignCode, SewerNetworkReport};

/// Selectable global sanitary sewerage design code preset backed by [`SewerDesignCode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SewerCodePreset {
    /// European / UK BS EN 752 & Sewers for Adoption (`6 * DWF`).
    #[default]
    En752,
    /// North American Ten States Standards (GLUMRB, Harmon peak factor).
    TenStatesUs,
    /// Malaysian Sewerage Industry Guidelines Volume 3 (`4.7 * (PE/1000)^-0.11`).
    MsigVol3,
}

impl SewerCodePreset {
    /// All supported global sewerage code presets in canonical UI order.
    pub const ALL: [Self; 3] = [Self::En752, Self::TenStatesUs, Self::MsigVol3];

    /// Converts this preset into its live [`SewerDesignCode`] rule set.
    #[must_use]
    pub fn to_code(self) -> SewerDesignCode {
        match self {
            Self::En752 => SewerDesignCode::en_752(),
            Self::TenStatesUs => SewerDesignCode::ten_states_us(),
            Self::MsigVol3 => SewerDesignCode::msig_vol3(),
        }
    }

    /// Human-readable display label for status messages and telemetry headers.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::En752 => "EN 752",
            Self::TenStatesUs => "Ten States",
            Self::MsigVol3 => "MSIG Vol. 3",
        }
    }

    /// Compact label for the 3-segment Civil Inspector code switcher.
    #[must_use]
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::En752 => "EN 752",
            Self::TenStatesUs => "Ten States",
            Self::MsigVol3 => "MSIG",
        }
    }

    /// Stable lowercase identifier for AXP parameters and CLI slugs.
    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::En752 => "en_752",
            Self::TenStatesUs => "ten_states_us",
            Self::MsigVol3 => "msig_vol3",
        }
    }

    /// Parses a preset slug (`"en_752"`, `"ten_states_us"`, `"msig_vol3"`).
    #[must_use]
    pub fn parse_slug(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "en_752" | "en752" | "en-752" => Some(Self::En752),
            "ten_states_us" | "ten_states" | "ten-states" | "glumrb" => Some(Self::TenStatesUs),
            "msig_vol3" | "msig" | "msig-vol3" => Some(Self::MsigVol3),
            _ => None,
        }
    }
}

/// Live sanitary sewerage network and terminal SPS summary for session state and inspectors.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CivilSewerageSummary {
    /// Active sewerage design code preset.
    pub preset: SewerCodePreset,
    /// Full standard name reported by [`SewerNetworkReport::code_name`].
    pub code_name: String,
    /// Total tributary Population Equivalent (`PE`).
    pub total_pe: f64,
    /// Outfall Peak Wet Weather Flow (`L/s`).
    pub outfall_pwwf_ls: f64,
    /// Maximum normal depth ratio `d/D` across all gravity sewer pipes.
    pub max_depth_ratio: f64,
    /// Minimum design flow velocity across all gravity sewer pipes (`m/s`).
    pub min_velocity_ms: f64,
    /// Maximum design flow velocity across all gravity sewer pipes (`m/s`).
    pub max_velocity_ms: f64,
    /// Minimum boundary tractive shear stress across all gravity sewer pipes (`Pa`).
    pub min_tractive_shear_pa: f64,
    /// Number of manholes flagged as requiring a backdrop drop structure.
    pub backdrop_count: usize,
    /// Total gravity sewer and pumping station rule violations.
    pub violation_count: usize,
    /// `true` when both the gravity sewer network and terminal SPS pass all checks.
    pub passes_all_checks: bool,
    /// Terminal sewage pumping station Total Dynamic Head (`m`).
    pub sps_tdh_m: f64,
    /// Terminal sewage pumping station active wet-well working volume (`m³`).
    pub sps_wet_well_m3: f64,
    /// Per-pump mechanical shaft / brake power (`kW`).
    pub sps_per_pump_shaft_kw: f64,
    /// Per-pump electrical wire-to-water input power (`kW`).
    pub sps_per_pump_input_kw: f64,
    /// Pressure rising main velocity (`m/s`).
    pub sps_rising_main_velocity_ms: f64,
}

impl CivilSewerageSummary {
    /// Builds a [`CivilSewerageSummary`] from solved [`SewerNetworkReport`] and
    /// [`PumpingStationReport`] outputs.
    #[must_use]
    pub fn from_reports(
        preset: SewerCodePreset,
        net: &SewerNetworkReport,
        sps: &PumpingStationReport,
    ) -> Self {
        let mut max_depth_ratio = 0.0_f64;
        let mut min_vel = f64::INFINITY;
        let mut max_vel = 0.0_f64;
        let mut min_shear = f64::INFINITY;

        for pipe in &net.pipe_schedule {
            max_depth_ratio = max_depth_ratio.max(pipe.depth_ratio_d_over_d);
            min_vel = min_vel.min(pipe.velocity_ms);
            max_vel = max_vel.max(pipe.velocity_ms);
            min_shear = min_shear.min(pipe.tractive_shear_pa);
        }
        if !min_vel.is_finite() {
            min_vel = 0.0;
        }
        if !min_shear.is_finite() {
            min_shear = 0.0;
        }

        Self {
            preset,
            code_name: net.code_name.clone(),
            total_pe: net.total_pe,
            outfall_pwwf_ls: net.outfall_pwwf_m3s * 1_000.0,
            max_depth_ratio,
            min_velocity_ms: min_vel,
            max_velocity_ms: max_vel,
            min_tractive_shear_pa: min_shear,
            backdrop_count: net.backdrop_manholes.len(),
            violation_count: net.violations.len() + sps.violations.len(),
            passes_all_checks: net.passes_all_checks && sps.passes_all_checks,
            sps_tdh_m: sps.total_dynamic_head_m,
            sps_wet_well_m3: sps.wet_well_working_volume_m3,
            sps_per_pump_shaft_kw: sps.per_pump_brake_power_kw,
            sps_per_pump_input_kw: sps.per_pump_input_power_kw,
            sps_rising_main_velocity_ms: sps.rising_main_velocity_ms,
        }
    }
}

/// Compact live solver KPI summary for Civil View HUD, AXP state, and Inspector readouts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CivilSiteSummary {
    /// Number of swept cross-section stations along the road corridor.
    pub corridor_stations: usize,
    /// Swept road corridor length in meters.
    pub corridor_length_m: f64,
    /// Corridor excavation (cut) volume via average end-area method (`m³`).
    pub corridor_cut_m3: f64,
    /// Corridor embankment (fill) volume via average end-area method (`m³`).
    pub corridor_fill_m3: f64,
    /// Corridor structural pavement and sidewalk layer volume (`m³`).
    pub corridor_pavement_m3: f64,
    /// Building pad grading excavation (cut) volume (`m³`).
    pub grading_cut_m3: f64,
    /// Building pad grading embankment (fill) volume (`m³`).
    pub grading_fill_m3: f64,
    /// Number of 3D daylight polyline vertices generated around the graded pad.
    pub grading_daylight_vertices: usize,
    /// Number of gravity stormwater pipes evaluated by `PipeNetwork::analyze`.
    pub pipe_count: usize,
    /// Total gravity stormwater pipe network length in meters.
    pub pipe_total_length_m: f64,
    /// Maximum full-pipe Manning gravity capacity across the network (`L/s`).
    pub pipe_max_capacity_ls: f64,
    /// Minimum design flow velocity across the network (`m/s`).
    pub pipe_min_velocity_ms: f64,
    /// Maximum design flow velocity across the network (`m/s`).
    pub pipe_max_velocity_ms: f64,
    /// Minimum soil cover depth above pipe crown across the network (`m`).
    pub pipe_min_cover_m: f64,
    /// Maximum Hydraulic Grade Line (HGL) elevation across the network (`m`).
    pub pipe_max_hgl_m: f64,
    /// `true` when all pipes pass Manning capacity, velocity, slope, cover, and HGL checks.
    pub pipe_passes_all_checks: bool,
    /// Total count of hydraulic or geometric rule violations.
    pub pipe_violation_count: usize,
}

impl CivilSiteSummary {
    /// Builds a [`CivilSiteSummary`] from corridor, grading, and stormwater pipe KPIs.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn from_components(
        corridor_stations: usize,
        corridor_length_m: f64,
        corridor_cut_m3: f64,
        corridor_fill_m3: f64,
        corridor_pavement_m3: f64,
        grading_cut_m3: f64,
        grading_fill_m3: f64,
        grading_daylight_vertices: usize,
        pipe_report: &PipeNetworkReport,
    ) -> Self {
        let mut max_cap_m3s = 0.0_f64;
        let mut min_vel = f64::INFINITY;
        let mut max_vel = 0.0_f64;
        let mut min_cover = f64::INFINITY;
        let mut max_hgl = f64::NEG_INFINITY;

        for pipe in &pipe_report.pipe_results {
            max_cap_m3s = max_cap_m3s.max(pipe.full_capacity_m3s);
            min_vel = min_vel.min(pipe.velocity_ms);
            max_vel = max_vel.max(pipe.velocity_ms);
            min_cover = min_cover.min(pipe.min_cover_m);
            max_hgl = max_hgl.max(pipe.upstream_hgl_m).max(pipe.downstream_hgl_m);
        }
        if !min_vel.is_finite() {
            min_vel = 0.0;
        }
        if !min_cover.is_finite() {
            min_cover = 0.0;
        }
        if !max_hgl.is_finite() {
            max_hgl = 0.0;
        }

        Self {
            corridor_stations,
            corridor_length_m,
            corridor_cut_m3,
            corridor_fill_m3,
            corridor_pavement_m3,
            grading_cut_m3,
            grading_fill_m3,
            grading_daylight_vertices,
            pipe_count: pipe_report.pipe_results.len(),
            pipe_total_length_m: pipe_report.total_length_m,
            pipe_max_capacity_ls: max_cap_m3s * 1_000.0,
            pipe_min_velocity_ms: min_vel,
            pipe_max_velocity_ms: max_vel,
            pipe_min_cover_m: min_cover,
            pipe_max_hgl_m: max_hgl,
            pipe_passes_all_checks: pipe_report.passes_all_checks,
            pipe_violation_count: pipe_report.violations.len(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sewer_code_preset_roundtrip_and_slugs() {
        for preset in SewerCodePreset::ALL {
            assert_eq!(SewerCodePreset::parse_slug(preset.slug()), Some(preset));
            assert!(!preset.label().is_empty());
            assert!(!preset.short_label().is_empty());
            let code = preset.to_code();
            assert!(!code.name.is_empty());
        }
        assert_eq!(
            SewerCodePreset::parse_slug("glumrb"),
            Some(SewerCodePreset::TenStatesUs)
        );
        assert_eq!(SewerCodePreset::parse_slug("unknown"), None);
    }
}
