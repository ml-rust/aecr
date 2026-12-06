//! Domain-specific IFC export helpers for stairs, roofs, and structural members.

use std::collections::{BTreeMap, HashMap};

use aecr_arch::{RoofProfile, RoofSpec, StairSpec};
use aecr_pig::physics::resolve_node_position;
use aecr_pig::{NodeId, NodePayload, PigNode, PigPhysicsSpec, PigSnapshot, parse_physics_spec};
use cadr::brep::{BrepModel, SolidId};
use cadr::hlr::tessellate_solid_occluders;
use ifcr::schema::IfcModelBuilder;
use ifcr::step::StepValue;

use super::error::AecrIfcError;
use super::export::{ExportCtx, HostMemberTarget, validate_guid};
use super::pset::{
    ExportMemberEndpoints, attach_member_pset, attach_pig_pset, attach_roof_pset, attach_stair_pset,
};
use super::step_read::{cross3, dot3, mul_mat4, normalize3};

const BREP_CHORD_TOL_M: f64 = 0.01;
const MIN_SECTION_TOL: f64 = 1e-9;

pub(crate) fn export_stair(
    ctx: &mut ExportCtx<'_>,
    node: &PigNode,
    stair: &StairSpec,
) -> Result<(), AecrIfcError> {
    let (brep, solids) = stair.build_brep()?;
    let parent = ctx.resolve_parent(node, ctx.building, None);
    let base_z_m = stair.flights.first().map_or(0.0, |f| f.origin[2]);
    let rel_z_u = (base_z_m - ctx.shift[2] - parent.origin_shifted_m[2]) * ctx.scale;
    let stair_pl = ctx.builder.add_local_placement(
        Some(parent.placement_id),
        [0.0, 0.0, rel_z_u],
        None,
        None,
    )?;
    let vertex_offset = [
        ctx.shift[0] + parent.origin_shifted_m[0],
        ctx.shift[1] + parent.origin_shifted_m[1],
        base_z_m,
    ];
    let shape_id = tessellate_brep_to_shape(
        &mut ctx.builder,
        &brep,
        &solids,
        vertex_offset,
        ctx.scale,
        true,
    )?;
    let predefined = if stair.flights.len() > 1 {
        "USERDEFINED"
    } else {
        "STRAIGHT_RUN_STAIR"
    };
    let guid_str = validate_guid(&node.guid)?;
    let stair_id = ctx.builder.document_mut().add_simple(
        "IFCSTAIR",
        vec![
            StepValue::String(guid_str),
            StepValue::Null,
            StepValue::String(stair.id.clone()),
            StepValue::Null,
            StepValue::Null,
            StepValue::EntityRef(stair_pl),
            StepValue::EntityRef(shape_id),
            StepValue::String(stair.id.clone()),
            StepValue::Enum(predefined.to_owned()),
        ],
    )?;
    attach_stair_pset(&mut ctx.builder, stair_id, stair, ctx.scale)?;
    if ctx.cfg.embed_pig_pset {
        attach_pig_pset(
            &mut ctx.builder,
            stair_id,
            node,
            ctx.snapshot,
            "StairSpec",
            None,
        )?;
    }
    ctx.record_contained(parent.spatial_id, stair_id);
    Ok(())
}

pub(crate) fn export_roof(
    ctx: &mut ExportCtx<'_>,
    node: &PigNode,
    roof: &RoofSpec,
) -> Result<(), AecrIfcError> {
    let (brep, solids) = roof.build_brep()?;
    let parent = ctx.resolve_parent(node, ctx.building, None);
    let rel_z_u = (roof.eave_elevation_m - ctx.shift[2] - parent.origin_shifted_m[2]) * ctx.scale;
    let roof_pl = ctx.builder.add_local_placement(
        Some(parent.placement_id),
        [0.0, 0.0, rel_z_u],
        None,
        None,
    )?;
    let vertex_offset = [
        ctx.shift[0] + parent.origin_shifted_m[0],
        ctx.shift[1] + parent.origin_shifted_m[1],
        roof.eave_elevation_m,
    ];
    let shape_id = tessellate_brep_to_shape(
        &mut ctx.builder,
        &brep,
        &solids,
        vertex_offset,
        ctx.scale,
        true,
    )?;
    let predefined = match roof.profile {
        RoofProfile::Flat { .. } => "FLAT_ROOF",
        RoofProfile::MonoPitch { .. } => "SHED_ROOF",
        RoofProfile::Gable { .. } => "GABLE_ROOF",
    };
    let guid_str = validate_guid(&node.guid)?;
    let roof_id = ctx.builder.document_mut().add_simple(
        "IFCROOF",
        vec![
            StepValue::String(guid_str),
            StepValue::Null,
            StepValue::String(roof.id.clone()),
            StepValue::Null,
            StepValue::Null,
            StepValue::EntityRef(roof_pl),
            StepValue::EntityRef(shape_id),
            StepValue::String(roof.id.clone()),
            StepValue::Enum(predefined.to_owned()),
        ],
    )?;
    attach_roof_pset(&mut ctx.builder, roof_id, roof)?;
    if ctx.cfg.embed_pig_pset {
        attach_pig_pset(
            &mut ctx.builder,
            roof_id,
            node,
            ctx.snapshot,
            "RoofSpec",
            None,
        )?;
    }
    ctx.record_contained(parent.spatial_id, roof_id);
    Ok(())
}

