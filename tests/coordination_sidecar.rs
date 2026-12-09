#![forbid(unsafe_code)]
//! End-to-end integration tests for multi-discipline linked models, 3D clash detection with
//! persistent decisions, ambiguous-ID reload fallback, and pure-Rust BCF 3.0 `.bcfzip` I/O.

use std::collections::BTreeMap;
use std::f64::consts::FRAC_PI_2;

use aecr::arch::{
    LayerFunction, RoofProfile, RoofSpec, SlabSpec, StairFlight, StairLanding, StairSpec,
    WallAssembly, WallLayer, WallSpec,
};
use aecr::coordination::{
    ClashKind, ClashRule, ClashSession, ClashStatus, CoordinationError, DisciplineTag, LinkedModel,
    ReloadMatchConfig, export_clashes_to_bcf3_zip, import_bcf3_zip, reload_link_with_matching,
};
use aecr::cost::WorkSection;
use aecr::ifc::{IfcExportConfig, IfcImportConfig, export_pig_to_ifc};
use aecr::pig::physics::schema::{PigPhysicsSpec, StructuralMaterialSpec, StructuralSectionSpec};
use aecr::pig::{
    ContentHash, DatumAnchor, ElementGuid, NodeId, NodeKind, NodePayload, PigGraph, PigNode,
    SharedCoordinates,
};

fn test_err(msg: impl Into<String>) -> CoordinationError {
    CoordinationError::InvalidModel(msg.into())
}

fn make_level_node(id: NodeId, seed: &[u8], elev_m: f64, name: &str) -> PigNode {
    PigNode {
        id,
        guid: ElementGuid::from_seed(seed),
        name: name.to_owned(),
        kind: NodeKind::Datum,
        inputs: Vec::new(),
        anchors: Vec::new(),
        payload: NodePayload::Level {
            elevation_m: elev_m,
            name: name.to_owned(),
        },
        content_hash: ContentHash::ZERO,
    }
}

fn make_structural_node_payload(coords: [f64; 3]) -> Result<NodePayload, CoordinationError> {
    let spec: PigPhysicsSpec = serde_json::from_value(serde_json::json!({
        "pig_domain": "structural_node",
        "coords_m": coords,
    }))
    .map_err(|err| test_err(format!("structural_node json: {err}")))?;
    Ok(spec.to_payload()?)
}

fn build_arch_ifc(wall_guid: &ElementGuid) -> Result<Vec<u8>, CoordinationError> {
    let mut g = PigGraph::new();
    g.insert_node(make_level_node(
        NodeId(1),
        b"coord-arch-l01",
        0.0,
        "Level 01",
    ))?;

    let wall = WallSpec {
        id: "WALL-CORRIDOR".to_owned(),
        guid: wall_guid.clone(),
        start: [0.0, 2.0],
        end: [8.0, 2.0],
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
            name: "200mm Partition".to_owned(),
            layers: vec![WallLayer::new(
                "Concrete Core",
                LayerFunction::Core,
                0.20,
                "Concrete",
            )],
        },
        openings: Vec::new(),
        work_section: WorkSection::BrickworkAndBlockwork,
        rate_code: "ISO-CONC-200".to_owned(),
        phase: None,
    };
    let wall_node = wall
        .to_pig_node(NodeId(2), vec![NodeId(1)])
        .map_err(|err| test_err(format!("wall node: {err}")))?;
    g.insert_node(wall_node)?;

    let cfg = IfcExportConfig {
        project_name: "Coord-Arch".to_owned(),
        ..IfcExportConfig::default()
    };
    let ifc = export_pig_to_ifc(&g.snapshot(), &cfg)?;
    Ok(ifc.into_bytes())
}

