//! Lossless `Pset_AecrPig` import decoders and topological anchor/node remappers.

use aecr_arch::{OpeningKind, SlabSpec, WallSpec};
use aecr_pig::{
    ContentHash, DatumAnchor, ElementGuid, NodeId, NodeKind, NodePayload, PigNode, PigPhysicsSpec,
    parse_physics_spec,
};
use ifcr::step::EntityRecord;

use super::error::AecrIfcError;
use super::geom_read::{DecodedProfile, read_product_extrusion};
use super::import::{ImportBuilder, ParsedIfcEnv};
use super::pset::{
    DecodedPigPset, ExportAnchorRecord, ExportMemberEndpoints, PSET_AECR_PIG, find_pset,
    get_prop_int, remap_anchor,
};
use super::step_read::{mul_mat4, normalize3, transform_point3, transform_vec3};
use super::third_party::extrusion_to_box;

pub(crate) fn import_via_pig_pset(
    env: &ParsedIfcEnv<'_>,
    rec: &EntityRecord,
    guid: &ElementGuid,
    pig: &DecodedPigPset,
    ib: &mut ImportBuilder,
) -> Result<(), AecrIfcError> {
    let new_id = ib.alloc_id();
    record_old_id(env, rec.id, new_id, ib);
    let mut payload: NodePayload = serde_json::from_str(&pig.payload_json)?;
    let anchors = ib.remap_anchors(&pig.anchors);
    let mut inputs = ib.remap_inputs(&pig.inputs);

    match pig.element_kind.as_str() {
        "WallSpec" => {
            if let NodePayload::CustomJson(val) = &mut payload {
                let mut wall: WallSpec = serde_json::from_value(val.clone())?;
                remap_wall_spec_anchors(&mut wall, &pig.anchors, ib);
                *val = serde_json::to_value(&wall)?;
                ib.report.walls += 1;
                for op in &wall.openings {
                    ib.report.openings += 1;
                    match op.kind {
                        OpeningKind::Door { .. } => ib.report.doors += 1,
                        OpeningKind::Window { .. } | OpeningKind::Skylight => {
                            ib.report.windows += 1;
                        }
                    }
                }
            }
        }
        "SlabSpec" => {
            if let NodePayload::CustomJson(val) = &mut payload {
                let mut slab: SlabSpec = serde_json::from_value(val.clone())?;
                remap_slab_spec_anchor(&mut slab, &pig.anchors, ib);
                *val = serde_json::to_value(&slab)?;
                ib.report.slabs += 1;
                ib.report.openings += slab.voids.len();
            }
        }
        "StairSpec" => {
            ib.report.stairs += 1;
        }
        "RoofSpec" => {
            ib.report.roofs += 1;
        }
        "StructuralBeam" | "StructuralColumn" => {
            let is_column = pig.element_kind == "StructuralColumn";
            let ep = pig.endpoints.as_ref().ok_or_else(|| {
                AecrIfcError::InvalidModel(format!(
                    "member #{} missing EndpointsJson in Pset_AecrPig",
                    rec.id
                ))
            })?;
            let (n0_id, n1_id) = ensure_structural_endpoints(Some(ep), ep.p0, ep.p1, ib)?;
            let probe = PigNode {
                id: new_id,
                guid: guid.clone(),
                name: pig.name.clone(),
                kind: pig.node_kind,
                inputs: Vec::new(),
                anchors: Vec::new(),
                payload: payload.clone(),
                content_hash: ContentHash::ZERO,
            };
            if let Some(mut spec) = parse_physics_spec(&probe)? {
                match &mut spec {
                    PigPhysicsSpec::StructuralColumn {
                        start_node,
                        end_node,
                        ..
                    }
                    | PigPhysicsSpec::StructuralBeam {
                        start_node,
                        end_node,
                        ..
                    } => {
                        *start_node = n0_id;
                        *end_node = n1_id;
                    }
                    _ => {}
                }
                payload = spec.to_payload()?;
            }
            if !inputs.contains(&n0_id) {
                inputs.push(n0_id);
            }
            if !inputs.contains(&n1_id) {
                inputs.push(n1_id);
            }
            if is_column {
                ib.report.columns += 1;
            } else {
                ib.report.beams += 1;
            }
        }
        "Alignment3D" => {
            ib.report.alignments += 1;
        }
        "TinSurface" => {
            ib.report.terrains += 1;
        }
        "BoxSolid" | "CylinderSolid" => {
            if inputs.len() < pig.inputs.len() {
                recover_placed_primitive(env, rec, guid, &pig.name, &mut payload, &mut inputs, ib)?;
            }
            ib.report.generic_solids += 1;
        }
        _ => {}
    }

    ib.push_node(PigNode {
        id: new_id,
        guid: guid.clone(),
        name: pig.name.clone(),
        kind: pig.node_kind,
        inputs,
        anchors,
        payload,
        content_hash: ContentHash::ZERO,
    });
    Ok(())
}

