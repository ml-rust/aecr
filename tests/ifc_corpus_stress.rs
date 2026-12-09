#![forbid(unsafe_code)]
//! Multi-model IFC4 / IFC4.3 corpus stress tests for [`aecr::ifc::import_ifc_bytes`].
//!
//! Exercises architectural, structural, MEP, and `IfcMappedItem`-instanced STEP models,
//! checking deterministic [`PigGraph::root_hash`] parity and zero silent drops.

use aecr::ifc::{AecrIfcError, IfcImportConfig, IfcImportReport, import_ifc_bytes};
use aecr::pig::{ContentHash, NodePayload, PigGraph};
use ifcr::schema::{
    ElementArgs, IfcLengthUnit, IfcModelBuilder, IfcModelConfig, IfcSchemaVersion, OpeningFillArgs,
};
use ifcr::step::StepValue;

fn test_err(msg: impl Into<String>) -> AecrIfcError {
    AecrIfcError::InvalidModel(msg.into())
}

fn init_builder(
    schema: IfcSchemaVersion,
    length_unit: IfcLengthUnit,
    project_name: &str,
) -> Result<(IfcModelBuilder, u64, u64), AecrIfcError> {
    let cfg = IfcModelConfig {
        schema,
        length_unit,
        file_name: format!("{project_name}.ifc"),
        ..IfcModelConfig::default()
    };
    let mut mb = IfcModelBuilder::new(cfg)?;
    let proj = mb.add_project(project_name, None)?;
    let site_pl = mb.add_local_placement(None, [0.0, 0.0, 0.0], None, None)?;
    let site = mb.add_site("CorpusSite", None, Some(site_pl), None, Some(0.0))?;
    let bldg_pl = mb.add_local_placement(Some(site_pl), [0.0, 0.0, 0.0], None, None)?;
    let bldg = mb.add_building("CorpusBldg", None, Some(bldg_pl), None, None)?;
    let _ = mb.add_rel_aggregates(proj, &[site])?;
    let _ = mb.add_rel_aggregates(site, &[bldg])?;
    Ok((mb, bldg, bldg_pl))
}

fn add_proxy_entity(
    mb: &mut IfcModelBuilder,
    tag: &str,
    name: &str,
    pl_id: u64,
    shape_id: u64,
) -> Result<u64, AecrIfcError> {
    let guid = mb.next_guid(tag).to_string_22();
    let id = mb.document_mut().add_simple(
        "IFCBUILDINGELEMENTPROXY",
        vec![
            StepValue::String(guid),
            StepValue::Null,
            StepValue::String(name.to_owned()),
            StepValue::Null,
            StepValue::Null,
            StepValue::EntityRef(pl_id),
            StepValue::EntityRef(shape_id),
            StepValue::String(tag.to_owned()),
            StepValue::Enum("NOTDEFINED".to_owned()),
        ],
    )?;
    Ok(id)
}

fn add_column_entity(
    mb: &mut IfcModelBuilder,
    tag: &str,
    name: &str,
    pl_id: u64,
    shape_id: u64,
) -> Result<u64, AecrIfcError> {
    let guid = mb.next_guid(tag).to_string_22();
    let id = mb.document_mut().add_simple(
        "IFCCOLUMN",
        vec![
            StepValue::String(guid),
            StepValue::Null,
            StepValue::String(name.to_owned()),
            StepValue::Null,
            StepValue::Null,
            StepValue::EntityRef(pl_id),
            StepValue::EntityRef(shape_id),
            StepValue::String(tag.to_owned()),
            StepValue::Enum("COLUMN".to_owned()),
        ],
    )?;
    Ok(id)
}

fn add_beam_entity(
    mb: &mut IfcModelBuilder,
    tag: &str,
    name: &str,
    pl_id: u64,
    shape_id: u64,
) -> Result<u64, AecrIfcError> {
    let guid = mb.next_guid(tag).to_string_22();
    let id = mb.document_mut().add_simple(
        "IFCBEAM",
        vec![
            StepValue::String(guid),
            StepValue::Null,
            StepValue::String(name.to_owned()),
            StepValue::Null,
            StepValue::Null,
            StepValue::EntityRef(pl_id),
            StepValue::EntityRef(shape_id),
            StepValue::String(tag.to_owned()),
            StepValue::Enum("BEAM".to_owned()),
        ],
    )?;
    Ok(id)
}