pub(crate) fn export_physics_element(
    ctx: &mut ExportCtx<'_>,
    node: &PigNode,
    physics: &PigPhysicsSpec,
) -> Result<(), AecrIfcError> {
    let (is_column, start_node, end_node, section, ref_vector) = match physics {
        PigPhysicsSpec::StructuralColumn {
            start_node,
            end_node,
            section,
            ref_vector,
            ..
        } => (true, *start_node, *end_node, section, *ref_vector),
        PigPhysicsSpec::StructuralBeam {
            start_node,
            end_node,
            section,
            ref_vector,
            ..
        } => (false, *start_node, *end_node, section, *ref_vector),
        _ => return Ok(()),
    };

    let n0 = ctx
        .snapshot
        .nodes
        .get(&start_node)
        .ok_or(aecr_pig::PigError::NodeNotFound(start_node))?;
    let n1 = ctx
        .snapshot
        .nodes
        .get(&end_node)
        .ok_or(aecr_pig::PigError::NodeNotFound(end_node))?;
    let p0 = resolve_node_position(ctx.snapshot, n0, extract_node_coords(n0)?)?;
    let p1 = resolve_node_position(ctx.snapshot, n1, extract_node_coords(n1)?)?;
    let chord = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
    let len_m = (chord[0] * chord[0] + chord[1] * chord[1] + chord[2] * chord[2]).sqrt();
    if !len_m.is_finite() || len_m <= 1e-6 {
        return Err(AecrIfcError::InvalidModel(format!(
            "structural member {} has degenerate length {len_m}",
            node.id
        )));
    }
    let z_dir = normalize3(chord).ok_or_else(|| {
        AecrIfcError::InvalidModel(format!("structural member {} zero axis", node.id))
    })?;
    let x_dir = choose_member_ref_dir(z_dir, ref_vector);

    let parent = ctx.resolve_parent(node, ctx.building, None);
    let rel = ctx.rel_loc_unit(p0, parent);
    let member_pl = ctx.builder.add_local_placement(
        Some(parent.placement_id),
        rel,
        Some(z_dir),
        Some(x_dir),
    )?;
    let prof_id = build_section_profile(&mut ctx.builder, section, ctx.scale)?;
    let solid_id =
        ctx.builder
            .add_extruded_area_solid(prof_id, None, [0.0, 0.0, 1.0], len_m * ctx.scale)?;
    let shape_id = ctx
        .builder
        .add_product_definition_shape("Body", "SweptSolid", &[solid_id])?;

    let (entity_type, predefined, kind_tag) = if is_column {
        ("IFCCOLUMN", "COLUMN", "StructuralColumn")
    } else {
        ("IFCBEAM", "BEAM", "StructuralBeam")
    };
    let guid_str = validate_guid(&node.guid)?;
    let member_id = ctx.builder.document_mut().add_simple(
        entity_type,
        vec![
            StepValue::String(guid_str),
            StepValue::Null,
            StepValue::String(node.name.clone()),
            StepValue::Null,
            StepValue::Null,
            StepValue::EntityRef(member_pl),
            StepValue::EntityRef(shape_id),
            StepValue::String(node.name.clone()),
            StepValue::Enum(predefined.to_owned()),
        ],
    )?;
    attach_member_pset(
        &mut ctx.builder,
        member_id,
        is_column,
        &node.name,
        len_m,
        ctx.scale,
    )?;

    if ctx.cfg.embed_pig_pset {
        let ep = ExportMemberEndpoints {
            p0,
            p1,
            start_guid: n0.guid.clone(),
            end_guid: n1.guid.clone(),
            start_name: n0.name.clone(),
            end_name: n1.name.clone(),
            start_node_json: serde_json::to_string(&n0.payload)?,
            end_node_json: serde_json::to_string(&n1.payload)?,
        };
        attach_pig_pset(
            &mut ctx.builder,
            member_id,
            node,
            ctx.snapshot,
            kind_tag,
            Some(&ep),
        )?;
    }
    ctx.record_contained(parent.spatial_id, member_id);
    ctx.structural_hosts.insert(
        node.id,
        HostMemberTarget {
            entity_id: member_id,
            placement_id: member_pl,
            name: node.name.clone(),
        },
    );
    Ok(())
}

