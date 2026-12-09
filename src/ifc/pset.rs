//! Property set (`Pset_AecrPig`, `Pset_*Common`) and quantity (`Qto_*`) codecs.

use std::collections::BTreeMap;

use aecr_arch::{OpeningKind, RoofProfile, RoofSpec, SlabSpec, StairSpec, WallSpec};
use aecr_pig::{DatumAnchor, ElementGuid, NodeId, NodeKind, PigNode, PigSnapshot};
use ifcr::schema::{
    ElementProperties, IfcModelBuilder, PropertyScalar, PropertySet, PropertySpec, PropertyValue,
    QuantitySpec,
};
use serde::{Deserialize, Serialize};

use super::error::AecrIfcError;

pub(crate) const PSET_AECR_PIG: &str = "Pset_AecrPig";
pub(crate) const AECR_PIG_SCHEMA_VERSION: &str = "aecr-pig-ifc-v1";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ExportAnchorRecord {
    pub anchor: DatumAnchor,
    pub target_guid: Option<ElementGuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ExportMemberEndpoints {
    pub p0: [f64; 3],
    pub p1: [f64; 3],
    pub start_guid: ElementGuid,
    pub end_guid: ElementGuid,
    pub start_name: String,
    pub end_name: String,
    pub start_node_json: String,
    pub end_node_json: String,
}

#[derive(Debug, Clone)]
pub(crate) struct DecodedPigPset {
    pub element_kind: String,
    pub node_kind: NodeKind,
    pub name: String,
    pub payload_json: String,
    pub anchors: Vec<ExportAnchorRecord>,
    pub inputs: Vec<NodeId>,
    pub endpoints: Option<ExportMemberEndpoints>,
}

pub(crate) fn attach_pig_pset(
    builder: &mut IfcModelBuilder,
    entity_id: u64,
    node: &PigNode,
    snapshot: &PigSnapshot,
    element_kind: &str,
    endpoints: Option<&ExportMemberEndpoints>,
) -> Result<(), AecrIfcError> {
    let kind_json = serde_json::to_string(&node.kind)?;
    let payload_json = serde_json::to_string(&node.payload)?;
    let anchor_records = encode_anchors(&node.anchors, snapshot);
    let anchors_json = serde_json::to_string(&anchor_records)?;
    let input_u64s: Vec<u64> = node.inputs.iter().map(|id| id.0).collect();
    let inputs_json = serde_json::to_string(&input_u64s)?;

    let mut props = vec![
        PropertySpec::label("AecrSchemaVersion", AECR_PIG_SCHEMA_VERSION),
        PropertySpec::integer("NodeId", i64::try_from(node.id.0).unwrap_or(i64::MAX)),
        PropertySpec::label("NodeKind", kind_json),
        PropertySpec::label("NodeName", node.name.clone()),
        PropertySpec::label("ElementKind", element_kind.to_owned()),
        PropertySpec::text("PayloadJson", payload_json),
        PropertySpec::text("AnchorsJson", anchors_json),
        PropertySpec::text("InputsJson", inputs_json),
    ];

    if let Some(ep) = endpoints {
        let ep_json = serde_json::to_string(ep)?;
        props.push(PropertySpec::text("EndpointsJson", ep_json));
    }

    let _ = builder.add_property_set(
        Some(PSET_AECR_PIG),
        Some("AECR Parametric Intent Graph node metadata"),
        &[entity_id],
        &props,
    )?;
    Ok(())
}

pub(crate) fn attach_wall_psets(
    builder: &mut IfcModelBuilder,
    wall_id: u64,
    wall: &WallSpec,
    scale: f64,
) -> Result<(), AecrIfcError> {
    let len_m = wall.length_m();
    let thick_m = wall.assembly.total_thickness_m();
    let gross_area_m2 = len_m * wall.height_m;
    let opening_area_m2: f64 = wall
        .openings
        .iter()
        .map(|op| op.width_m * (op.head_m - op.sill_m))
        .sum();
    let net_area_m2 = (gross_area_m2 - opening_area_m2).max(0.0);

    let _ = builder.add_property_set(
        Some("Pset_WallCommon"),
        None,
        &[wall_id],
        &[
            PropertySpec::label("Reference", wall.assembly.name.clone()),
            PropertySpec::bool("IsExternal", true),
            PropertySpec::bool("LoadBearing", true),
        ],
    )?;
    let _ = builder.add_element_quantity(
        Some("Qto_WallBaseQuantities"),
        None,
        &[wall_id],
        &[
            QuantitySpec::length("Length", len_m * scale),
            QuantitySpec::length("Width", thick_m * scale),
            QuantitySpec::length("Height", wall.height_m * scale),
            QuantitySpec::area("GrossSideArea", gross_area_m2),
            QuantitySpec::area("NetSideArea", net_area_m2),
            QuantitySpec::volume("GrossVolume", gross_area_m2 * thick_m),
            QuantitySpec::volume("NetVolume", net_area_m2 * thick_m),
        ],
    )?;
    Ok(())
}

pub(crate) fn attach_opening_fill_pset(
    builder: &mut IfcModelBuilder,
    fill_id: u64,
    name: &str,
    kind: &OpeningKind,
) -> Result<(), AecrIfcError> {
    match kind {
        OpeningKind::Door {
            is_main_entrance, ..
        } => {
            let _ = builder.add_property_set(
                Some("Pset_DoorCommon"),
                None,
                &[fill_id],
                &[
                    PropertySpec::label("Reference", name.to_owned()),
                    PropertySpec::bool("IsExternal", *is_main_entrance),
                ],
            )?;
        }
        OpeningKind::Window { .. } | OpeningKind::Skylight => {
            let _ = builder.add_property_set(
                Some("Pset_WindowCommon"),
                None,
                &[fill_id],
                &[
                    PropertySpec::label("Reference", name.to_owned()),
                    PropertySpec::bool("IsExternal", true),
                ],
            )?;
        }
    }
    Ok(())
}

pub(crate) fn attach_slab_psets(
    builder: &mut IfcModelBuilder,
    slab_id: u64,
    slab: &SlabSpec,
    scale: f64,
) -> Result<(), AecrIfcError> {
    let gross_area_m2 = polygon_area_m2(&slab.boundary_2d);
    let void_area_m2: f64 = slab
        .voids
        .iter()
        .map(|v| polygon_area_m2(&v.polygon_2d))
        .sum();
    let net_area_m2 = (gross_area_m2 - void_area_m2).max(0.0);

    let _ = builder.add_property_set(
        Some("Pset_SlabCommon"),
        None,
        &[slab_id],
        &[
            PropertySpec::label("Reference", slab.id.clone()),
            PropertySpec::bool("IsExternal", false),
            PropertySpec::bool("LoadBearing", slab.is_structural),
        ],
    )?;
    let _ = builder.add_element_quantity(
        Some("Qto_SlabBaseQuantities"),
        None,
        &[slab_id],
        &[
            QuantitySpec::length("Width", slab.thickness_m * scale),
            QuantitySpec::area("GrossArea", gross_area_m2),
            QuantitySpec::area("NetArea", net_area_m2),
            QuantitySpec::volume("GrossVolume", gross_area_m2 * slab.thickness_m),
            QuantitySpec::volume("NetVolume", net_area_m2 * slab.thickness_m),
        ],
    )?;
    Ok(())
}

pub(crate) fn attach_stair_pset(
    builder: &mut IfcModelBuilder,
    stair_id: u64,
    stair: &StairSpec,
    scale: f64,
) -> Result<(), AecrIfcError> {
    let total_risers: u32 = stair.flights.iter().map(|f| f.riser_count).sum();
    let Some(first) = stair.flights.first() else {
        return Ok(());
    };
    let _ = builder.add_property_set(
        Some("Pset_StairCommon"),
        None,
        &[stair_id],
        &[
            PropertySpec::label("Reference", stair.id.clone()),
            PropertySpec::integer("NumberOfRiser", i64::from(total_risers)),
            PropertySpec::integer("NumberOfTreads", i64::from(total_risers)),
            PropertySpec::real("RiserHeight", first.riser_height_mm * 0.001 * scale),
            PropertySpec::real("TreadLength", first.tread_going_mm * 0.001 * scale),
            PropertySpec::bool("IsExternal", false),
            PropertySpec::bool("HandicapAccessible", stair.is_accessible_route),
        ],
    )?;
    Ok(())
}

pub(crate) fn attach_roof_pset(
    builder: &mut IfcModelBuilder,
    roof_id: u64,
    roof: &RoofSpec,
) -> Result<(), AecrIfcError> {
    let slope_deg = match roof.profile {
        RoofProfile::Flat { slope_rad } => slope_rad.to_degrees(),
        RoofProfile::MonoPitch { pitch_deg, .. } | RoofProfile::Gable { pitch_deg, .. } => {
            pitch_deg
        }
    };
    let _ = builder.add_property_set(
        Some("Pset_RoofCommon"),
        None,
        &[roof_id],
        &[
            PropertySpec::label("Reference", roof.id.clone()),
            PropertySpec::bool("IsExternal", true),
            PropertySpec::real("ProjectedArea", roof.footprint_area_m2()),
            PropertySpec::real("TotalArea", roof.sloped_area_m2()),
            PropertySpec::real("SlopeDeg", slope_deg),
        ],
    )?;
    Ok(())
}

pub(crate) fn attach_member_pset(
    builder: &mut IfcModelBuilder,
    member_id: u64,
    is_column: bool,
    name: &str,
    length_m: f64,
    scale: f64,
) -> Result<(), AecrIfcError> {
    let pset_name = if is_column {
        "Pset_ColumnCommon"
    } else {
        "Pset_BeamCommon"
    };
    let span_key = if is_column { "Slope" } else { "Span" };
    let span_val = if is_column { 0.0 } else { length_m * scale };

    let _ = builder.add_property_set(
        Some(pset_name),
        None,
        &[member_id],
        &[
            PropertySpec::label("Reference", name.to_owned()),
            PropertySpec::bool("IsExternal", false),
            PropertySpec::bool("LoadBearing", true),
            PropertySpec::real(span_key, span_val),
        ],
    )?;
    Ok(())
}

pub(crate) fn extract_pig_pset(
    props: &ElementProperties,
) -> Result<Option<DecodedPigPset>, AecrIfcError> {
    let Some(pset) = find_pset(props, PSET_AECR_PIG) else {
        return Ok(None);
    };
    let Some(version) = get_prop_str(pset, "AecrSchemaVersion") else {
        return Ok(None);
    };
    if version != AECR_PIG_SCHEMA_VERSION {
        return Err(AecrIfcError::InvalidModel(format!(
            "unsupported Pset_AecrPig version '{version}' on entity #{}",
            props.element_id
        )));
    }

    let element_kind = get_prop_str(pset, "ElementKind")
        .ok_or_else(|| AecrIfcError::InvalidModel("missing Pset_AecrPig.ElementKind".to_owned()))?
        .to_owned();
    let kind_json = get_prop_str(pset, "NodeKind")
        .ok_or_else(|| AecrIfcError::InvalidModel("missing Pset_AecrPig.NodeKind".to_owned()))?;
    let node_kind: NodeKind = serde_json::from_str(kind_json)?;
    let name = get_prop_str(pset, "NodeName")
        .unwrap_or_default()
        .to_owned();
    let payload_json = get_prop_str(pset, "PayloadJson")
        .ok_or_else(|| AecrIfcError::InvalidModel("missing Pset_AecrPig.PayloadJson".to_owned()))?
        .to_owned();
    let anchors: Vec<ExportAnchorRecord> = match get_prop_str(pset, "AnchorsJson") {
        Some(raw) => serde_json::from_str(raw)?,
        None => Vec::new(),
    };
    let inputs_u64: Vec<u64> = match get_prop_str(pset, "InputsJson") {
        Some(raw) => serde_json::from_str(raw)?,
        None => Vec::new(),
    };
    let endpoints = match get_prop_str(pset, "EndpointsJson") {
        Some(raw) => Some(serde_json::from_str::<ExportMemberEndpoints>(raw)?),
        None => None,
    };

    Ok(Some(DecodedPigPset {
        element_kind,
        node_kind,
        name,
        payload_json,
        anchors,
        inputs: inputs_u64.into_iter().map(NodeId).collect(),
        endpoints,
    }))
}

pub(crate) fn find_pset<'a>(props: &'a ElementProperties, name: &str) -> Option<&'a PropertySet> {
    props
        .property_sets
        .iter()
        .find(|p| p.name.as_deref() == Some(name))
}

