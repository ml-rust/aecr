//! IFC4.3 ADD2 STEP Part 21 export for [`RebarCage3D`] reinforcing steel cages.

use std::collections::BTreeMap;

use aecr_cost::rebar_cage::{
    Bs8666ShapeCode, RebarCage3D, RebarGrade, RebarMemberKind, RebarPolyline3D,
};
use aecr_pig::{DatumAnchor, ElementGuid, NodeId, PigNode};
use ifcr::schema::{IfcModelBuilder, PropertySpec, QuantitySpec};
use ifcr::step::StepValue;

use super::config::IfcExportConfig;
use super::error::AecrIfcError;
use super::export::{ExportCtx, init_spatial_root, validate_guid};
use super::export_arch::{mat_axes_if_rotated, pig_node_world_mat};
use super::step_read::transform_point3;

const MIN_EXTENT_TOL: f64 = 1.0e-9;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct RebarGroupKey {
    bar_mark: String,
    shape_code: String,
    grade: RebarGrade,
    diameter_mm: u16,
    cut_length_bits: u64,
    mass_bits: u64,
}

struct RebarGroupMeta {
    bar_mark: String,
    shape_code: String,
    type_size: String,
    steel_grade: &'static str,
    diameter_mm: u16,
    area_m2: f64,
    cut_length_m: f64,
    cutting_length_mm: u32,
    mass_kg: f64,
    mandrel_diameter_mm: f64,
    centerline_bend_radius_mm: f64,
}

/// Exports a [`RebarCage3D`] to a standalone IFC4.3 ADD2 STEP Part 21 string using default export settings.
///
/// Emits an `IFCPROJECT` / `IFCSITE` / `IFCBUILDING` / `IFCBUILDINGSTOREY` hierarchy containing a
/// concrete host member (`IFCBEAM`, `IFCCOLUMN`, or `IFCFOOTING`) named `host_name`, plus one
/// `IFCREINFORCINGBAR` entity per bar in `cage` with 3D `IFCPOLYLINE` centerline and
/// `IFCSWEPTDISKSOLID` swept geometry, `Pset_ReinforcingBarPitchOfSteel`, and
/// `Qto_ReinforcingElementBaseQuantities`.
pub fn export_rebar_cage_ifc43(
    cage: &RebarCage3D,
    host_name: &str,
) -> Result<String, AecrIfcError> {
    export_rebar_cage_ifc43_with_config(cage, host_name, &IfcExportConfig::default())
}

/// Exports a [`RebarCage3D`] to a standalone IFC4.3 ADD2 STEP Part 21 string with custom [`IfcExportConfig`].
pub fn export_rebar_cage_ifc43_with_config(
    cage: &RebarCage3D,
    host_name: &str,
    cfg: &IfcExportConfig,
) -> Result<String, AecrIfcError> {
    cage.validate_invariants()?;
    let host_label = resolve_host_label(host_name, &cage.member_ref)?;
    let mut root = init_spatial_root(cfg, host_label)?;

    let storey_pl = root.builder.add_local_placement(
        Some(root.building.placement_id),
        [0.0, 0.0, 0.0],
        None,
        None,
    )?;
    let storey_id = root
        .builder
        .add_storey("Level 01", None, Some(storey_pl), Some(0.0))?;
    let _ = root
        .builder
        .add_rel_aggregates(root.building.spatial_id, &[storey_id])?;

    let (host_id, host_pl) = emit_host_concrete_member(
        &mut root.builder,
        cage,
        host_label,
        storey_pl,
        root.shift,
        root.scale,
    )?;
    let _ = root
        .builder
        .add_rel_contained_in_spatial_structure(storey_id, &[host_id])?;

    let bar_ids = emit_rebar_bars(
        &mut root.builder,
        cage,
        host_label,
        host_label,
        host_pl,
        root.scale,
        |pt| pt,
    )?;
    if !bar_ids.is_empty() {
        let _ = root.builder.add_rel_aggregates(host_id, &bar_ids)?;
    }

    Ok(root.builder.to_step_string()?)
}

/// Appends all `IFCREINFORCINGBAR` entities of `cage` into an existing [`IfcModelBuilder`].
///
/// When `host_entity_id` is `Some`, emitted bars are aggregated under that host via
/// `IFCRELAGGREGATES`. Returns the STEP `#id` list of emitted `IFCREINFORCINGBAR` entities in
/// `cage.bars` order.
pub fn append_rebar_cage_to_ifc(
    builder: &mut IfcModelBuilder,
    cage: &RebarCage3D,
    host_name: &str,
    host_entity_id: Option<u64>,
    parent_placement_id: Option<u64>,
    scale: f64,
) -> Result<Vec<u64>, AecrIfcError> {
    cage.validate_invariants()?;
    if !scale.is_finite() || scale <= 0.0 {
        return Err(AecrIfcError::InvalidModel(format!(
            "rebar IFC export scale must be finite and positive, got {scale}"
        )));
    }
    let host_label = resolve_host_label(host_name, &cage.member_ref)?;
    let base_pl = match parent_placement_id {
        Some(pid) => pid,
        None => builder.add_local_placement(None, [0.0, 0.0, 0.0], None, None)?,
    };
    let bar_ids = emit_rebar_bars(
        builder,
        cage,
        host_label,
        host_label,
        base_pl,
        scale,
        |pt| pt,
    )?;
    if let Some(host_id) = host_entity_id
        && !bar_ids.is_empty()
    {
        let _ = builder.add_rel_aggregates(host_id, &bar_ids)?;
    }
    Ok(bar_ids)
}

