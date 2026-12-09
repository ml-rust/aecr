//! Typed parametric family catalog, type-driven propagation, reusable element groups, and multi-storey copy.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::bim_context::{NodeBimMeta, NodePhase, PhaseDefinition, phases_overlap};
use crate::command::{Command, CommandBus, CommandRecord};
use crate::datum::DatumAnchor;
use crate::error::PigError;
use crate::graph::{NodeKind, NodePayload, PigNode};
use crate::ids::{ActorId, ContentHash, ElementGuid, NodeId, RevisionId};
use crate::physics::schema::{MepPortDirection, MepPortSpec, MepSystemKind};
use crate::sketch_family::{ConstraintSketch2D, SketchFormOp};

/// Current supported schema version for `.aecrf` parametric family packages.
pub const CURRENT_AECRF_SCHEMA_VERSION: u32 = 1;

/// BIM discipline category for a parametric [`FamilyDefinition`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum FamilyCategory {
    /// Load-bearing or partition wall assembly.
    Wall,
    /// Hosted door assembly.
    Door,
    /// Hosted window assembly.
    Window,
    /// Vertical structural column.
    Column,
    /// Horizontal or sloped structural beam.
    Beam,
    /// Horizontal structural or architectural slab.
    Slab,
    /// Roof assembly.
    Roof,
    /// Suspended or monolithic ceiling assembly.
    Ceiling,
    /// Vertical circulation stair assembly.
    Stair,
    /// Accessible or vehicular sloped ramp assembly.
    Ramp,
    /// Guardrail, handrail, or glazed balustrade assembly.
    Railing,
    /// Vertical transport elevator car or shaft assembly.
    Elevator,
    /// Glazed curtain wall panel or mullion system.
    CurtainWall,
    /// Movable or built-in furniture element.
    Furniture,
    /// Foundation pad, pile cap, or substructure element.
    Foundation,
    /// Sitework, streetscape, or landscape planting element.
    SiteLandscape,
    /// Mechanical or electrical plant equipment assembly.
    Equipment,
    /// Sanitary or plumbing fixture.
    PlumbingFixture,
    /// Electrical luminaire or lighting fixture.
    LightingFixture,
    /// HVAC supply, return, or exhaust air terminal.
    HvacTerminal,
    /// Fire suppression, hose reel, or life-safety assembly.
    FireProtection,
    /// Uncategorized generic parametric model element.
    GenericModel,
}

impl FamilyCategory {
    /// Returns the canonical snake_case identifier for this category.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Wall => "wall",
            Self::Door => "door",
            Self::Window => "window",
            Self::Column => "column",
            Self::Beam => "beam",
            Self::Slab => "slab",
            Self::Roof => "roof",
            Self::Ceiling => "ceiling",
            Self::Stair => "stair",
            Self::Ramp => "ramp",
            Self::Railing => "railing",
            Self::Elevator => "elevator",
            Self::CurtainWall => "curtain_wall",
            Self::Furniture => "furniture",
            Self::Foundation => "foundation",
            Self::SiteLandscape => "site_landscape",
            Self::Equipment => "equipment",
            Self::PlumbingFixture => "plumbing_fixture",
            Self::LightingFixture => "lighting_fixture",
            Self::HvacTerminal => "hvac_terminal",
            Self::FireProtection => "fire_protection",
            Self::GenericModel => "generic_model",
        }
    }

    /// Returns a human-readable display label for this category.
    #[inline]
    pub const fn display_label(self) -> &'static str {
        match self {
            Self::Wall => "Wall",
            Self::Door => "Door",
            Self::Window => "Window",
            Self::Column => "Column",
            Self::Beam => "Beam",
            Self::Slab => "Slab",
            Self::Roof => "Roof",
            Self::Ceiling => "Ceiling",
            Self::Stair => "Stair",
            Self::Ramp => "Ramp",
            Self::Railing => "Railing",
            Self::Elevator => "Elevator",
            Self::CurtainWall => "Curtain Wall",
            Self::Furniture => "Furniture",
            Self::Foundation => "Foundation",
            Self::SiteLandscape => "Site & Landscape",
            Self::Equipment => "Equipment",
            Self::PlumbingFixture => "Plumbing Fixture",
            Self::LightingFixture => "Lighting Fixture",
            Self::HvacTerminal => "HVAC Terminal",
            Self::FireProtection => "Fire Protection",
            Self::GenericModel => "Generic Model",
        }
    }

    /// Returns the [`NodeKind`] used for backing [`PigNode`]s in this category.
    #[inline]
    pub const fn node_kind(self) -> NodeKind {
        match self {
            Self::Door | Self::Window => NodeKind::Opening,
            Self::Wall
            | Self::Column
            | Self::Beam
            | Self::Slab
            | Self::Roof
            | Self::Ceiling
            | Self::Stair
            | Self::Ramp
            | Self::Railing
            | Self::Elevator
            | Self::CurtainWall
            | Self::Furniture
            | Self::Foundation
            | Self::SiteLandscape
            | Self::Equipment
            | Self::PlumbingFixture
            | Self::LightingFixture
            | Self::HvacTerminal
            | Self::FireProtection
            | Self::GenericModel => NodeKind::SolidFeature,
        }
    }
}

/// Typed value domain for a family parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum FamilyParamKind {
    /// Linear dimension in meters.
    LengthM,
    /// Planar area in square meters.
    AreaM2,
    /// Integer count or discrete engineering rating.
    Count,
    /// Free-form text label or mark.
    Text,
    /// Material identifier string.
    Material,
    /// Boolean flag.
    Bool,
}

/// Typed value assigned to a family parameter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum FamilyParamValue {
    /// Linear dimension in meters.
    LengthM(f64),
    /// Planar area in square meters.
    AreaM2(f64),
    /// Integer count or discrete rating.
    Count(i64),
    /// Free-form text value.
    Text(String),
    /// Material identifier string.
    Material(String),
    /// Boolean value.
    Bool(bool),
}

impl FamilyParamValue {
    /// Returns the [`FamilyParamKind`] matching this value variant.
    #[inline]
    pub const fn kind(&self) -> FamilyParamKind {
        match self {
            Self::LengthM(_) => FamilyParamKind::LengthM,
            Self::AreaM2(_) => FamilyParamKind::AreaM2,
            Self::Count(_) => FamilyParamKind::Count,
            Self::Text(_) => FamilyParamKind::Text,
            Self::Material(_) => FamilyParamKind::Material,
            Self::Bool(_) => FamilyParamKind::Bool,
        }
    }

    /// Checks that floating-point values are finite.
    pub fn validate(&self) -> Result<(), PigError> {
        match self {
            Self::LengthM(v) if !v.is_finite() => Err(PigError::InvalidParameter(
                "FamilyParamValue::LengthM must be finite".to_owned(),
            )),
            Self::AreaM2(v) if !v.is_finite() => Err(PigError::InvalidParameter(
                "FamilyParamValue::AreaM2 must be finite".to_owned(),
            )),
            Self::LengthM(_)
            | Self::AreaM2(_)
            | Self::Count(_)
            | Self::Text(_)
            | Self::Material(_)
            | Self::Bool(_) => Ok(()),
        }
    }

    /// Returns the numeric meter value if this is [`FamilyParamValue::LengthM`].
    #[inline]
    pub const fn as_length_m(&self) -> Option<f64> {
        match self {
            Self::LengthM(v) => Some(*v),
            Self::AreaM2(_)
            | Self::Count(_)
            | Self::Text(_)
            | Self::Material(_)
            | Self::Bool(_) => None,
        }
    }

    /// Converts this parameter value into a canonical JSON representation.
    pub fn to_json_value(&self) -> serde_json::Value {
        match self {
            Self::LengthM(v) | Self::AreaM2(v) => serde_json::json!(v),
            Self::Count(v) => serde_json::json!(v),
            Self::Text(v) | Self::Material(v) => serde_json::json!(v),
            Self::Bool(v) => serde_json::json!(v),
        }
    }
}

/// Schema specification for one parameter on a [`FamilyDefinition`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FamilyParamSpec {
    /// Parameter name unique within the owning family.
    pub name: String,
    /// Required value kind for this parameter.
    pub kind: FamilyParamKind,
    /// `true` for shared type parameters, `false` for per-instance parameters.
    pub is_type_parameter: bool,
    /// Default value used when neither the type nor the instance sets a value.
    pub default_value: FamilyParamValue,
    /// Optional parametric formula expression referencing sibling parameters.
    pub formula: Option<String>,
}

impl FamilyParamSpec {
    /// Checks name presence, finite default value, and kind consistency.
    pub fn validate(&self) -> Result<(), PigError> {
        if self.name.trim().is_empty() {
            return Err(PigError::InvalidParameter(
                "FamilyParamSpec.name must not be empty".to_owned(),
            ));
        }
        self.default_value.validate()?;
        if self.default_value.kind() != self.kind {
            return Err(PigError::InvalidParameter(format!(
                "parameter '{}' default kind {:?} does not match declared kind {:?}",
                self.name,
                self.default_value.kind(),
                self.kind
            )));
        }
        Ok(())
    }
}

/// Named type configuration belonging to a [`FamilyDefinition`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FamilyType {
    /// Type identifier unique within its owning family.
    pub type_id: String,
    /// Human-readable type label.
    pub name: String,
    /// Parameter values shared by all instances of this type.
    pub parameters: BTreeMap<String, FamilyParamValue>,
}

/// Reusable parametric family definition with typed schema and named types.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FamilyDefinition {
    /// Stable family identifier unique within a [`FamilyCatalog`].
    pub family_id: String,
    /// Human-readable family name.
    pub name: String,
    /// BIM category of elements created from this family.
    pub category: FamilyCategory,
    /// `true` when instances require a host element (such as a door or window in a wall).
    pub hosted: bool,
    /// Declared parameter schemas for this family.
    pub parameter_specs: Vec<FamilyParamSpec>,
    /// Named types keyed by [`FamilyType::type_id`].
    pub types: BTreeMap<String, FamilyType>,
}

impl FamilyDefinition {
    /// Looks up a parameter specification by name.
    pub fn param_spec(&self, name: &str) -> Option<&FamilyParamSpec> {
        self.parameter_specs.iter().find(|spec| spec.name == name)
    }

    /// Returns default typed MEP connection ports for this family when it represents MEP
    /// equipment, a plumbing fixture, an HVAC terminal, a luminaire, or fire-protection plant.
    #[must_use]
    pub fn default_mep_ports(&self) -> Vec<MepPortSpec> {
        default_mep_ports_for_family(&self.family_id)
    }

    /// Checks family metadata, parameter schemas, and every registered type.
    pub fn validate(&self) -> Result<(), PigError> {
        if self.family_id.trim().is_empty() {
            return Err(PigError::InvalidParameter(
                "FamilyDefinition.family_id must not be empty".to_owned(),
            ));
        }
        if self.name.trim().is_empty() {
            return Err(PigError::InvalidParameter(
                "FamilyDefinition.name must not be empty".to_owned(),
            ));
        }
        let mut seen_params: BTreeSet<&str> = BTreeSet::new();
        for spec in &self.parameter_specs {
            spec.validate()?;
            if !seen_params.insert(spec.name.as_str()) {
                return Err(PigError::InvalidParameter(format!(
                    "duplicate parameter '{}' in family '{}'",
                    spec.name, self.family_id
                )));
            }
        }
        for (key, family_type) in &self.types {
            if *key != family_type.type_id {
                return Err(PigError::InvalidParameter(format!(
                    "type map key '{}' does not match type_id '{}' in family '{}'",
                    key, family_type.type_id, self.family_id
                )));
            }
            self.validate_type(family_type)?;
        }
        Ok(())
    }

    fn validate_type(&self, family_type: &FamilyType) -> Result<(), PigError> {
        if family_type.type_id.trim().is_empty() {
            return Err(PigError::InvalidParameter(format!(
                "FamilyType.type_id must not be empty in family '{}'",
                self.family_id
            )));
        }
        if family_type.name.trim().is_empty() {
            return Err(PigError::InvalidParameter(format!(
                "FamilyType.name must not be empty in family '{}'",
                self.family_id
            )));
        }
        for (param_name, value) in &family_type.parameters {
            self.validate_param_value(param_name, value)?;
        }
        Ok(())
    }

    fn validate_param_value(
        &self,
        param_name: &str,
        value: &FamilyParamValue,
    ) -> Result<&FamilyParamSpec, PigError> {
        value.validate()?;
        let Some(spec) = self.param_spec(param_name) else {
            return Err(PigError::InvalidParameter(format!(
                "unknown parameter '{}' on family '{}'",
                param_name, self.family_id
            )));
        };
        if value.kind() != spec.kind {
            return Err(PigError::InvalidParameter(format!(
                "parameter '{}' on family '{}' expects {:?}, got {:?}",
                param_name,
                self.family_id,
                spec.kind,
                value.kind()
            )));
        }
        Ok(spec)
    }
}

/// Placed instance of a [`FamilyType`] backed by a [`PigNode`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FamilyInstance {
    /// Backing [`PigNode`] identifier in the graph.
    pub node_id: NodeId,
    /// Owning [`FamilyDefinition::family_id`].
    pub family_id: String,
    /// Selected [`FamilyType::type_id`].
    pub type_id: String,
    /// Host element node identifier for hosted families.
    pub host_node_id: Option<NodeId>,
    /// Datum level node identifier for this instance.
    pub level_id: Option<NodeId>,
    /// Placement origin `[x, y, z]` in world meters.
    pub origin: [f64; 3],
    /// Plan rotation about +Z in radians.
    pub rotation_rad: f64,
    /// Mirror or hand-flip flag for asymmetric assemblies.
    pub flipped: bool,
    /// Optional construction and demolition lifecycle phase for this instance.
    #[serde(default)]
    pub phase: Option<NodePhase>,
    /// Per-instance parameter overrides taking precedence over type values.
    pub instance_overrides: BTreeMap<String, FamilyParamValue>,
    /// Ordered 3D adaptive placement control points `[x, y, z]` in world meters.
    #[serde(default)]
    pub adaptive_points: Vec<[f64; 3]>,
}

/// Input specification for placing a new [`FamilyInstance`] via [`FamilyCatalog::place_instance`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PlaceInstanceSpec {
    /// Optional explicit backing [`NodeId`]; allocates a deterministic fresh ID when `None`.
    pub node_id: Option<NodeId>,
    /// Optional human-readable element name; defaults to `{family_id}:{type_id}#{node_id}`.
    pub name: Option<String>,
    /// Target [`FamilyDefinition::family_id`].
    pub family_id: String,
    /// Target [`FamilyType::type_id`].
    pub type_id: String,
    /// Host element node identifier (required when `FamilyDefinition::hosted` is `true`).
    pub host_node_id: Option<NodeId>,
    /// Optional datum level node identifier.
    pub level_id: Option<NodeId>,
    /// Placement origin `[x, y, z]` in world meters.
    pub origin: [f64; 3],
    /// Plan rotation about +Z in radians.
    pub rotation_rad: f64,
    /// Mirror or hand-flip flag.
    pub flipped: bool,
    /// Optional construction and demolition lifecycle phase for this instance.
    #[serde(default)]
    pub phase: Option<NodePhase>,
    /// Optional per-instance parameter overrides.
    pub instance_overrides: BTreeMap<String, FamilyParamValue>,
    /// Ordered 3D adaptive placement control points `[x, y, z]` in world meters.
    #[serde(default)]
    pub adaptive_points: Vec<[f64; 3]>,
}

/// Portable `.aecrf` parametric family package bundling schema, optional 2D constraint sketch,
/// optional 3D solid form generator, and adaptive placement point labels.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AecrfPackage {
    /// Package envelope schema version (currently [`CURRENT_AECRF_SCHEMA_VERSION`]).
    pub schema_version: u32,
    /// Typed parametric family definition, formulas, and named types.
    pub definition: FamilyDefinition,
    /// Optional parametric 2D constraint sketch driving the family profile.
    #[serde(default)]
    pub sketch: Option<ConstraintSketch2D>,
    /// Optional 3D solid form generator applied to the solved sketch profile.
    #[serde(default)]
    pub form_op: Option<SketchFormOp>,
    /// Ordered semantic labels for adaptive 3D placement control points.
    #[serde(default)]
    pub adaptive_point_labels: Vec<String>,
}

impl AecrfPackage {
    /// Checks schema version, family definition validity, and adaptive point labels.
    pub fn validate(&self) -> Result<(), PigError> {
        if self.schema_version == 0 || self.schema_version > CURRENT_AECRF_SCHEMA_VERSION {
            return Err(PigError::InvalidParameter(format!(
                "unsupported .aecrf schema_version {} (supported: 1..={CURRENT_AECRF_SCHEMA_VERSION})",
                self.schema_version
            )));
        }
        self.definition.validate()?;
        for (idx, label) in self.adaptive_point_labels.iter().enumerate() {
            if label.trim().is_empty() {
                return Err(PigError::InvalidParameter(format!(
                    "AecrfPackage adaptive_point_labels[{idx}] must not be empty"
                )));
            }
        }
        Ok(())
    }

    /// Serializes this validated family package into UTF-8 `.aecrf` bytes.
    pub fn to_aecrf_bytes(&self) -> Result<Vec<u8>, PigError> {
        self.validate()?;
        Ok(serde_json::to_vec_pretty(self)?)
    }

    /// Parses and validates an [`AecrfPackage`] from `.aecrf` bytes.
    pub fn from_aecrf_bytes(bytes: &[u8]) -> Result<Self, PigError> {
        let pkg: Self = serde_json::from_slice(bytes)?;
        pkg.validate()?;
        Ok(pkg)
    }

    /// Writes this validated family package to `path` on disk.
    pub fn save_aecrf(&self, path: &Path) -> Result<(), PigError> {
        let bytes = self.to_aecrf_bytes()?;
        std::fs::write(path, bytes).map_err(|err| {
            PigError::InvalidParameter(format!(
                "failed to write .aecrf package '{}': {err}",
                path.display()
            ))
        })
    }

    /// Reads, parses, and validates an [`AecrfPackage`] from `path` on disk.
    pub fn load_aecrf(path: &Path) -> Result<Self, PigError> {
        let bytes = std::fs::read(path).map_err(|err| {
            PigError::InvalidParameter(format!(
                "failed to read .aecrf package '{}': {err}",
                path.display()
            ))
        })?;
        Self::from_aecrf_bytes(&bytes)
    }
}

/// Summary report returned by [`FamilyCatalog::purge_unused_types`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PurgeReport {
    /// Purged `(family_id, type_id)` pairs in deterministic sorted order.
    pub removed_types: Vec<(String, String)>,
    /// Custom family identifiers removed after all of their types were purged.
    pub removed_families: Vec<String>,
    /// Count of unused types retained because of starter-family or explicit type protection.
    pub protected_count: usize,
}

/// Returns the deterministic set of all built-in starter family identifiers.
pub fn starter_family_ids() -> BTreeSet<String> {
    starter_library_definitions()
        .into_iter()
        .map(|def| def.family_id)
        .collect()
}

