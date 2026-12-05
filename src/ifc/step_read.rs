//! STEP Part 21 record accessors and 4x4 homogeneous transform helpers.

use aecr_pig::ElementGuid;
use ifcr::schema::SchemaError;
use ifcr::step::{
    EntityIndex, EntityRecord, ScanLimits, StepError, StepValue, parse_simple_entity,
};

use super::error::AecrIfcError;

pub(crate) const DIR_EPS: f64 = 1e-12;

pub(crate) const IDENTITY_MAT4: [f64; 16] = [
    1.0, 0.0, 0.0, 0.0, //
    0.0, 1.0, 0.0, 0.0, //
    0.0, 0.0, 1.0, 0.0, //
    0.0, 0.0, 0.0, 1.0,
];

pub(crate) struct StepReadCtx<'a> {
    pub bytes: &'a [u8],
    pub index: &'a EntityIndex,
    pub limits: &'a ScanLimits,
    pub length_to_meters: f64,
}

impl<'a> StepReadCtx<'a> {
    pub(crate) fn read_simple(&self, entity_id: u64) -> Result<EntityRecord, AecrIfcError> {
        let span = self.index.get(entity_id).ok_or(SchemaError::DanglingRef {
            source_id: 0,
            target_id: entity_id,
        })?;
        if span.len as usize > self.limits.max_entity_bytes {
            return Err(StepError::LimitExceeded {
                kind: "max_entity_bytes",
                actual: u64::from(span.len),
                limit: self.limits.max_entity_bytes as u64,
            }
            .into());
        }
        let start = usize::try_from(span.offset).map_err(|_| StepError::Truncated {
            offset: span.offset,
            context: "entity record slice",
        })?;
        let end = start
            .checked_add(span.len as usize)
            .ok_or(StepError::Truncated {
                offset: span.offset,
                context: "entity record slice",
            })?;
        let slice = self.bytes.get(start..end).ok_or(StepError::Truncated {
            offset: span.offset,
            context: "entity record slice",
        })?;
        Ok(parse_simple_entity(slice, self.limits)?)
    }
}

pub(crate) fn opt_string(rec: &EntityRecord, idx: usize) -> Option<&str> {
    match rec.args.get(idx) {
        Some(StepValue::String(s)) => Some(s.as_str()),
        _ => None,
    }
}

pub(crate) fn opt_enum(rec: &EntityRecord, idx: usize) -> Option<&str> {
    match rec.args.get(idx) {
        Some(StepValue::Enum(s)) => Some(s.as_str()),
        _ => None,
    }
}

pub(crate) fn req_guid(rec: &EntityRecord, idx: usize) -> Result<ElementGuid, AecrIfcError> {
    let Some(raw) = opt_string(rec, idx) else {
        return Err(AecrIfcError::InvalidModel(format!(
            "entity #{} ({}) missing GlobalId at attr {idx}",
            rec.id, rec.type_name
        )));
    };
    Ok(ElementGuid::parse(raw)?)
}

pub(crate) fn opt_entity_ref(rec: &EntityRecord, idx: usize) -> Option<u64> {
    match rec.args.get(idx) {
        Some(StepValue::EntityRef(id)) => Some(*id),
        _ => None,
    }
}

pub(crate) fn req_entity_ref(rec: &EntityRecord, idx: usize) -> Result<u64, AecrIfcError> {
    opt_entity_ref(rec, idx).ok_or_else(|| {
        AecrIfcError::InvalidModel(format!(
            "entity #{} ({}) missing entity ref at attr {idx}",
            rec.id, rec.type_name
        ))
    })
}

pub(crate) fn req_entity_ref_list(
    rec: &EntityRecord,
    idx: usize,
) -> Result<Vec<u64>, AecrIfcError> {
    let items = req_list(rec, idx)?;
    let mut ids = Vec::with_capacity(items.len());
    for item in items {
        let StepValue::EntityRef(id) = item else {
            return Err(AecrIfcError::InvalidModel(format!(
                "entity #{} ({}) attr {idx} must be a list of entity refs",
                rec.id, rec.type_name
            )));
        };
        ids.push(*id);
    }
    Ok(ids)
}

pub(crate) fn req_list(rec: &EntityRecord, idx: usize) -> Result<&[StepValue], AecrIfcError> {
    match rec.args.get(idx) {
        Some(StepValue::List(items)) => Ok(items.as_slice()),
        _ => Err(AecrIfcError::InvalidModel(format!(
            "entity #{} ({}) missing list at attr {idx}",
            rec.id, rec.type_name
        ))),
    }
}

pub(crate) fn opt_real(rec: &EntityRecord, idx: usize) -> Result<Option<f64>, AecrIfcError> {
    let Some(val) = rec.args.get(idx) else {
        return Ok(None);
    };
    if matches!(val, StepValue::Null | StepValue::Derived) {
        return Ok(None);
    }
    value_as_real(val, rec.id, &rec.type_name).map(Some)
}

