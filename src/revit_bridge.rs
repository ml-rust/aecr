//! Legal, open-source Revit API JSON exchange contract (`*.aecr-bridge.json`, `schema_version = 1`).
//!
//! Converts versioned SI-meter JSON packets produced by the `bridges/aecr-revit-bridge` C# Revit
//! add-in into atomic [`CommandBus`] transactions on a [`aecr_pig::PigGraph`], and exports any
//! [`PigSnapshot`] back into a deterministic [`RevitExchangePacket`].

use std::collections::{BTreeMap, HashMap};

use aecr_pig::{
    ActorId, Command, CommandBus, CommandRecord, ContentHash, ElementGuid, NodeId, NodeKind,
    NodePayload, PigError, PigNode, PigSnapshot, SharedCoordinates,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Supported `schema_version` for `*.aecr-bridge.json` exchange packets.
pub const REVIT_BRIDGE_SCHEMA_VERSION: u32 = 1;

/// Reserved PIG parameter node name storing Revit bridge project header, warnings, and metadata.
const BRIDGE_META_NODE_NAME: &str = "__aecr_revit_bridge_meta__";

/// Fixed seed used to derive the deterministic [`ElementGuid`] for the bridge metadata node.
const BRIDGE_META_GUID_SEED: &[u8] = b"aecr:revit-bridge:meta:v1";

/// Errors returned by Revit bridge JSON parsing, validation, import, and export.
#[derive(Debug, Error)]
pub enum AecrError {
    /// Underlying Parametric Intent Graph or Command Bus error.
    #[error("PIG error: {0}")]
    Pig(#[from] PigError),

    /// SIMD JSON (`sonic_rs`) serialization or deserialization error.
    #[error("JSON error: {0}")]
    SonicJson(#[from] sonic_rs::Error),

    /// Structured metadata value conversion error.
    #[error("metadata JSON error: {0}")]
    SerdeJson(#[from] serde_json::Error),

    /// Packet `schema_version` does not match [`REVIT_BRIDGE_SCHEMA_VERSION`].
    #[error("unsupported Revit bridge schema_version {found} (expected {expected})")]
    UnsupportedSchemaVersion {
        /// Version found in the input packet.
        found: u32,
        /// Version supported by this build of `aecr`.
        expected: u32,
    },

    /// Packet failed domain or numerical validation.
    #[error("invalid Revit bridge packet: {0}")]
    InvalidPacket(String),
}

/// Project identification and unit header matching `ProjectInfoDto` in `AecrExchangePacket.cs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectInfo {
    /// Human-readable project name.
    pub name: String,
    /// Project number or code.
    pub number: String,
    /// Length unit identifier (must be `"m"` for SI meters).
    #[serde(default = "default_units")]
    pub units: String,
}

impl Default for ProjectInfo {
    fn default() -> Self {
        Self {
            name: String::new(),
            number: String::new(),
            units: default_units(),
        }
    }
}

fn default_units() -> String {
    "m".to_owned()
}

/// Shared coordinate system DTO matching `SharedCoordinatesDto` in `AecrExchangePacket.cs`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct SharedCoordinatesDto {
    /// Survey Point `[east, north, elev]` in shared survey meters.
    pub survey_origin_m: [f64; 3],
    /// Project Base Point `[east, north, elev]` in internal project meters.
    pub project_base_origin_m: [f64; 3],
    /// Rotation from Project North (`+Y`) to True North in radians (CCW in XY).
    pub true_north_rad: f64,
    /// Optional EPSG Coordinate Reference System code.
    pub epsg_code: Option<u32>,
}

impl From<SharedCoordinatesDto> for SharedCoordinates {
    fn from(dto: SharedCoordinatesDto) -> Self {
        Self {
            crs_epsg: dto.epsg_code,
            project_base_point_m: dto.project_base_origin_m,
            survey_point_m: dto.survey_origin_m,
            true_north_rad: dto.true_north_rad,
        }
    }
}

impl From<SharedCoordinates> for SharedCoordinatesDto {
    fn from(coords: SharedCoordinates) -> Self {
        Self {
            survey_origin_m: coords.survey_point_m,
            project_base_origin_m: coords.project_base_point_m,
            true_north_rad: coords.true_north_rad,
            epsg_code: coords.crs_epsg,
        }
    }
}

/// Horizontal storey datum level DTO matching `LevelDto` in `AecrExchangePacket.cs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LevelDto {
    /// Stable Revit `Element.UniqueId` (or IFC GlobalId for native `aecr` levels).
    pub unique_id: String,
    /// Storey name (for example, `"Level 01"`).
    pub name: String,
    /// Elevation above project datum in SI meters.
    pub elevation_m: f64,
}

/// 2D structural grid axis DTO matching `GridDto` in `AecrExchangePacket.cs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GridDto {
    /// Stable Revit `Element.UniqueId` (or IFC GlobalId for native `aecr` grids).
    pub unique_id: String,
    /// Grid bubble label (for example, `"A"` or `"1"`).
    pub label: String,
    /// Start point `[x, y]` in plan meters.
    pub start_xy: [f64; 2],
    /// End point `[x, y]` in plan meters.
    pub end_xy: [f64; 2],
}