/// Returns standard typed [`MepPortSpec`] connection ports for built-in starter MEP equipment,
/// plumbing fixture, electrical panel, lighting, fire protection, and HVAC terminal families.
#[must_use]
pub fn default_mep_ports_for_family(family_id: &str) -> Vec<MepPortSpec> {
    let make_port = |port_id: &str,
                     system: MepSystemKind,
                     direction: MepPortDirection,
                     local_offset_m: [f64; 3],
                     local_normal: [f64; 3],
                     nominal_size_mm: Option<f64>,
                     width_mm: Option<f64>,
                     height_mm: Option<f64>,
                     design_flow_m3_s: Option<f64>,
                     electrical_kw: Option<f64>,
                     voltage_v: Option<f64>| MepPortSpec {
        port_id: port_id.to_owned(),
        system,
        direction,
        local_offset_m,
        local_normal,
        nominal_size_mm,
        width_mm,
        height_mm,
        design_flow_m3_s,
        electrical_kw,
        voltage_v,
    };

    match family_id {
        "mep-ahu-unit" => vec![
            make_port(
                "sa_out",
                MepSystemKind::SupplyAir,
                MepPortDirection::Outlet,
                [1.60, 0.0, 0.90],
                [1.0, 0.0, 0.0],
                None,
                Some(1200.0),
                Some(600.0),
                Some(4.72),
                None,
                None,
            ),
            make_port(
                "ra_in",
                MepSystemKind::ReturnAir,
                MepPortDirection::Inlet,
                [-1.60, 0.0, 0.90],
                [-1.0, 0.0, 0.0],
                None,
                Some(1200.0),
                Some(600.0),
                Some(4.72),
                None,
                None,
            ),
            make_port(
                "chw_in",
                MepSystemKind::ChilledWaterSupply,
                MepPortDirection::Inlet,
                [0.0, -0.80, 0.50],
                [0.0, -1.0, 0.0],
                Some(80.0),
                None,
                None,
                Some(0.008),
                None,
                None,
            ),
            make_port(
                "chw_out",
                MepSystemKind::ChilledWaterReturn,
                MepPortDirection::Outlet,
                [0.0, -0.80, 1.10],
                [0.0, -1.0, 0.0],
                Some(80.0),
                None,
                None,
                Some(0.008),
                None,
                None,
            ),
            make_port(
                "pwr_in",
                MepSystemKind::ElectricalPower,
                MepPortDirection::Inlet,
                [0.0, 0.80, 0.40],
                [0.0, 1.0, 0.0],
                None,
                None,
                None,
                None,
                Some(15.0),
                Some(400.0),
            ),
        ],
        "mep-chiller" => vec![
            make_port(
                "chw_in",
                MepSystemKind::ChilledWaterReturn,
                MepPortDirection::Inlet,
                [-2.10, 0.0, 0.80],
                [-1.0, 0.0, 0.0],
                Some(150.0),
                None,
                None,
                Some(0.045),
                None,
                None,
            ),
            make_port(
                "chw_out",
                MepSystemKind::ChilledWaterSupply,
                MepPortDirection::Outlet,
                [2.10, 0.0, 0.80],
                [1.0, 0.0, 0.0],
                Some(150.0),
                None,
                None,
                Some(0.045),
                None,
                None,
            ),
            make_port(
                "pwr_in",
                MepSystemKind::ElectricalPower,
                MepPortDirection::Inlet,
                [0.0, 0.95, 1.20],
                [0.0, 1.0, 0.0],
                None,
                None,
                None,
                None,
                Some(220.0),
                Some(400.0),
            ),
        ],
        "mep-booster-pump" => vec![
            make_port(
                "cw_in",
                MepSystemKind::DomesticColdWater,
                MepPortDirection::Inlet,
                [-0.70, 0.0, 0.35],
                [-1.0, 0.0, 0.0],
                Some(100.0),
                None,
                None,
                Some(0.015),
                None,
                None,
            ),
            make_port(
                "cw_out",
                MepSystemKind::DomesticColdWater,
                MepPortDirection::Outlet,
                [0.70, 0.0, 0.85],
                [1.0, 0.0, 0.0],
                Some(80.0),
                None,
                None,
                Some(0.015),
                None,
                None,
            ),
            make_port(
                "pwr_in",
                MepSystemKind::ElectricalPower,
                MepPortDirection::Inlet,
                [0.0, 0.45, 0.90],
                [0.0, 1.0, 0.0],
                None,
                None,
                None,
                None,
                Some(11.0),
                Some(400.0),
            ),
        ],
        "elec-mdb-panel" => vec![
            make_port(
                "main_in",
                MepSystemKind::ElectricalPower,
                MepPortDirection::Inlet,
                [-1.20, 0.0, 1.80],
                [-1.0, 0.0, 0.0],
                None,
                None,
                None,
                None,
                Some(1000.0),
                Some(400.0),
            ),
            make_port(
                "feeder_out",
                MepSystemKind::ElectricalPower,
                MepPortDirection::Outlet,
                [1.20, 0.0, 1.80],
                [1.0, 0.0, 0.0],
                None,
                None,
                None,
                None,
                Some(1000.0),
                Some(400.0),
            ),
        ],
        "elec-transformer" => vec![
            make_port(
                "mv_in",
                MepSystemKind::ElectricalPower,
                MepPortDirection::Inlet,
                [-0.95, 0.0, 1.80],
                [-1.0, 0.0, 0.0],
                None,
                None,
                None,
                None,
                Some(1000.0),
                Some(11_000.0),
            ),
            make_port(
                "lv_out",
                MepSystemKind::ElectricalPower,
                MepPortDirection::Outlet,
                [0.95, 0.0, 1.80],
                [1.0, 0.0, 0.0],
                None,
                None,
                None,
                None,
                Some(1000.0),
                Some(400.0),
            ),
        ],
        "fire-hose-reel" => vec![make_port(
            "fw_in",
            MepSystemKind::FireWater,
            MepPortDirection::Inlet,
            [0.0, -0.15, 0.40],
            [0.0, -1.0, 0.0],
            Some(25.0),
            None,
            None,
            Some(0.0004),
            None,
            None,
        )],
        "plumb-wc-basin" => vec![
            make_port(
                "cw_in",
                MepSystemKind::DomesticColdWater,
                MepPortDirection::Inlet,
                [0.0, -0.30, 0.25],
                [0.0, -1.0, 0.0],
                Some(15.0),
                None,
                None,
                Some(0.0002),
                None,
                None,
            ),
            make_port(
                "san_out",
                MepSystemKind::SanitaryDrainage,
                MepPortDirection::Outlet,
                [0.0, -0.30, 0.05],
                [0.0, -1.0, 0.0],
                Some(100.0),
                None,
                None,
                None,
                None,
                None,
            ),
        ],
        "elec-led-panel" => vec![make_port(
            "pwr_in",
            MepSystemKind::ElectricalPower,
            MepPortDirection::Inlet,
            [0.0, 0.0, 0.05],
            [0.0, 0.0, 1.0],
            None,
            None,
            None,
            None,
            Some(0.04),
            Some(230.0),
        )],
        "hvac-supply-diffuser" => vec![make_port(
            "sa_in",
            MepSystemKind::SupplyAir,
            MepPortDirection::Inlet,
            [0.0, 0.0, 0.15],
            [0.0, 0.0, 1.0],
            Some(250.0),
            None,
            None,
            Some(0.15),
            None,
            None,
        )],
        _ => Vec::new(),
    }
}

/// Result summary returned by [`FamilyCatalog::propagate_type_change`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypePropagationReport {
    /// Mutated [`FamilyDefinition::family_id`].
    pub family_id: String,
    /// Mutated [`FamilyType::type_id`].
    pub type_id: String,
    /// Sorted list of backing [`PigNode`] identifiers updated in the transaction.
    pub updated_nodes: Vec<NodeId>,
    /// Resulting graph [`RevisionId`] after propagation committed.
    pub revision: RevisionId,
}

/// Reusable named group of prototype elements anchored to a reference origin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ElementGroup {
    /// Stable group identifier unique within a [`FamilyCatalog`].
    pub group_id: String,
    /// Human-readable group name.
    pub name: String,
    /// Reference origin `[x, y, z]` in world meters.
    pub origin: [f64; 3],
    /// Ordered prototype member node identifiers belonging to this group.
    pub member_node_ids: Vec<NodeId>,
}

/// Placed copy of an [`ElementGroup`] at a target origin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupInstance {
    /// Unique placed group instance identifier.
    pub instance_id: String,
    /// Referenced [`ElementGroup::group_id`].
    pub group_id: String,
    /// Target placement origin `[x, y, z]` in world meters.
    pub origin: [f64; 3],
    /// Newly created member node identifiers in deterministic member order.
    pub member_node_ids: Vec<NodeId>,
}

/// Registry of parametric families, placed instances, reusable groups, and multi-storey replication.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct FamilyCatalog {
    families: BTreeMap<String, FamilyDefinition>,
    instances: BTreeMap<NodeId, FamilyInstance>,
    groups: BTreeMap<String, ElementGroup>,
    group_instances: BTreeMap<String, GroupInstance>,
    next_node_id: u64,
    next_group_instance_seq: u64,
}

impl FamilyCatalog {
    /// Creates an empty [`FamilyCatalog`].
    pub fn new() -> Self {
        Self {
            families: BTreeMap::new(),
            instances: BTreeMap::new(),
            groups: BTreeMap::new(),
            group_instances: BTreeMap::new(),
            next_node_id: 1,
            next_group_instance_seq: 1,
        }
    }

    /// Creates a [`FamilyCatalog`] pre-populated with 54 production starter families.
    pub fn with_starter_library() -> Self {
        let mut catalog = Self::new();
        for def in starter_library_definitions() {
            catalog.families.insert(def.family_id.clone(), def);
        }
        catalog
    }

