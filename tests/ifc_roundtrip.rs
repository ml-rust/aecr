#![forbid(unsafe_code)]
//! End-to-end integration tests for `PigGraph` <-> `ifcr` IFC4.3 ADD2 export and import round-trips.

use aecr::arch::{
    DoorSwing, LayerFunction, OpeningKind, OpeningSpec, RoofProfile, RoofSpec, SlabSpec, SlabVoid,
    StairFlight, StairLanding, StairSpec, WallAssembly, WallLayer, WallSpec,
};
use aecr::civil::{Alignment3D, HorizontalElement, TinSurface, VerticalElement};
use aecr::cost::WorkSection;
use aecr::ifc::{
    AecrIfcError, IfcExportConfig, IfcImportConfig, export_pig_to_ifc, export_rebar_cage_ifc43,
    import_ifc_bytes, import_ifc_into_bus, write_pig_to_ifc,
};
use aecr::pig::physics::resolve_node_position;
use aecr::pig::physics::schema::{PigPhysicsSpec, StructuralMaterialSpec, StructuralSectionSpec};
use aecr::pig::{
    ActorId, CommandBus, ContentHash, DatumAnchor, ElementGuid, NodeId, NodeKind, NodePayload,
    PigGraph, PigNode, RevisionId, SharedCoordinates, parse_physics_spec,
};
use aecr::{H10, H16, H20, H25, RebarCage3D, RebarSpec};
use ifcr::geom::{TessellationConfig, tessellate_products_bytes};
use ifcr::schema::{IfcLengthUnit, IfcModelBuilder, IfcModelConfig, build_placement_table_bytes};
use ifcr::step::{ScanLimits, build_inverse_graph, index_bytes};

fn test_err(msg: impl Into<String>) -> AecrIfcError {
    AecrIfcError::InvalidModel(msg.into())
}

fn make_structural_node_payload(coords: [f64; 3]) -> Result<NodePayload, AecrIfcError> {
    let spec: PigPhysicsSpec = serde_json::from_value(serde_json::json!({
        "pig_domain": "structural_node",
        "coords_m": coords,
    }))?;
    Ok(spec.to_payload()?)
}

struct MultiFixture {
    graph: PigGraph,
    lvl1_guid: ElementGuid,
    lvl2_guid: ElementGuid,
    space_guid: ElementGuid,
    box_guid: ElementGuid,
    cyl_guid: ElementGuid,
    wall_guid: ElementGuid,
    door_guid: ElementGuid,
    win_guid: ElementGuid,
    slab_guid: ElementGuid,
    stair_guid: ElementGuid,
    roof_guid: ElementGuid,
    col_guid: ElementGuid,
    beam_guid: ElementGuid,
    align_guid: ElementGuid,
    tin_guid: ElementGuid,
    align: Alignment3D,
    tin: TinSurface,
}

