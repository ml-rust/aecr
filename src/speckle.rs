//! Content-addressed Speckle v2-compatible object stream bridge over `aecr-pig` and `blake3`.
//!
//! Converts [`PigSnapshot`] graphs and [`RevitExchangePacket`] exchanges into canonical
//! `blake3`-addressed [`SpeckleObjectStream`] payloads (`NDJSON` or JSON arrays), and imports
//! verified streams back into [`CommandBus`] in a single atomic transaction.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use aecr_pig::{
    ActorId, Command, CommandBus, CommandRecord, ContentHash, DatumAnchor, ElementGuid, NodeId,
    NodeKind, NodePayload, PigError, PigNode, PigSnapshot, SharedCoordinates,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::revit_bridge::{AecrError, RevitExchangePacket, revit_unique_id_to_guid};

/// Errors returned by Speckle object stream encoding, decoding, hashing, and PIG import.
#[derive(Debug, Error)]
pub enum SpeckleError {
    /// Underlying Parametric Intent Graph or Command Bus error.
    #[error("PIG error: {0}")]
    Pig(#[from] PigError),

    /// JSON serialization or deserialization error.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// Revit exchange packet validation error.
    #[error("Revit bridge error: {0}")]
    RevitBridge(#[from] AecrError),

    /// Object `id` did not match its canonical `blake3` hash.
    #[error("Speckle object '{object_id}' blake3 hash mismatch: expected {expected}, got {actual}")]
    HashMismatch {
        /// Object identifier recorded in the stream.
        object_id: String,
        /// Hash recorded on the object (`obj.id`).
        expected: String,
        /// Recomputed canonical `blake3` hash.
        actual: String,
    },

    /// Stream `root_id` was not found in `objects`.
    #[error("Speckle stream root object '{root_id}' not found")]
    MissingRoot {
        /// Missing root object identifier.
        root_id: String,
    },

    /// Malformed NDJSON, empty stream, or invalid object properties.
    #[error("invalid Speckle stream: {0}")]
    InvalidStream(String),
}

fn default_speckle_units() -> String {
    "m".to_owned()
}

/// Content-addressed Speckle v2-compatible `Base` object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpeckleBase {
    /// Content-addressed `blake3` hex digest computed over canonical JSON excluding `"id"`.
    pub id: String,
    /// Dot/colon-delimited Speckle type discriminator (for example, `"Objects.BuiltElements.Level"`).
    pub speckle_type: String,
    /// Optional authoring application identifier (such as IFC GlobalId or Revit UniqueId).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub application_id: Option<String>,
    /// Length unit identifier (typically `"m"` for SI meters).
    #[serde(default = "default_speckle_units")]
    pub units: String,
    /// Total number of descendant child objects referenced by this object.
    #[serde(default)]
    pub total_children_count: usize,
    /// Sorted map of structured Speckle object properties.
    #[serde(default)]
    pub properties: BTreeMap<String, serde_json::Value>,
}

impl SpeckleBase {
    /// Constructs a [`SpeckleBase`] and populates `id` via [`compute_speckle_hash`].
    #[must_use]
    pub fn new(
        speckle_type: impl Into<String>,
        application_id: Option<String>,
        units: impl Into<String>,
        total_children_count: usize,
        properties: BTreeMap<String, serde_json::Value>,
    ) -> Self {
        let mut obj = Self {
            id: String::new(),
            speckle_type: speckle_type.into(),
            application_id,
            units: units.into(),
            total_children_count,
            properties,
        };
        obj.id = compute_speckle_hash(&obj);
        obj
    }
}

/// Ordered stream of content-addressed [`SpeckleBase`] objects anchored at `root_id`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpeckleObjectStream {
    /// Content-addressed `id` of the root object in `objects`.
    pub root_id: String,
    /// Objects in the stream (root first, followed by descendant objects).
    pub objects: Vec<SpeckleBase>,
}

