//! Serde DTOs for PIG physics payloads (`CustomJson`) and semantic datum resolution helpers.

use std::collections::BTreeSet;

use electr::core::{BusKind, PowerNetwork};
use electr::fault::VoltageFactorMode;
use electr::protect::{CableSpec, InstallationMethod};
use femr::core::{BeamSection, DofMask, Material, MaterialId, MaterialKind, Section, SectionId};
use femr::design::DesignCodePack;
use femr::solver::{DesignSpectrum, ModalCombinationRule};
use mepr::acoustics::{AcousticSurface, SurfaceAxis};
use mepr::core::{FluidSpec, PipeRoughness};
use mepr::fire::HazardClassSpec;
use mepr::fluid::{FrictionFormula, LinkKind, NodeKind as FluidNodeKind, PumpCurve};
use mepr::thermal::{OttvConfig, RtsConfig, ThermalZone};
use serde::{Deserialize, Serialize};

use crate::datum::DatumAnchor;
use crate::error::PigError;
use crate::graph::{NodePayload, PigNode, PigSnapshot};
use crate::ids::NodeId;

const GEOM_TOL: f64 = 1e-12;
const PARALLEL_TOL: f64 = 1e-9;

const fn default_one() -> f64 {
    1.0
}

const fn default_true() -> bool {
    true
}

const fn default_base_mva() -> f64 {
    10.0
}

const fn default_freq_hz() -> f64 {
    50.0
}

const fn default_pf_iters() -> usize {
    50
}

const fn default_gga_iters() -> usize {
    100
}

const fn default_v_min() -> f64 {
    0.95
}

const fn default_v_max() -> f64 {
    1.05
}

const fn default_one_usize() -> usize {
    1
}

const fn default_cos_phi() -> f64 {
    0.85
}

const fn default_max_vdrop() -> f64 {
    4.0
}

fn default_vector_group() -> String {
    "Dyn11".to_owned()
}

const fn default_heating_setpoint_c() -> f64 {
    20.0
}

const fn default_cooling_setpoint_c() -> f64 {
    27.0
}

const fn default_warmup_days() -> usize {
    7
}

const fn default_ground_temp_c() -> f64 {
    10.0
}

const fn default_occupied_start_hour() -> u8 {
    8
}

const fn default_occupied_end_hour() -> u8 {
    18
}

/// Material specification carried on structural PIG elements.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StructuralMaterialSpec {
    /// Preset structural steel S355 (`E = 210 GPa`, `nu = 0.3`, `rho = 7850 kg/m^3`).
    SteelS355,
    /// Preset normal-weight concrete C30 (`E = 33 GPa`, `nu = 0.2`, `rho = 2500 kg/m^3`).
    ConcreteC30,
    /// Custom linear elastic isotropic or orthotropic `femr` material.
    Custom {
        /// Human-readable material label.
        name: String,
        /// Canonical SI constitutive parameters.
        material: MaterialKind,
    },
}

impl StructuralMaterialSpec {
    /// Converts this DTO into a validated [`Material`].
    pub fn to_material(&self, id: MaterialId) -> Result<Material, PigError> {
        match self {
            Self::SteelS355 => Ok(Material::steel_s355(id)),
            Self::ConcreteC30 => Ok(Material::concrete_c30(id)),
            Self::Custom { name, material } => Ok(Material::new(id, name.clone(), *material)?),
        }
    }

    /// Returns the primary longitudinal Young's modulus `E` in Pa.
    pub fn elastic_modulus_pa(&self) -> f64 {
        match self {
            Self::SteelS355 => 210.0e9,
            Self::ConcreteC30 => 33.0e9,
            Self::Custom { material, .. } => match *material {
                MaterialKind::Isotropic {
                    elastic_modulus_pa, ..
                } => elastic_modulus_pa,
                MaterialKind::Orthotropic { ex_pa, .. } => ex_pa,
            },
        }
    }
}

/// Cross-section specification carried on structural 1D beam-column PIG elements.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "shape", rename_all = "snake_case")]
pub enum StructuralSectionSpec {
    /// Solid rectangular cross-section with `width_m` (local `y`) and `depth_m` (local `z`).
    Rectangular {
        /// Cross-section width in meters (`> 0`).
        width_m: f64,
        /// Cross-section depth in meters (`> 0`).
        depth_m: f64,
    },
    /// Solid circular cross-section of `diameter_m`.
    Circular {
        /// Outer diameter in meters (`> 0`).
        diameter_m: f64,
    },
    /// Doubly-symmetric structural steel I-section.
    ISection {
        /// Overall depth in meters (`> 0`).
        depth_m: f64,
        /// Flange width in meters (`> 0`).
        flange_width_m: f64,
        /// Flange thickness in meters (`> 0`).
        flange_thick_m: f64,
        /// Web thickness in meters (`> 0`).
        web_thick_m: f64,
    },
    /// Explicit [`BeamSection`] mechanical properties.
    Beam {
        /// Explicit beam cross-section parameters.
        section: BeamSection,
    },
}

impl StructuralSectionSpec {
    /// Converts this DTO into a validated [`BeamSection`].
    pub fn to_beam_section(&self) -> Result<BeamSection, PigError> {
        let sec = match *self {
            Self::Rectangular { width_m, depth_m } => BeamSection::rectangular(width_m, depth_m)?,
            Self::Circular { diameter_m } => BeamSection::circular(diameter_m)?,
            Self::ISection {
                depth_m,
                flange_width_m,
                flange_thick_m,
                web_thick_m,
            } => BeamSection::i_section(depth_m, flange_width_m, flange_thick_m, web_thick_m)?,
            Self::Beam { section } => {
                section.validate()?;
                section
            }
        };
        Ok(sec)
    }

    /// Converts this DTO into a named [`Section`] entry.
    pub fn to_section(&self, id: SectionId, name: impl Into<String>) -> Result<Section, PigError> {
        let beam = self.to_beam_section()?;
        Ok(Section::beam(id, name, beam)?)
    }

    /// Returns `(width_m, depth_m)` when directly inferable from the section shape.
    pub fn dimensions_m(&self) -> Option<(f64, f64)> {
        match *self {
            Self::Rectangular { width_m, depth_m } => Some((width_m, depth_m)),
            Self::Circular { diameter_m } => Some((diameter_m, diameter_m)),
            Self::ISection {
                depth_m,
                flange_width_m,
                ..
            } => Some((flange_width_m, depth_m)),
            Self::Beam { .. } => None,
        }
    }
}

/// Code-check parameterization attached to a structural beam or column node.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "design_kind", rename_all = "snake_case")]
pub enum StructuralMemberDesign {
    /// Structural steel beam-column buckling, shear, and biaxial `N-My-Mz` check.
    Steel {
        /// Nominal yield strength `f_y` in Pa (`> 0`).
        fy_pa: f64,
        /// Effective buckling length factor `k_y` (`> 0`).
        #[serde(default = "default_one")]
        effective_length_factor_y: f64,
        /// Effective buckling length factor `k_z` (`> 0`).
        #[serde(default = "default_one")]
        effective_length_factor_z: f64,
    },
    /// Rectangular reinforced concrete column `P-M` interaction check.
    RcColumn {
        /// Characteristic concrete compressive strength `f_ck` in Pa (`> 0`).
        fck_pa: f64,
        /// Characteristic reinforcing steel yield strength `f_yk` in Pa (`> 0`).
        fyk_pa: f64,
        /// Distance from outer face to longitudinal bar centroid in meters (`> 0`).
        cover_m: f64,
        /// Total symmetric longitudinal steel area in `m^2`.
        as_total_m2: f64,
        /// Optional width override in meters (defaults to section width).
        #[serde(default)]
        width_m: Option<f64>,
        /// Optional depth override in meters (defaults to section depth).
        #[serde(default)]
        depth_m: Option<f64>,
    },
    /// Rectangular reinforced concrete beam flexural and shear design check.
    RcBeam {
        /// Characteristic concrete compressive strength `f_ck` in Pa (`> 0`).
        fck_pa: f64,
        /// Characteristic reinforcing steel yield strength `f_yk` in Pa (`> 0`).
        fyk_pa: f64,
        /// Clear concrete cover to outer shear links in meters (`>= 0`).
        cover_m: f64,
        /// Stirrup bar diameter in millimeters (`> 0`).
        link_dia_mm: f64,
        /// Main longitudinal bar diameter in millimeters (`> 0`).
        main_bar_dia_mm: f64,
        /// Optional width override in meters (defaults to section width).
        #[serde(default)]
        width_m: Option<f64>,
        /// Optional depth override in meters (defaults to section depth).
        #[serde(default)]
        depth_m: Option<f64>,
    },
}

/// Concentrated nodal force and moment vector referencing a structural PIG node.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PigNodalLoad {
    /// Target structural [`NodeId`] in the PIG graph.
    pub node: NodeId,
    /// Generalized global forces `[Fx, Fy, Fz, Mx, My, Mz]` in N and N*m.
    pub forces_nm: [f64; 6],
}

/// Uniformly distributed local beam load referencing a structural beam or column PIG node.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PigBeamDistributedLoad {
    /// Target beam or column [`NodeId`] in the PIG graph.
    pub member: NodeId,
    /// Local distributed force per unit length `[qx, qy, qz]` in `N/m`.
    pub local_force_n_per_m: [f64; 3],
}

/// IEC 60909 equivalent voltage source factor `c` selector for PIG specs.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", content = "value", rename_all = "snake_case")]
pub enum ElectricalVoltageFactor {
    /// Maximum short-circuit voltage factor `c_max` (`1.10`).
    #[default]
    Max,
    /// Minimum short-circuit voltage factor `c_min`.
    Min,
    /// User-supplied positive voltage factor `c`.
    Custom(f64),
}

impl From<ElectricalVoltageFactor> for VoltageFactorMode {
    fn from(value: ElectricalVoltageFactor) -> Self {
        match value {
            ElectricalVoltageFactor::Max => Self::Max,
            ElectricalVoltageFactor::Min => Self::Min,
            ElectricalVoltageFactor::Custom(c) => Self::Custom(c),
        }
    }
}

