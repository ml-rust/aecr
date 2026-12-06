//! Integration contract tests for the `aecr-revit-bridge` JSON exchange packet and PIG round-trip.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use aecr::pig::{
    ActorId, Command, CommandBus, ContentHash, ElementGuid, NodeId, NodeKind, NodePayload, PigNode,
    SharedCoordinates,
};
use aecr::revit_bridge::{
    AecrError, REVIT_BRIDGE_SCHEMA_VERSION, RevitExchangePacket, export_revit_packet,
    import_revit_packet, revit_unique_id_to_guid,
};

const SAMPLE_REVIT_PACKET_JSON: &str = r#"{
  "schema_version": 1,
  "project": {
    "name": "Kuala Lumpur Mixed-Use Tower",
    "number": "KL-2026-001",
    "units": "m"
  },
  "shared_coordinates": {
    "survey_origin_m": [412500.25, 349120.75, 42.5],
    "project_base_origin_m": [10.0, 20.0, 0.0],
    "true_north_rad": 0.2617993877991494,
    "epsg_code": 3168
  },
  "levels": [
    {
      "unique_id": "3b5d9a10-1111-4000-8000-000000000001-00000101",
      "name": "Level 01",
      "elevation_m": 0.0
    },
    {
      "unique_id": "3b5d9a10-1111-4000-8000-000000000001-00000102",
      "name": "Level 02",
      "elevation_m": 4.2
    }
  ],
  "grids": [
    {
      "unique_id": "3b5d9a10-2222-4000-8000-000000000001-00000201",
      "label": "A",
      "start_xy": [0.0, 0.0],
      "end_xy": [0.0, 24.0]
    },
    {
      "unique_id": "3b5d9a10-2222-4000-8000-000000000001-00000202",
      "label": "1",
      "start_xy": [0.0, 0.0],
      "end_xy": [18.0, 0.0]
    }
  ],
  "elements": [
    {
      "unique_id": "3b5d9a10-3333-4000-8000-000000000001-00000301",
      "category": "Walls",
      "family_name": "Basic Wall",
      "type_name": "Concrete 200mm",
      "level_unique_id": "3b5d9a10-1111-4000-8000-000000000001-00000101",
      "origin_m": [0.0, 0.0, 0.0],
      "size_m": [12.0, 0.2, 4.2],
      "rotation_rad": 0.0,
      "parameters": {
        "Fire Rating": "2HR",
        "Mark": "W-01",
        "Structural": "1"
      }
    },
    {
      "unique_id": "3b5d9a10-3333-4000-8000-000000000001-00000302",
      "category": "Structural Columns",
      "family_name": "M_Concrete-Rectangular-Column",
      "type_name": "600x600mm",
      "level_unique_id": "3b5d9a10-1111-4000-8000-000000000001-00000101",
      "origin_m": [5.7, 5.7, 0.0],
      "size_m": [0.6, 0.6, 4.2],
      "rotation_rad": 0.0,
      "parameters": {
        "Mark": "C-01"
      }
    },
    {
      "unique_id": "3b5d9a10-3333-4000-8000-000000000001-00000303",
      "category": "Doors",
      "family_name": "M_Single-Flush",
      "type_name": "0915 x 2134mm",
      "level_unique_id": "3b5d9a10-1111-4000-8000-000000000001-00000101",
      "origin_m": [2.5, 0.0, 0.0],
      "size_m": [0.915, 0.2, 2.134],
      "rotation_rad": 0.0,
      "parameters": {
        "Mark": "D-101"
      }
    },
    {
      "unique_id": "3b5d9a10-3333-4000-8000-000000000001-00000304",
      "category": "Furniture",
      "family_name": "M_Desk",
      "type_name": "1525 x 762mm",
      "level_unique_id": "3b5d9a10-1111-4000-8000-000000000001-00000102",
      "origin_m": [3.0, 4.0, 4.2],
      "size_m": [1.525, 0.762, 0.75],
      "rotation_rad": 1.5707963267948966,
      "parameters": {
        "Comments": "Workstation A"
      }
    }
  ],
  "unmapped_warnings": [
    {
      "unique_id": "3b5d9a10-9999-4000-8000-000000000001-00000901",
      "category": "Grids",
      "reason": "Non-linear grid curve (Arc) cannot map losslessly to a 2D line segment."
    },
    {
      "unique_id": "3b5d9a10-9999-4000-8000-000000000001-00000902",
      "category": "Walls",
      "reason": "Curved wall path (Arc) exported as bounding box approximation."
    }
  ]
}"#;