fn build_multi_discipline_fixture() -> Result<MultiFixture, AecrIfcError> {
    let mut g = PigGraph::new();

    let lvl1_guid = ElementGuid::from_seed(b"fixture-level-01");
    let lvl2_guid = ElementGuid::from_seed(b"fixture-level-02");
    g.insert_node(PigNode {
        id: NodeId(1),
        guid: lvl1_guid.clone(),
        name: "Level 01".to_owned(),
        kind: NodeKind::Datum,
        inputs: Vec::new(),
        anchors: Vec::new(),
        payload: NodePayload::Level {
            elevation_m: 0.0,
            name: "Level 01".to_owned(),
        },
        content_hash: ContentHash::ZERO,
    })?;
    g.insert_node(PigNode {
        id: NodeId(2),
        guid: lvl2_guid.clone(),
        name: "Level 02".to_owned(),
        kind: NodeKind::Datum,
        inputs: Vec::new(),
        anchors: Vec::new(),
        payload: NodePayload::Level {
            elevation_m: 3.5,
            name: "Level 02".to_owned(),
        },
        content_hash: ContentHash::ZERO,
    })?;

    let space_guid = ElementGuid::from_seed(b"fixture-space-lobby");
    g.insert_node(PigNode {
        id: NodeId(3),
        guid: space_guid.clone(),
        name: "Lobby".to_owned(),
        kind: NodeKind::Space,
        inputs: vec![NodeId(1)],
        anchors: vec![DatumAnchor::LevelDatum {
            level_id: NodeId(1),
            elevation_offset_m: 0.0,
        }],
        payload: NodePayload::BoxSolid {
            origin: [0.5, 0.5, 0.0],
            size: [4.0, 4.0, 3.0],
        },
        content_hash: ContentHash::ZERO,
    })?;

    let box_guid = ElementGuid::from_seed(b"fixture-box-plinth");
    g.insert_node(PigNode {
        id: NodeId(4),
        guid: box_guid.clone(),
        name: "Plinth".to_owned(),
        kind: NodeKind::SolidFeature,
        inputs: vec![NodeId(1)],
        anchors: vec![DatumAnchor::LevelDatum {
            level_id: NodeId(1),
            elevation_offset_m: 0.0,
        }],
        payload: NodePayload::BoxSolid {
            origin: [7.0, 1.0, 0.0],
            size: [1.2, 0.8, 0.6],
        },
        content_hash: ContentHash::ZERO,
    })?;

    let cyl_guid = ElementGuid::from_seed(b"fixture-cyl-bollard");
    g.insert_node(PigNode {
        id: NodeId(5),
        guid: cyl_guid.clone(),
        name: "Bollard".to_owned(),
        kind: NodeKind::SolidFeature,
        inputs: vec![NodeId(1)],
        anchors: vec![DatumAnchor::LevelDatum {
            level_id: NodeId(1),
            elevation_offset_m: 0.0,
        }],
        payload: NodePayload::CylinderSolid {
            origin: [8.5, 2.0, 0.0],
            axis: [0.0, 0.0, 1.0],
            radius: 0.25,
            height: 1.5,
        },
        content_hash: ContentHash::ZERO,
    })?;

    let door_guid = ElementGuid::from_seed(b"fixture-door-01");
    let win_guid = ElementGuid::from_seed(b"fixture-win-01");
    let wall_guid = ElementGuid::from_seed(b"fixture-wall-01");
    let wall = WallSpec {
        id: "WALL-01".to_owned(),
        guid: wall_guid.clone(),
        start: [0.0, 0.0],
        end: [6.0, 0.0],
        base_anchor: DatumAnchor::LevelDatum {
            level_id: NodeId(1),
            elevation_offset_m: 0.0,
        },
        top_anchor: None,
        start_grid: None,
        end_grid: None,
        base_elevation_m: 0.0,
        height_m: 3.0,
        assembly: WallAssembly {
            name: "155mm Brickwall".to_owned(),
            layers: vec![
                WallLayer::new(
                    "Ext Plaster",
                    LayerFunction::FinishExterior,
                    0.020,
                    "Cement",
                ),
                WallLayer::new("Brick Core", LayerFunction::Core, 0.115, "ClayBrick"),
                WallLayer::new(
                    "Int Plaster",
                    LayerFunction::FinishInterior,
                    0.020,
                    "Cement",
                ),
            ],
        },
        openings: vec![
            OpeningSpec {
                id: "DR-01".to_owned(),
                guid: door_guid.clone(),
                host_wall_id: "WALL-01".to_owned(),
                kind: OpeningKind::Door {
                    swing: DoorSwing::LeftIn,
                    is_main_entrance: true,
                    leaf_clear_width_mm: 920.0,
                },
                offset_along_m: 0.5,
                width_m: 0.9,
                sill_m: 0.0,
                head_m: 2.1,
                frame_depth_m: 0.155,
                rate_code: "ISO-DOOR-TIMBER".to_owned(),
                phase: None,
            },
            OpeningSpec {
                id: "WIN-01".to_owned(),
                guid: win_guid.clone(),
                host_wall_id: "WALL-01".to_owned(),
                kind: OpeningKind::Window {
                    glazing_ratio: 0.85,
                    openable_vent_ratio: 0.5,
                },
                offset_along_m: 2.4,
                width_m: 1.2,
                sill_m: 0.9,
                head_m: 2.1,
                frame_depth_m: 0.10,
                rate_code: "ISO-WIN-ALUM".to_owned(),
                phase: None,
            },
        ],
        work_section: WorkSection::BrickworkAndBlockwork,
        rate_code: "ISO-BRK-115".to_owned(),
        phase: None,
    };
    g.insert_node(wall.to_pig_node(NodeId(6), vec![NodeId(1)])?)?;

    let slab_guid = ElementGuid::from_seed(b"fixture-slab-l02");
    let slab = SlabSpec {
        id: "SLAB-L02".to_owned(),
        guid: slab_guid.clone(),
        level_anchor: DatumAnchor::LevelDatum {
            level_id: NodeId(2),
            elevation_offset_m: 0.0,
        },
        elevation_m: 3.5,
        thickness_m: 0.20,
        boundary_2d: vec![[0.0, 0.0], [8.0, 0.0], [8.0, 6.0], [0.0, 6.0]],
        voids: vec![SlabVoid {
            id: "SHAFT-LIFT".to_owned(),
            polygon_2d: vec![[3.0, 2.0], [5.0, 2.0], [5.0, 4.0], [3.0, 4.0]],
        }],
        is_structural: true,
        rate_code: "ISO-CONC-C25".to_owned(),
        formwork_rate_code: None,
        skylights: Vec::new(),
    };
    g.insert_node(slab.to_pig_node(NodeId(7), vec![NodeId(2)])?)?;

    let stair_guid = ElementGuid::from_seed(b"fixture-stair-01");
    let stair = StairSpec {
        id: "STAIR-01".to_owned(),
        guid: stair_guid.clone(),
        flights: vec![StairFlight {
            id: "FLT-01".to_owned(),
            origin: [1.0, 1.0, 0.0],
            direction: [1.0, 0.0],
            riser_count: 10,
            riser_height_mm: 175.0,
            tread_going_mm: 280.0,
            clear_width_mm: 1200.0,
            waist_thickness_mm: 175.0,
            nosing_mm: 0.0,
        }],
        landings: vec![StairLanding {
            id: "LND-TOP".to_owned(),
            origin: [3.8, 1.0, 1.75],
            direction: [1.0, 0.0],
            length_mm: 1200.0,
            width_mm: 1200.0,
            thickness_mm: 200.0,
        }],
        is_accessible_route: true,
        has_closed_risers: true,
        has_handrails_both_sides: true,
    };
    g.insert_node(PigNode {
        id: NodeId(8),
        guid: stair_guid.clone(),
        name: stair.id.clone(),
        kind: NodeKind::SolidFeature,
        inputs: vec![NodeId(1)],
        anchors: vec![DatumAnchor::LevelDatum {
            level_id: NodeId(1),
            elevation_offset_m: 0.0,
        }],
        payload: NodePayload::CustomJson(serde_json::to_value(&stair)?),
        content_hash: ContentHash::ZERO,
    })?;

    let roof_guid = ElementGuid::from_seed(b"fixture-roof-01");
    let roof = RoofSpec {
        id: "ROOF-01".to_owned(),
        guid: roof_guid.clone(),
        eave_elevation_m: 6.5,
        min_xy: [0.0, 0.0],
        max_xy: [8.0, 6.0],
        overhang_m: 0.5,
        thickness_m: 0.20,
        profile: RoofProfile::Gable {
            pitch_deg: 20.0,
            ridge_along_x: true,
        },
        rate_code: "ISO-ROOF-TILE".to_owned(),
        skylights: Vec::new(),
    };
    g.insert_node(PigNode {
        id: NodeId(9),
        guid: roof_guid.clone(),
        name: roof.id.clone(),
        kind: NodeKind::SolidFeature,
        inputs: vec![NodeId(2)],
        anchors: vec![DatumAnchor::LevelDatum {
            level_id: NodeId(2),
            elevation_offset_m: 3.0,
        }],
        payload: NodePayload::CustomJson(serde_json::to_value(&roof)?),
        content_hash: ContentHash::ZERO,
    })?;

    g.insert_node(PigNode {
        id: NodeId(10),
        guid: ElementGuid::from_seed(b"fixture-snode-0"),
        name: "SN-0".to_owned(),
        kind: NodeKind::SolidFeature,
        inputs: Vec::new(),
        anchors: Vec::new(),
        payload: make_structural_node_payload([0.0, 5.0, 0.0])?,
        content_hash: ContentHash::ZERO,
    })?;
    g.insert_node(PigNode {
        id: NodeId(11),
        guid: ElementGuid::from_seed(b"fixture-snode-1"),
        name: "SN-1".to_owned(),
        kind: NodeKind::SolidFeature,
        inputs: Vec::new(),
        anchors: Vec::new(),
        payload: make_structural_node_payload([0.0, 5.0, 3.5])?,
        content_hash: ContentHash::ZERO,
    })?;
    g.insert_node(PigNode {
        id: NodeId(12),
        guid: ElementGuid::from_seed(b"fixture-snode-2"),
        name: "SN-2".to_owned(),
        kind: NodeKind::SolidFeature,
        inputs: Vec::new(),
        anchors: Vec::new(),
        payload: make_structural_node_payload([6.0, 5.0, 3.5])?,
        content_hash: ContentHash::ZERO,
    })?;

    let col_guid = ElementGuid::from_seed(b"fixture-col-01");
    let col_spec = PigPhysicsSpec::StructuralColumn {
        start_node: NodeId(10),
        end_node: NodeId(11),
        material: StructuralMaterialSpec::ConcreteC30,
        section: StructuralSectionSpec::Rectangular {
            width_m: 0.35,
            depth_m: 0.35,
        },
        member_design: None,
        ref_vector: None,
        timoshenko: false,
        story_drift_limit_ratio: None,
    };
    g.insert_node(PigNode {
        id: NodeId(13),
        guid: col_guid.clone(),
        name: "COL-01".to_owned(),
        kind: NodeKind::SolidFeature,
        inputs: vec![NodeId(1), NodeId(10), NodeId(11)],
        anchors: vec![DatumAnchor::LevelDatum {
            level_id: NodeId(1),
            elevation_offset_m: 0.0,
        }],
        payload: col_spec.to_payload()?,
        content_hash: ContentHash::ZERO,
    })?;

    let beam_guid = ElementGuid::from_seed(b"fixture-beam-01");
    let beam_spec = PigPhysicsSpec::StructuralBeam {
        start_node: NodeId(11),
        end_node: NodeId(12),
        material: StructuralMaterialSpec::SteelS355,
        section: StructuralSectionSpec::ISection {
            depth_m: 0.40,
            flange_width_m: 0.20,
            flange_thick_m: 0.016,
            web_thick_m: 0.010,
        },
        member_design: None,
        ref_vector: None,
        timoshenko: false,
    };
    g.insert_node(PigNode {
        id: NodeId(14),
        guid: beam_guid.clone(),
        name: "BM-01".to_owned(),
        kind: NodeKind::SolidFeature,
        inputs: vec![NodeId(2), NodeId(11), NodeId(12)],
        anchors: vec![DatumAnchor::LevelDatum {
            level_id: NodeId(2),
            elevation_offset_m: 0.0,
        }],
        payload: beam_spec.to_payload()?,
        content_hash: ContentHash::ZERO,
    })?;

    let align_guid = ElementGuid::from_seed(b"fixture-align-01");
    let align = Alignment3D::new(
        vec![HorizontalElement::Tangent {
            start: [10.0, 0.0],
            azimuth_rad: std::f64::consts::FRAC_PI_2,
            length_m: 50.0,
        }],
        vec![VerticalElement::Grade {
            start_ch_m: 0.0,
            start_elev_m: 1.0,
            grade: 0.02,
        }],
    )?;
    g.insert_node(PigNode {
        id: NodeId(15),
        guid: align_guid.clone(),
        name: "ROAD-CL-01".to_owned(),
        kind: NodeKind::SolidFeature,
        inputs: Vec::new(),
        anchors: Vec::new(),
        payload: NodePayload::CustomJson(serde_json::to_value(&align)?),
        content_hash: ContentHash::ZERO,
    })?;

    let tin_guid = ElementGuid::from_seed(b"fixture-tin-01");
    let tin = TinSurface::from_mesh(
        vec![
            [10.0, -5.0, 0.2],
            [30.0, -5.0, 0.6],
            [30.0, 15.0, 1.1],
            [10.0, 15.0, 0.4],
        ],
        vec![[0, 1, 2], [0, 2, 3]],
    )?;
    g.insert_node(PigNode {
        id: NodeId(16),
        guid: tin_guid.clone(),
        name: "SITE-TIN".to_owned(),
        kind: NodeKind::SolidFeature,
        inputs: Vec::new(),
        anchors: Vec::new(),
        payload: NodePayload::CustomJson(serde_json::to_value(&tin)?),
        content_hash: ContentHash::ZERO,
    })?;

    Ok(MultiFixture {
        graph: g,
        lvl1_guid,
        lvl2_guid,
        space_guid,
        box_guid,
        cyl_guid,
        wall_guid,
        door_guid,
        win_guid,
        slab_guid,
        stair_guid,
        roof_guid,
        col_guid,
        beam_guid,
        align_guid,
        tin_guid,
        align,
        tin,
    })
}