pub(crate) fn get_prop_str<'a>(pset: &'a PropertySet, name: &str) -> Option<&'a str> {
    let entry = pset.properties.iter().find(|e| e.name == name)?;
    match &entry.value {
        PropertyValue::Single(Some(PropertyScalar::String(s))) => Some(s.as_str()),
        _ => None,
    }
}

pub(crate) fn get_prop_bool(pset: &PropertySet, name: &str) -> Option<bool> {
    let entry = pset.properties.iter().find(|e| e.name == name)?;
    match &entry.value {
        PropertyValue::Single(Some(PropertyScalar::Bool(b))) => Some(*b),
        PropertyValue::Single(Some(PropertyScalar::Logical(b))) => *b,
        _ => None,
    }
}

pub(crate) fn get_prop_int(pset: &PropertySet, name: &str) -> Option<i64> {
    let entry = pset.properties.iter().find(|e| e.name == name)?;
    match &entry.value {
        PropertyValue::Single(Some(PropertyScalar::Integer(n))) => Some(*n),
        PropertyValue::Single(Some(PropertyScalar::Real(v))) => Some(*v as i64),
        _ => None,
    }
}

pub(crate) fn get_prop_real(pset: &PropertySet, name: &str) -> Option<f64> {
    let entry = pset.properties.iter().find(|e| e.name == name)?;
    match &entry.value {
        PropertyValue::Single(Some(PropertyScalar::Real(v))) => Some(*v),
        PropertyValue::Single(Some(PropertyScalar::Integer(n))) => Some(*n as f64),
        _ => None,
    }
}

