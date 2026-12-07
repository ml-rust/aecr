//! Global, jurisdiction-agnostic sanitary sewerage design engine: population equivalent
//! routing, peak flow formulas, gravity sewer hydraulics, backdrop detection, schedule
//! tables, and sewage pumping station / rising main sizing.

use std::collections::HashMap;
use std::f64::consts::PI;

use serde::{Deserialize, Serialize};

use crate::error::CivilError;
use crate::pipe_network::{
    GravityPipe, Manhole, PipeCheckRule, PipeNetwork, circular_flow_geometry,
    topological_pipe_order,
};

const WATER_DENSITY_KG_M3: f64 = 1000.0;
const GRAVITY_MS2: f64 = 9.806_65;
const SECONDS_PER_DAY: f64 = 86_400.0;
const HAZEN_WILLIAMS_SI_CONST: f64 = 10.67;

/// Global sanitary wastewater peak flow factor (PFF) formula.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "formula", rename_all = "snake_case")]
pub enum PeakFlowFormula {
    /// Harmon formula: `PFF = 1 + 14 / (4 + sqrt(P_thousands))`, clamped to `[min_pff, max_pff]`.
    Harmon {
        /// Lower clamp on peak flow factor (strictly positive).
        min_pff: f64,
        /// Upper clamp on peak flow factor (`>= min_pff`).
        max_pff: f64,
    },
    /// Babbitt formula: `PFF = 5 / P_thousands^0.2`, clamped to `[min_pff, max_pff]`.
    Babbitt {
        /// Lower clamp on peak flow factor (strictly positive).
        min_pff: f64,
        /// Upper clamp on peak flow factor (`>= min_pff`).
        max_pff: f64,
    },
    /// Generalized power-law formula: `PFF = coeff * P_thousands^exponent`, clamped to `[min_pff, max_pff]`.
    PowerLaw {
        /// Leading multiplier (strictly positive, e.g. `4.7`).
        coeff: f64,
        /// Exponent applied to `P_thousands` (e.g. `-0.11`).
        exponent: f64,
        /// Lower clamp on peak flow factor (strictly positive).
        min_pff: f64,
        /// Upper clamp on peak flow factor (`>= min_pff`).
        max_pff: f64,
    },
    /// Constant peak flow multiplier (e.g. `6.0` for `6 * DWF` under BS EN 752 / UK practice).
    FixedFactor(f64),
}

impl PeakFlowFormula {
    /// Validates that all formula parameters are finite and within physically valid bounds.
    pub fn validate(&self) -> Result<(), CivilError> {
        match *self {
            Self::Harmon { min_pff, max_pff } | Self::Babbitt { min_pff, max_pff } => {
                if !min_pff.is_finite()
                    || !max_pff.is_finite()
                    || min_pff <= 0.0
                    || max_pff < min_pff
                {
                    return Err(CivilError::InvalidSewerage(
                        "peak flow formula min_pff and max_pff must be finite with 0 < min_pff <= max_pff".to_owned(),
                    ));
                }
            }
            Self::PowerLaw {
                coeff,
                exponent,
                min_pff,
                max_pff,
            } => {
                if !coeff.is_finite()
                    || coeff <= 0.0
                    || !exponent.is_finite()
                    || !min_pff.is_finite()
                    || !max_pff.is_finite()
                    || min_pff <= 0.0
                    || max_pff < min_pff
                {
                    return Err(CivilError::InvalidSewerage(
                        "power-law peak flow formula parameters must be finite with coeff > 0 and 0 < min_pff <= max_pff".to_owned(),
                    ));
                }
            }
            Self::FixedFactor(factor) => {
                if !factor.is_finite() || factor <= 0.0 {
                    return Err(CivilError::InvalidSewerage(
                        "fixed peak flow factor must be finite and strictly positive".to_owned(),
                    ));
                }
            }
        }
        Ok(())
    }

    /// Evaluates the dimensionless peak flow factor for a given cumulative `population_equivalent` (`PE`).
    #[must_use]
    pub fn peak_factor(&self, population_equivalent: f64) -> f64 {
        let p_thousands = (population_equivalent.max(0.0)) / 1000.0;
        match *self {
            Self::Harmon { min_pff, max_pff } => {
                let raw = 1.0 + 14.0 / (4.0 + p_thousands.sqrt());
                raw.clamp(min_pff, max_pff)
            }
            Self::Babbitt { min_pff, max_pff } => {
                if p_thousands <= 0.0 {
                    max_pff
                } else {
                    let raw = 5.0 / p_thousands.powf(0.2);
                    raw.clamp(min_pff, max_pff)
                }
            }
            Self::PowerLaw {
                coeff,
                exponent,
                min_pff,
                max_pff,
            } => {
                if p_thousands <= 0.0 {
                    if exponent < 0.0 {
                        max_pff
                    } else if exponent > 0.0 {
                        min_pff
                    } else {
                        coeff.clamp(min_pff, max_pff)
                    }
                } else {
                    let raw = coeff * p_thousands.powf(exponent);
                    raw.clamp(min_pff, max_pff)
                }
            }
            Self::FixedFactor(factor) => factor,
        }
    }
}

/// Sanitary wastewater flow generation configuration for a [`SewerDesignCode`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SewerFlowConfig {
    /// Average dry weather wastewater contribution per Population Equivalent (`L / (PE * day)`).
    pub per_capita_l_per_day: f64,
    /// Peak flow factor formula applied to cumulative upstream PE.
    pub peak_formula: PeakFlowFormula,
    /// Groundwater infiltration allowance per kilometer of upstream sewer (`L / (s * km)`).
    pub infiltration_l_per_s_per_km: f64,
}

impl SewerFlowConfig {
    /// Validates flow generation parameters.
    pub fn validate(&self) -> Result<(), CivilError> {
        if !self.per_capita_l_per_day.is_finite() || self.per_capita_l_per_day <= 0.0 {
            return Err(CivilError::InvalidSewerage(
                "per_capita_l_per_day must be finite and strictly positive".to_owned(),
            ));
        }
        self.peak_formula.validate()?;
        if !self.infiltration_l_per_s_per_km.is_finite() || self.infiltration_l_per_s_per_km < 0.0 {
            return Err(CivilError::InvalidSewerage(
                "infiltration_l_per_s_per_km must be finite and non-negative".to_owned(),
            ));
        }
        Ok(())
    }

    /// Computes Average Dry Weather Flow (`ADWF`) in `m3/s` for `cumulative_pe`.
    #[must_use]
    pub fn adwf_m3s(&self, cumulative_pe: f64) -> f64 {
        cumulative_pe.max(0.0) * self.per_capita_l_per_day / (1000.0 * SECONDS_PER_DAY)
    }

    /// Computes groundwater infiltration in `m3/s` for `cumulative_length_m` meters of upstream sewer.
    #[must_use]
    pub fn infiltration_m3s(&self, cumulative_length_m: f64) -> f64 {
        (cumulative_length_m.max(0.0) / 1000.0) * self.infiltration_l_per_s_per_km / 1000.0
    }
}

/// Local sanitary inflow entering a specific [`Manhole`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ManholeInflow {
    /// Target [`Manhole::id`] receiving this inflow.
    pub manhole_id: String,
    /// Local tributary Population Equivalent (`PE`, non-negative).
    pub population_equivalent: f64,
    /// Direct point discharge (e.g. industrial or pumped inflow) in liters per second (`L/s`, non-negative).
    pub point_flow_l_s: f64,
}

/// Sanitary sewer pipe material supplying standard Manning `n` and Hazen-Williams `C` coefficients.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "material", rename_all = "snake_case")]
pub enum SewerPipeMaterial {
    /// Vitrified Clay Pipe (`n = 0.013`, `C = 110`).
    Vcp,
    /// High-Density Polyethylene (`n = 0.011`, `C = 150`).
    Hdpe,
    /// Unplasticized Polyvinyl Chloride (`n = 0.011`, `C = 140`).
    Upvc,
    /// Cement-mortar lined Ductile Iron (`n = 0.013`, `C = 130`).
    DuctileIron,
    /// Reinforced Concrete Pipe (`n = 0.013`, `C = 120`).
    ReinforcedConcrete,
    /// User-defined pipe material with explicit roughness coefficients.
    Custom {
        /// Human-readable material label.
        label: String,
        /// Manning roughness coefficient `n` (strictly positive).
        manning_n: f64,
        /// Hazen-Williams roughness coefficient `C` (strictly positive).
        hazen_williams_c: f64,
    },
}

impl SewerPipeMaterial {
    /// Returns the standard Manning roughness coefficient `n` for gravity flow.
    #[must_use]
    pub fn manning_n(&self) -> f64 {
        match self {
            Self::Vcp | Self::DuctileIron | Self::ReinforcedConcrete => 0.013,
            Self::Hdpe | Self::Upvc => 0.011,
            Self::Custom { manning_n, .. } => *manning_n,
        }
    }

    /// Returns the standard Hazen-Williams roughness coefficient `C` for pressure rising mains.
    #[must_use]
    pub fn hazen_williams_c(&self) -> f64 {
        match self {
            Self::Vcp => 110.0,
            Self::Hdpe => 150.0,
            Self::Upvc => 140.0,
            Self::DuctileIron => 130.0,
            Self::ReinforcedConcrete => 120.0,
            Self::Custom {
                hazen_williams_c, ..
            } => *hazen_williams_c,
        }
    }

    /// Returns a concise display label for schedule exports.
    #[must_use]
    pub fn label(&self) -> &str {
        match self {
            Self::Vcp => "VCP",
            Self::Hdpe => "HDPE",
            Self::Upvc => "uPVC",
            Self::DuctileIron => "DI",
            Self::ReinforcedConcrete => "RCP",
            Self::Custom { label, .. } => label.as_str(),
        }
    }

    /// Validates that custom roughness coefficients are finite and strictly positive.
    pub fn validate(&self) -> Result<(), CivilError> {
        if let Self::Custom {
            label,
            manning_n,
            hazen_williams_c,
        } = self
        {
            if label.trim().is_empty() {
                return Err(CivilError::InvalidSewerage(
                    "custom sewer pipe material label must not be empty".to_owned(),
                ));
            }
            if !manning_n.is_finite() || *manning_n <= 0.0 {
                return Err(CivilError::InvalidSewerage(format!(
                    "custom material '{label}' manning_n must be finite and strictly positive"
                )));
            }
            if !hazen_williams_c.is_finite() || *hazen_williams_c <= 0.0 {
                return Err(CivilError::InvalidSewerage(format!(
                    "custom material '{label}' hazen_williams_c must be finite and strictly positive"
                )));
            }
        }
        Ok(())
    }
}