pub(crate) fn eval_pig_placements(
    snapshot: &PigSnapshot,
) -> Result<BTreeMap<NodeId, [f64; 16]>, AecrIfcError> {
    let mut locals: BTreeMap<NodeId, (Option<NodeId>, [[f64; 4]; 4])> = BTreeMap::new();
    for (&id, node) in &snapshot.nodes {
        if let NodePayload::Placement { parent, matrix } = node.payload {
            locals.insert(id, (parent, matrix));
        }
    }
    let mut out = BTreeMap::new();
    let mut visiting = Vec::new();
    for &id in locals.keys() {
        let _ = resolve_placement(id, &locals, &mut visiting, &mut out)?;
    }
    Ok(out)
}

pub(crate) fn choose_member_ref_dir(z_dir: [f64; 3], hint: Option<[f64; 3]>) -> [f64; 3] {
    let candidate = if let Some(h) = hint {
        h
    } else if z_dir[0].hypot(z_dir[1]) > 1e-6 {
        cross3([0.0, 0.0, 1.0], z_dir)
    } else {
        [1.0, 0.0, 0.0]
    };
    let d = dot3(candidate, z_dir);
    let perp = [
        candidate[0] - d * z_dir[0],
        candidate[1] - d * z_dir[1],
        candidate[2] - d * z_dir[2],
    ];
    if let Some(unit) = normalize3(perp) {
        return unit;
    }
    let fallback = if z_dir[0].abs() < 0.9 {
        [1.0, 0.0, 0.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    let df = dot3(fallback, z_dir);
    normalize3([
        fallback[0] - df * z_dir[0],
        fallback[1] - df * z_dir[1],
        fallback[2] - df * z_dir[2],
    ])
    .unwrap_or([1.0, 0.0, 0.0])
}

fn tessellate_brep_to_shape(
    builder: &mut IfcModelBuilder,
    model: &BrepModel,
    solids: &[SolidId],
    vertex_offset_m: [f64; 3],
    scale: f64,
    closed: bool,
) -> Result<u64, AecrIfcError> {
    let mut vert_map: HashMap<[u64; 3], u32> = HashMap::new();
    let mut vertices: Vec<[f64; 3]> = Vec::new();
    let mut triangles: Vec<[u32; 3]> = Vec::new();

    for &sid in solids {
        let tris = tessellate_solid_occluders(model, sid, BREP_CHORD_TOL_M, None)?;
        for tri in tris {
            let mut idx = [0_u32; 3];
            for (slot, &p) in idx.iter_mut().zip([tri.v0, tri.v1, tri.v2].iter()) {
                let scaled = [
                    clean_zero((p[0] - vertex_offset_m[0]) * scale),
                    clean_zero((p[1] - vertex_offset_m[1]) * scale),
                    clean_zero((p[2] - vertex_offset_m[2]) * scale),
                ];
                let key = [
                    scaled[0].to_bits(),
                    scaled[1].to_bits(),
                    scaled[2].to_bits(),
                ];
                if let Some(&existing) = vert_map.get(&key) {
                    *slot = existing;
                } else {
                    let next_idx = u32::try_from(vertices.len()).map_err(|_| {
                        AecrIfcError::InvalidModel(
                            "tessellated mesh exceeds u32 vertices".to_owned(),
                        )
                    })?;
                    vert_map.insert(key, next_idx);
                    vertices.push(scaled);
                    *slot = next_idx;
                }
            }
            if idx[0] != idx[1] && idx[1] != idx[2] && idx[2] != idx[0] {
                triangles.push(idx);
            }
        }
    }

    let tfs_id = builder.add_triangulated_face_set(&vertices, &triangles, Some(closed))?;
    Ok(builder.add_product_definition_shape("Body", "Tessellation", &[tfs_id])?)
}

fn build_section_profile(
    builder: &mut IfcModelBuilder,
    section: &aecr_pig::physics::schema::StructuralSectionSpec,
    scale: f64,
) -> Result<u64, AecrIfcError> {
    use aecr_pig::physics::schema::StructuralSectionSpec;
    match section {
        StructuralSectionSpec::Rectangular { width_m, depth_m } => Ok(builder
            .add_rectangle_profile(
                Some("RectSection"),
                None,
                *width_m * scale,
                *depth_m * scale,
            )?),
        StructuralSectionSpec::Circular { diameter_m } => {
            if !diameter_m.is_finite() || *diameter_m <= MIN_SECTION_TOL {
                return Err(AecrIfcError::InvalidModel(
                    "circular section diameter must be positive".to_owned(),
                ));
            }
            Ok(builder.document_mut().add_simple(
                "IFCCIRCLEPROFILEDEF",
                vec![
                    StepValue::Enum("AREA".to_owned()),
                    StepValue::String("CircSection".to_owned()),
                    StepValue::Null,
                    StepValue::Real(0.5 * *diameter_m * scale),
                ],
            )?)
        }
        StructuralSectionSpec::ISection {
            depth_m,
            flange_width_m,
            flange_thick_m,
            web_thick_m,
        } => Ok(builder.document_mut().add_simple(
            "IFCISHAPEPROFILEDEF",
            vec![
                StepValue::Enum("AREA".to_owned()),
                StepValue::String("ISection".to_owned()),
                StepValue::Null,
                StepValue::Real(*flange_width_m * scale),
                StepValue::Real(*depth_m * scale),
                StepValue::Real(*web_thick_m * scale),
                StepValue::Real(*flange_thick_m * scale),
                StepValue::Null,
                StepValue::Null,
                StepValue::Null,
            ],
        )?),
        StructuralSectionSpec::Beam { section } => {
            let val = serde_json::to_value(section)?;
            let area = val
                .get("area")
                .or_else(|| val.get("area_m2"))
                .and_then(|v| v.as_f64())
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(0.04);
            let side = area.sqrt();
            Ok(builder.add_rectangle_profile(
                Some("BeamRectFallback"),
                None,
                side * scale,
                side * scale,
            )?)
        }
    }
}

fn resolve_placement(
    id: NodeId,
    locals: &BTreeMap<NodeId, (Option<NodeId>, [[f64; 4]; 4])>,
    visiting: &mut Vec<NodeId>,
    resolved: &mut BTreeMap<NodeId, [f64; 16]>,
) -> Result<[f64; 16], AecrIfcError> {
    if let Some(&mat) = resolved.get(&id) {
        return Ok(mat);
    }
    let &(parent_opt, mat4) = locals
        .get(&id)
        .ok_or(aecr_pig::PigError::NodeNotFound(id))?;
    if visiting.contains(&id) {
        return Err(aecr_pig::PigError::CycleDetected { from: id, to: id }.into());
    }
    visiting.push(id);
    let local_flat = [
        mat4[0][0], mat4[0][1], mat4[0][2], mat4[0][3], //
        mat4[1][0], mat4[1][1], mat4[1][2], mat4[1][3], //
        mat4[2][0], mat4[2][1], mat4[2][2], mat4[2][3], //
        mat4[3][0], mat4[3][1], mat4[3][2], mat4[3][3],
    ];
    let world = match parent_opt {
        None => local_flat,
        Some(pid) => mul_mat4(
            resolve_placement(pid, locals, visiting, resolved)?,
            local_flat,
        ),
    };
    visiting.pop();
    resolved.insert(id, world);
    Ok(world)
}

fn extract_node_coords(node: &PigNode) -> Result<Option<[f64; 3]>, AecrIfcError> {
    if let Some(PigPhysicsSpec::StructuralNode { coords_m, .. }) = parse_physics_spec(node)? {
        return Ok(coords_m);
    }
    Ok(None)
}

#[inline]
const fn clean_zero(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}