impl SpeckleObjectStream {
    /// Serializes this stream to newline-delimited JSON (NDJSON) with the root object on line 1.
    pub fn to_ndjson(&self) -> Result<String, SpeckleError> {
        if self.objects.is_empty() {
            return Err(SpeckleError::InvalidStream(
                "cannot serialize empty SpeckleObjectStream to NDJSON".to_owned(),
            ));
        }
        let root_pos = self
            .objects
            .iter()
            .position(|o| o.id == self.root_id)
            .ok_or_else(|| SpeckleError::MissingRoot {
                root_id: self.root_id.clone(),
            })?;

        let mut out = serde_json::to_string(&self.objects[root_pos])?;
        for (idx, obj) in self.objects.iter().enumerate() {
            if idx != root_pos {
                out.push('\n');
                out.push_str(&serde_json::to_string(obj)?);
            }
        }
        Ok(out)
    }

    /// Parses a [`SpeckleObjectStream`] from newline-delimited JSON (NDJSON).
    ///
    /// The first non-empty NDJSON line defines [`Self::root_id`].
    pub fn from_ndjson(ndjson: &str) -> Result<Self, SpeckleError> {
        let mut objects = Vec::new();
        for raw_line in ndjson.lines() {
            let line = raw_line.trim();
            if line.is_empty() {
                continue;
            }
            let obj: SpeckleBase = serde_json::from_str(line)?;
            objects.push(obj);
        }
        let Some(first) = objects.first() else {
            return Err(SpeckleError::InvalidStream(
                "NDJSON stream contains no Speckle objects".to_owned(),
            ));
        };
        Ok(Self {
            root_id: first.id.clone(),
            objects,
        })
    }

    /// Serializes all objects in this stream as a single JSON array string.
    pub fn to_json_array(&self) -> Result<String, SpeckleError> {
        Ok(serde_json::to_string(&self.objects)?)
    }

    /// Verifies that every object's `id` matches [`compute_speckle_hash`].
    pub fn verify_hashes(&self) -> Result<usize, SpeckleError> {
        for obj in &self.objects {
            let actual = compute_speckle_hash(obj);
            if actual != obj.id {
                return Err(SpeckleError::HashMismatch {
                    object_id: obj.id.clone(),
                    expected: obj.id.clone(),
                    actual,
                });
            }
        }
        Ok(self.objects.len())
    }
}

/// Summary returned by [`speckle_stream_to_pig`] after committing an atomic PIG transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeckleImportReport {
    /// Committed [`CommandBus`] transaction sequence number.
    pub command_record_seq: u64,
    /// Root Speckle object identifier imported.
    pub root_id: String,
    /// Total number of Speckle objects inspected in the stream.
    pub objects_processed: usize,
    /// Number of PIG nodes created or updated.
    pub nodes_imported: usize,
    /// Number of Speckle objects whose `blake3` hashes were verified (`0` if `verify_hashes == false`).
    pub hashes_verified: usize,
    /// Mapping from Speckle object `id` to assigned PIG [`NodeId`].
    pub object_id_to_node: BTreeMap<String, NodeId>,
}

/// Computes the deterministic `blake3` hex digest over canonical JSON of `object` excluding `"id"`.
#[must_use]
pub fn compute_speckle_hash(object: &SpeckleBase) -> String {
    let mut canonical = String::with_capacity(256);
    canonical.push('{');
    let mut first = true;

    if let Some(ref app_id) = object.application_id {
        canonical.push_str("\"application_id\":");
        write_json_string(app_id, &mut canonical);
        first = false;
    }

    if !first {
        canonical.push(',');
    }
    canonical.push_str("\"properties\":{");
    for (idx, (k, v)) in object.properties.iter().enumerate() {
        if idx > 0 {
            canonical.push(',');
        }
        write_json_string(k, &mut canonical);
        canonical.push(':');
        write_canonical_json_value(v, &mut canonical);
    }
    canonical.push('}');

    canonical.push_str(",\"speckle_type\":");
    write_json_string(&object.speckle_type, &mut canonical);

    canonical.push_str(",\"total_children_count\":");
    let _ = write!(&mut canonical, "{}", object.total_children_count);

    canonical.push_str(",\"units\":");
    write_json_string(&object.units, &mut canonical);

    canonical.push('}');
    blake3::hash(canonical.as_bytes()).to_hex().to_string()
}

