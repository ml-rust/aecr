//! Civil engineering IFC export helpers (`Alignment3D` and `TinSurface`) and domain detection.

use aecr_arch::{RoofSpec, SlabSpec, StairSpec, WallSpec};
use aecr_civil::{Alignment3D, TinSurface};
use aecr_cost::rebar_cage::RebarCage3D;
use aecr_pig::PigNode;
use ifcr::step::StepValue;

use super::error::AecrIfcError;
use super::export::{ExportCtx, validate_guid};
use super::pset::attach_pig_pset;

pub(crate) enum CustomDomain {
    Wall(Box<WallSpec>),
    Slab(SlabSpec),
    Stair(StairSpec),
    Roof(RoofSpec),
    Alignment(Alignment3D),
    Tin(TinSurface),
    RebarCage(Box<RebarCage3D>),
}

pub(crate) fn export_alignment(
    ctx: &mut ExportCtx<'_>,
    node: &PigNode,
    align: &Alignment3D,
) -> Result<(), AecrIfcError> {
    let total_m = align.total_length_m();
    if !total_m.is_finite() || total_m <= 0.0 {
        return Err(AecrIfcError::InvalidModel(format!(
            "alignment node {} length must be positive",
            node.id
        )));
    }
    let parent = ctx.resolve_parent(node, ctx.site, None);
    let align_pl =
        ctx.builder
            .add_local_placement(Some(parent.placement_id), [0.0, 0.0, 0.0], None, None)?;

    let n_seg = ((total_m / 2.0).ceil() as usize).clamp(8, 256);
    let mut coord_list = Vec::with_capacity(n_seg + 1);
    for i in 0..=n_seg {
        let ch = (i as f64 / n_seg as f64) * total_m;
        let sample = align.sample_at(ch)?;
        coord_list.push(StepValue::List(vec![
            StepValue::Real(
                (sample.east_m - ctx.shift[0] - parent.origin_shifted_m[0]) * ctx.scale,
            ),
            StepValue::Real(
                (sample.north_m - ctx.shift[1] - parent.origin_shifted_m[1]) * ctx.scale,
            ),
            StepValue::Real(
                (sample.elev_m - ctx.shift[2] - parent.origin_shifted_m[2]) * ctx.scale,
            ),
        ]));
    }
    let pts_id = ctx
        .builder
        .document_mut()
        .add_simple("IFCCARTESIANPOINTLIST3D", vec![StepValue::List(coord_list)])?;
    let curve_id = ctx.builder.document_mut().add_simple(
        "IFCINDEXEDPOLYCURVE",
        vec![
            StepValue::EntityRef(pts_id),
            StepValue::Null,
            StepValue::Enum("F".to_owned()),
        ],
    )?;
    let geom_ctx = ctx.builder.geometric_context_id();
    let axis_repr = ctx.builder.document_mut().add_simple(
        "IFCSHAPEREPRESENTATION",
        vec![
            StepValue::EntityRef(geom_ctx),
            StepValue::String("Axis".to_owned()),
            StepValue::String("Curve3D".to_owned()),
            StepValue::List(vec![StepValue::EntityRef(curve_id)]),
        ],
    )?;
    let shape_id = ctx.builder.document_mut().add_simple(
        "IFCPRODUCTDEFINITIONSHAPE",
        vec![
            StepValue::Null,
            StepValue::Null,
            StepValue::List(vec![StepValue::EntityRef(axis_repr)]),
        ],
    )?;

    let guid_str = validate_guid(&node.guid)?;
    let align_id = ctx.builder.document_mut().add_simple(
        "IFCALIGNMENT",
        vec![
            StepValue::String(guid_str),
            StepValue::Null,
            StepValue::String(node.name.clone()),
            StepValue::Null,
            StepValue::Null,
            StepValue::EntityRef(align_pl),
            StepValue::EntityRef(shape_id),
            StepValue::Enum("USERDEFINED".to_owned()),
        ],
    )?;
    if ctx.cfg.embed_pig_pset {
        attach_pig_pset(
            &mut ctx.builder,
            align_id,
            node,
            ctx.snapshot,
            "Alignment3D",
            None,
        )?;
    }
    ctx.record_contained(parent.spatial_id, align_id);
    Ok(())
}