pub(crate) fn export_pig_rebar_cage(
    ctx: &mut ExportCtx<'_>,
    node: &PigNode,
    cage: &RebarCage3D,
) -> Result<(), AecrIfcError> {
    cage.validate_invariants()?;
    let host_node_id = find_linked_host_id(node, ctx);
    if let Some(host_id) = host_node_id
        && let Some(host) = ctx.structural_hosts.get(&host_id).cloned()
    {
        let host_label = resolve_host_label(&host.name, &cage.member_ref)?;
        let kind = cage.kind;
        let width_m = cage.width_m;
        let depth_m = cage.depth_m;
        let bar_ids = emit_rebar_bars(
            &mut ctx.builder,
            cage,
            host_label,
            node.guid.as_str(),
            host.placement_id,
            ctx.scale,
            move |pt| match kind {
                RebarMemberKind::Column => [pt[0] - 0.5 * width_m, pt[1] - 0.5 * depth_m, pt[2]],
                RebarMemberKind::Beam => [pt[1] - 0.5 * width_m, pt[2] - 0.5 * depth_m, pt[0]],
                RebarMemberKind::PadFooting => pt,
            },
        )?;
        if !bar_ids.is_empty() {
            let _ = ctx.builder.add_rel_aggregates(host.entity_id, &bar_ids)?;
        }
        return Ok(());
    }

    let parent = ctx.resolve_parent(node, ctx.building, None);
    let pig_mat = pig_node_world_mat(node, &ctx.placements);
    let world_origin = transform_point3(pig_mat, [0.0, 0.0, 0.0]);
    let (axis, ref_dir) = mat_axes_if_rotated(pig_mat);
    let rel = ctx.rel_loc_unit(world_origin, parent);
    let cage_pl = ctx
        .builder
        .add_local_placement(Some(parent.placement_id), rel, axis, ref_dir)?;
    let host_label = resolve_host_label(&node.name, &cage.member_ref)?;
    let bar_ids = emit_rebar_bars(
        &mut ctx.builder,
        cage,
        host_label,
        node.guid.as_str(),
        cage_pl,
        ctx.scale,
        |pt| pt,
    )?;
    for bar_id in bar_ids {
        ctx.record_contained(parent.spatial_id, bar_id);
    }
    Ok(())
}

fn find_linked_host_id(node: &PigNode, ctx: &ExportCtx<'_>) -> Option<NodeId> {
    for id in &node.inputs {
        if ctx.structural_hosts.contains_key(id) {
            return Some(*id);
        }
    }
    for anchor in &node.anchors {
        match anchor {
            DatumAnchor::CenterlineParam { host_id, .. }
            | DatumAnchor::FaceAnchor { host_id, .. }
                if ctx.structural_hosts.contains_key(host_id) =>
            {
                return Some(*host_id);
            }
            _ => {}
        }
    }
    None
}