fn build_struct_ifc(beam_guid: &ElementGuid, beam_z_m: f64) -> Result<Vec<u8>, CoordinationError> {
    let mut g = PigGraph::new();
    g.insert_node(make_level_node(
        NodeId(1),
        b"coord-struct-l01",
        0.0,
        "Level 01",
    ))?;
    g.insert_node(PigNode {
        id: NodeId(2),
        guid: ElementGuid::from_seed(b"coord-struct-sn0"),
        name: "SN-0".to_owned(),
        kind: NodeKind::SolidFeature,
        inputs: Vec::new(),
        anchors: Vec::new(),
        payload: make_structural_node_payload([0.0, 5.0, beam_z_m])?,
        content_hash: ContentHash::ZERO,
    })?;
    g.insert_node(PigNode {
        id: NodeId(3),
        guid: ElementGuid::from_seed(b"coord-struct-sn1"),
        name: "SN-1".to_owned(),
        kind: NodeKind::SolidFeature,
        inputs: Vec::new(),
        anchors: Vec::new(),
        payload: make_structural_node_payload([8.0, 5.0, beam_z_m])?,
        content_hash: ContentHash::ZERO,
    })?;

    let beam_spec = PigPhysicsSpec::StructuralBeam {
        start_node: NodeId(2),
        end_node: NodeId(3),
        material: StructuralMaterialSpec::ConcreteC30,
        section: StructuralSectionSpec::Rectangular {
            width_m: 0.30,
            depth_m: 0.40,
        },
        member_design: None,
        ref_vector: Some([0.0, 1.0, 0.0]),
        timoshenko: false,
    };
    g.insert_node(PigNode {
        id: NodeId(4),
        guid: beam_guid.clone(),
        name: "BEAM-B1".to_owned(),
        kind: NodeKind::SolidFeature,
        inputs: vec![NodeId(1), NodeId(2), NodeId(3)],
        anchors: vec![DatumAnchor::LevelDatum {
            level_id: NodeId(1),
            elevation_offset_m: beam_z_m,
        }],
        payload: beam_spec.to_payload()?,
        content_hash: ContentHash::ZERO,
    })?;

    let cfg = IfcExportConfig {
        project_name: "Coord-Struct".to_owned(),
        ..IfcExportConfig::default()
    };
    let ifc = export_pig_to_ifc(&g.snapshot(), &cfg)?;
    Ok(ifc.into_bytes())
}

fn build_mep_ifc(
    duct_guid: &ElementGuid,
    pipe_guid: &ElementGuid,
) -> Result<Vec<u8>, CoordinationError> {
    let mut g = PigGraph::new();
    g.insert_node(make_level_node(
        NodeId(1),
        b"coord-mep-l01",
        0.0,
        "Level 01",
    ))?;

    // Main HVAC supply duct crossing BEAM-B1 (y in [4.0, 6.0], z in [2.45, 2.75]).
    g.insert_node(PigNode {
        id: NodeId(2),
        guid: duct_guid.clone(),
        name: "DUCT-MAIN".to_owned(),
        kind: NodeKind::SolidFeature,
        inputs: vec![NodeId(1)],
        anchors: vec![DatumAnchor::LevelDatum {
            level_id: NodeId(1),
            elevation_offset_m: 2.45,
        }],
        payload: NodePayload::BoxSolid {
            origin: [3.5, 4.0, 2.45],
            size: [0.6, 2.0, 0.30],
        },
        content_hash: ContentHash::ZERO,
    })?;

    // Domestic water pipe parallel to WALL-CORRIDOR (wall Y in [1.90, 2.10], pipe Y in [2.15, 2.25] -> 0.05 m gap).
    g.insert_node(PigNode {
        id: NodeId(3),
        guid: pipe_guid.clone(),
        name: "PIPE-CW".to_owned(),
        kind: NodeKind::SolidFeature,
        inputs: vec![NodeId(1)],
        anchors: vec![DatumAnchor::LevelDatum {
            level_id: NodeId(1),
            elevation_offset_m: 1.50,
        }],
        payload: NodePayload::CylinderSolid {
            origin: [1.0, 2.20, 1.50],
            axis: [1.0, 0.0, 0.0],
            radius: 0.05,
            height: 6.0,
        },
        content_hash: ContentHash::ZERO,
    })?;

    let cfg = IfcExportConfig {
        project_name: "Coord-MEP".to_owned(),
        ..IfcExportConfig::default()
    };
    let ifc = export_pig_to_ifc(&g.snapshot(), &cfg)?;
    Ok(ifc.into_bytes())
}