#[test]
fn revit_packet_full_roundtrip_and_undo_root_hash_parity() -> Result<(), AecrError> {
    let packet = RevitExchangePacket::from_json(SAMPLE_REVIT_PACKET_JSON)?;
    assert_eq!(packet.schema_version, REVIT_BRIDGE_SCHEMA_VERSION);
    assert_eq!(packet.levels.len(), 2);
    assert_eq!(packet.grids.len(), 2);
    assert_eq!(packet.elements.len(), 4);
    assert_eq!(packet.unmapped_warnings.len(), 2);

    let mut bus = CommandBus::new();
    let pre_root_hash = bus.graph().root_hash();
    assert_eq!(pre_root_hash, ContentHash::ZERO);
    assert_eq!(*bus.graph().shared_coords(), SharedCoordinates::default());

    let report = import_revit_packet(&packet, &mut bus, ActorId::new("revit-bridge"), 1_000_000)?;
    assert_eq!(report.levels_imported, 2);
    assert_eq!(report.grids_imported, 2);
    assert_eq!(report.elements_imported, 4);
    assert_eq!(report.unmapped_warnings, packet.unmapped_warnings);

    let post_root_hash = bus.graph().root_hash();
    assert_ne!(post_root_hash, pre_root_hash);

    let expected_coords: SharedCoordinates = packet.shared_coordinates.into();
    assert_eq!(*bus.graph().shared_coords(), expected_coords);

    let door_uid = "3b5d9a10-3333-4000-8000-000000000001-00000303";
    let Some(&door_node_id) = report.unique_id_to_node.get(door_uid) else {
        return Err(AecrError::InvalidPacket(
            "missing imported door node".to_owned(),
        ));
    };
    let Some(door_node) = bus.graph().get(door_node_id) else {
        return Err(AecrError::InvalidPacket(
            "door node absent from graph".to_owned(),
        ));
    };
    assert_eq!(door_node.kind, NodeKind::Opening);
    assert_eq!(door_node.guid, revit_unique_id_to_guid(door_uid));
    assert_eq!(door_node.inputs.len(), 1);

    let exported = export_revit_packet(&bus.snapshot())?;
    assert_eq!(exported, packet);

    let serialized_json = exported.to_json_pretty()?;
    let reparsed = RevitExchangePacket::from_json(&serialized_json)?;
    assert_eq!(reparsed, packet);

    let mut bus_roundtrip = CommandBus::new();
    let report2 = import_revit_packet(
        &reparsed,
        &mut bus_roundtrip,
        ActorId::new("revit-bridge"),
        2_000_000,
    )?;
    assert_eq!(report2.levels_imported, 2);
    assert_eq!(report2.grids_imported, 2);
    assert_eq!(report2.elements_imported, 4);
    assert_eq!(report2.unmapped_warnings, packet.unmapped_warnings);
    assert_eq!(bus_roundtrip.graph().root_hash(), post_root_hash);
    assert_eq!(*bus_roundtrip.graph().shared_coords(), expected_coords);

    let _undone = bus.undo()?;
    assert_eq!(bus.graph().root_hash(), pre_root_hash);
    assert_eq!(*bus.graph().shared_coords(), SharedCoordinates::default());
    assert!(bus.graph().nodes().is_empty());

    let _redone = bus.redo()?;
    assert_eq!(bus.graph().root_hash(), post_root_hash);
    assert_eq!(*bus.graph().shared_coords(), expected_coords);

    Ok(())
}

#[test]
fn live_pig_edit_propagates_to_exported_revit_packet_preserving_metadata() -> Result<(), AecrError>
{
    let packet = RevitExchangePacket::from_json(SAMPLE_REVIT_PACKET_JSON)?;
    let mut bus = CommandBus::new();
    let report = import_revit_packet(&packet, &mut bus, ActorId::new("revit-bridge"), 1_000)?;

    let wall_uid = "3b5d9a10-3333-4000-8000-000000000001-00000301";
    let Some(&wall_node_id) = report.unique_id_to_node.get(wall_uid) else {
        return Err(AecrError::InvalidPacket(
            "missing imported wall node".to_owned(),
        ));
    };

    let _edit_rec = bus.apply(
        ActorId::new("architect-1"),
        2_000,
        Command::SetPayload {
            id: wall_node_id,
            payload: NodePayload::BoxSolid {
                origin: [0.0, 0.0, 0.0],
                size: [12.0, 0.25, 4.5],
            },
        },
    )?;

    let exported = export_revit_packet(&bus.snapshot())?;
    let Some(wall_dto) = exported.elements.iter().find(|e| e.unique_id == wall_uid) else {
        return Err(AecrError::InvalidPacket(
            "missing exported wall DTO".to_owned(),
        ));
    };
    assert_eq!(wall_dto.size_m, [12.0, 0.25, 4.5]);
    assert_eq!(wall_dto.family_name, "Basic Wall");
    assert_eq!(wall_dto.type_name, "Concrete 200mm");
    assert_eq!(
        wall_dto.parameters.get("Fire Rating").map(String::as_str),
        Some("2HR")
    );

    Ok(())
}