/// Exported wall or family instance DTO matching `ElementDto` in `AecrExchangePacket.cs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ElementDto {
    /// Stable Revit `Element.UniqueId` (or IFC GlobalId for native `aecr` elements).
    pub unique_id: String,
    /// Revit category name (for example, `"Walls"`, `"Structural Columns"`, `"Doors"`).
    pub category: String,
    /// Revit family name.
    pub family_name: String,
    /// Revit type name.
    pub type_name: String,
    /// Optional `UniqueId` of the associated [`LevelDto`].
    pub level_unique_id: Option<String>,
    /// Axis-aligned bounding origin `[x, y, z]` in SI meters.
    pub origin_m: [f64; 3],
    /// Positive bounding extents `[dx, dy, dz]` in SI meters.
    pub size_m: [f64; 3],
    /// Plan rotation angle in radians.
    pub rotation_rad: f64,
    /// Sorted map of exported instance parameter names to stringified values.
    #[serde(default)]
    pub parameters: BTreeMap<String, String>,
}

/// Explicit warning for any authoring intent that cannot map losslessly across the bridge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnmappedIntentWarning {
    /// Source element `UniqueId` or IFC GlobalId.
    pub unique_id: String,
    /// Source element category or node kind.
    pub category: String,
    /// Human-readable reason explaining why lossless mapping was not possible.
    pub reason: String,
}

/// Versioned JSON exchange packet matching `AecrExchangePacket` in `bridges/aecr-revit-bridge`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RevitExchangePacket {
    /// Packet schema version (must equal [`REVIT_BRIDGE_SCHEMA_VERSION`]).
    pub schema_version: u32,
    /// Project header metadata.
    #[serde(default)]
    pub project: ProjectInfo,
    /// Shared project-to-survey coordinate system.
    #[serde(default)]
    pub shared_coordinates: SharedCoordinatesDto,
    /// Storey datum levels.
    #[serde(default)]
    pub levels: Vec<LevelDto>,
    /// Linear 2D structural grids.
    #[serde(default)]
    pub grids: Vec<GridDto>,
    /// Walls and supported family instances.
    #[serde(default)]
    pub elements: Vec<ElementDto>,
    /// Explicit non-lossless intent warnings preserved end-to-end without silent drops.
    #[serde(default)]
    pub unmapped_warnings: Vec<UnmappedIntentWarning>,
}

impl RevitExchangePacket {
    /// Deserializes a [`RevitExchangePacket`] from JSON using `sonic_rs`.
    pub fn from_json(json: &str) -> Result<Self, AecrError> {
        let packet: Self = sonic_rs::from_str(json)?;
        packet.validate()?;
        Ok(packet)
    }

    /// Serializes this [`RevitExchangePacket`] to pretty-printed JSON using `sonic_rs`.
    pub fn to_json_pretty(&self) -> Result<String, AecrError> {
        self.validate()?;
        Ok(sonic_rs::to_string_pretty(self)?)
    }