fn add_slab_entity(
    mb: &mut IfcModelBuilder,
    tag: &str,
    name: &str,
    pl_id: u64,
    shape_id: u64,
) -> Result<u64, AecrIfcError> {
    let guid = mb.next_guid(tag).to_string_22();
    let id = mb.document_mut().add_simple(
        "IFCSLAB",
        vec![
            StepValue::String(guid),
            StepValue::Null,
            StepValue::String(name.to_owned()),
            StepValue::Null,
            StepValue::Null,
            StepValue::EntityRef(pl_id),
            StepValue::EntityRef(shape_id),
            StepValue::String(tag.to_owned()),
            StepValue::Enum("FLOOR".to_owned()),
        ],
    )?;
    Ok(id)
}

fn add_space_entity(
    mb: &mut IfcModelBuilder,
    tag: &str,
    name: &str,
    pl_id: u64,
    shape_id: u64,
) -> Result<u64, AecrIfcError> {
    let guid = mb.next_guid(tag).to_string_22();
    let id = mb.document_mut().add_simple(
        "IFCSPACE",
        vec![
            StepValue::String(guid),
            StepValue::Null,
            StepValue::String(name.to_owned()),
            StepValue::Null,
            StepValue::Null,
            StepValue::EntityRef(pl_id),
            StepValue::EntityRef(shape_id),
            StepValue::String(name.to_owned()),
            StepValue::Enum("ELEMENT".to_owned()),
            StepValue::Enum("INTERNAL".to_owned()),
            StepValue::Real(0.0),
        ],
    )?;
    Ok(id)
}

fn add_circle_profile(
    mb: &mut IfcModelBuilder,
    name: &str,
    radius: f64,
) -> Result<u64, AecrIfcError> {
    let id = mb.document_mut().add_simple(
        "IFCCIRCLEPROFILEDEF",
        vec![
            StepValue::Enum("AREA".to_owned()),
            StepValue::String(name.to_owned()),
            StepValue::Null,
            StepValue::Real(radius),
        ],
    )?;
    Ok(id)
}

fn add_ishape_profile(
    mb: &mut IfcModelBuilder,
    name: &str,
    width: f64,
    depth: f64,
    web_thick: f64,
    flange_thick: f64,
) -> Result<u64, AecrIfcError> {
    let id = mb.document_mut().add_simple(
        "IFCISHAPEPROFILEDEF",
        vec![
            StepValue::Enum("AREA".to_owned()),
            StepValue::String(name.to_owned()),
            StepValue::Null,
            StepValue::Real(width),
            StepValue::Real(depth),
            StepValue::Real(web_thick),
            StepValue::Real(flange_thick),
            StepValue::Null,
            StepValue::Null,
            StepValue::Null,
        ],
    )?;
    Ok(id)
}

fn verify_deterministic_import(
    step_bytes: &[u8],
) -> Result<(PigGraph, IfcImportReport), AecrIfcError> {
    let cfg = IfcImportConfig::default();
    let (graph_a, report_a) = import_ifc_bytes(step_bytes, &cfg)?;
    let (graph_b, report_b) = import_ifc_bytes(step_bytes, &cfg)?;

    let hash_a = graph_a.root_hash();
    let hash_b = graph_b.root_hash();
    assert_ne!(hash_a, ContentHash::ZERO);
    assert_eq!(hash_a, hash_b, "PigGraph::root_hash must be deterministic");
    assert_eq!(report_a, report_b);
    assert!(
        report_a.warnings.is_empty(),
        "expected zero silent drops or warnings, got: {:?}",
        report_a.warnings
    );
    Ok((graph_a, report_a))
}