fn find_by_guid<'a>(graph: &'a PigGraph, guid: &ElementGuid) -> Result<&'a PigNode, AecrIfcError> {
    graph
        .nodes()
        .values()
        .find(|n| &n.guid == guid)
        .ok_or_else(|| test_err(format!("missing node with guid {}", guid.as_str())))
}

#[test]
fn multi_discipline_pig_ifc_roundtrip_and_undo() -> Result<(), AecrIfcError> {
    let fx = build_multi_discipline_fixture()?;
    let snap = fx.graph.snapshot();
    let cfg = IfcExportConfig::default();

    let ifc_text = export_pig_to_ifc(&snap, &cfg)?;
    let mut streamed = Vec::new();
    write_pig_to_ifc(&snap, &mut streamed, &cfg)?;
    assert_eq!(ifc_text.as_bytes(), streamed.as_slice());
    assert!(ifc_text.contains("IFC4X3_ADD2"));

    // Verify ifcr::geom tessellates the exported IFC products cleanly into non-empty triangles.
    let bytes = ifc_text.as_bytes();
    let limits = ScanLimits::default();
    let index = index_bytes(bytes, &limits)?;
    let inverse = build_inverse_graph(bytes, &index, &limits)?;
    let placements = build_placement_table_bytes(bytes, &index, &limits)?;
    let mesh = tessellate_products_bytes(
        bytes,
        &index,
        &inverse,
        &placements,
        &TessellationConfig::default(),
        &limits,
    )?;
    assert!(mesh.triangle_count() > 50);
    assert!(mesh.element_count() >= 10);

    // Import into CommandBus atomically and check full recovery.
    let mut bus = CommandBus::new();
    let empty_hash = bus.graph().root_hash();
    let (rec, report) = import_ifc_into_bus(
        bytes,
        &mut bus,
        ActorId::new("ifc-test"),
        1_000_000,
        &IfcImportConfig::default(),
    )?;
    assert_eq!(rec.seq, 0);
    assert_eq!(report.storeys, 2);
    assert_eq!(report.spaces, 1);
    assert_eq!(report.walls, 1);
    assert_eq!(report.doors, 1);
    assert_eq!(report.windows, 1);
    assert_eq!(report.openings, 3);
    assert_eq!(report.slabs, 1);
    assert_eq!(report.stairs, 1);
    assert_eq!(report.roofs, 1);
    assert_eq!(report.columns, 1);
    assert_eq!(report.beams, 1);
    assert_eq!(report.alignments, 1);
    assert_eq!(report.terrains, 1);
    assert_eq!(report.generic_solids, 2);

    let g = bus.graph();
    match &find_by_guid(g, &fx.lvl1_guid)?.payload {
        NodePayload::Level { elevation_m, name } => {
            assert!((elevation_m - 0.0).abs() < 1e-12);
            assert_eq!(name, "Level 01");
        }
        other => return Err(test_err(format!("expected Level 01, got {other:?}"))),
    }
    match &find_by_guid(g, &fx.lvl2_guid)?.payload {
        NodePayload::Level { elevation_m, name } => {
            assert!((elevation_m - 3.5).abs() < 1e-12);
            assert_eq!(name, "Level 02");
        }
        other => return Err(test_err(format!("expected Level 02, got {other:?}"))),
    }

    let space_node = find_by_guid(g, &fx.space_guid)?;
    assert_eq!(space_node.kind, NodeKind::Space);
    assert!(matches!(space_node.payload, NodePayload::BoxSolid { .. }));

    let box_node = find_by_guid(g, &fx.box_guid)?;
    assert_eq!(
        box_node.payload,
        NodePayload::BoxSolid {
            origin: [7.0, 1.0, 0.0],
            size: [1.2, 0.8, 0.6],
        }
    );
    let cyl_node = find_by_guid(g, &fx.cyl_guid)?;
    assert_eq!(
        cyl_node.payload,
        NodePayload::CylinderSolid {
            origin: [8.5, 2.0, 0.0],
            axis: [0.0, 0.0, 1.0],
            radius: 0.25,
            height: 1.5,
        }
    );

    let wall_node = find_by_guid(g, &fx.wall_guid)?;
    let NodePayload::CustomJson(wall_val) = &wall_node.payload else {
        return Err(test_err("expected WallSpec CustomJson"));
    };
    let mut rt_wall: WallSpec = serde_json::from_value(wall_val.clone())?;
    rt_wall.resolve_datums(g)?;
    assert_eq!(rt_wall.openings.len(), 2);
    assert_eq!(rt_wall.openings[0].guid, fx.door_guid);
    assert_eq!(rt_wall.openings[1].guid, fx.win_guid);
    assert!((rt_wall.length_m() - 6.0).abs() < 1e-12);

    let slab_node = find_by_guid(g, &fx.slab_guid)?;
    let NodePayload::CustomJson(slab_val) = &slab_node.payload else {
        return Err(test_err("expected SlabSpec CustomJson"));
    };
    let mut rt_slab: SlabSpec = serde_json::from_value(slab_val.clone())?;
    rt_slab.resolve_datums(g)?;
    assert!((rt_slab.elevation_m - 3.5).abs() < 1e-12);
    assert_eq!(rt_slab.voids.len(), 1);
    assert_eq!(rt_slab.voids[0].id, "SHAFT-LIFT");

    let stair_node = find_by_guid(g, &fx.stair_guid)?;
    let NodePayload::CustomJson(stair_val) = &stair_node.payload else {
        return Err(test_err("expected StairSpec CustomJson"));
    };
    let rt_stair: StairSpec = serde_json::from_value(stair_val.clone())?;
    assert_eq!(rt_stair.flights.len(), 1);
    assert_eq!(rt_stair.landings.len(), 1);

    let roof_node = find_by_guid(g, &fx.roof_guid)?;
    let NodePayload::CustomJson(roof_val) = &roof_node.payload else {
        return Err(test_err("expected RoofSpec CustomJson"));
    };
    let rt_roof: RoofSpec = serde_json::from_value(roof_val.clone())?;
    assert!((rt_roof.eave_elevation_m - 6.5).abs() < 1e-12);
    assert!(matches!(rt_roof.profile, RoofProfile::Gable { .. }));

    // Verify structural column and beam share their joint StructuralNode cleanly.
    let col_node = find_by_guid(g, &fx.col_guid)?;
    let beam_node = find_by_guid(g, &fx.beam_guid)?;
    let col_spec = parse_physics_spec(col_node)?.ok_or_else(|| test_err("missing column spec"))?;
    let beam_spec = parse_physics_spec(beam_node)?.ok_or_else(|| test_err("missing beam spec"))?;
    let (c0, c1) = match col_spec {
        PigPhysicsSpec::StructuralColumn {
            start_node,
            end_node,
            ..
        } => (start_node, end_node),
        _ => return Err(test_err("expected StructuralColumn")),
    };
    let (b0, b1) = match beam_spec {
        PigPhysicsSpec::StructuralBeam {
            start_node,
            end_node,
            ..
        } => (start_node, end_node),
        _ => return Err(test_err("expected StructuralBeam")),
    };
    assert_eq!(c1, b0);
    let rt_snap = g.snapshot();
    let c0_node = g.get(c0).ok_or_else(|| test_err("missing c0"))?;
    let c0_explicit = match parse_physics_spec(c0_node)? {
        Some(PigPhysicsSpec::StructuralNode { coords_m, .. }) => coords_m,
        _ => return Err(test_err("expected StructuralNode for c0")),
    };
    let b1_node = g.get(b1).ok_or_else(|| test_err("missing b1"))?;
    let b1_explicit = match parse_physics_spec(b1_node)? {
        Some(PigPhysicsSpec::StructuralNode { coords_m, .. }) => coords_m,
        _ => return Err(test_err("expected StructuralNode for b1")),
    };
    let p_c0 = resolve_node_position(&rt_snap, c0_node, c0_explicit)?;
    let p_b1 = resolve_node_position(&rt_snap, b1_node, b1_explicit)?;
    assert!((p_c0[2] - 0.0).abs() < 1e-9);
    assert!((p_b1[0] - 6.0).abs() < 1e-9 && (p_b1[2] - 3.5).abs() < 1e-9);

    let align_node = find_by_guid(g, &fx.align_guid)?;
    let NodePayload::CustomJson(align_val) = &align_node.payload else {
        return Err(test_err("expected Alignment3D CustomJson"));
    };
    let rt_align: Alignment3D = serde_json::from_value(align_val.clone())?;
    let orig_mid = fx.align.sample_at(25.0)?;
    let rt_mid = rt_align.sample_at(25.0)?;
    assert!((orig_mid.east_m - rt_mid.east_m).abs() < 1e-9);
    assert!((orig_mid.elev_m - rt_mid.elev_m).abs() < 1e-9);

    let tin_node = find_by_guid(g, &fx.tin_guid)?;
    let NodePayload::CustomJson(tin_val) = &tin_node.payload else {
        return Err(test_err("expected TinSurface CustomJson"));
    };
    let rt_tin: TinSurface = serde_json::from_value(tin_val.clone())?;
    assert_eq!(rt_tin.vertices.len(), fx.tin.vertices.len());
    assert_eq!(rt_tin.triangles.len(), fx.tin.triangles.len());

    // Verify single-step undo restores empty graph bit-for-bit, and redo brings everything back.
    let _ = bus.undo()?;
    assert!(bus.graph().nodes().is_empty());
    assert_eq!(bus.graph().root_hash(), empty_hash);
    assert_eq!(bus.graph().revision(), RevisionId::ZERO);

    let _ = bus.redo()?;
    assert!(find_by_guid(bus.graph(), &fx.wall_guid).is_ok());
    Ok(())
}