    /// Searches registered families by case-insensitive substring match against `family_id`,
    /// `name`, `category.as_str()`, and type names, optionally filtered by `category`.
    ///
    /// Results are sorted deterministically by `(category, name)`.
    pub fn search(&self, query: &str, category: Option<FamilyCategory>) -> Vec<&FamilyDefinition> {
        let needle = query.trim().to_ascii_lowercase();
        let mut matches: Vec<&FamilyDefinition> = self
            .families
            .values()
            .filter(|def| {
                if let Some(cat) = category
                    && def.category != cat
                {
                    return false;
                }
                if needle.is_empty() {
                    return true;
                }
                def.family_id.to_ascii_lowercase().contains(&needle)
                    || def.name.to_ascii_lowercase().contains(&needle)
                    || def.category.as_str().contains(&needle)
                    || def
                        .types
                        .values()
                        .any(|t| t.name.to_ascii_lowercase().contains(&needle))
            })
            .collect();
        matches.sort_by(|a, b| {
            a.category
                .cmp(&b.category)
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.family_id.cmp(&b.family_id))
        });
        matches
    }

    /// Returns all registered [`FamilyDefinition`]s keyed by `family_id`.
    #[inline]
    pub fn families(&self) -> &BTreeMap<String, FamilyDefinition> {
        &self.families
    }

    /// Returns a [`FamilyDefinition`] by `family_id`, or `None` if absent.
    #[inline]
    pub fn family(&self, family_id: &str) -> Option<&FamilyDefinition> {
        self.families.get(family_id)
    }

    /// Returns all tracked [`FamilyInstance`]s keyed by backing [`NodeId`].
    #[inline]
    pub fn instances(&self) -> &BTreeMap<NodeId, FamilyInstance> {
        &self.instances
    }

    /// Returns the [`FamilyInstance`] for `node_id`, or `None` if absent.
    #[inline]
    pub fn instance(&self, node_id: NodeId) -> Option<&FamilyInstance> {
        self.instances.get(&node_id)
    }

    /// Returns all registered [`ElementGroup`] definitions keyed by `group_id`.
    #[inline]
    pub fn groups(&self) -> &BTreeMap<String, ElementGroup> {
        &self.groups
    }

    /// Returns an [`ElementGroup`] by `group_id`, or `None` if absent.
    #[inline]
    pub fn group(&self, group_id: &str) -> Option<&ElementGroup> {
        self.groups.get(group_id)
    }

    /// Returns all placed [`GroupInstance`]s keyed by `instance_id`.
    #[inline]
    pub fn group_instances(&self) -> &BTreeMap<String, GroupInstance> {
        &self.group_instances
    }

    /// Registers a validated [`FamilyDefinition`] in this catalog.
    pub fn register_family(&mut self, definition: FamilyDefinition) -> Result<(), PigError> {
        definition.validate()?;
        if self.families.contains_key(&definition.family_id) {
            return Err(PigError::InvalidParameter(format!(
                "family '{}' is already registered",
                definition.family_id
            )));
        }
        self.families
            .insert(definition.family_id.clone(), definition);
        Ok(())
    }

    /// Adds a validated [`FamilyType`] to an existing registered family.
    pub fn add_type(&mut self, family_id: &str, family_type: FamilyType) -> Result<(), PigError> {
        let Some(family) = self.families.get_mut(family_id) else {
            return Err(PigError::InvalidParameter(format!(
                "family '{family_id}' not found"
            )));
        };
        if family.types.contains_key(&family_type.type_id) {
            return Err(PigError::InvalidParameter(format!(
                "type '{}' already exists on family '{family_id}'",
                family_type.type_id
            )));
        }
        family.validate_type(&family_type)?;
        family
            .types
            .insert(family_type.type_id.clone(), family_type);
        Ok(())
    }

    /// Clones an existing [`FamilyType`] (`source_type_id`) within `family_id` into a new
    /// validated type (`new_type_id`, `new_name`), applying `overrides` on top of the cloned
    /// parameters.
    pub fn clone_type(
        &mut self,
        family_id: &str,
        source_type_id: &str,
        new_type_id: impl Into<String>,
        new_name: impl Into<String>,
        overrides: BTreeMap<String, FamilyParamValue>,
    ) -> Result<FamilyType, PigError> {
        let new_type_id = new_type_id.into();
        let new_name = new_name.into();
        let Some(family) = self.families.get_mut(family_id) else {
            return Err(PigError::InvalidParameter(format!(
                "family '{family_id}' not found"
            )));
        };
        let Some(source_type) = family.types.get(source_type_id) else {
            return Err(PigError::InvalidParameter(format!(
                "source type '{source_type_id}' not found on family '{family_id}'"
            )));
        };
        if family.types.contains_key(&new_type_id) {
            return Err(PigError::InvalidParameter(format!(
                "type '{new_type_id}' already exists on family '{family_id}'"
            )));
        }

        let mut parameters = source_type.parameters.clone();
        for (key, value) in overrides {
            parameters.insert(key, value);
        }
        let cloned = FamilyType {
            type_id: new_type_id.clone(),
            name: new_name,
            parameters,
        };
        family.validate_type(&cloned)?;
        family.types.insert(new_type_id, cloned.clone());
        Ok(cloned)
    }

    /// Evaluates parametric `formulas` (merged with any [`FamilyParamSpec::formula`] entries on
    /// `family_id`) against `(family_id, type_id)` in topological order with cycle and depth
    /// guards, updating declared numeric type parameters in place and returning all evaluated
    /// scalar values.
    pub fn evaluate_type_formulas(
        &mut self,
        family_id: &str,
        type_id: &str,
        formulas: &BTreeMap<String, String>,
    ) -> Result<BTreeMap<String, f64>, PigError> {
        let Some(family) = self.families.get_mut(family_id) else {
            return Err(PigError::InvalidParameter(format!(
                "family '{family_id}' not found"
            )));
        };
        let Some(family_type) = family.types.get(type_id) else {
            return Err(PigError::InvalidParameter(format!(
                "type '{type_id}' not found on family '{family_id}'"
            )));
        };

        let mut base_params: BTreeMap<String, f64> = BTreeMap::new();
        let mut combined_formulas: BTreeMap<String, String> = BTreeMap::new();
        for spec in &family.parameter_specs {
            if let Some(num) = param_value_as_f64(&spec.default_value) {
                base_params.insert(spec.name.clone(), num);
            }
            if let Some(expr) = &spec.formula {
                combined_formulas.insert(spec.name.clone(), expr.clone());
            }
        }
        for (k, v) in &family_type.parameters {
            if let Some(num) = param_value_as_f64(v) {
                base_params.insert(k.clone(), num);
            }
        }
        for (k, expr) in formulas {
            combined_formulas.insert(k.clone(), expr.clone());
        }

        for param_name in combined_formulas.keys() {
            if let Some(spec) = family.param_spec(param_name)
                && !matches!(
                    spec.kind,
                    FamilyParamKind::LengthM | FamilyParamKind::AreaM2 | FamilyParamKind::Count
                )
            {
                return Err(PigError::InvalidParameter(format!(
                    "formula target '{param_name}' on family '{family_id}' has non-numeric kind {:?}",
                    spec.kind
                )));
            }
        }

        let evaluated =
            crate::formula::evaluate_param_formula_set(&base_params, &combined_formulas)?;

        let mut updates: Vec<(String, FamilyParamValue)> = Vec::new();
        for (name, &val) in &evaluated {
            if let Some(spec) = family.param_spec(name) {
                let typed = match spec.kind {
                    FamilyParamKind::LengthM => FamilyParamValue::LengthM(val),
                    FamilyParamKind::AreaM2 => FamilyParamValue::AreaM2(val),
                    FamilyParamKind::Count => FamilyParamValue::Count(val.round() as i64),
                    FamilyParamKind::Text | FamilyParamKind::Material | FamilyParamKind::Bool => {
                        return Err(PigError::InvalidParameter(format!(
                            "formula target '{name}' on family '{family_id}' has non-numeric kind {:?}",
                            spec.kind
                        )));
                    }
                };
                typed.validate()?;
                updates.push((name.clone(), typed));
            }
        }

        if let Some(type_mut) = family.types.get_mut(type_id) {
            for (name, value) in updates {
                type_mut.parameters.insert(name, value);
            }
        }

        Ok(evaluated)
    }

    /// Places a new [`FamilyInstance`] and commits its backing [`PigNode`] via `bus`.
    pub fn place_instance(
        &mut self,
        bus: &mut CommandBus,
        instance_spec: PlaceInstanceSpec,
        actor: ActorId,
        ts: u64,
    ) -> Result<(CommandRecord, FamilyInstance), PigError> {
        check_finite_vec3(instance_spec.origin, "PlaceInstanceSpec.origin")?;
        check_finite(instance_spec.rotation_rad, "PlaceInstanceSpec.rotation_rad")?;
        for &pt in &instance_spec.adaptive_points {
            check_finite_vec3(pt, "PlaceInstanceSpec.adaptive_points")?;
        }

        let Some(family) = self.families.get(&instance_spec.family_id) else {
            return Err(PigError::InvalidParameter(format!(
                "family '{}' not found",
                instance_spec.family_id
            )));
        };
        let Some(family_type) = family.types.get(&instance_spec.type_id) else {
            return Err(PigError::InvalidParameter(format!(
                "type '{}' not found on family '{}'",
                instance_spec.type_id, instance_spec.family_id
            )));
        };

        if family.hosted && instance_spec.host_node_id.is_none() {
            return Err(PigError::InvalidParameter(format!(
                "hosted family '{}' requires host_node_id",
                family.family_id
            )));
        }
        if let Some(host_id) = instance_spec.host_node_id
            && bus.graph().get(host_id).is_none()
        {
            return Err(PigError::NodeNotFound(host_id));
        }
        if let Some(level_id) = instance_spec.level_id
            && bus.graph().get(level_id).is_none()
        {
            return Err(PigError::NodeNotFound(level_id));
        }

        for (param_name, value) in &instance_spec.instance_overrides {
            let _ = family.validate_param_value(param_name, value)?;
        }
        self.check_opening_slot_conflict(bus, &instance_spec)?;

        let node_id = match instance_spec.node_id {
            Some(id) => {
                if bus.graph().get(id).is_some() || self.instances.contains_key(&id) {
                    return Err(PigError::DuplicateNode(id));
                }
                id
            }
            None => self.allocate_node_id(bus, &BTreeSet::new())?,
        };

        let instance = FamilyInstance {
            node_id,
            family_id: instance_spec.family_id,
            type_id: instance_spec.type_id,
            host_node_id: instance_spec.host_node_id,
            level_id: instance_spec.level_id,
            origin: instance_spec.origin,
            rotation_rad: instance_spec.rotation_rad,
            flipped: instance_spec.flipped,
            phase: instance_spec.phase,
            instance_overrides: instance_spec.instance_overrides,
            adaptive_points: instance_spec.adaptive_points,
        };

        let effective =
            merge_effective_parameters(family, family_type, &instance.instance_overrides);
        let payload = build_instance_payload(family, &instance, &effective)?;

        let mut inputs = Vec::new();
        if let Some(level_id) = instance.level_id {
            inputs.push(level_id);
        }
        if let Some(host_id) = instance.host_node_id
            && !inputs.contains(&host_id)
        {
            inputs.push(host_id);
        }

        let mut anchors = Vec::new();
        if let Some(level_id) = instance.level_id {
            anchors.push(DatumAnchor::LevelDatum {
                level_id,
                elevation_offset_m: instance.origin[2],
            });
        }
        if let Some(host_id) = instance.host_node_id {
            anchors.push(DatumAnchor::CenterlineParam {
                host_id,
                t: 0.5,
                lateral_offset_m: 0.0,
            });
        }

        let seed = format!(
            "family-instance:{}:{}:{}",
            instance.family_id, instance.type_id, node_id.0
        );
        let name = instance_spec.name.unwrap_or_else(|| {
            format!("{}:{}#{}", instance.family_id, instance.type_id, node_id.0)
        });
        let node = PigNode {
            id: node_id,
            guid: ElementGuid::from_seed(seed.as_bytes()),
            name,
            kind: family.category.node_kind(),
            inputs,
            anchors,
            payload,
            content_hash: ContentHash::ZERO,
        };

        let meta_updates = match instance.phase {
            Some(phase) => vec![(
                node_id,
                NodeBimMeta {
                    phase,
                    ..NodeBimMeta::default()
                },
            )],
            None => Vec::new(),
        };
        let record =
            bus.apply_batch_with_meta(actor, ts, vec![Command::UpsertNode { node }], meta_updates)?;
        self.advance_next_node_id(node_id);
        self.instances.insert(node_id, instance.clone());
        Ok((record, instance))
    }

    /// Checks whether placing hosted opening `spec` conflicts with any active opening on the same
    /// host element across overlapping wall span `[s0, s1]`, Z elevation, and construction phase.
    pub fn check_opening_slot_conflict(
        &self,
        bus: &CommandBus,
        spec: &PlaceInstanceSpec,
    ) -> Result<(), PigError> {
        check_finite_vec3(spec.origin, "PlaceInstanceSpec.origin")?;
        let Some(family) = self.families.get(&spec.family_id) else {
            return Err(PigError::InvalidParameter(format!(
                "family '{}' not found",
                spec.family_id
            )));
        };
        let Some(family_type) = family.types.get(&spec.type_id) else {
            return Err(PigError::InvalidParameter(format!(
                "type '{}' not found on family '{}'",
                spec.type_id, spec.family_id
            )));
        };
        for (param_name, value) in &spec.instance_overrides {
            let _ = family.validate_param_value(param_name, value)?;
        }

        if family.category.node_kind() != NodeKind::Opening {
            return Ok(());
        }
        let Some(host_id) = spec.host_node_id else {
            return Ok(());
        };
        let Some(host_node) = bus.graph().get(host_id) else {
            return Err(PigError::NodeNotFound(host_id));
        };

        let (wall_start, wall_dir) =
            host_wall_centerline_xy(host_node, self.instances.get(&host_id));
        let cand_effective =
            merge_effective_parameters(family, family_type, &spec.instance_overrides);
        let ([cand_s0, cand_s1], [cand_z0, cand_z1]) =
            opening_slot_bounds(spec.origin, &cand_effective, wall_start, wall_dir);
        let cand_phase = spec.phase.unwrap_or_default();
        let phases: &[PhaseDefinition] = bus.graph().phases();

        const SLOT_EPS: f64 = 1e-6;

        for (&existing_id, existing) in &self.instances {
            if spec.node_id == Some(existing_id) || existing.host_node_id != Some(host_id) {
                continue;
            }
            if bus.graph().get(existing_id).is_none() {
                continue;
            }
            let Some(existing_family) = self.families.get(&existing.family_id) else {
                continue;
            };
            if existing_family.category.node_kind() != NodeKind::Opening {
                continue;
            }
            let Some(existing_type) = existing_family.types.get(&existing.type_id) else {
                continue;
            };
            let existing_effective = merge_effective_parameters(
                existing_family,
                existing_type,
                &existing.instance_overrides,
            );
            let ([ex_s0, ex_s1], [ex_z0, ex_z1]) =
                opening_slot_bounds(existing.origin, &existing_effective, wall_start, wall_dir);

            let s_overlap = cand_s0 < ex_s1 - SLOT_EPS && ex_s0 < cand_s1 - SLOT_EPS;
            let z_overlap = cand_z0 < ex_z1 - SLOT_EPS && ex_z0 < cand_z1 - SLOT_EPS;
            if !(s_overlap && z_overlap) {
                continue;
            }

            let existing_phase = bus
                .graph()
                .bim_context()
                .node_meta
                .get(&existing_id)
                .map_or_else(|| existing.phase.unwrap_or_default(), |meta| meta.phase);
            if phases_overlap(&cand_phase, &existing_phase, phases) {
                return Err(PigError::InvalidParameter(format!(
                    "hosted opening slot [{cand_s0:.3}, {cand_s1:.3}] on host {host_id} overlaps opening {existing_id} ([{ex_s0:.3}, {ex_s1:.3}]) in overlapping phase"
                )));
            }
        }

        if let NodePayload::CustomJson(serde_json::Value::Object(map)) = &host_node.payload
            && let Some(serde_json::Value::Array(openings)) = map.get("openings")
        {
            let wall_base_z = map
                .get("base_elevation_m")
                .and_then(serde_json::Value::as_f64)
                .unwrap_or(0.0);
            let wall_height = map
                .get("height_m")
                .and_then(serde_json::Value::as_f64)
                .unwrap_or(3.0);
            for entry in openings {
                let Some(obj) = entry.as_object() else {
                    continue;
                };
                let Some(offset_along) = obj
                    .get("offset_along_m")
                    .and_then(serde_json::Value::as_f64)
                else {
                    continue;
                };
                let Some(width_m) = obj.get("width_m").and_then(serde_json::Value::as_f64) else {
                    continue;
                };
                let ex_s0 = offset_along;
                let ex_s1 = offset_along + width_m;
                let sill_m = obj
                    .get("sill_m")
                    .and_then(serde_json::Value::as_f64)
                    .unwrap_or(0.0);
                let head_m = obj
                    .get("head_m")
                    .and_then(serde_json::Value::as_f64)
                    .unwrap_or(wall_height);
                let ex_z0 = wall_base_z + sill_m;
                let ex_z1 = wall_base_z + head_m;
                let s_overlap = cand_s0 < ex_s1 - SLOT_EPS && ex_s0 < cand_s1 - SLOT_EPS;
                let z_overlap = cand_z0 < ex_z1 - SLOT_EPS && ex_z0 < cand_z1 - SLOT_EPS;
                if !(s_overlap && z_overlap) {
                    continue;
                }
                let entry_phase = obj
                    .get("phase")
                    .and_then(|val| serde_json::from_value::<NodePhase>(val.clone()).ok())
                    .unwrap_or_default();
                if phases_overlap(&cand_phase, &entry_phase, phases) {
                    return Err(PigError::InvalidParameter(format!(
                        "hosted opening slot [{cand_s0:.3}, {cand_s1:.3}] on host {host_id} overlaps wall opening ([{ex_s0:.3}, {ex_s1:.3}]) in overlapping phase"
                    )));
                }
            }
        }

        Ok(())
    }

    /// Updates the construction/demolition phase lifecycle on placed instance `node_id` and its
    /// backing [`PigNode`] BIM metadata atomically through `bus`.
    pub fn set_instance_phase(
        &mut self,
        bus: &mut CommandBus,
        node_id: NodeId,
        phase: NodePhase,
        actor: ActorId,
        ts: u64,
    ) -> Result<CommandRecord, PigError> {
        if !self.instances.contains_key(&node_id) || bus.graph().get(node_id).is_none() {
            return Err(PigError::NodeNotFound(node_id));
        }
        let mut meta = bus.graph().node_bim_meta(node_id);
        meta.phase = phase;
        let record = bus.apply_batch_with_meta(actor, ts, Vec::new(), vec![(node_id, meta)])?;
        if let Some(inst) = self.instances.get_mut(&node_id) {
            inst.phase = Some(phase);
        }
        Ok(record)
    }

    /// Removes unused [`FamilyType`]s and resulting empty non-starter families from the catalog.
    ///
    /// Types referenced by at least one placed [`FamilyInstance`] are never removed. When
    /// `protect_starter_families` is `true`, built-in starter families from [`starter_family_ids`]
    /// and all of their types remain intact. Explicit `(family_id, type_id)` entries in
    /// `protected_type_ids` are also retained.
    pub fn purge_unused_types(
        &mut self,
        protect_starter_families: bool,
        protected_type_ids: &BTreeSet<(String, String)>,
    ) -> PurgeReport {
        let used_types: BTreeSet<(String, String)> = self
            .instances
            .values()
            .map(|inst| (inst.family_id.clone(), inst.type_id.clone()))
            .collect();
        let starter_ids = if protect_starter_families {
            starter_family_ids()
        } else {
            BTreeSet::new()
        };

        let mut removed_types = Vec::new();
        let mut removed_families = Vec::new();
        let mut protected_count = 0_usize;

        let family_ids: Vec<String> = self.families.keys().cloned().collect();
        for family_id in family_ids {
            let is_starter = starter_ids.contains(&family_id);
            let Some(family) = self.families.get_mut(&family_id) else {
                continue;
            };
            let type_ids: Vec<String> = family.types.keys().cloned().collect();
            for type_id in type_ids {
                let key = (family_id.clone(), type_id.clone());
                if used_types.contains(&key) {
                    continue;
                }
                if is_starter || protected_type_ids.contains(&key) {
                    protected_count += 1;
                    continue;
                }
                family.types.remove(&type_id);
                removed_types.push(key);
            }
            let has_placed_instance = self
                .instances
                .values()
                .any(|inst| inst.family_id == family_id);
            if family.types.is_empty() && !is_starter && !has_placed_instance {
                self.families.remove(&family_id);
                removed_families.push(family_id);
            }
        }

        PurgeReport {
            removed_types,
            removed_families,
            protected_count,
        }
    }

    /// Resolves effective parameters for `node_id` (`defaults <- type <- instance_overrides`).
    pub fn resolve_effective_parameters(
        &self,
        node_id: NodeId,
    ) -> Result<BTreeMap<String, FamilyParamValue>, PigError> {
        let Some(instance) = self.instances.get(&node_id) else {
            return Err(PigError::NodeNotFound(node_id));
        };
        let Some(family) = self.families.get(&instance.family_id) else {
            return Err(PigError::InvalidParameter(format!(
                "family '{}' not found for instance {node_id}",
                instance.family_id
            )));
        };
        let Some(family_type) = family.types.get(&instance.type_id) else {
            return Err(PigError::InvalidParameter(format!(
                "type '{}' not found on family '{}'",
                instance.type_id, instance.family_id
            )));
        };
        Ok(merge_effective_parameters(
            family,
            family_type,
            &instance.instance_overrides,
        ))
    }

    /// Updates one type parameter on `(family_id, type_id)` and propagates geometry to every
    /// matching [`FamilyInstance`] in one atomic, undoable [`CommandBus`] transaction.
    #[allow(clippy::too_many_arguments)]
    pub fn propagate_type_change(
        &mut self,
        bus: &mut CommandBus,
        family_id: &str,
        type_id: &str,
        param_name: &str,
        new_value: FamilyParamValue,
        actor: ActorId,
        ts: u64,
    ) -> Result<TypePropagationReport, PigError> {
        let Some(family) = self.families.get(family_id) else {
            return Err(PigError::InvalidParameter(format!(
                "family '{family_id}' not found"
            )));
        };
        let spec = family.validate_param_value(param_name, &new_value)?;
        if !spec.is_type_parameter {
            return Err(PigError::InvalidParameter(format!(
                "parameter '{param_name}' on family '{family_id}' is an instance parameter, not a type parameter"
            )));
        }
        let Some(existing_type) = family.types.get(type_id) else {
            return Err(PigError::InvalidParameter(format!(
                "type '{type_id}' not found on family '{family_id}'"
            )));
        };

        let mut updated_type = existing_type.clone();
        updated_type
            .parameters
            .insert(param_name.to_owned(), new_value.clone());

        let mut updated_nodes = Vec::new();
        let mut commands = Vec::new();
        for (&node_id, instance) in &self.instances {
            if instance.family_id == family_id && instance.type_id == type_id {
                let effective =
                    merge_effective_parameters(family, &updated_type, &instance.instance_overrides);
                let payload = build_instance_payload(family, instance, &effective)?;
                commands.push(Command::SetPayload {
                    id: node_id,
                    payload,
                });
                updated_nodes.push(node_id);
            }
        }

        let revision = if commands.is_empty() {
            bus.graph().revision()
        } else {
            let record = bus.apply_batch(actor, ts, commands)?;
            record.revision
        };

        if let Some(family_mut) = self.families.get_mut(family_id)
            && let Some(type_mut) = family_mut.types.get_mut(type_id)
        {
            type_mut.parameters.insert(param_name.to_owned(), new_value);
        }

        Ok(TypePropagationReport {
            family_id: family_id.to_owned(),
            type_id: type_id.to_owned(),
            updated_nodes,
            revision,
        })
    }

    /// Registers a reusable [`ElementGroup`] definition.
    pub fn create_group(&mut self, group: ElementGroup) -> Result<(), PigError> {
        if group.group_id.trim().is_empty() {
            return Err(PigError::InvalidParameter(
                "ElementGroup.group_id must not be empty".to_owned(),
            ));
        }
        if group.name.trim().is_empty() {
            return Err(PigError::InvalidParameter(
                "ElementGroup.name must not be empty".to_owned(),
            ));
        }
        check_finite_vec3(group.origin, "ElementGroup.origin")?;
        if group.member_node_ids.is_empty() {
            return Err(PigError::InvalidParameter(format!(
                "group '{}' must contain at least one member node",
                group.group_id
            )));
        }
        if self.groups.contains_key(&group.group_id) {
            return Err(PigError::InvalidParameter(format!(
                "group '{}' already exists",
                group.group_id
            )));
        }
        let mut unique: BTreeSet<NodeId> = BTreeSet::new();
        for &id in &group.member_node_ids {
            if !unique.insert(id) {
                return Err(PigError::InvalidParameter(format!(
                    "duplicate member node {id} in group '{}'",
                    group.group_id
                )));
            }
        }
        self.groups.insert(group.group_id.clone(), group);
        Ok(())
    }

    /// Places a translated copy of `group_id` at `target_origin` in one atomic transaction.
    pub fn place_group_instance(
        &mut self,
        bus: &mut CommandBus,
        group_id: &str,
        target_origin: [f64; 3],
        actor: ActorId,
        ts: u64,
    ) -> Result<(CommandRecord, GroupInstance), PigError> {
        check_finite_vec3(target_origin, "target_origin")?;
        let Some(group) = self.groups.get(group_id).cloned() else {
            return Err(PigError::InvalidParameter(format!(
                "group '{group_id}' not found"
            )));
        };

        let delta = [
            target_origin[0] - group.origin[0],
            target_origin[1] - group.origin[1],
            target_origin[2] - group.origin[2],
        ];
        let instance_id = format!("{group_id}#{}", self.next_group_instance_seq);

        let mut reserved: BTreeSet<NodeId> = BTreeSet::new();
        let mut remap: BTreeMap<NodeId, NodeId> = BTreeMap::new();
        let mut new_member_ids = Vec::with_capacity(group.member_node_ids.len());
        for &src_id in &group.member_node_ids {
            if bus.graph().get(src_id).is_none() {
                return Err(PigError::NodeNotFound(src_id));
            }
            let new_id = self.allocate_node_id(bus, &reserved)?;
            reserved.insert(new_id);
            remap.insert(src_id, new_id);
            new_member_ids.push(new_id);
        }

        let mut commands = Vec::with_capacity(group.member_node_ids.len());
        let mut cloned_instances = Vec::new();
        for &src_id in &group.member_node_ids {
            let Some(src_node) = bus.graph().get(src_id) else {
                return Err(PigError::NodeNotFound(src_id));
            };
            let Some(&new_id) = remap.get(&src_id) else {
                return Err(PigError::NodeNotFound(src_id));
            };
            let seed = format!("group-instance:{group_id}:{instance_id}:{src_id}:{new_id}");
            let cloned_node = clone_node_translated(
                src_node,
                new_id,
                ElementGuid::from_seed(seed.as_bytes()),
                delta,
                None,
                &remap,
                bus,
            );
            commands.push(Command::UpsertNode { node: cloned_node });

            if let Some(src_inst) = self.instances.get(&src_id) {
                let mut cloned_inst = src_inst.clone();
                cloned_inst.node_id = new_id;
                cloned_inst.origin = add_vec3(src_inst.origin, delta);
                cloned_inst.adaptive_points = src_inst
                    .adaptive_points
                    .iter()
                    .map(|pt| add_vec3(*pt, delta))
                    .collect();
                cloned_inst.host_node_id = src_inst
                    .host_node_id
                    .map(|hid| remap.get(&hid).copied().unwrap_or(hid));
                cloned_instances.push(cloned_inst);
            }
        }

        let record = bus.apply_batch(actor, ts, commands)?;
        self.next_group_instance_seq = self.next_group_instance_seq.saturating_add(1);
        for &new_id in &new_member_ids {
            self.advance_next_node_id(new_id);
        }
        for inst in cloned_instances {
            self.instances.insert(inst.node_id, inst);
        }
        let group_instance = GroupInstance {
            instance_id: instance_id.clone(),
            group_id: group.group_id,
            origin: target_origin,
            member_node_ids: new_member_ids,
        };
        self.group_instances
            .insert(instance_id, group_instance.clone());
        Ok((record, group_instance))
    }

    /// Replicates `source_nodes` to `to_level_id` with exact Z shift (`to_level_z_m - from_level_z_m`)
    /// and fresh deterministic [`NodeId`]s and [`ElementGuid`]s in one atomic transaction.
    #[allow(clippy::too_many_arguments)]
    pub fn copy_nodes_to_level(
        &mut self,
        bus: &mut CommandBus,
        source_nodes: &[NodeId],
        from_level_z_m: f64,
        to_level_id: NodeId,
        to_level_z_m: f64,
        actor: ActorId,
        ts: u64,
    ) -> Result<(CommandRecord, Vec<NodeId>), PigError> {
        if source_nodes.is_empty() {
            return Err(PigError::InvalidParameter(
                "source_nodes must not be empty".to_owned(),
            ));
        }
        check_finite(from_level_z_m, "from_level_z_m")?;
        check_finite(to_level_z_m, "to_level_z_m")?;
        if bus.graph().get(to_level_id).is_none() {
            return Err(PigError::NodeNotFound(to_level_id));
        }

        let dz = to_level_z_m - from_level_z_m;
        let delta = [0.0, 0.0, dz];

        let mut reserved: BTreeSet<NodeId> = BTreeSet::new();
        let mut remap: BTreeMap<NodeId, NodeId> = BTreeMap::new();
        let mut new_ids = Vec::with_capacity(source_nodes.len());
        for &src_id in source_nodes {
            if remap.contains_key(&src_id) {
                return Err(PigError::InvalidParameter(format!(
                    "duplicate source node {src_id} in copy_nodes_to_level"
                )));
            }
            if bus.graph().get(src_id).is_none() {
                return Err(PigError::NodeNotFound(src_id));
            }
            let new_id = self.allocate_node_id(bus, &reserved)?;
            reserved.insert(new_id);
            remap.insert(src_id, new_id);
            new_ids.push(new_id);
        }

        let mut commands = Vec::with_capacity(source_nodes.len());
        let mut cloned_instances = Vec::new();
        for &src_id in source_nodes {
            let Some(src_node) = bus.graph().get(src_id) else {
                return Err(PigError::NodeNotFound(src_id));
            };
            let Some(&new_id) = remap.get(&src_id) else {
                return Err(PigError::NodeNotFound(src_id));
            };
            let seed = format!(
                "copy-to-level:{}:{}:{}:{}",
                to_level_id.0,
                to_level_z_m.to_bits(),
                src_id.0,
                new_id.0
            );
            let cloned_node = clone_node_translated(
                src_node,
                new_id,
                ElementGuid::from_seed(seed.as_bytes()),
                delta,
                Some(to_level_id),
                &remap,
                bus,
            );
            commands.push(Command::UpsertNode { node: cloned_node });

            if let Some(src_inst) = self.instances.get(&src_id) {
                let mut cloned_inst = src_inst.clone();
                cloned_inst.node_id = new_id;
                cloned_inst.level_id = Some(to_level_id);
                cloned_inst.origin = add_vec3(src_inst.origin, delta);
                cloned_inst.adaptive_points = src_inst
                    .adaptive_points
                    .iter()
                    .map(|pt| add_vec3(*pt, delta))
                    .collect();
                cloned_inst.host_node_id = src_inst
                    .host_node_id
                    .map(|hid| remap.get(&hid).copied().unwrap_or(hid));
                cloned_instances.push(cloned_inst);
            }
        }

        let record = bus.apply_batch(actor, ts, commands)?;
        for &new_id in &new_ids {
            self.advance_next_node_id(new_id);
        }
        for inst in cloned_instances {
            self.instances.insert(inst.node_id, inst);
        }
        Ok((record, new_ids))
    }

    fn allocate_node_id(
        &self,
        bus: &CommandBus,
        reserved: &BTreeSet<NodeId>,
    ) -> Result<NodeId, PigError> {
        let start = self.next_node_id.max(1);
        let mut candidate = start;
        loop {
            let id = NodeId(candidate);
            if bus.graph().get(id).is_none()
                && !self.instances.contains_key(&id)
                && !reserved.contains(&id)
            {
                return Ok(id);
            }
            candidate = if candidate == u64::MAX {
                1
            } else {
                candidate + 1
            };
            if candidate == start {
                return Err(PigError::InvalidParameter(
                    "exhausted NodeId space while allocating family instance".to_owned(),
                ));
            }
        }
    }

    pub(crate) fn advance_next_node_id(&mut self, used: NodeId) {
        let next = used.0.saturating_add(1);
        if next > self.next_node_id {
            self.next_node_id = next;
        }
    }
}

