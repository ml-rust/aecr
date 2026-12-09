//! Lossless export from [`aecr_pig::PigSnapshot`] to IFC4.3 ADD2 STEP Part 21.

use std::collections::BTreeMap;
use std::io::Write;

use aecr_cost::rebar_cage::RebarCage3D;
use aecr_pig::{
    DatumAnchor, ElementGuid, NodeId, NodeKind, NodePayload, PigNode, PigSnapshot,
    SharedCoordinates, parse_physics_spec,
};
use ifcr::schema::{IfcGuid, IfcModelBuilder, IfcModelConfig, IfcSchemaVersion};
use ifcr::step::StepValue;

use super::config::IfcExportConfig;
use super::error::AecrIfcError;
use super::export_arch::{
    build_box_placement_and_shape, export_box_solid, export_cylinder_solid, export_slab,
    export_wall,
};
use super::export_civil::{CustomDomain, detect_custom_domain, export_alignment, export_tin};
use super::export_domain::{
    eval_pig_placements, export_physics_element, export_roof, export_stair,
};
use super::export_rebar::export_pig_rebar_cage;
use super::pset::attach_pig_pset;

#[derive(Debug, Clone, Copy)]
pub(crate) struct ParentTarget {
    pub spatial_id: u64,
    pub placement_id: u64,
    pub origin_shifted_m: [f64; 3],
}

#[derive(Debug, Clone)]
pub(crate) struct HostMemberTarget {
    pub entity_id: u64,
    pub placement_id: u64,
    pub name: String,
}

pub(crate) struct SpatialRoot {
    pub builder: IfcModelBuilder,
    pub shift: [f64; 3],
    pub scale: f64,
    pub site: ParentTarget,
    pub building: ParentTarget,
}

pub(crate) struct ExportCtx<'a> {
    pub snapshot: &'a PigSnapshot,
    pub cfg: &'a IfcExportConfig,
    pub builder: IfcModelBuilder,
    pub shift: [f64; 3],
    pub scale: f64,
    pub site: ParentTarget,
    pub building: ParentTarget,
    pub levels: BTreeMap<NodeId, ParentTarget>,
    pub placements: BTreeMap<NodeId, [f64; 16]>,
    pub structural_hosts: BTreeMap<NodeId, HostMemberTarget>,
    pub contained: BTreeMap<u64, Vec<u64>>,
    pub building_children: Vec<u64>,
    pub storey_children: BTreeMap<u64, Vec<u64>>,
}

impl<'a> ExportCtx<'a> {
    pub(crate) fn record_contained(&mut self, spatial_id: u64, product_id: u64) {
        self.contained
            .entry(spatial_id)
            .or_default()
            .push(product_id);
    }

    pub(crate) fn resolve_parent(
        &self,
        node: &PigNode,
        fallback: ParentTarget,
        extra_anchor: Option<&DatumAnchor>,
    ) -> ParentTarget {
        if let Some(level_id) = level_id_from_anchor(extra_anchor)
            && let Some(&target) = self.levels.get(&level_id)
        {
            return target;
        }
        for anchor in &node.anchors {
            if let Some(level_id) = level_id_from_anchor(Some(anchor))
                && let Some(&target) = self.levels.get(&level_id)
            {
                return target;
            }
        }
        fallback
    }

    pub(crate) fn rel_loc_unit(&self, world_m: [f64; 3], parent: ParentTarget) -> [f64; 3] {
        [
            (world_m[0] - self.shift[0] - parent.origin_shifted_m[0]) * self.scale,
            (world_m[1] - self.shift[1] - parent.origin_shifted_m[1]) * self.scale,
            (world_m[2] - self.shift[2] - parent.origin_shifted_m[2]) * self.scale,
        ]
    }
}

/// Exports a complete [`PigSnapshot`] into an IFC4.3 ADD2 STEP Part 21 string.
pub fn export_pig_to_ifc(
    snapshot: &PigSnapshot,
    cfg: &IfcExportConfig,
) -> Result<String, AecrIfcError> {
    let ctx = build_ifc_model(snapshot, cfg)?;
    Ok(ctx.builder.to_step_string()?)
}

/// Streams an exported [`PigSnapshot`] as IFC4.3 ADD2 STEP Part 21 into any [`Write`] sink.
pub fn write_pig_to_ifc<W: Write>(
    snapshot: &PigSnapshot,
    writer: W,
    cfg: &IfcExportConfig,
) -> Result<(), AecrIfcError> {
    let ctx = build_ifc_model(snapshot, cfg)?;
    Ok(ctx.builder.write_step_to(writer)?)
}