/// Generator or utility grid infeed parameters attached to a [`PigPhysicsSpec::ElectricalPanel`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ElectricalGeneratorSpec {
    /// Scheduled active power output in MW.
    #[serde(default)]
    pub p_mw: f64,
    /// Initial reactive power output in Mvar.
    #[serde(default)]
    pub q_mvar: f64,
    /// Minimum reactive power capability in Mvar.
    #[serde(default = "default_q_min")]
    pub q_min_mvar: f64,
    /// Maximum reactive power capability in Mvar.
    #[serde(default = "default_q_max")]
    pub q_max_mvar: f64,
    /// Voltage magnitude setpoint in per-unit (`> 0`).
    #[serde(default = "default_one")]
    pub v_set_pu: f64,
    /// Subtransient direct-axis reactance `X''_d` in per-unit.
    pub xd_subtransient_pu: f64,
    /// Negative-sequence reactance `X_2` in per-unit.
    pub x2_pu: f64,
    /// Zero-sequence reactance `X_0` in per-unit.
    pub x0_pu: f64,
    /// Machine or grid infeed rated apparent power in MVA.
    pub s_rated_mva: f64,
}

const fn default_q_min() -> f64 {
    -100.0
}

const fn default_q_max() -> f64 {
    100.0
}

/// Serde-serializable mirror of [`mepr::fluid::NodeKind`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "node_type", rename_all = "snake_case")]
pub enum MepPipeNodeKindDto {
    /// Demand or interior junction with optional explicit elevation (`None` resolves from anchors).
    Junction {
        /// Elevation above datum in meters; `None` resolves from node [`DatumAnchor`]s.
        #[serde(default)]
        elevation_m: Option<f64>,
        /// Outflow demand in `m^3/s` (positive consumes flow).
        #[serde(default)]
        base_demand_m3_s: f64,
    },
    /// Fixed-head reservoir boundary node.
    Reservoir {
        /// Fixed total hydraulic grade head above datum in meters.
        total_head_m: f64,
    },
    /// Cylindrical storage tank at fixed snapshot head `elevation_m + initial_level_m`.
    Tank {
        /// Tank base elevation above datum in meters; `None` resolves from node anchors.
        #[serde(default)]
        elevation_m: Option<f64>,
        /// Initial water surface level above tank base in meters.
        initial_level_m: f64,
        /// Minimum operating water level above tank base in meters.
        min_level_m: f64,
        /// Maximum operating water level above tank base in meters.
        max_level_m: f64,
        /// Cylindrical tank diameter in meters (`> 0`).
        diameter_m: f64,
    },
}

impl MepPipeNodeKindDto {
    /// Resolves any missing datum elevation from `node` and converts to [`mepr::fluid::NodeKind`].
    pub fn resolve_to_mepr(
        self,
        snapshot: &PigSnapshot,
        node: &PigNode,
    ) -> Result<FluidNodeKind, PigError> {
        let kind = match self {
            Self::Junction {
                elevation_m,
                base_demand_m3_s,
            } => FluidNodeKind::Junction {
                elevation_m: resolve_node_elevation(snapshot, node, elevation_m)?,
                base_demand_m3_s,
            },
            Self::Reservoir { total_head_m } => FluidNodeKind::Reservoir { total_head_m },
            Self::Tank {
                elevation_m,
                initial_level_m,
                min_level_m,
                max_level_m,
                diameter_m,
            } => FluidNodeKind::Tank {
                elevation_m: resolve_node_elevation(snapshot, node, elevation_m)?,
                initial_level_m,
                min_level_m,
                max_level_m,
                diameter_m,
            },
        };
        kind.validate()?;
        Ok(kind)
    }
}

/// Serde-serializable mirror of [`mepr::fluid::FrictionFormula`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "formula", rename_all = "snake_case")]
pub enum FrictionFormulaDto {
    /// Explicit Hazen-Williams roughness factor `C`.
    HazenWilliams {
        /// Hazen-Williams coefficient (`> 0`).
        c_factor: f64,
    },
    /// Explicit Darcy-Weisbach absolute roughness `epsilon` in meters.
    DarcyWeisbach {
        /// Absolute roughness height in meters (`>= 0`).
        roughness_m: f64,
    },
    /// Hazen-Williams preset derived from [`PipeRoughness`].
    RoughnessHazenWilliams {
        /// Material pipe roughness preset.
        roughness: PipeRoughness,
    },
    /// Darcy-Weisbach preset derived from [`PipeRoughness`].
    RoughnessDarcyWeisbach {
        /// Material pipe roughness preset.
        roughness: PipeRoughness,
    },
}

impl From<FrictionFormulaDto> for FrictionFormula {
    fn from(dto: FrictionFormulaDto) -> Self {
        match dto {
            FrictionFormulaDto::HazenWilliams { c_factor } => Self::HazenWilliams { c_factor },
            FrictionFormulaDto::DarcyWeisbach { roughness_m } => {
                Self::DarcyWeisbach { roughness_m }
            }
            FrictionFormulaDto::RoughnessHazenWilliams { roughness } => {
                Self::from_hazen_williams(roughness)
            }
            FrictionFormulaDto::RoughnessDarcyWeisbach { roughness } => {
                Self::from_darcy_weisbach(roughness)
            }
        }
    }
}

/// Serde-serializable mirror of [`mepr::fluid::PumpCurve`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "curve_type", rename_all = "snake_case")]
pub enum PumpCurveDto {
    /// Three-point curve `(flow_m3_s, head_m)` fitted to `H = a - b * Q^c`.
    ThreePoint {
        /// Low-flow point `(flow_m3_s, head_m)`.
        p1: (f64, f64),
        /// Design-flow point `(flow_m3_s, head_m)`.
        p2: (f64, f64),
        /// High-flow point `(flow_m3_s, head_m)`.
        p3: (f64, f64),
    },
    /// Explicit power-law pump curve `H = shutoff_head_m - coeff * Q^exponent`.
    PowerLaw {
        /// Shutoff head in meters (`> 0`).
        shutoff_head_m: f64,
        /// Head drop coefficient (`> 0`).
        coeff: f64,
        /// Flow exponent (`> 0`).
        exponent: f64,
    },
}

impl TryFrom<PumpCurveDto> for PumpCurve {
    type Error = PigError;

    fn try_from(dto: PumpCurveDto) -> Result<Self, Self::Error> {
        let curve = match dto {
            PumpCurveDto::ThreePoint { p1, p2, p3 } => Self::three_point(p1, p2, p3)?,
            PumpCurveDto::PowerLaw {
                shutoff_head_m,
                coeff,
                exponent,
            } => Self::power_law(shutoff_head_m, coeff, exponent)?,
        };
        Ok(curve)
    }
}

/// Serde-serializable mirror of [`mepr::fluid::LinkKind`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "link_type", rename_all = "snake_case")]
pub enum MepPipeLinkKindDto {
    /// Circular pressurized pipe segment.
    Pipe {
        /// Pipe length in meters (`> 0`).
        length_m: f64,
        /// Internal pipe diameter in meters (`> 0`).
        diameter_m: f64,
        /// Sum of minor loss coefficients `K` (`>= 0`).
        #[serde(default)]
        minor_loss_k: f64,
        /// Wall friction model.
        formula: FrictionFormulaDto,
    },
    /// Centrifugal booster pump adding head from `from_node` to `to_node`.
    Pump {
        /// Pump characteristic head-flow curve.
        curve: PumpCurveDto,
    },
    /// Throttling or isolation valve.
    Valve {
        /// Nominal valve diameter in meters (`> 0`).
        diameter_m: f64,
        /// Fully-open minor loss coefficient `K` (`>= 0`).
        #[serde(default)]
        minor_loss_k: f64,
        /// Opening fraction in `0.0..=1.0`.
        setting: f64,
    },
}

impl TryFrom<MepPipeLinkKindDto> for LinkKind {
    type Error = PigError;

    fn try_from(dto: MepPipeLinkKindDto) -> Result<Self, Self::Error> {
        let link = match dto {
            MepPipeLinkKindDto::Pipe {
                length_m,
                diameter_m,
                minor_loss_k,
                formula,
            } => Self::Pipe {
                length_m,
                diameter_m,
                minor_loss_k,
                formula: formula.into(),
            },
            MepPipeLinkKindDto::Pump { curve } => Self::Pump {
                curve: curve.try_into()?,
            },
            MepPipeLinkKindDto::Valve {
                diameter_m,
                minor_loss_k,
                setting,
            } => Self::Valve {
                diameter_m,
                minor_loss_k,
                setting,
            },
        };
        link.validate()?;
        Ok(link)
    }
}

/// MEP service domain classification for typed equipment and fixture ports.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum MepSystemKind {
    /// Domestic cold potable water supply.
    #[default]
    DomesticColdWater,
    /// Domestic hot potable water supply.
    DomesticHotWater,
    /// Gravity or pumped sanitary waste drainage.
    SanitaryDrainage,
    /// Rainwater or stormwater drainage.
    StormDrainage,
    /// Dedicated fire protection water supply.
    FireWater,
    /// HVAC chilled water supply.
    ChilledWaterSupply,
    /// HVAC chilled water return.
    ChilledWaterReturn,
    /// HVAC heating hot water supply.
    HeatingHotWaterSupply,
    /// HVAC heating hot water return.
    HeatingHotWaterReturn,
    /// Conditioned supply air ductwork.
    SupplyAir,
    /// Conditioned return air ductwork.
    ReturnAir,
    /// General or toilet exhaust air ductwork.
    ExhaustAir,
    /// Outdoor ventilation intake air ductwork.
    OutsideAir,
    /// Electrical power distribution connection.
    ElectricalPower,
    /// Low-voltage data or building management system connection.
    ElectricalData,
    /// Natural gas fuel supply piping.
    NaturalGas,
}

impl MepSystemKind {
    /// Returns the canonical snake_case identifier for this MEP service domain.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DomesticColdWater => "domestic_cold_water",
            Self::DomesticHotWater => "domestic_hot_water",
            Self::SanitaryDrainage => "sanitary_drainage",
            Self::StormDrainage => "storm_drainage",
            Self::FireWater => "fire_water",
            Self::ChilledWaterSupply => "chilled_water_supply",
            Self::ChilledWaterReturn => "chilled_water_return",
            Self::HeatingHotWaterSupply => "heating_hot_water_supply",
            Self::HeatingHotWaterReturn => "heating_hot_water_return",
            Self::SupplyAir => "supply_air",
            Self::ReturnAir => "return_air",
            Self::ExhaustAir => "exhaust_air",
            Self::OutsideAir => "outside_air",
            Self::ElectricalPower => "electrical_power",
            Self::ElectricalData => "electrical_data",
            Self::NaturalGas => "natural_gas",
        }
    }

    /// Returns `true` for pressurized or gravity piping systems.
    #[inline]
    #[must_use]
    pub const fn is_piping(self) -> bool {
        matches!(
            self,
            Self::DomesticColdWater
                | Self::DomesticHotWater
                | Self::SanitaryDrainage
                | Self::StormDrainage
                | Self::FireWater
                | Self::ChilledWaterSupply
                | Self::ChilledWaterReturn
                | Self::HeatingHotWaterSupply
                | Self::HeatingHotWaterReturn
                | Self::NaturalGas
        )
    }

    /// Returns `true` for air-handling ductwork systems.
    #[inline]
    #[must_use]
    pub const fn is_air(self) -> bool {
        matches!(
            self,
            Self::SupplyAir | Self::ReturnAir | Self::ExhaustAir | Self::OutsideAir
        )
    }
}