/// Exports a [`PigSnapshot`] into a content-addressed [`SpeckleObjectStream`].
pub fn pig_to_speckle_stream(snapshot: &PigSnapshot) -> Result<SpeckleObjectStream, SpeckleError> {
    let mut children = Vec::with_capacity(snapshot.nodes.len());
    let mut child_refs = Vec::with_capacity(snapshot.nodes.len());

    for (&node_id, node) in &snapshot.nodes {
        let mut props = BTreeMap::new();
        props.insert(
            "name".to_owned(),
            serde_json::Value::String(node.name.clone()),
        );
        props.insert("node_id".to_owned(), serde_json::json!(node_id.get()));
        props.insert("node_kind".to_owned(), serde_json::to_value(node.kind)?);
        let input_ids: Vec<u64> = node.inputs.iter().map(|id| id.get()).collect();
        props.insert("inputs".to_owned(), serde_json::to_value(input_ids)?);
        if !node.anchors.is_empty() {
            props.insert("anchors".to_owned(), serde_json::to_value(&node.anchors)?);
        }
        props.insert("payload".to_owned(), serde_json::to_value(&node.payload)?);

        match &node.payload {
            NodePayload::Level { elevation_m, name } => {
                props.insert("elevation".to_owned(), serde_json::json!(elevation_m));
                props.insert("level_name".to_owned(), serde_json::json!(name));
            }
            NodePayload::GridAxis { start, end, label } => {
                props.insert("start".to_owned(), serde_json::json!(start));
                props.insert("end".to_owned(), serde_json::json!(end));
                props.insert("label".to_owned(), serde_json::json!(label));
            }
            NodePayload::BoxSolid { origin, size } => {
                props.insert("origin".to_owned(), serde_json::json!(origin));
                props.insert("size".to_owned(), serde_json::json!(size));
            }
            NodePayload::CylinderSolid {
                origin,
                axis,
                radius,
                height,
            } => {
                props.insert("origin".to_owned(), serde_json::json!(origin));
                props.insert("axis".to_owned(), serde_json::json!(axis));
                props.insert("radius".to_owned(), serde_json::json!(radius));
                props.insert("height".to_owned(), serde_json::json!(height));
            }
            NodePayload::DatumPlane { origin, normal } => {
                props.insert("origin".to_owned(), serde_json::json!(origin));
                props.insert("normal".to_owned(), serde_json::json!(normal));
            }
            NodePayload::ScalarParam { value, unit } => {
                props.insert("value".to_owned(), serde_json::json!(value));
                props.insert("unit".to_owned(), serde_json::json!(unit));
            }
            NodePayload::Placement { parent, matrix } => {
                props.insert(
                    "parent".to_owned(),
                    serde_json::json!(parent.map(NodeId::get)),
                );
                props.insert("matrix".to_owned(), serde_json::json!(matrix));
            }
            NodePayload::CustomJson(_) | NodePayload::CustomMsgPack(_) => {}
        }

        let obj = SpeckleBase::new(
            speckle_type_for_payload(&node.payload),
            Some(node.guid.as_str().to_owned()),
            "m",
            0,
            props,
        );
        child_refs.push(serde_json::json!({ "referencedId": obj.id }));
        children.push(obj);
    }

    let mut root_props = BTreeMap::new();
    root_props.insert(
        "name".to_owned(),
        serde_json::Value::String("AECR PIG Snapshot".to_owned()),
    );
    root_props.insert(
        "revision".to_owned(),
        serde_json::json!(snapshot.revision.get()),
    );
    root_props.insert(
        "shared_coordinates".to_owned(),
        serde_json::to_value(snapshot.bim_context.shared_coords)?,
    );
    root_props.insert("elements".to_owned(), serde_json::Value::Array(child_refs));

    let root = SpeckleBase::new(
        "Speckle.Core.Models.Collection",
        Some(format!("pig:rev:{}", snapshot.revision.get())),
        "m",
        children.len(),
        root_props,
    );
    let root_id = root.id.clone();

    let mut objects = Vec::with_capacity(1 + children.len());
    objects.push(root);
    objects.extend(children);

    Ok(SpeckleObjectStream { root_id, objects })
}