    /// Validates schema version, units, coordinates, and finite element geometry.
    pub fn validate(&self) -> Result<(), AecrError> {
        if self.schema_version != REVIT_BRIDGE_SCHEMA_VERSION {
            return Err(AecrError::UnsupportedSchemaVersion {
                found: self.schema_version,
                expected: REVIT_BRIDGE_SCHEMA_VERSION,
            });
        }
        if !self.project.units.is_empty() && self.project.units != "m" {
            return Err(AecrError::InvalidPacket(format!(
                "unsupported project.units {:?} (expected \"m\")",
                self.project.units
            )));
        }
        let coords: SharedCoordinates = self.shared_coordinates.into();
        coords.validate()?;

        for level in &self.levels {
            if level.unique_id.trim().is_empty() {
                return Err(AecrError::InvalidPacket(
                    "level.unique_id must not be empty".to_owned(),
                ));
            }
            if !level.elevation_m.is_finite() {
                return Err(AecrError::InvalidPacket(format!(
                    "level {:?} has non-finite elevation_m",
                    level.unique_id
                )));
            }
        }

        for grid in &self.grids {
            if grid.unique_id.trim().is_empty() {
                return Err(AecrError::InvalidPacket(
                    "grid.unique_id must not be empty".to_owned(),
                ));
            }
            if !grid.start_xy.iter().all(|v| v.is_finite())
                || !grid.end_xy.iter().all(|v| v.is_finite())
            {
                return Err(AecrError::InvalidPacket(format!(
                    "grid {:?} has non-finite endpoint coordinates",
                    grid.unique_id
                )));
            }
        }

        for elem in &self.elements {
            if elem.unique_id.trim().is_empty() {
                return Err(AecrError::InvalidPacket(
                    "element.unique_id must not be empty".to_owned(),
                ));
            }
            if !elem.origin_m.iter().all(|v| v.is_finite()) {
                return Err(AecrError::InvalidPacket(format!(
                    "element {:?} has non-finite origin_m",
                    elem.unique_id
                )));
            }
            if !elem.size_m.iter().all(|v| v.is_finite() && *v > 0.0) {
                return Err(AecrError::InvalidPacket(format!(
                    "element {:?} size_m components must be finite and positive",
                    elem.unique_id
                )));
            }
            if !elem.rotation_rad.is_finite() {
                return Err(AecrError::InvalidPacket(format!(
                    "element {:?} has non-finite rotation_rad",
                    elem.unique_id
                )));
            }
        }

        Ok(())
    }
}

/// Summary returned by [`import_revit_packet`] after committing the atomic transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevitImportReport {
    /// Committed [`CommandBus`] transaction record.
    pub command_record_seq: u64,
    /// Number of levels imported or updated.
    pub levels_imported: usize,
    /// Number of linear grids imported or updated.
    pub grids_imported: usize,
    /// Number of elements imported or updated.
    pub elements_imported: usize,
    /// Map from Revit `UniqueId` to assigned [`NodeId`].
    pub unique_id_to_node: BTreeMap<String, NodeId>,
    /// Map from Revit `UniqueId` to deterministic [`ElementGuid`].
    pub unique_id_to_guid: BTreeMap<String, ElementGuid>,
    /// All incoming and import-discovered unmapped intent warnings.
    pub unmapped_warnings: Vec<UnmappedIntentWarning>,
}

/// Internal companion metadata stored in the `__aecr_revit_bridge_meta__` PIG parameter node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct StoredBridgeMeta {
    schema_version: u32,
    project: ProjectInfo,
    level_unique_ids: BTreeMap<String, String>,
    grid_unique_ids: BTreeMap<String, String>,
    element_meta: BTreeMap<String, StoredElementMeta>,
    unmapped_warnings: Vec<UnmappedIntentWarning>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct StoredElementMeta {
    unique_id: String,
    category: String,
    family_name: String,
    type_name: String,
    level_unique_id: Option<String>,
    rotation_rad: f64,
    parameters: BTreeMap<String, String>,
}

/// Deterministically derives a valid 22-character IFC [`ElementGuid`] from a Revit `UniqueId`.
pub fn revit_unique_id_to_guid(unique_id: &str) -> ElementGuid {
    let mut seed = Vec::with_capacity(6 + unique_id.len());
    seed.extend_from_slice(b"revit:");
    seed.extend_from_slice(unique_id.as_bytes());
    ElementGuid::from_seed(&seed)
}