fn host_wall_centerline_xy(
    host_node: &PigNode,
    host_instance: Option<&FamilyInstance>,
) -> ([f64; 2], [f64; 2]) {
    if let NodePayload::CustomJson(serde_json::Value::Object(map)) = &host_node.payload
        && let (Some(start_arr), Some(end_arr)) = (
            map.get("start").and_then(serde_json::Value::as_array),
            map.get("end").and_then(serde_json::Value::as_array),
        )
        && let (Some(sx), Some(sy), Some(ex), Some(ey)) = (
            start_arr.first().and_then(serde_json::Value::as_f64),
            start_arr.get(1).and_then(serde_json::Value::as_f64),
            end_arr.first().and_then(serde_json::Value::as_f64),
            end_arr.get(1).and_then(serde_json::Value::as_f64),
        )
        && sx.is_finite()
        && sy.is_finite()
        && ex.is_finite()
        && ey.is_finite()
    {
        let dx = ex - sx;
        let dy = ey - sy;
        let len = dx.hypot(dy);
        if len > 1e-12 {
            return ([sx, sy], [dx / len, dy / len]);
        }
    }
    if let Some(inst) = host_instance {
        let (sin_r, cos_r) = inst.rotation_rad.sin_cos();
        return ([inst.origin[0], inst.origin[1]], [cos_r, sin_r]);
    }
    if let NodePayload::BoxSolid { origin, .. } = host_node.payload {
        return ([origin[0], origin[1]], [1.0, 0.0]);
    }
    ([0.0, 0.0], [1.0, 0.0])
}

fn opening_slot_bounds(
    origin: [f64; 3],
    effective: &BTreeMap<String, FamilyParamValue>,
    wall_start: [f64; 2],
    wall_dir: [f64; 2],
) -> ([f64; 2], [f64; 2]) {
    let width_m = get_length(effective, "width_m")
        .or_else(|| get_length(effective, "length_m"))
        .unwrap_or(1.0);
    let height_m = get_length_or(effective, "height_m", 1.0);
    let s_center =
        (origin[0] - wall_start[0]) * wall_dir[0] + (origin[1] - wall_start[1]) * wall_dir[1];
    let half_w = 0.5 * width_m;
    (
        [s_center - half_w, s_center + half_w],
        [origin[2], origin[2] + height_m],
    )
}

fn merge_effective_parameters(
    family: &FamilyDefinition,
    family_type: &FamilyType,
    instance_overrides: &BTreeMap<String, FamilyParamValue>,
) -> BTreeMap<String, FamilyParamValue> {
    let mut resolved = BTreeMap::new();
    for spec in &family.parameter_specs {
        resolved.insert(spec.name.clone(), spec.default_value.clone());
    }
    for (k, v) in &family_type.parameters {
        resolved.insert(k.clone(), v.clone());
    }
    for (k, v) in instance_overrides {
        resolved.insert(k.clone(), v.clone());
    }
    resolved
}

fn param_value_as_f64(value: &FamilyParamValue) -> Option<f64> {
    match value {
        FamilyParamValue::LengthM(v) | FamilyParamValue::AreaM2(v) => Some(*v),
        FamilyParamValue::Count(v) => Some(*v as f64),
        FamilyParamValue::Text(_) | FamilyParamValue::Material(_) | FamilyParamValue::Bool(_) => {
            None
        }
    }
}

fn build_instance_payload(
    family: &FamilyDefinition,
    instance: &FamilyInstance,
    effective: &BTreeMap<String, FamilyParamValue>,
) -> Result<NodePayload, PigError> {
    match family.category {
        FamilyCategory::Column => {
            if let Some(diameter_m) = get_length(effective, "diameter_m") {
                let height = get_length_or(effective, "height_m", 3.0);
                let radius = diameter_m * 0.5;
                check_positive(radius, "Column.radius")?;
                check_positive(height, "Column.height")?;
                return Ok(NodePayload::CylinderSolid {
                    origin: instance.origin,
                    axis: [0.0, 0.0, 1.0],
                    radius,
                    height,
                });
            }
            let width = get_length_or(effective, "width_m", 0.4);
            let depth = get_length_or(effective, "depth_m", width);
            let height = get_length_or(effective, "height_m", 3.0);
            check_positive(width, "Column.width_m")?;
            check_positive(depth, "Column.depth_m")?;
            check_positive(height, "Column.height_m")?;
            Ok(NodePayload::BoxSolid {
                origin: instance.origin,
                size: [width, depth, height],
            })
        }
        FamilyCategory::Wall => {
            let length = get_length_or(effective, "length_m", 4.0);
            let thickness = get_length_or(effective, "thickness_m", 0.2);
            let height = get_length_or(effective, "height_m", 3.0);
            check_positive(length, "Wall.length_m")?;
            check_positive(thickness, "Wall.thickness_m")?;
            check_positive(height, "Wall.height_m")?;
            Ok(NodePayload::BoxSolid {
                origin: instance.origin,
                size: [length, thickness, height],
            })
        }
        FamilyCategory::CurtainWall => {
            let width = get_length_or(effective, "width_m", 1.5);
            let thickness = get_length_or(effective, "thickness_m", 0.12);
            let height = get_length_or(effective, "height_m", 3.2);
            check_positive(width, "CurtainWall.width_m")?;
            check_positive(thickness, "CurtainWall.thickness_m")?;
            check_positive(height, "CurtainWall.height_m")?;
            Ok(NodePayload::BoxSolid {
                origin: instance.origin,
                size: [width, thickness, height],
            })
        }
        FamilyCategory::Beam => {
            let span = get_length_or(effective, "span_m", 6.0);
            let width = get_length_or(effective, "width_m", 0.3);
            let depth = get_length_or(effective, "depth_m", 0.6);
            check_positive(span, "Beam.span_m")?;
            check_positive(width, "Beam.width_m")?;
            check_positive(depth, "Beam.depth_m")?;
            Ok(NodePayload::BoxSolid {
                origin: instance.origin,
                size: [span, width, depth],
            })
        }
        FamilyCategory::Slab => {
            let length = get_length_or(effective, "length_m", 6.0);
            let width = get_length_or(effective, "width_m", 6.0);
            let thickness = get_length_or(effective, "thickness_m", 0.2);
            check_positive(length, "Slab.length_m")?;
            check_positive(width, "Slab.width_m")?;
            check_positive(thickness, "Slab.thickness_m")?;
            Ok(NodePayload::BoxSolid {
                origin: instance.origin,
                size: [length, width, thickness],
            })
        }
        FamilyCategory::Door
        | FamilyCategory::Window
        | FamilyCategory::Roof
        | FamilyCategory::Ceiling
        | FamilyCategory::Stair
        | FamilyCategory::Ramp
        | FamilyCategory::Railing
        | FamilyCategory::Elevator
        | FamilyCategory::Furniture
        | FamilyCategory::Foundation
        | FamilyCategory::SiteLandscape
        | FamilyCategory::Equipment
        | FamilyCategory::PlumbingFixture
        | FamilyCategory::LightingFixture
        | FamilyCategory::HvacTerminal
        | FamilyCategory::FireProtection
        | FamilyCategory::GenericModel => {
            let dx = get_length(effective, "width_m")
                .or_else(|| get_length(effective, "length_m"))
                .unwrap_or(1.0);
            let dy = get_length(effective, "depth_m")
                .or_else(|| get_length(effective, "thickness_m"))
                .or_else(|| get_length(effective, "length_m"))
                .unwrap_or(0.1);
            let dz = get_length_or(effective, "height_m", 1.0);
            check_positive(dx, "FamilyInstance.width_m")?;
            check_positive(dy, "FamilyInstance.depth_m")?;
            check_positive(dz, "FamilyInstance.height_m")?;

            let mut params_obj = serde_json::Map::new();
            for (k, v) in effective {
                params_obj.insert(k.clone(), v.to_json_value());
            }

            Ok(NodePayload::CustomJson(serde_json::json!({
                "family_id": instance.family_id,
                "type_id": instance.type_id,
                "category": family.category.as_str(),
                "hosted": family.hosted,
                "host_node_id": instance.host_node_id.map(NodeId::get),
                "level_id": instance.level_id.map(NodeId::get),
                "origin": instance.origin,
                "rotation_rad": instance.rotation_rad,
                "flipped": instance.flipped,
                "dimensions_m": [dx, dy, dz],
                "parameters": serde_json::Value::Object(params_obj),
            })))
        }
    }
}

fn clone_node_translated(
    src_node: &PigNode,
    new_id: NodeId,
    new_guid: ElementGuid,
    delta: [f64; 3],
    to_level_id: Option<NodeId>,
    remap: &BTreeMap<NodeId, NodeId>,
    bus: &CommandBus,
) -> PigNode {
    let mut new_inputs = Vec::with_capacity(src_node.inputs.len());
    for &inp in &src_node.inputs {
        let mapped = if let Some(&cloned_inp) = remap.get(&inp) {
            cloned_inp
        } else if let Some(target_level) = to_level_id
            && is_level_node(bus, inp)
        {
            target_level
        } else {
            inp
        };
        if !new_inputs.contains(&mapped) {
            new_inputs.push(mapped);
        }
    }
    if let Some(target_level) = to_level_id
        && !new_inputs.contains(&target_level)
    {
        new_inputs.push(target_level);
    }

    let mut new_anchors = Vec::with_capacity(src_node.anchors.len());
    for anchor in &src_node.anchors {
        let updated = match anchor {
            DatumAnchor::LevelDatum {
                level_id,
                elevation_offset_m,
            } => DatumAnchor::LevelDatum {
                level_id: to_level_id.unwrap_or(*level_id),
                elevation_offset_m: *elevation_offset_m,
            },
            DatumAnchor::CenterlineParam {
                host_id,
                t,
                lateral_offset_m,
            } => DatumAnchor::CenterlineParam {
                host_id: remap.get(host_id).copied().unwrap_or(*host_id),
                t: *t,
                lateral_offset_m: *lateral_offset_m,
            },
            DatumAnchor::GridIntersection {
                grid_u,
                grid_v,
                level,
            } => DatumAnchor::GridIntersection {
                grid_u: remap.get(grid_u).copied().unwrap_or(*grid_u),
                grid_v: remap.get(grid_v).copied().unwrap_or(*grid_v),
                level: to_level_id.unwrap_or(*level),
            },
            DatumAnchor::GridLine { .. }
            | DatumAnchor::OpeningAnchor { .. }
            | DatumAnchor::FaceAnchor { .. } => anchor.clone(),
        };
        new_anchors.push(updated);
    }

    let payload = translate_payload(&src_node.payload, delta, to_level_id, remap);

    PigNode {
        id: new_id,
        guid: new_guid,
        name: format!("{}#{}", src_node.name, new_id.0),
        kind: src_node.kind,
        inputs: new_inputs,
        anchors: new_anchors,
        payload,
        content_hash: ContentHash::ZERO,
    }
}

fn translate_payload(
    payload: &NodePayload,
    delta: [f64; 3],
    to_level_id: Option<NodeId>,
    remap: &BTreeMap<NodeId, NodeId>,
) -> NodePayload {
    match payload {
        NodePayload::BoxSolid { origin, size } => NodePayload::BoxSolid {
            origin: add_vec3(*origin, delta),
            size: *size,
        },
        NodePayload::CylinderSolid {
            origin,
            axis,
            radius,
            height,
        } => NodePayload::CylinderSolid {
            origin: add_vec3(*origin, delta),
            axis: *axis,
            radius: *radius,
            height: *height,
        },
        NodePayload::DatumPlane { origin, normal } => NodePayload::DatumPlane {
            origin: add_vec3(*origin, delta),
            normal: *normal,
        },
        NodePayload::GridAxis { start, end, label } => NodePayload::GridAxis {
            start: [start[0] + delta[0], start[1] + delta[1]],
            end: [end[0] + delta[0], end[1] + delta[1]],
            label: label.clone(),
        },
        NodePayload::Level { elevation_m, name } => NodePayload::Level {
            elevation_m: *elevation_m + delta[2],
            name: name.clone(),
        },
        NodePayload::ScalarParam { value, unit } => NodePayload::ScalarParam {
            value: *value,
            unit: unit.clone(),
        },
        NodePayload::Placement { parent, matrix } => {
            let mut next_matrix = *matrix;
            next_matrix[3][0] += delta[0];
            next_matrix[3][1] += delta[1];
            next_matrix[3][2] += delta[2];
            NodePayload::Placement {
                parent: parent.map(|p| remap.get(&p).copied().unwrap_or(p)),
                matrix: next_matrix,
            }
        }
        NodePayload::CustomJson(val) => {
            let mut cloned = val.clone();
            if let serde_json::Value::Object(ref mut map) = cloned {
                if let Some(serde_json::Value::Array(arr)) = map.get_mut("origin")
                    && arr.len() == 3
                    && let (Some(x), Some(y), Some(z)) =
                        (arr[0].as_f64(), arr[1].as_f64(), arr[2].as_f64())
                {
                    arr[0] = serde_json::json!(x + delta[0]);
                    arr[1] = serde_json::json!(y + delta[1]);
                    arr[2] = serde_json::json!(z + delta[2]);
                }
                if let Some(level_id) = to_level_id {
                    map.insert("level_id".to_owned(), serde_json::json!(level_id.get()));
                }
                if let Some(host_u64) = map.get("host_node_id").and_then(serde_json::Value::as_u64)
                    && let Some(&mapped_host) = remap.get(&NodeId(host_u64))
                {
                    map.insert(
                        "host_node_id".to_owned(),
                        serde_json::json!(mapped_host.get()),
                    );
                }
            }
            NodePayload::CustomJson(cloned)
        }
        NodePayload::CustomMsgPack(bytes) => NodePayload::CustomMsgPack(bytes.clone()),
    }
}

fn is_level_node(bus: &CommandBus, id: NodeId) -> bool {
    matches!(
        bus.graph().get(id).map(|node| &node.payload),
        Some(NodePayload::Level { .. })
    )
}

fn get_length(params: &BTreeMap<String, FamilyParamValue>, key: &str) -> Option<f64> {
    params.get(key).and_then(FamilyParamValue::as_length_m)
}

fn get_length_or(params: &BTreeMap<String, FamilyParamValue>, key: &str, fallback: f64) -> f64 {
    get_length(params, key).unwrap_or(fallback)
}

fn add_vec3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn check_finite(value: f64, label: &str) -> Result<(), PigError> {
    if !value.is_finite() {
        return Err(PigError::InvalidParameter(format!(
            "{label} must be finite, got {value}"
        )));
    }
    Ok(())
}

fn check_finite_vec3(values: [f64; 3], label: &str) -> Result<(), PigError> {
    for value in values {
        check_finite(value, label)?;
    }
    Ok(())
}

fn check_positive(value: f64, label: &str) -> Result<(), PigError> {
    if !value.is_finite() || value <= 0.0 {
        return Err(PigError::InvalidParameter(format!(
            "{label} must be finite and positive, got {value}"
        )));
    }
    Ok(())
}

fn param_spec(
    name: &str,
    is_type_parameter: bool,
    default_value: FamilyParamValue,
) -> FamilyParamSpec {
    FamilyParamSpec {
        name: name.to_owned(),
        kind: default_value.kind(),
        is_type_parameter,
        default_value,
        formula: None,
    }
}