/// Flow or energy transfer direction relative to the owning MEP equipment or fixture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MepPortDirection {
    /// Flow enters the equipment or fixture through this port.
    Inlet,
    /// Flow leaves the equipment or fixture through this port.
    Outlet,
    /// Flow can travel in either direction through this port.
    Bidirectional,
}

/// Typed physical connection port declared on MEP equipment, panels, or fixtures.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MepPortSpec {
    /// Unique port identifier within the owning equipment or fixture.
    pub port_id: String,
    /// MEP service domain carried by this port.
    pub system: MepSystemKind,
    /// Flow direction relative to the owning element.
    pub direction: MepPortDirection,
    /// Port center position `[x, y, z]` in element local meters.
    #[serde(default)]
    pub local_offset_m: [f64; 3],
    /// Outward-pointing unit normal vector `[nx, ny, nz]` in element local coordinates.
    #[serde(default)]
    pub local_normal: [f64; 3],
    /// Nominal pipe bore `DN` or circular duct diameter in millimeters (`> 0`).
    #[serde(default)]
    pub nominal_size_mm: Option<f64>,
    /// Optional rectangular duct connection width in millimeters (`> 0`).
    #[serde(default)]
    pub width_mm: Option<f64>,
    /// Optional rectangular duct connection height in millimeters (`> 0`).
    #[serde(default)]
    pub height_mm: Option<f64>,
    /// Optional design volumetric fluid or air flow rate in `m^3/s` (`>= 0`).
    #[serde(default)]
    pub design_flow_m3_s: Option<f64>,
    /// Optional electrical connected active power in kilowatts (`>= 0`).
    #[serde(default)]
    pub electrical_kw: Option<f64>,
    /// Optional nominal electrical voltage in volts (`> 0`).
    #[serde(default)]
    pub voltage_v: Option<f64>,
}

impl MepPortSpec {
    /// Checks port identifier, finite vectors, and physically valid dimensions and ratings.
    pub fn validate(&self) -> Result<(), PigError> {
        if self.port_id.trim().is_empty() {
            return Err(PigError::InvalidParameter(
                "MepPortSpec.port_id must not be empty".to_owned(),
            ));
        }
        if !self.local_offset_m.iter().all(|v| v.is_finite()) {
            return Err(PigError::InvalidParameter(format!(
                "port '{}' local_offset_m must be finite",
                self.port_id
            )));
        }
        if !self.local_normal.iter().all(|v| v.is_finite()) {
            return Err(PigError::InvalidParameter(format!(
                "port '{}' local_normal must be finite",
                self.port_id
            )));
        }
        if let Some(dn) = self.nominal_size_mm
            && (!dn.is_finite() || dn <= 0.0)
        {
            return Err(PigError::InvalidParameter(format!(
                "port '{}' nominal_size_mm must be finite and > 0, got {dn}",
                self.port_id
            )));
        }
        if let Some(w) = self.width_mm
            && (!w.is_finite() || w <= 0.0)
        {
            return Err(PigError::InvalidParameter(format!(
                "port '{}' width_mm must be finite and > 0, got {w}",
                self.port_id
            )));
        }
        if let Some(h) = self.height_mm
            && (!h.is_finite() || h <= 0.0)
        {
            return Err(PigError::InvalidParameter(format!(
                "port '{}' height_mm must be finite and > 0, got {h}",
                self.port_id
            )));
        }
        if let Some(q) = self.design_flow_m3_s
            && (!q.is_finite() || q < 0.0)
        {
            return Err(PigError::InvalidParameter(format!(
                "port '{}' design_flow_m3_s must be finite and >= 0, got {q}",
                self.port_id
            )));
        }
        if let Some(kw) = self.electrical_kw
            && (!kw.is_finite() || kw < 0.0)
        {
            return Err(PigError::InvalidParameter(format!(
                "port '{}' electrical_kw must be finite and >= 0, got {kw}",
                self.port_id
            )));
        }
        if let Some(v) = self.voltage_v
            && (!v.is_finite() || v <= 0.0)
        {
            return Err(PigError::InvalidParameter(format!(
                "port '{}' voltage_v must be finite and > 0, got {v}",
                self.port_id
            )));
        }
        Ok(())
    }
}

/// Directed port-to-port connection between two MEP PIG nodes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MepPortConnection {
    /// Upstream or source PIG node identifier.
    pub from_node: NodeId,
    /// Port identifier on `from_node`.
    pub from_port_id: String,
    /// Downstream or target PIG node identifier.
    pub to_node: NodeId,
    /// Port identifier on `to_node`.
    pub to_port_id: String,
}

/// Checks whether `source` and `target` MEP ports can be connected cleanly.
///
/// Rejects invalid port metadata, mismatched [`MepSystemKind`] domains, incompatible
/// [`MepPortDirection`] pairings (`Inlet` to `Inlet` or `Outlet` to `Outlet`), and
/// mismatched nominal electrical voltages exceeding 5%.
pub fn check_port_compatibility(
    source: &MepPortSpec,
    target: &MepPortSpec,
) -> Result<(), PigError> {
    source.validate()?;
    target.validate()?;

    if source.system != target.system {
        return Err(PigError::InvalidParameter(format!(
            "incompatible MEP port systems: '{}' ({}) cannot connect to '{}' ({})",
            source.port_id,
            source.system.as_str(),
            target.port_id,
            target.system.as_str()
        )));
    }

    let dir_ok = matches!(
        (source.direction, target.direction),
        (MepPortDirection::Outlet, MepPortDirection::Inlet)
            | (MepPortDirection::Inlet, MepPortDirection::Outlet)
            | (MepPortDirection::Bidirectional, _)
            | (_, MepPortDirection::Bidirectional)
    );
    if !dir_ok {
        return Err(PigError::InvalidParameter(format!(
            "incompatible MEP port directions: '{}' ({:?}) cannot connect to '{}' ({:?})",
            source.port_id, source.direction, target.port_id, target.direction
        )));
    }

    if source.system == MepSystemKind::ElectricalPower
        && let (Some(v_src), Some(v_dst)) = (source.voltage_v, target.voltage_v)
    {
        let rel_diff = (v_src - v_dst).abs() / v_src.max(v_dst);
        if rel_diff > 0.05 {
            return Err(PigError::InvalidParameter(format!(
                "incompatible electrical port voltages: '{}' ({v_src:.1} V) vs '{}' ({v_dst:.1} V)",
                source.port_id, target.port_id
            )));
        }
    }

    Ok(())
}

/// Plumbing simultaneous-demand conversion standard mapping fixture/loading units to peak flow.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum FixtureSizingStandard {
    /// IPC 2024 Table E103.3(3) predominantly flush-tank WSFU curve.
    #[default]
    Ipc2024FlushTank,
    /// IPC 2024 Table E103.3(3) predominantly flushometer-valve WSFU curve.
    Ipc2024FlushValve,
    /// EN 806-3 simplified loading-unit (LU) simultaneous flow curve.
    En806_3,
}

/// Standard ASHRAE / EN 13779 HVAC duct fitting types with canonical local loss coefficients `zeta`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DuctFittingKind {
    /// Smooth radiused 90-degree elbow (`r/D = 1.5`, `zeta = 0.22`).
    Elbow90Smooth,
    /// Mitered 90-degree elbow without turning vanes (`zeta = 1.20`).
    Elbow90Mitered,
    /// Mitered 90-degree elbow with turning vanes (`zeta = 0.33`).
    Elbow90MiteredVaned,
    /// Smooth radiused 45-degree elbow (`zeta = 0.14`).
    Elbow45Smooth,
    /// 90-degree branch takeoff from main trunk (`zeta = 0.90`).
    TeeBranch90,
    /// Straight-through pass at a duct tee (`zeta = 0.15`).
    TeeStraight,
    /// Converging duct transition / contraction (`zeta = 0.15`).
    TransitionContraction,
    /// Diverging duct transition / expansion (`zeta = 0.40`).
    TransitionExpansion,
    /// Opposed-blade volume balancing damper in open position (`zeta = 0.35`).
    VolumeDamperOpen,
    /// Fire damper in normal open position (`zeta = 0.25`).
    FireDamperOpen,
    /// Terminal diffuser or grille boot entry/exit (`zeta = 1.00`).
    TerminalDiffuser,
    /// User-supplied local loss coefficient via [`DuctFittingSpec::custom_zeta`].
    Custom,
}

impl DuctFittingKind {
    /// Returns the default ASHRAE / EN 13779 local loss coefficient `zeta`, or `None` for `Custom`.
    #[inline]
    #[must_use]
    pub const fn default_zeta(self) -> Option<f64> {
        match self {
            Self::Elbow90Smooth => Some(0.22),
            Self::Elbow90Mitered => Some(1.20),
            Self::Elbow90MiteredVaned => Some(0.33),
            Self::Elbow45Smooth => Some(0.14),
            Self::TeeBranch90 => Some(0.90),
            Self::TeeStraight => Some(0.15),
            Self::TransitionContraction => Some(0.15),
            Self::TransitionExpansion => Some(0.40),
            Self::VolumeDamperOpen => Some(0.35),
            Self::FireDamperOpen => Some(0.25),
            Self::TerminalDiffuser => Some(1.00),
            Self::Custom => None,
        }
    }
}

/// Duct fitting entry attached to a [`PigPhysicsSpec::MepDuctSection`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DuctFittingSpec {
    /// Standard ASHRAE / EN 13779 fitting classification.
    pub kind: DuctFittingKind,
    /// Number of identical fittings in this duct section (default `1`).
    #[serde(default = "default_one_usize")]
    pub count: usize,
    /// Optional explicit local loss coefficient `zeta` overriding the standard table value.
    #[serde(default)]
    pub custom_zeta: Option<f64>,
}