/// Parameterized sanitary sewerage design code governing flow estimation, hydraulics,
/// cover depth, manhole spacing, and backdrop drop thresholds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SewerDesignCode {
    /// Human-readable standard name (e.g. `"EN 752 / Sewers for Adoption"`).
    pub name: String,
    /// Wastewater flow generation and peak factor rules.
    pub flow_config: SewerFlowConfig,
    /// Maximum allowable normal depth ratio `d/D` (dimensionless, `(0.0, 1.0]`).
    pub max_depth_ratio_d_over_d: f64,
    /// Minimum self-cleansing flow velocity in meters per second (`m/s`).
    pub min_velocity_ms: f64,
    /// Maximum non-scouring flow velocity in meters per second (`m/s`).
    pub max_velocity_ms: f64,
    /// Minimum self-cleansing boundary tractive shear stress `tau = rho * g * R * S` (`Pa`).
    pub min_tractive_shear_pa: f64,
    /// Minimum nominal internal diameter for public gravity sewers (`m`).
    pub min_public_diameter_m: f64,
    /// Minimum required soil cover above pipe crown (`m`).
    pub min_cover_m: f64,
    /// Maximum allowable soil cover above pipe crown (`m`).
    pub max_cover_m: f64,
    /// Maximum allowable center-to-center manhole spacing (`m`).
    pub max_manhole_spacing_m: f64,
    /// Incoming-to-outgoing invert drop threshold requiring a backdrop manhole (`m`).
    pub backdrop_drop_threshold_m: f64,
}

impl SewerDesignCode {
    /// European / UK preset aligned with BS EN 752 & Sewers for Adoption (`6 * DWF`,
    /// `0.75 m/s` min velocity, `2.0 Pa` shear, `150 mm` min diameter, `90 m` max spacing).
    #[must_use]
    pub fn en_752() -> Self {
        Self {
            name: "EN 752 / Sewers for Adoption".to_owned(),
            flow_config: SewerFlowConfig {
                per_capita_l_per_day: 180.0,
                peak_formula: PeakFlowFormula::FixedFactor(6.0),
                infiltration_l_per_s_per_km: 0.15,
            },
            max_depth_ratio_d_over_d: 0.75,
            min_velocity_ms: 0.75,
            max_velocity_ms: 3.0,
            min_tractive_shear_pa: 2.0,
            min_public_diameter_m: 0.150,
            min_cover_m: 1.20,
            max_cover_m: 6.0,
            max_manhole_spacing_m: 90.0,
            backdrop_drop_threshold_m: 0.60,
        }
    }

    /// North American preset aligned with Ten States Standards (GLUMRB) (`100 gpcd = 378.54 L/PE/d`,
    /// Harmon peak factor, `0.60 m/s` min velocity, `1.0 Pa` shear, `200 mm` min diameter, `120 m` max spacing).
    ///
    /// Note: Under Ten States Standards, `100 gpcd` (`378.54 L/PE/d`) already includes normal
    /// infiltration. The preset `infiltration_l_per_s_per_km = 0.20` represents a conservative
    /// extra I/I allowance; customize or zero it via [`Self::custom`] or direct field override
    /// when strictly adhering to the baseline `100 gpcd` allowance alone.
    #[must_use]
    pub fn ten_states_us() -> Self {
        Self {
            name: "Ten States Standards (GLUMRB)".to_owned(),
            flow_config: SewerFlowConfig {
                per_capita_l_per_day: 378.54,
                peak_formula: PeakFlowFormula::Harmon {
                    min_pff: 1.5,
                    max_pff: 4.0,
                },
                infiltration_l_per_s_per_km: 0.20,
            },
            max_depth_ratio_d_over_d: 0.75,
            min_velocity_ms: 0.60,
            max_velocity_ms: 4.50,
            min_tractive_shear_pa: 1.0,
            min_public_diameter_m: 0.200,
            min_cover_m: 0.90,
            max_cover_m: 7.50,
            max_manhole_spacing_m: 120.0,
            backdrop_drop_threshold_m: 0.61,
        }
    }

    /// Malaysian Sewerage Industry Guidelines Volume 3 preset (`225 L/PE/d`,
    /// `4.7 * (PE/1000)^-0.11`, `0.80 m/s` min velocity, `2.0 Pa` shear, `225 mm` min diameter, `100 m` max spacing).
    #[must_use]
    pub fn msig_vol3() -> Self {
        Self {
            name: "MSIG Vol. 3 (Sewerage)".to_owned(),
            flow_config: SewerFlowConfig {
                per_capita_l_per_day: 225.0,
                peak_formula: PeakFlowFormula::PowerLaw {
                    coeff: 4.7,
                    exponent: -0.11,
                    min_pff: 1.0,
                    max_pff: 4.7,
                },
                infiltration_l_per_s_per_km: 0.0,
            },
            max_depth_ratio_d_over_d: 0.75,
            min_velocity_ms: 0.80,
            max_velocity_ms: 4.00,
            min_tractive_shear_pa: 2.0,
            min_public_diameter_m: 0.225,
            min_cover_m: 1.20,
            max_cover_m: 6.00,
            max_manhole_spacing_m: 100.0,
            backdrop_drop_threshold_m: 0.60,
        }
    }

    /// Creates a custom jurisdiction design code seeded from neutral baseline limits.
    /// Customize individual bounds directly via public fields or chained builder methods,
    /// then call [`Self::validate`] (automatically invoked by [`SewerNetwork::analyze`]).
    #[must_use]
    pub fn custom(name: impl Into<String>, flow_config: SewerFlowConfig) -> Self {
        Self {
            name: name.into(),
            flow_config,
            ..Self::en_752()
        }
    }

    /// Sets maximum allowable normal depth ratio `d/D`.
    #[must_use]
    pub fn with_max_depth_ratio(mut self, max_depth_ratio_d_over_d: f64) -> Self {
        self.max_depth_ratio_d_over_d = max_depth_ratio_d_over_d;
        self
    }

    /// Sets minimum and maximum allowable flow velocities (`m/s`).
    #[must_use]
    pub fn with_velocity_bounds(mut self, min_velocity_ms: f64, max_velocity_ms: f64) -> Self {
        self.min_velocity_ms = min_velocity_ms;
        self.max_velocity_ms = max_velocity_ms;
        self
    }

    /// Sets minimum self-cleansing tractive shear stress (`Pa`).
    #[must_use]
    pub fn with_min_tractive_shear(mut self, min_tractive_shear_pa: f64) -> Self {
        self.min_tractive_shear_pa = min_tractive_shear_pa;
        self
    }

    /// Sets minimum public gravity sewer diameter (`m`).
    #[must_use]
    pub fn with_min_public_diameter(mut self, min_public_diameter_m: f64) -> Self {
        self.min_public_diameter_m = min_public_diameter_m;
        self
    }

    /// Sets minimum and maximum soil cover depth above pipe crown (`m`).
    #[must_use]
    pub fn with_cover_bounds(mut self, min_cover_m: f64, max_cover_m: f64) -> Self {
        self.min_cover_m = min_cover_m;
        self.max_cover_m = max_cover_m;
        self
    }

    /// Sets maximum center-to-center manhole spacing (`m`).
    #[must_use]
    pub fn with_max_manhole_spacing(mut self, max_manhole_spacing_m: f64) -> Self {
        self.max_manhole_spacing_m = max_manhole_spacing_m;
        self
    }

    /// Sets incoming-to-outgoing invert drop threshold triggering a backdrop manhole (`m`).
    #[must_use]
    pub fn with_backdrop_drop_threshold(mut self, backdrop_drop_threshold_m: f64) -> Self {
        self.backdrop_drop_threshold_m = backdrop_drop_threshold_m;
        self
    }