pub(crate) fn init_spatial_root(
    cfg: &IfcExportConfig,
    file_stem: &str,
) -> Result<SpatialRoot, AecrIfcError> {
    init_spatial_root_with_coords(cfg, file_stem, None)
}

pub(crate) fn init_spatial_root_with_coords(
    cfg: &IfcExportConfig,
    file_stem: &str,
    shared_coords: Option<&SharedCoordinates>,
) -> Result<SpatialRoot, AecrIfcError> {
    let (shift, scale) = cfg.validated_transform()?;
    let model_cfg = IfcModelConfig {
        schema: IfcSchemaVersion::Ifc4x3Add2,
        length_unit: cfg.length_unit,
        file_name: format!("{}.ifc", sanitize_file_stem(file_stem)),
        author: vec![cfg.author.clone()],
        organization: vec![cfg.organization.clone()],
        preprocessor_version: "aecr".to_owned(),
        originating_system: "aecr".to_owned(),
        ..IfcModelConfig::default()
    };
    let mut builder = IfcModelBuilder::new(model_cfg)?;

    let has_epsg = shared_coords.and_then(|c| c.crs_epsg).is_some();
    if has_epsg {
        if let Some(coords) = shared_coords {
            emit_shared_coords_georef(&mut builder, coords)?;
        }
    } else if cfg.origin_shift_m.is_some() {
        emit_origin_shift_georef(&mut builder, shift)?;
    }

    let proj_id = builder.add_project(&cfg.project_name, None)?;
    let site_pl = builder.add_local_placement(None, [0.0, 0.0, 0.0], None, None)?;
    let site_id = builder.add_site(&cfg.site_name, None, Some(site_pl), None, Some(0.0))?;
    let bldg_pl = builder.add_local_placement(Some(site_pl), [0.0, 0.0, 0.0], None, None)?;
    let bldg_id = builder.add_building(&cfg.building_name, None, Some(bldg_pl), None, None)?;
    let _ = builder.add_rel_aggregates(proj_id, &[site_id])?;
    let _ = builder.add_rel_aggregates(site_id, &[bldg_id])?;

    Ok(SpatialRoot {
        builder,
        shift,
        scale,
        site: ParentTarget {
            spatial_id: site_id,
            placement_id: site_pl,
            origin_shifted_m: [0.0, 0.0, 0.0],
        },
        building: ParentTarget {
            spatial_id: bldg_id,
            placement_id: bldg_pl,
            origin_shifted_m: [0.0, 0.0, 0.0],
        },
    })
}

fn build_ifc_model<'a>(
    snapshot: &'a PigSnapshot,
    cfg: &'a IfcExportConfig,
) -> Result<ExportCtx<'a>, AecrIfcError> {
    let root = init_spatial_root_with_coords(
        cfg,
        &cfg.project_name,
        Some(&snapshot.bim_context.shared_coords),
    )?;
    let placements = eval_pig_placements(snapshot)?;
    let mut ctx = ExportCtx {
        snapshot,
        cfg,
        builder: root.builder,
        shift: root.shift,
        scale: root.scale,
        site: root.site,
        building: root.building,
        levels: BTreeMap::new(),
        placements,
        structural_hosts: BTreeMap::new(),
        contained: BTreeMap::new(),
        building_children: Vec::new(),
        storey_children: BTreeMap::new(),
    };

    export_levels(&mut ctx)?;
    export_spaces(&mut ctx)?;
    export_elements(&mut ctx)?;
    finalize_spatial_relations(&mut ctx)?;

    Ok(ctx)
}

fn emit_shared_coords_georef(
    builder: &mut IfcModelBuilder,
    coords: &SharedCoordinates,
) -> Result<(), AecrIfcError> {
    coords.validate()?;
    let Some(epsg_code) = coords.crs_epsg else {
        return Ok(());
    };
    let ctx_id = builder.geometric_context_id();
    let metre_id = builder.document_mut().add_simple(
        "IFCSIUNIT",
        vec![
            StepValue::Derived,
            StepValue::Enum("LENGTHUNIT".to_owned()),
            StepValue::Null,
            StepValue::Enum("METRE".to_owned()),
        ],
    )?;
    let crs_id = builder.document_mut().add_simple(
        "IFCPROJECTEDCRS",
        vec![
            StepValue::String(format!("EPSG:{epsg_code}")),
            StepValue::String("AECR Shared Coordinates".to_owned()),
            StepValue::String("WGS84".to_owned()),
            StepValue::Null,
            StepValue::Null,
            StepValue::Null,
            StepValue::EntityRef(metre_id),
        ],
    )?;
    let (sin_tn, cos_tn) = coords.true_north_rad.sin_cos();
    let _ = builder.document_mut().add_simple(
        "IFCMAPCONVERSION",
        vec![
            StepValue::EntityRef(ctx_id),
            StepValue::EntityRef(crs_id),
            StepValue::Real(coords.survey_point_m[0]),
            StepValue::Real(coords.survey_point_m[1]),
            StepValue::Real(coords.survey_point_m[2]),
            StepValue::Real(cos_tn),
            StepValue::Real(sin_tn),
            StepValue::Real(1.0),
        ],
    )?;
    Ok(())
}