impl DuctFittingSpec {
    /// Resolves the per-fitting dimensionless local loss coefficient `zeta` (`>= 0`).
    pub fn resolved_zeta(&self) -> Result<f64, PigError> {
        let zeta = match self.custom_zeta {
            Some(z) => z,
            None => self.kind.default_zeta().ok_or_else(|| {
                PigError::InvalidParameter(
                    "DuctFittingKind::Custom requires custom_zeta".to_owned(),
                )
            })?,
        };
        if !zeta.is_finite() || zeta < 0.0 {
            return Err(PigError::InvalidParameter(format!(
                "duct fitting zeta must be finite and >= 0, got {zeta}"
            )));
        }
        Ok(zeta)
    }

    /// Returns the total summed local loss coefficient `count * resolved_zeta()`.
    pub fn total_zeta(&self) -> Result<f64, PigError> {
        Ok((self.count as f64) * self.resolved_zeta()?)
    }
}

/// Phase assignment for a final electrical distribution board circuit.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum PhaseAssignment {
    /// Single-phase circuit connected to phase L1 (Red / Brown).
    #[default]
    L1,
    /// Single-phase circuit connected to phase L2 (Yellow / Black).
    L2,
    /// Single-phase circuit connected to phase L3 (Blue / Grey).
    L3,
    /// Balanced three-phase circuit across L1, L2, and L3.
    ThreePhase,
}

impl PhaseAssignment {
    /// Returns the concise panel schedule phase label (`"L1"`, `"L2"`, `"L3"`, or `"3P"`).
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::L1 => "L1",
            Self::L2 => "L2",
            Self::L3 => "L3",
            Self::ThreePhase => "3P",
        }
    }

    /// Returns `true` when this circuit is balanced across all three phases.
    #[inline]
    #[must_use]
    pub const fn is_three_phase(self) -> bool {
        matches!(self, Self::ThreePhase)
    }
}

/// Final distribution board circuit specification for phase balancing and panel schedule checks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FinalCircuitSpec {
    /// Unique circuit way identifier on the distribution board (e.g. `"C1"`).
    pub circuit_id: String,
    /// Human-readable load description (e.g. `"Level 1 Office Lighting"`).
    pub description: String,
    /// Assigned phase (`L1`, `L2`, `L3`, or `ThreePhase`).
    #[serde(default)]
    pub phase: PhaseAssignment,
    /// Connected apparent power load in volt-amperes (`VA`, `>= 0`).
    pub load_va: f64,
    /// Load power factor `cos(phi)` in `(0, 1]`.
    #[serde(default = "default_cos_phi")]
    pub power_factor: f64,
    /// Diversity / demand multiplier in `(0, 1]`.
    #[serde(default = "default_one")]
    pub demand_factor: f64,
    /// One-way final circuit cable length in meters (`>= 0`).
    pub length_m: f64,
    /// Optional explicit cable specification; overrides `cable_code`.
    #[serde(default)]
    pub cable_spec: Option<CableSpec>,
    /// Optional cable code in [`electr::protect::CableCatalog::iec_standard`].
    #[serde(default)]
    pub cable_code: Option<String>,
    /// Number of parallel cable runs per phase (`>= 1`).
    #[serde(default = "default_one_usize")]
    pub n_parallel: usize,
    /// Reference IEC 60364-5-52 installation method.
    #[serde(default)]
    pub installation: InstallationMethod,
    /// Ambient temperature correction factor `k_temp` (`> 0`).
    #[serde(default = "default_one")]
    pub k_temp: f64,
    /// Grouping/bundling correction factor `k_group` in `(0, 1]`.
    #[serde(default = "default_one")]
    pub k_group: f64,
    /// Maximum allowable final-circuit voltage drop in percent `(0, 100]`.
    #[serde(default = "default_max_vdrop")]
    pub max_v_drop_pct: f64,
    /// Optional protective device nominal current rating `I_n` in amperes (`> 0`).
    #[serde(default)]
    pub breaker_rating_a: Option<f64>,
    /// Optional prospective symmetrical short-circuit current at the panel in amperes (`> 0`).
    #[serde(default)]
    pub i_sc_a: Option<f64>,
    /// Optional protective device fault-clearing time in seconds (`> 0`).
    #[serde(default)]
    pub t_clear_s: Option<f64>,
}

impl FinalCircuitSpec {
    /// Returns demand apparent power `load_va * demand_factor` in volt-amperes (`VA`).
    pub fn demand_va(&self) -> Result<f64, PigError> {
        if !self.load_va.is_finite() || self.load_va < 0.0 {
            return Err(PigError::InvalidParameter(format!(
                "circuit '{}' load_va must be finite and >= 0, got {}",
                self.circuit_id, self.load_va
            )));
        }
        if !self.demand_factor.is_finite() || self.demand_factor <= 0.0 || self.demand_factor > 1.0
        {
            return Err(PigError::InvalidParameter(format!(
                "circuit '{}' demand_factor must be in (0, 1], got {}",
                self.circuit_id, self.demand_factor
            )));
        }
        Ok(self.load_va * self.demand_factor)
    }

    /// Computes design load current `I_B` in amperes for a panel with line-to-line voltage `line_to_line_v`.
    pub fn design_current_a(&self, line_to_line_v: f64) -> Result<f64, PigError> {
        if !line_to_line_v.is_finite() || line_to_line_v <= 0.0 {
            return Err(PigError::InvalidParameter(format!(
                "line_to_line_v must be finite and > 0, got {line_to_line_v}"
            )));
        }
        let demand_va = self.demand_va()?;
        let denom = if self.phase.is_three_phase() {
            3.0_f64.sqrt() * line_to_line_v
        } else {
            line_to_line_v / 3.0_f64.sqrt()
        };
        Ok(demand_va / denom)
    }
}

/// Seismic design response spectrum specification (Eurocode 8 or ASCE 7-22).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum DesignSpectrumSpec {
    /// Eurocode 8 (EN 1998-1) 4-branch horizontal design acceleration spectrum.
    Eurocode8 {
        /// Reference peak ground acceleration `a_gR` in `m/s^2` (`>= 0`).
        ag_m_s2: f64,
        /// Soil factor `S` (`> 0`).
        soil_s: f64,
        /// Lower limit of the constant spectral acceleration branch `T_B` in seconds (`> 0`).
        tb_s: f64,
        /// Upper limit of the constant spectral acceleration branch `T_C` in seconds (`>= tb_s`).
        tc_s: f64,
        /// Beginning of the constant displacement response range `T_D` in seconds (`>= tc_s`).
        td_s: f64,
        /// Behavior factor `q` (`>= 1.0`).
        behavior_q: f64,
        /// Importance factor `gamma_I` (`> 0`).
        importance_gamma_i: f64,
    },
    /// ASCE 7-22 (§11.4.5) 4-branch horizontal design response spectrum.
    Asce7 {
        /// Design spectral response acceleration parameter at short periods `S_DS` in `g` (`> 0`).
        sds_g: f64,
        /// Design spectral response acceleration parameter at 1-second period `S_D1` in `g` (`> 0`).
        sd1_g: f64,
        /// Long-period transition period `T_L` in seconds (`>= S_D1 / S_DS`).
        tl_s: f64,
        /// Response modification coefficient `R` (`>= 1.0`).
        r_factor: f64,
        /// Seismic importance factor `I_e` (`> 0`).
        importance_ie: f64,
    },
}

impl DesignSpectrumSpec {
    /// Converts this DTO into a [`femr::solver::DesignSpectrum`].
    #[must_use]
    pub const fn to_femr(self) -> DesignSpectrum {
        match self {
            Self::Eurocode8 {
                ag_m_s2,
                soil_s,
                tb_s,
                tc_s,
                td_s,
                behavior_q,
                importance_gamma_i,
            } => DesignSpectrum::Eurocode8 {
                ag_m_s2,
                soil_s,
                tb_s,
                tc_s,
                td_s,
                behavior_q,
                importance_gamma_i,
            },
            Self::Asce7 {
                sds_g,
                sd1_g,
                tl_s,
                r_factor,
                importance_ie,
            } => DesignSpectrum::Asce7 {
                sds_g,
                sd1_g,
                tl_s,
                r_factor,
                importance_ie,
            },
        }
    }
}

/// Modal response combination rule for seismic response-spectrum analysis.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "rule", rename_all = "snake_case")]
pub enum ModalCombinationRuleSpec {
    /// Square Root of Sum of Squares (SRSS).
    Srss,
    /// Complete Quadratic Combination (Der Kiureghian, 1981) with uniform damping ratio.
    Cqc {
        /// Viscous modal damping ratio `zeta` in `(0, 1)`.
        damping_ratio: f64,
    },
}

impl ModalCombinationRuleSpec {
    /// Converts this DTO into a [`femr::solver::ModalCombinationRule`].
    #[must_use]
    pub const fn to_femr(self) -> ModalCombinationRule {
        match self {
            Self::Srss => ModalCombinationRule::Srss,
            Self::Cqc { damping_ratio } => ModalCombinationRule::Cqc { damping_ratio },
        }
    }
}

/// Reference invariant lateral load entry for nonlinear pushover analysis.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PushoverLateralLoadSpec {
    /// Target structural node key (matching [`PigNode::name`] or numeric [`NodeId`]).
    pub node_key: String,
    /// Reference force along global `+X` in Newtons.
    #[serde(default)]
    pub fx_n: f64,
    /// Reference force along global `+Y` in Newtons.
    #[serde(default)]
    pub fy_n: f64,
    /// Reference force along global `+Z` in Newtons.
    #[serde(default)]
    pub fz_n: f64,
}

/// Concentrated flexural plastic-hinge specification referencing a structural beam or column.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PushoverHingeSpec {
    /// Target structural member key (matching [`PigNode::name`] or numeric [`NodeId`]).
    pub member_key: String,
    /// Flexural yield moment capacity `M_y` in `N*m` (`> 0`).
    pub yield_moment_n_m: f64,
    /// Post-yield flexural hardening ratio `alpha` in `[1e-3, 1.0]`.
    pub post_yield_hardening_alpha: f64,
    /// Ultimate plastic hinge rotation capacity `theta_u` in radians (`> 0`).
    pub ultimate_rotation_rad: f64,
}