#[test]
fn imports_third_party_ifc4x3_without_pig_pset() -> Result<(), AecrIfcError> {
    // Build a clean third-party style IFC4.3 model in millimetres via IfcModelBuilder (no Pset_AecrPig).
    let cfg = IfcModelConfig {
        length_unit: IfcLengthUnit::Millimetre,
        ..IfcModelConfig::default()
    };
    let mut mb = IfcModelBuilder::new(cfg)?;
    let proj = mb.add_project("ThirdParty", None)?;
    let site_pl = mb.add_local_placement(None, [0.0, 0.0, 0.0], None, None)?;
    let site = mb.add_site("Site", None, Some(site_pl), None, None)?;
    let bldg_pl = mb.add_local_placement(Some(site_pl), [0.0, 0.0, 0.0], None, None)?;
    let bldg = mb.add_building("Bldg", None, Some(bldg_pl), None, None)?;
    let storey_pl = mb.add_local_placement(Some(bldg_pl), [0.0, 0.0, 3500.0], None, None)?;
    let storey = mb.add_storey("FirstFloor", None, Some(storey_pl), Some(3500.0))?;
    let _ = mb.add_rel_aggregates(proj, &[site])?;
    let _ = mb.add_rel_aggregates(site, &[bldg])?;
    let _ = mb.add_rel_aggregates(bldg, &[storey])?;

    // Wall: 6000 mm long x 200 mm thick x 3000 mm high starting at (0, 0, 3500 mm).
    let wall_pl = mb.add_local_placement(
        Some(storey_pl),
        [0.0, 0.0, 0.0],
        Some([0.0, 0.0, 1.0]),
        Some([1.0, 0.0, 0.0]),
    )?;
    let wall_pos2 = mb
        .document_mut()
        .intern_axis2_placement_2d([3000.0, 0.0], None)?;
    let wall_prof = mb.add_rectangle_profile(None, Some(wall_pos2), 6000.0, 200.0)?;
    let wall_solid = mb.add_extruded_area_solid(wall_prof, None, [0.0, 0.0, 1.0], 3000.0)?;
    let wall_shape = mb.add_product_definition_shape("Body", "SweptSolid", &[wall_solid])?;
    let wall_id = mb.add_wall(
        ifcr::schema::ElementArgs::new("EXT-WALL")
            .with_placement(wall_pl)
            .with_representation(wall_shape),
    )?;

    // Opening + Door at offset = 1000 mm, width = 900 mm, height = 2100 mm.
    let open_pl = mb.add_local_placement(Some(wall_pl), [1000.0, 0.0, 0.0], None, None)?;
    let open_pos2 = mb
        .document_mut()
        .intern_axis2_placement_2d([450.0, 0.0], None)?;
    let open_prof = mb.add_rectangle_profile(None, Some(open_pos2), 900.0, 220.0)?;
    let open_solid = mb.add_extruded_area_solid(open_prof, None, [0.0, 0.0, 1.0], 2100.0)?;
    let open_shape = mb.add_product_definition_shape("Body", "SweptSolid", &[open_solid])?;
    let opening_id = mb.add_opening(
        ifcr::schema::ElementArgs::new("OP-01")
            .with_placement(open_pl)
            .with_representation(open_shape),
    )?;
    let _ = mb.add_rel_voids_element(wall_id, opening_id)?;

    let door_id = mb.add_door(
        ifcr::schema::OpeningFillArgs::new(
            ifcr::schema::ElementArgs::new("DOOR-A").with_placement(open_pl),
        )
        .with_dimensions(2100.0, 900.0)
        .with_style_type("SINGLE_SWING_LEFT"),
    )?;
    let _ = mb.add_rel_fills_element(opening_id, door_id)?;

    // BoxSolid via IfcBuildingElementProxy: 1000 x 1200 x 2500 mm placed at (2000, 1000, 0) in storey.
    let box_pl = mb.add_local_placement(Some(storey_pl), [2000.0, 1000.0, 0.0], None, None)?;
    let box_prof = mb.add_rectangle_profile(None, None, 1000.0, 1200.0)?;
    let box_solid = mb.add_extruded_area_solid(box_prof, None, [0.0, 0.0, 1.0], 2500.0)?;
    let box_shape = mb.add_product_definition_shape("Body", "SweptSolid", &[box_solid])?;
    let proxy_guid = mb.next_guid("PROXY").to_string_22();
    let proxy_id = mb.document_mut().add_simple(
        "IFCBUILDINGELEMENTPROXY",
        vec![
            ifcr::step::StepValue::String(proxy_guid),
            ifcr::step::StepValue::Null,
            ifcr::step::StepValue::String("PROXY-BOX".to_owned()),
            ifcr::step::StepValue::Null,
            ifcr::step::StepValue::Null,
            ifcr::step::StepValue::EntityRef(box_pl),
            ifcr::step::StepValue::EntityRef(box_shape),
            ifcr::step::StepValue::Null,
            ifcr::step::StepValue::Enum("NOTDEFINED".to_owned()),
        ],
    )?;

    let _ = mb.add_rel_contained_in_spatial_structure(storey, &[wall_id, door_id, proxy_id])?;
    let step = mb.to_step_string()?;

    let (graph, report) = import_ifc_bytes(step.as_bytes(), &IfcImportConfig::default())?;
    assert_eq!(report.storeys, 1);
    assert_eq!(report.walls, 1);
    assert_eq!(report.openings, 1);
    assert_eq!(report.doors, 1);
    assert_eq!(report.generic_solids, 1);

    let level = graph
        .nodes()
        .values()
        .find(|n| matches!(n.payload, NodePayload::Level { .. }))
        .ok_or_else(|| test_err("expected Level node"))?;
    match &level.payload {
        NodePayload::Level { elevation_m, name } => {
            assert!((elevation_m - 3.5).abs() < 1e-9);
            assert_eq!(name, "FirstFloor");
        }
        _ => return Err(test_err("expected Level")),
    }

    let wall_node = graph
        .nodes()
        .values()
        .find(|n| n.name == "EXT-WALL")
        .ok_or_else(|| test_err("expected EXT-WALL"))?;
    let NodePayload::CustomJson(val) = &wall_node.payload else {
        return Err(test_err("expected WallSpec CustomJson"));
    };
    let mut wall: WallSpec = serde_json::from_value(val.clone())?;
    wall.resolve_datums(&graph)?;
    assert!((wall.length_m() - 6.0).abs() < 1e-9);
    assert!((wall.assembly.total_thickness_m() - 0.2).abs() < 1e-9);
    assert!((wall.height_m - 3.0).abs() < 1e-9);
    assert!((wall.base_elevation_m - 3.5).abs() < 1e-9);
    assert_eq!(wall.openings.len(), 1);
    assert_eq!(wall.openings[0].id, "DOOR-A");
    assert!((wall.openings[0].offset_along_m - 1.0).abs() < 1e-9);
    assert!((wall.openings[0].width_m - 0.9).abs() < 1e-9);

    let box_node = graph
        .nodes()
        .values()
        .find(|n| n.name == "PROXY-BOX")
        .ok_or_else(|| test_err("expected PROXY-BOX"))?;
    match &box_node.payload {
        NodePayload::BoxSolid { origin, size } => {
            assert!((origin[0] - 1.5).abs() < 1e-9);
            assert!((origin[1] - 0.4).abs() < 1e-9);
            assert!((origin[2] - 3.5).abs() < 1e-9);
            assert!((size[0] - 1.0).abs() < 1e-9);
            assert!((size[1] - 1.2).abs() < 1e-9);
            assert!((size[2] - 2.5).abs() < 1e-9);
        }
        other => return Err(test_err(format!("expected BoxSolid, got {other:?}"))),
    }
    Ok(())
}

