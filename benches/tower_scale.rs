//! 20-storey tower scale FluxBench suite for `aecr`.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::process::ExitCode;

use aecr::arch::{LayerFunction, WallAssembly, WallLayer, WallSpec};
use aecr::cost::{
    BoqCompiler, ElementInput, ElementKind, FittingTakeoff, RateBook, RegionCode, WallTakeoff,
    WorkSection, from_pig_box_node,
};
use aecr::draw::{
    DrawingScale, DrawingSheet, HatchPattern, PaperOrientation, PaperSize, RevisionEntry,
    ScheduleColumn, ScheduleSpec, SheetFormat, SheetIssueRecord, SheetViewport, TitleBlockSpec,
    compile_schedule, publish_sheet_set,
};
use aecr::pig::{
    ActorId, Command, CommandBus, ContentHash, DatumAnchor, ElementGuid, FamilyCatalog,
    FamilyParamValue, NodeId, NodeKind, NodePayload, PigNode, PlaceInstanceSpec,
};
use cadr::hlr::{HlrConfig, SectionPlane, SectionVolume, ViewProjection};
use fluxbench::flux;
use fluxbench::prelude::*;

type BenchResult<T> = Result<T, Box<dyn std::error::Error>>;

const STOREY_COUNT: usize = 20;
const FLOOR_TO_FLOOR_M: f64 = 3.6;
const ELEMENTS_PER_STOREY: usize = 35;
const EXPECTED_BUILDING_ELEMENTS: usize = STOREY_COUNT * ELEMENTS_PER_STOREY;

const COLS_PER_STOREY: usize = 9;
const BEAMS_PER_STOREY: usize = 6;
const WALLS_PER_STOREY: usize = 8;
const DOORS_PER_STOREY: usize = 4;
const WINDOWS_PER_STOREY: usize = 8;

struct TowerState {
    bus: CommandBus,
    catalog: FamilyCatalog,
    level_ids: Vec<NodeId>,
    next_ts: u64,
}

fn make_level_node(id: NodeId, name: &str, elevation_m: f64) -> PigNode {
    PigNode {
        id,
        guid: ElementGuid::from_seed(format!("tower-level:{name}:{}", id.get()).as_bytes()),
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
    let length_m = (end[0] - start[0]).hypot(end[1] - start[1]);
    PigNode {
        id,
        guid: ElementGuid::from_seed(format!("tower-wall:{name}:{}", id.get()).as_bytes()),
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
            "length_m": length_m,
            "base_elevation_m": base_elevation_m,
            "height_m": height_m,
            "thickness_m": thickness_m,
        })),
        content_hash: ContentHash::ZERO,
    }
}