fn emit_host_concrete_member(
    builder: &mut IfcModelBuilder,
    cage: &RebarCage3D,
    host_label: &str,
    storey_pl: u64,
    shift_m: [f64; 3],
    scale: f64,
) -> Result<(u64, u64), AecrIfcError> {
    let (min_b, max_b) = cage.concrete_bounds_m;
    let dx = max_b[0] - min_b[0];
    let dy = max_b[1] - min_b[1];
    let dz = max_b[2] - min_b[2];
    if !dx.is_finite()
        || !dy.is_finite()
        || !dz.is_finite()
        || dx <= MIN_EXTENT_TOL
        || dy <= MIN_EXTENT_TOL
        || dz <= MIN_EXTENT_TOL
    {
        return Err(AecrIfcError::InvalidModel(format!(
            "rebar cage '{}' has non-positive concrete bounds",
            cage.member_ref
        )));
    }

    let rel_origin = [
        clean_zero(-shift_m[0] * scale),
        clean_zero(-shift_m[1] * scale),
        clean_zero(-shift_m[2] * scale),
    ];
    let host_pl = builder.add_local_placement(Some(storey_pl), rel_origin, None, None)?;

    let cx_u = clean_zero(0.5 * (min_b[0] + max_b[0]) * scale);
    let cy_u = clean_zero(0.5 * (min_b[1] + max_b[1]) * scale);
    let pos2_id = builder
        .document_mut()
        .intern_axis2_placement_2d([cx_u, cy_u], None)?;
    let prof_id = builder.add_rectangle_profile(
        Some("ConcreteSection"),
        Some(pos2_id),
        dx * scale,
        dy * scale,
    )?;
    let solid_pos = if min_b[2].abs() > MIN_EXTENT_TOL {
        Some(builder.document_mut().intern_axis2_placement_3d(
            [0.0, 0.0, clean_zero(min_b[2] * scale)],
            None,
            None,
        )?)
    } else {
        None
    };
    let solid_id =
        builder.add_extruded_area_solid(prof_id, solid_pos, [0.0, 0.0, 1.0], dz * scale)?;
    let shape_id = builder.add_product_definition_shape("Body", "SweptSolid", &[solid_id])?;

    let (entity_type, predefined, pset_name) = match cage.kind {
        RebarMemberKind::Beam => ("IFCBEAM", "BEAM", "Pset_BeamCommon"),
        RebarMemberKind::Column => ("IFCCOLUMN", "COLUMN", "Pset_ColumnCommon"),
        RebarMemberKind::PadFooting => ("IFCFOOTING", "PAD_FOOTING", "Pset_FootingCommon"),
    };
    let host_guid = deterministic_host_guid(host_label, &cage.member_ref);
    let host_guid_str = validate_guid(&host_guid)?;
    let host_id = builder.document_mut().add_simple(
        entity_type,
        vec![
            StepValue::String(host_guid_str),
            StepValue::Null,
            StepValue::String(host_label.to_owned()),
            StepValue::Null,
            StepValue::Null,
            StepValue::EntityRef(host_pl),
            StepValue::EntityRef(shape_id),
            StepValue::String(cage.member_ref.clone()),
            StepValue::Enum(predefined.to_owned()),
        ],
    )?;

    let _ = builder.add_property_set(
        Some(pset_name),
        None,
        &[host_id],
        &[
            PropertySpec::label("Reference", host_label.to_owned()),
            PropertySpec::bool("LoadBearing", true),
        ],
    )?;
    Ok((host_id, host_pl))
}