#[test]
fn reimport_into_same_bus_is_idempotent_and_updates_in_place() -> Result<(), AecrError> {
    let mut packet = RevitExchangePacket::from_json(SAMPLE_REVIT_PACKET_JSON)?;
    let mut bus = CommandBus::new();

    let first_report = import_revit_packet(&packet, &mut bus, ActorId::new("revit-bridge"), 10)?;
    let node_count_after_first = bus.graph().nodes().len();
    let hash_after_first = bus.graph().root_hash();

    packet.levels[1].elevation_m = 4.5;
    packet.elements[0]
        .parameters
        .insert("Fire Rating".to_owned(), "3HR".to_owned());

    let second_report = import_revit_packet(&packet, &mut bus, ActorId::new("revit-bridge"), 20)?;
    assert_eq!(bus.graph().nodes().len(), node_count_after_first);
    assert_eq!(
        second_report.unique_id_to_node,
        first_report.unique_id_to_node
    );
    assert_eq!(
        second_report.unique_id_to_guid,
        first_report.unique_id_to_guid
    );
    assert_ne!(bus.graph().root_hash(), hash_after_first);

    let exported = export_revit_packet(&bus.snapshot())?;
    assert_eq!(exported.levels[1].elevation_m, 4.5);
    assert_eq!(
        exported.elements[0]
            .parameters
            .get("Fire Rating")
            .map(String::as_str),
        Some("3HR")
    );

    let _undone = bus.undo()?;
    assert_eq!(bus.graph().root_hash(), hash_after_first);

    Ok(())
}

#[test]
fn missing_level_reference_and_unsupported_native_payload_emit_warnings() -> Result<(), AecrError> {
    let mut packet = RevitExchangePacket::from_json(SAMPLE_REVIT_PACKET_JSON)?;
    packet.elements[0].level_unique_id = Some("non-existent-level-uid".to_owned());

    let mut bus = CommandBus::new();
    let report = import_revit_packet(&packet, &mut bus, ActorId::new("revit-bridge"), 100)?;
    assert_eq!(report.unmapped_warnings.len(), 3);
    assert!(
        report
            .unmapped_warnings
            .iter()
            .any(|w| w.reason.contains("non-existent-level-uid"))
    );

    let cyl_id = NodeId::new(999);
    let _rec = bus.apply(
        ActorId::new("structural-1"),
        200,
        Command::UpsertNode {
            node: PigNode {
                id: cyl_id,
                guid: ElementGuid::from_seed(b"native-cylinder-999"),
                name: "Round Pier".to_owned(),
                kind: NodeKind::SolidFeature,
                inputs: Vec::new(),
                anchors: Vec::new(),
                payload: NodePayload::CylinderSolid {
                    origin: [0.0, 0.0, 0.0],
                    axis: [0.0, 0.0, 1.0],
                    radius: 0.4,
                    height: 3.5,
                },
                content_hash: ContentHash::ZERO,
            },
        },
    )?;

    let exported = export_revit_packet(&bus.snapshot())?;
    assert_eq!(exported.unmapped_warnings.len(), 4);
    assert!(
        exported
            .unmapped_warnings
            .iter()
            .any(|w| w.reason.contains("Round Pier"))
    );

    Ok(())
}

#[test]
fn invalid_schema_version_and_non_positive_size_are_rejected() {
    let bad_version = r#"{ "schema_version": 2 }"#;
    let err_version = RevitExchangePacket::from_json(bad_version);
    assert!(matches!(
        err_version,
        Err(AecrError::UnsupportedSchemaVersion {
            found: 2,
            expected: 1
        })
    ));

    let bad_size = RevitExchangePacket {
        schema_version: REVIT_BRIDGE_SCHEMA_VERSION,
        project: Default::default(),
        shared_coordinates: Default::default(),
        levels: Vec::new(),
        grids: Vec::new(),
        elements: vec![aecr::revit_bridge::ElementDto {
            unique_id: "uid-zero-size".to_owned(),
            category: "Walls".to_owned(),
            family_name: "Basic Wall".to_owned(),
            type_name: "Zero".to_owned(),
            level_unique_id: None,
            origin_m: [0.0, 0.0, 0.0],
            size_m: [0.0, 0.2, 3.0],
            rotation_rad: 0.0,
            parameters: BTreeMap::new(),
        }],
        unmapped_warnings: Vec::new(),
    };
    assert!(matches!(
        bad_size.validate(),
        Err(AecrError::InvalidPacket(_))
    ));
}