    /// Validates all parameters in this design code.
    pub fn validate(&self) -> Result<(), CivilError> {
        if self.name.trim().is_empty() {
            return Err(CivilError::InvalidSewerage(
                "design code name must not be empty".to_owned(),
            ));
        }
        self.flow_config.validate()?;
        if !self.max_depth_ratio_d_over_d.is_finite()
            || self.max_depth_ratio_d_over_d <= 0.0
            || self.max_depth_ratio_d_over_d > 1.0
        {
            return Err(CivilError::InvalidSewerage(
                "max_depth_ratio_d_over_d must be in (0.0, 1.0]".to_owned(),
            ));
        }
        if !self.min_velocity_ms.is_finite()
            || !self.max_velocity_ms.is_finite()
            || self.min_velocity_ms < 0.0
            || self.max_velocity_ms < self.min_velocity_ms
        {
            return Err(CivilError::InvalidSewerage(
                "velocity bounds must be finite with 0 <= min_velocity_ms <= max_velocity_ms"
                    .to_owned(),
            ));
        }
        if !self.min_tractive_shear_pa.is_finite() || self.min_tractive_shear_pa < 0.0 {
            return Err(CivilError::InvalidSewerage(
                "min_tractive_shear_pa must be finite and non-negative".to_owned(),
            ));
        }
        if !self.min_public_diameter_m.is_finite() || self.min_public_diameter_m <= 0.0 {
            return Err(CivilError::InvalidSewerage(
                "min_public_diameter_m must be finite and strictly positive".to_owned(),
            ));
        }
        if !self.min_cover_m.is_finite()
            || !self.max_cover_m.is_finite()
            || self.min_cover_m < 0.0
            || self.max_cover_m < self.min_cover_m
        {
            return Err(CivilError::InvalidSewerage(
                "cover bounds must be finite with 0 <= min_cover_m <= max_cover_m".to_owned(),
            ));
        }
        if !self.max_manhole_spacing_m.is_finite() || self.max_manhole_spacing_m <= 0.0 {
            return Err(CivilError::InvalidSewerage(
                "max_manhole_spacing_m must be finite and strictly positive".to_owned(),
            ));
        }
        if !self.backdrop_drop_threshold_m.is_finite() || self.backdrop_drop_threshold_m <= 0.0 {
            return Err(CivilError::InvalidSewerage(
                "backdrop_drop_threshold_m must be finite and strictly positive".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Gravity sanitary sewer pipe connecting two [`Manhole`] structures.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SewerPipe {
    /// Unique pipe identifier (e.g. `"S-1"`).
    pub id: String,
    /// Upstream [`Manhole::id`].
    pub from_manhole: String,
    /// Downstream [`Manhole::id`].
    pub to_manhole: String,
    /// Internal pipe diameter in meters (`m`, strictly positive).
    pub diameter_m: f64,
    /// Pipe material supplying Manning `n` and Hazen-Williams `C`.
    pub material: SewerPipeMaterial,
    /// Pipe invert elevation at the upstream manhole in meters (`m`).
    pub upstream_invert_m: f64,
    /// Pipe invert elevation at the downstream manhole in meters (`m`).
    pub downstream_invert_m: f64,
}

/// Specific sanitary sewerage rule violation detected on a [`SewerPipe`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SewerViolationKind {
    /// Pipe internal diameter is below [`SewerDesignCode::min_public_diameter_m`].
    MinDiameter {
        /// Actual pipe internal diameter (`m`).
        actual_m: f64,
        /// Minimum permitted public sewer diameter (`m`).
        min_m: f64,
    },
    /// Partially-full depth ratio `d/D` exceeds [`SewerDesignCode::max_depth_ratio_d_over_d`].
    MaxDepthRatio {
        /// Computed normal depth ratio `d/D`.
        actual_ratio: f64,
        /// Maximum allowable depth ratio `d/D`.
        max_ratio: f64,
    },
    /// Flow velocity falls below [`SewerDesignCode::min_velocity_ms`].
    MinVelocity {
        /// Computed flow velocity (`m/s`).
        actual_ms: f64,
        /// Minimum self-cleansing velocity (`m/s`).
        min_ms: f64,
    },
    /// Flow velocity exceeds [`SewerDesignCode::max_velocity_ms`].
    MaxVelocity {
        /// Computed flow velocity (`m/s`).
        actual_ms: f64,
        /// Maximum non-scouring velocity (`m/s`).
        max_ms: f64,
    },
    /// Boundary tractive shear stress `tau = rho * g * R * S` falls below [`SewerDesignCode::min_tractive_shear_pa`].
    MinTractiveShear {
        /// Computed tractive shear stress (`Pa`).
        actual_pa: f64,
        /// Minimum required tractive shear stress (`Pa`).
        min_pa: f64,
    },
    /// Soil cover above pipe crown falls below [`SewerDesignCode::min_cover_m`].
    MinCover {
        /// Minimum computed cover depth along the pipe (`m`).
        actual_m: f64,
        /// Required minimum cover depth (`m`).
        min_m: f64,
    },
    /// Soil cover above pipe crown exceeds [`SewerDesignCode::max_cover_m`].
    MaxCover {
        /// Maximum computed cover depth along the pipe (`m`).
        actual_m: f64,
        /// Maximum allowable cover depth (`m`).
        max_m: f64,
    },
    /// Manhole-to-manhole pipe length exceeds [`SewerDesignCode::max_manhole_spacing_m`].
    MaxManholeSpacing {
        /// Actual horizontal pipe length (`m`).
        actual_m: f64,
        /// Maximum allowable manhole spacing (`m`).
        max_m: f64,
    },
    /// Pipe slope is zero or adverse (`upstream_invert_m <= downstream_invert_m`).
    AdverseSlope {
        /// Actual longitudinal slope (`m/m`).
        actual_slope: f64,
    },
    /// Peak Wet Weather Flow exceeds full-pipe Manning gravity capacity.
    CapacityExceeded {
        /// Computed Peak Wet Weather Flow (`m3/s`).
        pwwf_m3s: f64,
        /// Full-pipe Manning gravity capacity (`m3/s`).
        full_capacity_m3s: f64,
    },
    /// Hydraulic Grade Line rises above manhole rim elevation (surface flooding).
    Surcharged {
        /// Computed HGL elevation (`m`).
        hgl_m: f64,
        /// Manhole rim elevation (`m`).
        rim_elevation_m: f64,
    },
}

/// Violation record binding a [`SewerViolationKind`] to a specific [`SewerPipe::id`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SewerViolation {
    /// Identifier of the violating pipe.
    pub pipe_id: String,
    /// Structured violation details.
    pub kind: SewerViolationKind,
}

/// Schedule table row summarizing a manhole in a [`SewerNetworkReport`] (ready for CSV/sheet export).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ManholeScheduleRow {
    /// Unique manhole identifier.
    pub manhole_id: String,
    /// World Easting coordinate (`m`).
    pub x: f64,
    /// World Northing coordinate (`m`).
    pub y: f64,
    /// Finished ground / cover rim elevation (`m`).
    pub rim_elevation_m: f64,
    /// Manhole sump / invert elevation (`m`).
    pub invert_elevation_m: f64,
    /// Overall manhole depth `rim_elevation_m - invert_elevation_m` (`m`).
    pub depth_m: f64,
    /// Internal chamber diameter (`m`).
    pub diameter_m: f64,
    /// Local tributary PE entering directly at this manhole.
    pub local_pe: f64,
    /// Cumulative PE passing through this manhole (upstream + local).
    pub cumulative_pe: f64,
    /// Local direct point flow entering at this manhole (`L/s`).
    pub local_point_flow_l_s: f64,
    /// Governing Hydraulic Grade Line elevation at this manhole (`m`).
    pub hgl_m: f64,
    /// Largest vertical drop from an incoming pipe invert to the manhole outlet invert (`m`).
    pub max_incoming_drop_m: f64,
    /// `true` when `max_incoming_drop_m >= code.backdrop_drop_threshold_m`.
    pub requires_backdrop: bool,
}

/// Schedule table row summarizing a gravity sanitary sewer pipe in a [`SewerNetworkReport`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SewerPipeScheduleRow {
    /// Unique pipe identifier.
    pub pipe_id: String,
    /// Upstream [`Manhole::id`].
    pub from_manhole: String,
    /// Downstream [`Manhole::id`].
    pub to_manhole: String,
    /// Pipe material.
    pub material: SewerPipeMaterial,
    /// Internal pipe diameter (`m`).
    pub diameter_m: f64,
    /// Horizontal center-to-center length (`m`).
    pub length_m: f64,
    /// Upstream pipe invert elevation (`m`).
    pub upstream_invert_m: f64,
    /// Downstream pipe invert elevation (`m`).
    pub downstream_invert_m: f64,
    /// Longitudinal pipe slope `(upstream_invert - downstream_invert) / length_m` (`m/m`).
    pub slope: f64,
    /// Inverse slope `1:X` (e.g. `200.0` for `1:200`), or `None` when slope is non-positive.
    pub slope_one_in: Option<f64>,
    /// Cumulative upstream Population Equivalent carried by this pipe.
    pub cumulative_pe: f64,
    /// Cumulative upstream sewer length including this pipe (`m`).
    pub cumulative_length_m: f64,
    /// Average Dry Weather Flow (`m3/s`).
    pub adwf_m3s: f64,
    /// Dimensionless peak flow factor evaluated from [`SewerFlowConfig::peak_formula`].
    pub peak_factor: f64,
    /// Peak Dry Weather Flow `ADWF * peak_factor` (`m3/s`).
    pub pdwf_m3s: f64,
    /// Cumulative groundwater infiltration allowance (`m3/s`).
    pub infiltration_m3s: f64,
    /// Cumulative direct point discharge (`m3/s`).
    pub point_flow_m3s: f64,
    /// Peak Wet Weather Flow (`PDWF + infiltration + point_flow`), used as design flow (`m3/s`).
    pub pwwf_m3s: f64,
    /// Full-pipe Manning gravity capacity (`m3/s`).
    pub full_capacity_m3s: f64,
    /// Full-pipe Manning flow velocity (`m/s`).
    pub full_velocity_ms: f64,
    /// Partially-full normal flow depth at `pwwf_m3s` (`m`).
    pub flow_depth_m: f64,
    /// Normal depth ratio `d/D` (dimensionless).
    pub depth_ratio_d_over_d: f64,
    /// Actual flow velocity at `pwwf_m3s` (`m/s`).
    pub velocity_ms: f64,
    /// Hydraulic radius `R = A / P` at normal flow depth (`m`).
    pub hydraulic_radius_m: f64,
    /// Boundary tractive shear stress `tau = rho * g * R * S` (`Pa`).
    pub tractive_shear_pa: f64,
    /// Soil cover above pipe crown at upstream manhole (`m`).
    pub upstream_cover_m: f64,
    /// Soil cover above pipe crown at downstream manhole (`m`).
    pub downstream_cover_m: f64,
    /// Hydraulic Grade Line elevation at upstream end (`m`).
    pub upstream_hgl_m: f64,
    /// Hydraulic Grade Line elevation at downstream end (`m`).
    pub downstream_hgl_m: f64,
    /// Energy Grade Line elevation at upstream end (`m`).
    pub upstream_egl_m: f64,
    /// Energy Grade Line elevation at downstream end (`m`).
    pub downstream_egl_m: f64,
}

/// Complete gravity sanitary sewer analysis report, including schedule tables and rule diagnostics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SewerNetworkReport {
    /// Name of the [`SewerDesignCode`] used for evaluation.
    pub code_name: String,
    /// Per-manhole schedule rows in input manhole order.
    pub manhole_schedule: Vec<ManholeScheduleRow>,
    /// Per-pipe hydraulic and flow schedule rows in input pipe order.
    pub pipe_schedule: Vec<SewerPipeScheduleRow>,
    /// All design and hydraulic rule violations detected across the network.
    pub violations: Vec<SewerViolation>,
    /// Identifiers of manholes flagged as requiring a backdrop structure.
    pub backdrop_manholes: Vec<String>,
    /// Total gravity sewer pipe length in meters (`m`).
    pub total_length_m: f64,
    /// Total Population Equivalent entering the network.
    pub total_pe: f64,
    /// Total Peak Wet Weather Flow arriving at network outfall manholes (`m3/s`).
    pub outfall_pwwf_m3s: f64,
    /// `true` when `violations` is empty.
    pub passes_all_checks: bool,
}

/// Directed acyclic gravity sanitary sewer network composed of [`Manhole`] nodes,
/// [`SewerPipe`] conduits, and [`ManholeInflow`] tributary loads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SewerNetwork {
    /// Network manholes and outfall structures.
    pub manholes: Vec<Manhole>,
    /// Directed gravity sanitary sewer pipes.
    pub pipes: Vec<SewerPipe>,
    /// Local tributary PE and point-flow inflows assigned to manholes.
    pub inflows: Vec<ManholeInflow>,
}

impl SewerNetwork {
    /// Constructs and validates a [`SewerNetwork`], checking manhole/pipe validity,
    /// material parameters, inflow references, and acyclic DAG topology via [`PipeNetwork`].
    pub fn new(
        manholes: Vec<Manhole>,
        pipes: Vec<SewerPipe>,
        inflows: Vec<ManholeInflow>,
    ) -> Result<Self, CivilError> {
        for pipe in &pipes {
            pipe.material.validate()?;
        }

        let probe_pipes = build_gravity_pipes(&pipes, &vec![0.0; pipes.len()]);
        let _ = PipeNetwork::new(manholes.clone(), probe_pipes)?;

        let mh_ids: HashMap<&str, usize> = manholes
            .iter()
            .enumerate()
            .map(|(i, m)| (m.id.as_str(), i))
            .collect();

        for inflow in &inflows {
            if !mh_ids.contains_key(inflow.manhole_id.as_str()) {
                return Err(CivilError::InvalidSewerage(format!(
                    "inflow references unknown manhole '{}'",
                    inflow.manhole_id
                )));
            }
            if !inflow.population_equivalent.is_finite() || inflow.population_equivalent < 0.0 {
                return Err(CivilError::InvalidSewerage(format!(
                    "inflow at manhole '{}' has invalid population_equivalent",
                    inflow.manhole_id
                )));
            }
            if !inflow.point_flow_l_s.is_finite() || inflow.point_flow_l_s < 0.0 {
                return Err(CivilError::InvalidSewerage(format!(
                    "inflow at manhole '{}' has invalid point_flow_l_s",
                    inflow.manhole_id
                )));
            }
        }

        Ok(Self {
            manholes,
            pipes,
            inflows,
        })
    }

