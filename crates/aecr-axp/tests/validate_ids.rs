//! Integration tests for `aec.validate_ids` covering clean loaded `.ifc` validation,
//! failing `PigGraph` STEP export validation, and `ids_path` workspace confinement.

#![forbid(unsafe_code)]

use std::sync::Arc;

use aecr_axp::{AecAxpHost, BimSessionEngine};
use axp_proto::JobStatusProto;
use serde_json::{Value, json};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const CLEAN_IFC_STEP: &str = concat!(
    "ISO-10303-21;\n",
    "HEADER;\n",
    "FILE_DESCRIPTION(('ViewDefinition [CoordinationView]'),'2;1');\n",
    "FILE_NAME('clean.ifc','2026-01-01T00:00:00',('A'),('O'),'P','O','A');\n",
    "FILE_SCHEMA(('IFC4'));\n",
    "ENDSEC;\n",
    "DATA;\n",
    "#10 = IFCWALL('0000000000000000000010', $, 'W-01', $, $, $, $, $, .SOLIDWALL.);\n",
    "ENDSEC;\n",
    "END-ISO-10303-21;\n",
);

const CLEAN_WALL_IDS_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<ids xmlns="http://standards.buildingsmart.org/IDS" xmlns:xs="http://www.w3.org/2001/XMLSchema">
  <info>
    <title>Wall Naming Check</title>
  </info>
  <specifications>
    <specification name="SolidWalls" ifcVersion="IFC4">
      <applicability minOccurs="1" maxOccurs="unbounded">
        <entity>
          <name><simpleValue>IFCWALL</simpleValue></name>
        </entity>
      </applicability>
      <requirements>
        <attribute cardinality="required">
          <name><simpleValue>Name</simpleValue></name>
          <value>
            <xs:restriction base="xs:string">
              <xs:pattern value="W-[0-9]{2}"/>
            </xs:restriction>
          </value>
        </attribute>
        <attribute cardinality="prohibited">
          <name><simpleValue>Tag</simpleValue></name>
        </attribute>
      </requirements>
    </specification>
  </specifications>
</ids>"#;

const STRICT_STOREY_IDS_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<ids xmlns="http://standards.buildingsmart.org/IDS" xmlns:xs="http://www.w3.org/2001/XMLSchema">
  <info>
    <title>Strict Storey Naming</title>
  </info>
  <specifications>
    <specification name="StoreyNaming" ifcVersion="IFC4X3_ADD2">
      <applicability minOccurs="1" maxOccurs="unbounded">
        <entity>
          <name><simpleValue>IFCBUILDINGSTOREY</simpleValue></name>
        </entity>
      </applicability>
      <requirements>
        <attribute cardinality="required">
          <name><simpleValue>Name</simpleValue></name>
          <value>
            <xs:restriction base="xs:string">
              <xs:pattern value="STOREY-[0-9]{2}"/>
            </xs:restriction>
          </value>
        </attribute>
      </requirements>
    </specification>
  </specifications>
</ids>"#;

#[tokio::test]
async fn validate_ids_passes_on_clean_loaded_ifc_and_fails_on_dirty_pig_export() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let engine = Arc::new(BimSessionEngine::new_seeded_demo().with_workspace_root(tmp.path()));
    engine.set_loaded_ifc_bytes(Some(Arc::from(CLEAN_IFC_STEP.as_bytes())));
    assert!(engine.loaded_ifc_bytes().is_some());

    let host = AecAxpHost::new(Arc::clone(&engine))?;
    let (sid, _tok) = host.open_session(tmp.path(), None)?;

    // 1. Clean loaded IFC passes.
    let clean_resp = host
        .run_tool(
            &sid,
            "aec.validate_ids",
            json!({
                "ids_xml": CLEAN_WALL_IDS_XML,
                "use_loaded_ifc": true,
                "real_tolerance": 1e-6
            }),
            false,
            None,
            Some(5_000),
        )
        .await?;
    assert_eq!(clean_resp.status, Some(JobStatusProto::Exited { code: 0 }));
    let clean_val = clean_resp
        .result
        .ok_or("missing clean validate_ids result")?;
    assert_eq!(
        clean_val.get("source").and_then(Value::as_str),
        Some("loaded_ifc")
    );
    assert_eq!(
        clean_val.get("status").and_then(Value::as_str),
        Some("pass")
    );
    assert_eq!(
        clean_val.get("ids_title").and_then(Value::as_str),
        Some("Wall Naming Check")
    );
    assert_eq!(clean_val.get("spec_count").and_then(Value::as_u64), Some(1));
    assert_eq!(
        clean_val.get("passed_specs").and_then(Value::as_u64),
        Some(1)
    );
    assert_eq!(
        clean_val.get("failed_specs").and_then(Value::as_u64),
        Some(0)
    );

    // 2. Dirty PIG STEP export fails strict storey naming spec ("Level 01"/"Level 02" != "STOREY-XX").
    let dirty_resp = host
        .run_tool(
            &sid,
            "aec.validate_ids",
            json!({
                "ids_xml": STRICT_STOREY_IDS_XML,
                "use_loaded_ifc": false
            }),
            false,
            None,
            Some(5_000),
        )
        .await?;
    assert_eq!(dirty_resp.status, Some(JobStatusProto::Exited { code: 0 }));
    let dirty_val = dirty_resp
        .result
        .ok_or("missing dirty validate_ids result")?;
    assert_eq!(
        dirty_val.get("source").and_then(Value::as_str),
        Some("pig_export")
    );
    assert_eq!(
        dirty_val.get("status").and_then(Value::as_str),
        Some("fail")
    );
    assert_eq!(
        dirty_val.get("failed_specs").and_then(Value::as_u64),
        Some(1)
    );
    let specs = dirty_val
        .get("specifications")
        .and_then(Value::as_array)
        .ok_or("missing specifications array")?;
    assert_eq!(specs.len(), 1);
    assert_eq!(
        specs[0].get("failures_truncated").and_then(Value::as_bool),
        Some(false)
    );
    let failures = specs[0]
        .get("failures")
        .and_then(Value::as_array)
        .ok_or("missing failures array")?;
    assert!(!failures.is_empty());

    let _ = host.close(&sid)?;
    Ok(())
}