fn recover_placed_primitive(
    env: &ParsedIfcEnv<'_>,
    rec: &EntityRecord,
    guid: &ElementGuid,
    name: &str,
    payload: &mut NodePayload,
    inputs: &mut Vec<NodeId>,
    ib: &mut ImportBuilder,
) -> Result<(), AecrIfcError> {
    let Some(ext) = read_product_extrusion(&env.step, rec)? else {
        return Ok(());
    };
    let full = mul_mat4(env.world_mat_of(rec.id), ext.solid_pos);
    match &ext.profile {
        DecodedProfile::Circle {
            center_2d,
            radius_m,
        } => {
            let origin =
                env.apply_georef_m(transform_point3(full, [center_2d[0], center_2d[1], 0.0]));
            let axis = normalize3(transform_vec3(full, ext.dir)).unwrap_or([0.0, 0.0, 1.0]);
            *payload = NodePayload::CylinderSolid {
                origin,
                axis,
                radius: *radius_m,
                height: ext.depth_m,
            };
        }
        _ => {
            let (origin, size, rot_matrix) = extrusion_to_box(env, rec.id, &ext)?;
            if let Some(matrix) = rot_matrix {
                let pl_id = ib.alloc_id();
                ib.push_node(PigNode {
                    id: pl_id,
                    guid: ElementGuid::from_seed(format!("pig-pl:{}", guid.as_str()).as_bytes()),
                    name: format!("{name}_Placement"),
                    kind: NodeKind::Datum,
                    inputs: Vec::new(),
                    anchors: Vec::new(),
                    payload: NodePayload::Placement {
                        parent: None,
                        matrix,
                    },
                    content_hash: ContentHash::ZERO,
                });
                inputs.push(pl_id);
            }
            *payload = NodePayload::BoxSolid { origin, size };
        }
    }
    Ok(())
}

pub(crate) fn ensure_structural_endpoints(
    ep_opt: Option<&ExportMemberEndpoints>,
    p0: [f64; 3],
    p1: [f64; 3],
    ib: &mut ImportBuilder,
) -> Result<(NodeId, NodeId), AecrIfcError> {
    let n0 = match ep_opt {
        Some(ep) => get_or_insert_struct_node(
            Some(&ep.start_guid),
            &ep.start_name,
            ep.p0,
            Some(&ep.start_node_json),
            ib,
        )?,
        None => get_or_insert_struct_node(None, "NODE-START", p0, None, ib)?,
    };
    let n1 = match ep_opt {
        Some(ep) => get_or_insert_struct_node(
            Some(&ep.end_guid),
            &ep.end_name,
            ep.p1,
            Some(&ep.end_node_json),
            ib,
        )?,
        None => get_or_insert_struct_node(None, "NODE-END", p1, None, ib)?,
    };
    Ok((n0, n1))
}

