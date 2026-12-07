//! Deterministic `ElementSpec` schema migration (`v1`/`v2` -> `v3`) and Merkle re-stamp audit.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::PigError;
use crate::graph::{NodePayload, PigGraph};
use crate::ids::{ContentHash, NodeId};

/// Current canonical `ElementSpec` payload schema version (`v3`).
pub const CURRENT_ELEMENT_SCHEMA_VERSION: u32 = 3;

/// Per-node audit record produced by [`migrate_graph_schema`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaAuditEntry {
    /// Migrated node identifier.
    pub node_id: NodeId,
    /// Legacy schema version detected before migration (`1` or `2`).
    pub from_version: u32,
    /// Target schema version after migration ([`CURRENT_ELEMENT_SCHEMA_VERSION`]).
    pub to_version: u32,
    /// Node Merkle content hash prior to schema upgrade.
    pub old_content_hash: ContentHash,
    /// Node Merkle content hash recomputed after schema upgrade.
    pub new_content_hash: ContentHash,
    /// Concise deterministic summary of normalized fields.
    pub summary: String,
}

/// Deterministic summary and Merkle re-stamp audit returned by [`migrate_graph_schema`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaMigrationReport {
    /// Sorted identifiers of all nodes upgraded to `v3`.
    pub migrated_nodes: Vec<NodeId>,
    /// Graph Merkle root hash prior to migration.
    pub old_root_hash: ContentHash,
    /// Graph Merkle root hash recomputed after migration.
    pub new_root_hash: ContentHash,
    /// Ordered per-node audit trail recording pre/post content hashes.
    pub audit_entries: Vec<SchemaAuditEntry>,
}

/// Upgrades legacy `v1`/`v2` `CustomJson` element payloads in `graph` deterministically to `v3`
/// and recomputes the exact Merkle `root_hash`.
///
/// Nodes already at `v3` or carrying non-JSON payloads are left untouched, making repeated
/// calls idempotent. Rejects unsupported future schema versions (`> 3`) without mutating `graph`.
pub fn migrate_graph_schema(graph: &mut PigGraph) -> Result<SchemaMigrationReport, PigError> {
    let old_root_hash = graph.root_hash();

    let mut pending: Vec<(NodeId, u32, ContentHash, NodePayload, String)> = Vec::new();
    for (&id, node) in graph.nodes() {
        let NodePayload::CustomJson(Value::Object(map)) = &node.payload else {
            continue;
        };

        let Some(from_version) = detect_legacy_version(map)? else {
            continue;
        };

        let (upgraded_map, summary) = upgrade_object_to_v3(map, from_version)?;
        pending.push((
            id,
            from_version,
            node.content_hash,
            NodePayload::CustomJson(Value::Object(upgraded_map)),
            summary,
        ));
    }

    if pending.is_empty() {
        return Ok(SchemaMigrationReport {
            migrated_nodes: Vec::new(),
            old_root_hash,
            new_root_hash: old_root_hash,
            audit_entries: Vec::new(),
        });
    }

    let mut migrated_nodes: Vec<NodeId> = Vec::with_capacity(pending.len());
    let mut pre_records: Vec<(NodeId, u32, ContentHash, String)> =
        Vec::with_capacity(pending.len());

    for (id, from_version, old_content_hash, new_payload, summary) in pending {
        graph.set_payload_deferred(id, new_payload)?;
        migrated_nodes.push(id);
        pre_records.push((id, from_version, old_content_hash, summary));
    }

    let next_rev = graph.revision().next();
    graph.finalize_mutation(&migrated_nodes, next_rev);
    let new_root_hash = graph.root_hash();

    let mut audit_entries = Vec::with_capacity(pre_records.len());
    for (node_id, from_version, old_content_hash, summary) in pre_records {
        let new_content_hash = graph
            .get(node_id)
            .map(|n| n.content_hash)
            .ok_or(PigError::NodeNotFound(node_id))?;
        audit_entries.push(SchemaAuditEntry {
            node_id,
            from_version,
            to_version: CURRENT_ELEMENT_SCHEMA_VERSION,
            old_content_hash,
            new_content_hash,
            summary,
        });
    }

    Ok(SchemaMigrationReport {
        migrated_nodes,
        old_root_hash,
        new_root_hash,
        audit_entries,
    })
}