#[test]
fn multi_discipline_clash_bcf3_roundtrip_and_rev2_reconciliation() -> Result<(), CoordinationError>
{
    let host_coords = SharedCoordinates::default();
    let import_cfg = IfcImportConfig::default();

    let wall_guid_r1 = ElementGuid::from_seed(b"coord-wall-rev1");
    let wall_guid_r2 = ElementGuid::from_seed(b"coord-wall-rev2-mutated");
    let beam_guid = ElementGuid::from_seed(b"coord-beam-b1");
    let duct_guid = ElementGuid::from_seed(b"coord-duct-main");
    let pipe_guid = ElementGuid::from_seed(b"coord-pipe-cw");

    // 1. Rev 1 Arch + Struct + MEP IFC4.3 models linked via LinkedModel::from_ifc_bytes.
    let arch_r1_bytes = build_arch_ifc(&wall_guid_r1)?;
    let struct_r1_bytes = build_struct_ifc(&beam_guid, 2.60)?;
    let mep_r1_bytes = build_mep_ifc(&duct_guid, &pipe_guid)?;

    let arch_r1 = LinkedModel::from_ifc_bytes(
        "LINK-ARCH",
        "Architecture Rev 1",
        DisciplineTag::Architecture,
        1,
        &arch_r1_bytes,
        &import_cfg,
        host_coords,
        &host_coords,
    )?;
    let struct_r1 = LinkedModel::from_ifc_bytes(
        "LINK-STRUCT",
        "Structure Rev 1",
        DisciplineTag::Structure,
        1,
        &struct_r1_bytes,
        &import_cfg,
        host_coords,
        &host_coords,
    )?;
    let mep_r1 = LinkedModel::from_ifc_bytes(
        "LINK-MEP",
        "MEP Rev 1",
        DisciplineTag::Mechanical,
        1,
        &mep_r1_bytes,
        &import_cfg,
        host_coords,
        &host_coords,
    )?;

    let rules = vec![
        ClashRule {
            name: "Struct vs MEP Hard".to_owned(),
            discipline_a: DisciplineTag::Structure,
            discipline_b: DisciplineTag::Mechanical,
            clearance_m: 0.0,
            tolerance_m: 0.005,
            ..ClashRule::default()
        },
        ClashRule {
            name: "Arch vs MEP Clearance".to_owned(),
            discipline_a: DisciplineTag::Architecture,
            discipline_b: DisciplineTag::Mechanical,
            clearance_m: 0.15,
            tolerance_m: 0.005,
            ..ClashRule::default()
        },
    ];

    let mut session = ClashSession::new();
    let rev1_report = session.detect_and_reconcile(
        &[arch_r1.clone(), struct_r1, mep_r1.clone()],
        &rules,
        &BTreeMap::new(),
        1,
    );
    assert_eq!(rev1_report.revision, 1);
    assert_eq!(rev1_report.new_clashes, 2);
    assert_eq!(rev1_report.persisting_clashes, 0);
    assert_eq!(rev1_report.resolved_clashes, 0);
    assert_eq!(rev1_report.active_total, 2);

    let wall_pipe_id = session
        .clashes()
        .iter()
        .find(|c| c.rule_name == "Arch vs MEP Clearance")
        .map(|c| c.id.clone())
        .ok_or_else(|| test_err("expected Arch vs MEP Clearance clash"))?;
    let beam_duct_id = session
        .clashes()
        .iter()
        .find(|c| c.rule_name == "Struct vs MEP Hard")
        .map(|c| c.id.clone())
        .ok_or_else(|| test_err("expected Struct vs MEP Hard clash"))?;

    let wp_rec = session
        .get(&wall_pipe_id)
        .ok_or_else(|| test_err("missing wall/pipe record"))?;
    match wp_rec.kind {
        ClashKind::Clearance {
            distance_m,
            required_clearance_m,
        } => {
            assert!((distance_m - 0.05).abs() < 1e-4);
            assert!((required_clearance_m - 0.15).abs() < 1e-9);
        }
        other => {
            return Err(test_err(format!(
                "expected Clearance clash for wall/pipe, got {other:?}"
            )));
        }
    }

    let bd_rec = session
        .get(&beam_duct_id)
        .ok_or_else(|| test_err("missing beam/duct record"))?;
    match bd_rec.kind {
        ClashKind::Hard { penetration_m } => {
            assert!(penetration_m > 0.25);
        }
        other => {
            return Err(test_err(format!(
                "expected Hard clash for beam/duct, got {other:?}"
            )));
        }
    }

    // 2. Engineer marks Clash #1 (wall/pipe) Approved and Clash #2 (beam/duct) Reviewed.
    session.set_decision(
        &wall_pipe_id,
        ClashStatus::Approved,
        Some("mep-lead@firm.com".to_owned()),
        Some("Acoustic wrap & bracket clearance approved <Rev1>".to_owned()),
    )?;
    session.set_decision(
        &beam_duct_id,
        ClashStatus::Reviewed,
        Some("struct-lead@firm.com".to_owned()),
        Some("Raise beam centerline to +3.20m in Rev 2".to_owned()),
    )?;

    // 3. Export BCF 3.0 .bcfzip -> verify valid ZIP + CRC-32 -> lossless import_bcf3_zip round-trip.
    let bcf_bytes = export_clashes_to_bcf3_zip(
        session.clashes(),
        "Tower-A Coordination",
        "bim-coord@firm.com",
        "2026-04-12T10:00:00Z",
    )?;
    assert!(bcf_bytes.starts_with(b"PK\x03\x04"));

    let topics = import_bcf3_zip(&bcf_bytes)?;
    assert_eq!(topics.len(), 2);

    let approved_topic = topics
        .iter()
        .find(|t| t.status == "Approved")
        .ok_or_else(|| test_err("missing Approved BCF topic"))?;
    assert_eq!(
        approved_topic.assigned_to.as_deref(),
        Some("mep-lead@firm.com")
    );
    assert_eq!(approved_topic.comments.len(), 1);
    let first_comment = approved_topic
        .comments
        .first()
        .ok_or_else(|| test_err("expected comment on Approved BCF topic"))?;
    assert_eq!(
        first_comment.comment,
        "Acoustic wrap & bracket clearance approved <Rev1>"
    );
    assert!(approved_topic.component_guids.contains(&wall_guid_r1));
    assert!(approved_topic.component_guids.contains(&pipe_guid));
    let wp_pt = session
        .get(&wall_pipe_id)
        .ok_or_else(|| test_err("missing wall/pipe record"))?
        .clash_point;
    let topic_pt = approved_topic
        .clash_point
        .ok_or_else(|| test_err("missing clash_point in BCF topic"))?;
    for k in 0..3 {
        assert!((topic_pt[k] - wp_pt[k]).abs() < 1e-9);
    }

    let reviewed_topic = topics
        .iter()
        .find(|t| t.status == "Reviewed")
        .ok_or_else(|| test_err("missing Reviewed BCF topic"))?;
    assert_eq!(
        reviewed_topic.assigned_to.as_deref(),
        Some("struct-lead@firm.com")
    );
    assert!(reviewed_topic.component_guids.contains(&beam_guid));
    assert!(reviewed_topic.component_guids.contains(&duct_guid));

    // Corrupting a payload byte must fail CRC-32 verification in import_bcf3_zip.
    let mut corrupted = bcf_bytes.clone();
    if let Some(byte) = corrupted.get_mut(48) {
        *byte ^= 0xFF;
    }
    let corrupt_res = import_bcf3_zip(&corrupted);
    assert!(matches!(
        corrupt_res,
        Err(CoordinationError::InvalidArchive(_))
    ));

    // 4. Rev 2 reloads Struct (beam shifted to z = 3.20 m) and Arch (wall GlobalId mutated).
    let arch_r2_bytes = build_arch_ifc(&wall_guid_r2)?;
    let struct_r2_bytes = build_struct_ifc(&beam_guid, 3.20)?;

    let arch_r2 = LinkedModel::from_ifc_bytes(
        "LINK-ARCH",
        "Architecture Rev 2",
        DisciplineTag::Architecture,
        2,
        &arch_r2_bytes,
        &import_cfg,
        host_coords,
        &host_coords,
    )?;
    let struct_r2 = LinkedModel::from_ifc_bytes(
        "LINK-STRUCT",
        "Structure Rev 2",
        DisciplineTag::Structure,
        2,
        &struct_r2_bytes,
        &import_cfg,
        host_coords,
        &host_coords,
    )?;

    let reload_report =
        reload_link_with_matching(&arch_r1, &arch_r2, &ReloadMatchConfig::default());
    assert_eq!(reload_report.exact_matches, 0);
    assert!(reload_report.ambiguous_matches.is_empty());
    assert!(reload_report.added_guids.is_empty());
    assert!(reload_report.removed_guids.is_empty());
    assert_eq!(reload_report.geometric_remaps.len(), 1);
    let remap = reload_report
        .geometric_remaps
        .first()
        .ok_or_else(|| test_err("expected geometric remap"))?;
    assert_eq!(remap.old_guid, wall_guid_r1);
    assert_eq!(remap.new_guid, wall_guid_r2);
    assert!(remap.iou > 0.99);
    assert!(remap.centroid_dist_m < 1e-6);

    let rev2_report = session.detect_and_reconcile(
        &[arch_r2, struct_r2, mep_r1],
        &rules,
        &reload_report.remap_map(),
        2,
    );
    assert_eq!(rev2_report.revision, 2);
    assert_eq!(rev2_report.new_clashes, 0);
    assert_eq!(rev2_report.persisting_clashes, 1);
    assert_eq!(rev2_report.resolved_clashes, 1);
    assert_eq!(rev2_report.active_total, 1);

    // Clash #1 carried forward as Approved with comment intact and remapped wall GUID.
    let wp_after = session
        .get(&wall_pipe_id)
        .ok_or_else(|| test_err("missing wall/pipe record after rev2"))?;
    assert_eq!(wp_after.status, ClashStatus::Approved);
    assert_eq!(wp_after.assignee.as_deref(), Some("mep-lead@firm.com"));
    assert_eq!(
        wp_after.comment.as_deref(),
        Some("Acoustic wrap & bracket clearance approved <Rev1>")
    );
    assert_eq!(wp_after.first_seen_rev, 1);
    assert_eq!(wp_after.last_seen_rev, 2);
    assert!(wp_after.guid_a == wall_guid_r2 || wp_after.guid_b == wall_guid_r2);

    // Clash #2 transitioned to Resolved.
    let bd_after = session
        .get(&beam_duct_id)
        .ok_or_else(|| test_err("missing beam/duct record after rev2"))?;
    assert_eq!(bd_after.status, ClashStatus::Resolved);
    assert_eq!(bd_after.first_seen_rev, 1);
    assert_eq!(bd_after.last_seen_rev, 1);

    Ok(())
}