/// Room boundary surface specification for ISO 3382 room acoustics analysis.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AcousticSurfaceSpec {
    /// Human-readable surface identifier (for example, `"Ceiling"` or `"NorthWall"`).
    pub name: String,
    /// Surface area in square meters (`> 0`).
    pub area_m2: f64,
    /// Random-incidence sound absorption coefficients (`0.0..=1.0`) for `[125, 250, 500, 1000, 2000, 4000]` Hz.
    pub absorption_alpha: [f64; 6],
    /// Orthogonal room axis used by the Fitzroy reverberation time formula.
    pub axis: SurfaceAxis,
}

impl AcousticSurfaceSpec {
    /// Converts this DTO into a [`mepr::acoustics::AcousticSurface`].
    #[must_use]
    pub fn to_mepr(&self) -> AcousticSurface {
        AcousticSurface {
            name: self.name.clone(),
            area_m2: self.area_m2,
            absorption_alpha: self.absorption_alpha,
            axis: self.axis,
        }
    }
}

/// Tagged engineering physics DTOs carried inside [`NodePayload::CustomJson`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "pig_domain", rename_all = "snake_case")]
pub enum PigPhysicsSpec {
    /// Structural finite-element node with optional explicit coordinates or datum anchors.
    StructuralNode {
        /// Global coordinates `[x, y, z]` in meters; `None` resolves from [`DatumAnchor`]s.
        #[serde(default)]
        coords_m: Option<[f64; 3]>,
        /// Six-DOF boundary condition restraint mask.
        #[serde(default)]
        restraint: DofMask,
        /// Diagonal lumped nodal mass/inertia `[mx, my, mz, Ix, Iy, Iz]` (`kg`, `kg*m^2`).
        #[serde(default)]
        lumped_mass_kg: [f64; 6],
    },
    /// Structural beam-column acting primarily as a vertical or inclined column.
    StructuralColumn {
        /// Bottom/start structural node identifier in the PIG graph.
        start_node: NodeId,
        /// Top/end structural node identifier in the PIG graph.
        end_node: NodeId,
        /// Elastic material specification.
        material: StructuralMaterialSpec,
        /// Cross-section geometry specification.
        section: StructuralSectionSpec,
        /// Optional code design check parameters (`Steel` or `RcColumn`).
        #[serde(default)]
        member_design: Option<StructuralMemberDesign>,
        /// Optional local orientation reference vector.
        #[serde(default)]
        ref_vector: Option<[f64; 3]>,
        /// Use Timoshenko shear-deformable beam formulation when `true`.
        #[serde(default)]
        timoshenko: bool,
        /// Optional per-column lateral drift limit (`delta_horiz / height`).
        #[serde(default)]
        story_drift_limit_ratio: Option<f64>,
    },
    /// Structural beam or girder element spanning between two structural nodes.
    StructuralBeam {
        /// Start structural node identifier in the PIG graph.
        start_node: NodeId,
        /// End structural node identifier in the PIG graph.
        end_node: NodeId,
        /// Elastic material specification.
        material: StructuralMaterialSpec,
        /// Cross-section geometry specification.
        section: StructuralSectionSpec,
        /// Optional code design check parameters (`Steel` or `RcBeam`).
        #[serde(default)]
        member_design: Option<StructuralMemberDesign>,
        /// Optional local orientation reference vector.
        #[serde(default)]
        ref_vector: Option<[f64; 3]>,
        /// Use Timoshenko shear-deformable beam formulation when `true`.
        #[serde(default)]
        timoshenko: bool,
    },
    /// Structural quadrilateral shell slab element connecting four corner structural nodes.
    StructuralSlab {
        /// Counter-clockwise corner structural [`NodeId`]s `[n0, n1, n2, n3]`.
        nodes: [NodeId; 4],
        /// Uniform slab thickness in meters (`> 0`).
        thickness_m: f64,
        /// Elastic slab material specification.
        material: StructuralMaterialSpec,
    },
    /// Independent structural load case with nodal forces, distributed member loads, and gravity.
    StructuralLoadCase {
        /// Human-readable load case name.
        name: String,
        /// Concentrated nodal forces and moments referencing PIG structural nodes.
        #[serde(default)]
        nodal_loads: Vec<PigNodalLoad>,
        /// Uniform distributed member loads referencing PIG beam/column nodes.
        #[serde(default)]
        beam_loads: Vec<PigBeamDistributedLoad>,
        /// Optional uniform gravitational acceleration vector `[gx, gy, gz]` in `m/s^2`.
        #[serde(default)]
        gravity_m_s2: Option<[f64; 3]>,
        /// Scalar multiplier applied to all loads in this case (default `1.0`).
        #[serde(default = "default_one")]
        load_factor: f64,
        /// Run P-Delta geometric nonlinear analysis in addition to linear static (default `true`).
        #[serde(default = "default_true")]
        pdelta: bool,
    },
    /// Structural design code pack selection and drift threshold.
    StructuralCodePack {
        /// Built-in pack identifier (`"iso-baseline"`, `"eurocode-generic"`, `"aci-generic"`).
        #[serde(default)]
        pack_id: Option<String>,
        /// Optional explicit JSON-deserialized [`DesignCodePack`] overriding `pack_id`.
        #[serde(default)]
        custom_pack: Option<DesignCodePack>,
        /// Optional global horizontal inter-story drift ratio limit (`delta_horiz / height`).
        #[serde(default)]
        max_drift_ratio: Option<f64>,
    },
    /// Global electrical power-system base MVA, frequency, and solver options.
    ElectricalNetworkConfig {
        /// Network or study title.
        name: String,
        /// Three-phase system apparent power base in MVA (`> 0`).
        #[serde(default = "default_base_mva")]
        base_mva: f64,
        /// Nominal system frequency in Hz (`> 0`).
        #[serde(default = "default_freq_hz")]
        freq_hz: f64,
        /// Maximum Newton-Raphson iterations.
        #[serde(default = "default_pf_iters")]
        max_iterations: usize,
        /// Optional per-unit power mismatch convergence tolerance override.
        #[serde(default)]
        tolerance_pu: Option<f64>,
        /// Enforce generator `Q_min..=Q_max` reactive limits during power flow.
        #[serde(default = "default_true")]
        enforce_q_limits: bool,
        /// IEC 60909 Table 1 equivalent voltage factor `c`.
        #[serde(default)]
        voltage_factor: ElectricalVoltageFactor,
    },
    /// Electrical switchgear panel or distribution bus with voltage limits, fault rating, and load.
    ElectricalPanel {
        /// Bus classification (`Slack`, `Pv`, or `Pq`).
        kind: BusKind,
        /// Nominal line-to-line voltage base in kV (`> 0`).
        base_kv: f64,
        /// Initial/setpoint voltage magnitude in per-unit (`> 0`).
        #[serde(default = "default_one")]
        v_mag_pu: f64,
        /// Initial voltage phase angle in radians.
        #[serde(default)]
        v_ang_rad: f64,
        /// Minimum allowable steady-state voltage in per-unit (`> 0`).
        #[serde(default = "default_v_min")]
        v_min_pu: f64,
        /// Maximum allowable steady-state voltage in per-unit (`>= v_min_pu`).
        #[serde(default = "default_v_max")]
        v_max_pu: f64,
        /// Shunt conductance to ground in per-unit on system base.
        #[serde(default)]
        shunt_g_pu: f64,
        /// Shunt susceptance to ground in per-unit on system base.
        #[serde(default)]
        shunt_b_pu: f64,
        /// Attached active power demand in MW.
        #[serde(default)]
        load_mw: f64,
        /// Attached reactive power demand in Mvar.
        #[serde(default)]
        load_mvar: f64,
        /// Load diversity multiplier (`> 0`).
        #[serde(default = "default_one")]
        diversity_factor: f64,
        /// Optional switchgear symmetrical breaking capacity `I_cu` in kA (`> 0`).
        #[serde(default)]
        breaking_capacity_ka: Option<f64>,
        /// Optional attached generator or grid source impedance model.
        #[serde(default)]
        generator: Option<ElectricalGeneratorSpec>,
    },
    /// Two-winding power transformer connecting `from_panel` to `to_panel`.
    ElectricalTransformer {
        /// Primary/tap-side [`PigPhysicsSpec::ElectricalPanel`] [`NodeId`].
        from_panel: NodeId,
        /// Secondary [`PigPhysicsSpec::ElectricalPanel`] [`NodeId`].
        to_panel: NodeId,
        /// Positive-sequence resistance in per-unit on system MVA base.
        r_pu: f64,
        /// Positive-sequence leakage reactance in per-unit on system MVA base.
        x_pu: f64,
        /// Optional zero-sequence resistance in per-unit (defaults to `r_pu`).
        #[serde(default)]
        r0_pu: Option<f64>,
        /// Optional zero-sequence reactance in per-unit (defaults to `x_pu`).
        #[serde(default)]
        x0_pu: Option<f64>,
        /// Off-nominal turns ratio (`> 0`).
        #[serde(default = "default_one")]
        tap_ratio: f64,
        /// Phase-shift angle in radians.
        #[serde(default)]
        phase_shift_rad: f64,
        /// Continuous thermal rating in MVA (`0.0` indicates unrated).
        rating_mva: f64,
        /// IEC 60076 vector group (e.g. `"Dyn11"` or `"YNyn0"`).
        #[serde(default = "default_vector_group")]
        vector_group: String,
        /// Whether this transformer is energized and in service.
        #[serde(default = "default_true")]
        in_service: bool,
    },
    /// Distribution feeder or cable circuit connecting `from_panel` to `to_panel`.
    ElectricalCircuit {
        /// Sending-end [`PigPhysicsSpec::ElectricalPanel`] [`NodeId`].
        from_panel: NodeId,
        /// Receiving-end [`PigPhysicsSpec::ElectricalPanel`] [`NodeId`].
        to_panel: NodeId,
        /// One-way circuit route length in meters (`>= 0`).
        length_m: f64,
        /// Optional explicit cable catalog specification; overrides `cable_code`.
        #[serde(default)]
        cable_spec: Option<CableSpec>,
        /// Optional cable code in [`electr::protect::CableCatalog::iec_standard`].
        #[serde(default)]
        cable_code: Option<String>,
        /// Number of parallel cable runs per phase (`>= 1`).
        #[serde(default = "default_one_usize")]
        n_parallel: usize,
        /// `true` for balanced three-phase circuits, `false` for single-phase.
        #[serde(default = "default_true")]
        is_three_phase: bool,
        /// Load power factor `cos(phi)` in `(0, 1]`.
        #[serde(default = "default_cos_phi")]
        cos_phi: f64,
        /// Ambient temperature correction factor `k_temp` (`> 0`).
        #[serde(default = "default_one")]
        k_temp: f64,
        /// Grouping/bundling correction factor `k_group` in `(0, 1]`.
        #[serde(default = "default_one")]
        k_group: f64,
        /// Maximum allowable steady-state voltage drop in percent `(0, 100]`.
        #[serde(default = "default_max_vdrop")]
        max_v_drop_pct: f64,
        /// Reference IEC 60364-5-52 installation method.
        #[serde(default)]
        installation: InstallationMethod,
        /// Optional protective device clearing time in seconds for adiabatic thermal check.
        #[serde(default)]
        t_clear_s: Option<f64>,
        /// Optional design current override in Amperes (`None` derives current from power flow).
        #[serde(default)]
        design_current_a: Option<f64>,
        /// Optional explicit positive-sequence resistance in per-unit (overrides cable derivation).
        #[serde(default)]
        r_pu: Option<f64>,
        /// Optional explicit positive-sequence reactance in per-unit (overrides cable derivation).
        #[serde(default)]
        x_pu: Option<f64>,
        /// Total line charging susceptance in per-unit.
        #[serde(default)]
        b_charging_pu: f64,
        /// Optional zero-sequence resistance in per-unit (defaults to `r_pu`).
        #[serde(default)]
        r0_pu: Option<f64>,
        /// Optional zero-sequence reactance in per-unit (defaults to `3 * x_pu`).
        #[serde(default)]
        x0_pu: Option<f64>,
        /// Optional thermal rating override in MVA (`None` derives from cable ampacity or unrated).
        #[serde(default)]
        rating_mva: Option<f64>,
        /// Whether this circuit is closed and energized.
        #[serde(default = "default_true")]
        in_service: bool,
    },
    /// Standalone constant-power electrical load connected to an electrical panel.
    ElectricalLoad {
        /// Target [`PigPhysicsSpec::ElectricalPanel`] [`NodeId`].
        panel: NodeId,
        /// Nominal active power demand in MW.
        p_mw: f64,
        /// Nominal reactive power demand in Mvar.
        q_mvar: f64,
        /// Positive diversity/coincidence multiplier (`> 0`).
        #[serde(default = "default_one")]
        diversity_factor: f64,
    },
    /// Site climate conditions and optional OTTV/RTTV building envelope compliance config.
    MepClimate {
        /// ASHRAE RTS solar, CTS/RTF, and design-day climate parameters.
        #[serde(default)]
        rts_config: Box<RtsConfig>,
        /// Optional OTTV/RTTV envelope compliance rules.
        #[serde(default)]
        ottv_config: Option<Box<OttvConfig>>,
    },
    /// Conditioned MEP thermal zone evaluated with RTS cooling/heating and optional OTTV.
    MepThermalZone {
        /// Canonical `mepr-thermal` zone definition.
        zone: Box<ThermalZone>,
        /// Optional [`PigPhysicsSpec::MepClimate`] [`NodeId`] governing this zone.
        #[serde(default)]
        climate_node: Option<NodeId>,
        /// Optional installed cooling capacity threshold in Watts (`W`).
        #[serde(default)]
        max_cooling_load_w: Option<f64>,
        /// Optional installed heating capacity threshold in Watts (`W`).
        #[serde(default)]
        max_heating_load_w: Option<f64>,
        /// Evaluate OTTV/RTTV when climate defines `ottv_config` and wall area `> 0`.
        #[serde(default = "default_true")]
        check_ottv: bool,
    },
    /// Global hydraulic fluid properties and default pressure/velocity limits for MEP piping.
    MepFluidConfig {
        /// Optional fluid thermophysical specification (defaults to water at 20 C).
        #[serde(default)]
        fluid: Option<FluidSpec>,
        /// Maximum GGA Newton iterations (`>= 1`).
        #[serde(default = "default_gga_iters")]
        max_iterations: usize,
        /// Default minimum required gauge pressure at junctions in Pa.
        #[serde(default)]
        min_pressure_pa: Option<f64>,
        /// Default maximum allowable flow velocity in pipes in `m/s`.
        #[serde(default)]
        max_velocity_m_s: Option<f64>,
    },
    /// Pressurized piping junction, reservoir, or tank node.
    MepPipeNode {
        /// Optional owning [`PigPhysicsSpec::MepSprinklerSystem`] [`NodeId`] (`None` = general MEP hydraulics).
        #[serde(default)]
        system: Option<NodeId>,
        /// Node hydraulic type and parameters.
        kind: MepPipeNodeKindDto,
        /// Optional per-node minimum required gauge pressure in Pa.
        #[serde(default)]
        min_pressure_pa: Option<f64>,
    },
    /// Pressurized pipe, booster pump, or valve link connecting two [`PigPhysicsSpec::MepPipeNode`]s.
    MepPipeLink {
        /// Optional owning [`PigPhysicsSpec::MepSprinklerSystem`] [`NodeId`] (`None` = general MEP hydraulics).
        #[serde(default)]
        system: Option<NodeId>,
        /// Upstream [`PigPhysicsSpec::MepPipeNode`] [`NodeId`].
        from_node: NodeId,
        /// Downstream [`PigPhysicsSpec::MepPipeNode`] [`NodeId`].
        to_node: NodeId,
        /// Link hydraulic parameters.
        kind: MepPipeLinkKindDto,
        /// Optional per-link maximum allowable velocity magnitude in `m/s`.
        #[serde(default)]
        max_velocity_m_s: Option<f64>,
    },
    /// Active fire sprinkler head attached to a piping junction node.
    MepSprinklerHead {
        /// Optional owning [`PigPhysicsSpec::MepSprinklerSystem`] [`NodeId`].
        #[serde(default)]
        system: Option<NodeId>,
        /// Junction [`PigPhysicsSpec::MepPipeNode`] [`NodeId`] where this head discharges.
        pipe_node: NodeId,
        /// Metric K-factor in `L / (min * bar^0.5)`.
        k_factor_metric: f64,
        /// Floor coverage area per head in `m^2`.
        coverage_area_m2: f64,
        /// Head-specific minimum operating gauge pressure in `bar`.
        min_pressure_bar: f64,
    },
    /// Hydraulically coupled fire sprinkler remote-area system and water supply specification.
    MepSprinklerSystem {
        /// Water supply [`PigPhysicsSpec::MepPipeNode`] [`NodeId`].
        supply_node: NodeId,
        /// Optional candidate total supply hydraulic head in meters to evaluate directly.
        #[serde(default)]
        supply_head_m: Option<f64>,
        /// Optional built-in hazard class identifier (`"light_hazard"`, `"ordinary_hazard_2"`, etc.).
        #[serde(default)]
        hazard_class_id: Option<String>,
        /// Optional explicit [`HazardClassSpec`] overriding `hazard_class_id`.
        #[serde(default)]
        custom_hazard: Option<HazardClassSpec>,
        /// Optional junction [`PigPhysicsSpec::MepPipeNode`] [`NodeId`] carrying hose stream allowance.
        #[serde(default)]
        hose_allowance_node: Option<NodeId>,
        /// Optional explicit list of pipe node [`NodeId`]s belonging to this system.
        #[serde(default)]
        pipe_nodes: Vec<NodeId>,
        /// Optional explicit list of pipe link [`NodeId`]s belonging to this system.
        #[serde(default)]
        pipe_links: Vec<NodeId>,
        /// Optional explicit list of sprinkler head [`NodeId`]s belonging to this system.
        #[serde(default)]
        heads: Vec<NodeId>,
        /// Optional fire-water fluid properties override.
        #[serde(default)]
        fluid: Option<FluidSpec>,
    },
    /// Supply HVAC duct tree section for equal-friction or static-regain sizing (`mepr::duct`).
    MepDuctSection {
        /// Unique section identifier within the supply duct tree.
        section_id: String,
        /// Optional upstream parent section identifier (`None` for the AHU root trunk).
        #[serde(default)]
        parent_id: Option<String>,
        /// Terminal diffuser volumetric airflow discharged at the downstream end (`m^3/s`, `>= 0`).
        #[serde(default)]
        terminal_airflow_m3_s: f64,
        /// Straight duct length in meters (`>= 0`).
        length_m: f64,
        /// Explicit local fitting loss coefficients `C_0` (`>= 0`).
        #[serde(default)]
        local_loss_coeffs: Vec<f64>,
        /// Typed ASHRAE / EN 13779 duct fittings whose resolved `zeta` values sum into losses.
        #[serde(default)]
        fittings: Vec<DuctFittingSpec>,
        /// Optional rectangular aspect ratio `width_m / height_m` (`None` sizes a circular duct).
        #[serde(default)]
        aspect_ratio: Option<f64>,
        /// Optional section-specific maximum air velocity ceiling in `m/s`.
        #[serde(default)]
        max_velocity_m_s: Option<f64>,
        /// Downstream terminal diffuser, grille, or VAV box static pressure drop in pascals (`>= 0`).
        #[serde(default)]
        terminal_pressure_drop_pa: f64,
    },
    /// Port-based MEP plant equipment (AHU, chiller, pump, boiler, switchgear) with typed ports.
    MepEquipment {
        /// Equipment tag unique within the project (e.g. `"AHU-01"`, `"CH-01"`).
        equipment_tag: String,
        /// Discipline equipment class label (e.g. `"ahu"`, `"chiller"`, `"pump"`, `"panel"`).
        category: String,
        /// Typed physical connection ports declared on this equipment.
        #[serde(default)]
        ports: Vec<MepPortSpec>,
        /// Explicit port-to-port connections linking this equipment to adjacent PIG nodes.
        #[serde(default)]
        connections: Vec<MepPortConnection>,
        /// Optional rated electrical input power in kilowatts (`>= 0`).
        #[serde(default)]
        rated_power_kw: Option<f64>,
        /// Optional nominal design fluid or air volumetric flow rate in `m^3/s` (`>= 0`).
        #[serde(default)]
        design_flow_m3_s: Option<f64>,
    },
    /// Sanitary or domestic water plumbing fixture carrying WSFU / EN 806-3 loading units.
    MepPlumbingFixture {
        /// Fixture tag or mark (e.g. `"WC-01"`, `"LAV-02"`).
        fixture_tag: String,
        /// Optional connected [`PigPhysicsSpec::MepPipeNode`] [`NodeId`].
        #[serde(default)]
        pipe_node: Option<NodeId>,
        /// Domestic water or drainage system served by this fixture.
        #[serde(default)]
        system: MepSystemKind,
        /// Fixture loading value per unit (IPC 2024 WSFU or EN 806-3 LU, `>= 0`).
        wsfu_or_lu: f64,
        /// Governing fixture-unit simultaneous-demand conversion standard.
        #[serde(default)]
        standard: FixtureSizingStandard,
        /// Number of identical fixtures grouped on this node (default `1`).
        #[serde(default = "default_one_usize")]
        quantity: usize,
        /// Optional minimum required residual gauge pressure at the fixture inlet in pascals (`Pa`).
        #[serde(default)]
        min_pressure_pa: Option<f64>,
        /// Typed physical connection ports on this fixture.
        #[serde(default)]
        ports: Vec<MepPortSpec>,
    },
    /// Seismic modal response-spectrum analysis configuration (Eurocode 8 / ASCE 7, SRSS / CQC).
    StructuralResponseSpectrum {
        /// Horizontal design or elastic acceleration response spectrum.
        spectrum: DesignSpectrumSpec,
        /// Seismic excitation direction vector `[dx, dy, dz]`.
        direction: [f64; 3],
        /// Modal response combination rule (`Srss` or `Cqc`).
        combination: ModalCombinationRuleSpec,
        /// Optional maximum allowable combined base shear magnitude in kN.
        #[serde(default)]
        max_base_shear_kn: Option<f64>,
        /// Optional minimum required cumulative effective modal mass ratio (defaults to `0.90`).
        #[serde(default)]
        min_effective_mass_ratio: Option<f64>,
    },
    /// Displacement-controlled nonlinear inelastic plastic-hinge pushover analysis specification.
    StructuralPushover {
        /// Control structural node key (matching [`PigNode::name`] or numeric [`NodeId`]).
        control_node_key: String,
        /// Local DOF index (`0..6` for `[ux, uy, uz, rx, ry, rz]`) on the control node.
        control_dof: usize,
        /// Target control-node displacement in meters (or radians for rotational DOFs).
        target_displacement_m: f64,
        /// Initial number of equal displacement increments (`>= 1`).
        initial_steps: usize,
        /// Reference invariant lateral load pattern entries.
        lateral_loads: Vec<PushoverLateralLoadSpec>,
        /// Concentrated flexural plastic hinges assigned to structural members.
        hinges: Vec<PushoverHingeSpec>,
        /// Optional maximum allowable equivalent SDOF displacement ductility demand `mu`.
        #[serde(default)]
        max_ductility_demand: Option<f64>,
    },
    /// Isolated rectangular shallow footing geotechnical and punching shear check specification.
    StructuralShallowFoundation {
        /// Footing width `B_x` along global `X` in meters (`> 0`).
        width_bx_m: f64,
        /// Footing length `L_y` along global `Y` in meters (`> 0`).
        length_ly_m: f64,
        /// Footing slab thickness `h` in meters (`> 0`).
        thickness_h_m: f64,
        /// Embedment depth `D_f` from ground surface to footing base in meters (`>= 0`).
        embedment_d_m: f64,
        /// Supported column dimension `c_x` along `X` in meters (`0 < c_x <= width_bx_m`).
        column_cx_m: f64,
        /// Supported column dimension `c_y` along `Y` in meters (`0 < c_y <= length_ly_m`).
        column_cy_m: f64,
        /// Effective slab flexural/shear depth `d` in meters (`0 < d < thickness_h_m`).
        effective_depth_d_m: f64,
        /// Effective soil cohesion `c'` (or undrained shear strength `c_u` when `phi = 0`) in kPa (`>= 0`).
        cohesion_kpa: f64,
        /// Effective soil internal friction angle `phi'` in degrees (`0 <= phi < 85`).
        friction_angle_deg: f64,
        /// Effective soil unit weight `gamma` in `kN/m^3` (`> 0`).
        unit_weight_kn_m3: f64,
        /// Footing-base to soil sliding friction coefficient `mu` (`>= 0`).
        base_friction_coeff: f64,
        /// Global bearing safety factor `FS` applied to `q_ult` (`> 0`).
        bearing_safety_factor: f64,
        /// Factored vertical axial load `N` at top of footing in kN (compression positive).
        axial_n_kn: f64,
        /// Factored horizontal shear force `V_x` at top of footing along `+X` in kN.
        #[serde(default)]
        shear_vx_kn: f64,
        /// Factored horizontal shear force `V_y` at top of footing along `+Y` in kN.
        #[serde(default)]
        shear_vy_kn: f64,
        /// Factored bending moment `M_x` at top of footing about `+X` in `kN*m`.
        #[serde(default)]
        moment_mx_knm: f64,
        /// Factored bending moment `M_y` at top of footing about `+Y` in `kN*m`.
        #[serde(default)]
        moment_my_knm: f64,
        /// Characteristic concrete cylinder compressive strength `f_ck` / `f'_c` in MPa (`> 0`).
        fck_mpa: f64,
        /// Optional built-in design code pack override (`"eurocode-generic"`, `"aci-generic"`, etc.).
        #[serde(default)]
        code_pack_id: Option<String>,
    },
    /// Rigid-cap pile group foundation check specification.
    StructuralPileFoundation {
        /// Plan coordinates `[x_m, y_m]` of each pile relative to the pile-cap load reference point.
        piles: Vec<[f64; 2]>,
        /// Single-pile design axial compression capacity in kN (`> 0`).
        axial_capacity_kn: f64,
        /// Single-pile design axial tension (uplift) capacity in kN (`>= 0`).
        tension_capacity_kn: f64,
        /// Single-pile design lateral shear capacity in kN (`> 0`).
        lateral_capacity_kn: f64,
        /// Single-pile elastic axial stiffness `k_p` in `kN/m` (`> 0`).
        pile_axial_stiffness_kn_m: f64,
        /// Pile group efficiency factor `eta_g` in `(0, 1]`.
        group_efficiency: f64,
        /// Factored vertical axial load `N` on the pile cap in kN (compression positive).
        axial_n_kn: f64,
        /// Factored horizontal shear `V_x` along `+X` in kN.
        #[serde(default)]
        shear_vx_kn: f64,
        /// Factored horizontal shear `V_y` along `+Y` in kN.
        #[serde(default)]
        shear_vy_kn: f64,
        /// Factored bending moment `M_x` about `+X` in `kN*m`.
        #[serde(default)]
        moment_mx_knm: f64,
        /// Factored bending moment `M_y` about `+Y` in `kN*m`.
        #[serde(default)]
        moment_my_knm: f64,
    },
    /// ISO 52016-1 8760-hour annual multi-node RC thermal simulation configuration.
    MepAnnualThermalConfig {
        /// Indoor sensible heating setpoint temperature in degrees Celsius (default `20.0`).
        #[serde(default = "default_heating_setpoint_c")]
        heating_setpoint_c: f64,
        /// Indoor sensible cooling setpoint temperature in degrees Celsius (default `27.0`).
        #[serde(default = "default_cooling_setpoint_c")]
        cooling_setpoint_c: f64,
        /// Number of warmup days simulated prior to recording annual totals (default `7`).
        #[serde(default = "default_warmup_days")]
        warmup_days: usize,
        /// Undisturbed deep ground boundary temperature in degrees Celsius (default `10.0`).
        #[serde(default = "default_ground_temp_c")]
        ground_temp_c: f64,
        /// Optional raw EnergyPlus Weather (EPW) text content.
        #[serde(default)]
        epw_content: Option<String>,
        /// Optional raw TMY3 CSV text content (used when `epw_content` is `None`).
        #[serde(default)]
        tmy3_content: Option<String>,
        /// Optional maximum allowable annual heating energy demand per zone in `kWh`.
        #[serde(default)]
        max_annual_heating_kwh: Option<f64>,
        /// Optional maximum allowable annual cooling energy demand per zone in `kWh`.
        #[serde(default)]
        max_annual_cooling_kwh: Option<f64>,
    },
    /// Perez-sky annual daylight autonomy (`sDA` / `ASE`) evaluation zone specification.
    MepDaylightZone {
        /// Rectangular room interior dimensions `[width_x_m, depth_y_m, height_z_m]` in meters.
        room_dims_m: [f64; 3],
        /// Workplane horizontal illuminance sensor coordinates `[x_m, y_m, z_m]` in room-local meters.
        sensors: Vec<[f64; 3]>,
        /// First occupied hour of day inclusive (`1..=24`, default `8`).
        #[serde(default = "default_occupied_start_hour")]
        occupied_start_hour: u8,
        /// Last occupied hour of day inclusive (`1..=24`, default `18`).
        #[serde(default = "default_occupied_end_hour")]
        occupied_end_hour: u8,
        /// Optional minimum required Spatial Daylight Autonomy (`sDA`) in percent (defaults to `55.0`).
        #[serde(default)]
        min_sda_percent: Option<f64>,
        /// Optional maximum allowable Annual Sunlight Exposure (`ASE`) in percent (defaults to `10.0`).
        #[serde(default)]
        max_ase_percent: Option<f64>,
    },
    /// ISO 3382-1/2 octave-band room acoustics and IEC 60268-16 STI evaluation room.
    MepAcousticRoom {
        /// Enclosed room air volume in cubic meters (`> 0`).
        volume_m3: f64,
        /// Bounding room surfaces with areas, absorption spectra, and Fitzroy axis orientations.
        surfaces: Vec<AcousticSurfaceSpec>,
        /// Air sound energy attenuation coefficient `m` in `m^-1` for 6 octave bands (`>= 0`).
        #[serde(default)]
        air_absorption_m: [f64; 6],
        /// Ambient background noise sound pressure level in dB for 6 octave bands.
        background_noise_db: [f64; 6],
        /// Sound source power level `L_w` in dB re `1e-12 W` for 6 octave bands.
        source_power_db: [f64; 6],
        /// Source-to-listener distance in meters (`> 0`).
        listener_distance_m: f64,
        /// Optional maximum allowable mid-frequency reverberation time (`RT60`) in seconds.
        #[serde(default)]
        max_rt60_s: Option<f64>,
        /// Optional minimum required IEC 60268-16 Speech Transmission Index (`STI`, `0.0..=1.0`).
        #[serde(default)]
        min_sti: Option<f64>,
    },
}