#[test]
fn export_millimetres_origin_shift_and_no_pset_roundtrip() -> Result<(), AecrIfcError> {
    let mut g = PigGraph::new();
    let lvl_guid = ElementGuid::from_seed(b"shifted-level");
    let wall_guid = ElementGuid::from_seed(b"shifted-wall");
    g.insert_node(PigNode {
        id: NodeId(1),
        guid: lvl_guid.clone(),
        name: "Platform".to_owned(),
        kind: NodeKind::Datum,
        inputs: Vec::new(),
        anchors: Vec::new(),
        payload: NodePayload::Level {
            elevation_m: 50.0,
            name: "Platform".to_owned(),
        },
        content_hash: ContentHash::ZERO,
    })?;
    let wall = WallSpec {
        id: "W-GEO".to_owned(),
        guid: wall_guid.clone(),
        start: [415_002.0, 348_003.0],
        end: [415_008.0, 348_003.0],
        base_anchor: DatumAnchor::LevelDatum {
            level_id: NodeId(1),
            elevation_offset_m: 0.0,
        },
        top_anchor: None,
        start_grid: None,
        end_grid: None,
        base_elevation_m: 50.0,
        height_m: 3.0,
        assembly: WallAssembly {
            name: "200mm Wall".to_owned(),
            layers: vec![WallLayer::new("Concrete", LayerFunction::Core, 0.20, "C30")],
        },
        openings: Vec::new(),
        work_section: WorkSection::BrickworkAndBlockwork,
        rate_code: "ISO-BRK-DEFAULT".to_owned(),
        phase: None,
    };
    g.insert_node(wall.to_pig_node(NodeId(2), vec![NodeId(1)])?)?;

    let cfg = IfcExportConfig {
        length_unit: IfcLengthUnit::Millimetre,
        origin_shift_m: Some([415_000.0, 348_000.0, 50.0]),
        embed_pig_pset: false,
        ..IfcExportConfig::default()
    };
    let step = export_pig_to_ifc(&g.snapshot(), &cfg)?;
    assert!(step.contains(".MILLI."));
    assert!(step.contains("IFCMAPCONVERSION"));
    assert!(!step.contains("Pset_AecrPig"));

    let (rt_graph, report) = import_ifc_bytes(step.as_bytes(), &IfcImportConfig::default())?;
    assert_eq!(report.storeys, 1);
    assert_eq!(report.walls, 1);

    let rt_lvl = find_by_guid(&rt_graph, &lvl_guid)?;
    match &rt_lvl.payload {
        NodePayload::Level { elevation_m, .. } => {
            assert!((elevation_m - 50.0).abs() < 1e-6);
        }
        other => return Err(test_err(format!("expected Level, got {other:?}"))),
    }

    let rt_wall_node = find_by_guid(&rt_graph, &wall_guid)?;
    let NodePayload::CustomJson(val) = &rt_wall_node.payload else {
        return Err(test_err("expected WallSpec"));
    };
    let rt_wall: WallSpec = serde_json::from_value(val.clone())?;
    assert!((rt_wall.start[0] - 415_002.0).abs() < 1e-6);
    assert!((rt_wall.start[1] - 348_003.0).abs() < 1e-6);
    assert!((rt_wall.end[0] - 415_008.0).abs() < 1e-6);
    assert!((rt_wall.base_elevation_m - 50.0).abs() < 1e-6);
    assert!((rt_wall.length_m() - 6.0).abs() < 1e-6);
    Ok(())
}