    /// Routes cumulative PE, infiltration, and point flows down the gravity DAG, solves
    /// Manning normal-depth hydraulics and backwater HGL/EGL via [`PipeNetwork`], flags
    /// backdrop manholes, and evaluates all [`SewerDesignCode`] compliance rules.
    pub fn analyze(
        &self,
        code: &SewerDesignCode,
        outfall_tailwater_m: Option<f64>,
    ) -> Result<SewerNetworkReport, CivilError> {
        code.validate()?;
        if let Some(tw) = outfall_tailwater_m
            && !tw.is_finite()
        {
            return Err(CivilError::InvalidSewerage(
                "outfall_tailwater_m must be finite".to_owned(),
            ));
        }

        let mh_index: HashMap<&str, usize> = self
            .manholes
            .iter()
            .enumerate()
            .map(|(idx, mh)| (mh.id.as_str(), idx))
            .collect();

        // Accumulate local inflows per manhole (validate directly to guard against struct literals).
        let mut local_pe = vec![0.0_f64; self.manholes.len()];
        let mut local_point_l_s = vec![0.0_f64; self.manholes.len()];
        for inflow in &self.inflows {
            if !inflow.population_equivalent.is_finite() || inflow.population_equivalent < 0.0 {
                return Err(CivilError::InvalidSewerage(format!(
                    "inflow at manhole '{}' has invalid population_equivalent",
                    inflow.manhole_id
                )));
            }
            if !inflow.point_flow_l_s.is_finite() || inflow.point_flow_l_s < 0.0 {
                return Err(CivilError::InvalidSewerage(format!(
                    "inflow at manhole '{}' has invalid point_flow_l_s",
                    inflow.manhole_id
                )));
            }
            let idx = *mh_index.get(inflow.manhole_id.as_str()).ok_or_else(|| {
                CivilError::InvalidSewerage(format!(
                    "inflow references unknown manhole '{}'",
                    inflow.manhole_id
                ))
            })?;
            local_pe[idx] += inflow.population_equivalent;
            local_point_l_s[idx] += inflow.point_flow_l_s;
        }

        let mut outgoing_count = vec![0usize; self.manholes.len()];
        for pipe in &self.pipes {
            let from_idx = *mh_index.get(pipe.from_manhole.as_str()).ok_or_else(|| {
                CivilError::InvalidSewerage(format!(
                    "pipe '{}' references unknown upstream manhole '{}'",
                    pipe.id, pipe.from_manhole
                ))
            })?;
            outgoing_count[from_idx] += 1;
        }

        let probe_pipes = build_gravity_pipes(&self.pipes, &vec![0.0; self.pipes.len()]);
        let topo_pipes = topological_pipe_order(&self.manholes, &probe_pipes)?;

        // Route cumulative PE, sewer length, and point flow upstream -> downstream.
        let mut mh_cum_pe = local_pe.clone();
        let mut mh_cum_len_m = vec![0.0_f64; self.manholes.len()];
        let mut mh_cum_point_l_s = local_point_l_s.clone();

        let mut pipe_cum_pe = vec![0.0_f64; self.pipes.len()];
        let mut pipe_cum_len_m = vec![0.0_f64; self.pipes.len()];
        let mut pipe_adwf = vec![0.0_f64; self.pipes.len()];
        let mut pipe_pff = vec![0.0_f64; self.pipes.len()];
        let mut pipe_pdwf = vec![0.0_f64; self.pipes.len()];
        let mut pipe_infil = vec![0.0_f64; self.pipes.len()];
        let mut pipe_point = vec![0.0_f64; self.pipes.len()];
        let mut pipe_pwwf = vec![0.0_f64; self.pipes.len()];

        for &pipe_idx in &topo_pipes {
            let pipe = &self.pipes[pipe_idx];
            let from_idx = *mh_index.get(pipe.from_manhole.as_str()).ok_or_else(|| {
                CivilError::InvalidSewerage(format!(
                    "unknown upstream manhole '{}'",
                    pipe.from_manhole
                ))
            })?;
            let to_idx = *mh_index.get(pipe.to_manhole.as_str()).ok_or_else(|| {
                CivilError::InvalidSewerage(format!(
                    "unknown downstream manhole '{}'",
                    pipe.to_manhole
                ))
            })?;

            let from_mh = &self.manholes[from_idx];
            let to_mh = &self.manholes[to_idx];
            let length_m = ((to_mh.x - from_mh.x).powi(2) + (to_mh.y - from_mh.y).powi(2)).sqrt();

            let share = 1.0 / (outgoing_count[from_idx].max(1) as f64);
            let pe = mh_cum_pe[from_idx] * share;
            let cum_len = mh_cum_len_m[from_idx] * share + length_m;
            let point_l_s = mh_cum_point_l_s[from_idx] * share;

            mh_cum_pe[to_idx] += pe;
            mh_cum_len_m[to_idx] += cum_len;
            mh_cum_point_l_s[to_idx] += point_l_s;

            let adwf_m3s = code.flow_config.adwf_m3s(pe);
            let peak_factor = code.flow_config.peak_formula.peak_factor(pe);
            let pdwf_m3s = adwf_m3s * peak_factor;
            let infiltration_m3s = code.flow_config.infiltration_m3s(cum_len);
            let point_flow_m3s = point_l_s / 1000.0;
            let pwwf_m3s = pdwf_m3s + infiltration_m3s + point_flow_m3s;

            pipe_cum_pe[pipe_idx] = pe;
            pipe_cum_len_m[pipe_idx] = cum_len;
            pipe_adwf[pipe_idx] = adwf_m3s;
            pipe_pff[pipe_idx] = peak_factor;
            pipe_pdwf[pipe_idx] = pdwf_m3s;
            pipe_infil[pipe_idx] = infiltration_m3s;
            pipe_point[pipe_idx] = point_flow_m3s;
            pipe_pwwf[pipe_idx] = pwwf_m3s;
        }

        // Delegate Manning normal-depth and backwater HGL/EGL hydraulics to PipeNetwork.
        let gravity_pipes = build_gravity_pipes(&self.pipes, &pipe_pwwf);
        let pipe_net = PipeNetwork::new(self.manholes.clone(), gravity_pipes)?;
        let hyd_rules = PipeCheckRule {
            min_cover_m: code.min_cover_m,
            max_cover_m: code.max_cover_m,
            min_slope: 0.0,
            max_slope: 100.0,
            min_velocity_ms: code.min_velocity_ms,
            max_velocity_ms: code.max_velocity_ms,
        };
        let hyd_report = pipe_net.analyze(&hyd_rules, outfall_tailwater_m)?;

        // Track governing HGL and outlet/incoming invert elevations per manhole.
        let mut mh_hgl = vec![f64::NEG_INFINITY; self.manholes.len()];
        let mut mh_min_outgoing_invert: Vec<Option<f64>> = vec![None; self.manholes.len()];
        for (pipe_idx, pipe) in self.pipes.iter().enumerate() {
            let from_idx = *mh_index.get(pipe.from_manhole.as_str()).ok_or_else(|| {
                CivilError::InvalidSewerage(format!(
                    "unknown upstream manhole '{}'",
                    pipe.from_manhole
                ))
            })?;
            let to_idx = *mh_index.get(pipe.to_manhole.as_str()).ok_or_else(|| {
                CivilError::InvalidSewerage(format!(
                    "unknown downstream manhole '{}'",
                    pipe.to_manhole
                ))
            })?;
            let hyd = &hyd_report.pipe_results[pipe_idx];
            mh_hgl[from_idx] = mh_hgl[from_idx].max(hyd.upstream_hgl_m);
            mh_hgl[to_idx] = mh_hgl[to_idx].max(hyd.downstream_hgl_m);
            mh_min_outgoing_invert[from_idx] = Some(
                mh_min_outgoing_invert[from_idx].map_or(pipe.upstream_invert_m, |cur| {
                    cur.min(pipe.upstream_invert_m)
                }),
            );
        }

        let mut mh_max_drop_m = vec![0.0_f64; self.manholes.len()];
        for pipe in &self.pipes {
            let to_idx = *mh_index.get(pipe.to_manhole.as_str()).ok_or_else(|| {
                CivilError::InvalidSewerage(format!(
                    "unknown downstream manhole '{}'",
                    pipe.to_manhole
                ))
            })?;
            let outlet_invert =
                mh_min_outgoing_invert[to_idx].unwrap_or(self.manholes[to_idx].invert_elevation_m);
            let drop_m = (pipe.downstream_invert_m - outlet_invert).max(0.0);
            if drop_m > mh_max_drop_m[to_idx] {
                mh_max_drop_m[to_idx] = drop_m;
            }
        }

        // Assemble pipe schedule rows and check sanitary sewerage code violations.
        let mut pipe_schedule = Vec::with_capacity(self.pipes.len());
        let mut violations = Vec::new();
        let mut outfall_pwwf_m3s = 0.0;

        for (pipe_idx, pipe) in self.pipes.iter().enumerate() {
            let hyd = &hyd_report.pipe_results[pipe_idx];
            let from_idx = *mh_index.get(pipe.from_manhole.as_str()).ok_or_else(|| {
                CivilError::InvalidSewerage(format!(
                    "unknown upstream manhole '{}'",
                    pipe.from_manhole
                ))
            })?;
            let to_idx = *mh_index.get(pipe.to_manhole.as_str()).ok_or_else(|| {
                CivilError::InvalidSewerage(format!(
                    "unknown downstream manhole '{}'",
                    pipe.to_manhole
                ))
            })?;
            let from_mh = &self.manholes[from_idx];
            let to_mh = &self.manholes[to_idx];

            let pwwf_m3s = pipe_pwwf[pipe_idx];
            if outgoing_count[to_idx] == 0 {
                outfall_pwwf_m3s += pwwf_m3s;
            }

            let depth_ratio_d_over_d = hyd.flow_depth_m / pipe.diameter_m;
            let (_area, hydraulic_radius_m) =
                circular_flow_geometry(pipe.diameter_m, hyd.flow_depth_m);
            let tractive_shear_pa = if hyd.slope > 0.0 && hyd.flow_depth_m > 0.0 {
                WATER_DENSITY_KG_M3 * GRAVITY_MS2 * hydraulic_radius_m * hyd.slope
            } else {
                0.0
            };
            let slope_one_in = if hyd.slope > 1e-12 {
                Some(1.0 / hyd.slope)
            } else {
                None
            };

            if pipe.diameter_m < code.min_public_diameter_m - 1e-9 {
                violations.push(SewerViolation {
                    pipe_id: pipe.id.clone(),
                    kind: SewerViolationKind::MinDiameter {
                        actual_m: pipe.diameter_m,
                        min_m: code.min_public_diameter_m,
                    },
                });
            }
            if hyd.slope <= 0.0 {
                violations.push(SewerViolation {
                    pipe_id: pipe.id.clone(),
                    kind: SewerViolationKind::AdverseSlope {
                        actual_slope: hyd.slope,
                    },
                });
            }
            if pwwf_m3s > 0.0 && depth_ratio_d_over_d > code.max_depth_ratio_d_over_d + 1e-9 {
                violations.push(SewerViolation {
                    pipe_id: pipe.id.clone(),
                    kind: SewerViolationKind::MaxDepthRatio {
                        actual_ratio: depth_ratio_d_over_d,
                        max_ratio: code.max_depth_ratio_d_over_d,
                    },
                });
            }
            if pwwf_m3s > 0.0 && hyd.velocity_ms < code.min_velocity_ms - 1e-9 {
                violations.push(SewerViolation {
                    pipe_id: pipe.id.clone(),
                    kind: SewerViolationKind::MinVelocity {
                        actual_ms: hyd.velocity_ms,
                        min_ms: code.min_velocity_ms,
                    },
                });
            }
            if hyd.velocity_ms > code.max_velocity_ms + 1e-9 {
                violations.push(SewerViolation {
                    pipe_id: pipe.id.clone(),
                    kind: SewerViolationKind::MaxVelocity {
                        actual_ms: hyd.velocity_ms,
                        max_ms: code.max_velocity_ms,
                    },
                });
            }
            if pwwf_m3s > 0.0 && tractive_shear_pa < code.min_tractive_shear_pa - 1e-9 {
                violations.push(SewerViolation {
                    pipe_id: pipe.id.clone(),
                    kind: SewerViolationKind::MinTractiveShear {
                        actual_pa: tractive_shear_pa,
                        min_pa: code.min_tractive_shear_pa,
                    },
                });
            }
            if hyd.min_cover_m < code.min_cover_m - 1e-9 {
                violations.push(SewerViolation {
                    pipe_id: pipe.id.clone(),
                    kind: SewerViolationKind::MinCover {
                        actual_m: hyd.min_cover_m,
                        min_m: code.min_cover_m,
                    },
                });
            }
            if hyd.max_cover_m > code.max_cover_m + 1e-9 {
                violations.push(SewerViolation {
                    pipe_id: pipe.id.clone(),
                    kind: SewerViolationKind::MaxCover {
                        actual_m: hyd.max_cover_m,
                        max_m: code.max_cover_m,
                    },
                });
            }
            if hyd.length_m > code.max_manhole_spacing_m + 1e-9 {
                violations.push(SewerViolation {
                    pipe_id: pipe.id.clone(),
                    kind: SewerViolationKind::MaxManholeSpacing {
                        actual_m: hyd.length_m,
                        max_m: code.max_manhole_spacing_m,
                    },
                });
            }
            if pwwf_m3s > hyd.full_capacity_m3s + 1e-12 {
                violations.push(SewerViolation {
                    pipe_id: pipe.id.clone(),
                    kind: SewerViolationKind::CapacityExceeded {
                        pwwf_m3s,
                        full_capacity_m3s: hyd.full_capacity_m3s,
                    },
                });
            }
            if hyd.upstream_hgl_m > from_mh.rim_elevation_m + 1e-9 {
                violations.push(SewerViolation {
                    pipe_id: pipe.id.clone(),
                    kind: SewerViolationKind::Surcharged {
                        hgl_m: hyd.upstream_hgl_m,
                        rim_elevation_m: from_mh.rim_elevation_m,
                    },
                });
            }
            if hyd.downstream_hgl_m > to_mh.rim_elevation_m + 1e-9 {
                violations.push(SewerViolation {
                    pipe_id: pipe.id.clone(),
                    kind: SewerViolationKind::Surcharged {
                        hgl_m: hyd.downstream_hgl_m,
                        rim_elevation_m: to_mh.rim_elevation_m,
                    },
                });
            }

            pipe_schedule.push(SewerPipeScheduleRow {
                pipe_id: pipe.id.clone(),
                from_manhole: pipe.from_manhole.clone(),
                to_manhole: pipe.to_manhole.clone(),
                material: pipe.material.clone(),
                diameter_m: pipe.diameter_m,
                length_m: hyd.length_m,
                upstream_invert_m: pipe.upstream_invert_m,
                downstream_invert_m: pipe.downstream_invert_m,
                slope: hyd.slope,
                slope_one_in,
                cumulative_pe: pipe_cum_pe[pipe_idx],
                cumulative_length_m: pipe_cum_len_m[pipe_idx],
                adwf_m3s: pipe_adwf[pipe_idx],
                peak_factor: pipe_pff[pipe_idx],
                pdwf_m3s: pipe_pdwf[pipe_idx],
                infiltration_m3s: pipe_infil[pipe_idx],
                point_flow_m3s: pipe_point[pipe_idx],
                pwwf_m3s,
                full_capacity_m3s: hyd.full_capacity_m3s,
                full_velocity_ms: hyd.full_velocity_ms,
                flow_depth_m: hyd.flow_depth_m,
                depth_ratio_d_over_d,
                velocity_ms: hyd.velocity_ms,
                hydraulic_radius_m,
                tractive_shear_pa,
                upstream_cover_m: hyd.upstream_cover_m,
                downstream_cover_m: hyd.downstream_cover_m,
                upstream_hgl_m: hyd.upstream_hgl_m,
                downstream_hgl_m: hyd.downstream_hgl_m,
                upstream_egl_m: hyd.upstream_egl_m,
                downstream_egl_m: hyd.downstream_egl_m,
            });
        }

        // Include any direct local inflows assigned to terminal outfall manholes so
        // `total_pe` and `outfall_pwwf_m3s` reconcile cleanly.
        for idx in 0..self.manholes.len() {
            if outgoing_count[idx] == 0 && (local_pe[idx] > 0.0 || local_point_l_s[idx] > 0.0) {
                let local_adwf_m3s = code.flow_config.adwf_m3s(local_pe[idx]);
                let local_pff = code.flow_config.peak_formula.peak_factor(mh_cum_pe[idx]);
                outfall_pwwf_m3s += local_adwf_m3s * local_pff + local_point_l_s[idx] / 1000.0;
            }
        }

        // Assemble manhole schedule rows and backdrop manhole list.
        let mut manhole_schedule = Vec::with_capacity(self.manholes.len());
        let mut backdrop_manholes = Vec::new();
        for (idx, mh) in self.manholes.iter().enumerate() {
            let max_drop = mh_max_drop_m[idx];
            let requires_backdrop = max_drop >= code.backdrop_drop_threshold_m - 1e-9;
            if requires_backdrop {
                backdrop_manholes.push(mh.id.clone());
            }
            let hgl_m = if mh_hgl[idx].is_finite() {
                mh_hgl[idx]
            } else {
                outfall_tailwater_m
                    .unwrap_or(mh.invert_elevation_m)
                    .max(mh.invert_elevation_m)
            };
            manhole_schedule.push(ManholeScheduleRow {
                manhole_id: mh.id.clone(),
                x: mh.x,
                y: mh.y,
                rim_elevation_m: mh.rim_elevation_m,
                invert_elevation_m: mh.invert_elevation_m,
                depth_m: mh.rim_elevation_m - mh.invert_elevation_m,
                diameter_m: mh.diameter_m,
                local_pe: local_pe[idx],
                cumulative_pe: mh_cum_pe[idx],
                local_point_flow_l_s: local_point_l_s[idx],
                hgl_m,
                max_incoming_drop_m: max_drop,
                requires_backdrop,
            });
        }

        let total_pe: f64 = local_pe.iter().sum();
        let passes_all_checks = violations.is_empty();

        Ok(SewerNetworkReport {
            code_name: code.name.clone(),
            manhole_schedule,
            pipe_schedule,
            violations,
            backdrop_manholes,
            total_length_m: hyd_report.total_length_m,
            total_pe,
            outfall_pwwf_m3s,
            passes_all_checks,
        })
    }
}

