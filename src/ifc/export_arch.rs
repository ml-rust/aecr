//! Architectural IFC export helpers (`BoxSolid`, `CylinderSolid`, `IfcWall`, openings, `IfcSlab`).

use std::collections::BTreeMap;

use aecr_arch::{DoorSwing, OpeningKind, OpeningSpec, SlabSpec, WallSpec};
use aecr_pig::{ElementGuid, NodeId, PigNode};
use ifcr::schema::IfcModelBuilder;
use ifcr::step::StepValue;

use super::error::AecrIfcError;
use super::export::{ExportCtx, ParentTarget, validate_guid};
use super::export_domain::choose_member_ref_dir;
use super::pset::{
    attach_opening_fill_pset, attach_pig_pset, attach_slab_psets, attach_wall_psets,
};
use super::step_read::{IDENTITY_MAT4, normalize3, transform_point3};

const MIN_EXTENT_TOL: f64 = 1e-9;

pub(crate) fn build_box_placement_and_shape(
    ctx: &mut ExportCtx<'_>,
    node: &PigNode,
    parent: ParentTarget,
    origin: [f64; 3],
    size: [f64; 3],
) -> Result<(u64, u64), AecrIfcError> {
    if size.iter().any(|&v| !v.is_finite() || v <= MIN_EXTENT_TOL) {
        return Err(AecrIfcError::InvalidModel(format!(
            "BoxSolid node {} has non-positive dimensions {:?}",
            node.id, size
        )));
    }
    let pig_mat = pig_node_world_mat(node, &ctx.placements);
    let world_base_center = transform_point3(
        pig_mat,
        [
            origin[0] + 0.5 * size[0],
            origin[1] + 0.5 * size[1],
            origin[2],
        ],
    );
    let (axis, ref_dir) = mat_axes_if_rotated(pig_mat);
    let rel = ctx.rel_loc_unit(world_base_center, parent);
    let pl_id = ctx
        .builder
        .add_local_placement(Some(parent.placement_id), rel, axis, ref_dir)?;
    let prof_id = ctx.builder.add_rectangle_profile(
        Some("BoxProfile"),
        None,
        size[0] * ctx.scale,
        size[1] * ctx.scale,
    )?;
    let solid_id =
        ctx.builder
            .add_extruded_area_solid(prof_id, None, [0.0, 0.0, 1.0], size[2] * ctx.scale)?;
    let shape_id = ctx
        .builder
        .add_product_definition_shape("Body", "SweptSolid", &[solid_id])?;
    Ok((pl_id, shape_id))
}

pub(crate) fn export_box_solid(
    ctx: &mut ExportCtx<'_>,
    node: &PigNode,
    origin: [f64; 3],
    size: [f64; 3],
) -> Result<(), AecrIfcError> {
    let parent = ctx.resolve_parent(node, ctx.building, None);
    let (pl_id, shape_id) = build_box_placement_and_shape(ctx, node, parent, origin, size)?;
    let proxy_id = emit_proxy(ctx, node, pl_id, shape_id, "BoxSolid")?;
    ctx.record_contained(parent.spatial_id, proxy_id);
    Ok(())
}