pub(crate) fn remap_anchor(
    rec: &ExportAnchorRecord,
    guid_to_new: &BTreeMap<ElementGuid, NodeId>,
    old_to_new: &BTreeMap<NodeId, NodeId>,
) -> Option<DatumAnchor> {
    let resolve = |old_id: NodeId| -> Option<NodeId> {
        if let Some(guid) = &rec.target_guid
            && let Some(&mapped) = guid_to_new.get(guid)
        {
            return Some(mapped);
        }
        old_to_new.get(&old_id).copied()
    };

    match &rec.anchor {
        DatumAnchor::LevelDatum {
            level_id,
            elevation_offset_m,
        } => resolve(*level_id).map(|new_id| DatumAnchor::LevelDatum {
            level_id: new_id,
            elevation_offset_m: *elevation_offset_m,
        }),
        DatumAnchor::GridLine { grid_id, offset_m } => {
            old_to_new
                .get(grid_id)
                .copied()
                .map(|new_id| DatumAnchor::GridLine {
                    grid_id: new_id,
                    offset_m: *offset_m,
                })
        }
        DatumAnchor::GridIntersection {
            grid_u,
            grid_v,
            level,
        } => {
            let nu = old_to_new.get(grid_u).copied()?;
            let nv = old_to_new.get(grid_v).copied()?;
            let nl = resolve(*level)?;
            Some(DatumAnchor::GridIntersection {
                grid_u: nu,
                grid_v: nv,
                level: nl,
            })
        }
        DatumAnchor::CenterlineParam {
            host_id,
            t,
            lateral_offset_m,
        } => old_to_new
            .get(host_id)
            .copied()
            .map(|new_id| DatumAnchor::CenterlineParam {
                host_id: new_id,
                t: *t,
                lateral_offset_m: *lateral_offset_m,
            }),
        DatumAnchor::OpeningAnchor { opening_guid } => Some(DatumAnchor::OpeningAnchor {
            opening_guid: opening_guid.clone(),
        }),
        DatumAnchor::FaceAnchor {
            host_id,
            topo_tag,
            fallback_signature,
        } => old_to_new
            .get(host_id)
            .copied()
            .map(|new_id| DatumAnchor::FaceAnchor {
                host_id: new_id,
                topo_tag: *topo_tag,
                fallback_signature: fallback_signature.clone(),
            }),
    }
}