fn build_gravity_pipes(pipes: &[SewerPipe], flows_m3s: &[f64]) -> Vec<GravityPipe> {
    pipes
        .iter()
        .zip(flows_m3s.iter())
        .map(|(p, &flow)| GravityPipe {
            id: p.id.clone(),
            from_manhole: p.from_manhole.clone(),
            to_manhole: p.to_manhole.clone(),
            diameter_m: p.diameter_m,
            manning_n: p.material.manning_n(),
            upstream_invert_m: p.upstream_invert_m,
            downstream_invert_m: p.downstream_invert_m,
            design_flow_m3s: flow,
        })
        .collect()
}

/// Input specification for a sewage pumping station and pressure rising main.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PumpingStationSpec {
    /// Total station duty pumped discharge `Q_pump` (`m3/s`, strictly positive).
    pub pump_flow_m3s: f64,
    /// Maximum allowable pump starts per hour (`starts/hr`, strictly positive, e.g. `6.0` to `12.0`).
    pub max_starts_per_hour: f64,
    /// Static lift from wet-well low-water level to discharge invert/crown (`m`, non-negative).
    pub static_lift_m: f64,
    /// Pressure rising main length (`m`, strictly positive).
    pub rising_main_length_m: f64,
    /// Pressure rising main internal diameter (`m`, strictly positive).
    pub rising_main_diameter_m: f64,
    /// Rising main pipe material supplying Hazen-Williams roughness `C`.
    pub rising_main_material: SewerPipeMaterial,
    /// Total minor/fitting headloss coefficient `sum(K)` (bends, check/gate valves, exit loss; non-negative).
    pub minor_loss_k_total: f64,
    /// Pump hydraulic efficiency in `(0.0, 1.0]` (e.g. `0.70`).
    pub pump_efficiency: f64,
    /// Electric motor efficiency in `(0.0, 1.0]` (e.g. `0.90`).
    pub motor_efficiency: f64,
    /// Number of duty pumps operating concurrently (strictly positive).
    pub duty_pumps: u32,
    /// Number of standby pumps installed for redundancy.
    pub standby_pumps: u32,
    /// Minimum allowable rising-main velocity (`m/s`, typically `0.8` to prevent solids settling / septicity).
    pub min_velocity_ms: f64,
    /// Maximum allowable rising-main velocity (`m/s`, typically `2.5` to limit hydraulic surge).
    pub max_velocity_ms: f64,
}