impl PigPhysicsSpec {
    /// Serializes this physics specification into a [`NodePayload::CustomJson`] payload.
    pub fn to_payload(&self) -> Result<NodePayload, PigError> {
        Ok(NodePayload::CustomJson(serde_json::to_value(self)?))
    }
}

/// Attempts to parse a [`PigPhysicsSpec`] from a [`PigNode`]'s [`NodePayload::CustomJson`].
///
/// Returns `Ok(None)` for non-`CustomJson` payloads or JSON objects without a `"pig_domain"` tag.
/// Returns `Err` when a `"pig_domain"` tag is present but deserialization fails.
pub fn parse_physics_spec(node: &PigNode) -> Result<Option<PigPhysicsSpec>, PigError> {
    let NodePayload::CustomJson(value) = &node.payload else {
        return Ok(None);
    };
    let Some(obj) = value.as_object() else {
        return Ok(None);
    };
    if !obj.contains_key("pig_domain") {
        return Ok(None);
    }
    let spec = PigPhysicsSpec::deserialize(value)?;
    Ok(Some(spec))
}

/// Records `node.id`, all `node.inputs`, and all datum/host target [`NodeId`]s referenced in
/// `node.anchors` into `out` for scoped verification invalidation.
pub fn collect_anchor_target_ids(node: &PigNode, out: &mut BTreeSet<NodeId>) {
    out.insert(node.id);
    out.extend(node.inputs.iter().copied());
    for anchor in &node.anchors {
        match *anchor {
            DatumAnchor::GridLine { grid_id, .. } => {
                out.insert(grid_id);
            }
            DatumAnchor::GridIntersection {
                grid_u,
                grid_v,
                level,
            } => {
                out.insert(grid_u);
                out.insert(grid_v);
                out.insert(level);
            }
            DatumAnchor::LevelDatum { level_id, .. } => {
                out.insert(level_id);
            }
            DatumAnchor::CenterlineParam { host_id, .. }
            | DatumAnchor::FaceAnchor { host_id, .. } => {
                out.insert(host_id);
            }
            DatumAnchor::OpeningAnchor { .. } => {}
        }
    }
}