fn detect_legacy_version(map: &Map<String, Value>) -> Result<Option<u32>, PigError> {
    if let Some(sv) = map.get("schema_version") {
        let ver = parse_version_value(sv, "schema_version")?;
        return classify_version(ver);
    }

    if let Some(v) = map.get("version") {
        let ver = parse_version_value(v, "version")?;
        return classify_version(ver);
    }

    const V1_LEGACY_KEYS: [&str; 8] = [
        "element_type",
        "level_name",
        "thickness",
        "height",
        "width",
        "depth",
        "cover",
        "span",
    ];
    if V1_LEGACY_KEYS.iter().any(|key| map.contains_key(*key)) {
        return Ok(Some(1));
    }

    Ok(None)
}

fn classify_version(ver: u32) -> Result<Option<u32>, PigError> {
    if ver == 0 || ver > CURRENT_ELEMENT_SCHEMA_VERSION {
        return Err(PigError::InvalidParameter(format!(
            "unsupported ElementSpec schema_version {ver}: supported versions are 1..={CURRENT_ELEMENT_SCHEMA_VERSION}"
        )));
    }
    if ver == CURRENT_ELEMENT_SCHEMA_VERSION {
        Ok(None)
    } else {
        Ok(Some(ver))
    }
}

fn parse_version_value(val: &Value, field: &str) -> Result<u32, PigError> {
    match val {
        Value::Number(num) => {
            let raw = num.as_u64().ok_or_else(|| {
                PigError::InvalidParameter(format!("{field} must be a positive integer"))
            })?;
            u32::try_from(raw).map_err(|_| {
                PigError::InvalidParameter(format!("{field} value {raw} exceeds u32 range"))
            })
        }
        Value::String(s) => {
            let trimmed = s.trim().trim_start_matches(['v', 'V']);
            trimmed
                .parse::<u32>()
                .map_err(|_| PigError::InvalidParameter(format!("invalid {field} string '{s}'")))
        }
        _ => Err(PigError::InvalidParameter(format!(
            "{field} must be an integer or version string"
        ))),
    }
}