#[tokio::test]
async fn validate_ids_path_allows_in_workspace_and_rejects_escape() -> TestResult {
    let workspace = tempfile::tempdir()?;
    let outside = tempfile::tempdir()?;

    let rules_dir = workspace.path().join("rules");
    std::fs::create_dir_all(&rules_dir)?;
    std::fs::write(rules_dir.join("walls.ids"), CLEAN_WALL_IDS_XML)?;

    let outside_file = outside.path().join("escape.ids");
    std::fs::write(&outside_file, CLEAN_WALL_IDS_XML)?;

    let engine =
        Arc::new(BimSessionEngine::new_seeded_demo().with_workspace_root(workspace.path()));
    engine.set_loaded_ifc_bytes(Some(Arc::from(CLEAN_IFC_STEP.as_bytes())));
    let host = AecAxpHost::new(Arc::clone(&engine))?;
    let (sid, _tok) = host.open_session(workspace.path(), None)?;

    // Valid relative path inside workspace succeeds.
    let ok_resp = host
        .run_tool(
            &sid,
            "aec.validate_ids",
            json!({
                "ids_path": "rules/walls.ids",
                "use_loaded_ifc": true
            }),
            false,
            None,
            Some(5_000),
        )
        .await?;
    assert_eq!(ok_resp.status, Some(JobStatusProto::Exited { code: 0 }));
    let ok_val = ok_resp.result.ok_or("missing ids_path result")?;
    assert_eq!(ok_val.get("status").and_then(Value::as_str), Some("pass"));

    // Absolute path outside workspace is rejected.
    let abs_resp = host
        .run_tool(
            &sid,
            "aec.validate_ids",
            json!({
                "ids_path": outside_file.display().to_string(),
                "use_loaded_ifc": true
            }),
            false,
            None,
            Some(5_000),
        )
        .await;
    assert!(
        abs_resp.is_err()
            || abs_resp
                .as_ref()
                .ok()
                .is_some_and(|r| r.status != Some(JobStatusProto::Exited { code: 0 })),
        "expected absolute ids_path outside workspace to be rejected"
    );

    // Parent traversal escaping workspace is rejected.
    if let Some(outside_name) = outside.path().file_name().and_then(|n| n.to_str()) {
        let traversal = format!("../{outside_name}/escape.ids");
        let trav_resp = host
            .run_tool(
                &sid,
                "aec.validate_ids",
                json!({
                    "ids_path": traversal,
                    "use_loaded_ifc": true
                }),
                false,
                None,
                Some(5_000),
            )
            .await;
        assert!(
            trav_resp.is_err()
                || trav_resp
                    .as_ref()
                    .ok()
                    .is_some_and(|r| r.status != Some(JobStatusProto::Exited { code: 0 })),
            "expected parent traversal ids_path to be rejected"
        );
    }

    // Symlink inside workspace pointing outside workspace is rejected.
    #[cfg(unix)]
    {
        let link_path = workspace.path().join("rules").join("link_escape.ids");
        std::os::unix::fs::symlink(&outside_file, &link_path)?;
        let sym_resp = host
            .run_tool(
                &sid,
                "aec.validate_ids",
                json!({
                    "ids_path": "rules/link_escape.ids",
                    "use_loaded_ifc": true
                }),
                false,
                None,
                Some(5_000),
            )
            .await;
        assert!(
            sym_resp.is_err()
                || sym_resp
                    .as_ref()
                    .ok()
                    .is_some_and(|r| r.status != Some(JobStatusProto::Exited { code: 0 })),
            "expected symlink escape ids_path to be rejected"
        );
    }

    let _ = host.close(&sid)?;
    Ok(())
}