/// Imports a validated [`RevitExchangePacket`] into `bus` in a single atomic transaction.
///
/// Preserves [`SharedCoordinates`], `Level` datums, `GridAxis` datums, `BoxSolid` elements with
/// deterministic [`ElementGuid`]s derived from Revit `UniqueId`s, and surfaces all
/// [`UnmappedIntentWarning`] entries without silent drops. Because all mutations commit in one
/// [`CommandBus::apply_batch`] call, [`CommandBus::undo`] reverts the entire import atomically.
pub fn import_revit_packet(
    packet: &RevitExchangePacket,
    bus: &mut CommandBus,
    actor: ActorId,
    timestamp_utc_ns: u64,
) -> Result<RevitImportReport, AecrError> {
    packet.validate()?;

    let existing_nodes = bus.graph().nodes();
    let mut guid_to_existing_id: HashMap<String, NodeId> =
        HashMap::with_capacity(existing_nodes.len());
    let mut next_node_id: u64 = 1;
    for (&id, node) in existing_nodes {
        guid_to_existing_id.insert(node.guid.as_str().to_owned(), id);
        next_node_id = next_node_id.max(id.get().saturating_add(1));
    }

    let mut commands: Vec<Command> =
        Vec::with_capacity(packet.levels.len() + packet.grids.len() + packet.elements.len() + 2);
    let shared_coords: SharedCoordinates = packet.shared_coordinates.into();
    commands.push(Command::SetSharedCoordinates {
        coords: shared_coords,
    });

    let mut unique_id_to_node: BTreeMap<String, NodeId> = BTreeMap::new();
    let mut unique_id_to_guid: BTreeMap<String, ElementGuid> = BTreeMap::new();
    let mut level_uid_to_node: HashMap<String, NodeId> =
        HashMap::with_capacity(packet.levels.len());
    let mut level_unique_ids: BTreeMap<String, String> = BTreeMap::new();
    let mut grid_unique_ids: BTreeMap<String, String> = BTreeMap::new();
    let mut element_meta: BTreeMap<String, StoredElementMeta> = BTreeMap::new();
    let mut warnings: Vec<UnmappedIntentWarning> = packet.unmapped_warnings.clone();

    for level in &packet.levels {
        let guid = revit_unique_id_to_guid(&level.unique_id);
        let node_id = alloc_or_reuse(&mut guid_to_existing_id, &mut next_node_id, &guid);
        level_uid_to_node.insert(level.unique_id.clone(), node_id);
        unique_id_to_node.insert(level.unique_id.clone(), node_id);
        unique_id_to_guid.insert(level.unique_id.clone(), guid.clone());
        level_unique_ids.insert(guid.as_str().to_owned(), level.unique_id.clone());

        commands.push(Command::UpsertNode {
            node: PigNode {
                id: node_id,
                guid,
                name: level.name.clone(),
                kind: NodeKind::Datum,
                inputs: Vec::new(),
                anchors: Vec::new(),
                payload: NodePayload::Level {
                    elevation_m: level.elevation_m,
                    name: level.name.clone(),
                },
                content_hash: ContentHash::ZERO,
            },
        });
    }

    for grid in &packet.grids {
        let guid = revit_unique_id_to_guid(&grid.unique_id);
        let node_id = alloc_or_reuse(&mut guid_to_existing_id, &mut next_node_id, &guid);
        unique_id_to_node.insert(grid.unique_id.clone(), node_id);
        unique_id_to_guid.insert(grid.unique_id.clone(), guid.clone());
        grid_unique_ids.insert(guid.as_str().to_owned(), grid.unique_id.clone());

        commands.push(Command::UpsertNode {
            node: PigNode {
                id: node_id,
                guid,
                name: grid.label.clone(),
                kind: NodeKind::Datum,
                inputs: Vec::new(),
                anchors: Vec::new(),
                payload: NodePayload::GridAxis {
                    start: grid.start_xy,
                    end: grid.end_xy,
                    label: grid.label.clone(),
                },
                content_hash: ContentHash::ZERO,
            },
        });
    }

    for elem in &packet.elements {
        let guid = revit_unique_id_to_guid(&elem.unique_id);
        let node_id = alloc_or_reuse(&mut guid_to_existing_id, &mut next_node_id, &guid);
        unique_id_to_node.insert(elem.unique_id.clone(), node_id);
        unique_id_to_guid.insert(elem.unique_id.clone(), guid.clone());

        let mut inputs = Vec::new();
        if let Some(level_uid) = &elem.level_unique_id {
            if let Some(&lvl_node) = level_uid_to_node.get(level_uid) {
                inputs.push(lvl_node);
            } else {
                let fallback_guid = revit_unique_id_to_guid(level_uid);
                if let Some(&existing_lvl) = guid_to_existing_id.get(fallback_guid.as_str()) {
                    inputs.push(existing_lvl);
                } else {
                    warnings.push(UnmappedIntentWarning {
                        unique_id: elem.unique_id.clone(),
                        category: elem.category.clone(),
                        reason: format!(
                            "referenced level_unique_id {level_uid:?} not found in packet or graph"
                        ),
                    });
                }
            }
        }

        let node_kind = classify_element_node_kind(&elem.category);
        let display_name = if elem.type_name.is_empty() {
            elem.category.clone()
        } else {
            format!("{} : {}", elem.family_name, elem.type_name)
        };

        element_meta.insert(
            guid.as_str().to_owned(),
            StoredElementMeta {
                unique_id: elem.unique_id.clone(),
                category: elem.category.clone(),
                family_name: elem.family_name.clone(),
                type_name: elem.type_name.clone(),
                level_unique_id: elem.level_unique_id.clone(),
                rotation_rad: elem.rotation_rad,
                parameters: elem.parameters.clone(),
            },
        );

        commands.push(Command::UpsertNode {
            node: PigNode {
                id: node_id,
                guid,
                name: display_name,
                kind: node_kind,
                inputs,
                anchors: Vec::new(),
                payload: NodePayload::BoxSolid {
                    origin: elem.origin_m,
                    size: elem.size_m,
                },
                content_hash: ContentHash::ZERO,
            },
        });
    }

    let meta_guid = ElementGuid::from_seed(BRIDGE_META_GUID_SEED);
    let meta_node_id = alloc_or_reuse(&mut guid_to_existing_id, &mut next_node_id, &meta_guid);
    let stored_meta = StoredBridgeMeta {
        schema_version: REVIT_BRIDGE_SCHEMA_VERSION,
        project: packet.project.clone(),
        level_unique_ids,
        grid_unique_ids,
        element_meta,
        unmapped_warnings: warnings.clone(),
    };
    let meta_value = serde_json::to_value(&stored_meta)?;
    commands.push(Command::UpsertNode {
        node: PigNode {
            id: meta_node_id,
            guid: meta_guid,
            name: BRIDGE_META_NODE_NAME.to_owned(),
            kind: NodeKind::Parameter,
            inputs: Vec::new(),
            anchors: Vec::new(),
            payload: NodePayload::CustomJson(meta_value),
            content_hash: ContentHash::ZERO,
        },
    });

    let record: CommandRecord = bus.apply_batch(actor, timestamp_utc_ns, commands)?;

    Ok(RevitImportReport {
        command_record_seq: record.seq,
        levels_imported: packet.levels.len(),
        grids_imported: packet.grids.len(),
        elements_imported: packet.elements.len(),
        unique_id_to_node,
        unique_id_to_guid,
        unmapped_warnings: warnings,
    })
}