#[test]
fn pig_rebar_cage_export_and_ifcr_verification() -> Result<(), AecrIfcError> {
    let mut g = PigGraph::new();
    g.insert_node(PigNode {
        id: NodeId(1),
        guid: ElementGuid::from_seed(b"rebar-pig-lvl-1"),
        name: "Level 01".to_owned(),
        kind: NodeKind::Datum,
        inputs: Vec::new(),
        anchors: Vec::new(),
        payload: NodePayload::Level {
            elevation_m: 0.0,
            name: "Level 01".to_owned(),
        },
        content_hash: ContentHash::ZERO,
    })?;
    g.insert_node(PigNode {
        id: NodeId(2),
        guid: ElementGuid::from_seed(b"rebar-pig-sn-0"),
        name: "SN-0".to_owned(),
        kind: NodeKind::SolidFeature,
        inputs: Vec::new(),
        anchors: Vec::new(),
        payload: make_structural_node_payload([0.0, 0.0, 0.0])?,
        content_hash: ContentHash::ZERO,
    })?;
    g.insert_node(PigNode {
        id: NodeId(3),
        guid: ElementGuid::from_seed(b"rebar-pig-sn-1"),
        name: "SN-1".to_owned(),
        kind: NodeKind::SolidFeature,
        inputs: Vec::new(),
        anchors: Vec::new(),
        payload: make_structural_node_payload([0.0, 0.0, 3.6])?,
        content_hash: ContentHash::ZERO,
    })?;
    g.insert_node(PigNode {
        id: NodeId(4),
        guid: ElementGuid::from_seed(b"rebar-pig-sn-2"),
        name: "SN-2".to_owned(),
        kind: NodeKind::SolidFeature,
        inputs: Vec::new(),
        anchors: Vec::new(),
        payload: make_structural_node_payload([6.0, 0.0, 3.6])?,
        content_hash: ContentHash::ZERO,
    })?;

    let col_spec = PigPhysicsSpec::StructuralColumn {
        start_node: NodeId(2),
        end_node: NodeId(3),
        material: StructuralMaterialSpec::ConcreteC30,
        section: StructuralSectionSpec::Rectangular {
            width_m: 0.45,
            depth_m: 0.45,
        },
        member_design: None,
        ref_vector: None,
        timoshenko: false,
        story_drift_limit_ratio: None,
    };
    g.insert_node(PigNode {
        id: NodeId(5),
        guid: ElementGuid::from_seed(b"rebar-pig-col-1"),
        name: "C-101".to_owned(),
        kind: NodeKind::SolidFeature,
        inputs: vec![NodeId(1), NodeId(2), NodeId(3)],
        anchors: vec![DatumAnchor::LevelDatum {
            level_id: NodeId(1),
            elevation_offset_m: 0.0,
        }],
        payload: col_spec.to_payload()?,
        content_hash: ContentHash::ZERO,
    })?;

    let beam_spec = PigPhysicsSpec::StructuralBeam {
        start_node: NodeId(3),
        end_node: NodeId(4),
        material: StructuralMaterialSpec::ConcreteC30,
        section: StructuralSectionSpec::Rectangular {
            width_m: 0.30,
            depth_m: 0.60,
        },
        member_design: None,
        ref_vector: None,
        timoshenko: false,
    };
    g.insert_node(PigNode {
        id: NodeId(6),
        guid: ElementGuid::from_seed(b"rebar-pig-bm-1"),
        name: "B-101".to_owned(),
        kind: NodeKind::SolidFeature,
        inputs: vec![NodeId(1), NodeId(3), NodeId(4)],
        anchors: vec![DatumAnchor::LevelDatum {
            level_id: NodeId(1),
            elevation_offset_m: 0.0,
        }],
        payload: beam_spec.to_payload()?,
        content_hash: ContentHash::ZERO,
    })?;

    let col_cage = RebarCage3D::generate_column(
        &RebarSpec::column("C-101", 0.45, 0.45, 3.6, 0.04, 3, 3, H25, H10, 0.15)
            .with_side_bars(2, H20),
    )?;
    let beam_cage = RebarCage3D::generate_beam(
        &RebarSpec::beam("B-101", 0.30, 0.60, 6.0, 0.035, 2, H16, 3, H20, H10, 0.20)
            .with_end_hooks(true),
    )?;

    g.insert_node(PigNode {
        id: NodeId(7),
        guid: ElementGuid::from_seed(b"rebar-pig-cage-col"),
        name: "C-101-Rebar".to_owned(),
        kind: NodeKind::Assembly,
        inputs: vec![NodeId(5)],
        anchors: Vec::new(),
        payload: NodePayload::CustomJson(serde_json::to_value(&col_cage)?),
        content_hash: ContentHash::ZERO,
    })?;
    g.insert_node(PigNode {
        id: NodeId(8),
        guid: ElementGuid::from_seed(b"rebar-pig-cage-beam"),
        name: "B-101-Rebar".to_owned(),
        kind: NodeKind::Assembly,
        inputs: vec![NodeId(6)],
        anchors: Vec::new(),
        payload: NodePayload::CustomJson(serde_json::to_value(&beam_cage)?),
        content_hash: ContentHash::ZERO,
    })?;

    let snap = g.snapshot();
    let cfg = IfcExportConfig::default();
    let step_a = export_pig_to_ifc(&snap, &cfg)?;
    let step_b = export_pig_to_ifc(&snap, &cfg)?;
    assert_eq!(step_a, step_b);

    let limits = ScanLimits::default();
    let index = index_bytes(step_a.as_bytes(), &limits)?;
    let count_of = |tname: &str| -> usize {
        let Some(tid) = index.types.id_of(tname) else {
            return 0;
        };
        index.type_ids().iter().filter(|&&t| t == tid).count()
    };
    let expected_bars = col_cage.bar_count() + beam_cage.bar_count();
    assert_eq!(count_of("IFCREINFORCINGBAR"), expected_bars);
    assert_eq!(count_of("IFCSWEPTDISKSOLID"), expected_bars);
    assert_eq!(count_of("IFCPOLYLINE"), expected_bars);

    // Crate-root standalone helper sanity check.
    let standalone = export_rebar_cage_ifc43(&beam_cage, "B-101")?;
    let standalone_idx = index_bytes(standalone.as_bytes(), &limits)?;
    let bar_tid = standalone_idx
        .types
        .id_of("IFCREINFORCINGBAR")
        .ok_or_else(|| test_err("missing IFCREINFORCINGBAR type"))?;
    let standalone_bars = standalone_idx
        .type_ids()
        .iter()
        .filter(|&&t| t == bar_tid)
        .count();
    assert_eq!(standalone_bars, beam_cage.bar_count());

    // Structural members still import cleanly via import_ifc_bytes.
    let (_rt_graph, report) = import_ifc_bytes(step_a.as_bytes(), &IfcImportConfig::default())?;
    assert_eq!(report.columns, 1);
    assert_eq!(report.beams, 1);
    Ok(())
}