fn make_type(
    type_id: &str,
    name: &str,
    params: impl IntoIterator<Item = (&'static str, FamilyParamValue)>,
) -> (String, FamilyType) {
    let mut map = BTreeMap::new();
    for (k, v) in params {
        map.insert(k.to_owned(), v);
    }
    (
        type_id.to_owned(),
        FamilyType {
            type_id: type_id.to_owned(),
            name: name.to_owned(),
            parameters: map,
        },
    )
}

fn starter_library_definitions() -> Vec<FamilyDefinition> {
    vec![
        // 1. Exterior RC + Masonry Wall
        FamilyDefinition {
            family_id: "wall-ext-rc".to_owned(),
            name: "Exterior RC + Masonry Wall".to_owned(),
            category: FamilyCategory::Wall,
            hosted: false,
            parameter_specs: vec![
                param_spec("thickness_m", true, FamilyParamValue::LengthM(0.20)),
                param_spec("height_m", true, FamilyParamValue::LengthM(3.20)),
                param_spec(
                    "material",
                    true,
                    FamilyParamValue::Material("RC+Masonry".to_owned()),
                ),
                param_spec("fire_rating_hr", true, FamilyParamValue::Count(2)),
                param_spec("length_m", false, FamilyParamValue::LengthM(4.00)),
            ],
            types: BTreeMap::from([
                make_type(
                    "200mm",
                    "Exterior RC Wall 200mm",
                    [
                        ("thickness_m", FamilyParamValue::LengthM(0.20)),
                        ("height_m", FamilyParamValue::LengthM(3.20)),
                    ],
                ),
                make_type(
                    "250mm",
                    "Exterior RC Wall 250mm",
                    [
                        ("thickness_m", FamilyParamValue::LengthM(0.25)),
                        ("height_m", FamilyParamValue::LengthM(3.20)),
                    ],
                ),
            ]),
        },
        // 2. Interior Partition Wall
        FamilyDefinition {
            family_id: "wall-int-part".to_owned(),
            name: "Interior Partition Wall".to_owned(),
            category: FamilyCategory::Wall,
            hosted: false,
            parameter_specs: vec![
                param_spec("thickness_m", true, FamilyParamValue::LengthM(0.10)),
                param_spec("height_m", true, FamilyParamValue::LengthM(3.00)),
                param_spec(
                    "material",
                    true,
                    FamilyParamValue::Material("GypsumStud".to_owned()),
                ),
                param_spec("acoustic_stc", true, FamilyParamValue::Count(45)),
                param_spec("length_m", false, FamilyParamValue::LengthM(3.00)),
            ],
            types: BTreeMap::from([
                make_type(
                    "100mm",
                    "Interior Partition 100mm",
                    [
                        ("thickness_m", FamilyParamValue::LengthM(0.10)),
                        ("height_m", FamilyParamValue::LengthM(3.00)),
                    ],
                ),
                make_type(
                    "150mm",
                    "Interior Partition 150mm",
                    [
                        ("thickness_m", FamilyParamValue::LengthM(0.15)),
                        ("height_m", FamilyParamValue::LengthM(3.00)),
                    ],
                ),
            ]),
        },
        // 3. Hosted Single Flush Door
        FamilyDefinition {
            family_id: "door-single-flush".to_owned(),
            name: "Single Flush Door".to_owned(),
            category: FamilyCategory::Door,
            hosted: true,
            parameter_specs: vec![
                param_spec("width_m", true, FamilyParamValue::LengthM(0.90)),
                param_spec("height_m", true, FamilyParamValue::LengthM(2.10)),
                param_spec("thickness_m", true, FamilyParamValue::LengthM(0.045)),
                param_spec(
                    "material",
                    true,
                    FamilyParamValue::Material("TimberFlush".to_owned()),
                ),
                param_spec("fire_rated", true, FamilyParamValue::Bool(true)),
                param_spec("sill_height_m", false, FamilyParamValue::LengthM(0.0)),
                param_spec("mark", false, FamilyParamValue::Text("D-01".to_owned())),
            ],
            types: BTreeMap::from([
                make_type(
                    "900x2100",
                    "Single Flush 900x2100",
                    [
                        ("width_m", FamilyParamValue::LengthM(0.90)),
                        ("height_m", FamilyParamValue::LengthM(2.10)),
                    ],
                ),
                make_type(
                    "1000x2100",
                    "Single Flush 1000x2100",
                    [
                        ("width_m", FamilyParamValue::LengthM(1.00)),
                        ("height_m", FamilyParamValue::LengthM(2.10)),
                    ],
                ),
            ]),
        },
        // 4. Hosted Double Glass Door
        FamilyDefinition {
            family_id: "door-double-glass".to_owned(),
            name: "Double Glass Door".to_owned(),
            category: FamilyCategory::Door,
            hosted: true,
            parameter_specs: vec![
                param_spec("width_m", true, FamilyParamValue::LengthM(1.80)),
                param_spec("height_m", true, FamilyParamValue::LengthM(2.10)),
                param_spec("thickness_m", true, FamilyParamValue::LengthM(0.05)),
                param_spec(
                    "material",
                    true,
                    FamilyParamValue::Material("TemperedGlass".to_owned()),
                ),
                param_spec("sill_height_m", false, FamilyParamValue::LengthM(0.0)),
                param_spec("mark", false, FamilyParamValue::Text("D-02".to_owned())),
            ],
            types: BTreeMap::from([
                make_type(
                    "1800x2100",
                    "Double Glass 1800x2100",
                    [
                        ("width_m", FamilyParamValue::LengthM(1.80)),
                        ("height_m", FamilyParamValue::LengthM(2.10)),
                    ],
                ),
                make_type(
                    "2000x2400",
                    "Double Glass 2000x2400",
                    [
                        ("width_m", FamilyParamValue::LengthM(2.00)),
                        ("height_m", FamilyParamValue::LengthM(2.40)),
                    ],
                ),
            ]),
        },
        // 5. Hosted Casement Window
        FamilyDefinition {
            family_id: "window-casement".to_owned(),
            name: "Casement Window".to_owned(),
            category: FamilyCategory::Window,
            hosted: true,
            parameter_specs: vec![
                param_spec("width_m", true, FamilyParamValue::LengthM(1.20)),
                param_spec("height_m", true, FamilyParamValue::LengthM(1.50)),
                param_spec("thickness_m", true, FamilyParamValue::LengthM(0.08)),
                param_spec(
                    "material",
                    true,
                    FamilyParamValue::Material("AluminumDoubleGlazed".to_owned()),
                ),
                param_spec("operable", true, FamilyParamValue::Bool(true)),
                param_spec("sill_height_m", false, FamilyParamValue::LengthM(0.90)),
                param_spec("mark", false, FamilyParamValue::Text("W-01".to_owned())),
            ],
            types: BTreeMap::from([
                make_type(
                    "1200x1500",
                    "Casement 1200x1500",
                    [
                        ("width_m", FamilyParamValue::LengthM(1.20)),
                        ("height_m", FamilyParamValue::LengthM(1.50)),
                    ],
                ),
                make_type(
                    "1800x1500",
                    "Casement 1800x1500",
                    [
                        ("width_m", FamilyParamValue::LengthM(1.80)),
                        ("height_m", FamilyParamValue::LengthM(1.50)),
                    ],
                ),
            ]),
        },
        // 6. Curtain Wall Glazed Panel
        FamilyDefinition {
            family_id: "curtain-wall-panel".to_owned(),
            name: "Curtain Wall Glazed Panel".to_owned(),
            category: FamilyCategory::CurtainWall,
            hosted: false,
            parameter_specs: vec![
                param_spec("width_m", true, FamilyParamValue::LengthM(1.50)),
                param_spec("thickness_m", true, FamilyParamValue::LengthM(0.12)),
                param_spec("height_m", true, FamilyParamValue::LengthM(3.20)),
                param_spec(
                    "material",
                    true,
                    FamilyParamValue::Material("LowEGlazing".to_owned()),
                ),
                param_spec("mullion_count", false, FamilyParamValue::Count(2)),
            ],
            types: BTreeMap::from([
                make_type(
                    "1500x3200",
                    "Curtain Panel 1500x3200",
                    [
                        ("width_m", FamilyParamValue::LengthM(1.50)),
                        ("height_m", FamilyParamValue::LengthM(3.20)),
                    ],
                ),
                make_type(
                    "1200x3600",
                    "Curtain Panel 1200x3600",
                    [
                        ("width_m", FamilyParamValue::LengthM(1.20)),
                        ("height_m", FamilyParamValue::LengthM(3.60)),
                    ],
                ),
            ]),
        },
        // 7. Rectangular RC Column
        FamilyDefinition {
            family_id: "col-rc-rect".to_owned(),
            name: "Rectangular RC Column".to_owned(),
            category: FamilyCategory::Column,
            hosted: false,
            parameter_specs: vec![
                param_spec("width_m", true, FamilyParamValue::LengthM(0.40)),
                param_spec("depth_m", true, FamilyParamValue::LengthM(0.40)),
                param_spec("height_m", true, FamilyParamValue::LengthM(3.20)),
                param_spec(
                    "material",
                    true,
                    FamilyParamValue::Material("ConcreteC40".to_owned()),
                ),
                param_spec("mark", false, FamilyParamValue::Text("C-01".to_owned())),
            ],
            types: BTreeMap::from([
                make_type(
                    "400x400",
                    "RC Column 400x400",
                    [
                        ("width_m", FamilyParamValue::LengthM(0.40)),
                        ("depth_m", FamilyParamValue::LengthM(0.40)),
                    ],
                ),
                make_type(
                    "600x600",
                    "RC Column 600x600",
                    [
                        ("width_m", FamilyParamValue::LengthM(0.60)),
                        ("depth_m", FamilyParamValue::LengthM(0.60)),
                    ],
                ),
            ]),
        },
        // 8. Circular RC Column
        FamilyDefinition {
            family_id: "col-rc-circ".to_owned(),
            name: "Circular RC Column".to_owned(),
            category: FamilyCategory::Column,
            hosted: false,
            parameter_specs: vec![
                param_spec("diameter_m", true, FamilyParamValue::LengthM(0.50)),
                param_spec("height_m", true, FamilyParamValue::LengthM(3.20)),
                param_spec(
                    "material",
                    true,
                    FamilyParamValue::Material("ConcreteC40".to_owned()),
                ),
                param_spec("mark", false, FamilyParamValue::Text("CC-01".to_owned())),
            ],
            types: BTreeMap::from([
                make_type(
                    "D500",
                    "Circular RC Column D500",
                    [("diameter_m", FamilyParamValue::LengthM(0.50))],
                ),
                make_type(
                    "D600",
                    "Circular RC Column D600",
                    [("diameter_m", FamilyParamValue::LengthM(0.60))],
                ),
            ]),
        },
        // 9. Rectangular RC Beam
        FamilyDefinition {
            family_id: "beam-rc-rect".to_owned(),
            name: "Rectangular RC Beam".to_owned(),
            category: FamilyCategory::Beam,
            hosted: false,
            parameter_specs: vec![
                param_spec("width_m", true, FamilyParamValue::LengthM(0.30)),
                param_spec("depth_m", true, FamilyParamValue::LengthM(0.60)),
                param_spec(
                    "material",
                    true,
                    FamilyParamValue::Material("ConcreteC35".to_owned()),
                ),
                param_spec("span_m", false, FamilyParamValue::LengthM(6.00)),
                param_spec("mark", false, FamilyParamValue::Text("B-01".to_owned())),
            ],
            types: BTreeMap::from([
                make_type(
                    "300x600",
                    "RC Beam 300x600",
                    [
                        ("width_m", FamilyParamValue::LengthM(0.30)),
                        ("depth_m", FamilyParamValue::LengthM(0.60)),
                    ],
                ),
                make_type(
                    "400x750",
                    "RC Beam 400x750",
                    [
                        ("width_m", FamilyParamValue::LengthM(0.40)),
                        ("depth_m", FamilyParamValue::LengthM(0.75)),
                    ],
                ),
            ]),
        },
        // 10. WC & Basin Fixture Set
        FamilyDefinition {
            family_id: "plumb-wc-basin".to_owned(),
            name: "WC & Basin Fixture Set".to_owned(),
            category: FamilyCategory::PlumbingFixture,
            hosted: false,
            parameter_specs: vec![
                param_spec("width_m", true, FamilyParamValue::LengthM(0.90)),
                param_spec("depth_m", true, FamilyParamValue::LengthM(0.70)),
                param_spec("height_m", true, FamilyParamValue::LengthM(0.85)),
                param_spec(
                    "material",
                    true,
                    FamilyParamValue::Material("VitreousChina".to_owned()),
                ),
                param_spec("fixture_units", true, FamilyParamValue::Count(4)),
                param_spec("mark", false, FamilyParamValue::Text("P-01".to_owned())),
            ],
            types: BTreeMap::from([
                make_type(
                    "standard",
                    "Standard WC & Basin",
                    [
                        ("width_m", FamilyParamValue::LengthM(0.90)),
                        ("depth_m", FamilyParamValue::LengthM(0.70)),
                        ("height_m", FamilyParamValue::LengthM(0.85)),
                    ],
                ),
                make_type(
                    "accessible",
                    "Accessible WC & Basin",
                    [
                        ("width_m", FamilyParamValue::LengthM(1.50)),
                        ("depth_m", FamilyParamValue::LengthM(0.90)),
                        ("height_m", FamilyParamValue::LengthM(0.85)),
                    ],
                ),
            ]),
        },
        // 11. Recessed LED Panel 600x600
        FamilyDefinition {
            family_id: "elec-led-panel".to_owned(),
            name: "Recessed LED Panel 600x600".to_owned(),
            category: FamilyCategory::LightingFixture,
            hosted: false,
            parameter_specs: vec![
                param_spec("width_m", true, FamilyParamValue::LengthM(0.60)),
                param_spec("depth_m", true, FamilyParamValue::LengthM(0.60)),
                param_spec("height_m", true, FamilyParamValue::LengthM(0.04)),
                param_spec(
                    "material",
                    true,
                    FamilyParamValue::Material("AluminumDiffuser".to_owned()),
                ),
                param_spec("wattage", true, FamilyParamValue::Count(36)),
                param_spec("mounting_height_m", false, FamilyParamValue::LengthM(2.70)),
            ],
            types: BTreeMap::from([
                make_type(
                    "600x600",
                    "LED Panel 600x600 36W",
                    [
                        ("width_m", FamilyParamValue::LengthM(0.60)),
                        ("depth_m", FamilyParamValue::LengthM(0.60)),
                        ("wattage", FamilyParamValue::Count(36)),
                    ],
                ),
                make_type(
                    "1200x300",
                    "LED Panel 1200x300 40W",
                    [
                        ("width_m", FamilyParamValue::LengthM(1.20)),
                        ("depth_m", FamilyParamValue::LengthM(0.30)),
                        ("wattage", FamilyParamValue::Count(40)),
                    ],
                ),
            ]),
        },
        // 12. 4-Way Supply Air Diffuser 600x600
        FamilyDefinition {
            family_id: "hvac-supply-diffuser".to_owned(),
            name: "4-Way Supply Air Diffuser 600x600".to_owned(),
            category: FamilyCategory::HvacTerminal,
            hosted: false,
            parameter_specs: vec![
                param_spec("width_m", true, FamilyParamValue::LengthM(0.60)),
                param_spec("depth_m", true, FamilyParamValue::LengthM(0.60)),
                param_spec("height_m", true, FamilyParamValue::LengthM(0.12)),
                param_spec(
                    "material",
                    true,
                    FamilyParamValue::Material("PowderCoatedSteel".to_owned()),
                ),
                param_spec("airflow_ls", true, FamilyParamValue::Count(120)),
                param_spec("mounting_height_m", false, FamilyParamValue::LengthM(2.70)),
            ],
            types: BTreeMap::from([
                make_type(
                    "600x600",
                    "4-Way Diffuser 600x600",
                    [
                        ("width_m", FamilyParamValue::LengthM(0.60)),
                        ("depth_m", FamilyParamValue::LengthM(0.60)),
                        ("airflow_ls", FamilyParamValue::Count(120)),
                    ],
                ),
                make_type(
                    "300x300",
                    "4-Way Diffuser 300x300",
                    [
                        ("width_m", FamilyParamValue::LengthM(0.30)),
                        ("depth_m", FamilyParamValue::LengthM(0.30)),
                        ("airflow_ls", FamilyParamValue::Count(60)),
                    ],
                ),
            ]),
        },
        // 13-18. Roofs & Ceilings (6)
        box_family(
            "roof-flat-parapet",
            "Flat Parapet Roof Assembly",
            FamilyCategory::Roof,
            false,
            "MembraneConcrete",
            [12.0, 10.0, 0.35],
            [
                ("tpo-350mm", "Flat Roof TPO 350mm", [12.0, 10.0, 0.35]),
                ("green-450mm", "Flat Green Roof 450mm", [15.0, 12.0, 0.45]),
            ],
        ),
        box_family(
            "roof-gable-pitched",
            "Gable Pitched Roof",
            FamilyCategory::Roof,
            false,
            "StandingSeamMetal",
            [12.0, 8.0, 2.40],
            [
                ("25deg-metal", "Gable 25deg Metal", [12.0, 8.0, 2.00]),
                ("35deg-tile", "Gable 35deg Clay Tile", [14.0, 10.0, 3.50]),
            ],
        ),
        box_family(
            "roof-hip-pitched",
            "Hip Pitched Roof",
            FamilyCategory::Roof,
            false,
            "ClayRoofTile",
            [14.0, 10.0, 2.80],
            [
                ("22deg-tile", "Hip 22deg Clay Tile", [14.0, 10.0, 2.20]),
                ("30deg-slate", "Hip 30deg Slate", [16.0, 12.0, 3.40]),
            ],
        ),
        box_family(
            "roof-monopitch",
            "Monopitch Shed Roof",
            FamilyCategory::Roof,
            false,
            "ColorbondSteel",
            [10.0, 6.0, 1.20],
            [
                ("10deg-steel", "Monopitch 10deg Steel", [10.0, 6.0, 1.10]),
                ("15deg-steel", "Monopitch 15deg Steel", [12.0, 8.0, 2.15]),
            ],
        ),
        box_family(
            "roof-skylight",
            "Architectural Roof Skylight",
            FamilyCategory::Roof,
            false,
            "LaminatedLowEGlass",
            [1.80, 1.20, 0.25],
            [
                ("1800x1200", "Fixed Skylight 1800x1200", [1.80, 1.20, 0.25]),
                ("2400x1500", "Vented Skylight 2400x1500", [2.40, 1.50, 0.30]),
            ],
        ),
        box_family(
            "ceiling-acoustic-grid",
            "Suspended Acoustic Grid Ceiling",
            FamilyCategory::Ceiling,
            false,
            "MineralFiberTile",
            [6.00, 6.00, 0.08],
            [
                ("600x600-grid", "Acoustic Grid 600x600", [6.00, 6.00, 0.08]),
                (
                    "1200x600-grid",
                    "Acoustic Grid 1200x600",
                    [8.00, 6.00, 0.10],
                ),
            ],
        ),
        // 19-23. Circulation (5)
        box_family(
            "stair-straight-rc",
            "Straight RC Staircase",
            FamilyCategory::Stair,
            false,
            "ConcreteC35",
            [1.20, 4.80, 3.20],
            [
                (
                    "1200-commercial",
                    "Straight RC Stair 1200mm",
                    [1.20, 4.80, 3.20],
                ),
                (
                    "1500-egress",
                    "Straight RC Stair 1500mm",
                    [1.50, 5.10, 3.60],
                ),
            ],
        ),
        box_family(
            "stair-uturn-dogleg",
            "U-Turn Dogleg Staircase",
            FamilyCategory::Stair,
            false,
            "ConcreteC35",
            [2.60, 4.20, 3.20],
            [
                ("2600-core", "Dogleg Stair 2600mm Core", [2.60, 4.20, 3.20]),
                (
                    "3200-public",
                    "Dogleg Stair 3200mm Public",
                    [3.20, 4.80, 3.60],
                ),
            ],
        ),
        box_family(
            "ramp-accessible-1-12",
            "Accessible 1:12 Ramp",
            FamilyCategory::Ramp,
            false,
            "BroomFinishedConcrete",
            [1.50, 9.00, 0.75],
            [
                (
                    "1500-single",
                    "Accessible Ramp 1500mm 1:12",
                    [1.50, 9.00, 0.75],
                ),
                (
                    "1800-double",
                    "Accessible Ramp 1800mm 1:12",
                    [1.80, 12.0, 1.00],
                ),
            ],
        ),
        box_family(
            "railing-glass-balustrade",
            "Frameless Glass Balustrade",
            FamilyCategory::Railing,
            false,
            "TemperedLaminatedGlass",
            [3.00, 0.08, 1.10],
            [
                (
                    "1100-balcony",
                    "Glass Balustrade 1100mm",
                    [3.00, 0.08, 1.10],
                ),
                ("1200-atrium", "Glass Balustrade 1200mm", [3.00, 0.10, 1.20]),
            ],
        ),
        box_family(
            "elevator-passenger-car",
            "Passenger Elevator Car",
            FamilyCategory::Elevator,
            false,
            "BrushedStainlessSteel",
            [2.10, 2.20, 2.60],
            [
                (
                    "1000kg-13p",
                    "Passenger Elevator 1000kg",
                    [1.80, 2.00, 2.50],
                ),
                (
                    "1600kg-21p",
                    "Passenger Elevator 1600kg",
                    [2.10, 2.40, 2.60],
                ),
            ],
        ),
        // 24-25. Openings (2)
        box_family(
            "door-sliding-glass",
            "Sliding Glass Patio Door",
            FamilyCategory::Door,
            true,
            "AluminumLowEGlass",
            [2.40, 0.12, 2.20],
            [
                ("2400x2200", "2-Panel Sliding 2400x2200", [2.40, 0.12, 2.20]),
                ("3600x2400", "3-Panel Sliding 3600x2400", [3.60, 0.15, 2.40]),
            ],
        ),
        box_family(
            "window-awning",
            "Top-Hung Awning Window",
            FamilyCategory::Window,
            true,
            "AluminumDoubleGlazed",
            [1.20, 0.08, 0.90],
            [
                ("1200x900", "Awning Window 1200x900", [1.20, 0.08, 0.90]),
                ("1500x1000", "Awning Window 1500x1000", [1.50, 0.08, 1.00]),
            ],
        ),
        // 26-35. Furniture & Interiors (10)
        box_family(
            "furn-plaza-bench",
            "Precast Concrete Plaza Bench",
            FamilyCategory::Furniture,
            false,
            "PrecastConcrete",
            [2.20, 0.60, 0.45],
            [
                (
                    "2200-backless",
                    "Plaza Bench 2200mm Backless",
                    [2.20, 0.60, 0.45],
                ),
                (
                    "3000-backed",
                    "Plaza Bench 3000mm Backed",
                    [3.00, 0.65, 0.80],
                ),
            ],
        ),
        box_family(
            "furn-timber-bench",
            "Slatted Hardwood Timber Bench",
            FamilyCategory::Furniture,
            false,
            "HardwoodTimber",
            [1.80, 0.55, 0.45],
            [
                ("1800-park", "Timber Bench 1800mm", [1.80, 0.55, 0.45]),
                ("2400-gallery", "Timber Bench 2400mm", [2.40, 0.60, 0.45]),
            ],
        ),
        box_family(
            "furn-office-desk",
            "Modular Office Workstation Desk",
            FamilyCategory::Furniture,
            false,
            "OakLaminateSteel",
            [1.60, 0.80, 0.75],
            [
                ("1600x800", "Office Desk 1600x800", [1.60, 0.80, 0.75]),
                (
                    "1800x800-sitstand",
                    "Sit-Stand Desk 1800x800",
                    [1.80, 0.80, 1.15],
                ),
            ],
        ),
        box_family(
            "furn-task-chair",
            "Ergonomic Mesh Task Chair",
            FamilyCategory::Furniture,
            false,
            "MeshAluminum",
            [0.65, 0.65, 1.05],
            [
                ("mid-back", "Task Chair Mid-Back", [0.65, 0.65, 1.00]),
                ("high-back", "Task Chair High-Back", [0.68, 0.68, 1.20]),
            ],
        ),
        box_family(
            "furn-conference-table",
            "Boardroom Conference Table",
            FamilyCategory::Furniture,
            false,
            "WalnutVeneerSteel",
            [3.20, 1.20, 0.75],
            [
                ("8-seat", "Conference Table 8-Seat", [2.80, 1.20, 0.75]),
                ("12-seat", "Conference Table 12-Seat", [4.20, 1.40, 0.75]),
            ],
        ),
        box_family(
            "furn-reception-counter",
            "Lobby Reception Counter",
            FamilyCategory::Furniture,
            false,
            "SolidSurfaceStone",
            [3.00, 0.90, 1.10],
            [
                (
                    "3000-straight",
                    "Reception Counter 3000mm",
                    [3.00, 0.90, 1.10],
                ),
                (
                    "4500-accessible",
                    "Reception Counter 4500mm Dual",
                    [4.50, 1.00, 1.10],
                ),
            ],
        ),
        box_family(
            "furn-kitchen-island",
            "Pantry Kitchen Island",
            FamilyCategory::Furniture,
            false,
            "QuartzJoinery",
            [2.40, 1.00, 0.90],
            [
                ("2400x1000", "Kitchen Island 2400x1000", [2.40, 1.00, 0.90]),
                ("3200x1100", "Kitchen Island 3200x1100", [3.20, 1.10, 0.90]),
            ],
        ),
        box_family(
            "furn-lounge-sofa",
            "Upholstered Lounge Sofa",
            FamilyCategory::Furniture,
            false,
            "WoolUpholstery",
            [2.10, 0.90, 0.80],
            [
                ("2-seater", "Lounge Sofa 2-Seater", [1.65, 0.90, 0.80]),
                ("3-seater", "Lounge Sofa 3-Seater", [2.25, 0.90, 0.80]),
            ],
        ),
        box_family(
            "furn-storage-cabinet",
            "Full-Height Storage Cabinet",
            FamilyCategory::Furniture,
            false,
            "PowderCoatedSteel",
            [1.00, 0.45, 2.00],
            [
                ("low-1000", "Credenza Cabinet 1000mm", [1.20, 0.45, 0.75]),
                (
                    "tall-2000",
                    "Tall Storage Cabinet 2000mm",
                    [1.00, 0.45, 2.00],
                ),
            ],
        ),
        box_family(
            "furn-shelving-unit",
            "Modular Library Shelving Unit",
            FamilyCategory::Furniture,
            false,
            "BirchPlySteel",
            [1.20, 0.40, 2.10],
            [
                ("5-tier", "Shelving Unit 5-Tier", [1.20, 0.40, 1.80]),
                ("6-tier", "Shelving Unit 6-Tier", [1.50, 0.45, 2.20]),
            ],
        ),
        // 36-43. Site & Landscape (8)
        box_family(
            "site-planter-box",
            "Architectural Concrete Planter Box",
            FamilyCategory::SiteLandscape,
            false,
            "ArchitecturalConcrete",
            [1.80, 0.80, 0.65],
            [
                ("1800x800", "Planter Box 1800x800", [1.80, 0.80, 0.65]),
                (
                    "2400x1200",
                    "Tree Planter Box 2400x1200",
                    [2.40, 1.20, 0.90],
                ),
            ],
        ),
        box_family(
            "site-steel-bollard",
            "Security Steel Bollard",
            FamilyCategory::SiteLandscape,
            false,
            "GalvanizedSteel",
            [0.22, 0.22, 0.90],
            [
                ("fixed-900", "Fixed Bollard D220 H900", [0.22, 0.22, 0.90]),
                (
                    "retractable-1000",
                    "Retractable Bollard D275 H1000",
                    [0.28, 0.28, 1.00],
                ),
            ],
        ),
        box_family(
            "site-streetlight-pole",
            "LED Streetlight Pole",
            FamilyCategory::SiteLandscape,
            false,
            "AnodizedAluminum",
            [0.35, 0.35, 6.00],
            [
                (
                    "pedestrian-4m",
                    "Pedestrian Light Pole 4m",
                    [0.30, 0.30, 4.00],
                ),
                ("roadway-8m", "Roadway Light Pole 8m", [0.40, 0.40, 8.00]),
            ],
        ),
        box_family(
            "site-shade-pergola",
            "Louvered Shade Pergola",
            FamilyCategory::SiteLandscape,
            false,
            "PowderCoatedAluminum",
            [4.50, 3.60, 2.80],
            [
                ("4500x3600", "Shade Pergola 4.5x3.6m", [4.50, 3.60, 2.80]),
                ("6000x4200", "Shade Pergola 6.0x4.2m", [6.00, 4.20, 3.00]),
            ],
        ),
        box_family(
            "site-broadleaf-tree",
            "Broadleaf Shade Tree",
            FamilyCategory::SiteLandscape,
            false,
            "FoliageBroadleaf",
            [5.00, 5.00, 7.50],
            [
                ("medium-6m", "Broadleaf Tree 6m Canopy", [4.50, 4.50, 6.00]),
                (
                    "mature-10m",
                    "Broadleaf Tree 10m Canopy",
                    [7.00, 7.00, 10.00],
                ),
            ],
        ),
        box_family(
            "site-palm-tree",
            "Ornamental Palm Tree",
            FamilyCategory::SiteLandscape,
            false,
            "FoliagePalm",
            [3.20, 3.20, 8.00],
            [
                ("6m-trunk", "Palm Tree 6m Clear Trunk", [3.00, 3.00, 7.50]),
                ("9m-trunk", "Palm Tree 9m Clear Trunk", [3.80, 3.80, 10.50]),
            ],
        ),
        box_family(
            "site-retaining-wall",
            "Cantilever RC Retaining Wall",
            FamilyCategory::SiteLandscape,
            false,
            "ReinforcedConcrete",
            [4.00, 0.35, 2.40],
            [
                ("h1800", "Retaining Wall H1800mm", [4.00, 0.30, 1.80]),
                ("h3000", "Retaining Wall H3000mm", [4.00, 0.45, 3.00]),
            ],
        ),
        box_family(
            "site-precast-pad",
            "Precast Equipment Concrete Pad",
            FamilyCategory::SiteLandscape,
            false,
            "PrecastConcrete",
            [2.40, 1.80, 0.20],
            [
                ("2400x1800", "Precast Pad 2400x1800", [2.40, 1.80, 0.20]),
                ("3600x2400", "Precast Pad 3600x2400", [3.60, 2.40, 0.25]),
            ],
        ),
        // 44-48. Structural (5)
        FamilyDefinition {
            family_id: "struct-steel-ub".to_owned(),
            name: "Universal Steel I-Beam (UB)".to_owned(),
            category: FamilyCategory::Beam,
            hosted: false,
            parameter_specs: vec![
                param_spec("width_m", true, FamilyParamValue::LengthM(0.178)),
                param_spec("depth_m", true, FamilyParamValue::LengthM(0.406)),
                param_spec("span_m", false, FamilyParamValue::LengthM(7.50)),
                param_spec(
                    "material",
                    true,
                    FamilyParamValue::Material("SteelS355".to_owned()),
                ),
            ],
            types: BTreeMap::from([
                make_type(
                    "406x178x60",
                    "UB 406x178x60",
                    [
                        ("width_m", FamilyParamValue::LengthM(0.178)),
                        ("depth_m", FamilyParamValue::LengthM(0.406)),
                    ],
                ),
                make_type(
                    "533x210x92",
                    "UB 533x210x92",
                    [
                        ("width_m", FamilyParamValue::LengthM(0.210)),
                        ("depth_m", FamilyParamValue::LengthM(0.533)),
                    ],
                ),
            ]),
        },
        FamilyDefinition {
            family_id: "struct-steel-uc".to_owned(),
            name: "Universal Steel Column (UC)".to_owned(),
            category: FamilyCategory::Column,
            hosted: false,
            parameter_specs: vec![
                param_spec("width_m", true, FamilyParamValue::LengthM(0.254)),
                param_spec("depth_m", true, FamilyParamValue::LengthM(0.254)),
                param_spec("height_m", true, FamilyParamValue::LengthM(3.60)),
                param_spec(
                    "material",
                    true,
                    FamilyParamValue::Material("SteelS355".to_owned()),
                ),
            ],
            types: BTreeMap::from([
                make_type(
                    "254x254x73",
                    "UC 254x254x73",
                    [
                        ("width_m", FamilyParamValue::LengthM(0.254)),
                        ("depth_m", FamilyParamValue::LengthM(0.254)),
                    ],
                ),
                make_type(
                    "305x305x118",
                    "UC 305x305x118",
                    [
                        ("width_m", FamilyParamValue::LengthM(0.305)),
                        ("depth_m", FamilyParamValue::LengthM(0.305)),
                    ],
                ),
            ]),
        },
        FamilyDefinition {
            family_id: "struct-steel-brace".to_owned(),
            name: "Structural Steel Hollow Brace".to_owned(),
            category: FamilyCategory::Beam,
            hosted: false,
            parameter_specs: vec![
                param_spec("width_m", true, FamilyParamValue::LengthM(0.150)),
                param_spec("depth_m", true, FamilyParamValue::LengthM(0.150)),
                param_spec("span_m", false, FamilyParamValue::LengthM(5.00)),
                param_spec(
                    "material",
                    true,
                    FamilyParamValue::Material("SteelS355".to_owned()),
                ),
            ],
            types: BTreeMap::from([
                make_type(
                    "shs-150x10",
                    "SHS 150x150x10 Brace",
                    [
                        ("width_m", FamilyParamValue::LengthM(0.150)),
                        ("depth_m", FamilyParamValue::LengthM(0.150)),
                    ],
                ),
                make_type(
                    "shs-200x12",
                    "SHS 200x200x12 Brace",
                    [
                        ("width_m", FamilyParamValue::LengthM(0.200)),
                        ("depth_m", FamilyParamValue::LengthM(0.200)),
                    ],
                ),
            ]),
        },
        box_family(
            "struct-pad-footing",
            "Isolated RC Pad Footing",
            FamilyCategory::Foundation,
            false,
            "ConcreteC35",
            [2.00, 2.00, 0.55],
            [
                ("2000x2000", "Pad Footing 2000x2000x550", [2.00, 2.00, 0.55]),
                ("3000x3000", "Pad Footing 3000x3000x750", [3.00, 3.00, 0.75]),
            ],
        ),
        box_family(
            "struct-pile-cap",
            "Reinforced Concrete Pile Cap",
            FamilyCategory::Foundation,
            false,
            "ConcreteC40",
            [2.40, 2.40, 0.90],
            [
                ("2-pile", "2-Pile Cap 2400x1200x800", [2.40, 1.20, 0.80]),
                ("4-pile", "4-Pile Cap 2400x2400x1000", [2.40, 2.40, 1.00]),
            ],
        ),
        // 49-54. MEP & Fire (6)
        box_family(
            "mep-ahu-unit",
            "Modular Air Handling Unit (AHU)",
            FamilyCategory::Equipment,
            false,
            "InsulatedGalvanizedSteel",
            [3.20, 1.60, 1.80],
            [
                ("10000cfm", "AHU 10000 CFM", [3.20, 1.60, 1.80]),
                ("20000cfm", "AHU 20000 CFM", [4.40, 2.10, 2.20]),
            ],
        ),
        box_family(
            "mep-chiller",
            "Water-Cooled Centrifugal Chiller",
            FamilyCategory::Equipment,
            false,
            "PaintedCarbonSteel",
            [4.20, 1.90, 2.30],
            [
                ("300rt", "Chiller 300 RT", [3.80, 1.80, 2.10]),
                ("600rt", "Chiller 600 RT", [4.80, 2.10, 2.50]),
            ],
        ),
        box_family(
            "mep-booster-pump",
            "Duplex Domestic Water Booster Pump Set",
            FamilyCategory::Equipment,
            false,
            "StainlessSteel316",
            [1.40, 0.90, 1.35],
            [
                (
                    "duplex-15ls",
                    "Booster Pump Duplex 15 L/s",
                    [1.40, 0.90, 1.35],
                ),
                (
                    "triplex-30ls",
                    "Booster Pump Triplex 30 L/s",
                    [1.90, 1.10, 1.50],
                ),
            ],
        ),
        box_family(
            "elec-mdb-panel",
            "Main Distribution Board (MDB)",
            FamilyCategory::Equipment,
            false,
            "PowderCoatedSteel",
            [2.40, 0.80, 2.10],
            [
                ("1600a", "MDB Switchboard 1600A", [2.40, 0.80, 2.10]),
                ("3200a", "MDB Switchboard 3200A", [3.60, 1.00, 2.20]),
            ],
        ),
        box_family(
            "elec-transformer",
            "Cast-Resin Dry-Type Transformer",
            FamilyCategory::Equipment,
            false,
            "EpoxyCastCopperSteel",
            [1.90, 1.25, 2.05],
            [
                ("1000kva", "Dry Transformer 1000 kVA", [1.90, 1.25, 2.05]),
                ("2000kva", "Dry Transformer 2000 kVA", [2.30, 1.45, 2.30]),
            ],
        ),
        box_family(
            "fire-hose-reel",
            "Recessed Fire Hose Reel Cabinet",
            FamilyCategory::FireProtection,
            false,
            "RedEnamelSteel",
            [0.80, 0.30, 0.80],
            [
                ("30m-swing", "Fire Hose Reel 30m Swing", [0.80, 0.30, 0.80]),
                (
                    "30m-dual-ext",
                    "Fire Hose Reel + Extinguisher",
                    [0.85, 0.32, 1.60],
                ),
            ],
        ),
    ]
}

fn box_family(
    family_id: &str,
    name: &str,
    category: FamilyCategory,
    hosted: bool,
    material: &str,
    defaults: [f64; 3],
    types: [(&str, &str, [f64; 3]); 2],
) -> FamilyDefinition {
    let [w, d, h] = defaults;
    let type_map = BTreeMap::from(types.map(|(tid, tname, [tw, td, th])| {
        make_type(
            tid,
            tname,
            [
                ("width_m", FamilyParamValue::LengthM(tw)),
                ("depth_m", FamilyParamValue::LengthM(td)),
                ("height_m", FamilyParamValue::LengthM(th)),
            ],
        )
    }));
    FamilyDefinition {
        family_id: family_id.to_owned(),
        name: name.to_owned(),
        category,
        hosted,
        parameter_specs: vec![
            param_spec("width_m", true, FamilyParamValue::LengthM(w)),
            param_spec("depth_m", true, FamilyParamValue::LengthM(d)),
            param_spec("height_m", true, FamilyParamValue::LengthM(h)),
            param_spec(
                "material",
                true,
                FamilyParamValue::Material(material.to_owned()),
            ),
        ],
        types: type_map,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::{
        ElementGroup, FamilyCatalog, FamilyCategory, FamilyDefinition, FamilyParamKind,
        FamilyParamSpec, FamilyParamValue, FamilyType, PlaceInstanceSpec, starter_family_ids,
    };
    use crate::bim_context::{NodePhase, PhaseDefinition, PhaseId};
    use crate::command::{Command, CommandBus};
    use crate::error::PigError;
    use crate::graph::{NodeKind, NodePayload, PigNode};
    use crate::ids::{ActorId, ContentHash, ElementGuid, NodeId};

    fn insert_level(
        bus: &mut CommandBus,
        id: NodeId,
        name: &str,
        elevation_m: f64,
        actor: &ActorId,
        ts: u64,
    ) -> Result<(), PigError> {
        let node = PigNode {
            id,
            guid: ElementGuid::from_seed(format!("level:{name}:{}", id.0).as_bytes()),
            name: name.to_owned(),
            kind: NodeKind::Datum,
            inputs: Vec::new(),
            anchors: Vec::new(),
            payload: NodePayload::Level {
                elevation_m,
                name: name.to_owned(),
            },
            content_hash: ContentHash::ZERO,
        };
        let _ = bus.apply(actor.clone(), ts, Command::UpsertNode { node })?;
        Ok(())
    }

    #[test]
    fn starter_library_contains_12_valid_families() -> Result<(), PigError> {
        let catalog = FamilyCatalog::with_starter_library();
        assert!(catalog.families().len() >= 12);

        let expected_ids = [
            "wall-ext-rc",
            "wall-int-part",
            "door-single-flush",
            "door-double-glass",
            "window-casement",
            "curtain-wall-panel",
            "col-rc-rect",
            "col-rc-circ",
            "beam-rc-rect",
            "plumb-wc-basin",
            "elec-led-panel",
            "hvac-supply-diffuser",
        ];
        for id in expected_ids {
            let def = catalog
                .family(id)
                .ok_or_else(|| PigError::InvalidParameter(format!("missing starter '{id}'")))?;
            def.validate()?;
            assert!(!def.types.is_empty());
        }

        // Non-finite parameter values must be rejected.
        assert!(matches!(
            FamilyParamValue::LengthM(f64::NAN).validate(),
            Err(PigError::InvalidParameter(_))
        ));
        assert!(matches!(
            FamilyParamValue::AreaM2(f64::INFINITY).validate(),
            Err(PigError::InvalidParameter(_))
        ));
        Ok(())
    }

    #[test]
    fn register_custom_family_add_type_and_reject_unhosted_door() -> Result<(), PigError> {
        let mut catalog = FamilyCatalog::with_starter_library();
        let mut bus = CommandBus::new();
        let actor = ActorId::new("architect-1");

        // Custom family registration and type addition.
        let custom_def = FamilyDefinition {
            family_id: "furn-desk".to_owned(),
            name: "Office Desk".to_owned(),
            category: FamilyCategory::Furniture,
            hosted: false,
            parameter_specs: vec![
                FamilyParamSpec {
                    name: "width_m".to_owned(),
                    kind: FamilyParamKind::LengthM,
                    is_type_parameter: true,
                    default_value: FamilyParamValue::LengthM(1.60),
                    formula: None,
                },
                FamilyParamSpec {
                    name: "depth_m".to_owned(),
                    kind: FamilyParamKind::LengthM,
                    is_type_parameter: true,
                    default_value: FamilyParamValue::LengthM(0.80),
                    formula: None,
                },
                FamilyParamSpec {
                    name: "height_m".to_owned(),
                    kind: FamilyParamKind::LengthM,
                    is_type_parameter: true,
                    default_value: FamilyParamValue::LengthM(0.75),
                    formula: None,
                },
            ],
            types: BTreeMap::new(),
        };
        catalog.register_family(custom_def)?;
        catalog.add_type(
            "furn-desk",
            FamilyType {
                type_id: "1600x800".to_owned(),
                name: "Standard Desk".to_owned(),
                parameters: BTreeMap::from([(
                    "width_m".to_owned(),
                    FamilyParamValue::LengthM(1.6),
                )]),
            },
        )?;

        // Hosted door without host_node_id must fail.
        let err = catalog.place_instance(
            &mut bus,
            PlaceInstanceSpec {
                node_id: None,
                name: None,
                family_id: "door-single-flush".to_owned(),
                type_id: "900x2100".to_owned(),
                host_node_id: None,
                level_id: None,
                origin: [1.0, 0.0, 0.0],
                rotation_rad: 0.0,
                flipped: false,
                phase: None,
                instance_overrides: BTreeMap::new(),
                adaptive_points: Vec::new(),
            },
            actor,
            100,
        );
        assert!(matches!(err, Err(PigError::InvalidParameter(_))));
        Ok(())
    }

    #[test]
    fn hosted_doors_windows_and_columns_propagate_type_change_atomically() -> Result<(), PigError> {
        let mut catalog = FamilyCatalog::with_starter_library();
        let mut bus = CommandBus::new();
        let actor = ActorId::new("architect-1");

        let level1 = NodeId(1000);
        let level2 = NodeId(2000);
        insert_level(&mut bus, level1, "Level 01", 0.0, &actor, 10)?;
        insert_level(&mut bus, level2, "Level 02", 3.2, &actor, 20)?;

        // Place host walls on Level 1 and Level 2.
        let (_, wall1) = catalog.place_instance(
            &mut bus,
            PlaceInstanceSpec {
                node_id: None,
                name: Some("Wall-L1".to_owned()),
                family_id: "wall-ext-rc".to_owned(),
                type_id: "200mm".to_owned(),
                host_node_id: None,
                level_id: Some(level1),
                origin: [0.0, 0.0, 0.0],
                rotation_rad: 0.0,
                flipped: false,
                phase: None,
                instance_overrides: BTreeMap::from([(
                    "length_m".to_owned(),
                    FamilyParamValue::LengthM(8.0),
                )]),
                adaptive_points: Vec::new(),
            },
            actor.clone(),
            30,
        )?;
        let (_, wall2) = catalog.place_instance(
            &mut bus,
            PlaceInstanceSpec {
                node_id: None,
                name: Some("Wall-L2".to_owned()),
                family_id: "wall-ext-rc".to_owned(),
                type_id: "200mm".to_owned(),
                host_node_id: None,
                level_id: Some(level2),
                origin: [0.0, 0.0, 3.2],
                rotation_rad: 0.0,
                flipped: false,
                phase: None,
                instance_overrides: BTreeMap::from([(
                    "length_m".to_owned(),
                    FamilyParamValue::LengthM(6.0),
                )]),
                adaptive_points: Vec::new(),
            },
            actor.clone(),
            40,
        )?;

        // Place hosted doors and windows on both levels.
        let (_, door1) = catalog.place_instance(
            &mut bus,
            PlaceInstanceSpec {
                node_id: None,
                name: Some("Door-L1".to_owned()),
                family_id: "door-single-flush".to_owned(),
                type_id: "900x2100".to_owned(),
                host_node_id: Some(wall1.node_id),
                level_id: Some(level1),
                origin: [2.0, 0.0, 0.0],
                rotation_rad: 0.0,
                flipped: false,
                phase: None,
                instance_overrides: BTreeMap::from([(
                    "mark".to_owned(),
                    FamilyParamValue::Text("D-101".to_owned()),
                )]),
                adaptive_points: Vec::new(),
            },
            actor.clone(),
            50,
        )?;
        let (_, door2) = catalog.place_instance(
            &mut bus,
            PlaceInstanceSpec {
                node_id: None,
                name: Some("Door-L2".to_owned()),
                family_id: "door-single-flush".to_owned(),
                type_id: "900x2100".to_owned(),
                host_node_id: Some(wall2.node_id),
                level_id: Some(level2),
                origin: [2.0, 0.0, 3.2],
                rotation_rad: 0.0,
                flipped: true,
                phase: None,
                instance_overrides: BTreeMap::from([(
                    "mark".to_owned(),
                    FamilyParamValue::Text("D-201".to_owned()),
                )]),
                adaptive_points: Vec::new(),
            },
            actor.clone(),
            60,
        )?;
        let (_, win1) = catalog.place_instance(
            &mut bus,
            PlaceInstanceSpec {
                node_id: None,
                name: Some("Win-L1".to_owned()),
                family_id: "window-casement".to_owned(),
                type_id: "1200x1500".to_owned(),
                host_node_id: Some(wall1.node_id),
                level_id: Some(level1),
                origin: [5.0, 0.0, 0.9],
                rotation_rad: 0.0,
                flipped: false,
                phase: None,
                instance_overrides: BTreeMap::new(),
                adaptive_points: Vec::new(),
            },
            actor.clone(),
            70,
        )?;

        // Place circular columns on both levels.
        let (_, col1) = catalog.place_instance(
            &mut bus,
            PlaceInstanceSpec {
                node_id: None,
                name: Some("Col-L1".to_owned()),
                family_id: "col-rc-circ".to_owned(),
                type_id: "D500".to_owned(),
                host_node_id: None,
                level_id: Some(level1),
                origin: [0.0, 5.0, 0.0],
                rotation_rad: 0.0,
                flipped: false,
                phase: None,
                instance_overrides: BTreeMap::new(),
                adaptive_points: Vec::new(),
            },
            actor.clone(),
            80,
        )?;
        let (_, col2) = catalog.place_instance(
            &mut bus,
            PlaceInstanceSpec {
                node_id: None,
                name: Some("Col-L2".to_owned()),
                family_id: "col-rc-circ".to_owned(),
                type_id: "D500".to_owned(),
                host_node_id: None,
                level_id: Some(level2),
                origin: [0.0, 5.0, 3.2],
                rotation_rad: 0.0,
                flipped: false,
                phase: None,
                instance_overrides: BTreeMap::new(),
                adaptive_points: Vec::new(),
            },
            actor.clone(),
            90,
        )?;

        // Check initial backing node kinds and payloads.
        let win_node = bus
            .graph()
            .get(win1.node_id)
            .ok_or(PigError::NodeNotFound(win1.node_id))?;
        assert_eq!(win_node.kind, NodeKind::Opening);
        assert!(matches!(win_node.payload, NodePayload::CustomJson(_)));

        // Propagate door width from 0.90m to 1.05m across both levels in ONE transaction.
        let root_before_prop = bus.graph().root_hash();
        let history_before_prop = bus.history().len();
        let report = catalog.propagate_type_change(
            &mut bus,
            "door-single-flush",
            "900x2100",
            "width_m",
            FamilyParamValue::LengthM(1.05),
            actor.clone(),
            100,
        )?;
        assert_eq!(report.updated_nodes, vec![door1.node_id, door2.node_id]);
        assert_eq!(bus.history().len(), history_before_prop + 1);
        assert_eq!(report.revision, bus.graph().revision());

        // Per-instance mark overrides must survive propagation while width updates.
        let eff1 = catalog.resolve_effective_parameters(door1.node_id)?;
        assert_eq!(eff1.get("width_m"), Some(&FamilyParamValue::LengthM(1.05)));
        assert_eq!(
            eff1.get("mark"),
            Some(&FamilyParamValue::Text("D-101".to_owned()))
        );
        let eff2 = catalog.resolve_effective_parameters(door2.node_id)?;
        assert_eq!(eff2.get("width_m"), Some(&FamilyParamValue::LengthM(1.05)));
        assert_eq!(
            eff2.get("mark"),
            Some(&FamilyParamValue::Text("D-201".to_owned()))
        );

        // Single undo restores both doors bit-for-bit.
        let _ = bus.undo()?;
        assert_eq!(bus.graph().root_hash(), root_before_prop);
        let _ = bus.redo()?;

        // Propagate circular column diameter D500 -> 0.65m and verify CylinderSolid radius updates.
        let col_report = catalog.propagate_type_change(
            &mut bus,
            "col-rc-circ",
            "D500",
            "diameter_m",
            FamilyParamValue::LengthM(0.65),
            actor,
            110,
        )?;
        assert_eq!(col_report.updated_nodes, vec![col1.node_id, col2.node_id]);
        for cid in [col1.node_id, col2.node_id] {
            let node = bus.graph().get(cid).ok_or(PigError::NodeNotFound(cid))?;
            match node.payload {
                NodePayload::CylinderSolid { radius, .. } => {
                    assert!((radius - 0.325).abs() < 1e-12);
                }
                _ => {
                    return Err(PigError::InvalidParameter(
                        "expected CylinderSolid payload for circular column".to_owned(),
                    ));
                }
            }
        }
        Ok(())
    }

    #[test]
    fn element_group_instancing_and_copy_nodes_to_level() -> Result<(), PigError> {
        let mut catalog = FamilyCatalog::with_starter_library();
        let mut bus = CommandBus::new();
        let actor = ActorId::new("architect-2");

        let level1 = NodeId(5000);
        let level2 = NodeId(5001);
        insert_level(&mut bus, level1, "Level 01", 0.0, &actor, 10)?;
        insert_level(&mut bus, level2, "Level 02", 3.5, &actor, 20)?;

        // Build a restroom core group: partition wall + hosted door + WC/basin fixture.
        let (_, wall) = catalog.place_instance(
            &mut bus,
            PlaceInstanceSpec {
                node_id: None,
                name: Some("WC-Wall".to_owned()),
                family_id: "wall-int-part".to_owned(),
                type_id: "100mm".to_owned(),
                host_node_id: None,
                level_id: Some(level1),
                origin: [1.0, 2.0, 0.0],
                rotation_rad: 0.0,
                flipped: false,
                phase: None,
                instance_overrides: BTreeMap::new(),
                adaptive_points: Vec::new(),
            },
            actor.clone(),
            30,
        )?;
        let (_, door) = catalog.place_instance(
            &mut bus,
            PlaceInstanceSpec {
                node_id: None,
                name: Some("WC-Door".to_owned()),
                family_id: "door-single-flush".to_owned(),
                type_id: "900x2100".to_owned(),
                host_node_id: Some(wall.node_id),
                level_id: Some(level1),
                origin: [2.0, 2.0, 0.0],
                rotation_rad: 0.0,
                flipped: false,
                phase: None,
                instance_overrides: BTreeMap::new(),
                adaptive_points: Vec::new(),
            },
            actor.clone(),
            40,
        )?;
        let (_, wc) = catalog.place_instance(
            &mut bus,
            PlaceInstanceSpec {
                node_id: None,
                name: Some("WC-Fixture".to_owned()),
                family_id: "plumb-wc-basin".to_owned(),
                type_id: "standard".to_owned(),
                host_node_id: None,
                level_id: Some(level1),
                origin: [1.5, 2.8, 0.0],
                rotation_rad: 0.0,
                flipped: false,
                phase: None,
                instance_overrides: BTreeMap::new(),
                adaptive_points: Vec::new(),
            },
            actor.clone(),
            50,
        )?;

        catalog.create_group(ElementGroup {
            group_id: "wc-core".to_owned(),
            name: "Standard Restroom Core".to_owned(),
            origin: [1.0, 2.0, 0.0],
            member_node_ids: vec![wall.node_id, door.node_id, wc.node_id],
        })?;

        // Place group instance shifted by (+10.0, +4.0, 0.0).
        let (grp_rec, grp_inst) = catalog.place_group_instance(
            &mut bus,
            "wc-core",
            [11.0, 6.0, 0.0],
            actor.clone(),
            60,
        )?;
        assert_eq!(grp_inst.member_node_ids.len(), 3);
        assert_eq!(grp_rec.commands.len(), 3);

        let cloned_wall_id = grp_inst.member_node_ids[0];
        let cloned_door_id = grp_inst.member_node_ids[1];
        let cloned_wall_node = bus
            .graph()
            .get(cloned_wall_id)
            .ok_or(PigError::NodeNotFound(cloned_wall_id))?;
        match cloned_wall_node.payload {
            NodePayload::BoxSolid { origin, .. } => {
                assert!((origin[0] - 11.0).abs() < 1e-12);
                assert!((origin[1] - 6.0).abs() < 1e-12);
                assert!((origin[2] - 0.0).abs() < 1e-12);
            }
            _ => {
                return Err(PigError::InvalidParameter(
                    "expected BoxSolid payload for cloned wall".to_owned(),
                ));
            }
        }
        // Cloned door must be hosted on the cloned wall, not the prototype wall.
        let cloned_door_inst = catalog
            .instance(cloned_door_id)
            .ok_or(PigError::NodeNotFound(cloned_door_id))?;
        assert_eq!(cloned_door_inst.host_node_id, Some(cloned_wall_id));

        // Copy the Level 01 prototype elements to Level 02 (+3.5m Z shift).
        let (_, l2_ids) = catalog.copy_nodes_to_level(
            &mut bus,
            &[wall.node_id, door.node_id, wc.node_id],
            0.0,
            level2,
            3.5,
            actor.clone(),
            70,
        )?;
        assert_eq!(l2_ids.len(), 3);

        let l2_wall_id = l2_ids[0];
        let l2_door_id = l2_ids[1];
        let l2_wall_node = bus
            .graph()
            .get(l2_wall_id)
            .ok_or(PigError::NodeNotFound(l2_wall_id))?;
        let orig_wall_node = bus
            .graph()
            .get(wall.node_id)
            .ok_or(PigError::NodeNotFound(wall.node_id))?;
        assert_ne!(l2_wall_node.id, orig_wall_node.id);
        assert_ne!(l2_wall_node.guid, orig_wall_node.guid);
        match l2_wall_node.payload {
            NodePayload::BoxSolid { origin, .. } => {
                assert!((origin[0] - 1.0).abs() < 1e-12);
                assert!((origin[1] - 2.0).abs() < 1e-12);
                assert!((origin[2] - 3.5).abs() < 1e-12);
            }
            _ => {
                return Err(PigError::InvalidParameter(
                    "expected BoxSolid payload for Level 02 wall".to_owned(),
                ));
            }
        }
        let l2_door_inst = catalog
            .instance(l2_door_id)
            .ok_or(PigError::NodeNotFound(l2_door_id))?;
        assert_eq!(l2_door_inst.level_id, Some(level2));
        assert_eq!(l2_door_inst.host_node_id, Some(l2_wall_id));
        assert!((l2_door_inst.origin[2] - 3.5).abs() < 1e-12);

        // Type propagation now reaches original, group instance, AND Level 02 copy (3 doors total).
        let prop = catalog.propagate_type_change(
            &mut bus,
            "door-single-flush",
            "900x2100",
            "height_m",
            FamilyParamValue::LengthM(2.20),
            actor,
            80,
        )?;
        assert_eq!(prop.updated_nodes.len(), 3);
        assert!(prop.updated_nodes.contains(&door.node_id));
        assert!(prop.updated_nodes.contains(&cloned_door_id));
        assert!(prop.updated_nodes.contains(&l2_door_id));
        Ok(())
    }

    #[test]
    fn starter_library_contains_54_families_and_searches_cleanly() -> Result<(), PigError> {
        let mut catalog = FamilyCatalog::with_starter_library();
        assert_eq!(catalog.families().len(), 54);

        let all_defs: Vec<(String, String, bool)> = catalog
            .families()
            .values()
            .map(|def| {
                def.validate()?;
                assert!(
                    def.types.len() >= 2,
                    "family '{}' must have at least 2 types",
                    def.family_id
                );
                assert!(!def.category.as_str().is_empty());
                assert!(!def.category.display_label().is_empty());
                let first_type_id =
                    def.types.keys().next().cloned().ok_or_else(|| {
                        PigError::InvalidParameter("missing family type".to_owned())
                    })?;
                Ok((def.family_id.clone(), first_type_id, def.hosted))
            })
            .collect::<Result<Vec<_>, PigError>>()?;

        let mut bus = CommandBus::new();
        let actor = ActorId::new("catalog-test");
        let level_id = NodeId(9000);
        insert_level(&mut bus, level_id, "Level 01", 0.0, &actor, 1)?;

        let (_, host_wall) = catalog.place_instance(
            &mut bus,
            PlaceInstanceSpec {
                node_id: None,
                name: Some("Host-Wall".to_owned()),
                family_id: "wall-ext-rc".to_owned(),
                type_id: "200mm".to_owned(),
                host_node_id: None,
                level_id: Some(level_id),
                origin: [0.0, 0.0, 0.0],
                rotation_rad: 0.0,
                flipped: false,
                phase: None,
                instance_overrides: BTreeMap::new(),
                adaptive_points: Vec::new(),
            },
            actor.clone(),
            2,
        )?;

        let spotlight = [
            "roof-gable-pitched",
            "stair-straight-rc",
            "furn-plaza-bench",
            "site-broadleaf-tree",
            "struct-pad-footing",
        ];
        let mut placed_ids = Vec::with_capacity(all_defs.len());
        for (idx, (family_id, type_id, hosted)) in all_defs.iter().enumerate() {
            let (_, inst) = catalog.place_instance(
                &mut bus,
                PlaceInstanceSpec {
                    node_id: None,
                    name: None,
                    family_id: family_id.clone(),
                    type_id: type_id.clone(),
                    host_node_id: if *hosted {
                        Some(host_wall.node_id)
                    } else {
                        None
                    },
                    level_id: Some(level_id),
                    origin: [(idx as f64) * 3.0, 0.0, 0.0],
                    rotation_rad: 0.0,
                    flipped: false,
                    phase: None,
                    instance_overrides: BTreeMap::new(),
                    adaptive_points: Vec::new(),
                },
                actor.clone(),
                10 + (idx as u64),
            )?;
            assert!(bus.graph().get(inst.node_id).is_some());
            placed_ids.push(inst.family_id);
        }
        assert_eq!(placed_ids.len(), 54);
        for required in spotlight {
            assert!(
                placed_ids.iter().any(|id| id == required),
                "missing spotlight family '{required}'"
            );
        }

        // Empty search returns all 54 sorted deterministically by (category, name).
        let all_sorted = catalog.search("", None);
        assert_eq!(all_sorted.len(), 54);
        for pair in all_sorted.windows(2) {
            assert!(
                (pair[0].category, pair[0].name.as_str())
                    <= (pair[1].category, pair[1].name.as_str())
            );
        }

        // Case-insensitive match by name, family_id, category.as_str(), and type name.
        let benches = catalog.search("BENCH", Some(FamilyCategory::Furniture));
        assert_eq!(benches.len(), 2);
        assert!(benches.iter().any(|d| d.family_id == "furn-plaza-bench"));
        assert!(benches.iter().any(|d| d.family_id == "furn-timber-bench"));

        let site_all = catalog.search("site_landscape", None);
        assert_eq!(site_all.len(), 8);

        let by_type_name = catalog.search("2000 kVA", Some(FamilyCategory::Equipment));
        assert_eq!(by_type_name.len(), 1);
        assert_eq!(by_type_name[0].family_id, "elec-transformer");

        let by_id = catalog.search("fire-hose-reel", None);
        assert_eq!(by_id.len(), 1);
        assert_eq!(by_id[0].category, FamilyCategory::FireProtection);

        assert!(catalog.search("nonexistent-xyz-999", None).is_empty());
        Ok(())
    }

    #[test]
    fn clone_type_and_evaluate_type_formulas_update_parameters_and_reject_cycles()
    -> Result<(), PigError> {
        let mut catalog = FamilyCatalog::with_starter_library();
        let door_family = catalog
            .family("door-single-flush")
            .ok_or_else(|| PigError::InvalidParameter("missing starter door family".to_owned()))?;
        let source_type_id =
            door_family.types.keys().next().cloned().ok_or_else(|| {
                PigError::InvalidParameter("missing starter door type".to_owned())
            })?;

        let mut overrides = BTreeMap::new();
        overrides.insert("width_m".to_owned(), FamilyParamValue::LengthM(1.10));
        let cloned = catalog.clone_type(
            "door-single-flush",
            &source_type_id,
            "D-CUSTOM-1100",
            "Custom 1100mm Wide Door",
            overrides,
        )?;
        assert_eq!(cloned.type_id, "D-CUSTOM-1100");
        assert_eq!(
            cloned.parameters.get("width_m"),
            Some(&FamilyParamValue::LengthM(1.10))
        );

        // Duplicate target type_id must fail cleanly.
        assert!(
            catalog
                .clone_type(
                    "door-single-flush",
                    &source_type_id,
                    "D-CUSTOM-1100",
                    "Duplicate",
                    BTreeMap::new(),
                )
                .is_err()
        );

        let mut formulas = BTreeMap::new();
        formulas.insert(
            "height_m".to_owned(),
            "max(2.10, round(width_m * 20) / 10)".to_owned(),
        );
        formulas.insert("clear_area_m2".to_owned(), "width_m * height_m".to_owned());

        let evaluated =
            catalog.evaluate_type_formulas("door-single-flush", "D-CUSTOM-1100", &formulas)?;
        assert!((evaluated["height_m"] - 2.20).abs() < 1e-12);
        assert!((evaluated["clear_area_m2"] - (1.10 * 2.20)).abs() < 1e-12);

        let updated_type = catalog
            .family("door-single-flush")
            .and_then(|f| f.types.get("D-CUSTOM-1100"))
            .ok_or_else(|| PigError::InvalidParameter("missing cloned type".to_owned()))?;
        assert_eq!(
            updated_type.parameters.get("height_m"),
            Some(&FamilyParamValue::LengthM(2.20))
        );

        let mut cyclic = BTreeMap::new();
        cyclic.insert("width_m".to_owned(), "height_m * 0.5".to_owned());
        cyclic.insert("height_m".to_owned(), "width_m * 2.0".to_owned());
        assert!(
            catalog
                .evaluate_type_formulas("door-single-flush", "D-CUSTOM-1100", &cyclic)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn phased_demolition_frees_opening_slot_for_new_phase_without_overlap_error()
    -> Result<(), PigError> {
        let mut catalog = FamilyCatalog::with_starter_library();
        let mut bus = CommandBus::new();
        let actor = ActorId::new("phasing-architect");
        let wall_id = NodeId(7000);
        let wall_node = PigNode {
            id: wall_id,
            guid: ElementGuid::from_seed(b"phased-host-wall-7000"),
            name: "South-Wall".to_owned(),
            kind: NodeKind::SolidFeature,
            inputs: Vec::new(),
            anchors: Vec::new(),
            payload: NodePayload::CustomJson(serde_json::json!({
                "start": [0.0, 0.0],
                "end": [10.0, 0.0],
                "height_m": 3.2,
                "thickness_m": 0.2,
                "base_elevation_m": 0.0,
            })),
            content_hash: ContentHash::ZERO,
        };
        let _ = bus.apply(actor.clone(), 1, Command::UpsertNode { node: wall_node })?;

        let existing_phase = NodePhase {
            created: PhaseId::EXISTING,
            demolished: None,
        };
        let (_, old_door) = catalog.place_instance(
            &mut bus,
            PlaceInstanceSpec {
                name: Some("Existing-Door".to_owned()),
                family_id: "door-single-flush".to_owned(),
                type_id: "900x2100".to_owned(),
                host_node_id: Some(wall_id),
                origin: [3.0, 0.0, 0.0],
                phase: Some(existing_phase),
                ..PlaceInstanceSpec::default()
            },
            actor.clone(),
            2,
        )?;

        // Same-phase / non-demolished overlapping door at identical [s0, s1] must be rejected.
        let new_phase = NodePhase {
            created: PhaseId::NEW_CONSTRUCTION,
            demolished: None,
        };
        let conflict = catalog.place_instance(
            &mut bus,
            PlaceInstanceSpec {
                name: Some("Concurrent-Door".to_owned()),
                family_id: "door-single-flush".to_owned(),
                type_id: "900x2100".to_owned(),
                host_node_id: Some(wall_id),
                origin: [3.0, 0.0, 0.0],
                phase: Some(new_phase),
                ..PlaceInstanceSpec::default()
            },
            actor.clone(),
            3,
        );
        assert!(matches!(conflict, Err(PigError::InvalidParameter(_))));

        // Partial overlap in same phase is also rejected.
        let partial_overlap = catalog.place_instance(
            &mut bus,
            PlaceInstanceSpec {
                name: Some("Shifted-Conflict-Door".to_owned()),
                family_id: "door-single-flush".to_owned(),
                type_id: "900x2100".to_owned(),
                host_node_id: Some(wall_id),
                origin: [3.4, 0.0, 0.0],
                phase: Some(existing_phase),
                ..PlaceInstanceSpec::default()
            },
            actor.clone(),
            4,
        );
        assert!(matches!(
            partial_overlap,
            Err(PigError::InvalidParameter(_))
        ));

        // Demolish old_door in New Construction -> frees the [2.55, 3.45] slot for new_door!
        let _ = catalog.set_instance_phase(
            &mut bus,
            old_door.node_id,
            NodePhase {
                created: PhaseId::EXISTING,
                demolished: Some(PhaseId::NEW_CONSTRUCTION),
            },
            actor.clone(),
            5,
        )?;
        let (_, replacement_door) = catalog.place_instance(
            &mut bus,
            PlaceInstanceSpec {
                name: Some("New-Door".to_owned()),
                family_id: "door-single-flush".to_owned(),
                type_id: "900x2100".to_owned(),
                host_node_id: Some(wall_id),
                origin: [3.0, 0.0, 0.0],
                phase: Some(new_phase),
                ..PlaceInstanceSpec::default()
            },
            actor.clone(),
            6,
        )?;
        assert_ne!(replacement_door.node_id, old_door.node_id);

        // Also test direct placement with demolished phase using custom phase timeline.
        let mut graph = bus.graph().clone();
        graph.set_phases(vec![
            PhaseDefinition {
                id: PhaseId::EXISTING,
                name: "Existing".to_owned(),
                sequence: 0,
            },
            PhaseDefinition {
                id: PhaseId::NEW_CONSTRUCTION,
                name: "Phase 1".to_owned(),
                sequence: 1,
            },
            PhaseDefinition {
                id: PhaseId(2),
                name: "Phase 2".to_owned(),
                sequence: 2,
            },
        ]);
        let mut bus2 = CommandBus::with_graph(graph);
        let _ = catalog.place_instance(
            &mut bus2,
            PlaceInstanceSpec {
                name: Some("Phase1-Temp-Win".to_owned()),
                family_id: "window-casement".to_owned(),
                type_id: "1200x1500".to_owned(),
                host_node_id: Some(wall_id),
                origin: [7.0, 0.0, 0.9],
                phase: Some(NodePhase {
                    created: PhaseId::NEW_CONSTRUCTION,
                    demolished: Some(PhaseId(2)),
                }),
                ..PlaceInstanceSpec::default()
            },
            actor.clone(),
            7,
        )?;
        let (_, win_p2) = catalog.place_instance(
            &mut bus2,
            PlaceInstanceSpec {
                name: Some("Phase2-Win".to_owned()),
                family_id: "window-casement".to_owned(),
                type_id: "1200x1500".to_owned(),
                host_node_id: Some(wall_id),
                origin: [7.0, 0.0, 0.9],
                phase: Some(NodePhase {
                    created: PhaseId(2),
                    demolished: None,
                }),
                ..PlaceInstanceSpec::default()
            },
            actor,
            8,
        )?;
        assert!(bus2.graph().get(win_p2.node_id).is_some());
        Ok(())
    }

    #[test]
    fn purge_unused_types_removes_custom_types_while_protecting_starters_and_protected()
    -> Result<(), PigError> {
        let mut catalog = FamilyCatalog::with_starter_library();
        let starter_ids = starter_family_ids();
        assert_eq!(starter_ids.len(), 54);

        let custom_bench = FamilyDefinition {
            family_id: "custom-reception-desk".to_owned(),
            name: "Custom Reception Desk".to_owned(),
            category: FamilyCategory::Furniture,
            hosted: false,
            parameter_specs: vec![
                FamilyParamSpec {
                    name: "width_m".to_owned(),
                    kind: FamilyParamKind::LengthM,
                    is_type_parameter: true,
                    default_value: FamilyParamValue::LengthM(2.4),
                    formula: None,
                },
                FamilyParamSpec {
                    name: "depth_m".to_owned(),
                    kind: FamilyParamKind::LengthM,
                    is_type_parameter: true,
                    default_value: FamilyParamValue::LengthM(0.9),
                    formula: None,
                },
                FamilyParamSpec {
                    name: "height_m".to_owned(),
                    kind: FamilyParamKind::LengthM,
                    is_type_parameter: true,
                    default_value: FamilyParamValue::LengthM(1.1),
                    formula: None,
                },
            ],
            types: BTreeMap::from([
                (
                    "used-type".to_owned(),
                    FamilyType {
                        type_id: "used-type".to_owned(),
                        name: "Used Desk".to_owned(),
                        parameters: BTreeMap::new(),
                    },
                ),
                (
                    "protected-unused".to_owned(),
                    FamilyType {
                        type_id: "protected-unused".to_owned(),
                        name: "Protected Desk".to_owned(),
                        parameters: BTreeMap::new(),
                    },
                ),
                (
                    "dead-type".to_owned(),
                    FamilyType {
                        type_id: "dead-type".to_owned(),
                        name: "Unused Desk".to_owned(),
                        parameters: BTreeMap::new(),
                    },
                ),
            ]),
        };
        catalog.register_family(custom_bench)?;

        let orphan_custom = FamilyDefinition {
            family_id: "custom-orphan-sign".to_owned(),
            name: "Unused Custom Sign".to_owned(),
            category: FamilyCategory::GenericModel,
            hosted: false,
            parameter_specs: vec![FamilyParamSpec {
                name: "width_m".to_owned(),
                kind: FamilyParamKind::LengthM,
                is_type_parameter: true,
                default_value: FamilyParamValue::LengthM(0.6),
                formula: None,
            }],
            types: BTreeMap::from([(
                "v1".to_owned(),
                FamilyType {
                    type_id: "v1".to_owned(),
                    name: "Sign V1".to_owned(),
                    parameters: BTreeMap::new(),
                },
            )]),
        };
        catalog.register_family(orphan_custom)?;

        let mut bus = CommandBus::new();
        let actor = ActorId::new("template-maintainer");
        let _ = catalog.place_instance(
            &mut bus,
            PlaceInstanceSpec {
                family_id: "custom-reception-desk".to_owned(),
                type_id: "used-type".to_owned(),
                origin: [1.0, 1.0, 0.0],
                ..PlaceInstanceSpec::default()
            },
            actor,
            1,
        )?;

        let protected = BTreeSet::from([(
            "custom-reception-desk".to_owned(),
            "protected-unused".to_owned(),
        )]);
        let report = catalog.purge_unused_types(true, &protected);

        assert_eq!(
            report.removed_types,
            vec![
                ("custom-orphan-sign".to_owned(), "v1".to_owned(),),
                ("custom-reception-desk".to_owned(), "dead-type".to_owned(),),
            ]
        );
        assert_eq!(
            report.removed_families,
            vec!["custom-orphan-sign".to_owned()]
        );
        assert!(report.protected_count > 54 * 2);

        // All 54 starter families survived, custom used + protected types survived.
        for sid in &starter_ids {
            assert!(catalog.family(sid).is_some(), "starter family '{sid}' lost");
        }
        let custom_kept = catalog
            .family("custom-reception-desk")
            .ok_or_else(|| PigError::InvalidParameter("missing custom family".to_owned()))?;
        assert!(custom_kept.types.contains_key("used-type"));
        assert!(custom_kept.types.contains_key("protected-unused"));
        assert!(!custom_kept.types.contains_key("dead-type"));
        assert!(catalog.family("custom-orphan-sign").is_none());
        Ok(())
    }

    #[test]
    fn roundtrips_parametric_revolve_family_with_formulas_and_adaptive_points_through_aecrf()
    -> Result<(), PigError> {
        use std::f64::consts::TAU;

        use super::{AecrfPackage, CURRENT_AECRF_SCHEMA_VERSION};
        use crate::sketch_family::{ConstraintSketch2D, SketchConstraint, SketchFormOp};

        let mut sketch = ConstraintSketch2D::new("Fluted Pedestal", 2.0);
        let p0 = sketch.add_fixed_point(0.25, 0.0);
        let p1 = sketch.add_fixed_point(0.45, 0.0);
        let _p2 = sketch.add_fixed_point(0.40, 2.0);
        let _p3 = sketch.add_fixed_point(0.25, 2.0);
        sketch.add_constraint(SketchConstraint::Distance {
            p0,
            p1,
            distance_m: 0.20,
        });

        let definition = FamilyDefinition {
            family_id: "custom-revolved-pedestal".to_owned(),
            name: "Revolved Parametric Pedestal".to_owned(),
            category: FamilyCategory::Column,
            hosted: false,
            parameter_specs: vec![
                FamilyParamSpec {
                    name: "diameter_m".to_owned(),
                    kind: FamilyParamKind::LengthM,
                    is_type_parameter: true,
                    default_value: FamilyParamValue::LengthM(0.90),
                    formula: None,
                },
                FamilyParamSpec {
                    name: "height_m".to_owned(),
                    kind: FamilyParamKind::LengthM,
                    is_type_parameter: false,
                    default_value: FamilyParamValue::LengthM(2.0),
                    formula: Some("diameter_m * 2.5".to_owned()),
                },
            ],
            types: BTreeMap::from([(
                "std-900".to_owned(),
                FamilyType {
                    type_id: "std-900".to_owned(),
                    name: "900mm Pedestal".to_owned(),
                    parameters: BTreeMap::from([(
                        "diameter_m".to_owned(),
                        FamilyParamValue::LengthM(0.90),
                    )]),
                },
            )]),
        };

        let form_op = SketchFormOp::Revolve {
            axis_origin: [0.0, 0.0, 0.0],
            axis_dir: [0.0, 0.0, 1.0],
            angle_rad: TAU,
        };

        let pkg = AecrfPackage {
            schema_version: CURRENT_AECRF_SCHEMA_VERSION,
            definition,
            sketch: Some(sketch),
            form_op: Some(form_op),
            adaptive_point_labels: vec![
                "Base_Anchor".to_owned(),
                "Top_Cap_Anchor".to_owned(),
                "Reference_Direction".to_owned(),
            ],
        };

        // Round-trip through in-memory bytes.
        let bytes = pkg.to_aecrf_bytes()?;
        let decoded_mem = AecrfPackage::from_aecrf_bytes(&bytes)?;
        assert_eq!(decoded_mem, pkg);

        // Round-trip through disk.
        let tmp_path = std::env::temp_dir().join("aecr_pig_revolve_family_roundtrip_test.aecrf");
        pkg.save_aecrf(&tmp_path)?;
        let decoded_disk = AecrfPackage::load_aecrf(&tmp_path)?;
        let _ = std::fs::remove_file(&tmp_path);
        assert_eq!(decoded_disk, pkg);

        // Verify adaptive points survive placement and solved revolve form builds valid manifold B-Rep.
        let mut catalog = FamilyCatalog::new();
        catalog.register_family(decoded_disk.definition.clone())?;
        let mut bus = CommandBus::new();
        let adaptive_pts = vec![[1.0, 2.0, 0.0], [1.0, 2.0, 2.25], [2.0, 2.0, 0.0]];
        let (_, inst) = catalog.place_instance(
            &mut bus,
            PlaceInstanceSpec {
                family_id: "custom-revolved-pedestal".to_owned(),
                type_id: "std-900".to_owned(),
                origin: [1.0, 2.0, 0.0],
                adaptive_points: adaptive_pts.clone(),
                ..PlaceInstanceSpec::default()
            },
            ActorId::new("family-author"),
            1,
        )?;
        assert_eq!(inst.adaptive_points, adaptive_pts);

        if let (Some(sk), Some(op)) = (&decoded_disk.sketch, &decoded_disk.form_op) {
            let solved = sk.solve()?;
            let built = solved.build_form_brep(op)?;
            assert!(built.is_euler_manifold);
            assert!(built.volume_m3 > 0.0);
        } else {
            return Err(PigError::InvalidParameter(
                "decoded .aecrf package missing sketch or form_op".to_owned(),
            ));
        }
        Ok(())
    }
}