/// Exports a [`PigSnapshot`] into a versioned [`RevitExchangePacket`].
///
/// Reads live geometry (`BoxSolid`, `Level`, `GridAxis`) and [`SharedCoordinates`] directly from
/// the snapshot, reattaches preserved Revit metadata when present, and emits an explicit
/// [`UnmappedIntentWarning`] for any node payload that cannot map losslessly.
pub fn export_revit_packet(snapshot: &PigSnapshot) -> Result<RevitExchangePacket, AecrError> {
    let stored_meta = extract_stored_bridge_meta(snapshot)?;

    let project = stored_meta
        .as_ref()
        .map_or_else(ProjectInfo::default, |m| m.project.clone());
    let mut unmapped_warnings = stored_meta
        .as_ref()
        .map_or_else(Vec::new, |m| m.unmapped_warnings.clone());

    let mut level_node_to_uid: HashMap<NodeId, String> = HashMap::new();
    let mut levels: Vec<LevelDto> = Vec::new();
    let mut grids: Vec<GridDto> = Vec::new();
    let mut elements: Vec<ElementDto> = Vec::new();

    for (&node_id, node) in &snapshot.nodes {
        if let NodePayload::Level { elevation_m, name } = &node.payload {
            let unique_id = stored_meta
                .as_ref()
                .and_then(|m| m.level_unique_ids.get(node.guid.as_str()))
                .cloned()
                .unwrap_or_else(|| node.guid.as_str().to_owned());
            level_node_to_uid.insert(node_id, unique_id.clone());
            levels.push(LevelDto {
                unique_id,
                name: name.clone(),
                elevation_m: *elevation_m,
            });
        }
    }

    for node in snapshot.nodes.values() {
        if node.name == BRIDGE_META_NODE_NAME && node.kind == NodeKind::Parameter {
            continue;
        }

        match &node.payload {
            NodePayload::Level { .. } => {}
            NodePayload::GridAxis { start, end, label } => {
                let unique_id = stored_meta
                    .as_ref()
                    .and_then(|m| m.grid_unique_ids.get(node.guid.as_str()))
                    .cloned()
                    .unwrap_or_else(|| node.guid.as_str().to_owned());
                grids.push(GridDto {
                    unique_id,
                    label: label.clone(),
                    start_xy: *start,
                    end_xy: *end,
                });
            }
            NodePayload::BoxSolid { origin, size } => {
                let inferred_level = node
                    .inputs
                    .iter()
                    .find_map(|dep| level_node_to_uid.get(dep).cloned());

                if let Some(meta) = stored_meta
                    .as_ref()
                    .and_then(|m| m.element_meta.get(node.guid.as_str()))
                {
                    elements.push(ElementDto {
                        unique_id: meta.unique_id.clone(),
                        category: meta.category.clone(),
                        family_name: meta.family_name.clone(),
                        type_name: meta.type_name.clone(),
                        level_unique_id: inferred_level.or_else(|| meta.level_unique_id.clone()),
                        origin_m: *origin,
                        size_m: *size,
                        rotation_rad: meta.rotation_rad,
                        parameters: meta.parameters.clone(),
                    });
                } else {
                    elements.push(ElementDto {
                        unique_id: node.guid.as_str().to_owned(),
                        category: default_category_for_kind(node.kind).to_owned(),
                        family_name: "BoxSolid".to_owned(),
                        type_name: node.name.clone(),
                        level_unique_id: inferred_level,
                        origin_m: *origin,
                        size_m: *size,
                        rotation_rad: 0.0,
                        parameters: BTreeMap::new(),
                    });
                }
            }
            NodePayload::DatumPlane { .. }
            | NodePayload::ScalarParam { .. }
            | NodePayload::CylinderSolid { .. }
            | NodePayload::Placement { .. }
            | NodePayload::CustomJson(_)
            | NodePayload::CustomMsgPack(_) => {
                unmapped_warnings.push(UnmappedIntentWarning {
                    unique_id: node.guid.as_str().to_owned(),
                    category: format!("{:?}", node.kind),
                    reason: format!(
                        "PIG node {:?} ({}) payload is not directly representable in Revit bridge schema v{}",
                        node.id, node.name, REVIT_BRIDGE_SCHEMA_VERSION
                    ),
                });
            }
        }
    }

    let packet = RevitExchangePacket {
        schema_version: REVIT_BRIDGE_SCHEMA_VERSION,
        project,
        shared_coordinates: snapshot.bim_context.shared_coords.into(),
        levels,
        grids,
        elements,
        unmapped_warnings,
    };
    packet.validate()?;
    Ok(packet)
}