/// Builds a 3-storey architectural IFC4.3 model with walls, doors, windows, slabs with shaft voids,
/// and room spaces.
fn build_architectural_ifc43() -> Result<String, AecrIfcError> {
    let (mut mb, bldg, bldg_pl) = init_builder(
        IfcSchemaVersion::Ifc4x3Add2,
        IfcLengthUnit::Metre,
        "ArchMultiStorey",
    )?;
    let mut storey_ids = Vec::new();

    for level_idx in 0..3usize {
        let elev = (level_idx as f64) * 3.5;
        let storey_pl = mb.add_local_placement(Some(bldg_pl), [0.0, 0.0, elev], None, None)?;
        let storey = mb.add_storey(
            &format!("Level-{:02}", level_idx + 1),
            None,
            Some(storey_pl),
            Some(elev),
        )?;
        storey_ids.push(storey);

        let mut contained = Vec::new();
        let mut spaces = Vec::new();

        // 2 room spaces per storey.
        for s_idx in 0..2usize {
            let sp_pl = mb.add_local_placement(
                Some(storey_pl),
                [2.5 + (s_idx as f64) * 5.0, 3.0, 0.0],
                None,
                None,
            )?;
            let sp_prof = mb.add_rectangle_profile(None, None, 4.5, 5.0)?;
            let sp_solid = mb.add_extruded_area_solid(sp_prof, None, [0.0, 0.0, 1.0], 3.0)?;
            let sp_shape = mb.add_product_definition_shape("Body", "SweptSolid", &[sp_solid])?;
            let sp_id = add_space_entity(
                &mut mb,
                &format!("SP-{level_idx}-{s_idx}"),
                &format!("Room-L{}-{}", level_idx + 1, s_idx + 1),
                sp_pl,
                sp_shape,
            )?;
            spaces.push(sp_id);
        }
        let _ = mb.add_rel_aggregates(storey, &spaces)?;

        // 1 floor slab with 1 shaft opening per storey.
        let slab_pl = mb.add_local_placement(Some(storey_pl), [5.0, 3.0, 0.0], None, None)?;
        let slab_prof = mb.add_rectangle_profile(None, None, 10.0, 6.0)?;
        let slab_solid = mb.add_extruded_area_solid(slab_prof, None, [0.0, 0.0, -1.0], 0.25)?;
        let slab_shape = mb.add_product_definition_shape("Body", "SweptSolid", &[slab_solid])?;
        let slab_id = add_slab_entity(
            &mut mb,
            &format!("SLAB-{level_idx}"),
            &format!("Slab-L{}", level_idx + 1),
            slab_pl,
            slab_shape,
        )?;
        let void_pl = mb.add_local_placement(Some(slab_pl), [2.0, 1.0, 0.0], None, None)?;
        let void_prof = mb.add_rectangle_profile(None, None, 1.5, 1.5)?;
        let void_solid = mb.add_extruded_area_solid(void_prof, None, [0.0, 0.0, -1.0], 0.30)?;
        let void_shape = mb.add_product_definition_shape("Body", "SweptSolid", &[void_solid])?;
        let void_id = mb.add_opening(
            ElementArgs::new(&format!("SHAFT-L{}", level_idx + 1))
                .with_placement(void_pl)
                .with_representation(void_shape),
        )?;
        let _ = mb.add_rel_voids_element(slab_id, void_id)?;
        contained.push(slab_id);

        // 4 perimeter walls per storey, alternating door and window openings.
        let wall_specs: [([f64; 3], [f64; 3], f64); 4] = [
            ([0.0, 0.0, 0.0], [1.0, 0.0, 0.0], 10.0),
            ([10.0, 0.0, 0.0], [0.0, 1.0, 0.0], 6.0),
            ([10.0, 6.0, 0.0], [-1.0, 0.0, 0.0], 10.0),
            ([0.0, 6.0, 0.0], [0.0, -1.0, 0.0], 6.0),
        ];
        for (w_idx, &(origin, ref_dir, len)) in wall_specs.iter().enumerate() {
            let wall_pl = mb.add_local_placement(
                Some(storey_pl),
                origin,
                Some([0.0, 0.0, 1.0]),
                Some(ref_dir),
            )?;
            let pos2 = mb
                .document_mut()
                .intern_axis2_placement_2d([0.5 * len, 0.0], None)?;
            let wall_prof = mb.add_rectangle_profile(None, Some(pos2), len, 0.20)?;
            let wall_solid = mb.add_extruded_area_solid(wall_prof, None, [0.0, 0.0, 1.0], 3.2)?;
            let wall_shape =
                mb.add_product_definition_shape("Body", "SweptSolid", &[wall_solid])?;
            let wall_id = mb.add_wall(
                ElementArgs::new(&format!("W-L{}-{}", level_idx + 1, w_idx + 1))
                    .with_placement(wall_pl)
                    .with_representation(wall_shape),
            )?;

            let is_door = w_idx % 2 == 0;
            let (op_w, op_h, sill_z) = if is_door {
                (1.0, 2.1, 0.0)
            } else {
                (1.4, 1.2, 1.0)
            };
            let op_pl = mb.add_local_placement(Some(wall_pl), [1.5, 0.0, sill_z], None, None)?;
            let op_pos2 = mb
                .document_mut()
                .intern_axis2_placement_2d([0.5 * op_w, 0.0], None)?;
            let op_prof = mb.add_rectangle_profile(None, Some(op_pos2), op_w, 0.24)?;
            let op_solid = mb.add_extruded_area_solid(op_prof, None, [0.0, 0.0, 1.0], op_h)?;
            let op_shape = mb.add_product_definition_shape("Body", "SweptSolid", &[op_solid])?;
            let op_id = mb.add_opening(
                ElementArgs::new(&format!("OP-L{}-{}", level_idx + 1, w_idx + 1))
                    .with_placement(op_pl)
                    .with_representation(op_shape),
            )?;
            let _ = mb.add_rel_voids_element(wall_id, op_id)?;

            let fill_id = if is_door {
                mb.add_door(
                    OpeningFillArgs::new(
                        ElementArgs::new(&format!("D-L{}-{}", level_idx + 1, w_idx + 1))
                            .with_placement(op_pl),
                    )
                    .with_dimensions(op_h, op_w)
                    .with_style_type("SINGLE_SWING_LEFT"),
                )?
            } else {
                mb.add_window(
                    OpeningFillArgs::new(
                        ElementArgs::new(&format!("WIN-L{}-{}", level_idx + 1, w_idx + 1))
                            .with_placement(op_pl),
                    )
                    .with_dimensions(op_h, op_w)
                    .with_style_type("SINGLE_PANEL"),
                )?
            };
            let _ = mb.add_rel_fills_element(op_id, fill_id)?;
            contained.push(wall_id);
            contained.push(fill_id);
        }

        let _ = mb.add_rel_contained_in_spatial_structure(storey, &contained)?;
    }

    let _ = mb.add_rel_aggregates(bldg, &storey_ids)?;
    Ok(mb.to_step_string()?)
}

