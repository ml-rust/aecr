//! End-to-end Author -> Issue -> Revise -> Re-Issue acceptance tests spanning
//! `aecr-pig` (`family`, `modify`, `snap`), `aecr-arch` (`curtain_wall`, `wall_join`),
//! and `aecr-draw` (`view_registry`, `schedule`, `keynote`, `publisher`).

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::f64::consts::{FRAC_PI_2, FRAC_PI_4};

use aecr::arch::{
    ArcWallSpec, CurtainGridSpacing, CurtainPanelKind, CurtainWallSpec, LayerFunction,
    LayerPriority, MullionProfile, SlantedWallSpec, WallAssembly, WallJoinKind, WallLayer,
    WallSpec, arc_wall_area_and_volume, build_arc_wall_brep, build_curtain_wall_breps,
    build_slanted_wall_brep, curtain_wall_takeoff, resolve_wall_join,
};
use aecr::cost::WorkSection;
use aecr::draw::{
    AreaZone, AreaZoneKind, CropAnnotationMode, DrawingScale, DrawingSheet, HatchPattern,
    KeynoteDatabase, KeynoteEntry, KeynoteTag, PaperOrientation, PaperSize, RevisionCloud,
    RevisionEntry, ScheduleColumn, ScheduleSpec, ScheduleValue, SheetFormat, SheetIssueRecord,
    SheetViewport, TitleBlockSpec, TransmittalMatrix, ViewDiscipline, ViewFilterRule, ViewKind,
    ViewRange, ViewRangeBand, ViewRegistry, ViewSpec, ViewTemplate, apply_schedule_cell_edit,
    compile_area_plan, compile_schedule, compile_sheet_keynote_legend,
    publish_sheet_set_with_model,
};
use aecr::pig::{
    ActorId, Command, CommandBus, ContentHash, DatumAnchor, ElementGuid, FamilyCatalog,
    FamilyParamValue, NodeId, NodeKind, NodePayload, PigGraph, PigNode, PinRegistry,
    PlaceInstanceSpec, SnapEngine, SnapKind, SnapMask, SnapQuery, linear_array, measure_between,
    mirror_nodes, move_nodes, offset_wall, split_wall_at, trim_extend_wall_to_line,
};
use cadr::brep::BrepModel;
use cadr::hlr::{HlrConfig, SectionPlane, SectionVolume, ViewProjection};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn make_level_node(id: NodeId, name: &str, elevation_m: f64) -> PigNode {
    PigNode {
        id,
        guid: ElementGuid::from_seed(format!("level:{name}:{}", id.get()).as_bytes()),
        name: name.to_owned(),
        kind: NodeKind::Datum,
        inputs: Vec::new(),
        anchors: Vec::new(),
        payload: NodePayload::Level {
            elevation_m,
            name: name.to_owned(),
        },
        content_hash: ContentHash::ZERO,
    }
}

fn make_wall_node(
    id: NodeId,
    name: &str,
    level_id: NodeId,
    start: [f64; 2],
    end: [f64; 2],
    dims: [f64; 3],
) -> PigNode {
    let [base_elevation_m, height_m, thickness_m] = dims;
    PigNode {
        id,
        guid: ElementGuid::from_seed(format!("wall:{name}:{}", id.get()).as_bytes()),
        name: name.to_owned(),
        kind: NodeKind::SolidFeature,
        inputs: vec![level_id],
        anchors: vec![DatumAnchor::LevelDatum {
            level_id,
            elevation_offset_m: 0.0,
        }],
        payload: NodePayload::CustomJson(serde_json::json!({
            "id": name,
            "category": "wall",
            "start": start,
            "end": end,
            "base_elevation_m": base_elevation_m,
            "height_m": height_m,
            "thickness_m": thickness_m,
        })),
        content_hash: ContentHash::ZERO,
    }
}

fn build_floor_plan_sheet(
    drawing_no: &str,
    title: &str,
    revision: &str,
    date_iso: &str,
    level_id: NodeId,
    base_z: f64,
) -> Result<DrawingSheet, Box<dyn std::error::Error>> {
    let mut sheet = DrawingSheet::new(
        PaperSize::IsoA3,
        PaperOrientation::Landscape,
        DrawingScale::scale_1_100(),
        TitleBlockSpec {
            project_title: "TWO-STOREY COMMERCIAL PAVILION".to_owned(),
            drawing_title: title.to_owned(),
            drawing_no: drawing_no.to_owned(),
            revision: revision.to_owned(),
            authority: "CITY BUILDING DEPT".to_owned(),
            designer_name: "A. ARCHITECT".to_owned(),
            designer_reg_no: "AR-2026".to_owned(),
            date_iso: date_iso.to_owned(),
            client_name: "METRO DEV".to_owned(),
            sheet_index: "1 OF 2".to_owned(),
        },
    );

    let assembly = WallAssembly {
        name: "Exterior RC 250mm".to_owned(),
        layers: vec![WallLayer::new(
            "RC Core",
            LayerFunction::Core,
            0.25,
            "ConcreteC40",
        )],
    };
    let segments = [
        ("W-S", [0.0, 0.0], [12.0, 0.0]),
        ("W-E", [12.0, 0.0], [12.0, 8.0]),
        ("W-N", [12.0, 8.0], [0.0, 8.0]),
        ("W-W", [0.0, 8.0], [0.0, 0.0]),
    ];
    let walls: Vec<WallSpec> = segments
        .iter()
        .map(|(wid, start, end)| WallSpec {
            id: (*wid).to_owned(),
            guid: ElementGuid::from_seed(format!("{drawing_no}:{wid}").as_bytes()),
            start: *start,
            end: *end,
            base_anchor: DatumAnchor::LevelDatum {
                level_id,
                elevation_offset_m: 0.0,
            },
            top_anchor: None,
            start_grid: None,
            end_grid: None,
            base_elevation_m: base_z,
            height_m: 3.6,
            assembly: assembly.clone(),
            openings: Vec::new(),
            work_section: WorkSection::ConcreteWork,
            rate_code: "RC-EXT-250".to_owned(),
            phase: None,
        })
        .collect();

    sheet.add_viewport(
        SheetViewport {
            id: format!("vp-{drawing_no}"),
            title: title.to_owned(),
            view: ViewProjection::plan([6.0, 4.0, base_z], 20.0)?,
            section: Some(SectionVolume::half_space(SectionPlane::horizontal(
                base_z + 1.2,
            )?)),
            hlr_config: HlrConfig::default(),
            scale: DrawingScale::scale_1_100(),
            sheet_origin_mm: [80.0, 110.0],
            default_hatch: HatchPattern::Diagonal45 { spacing_mm: 3.0 },
            hatch_by_solid: BTreeMap::new(),
            layer_by_solid: BTreeMap::new(),
            walls: Vec::new(),
            scope_box: None,
            crop_annotation_mode: CropAnnotationMode::default(),
        }
        .with_walls(walls),
    );
    Ok(sheet)
}