fn build_20_storey_tower() -> BenchResult<TowerState> {
    let actor = || ActorId::new("tower-bench");
    let mut ts = 1_000_u64;
    let mut next_ts = || {
        ts += 100;
        ts
    };

    let mut bus = CommandBus::new();
    let mut catalog = FamilyCatalog::with_starter_library();

    let mut level_ids = Vec::with_capacity(STOREY_COUNT);
    let mut level_cmds = Vec::with_capacity(STOREY_COUNT);
    for storey in 0..STOREY_COUNT {
        let level_id = NodeId::new((storey + 1) as u64);
        let elev = (storey as f64) * FLOOR_TO_FLOOR_M;
        level_ids.push(level_id);
        level_cmds.push(Command::UpsertNode {
            node: make_level_node(level_id, &format!("L{:02}", storey + 1), elev),
        });
    }
    let _ = bus.apply_batch(actor(), next_ts(), level_cmds)?;
    let l01_id = level_ids[0];

    type WallSeed = (u64, &'static str, [f64; 2], [f64; 2], f64);
    let wall_specs: [WallSeed; WALLS_PER_STOREY] = [
        (100, "W-EXT-S", [0.0, 0.0], [24.0, 0.0], 0.25),
        (101, "W-EXT-E", [24.0, 0.0], [24.0, 18.0], 0.25),
        (102, "W-EXT-N", [24.0, 18.0], [0.0, 18.0], 0.25),
        (103, "W-EXT-W", [0.0, 18.0], [0.0, 0.0], 0.25),
        (104, "W-CORE-S", [9.0, 6.0], [15.0, 6.0], 0.30),
        (105, "W-CORE-E", [15.0, 6.0], [15.0, 12.0], 0.30),
        (106, "W-CORE-N", [15.0, 12.0], [9.0, 12.0], 0.30),
        (107, "W-CORE-W", [9.0, 12.0], [9.0, 6.0], 0.30),
    ];
    let mut l01_plate = Vec::with_capacity(ELEMENTS_PER_STOREY);
    let mut wall_cmds = Vec::with_capacity(WALLS_PER_STOREY);
    for (raw_id, name, start, end, thickness) in wall_specs {
        let wid = NodeId::new(raw_id);
        l01_plate.push(wid);
        wall_cmds.push(Command::UpsertNode {
            node: make_wall_node(
                wid,
                name,
                l01_id,
                start,
                end,
                [0.0, FLOOR_TO_FLOOR_M, thickness],
            ),
        });
    }
    let _ = bus.apply_batch(actor(), next_ts(), wall_cmds)?;

    let w_ext_s = NodeId::new(100);
    let w_ext_e = NodeId::new(101);
    let w_ext_n = NodeId::new(102);
    let w_ext_w = NodeId::new(103);
    let w_core_s = NodeId::new(104);
    let w_core_e = NodeId::new(105);
    let w_core_n = NodeId::new(106);
    let w_core_w = NodeId::new(107);

    let col_positions: [[f64; 2]; COLS_PER_STOREY] = [
        [0.0, 0.0],
        [12.0, 0.0],
        [24.0, 0.0],
        [0.0, 9.0],
        [12.0, 9.0],
        [24.0, 9.0],
        [0.0, 18.0],
        [12.0, 18.0],
        [24.0, 18.0],
    ];
    for (idx, [x, y]) in col_positions.iter().enumerate() {
        let (_, inst) = catalog.place_instance(
            &mut bus,
            PlaceInstanceSpec {
                node_id: Some(NodeId::new(200 + idx as u64)),
                name: Some(format!("COL-{:02}", idx + 1)),
                family_id: "col-rc-rect".to_owned(),
                type_id: "600x600".to_owned(),
                host_node_id: None,
                level_id: Some(l01_id),
                origin: [*x, *y, 0.0],
                rotation_rad: 0.0,
                flipped: false,
                phase: None,
                instance_overrides: BTreeMap::from([(
                    "mark".to_owned(),
                    FamilyParamValue::Text(format!("C{:02}", idx + 1)),
                )]),
                adaptive_points: Vec::new(),
            },
            actor(),
            next_ts(),
        )?;
        l01_plate.push(inst.node_id);
    }

    let beam_origins: [[f64; 3]; BEAMS_PER_STOREY] = [
        [0.0, 0.0, 2.85],
        [12.0, 0.0, 2.85],
        [0.0, 9.0, 2.85],
        [12.0, 9.0, 2.85],
        [0.0, 18.0, 2.85],
        [12.0, 18.0, 2.85],
    ];
    for (idx, origin) in beam_origins.iter().enumerate() {
        let (_, inst) = catalog.place_instance(
            &mut bus,
            PlaceInstanceSpec {
                node_id: Some(NodeId::new(300 + idx as u64)),
                name: Some(format!("BM-{:02}", idx + 1)),
                family_id: "beam-rc-rect".to_owned(),
                type_id: "400x750".to_owned(),
                host_node_id: None,
                level_id: Some(l01_id),
                origin: *origin,
                rotation_rad: 0.0,
                flipped: false,
                phase: None,
                instance_overrides: BTreeMap::from([
                    ("span_m".to_owned(), FamilyParamValue::LengthM(12.0)),
                    (
                        "mark".to_owned(),
                        FamilyParamValue::Text(format!("B{:02}", idx + 1)),
                    ),
                ]),
                adaptive_points: Vec::new(),
            },
            actor(),
            next_ts(),
        )?;
        l01_plate.push(inst.node_id);
    }

    let door_defs: [(NodeId, [f64; 3]); DOORS_PER_STOREY] = [
        (w_core_s, [12.0, 6.0, 0.0]),
        (w_core_e, [15.0, 9.0, 0.0]),
        (w_core_n, [12.0, 12.0, 0.0]),
        (w_core_w, [9.0, 9.0, 0.0]),
    ];
    for (idx, (host, origin)) in door_defs.iter().enumerate() {
        let (_, inst) = catalog.place_instance(
            &mut bus,
            PlaceInstanceSpec {
                node_id: Some(NodeId::new(400 + idx as u64)),
                name: Some(format!("DR-{:02}", idx + 1)),
                family_id: "door-single-flush".to_owned(),
                type_id: "900x2100".to_owned(),
                host_node_id: Some(*host),
                level_id: Some(l01_id),
                origin: *origin,
                rotation_rad: 0.0,
                flipped: false,
                phase: None,
                instance_overrides: BTreeMap::from([(
                    "mark".to_owned(),
                    FamilyParamValue::Text(format!("D{:02}", idx + 1)),
                )]),
                adaptive_points: Vec::new(),
            },
            actor(),
            next_ts(),
        )?;
        l01_plate.push(inst.node_id);
    }

    let window_defs: [(NodeId, [f64; 3]); WINDOWS_PER_STOREY] = [
        (w_ext_s, [6.0, 0.0, 0.9]),
        (w_ext_s, [18.0, 0.0, 0.9]),
        (w_ext_e, [24.0, 4.5, 0.9]),
        (w_ext_e, [24.0, 13.5, 0.9]),
        (w_ext_n, [18.0, 18.0, 0.9]),
        (w_ext_n, [6.0, 18.0, 0.9]),
        (w_ext_w, [0.0, 13.5, 0.9]),
        (w_ext_w, [0.0, 4.5, 0.9]),
    ];
    for (idx, (host, origin)) in window_defs.iter().enumerate() {
        let (_, inst) = catalog.place_instance(
            &mut bus,
            PlaceInstanceSpec {
                node_id: Some(NodeId::new(500 + idx as u64)),
                name: Some(format!("WIN-{:02}", idx + 1)),
                family_id: "window-casement".to_owned(),
                type_id: "1800x1500".to_owned(),
                host_node_id: Some(*host),
                level_id: Some(l01_id),
                origin: *origin,
                rotation_rad: 0.0,
                flipped: false,
                phase: None,
                instance_overrides: BTreeMap::from([(
                    "mark".to_owned(),
                    FamilyParamValue::Text(format!("W{:02}", idx + 1)),
                )]),
                adaptive_points: Vec::new(),
            },
            actor(),
            next_ts(),
        )?;
        l01_plate.push(inst.node_id);
    }

    for (storey, target_level_id) in level_ids.iter().copied().enumerate().skip(1) {
        let target_z = (storey as f64) * FLOOR_TO_FLOOR_M;
        let _ = catalog.copy_nodes_to_level(
            &mut bus,
            &l01_plate,
            0.0,
            target_level_id,
            target_z,
            actor(),
            next_ts(),
        )?;
    }

    Ok(TowerState {
        bus,
        catalog,
        level_ids,
        next_ts: ts,
    })
}

fn collect_takeoff_elements(tower: &TowerState) -> BenchResult<Vec<ElementInput>> {
    let mut takeoff_elements = Vec::with_capacity(EXPECTED_BUILDING_ELEMENTS);
    for (&node_id, node) in tower.bus.graph().nodes() {
        if let Some(inst) = tower.catalog.instance(node_id) {
            match inst.family_id.as_str() {
                "col-rc-rect" => {
                    takeoff_elements.push(from_pig_box_node(
                        node,
                        "ISO-CONC-C30",
                        WorkSection::ConcreteWork,
                    )?);
                }
                "beam-rc-rect" => {
                    takeoff_elements.push(from_pig_box_node(
                        node,
                        "ISO-CONC-C25",
                        WorkSection::ConcreteWork,
                    )?);
                }
                "door-single-flush" => {
                    takeoff_elements.push(ElementInput {
                        element_id: format!("{}-{}", node.name, node_id.get()),
                        node_id: Some(node_id),
                        global_id: Some(node.guid.clone()),
                        rate_code: "ISO-DOOR-TIMBER".to_owned(),
                        description: String::new(),
                        kind: ElementKind::Fitting(FittingTakeoff {
                            work_section: WorkSection::CarpentryAndJoinery,
                            count: 1,
                        }),
                    });
                }
                "window-casement" => {
                    takeoff_elements.push(ElementInput {
                        element_id: format!("{}-{}", node.name, node_id.get()),
                        node_id: Some(node_id),
                        global_id: Some(node.guid.clone()),
                        rate_code: "ISO-WIN-ALUM".to_owned(),
                        description: String::new(),
                        kind: ElementKind::Fitting(FittingTakeoff {
                            work_section: WorkSection::Glazing,
                            count: 1,
                        }),
                    });
                }
                _ => {}
            }
        } else if let NodePayload::CustomJson(serde_json::Value::Object(map)) = &node.payload
            && map.get("category").and_then(serde_json::Value::as_str) == Some("wall")
        {
            let length_m = map
                .get("length_m")
                .and_then(serde_json::Value::as_f64)
                .ok_or("wall missing length_m")?;
            let height_m = map
                .get("height_m")
                .and_then(serde_json::Value::as_f64)
                .ok_or("wall missing height_m")?;
            let thickness_m = map
                .get("thickness_m")
                .and_then(serde_json::Value::as_f64)
                .ok_or("wall missing thickness_m")?;
            takeoff_elements.push(ElementInput {
                element_id: format!("{}-{}", node.name, node_id.get()),
                node_id: Some(node_id),
                global_id: Some(node.guid.clone()),
                rate_code: "ISO-BRK-115".to_owned(),
                description: String::new(),
                kind: ElementKind::Wall(WallTakeoff {
                    work_section: WorkSection::BrickworkAndBlockwork,
                    length_m,
                    height_m,
                    thickness_m,
                    openings: Vec::new(),
                }),
            });
        }
    }
    Ok(takeoff_elements)
}

fn door_schedule_spec() -> ScheduleSpec {
    ScheduleSpec {
        title: "TOWER DOOR SCHEDULE (L01-L20)".to_owned(),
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

fn window_schedule_spec() -> ScheduleSpec {
    ScheduleSpec {
        title: "TOWER WINDOW SCHEDULE (L01-L20)".to_owned(),
        node_kind_filter: Some(NodeKind::Opening),
        category_filter: Some("window".to_owned()),
        columns: vec![
            ScheduleColumn {
                header: "Name".to_owned(),
                field_key: "name".to_owned(),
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
                header: "Glazed Area (m2)".to_owned(),
                field_key: "area_m2".to_owned(),
                formula: Some("width_m * height_m".to_owned()),
                format_decimals: 3,
                show_total: true,
            },
        ],
        sort_by: Some("id".to_owned()),
        sort_descending: false,
    }
}

fn solid_schedule_spec() -> ScheduleSpec {
    ScheduleSpec {
        title: "TOWER SOLID FEATURES (L01-L20)".to_owned(),
        node_kind_filter: Some(NodeKind::SolidFeature),
        category_filter: None,
        columns: vec![ScheduleColumn {
            header: "Name".to_owned(),
            field_key: "name".to_owned(),
            formula: None,
            format_decimals: 0,
            show_total: false,
        }],
        sort_by: Some("id".to_owned()),
        sort_descending: false,
    }
}

fn build_tower_floor_sheet(
    storey_idx: usize,
    level_id: NodeId,
    base_z: f64,
) -> BenchResult<(DrawingSheet, SheetIssueRecord)> {
    let sheet_no = format!("A-{:03}", 101 + storey_idx);
    let level_label = format!("L{:02}", storey_idx + 1);
    let title = format!("LEVEL {:02} FLOOR PLAN ({:.1}m)", storey_idx + 1, base_z);

    let mut sheet = DrawingSheet::new(
        PaperSize::IsoA3,
        PaperOrientation::Landscape,
        DrawingScale::scale_1_100(),
        TitleBlockSpec {
            project_title: "20-STOREY COMMERCIAL TOWER".to_owned(),
            drawing_title: title.clone(),
            drawing_no: sheet_no.clone(),
            revision: "A".to_owned(),
            authority: "METROPOLITAN BUILDING AUTHORITY".to_owned(),
            designer_name: "A. ARCHITECT".to_owned(),
            designer_reg_no: "AR-2026".to_owned(),
            date_iso: "2026-12-06".to_owned(),
            client_name: "METRO TOWER DEV".to_owned(),
            sheet_index: format!("{} OF {STOREY_COUNT}", storey_idx + 1),
        },
    );

    let ext_assembly = WallAssembly {
        name: "Exterior RC 250mm".to_owned(),
        layers: vec![WallLayer::new(
            "RC Exterior",
            LayerFunction::Core,
            0.25,
            "ConcreteC40",
        )],
    };
    let core_assembly = WallAssembly {
        name: "Core RC 300mm".to_owned(),
        layers: vec![WallLayer::new(
            "RC Core",
            LayerFunction::Core,
            0.30,
            "ConcreteC40",
        )],
    };

    let wall_defs: [(&str, [f64; 2], [f64; 2], bool); 8] = [
        ("W-EXT-S", [0.0, 0.0], [24.0, 0.0], true),
        ("W-EXT-E", [24.0, 0.0], [24.0, 18.0], true),
        ("W-EXT-N", [24.0, 18.0], [0.0, 18.0], true),
        ("W-EXT-W", [0.0, 18.0], [0.0, 0.0], true),
        ("W-CORE-S", [9.0, 6.0], [15.0, 6.0], false),
        ("W-CORE-E", [15.0, 6.0], [15.0, 12.0], false),
        ("W-CORE-N", [15.0, 12.0], [9.0, 12.0], false),
        ("W-CORE-W", [9.0, 12.0], [9.0, 6.0], false),
    ];

    let walls: Vec<WallSpec> = wall_defs
        .iter()
        .map(|(wid, start, end, is_ext)| WallSpec {
            id: format!("{wid}-{level_label}"),
            guid: ElementGuid::from_seed(format!("{sheet_no}:{wid}").as_bytes()),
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
            height_m: FLOOR_TO_FLOOR_M,
            assembly: if *is_ext {
                ext_assembly.clone()
            } else {
                core_assembly.clone()
            },
            openings: Vec::new(),
            work_section: WorkSection::ConcreteWork,
            rate_code: "ISO-CONC-C30".to_owned(),
            phase: None,
        })
        .collect();

    sheet.add_viewport(
        SheetViewport {
            id: format!("vp-{sheet_no}"),
            title: title.clone(),
            view: ViewProjection::plan([12.0, 9.0, base_z], 40.0)?,
            section: Some(SectionVolume::half_space(SectionPlane::horizontal(
                base_z + 1.2,
            )?)),
            hlr_config: HlrConfig::default(),
            scale: DrawingScale::scale_1_100(),
            sheet_origin_mm: [60.0, 90.0],
            default_hatch: HatchPattern::Diagonal45 { spacing_mm: 3.0 },
            hatch_by_solid: BTreeMap::new(),
            layer_by_solid: BTreeMap::new(),
            walls: Vec::new(),
            scope_box: None,
            crop_annotation_mode: aecr::draw::CropAnnotationMode::default(),
        }
        .with_walls(walls),
    );

    let issue = SheetIssueRecord {
        sheet_number: sheet_no,
        sheet_title: title,
        revisions: vec![RevisionEntry {
            code: "A".to_owned(),
            date_iso: "2026-12-06".to_owned(),
            description: "Issued for construction".to_owned(),
            issued_to: "Main Contractor".to_owned(),
        }],
        clouds: Vec::new(),
    };

    Ok((sheet, issue))
}

#[flux::group(
    id = "tower_scale",
    description = "20-storey commercial tower scale benchmarks (720 nodes)"
)]
#[allow(dead_code)]
struct TowerScaleGroup;

#[flux::bench(group = "tower_scale", throughput_elements = 720)]
fn tower_build_20_storey(b: &mut Bencher) {
    b.iter(|| build_20_storey_tower().map(|state| state.bus.graph().nodes().len()));
}

#[flux::bench(group = "tower_scale", throughput_elements = 180)]
fn tower_propagate_180_columns(b: &mut Bencher) {
    b.iter_batched_ref(
        || build_20_storey_tower().ok(),
        |tower_opt| {
            let Some(tower) = tower_opt.as_mut() else {
                return 0_usize;
            };
            tower.next_ts += 100;
            tower
                .catalog
                .propagate_type_change(
                    &mut tower.bus,
                    "col-rc-rect",
                    "600x600",
                    "width_m",
                    FamilyParamValue::LengthM(0.65),
                    ActorId::new("tower-bench"),
                    tower.next_ts,
                )
                .map_or(0, |report| report.updated_nodes.len())
        },
        BatchSize::PerIteration,
    );
}

#[flux::bench(group = "tower_scale", throughput_elements = 700)]
fn tower_boq_and_schedules(b: &mut Bencher) {
    let Ok(tower) = build_20_storey_tower() else {
        return;
    };
    let Ok(rate_book) = RateBook::builtin_pack("iso/generic") else {
        return;
    };
    let compiler = BoqCompiler::new(rate_book, RegionCode::default_region());
    let door_spec = door_schedule_spec();
    let window_spec = window_schedule_spec();
    let solid_spec = solid_schedule_spec();

    b.iter(|| -> BenchResult<(i64, usize, usize, usize)> {
        let elements = collect_takeoff_elements(&tower)?;
        let boq = compiler.compile("20-Storey Commercial Tower", &elements)?;
        let doors = compile_schedule(tower.bus.graph(), &door_spec)?;
        let windows = compile_schedule(tower.bus.graph(), &window_spec)?;
        let solids = compile_schedule(tower.bus.graph(), &solid_spec)?;
        Ok((
            boq.total_minor,
            doors.rows.len(),
            windows.rows.len(),
            solids.rows.len(),
        ))
    });
}

#[flux::bench(group = "tower_scale", throughput_elements = 20)]
fn tower_publish_20_sheets_pdf_dxf(b: &mut Bencher) {
    let Ok(tower) = build_20_storey_tower() else {
        return;
    };
    let mut sheets = Vec::with_capacity(STOREY_COUNT);
    let mut issues = Vec::with_capacity(STOREY_COUNT);
    for (storey, &level_id) in tower.level_ids.iter().enumerate() {
        let base_z = (storey as f64) * FLOOR_TO_FLOOR_M;
        let Ok((sheet, issue)) = build_tower_floor_sheet(storey, level_id, base_z) else {
            return;
        };
        sheets.push(sheet);
        issues.push(issue);
    }
    let formats = [SheetFormat::PdfA2b, SheetFormat::DxfR2000];

    b.iter(|| {
        publish_sheet_set(&sheets, &issues, &formats)
            .map(|(report, artifacts)| (report.items.len(), artifacts.len()))
    });
}

fn main() -> ExitCode {
    if let Err(err) = fluxbench::run() {
        eprintln!("fluxbench error: {err:#}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