/// Imports a [`SpeckleObjectStream`] into `bus` in a single atomic [`CommandBus::apply_batch`]
/// transaction.
///
/// When `verify_hashes` is `true`, every object's `id` is checked against [`compute_speckle_hash`]
/// before any graph mutation is attempted.
pub fn speckle_stream_to_pig(
    stream: &SpeckleObjectStream,
    bus: &mut CommandBus,
    actor: ActorId,
    timestamp_utc_ns: u64,
    verify_hashes: bool,
) -> Result<SpeckleImportReport, SpeckleError> {
    if stream.objects.is_empty() {
        return Err(SpeckleError::InvalidStream(
            "SpeckleObjectStream contains no objects".to_owned(),
        ));
    }

    let root = stream
        .objects
        .iter()
        .find(|obj| obj.id == stream.root_id)
        .ok_or_else(|| SpeckleError::MissingRoot {
            root_id: stream.root_id.clone(),
        })?;

    let hashes_verified = if verify_hashes {
        stream.verify_hashes()?
    } else {
        0
    };

    let existing_nodes = bus.graph().nodes();
    let mut guid_to_existing: HashMap<String, NodeId> =
        HashMap::with_capacity(existing_nodes.len());
    let mut next_node_id: u64 = 1;
    for (&id, node) in existing_nodes {
        guid_to_existing.insert(node.guid.as_str().to_owned(), id);
        next_node_id = next_node_id.max(id.get().saturating_add(1));
    }

    let mut commands: Vec<Command> = Vec::with_capacity(stream.objects.len() + 1);

    if let Some(sc_val) = root.properties.get("shared_coordinates") {
        let coords: SharedCoordinates = serde_json::from_value(sc_val.clone())?;
        coords.validate()?;
        commands.push(Command::SetSharedCoordinates { coords });
    }

    // First pass: assign deterministic NodeIds and record original node_id -> assigned NodeId mapping.
    let mut orig_to_assigned: HashMap<u64, NodeId> = HashMap::new();
    let mut object_id_to_node: BTreeMap<String, NodeId> = BTreeMap::new();
    let mut planned_nodes: Vec<(&SpeckleBase, NodeId, ElementGuid)> = Vec::new();

    for obj in &stream.objects {
        if obj.id == stream.root_id {
            continue;
        }
        let guid = derive_guid_for_speckle_object(obj);
        let assigned_id = if let Some(&existing) = guid_to_existing.get(guid.as_str()) {
            existing
        } else {
            let id = NodeId::new(next_node_id);
            next_node_id = next_node_id.saturating_add(1);
            guid_to_existing.insert(guid.as_str().to_owned(), id);
            id
        };
        if let Some(orig_id) = obj
            .properties
            .get("node_id")
            .and_then(serde_json::Value::as_u64)
        {
            orig_to_assigned.insert(orig_id, assigned_id);
        }
        object_id_to_node.insert(obj.id.clone(), assigned_id);
        planned_nodes.push((obj, assigned_id, guid));
    }

    for (obj, node_id, guid) in planned_nodes {
        let name = obj
            .properties
            .get("name")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| obj.speckle_type.clone());

        let kind: NodeKind = match obj.properties.get("node_kind") {
            Some(val) => serde_json::from_value(val.clone())?,
            None => infer_node_kind_from_speckle_type(&obj.speckle_type),
        };

        let inputs: Vec<NodeId> = match obj.properties.get("inputs") {
            Some(val) => {
                let raw_ids: Vec<u64> = serde_json::from_value(val.clone())?;
                raw_ids
                    .into_iter()
                    .filter_map(|old| orig_to_assigned.get(&old).copied())
                    .collect()
            }
            None => Vec::new(),
        };

        let anchors: Vec<DatumAnchor> = match obj.properties.get("anchors") {
            Some(val) => serde_json::from_value(val.clone())?,
            None => Vec::new(),
        };

        let payload = reconstruct_payload(obj)?;

        commands.push(Command::UpsertNode {
            node: PigNode {
                id: node_id,
                guid,
                name,
                kind,
                inputs,
                anchors,
                payload,
                content_hash: ContentHash::ZERO,
            },
        });
    }

    let nodes_imported = object_id_to_node.len();
    let record: CommandRecord = bus.apply_batch(actor, timestamp_utc_ns, commands)?;

    Ok(SpeckleImportReport {
        command_record_seq: record.seq,
        root_id: stream.root_id.clone(),
        objects_processed: stream.objects.len(),
        nodes_imported,
        hashes_verified,
        object_id_to_node,
    })
}