fn door_schedule_spec() -> ScheduleSpec {
    ScheduleSpec {
        title: "DOOR SCHEDULE".to_owned(),
        node_kind_filter: Some(NodeKind::Opening),
        category_filter: Some("door".to_owned()),
        columns: vec![
            ScheduleColumn {
                header: "Name".to_owned(),
                field_key: "name".to_owned(),
                formula: None,
                format_decimals: 0,
                show_total: false,
            },
            ScheduleColumn {
                header: "Mark".to_owned(),
                field_key: "mark".to_owned(),
                formula: None,
                format_decimals: 0,
                show_total: false,
            },
            ScheduleColumn {
                header: "Width (m)".to_owned(),
                field_key: "width_m".to_owned(),
                formula: None,
                format_decimals: 2,
                show_total: false,
            },
            ScheduleColumn {
                header: "Height (m)".to_owned(),
                field_key: "height_m".to_owned(),
                formula: None,
                format_decimals: 2,
                show_total: false,
            },
            ScheduleColumn {
                header: "Area (m2)".to_owned(),
                field_key: "area_m2".to_owned(),
                formula: Some("width_m * height_m".to_owned()),
                format_decimals: 3,
                show_total: true,
            },
            ScheduleColumn {
                header: "Cost (USD)".to_owned(),
                field_key: "cost_usd".to_owned(),
                formula: Some("area_m2 * 450.0".to_owned()),
                format_decimals: 2,
                show_total: true,
            },
        ],
        sort_by: Some("id".to_owned()),
        sort_descending: false,
    }
}

fn check_brep_euler_and_volume(model: &BrepModel) -> Result<(f64, usize, usize, usize), String> {
    let Some((solid_id, _)) = model.solids.iter().next() else {
        return Err("BrepModel contains no solid".to_owned());
    };
    let report = model
        .check_manifold_and_euler(solid_id)
        .map_err(|e| format!("Euler check failed: {e}"))?;
    let chi = report.vertices as isize - report.edges as isize + report.faces as isize;
    if report.euler_characteristic != 2 || chi != 2 {
        return Err(format!(
            "expected V - E + F = 2, got chi={chi} (V={}, E={}, F={})",
            report.vertices, report.edges, report.faces
        ));
    }
    if !report.volume.is_finite() || report.volume <= 0.0 {
        return Err(format!("expected positive volume, got {}", report.volume));
    }
    Ok((report.volume, report.vertices, report.edges, report.faces))
}

fn wall_endpoints(graph: &PigGraph, id: NodeId) -> Result<([f64; 2], [f64; 2]), String> {
    let node = graph
        .get(id)
        .ok_or_else(|| format!("missing wall node {id}"))?;
    let NodePayload::CustomJson(serde_json::Value::Object(map)) = &node.payload else {
        return Err(format!("wall node {id} is not CustomJson object"));
    };
    let read_xy = |key: &str| -> Result<[f64; 2], String> {
        let arr = map
            .get(key)
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| format!("missing '{key}' array on wall {id}"))?;
        let x = arr
            .first()
            .and_then(serde_json::Value::as_f64)
            .ok_or_else(|| format!("missing '{key}[0]' on wall {id}"))?;
        let y = arr
            .get(1)
            .and_then(serde_json::Value::as_f64)
            .ok_or_else(|| format!("missing '{key}[1]' on wall {id}"))?;
        Ok([x, y])
    };
    Ok((read_xy("start")?, read_xy("end")?))
}