fn emit_origin_shift_georef(
    builder: &mut IfcModelBuilder,
    shift: [f64; 3],
) -> Result<(), AecrIfcError> {
    let ctx_id = builder.geometric_context_id();
    let metre_id = builder.document_mut().add_simple(
        "IFCSIUNIT",
        vec![
            StepValue::Derived,
            StepValue::Enum("LENGTHUNIT".to_owned()),
            StepValue::Null,
            StepValue::Enum("METRE".to_owned()),
        ],
    )?;
    let crs_id = builder.document_mut().add_simple(
        "IFCPROJECTEDCRS",
        vec![
            StepValue::String("LOCAL".to_owned()),
            StepValue::String("AECR Origin Shift".to_owned()),
            StepValue::Null,
            StepValue::Null,
            StepValue::Null,
            StepValue::Null,
            StepValue::EntityRef(metre_id),
        ],
    )?;
    let _ = builder.document_mut().add_simple(
        "IFCMAPCONVERSION",
        vec![
            StepValue::EntityRef(ctx_id),
            StepValue::EntityRef(crs_id),
            StepValue::Real(shift[0]),
            StepValue::Real(shift[1]),
            StepValue::Real(shift[2]),
            StepValue::Real(1.0),
            StepValue::Real(0.0),
            StepValue::Real(1.0),
        ],
    )?;
    Ok(())
}

fn export_levels(ctx: &mut ExportCtx<'_>) -> Result<(), AecrIfcError> {
    for (&node_id, node) in &ctx.snapshot.nodes {
        let NodePayload::Level { elevation_m, name } = &node.payload else {
            continue;
        };
        let guid_str = validate_guid(&node.guid)?;
        let elev_shifted_m = elevation_m - ctx.shift[2];
        let elev_unit = elev_shifted_m * ctx.scale;
        let storey_pl = ctx.builder.add_local_placement(
            Some(ctx.building.placement_id),
            [0.0, 0.0, elev_unit],
            None,
            None,
        )?;
        let long_name = if node.name.is_empty() || node.name == *name {
            StepValue::Null
        } else {
            StepValue::String(node.name.clone())
        };
        let storey_id = ctx.builder.document_mut().add_simple(
            "IFCBUILDINGSTOREY",
            vec![
                StepValue::String(guid_str),
                StepValue::Null,
                StepValue::String(name.clone()),
                StepValue::Null,
                StepValue::Null,
                StepValue::EntityRef(storey_pl),
                StepValue::Null,
                long_name,
                StepValue::Enum("ELEMENT".to_owned()),
                StepValue::Real(elev_unit),
            ],
        )?;
        if ctx.cfg.embed_pig_pset {
            attach_pig_pset(
                &mut ctx.builder,
                storey_id,
                node,
                ctx.snapshot,
                "Level",
                None,
            )?;
        }
        ctx.building_children.push(storey_id);
        ctx.levels.insert(
            node_id,
            ParentTarget {
                spatial_id: storey_id,
                placement_id: storey_pl,
                origin_shifted_m: [0.0, 0.0, elev_shifted_m],
            },
        );
    }
    Ok(())
}