fn emit_rebar_bars<F>(
    builder: &mut IfcModelBuilder,
    cage: &RebarCage3D,
    host_label: &str,
    seed_scope: &str,
    parent_placement_id: u64,
    scale: f64,
    mut map_point: F,
) -> Result<Vec<u64>, AecrIfcError>
where
    F: FnMut([f64; 3]) -> [f64; 3],
{
    let mut bar_ids = Vec::with_capacity(cage.bars.len());
    let mut groups: BTreeMap<RebarGroupKey, (RebarGroupMeta, Vec<u64>)> = BTreeMap::new();
    let bar_pl =
        builder.add_local_placement(Some(parent_placement_id), [0.0, 0.0, 0.0], None, None)?;

    for (idx, bar) in cage.bars.iter().enumerate() {
        let mut pt_refs = Vec::with_capacity(bar.points_m.len());
        let mut last_pt_id = None;
        for &raw_pt in &bar.points_m {
            let mapped = map_point(raw_pt);
            let scaled = [
                clean_zero(mapped[0] * scale),
                clean_zero(mapped[1] * scale),
                clean_zero(mapped[2] * scale),
            ];
            let pt_id = builder.document_mut().intern_point3(scaled)?;
            if last_pt_id != Some(pt_id) {
                last_pt_id = Some(pt_id);
                pt_refs.push(StepValue::EntityRef(pt_id));
            }
        }
        if pt_refs.len() < 2 {
            return Err(AecrIfcError::InvalidModel(format!(
                "rebar bar {}-{} must have at least 2 distinct 3D points",
                cage.member_ref, bar.bar_mark
            )));
        }

        let polyline_id = builder
            .document_mut()
            .add_simple("IFCPOLYLINE", vec![StepValue::List(pt_refs)])?;
        let dia_m = f64::from(bar.diameter_mm) * 1.0e-3;
        let radius_u = 0.5 * dia_m * scale;
        let swept_id = builder.document_mut().add_simple(
            "IFCSWEPTDISKSOLID",
            vec![
                StepValue::EntityRef(polyline_id),
                StepValue::Real(radius_u),
                StepValue::Null,
                StepValue::Null,
                StepValue::Null,
            ],
        )?;
        let shape_id = emit_rebar_shape(builder, polyline_id, swept_id)?;

        let guid = deterministic_bar_guid(seed_scope, host_label, &cage.member_ref, idx, bar);
        let guid_str = validate_guid(&guid)?;
        let predefined_type = match bar.shape {
            Bs8666ShapeCode::Shape51 { .. } => "LIGATURE",
            Bs8666ShapeCode::Shape00 { .. }
            | Bs8666ShapeCode::Shape11 { .. }
            | Bs8666ShapeCode::Shape21 { .. } => "MAIN",
        };
        let bar_surface = match bar.grade {
            RebarGrade::B500A | RebarGrade::B500B | RebarGrade::B500C => "TEXTURED",
            RebarGrade::S250 => "PLAIN",
        };
        let dia_u = dia_m * scale;
        let area_m2 = bar.cross_section_area_m2();
        let len_u = bar.cut_length_m * scale;
        let type_size = bar.type_size();
        let steel_grade = bar.grade.steel_grade();
        let bar_name = format!("{}-{}", cage.member_ref, bar.bar_mark);
        let bar_desc = format!(
            "BS 8666:2020 Shape {} ({type_size}) d={}mm L={:.3}m m={:.3}kg",
            bar.shape_code, bar.diameter_mm, bar.cut_length_m, bar.mass_kg
        );

        let bar_id = builder.document_mut().add_simple(
            "IFCREINFORCINGBAR",
            vec![
                StepValue::String(guid_str),
                StepValue::Null,
                StepValue::String(bar_name),
                StepValue::String(bar_desc),
                StepValue::String(type_size.clone()),
                StepValue::EntityRef(bar_pl),
                StepValue::EntityRef(shape_id),
                StepValue::String(bar.bar_mark.clone()),
                StepValue::String(steel_grade.to_owned()),
                StepValue::Real(dia_u),
                StepValue::Real(area_m2),
                StepValue::Real(len_u),
                StepValue::Enum(predefined_type.to_owned()),
                StepValue::Enum(bar_surface.to_owned()),
            ],
        )?;
        bar_ids.push(bar_id);

        let key = RebarGroupKey {
            bar_mark: bar.bar_mark.clone(),
            shape_code: bar.shape_code.clone(),
            grade: bar.grade,
            diameter_mm: bar.diameter_mm,
            cut_length_bits: clean_zero(bar.cut_length_m).to_bits(),
            mass_bits: clean_zero(bar.mass_kg).to_bits(),
        };
        match groups.get_mut(&key) {
            Some((_, ids)) => ids.push(bar_id),
            None => {
                let cutting_length_mm = bar.bs8666_cutting_length_mm()?;
                let meta = RebarGroupMeta {
                    bar_mark: bar.bar_mark.clone(),
                    shape_code: bar.shape_code.clone(),
                    type_size,
                    steel_grade,
                    diameter_mm: bar.diameter_mm,
                    area_m2,
                    cut_length_m: bar.cut_length_m,
                    cutting_length_mm,
                    mass_kg: bar.mass_kg,
                    mandrel_diameter_mm: bar.mandrel_diameter_mm,
                    centerline_bend_radius_mm: bar.centerline_bend_radius_mm,
                };
                groups.insert(key, (meta, vec![bar_id]));
            }
        }
    }

    for (meta, ids) in groups.into_values() {
        let dia_u = f64::from(meta.diameter_mm) * 1.0e-3 * scale;
        let len_u = meta.cut_length_m * scale;
        let _ = builder.add_property_set(
            Some("Pset_ReinforcingBarPitchOfSteel"),
            Some("BS 8666:2020 reinforcing bar schedule properties"),
            &ids,
            &[
                PropertySpec::label("Reference", meta.type_size.clone()),
                PropertySpec::label("BarMark", meta.bar_mark),
                PropertySpec::label("ShapeCode", meta.shape_code),
                PropertySpec::label("TypeSize", meta.type_size),
                PropertySpec::label("SteelGrade", meta.steel_grade.to_owned()),
                PropertySpec::typed(
                    "NominalDiameter",
                    "IFCPOSITIVELENGTHMEASURE",
                    StepValue::Real(dia_u),
                ),
                PropertySpec::integer("NominalDiameterMm", i64::from(meta.diameter_mm)),
                PropertySpec::typed(
                    "CrossSectionArea",
                    "IFCAREAMEASURE",
                    StepValue::Real(meta.area_m2),
                ),
                PropertySpec::typed(
                    "BarLength",
                    "IFCPOSITIVELENGTHMEASURE",
                    StepValue::Real(len_u),
                ),
                PropertySpec::real("CutLengthM", meta.cut_length_m),
                PropertySpec::integer("CuttingLengthMm", i64::from(meta.cutting_length_mm)),
                PropertySpec::typed("MassKg", "IFCMASSMEASURE", StepValue::Real(meta.mass_kg)),
                PropertySpec::real("MandrelDiameterMm", meta.mandrel_diameter_mm),
                PropertySpec::real("CenterlineBendRadiusMm", meta.centerline_bend_radius_mm),
                PropertySpec::label("MemberRef", cage.member_ref.clone()),
                PropertySpec::label("HostName", host_label.to_owned()),
            ],
        )?;
        let _ = builder.add_element_quantity(
            Some("Qto_ReinforcingElementBaseQuantities"),
            Some("BS 8666:2020"),
            &ids,
            &[
                QuantitySpec::count("Count", 1.0),
                QuantitySpec::length("Length", len_u),
                QuantitySpec::weight("Weight", meta.mass_kg),
            ],
        )?;
    }

    Ok(bar_ids)
}