#[test]
fn author_issue_revise_reissue_two_storey_building() -> TestResult {
    let actor = || ActorId::new("architect-1");
    let mut ts = 1_000_u64;
    let mut next_ts = || {
        ts += 100;
        ts
    };

    // =========================================================================
    // 1. AUTHOR: Two-storey building (L01 @ 0.0m, L02 @ 3.6m)
    // =========================================================================
    let mut bus = CommandBus::new();
    let mut catalog = FamilyCatalog::with_starter_library();

    let l01_id = NodeId::new(1);
    let l02_id = NodeId::new(2);
    let _ = bus.apply_batch(
        actor(),
        next_ts(),
        vec![
            Command::UpsertNode {
                node: make_level_node(l01_id, "L01", 0.0),
            },
            Command::UpsertNode {
                node: make_level_node(l02_id, "L02", 3.6),
            },
        ],
    )?;

    // Place 4 exterior perimeter walls on L01 (12.0m x 8.0m bay)
    let w_south = NodeId::new(10);
    let w_east = NodeId::new(11);
    let w_north = NodeId::new(12);
    let w_west = NodeId::new(13);
    let _ = bus.apply_batch(
        actor(),
        next_ts(),
        vec![
            Command::UpsertNode {
                node: make_wall_node(
                    w_south,
                    "W-L01-S",
                    l01_id,
                    [0.0, 0.0],
                    [12.0, 0.0],
                    [0.0, 3.6, 0.25],
                ),
            },
            Command::UpsertNode {
                node: make_wall_node(
                    w_east,
                    "W-L01-E",
                    l01_id,
                    [12.0, 0.0],
                    [12.0, 8.0],
                    [0.0, 3.6, 0.25],
                ),
            },
            Command::UpsertNode {
                node: make_wall_node(
                    w_north,
                    "W-L01-N",
                    l01_id,
                    [12.0, 8.0],
                    [0.0, 8.0],
                    [0.0, 3.6, 0.25],
                ),
            },
            Command::UpsertNode {
                node: make_wall_node(
                    w_west,
                    "W-L01-W",
                    l01_id,
                    [0.0, 8.0],
                    [0.0, 0.0],
                    [0.0, 3.6, 0.25],
                ),
            },
        ],
    )?;

    // Hosted door (door-single-flush 900x2100), hosted window (window-casement 1200x1500),
    // and RC columns (col-rc-rect 400x400) on L01.
    let (_, door_l01) = catalog.place_instance(
        &mut bus,
        PlaceInstanceSpec {
            node_id: Some(NodeId::new(20)),
            name: Some("D-L01-01".to_owned()),
            family_id: "door-single-flush".to_owned(),
            type_id: "900x2100".to_owned(),
            host_node_id: Some(w_south),
            level_id: Some(l01_id),
            origin: [3.0, 0.0, 0.0],
            rotation_rad: 0.0,
            flipped: false,
            phase: None,
            instance_overrides: BTreeMap::from([(
                "mark".to_owned(),
                FamilyParamValue::Text("D-101".to_owned()),
            )]),
            adaptive_points: Vec::new(),
        },
        actor(),
        next_ts(),
    )?;

    let (_, win_l01) = catalog.place_instance(
        &mut bus,
        PlaceInstanceSpec {
            node_id: Some(NodeId::new(21)),
            name: Some("WIN-L01-01".to_owned()),
            family_id: "window-casement".to_owned(),
            type_id: "1200x1500".to_owned(),
            host_node_id: Some(w_south),
            level_id: Some(l01_id),
            origin: [8.0, 0.0, 0.9],
            rotation_rad: 0.0,
            flipped: false,
            phase: None,
            instance_overrides: BTreeMap::new(),
            adaptive_points: Vec::new(),
        },
        actor(),
        next_ts(),
    )?;

    let (_, col_l01_a) = catalog.place_instance(
        &mut bus,
        PlaceInstanceSpec {
            node_id: Some(NodeId::new(30)),
            name: Some("C-L01-A1".to_owned()),
            family_id: "col-rc-rect".to_owned(),
            type_id: "400x400".to_owned(),
            host_node_id: None,
            level_id: Some(l01_id),
            origin: [0.0, 0.0, 0.0],
            rotation_rad: 0.0,
            flipped: false,
            phase: None,
            instance_overrides: BTreeMap::new(),
            adaptive_points: Vec::new(),
        },
        actor(),
        next_ts(),
    )?;

    let (_, col_l01_b) = catalog.place_instance(
        &mut bus,
        PlaceInstanceSpec {
            node_id: Some(NodeId::new(31)),
            name: Some("C-L01-B1".to_owned()),
            family_id: "col-rc-rect".to_owned(),
            type_id: "400x400".to_owned(),
            host_node_id: None,
            level_id: Some(l01_id),
            origin: [6.0, 0.0, 0.0],
            rotation_rad: 0.0,
            flipped: false,
            phase: None,
            instance_overrides: BTreeMap::new(),
            adaptive_points: Vec::new(),
        },
        actor(),
        next_ts(),
    )?;

    // Replicate entire L01 floor plate to L02 (+3.6m Z shift) in 1 atomic transaction.
    let l01_plate = [
        w_south,
        w_east,
        w_north,
        w_west,
        door_l01.node_id,
        win_l01.node_id,
        col_l01_a.node_id,
        col_l01_b.node_id,
    ];
    let (_, l02_nodes) =
        catalog.copy_nodes_to_level(&mut bus, &l01_plate, 0.0, l02_id, 3.6, actor(), next_ts())?;
    assert_eq!(l02_nodes.len(), l01_plate.len());
    let door_l02_id = l02_nodes[4];
    let col_l02_a_id = l02_nodes[6];

    let door_l02_inst = catalog
        .instance(door_l02_id)
        .ok_or("L02 replicated door missing from FamilyCatalog")?;
    assert!((door_l02_inst.origin[2] - 3.6).abs() < 1e-12);
    assert_eq!(door_l02_inst.level_id, Some(l02_id));
    assert_eq!(door_l02_inst.host_node_id, Some(l02_nodes[0]));

    // Verify SnapEngine snaps to exact wall endpoints & midpoints and measure_between bay spans.
    let endpoint_mask = SnapMask {
        endpoint: true,
        ..SnapMask::none()
    };
    let snap_se = SnapEngine::find_nearest(
        bus.graph(),
        &SnapQuery {
            cursor: [11.98, 0.01, 0.0],
            tolerance_m: 0.1,
            mask: endpoint_mask,
        },
    )
    .ok_or("failed to snap to SE wall corner")?;
    assert_eq!(snap_se.kind, SnapKind::Endpoint);
    assert!((snap_se.point[0] - 12.0).abs() < 1e-9);
    assert!((snap_se.point[1] - 0.0).abs() < 1e-9);

    let snap_ne = SnapEngine::find_nearest(
        bus.graph(),
        &SnapQuery {
            cursor: [12.02, 7.99, 0.0],
            tolerance_m: 0.1,
            mask: endpoint_mask,
        },
    )
    .ok_or("failed to snap to NE wall corner")?;
    assert_eq!(snap_ne.kind, SnapKind::Endpoint);
    assert!((snap_ne.point[0] - 12.0).abs() < 1e-9);
    assert!((snap_ne.point[1] - 8.0).abs() < 1e-9);

    let midpoint_mask = SnapMask {
        midpoint: true,
        ..SnapMask::none()
    };
    let snap_mid_south = SnapEngine::find_nearest(
        bus.graph(),
        &SnapQuery {
            cursor: [6.01, 0.02, 0.0],
            tolerance_m: 0.1,
            mask: midpoint_mask,
        },
    )
    .ok_or("failed to snap to south wall midpoint")?;
    assert_eq!(snap_mid_south.kind, SnapKind::Midpoint);
    assert!((snap_mid_south.point[0] - 6.0).abs() < 1e-9);
    assert!((snap_mid_south.point[1] - 0.0).abs() < 1e-9);

    let bay_x = measure_between([0.0, 0.0, 0.0], snap_se.point)?;
    assert!((bay_x.distance_m - 12.0).abs() < 1e-9);
    assert!((bay_x.horizontal_m - 12.0).abs() < 1e-9);
    let bay_y = measure_between(snap_se.point, snap_ne.point)?;
    assert!((bay_y.distance_m - 8.0).abs() < 1e-9);
    assert!((bay_y.angle_xy_deg - 90.0).abs() < 1e-9);

    // Verify CurtainWallSpec facade builds Euler-valid B-Reps (V - E + F = 2).
    let curtain_spec = CurtainWallSpec {
        name: "CW-SOUTH-FACADE".to_owned(),
        start_xy: [0.0, 0.0],
        end_xy: [12.0, 0.0],
        base_z_m: 0.0,
        height_m: 7.2,
        vertical_grid: CurtainGridSpacing::FixedCount(4),
        horizontal_grid: CurtainGridSpacing::FixedCount(2),
        mullion: MullionProfile {
            width_m: 0.06,
            depth_m: 0.15,
            material: "AnodizedAluminum".to_owned(),
        },
        default_panel: CurtainPanelKind::Glazed {
            thickness_m: 0.032,
            u_value_w_m2k: 1.1,
        },
        panel_overrides: BTreeMap::from([(
            (0, 1),
            CurtainPanelKind::Spandrel {
                thickness_m: 0.05,
                material: "InsulatedAluminumSpandrel".to_owned(),
            },
        )]),
        merged_cells: BTreeMap::new(),
        mullion_overrides: BTreeMap::new(),
    };
    let cw_breps = build_curtain_wall_breps(&curtain_spec)?;
    assert!(!cw_breps.is_empty());
    for brep in &cw_breps {
        let _ = check_brep_euler_and_volume(brep)?;
    }
    let cw_takeoff = curtain_wall_takeoff(&curtain_spec)?;
    assert_eq!(cw_takeoff.panel_count, 8);
    assert!(cw_takeoff.glazed_area_m2 > 0.0);
    assert!(cw_takeoff.spandrel_area_m2 > 0.0);
    assert!(cw_takeoff.total_mullion_length_m > 0.0);

    // Verify resolve_wall_join trims L-join layers by priority 1..5.
    let wall_layers_a = vec![
        ("RC Core".to_owned(), LayerPriority::Structure, 0.20),
        ("Sheathing".to_owned(), LayerPriority::Substrate, 0.02),
        ("Insulation".to_owned(), LayerPriority::ThermalAir, 0.06),
        ("Plaster".to_owned(), LayerPriority::Finish1, 0.015),
        ("Skim".to_owned(), LayerPriority::Finish2, 0.005),
    ];
    let wall_layers_b = wall_layers_a.clone();
    let join_trims = resolve_wall_join(
        "W-L01-S",
        &wall_layers_a,
        "W-L01-E",
        &wall_layers_b,
        FRAC_PI_2,
        WallJoinKind::LJoinMiter,
    )?;
    assert_eq!(join_trims.len(), 10);
    // Priority 1 (Structure) beats all lower-priority layers -> positive extension, miter PI/4.
    assert_eq!(join_trims[0].priority, LayerPriority::Structure);
    assert!(join_trims[0].extension_delta_m > 0.0);
    assert!((join_trims[0].miter_angle_rad - FRAC_PI_4).abs() < 1e-12);
    // Priority 5 (Finish2) loses to all higher-priority layers -> negative trim, miter PI/4.
    assert_eq!(join_trims[4].priority, LayerPriority::Finish2);
    assert!(join_trims[4].extension_delta_m < 0.0);
    assert!((join_trims[4].miter_angle_rad - FRAC_PI_4).abs() < 1e-12);
    // Monotonically non-increasing extension deltas from priority 1 down to 5.
    for pair in join_trims[..5].windows(2) {
        assert!(pair[0].extension_delta_m > pair[1].extension_delta_m);
    }

    // =========================================================================
    // 2. ISSUE REV A: Views, Area Plan, Schedule, Keynote Legend, Publish
    // =========================================================================
    let mut view_registry = ViewRegistry::new();
    let plan_range = ViewRange {
        top_m: 3.4,
        cut_plane_m: 1.2,
        bottom_m: 0.0,
        view_depth_m: -0.3,
        overhead_dashed: true,
    };
    view_registry.register_template(ViewTemplate {
        name: "ARCH-FLOOR-PLAN-100".to_owned(),
        discipline: ViewDiscipline::Architecture,
        scale: DrawingScale::scale_1_100(),
        view_range: Some(plan_range),
        filters: vec![ViewFilterRule {
            name: "FireRatedHighlight".to_owned(),
            category_match: "door".to_owned(),
            param_key: "fire_rated".to_owned(),
            equals_value: "true".to_owned(),
            visible: true,
            halftone: false,
            override_hex: Some("#CC2200".to_owned()),
        }],
    })?;
    view_registry.create_view(ViewSpec {
        view_id: "V-FP-L01".to_owned(),
        name: "LEVEL 01 FLOOR PLAN".to_owned(),
        kind: ViewKind::FloorPlan,
        discipline: ViewDiscipline::Architecture,
        scale: DrawingScale::scale_1_100(),
        view_range: None,
        underlay: None,
        filters: Vec::new(),
        template_name: Some("ARCH-FLOOR-PLAN-100".to_owned()),
        scope_box_id: None,
    })?;
    view_registry.create_view(ViewSpec {
        view_id: "V-AP-GFA".to_owned(),
        name: "GROSS FLOOR AREA PLAN".to_owned(),
        kind: ViewKind::AreaPlan,
        discipline: ViewDiscipline::Architecture,
        scale: DrawingScale::scale_1_200(),
        view_range: Some(plan_range),
        underlay: None,
        filters: Vec::new(),
        template_name: None,
        scope_box_id: None,
    })?;

    let door_vis = view_registry.evaluate_element_visibility(
        "V-FP-L01",
        "door",
        &BTreeMap::from([("fire_rated".to_owned(), "true".to_owned())]),
        Some((0.0, 2.1)),
    )?;
    assert!(door_vis.visible);
    assert_eq!(door_vis.range_band, Some(ViewRangeBand::Cut));
    assert_eq!(door_vis.override_hex.as_deref(), Some("#CC2200"));

    // Compile AreaPlanReport across both 96 m2 storeys on a 160 m2 site.
    let area_report = compile_area_plan(
        &[
            AreaZone {
                name: "L01 Office Suite".to_owned(),
                category: AreaZoneKind::NetFloor,
                area_m2: 72.0,
            },
            AreaZone {
                name: "L01 Corridor".to_owned(),
                category: AreaZoneKind::Circulation,
                area_m2: 14.0,
            },
            AreaZone {
                name: "L01 Core".to_owned(),
                category: AreaZoneKind::Core,
                area_m2: 10.0,
            },
            AreaZone {
                name: "L02 Office Suite".to_owned(),
                category: AreaZoneKind::NetFloor,
                area_m2: 72.0,
            },
            AreaZone {
                name: "L02 Corridor".to_owned(),
                category: AreaZoneKind::Circulation,
                area_m2: 14.0,
            },
            AreaZone {
                name: "L02 Core".to_owned(),
                category: AreaZoneKind::Core,
                area_m2: 10.0,
            },
        ],
        Some(160.0),
    )?;
    assert!((area_report.gross_floor_area_m2 - 192.0).abs() < 1e-9);
    assert!((area_report.net_floor_area_m2 - 144.0).abs() < 1e-9);
    assert!((area_report.circulation_m2 - 28.0).abs() < 1e-9);
    assert!((area_report.efficiency_ratio - 0.75).abs() < 1e-9);
    let plot_ratio = area_report
        .plot_ratio
        .ok_or("expected plot_ratio when site_area_m2 is provided")?;
    assert!((plot_ratio - 1.2).abs() < 1e-9);

    // Compile Door Schedule (Rev A) with computed area_m2 and cost_usd columns.
    let sched_spec = door_schedule_spec();
    let sched_rev_a = compile_schedule(bus.graph(), &sched_spec)?;
    assert_eq!(sched_rev_a.rows.len(), 2);
    for row in &sched_rev_a.rows {
        let w = row
            .cells
            .get("width_m")
            .and_then(ScheduleValue::as_f64)
            .ok_or("missing width_m in Rev A door schedule")?;
        let area = row
            .cells
            .get("area_m2")
            .and_then(ScheduleValue::as_f64)
            .ok_or("missing area_m2 in Rev A door schedule")?;
        assert!((w - 0.9).abs() < 1e-9);
        assert!((area - 1.89).abs() < 1e-9);
    }
    let total_area_a = sched_rev_a
        .totals
        .get("area_m2")
        .copied()
        .ok_or("missing area_m2 total in Rev A")?;
    let total_cost_a = sched_rev_a
        .totals
        .get("cost_usd")
        .copied()
        .ok_or("missing cost_usd total in Rev A")?;
    assert!((total_area_a - 3.78).abs() < 1e-9);
    assert!((total_cost_a - 1701.0).abs() < 1e-9);

    // Compile per-sheet KeynoteLegend from KeynoteDatabase.
    let mut keynote_db = KeynoteDatabase::new();
    keynote_db.insert(KeynoteEntry {
        key: "03.30.01".to_owned(),
        description: "Cast-in-place C40 reinforced concrete wall".to_owned(),
        category: "Concrete".to_owned(),
    })?;
    keynote_db.insert(KeynoteEntry {
        key: "08.11.13".to_owned(),
        description: "Solid core timber flush door, 30-min fire rated".to_owned(),
        category: "Doors".to_owned(),
    })?;
    keynote_db.insert(KeynoteEntry {
        key: "08.44.13".to_owned(),
        description: "Glazed aluminum curtain wall facade".to_owned(),
        category: "Glazing".to_owned(),
    })?;
    let tags = vec![
        KeynoteTag {
            key: "08.11.13".to_owned(),
            node_id: Some(door_l01.node_id),
            sheet_number: "A-101".to_owned(),
            position_mm: [120.0, 95.0],
        },
        KeynoteTag {
            key: "03.30.01".to_owned(),
            node_id: Some(w_south),
            sheet_number: "A-101".to_owned(),
            position_mm: [140.0, 90.0],
        },
        KeynoteTag {
            key: "08.44.13".to_owned(),
            node_id: None,
            sheet_number: "A-102".to_owned(),
            position_mm: [150.0, 120.0],
        },
    ];
    let legend_a101 = compile_sheet_keynote_legend(&keynote_db, &tags, "A-101")?;
    assert_eq!(legend_a101.len(), 2);
    assert_eq!(legend_a101[0].key, "03.30.01");
    assert_eq!(legend_a101[1].key, "08.11.13");

    // Publish Revision A (PDF/A-2b + DXF R2000 + TransmittalMatrix CSV).
    let empty_brep = BrepModel::new();
    let rev_a_sheets = vec![
        build_floor_plan_sheet(
            "A-101",
            "LEVEL 01 FLOOR PLAN",
            "A",
            "2026-11-15",
            l01_id,
            0.0,
        )?,
        build_floor_plan_sheet(
            "A-102",
            "LEVEL 02 FLOOR PLAN",
            "A",
            "2026-11-15",
            l02_id,
            3.6,
        )?,
    ];
    let rev_a_entry = RevisionEntry {
        code: "A".to_owned(),
        date_iso: "2026-11-15".to_owned(),
        description: "Issued for tender".to_owned(),
        issued_to: "General Contractor".to_owned(),
    };
    let rev_a_issues = vec![
        SheetIssueRecord {
            sheet_number: "A-101".to_owned(),
            sheet_title: "LEVEL 01 FLOOR PLAN".to_owned(),
            revisions: vec![rev_a_entry.clone()],
            clouds: Vec::new(),
        },
        SheetIssueRecord {
            sheet_number: "A-102".to_owned(),
            sheet_title: "LEVEL 02 FLOOR PLAN".to_owned(),
            revisions: vec![rev_a_entry.clone()],
            clouds: Vec::new(),
        },
    ];
    let formats = [SheetFormat::PdfA2b, SheetFormat::DxfR2000];
    let (pub_a_report, pub_a_files) = publish_sheet_set_with_model(
        &rev_a_sheets,
        &empty_brep,
        &[],
        Some(bus.graph()),
        &rev_a_issues,
        &formats,
    )?;
    assert_eq!(pub_a_report.items.len(), 4);
    assert_eq!(pub_a_files.len(), 4);
    assert!(
        pub_a_report
            .transmittal_csv
            .contains("A-101,LEVEL 01 FLOOR PLAN,A,0,X")
    );

    let rev_a_root_hash = bus.snapshot().root_hash;
    let rev_a_hashes: Vec<String> = pub_a_report
        .items
        .iter()
        .map(|i| i.sha256_hex.clone())
        .collect();

    // =========================================================================
    // 3. REVISE: Type propagation, modify + pin protection, schedule writeback
    // =========================================================================
    let mut revision_tx_count = 0_usize;

    // 3a. Propagate door-single-flush (900x2100) width_m: 0.9 -> 1.0 in 1 atomic tx.
    let pre_prop_rev = bus.graph().revision();
    let prop_report = catalog.propagate_type_change(
        &mut bus,
        "door-single-flush",
        "900x2100",
        "width_m",
        FamilyParamValue::LengthM(1.0),
        actor(),
        next_ts(),
    )?;
    revision_tx_count += 1;
    assert_eq!(prop_report.revision, pre_prop_rev.next());
    assert_eq!(prop_report.updated_nodes.len(), 2);
    assert!(prop_report.updated_nodes.contains(&door_l01.node_id));
    assert!(prop_report.updated_nodes.contains(&door_l02_id));

    // 3b. Pin col_l01_a and verify PinRegistry blocks moving it, while unlocked col_l01_b moves
    //     and linear_array creates additional bay columns.
    let mut pins = PinRegistry::new();
    assert!(pins.pin(col_l01_a.node_id));
    assert!(pins.pin(l01_id));
    let hash_before_blocked_move = bus.snapshot().root_hash;
    let blocked = move_nodes(
        &mut bus,
        &pins,
        &[col_l01_a.node_id],
        [0.5, 0.0, 0.0],
        actor(),
        next_ts(),
    );
    assert!(blocked.is_err());
    assert_eq!(bus.snapshot().root_hash, hash_before_blocked_move);

    let _ = move_nodes(
        &mut bus,
        &pins,
        &[col_l01_b.node_id],
        [0.0, 4.0, 0.0],
        actor(),
        next_ts(),
    )?;
    revision_tx_count += 1;

    let (_, arrayed_cols) = linear_array(
        &mut bus,
        &[col_l02_a_id],
        [6.0, 0.0, 0.0],
        2,
        actor(),
        next_ts(),
    )?;
    revision_tx_count += 1;
    assert_eq!(arrayed_cols.len(), 2);

    // 3c. Two-way schedule cell edit straight from the schedule table.
    let _ = apply_schedule_cell_edit(
        &mut bus,
        door_l01.node_id,
        "mark",
        ScheduleValue::Text("D-101-REV-B".to_owned()),
        actor(),
        next_ts(),
    )?;
    revision_tx_count += 1;
    assert_eq!(revision_tx_count, 4);

    // =========================================================================
    // 4. RE-ISSUE REV B: Recompile schedule, publish with RevisionCloud, undo
    // =========================================================================
    let sched_rev_b = compile_schedule(bus.graph(), &sched_spec)?;
    assert_eq!(sched_rev_b.rows.len(), 2);
    for row in &sched_rev_b.rows {
        let w = row
            .cells
            .get("width_m")
            .and_then(ScheduleValue::as_f64)
            .ok_or("missing width_m in Rev B door schedule")?;
        let area = row
            .cells
            .get("area_m2")
            .and_then(ScheduleValue::as_f64)
            .ok_or("missing area_m2 in Rev B door schedule")?;
        assert!((w - 1.0).abs() < 1e-9);
        assert!((area - 2.1).abs() < 1e-9);
    }
    let l01_door_row = sched_rev_b
        .rows
        .iter()
        .find(|r| r.node_id == Some(door_l01.node_id))
        .ok_or("missing L01 door row in Rev B schedule")?;
    assert_eq!(
        l01_door_row.cells.get("mark"),
        Some(&ScheduleValue::Text("D-101-REV-B".to_owned()))
    );
    let total_area_b = sched_rev_b
        .totals
        .get("area_m2")
        .copied()
        .ok_or("missing area_m2 total in Rev B")?;
    let total_cost_b = sched_rev_b
        .totals
        .get("cost_usd")
        .copied()
        .ok_or("missing cost_usd total in Rev B")?;
    assert!((total_area_b - 4.2).abs() < 1e-9);
    assert!((total_cost_b - 1890.0).abs() < 1e-9);
    assert!(total_area_b > total_area_a);
    assert!(total_cost_b > total_cost_a);

    // Publish Revision B with RevisionCloud + updated SheetIssueRecord.
    let rev_b_sheets = vec![
        build_floor_plan_sheet(
            "A-101",
            "LEVEL 01 FLOOR PLAN",
            "B",
            "2026-12-05",
            l01_id,
            0.0,
        )?,
        build_floor_plan_sheet(
            "A-102",
            "LEVEL 02 FLOOR PLAN",
            "B",
            "2026-12-05",
            l02_id,
            3.6,
        )?,
    ];
    let rev_b_entry = RevisionEntry {
        code: "B".to_owned(),
        date_iso: "2026-12-05".to_owned(),
        description: "Widened flush doors to 1000mm and updated column grid".to_owned(),
        issued_to: "City Building Dept".to_owned(),
    };
    let rev_b_issues = vec![
        SheetIssueRecord {
            sheet_number: "A-101".to_owned(),
            sheet_title: "LEVEL 01 FLOOR PLAN".to_owned(),
            revisions: vec![rev_a_entry.clone(), rev_b_entry.clone()],
            clouds: vec![RevisionCloud {
                revision_code: "B".to_owned(),
                sheet_number: "A-101".to_owned(),
                bbox_mm: [95.0, 100.0, 135.0, 125.0],
                note: "Door D-101 widened to 1000mm".to_owned(),
            }],
        },
        SheetIssueRecord {
            sheet_number: "A-102".to_owned(),
            sheet_title: "LEVEL 02 FLOOR PLAN".to_owned(),
            revisions: vec![rev_a_entry, rev_b_entry],
            clouds: vec![RevisionCloud {
                revision_code: "B".to_owned(),
                sheet_number: "A-102".to_owned(),
                bbox_mm: [95.0, 100.0, 135.0, 125.0],
                note: "L02 door widened and column bay arrayed".to_owned(),
            }],
        },
    ];

    let transmittal_b = TransmittalMatrix::from_issues(&rev_b_issues);
    assert_eq!(
        transmittal_b.revision_codes,
        vec!["A".to_owned(), "B".to_owned()]
    );

    let (pub_b_report_1, pub_b_files_1) = publish_sheet_set_with_model(
        &rev_b_sheets,
        &empty_brep,
        &[],
        Some(bus.graph()),
        &rev_b_issues,
        &formats,
    )?;
    let (pub_b_report_2, pub_b_files_2) = publish_sheet_set_with_model(
        &rev_b_sheets,
        &empty_brep,
        &[],
        Some(bus.graph()),
        &rev_b_issues,
        &formats,
    )?;
    // Deterministic re-publish parity.
    assert_eq!(pub_b_report_1, pub_b_report_2);
    assert_eq!(pub_b_files_1, pub_b_files_2);

    // Transmittal CSV contains both Rev A and Rev B columns with cloud counts.
    assert!(
        pub_b_report_1
            .transmittal_csv
            .contains("sheet_number,sheet_title,latest_revision,cloud_count,A,B")
    );
    assert!(
        pub_b_report_1
            .transmittal_csv
            .contains("A-101,LEVEL 01 FLOOR PLAN,B,1,X,X")
    );
    assert!(
        pub_b_report_1
            .transmittal_csv
            .contains("A-102,LEVEL 02 FLOOR PLAN,B,1,X,X")
    );

    // Rev B PDF/A-2b and DXF R2000 SHA-256 hashes differ deterministically from Rev A.
    let rev_b_hashes: Vec<String> = pub_b_report_1
        .items
        .iter()
        .map(|i| i.sha256_hex.clone())
        .collect();
    assert_eq!(rev_a_hashes.len(), rev_b_hashes.len());
    for (hash_a, hash_b) in rev_a_hashes.iter().zip(rev_b_hashes.iter()) {
        assert_ne!(hash_a, hash_b);
    }

    // Undo all 4 revision transactions and verify exact Rev A Merkle root_hash restoration.
    assert_ne!(bus.snapshot().root_hash, rev_a_root_hash);
    for _ in 0..revision_tx_count {
        let _ = bus.undo()?;
    }
    assert_eq!(bus.snapshot().root_hash, rev_a_root_hash);

    Ok(())
}