/// Resolves the elevation in meters of a [`NodePayload::Level`] node in `snapshot`.
pub fn resolve_level_elevation(snapshot: &PigSnapshot, level_id: NodeId) -> Result<f64, PigError> {
    let node = snapshot
        .nodes
        .get(&level_id)
        .ok_or(PigError::NodeNotFound(level_id))?;
    match &node.payload {
        NodePayload::Level { elevation_m, .. } if elevation_m.is_finite() => Ok(*elevation_m),
        NodePayload::Level { elevation_m, .. } => Err(PigError::InvalidParameter(format!(
            "level node {level_id} elevation_m is non-finite: {elevation_m}"
        ))),
        _ => Err(PigError::InvalidParameter(format!(
            "node {level_id} is not a Level datum payload"
        ))),
    }
}

/// Resolves the 2D `[x, y]` intersection of two non-parallel [`NodePayload::GridAxis`] nodes.
pub fn resolve_grid_intersection_xy(
    snapshot: &PigSnapshot,
    grid_u: NodeId,
    grid_v: NodeId,
) -> Result<[f64; 2], PigError> {
    let (a0, a1) = extract_grid_axis(snapshot, grid_u)?;
    let (b0, b1) = extract_grid_axis(snapshot, grid_v)?;

    let r = [a1[0] - a0[0], a1[1] - a0[1]];
    let s = [b1[0] - b0[0], b1[1] - b0[1]];
    let r_len = r[0].hypot(r[1]);
    let s_len = s[0].hypot(s[1]);
    if !r_len.is_finite() || r_len <= GEOM_TOL {
        return Err(PigError::InvalidParameter(format!(
            "grid axis node {grid_u} has degenerate zero length"
        )));
    }
    if !s_len.is_finite() || s_len <= GEOM_TOL {
        return Err(PigError::InvalidParameter(format!(
            "grid axis node {grid_v} has degenerate zero length"
        )));
    }

    let denom = r[0] * s[1] - r[1] * s[0];
    if !denom.is_finite() || denom.abs() <= PARALLEL_TOL * r_len * s_len {
        return Err(PigError::InvalidParameter(format!(
            "grid axes {grid_u} and {grid_v} are parallel or collinear"
        )));
    }

    let qp = [b0[0] - a0[0], b0[1] - a0[1]];
    let t = (qp[0] * s[1] - qp[1] * s[0]) / denom;
    let xy = [a0[0] + t * r[0], a0[1] + t * r[1]];
    if !xy[0].is_finite() || !xy[1].is_finite() {
        return Err(PigError::InvalidParameter(format!(
            "grid intersection ({grid_u}, {grid_v}) produced non-finite coordinates"
        )));
    }
    Ok(xy)
}