/// Converts a validated [`RevitExchangePacket`] into a content-addressed [`SpeckleObjectStream`].
pub fn revit_packet_to_speckle(
    packet: &RevitExchangePacket,
) -> Result<SpeckleObjectStream, SpeckleError> {
    packet.validate()?;

    let units = if packet.project.units.is_empty() {
        "m".to_owned()
    } else {
        packet.project.units.clone()
    };

    let mut children =
        Vec::with_capacity(packet.levels.len() + packet.grids.len() + packet.elements.len());
    let mut child_refs = Vec::with_capacity(children.capacity());

    for level in &packet.levels {
        let mut props = BTreeMap::new();
        props.insert("name".to_owned(), serde_json::json!(level.name));
        props.insert("elevation".to_owned(), serde_json::json!(level.elevation_m));
        props.insert("unique_id".to_owned(), serde_json::json!(level.unique_id));
        let obj = SpeckleBase::new(
            "Objects.BuiltElements.Level",
            Some(
                revit_unique_id_to_guid(&level.unique_id)
                    .as_str()
                    .to_owned(),
            ),
            units.clone(),
            0,
            props,
        );
        child_refs.push(serde_json::json!({ "referencedId": obj.id }));
        children.push(obj);
    }

    for grid in &packet.grids {
        let mut props = BTreeMap::new();
        props.insert("name".to_owned(), serde_json::json!(grid.label));
        props.insert("label".to_owned(), serde_json::json!(grid.label));
        props.insert("start".to_owned(), serde_json::json!(grid.start_xy));
        props.insert("end".to_owned(), serde_json::json!(grid.end_xy));
        props.insert("unique_id".to_owned(), serde_json::json!(grid.unique_id));
        let obj = SpeckleBase::new(
            "Objects.BuiltElements.GridLine",
            Some(revit_unique_id_to_guid(&grid.unique_id).as_str().to_owned()),
            units.clone(),
            0,
            props,
        );
        child_refs.push(serde_json::json!({ "referencedId": obj.id }));
        children.push(obj);
    }

    for elem in &packet.elements {
        let mut props = BTreeMap::new();
        let display_name = if elem.type_name.is_empty() {
            elem.category.clone()
        } else {
            format!("{} : {}", elem.family_name, elem.type_name)
        };
        props.insert("name".to_owned(), serde_json::json!(display_name));
        props.insert("category".to_owned(), serde_json::json!(elem.category));
        props.insert(
            "family_name".to_owned(),
            serde_json::json!(elem.family_name),
        );
        props.insert("type_name".to_owned(), serde_json::json!(elem.type_name));
        props.insert("unique_id".to_owned(), serde_json::json!(elem.unique_id));
        if let Some(ref lvl) = elem.level_unique_id {
            props.insert("level_unique_id".to_owned(), serde_json::json!(lvl));
        }
        props.insert("origin".to_owned(), serde_json::json!(elem.origin_m));
        props.insert("size".to_owned(), serde_json::json!(elem.size_m));
        props.insert(
            "rotation_rad".to_owned(),
            serde_json::json!(elem.rotation_rad),
        );
        if !elem.parameters.is_empty() {
            props.insert(
                "parameters".to_owned(),
                serde_json::to_value(&elem.parameters)?,
            );
        }

        let speckle_type = format!(
            "Objects.BuiltElements.{}",
            sanitize_speckle_category(&elem.category)
        );
        let obj = SpeckleBase::new(
            speckle_type,
            Some(revit_unique_id_to_guid(&elem.unique_id).as_str().to_owned()),
            units.clone(),
            0,
            props,
        );
        child_refs.push(serde_json::json!({ "referencedId": obj.id }));
        children.push(obj);
    }

    let mut root_props = BTreeMap::new();
    root_props.insert("project".to_owned(), serde_json::to_value(&packet.project)?);
    let shared_coords: SharedCoordinates = packet.shared_coordinates.into();
    root_props.insert(
        "shared_coordinates".to_owned(),
        serde_json::to_value(shared_coords)?,
    );
    root_props.insert("elements".to_owned(), serde_json::Value::Array(child_refs));
    if !packet.unmapped_warnings.is_empty() {
        root_props.insert(
            "unmapped_warnings".to_owned(),
            serde_json::to_value(&packet.unmapped_warnings)?,
        );
    }

    let root = SpeckleBase::new(
        "Speckle.Core.Models.Collection",
        Some(format!("revit:{}", packet.project.number)),
        units,
        children.len(),
        root_props,
    );
    let root_id = root.id.clone();

    let mut objects = Vec::with_capacity(1 + children.len());
    objects.push(root);
    objects.extend(children);

    Ok(SpeckleObjectStream { root_id, objects })
}