fn upgrade_object_to_v3(
    source: &Map<String, Value>,
    from_version: u32,
) -> Result<(Map<String, Value>, String), PigError> {
    let mut map = source.clone();
    let mut notes: Vec<String> = Vec::new();

    if from_version == 1 {
        const RENAMES: [(&str, &str); 8] = [
            ("element_type", "category"),
            ("level_name", "level"),
            ("thickness", "thickness_m"),
            ("height", "height_m"),
            ("width", "width_m"),
            ("depth", "depth_m"),
            ("cover", "cover_m"),
            ("span", "span_m"),
        ];

        for (old_key, new_key) in RENAMES {
            if let Some(val) = map.remove(old_key) {
                if !map.contains_key(new_key) {
                    map.insert(new_key.to_owned(), val);
                    notes.push(format!("{old_key}->{new_key}"));
                } else {
                    notes.push(format!("dropped legacy {old_key}"));
                }
            }
        }

        if map.remove("version").is_some() {
            notes.push("removed legacy version".to_owned());
        }
    }

    if from_version <= 2 {
        if let Some(Value::String(cat)) = map.get("category").cloned() {
            let trimmed = cat.trim();
            if trimmed.is_empty() {
                map.remove("category");
                notes.push("removed empty category".to_owned());
            } else if trimmed != cat {
                map.insert("category".to_owned(), Value::String(trimmed.to_owned()));
                notes.push("trimmed category".to_owned());
            }
        }

        if !map.contains_key("units") {
            map.insert("units".to_owned(), Value::String("SI".to_owned()));
            notes.push("set units=SI".to_owned());
        }

        if map.remove("version").is_some() {
            notes.push("removed legacy version".to_owned());
        }
        map.insert(
            "schema_version".to_owned(),
            Value::from(CURRENT_ELEMENT_SCHEMA_VERSION),
        );
    }

    let summary = if notes.is_empty() {
        format!("v{from_version}->v{CURRENT_ELEMENT_SCHEMA_VERSION}")
    } else {
        format!(
            "v{from_version}->v{CURRENT_ELEMENT_SCHEMA_VERSION}: {}",
            notes.join(", ")
        )
    };

    Ok((map, summary))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{CURRENT_ELEMENT_SCHEMA_VERSION, migrate_graph_schema};
    use crate::error::PigError;
    use crate::graph::{NodeKind, NodePayload, PigGraph, PigNode};
    use crate::ids::{ContentHash, ElementGuid, NodeId};

    fn make_node(id: u64, payload: NodePayload, inputs: Vec<NodeId>) -> PigNode {
        PigNode {
            id: NodeId(id),
            guid: ElementGuid::from_seed(format!("migration-node-{id}").as_bytes()),
            name: format!("Node-{id}"),
            kind: NodeKind::SolidFeature,
            inputs,
            anchors: Vec::new(),
            payload,
            content_hash: ContentHash::ZERO,
        }
    }

    #[test]
    fn migrates_v1_and_v2_nodes_to_v3_and_restamps_merkle_root() -> Result<(), PigError> {
        let mut graph = PigGraph::new();
        graph.insert_node(make_node(
            1,
            NodePayload::CustomJson(json!({
                "version": "v1",
                "element_type": "  Wall ",
                "level_name": "Level 01",
                "thickness": 0.20,
                "height": 3.0
            })),
            Vec::new(),
        ))?;
        graph.insert_node(make_node(
            2,
            NodePayload::CustomJson(json!({
                "schema_version": 2,
                "category": "Beam",
                "span_m": 6.0,
                "depth_m": 0.45
            })),
            vec![NodeId(1)],
        ))?;
        graph.insert_node(make_node(
            3,
            NodePayload::CustomJson(json!({
                "schema_version": 3,
                "category": "Column",
                "units": "SI"
            })),
            vec![NodeId(2)],
        ))?;

        let before_root = graph.root_hash();
        let report = migrate_graph_schema(&mut graph)?;

        assert_eq!(report.old_root_hash, before_root);
        assert_eq!(report.new_root_hash, graph.root_hash());
        assert_ne!(report.old_root_hash, report.new_root_hash);
        assert_eq!(report.migrated_nodes, vec![NodeId(1), NodeId(2)]);
        assert_eq!(report.audit_entries.len(), 2);
        assert_eq!(report.audit_entries[0].from_version, 1);
        assert_eq!(
            report.audit_entries[0].to_version,
            CURRENT_ELEMENT_SCHEMA_VERSION
        );
        assert_ne!(
            report.audit_entries[0].old_content_hash,
            report.audit_entries[0].new_content_hash
        );
        assert_eq!(report.audit_entries[1].from_version, 2);

        // Verify snapshot integrity matches full recomputed Merkle root.
        let snap = graph.snapshot();
        let rebuilt = PigGraph::from_snapshot(snap)?;
        assert_eq!(rebuilt.root_hash(), report.new_root_hash);

        // Verify v1 payload fields were normalized cleanly.
        let n1 = graph
            .get(NodeId(1))
            .ok_or(PigError::NodeNotFound(NodeId(1)))?;
        let NodePayload::CustomJson(val1) = &n1.payload else {
            return Err(PigError::InvalidParameter("expected CustomJson".to_owned()));
        };
        assert_eq!(val1["schema_version"], json!(3));
        assert_eq!(val1["category"], json!("Wall"));
        assert_eq!(val1["level"], json!("Level 01"));
        assert_eq!(val1["thickness_m"], json!(0.20));
        assert_eq!(val1["height_m"], json!(3.0));
        assert_eq!(val1["units"], json!("SI"));
        assert!(val1.get("version").is_none());

        // Second pass must be an exact idempotent no-op.
        let second = migrate_graph_schema(&mut graph)?;
        assert!(second.migrated_nodes.is_empty());
        assert!(second.audit_entries.is_empty());
        assert_eq!(second.old_root_hash, report.new_root_hash);
        assert_eq!(second.new_root_hash, report.new_root_hash);
        Ok(())
    }

    #[test]
    fn rejects_unsupported_future_schema_version_without_mutating_graph() -> Result<(), PigError> {
        let mut graph = PigGraph::new();
        graph.insert_node(make_node(
            1,
            NodePayload::CustomJson(json!({
                "schema_version": 99,
                "category": "Wall"
            })),
            Vec::new(),
        ))?;

        let pre_root = graph.root_hash();
        let err = migrate_graph_schema(&mut graph);
        assert!(matches!(err, Err(PigError::InvalidParameter(_))));
        assert_eq!(graph.root_hash(), pre_root);
        Ok(())
    }
}