/// Hydraulic violation detected in a [`PumpingStationReport`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PumpingStationViolation {
    /// Rising main velocity falls below `min_velocity_ms` (solids deposition and septicity risk).
    LowVelocity {
        /// Computed rising-main velocity (`m/s`).
        actual_ms: f64,
        /// Minimum allowable velocity (`m/s`).
        min_ms: f64,
    },
    /// Rising main velocity exceeds `max_velocity_ms` (excessive friction and water-hammer surge risk).
    HighVelocity {
        /// Computed rising-main velocity (`m/s`).
        actual_ms: f64,
        /// Maximum allowable velocity (`m/s`).
        max_ms: f64,
    },
}

/// Sizing and hydraulic performance report for a sewage pumping station and rising main.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PumpingStationReport {
    /// Minimum pump cycle period `T_cycle_min = 3600 / max_starts_per_hour` (`s`).
    pub min_cycle_time_s: f64,
    /// Required wet-well active working volume per single-pump lead/lag cycle band
    /// `V = (Q_pump / duty_pumps) * T_cycle_min / 4` (`m3`).
    pub wet_well_working_volume_m3: f64,
    /// Rising main internal cross-sectional area (`m2`).
    pub rising_main_area_m2: f64,
    /// Rising main flow velocity (`m/s`).
    pub rising_main_velocity_ms: f64,
    /// Hazen-Williams roughness coefficient `C` used for friction headloss.
    pub hazen_williams_c: f64,
    /// Hazen-Williams friction headloss along the rising main (`m`).
    pub friction_headloss_m: f64,
    /// Local / minor fitting headloss `sum(K) * v^2 / (2g)` (`m`).
    pub minor_headloss_m: f64,
    /// Total Dynamic Head `TDH = static_lift + friction_headloss + minor_headloss` (`m`).
    pub total_dynamic_head_m: f64,
    /// Total water hydraulic power `rho * g * Q * TDH / 1000` (`kW`).
    pub hydraulic_power_kw: f64,
    /// Total pump shaft power `hydraulic_power_kw / pump_efficiency` (`kW`).
    pub pump_shaft_power_kw: f64,
    /// Total duty motor electrical input (wire-to-water) power `pump_shaft_power_kw / motor_efficiency` (`kW`).
    pub motor_input_power_kw: f64,
    /// Mechanical shaft / brake power per duty pump `pump_shaft_power_kw / duty_pumps` (`kW`).
    pub per_pump_brake_power_kw: f64,
    /// Electrical wire-to-water input power per duty pump `motor_input_power_kw / duty_pumps` (`kW`).
    pub per_pump_input_power_kw: f64,
    /// Total installed electrical motor input power across `duty_pumps + standby_pumps` (`kW`).
    pub total_installed_power_kw: f64,
    /// Velocity and hydraulic violations detected for the rising main.
    pub violations: Vec<PumpingStationViolation>,
    /// `true` when `violations` is empty.
    pub passes_all_checks: bool,
}

/// Analyzes a sewage pumping station wet well, Hazen-Williams rising main headloss,
/// Total Dynamic Head (`TDH`), hydraulic/motor power (`kW`), and velocity bounds.
pub fn analyze_pumping_station(
    spec: &PumpingStationSpec,
) -> Result<PumpingStationReport, CivilError> {
    spec.rising_main_material.validate()?;
    if !spec.pump_flow_m3s.is_finite() || spec.pump_flow_m3s <= 0.0 {
        return Err(CivilError::InvalidSewerage(
            "pump_flow_m3s must be finite and strictly positive".to_owned(),
        ));
    }
    if !spec.max_starts_per_hour.is_finite() || spec.max_starts_per_hour <= 0.0 {
        return Err(CivilError::InvalidSewerage(
            "max_starts_per_hour must be finite and strictly positive".to_owned(),
        ));
    }
    if !spec.static_lift_m.is_finite() || spec.static_lift_m < 0.0 {
        return Err(CivilError::InvalidSewerage(
            "static_lift_m must be finite and non-negative".to_owned(),
        ));
    }
    if !spec.rising_main_length_m.is_finite() || spec.rising_main_length_m <= 0.0 {
        return Err(CivilError::InvalidSewerage(
            "rising_main_length_m must be finite and strictly positive".to_owned(),
        ));
    }
    if !spec.rising_main_diameter_m.is_finite() || spec.rising_main_diameter_m <= 0.0 {
        return Err(CivilError::InvalidSewerage(
            "rising_main_diameter_m must be finite and strictly positive".to_owned(),
        ));
    }
    if !spec.minor_loss_k_total.is_finite() || spec.minor_loss_k_total < 0.0 {
        return Err(CivilError::InvalidSewerage(
            "minor_loss_k_total must be finite and non-negative".to_owned(),
        ));
    }
    if !spec.pump_efficiency.is_finite()
        || spec.pump_efficiency <= 0.0
        || spec.pump_efficiency > 1.0
    {
        return Err(CivilError::InvalidSewerage(
            "pump_efficiency must be in (0.0, 1.0]".to_owned(),
        ));
    }
    if !spec.motor_efficiency.is_finite()
        || spec.motor_efficiency <= 0.0
        || spec.motor_efficiency > 1.0
    {
        return Err(CivilError::InvalidSewerage(
            "motor_efficiency must be in (0.0, 1.0]".to_owned(),
        ));
    }
    if spec.duty_pumps == 0 {
        return Err(CivilError::InvalidSewerage(
            "duty_pumps must be at least 1".to_owned(),
        ));
    }
    if !spec.min_velocity_ms.is_finite()
        || !spec.max_velocity_ms.is_finite()
        || spec.min_velocity_ms < 0.0
        || spec.max_velocity_ms < spec.min_velocity_ms
    {
        return Err(CivilError::InvalidSewerage(
            "rising main velocity bounds must be finite with 0 <= min_velocity_ms <= max_velocity_ms"
                .to_owned(),
        ));
    }

    let min_cycle_time_s = 3600.0 / spec.max_starts_per_hour;
    let single_pump_flow_m3s = spec.pump_flow_m3s / f64::from(spec.duty_pumps);
    let wet_well_working_volume_m3 = single_pump_flow_m3s * min_cycle_time_s / 4.0;

    let rising_main_area_m2 = 0.25 * PI * spec.rising_main_diameter_m * spec.rising_main_diameter_m;
    let rising_main_velocity_ms = spec.pump_flow_m3s / rising_main_area_m2;

    let hazen_williams_c = spec.rising_main_material.hazen_williams_c();
    let friction_headloss_m =
        HAZEN_WILLIAMS_SI_CONST * spec.rising_main_length_m * spec.pump_flow_m3s.powf(1.852)
            / (hazen_williams_c.powf(1.852) * spec.rising_main_diameter_m.powf(4.8704));

    let minor_headloss_m =
        spec.minor_loss_k_total * rising_main_velocity_ms * rising_main_velocity_ms
            / (2.0 * GRAVITY_MS2);
    let total_dynamic_head_m = spec.static_lift_m + friction_headloss_m + minor_headloss_m;

    let hydraulic_power_kw =
        (WATER_DENSITY_KG_M3 * GRAVITY_MS2 * spec.pump_flow_m3s * total_dynamic_head_m) / 1000.0;
    let pump_shaft_power_kw = hydraulic_power_kw / spec.pump_efficiency;
    let motor_input_power_kw = pump_shaft_power_kw / spec.motor_efficiency;
    let per_pump_brake_power_kw = pump_shaft_power_kw / f64::from(spec.duty_pumps);
    let per_pump_input_power_kw = motor_input_power_kw / f64::from(spec.duty_pumps);
    let total_installed_power_kw =
        per_pump_input_power_kw * f64::from(spec.duty_pumps.saturating_add(spec.standby_pumps));

    let mut violations = Vec::new();
    if rising_main_velocity_ms < spec.min_velocity_ms - 1e-9 {
        violations.push(PumpingStationViolation::LowVelocity {
            actual_ms: rising_main_velocity_ms,
            min_ms: spec.min_velocity_ms,
        });
    }
    if rising_main_velocity_ms > spec.max_velocity_ms + 1e-9 {
        violations.push(PumpingStationViolation::HighVelocity {
            actual_ms: rising_main_velocity_ms,
            max_ms: spec.max_velocity_ms,
        });
    }
    let passes_all_checks = violations.is_empty();

    Ok(PumpingStationReport {
        min_cycle_time_s,
        wet_well_working_volume_m3,
        rising_main_area_m2,
        rising_main_velocity_ms,
        hazen_williams_c,
        friction_headloss_m,
        minor_headloss_m,
        total_dynamic_head_m,
        hydraulic_power_kw,
        pump_shaft_power_kw,
        motor_input_power_kw,
        per_pump_brake_power_kw,
        per_pump_input_power_kw,
        total_installed_power_kw,
        violations,
        passes_all_checks,
    })
}

#[cfg(test)]
mod tests {
    use std::f64::consts::PI;

    use super::{
        GRAVITY_MS2, HAZEN_WILLIAMS_SI_CONST, ManholeInflow, PeakFlowFormula, PumpingStationSpec,
        PumpingStationViolation, SewerDesignCode, SewerFlowConfig, SewerNetwork, SewerPipe,
        SewerPipeMaterial, SewerViolationKind, WATER_DENSITY_KG_M3, analyze_pumping_station,
    };
    use crate::error::CivilError;
    use crate::pipe_network::Manhole;