fn export_spaces(ctx: &mut ExportCtx<'_>) -> Result<(), AecrIfcError> {
    for node in ctx.snapshot.nodes.values() {
        if node.kind != NodeKind::Space {
            continue;
        }
        let parent = ctx.resolve_parent(node, ctx.building, None);
        let (pl_id, repr_val) = if let NodePayload::BoxSolid { origin, size } = node.payload {
            let (pl, shape) = build_box_placement_and_shape(ctx, node, parent, origin, size)?;
            (pl, StepValue::EntityRef(shape))
        } else {
            let pl = ctx.builder.add_local_placement(
                Some(parent.placement_id),
                [0.0, 0.0, 0.0],
                None,
                None,
            )?;
            (pl, StepValue::Null)
        };
        let guid_str = validate_guid(&node.guid)?;
        let space_id = ctx.builder.document_mut().add_simple(
            "IFCSPACE",
            vec![
                StepValue::String(guid_str),
                StepValue::Null,
                StepValue::String(node.name.clone()),
                StepValue::Null,
                StepValue::Null,
                StepValue::EntityRef(pl_id),
                repr_val,
                StepValue::Null,
                StepValue::Enum("ELEMENT".to_owned()),
                StepValue::Enum("SPACE".to_owned()),
                StepValue::Null,
            ],
        )?;
        if ctx.cfg.embed_pig_pset {
            attach_pig_pset(
                &mut ctx.builder,
                space_id,
                node,
                ctx.snapshot,
                "Space",
                None,
            )?;
        }
        if parent.spatial_id == ctx.building.spatial_id {
            ctx.building_children.push(space_id);
        } else {
            ctx.storey_children
                .entry(parent.spatial_id)
                .or_default()
                .push(space_id);
        }
    }
    Ok(())
}

fn export_elements(ctx: &mut ExportCtx<'_>) -> Result<(), AecrIfcError> {
    let mut deferred_rebar: Vec<(&PigNode, Box<RebarCage3D>)> = Vec::new();
    for node in ctx.snapshot.nodes.values() {
        if node.kind == NodeKind::Space {
            continue;
        }
        match &node.payload {
            NodePayload::BoxSolid { origin, size } => {
                export_box_solid(ctx, node, *origin, *size)?;
            }
            NodePayload::CylinderSolid {
                origin,
                axis,
                radius,
                height,
            } => {
                export_cylinder_solid(ctx, node, *origin, *axis, *radius, *height)?;
            }
            NodePayload::CustomJson(val) => {
                if let Some(physics) = parse_physics_spec(node)? {
                    export_physics_element(ctx, node, &physics)?;
                } else if let Some(domain) = detect_custom_domain(val)? {
                    match domain {
                        CustomDomain::Wall(wall) => export_wall(ctx, node, &wall)?,
                        CustomDomain::Slab(slab) => export_slab(ctx, node, &slab)?,
                        CustomDomain::Stair(stair) => export_stair(ctx, node, &stair)?,
                        CustomDomain::Roof(roof) => export_roof(ctx, node, &roof)?,
                        CustomDomain::Alignment(align) => export_alignment(ctx, node, &align)?,
                        CustomDomain::Tin(tin) => export_tin(ctx, node, &tin)?,
                        CustomDomain::RebarCage(cage) => deferred_rebar.push((node, cage)),
                    }
                }
            }
            NodePayload::DatumPlane { .. }
            | NodePayload::GridAxis { .. }
            | NodePayload::Level { .. }
            | NodePayload::ScalarParam { .. }
            | NodePayload::Placement { .. }
            | NodePayload::CustomMsgPack(_) => {}
        }
    }
    for (node, cage) in deferred_rebar {
        export_pig_rebar_cage(ctx, node, &cage)?;
    }
    Ok(())
}

fn finalize_spatial_relations(ctx: &mut ExportCtx<'_>) -> Result<(), AecrIfcError> {
    if !ctx.building_children.is_empty() {
        let _ = ctx
            .builder
            .add_rel_aggregates(ctx.building.spatial_id, &ctx.building_children)?;
    }
    for (storey_id, children) in std::mem::take(&mut ctx.storey_children) {
        if !children.is_empty() {
            let _ = ctx.builder.add_rel_aggregates(storey_id, &children)?;
        }
    }
    for (spatial_id, prods) in std::mem::take(&mut ctx.contained) {
        if !prods.is_empty() {
            let _ = ctx
                .builder
                .add_rel_contained_in_spatial_structure(spatial_id, &prods)?;
        }
    }
    Ok(())
}

pub(crate) fn validate_guid(guid: &ElementGuid) -> Result<String, AecrIfcError> {
    let parsed: IfcGuid = guid.to_ifc_guid()?;
    Ok(parsed.to_string_22())
}

fn level_id_from_anchor(anchor: Option<&DatumAnchor>) -> Option<NodeId> {
    match anchor? {
        DatumAnchor::LevelDatum { level_id, .. }
        | DatumAnchor::GridIntersection {
            level: level_id, ..
        } => Some(*level_id),
        _ => None,
    }
}

fn sanitize_file_stem(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
            out.push(c);
        } else if c.is_ascii_whitespace() {
            out.push('_');
        }
    }
    if out.is_empty() {
        "model".to_owned()
    } else {
        out
    }
}