/// Resolves the 3D `[x, y, z]` intersection of two [`NodePayload::GridAxis`] nodes and a
/// [`NodePayload::Level`] node.
pub fn resolve_grid_intersection_xyz(
    snapshot: &PigSnapshot,
    grid_u: NodeId,
    grid_v: NodeId,
    level_id: NodeId,
) -> Result<[f64; 3], PigError> {
    let [x, y] = resolve_grid_intersection_xy(snapshot, grid_u, grid_v)?;
    let z = resolve_level_elevation(snapshot, level_id)?;
    Ok([x, y, z])
}

/// Resolves 3D coordinates `[x, y, z]` in meters for `node`, preferring `explicit_coords` and
/// falling back to semantic [`DatumAnchor`]s (`GridIntersection`, `GridLine` + `LevelDatum`).
pub fn resolve_node_position(
    snapshot: &PigSnapshot,
    node: &PigNode,
    explicit_coords: Option<[f64; 3]>,
) -> Result<[f64; 3], PigError> {
    if let Some(coords) = explicit_coords {
        if !coords.iter().all(|v| v.is_finite()) {
            return Err(PigError::InvalidParameter(format!(
                "node {} has non-finite coordinates",
                node.id
            )));
        }
        return Ok(coords);
    }

    let mut grid_xyz: Option<[f64; 3]> = None;
    let mut line_xy: Option<[f64; 2]> = None;
    let mut level_z: Option<f64> = None;

    for anchor in &node.anchors {
        match *anchor {
            DatumAnchor::GridIntersection {
                grid_u,
                grid_v,
                level,
            } if grid_xyz.is_none() => {
                grid_xyz = Some(resolve_grid_intersection_xyz(
                    snapshot, grid_u, grid_v, level,
                )?);
            }
            DatumAnchor::LevelDatum {
                level_id,
                elevation_offset_m,
            } if level_z.is_none() => {
                let base = resolve_level_elevation(snapshot, level_id)?;
                level_z = Some(base + elevation_offset_m);
            }
            DatumAnchor::GridLine { grid_id, offset_m } if line_xy.is_none() => {
                line_xy = Some(resolve_grid_line_offset_xy(snapshot, grid_id, offset_m)?);
            }
            _ => {}
        }
    }

    if let Some([x, y, z_grid]) = grid_xyz {
        return Ok([x, y, level_z.unwrap_or(z_grid)]);
    }
    if let (Some([x, y]), Some(z)) = (line_xy, level_z) {
        return Ok([x, y, z]);
    }

    Err(PigError::InvalidParameter(format!(
        "node {} lacks explicit coords_m and a resolvable GridIntersection or GridLine+LevelDatum anchor",
        node.id
    )))
}

/// Resolves scalar vertical elevation `z` in meters for `node`, preferring `explicit_elevation`
/// and falling back to `LevelDatum` or `GridIntersection` anchors.
pub fn resolve_node_elevation(
    snapshot: &PigSnapshot,
    node: &PigNode,
    explicit_elevation: Option<f64>,
) -> Result<f64, PigError> {
    if let Some(elev) = explicit_elevation {
        if !elev.is_finite() {
            return Err(PigError::InvalidParameter(format!(
                "node {} has non-finite elevation {elev}",
                node.id
            )));
        }
        return Ok(elev);
    }

    for anchor in &node.anchors {
        match *anchor {
            DatumAnchor::LevelDatum {
                level_id,
                elevation_offset_m,
            } => {
                return Ok(resolve_level_elevation(snapshot, level_id)? + elevation_offset_m);
            }
            DatumAnchor::GridIntersection { level, .. } => {
                return resolve_level_elevation(snapshot, level);
            }
            _ => {}
        }
    }

    Err(PigError::InvalidParameter(format!(
        "node {} lacks explicit elevation_m and a LevelDatum or GridIntersection anchor",
        node.id
    )))
}

pub(crate) fn derive_cable_line_pu(
    network: &PowerNetwork,
    base_kv: f64,
    length_m: f64,
    cable: &CableSpec,
    n_parallel: usize,
) -> Result<(f64, f64), PigError> {
    if n_parallel == 0 {
        return Err(PigError::InvalidParameter(
            "electrical circuit n_parallel must be >= 1".to_owned(),
        ));
    }
    let scale = (length_m * 1.0e-3) / (n_parallel as f64);
    let r_ohm = cable.r_ohm_per_km * scale;
    let x_ohm = cable.x_ohm_per_km * scale;
    let z_pu = network.z_to_pu(electr::core::Complex64::new(r_ohm, x_ohm), base_kv);
    Ok((z_pu.re, z_pu.im))
}

fn extract_grid_axis(
    snapshot: &PigSnapshot,
    grid_id: NodeId,
) -> Result<([f64; 2], [f64; 2]), PigError> {
    let node = snapshot
        .nodes
        .get(&grid_id)
        .ok_or(PigError::NodeNotFound(grid_id))?;
    match &node.payload {
        NodePayload::GridAxis { start, end, .. } => {
            if !start.iter().chain(end.iter()).all(|v| v.is_finite()) {
                return Err(PigError::InvalidParameter(format!(
                    "grid axis node {grid_id} contains non-finite endpoints"
                )));
            }
            Ok((*start, *end))
        }
        _ => Err(PigError::InvalidParameter(format!(
            "node {grid_id} is not a GridAxis datum payload"
        ))),
    }
}

fn resolve_grid_line_offset_xy(
    snapshot: &PigSnapshot,
    grid_id: NodeId,
    offset_m: f64,
) -> Result<[f64; 2], PigError> {
    let (start, end) = extract_grid_axis(snapshot, grid_id)?;
    let dx = end[0] - start[0];
    let dy = end[1] - start[1];
    let len = dx.hypot(dy);
    if !len.is_finite() || len <= GEOM_TOL {
        return Err(PigError::InvalidParameter(format!(
            "grid axis node {grid_id} has degenerate zero length"
        )));
    }
    let nx = -dy / len;
    let ny = dx / len;
    let mid = [0.5 * (start[0] + end[0]), 0.5 * (start[1] + end[1])];
    Ok([mid[0] + offset_m * nx, mid[1] + offset_m * ny])
}
