//! P5 Multi-Storey Tower Scale & Persistence Benchmark integration test spanning
//! `aecr`, `aecr-pig` (with optional `store`), `aecr-cost`, `aecr-draw`, and `aecr-view`.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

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
use aecr::view::{Ray3, SceneBvh, SceneTriangle, SectionBox};
use cadr::hlr::{HlrConfig, SectionPlane, SectionVolume, ViewProjection};

#[cfg(feature = "store")]
use aecr::pig::{InFlightDraft, PigStore};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const STOREY_COUNT: usize = 20;
const FLOOR_TO_FLOOR_M: f64 = 3.6;
const ELEMENTS_PER_STOREY: usize = 35;
const EXPECTED_BUILDING_ELEMENTS: usize = STOREY_COUNT * ELEMENTS_PER_STOREY;
const EXPECTED_TOTAL_NODES: usize = EXPECTED_BUILDING_ELEMENTS + STOREY_COUNT;

const COLS_PER_STOREY: usize = 9;
const BEAMS_PER_STOREY: usize = 6;
const WALLS_PER_STOREY: usize = 8;
const DOORS_PER_STOREY: usize = 4;
const WINDOWS_PER_STOREY: usize = 8;

const EXPECTED_COLUMNS: usize = STOREY_COUNT * COLS_PER_STOREY;
const EXPECTED_BEAMS: usize = STOREY_COUNT * BEAMS_PER_STOREY;
const EXPECTED_WALLS: usize = STOREY_COUNT * WALLS_PER_STOREY;
const EXPECTED_DOORS: usize = STOREY_COUNT * DOORS_PER_STOREY;
const EXPECTED_WINDOWS: usize = STOREY_COUNT * WINDOWS_PER_STOREY;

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