fn alloc_or_reuse(
    guid_to_existing_id: &mut HashMap<String, NodeId>,
    next_node_id: &mut u64,
    guid: &ElementGuid,
) -> NodeId {
    if let Some(&existing) = guid_to_existing_id.get(guid.as_str()) {
        existing
    } else {
        let assigned = NodeId::new(*next_node_id);
        *next_node_id = next_node_id.saturating_add(1);
        guid_to_existing_id.insert(guid.as_str().to_owned(), assigned);
        assigned
    }
}

fn extract_stored_bridge_meta(
    snapshot: &PigSnapshot,
) -> Result<Option<StoredBridgeMeta>, AecrError> {
    for node in snapshot.nodes.values() {
        if node.name == BRIDGE_META_NODE_NAME
            && node.kind == NodeKind::Parameter
            && let NodePayload::CustomJson(value) = &node.payload
        {
            let meta: StoredBridgeMeta = serde_json::from_value(value.clone())?;
            return Ok(Some(meta));
        }
    }
    Ok(None)
}

fn classify_element_node_kind(category: &str) -> NodeKind {
    match category {
        "Doors" | "Windows" => NodeKind::Opening,
        _ => NodeKind::SolidFeature,
    }
}

const fn default_category_for_kind(kind: NodeKind) -> &'static str {
    match kind {
        NodeKind::Opening => "Doors",
        NodeKind::Space => "Rooms",
        _ => "Generic Models",
    }
}