pub(crate) fn req_real(rec: &EntityRecord, idx: usize) -> Result<f64, AecrIfcError> {
    let Some(val) = rec.args.get(idx) else {
        return Err(AecrIfcError::InvalidModel(format!(
            "entity #{} ({}) missing numeric attr {idx}",
            rec.id, rec.type_name
        )));
    };
    value_as_real(val, rec.id, &rec.type_name)
}

pub(crate) fn value_as_real(
    val: &StepValue,
    entity_id: u64,
    entity_type: &str,
) -> Result<f64, AecrIfcError> {
    let mut cur = val;
    for _ in 0..4 {
        match cur {
            StepValue::Real(v) if v.is_finite() => return Ok(*v),
            StepValue::Integer(n) => return Ok(*n as f64),
            StepValue::Typed { value, .. } => cur = value,
            _ => break,
        }
    }
    Err(AecrIfcError::InvalidModel(format!(
        "entity #{entity_id} ({entity_type}) expected finite numeric value"
    )))
}

pub(crate) fn value_as_i64(
    val: &StepValue,
    entity_id: u64,
    entity_type: &str,
) -> Result<i64, AecrIfcError> {
    let mut cur = val;
    for _ in 0..4 {
        match cur {
            StepValue::Integer(n) => return Ok(*n),
            StepValue::Typed { value, .. } => cur = value,
            _ => break,
        }
    }
    Err(AecrIfcError::InvalidModel(format!(
        "entity #{entity_id} ({entity_type}) expected integer value"
    )))
}

pub(crate) fn mul_mat4(a: [f64; 16], b: [f64; 16]) -> [f64; 16] {
    let mut c = [0.0_f64; 16];
    for col in 0..4 {
        let b0 = b[col * 4];
        let b1 = b[col * 4 + 1];
        let b2 = b[col * 4 + 2];
        let b3 = b[col * 4 + 3];
        for row in 0..4 {
            c[col * 4 + row] = a[row] * b0 + a[4 + row] * b1 + a[8 + row] * b2 + a[12 + row] * b3;
        }
    }
    c
}

pub(crate) fn inverse_rigid_mat4(m: [f64; 16]) -> [f64; 16] {
    let x = [m[0], m[1], m[2]];
    let y = [m[4], m[5], m[6]];
    let z = [m[8], m[9], m[10]];
    let t = [m[12], m[13], m[14]];
    let tx = -dot3(x, t);
    let ty = -dot3(y, t);
    let tz = -dot3(z, t);
    [
        x[0], y[0], z[0], 0.0, //
        x[1], y[1], z[1], 0.0, //
        x[2], y[2], z[2], 0.0, //
        tx, ty, tz, 1.0,
    ]
}

pub(crate) fn transform_point3(m: [f64; 16], p: [f64; 3]) -> [f64; 3] {
    [
        m[0] * p[0] + m[4] * p[1] + m[8] * p[2] + m[12],
        m[1] * p[0] + m[5] * p[1] + m[9] * p[2] + m[13],
        m[2] * p[0] + m[6] * p[1] + m[10] * p[2] + m[14],
    ]
}

pub(crate) fn transform_vec3(m: [f64; 16], v: [f64; 3]) -> [f64; 3] {
    [
        m[0] * v[0] + m[4] * v[1] + m[8] * v[2],
        m[1] * v[0] + m[5] * v[1] + m[9] * v[2],
        m[2] * v[0] + m[6] * v[1] + m[10] * v[2],
    ]
}

pub(crate) fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

pub(crate) fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

pub(crate) fn read_cartesian_point(
    ctx: &StepReadCtx<'_>,
    point_id: u64,
) -> Result<[f64; 3], AecrIfcError> {
    let rec = ctx.read_simple(point_id)?;
    let coords = req_list(&rec, 0)?;
    let mut out = [0.0_f64; 3];
    for (i, item) in coords.iter().take(3).enumerate() {
        out[i] = value_as_real(item, rec.id, &rec.type_name)?;
    }
    Ok(out)
}

pub(crate) fn read_direction(ctx: &StepReadCtx<'_>, dir_id: u64) -> Result<[f64; 3], AecrIfcError> {
    let rec = ctx.read_simple(dir_id)?;
    let ratios = req_list(&rec, 0)?;
    let mut raw = [0.0_f64; 3];
    for (i, item) in ratios.iter().take(3).enumerate() {
        raw[i] = value_as_real(item, rec.id, &rec.type_name)?;
    }
    normalize3(raw).ok_or_else(|| {
        AecrIfcError::InvalidModel(format!("IfcDirection #{} has zero magnitude", rec.id))
    })
}