pub(crate) fn export_cylinder_solid(
    ctx: &mut ExportCtx<'_>,
    node: &PigNode,
    origin: [f64; 3],
    axis: [f64; 3],
    radius: f64,
    height: f64,
) -> Result<(), AecrIfcError> {
    if !radius.is_finite()
        || radius <= MIN_EXTENT_TOL
        || !height.is_finite()
        || height <= MIN_EXTENT_TOL
    {
        return Err(AecrIfcError::InvalidModel(format!(
            "CylinderSolid node {} requires positive finite radius/height",
            node.id
        )));
    }
    let parent = ctx.resolve_parent(node, ctx.building, None);
    let pig_mat = pig_node_world_mat(node, &ctx.placements);
    let world_origin = transform_point3(pig_mat, origin);
    let world_axis = normalize3([
        pig_mat[0] * axis[0] + pig_mat[4] * axis[1] + pig_mat[8] * axis[2],
        pig_mat[1] * axis[0] + pig_mat[5] * axis[1] + pig_mat[9] * axis[2],
        pig_mat[2] * axis[0] + pig_mat[6] * axis[1] + pig_mat[10] * axis[2],
    ])
    .ok_or_else(|| {
        AecrIfcError::InvalidModel(format!("CylinderSolid node {} has zero axis", node.id))
    })?;
    let (axis_opt, ref_opt) = axes_from_z(world_axis);
    let rel = ctx.rel_loc_unit(world_origin, parent);
    let pl_id =
        ctx.builder
            .add_local_placement(Some(parent.placement_id), rel, axis_opt, ref_opt)?;
    let prof_id = ctx.builder.document_mut().add_simple(
        "IFCCIRCLEPROFILEDEF",
        vec![
            StepValue::Enum("AREA".to_owned()),
            StepValue::String("CylinderProfile".to_owned()),
            StepValue::Null,
            StepValue::Real(radius * ctx.scale),
        ],
    )?;
    let solid_id =
        ctx.builder
            .add_extruded_area_solid(prof_id, None, [0.0, 0.0, 1.0], height * ctx.scale)?;
    let shape_id = ctx
        .builder
        .add_product_definition_shape("Body", "SweptSolid", &[solid_id])?;
    let proxy_id = emit_proxy(ctx, node, pl_id, shape_id, "CylinderSolid")?;
    ctx.record_contained(parent.spatial_id, proxy_id);
    Ok(())
}

fn emit_proxy(
    ctx: &mut ExportCtx<'_>,
    node: &PigNode,
    pl_id: u64,
    shape_id: u64,
    element_kind: &str,
) -> Result<u64, AecrIfcError> {
    let guid_str = validate_guid(&node.guid)?;
    let proxy_id = ctx.builder.document_mut().add_simple(
        "IFCBUILDINGELEMENTPROXY",
        vec![
            StepValue::String(guid_str),
            StepValue::Null,
            StepValue::String(node.name.clone()),
            StepValue::Null,
            StepValue::Null,
            StepValue::EntityRef(pl_id),
            StepValue::EntityRef(shape_id),
            StepValue::String(format!("NODE:{}", node.id.0)),
            StepValue::Enum("NOTDEFINED".to_owned()),
        ],
    )?;
    if ctx.cfg.embed_pig_pset {
        attach_pig_pset(
            &mut ctx.builder,
            proxy_id,
            node,
            ctx.snapshot,
            element_kind,
            None,
        )?;
    }
    Ok(proxy_id)
}

pub(crate) fn export_wall(
    ctx: &mut ExportCtx<'_>,
    node: &PigNode,
    wall: &WallSpec,
) -> Result<(), AecrIfcError> {
    wall.validate()?;
    let parent = ctx.resolve_parent(node, ctx.building, Some(&wall.base_anchor));
    let dx = wall.end[0] - wall.start[0];
    let dy = wall.end[1] - wall.start[1];
    let len_m = dx.hypot(dy);
    let ux = dx / len_m;
    let uy = dy / len_m;
    let thick_m = wall.assembly.total_thickness_m();

    let rel = ctx.rel_loc_unit(
        [wall.start[0], wall.start[1], wall.base_elevation_m],
        parent,
    );
    let wall_pl = ctx.builder.add_local_placement(
        Some(parent.placement_id),
        rel,
        Some([0.0, 0.0, 1.0]),
        Some([ux, uy, 0.0]),
    )?;

    let len_u = len_m * ctx.scale;
    let pos2_id = ctx
        .builder
        .document_mut()
        .intern_axis2_placement_2d([0.5 * len_u, 0.0], None)?;
    let prof_id = ctx.builder.add_rectangle_profile(
        Some("WallProfile"),
        Some(pos2_id),
        len_u,
        thick_m * ctx.scale,
    )?;
    let solid_id = ctx.builder.add_extruded_area_solid(
        prof_id,
        None,
        [0.0, 0.0, 1.0],
        wall.height_m * ctx.scale,
    )?;

    let shape_id = emit_wall_shape(&mut ctx.builder, len_u, solid_id)?;
    let guid_str = validate_guid(&node.guid)?;
    let wall_id = ctx.builder.document_mut().add_simple(
        "IFCWALL",
        vec![
            StepValue::String(guid_str),
            StepValue::Null,
            StepValue::String(wall.id.clone()),
            StepValue::Null,
            StepValue::String(wall.assembly.name.clone()),
            StepValue::EntityRef(wall_pl),
            StepValue::EntityRef(shape_id),
            StepValue::String(wall.id.clone()),
            StepValue::Enum("SOLIDWALL".to_owned()),
        ],
    )?;

    attach_wall_psets(&mut ctx.builder, wall_id, wall, ctx.scale)?;
    if ctx.cfg.embed_pig_pset {
        attach_pig_pset(
            &mut ctx.builder,
            wall_id,
            node,
            ctx.snapshot,
            "WallSpec",
            None,
        )?;
    }
    ctx.record_contained(parent.spatial_id, wall_id);

    for opening in &wall.openings {
        export_wall_opening(ctx, parent, wall_id, wall_pl, thick_m, opening)?;
    }
    Ok(())
}