#[test]
fn shared_coordinates_epsg_32647_roundtrip() -> Result<(), AecrIfcError> {
    let mut g = PigGraph::new();
    let expected_coords = SharedCoordinates {
        crs_epsg: Some(32647),
        project_base_point_m: [0.0; 3],
        survey_point_m: [668_123.456, 1_520_987.654, 12.75],
        true_north_rad: 15.0_f64.to_radians(),
    };
    g.set_shared_coords(expected_coords)?;

    let lvl_guid = ElementGuid::from_seed(b"georef-32647-lvl-01");
    g.insert_node(PigNode {
        id: NodeId(1),
        guid: lvl_guid,
        name: "Level 01".to_owned(),
        kind: NodeKind::Datum,
        inputs: Vec::new(),
        anchors: Vec::new(),
        payload: NodePayload::Level {
            elevation_m: 0.0,
            name: "Level 01".to_owned(),
        },
        content_hash: ContentHash::ZERO,
    })?;

    let wall = WallSpec {
        id: "W-UTM-01".to_owned(),
        guid: ElementGuid::from_seed(b"georef-32647-wall-01"),
        start: [0.0, 0.0],
        end: [8.0, 0.0],
        base_anchor: DatumAnchor::LevelDatum {
            level_id: NodeId(1),
            elevation_offset_m: 0.0,
        },
        top_anchor: None,
        start_grid: None,
        end_grid: None,
        base_elevation_m: 0.0,
        height_m: 3.2,
        assembly: WallAssembly {
            name: "200mm RC Wall".to_owned(),
            layers: vec![WallLayer::new("RC Core", LayerFunction::Core, 0.20, "C30")],
        },
        openings: Vec::new(),
        work_section: WorkSection::BrickworkAndBlockwork,
        rate_code: "ISO-BRK-DEFAULT".to_owned(),
        phase: None,
    };
    g.insert_node(wall.to_pig_node(NodeId(2), vec![NodeId(1)])?)?;

    let step = export_pig_to_ifc(&g.snapshot(), &IfcExportConfig::default())?;
    assert!(step.contains("IFCPROJECTEDCRS"));
    assert!(step.contains("EPSG:32647"));
    assert!(step.contains("WGS84"));
    assert!(step.contains("IFCMAPCONVERSION"));

    let (rt_graph, report) = import_ifc_bytes(step.as_bytes(), &IfcImportConfig::default())?;
    assert_eq!(report.storeys, 1);
    assert_eq!(report.walls, 1);

    let rt_coords = rt_graph.shared_coords();
    assert_eq!(rt_coords.crs_epsg, Some(32647));
    for axis in 0..3 {
        let err = (rt_coords.survey_point_m[axis] - expected_coords.survey_point_m[axis]).abs();
        assert!(
            err < 1e-6,
            "survey_point_m[{axis}] round-trip error {err} exceeded 1e-6 m"
        );
    }
    let angle_err = (rt_coords.true_north_rad - expected_coords.true_north_rad).abs();
    assert!(
        angle_err < 1e-6,
        "true_north_rad round-trip error {angle_err} exceeded 1e-6 rad"
    );

    // Also verify atomic CommandBus import preserves SharedCoordinates.
    let mut bus = CommandBus::new();
    let (_rec, bus_report) = import_ifc_into_bus(
        step.as_bytes(),
        &mut bus,
        ActorId::new("georef-test"),
        1_700_000_000,
        &IfcImportConfig::default(),
    )?;
    assert_eq!(bus_report.walls, 1);
    let bus_coords = bus.graph().shared_coords();
    assert_eq!(bus_coords.crs_epsg, Some(32647));
    for axis in 0..3 {
        let err = (bus_coords.survey_point_m[axis] - expected_coords.survey_point_m[axis]).abs();
        assert!(
            err < 1e-6,
            "bus survey_point_m[{axis}] round-trip error {err} exceeded 1e-6 m"
        );
    }
    assert!((bus_coords.true_north_rad - expected_coords.true_north_rad).abs() < 1e-6);

    Ok(())
}