fn emit_rebar_shape(
    builder: &mut IfcModelBuilder,
    polyline_id: u64,
    swept_id: u64,
) -> Result<u64, AecrIfcError> {
    let geom_ctx = builder.geometric_context_id();
    let body_ctx = builder.body_subcontext_id();
    let axis_repr = builder.document_mut().add_simple(
        "IFCSHAPEREPRESENTATION",
        vec![
            StepValue::EntityRef(geom_ctx),
            StepValue::String("Axis".to_owned()),
            StepValue::String("Curve3D".to_owned()),
            StepValue::List(vec![StepValue::EntityRef(polyline_id)]),
        ],
    )?;
    let body_repr = builder.document_mut().add_simple(
        "IFCSHAPEREPRESENTATION",
        vec![
            StepValue::EntityRef(body_ctx),
            StepValue::String("Body".to_owned()),
            StepValue::String("AdvancedSweptSolid".to_owned()),
            StepValue::List(vec![StepValue::EntityRef(swept_id)]),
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

fn resolve_host_label<'a>(
    host_name: &'a str,
    member_ref: &'a str,
) -> Result<&'a str, AecrIfcError> {
    let trimmed_host = host_name.trim();
    if !trimmed_host.is_empty() {
        return Ok(trimmed_host);
    }
    let trimmed_ref = member_ref.trim();
    if !trimmed_ref.is_empty() {
        return Ok(trimmed_ref);
    }
    Err(AecrIfcError::InvalidModel(
        "rebar cage host_name and member_ref must not both be empty".to_owned(),
    ))
}

fn deterministic_host_guid(host_label: &str, member_ref: &str) -> ElementGuid {
    let seed = format!("aecr:rebar-host:v1:{host_label}:{member_ref}");
    ElementGuid::from_seed(seed.as_bytes())
}

fn deterministic_bar_guid(
    seed_scope: &str,
    host_label: &str,
    member_ref: &str,
    bar_idx: usize,
    bar: &RebarPolyline3D,
) -> ElementGuid {
    let seed = format!(
        "aecr:rebar-bar:v1:{seed_scope}:{host_label}:{member_ref}:{bar_idx}:{}:{}:{}",
        bar.bar_mark, bar.shape_code, bar.diameter_mm
    );
    ElementGuid::from_seed(seed.as_bytes())
}

#[inline]
const fn clean_zero(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use aecr_cost::rebar_cage::{H10, H16, H20, H25, RebarCage3D, RebarSpec, polyline_length_m};
    use ifcr::geom::{TessellationConfig, tessellate_products_bytes};
    use ifcr::schema::{
        IfcGuid, IfcLengthUnit, IfcModelBuilder, IfcModelConfig, IfcSchemaVersion, PropertyScalar,
        PropertyValue, QuantityKind, build_placement_table_bytes, build_spatial_tree_bytes,
        extract_elements_properties_bytes,
    };
    use ifcr::step::{
        EntityIndex, ParsedEntity, ScanLimits, StepValue, build_inverse_graph, index_bytes,
        parse_entity, parse_header, parse_simple_entity,
    };

    use super::{
        append_rebar_cage_to_ifc, export_rebar_cage_ifc43, export_rebar_cage_ifc43_with_config,
    };
    use crate::ifc::{AecrIfcError, IfcExportConfig};

    fn test_err(msg: impl Into<String>) -> AecrIfcError {
        AecrIfcError::InvalidModel(msg.into())
    }

    fn entity_slice<'a>(
        bytes: &'a [u8],
        index: &EntityIndex,
        entity_id: u64,
    ) -> Result<&'a [u8], AecrIfcError> {
        let span = index
            .get(entity_id)
            .ok_or_else(|| test_err(format!("missing entity #{entity_id}")))?;
        let start = usize::try_from(span.offset).map_err(|_| test_err("entity offset overflow"))?;
        let end = start
            .checked_add(span.len as usize)
            .ok_or_else(|| test_err("entity end overflow"))?;
        bytes
            .get(start..end)
            .ok_or_else(|| test_err(format!("truncated entity #{entity_id}")))
    }

    fn verify_all_entities_parse(
        bytes: &[u8],
        index: &EntityIndex,
        limits: &ScanLimits,
    ) -> Result<(), AecrIfcError> {
        for &id in index.ids() {
            let slice = entity_slice(bytes, index, id)?;
            let _ = parse_entity(slice, limits)?;
        }
        Ok(())
    }

    fn ids_of_type(index: &EntityIndex, type_name: &str) -> Vec<u64> {
        let Some(target_tid) = index.types.id_of(type_name) else {
            return Vec::new();
        };
        index
            .type_ids()
            .iter()
            .enumerate()
            .filter_map(|(slot, &tid)| {
                if tid == target_tid {
                    index.ids().get(slot).copied()
                } else {
                    None
                }
            })
            .collect()
    }

    fn verify_cage_ifc_roundtrip(
        cage: &RebarCage3D,
        host_name: &str,
        expected_host_type: &str,
        cfg: &IfcExportConfig,
        scale: f64,
    ) -> Result<(), AecrIfcError> {
        let step_a = export_rebar_cage_ifc43_with_config(cage, host_name, cfg)?;
        let step_b = export_rebar_cage_ifc43_with_config(cage, host_name, cfg)?;
        assert_eq!(
            step_a, step_b,
            "STEP export and GUIDs must be deterministic"
        );

        let bytes = step_a.as_bytes();
        let limits = ScanLimits::default();
        let header = parse_header(bytes, &limits)?;
        assert_eq!(
            IfcSchemaVersion::from_header(&header)?,
            IfcSchemaVersion::Ifc4x3Add2
        );

        let index = index_bytes(bytes, &limits)?;
        verify_all_entities_parse(bytes, &index, &limits)?;

        let inverse = build_inverse_graph(bytes, &index, &limits)?;
        let spatial = build_spatial_tree_bytes(bytes, &index, &limits)?;
        assert!(!spatial.is_empty());
        let placements = build_placement_table_bytes(bytes, &index, &limits)?;
        let world_mats = placements.eval_world_matrices_cpu();
        assert_eq!(world_mats.len(), placements.len());

        let mesh = tessellate_products_bytes(
            bytes,
            &index,
            &inverse,
            &placements,
            &TessellationConfig::default(),
            &limits,
        )?;
        assert!(mesh.element_count() >= 1);
        assert!(mesh.triangle_count() >= 12);

        let host_ids = ids_of_type(&index, expected_host_type);
        assert_eq!(host_ids.len(), 1);

        let bar_ids = ids_of_type(&index, "IFCREINFORCINGBAR");
        let swept_ids = ids_of_type(&index, "IFCSWEPTDISKSOLID");
        let poly_ids = ids_of_type(&index, "IFCPOLYLINE");
        assert_eq!(bar_ids.len(), cage.bar_count());
        assert_eq!(swept_ids.len(), cage.bar_count());
        assert_eq!(poly_ids.len(), cage.bar_count());

        let props = extract_elements_properties_bytes(bytes, &index, &inverse, &bar_ids, &limits)?;
        assert_eq!(props.len(), cage.bar_count());

        let mut seen_guids = BTreeSet::new();
        let mut parsed_total_mass_kg = 0.0_f64;
        let mut parsed_total_len_m = 0.0_f64;

        for ((&bar_id, expected_bar), elem_props) in bar_ids.iter().zip(&cage.bars).zip(&props) {
            let rec = parse_simple_entity(entity_slice(bytes, &index, bar_id)?, &limits)?;
            assert_eq!(rec.args.len(), 14);

            let StepValue::String(guid_str) = &rec.args[0] else {
                return Err(test_err("IFCREINFORCINGBAR missing GlobalId"));
            };
            let _ = IfcGuid::parse(guid_str)?;
            assert!(
                seen_guids.insert(guid_str.clone()),
                "duplicate bar GlobalId"
            );

            assert_eq!(
                rec.args[2],
                StepValue::String(format!("{}-{}", cage.member_ref, expected_bar.bar_mark))
            );
            assert_eq!(rec.args[4], StepValue::String(expected_bar.type_size()));
            assert_eq!(
                rec.args[7],
                StepValue::String(expected_bar.bar_mark.clone())
            );
            assert_eq!(
                rec.args[8],
                StepValue::String(expected_bar.grade.steel_grade().to_owned())
            );

            let StepValue::Real(dia_u) = rec.args[9] else {
                return Err(test_err("NominalDiameter must be Real"));
            };
            assert!((dia_u - f64::from(expected_bar.diameter_mm) * 1e-3 * scale).abs() < 1e-9);

            let StepValue::Real(area_m2) = rec.args[10] else {
                return Err(test_err("CrossSectionArea must be Real"));
            };
            assert!((area_m2 - expected_bar.cross_section_area_m2()).abs() < 1e-12);

            let StepValue::Real(len_u) = rec.args[11] else {
                return Err(test_err("BarLength must be Real"));
            };
            assert!((len_u - expected_bar.cut_length_m * scale).abs() < 1e-9);

            let StepValue::EntityRef(pds_id) = rec.args[6] else {
                return Err(test_err("IFCREINFORCINGBAR missing Representation"));
            };
            let pds = parse_simple_entity(entity_slice(bytes, &index, pds_id)?, &limits)?;
            let StepValue::List(repr_refs) = &pds.args[2] else {
                return Err(test_err(
                    "IFCPRODUCTDEFINITIONSHAPE missing Representations",
                ));
            };
            assert_eq!(repr_refs.len(), 2);

            let StepValue::EntityRef(axis_repr_id) = repr_refs[0] else {
                return Err(test_err("expected Axis ShapeRepresentation ref"));
            };
            let axis_repr =
                parse_simple_entity(entity_slice(bytes, &index, axis_repr_id)?, &limits)?;
            assert_eq!(axis_repr.args[1], StepValue::String("Axis".to_owned()));
            assert_eq!(axis_repr.args[2], StepValue::String("Curve3D".to_owned()));
            let StepValue::List(axis_items) = &axis_repr.args[3] else {
                return Err(test_err("Axis Items must be a list"));
            };
            let StepValue::EntityRef(poly_id) = axis_items[0] else {
                return Err(test_err("Axis item must be IFCPOLYLINE ref"));
            };

            let StepValue::EntityRef(body_repr_id) = repr_refs[1] else {
                return Err(test_err("expected Body ShapeRepresentation ref"));
            };
            let body_repr =
                parse_simple_entity(entity_slice(bytes, &index, body_repr_id)?, &limits)?;
            assert_eq!(body_repr.args[1], StepValue::String("Body".to_owned()));
            assert_eq!(
                body_repr.args[2],
                StepValue::String("AdvancedSweptSolid".to_owned())
            );
            let StepValue::List(body_items) = &body_repr.args[3] else {
                return Err(test_err("Body Items must be a list"));
            };
            let StepValue::EntityRef(swept_id) = body_items[0] else {
                return Err(test_err("Body item must be IFCSWEPTDISKSOLID ref"));
            };

            let swept = parse_simple_entity(entity_slice(bytes, &index, swept_id)?, &limits)?;
            assert_eq!(swept.type_name, "IFCSWEPTDISKSOLID");
            assert_eq!(swept.args[0], StepValue::EntityRef(poly_id));
            let StepValue::Real(radius_u) = swept.args[1] else {
                return Err(test_err("IFCSWEPTDISKSOLID Radius must be Real"));
            };
            assert!(
                (radius_u - 0.5 * f64::from(expected_bar.diameter_mm) * 1e-3 * scale).abs() < 1e-9
            );

            let poly = parse_simple_entity(entity_slice(bytes, &index, poly_id)?, &limits)?;
            assert_eq!(poly.type_name, "IFCPOLYLINE");
            let StepValue::List(pt_refs) = &poly.args[0] else {
                return Err(test_err("IFCPOLYLINE Points must be a list"));
            };
            assert_eq!(pt_refs.len(), expected_bar.points_m.len());
            let mut parsed_pts_m = Vec::with_capacity(pt_refs.len());
            for (pt_ref, exp_pt) in pt_refs.iter().zip(&expected_bar.points_m) {
                let StepValue::EntityRef(pid) = pt_ref else {
                    return Err(test_err("IFCPOLYLINE vertex must be EntityRef"));
                };
                let ParsedEntity::Simple(pt_rec) =
                    parse_entity(entity_slice(bytes, &index, *pid)?, &limits)?
                else {
                    return Err(test_err("IFCCARTESIANPOINT must be simple"));
                };
                let StepValue::List(coords) = &pt_rec.args[0] else {
                    return Err(test_err("IFCCARTESIANPOINT coords must be list"));
                };
                let mut pt_m = [0.0_f64; 3];
                for (axis, coord_val) in coords.iter().enumerate().take(3) {
                    let v = match coord_val {
                        StepValue::Real(r) => *r,
                        StepValue::Integer(n) => *n as f64,
                        _ => return Err(test_err("expected numeric point coord")),
                    };
                    pt_m[axis] = v / scale;
                    assert!((pt_m[axis] - exp_pt[axis]).abs() < 1e-9);
                }
                parsed_pts_m.push(pt_m);
            }
            let rt_len_m = polyline_length_m(&parsed_pts_m);
            assert!((rt_len_m - expected_bar.cut_length_m).abs() < 1e-9);

            let pset = elem_props
                .property_sets
                .iter()
                .find(|p| p.name.as_deref() == Some("Pset_ReinforcingBarPitchOfSteel"))
                .ok_or_else(|| test_err("missing Pset_ReinforcingBarPitchOfSteel"))?;
            let get_str = |name: &str| -> Result<&str, AecrIfcError> {
                let entry = pset
                    .properties
                    .iter()
                    .find(|e| e.name == name)
                    .ok_or_else(|| test_err(format!("missing property {name}")))?;
                match &entry.value {
                    PropertyValue::Single(Some(PropertyScalar::String(s))) => Ok(s.as_str()),
                    _ => Err(test_err(format!("property {name} not string"))),
                }
            };
            let get_real = |name: &str| -> Result<f64, AecrIfcError> {
                let entry = pset
                    .properties
                    .iter()
                    .find(|e| e.name == name)
                    .ok_or_else(|| test_err(format!("missing property {name}")))?;
                match &entry.value {
                    PropertyValue::Single(Some(PropertyScalar::Real(r))) => Ok(*r),
                    _ => Err(test_err(format!("property {name} not real"))),
                }
            };
            assert_eq!(get_str("BarMark")?, expected_bar.bar_mark);
            assert_eq!(get_str("ShapeCode")?, expected_bar.shape_code);
            assert_eq!(get_str("SteelGrade")?, expected_bar.grade.steel_grade());
            assert_eq!(get_str("MemberRef")?, cage.member_ref);
            assert_eq!(get_str("HostName")?, host_name);
            assert!((get_real("CutLengthM")? - expected_bar.cut_length_m).abs() < 1e-9);
            assert!((get_real("MassKg")? - expected_bar.mass_kg).abs() < 1e-9);

            let qto = elem_props
                .quantities
                .iter()
                .find(|q| q.name.as_deref() == Some("Qto_ReinforcingElementBaseQuantities"))
                .ok_or_else(|| test_err("missing Qto_ReinforcingElementBaseQuantities"))?;
            let q_weight = qto
                .quantities
                .iter()
                .find(|q| q.kind == QuantityKind::Weight)
                .ok_or_else(|| test_err("missing Weight quantity"))?;
            let q_len = qto
                .quantities
                .iter()
                .find(|q| q.kind == QuantityKind::Length)
                .ok_or_else(|| test_err("missing Length quantity"))?;
            assert!((q_weight.value - expected_bar.mass_kg).abs() < 1e-9);
            assert!((q_len.value / scale - expected_bar.cut_length_m).abs() < 1e-9);

            parsed_total_mass_kg += q_weight.value;
            parsed_total_len_m += q_len.value / scale;
        }

        assert!((parsed_total_mass_kg - cage.total_mass_kg()).abs() < 1e-9);
        assert!((parsed_total_len_m - cage.total_length_m()).abs() < 1e-9);
        Ok(())
    }

    #[test]
    fn beam_rebar_cage_ifc43_export_and_ifcr_roundtrip() -> Result<(), AecrIfcError> {
        let spec = RebarSpec::beam("B-101", 0.30, 0.60, 6.00, 0.035, 2, H16, 3, H20, H10, 0.20)
            .with_end_zone_links(0.10, None)
            .with_end_hooks(true);
        let cage = RebarCage3D::generate_beam(&spec)?;

        let step = export_rebar_cage_ifc43(&cage, "B-101")?;
        assert!(step.contains("IFCREINFORCINGBAR"));
        assert!(step.contains("IFCSWEPTDISKSOLID"));
        assert!(step.contains("IFCPOLYLINE"));
        assert!(step.contains("Pset_ReinforcingBarPitchOfSteel"));
        assert!(step.contains("'B500B'"));

        verify_cage_ifc_roundtrip(&cage, "B-101", "IFCBEAM", &IfcExportConfig::default(), 1.0)
    }

    #[test]
    fn column_rebar_cage_ifc43_export_and_ifcr_roundtrip() -> Result<(), AecrIfcError> {
        let spec = RebarSpec::column("C-201", 0.45, 0.45, 3.60, 0.040, 3, 3, H25, H10, 0.15)
            .with_side_bars(2, H20)
            .with_end_zone_links(0.10, None);
        let cage = RebarCage3D::generate_column(&spec)?;

        verify_cage_ifc_roundtrip(
            &cage,
            "C-201",
            "IFCCOLUMN",
            &IfcExportConfig::default(),
            1.0,
        )
    }

    #[test]
    fn pad_footing_millimetre_export_and_append_helper() -> Result<(), AecrIfcError> {
        let spec = RebarSpec::pad_footing("F-301", 2.0, 0.50, 2.0, 0.050, 6, H16);
        let cage = RebarCage3D::generate_pad_footing(&spec)?;

        let mm_cfg = IfcExportConfig {
            length_unit: IfcLengthUnit::Millimetre,
            ..IfcExportConfig::default()
        };
        verify_cage_ifc_roundtrip(&cage, "F-301", "IFCFOOTING", &mm_cfg, 1000.0)?;

        let mut builder = IfcModelBuilder::new(IfcModelConfig::default())?;
        let proj = builder.add_project("AppendProj", None)?;
        let pl = builder.add_local_placement(None, [0.0, 0.0, 0.0], None, None)?;
        let site = builder.add_site("Site", None, Some(pl), None, None)?;
        let bldg = builder.add_building("Bldg", None, Some(pl), None, None)?;
        let storey = builder.add_storey("L1", None, Some(pl), Some(0.0))?;
        let _ = builder.add_rel_aggregates(proj, &[site])?;
        let _ = builder.add_rel_aggregates(site, &[bldg])?;
        let _ = builder.add_rel_aggregates(bldg, &[storey])?;
        let host =
            builder.add_beam(ifcr::schema::ElementArgs::new("HOST-BM").with_placement(pl))?;
        let _ = builder.add_rel_contained_in_spatial_structure(storey, &[host])?;

        let bar_ids =
            append_rebar_cage_to_ifc(&mut builder, &cage, "HOST-BM", Some(host), Some(pl), 1.0)?;
        assert_eq!(bar_ids.len(), cage.bar_count());

        let step = builder.to_step_string()?;
        let index = index_bytes(step.as_bytes(), &ScanLimits::default())?;
        assert_eq!(
            ids_of_type(&index, "IFCREINFORCINGBAR").len(),
            cage.bar_count()
        );
        Ok(())
    }

    #[test]
    fn rejects_invalid_rebar_cage_and_scale() -> Result<(), AecrIfcError> {
        let spec = RebarSpec::beam("B-ERR", 0.30, 0.50, 4.0, 0.035, 2, H16, 2, H20, H10, 0.20);
        let mut tampered = RebarCage3D::generate_beam(&spec)?;
        tampered.bars[0].points_m[0][2] = 0.499;
        assert!(export_rebar_cage_ifc43(&tampered, "B-ERR").is_err());

        let valid = RebarCage3D::generate_beam(&spec)?;
        let mut builder = IfcModelBuilder::new(IfcModelConfig::default())?;
        assert!(append_rebar_cage_to_ifc(&mut builder, &valid, "B-ERR", None, None, 0.0).is_err());
        assert!(export_rebar_cage_ifc43(&valid, "   ").is_ok());
        Ok(())
    }
}