fn get_or_insert_struct_node(
    guid_opt: Option<&ElementGuid>,
    name: &str,
    coords: [f64; 3],
    payload_json_opt: Option<&str>,
    ib: &mut ImportBuilder,
) -> Result<NodeId, AecrIfcError> {
    if let Some(guid) = guid_opt
        && let Some(&existing) = ib.struct_by_guid.get(guid)
    {
        return Ok(existing);
    }
    let key = [
        (coords[0] * 1000.0).round() as i64,
        (coords[1] * 1000.0).round() as i64,
        (coords[2] * 1000.0).round() as i64,
    ];
    if guid_opt.is_none()
        && let Some(&existing) = ib.struct_by_pos.get(&key)
    {
        return Ok(existing);
    }

    let payload = if let Some(raw) = payload_json_opt {
        let mut val: serde_json::Value = serde_json::from_str(raw)?;
        if let Some(inner) = val
            .get_mut("CustomJson")
            .and_then(serde_json::Value::as_object_mut)
            && inner.get("coords_m").is_none_or(serde_json::Value::is_null)
        {
            inner.insert("coords_m".to_owned(), serde_json::to_value(coords)?);
        }
        serde_json::from_value::<NodePayload>(val)?
    } else {
        NodePayload::CustomJson(serde_json::json!({
            "pig_domain": "structural_node",
            "coords_m": coords,
        }))
    };

    let new_id = ib.alloc_id();
    let final_guid = guid_opt.cloned().unwrap_or_else(|| {
        ElementGuid::from_seed(format!("struct-node:{}:{}:{}", key[0], key[1], key[2]).as_bytes())
    });
    ib.struct_by_guid.insert(final_guid.clone(), new_id);
    ib.struct_by_pos.insert(key, new_id);
    ib.push_node(PigNode {
        id: new_id,
        guid: final_guid,
        name: name.to_owned(),
        kind: NodeKind::SolidFeature,
        inputs: Vec::new(),
        anchors: Vec::new(),
        payload,
        content_hash: ContentHash::ZERO,
    });
    Ok(new_id)
}

fn remap_wall_spec_anchors(
    wall: &mut WallSpec,
    anchor_records: &[ExportAnchorRecord],
    ib: &ImportBuilder,
) {
    wall.base_anchor = remap_spec_anchor(&wall.base_anchor, anchor_records, ib)
        .unwrap_or_else(|| wall.base_anchor.clone());
    wall.top_anchor = wall
        .top_anchor
        .as_ref()
        .and_then(|a| remap_spec_anchor(a, anchor_records, ib));
    wall.start_grid = wall
        .start_grid
        .as_ref()
        .and_then(|a| remap_spec_anchor(a, anchor_records, ib));
    wall.end_grid = wall
        .end_grid
        .as_ref()
        .and_then(|a| remap_spec_anchor(a, anchor_records, ib));
}

fn remap_slab_spec_anchor(
    slab: &mut SlabSpec,
    anchor_records: &[ExportAnchorRecord],
    ib: &ImportBuilder,
) {
    slab.level_anchor = remap_spec_anchor(&slab.level_anchor, anchor_records, ib)
        .unwrap_or_else(|| slab.level_anchor.clone());
}

fn remap_spec_anchor(
    anchor: &DatumAnchor,
    anchor_records: &[ExportAnchorRecord],
    ib: &ImportBuilder,
) -> Option<DatumAnchor> {
    if let Some(rec) = anchor_records.iter().find(|r| &r.anchor == anchor)
        && let Some(remapped) = remap_anchor(rec, &ib.guid_to_new, &ib.old_to_new)
    {
        return Some(remapped);
    }
    let fallback_rec = ExportAnchorRecord {
        anchor: anchor.clone(),
        target_guid: None,
    };
    remap_anchor(&fallback_rec, &ib.guid_to_new, &ib.old_to_new)
}

pub(crate) fn record_old_id(
    env: &ParsedIfcEnv<'_>,
    entity_id: u64,
    new_id: NodeId,
    ib: &mut ImportBuilder,
) {
    if let Some(props) = env.props_by_id.get(&entity_id)
        && let Some(pset) = find_pset(props, PSET_AECR_PIG)
        && let Some(raw_id) = get_prop_int(pset, "NodeId")
        && let Ok(old_u64) = u64::try_from(raw_id)
    {
        ib.old_to_new.insert(NodeId(old_u64), new_id);
    }
}
