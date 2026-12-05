//! IFC geometry representation decoders (`ExtrudedAreaSolid`, `TriangulatedFaceSet`, curves).

use ifcr::schema::SchemaError;
use ifcr::step::{EntityRecord, StepValue};

use super::error::AecrIfcError;
use super::step_read::{
    IDENTITY_MAT4, StepReadCtx, inverse_rigid_mat4, mul_mat4, opt_entity_ref, opt_string,
    read_axis2_placement_2d, read_axis2_placement_3d, read_cartesian_point,
    read_cartesian_transform_op, read_direction, req_entity_ref, req_entity_ref_list, req_list,
    req_real, transform_point3, value_as_i64, value_as_real,
};

const MAX_REPR_DEPTH: usize = 16;

#[derive(Debug, Clone)]
pub(crate) enum DecodedProfile {
    Rectangle {
        center_2d: [f64; 2],
        ux: [f64; 2],
        x_dim_m: f64,
        y_dim_m: f64,
    },
    Circle {
        center_2d: [f64; 2],
        radius_m: f64,
    },
    ISection {
        width_m: f64,
        depth_m: f64,
        web_thick_m: f64,
        flange_thick_m: f64,
    },
    ArbitraryClosed {
        polygon_2d: Vec<[f64; 2]>,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct DecodedExtrusion {
    pub profile: DecodedProfile,
    pub solid_pos: [f64; 16],
    pub dir: [f64; 3],
    pub depth_m: f64,
}

#[derive(Debug, Clone)]
pub(crate) struct DecodedMesh {
    pub vertices: Vec<[f64; 3]>,
    pub triangles: Vec<[usize; 3]>,
}

pub(crate) fn read_product_extrusion(
    ctx: &StepReadCtx<'_>,
    prod_rec: &EntityRecord,
) -> Result<Option<DecodedExtrusion>, AecrIfcError> {
    let Some(pds_id) = opt_entity_ref(prod_rec, 6) else {
        return Ok(None);
    };
    let pds_rec = ctx.read_simple(pds_id)?;
    if pds_rec.type_name != "IFCPRODUCTDEFINITIONSHAPE" {
        return Ok(None);
    }
    for repr_id in req_entity_ref_list(&pds_rec, 2)? {
        if let Some(ext) = find_extrusion_in_repr(ctx, repr_id, IDENTITY_MAT4, 0)? {
            return Ok(Some(ext));
        }
    }
    Ok(None)
}

pub(crate) fn read_product_mesh(
    ctx: &StepReadCtx<'_>,
    prod_rec: &EntityRecord,
) -> Result<Option<DecodedMesh>, AecrIfcError> {
    let Some(pds_id) = opt_entity_ref(prod_rec, 6) else {
        return Ok(None);
    };
    let pds_rec = ctx.read_simple(pds_id)?;
    if pds_rec.type_name != "IFCPRODUCTDEFINITIONSHAPE" {
        return Ok(None);
    }
    for repr_id in req_entity_ref_list(&pds_rec, 2)? {
        if let Some(mesh) = find_mesh_in_repr(ctx, repr_id, IDENTITY_MAT4, 0)? {
            return Ok(Some(mesh));
        }
    }
    Ok(None)
}

pub(crate) fn read_product_axis_2d(
    ctx: &StepReadCtx<'_>,
    prod_rec: &EntityRecord,
) -> Result<Option<[[f64; 2]; 2]>, AecrIfcError> {
    let Some(pds_id) = opt_entity_ref(prod_rec, 6) else {
        return Ok(None);
    };
    let pds_rec = ctx.read_simple(pds_id)?;
    if pds_rec.type_name != "IFCPRODUCTDEFINITIONSHAPE" {
        return Ok(None);
    }
    for repr_id in req_entity_ref_list(&pds_rec, 2)? {
        let repr_rec = ctx.read_simple(repr_id)?;
        if repr_rec.type_name != "IFCSHAPEREPRESENTATION" {
            continue;
        }
        if !matches!(opt_string(&repr_rec, 1), Some(ident) if ident.eq_ignore_ascii_case("Axis")) {
            continue;
        }
        for item_id in req_entity_ref_list(&repr_rec, 3)? {
            let pts = read_curve_3d_item(ctx, item_id)?;
            if pts.len() >= 2 {
                let first = pts[0];
                let last = pts[pts.len() - 1];
                return Ok(Some([[first[0], first[1]], [last[0], last[1]]]));
            }
        }
    }
    Ok(None)
}

pub(crate) fn read_product_curve_3d(
    ctx: &StepReadCtx<'_>,
    prod_rec: &EntityRecord,
) -> Result<Option<Vec<[f64; 3]>>, AecrIfcError> {
    let Some(pds_id) = opt_entity_ref(prod_rec, 6) else {
        return Ok(None);
    };
    let pds_rec = ctx.read_simple(pds_id)?;
    if pds_rec.type_name != "IFCPRODUCTDEFINITIONSHAPE" {
        return Ok(None);
    }
    for repr_id in req_entity_ref_list(&pds_rec, 2)? {
        let repr_rec = ctx.read_simple(repr_id)?;
        if repr_rec.type_name != "IFCSHAPEREPRESENTATION" {
            continue;
        }
        for item_id in req_entity_ref_list(&repr_rec, 3)? {
            let pts = read_curve_3d_item(ctx, item_id)?;
            if pts.len() >= 2 {
                return Ok(Some(pts));
            }
        }
    }
    Ok(None)
}

fn find_extrusion_in_repr(
    ctx: &StepReadCtx<'_>,
    repr_id: u64,
    xform: [f64; 16],
    depth: usize,
) -> Result<Option<DecodedExtrusion>, AecrIfcError> {
    if depth > MAX_REPR_DEPTH {
        return Ok(None);
    }
    let rec = ctx.read_simple(repr_id)?;
    if rec.type_name != "IFCSHAPEREPRESENTATION" {
        return Ok(None);
    }
    if matches!(opt_string(&rec, 1), Some(ident) if is_ignored_repr_identifier(ident)) {
        return Ok(None);
    }
    for item_id in req_entity_ref_list(&rec, 3)? {
        let item = ctx.read_simple(item_id)?;
        match item.type_name.as_str() {
            "IFCEXTRUDEDAREASOLID" => {
                let mut ext = decode_extruded_area_solid(ctx, &item)?;
                ext.solid_pos = mul_mat4(xform, ext.solid_pos);
                return Ok(Some(ext));
            }
            "IFCMAPPEDITEM" => {
                let next_xform = mul_mat4(xform, read_mapped_item_xform(ctx, &item)?);
                let map_rec = ctx.read_simple(req_entity_ref(&item, 0)?)?;
                let mapped_repr = req_entity_ref(&map_rec, 1)?;
                if let Some(ext) = find_extrusion_in_repr(ctx, mapped_repr, next_xform, depth + 1)?
                {
                    return Ok(Some(ext));
                }
            }
            _ => {}
        }
    }
    Ok(None)
}

fn find_mesh_in_repr(
    ctx: &StepReadCtx<'_>,
    repr_id: u64,
    xform: [f64; 16],
    depth: usize,
) -> Result<Option<DecodedMesh>, AecrIfcError> {
    if depth > MAX_REPR_DEPTH {
        return Ok(None);
    }
    let rec = ctx.read_simple(repr_id)?;
    if rec.type_name != "IFCSHAPEREPRESENTATION" {
        return Ok(None);
    }
    if matches!(opt_string(&rec, 1), Some(ident) if is_ignored_repr_identifier(ident)) {
        return Ok(None);
    }
    for item_id in req_entity_ref_list(&rec, 3)? {
        let item = ctx.read_simple(item_id)?;
        match item.type_name.as_str() {
            "IFCTRIANGULATEDFACESET" => {
                return Ok(Some(decode_triangulated_face_set(ctx, &item, xform)?));
            }
            "IFCMAPPEDITEM" => {
                let next_xform = mul_mat4(xform, read_mapped_item_xform(ctx, &item)?);
                let map_rec = ctx.read_simple(req_entity_ref(&item, 0)?)?;
                let mapped_repr = req_entity_ref(&map_rec, 1)?;
                if let Some(mesh) = find_mesh_in_repr(ctx, mapped_repr, next_xform, depth + 1)? {
                    return Ok(Some(mesh));
                }
            }
            _ => {}
        }
    }
    Ok(None)
}

fn read_mapped_item_xform(
    ctx: &StepReadCtx<'_>,
    mapped_rec: &EntityRecord,
) -> Result<[f64; 16], AecrIfcError> {
    let map_rec = ctx.read_simple(req_entity_ref(mapped_rec, 0)?)?;
    let origin_id = req_entity_ref(&map_rec, 0)?;
    let m_origin = read_axis2_placement_3d(ctx, origin_id)?;
    let m_target = match opt_entity_ref(mapped_rec, 1) {
        Some(tid) => read_cartesian_transform_op(ctx, tid)?,
        None => IDENTITY_MAT4,
    };
    Ok(mul_mat4(m_target, inverse_rigid_mat4(m_origin)))
}

fn decode_extruded_area_solid(
    ctx: &StepReadCtx<'_>,
    rec: &EntityRecord,
) -> Result<DecodedExtrusion, AecrIfcError> {
    let profile_id = req_entity_ref(rec, 0)?;
    let pos_id = opt_entity_ref(rec, 1);
    let dir_id = req_entity_ref(rec, 2)?;
    let depth_m = req_real(rec, 3)? * ctx.length_to_meters;
    if !depth_m.is_finite() || depth_m <= 0.0 {
        return Err(AecrIfcError::InvalidModel(format!(
            "IfcExtrudedAreaSolid #{} depth must be positive",
            rec.id
        )));
    }
    let dir = read_direction(ctx, dir_id)?;
    let solid_pos = match pos_id {
        Some(pid) => read_axis2_placement_3d(ctx, pid)?,
        None => IDENTITY_MAT4,
    };
    let profile = decode_profile(ctx, profile_id)?;
    Ok(DecodedExtrusion {
        profile,
        solid_pos,
        dir,
        depth_m,
    })
}

fn decode_profile(ctx: &StepReadCtx<'_>, profile_id: u64) -> Result<DecodedProfile, AecrIfcError> {
    let rec = ctx.read_simple(profile_id)?;
    let s = ctx.length_to_meters;
    match rec.type_name.as_str() {
        "IFCRECTANGLEPROFILEDEF" => {
            let (center_2d, ux) = match opt_entity_ref(&rec, 2) {
                Some(pid) => read_axis2_placement_2d(ctx, pid)?,
                None => ([0.0, 0.0], [1.0, 0.0]),
            };
            Ok(DecodedProfile::Rectangle {
                center_2d,
                ux,
                x_dim_m: req_real(&rec, 3)? * s,
                y_dim_m: req_real(&rec, 4)? * s,
            })
        }
        "IFCCIRCLEPROFILEDEF" => {
            let (center_2d, _) = match opt_entity_ref(&rec, 2) {
                Some(pid) => read_axis2_placement_2d(ctx, pid)?,
                None => ([0.0, 0.0], [1.0, 0.0]),
            };
            Ok(DecodedProfile::Circle {
                center_2d,
                radius_m: req_real(&rec, 3)? * s,
            })
        }
        "IFCISHAPEPROFILEDEF" => Ok(DecodedProfile::ISection {
            width_m: req_real(&rec, 3)? * s,
            depth_m: req_real(&rec, 4)? * s,
            web_thick_m: req_real(&rec, 5)? * s,
            flange_thick_m: req_real(&rec, 6)? * s,
        }),
        "IFCARBITRARYCLOSEDPROFILEDEF" => {
            let curve_id = req_entity_ref(&rec, 2)?;
            let pts3 = read_curve_3d_item(ctx, curve_id)?;
            let mut poly: Vec<[f64; 2]> = pts3.into_iter().map(|p| [p[0], p[1]]).collect();
            clean_closed_ring(&mut poly);
            Ok(DecodedProfile::ArbitraryClosed { polygon_2d: poly })
        }
        other => Err(AecrIfcError::InvalidModel(format!(
            "unsupported profile type {other} on #{}",
            rec.id
        ))),
    }
}

fn decode_triangulated_face_set(
    ctx: &StepReadCtx<'_>,
    rec: &EntityRecord,
    xform: [f64; 16],
) -> Result<DecodedMesh, AecrIfcError> {
    let pts_id = req_entity_ref(rec, 0)?;
    let pts_rec = ctx.read_simple(pts_id)?;
    let is_2d = pts_rec.type_name == "IFCCARTESIANPOINTLIST2D";
    let coords = req_list(&pts_rec, 0)?;
    let s = ctx.length_to_meters;

    let mut vertices = Vec::with_capacity(coords.len());
    for item in coords {
        let StepValue::List(tuple) = item else {
            return Err(SchemaError::InvalidAttribute {
                entity_id: pts_rec.id,
                entity_type: pts_rec.type_name,
                attr_index: 0,
                detail: "expected coordinate tuple inside CoordList",
            }
            .into());
        };
        if tuple.len() < 2 {
            return Err(AecrIfcError::InvalidModel(format!(
                "short coordinate tuple in #{}",
                pts_rec.id
            )));
        }
        let x = value_as_real(&tuple[0], pts_rec.id, &pts_rec.type_name)? * s;
        let y = value_as_real(&tuple[1], pts_rec.id, &pts_rec.type_name)? * s;
        let z = if is_2d || tuple.len() < 3 {
            0.0
        } else {
            value_as_real(&tuple[2], pts_rec.id, &pts_rec.type_name)? * s
        };
        vertices.push(transform_point3(xform, [x, y, z]));
    }

    let pn_map = parse_pn_index(rec, vertices.len())?;
    let raw_tris = req_list(rec, 3)?;
    let mut triangles = Vec::with_capacity(raw_tris.len());
    for item in raw_tris {
        let StepValue::List(tri) = item else {
            continue;
        };
        if tri.len() != 3 {
            continue;
        }
        let i0 = resolve_tri_idx(rec.id, &tri[0], vertices.len(), pn_map.as_deref())?;
        let i1 = resolve_tri_idx(rec.id, &tri[1], vertices.len(), pn_map.as_deref())?;
        let i2 = resolve_tri_idx(rec.id, &tri[2], vertices.len(), pn_map.as_deref())?;
        triangles.push([i0, i1, i2]);
    }
    Ok(DecodedMesh {
        vertices,
        triangles,
    })
}

fn parse_pn_index(
    rec: &EntityRecord,
    num_coords: usize,
) -> Result<Option<Vec<usize>>, AecrIfcError> {
    let Some(StepValue::List(items)) = rec.args.get(4) else {
        return Ok(None);
    };
    let mut map = Vec::with_capacity(items.len());
    for item in items {
        let idx = value_as_i64(item, rec.id, &rec.type_name)?;
        if idx < 1 || (idx as usize) > num_coords {
            return Err(AecrIfcError::InvalidModel(format!(
                "PnIndex {idx} out of bounds on #{}",
                rec.id
            )));
        }
        map.push((idx - 1) as usize);
    }
    Ok(Some(map))
}

fn resolve_tri_idx(
    entity_id: u64,
    val: &StepValue,
    num_coords: usize,
    pn_map: Option<&[usize]>,
) -> Result<usize, AecrIfcError> {
    let raw = value_as_i64(val, entity_id, "IFCTRIANGULATEDFACESET")?;
    if let Some(map) = pn_map {
        if raw < 1 || (raw as usize) > map.len() {
            return Err(AecrIfcError::InvalidModel(format!(
                "triangle index {raw} out of PnIndex bounds on #{entity_id}"
            )));
        }
        return Ok(map[(raw - 1) as usize]);
    }
    if raw < 1 || (raw as usize) > num_coords {
        return Err(AecrIfcError::InvalidModel(format!(
            "triangle index {raw} out of bounds ({num_coords}) on #{entity_id}"
        )));
    }
    Ok((raw - 1) as usize)
}

fn read_curve_3d_item(ctx: &StepReadCtx<'_>, curve_id: u64) -> Result<Vec<[f64; 3]>, AecrIfcError> {
    let rec = ctx.read_simple(curve_id)?;
    let s = ctx.length_to_meters;
    match rec.type_name.as_str() {
        "IFCPOLYLINE" => {
            let pt_ids = req_entity_ref_list(&rec, 0)?;
            let mut pts = Vec::with_capacity(pt_ids.len());
            for pid in pt_ids {
                let p = read_cartesian_point(ctx, pid)?;
                pts.push([p[0] * s, p[1] * s, p[2] * s]);
            }
            Ok(pts)
        }
        "IFCINDEXEDPOLYCURVE" => decode_indexed_polycurve(ctx, &rec, s),
        _ => Ok(Vec::new()),
    }
}

fn decode_indexed_polycurve(
    ctx: &StepReadCtx<'_>,
    rec: &EntityRecord,
    s: f64,
) -> Result<Vec<[f64; 3]>, AecrIfcError> {
    let pts_id = req_entity_ref(rec, 0)?;
    let pts_rec = ctx.read_simple(pts_id)?;
    let is_2d = pts_rec.type_name == "IFCCARTESIANPOINTLIST2D";
    let coord_list = req_list(&pts_rec, 0)?;
    let mut base_pts = Vec::with_capacity(coord_list.len());
    for item in coord_list {
        let StepValue::List(coords) = item else {
            continue;
        };
        if coords.len() < 2 {
            continue;
        }
        let x = value_as_real(&coords[0], pts_rec.id, &pts_rec.type_name)? * s;
        let y = value_as_real(&coords[1], pts_rec.id, &pts_rec.type_name)? * s;
        let z = if is_2d || coords.len() < 3 {
            0.0
        } else {
            value_as_real(&coords[2], pts_rec.id, &pts_rec.type_name)? * s
        };
        base_pts.push([x, y, z]);
    }
    if let Some(StepValue::List(segs)) = rec.args.get(1) {
        let mut out = Vec::new();
        for seg in segs {
            if let StepValue::Typed { value, .. } = seg
                && let StepValue::List(idxs) = &**value
            {
                for iv in idxs {
                    let one = value_as_i64(iv, rec.id, &rec.type_name)?;
                    if let Some(&pt) = usize::try_from(one - 1).ok().and_then(|i| base_pts.get(i))
                        && out.last() != Some(&pt)
                    {
                        out.push(pt);
                    }
                }
            }
        }
        if !out.is_empty() {
            return Ok(out);
        }
    }
    Ok(base_pts)
}

fn is_ignored_repr_identifier(ident: &str) -> bool {
    ident.eq_ignore_ascii_case("Axis")
        || ident.eq_ignore_ascii_case("Box")
        || ident.eq_ignore_ascii_case("FootPrint")
        || ident.eq_ignore_ascii_case("Annotation")
        || ident.eq_ignore_ascii_case("CoG")
        || ident.eq_ignore_ascii_case("Clearance")
        || ident.eq_ignore_ascii_case("Lighting")
        || ident.eq_ignore_ascii_case("SurveyPoints")
}

fn clean_closed_ring(poly: &mut Vec<[f64; 2]>) {
    let mut deduped: Vec<[f64; 2]> = Vec::with_capacity(poly.len());
    for &p in poly.iter() {
        let same_prev = deduped
            .last()
            .is_some_and(|prev| (p[0] - prev[0]).hypot(p[1] - prev[1]) <= 1e-9);
        if !same_prev {
            deduped.push(p);
        }
    }
    if let (Some(&first), Some(&last)) = (deduped.first(), deduped.last())
        && deduped.len() > 1
        && (first[0] - last[0]).hypot(first[1] - last[1]) <= 1e-9
    {
        deduped.pop();
    }
    *poly = deduped;
}