/// Builds a 4-storey structural IFC4.3 steel/concrete frame (36 columns, 36 I-beams, 4 slabs).
fn build_structural_ifc43() -> Result<String, AecrIfcError> {
    let (mut mb, bldg, bldg_pl) = init_builder(
        IfcSchemaVersion::Ifc4x3Add2,
        IfcLengthUnit::Metre,
        "StructFrame4Storey",
    )?;
    let mut storey_ids = Vec::new();
    let grid = [0.0, 6.0, 12.0];
    let h = 3.6;

    for lvl in 0..4usize {
        let elev = (lvl as f64) * h;
        let storey_pl = mb.add_local_placement(Some(bldg_pl), [0.0, 0.0, elev], None, None)?;
        let storey = mb.add_storey(
            &format!("Struct-L{}", lvl + 1),
            None,
            Some(storey_pl),
            Some(elev),
        )?;
        storey_ids.push(storey);

        let mut contained = Vec::new();

        // 3x3 columns per storey.
        for (ix, &gx) in grid.iter().enumerate() {
            for (iy, &gy) in grid.iter().enumerate() {
                let col_pl = mb.add_local_placement(Some(storey_pl), [gx, gy, 0.0], None, None)?;
                let prof = if (ix + iy) % 2 == 0 {
                    mb.add_rectangle_profile(Some("RC400"), None, 0.40, 0.40)?
                } else {
                    add_ishape_profile(&mut mb, "UC305", 0.305, 0.305, 0.012, 0.018)?
                };
                let solid = mb.add_extruded_area_solid(prof, None, [0.0, 0.0, 1.0], h)?;
                let shape = mb.add_product_definition_shape("Body", "SweptSolid", &[solid])?;
                let cid = add_column_entity(
                    &mut mb,
                    &format!("COL-{lvl}-{ix}-{iy}"),
                    &format!("C-L{}-{ix}{iy}", lvl + 1),
                    col_pl,
                    shape,
                )?;
                contained.push(cid);
            }
        }

        // X- and Y-direction beams on upper 3 storeys (12 per storey = 36 total).
        if lvl > 0 {
            for (iy, &gy) in grid.iter().enumerate() {
                for (ix, &bx) in grid.iter().enumerate().take(2) {
                    let beam_pl = mb.add_local_placement(
                        Some(storey_pl),
                        [bx, gy, 0.0],
                        Some([1.0, 0.0, 0.0]),
                        Some([0.0, 1.0, 0.0]),
                    )?;
                    let prof = add_ishape_profile(&mut mb, "UB457", 0.190, 0.457, 0.010, 0.016)?;
                    let solid = mb.add_extruded_area_solid(prof, None, [0.0, 0.0, 1.0], 6.0)?;
                    let shape = mb.add_product_definition_shape("Body", "SweptSolid", &[solid])?;
                    let bid = add_beam_entity(
                        &mut mb,
                        &format!("BX-{lvl}-{ix}-{iy}"),
                        &format!("BX-L{}-{ix}{iy}", lvl + 1),
                        beam_pl,
                        shape,
                    )?;
                    contained.push(bid);
                }
            }
            for (ix, &gx) in grid.iter().enumerate() {
                for (iy, &by) in grid.iter().enumerate().take(2) {
                    let beam_pl = mb.add_local_placement(
                        Some(storey_pl),
                        [gx, by, 0.0],
                        Some([0.0, 1.0, 0.0]),
                        Some([-1.0, 0.0, 0.0]),
                    )?;
                    let prof = add_ishape_profile(&mut mb, "UB406", 0.178, 0.406, 0.009, 0.014)?;
                    let solid = mb.add_extruded_area_solid(prof, None, [0.0, 0.0, 1.0], 6.0)?;
                    let shape = mb.add_product_definition_shape("Body", "SweptSolid", &[solid])?;
                    let bid = add_beam_entity(
                        &mut mb,
                        &format!("BY-{lvl}-{ix}-{iy}"),
                        &format!("BY-L{}-{ix}{iy}", lvl + 1),
                        beam_pl,
                        shape,
                    )?;
                    contained.push(bid);
                }
            }
        }

        // Structural floor slab.
        let slab_pl = mb.add_local_placement(Some(storey_pl), [6.0, 6.0, 0.0], None, None)?;
        let slab_prof = mb.add_rectangle_profile(None, None, 12.4, 12.4)?;
        let slab_solid = mb.add_extruded_area_solid(slab_prof, None, [0.0, 0.0, -1.0], 0.22)?;
        let slab_shape = mb.add_product_definition_shape("Body", "SweptSolid", &[slab_solid])?;
        let slab_id = add_slab_entity(
            &mut mb,
            &format!("DECK-{lvl}"),
            &format!("Deck-L{}", lvl + 1),
            slab_pl,
            slab_shape,
        )?;
        contained.push(slab_id);

        let _ = mb.add_rel_contained_in_spatial_structure(storey, &contained)?;
    }

    let _ = mb.add_rel_aggregates(bldg, &storey_ids)?;
    Ok(mb.to_step_string()?)
}