fn emit_wall_shape(
    builder: &mut IfcModelBuilder,
    len_u: f64,
    solid_id: u64,
) -> Result<u64, AecrIfcError> {
    let p0 = builder.document_mut().intern_point2([0.0, 0.0])?;
    let p1 = builder.document_mut().intern_point2([len_u, 0.0])?;
    let axis_poly = builder.document_mut().add_simple(
        "IFCPOLYLINE",
        vec![StepValue::List(vec![
            StepValue::EntityRef(p0),
            StepValue::EntityRef(p1),
        ])],
    )?;
    let geom_ctx = builder.geometric_context_id();
    let body_ctx = builder.body_subcontext_id();
    let axis_repr = builder.document_mut().add_simple(
        "IFCSHAPEREPRESENTATION",
        vec![
            StepValue::EntityRef(geom_ctx),
            StepValue::String("Axis".to_owned()),
            StepValue::String("Curve2D".to_owned()),
            StepValue::List(vec![StepValue::EntityRef(axis_poly)]),
        ],
    )?;
    let body_repr = builder.document_mut().add_simple(
        "IFCSHAPEREPRESENTATION",
        vec![
            StepValue::EntityRef(body_ctx),
            StepValue::String("Body".to_owned()),
            StepValue::String("SweptSolid".to_owned()),
            StepValue::List(vec![StepValue::EntityRef(solid_id)]),
        ],
    )?;
    Ok(builder.document_mut().add_simple(
        "IFCPRODUCTDEFINITIONSHAPE",
        vec![
            StepValue::Null,
            StepValue::Null,
            StepValue::List(vec![
                StepValue::EntityRef(axis_repr),
                StepValue::EntityRef(body_repr),
            ]),
        ],
    )?)
}