fn build_tower_floor_sheet(
    storey_idx: usize,
    level_id: NodeId,
    base_z: f64,
) -> Result<(DrawingSheet, SheetIssueRecord), Box<dyn std::error::Error>> {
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

fn push_box_triangles(
    out: &mut Vec<SceneTriangle>,
    node_id: NodeId,
    origin: [f64; 3],
    size: [f64; 3],
) {
    let [x0, y0, z0] = origin;
    let [dx, dy, dz] = size;
    let x1 = x0 + dx;
    let y1 = y0 + dy;
    let z1 = z0 + dz;

    let c = [
        [x0, y0, z0],
        [x1, y0, z0],
        [x1, y1, z0],
        [x0, y1, z0],
        [x0, y0, z1],
        [x1, y0, z1],
        [x1, y1, z1],
        [x0, y1, z1],
    ];
    let tris: [[usize; 3]; 12] = [
        [0, 2, 1],
        [0, 3, 2],
        [4, 5, 6],
        [4, 6, 7],
        [0, 1, 5],
        [0, 5, 4],
        [2, 3, 7],
        [2, 7, 6],
        [1, 2, 6],
        [1, 6, 5],
        [3, 0, 4],
        [3, 4, 7],
    ];
    for [i0, i1, i2] in tris {
        let tri_idx = u32::try_from(out.len()).unwrap_or(u32::MAX);
        out.push(SceneTriangle::new(c[i0], c[i1], c[i2], node_id, tri_idx));
    }
}

#[cfg(feature = "store")]
struct TempFileGuard(std::path::PathBuf);

#[cfg(feature = "store")]
impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[test]
fn twenty_storey_tower_type_propagation_schedule_publish_and_store_roundtrip() -> TestResult {
    let actor = || ActorId::new("tower-lead-1");
    let mut ts = 1_000_u64;
    let mut next_ts = || {
        ts += 100;
        ts
    };

    // =========================================================================
    // 1. BUILD 20-STOREY TOWER (20 levels @ 3.6m, 0.0m..68.4m)
    // =========================================================================
    let build_start = Instant::now();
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

    // Place 4 exterior walls + 4 core walls on L01 (8 walls total).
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

    // Place 9 RC columns (col-rc-rect 600x600) on a 3x3 structural grid.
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
                instance_overrides: BTreeMap::from([(
                    "mark".to_owned(),
                    FamilyParamValue::Text(format!("C{:02}", idx + 1)),
                )]),
            },
            actor(),
            next_ts(),
        )?;
        l01_plate.push(inst.node_id);
    }

    // Place 6 RC beams (beam-rc-rect 400x750) spanning bays along X.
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
                instance_overrides: BTreeMap::from([
                    ("span_m".to_owned(), FamilyParamValue::LengthM(12.0)),
                    (
                        "mark".to_owned(),
                        FamilyParamValue::Text(format!("B{:02}", idx + 1)),
                    ),
                ]),
            },
            actor(),
            next_ts(),
        )?;
        l01_plate.push(inst.node_id);
    }

    // Place 4 hosted doors (door-single-flush 900x2100) on core walls.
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
                instance_overrides: BTreeMap::from([(
                    "mark".to_owned(),
                    FamilyParamValue::Text(format!("D{:02}", idx + 1)),
                )]),
            },
            actor(),
            next_ts(),
        )?;
        l01_plate.push(inst.node_id);
    }

    // Place 8 hosted windows (window-casement 1800x1500) on exterior walls.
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
                instance_overrides: BTreeMap::from([(
                    "mark".to_owned(),
                    FamilyParamValue::Text(format!("W{:02}", idx + 1)),
                )]),
            },
            actor(),
            next_ts(),
        )?;
        l01_plate.push(inst.node_id);
    }
    assert_eq!(l01_plate.len(), ELEMENTS_PER_STOREY);

    // Replicate L01 to L02..L20 using copy_nodes_to_level.
    let mut l20_first_col_id = None;
    for (storey, target_level_id) in level_ids.iter().copied().enumerate().skip(1) {
        let target_z = (storey as f64) * FLOOR_TO_FLOOR_M;
        let (_, replicated) = catalog.copy_nodes_to_level(
            &mut bus,
            &l01_plate,
            0.0,
            target_level_id,
            target_z,
            actor(),
            next_ts(),
        )?;
        assert_eq!(replicated.len(), ELEMENTS_PER_STOREY);
        if storey == STOREY_COUNT - 1 {
            // Index 8 is the first column in l01_plate (after 8 walls).
            l20_first_col_id = Some(replicated[WALLS_PER_STOREY]);
        }
    }
    let build_elapsed = build_start.elapsed();
    assert_eq!(bus.graph().nodes().len(), EXPECTED_TOTAL_NODES);

    // =========================================================================
    // 2. TYPE PROPAGATION ACROSS 20 STOREYS (< 500 ms, 1 atomic transaction)
    // =========================================================================
    let pre_prop_root_hash = bus.graph().root_hash();
    let pre_prop_revision = bus.graph().revision();

    let prop_start = Instant::now();
    let prop_report = catalog.propagate_type_change(
        &mut bus,
        "col-rc-rect",
        "600x600",
        "width_m",
        FamilyParamValue::LengthM(0.65),
        actor(),
        next_ts(),
    )?;
    let prop_elapsed = prop_start.elapsed();

    assert_eq!(prop_report.updated_nodes.len(), EXPECTED_COLUMNS);
    assert_eq!(bus.graph().revision().0, pre_prop_revision.0 + 1);
    assert_ne!(bus.graph().root_hash(), pre_prop_root_hash);
    assert!(
        prop_elapsed < Duration::from_millis(500),
        "20-storey column type propagation took {prop_elapsed:?}, expected < 500ms"
    );

    for &col_id in &prop_report.updated_nodes {
        let node = bus
            .graph()
            .get(col_id)
            .ok_or_else(|| format!("propagated column node {col_id} missing"))?;
        let NodePayload::BoxSolid { size, .. } = node.payload else {
            return Err(format!("column node {col_id} is not BoxSolid").into());
        };
        assert!((size[0] - 0.65).abs() < 1e-12);
        assert!((size[1] - 0.60).abs() < 1e-12);
        assert!((size[2] - 3.20).abs() < 1e-12);
    }

    // =========================================================================
    // 3. 5D BOQ + MULTI-STOREY FORMULA SCHEDULES + VIEWPORT BVH PICKING
    // =========================================================================
    let boq_start = Instant::now();
    let rate_book = RateBook::builtin_pack("iso/generic")?;
    let compiler = BoqCompiler::new(rate_book, RegionCode::default_region());
    let mut takeoff_elements = Vec::with_capacity(EXPECTED_BUILDING_ELEMENTS);
    let mut scene_tris = Vec::with_capacity((EXPECTED_COLUMNS + EXPECTED_BEAMS) * 12);

    for (&node_id, node) in bus.graph().nodes() {
        if let Some(inst) = catalog.instance(node_id) {
            match inst.family_id.as_str() {
                "col-rc-rect" => {
                    takeoff_elements.push(from_pig_box_node(
                        node,
                        "ISO-CONC-C30",
                        WorkSection::ConcreteWork,
                    )?);
                    if let NodePayload::BoxSolid { origin, size } = node.payload {
                        push_box_triangles(&mut scene_tris, node_id, origin, size);
                    }
                }
                "beam-rc-rect" => {
                    takeoff_elements.push(from_pig_box_node(
                        node,
                        "ISO-CONC-C25",
                        WorkSection::ConcreteWork,
                    )?);
                    if let NodePayload::BoxSolid { origin, size } = node.payload {
                        push_box_triangles(&mut scene_tris, node_id, origin, size);
                    }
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

    assert_eq!(takeoff_elements.len(), EXPECTED_BUILDING_ELEMENTS);
    let boq = compiler.compile("20-Storey Commercial Tower", &takeoff_elements)?;
    let boq_elapsed = boq_start.elapsed();
    assert!(boq.total_minor > 0);

    let find_boq_line = |code: &str| {
        boq.lines
            .iter()
            .find(|line| line.rate_code == code)
            .ok_or_else(|| format!("missing BOQ line for rate code '{code}'"))
    };
    let col_line = find_boq_line("ISO-CONC-C30")?;
    let beam_line = find_boq_line("ISO-CONC-C25")?;
    let wall_line = find_boq_line("ISO-BRK-115")?;
    let door_line = find_boq_line("ISO-DOOR-TIMBER")?;
    let win_line = find_boq_line("ISO-WIN-ALUM")?;

    assert_eq!(col_line.element_ids.len(), EXPECTED_COLUMNS);
    assert_eq!(beam_line.element_ids.len(), EXPECTED_BEAMS);
    assert_eq!(wall_line.element_ids.len(), EXPECTED_WALLS);
    assert_eq!(door_line.element_ids.len(), EXPECTED_DOORS);
    assert_eq!(win_line.element_ids.len(), EXPECTED_WINDOWS);
    let expected_col_vol = (EXPECTED_COLUMNS as f64) * 0.65 * 0.60 * 3.20;
    assert!((col_line.net_qty - expected_col_vol).abs() < 1e-6);

    // Multi-storey formula schedules across all 20 levels.
    let sched_start = Instant::now();
    let door_schedule = compile_schedule(
        bus.graph(),
        &ScheduleSpec {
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
        },
    )?;
    assert_eq!(door_schedule.rows.len(), EXPECTED_DOORS);
    let expected_door_area = (EXPECTED_DOORS as f64) * 0.90 * 2.10;
    let total_door_area = door_schedule
        .totals
        .get("area_m2")
        .copied()
        .ok_or("door schedule missing area_m2 total")?;
    assert!((total_door_area - expected_door_area).abs() < 1e-6);

    let window_schedule = compile_schedule(
        bus.graph(),
        &ScheduleSpec {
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
        },
    )?;
    assert_eq!(window_schedule.rows.len(), EXPECTED_WINDOWS);
    let expected_win_area = (EXPECTED_WINDOWS as f64) * 1.80 * 1.50;
    let total_win_area = window_schedule
        .totals
        .get("area_m2")
        .copied()
        .ok_or("window schedule missing area_m2 total")?;
    assert!((total_win_area - expected_win_area).abs() < 1e-6);

    let solid_schedule = compile_schedule(
        bus.graph(),
        &ScheduleSpec {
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
        },
    )?;
    let scheduled_col_count = solid_schedule
        .rows
        .iter()
        .filter(|row| {
            row.node_id.is_some_and(|nid| {
                catalog
                    .instance(nid)
                    .is_some_and(|inst| inst.family_id == "col-rc-rect")
            })
        })
        .count();
    assert_eq!(scheduled_col_count, EXPECTED_COLUMNS);
    let sched_elapsed = sched_start.elapsed();

    // Viewport BVH picking across all 20 storeys with a SectionBox isolating L20.
    let bvh = SceneBvh::build(scene_tris);
    assert_eq!(
        bvh.triangle_count(),
        (EXPECTED_COLUMNS + EXPECTED_BEAMS) * 12
    );
    let l20_z = ((STOREY_COUNT - 1) as f64) * FLOOR_TO_FLOOR_M;
    let section_l20 = SectionBox::new(
        [-1.0, -1.0, l20_z - 0.1],
        [25.0, 19.0, l20_z + FLOOR_TO_FLOOR_M + 0.1],
        [true; 6],
    )?;
    let ray = Ray3::new([-2.0, 0.3, l20_z + 1.5], [1.0, 0.0, 0.0])?;
    let hit = bvh
        .pick(&ray, Some(&section_l20))
        .ok_or("expected BVH ray pick to hit L20 column")?;
    assert_eq!(Some(hit.node_id), l20_first_col_id);

    // =========================================================================
    // 4. 20-SHEET BATCH PUBLISH (A-101..A-120, PDF/A-2b + DXF R2000 + CSV)
    // =========================================================================
    let pub_start = Instant::now();
    let mut sheets = Vec::with_capacity(STOREY_COUNT);
    let mut issues = Vec::with_capacity(STOREY_COUNT);
    for (storey, &level_id) in level_ids.iter().enumerate() {
        let base_z = (storey as f64) * FLOOR_TO_FLOOR_M;
        let (sheet, issue) = build_tower_floor_sheet(storey, level_id, base_z)?;
        sheets.push(sheet);
        issues.push(issue);
    }

    let formats = [SheetFormat::PdfA2b, SheetFormat::DxfR2000];
    let (pub_report, artifacts) = publish_sheet_set(&sheets, &issues, &formats)?;
    let pub_elapsed = pub_start.elapsed();

    assert_eq!(pub_report.items.len(), STOREY_COUNT * 2);
    assert_eq!(artifacts.len(), STOREY_COUNT * 2);

    let mut pdf_count = 0_usize;
    let mut dxf_count = 0_usize;
    for (filename, bytes) in &artifacts {
        assert!(!bytes.is_empty(), "empty artifact {filename}");
        if filename.ends_with(".pdf") {
            assert!(
                bytes.starts_with(b"%PDF-1.7"),
                "PDF artifact {filename} missing %PDF-1.7 header"
            );
            assert!(
                bytes.windows(5).any(|w| w == b"%%EOF"),
                "PDF artifact {filename} missing %%EOF trailer"
            );
            pdf_count += 1;
        } else if filename.ends_with(".dxf") {
            let text = std::str::from_utf8(bytes)?;
            assert!(
                text.contains("SECTION") && text.contains("EOF"),
                "DXF artifact {filename} missing SECTION/EOF markers"
            );
            dxf_count += 1;
        } else {
            return Err(format!("unexpected artifact extension: {filename}").into());
        }
    }
    assert_eq!(pdf_count, STOREY_COUNT);
    assert_eq!(dxf_count, STOREY_COUNT);

    let csv_lines: Vec<&str> = pub_report.transmittal_csv.lines().collect();
    // 3 header/metadata lines (columns, DATE, ISSUED_TO) + 20 sheet rows.
    assert_eq!(csv_lines.len(), STOREY_COUNT + 3);
    let data_rows = &csv_lines[3..];
    assert_eq!(data_rows.len(), STOREY_COUNT);
    assert!(data_rows[0].starts_with("A-101,"));
    assert!(data_rows[STOREY_COUNT - 1].starts_with("A-120,"));

    // =========================================================================
    // 5. ACID STORE + CRASH RECOVERY ROUND-TRIP (feature = "store")
    // =========================================================================
    #[cfg(feature = "store")]
    let store_elapsed = {
        let store_start = Instant::now();
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let db_path = std::env::temp_dir().join(format!(
            "aecr_tower_scale_{}_{unique}.aecr",
            std::process::id()
        ));
        let _guard = TempFileGuard(db_path.clone());

        let original_hash = bus.graph().root_hash();
        let original_rev = bus.graph().revision();
        let draft_payload =
            r#"{"pending_op":"re_check_column_rebar","storey_count":20}"#.to_owned();

        {
            let store = PigStore::open(&db_path)?;
            store.save_full(&bus)?;
            store.write_in_flight_draft(&InFlightDraft {
                base_revision: original_rev.0,
                base_root_hash: original_hash.0,
                saved_at_ms: 1_765_000_000_000,
                payload_json: draft_payload.clone(),
            })?;
        }

        let reopened = PigStore::open(&db_path)?;
        let recovered = reopened.recover_on_startup()?;
        assert_eq!(recovered.bus.graph().root_hash(), original_hash);
        assert_eq!(recovered.head_root_hash, original_hash);
        assert_eq!(recovered.head_revision, original_rev);
        assert_eq!(recovered.bus.graph().nodes().len(), EXPECTED_TOTAL_NODES);
        assert!(recovered.draft_matches_head);
        let recovered_draft = recovered
            .in_flight_draft
            .ok_or("expected recovered InFlightDraft")?;
        assert_eq!(recovered_draft.payload_json, draft_payload);

        store_start.elapsed()
    };

    // =========================================================================
    // 6. EXACT UNDO PARITY (pre-propagation Merkle root_hash restoration)
    // =========================================================================
    let undo_start = Instant::now();
    let _ = bus.undo()?;
    let undo_elapsed = undo_start.elapsed();
    assert_eq!(bus.graph().root_hash(), pre_prop_root_hash);
    for &col_id in &prop_report.updated_nodes {
        let node = bus
            .graph()
            .get(col_id)
            .ok_or_else(|| format!("column node {col_id} missing after undo"))?;
        let NodePayload::BoxSolid { size, .. } = node.payload else {
            return Err(format!("column node {col_id} is not BoxSolid after undo").into());
        };
        assert!((size[0] - 0.60).abs() < 1e-12);
    }

    #[cfg(feature = "store")]
    eprintln!(
        "tower_scale_benchmark timings: build={build_elapsed:?}, propagate_180_cols={prop_elapsed:?}, boq={boq_elapsed:?}, schedules={sched_elapsed:?}, publish_20_sheets={pub_elapsed:?}, store_roundtrip={store_elapsed:?}, undo={undo_elapsed:?}"
    );
    #[cfg(not(feature = "store"))]
    eprintln!(
        "tower_scale_benchmark timings: build={build_elapsed:?}, propagate_180_cols={prop_elapsed:?}, boq={boq_elapsed:?}, schedules={sched_elapsed:?}, publish_20_sheets={pub_elapsed:?}, undo={undo_elapsed:?}"
    );

    Ok(())
}