/// Builds an IFC4 millimetre MEP model with 12 circular pipe segments and 12 rectangular ducts/skids.
fn build_mep_ifc4_mm() -> Result<String, AecrIfcError> {
    let (mut mb, bldg, bldg_pl) = init_builder(
        IfcSchemaVersion::Ifc4Add2Tc1,
        IfcLengthUnit::Millimetre,
        "MepPlantIfc4",
    )?;
    let mut storey_ids = Vec::new();

    for lvl in 0..2usize {
        let elev_mm = (lvl as f64) * 4000.0;
        let storey_pl = mb.add_local_placement(Some(bldg_pl), [0.0, 0.0, elev_mm], None, None)?;
        let storey = mb.add_storey(
            &format!("MEP-Level-{}", lvl + 1),
            None,
            Some(storey_pl),
            Some(elev_mm),
        )?;
        storey_ids.push(storey);

        let mut contained = Vec::new();

        // 6 circular pipes per storey (horizontal runs along +X).
        for p_idx in 0..6usize {
            let pipe_pl = mb.add_local_placement(
                Some(storey_pl),
                [500.0, 1000.0 + (p_idx as f64) * 800.0, 2800.0],
                Some([1.0, 0.0, 0.0]),
                Some([0.0, 1.0, 0.0]),
            )?;
            let prof = add_circle_profile(&mut mb, "DN150", 75.0 + (p_idx as f64) * 10.0)?;
            let solid = mb.add_extruded_area_solid(prof, None, [0.0, 0.0, 1.0], 6000.0)?;
            let shape = mb.add_product_definition_shape("Body", "SweptSolid", &[solid])?;
            let id = add_proxy_entity(
                &mut mb,
                &format!("PIPE-{lvl}-{p_idx}"),
                &format!("Pipe-L{}-{}", lvl + 1, p_idx + 1),
                pipe_pl,
                shape,
            )?;
            contained.push(id);
        }

        // 6 rectangular HVAC duct trunks / equipment skids per storey.
        for d_idx in 0..6usize {
            let duct_pl = mb.add_local_placement(
                Some(storey_pl),
                [2000.0 + (d_idx as f64) * 1500.0, 6000.0, 2400.0],
                None,
                None,
            )?;
            let prof = mb.add_rectangle_profile(Some("DUCT600x400"), None, 600.0, 400.0)?;
            let solid = mb.add_extruded_area_solid(prof, None, [0.0, 0.0, 1.0], 1200.0)?;
            let shape = mb.add_product_definition_shape("Body", "SweptSolid", &[solid])?;
            let id = add_proxy_entity(
                &mut mb,
                &format!("DUCT-{lvl}-{d_idx}"),
                &format!("Duct-L{}-{}", lvl + 1, d_idx + 1),
                duct_pl,
                shape,
            )?;
            contained.push(id);
        }

        let _ = mb.add_rel_contained_in_spatial_structure(storey, &contained)?;
    }

    let _ = mb.add_rel_aggregates(bldg, &storey_ids)?;
    Ok(mb.to_step_string()?)
}