fn speckle_type_for_payload(payload: &NodePayload) -> &'static str {
    match payload {
        NodePayload::Level { .. } => "Objects.BuiltElements.Level",
        NodePayload::GridAxis { .. } => "Objects.BuiltElements.GridLine",
        NodePayload::BoxSolid { .. } => "Objects.Geometry.Box",
        NodePayload::CylinderSolid { .. } => "Objects.Geometry.Cylinder",
        NodePayload::DatumPlane { .. } => "Objects.Geometry.Plane",
        NodePayload::ScalarParam { .. } => "Objects.Other.Parameter",
        NodePayload::Placement { .. } => "Objects.Other.Transform",
        NodePayload::CustomJson(_) => "Objects.Other.CustomJson",
        NodePayload::CustomMsgPack(_) => "Objects.Other.CustomMsgPack",
    }
}

fn infer_node_kind_from_speckle_type(speckle_type: &str) -> NodeKind {
    if speckle_type.ends_with(".Level")
        || speckle_type.ends_with(".GridLine")
        || speckle_type.ends_with(".Plane")
    {
        NodeKind::Datum
    } else if speckle_type.ends_with(".Parameter") {
        NodeKind::Parameter
    } else if speckle_type.ends_with(".Doors") || speckle_type.ends_with(".Windows") {
        NodeKind::Opening
    } else {
        NodeKind::SolidFeature
    }
}

fn derive_guid_for_speckle_object(obj: &SpeckleBase) -> ElementGuid {
    if let Some(ref app_id) = obj.application_id
        && let Ok(guid) = ElementGuid::parse(app_id)
    {
        return guid;
    }
    let mut seed = Vec::with_capacity(8 + obj.id.len());
    seed.extend_from_slice(b"speckle:");
    seed.extend_from_slice(obj.id.as_bytes());
    ElementGuid::from_seed(&seed)
}