#[test]
fn ambiguous_id_tie_flags_ambiguous_match_without_guessing() -> Result<(), CoordinationError> {
    let host_coords = SharedCoordinates::default();

    let col_a_r1 = ElementGuid::from_seed(b"ambig-col-a-r1");
    let col_b_r1 = ElementGuid::from_seed(b"ambig-col-b-r1");
    let col_a_r2 = ElementGuid::from_seed(b"ambig-col-a-r2");
    let col_b_r2 = ElementGuid::from_seed(b"ambig-col-b-r2");

    // Two identical adjacent columns 0.04 m apart in X (IoU > 0.80, centroid dist = 0.04 m <= 0.15 m).
    let mut g1 = PigGraph::new();
    g1.insert_node(PigNode {
        id: NodeId(1),
        guid: col_a_r1.clone(),
        name: "COL-A".to_owned(),
        kind: NodeKind::SolidFeature,
        inputs: Vec::new(),
        anchors: Vec::new(),
        payload: NodePayload::BoxSolid {
            origin: [0.00, 0.0, 0.0],
            size: [0.50, 0.50, 3.0],
        },
        content_hash: ContentHash::ZERO,
    })?;
    g1.insert_node(PigNode {
        id: NodeId(2),
        guid: col_b_r1.clone(),
        name: "COL-B".to_owned(),
        kind: NodeKind::SolidFeature,
        inputs: Vec::new(),
        anchors: Vec::new(),
        payload: NodePayload::BoxSolid {
            origin: [0.04, 0.0, 0.0],
            size: [0.50, 0.50, 3.0],
        },
        content_hash: ContentHash::ZERO,
    })?;

    let mut g2 = PigGraph::new();
    g2.insert_node(PigNode {
        id: NodeId(1),
        guid: col_a_r2.clone(),
        name: "COL-A".to_owned(),
        kind: NodeKind::SolidFeature,
        inputs: Vec::new(),
        anchors: Vec::new(),
        payload: NodePayload::BoxSolid {
            origin: [0.00, 0.0, 0.0],
            size: [0.50, 0.50, 3.0],
        },
        content_hash: ContentHash::ZERO,
    })?;
    g2.insert_node(PigNode {
        id: NodeId(2),
        guid: col_b_r2.clone(),
        name: "COL-B".to_owned(),
        kind: NodeKind::SolidFeature,
        inputs: Vec::new(),
        anchors: Vec::new(),
        payload: NodePayload::BoxSolid {
            origin: [0.04, 0.0, 0.0],
            size: [0.50, 0.50, 3.0],
        },
        content_hash: ContentHash::ZERO,
    })?;

    let prev = LinkedModel::from_pig_snapshot(
        "LINK-STRUCT",
        "Struct Rev 1",
        DisciplineTag::Structure,
        1,
        &g1.snapshot(),
        &host_coords,
    )?;
    let rev = LinkedModel::from_pig_snapshot(
        "LINK-STRUCT",
        "Struct Rev 2",
        DisciplineTag::Structure,
        2,
        &g2.snapshot(),
        &host_coords,
    )?;

    let report = reload_link_with_matching(&prev, &rev, &ReloadMatchConfig::default());
    assert_eq!(report.exact_matches, 0);
    assert!(report.geometric_remaps.is_empty());
    assert_eq!(report.ambiguous_matches.len(), 2);
    for amb in &report.ambiguous_matches {
        assert_eq!(amb.candidate_guids.len(), 2);
        assert!(amb.candidate_guids.contains(&col_a_r2));
        assert!(amb.candidate_guids.contains(&col_b_r2));
    }

    Ok(())
}