/// Builds an instanced IFC4.3 model using `IFCREPRESENTATIONMAP` + `IFCMAPPEDITEM` +
/// `IFCCARTESIANTRANSFORMATIONOPERATOR3D` across 16 columns and 16 cylindrical risers.
fn build_instanced_ifc43() -> Result<String, AecrIfcError> {
    let (mut mb, bldg, bldg_pl) = init_builder(
        IfcSchemaVersion::Ifc4x3Add2,
        IfcLengthUnit::Metre,
        "InstancedGridIfc43",
    )?;

    // Build shared RepresentationMap #1: rectangular structural column prototype.
    let col_prof = mb.add_rectangle_profile(Some("ColProto"), None, 0.45, 0.45)?;
    let col_solid = mb.add_extruded_area_solid(col_prof, None, [0.0, 0.0, 1.0], 3.5)?;
    let col_proto_repr = mb.document_mut().add_simple(
        "IFCSHAPEREPRESENTATION",
        vec![
            StepValue::Null,
            StepValue::String("Body".to_owned()),
            StepValue::String("SweptSolid".to_owned()),
            StepValue::List(vec![StepValue::EntityRef(col_solid)]),
        ],
    )?;
    let col_map_origin =
        mb.document_mut()
            .intern_axis2_placement_3d([0.0, 0.0, 0.0], None, None)?;
    let col_repr_map = mb.document_mut().add_simple(
        "IFCREPRESENTATIONMAP",
        vec![
            StepValue::EntityRef(col_map_origin),
            StepValue::EntityRef(col_proto_repr),
        ],
    )?;

    // Build shared RepresentationMap #2: cylindrical riser prototype.
    let riser_prof = add_circle_profile(&mut mb, "RiserProto", 0.15)?;
    let riser_solid = mb.add_extruded_area_solid(riser_prof, None, [0.0, 0.0, 1.0], 3.5)?;
    let riser_proto_repr = mb.document_mut().add_simple(
        "IFCSHAPEREPRESENTATION",
        vec![
            StepValue::Null,
            StepValue::String("Body".to_owned()),
            StepValue::String("SweptSolid".to_owned()),
            StepValue::List(vec![StepValue::EntityRef(riser_solid)]),
        ],
    )?;
    let riser_map_origin =
        mb.document_mut()
            .intern_axis2_placement_3d([0.0, 0.0, 0.0], None, None)?;
    let riser_repr_map = mb.document_mut().add_simple(
        "IFCREPRESENTATIONMAP",
        vec![
            StepValue::EntityRef(riser_map_origin),
            StepValue::EntityRef(riser_proto_repr),
        ],
    )?;

    let mut storey_ids = Vec::new();
    for lvl in 0..2usize {
        let elev = (lvl as f64) * 3.5;
        let storey_pl = mb.add_local_placement(Some(bldg_pl), [0.0, 0.0, elev], None, None)?;
        let storey = mb.add_storey(
            &format!("Inst-L{}", lvl + 1),
            None,
            Some(storey_pl),
            Some(elev),
        )?;
        storey_ids.push(storey);

        let mut contained = Vec::new();
        for ix in 0..4usize {
            for iy in 0..2usize {
                let x = (ix as f64) * 5.0;
                let y = (iy as f64) * 5.0;

                // Instanced column via IfcMappedItem.
                let col_pl =
                    mb.add_local_placement(Some(storey_pl), [0.0, 0.0, 0.0], None, None)?;
                let col_pt = mb.document_mut().intern_point3([x, y, 0.0])?;
                let col_op = mb.document_mut().add_simple(
                    "IFCCARTESIANTRANSFORMATIONOPERATOR3D",
                    vec![
                        StepValue::Null,
                        StepValue::Null,
                        StepValue::EntityRef(col_pt),
                        StepValue::Real(1.0),
                        StepValue::Null,
                    ],
                )?;
                let col_mapped = mb.document_mut().add_simple(
                    "IFCMAPPEDITEM",
                    vec![
                        StepValue::EntityRef(col_repr_map),
                        StepValue::EntityRef(col_op),
                    ],
                )?;
                let col_shape =
                    mb.add_product_definition_shape("Body", "MappedRepresentation", &[col_mapped])?;
                let col_id = add_column_entity(
                    &mut mb,
                    &format!("ICOL-{lvl}-{ix}-{iy}"),
                    &format!("ICol-L{}-{ix}{iy}", lvl + 1),
                    col_pl,
                    col_shape,
                )?;
                contained.push(col_id);

                // Instanced riser proxy via IfcMappedItem offset by (+1.0, +1.0).
                let r_pl = mb.add_local_placement(Some(storey_pl), [0.0, 0.0, 0.0], None, None)?;
                let r_pt = mb.document_mut().intern_point3([x + 1.0, y + 1.0, 0.0])?;
                let r_op = mb.document_mut().add_simple(
                    "IFCCARTESIANTRANSFORMATIONOPERATOR3D",
                    vec![
                        StepValue::Null,
                        StepValue::Null,
                        StepValue::EntityRef(r_pt),
                        StepValue::Real(1.0),
                        StepValue::Null,
                    ],
                )?;
                let r_mapped = mb.document_mut().add_simple(
                    "IFCMAPPEDITEM",
                    vec![
                        StepValue::EntityRef(riser_repr_map),
                        StepValue::EntityRef(r_op),
                    ],
                )?;
                let r_shape =
                    mb.add_product_definition_shape("Body", "MappedRepresentation", &[r_mapped])?;
                let r_id = add_proxy_entity(
                    &mut mb,
                    &format!("IRISER-{lvl}-{ix}-{iy}"),
                    &format!("IRiser-L{}-{ix}{iy}", lvl + 1),
                    r_pl,
                    r_shape,
                )?;
                contained.push(r_id);
            }
        }
        let _ = mb.add_rel_contained_in_spatial_structure(storey, &contained)?;
    }

    let _ = mb.add_rel_aggregates(bldg, &storey_ids)?;
    Ok(mb.to_step_string()?)
}