fn reconstruct_payload(obj: &SpeckleBase) -> Result<NodePayload, SpeckleError> {
    if let Some(payload_val) = obj.properties.get("payload") {
        let payload: NodePayload = serde_json::from_value(payload_val.clone())?;
        return Ok(payload);
    }

    if obj.speckle_type == "Objects.BuiltElements.Level"
        && let Some(elev) = obj
            .properties
            .get("elevation")
            .and_then(serde_json::Value::as_f64)
    {
        let name = obj
            .properties
            .get("name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("Level")
            .to_owned();
        return Ok(NodePayload::Level {
            elevation_m: elev,
            name,
        });
    }

    if obj.speckle_type == "Objects.BuiltElements.GridLine"
        && let (Some(start_val), Some(end_val)) =
            (obj.properties.get("start"), obj.properties.get("end"))
    {
        let start: [f64; 2] = serde_json::from_value(start_val.clone())?;
        let end: [f64; 2] = serde_json::from_value(end_val.clone())?;
        let label = obj
            .properties
            .get("label")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("Grid")
            .to_owned();
        return Ok(NodePayload::GridAxis { start, end, label });
    }

    if let (Some(origin_val), Some(size_val)) =
        (obj.properties.get("origin"), obj.properties.get("size"))
    {
        let origin: [f64; 3] = serde_json::from_value(origin_val.clone())?;
        let size: [f64; 3] = serde_json::from_value(size_val.clone())?;
        return Ok(NodePayload::BoxSolid { origin, size });
    }

    Ok(NodePayload::CustomJson(serde_json::to_value(
        &obj.properties,
    )?))
}

fn sanitize_speckle_category(category: &str) -> String {
    let cleaned: String = category
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    if cleaned.is_empty() {
        "Element".to_owned()
    } else {
        cleaned
    }
}

fn write_canonical_json_value(value: &serde_json::Value, out: &mut String) {
    match value {
        serde_json::Value::Null => out.push_str("null"),
        serde_json::Value::Bool(true) => out.push_str("true"),
        serde_json::Value::Bool(false) => out.push_str("false"),
        serde_json::Value::Number(num) => {
            let _ = write!(out, "{num}");
        }
        serde_json::Value::String(s) => write_json_string(s, out),
        serde_json::Value::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_canonical_json_value(item, out);
            }
            out.push(']');
        }
        serde_json::Value::Object(map) => {
            let mut entries: Vec<(&str, &serde_json::Value)> =
                map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            out.push('{');
            for (idx, (k, v)) in entries.into_iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_json_string(k, out);
                out.push(':');
                write_canonical_json_value(v, out);
            }
            out.push('}');
        }
    }
}