#[test]
fn slanted_and_arc_walls_with_modify_snap_roundtrip() -> TestResult {
    // 1. Slanted wall B-Rep: V - E + F = 2 and Cavalieri exact volume (6 * 3.2 * 0.3 = 5.76 m3).
    let slanted_spec = SlantedWallSpec {
        start_xy: [0.0, 0.0],
        end_xy: [6.0, 0.0],
        base_z_m: 0.0,
        height_m: 3.2,
        thickness_m: 0.30,
        tilt_rad: 0.18,
    };
    let slanted_brep = build_slanted_wall_brep(&slanted_spec)?;
    let (slanted_vol, s_v, s_e, s_f) = check_brep_euler_and_volume(&slanted_brep)?;
    assert_eq!((s_v, s_e, s_f), (8, 12, 6));
    assert!((slanted_vol - 5.76).abs() < 1e-6);

    // 2. Curved arc wall B-Rep: V - E + F = 2, positive area & volume matching analytical formula.
    let arc_spec = ArcWallSpec {
        center_xy: [0.0, 0.0],
        radius_m: 5.0,
        start_angle_rad: 0.0,
        end_angle_rad: FRAC_PI_2,
        base_z_m: 0.0,
        height_m: 3.2,
        thickness_m: 0.25,
        segments: 24,
    };
    let arc_brep = build_arc_wall_brep(&arc_spec)?;
    let (arc_brep_vol, _, _, _) = check_brep_euler_and_volume(&arc_brep)?;
    let (arc_area_m2, arc_vol_m3) = arc_wall_area_and_volume(&arc_spec)?;
    assert!(arc_area_m2 > 0.0);
    assert!(arc_vol_m3 > 0.0);
    assert!((arc_brep_vol - arc_vol_m3).abs() / arc_vol_m3 < 1e-3);

    // 3. Modify + Snap roundtrip: split_wall_at, trim_extend_wall_to_line, offset_wall, mirror_nodes
    //    with exact undo/redo Merkle root_hash parity at every step.
    let actor = || ActorId::new("architect-2");
    let mut bus = CommandBus::new();
    let pins = PinRegistry::new();

    let level_id = NodeId::new(1);
    let wall_id = NodeId::new(10);
    let _ = bus.apply_batch(
        actor(),
        1_000,
        vec![
            Command::UpsertNode {
                node: make_level_node(level_id, "L01", 0.0),
            },
            Command::UpsertNode {
                node: make_wall_node(
                    wall_id,
                    "W-MAIN",
                    level_id,
                    [0.0, 0.0],
                    [10.0, 0.0],
                    [0.0, 3.2, 0.25],
                ),
            },
        ],
    )?;
    let hash_0 = bus.snapshot().root_hash;

    // Step A: split_wall_at t = 0.4 -> [0..4] and [4..10]
    let (_, [seg_a, seg_b]) = split_wall_at(&mut bus, &pins, wall_id, 0.4, actor(), 2_000)?;
    let hash_1 = bus.snapshot().root_hash;
    assert!(bus.graph().get(wall_id).is_none());
    let (a_start, a_end) = wall_endpoints(bus.graph(), seg_a)?;
    let (b_start, b_end) = wall_endpoints(bus.graph(), seg_b)?;
    assert!((a_start[0] - 0.0).abs() < 1e-9 && (a_end[0] - 4.0).abs() < 1e-9);
    assert!((b_start[0] - 4.0).abs() < 1e-9 && (b_end[0] - 10.0).abs() < 1e-9);

    // Snap verifies the split junction at (4.0, 0.0, 0.0).
    let snap_split = SnapEngine::find_nearest(
        bus.graph(),
        &SnapQuery {
            cursor: [4.02, -0.01, 0.0],
            tolerance_m: 0.1,
            mask: SnapMask {
                endpoint: true,
                ..SnapMask::none()
            },
        },
    )
    .ok_or("failed to snap to split wall junction")?;
    assert_eq!(snap_split.kind, SnapKind::Endpoint);
    assert!((snap_split.point[0] - 4.0).abs() < 1e-9);
    assert!((snap_split.point[1] - 0.0).abs() < 1e-9);

    // Step B: trim_extend_wall_to_line extends seg_b end from x=10.0 to x=12.0.
    let _ = trim_extend_wall_to_line(
        &mut bus,
        &pins,
        seg_b,
        [12.0, -5.0],
        [12.0, 5.0],
        actor(),
        3_000,
    )?;
    let hash_2 = bus.snapshot().root_hash;
    let (_, b_ext_end) = wall_endpoints(bus.graph(), seg_b)?;
    assert!((b_ext_end[0] - 12.0).abs() < 1e-9);

    // Step C: offset_wall creates parallel copy of seg_a shifted +2.5m along +Y.
    let (_, offset_id) = offset_wall(&mut bus, &pins, seg_a, 2.5, actor(), 4_000)?;
    let hash_3 = bus.snapshot().root_hash;
    let (off_start, off_end) = wall_endpoints(bus.graph(), offset_id)?;
    assert!((off_start[1] - 2.5).abs() < 1e-9 && (off_end[1] - 2.5).abs() < 1e-9);

    // Step D: mirror_nodes mirrors offset_id across Y = 5.0 (keeping original) -> lands at Y = 7.5.
    let (_, mirrored_ids) = mirror_nodes(
        &mut bus,
        &pins,
        &[offset_id],
        [0.0, 5.0],
        [10.0, 5.0],
        true,
        actor(),
        5_000,
    )?;
    let hash_4 = bus.snapshot().root_hash;
    assert_eq!(mirrored_ids.len(), 1);
    let (mir_start, mir_end) = wall_endpoints(bus.graph(), mirrored_ids[0])?;
    assert!((mir_start[1] - 7.5).abs() < 1e-9 && (mir_end[1] - 7.5).abs() < 1e-9);

    // Measure exact distance between offset wall (Y=2.5) and mirrored wall (Y=7.5).
    let span = measure_between(
        [off_start[0], off_start[1], 0.0],
        [mir_start[0], mir_start[1], 0.0],
    )?;
    assert!((span.distance_m - 5.0).abs() < 1e-9);

    // Exact undo step-by-step back to hash_0.
    let _ = bus.undo()?;
    assert_eq!(bus.snapshot().root_hash, hash_3);
    let _ = bus.undo()?;
    assert_eq!(bus.snapshot().root_hash, hash_2);
    let _ = bus.undo()?;
    assert_eq!(bus.snapshot().root_hash, hash_1);
    let _ = bus.undo()?;
    assert_eq!(bus.snapshot().root_hash, hash_0);

    // Exact redo step-by-step back to hash_4.
    let _ = bus.redo()?;
    assert_eq!(bus.snapshot().root_hash, hash_1);
    let _ = bus.redo()?;
    assert_eq!(bus.snapshot().root_hash, hash_2);
    let _ = bus.redo()?;
    assert_eq!(bus.snapshot().root_hash, hash_3);
    let _ = bus.redo()?;
    assert_eq!(bus.snapshot().root_hash, hash_4);

    Ok(())
}