fn encode_anchors(anchors: &[DatumAnchor], snapshot: &PigSnapshot) -> Vec<ExportAnchorRecord> {
    anchors
        .iter()
        .map(|anchor| {
            let target_guid = match anchor {
                DatumAnchor::LevelDatum { level_id, .. }
                | DatumAnchor::GridIntersection {
                    level: level_id, ..
                } => snapshot.nodes.get(level_id).map(|n| n.guid.clone()),
                DatumAnchor::GridLine { grid_id, .. } => {
                    snapshot.nodes.get(grid_id).map(|n| n.guid.clone())
                }
                DatumAnchor::CenterlineParam { host_id, .. }
                | DatumAnchor::FaceAnchor { host_id, .. } => {
                    snapshot.nodes.get(host_id).map(|n| n.guid.clone())
                }
                DatumAnchor::OpeningAnchor { .. } => None,
            };
            ExportAnchorRecord {
                anchor: anchor.clone(),
                target_guid,
            }
        })
        .collect()
}

pub(crate) fn polygon_area_m2(pts: &[[f64; 2]]) -> f64 {
    if pts.len() < 3 {
        return 0.0;
    }
    let mut sum = 0.0_f64;
    for i in 0..pts.len() {
        let j = (i + 1) % pts.len();
        sum += pts[i][0] * pts[j][1] - pts[j][0] * pts[i][1];
    }
    0.5 * sum.abs()
}