pub(crate) fn read_axis2_placement_2d(
    ctx: &StepReadCtx<'_>,
    axis_id: u64,
) -> Result<([f64; 2], [f64; 2]), AecrIfcError> {
    let rec = ctx.read_simple(axis_id)?;
    let loc_id = req_entity_ref(&rec, 0)?;
    let raw_loc = read_cartesian_point(ctx, loc_id)?;
    let s = ctx.length_to_meters;
    let loc = [raw_loc[0] * s, raw_loc[1] * s];
    let ux = match opt_entity_ref(&rec, 1) {
        Some(did) => {
            let d = read_direction(ctx, did)?;
            let n = d[0].hypot(d[1]);
            if n > DIR_EPS {
                [d[0] / n, d[1] / n]
            } else {
                [1.0, 0.0]
            }
        }
        None => [1.0, 0.0],
    };
    Ok((loc, ux))
}

pub(crate) fn read_axis2_placement_3d(
    ctx: &StepReadCtx<'_>,
    axis_id: u64,
) -> Result<[f64; 16], AecrIfcError> {
    let rec = ctx.read_simple(axis_id)?;
    if rec.type_name == "IFCAXIS2PLACEMENT2D" {
        let (loc, ux) = read_axis2_placement_2d(ctx, axis_id)?;
        return Ok([
            ux[0], ux[1], 0.0, 0.0, //
            -ux[1], ux[0], 0.0, 0.0, //
            0.0, 0.0, 1.0, 0.0, //
            loc[0], loc[1], 0.0, 1.0,
        ]);
    }
    let loc_id = req_entity_ref(&rec, 0)?;
    let raw_loc = read_cartesian_point(ctx, loc_id)?;
    let s = ctx.length_to_meters;
    let loc_m = [raw_loc[0] * s, raw_loc[1] * s, raw_loc[2] * s];
    let z = match opt_entity_ref(&rec, 1) {
        Some(id) => read_direction(ctx, id)?,
        None => [0.0, 0.0, 1.0],
    };
    let ref_d = match opt_entity_ref(&rec, 2) {
        Some(id) => read_direction(ctx, id)?,
        None if z[0].abs() > 1.0 - 1e-9 && z[1].abs() < 1e-9 && z[2].abs() < 1e-9 => {
            [0.0, 1.0, 0.0]
        }
        None => [1.0, 0.0, 0.0],
    };
    let d = dot3(ref_d, z);
    let x = normalize3([
        ref_d[0] - d * z[0],
        ref_d[1] - d * z[1],
        ref_d[2] - d * z[2],
    ])
    .unwrap_or([1.0, 0.0, 0.0]);
    let y = normalize3(cross3(z, x)).unwrap_or([0.0, 1.0, 0.0]);
    Ok([
        x[0], x[1], x[2], 0.0, //
        y[0], y[1], y[2], 0.0, //
        z[0], z[1], z[2], 0.0, //
        loc_m[0], loc_m[1], loc_m[2], 1.0,
    ])
}

pub(crate) fn read_cartesian_transform_op(
    ctx: &StepReadCtx<'_>,
    op_id: u64,
) -> Result<[f64; 16], AecrIfcError> {
    let rec = ctx.read_simple(op_id)?;
    let s = ctx.length_to_meters;
    let origin_id = req_entity_ref(&rec, 2)?;
    let raw_o = read_cartesian_point(ctx, origin_id)?;
    let origin_m = [raw_o[0] * s, raw_o[1] * s, raw_o[2] * s];
    let scale = opt_real(&rec, 3)?.unwrap_or(1.0);
    let z = match opt_entity_ref(&rec, 4) {
        Some(id) => read_direction(ctx, id)?,
        None => [0.0, 0.0, 1.0],
    };
    let d1 = match opt_entity_ref(&rec, 0) {
        Some(id) => read_direction(ctx, id)?,
        None => [1.0, 0.0, 0.0],
    };
    let dot13 = dot3(d1, z);
    let x = normalize3([
        d1[0] - dot13 * z[0],
        d1[1] - dot13 * z[1],
        d1[2] - dot13 * z[2],
    ])
    .unwrap_or([1.0, 0.0, 0.0]);
    let y = normalize3(cross3(z, x)).unwrap_or([0.0, 1.0, 0.0]);
    Ok([
        x[0] * scale,
        x[1] * scale,
        x[2] * scale,
        0.0,
        y[0] * scale,
        y[1] * scale,
        y[2] * scale,
        0.0,
        z[0] * scale,
        z[1] * scale,
        z[2] * scale,
        0.0,
        origin_m[0],
        origin_m[1],
        origin_m[2],
        1.0,
    ])
}

pub(crate) fn normalize3(v: [f64; 3]) -> Option<[f64; 3]> {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if !len.is_finite() || len <= DIR_EPS {
        return None;
    }
    Some([v[0] / len, v[1] / len, v[2] / len])
}