fn write_json_string(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use aecr_pig::{
        ActorId, Command, CommandBus, ContentHash, ElementGuid, NodeId, NodeKind, NodePayload,
        PigNode, SharedCoordinates,
    };

    use super::{
        SpeckleError, SpeckleObjectStream, compute_speckle_hash, pig_to_speckle_stream,
        revit_packet_to_speckle, speckle_stream_to_pig,
    };
    use crate::revit_bridge::{
        ElementDto, GridDto, LevelDto, ProjectInfo, REVIT_BRIDGE_SCHEMA_VERSION,
        RevitExchangePacket, SharedCoordinatesDto,
    };

    #[test]
    fn speckle_ndjson_roundtrip_and_tamper_rejection() -> Result<(), SpeckleError> {
        let mut bus = CommandBus::new();
        let actor = ActorId::new("speckle-test");

        let lvl_guid = ElementGuid::from_seed(b"speckle-lvl-01");
        let box_guid = ElementGuid::from_seed(b"speckle-wall-01");
        let _ = bus.apply_batch(
            actor.clone(),
            100,
            vec![
                Command::SetSharedCoordinates {
                    coords: SharedCoordinates {
                        crs_epsg: Some(3857),
                        project_base_point_m: [10.0, 20.0, 0.0],
                        survey_point_m: [100.0, 200.0, 5.0],
                        true_north_rad: 0.25,
                    },
                },
                Command::UpsertNode {
                    node: PigNode {
                        id: NodeId::new(1),
                        guid: lvl_guid.clone(),
                        name: "Level 01".to_owned(),
                        kind: NodeKind::Datum,
                        inputs: Vec::new(),
                        anchors: Vec::new(),
                        payload: NodePayload::Level {
                            elevation_m: 0.0,
                            name: "Level 01".to_owned(),
                        },
                        content_hash: ContentHash::ZERO,
                    },
                },
                Command::UpsertNode {
                    node: PigNode {
                        id: NodeId::new(2),
                        guid: box_guid.clone(),
                        name: "Core Wall".to_owned(),
                        kind: NodeKind::SolidFeature,
                        inputs: vec![NodeId::new(1)],
                        anchors: Vec::new(),
                        payload: NodePayload::BoxSolid {
                            origin: [0.0, 0.0, 0.0],
                            size: [6.0, 0.3, 3.2],
                        },
                        content_hash: ContentHash::ZERO,
                    },
                },
            ],
        )?;

        let snapshot = bus.graph().snapshot();
        let stream = pig_to_speckle_stream(&snapshot)?;
        assert_eq!(stream.objects.len(), 3);
        assert_eq!(stream.verify_hashes()?, 3);

        // NDJSON and JSON array round-trip.
        let ndjson = stream.to_ndjson()?;
        let parsed = SpeckleObjectStream::from_ndjson(&ndjson)?;
        assert_eq!(parsed, stream);
        let json_arr = parsed.to_json_array()?;
        assert!(json_arr.starts_with('['));

        // Import into a fresh CommandBus atomically.
        let mut target_bus = CommandBus::new();
        let report = speckle_stream_to_pig(&parsed, &mut target_bus, actor.clone(), 200, true)?;
        assert_eq!(report.nodes_imported, 2);
        assert_eq!(report.hashes_verified, 3);
        assert_eq!(target_bus.graph().nodes().len(), 2);
        assert_eq!(
            target_bus
                .graph()
                .snapshot()
                .bim_context
                .shared_coords
                .crs_epsg,
            Some(3857)
        );

        // Single atomic undo reverts the entire Speckle import.
        let _ = target_bus.undo()?;
        assert!(target_bus.graph().nodes().is_empty());

        // Tamper with a child property without updating its blake3 id -> rejected when verify_hashes = true.
        let mut tampered = parsed;
        if let Some(child) = tampered.objects.get_mut(1) {
            child
                .properties
                .insert("name".to_owned(), serde_json::json!("Tampered Wall"));
            assert_ne!(compute_speckle_hash(child), child.id);
        }
        let err = speckle_stream_to_pig(&tampered, &mut target_bus, actor, 300, true);
        assert!(matches!(err, Err(SpeckleError::HashMismatch { .. })));

        Ok(())
    }

    #[test]
    fn revit_packet_to_speckle_stream_and_import() -> Result<(), SpeckleError> {
        let packet = RevitExchangePacket {
            schema_version: REVIT_BRIDGE_SCHEMA_VERSION,
            project: ProjectInfo {
                name: "Tower Bridge".to_owned(),
                number: "TB-01".to_owned(),
                units: "m".to_owned(),
            },
            shared_coordinates: SharedCoordinatesDto::default(),
            levels: vec![LevelDto {
                unique_id: "revit-lvl-1".to_owned(),
                name: "Ground".to_owned(),
                elevation_m: 0.0,
            }],
            grids: vec![GridDto {
                unique_id: "revit-grid-a".to_owned(),
                label: "A".to_owned(),
                start_xy: [0.0, 0.0],
                end_xy: [0.0, 12.0],
            }],
            elements: vec![ElementDto {
                unique_id: "revit-wall-1".to_owned(),
                category: "Walls".to_owned(),
                family_name: "Basic Wall".to_owned(),
                type_name: "200mm Concrete".to_owned(),
                level_unique_id: Some("revit-lvl-1".to_owned()),
                origin_m: [0.0, 0.0, 0.0],
                size_m: [5.0, 0.2, 3.0],
                rotation_rad: 0.0,
                parameters: BTreeMap::new(),
            }],
            unmapped_warnings: Vec::new(),
        };

        let stream = revit_packet_to_speckle(&packet)?;
        assert_eq!(stream.objects.len(), 4);
        assert_eq!(stream.verify_hashes()?, 4);

        let mut bus = CommandBus::new();
        let report =
            speckle_stream_to_pig(&stream, &mut bus, ActorId::new("revit-speckle"), 400, true)?;
        assert_eq!(report.nodes_imported, 3);
        assert_eq!(bus.graph().nodes().len(), 3);
        Ok(())
    }
}