fn export_wall_opening(
    ctx: &mut ExportCtx<'_>,
    parent: ParentTarget,
    wall_id: u64,
    wall_pl: u64,
    wall_thick_m: f64,
    opening: &OpeningSpec,
) -> Result<(), AecrIfcError> {
    let open_h_m = opening.head_m - opening.sill_m;
    let width_u = opening.width_m * ctx.scale;
    let height_u = open_h_m * ctx.scale;
    let op_pl = ctx.builder.add_local_placement(
        Some(wall_pl),
        [
            opening.offset_along_m * ctx.scale,
            0.0,
            opening.sill_m * ctx.scale,
        ],
        None,
        None,
    )?;
    let pos2_id = ctx
        .builder
        .document_mut()
        .intern_axis2_placement_2d([0.5 * width_u, 0.0], None)?;

    let void_prof = ctx.builder.add_rectangle_profile(
        Some("OpeningProfile"),
        Some(pos2_id),
        width_u,
        (wall_thick_m + 0.02) * ctx.scale,
    )?;
    let void_solid =
        ctx.builder
            .add_extruded_area_solid(void_prof, None, [0.0, 0.0, 1.0], height_u)?;
    let void_shape =
        ctx.builder
            .add_product_definition_shape("Body", "SweptSolid", &[void_solid])?;
    let void_guid = validate_guid(&ElementGuid::from_seed(
        format!("opening-void:{}", opening.guid.as_str()).as_bytes(),
    ))?;
    let opening_id = ctx.builder.document_mut().add_simple(
        "IFCOPENINGELEMENT",
        vec![
            StepValue::String(void_guid),
            StepValue::Null,
            StepValue::String(opening.id.clone()),
            StepValue::Null,
            StepValue::Null,
            StepValue::EntityRef(op_pl),
            StepValue::EntityRef(void_shape),
            StepValue::String(opening.id.clone()),
            StepValue::Enum("OPENING".to_owned()),
        ],
    )?;
    let _ = ctx.builder.add_rel_voids_element(wall_id, opening_id)?;

    let fill_prof = ctx.builder.add_rectangle_profile(
        Some("OpeningFillProfile"),
        Some(pos2_id),
        width_u,
        opening.frame_depth_m.max(0.02) * ctx.scale,
    )?;
    let fill_solid =
        ctx.builder
            .add_extruded_area_solid(fill_prof, None, [0.0, 0.0, 1.0], height_u)?;
    let fill_shape =
        ctx.builder
            .add_product_definition_shape("Body", "SweptSolid", &[fill_solid])?;

    let fill_guid = validate_guid(&opening.guid)?;
    let (entity_type, predefined, style_enum) = match &opening.kind {
        OpeningKind::Door { swing, .. } => ("IFCDOOR", "DOOR", door_swing_to_ifc(*swing)),
        OpeningKind::Window { .. } => ("IFCWINDOW", "WINDOW", "SINGLE_PANEL"),
        OpeningKind::Skylight => ("IFCWINDOW", "SKYLIGHT", "SINGLE_PANEL"),
    };
    let fill_id = ctx.builder.document_mut().add_simple(
        entity_type,
        vec![
            StepValue::String(fill_guid),
            StepValue::Null,
            StepValue::String(opening.id.clone()),
            StepValue::Null,
            StepValue::Null,
            StepValue::EntityRef(op_pl),
            StepValue::EntityRef(fill_shape),
            StepValue::String(opening.id.clone()),
            StepValue::Real(height_u),
            StepValue::Real(width_u),
            StepValue::Enum(predefined.to_owned()),
            StepValue::Enum(style_enum.to_owned()),
            StepValue::Null,
        ],
    )?;
    let _ = ctx.builder.add_rel_fills_element(opening_id, fill_id)?;
    attach_opening_fill_pset(&mut ctx.builder, fill_id, &opening.id, &opening.kind)?;
    ctx.record_contained(parent.spatial_id, fill_id);
    Ok(())
}