#[test]
fn shared_coordinates_transform_and_arch_primitives_extraction() -> Result<(), CoordinationError> {
    let host_coords = SharedCoordinates {
        crs_epsg: Some(32632),
        project_base_point_m: [0.0, 0.0, 0.0],
        survey_point_m: [500_000.0, 4_500_000.0, 100.0],
        true_north_rad: 0.0,
    };

    // Link placed at host offset [10.0, 20.0, 0.0] rotated +90 deg CCW around Z.
    let mut link_coords = SharedCoordinates::default();
    link_coords.acquire_from(&host_coords, [10.0, 20.0, 0.0], FRAC_PI_2);

    let mut g = PigGraph::new();
    g.set_shared_coords(link_coords)?;

    let slab = SlabSpec {
        id: "SLAB-01".to_owned(),
        guid: ElementGuid::from_seed(b"coord-slab-01"),
        level_anchor: DatumAnchor::LevelDatum {
            level_id: NodeId(1),
            elevation_offset_m: 0.0,
        },
        elevation_m: 3.0,
        thickness_m: 0.20,
        boundary_2d: vec![[0.0, 0.0], [4.0, 0.0], [4.0, 2.0], [0.0, 2.0]],
        voids: Vec::new(),
        is_structural: true,
        rate_code: "ISO-CONC-C25".to_owned(),
        formwork_rate_code: None,
        skylights: Vec::new(),
    };
    g.insert_node(
        slab.to_pig_node(NodeId(1), Vec::new())
            .map_err(|err| test_err(format!("slab node: {err}")))?,
    )?;

    let roof = RoofSpec {
        id: "ROOF-01".to_owned(),
        guid: ElementGuid::from_seed(b"coord-roof-01"),
        eave_elevation_m: 6.0,
        min_xy: [0.0, 0.0],
        max_xy: [4.0, 2.0],
        overhang_m: 0.5,
        thickness_m: 0.20,
        profile: RoofProfile::Gable {
            pitch_deg: 20.0,
            ridge_along_x: true,
        },
        rate_code: "ISO-ROOF".to_owned(),
        skylights: Vec::new(),
    };
    g.insert_node(PigNode {
        id: NodeId(2),
        guid: roof.guid.clone(),
        name: roof.id.clone(),
        kind: NodeKind::SolidFeature,
        inputs: Vec::new(),
        anchors: Vec::new(),
        payload: NodePayload::CustomJson(
            serde_json::to_value(&roof).map_err(|err| test_err(format!("roof json: {err}")))?,
        ),
        content_hash: ContentHash::ZERO,
    })?;

    let stair = StairSpec {
        id: "STAIR-01".to_owned(),
        guid: ElementGuid::from_seed(b"coord-stair-01"),
        flights: vec![StairFlight {
            id: "FLT-01".to_owned(),
            origin: [0.0, 0.0, 0.0],
            direction: [1.0, 0.0],
            riser_count: 8,
            riser_height_mm: 175.0,
            tread_going_mm: 280.0,
            clear_width_mm: 1200.0,
            waist_thickness_mm: 150.0,
            nosing_mm: 0.0,
        }],
        landings: vec![StairLanding {
            id: "LND-01".to_owned(),
            origin: [2.24, 0.0, 1.40],
            direction: [1.0, 0.0],
            length_mm: 1200.0,
            width_mm: 1200.0,
            thickness_mm: 150.0,
        }],
        is_accessible_route: true,
        has_closed_risers: true,
        has_handrails_both_sides: true,
    };
    g.insert_node(PigNode {
        id: NodeId(3),
        guid: stair.guid.clone(),
        name: stair.id.clone(),
        kind: NodeKind::SolidFeature,
        inputs: Vec::new(),
        anchors: Vec::new(),
        payload: NodePayload::CustomJson(
            serde_json::to_value(&stair).map_err(|err| test_err(format!("stair json: {err}")))?,
        ),
        content_hash: ContentHash::ZERO,
    })?;

    let linked = LinkedModel::from_pig_snapshot(
        "LINK-ROTATED",
        "Rotated Arch Link",
        DisciplineTag::Architecture,
        1,
        &g.snapshot(),
        &host_coords,
    )?;
    assert_eq!(linked.elements.len(), 3);

    // Local slab [0..4, 0..2, 2.8..3.0] rotated +90 deg CCW -> [-2..0, 0..4] + [10, 20] = [8..10, 20..24].
    let slab_el = linked
        .elements
        .iter()
        .find(|e| e.name == "SLAB-01")
        .ok_or_else(|| test_err("missing SLAB-01 element"))?;
    assert!((slab_el.aabb_min[0] - 8.0).abs() < 1e-6);
    assert!((slab_el.aabb_max[0] - 10.0).abs() < 1e-6);
    assert!((slab_el.aabb_min[1] - 20.0).abs() < 1e-6);
    assert!((slab_el.aabb_max[1] - 24.0).abs() < 1e-6);
    assert!((slab_el.aabb_min[2] - 2.8).abs() < 1e-6);
    assert!((slab_el.aabb_max[2] - 3.0).abs() < 1e-6);

    Ok(())
}