    #[test]
    fn peak_flow_formulas_match_analytical_values() -> Result<(), CivilError> {
        let harmon = PeakFlowFormula::Harmon {
            min_pff: 1.5,
            max_pff: 4.0,
        };
        harmon.validate()?;
        // P = 9,000 => P_thousands = 9.0 => 1 + 14 / (4 + 3) = 3.0
        assert!((harmon.peak_factor(9_000.0) - 3.0).abs() < 1e-12);
        // Very small PE clamps at max_pff = 4.0
        assert!((harmon.peak_factor(10.0) - 4.0).abs() < 1e-12);
        // Very large PE clamps at min_pff = 1.5
        assert!((harmon.peak_factor(10_000_000.0) - 1.5).abs() < 1e-12);

        let babbitt = PeakFlowFormula::Babbitt {
            min_pff: 1.5,
            max_pff: 5.0,
        };
        babbitt.validate()?;
        // P = 32,000 => P_thousands = 32.0 => 32^0.2 = 2.0 => 5 / 2 = 2.5
        assert!((babbitt.peak_factor(32_000.0) - 2.5).abs() < 1e-12);
        // Zero PE clamps to max_pff
        assert!((babbitt.peak_factor(0.0) - 5.0).abs() < 1e-12);

        let power_law = PeakFlowFormula::PowerLaw {
            coeff: 4.7,
            exponent: -0.11,
            min_pff: 1.0,
            max_pff: 4.7,
        };
        power_law.validate()?;
        // P = 10,000 => P_thousands = 10 => 4.7 * 10^-0.11
        let expected_msig = 4.7 * 10.0_f64.powf(-0.11);
        assert!((power_law.peak_factor(10_000.0) - expected_msig).abs() < 1e-12);
        // P = 1,000 => P_thousands = 1 => 4.7
        assert!((power_law.peak_factor(1_000.0) - 4.7).abs() < 1e-12);

        let fixed = PeakFlowFormula::FixedFactor(6.0);
        fixed.validate()?;
        assert!((fixed.peak_factor(500.0) - 6.0).abs() < 1e-12);
        assert!((fixed.peak_factor(50_000.0) - 6.0).abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn branching_gravity_sewer_routes_pe_hydraulics_shear_and_backdrops_across_codes()
    -> Result<(), CivilError> {
        // Branching network:
        //   MH-1 (PE=600) --S-1 (50m)--> MH-3 (PE=400) --S-3 (60m)--> OUT
        //   MH-2 (PE=500) --S-2 (50m)--> MH-3 (arrives 0.80m above MH-3 outlet -> backdrop!)
        let manholes = vec![
            Manhole {
                id: "MH-1".to_owned(),
                x: 0.0,
                y: 0.0,
                rim_elevation_m: 15.0,
                invert_elevation_m: 12.50,
                diameter_m: 1.2,
            },
            Manhole {
                id: "MH-2".to_owned(),
                x: 50.0,
                y: 50.0,
                rim_elevation_m: 15.8,
                invert_elevation_m: 13.30,
                diameter_m: 1.2,
            },
            Manhole {
                id: "MH-3".to_owned(),
                x: 50.0,
                y: 0.0,
                rim_elevation_m: 14.6,
                invert_elevation_m: 12.00,
                diameter_m: 1.2,
            },
            Manhole {
                id: "OUT".to_owned(),
                x: 110.0,
                y: 0.0,
                rim_elevation_m: 14.0,
                invert_elevation_m: 11.40,
                diameter_m: 1.5,
            },
        ];

        let pipes = vec![
            SewerPipe {
                id: "S-1".to_owned(),
                from_manhole: "MH-1".to_owned(),
                to_manhole: "MH-3".to_owned(),
                diameter_m: 0.225,
                material: SewerPipeMaterial::Vcp,
                upstream_invert_m: 12.50,
                downstream_invert_m: 12.00, // slope = 1% (1:100)
            },
            SewerPipe {
                id: "S-2".to_owned(),
                from_manhole: "MH-2".to_owned(),
                to_manhole: "MH-3".to_owned(),
                diameter_m: 0.225,
                material: SewerPipeMaterial::Upvc,
                upstream_invert_m: 13.30,
                downstream_invert_m: 12.80, // arrives 0.80 m above MH-3 invert 12.00 -> backdrop
            },
            SewerPipe {
                id: "S-3".to_owned(),
                from_manhole: "MH-3".to_owned(),
                to_manhole: "OUT".to_owned(),
                diameter_m: 0.300,
                material: SewerPipeMaterial::Vcp,
                upstream_invert_m: 12.00,
                downstream_invert_m: 11.40, // slope = 1% (1:100)
            },
        ];

        let inflows = vec![
            ManholeInflow {
                manhole_id: "MH-1".to_owned(),
                population_equivalent: 600.0,
                point_flow_l_s: 0.0,
            },
            ManholeInflow {
                manhole_id: "MH-2".to_owned(),
                population_equivalent: 500.0,
                point_flow_l_s: 0.0,
            },
            ManholeInflow {
                manhole_id: "MH-3".to_owned(),
                population_equivalent: 400.0,
                point_flow_l_s: 2.0,
            },
        ];

        let net = SewerNetwork::new(manholes, pipes, inflows)?;

        for code in [
            SewerDesignCode::en_752(),
            SewerDesignCode::ten_states_us(),
            SewerDesignCode::msig_vol3(),
        ] {
            let report = net.analyze(&code, None)?;
            assert!(
                report.passes_all_checks,
                "expected clean pass for {}, got violations: {:?}",
                code.name, report.violations
            );
            assert_eq!(report.pipe_schedule.len(), 3);
            assert_eq!(report.manhole_schedule.len(), 4);
            assert!((report.total_pe - 1500.0).abs() < 1e-9);
            assert!((report.total_length_m - 160.0).abs() < 1e-9);

            // Verify cumulative PE routing down the branching DAG.
            let s1 = &report.pipe_schedule[0];
            let s2 = &report.pipe_schedule[1];
            let s3 = &report.pipe_schedule[2];
            assert!((s1.cumulative_pe - 600.0).abs() < 1e-9);
            assert!((s2.cumulative_pe - 500.0).abs() < 1e-9);
            assert!((s3.cumulative_pe - 1500.0).abs() < 1e-9);
            assert!((s3.cumulative_length_m - 160.0).abs() < 1e-9);
            assert!((s3.point_flow_m3s - 0.002).abs() < 1e-12);
            assert!((report.outfall_pwwf_m3s - s3.pwwf_m3s).abs() < 1e-12);

            // Verify analytical tractive shear stress tau = rho * g * R * S.
            let expected_tau = WATER_DENSITY_KG_M3 * GRAVITY_MS2 * s3.hydraulic_radius_m * s3.slope;
            assert!((s3.tractive_shear_pa - expected_tau).abs() < 1e-9);
            assert!(s3.tractive_shear_pa >= code.min_tractive_shear_pa);
            assert!(s3.depth_ratio_d_over_d > 0.0);
            assert!(s3.depth_ratio_d_over_d <= code.max_depth_ratio_d_over_d);
            assert!(s3.velocity_ms >= code.min_velocity_ms);
            assert_eq!(s3.slope_one_in.map(f64::round), Some(100.0));

            // Verify backdrop manhole detection at MH-3 (drop = 0.80 m >= 0.60 / 0.61 m).
            assert_eq!(report.backdrop_manholes, vec!["MH-3".to_owned()]);
            let mh3 = &report.manhole_schedule[2];
            assert!(mh3.requires_backdrop);
            assert!((mh3.max_incoming_drop_m - 0.80).abs() < 1e-9);
        }
        Ok(())
    }

    #[test]
    fn gravity_sewer_detects_spacing_diameter_shear_velocity_and_depth_violations()
    -> Result<(), CivilError> {
        // 110 m span (> 90 m EN 752 & > 100 m MSIG, < 120 m Ten States),
        // flat slope (0.05%) with 150 mm diameter (< 225 mm MSIG).
        let manholes = vec![
            Manhole {
                id: "MH-A".to_owned(),
                x: 0.0,
                y: 0.0,
                rim_elevation_m: 12.0,
                invert_elevation_m: 10.0,
                diameter_m: 1.2,
            },
            Manhole {
                id: "MH-B".to_owned(),
                x: 110.0,
                y: 0.0,
                rim_elevation_m: 12.0,
                invert_elevation_m: 9.945, // slope = 0.0005 (1:2000)
                diameter_m: 1.2,
            },
        ];
        let pipes = vec![SewerPipe {
            id: "S-FLAT".to_owned(),
            from_manhole: "MH-A".to_owned(),
            to_manhole: "MH-B".to_owned(),
            diameter_m: 0.150,
            material: SewerPipeMaterial::Vcp,
            upstream_invert_m: 10.0,
            downstream_invert_m: 9.945,
        }];
        let inflows = vec![ManholeInflow {
            manhole_id: "MH-A".to_owned(),
            population_equivalent: 800.0,
            point_flow_l_s: 0.0,
        }];

        let net = SewerNetwork::new(manholes, pipes, inflows)?;

        let msig_report = net.analyze(&SewerDesignCode::msig_vol3(), None)?;
        assert!(!msig_report.passes_all_checks);
        assert!(
            msig_report
                .violations
                .iter()
                .any(|v| matches!(v.kind, SewerViolationKind::MinDiameter { .. }))
        );
        assert!(
            msig_report
                .violations
                .iter()
                .any(|v| matches!(v.kind, SewerViolationKind::MaxManholeSpacing { .. }))
        );
        assert!(
            msig_report
                .violations
                .iter()
                .any(|v| matches!(v.kind, SewerViolationKind::MinTractiveShear { .. }))
        );
        assert!(
            msig_report
                .violations
                .iter()
                .any(|v| matches!(v.kind, SewerViolationKind::MinVelocity { .. }))
        );
        assert!(
            msig_report
                .violations
                .iter()
                .any(|v| matches!(v.kind, SewerViolationKind::MaxDepthRatio { .. }))
        );

        // Ten States allows 120 m spacing, so 110 m must NOT trigger MaxManholeSpacing.
        let us_report = net.analyze(&SewerDesignCode::ten_states_us(), None)?;
        assert!(
            !us_report
                .violations
                .iter()
                .any(|v| matches!(v.kind, SewerViolationKind::MaxManholeSpacing { .. }))
        );
        Ok(())
    }

    #[test]
    fn custom_design_code_builder_applies_jurisdiction_overrides() -> Result<(), CivilError> {
        let custom = SewerDesignCode::custom(
            "Custom Regional Code",
            SewerFlowConfig {
                per_capita_l_per_day: 250.0,
                peak_formula: PeakFlowFormula::Babbitt {
                    min_pff: 1.5,
                    max_pff: 4.5,
                },
                infiltration_l_per_s_per_km: 0.1,
            },
        )
        .with_max_depth_ratio(0.80)
        .with_velocity_bounds(0.65, 3.5)
        .with_min_tractive_shear(1.5)
        .with_min_public_diameter(0.180)
        .with_cover_bounds(1.0, 5.0)
        .with_max_manhole_spacing(85.0)
        .with_backdrop_drop_threshold(0.50);

        custom.validate()?;
        assert_eq!(custom.name, "Custom Regional Code");
        assert!((custom.max_manhole_spacing_m - 85.0).abs() < 1e-12);
        assert!((custom.backdrop_drop_threshold_m - 0.50).abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn pumping_station_matches_analytical_hazen_williams_wet_well_and_power()
    -> Result<(), CivilError> {
        let spec = PumpingStationSpec {
            pump_flow_m3s: 0.040,     // 40 L/s
            max_starts_per_hour: 6.0, // T_cycle_min = 600 s => V = 0.04 * 600 / 4 = 6.0 m3
            static_lift_m: 12.0,
            rising_main_length_m: 500.0,
            rising_main_diameter_m: 0.200,
            rising_main_material: SewerPipeMaterial::DuctileIron, // C = 130
            minor_loss_k_total: 4.5,
            pump_efficiency: 0.72,
            motor_efficiency: 0.92,
            duty_pumps: 1,
            standby_pumps: 1,
            min_velocity_ms: 0.8,
            max_velocity_ms: 2.5,
        };

        let report = analyze_pumping_station(&spec)?;
        assert!(
            report.passes_all_checks,
            "unexpected violations: {:?}",
            report.violations
        );

        let expected_area = 0.25 * PI * 0.200 * 0.200;
        let expected_v = 0.040 / expected_area;
        let expected_hf = HAZEN_WILLIAMS_SI_CONST * 500.0 * 0.040_f64.powf(1.852)
            / (130.0_f64.powf(1.852) * 0.200_f64.powf(4.8704));
        let expected_hm = 4.5 * expected_v * expected_v / (2.0 * GRAVITY_MS2);
        let expected_tdh = 12.0 + expected_hf + expected_hm;
        let expected_hyd_kw = WATER_DENSITY_KG_M3 * GRAVITY_MS2 * 0.040 * expected_tdh / 1000.0;
        let expected_shaft_kw = expected_hyd_kw / 0.72;
        let expected_motor_kw = expected_shaft_kw / 0.92;

        assert!((report.min_cycle_time_s - 600.0).abs() < 1e-12);
        assert!((report.wet_well_working_volume_m3 - 6.0).abs() < 1e-12);
        assert!((report.rising_main_velocity_ms - expected_v).abs() < 1e-12);
        assert!((report.friction_headloss_m - expected_hf).abs() < 1e-12);
        assert!((report.minor_headloss_m - expected_hm).abs() < 1e-12);
        assert!((report.total_dynamic_head_m - expected_tdh).abs() < 1e-12);
        assert!((report.hydraulic_power_kw - expected_hyd_kw).abs() < 1e-12);
        assert!((report.pump_shaft_power_kw - expected_shaft_kw).abs() < 1e-12);
        assert!((report.motor_input_power_kw - expected_motor_kw).abs() < 1e-12);
        assert!((report.per_pump_brake_power_kw - expected_shaft_kw).abs() < 1e-12);
        assert!((report.per_pump_input_power_kw - expected_motor_kw).abs() < 1e-12);
        assert!((report.total_installed_power_kw - 2.0 * expected_motor_kw).abs() < 1e-12);

        // Multi-duty-pump station (2 duty + 1 standby): working volume uses single-pump flow,
        // per-pump brake power uses shaft kW / 2, per-pump input power uses motor kW / 2.
        let multi_spec = PumpingStationSpec {
            duty_pumps: 2,
            standby_pumps: 1,
            ..spec
        };
        let multi_report = analyze_pumping_station(&multi_spec)?;
        assert!((multi_report.wet_well_working_volume_m3 - 3.0).abs() < 1e-12);
        assert!((multi_report.per_pump_brake_power_kw - expected_shaft_kw / 2.0).abs() < 1e-12);
        assert!((multi_report.per_pump_input_power_kw - expected_motor_kw / 2.0).abs() < 1e-12);
        assert!((multi_report.total_installed_power_kw - 1.5 * expected_motor_kw).abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn pumping_station_flags_low_velocity_septicity_and_high_velocity_surge()
    -> Result<(), CivilError> {
        let low_v_spec = PumpingStationSpec {
            pump_flow_m3s: 0.015,
            max_starts_per_hour: 10.0,
            static_lift_m: 8.0,
            rising_main_length_m: 300.0,
            rising_main_diameter_m: 0.250, // v ~ 0.305 m/s < 0.8 m/s
            rising_main_material: SewerPipeMaterial::Hdpe,
            minor_loss_k_total: 3.0,
            pump_efficiency: 0.70,
            motor_efficiency: 0.90,
            duty_pumps: 1,
            standby_pumps: 1,
            min_velocity_ms: 0.8,
            max_velocity_ms: 2.5,
        };
        let low_report = analyze_pumping_station(&low_v_spec)?;
        assert!(!low_report.passes_all_checks);
        assert!(
            low_report
                .violations
                .iter()
                .any(|v| matches!(v, PumpingStationViolation::LowVelocity { .. }))
        );

        let high_v_spec = PumpingStationSpec {
            pump_flow_m3s: 0.060,
            rising_main_diameter_m: 0.150, // v ~ 3.395 m/s > 2.5 m/s
            ..low_v_spec
        };
        let high_report = analyze_pumping_station(&high_v_spec)?;
        assert!(!high_report.passes_all_checks);
        assert!(
            high_report
                .violations
                .iter()
                .any(|v| matches!(v, PumpingStationViolation::HighVelocity { .. }))
        );
        Ok(())
    }

    #[test]
    fn sumped_manhole_floor_does_not_falsely_trigger_backdrop() -> Result<(), CivilError> {
        // MH-2 has a 1.0 m deep sump (floor invert 11.00 m), while its outgoing pipe invert
        // is 12.00 m and the incoming pipe arrives at 12.10 m (actual drop = 0.10 m < 0.60 m).
        let manholes = vec![
            Manhole {
                id: "MH-1".to_owned(),
                x: 0.0,
                y: 0.0,
                rim_elevation_m: 15.0,
                invert_elevation_m: 12.60,
                diameter_m: 1.2,
            },
            Manhole {
                id: "MH-2".to_owned(),
                x: 50.0,
                y: 0.0,
                rim_elevation_m: 14.5,
                invert_elevation_m: 11.00, // sumped floor 1.0 m below outgoing pipe invert
                diameter_m: 1.2,
            },
            Manhole {
                id: "OUT".to_owned(),
                x: 100.0,
                y: 0.0,
                rim_elevation_m: 14.0,
                invert_elevation_m: 11.50,
                diameter_m: 1.2,
            },
        ];
        let pipes = vec![
            SewerPipe {
                id: "S-1".to_owned(),
                from_manhole: "MH-1".to_owned(),
                to_manhole: "MH-2".to_owned(),
                diameter_m: 0.225,
                material: SewerPipeMaterial::Vcp,
                upstream_invert_m: 12.60,
                downstream_invert_m: 12.10, // 0.10 m above outgoing invert 12.00
            },
            SewerPipe {
                id: "S-2".to_owned(),
                from_manhole: "MH-2".to_owned(),
                to_manhole: "OUT".to_owned(),
                diameter_m: 0.225,
                material: SewerPipeMaterial::Vcp,
                upstream_invert_m: 12.00,
                downstream_invert_m: 11.50,
            },
        ];
        let inflows = vec![ManholeInflow {
            manhole_id: "MH-1".to_owned(),
            population_equivalent: 500.0,
            point_flow_l_s: 0.0,
        }];

        let net = SewerNetwork::new(manholes, pipes, inflows)?;
        let report = net.analyze(&SewerDesignCode::en_752(), None)?;
        assert!(report.backdrop_manholes.is_empty());
        let mh2 = &report.manhole_schedule[1];
        assert!(!mh2.requires_backdrop);
        assert!((mh2.max_incoming_drop_m - 0.10).abs() < 1e-9);
        Ok(())
    }

    #[test]
    fn analyze_rejects_invalid_inflows_from_direct_struct_construction() {
        let base_manholes = vec![
            Manhole {
                id: "MH-1".to_owned(),
                x: 0.0,
                y: 0.0,
                rim_elevation_m: 15.0,
                invert_elevation_m: 12.5,
                diameter_m: 1.2,
            },
            Manhole {
                id: "OUT".to_owned(),
                x: 50.0,
                y: 0.0,
                rim_elevation_m: 14.5,
                invert_elevation_m: 12.0,
                diameter_m: 1.2,
            },
        ];
        let base_pipes = vec![SewerPipe {
            id: "S-1".to_owned(),
            from_manhole: "MH-1".to_owned(),
            to_manhole: "OUT".to_owned(),
            diameter_m: 0.225,
            material: SewerPipeMaterial::Vcp,
            upstream_invert_m: 12.5,
            downstream_invert_m: 12.0,
        }];

        let bad_inflows = [
            ManholeInflow {
                manhole_id: "MH-1".to_owned(),
                population_equivalent: -10.0,
                point_flow_l_s: 0.0,
            },
            ManholeInflow {
                manhole_id: "MH-1".to_owned(),
                population_equivalent: f64::NAN,
                point_flow_l_s: 0.0,
            },
            ManholeInflow {
                manhole_id: "MH-1".to_owned(),
                population_equivalent: f64::INFINITY,
                point_flow_l_s: 0.0,
            },
            ManholeInflow {
                manhole_id: "MH-1".to_owned(),
                population_equivalent: 100.0,
                point_flow_l_s: -1.5,
            },
            ManholeInflow {
                manhole_id: "MH-1".to_owned(),
                population_equivalent: 100.0,
                point_flow_l_s: f64::NAN,
            },
        ];

        let code = SewerDesignCode::en_752();
        for bad in bad_inflows {
            let net = SewerNetwork {
                manholes: base_manholes.clone(),
                pipes: base_pipes.clone(),
                inflows: vec![bad],
            };
            let result = net.analyze(&code, None);
            assert!(
                matches!(result, Err(CivilError::InvalidSewerage(_))),
                "expected InvalidSewerage error, got {result:?}"
            );
        }
    }

    #[test]
    fn terminal_outfall_local_inflow_is_included_in_outfall_pwwf() -> Result<(), CivilError> {
        let manholes = vec![
            Manhole {
                id: "MH-1".to_owned(),
                x: 0.0,
                y: 0.0,
                rim_elevation_m: 15.0,
                invert_elevation_m: 12.5,
                diameter_m: 1.2,
            },
            Manhole {
                id: "OUT".to_owned(),
                x: 50.0,
                y: 0.0,
                rim_elevation_m: 14.5,
                invert_elevation_m: 12.0,
                diameter_m: 1.2,
            },
        ];
        let pipes = vec![SewerPipe {
            id: "S-1".to_owned(),
            from_manhole: "MH-1".to_owned(),
            to_manhole: "OUT".to_owned(),
            diameter_m: 0.225,
            material: SewerPipeMaterial::Vcp,
            upstream_invert_m: 12.5,
            downstream_invert_m: 12.0,
        }];
        let inflows = vec![
            ManholeInflow {
                manhole_id: "MH-1".to_owned(),
                population_equivalent: 600.0,
                point_flow_l_s: 0.0,
            },
            ManholeInflow {
                manhole_id: "OUT".to_owned(),
                population_equivalent: 400.0,
                point_flow_l_s: 3.0,
            },
        ];

        let net = SewerNetwork::new(manholes, pipes, inflows)?;
        for code in [SewerDesignCode::en_752(), SewerDesignCode::ten_states_us()] {
            let report = net.analyze(&code, None)?;
            assert!((report.total_pe - 1000.0).abs() < 1e-9);
            let s1_pwwf = report.pipe_schedule[0].pwwf_m3s;
            let local_adwf = code.flow_config.adwf_m3s(400.0);
            let local_pff = code.flow_config.peak_formula.peak_factor(1000.0);
            let expected_outfall_pwwf = s1_pwwf + local_adwf * local_pff + 3.0 / 1000.0;
            assert!((report.outfall_pwwf_m3s - expected_outfall_pwwf).abs() < 1e-12);
        }
        Ok(())
    }
}