pub(crate) fn export_tin(
    ctx: &mut ExportCtx<'_>,
    node: &PigNode,
    tin: &TinSurface,
) -> Result<(), AecrIfcError> {
    if tin.vertices.len() < 3 || tin.triangles.is_empty() {
        return Err(AecrIfcError::InvalidModel(format!(
            "TinSurface node {} has empty mesh",
            node.id
        )));
    }
    let parent = ctx.resolve_parent(node, ctx.site, None);
    let tin_pl =
        ctx.builder
            .add_local_placement(Some(parent.placement_id), [0.0, 0.0, 0.0], None, None)?;

    let verts: Vec<[f64; 3]> = tin
        .vertices
        .iter()
        .map(|&v| {
            [
                (v[0] - ctx.shift[0] - parent.origin_shifted_m[0]) * ctx.scale,
                (v[1] - ctx.shift[1] - parent.origin_shifted_m[1]) * ctx.scale,
                (v[2] - ctx.shift[2] - parent.origin_shifted_m[2]) * ctx.scale,
            ]
        })
        .collect();
    let mut tris = Vec::with_capacity(tin.triangles.len());
    for &[a, b, c] in &tin.triangles {
        tris.push([
            u32::try_from(a).map_err(|_| {
                AecrIfcError::InvalidModel("TIN vertex index exceeds u32".to_owned())
            })?,
            u32::try_from(b).map_err(|_| {
                AecrIfcError::InvalidModel("TIN vertex index exceeds u32".to_owned())
            })?,
            u32::try_from(c).map_err(|_| {
                AecrIfcError::InvalidModel("TIN vertex index exceeds u32".to_owned())
            })?,
        ]);
    }
    let tfs_id = ctx
        .builder
        .add_triangulated_face_set(&verts, &tris, Some(false))?;
    let shape_id = ctx
        .builder
        .add_product_definition_shape("Body", "Tessellation", &[tfs_id])?;

    let guid_str = validate_guid(&node.guid)?;
    let geo_id = ctx.builder.document_mut().add_simple(
        "IFCGEOGRAPHICELEMENT",
        vec![
            StepValue::String(guid_str),
            StepValue::Null,
            StepValue::String(node.name.clone()),
            StepValue::Null,
            StepValue::Null,
            StepValue::EntityRef(tin_pl),
            StepValue::EntityRef(shape_id),
            StepValue::String(format!("NODE:{}", node.id.0)),
            StepValue::Enum("TERRAIN".to_owned()),
        ],
    )?;
    if ctx.cfg.embed_pig_pset {
        attach_pig_pset(
            &mut ctx.builder,
            geo_id,
            node,
            ctx.snapshot,
            "TinSurface",
            None,
        )?;
    }
    ctx.record_contained(parent.spatial_id, geo_id);
    Ok(())
}

pub(crate) fn detect_custom_domain(
    val: &serde_json::Value,
) -> Result<Option<CustomDomain>, AecrIfcError> {
    let Some(obj) = val.as_object() else {
        return Ok(None);
    };
    if obj.contains_key("assembly") && obj.contains_key("openings") {
        return Ok(Some(CustomDomain::Wall(Box::new(serde_json::from_value(
            val.clone(),
        )?))));
    }
    if obj.contains_key("boundary_2d") && obj.contains_key("voids") {
        return Ok(Some(CustomDomain::Slab(serde_json::from_value(
            val.clone(),
        )?)));
    }
    if obj.contains_key("flights") && obj.contains_key("landings") {
        return Ok(Some(CustomDomain::Stair(serde_json::from_value(
            val.clone(),
        )?)));
    }
    if obj.contains_key("eave_elevation_m") && obj.contains_key("profile") {
        return Ok(Some(CustomDomain::Roof(serde_json::from_value(
            val.clone(),
        )?)));
    }
    if obj.contains_key("horizontal") && obj.contains_key("vertical") {
        return Ok(Some(CustomDomain::Alignment(serde_json::from_value(
            val.clone(),
        )?)));
    }
    if obj.contains_key("vertices")
        && obj.contains_key("triangles")
        && obj.contains_key("bounds_xy")
    {
        return Ok(Some(CustomDomain::Tin(serde_json::from_value(
            val.clone(),
        )?)));
    }
    if obj.contains_key("concrete_bounds_m")
        && obj.contains_key("bars")
        && obj.contains_key("member_ref")
    {
        return Ok(Some(CustomDomain::RebarCage(Box::new(
            serde_json::from_value(val.clone())?,
        ))));
    }
    Ok(None)
}