#[test]
fn ifc_corpus_stress_architectural_structural_mep_and_instanced() -> Result<(), AecrIfcError> {
    // 1. Architectural IFC4.3 multi-storey model.
    let arch_step = build_architectural_ifc43()?;
    let (arch_graph, arch_report) = verify_deterministic_import(arch_step.as_bytes())?;
    assert_eq!(arch_report.storeys, 3);
    assert_eq!(arch_report.spaces, 6);
    assert_eq!(arch_report.walls, 12);
    assert_eq!(arch_report.doors, 6);
    assert_eq!(arch_report.windows, 6);
    assert_eq!(arch_report.openings, 15);
    assert_eq!(arch_report.slabs, 3);
    // 3 levels + 6 spaces + 12 walls + 3 slabs = 24 PIG nodes (doors/windows/voids live inside wall/slab specs).
    assert_eq!(arch_graph.nodes().len(), 24);

    // 2. Structural IFC4.3 4-storey frame model.
    let struct_step = build_structural_ifc43()?;
    let (struct_graph, struct_report) = verify_deterministic_import(struct_step.as_bytes())?;
    assert_eq!(struct_report.storeys, 4);
    assert_eq!(struct_report.columns, 36);
    assert_eq!(struct_report.beams, 36);
    assert_eq!(struct_report.slabs, 4);
    // All 4 storeys + 36 columns + 36 beams + 4 slabs + shared structural endpoint nodes.
    assert!(struct_graph.nodes().len() >= 80);

    // 3. MEP IFC4 millimetre systems model.
    let mep_step = build_mep_ifc4_mm()?;
    let (mep_graph, mep_report) = verify_deterministic_import(mep_step.as_bytes())?;
    assert_eq!(mep_report.storeys, 2);
    assert_eq!(mep_report.generic_solids, 24);
    assert_eq!(mep_graph.nodes().len(), 26);
    let cyl_count = mep_graph
        .nodes()
        .values()
        .filter(|n| matches!(n.payload, NodePayload::CylinderSolid { .. }))
        .count();
    let box_count = mep_graph
        .nodes()
        .values()
        .filter(|n| matches!(n.payload, NodePayload::BoxSolid { .. }))
        .count();
    assert_eq!(cyl_count, 12);
    assert_eq!(box_count, 12);

    // 4. Instanced IFC4.3 model via IfcRepresentationMap + IfcMappedItem.
    let inst_step = build_instanced_ifc43()?;
    let (inst_graph, inst_report) = verify_deterministic_import(inst_step.as_bytes())?;
    assert_eq!(inst_report.storeys, 2);
    assert_eq!(inst_report.columns, 16);
    assert_eq!(inst_report.generic_solids, 16);

    // Verify mapped-item cylinder instances resolved to 16 distinct world origins.
    let mut distinct_origins = std::collections::BTreeSet::new();
    for node in inst_graph.nodes().values() {
        if let NodePayload::CylinderSolid {
            origin,
            radius,
            height,
            ..
        } = node.payload
        {
            assert!((radius - 0.15).abs() < 1e-6);
            assert!((height - 3.5).abs() < 1e-6);
            let key = [
                (origin[0] * 1000.0).round() as i64,
                (origin[1] * 1000.0).round() as i64,
                (origin[2] * 1000.0).round() as i64,
            ];
            distinct_origins.insert(key);
        }
    }
    if distinct_origins.len() != 16 {
        return Err(test_err(format!(
            "expected 16 distinct mapped-item riser origins, got {}",
            distinct_origins.len()
        )));
    }

    // All four corpus models must yield distinct Merkle root hashes.
    let mut hashes = std::collections::BTreeSet::new();
    for h in [
        arch_graph.root_hash(),
        struct_graph.root_hash(),
        mep_graph.root_hash(),
        inst_graph.root_hash(),
    ] {
        hashes.insert(h.to_hex());
    }
    assert_eq!(hashes.len(), 4);
    Ok(())
}