pub(crate) fn export_slab(
    ctx: &mut ExportCtx<'_>,
    node: &PigNode,
    slab: &SlabSpec,
) -> Result<(), AecrIfcError> {
    slab.validate()?;
    let parent = ctx.resolve_parent(node, ctx.building, Some(&slab.level_anchor));
    let z_soffit_m = slab.elevation_m - slab.thickness_m;
    let rel_z_u = (z_soffit_m - ctx.shift[2] - parent.origin_shifted_m[2]) * ctx.scale;
    let slab_pl = ctx.builder.add_local_placement(
        Some(parent.placement_id),
        [0.0, 0.0, rel_z_u],
        None,
        None,
    )?;

    let pts_2d: Vec<[f64; 2]> = slab
        .boundary_2d
        .iter()
        .map(|&[x, y]| {
            [
                (x - ctx.shift[0] - parent.origin_shifted_m[0]) * ctx.scale,
                (y - ctx.shift[1] - parent.origin_shifted_m[1]) * ctx.scale,
            ]
        })
        .collect();
    let prof_id = ctx
        .builder
        .add_arbitrary_closed_profile(Some("SlabProfile"), &pts_2d)?;
    let solid_id = ctx.builder.add_extruded_area_solid(
        prof_id,
        None,
        [0.0, 0.0, 1.0],
        slab.thickness_m * ctx.scale,
    )?;
    let shape_id = ctx
        .builder
        .add_product_definition_shape("Body", "SweptSolid", &[solid_id])?;

    let guid_str = validate_guid(&node.guid)?;
    let slab_id = ctx.builder.document_mut().add_simple(
        "IFCSLAB",
        vec![
            StepValue::String(guid_str),
            StepValue::Null,
            StepValue::String(slab.id.clone()),
            StepValue::Null,
            StepValue::Null,
            StepValue::EntityRef(slab_pl),
            StepValue::EntityRef(shape_id),
            StepValue::String(slab.id.clone()),
            StepValue::Enum("FLOOR".to_owned()),
        ],
    )?;
    attach_slab_psets(&mut ctx.builder, slab_id, slab, ctx.scale)?;
    if ctx.cfg.embed_pig_pset {
        attach_pig_pset(
            &mut ctx.builder,
            slab_id,
            node,
            ctx.snapshot,
            "SlabSpec",
            None,
        )?;
    }
    ctx.record_contained(parent.spatial_id, slab_id);

    for (idx, void) in slab.voids.iter().enumerate() {
        let void_pts: Vec<[f64; 2]> = void
            .polygon_2d
            .iter()
            .map(|&[x, y]| {
                [
                    (x - ctx.shift[0] - parent.origin_shifted_m[0]) * ctx.scale,
                    (y - ctx.shift[1] - parent.origin_shifted_m[1]) * ctx.scale,
                ]
            })
            .collect();
        let void_pl = ctx.builder.add_local_placement(
            Some(slab_pl),
            [0.0, 0.0, -0.01 * ctx.scale],
            None,
            None,
        )?;
        let v_prof = ctx
            .builder
            .add_arbitrary_closed_profile(Some(&void.id), &void_pts)?;
        let v_solid = ctx.builder.add_extruded_area_solid(
            v_prof,
            None,
            [0.0, 0.0, 1.0],
            (slab.thickness_m + 0.02) * ctx.scale,
        )?;
        let v_shape = ctx
            .builder
            .add_product_definition_shape("Body", "SweptSolid", &[v_solid])?;
        let v_guid = validate_guid(&ElementGuid::from_seed(
            format!("slab-void:{}:{idx}", node.guid.as_str()).as_bytes(),
        ))?;
        let open_id = ctx.builder.document_mut().add_simple(
            "IFCOPENINGELEMENT",
            vec![
                StepValue::String(v_guid),
                StepValue::Null,
                StepValue::String(void.id.clone()),
                StepValue::Null,
                StepValue::Null,
                StepValue::EntityRef(void_pl),
                StepValue::EntityRef(v_shape),
                StepValue::String(void.id.clone()),
                StepValue::Enum("OPENING".to_owned()),
            ],
        )?;
        let _ = ctx.builder.add_rel_voids_element(slab_id, open_id)?;
    }
    Ok(())
}

pub(crate) fn pig_node_world_mat(
    node: &PigNode,
    placements: &BTreeMap<NodeId, [f64; 16]>,
) -> [f64; 16] {
    node.inputs
        .iter()
        .find_map(|id| placements.get(id).copied())
        .unwrap_or(IDENTITY_MAT4)
}

pub(crate) fn mat_axes_if_rotated(m: [f64; 16]) -> (Option<[f64; 3]>, Option<[f64; 3]>) {
    let near_ident = (m[0] - 1.0).abs() < 1e-12
        && m[1].abs() < 1e-12
        && m[2].abs() < 1e-12
        && m[4].abs() < 1e-12
        && (m[5] - 1.0).abs() < 1e-12
        && m[6].abs() < 1e-12
        && m[8].abs() < 1e-12
        && m[9].abs() < 1e-12
        && (m[10] - 1.0).abs() < 1e-12;
    if near_ident {
        (None, None)
    } else {
        (
            normalize3([m[8], m[9], m[10]]),
            normalize3([m[0], m[1], m[2]]),
        )
    }
}

fn axes_from_z(z: [f64; 3]) -> (Option<[f64; 3]>, Option<[f64; 3]>) {
    if z[0].abs() < 1e-12 && z[1].abs() < 1e-12 && (z[2] - 1.0).abs() < 1e-12 {
        (None, None)
    } else {
        (Some(z), Some(choose_member_ref_dir(z, None)))
    }
}

const fn door_swing_to_ifc(swing: DoorSwing) -> &'static str {
    match swing {
        DoorSwing::LeftIn | DoorSwing::LeftOut => "SINGLE_SWING_LEFT",
        DoorSwing::RightIn | DoorSwing::RightOut => "SINGLE_SWING_RIGHT",
        DoorSwing::Double => "DOUBLE_DOOR_SINGLE_SWING",
        DoorSwing::Sliding => "SLIDING_TO_LEFT",
    }
}
