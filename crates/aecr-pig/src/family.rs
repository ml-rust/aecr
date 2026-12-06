//! Typed parametric family catalog, type-driven propagation, reusable element groups, and multi-storey copy.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::command::{Command, CommandBus, CommandRecord};
use crate::datum::DatumAnchor;
use crate::error::PigError;
use crate::graph::{NodeKind, NodePayload, PigNode};
use crate::ids::{ActorId, ContentHash, ElementGuid, NodeId, RevisionId};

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
    /// Vertical circulation stair assembly.
    Stair,
    /// Glazed curtain wall panel or mullion system.
    CurtainWall,
    /// Movable or built-in furniture element.
    Furniture,
    /// Sanitary or plumbing fixture.
    PlumbingFixture,
    /// Electrical luminaire or lighting fixture.
    LightingFixture,
    /// HVAC supply, return, or exhaust air terminal.
    HvacTerminal,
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
            Self::Stair => "stair",
            Self::CurtainWall => "curtain_wall",
            Self::Furniture => "furniture",
            Self::PlumbingFixture => "plumbing_fixture",
            Self::LightingFixture => "lighting_fixture",
            Self::HvacTerminal => "hvac_terminal",
            Self::GenericModel => "generic_model",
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
            | Self::Stair
            | Self::CurtainWall
            | Self::Furniture
            | Self::PlumbingFixture
            | Self::LightingFixture
            | Self::HvacTerminal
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
    /// Per-instance parameter overrides taking precedence over type values.
    pub instance_overrides: BTreeMap<String, FamilyParamValue>,
}

/// Input specification for placing a new [`FamilyInstance`] via [`FamilyCatalog::place_instance`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    /// Optional per-instance parameter overrides.
    pub instance_overrides: BTreeMap<String, FamilyParamValue>,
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

    /// Creates a [`FamilyCatalog`] pre-populated with 12 production starter families.
    pub fn with_starter_library() -> Self {
        let mut catalog = Self::new();
        for def in starter_library_definitions() {
            catalog.families.insert(def.family_id.clone(), def);
        }
        catalog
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
            instance_overrides: instance_spec.instance_overrides,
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

        let record = bus.apply(actor, ts, Command::UpsertNode { node })?;
        self.advance_next_node_id(node_id);
        self.instances.insert(node_id, instance.clone());
        Ok((record, instance))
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

    fn advance_next_node_id(&mut self, used: NodeId) {
        let next = used.0.saturating_add(1);
        if next > self.next_node_id {
            self.next_node_id = next;
        }
    }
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
        | FamilyCategory::Stair
        | FamilyCategory::Furniture
        | FamilyCategory::PlumbingFixture
        | FamilyCategory::LightingFixture
        | FamilyCategory::HvacTerminal
        | FamilyCategory::GenericModel => {
            let dx = get_length_or(effective, "width_m", 1.0);
            let dy = get_length(effective, "depth_m")
                .or_else(|| get_length(effective, "thickness_m"))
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
            types: BTreeMap::from([make_type(
                "1800x2100",
                "Double Glass 1800x2100",
                [
                    ("width_m", FamilyParamValue::LengthM(1.80)),
                    ("height_m", FamilyParamValue::LengthM(2.10)),
                ],
            )]),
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
            types: BTreeMap::from([make_type(
                "1500x3200",
                "Curtain Panel 1500x3200",
                [
                    ("width_m", FamilyParamValue::LengthM(1.50)),
                    ("height_m", FamilyParamValue::LengthM(3.20)),
                ],
            )]),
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
            types: BTreeMap::from([make_type(
                "standard",
                "Standard WC & Basin",
                [
                    ("width_m", FamilyParamValue::LengthM(0.90)),
                    ("depth_m", FamilyParamValue::LengthM(0.70)),
                    ("height_m", FamilyParamValue::LengthM(0.85)),
                ],
            )]),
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
            types: BTreeMap::from([make_type(
                "600x600",
                "LED Panel 600x600 36W",
                [
                    ("width_m", FamilyParamValue::LengthM(0.60)),
                    ("depth_m", FamilyParamValue::LengthM(0.60)),
                    ("wattage", FamilyParamValue::Count(36)),
                ],
            )]),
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
            types: BTreeMap::from([make_type(
                "600x600",
                "4-Way Diffuser 600x600",
                [
                    ("width_m", FamilyParamValue::LengthM(0.60)),
                    ("depth_m", FamilyParamValue::LengthM(0.60)),
                    ("airflow_ls", FamilyParamValue::Count(120)),
                ],
            )]),
        },
    ]
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{
        ElementGroup, FamilyCatalog, FamilyCategory, FamilyDefinition, FamilyParamKind,
        FamilyParamSpec, FamilyParamValue, FamilyType, PlaceInstanceSpec,
    };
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
        assert_eq!(catalog.families().len(), 12);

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
                instance_overrides: BTreeMap::new(),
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
                instance_overrides: BTreeMap::from([(
                    "length_m".to_owned(),
                    FamilyParamValue::LengthM(8.0),
                )]),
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
                instance_overrides: BTreeMap::from([(
                    "length_m".to_owned(),
                    FamilyParamValue::LengthM(6.0),
                )]),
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
                instance_overrides: BTreeMap::from([(
                    "mark".to_owned(),
                    FamilyParamValue::Text("D-101".to_owned()),
                )]),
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
                instance_overrides: BTreeMap::from([(
                    "mark".to_owned(),
                    FamilyParamValue::Text("D-201".to_owned()),
                )]),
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
                instance_overrides: BTreeMap::new(),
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
                instance_overrides: BTreeMap::new(),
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
                instance_overrides: BTreeMap::new(),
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
                instance_overrides: BTreeMap::new(),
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
                instance_overrides: BTreeMap::new(),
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
                instance_overrides: BTreeMap::new(),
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
}
