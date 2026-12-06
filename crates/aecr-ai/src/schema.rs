//! Bounded MCP tool call schema, JSON Schema draft-2020-12 export, and GBNF grammar.

use aecr_codes::{JurisdictionId, PurposeGroup};
use aecr_cost::RegionCode;
use aecr_pig::{Command, ConflictResolution, DatumAnchor, NodeId, NodeKind, VerificationTier};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::error::AiError;

/// Maximum number of PIG nodes returned by any bounded spatial or kind query.
pub const MAX_QUERY_LIMIT: usize = 50;

/// Schema-constrained MCP tool call covering bounded read queries and staged mutation proposals.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "tool", content = "args", rename_all = "snake_case")]
pub enum AiToolCall {
    /// Query spatial nodes whose geometric extents intersect `[min, max]`.
    QueryByBbox {
        /// Minimum corner `[x, y, z]` of the query bounding box in world meters.
        min: [f64; 3],
        /// Maximum corner `[x, y, z]` of the query bounding box in world meters.
        max: [f64; 3],
        /// Requested upper bound on returned nodes (clamped to [`MAX_QUERY_LIMIT`]).
        limit: usize,
    },
    /// Query nodes matching a specific [`NodeKind`].
    QueryByKind {
        /// Target semantic node category.
        kind: NodeKind,
        /// Requested upper bound on returned nodes (clamped to [`MAX_QUERY_LIMIT`]).
        limit: usize,
    },
    /// Retrieve failing verification checks from the active verification pipeline.
    GetFailingVerifications {
        /// Optional latency tier filter; `None` returns failing checks across all tiers.
        tier: Option<VerificationTier>,
    },
    /// Look up a schedule unit rate scaled to a target region.
    QueryCostRate {
        /// Schedule rate code (for example, `"ISO-CONC-C25"` or `"JKR-CONC-G25"`).
        rate_code: String,
        /// Target region code for regional rate scaling (for example, `"DEFAULT"` or `"MY-10"`).
        region: RegionCode,
    },
    /// Look up statutory building code thresholds for a jurisdiction and purpose group.
    QueryCodeThresholds {
        /// Governing statutory or building-code jurisdiction identifier (for example, `"iso-baseline"`).
        jurisdiction: JurisdictionId,
        /// Building occupancy purpose group (`SmallResidential` through `StorageAndGeneral`).
        purpose_group: PurposeGroup,
    },
    /// Propose a labeled batch of [`Command`] mutations for dry-run Spatial Diff Staging.
    ProposeCommands {
        /// Human-readable label describing the proposed diff group.
        group_label: String,
        /// Ordered list of PIG commands to validate and preview atomically.
        commands: Vec<Command>,
    },
    /// Propose rehosting an orphaned datum anchor at `anchor_index` onto `new_anchor`.
    ProposeRehostOrphan {
        /// Target node identifier owning the orphaned anchor.
        id: NodeId,
        /// Zero-based index into `PigNode::anchors`.
        anchor_index: usize,
        /// Replacement semantic or topological datum anchor.
        new_anchor: DatumAnchor,
    },
    /// Propose resolving an over-constrained or conflicting node via a [`ConflictResolution`].
    ProposeConflictResolution {
        /// Target node identifier exhibiting the constraint or associativity conflict.
        id: NodeId,
        /// Conflict resolution policy to apply.
        resolution: ConflictResolution,
    },
}

impl AiToolCall {
    /// Returns `true` for read-only inspection queries and `false` for mutation proposals.
    #[inline]
    pub const fn is_read_only(&self) -> bool {
        matches!(
            self,
            Self::QueryByBbox { .. }
                | Self::QueryByKind { .. }
                | Self::GetFailingVerifications { .. }
                | Self::QueryCostRate { .. }
                | Self::QueryCodeThresholds { .. }
        )
    }

    /// Returns the canonical `snake_case` MCP tool name for this variant.
    #[inline]
    pub const fn tool_name(&self) -> &'static str {
        match self {
            Self::QueryByBbox { .. } => "query_by_bbox",
            Self::QueryByKind { .. } => "query_by_kind",
            Self::GetFailingVerifications { .. } => "get_failing_verifications",
            Self::QueryCostRate { .. } => "query_cost_rate",
            Self::QueryCodeThresholds { .. } => "query_code_thresholds",
            Self::ProposeCommands { .. } => "propose_commands",
            Self::ProposeRehostOrphan { .. } => "propose_rehost_orphan",
            Self::ProposeConflictResolution { .. } => "propose_conflict_resolution",
        }
    }
}

/// Parses and validates a JSON-encoded [`AiToolCall`].
pub fn parse_tool_call_json(json: &str) -> Result<AiToolCall, AiError> {
    if json.trim().is_empty() {
        return Err(AiError::InvalidToolCall(
            "tool call JSON must not be empty".to_owned(),
        ));
    }
    let call: AiToolCall = sonic_rs::from_str(json)?;
    validate_tool_call(&call)?;
    Ok(call)
}

pub(crate) fn validate_bbox(min: [f64; 3], max: [f64; 3]) -> Result<(), AiError> {
    if !min.iter().all(|v| v.is_finite()) || !max.iter().all(|v| v.is_finite()) {
        return Err(AiError::InvalidToolCall(
            "bounding box coordinates must be finite".to_owned(),
        ));
    }
    if min[0] > max[0] || min[1] > max[1] || min[2] > max[2] {
        return Err(AiError::InvalidToolCall(format!(
            "inverted bounding box: min {min:?} exceeds max {max:?}"
        )));
    }
    Ok(())
}

fn validate_tool_call(call: &AiToolCall) -> Result<(), AiError> {
    match call {
        AiToolCall::QueryByBbox { min, max, .. } => validate_bbox(*min, *max),
        AiToolCall::QueryCostRate { rate_code, region } => {
            if rate_code.trim().is_empty() {
                return Err(AiError::InvalidToolCall(
                    "rate_code must not be empty".to_owned(),
                ));
            }
            RegionCode::new(region.as_str())
                .map_err(|err| AiError::InvalidToolCall(err.to_string()))?;
            Ok(())
        }
        AiToolCall::QueryCodeThresholds { jurisdiction, .. } => jurisdiction
            .validate()
            .map_err(|err| AiError::InvalidToolCall(err.to_string())),
        AiToolCall::ProposeCommands { group_label, .. } => {
            if group_label.trim().is_empty() {
                return Err(AiError::InvalidToolCall(
                    "group_label must not be empty".to_owned(),
                ));
            }
            Ok(())
        }
        AiToolCall::QueryByKind { .. }
        | AiToolCall::GetFailingVerifications { .. }
        | AiToolCall::ProposeRehostOrphan { .. }
        | AiToolCall::ProposeConflictResolution { .. } => Ok(()),
    }
}

/// Standard Model Context Protocol (MCP) tool descriptor for `tools/list`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpToolDef {
    /// Canonical `snake_case` MCP tool name.
    pub name: String,
    /// Human-readable description of what the tool does.
    pub description: String,
    /// Self-contained JSON Schema draft 2020-12 object describing the tool's `arguments`.
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
}

struct ToolSpec {
    name: &'static str,
    description: &'static str,
    args_schema: Value,
}

fn all_tool_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "query_by_bbox",
            description: "Query spatial nodes whose extents intersect a 3D world-meter bounding box.",
            args_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["min", "max", "limit"],
                "properties": {
                    "min": { "$ref": "#/$defs/Vec3" },
                    "max": { "$ref": "#/$defs/Vec3" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": MAX_QUERY_LIMIT }
                }
            }),
        },
        ToolSpec {
            name: "query_by_kind",
            description: "Query Parametric Intent Graph nodes filtered by NodeKind.",
            args_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["kind", "limit"],
                "properties": {
                    "kind": { "$ref": "#/$defs/NodeKind" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": MAX_QUERY_LIMIT }
                }
            }),
        },
        ToolSpec {
            name: "get_failing_verifications",
            description: "List failing verification checks optionally filtered by VerificationTier.",
            args_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["tier"],
                "properties": {
                    "tier": {
                        "oneOf": [
                            { "$ref": "#/$defs/VerificationTier" },
                            { "type": "null" }
                        ]
                    }
                }
            }),
        },
        ToolSpec {
            name: "query_cost_rate",
            description: "Look up a schedule unit rate scaled to a target region.",
            args_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["rate_code", "region"],
                "properties": {
                    "rate_code": { "type": "string", "minLength": 1 },
                    "region": { "type": "string", "minLength": 2, "maxLength": 32 }
                }
            }),
        },
        ToolSpec {
            name: "query_code_thresholds",
            description: "Look up statutory building code thresholds for a jurisdiction and purpose group.",
            args_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["jurisdiction", "purpose_group"],
                "properties": {
                    "jurisdiction": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "purpose_group": { "$ref": "#/$defs/PurposeGroup" }
                }
            }),
        },
        ToolSpec {
            name: "propose_commands",
            description: "Propose an atomic Command batch for dry-run Spatial Diff Staging.",
            args_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["group_label", "commands"],
                "properties": {
                    "group_label": { "type": "string", "minLength": 1 },
                    "commands": {
                        "type": "array",
                        "minItems": 1,
                        "items": { "$ref": "#/$defs/Command" }
                    }
                }
            }),
        },
        ToolSpec {
            name: "propose_rehost_orphan",
            description: "Propose rehosting an orphaned datum anchor to a newly resolved anchor.",
            args_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["id", "anchor_index", "new_anchor"],
                "properties": {
                    "id": { "$ref": "#/$defs/NodeId" },
                    "anchor_index": { "type": "integer", "minimum": 0 },
                    "new_anchor": { "$ref": "#/$defs/DatumAnchor" }
                }
            }),
        },
        ToolSpec {
            name: "propose_conflict_resolution",
            description: "Propose a conflict resolution policy for an over-constrained node.",
            args_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["id", "resolution"],
                "properties": {
                    "id": { "$ref": "#/$defs/NodeId" },
                    "resolution": { "$ref": "#/$defs/ConflictResolution" }
                }
            }),
        },
    ]
}

/// Returns standard MCP tool definitions (`name`, `description`, `inputSchema`) for all eight
/// [`AiToolCall`] variants.
pub fn mcp_tool_definitions() -> Vec<McpToolDef> {
    let defs = schema_defs();
    all_tool_specs()
        .into_iter()
        .map(|spec| {
            let mut input_schema = spec.args_schema;
            if let Some(obj) = input_schema.as_object_mut() {
                obj.insert(
                    "$schema".to_owned(),
                    Value::String("https://json-schema.org/draft/2020-12/schema".to_owned()),
                );
                obj.insert("$defs".to_owned(), defs.clone());
            }
            McpToolDef {
                name: spec.name.to_owned(),
                description: spec.description.to_owned(),
                input_schema,
            }
        })
        .collect()
}

/// Returns a JSON Schema (draft 2020-12) describing all MCP tools represented by [`AiToolCall`].
pub fn tool_json_schema() -> Value {
    let tools: Vec<Value> = all_tool_specs()
        .into_iter()
        .map(|spec| tool_variant_schema(spec.name, spec.description, spec.args_schema))
        .collect();

    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "AiToolCall",
        "description": "Bounded MCP tool router contract for read-only inspection and staged spatial diffs.",
        "oneOf": tools,
        "$defs": schema_defs()
    })
}

fn tool_variant_schema(name: &str, description: &str, args_schema: Value) -> Value {
    json!({
        "title": name,
        "description": description,
        "type": "object",
        "additionalProperties": false,
        "required": ["tool", "args"],
        "properties": {
            "tool": { "const": name },
            "args": args_schema
        }
    })
}

fn schema_defs() -> Value {
    json!({
        "NodeId": { "type": "integer", "minimum": 0 },
        "ElementGuid": { "type": "string", "minLength": 22, "maxLength": 22 },
        "Vec2": {
            "type": "array",
            "items": { "type": "number" },
            "minItems": 2,
            "maxItems": 2
        },
        "Vec3": {
            "type": "array",
            "items": { "type": "number" },
            "minItems": 3,
            "maxItems": 3
        },
        "Vec4": {
            "type": "array",
            "items": { "type": "number" },
            "minItems": 4,
            "maxItems": 4
        },
        "Mat4": {
            "type": "array",
            "items": { "$ref": "#/$defs/Vec4" },
            "minItems": 4,
            "maxItems": 4
        },
        "ContentHash": {
            "type": "array",
            "items": { "type": "integer", "minimum": 0, "maximum": 255 },
            "minItems": 32,
            "maxItems": 32
        },
        "NodeKind": {
            "type": "string",
            "enum": [
                "Datum",
                "Parameter",
                "SketchConstraint",
                "SolidFeature",
                "Assembly",
                "Opening",
                "Space"
            ]
        },
        "VerificationTier": {
            "type": "string",
            "enum": ["Tier0Sync", "Tier1Commit", "Tier2Background"]
        },
        "PurposeGroup": {
            "type": "string",
            "enum": [
                "SmallResidential",
                "Institutional",
                "OtherResidential",
                "Office",
                "Shop",
                "Factory",
                "PlaceOfAssembly",
                "StorageAndGeneral"
            ]
        },
        "ConflictResolution": {
            "type": "string",
            "enum": ["RelaxConstraint", "BreakAssociativity", "Revert"]
        },
        "SurfaceKindRef": {
            "type": "string",
            "enum": ["Plane", "Cylinder", "Cone", "Sphere", "Torus"]
        },
        "TopoTagRef": {
            "type": "object",
            "additionalProperties": false,
            "required": ["source", "index", "generation"],
            "properties": {
                "source": { "type": "integer", "minimum": 0 },
                "index": { "type": "integer", "minimum": 0 },
                "generation": { "type": "integer", "minimum": 0 }
            }
        },
        "FaceSignatureRef": {
            "type": "object",
            "additionalProperties": false,
            "required": ["kind", "normal", "centroid", "area"],
            "properties": {
                "kind": { "$ref": "#/$defs/SurfaceKindRef" },
                "normal": { "$ref": "#/$defs/Vec3" },
                "centroid": { "$ref": "#/$defs/Vec3" },
                "area": { "type": "number" }
            }
        },
        "DatumAnchor": {
            "oneOf": [
                wrapper_variant("GridLine", json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["grid_id", "offset_m"],
                    "properties": {
                        "grid_id": { "$ref": "#/$defs/NodeId" },
                        "offset_m": { "type": "number" }
                    }
                })),
                wrapper_variant("GridIntersection", json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["grid_u", "grid_v", "level"],
                    "properties": {
                        "grid_u": { "$ref": "#/$defs/NodeId" },
                        "grid_v": { "$ref": "#/$defs/NodeId" },
                        "level": { "$ref": "#/$defs/NodeId" }
                    }
                })),
                wrapper_variant("LevelDatum", json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["level_id", "elevation_offset_m"],
                    "properties": {
                        "level_id": { "$ref": "#/$defs/NodeId" },
                        "elevation_offset_m": { "type": "number" }
                    }
                })),
                wrapper_variant("CenterlineParam", json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["host_id", "t", "lateral_offset_m"],
                    "properties": {
                        "host_id": { "$ref": "#/$defs/NodeId" },
                        "t": { "type": "number" },
                        "lateral_offset_m": { "type": "number" }
                    }
                })),
                wrapper_variant("OpeningAnchor", json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["opening_guid"],
                    "properties": {
                        "opening_guid": { "$ref": "#/$defs/ElementGuid" }
                    }
                })),
                wrapper_variant("FaceAnchor", json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["host_id", "topo_tag", "fallback_signature"],
                    "properties": {
                        "host_id": { "$ref": "#/$defs/NodeId" },
                        "topo_tag": { "$ref": "#/$defs/TopoTagRef" },
                        "fallback_signature": { "$ref": "#/$defs/FaceSignatureRef" }
                    }
                }))
            ]
        },
        "NodePayload": {
            "oneOf": [
                wrapper_variant("DatumPlane", json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["origin", "normal"],
                    "properties": {
                        "origin": { "$ref": "#/$defs/Vec3" },
                        "normal": { "$ref": "#/$defs/Vec3" }
                    }
                })),
                wrapper_variant("GridAxis", json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["start", "end", "label"],
                    "properties": {
                        "start": { "$ref": "#/$defs/Vec2" },
                        "end": { "$ref": "#/$defs/Vec2" },
                        "label": { "type": "string" }
                    }
                })),
                wrapper_variant("Level", json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["elevation_m", "name"],
                    "properties": {
                        "elevation_m": { "type": "number" },
                        "name": { "type": "string" }
                    }
                })),
                wrapper_variant("ScalarParam", json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["value", "unit"],
                    "properties": {
                        "value": { "type": "number" },
                        "unit": { "type": "string" }
                    }
                })),
                wrapper_variant("BoxSolid", json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["origin", "size"],
                    "properties": {
                        "origin": { "$ref": "#/$defs/Vec3" },
                        "size": { "$ref": "#/$defs/Vec3" }
                    }
                })),
                wrapper_variant("CylinderSolid", json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["origin", "axis", "radius", "height"],
                    "properties": {
                        "origin": { "$ref": "#/$defs/Vec3" },
                        "axis": { "$ref": "#/$defs/Vec3" },
                        "radius": { "type": "number" },
                        "height": { "type": "number" }
                    }
                })),
                wrapper_variant("Placement", json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["parent", "matrix"],
                    "properties": {
                        "parent": {
                            "oneOf": [
                                { "$ref": "#/$defs/NodeId" },
                                { "type": "null" }
                            ]
                        },
                        "matrix": { "$ref": "#/$defs/Mat4" }
                    }
                })),
                wrapper_variant("CustomJson", json!({})),
                wrapper_variant("CustomMsgPack", json!({
                    "type": "array",
                    "items": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 255
                    }
                }))
            ]
        },
        "PigNode": {
            "type": "object",
            "additionalProperties": false,
            "required": ["id", "guid", "name", "kind", "inputs", "anchors", "payload", "content_hash"],
            "properties": {
                "id": { "$ref": "#/$defs/NodeId" },
                "guid": { "$ref": "#/$defs/ElementGuid" },
                "name": { "type": "string" },
                "kind": { "$ref": "#/$defs/NodeKind" },
                "inputs": { "type": "array", "items": { "$ref": "#/$defs/NodeId" } },
                "anchors": { "type": "array", "items": { "$ref": "#/$defs/DatumAnchor" } },
                "payload": { "$ref": "#/$defs/NodePayload" },
                "content_hash": { "$ref": "#/$defs/ContentHash" }
            }
        },
        "Command": {
            "oneOf": [
                command_variant("upsert_node", [("node", json!({ "$ref": "#/$defs/PigNode" }))]),
                command_variant("remove_node", [("id", json!({ "$ref": "#/$defs/NodeId" }))]),
                command_variant(
                    "set_payload",
                    [
                        ("id", json!({ "$ref": "#/$defs/NodeId" })),
                        ("payload", json!({ "$ref": "#/$defs/NodePayload" }))
                    ]
                ),
                command_variant(
                    "attach_anchor",
                    [
                        ("id", json!({ "$ref": "#/$defs/NodeId" })),
                        ("anchor", json!({ "$ref": "#/$defs/DatumAnchor" }))
                    ]
                ),
                command_variant(
                    "rehost_orphan",
                    [
                        ("id", json!({ "$ref": "#/$defs/NodeId" })),
                        ("anchor_index", json!({ "type": "integer", "minimum": 0 })),
                        ("new_anchor", json!({ "$ref": "#/$defs/DatumAnchor" }))
                    ]
                ),
                command_variant(
                    "resolve_constraint_conflict",
                    [
                        ("id", json!({ "$ref": "#/$defs/NodeId" })),
                        ("resolution", json!({ "$ref": "#/$defs/ConflictResolution" }))
                    ]
                )
            ]
        }
    })
}

fn wrapper_variant(key: &str, inner_schema: Value) -> Value {
    let mut props = Map::new();
    props.insert(key.to_owned(), inner_schema);
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": [key],
        "properties": Value::Object(props)
    })
}

fn command_variant(op: &str, fields: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
    let iter = fields.into_iter();
    let (lower, _) = iter.size_hint();
    let mut props = Map::new();
    props.insert("op".to_owned(), json!({ "const": op }));
    let mut required = Vec::with_capacity(lower + 1);
    required.push(Value::String("op".to_owned()));
    for (name, schema) in iter {
        props.insert(name.to_owned(), schema);
        required.push(Value::String(name.to_owned()));
    }
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": Value::Array(required),
        "properties": Value::Object(props)
    })
}

const TOOL_CALL_GBNF: &str = r#"root ::= ws tool-call ws

tool-call ::= query-by-bbox
            | query-by-kind
            | get-failing-verifications
            | query-cost-rate
            | query-code-thresholds
            | propose-commands
            | propose-rehost-orphan
            | propose-conflict-resolution

query-by-bbox ::= "{" ws "\"tool\"" ws ":" ws "\"query_by_bbox\"" ws "," ws "\"args\"" ws ":" ws "{" ws "\"min\"" ws ":" ws vec3 ws "," ws "\"max\"" ws ":" ws vec3 ws "," ws "\"limit\"" ws ":" ws uint ws "}" ws "}"

query-by-kind ::= "{" ws "\"tool\"" ws ":" ws "\"query_by_kind\"" ws "," ws "\"args\"" ws ":" ws "{" ws "\"kind\"" ws ":" ws node-kind ws "," ws "\"limit\"" ws ":" ws uint ws "}" ws "}"

get-failing-verifications ::= "{" ws "\"tool\"" ws ":" ws "\"get_failing_verifications\"" ws "," ws "\"args\"" ws ":" ws "{" ws "\"tier\"" ws ":" ws opt-verification-tier ws "}" ws "}"

query-cost-rate ::= "{" ws "\"tool\"" ws ":" ws "\"query_cost_rate\"" ws "," ws "\"args\"" ws ":" ws "{" ws "\"rate_code\"" ws ":" ws string ws "," ws "\"region\"" ws ":" ws string ws "}" ws "}"

query-code-thresholds ::= "{" ws "\"tool\"" ws ":" ws "\"query_code_thresholds\"" ws "," ws "\"args\"" ws ":" ws "{" ws "\"jurisdiction\"" ws ":" ws string ws "," ws "\"purpose_group\"" ws ":" ws purpose-group ws "}" ws "}"

propose-commands ::= "{" ws "\"tool\"" ws ":" ws "\"propose_commands\"" ws "," ws "\"args\"" ws ":" ws "{" ws "\"group_label\"" ws ":" ws string ws "," ws "\"commands\"" ws ":" ws command-list ws "}" ws "}"

propose-rehost-orphan ::= "{" ws "\"tool\"" ws ":" ws "\"propose_rehost_orphan\"" ws "," ws "\"args\"" ws ":" ws "{" ws "\"id\"" ws ":" ws uint ws "," ws "\"anchor_index\"" ws ":" ws uint ws "," ws "\"new_anchor\"" ws ":" ws datum-anchor ws "}" ws "}"

propose-conflict-resolution ::= "{" ws "\"tool\"" ws ":" ws "\"propose_conflict_resolution\"" ws "," ws "\"args\"" ws ":" ws "{" ws "\"id\"" ws ":" ws uint ws "," ws "\"resolution\"" ws ":" ws conflict-resolution ws "}" ws "}"

node-kind ::= "\"Datum\"" | "\"Parameter\"" | "\"SketchConstraint\"" | "\"SolidFeature\"" | "\"Assembly\"" | "\"Opening\"" | "\"Space\""

opt-verification-tier ::= verification-tier | "null"

verification-tier ::= "\"Tier0Sync\"" | "\"Tier1Commit\"" | "\"Tier2Background\""

purpose-group ::= "\"SmallResidential\"" | "\"Institutional\"" | "\"OtherResidential\"" | "\"Office\"" | "\"Shop\"" | "\"Factory\"" | "\"PlaceOfAssembly\"" | "\"StorageAndGeneral\""

conflict-resolution ::= "\"RelaxConstraint\"" | "\"BreakAssociativity\"" | "\"Revert\""

surface-kind ::= "\"Plane\"" | "\"Cylinder\"" | "\"Cone\"" | "\"Sphere\"" | "\"Torus\""

command-list ::= "[" ws command (ws "," ws command)* ws "]"

command ::= cmd-upsert-node
          | cmd-remove-node
          | cmd-set-payload
          | cmd-attach-anchor
          | cmd-rehost-orphan
          | cmd-resolve-conflict

cmd-upsert-node ::= "{" ws "\"op\"" ws ":" ws "\"upsert_node\"" ws "," ws "\"node\"" ws ":" ws pig-node ws "}"

cmd-remove-node ::= "{" ws "\"op\"" ws ":" ws "\"remove_node\"" ws "," ws "\"id\"" ws ":" ws uint ws "}"

cmd-set-payload ::= "{" ws "\"op\"" ws ":" ws "\"set_payload\"" ws "," ws "\"id\"" ws ":" ws uint ws "," ws "\"payload\"" ws ":" ws node-payload ws "}"

cmd-attach-anchor ::= "{" ws "\"op\"" ws ":" ws "\"attach_anchor\"" ws "," ws "\"id\"" ws ":" ws uint ws "," ws "\"anchor\"" ws ":" ws datum-anchor ws "}"

cmd-rehost-orphan ::= "{" ws "\"op\"" ws ":" ws "\"rehost_orphan\"" ws "," ws "\"id\"" ws ":" ws uint ws "," ws "\"anchor_index\"" ws ":" ws uint ws "," ws "\"new_anchor\"" ws ":" ws datum-anchor ws "}"

cmd-resolve-conflict ::= "{" ws "\"op\"" ws ":" ws "\"resolve_constraint_conflict\"" ws "," ws "\"id\"" ws ":" ws uint ws "," ws "\"resolution\"" ws ":" ws conflict-resolution ws "}"

pig-node ::= "{" ws "\"id\"" ws ":" ws uint ws "," ws "\"guid\"" ws ":" ws string ws "," ws "\"name\"" ws ":" ws string ws "," ws "\"kind\"" ws ":" ws node-kind ws "," ws "\"inputs\"" ws ":" ws uint-list ws "," ws "\"anchors\"" ws ":" ws anchor-list ws "," ws "\"payload\"" ws ":" ws node-payload ws "," ws "\"content_hash\"" ws ":" ws content-hash ws "}"

node-payload ::= payload-datum-plane
               | payload-grid-axis
               | payload-level
               | payload-scalar-param
               | payload-box-solid
               | payload-cylinder-solid
               | payload-placement
               | payload-custom-json

payload-datum-plane ::= "{" ws "\"DatumPlane\"" ws ":" ws "{" ws "\"origin\"" ws ":" ws vec3 ws "," ws "\"normal\"" ws ":" ws vec3 ws "}" ws "}"

payload-grid-axis ::= "{" ws "\"GridAxis\"" ws ":" ws "{" ws "\"start\"" ws ":" ws vec2 ws "," ws "\"end\"" ws ":" ws vec2 ws "," ws "\"label\"" ws ":" ws string ws "}" ws "}"

payload-level ::= "{" ws "\"Level\"" ws ":" ws "{" ws "\"elevation_m\"" ws ":" ws number ws "," ws "\"name\"" ws ":" ws string ws "}" ws "}"

payload-scalar-param ::= "{" ws "\"ScalarParam\"" ws ":" ws "{" ws "\"value\"" ws ":" ws number ws "," ws "\"unit\"" ws ":" ws string ws "}" ws "}"

payload-box-solid ::= "{" ws "\"BoxSolid\"" ws ":" ws "{" ws "\"origin\"" ws ":" ws vec3 ws "," ws "\"size\"" ws ":" ws vec3 ws "}" ws "}"

payload-cylinder-solid ::= "{" ws "\"CylinderSolid\"" ws ":" ws "{" ws "\"origin\"" ws ":" ws vec3 ws "," ws "\"axis\"" ws ":" ws vec3 ws "," ws "\"radius\"" ws ":" ws number ws "," ws "\"height\"" ws ":" ws number ws "}" ws "}"

payload-placement ::= "{" ws "\"Placement\"" ws ":" ws "{" ws "\"parent\"" ws ":" ws opt-uint ws "," ws "\"matrix\"" ws ":" ws mat4 ws "}" ws "}"

payload-custom-json ::= "{" ws "\"CustomJson\"" ws ":" ws json-value ws "}"

datum-anchor ::= anchor-grid-line
               | anchor-grid-intersection
               | anchor-level-datum
               | anchor-centerline-param
               | anchor-opening-anchor
               | anchor-face-anchor

anchor-grid-line ::= "{" ws "\"GridLine\"" ws ":" ws "{" ws "\"grid_id\"" ws ":" ws uint ws "," ws "\"offset_m\"" ws ":" ws number ws "}" ws "}"

anchor-grid-intersection ::= "{" ws "\"GridIntersection\"" ws ":" ws "{" ws "\"grid_u\"" ws ":" ws uint ws "," ws "\"grid_v\"" ws ":" ws uint ws "," ws "\"level\"" ws ":" ws uint ws "}" ws "}"

anchor-level-datum ::= "{" ws "\"LevelDatum\"" ws ":" ws "{" ws "\"level_id\"" ws ":" ws uint ws "," ws "\"elevation_offset_m\"" ws ":" ws number ws "}" ws "}"

anchor-centerline-param ::= "{" ws "\"CenterlineParam\"" ws ":" ws "{" ws "\"host_id\"" ws ":" ws uint ws "," ws "\"t\"" ws ":" ws number ws "," ws "\"lateral_offset_m\"" ws ":" ws number ws "}" ws "}"

anchor-opening-anchor ::= "{" ws "\"OpeningAnchor\"" ws ":" ws "{" ws "\"opening_guid\"" ws ":" ws string ws "}" ws "}"

anchor-face-anchor ::= "{" ws "\"FaceAnchor\"" ws ":" ws "{" ws "\"host_id\"" ws ":" ws uint ws "," ws "\"topo_tag\"" ws ":" ws topo-tag ws "," ws "\"fallback_signature\"" ws ":" ws face-signature ws "}" ws "}"

topo-tag ::= "{" ws "\"source\"" ws ":" ws uint ws "," ws "\"index\"" ws ":" ws uint ws "," ws "\"generation\"" ws ":" ws uint ws "}"

face-signature ::= "{" ws "\"kind\"" ws ":" ws surface-kind ws "," ws "\"normal\"" ws ":" ws vec3 ws "," ws "\"centroid\"" ws ":" ws vec3 ws "," ws "\"area\"" ws ":" ws number ws "}"

uint-list ::= "[" ws (uint (ws "," ws uint)*)? ws "]"

anchor-list ::= "[" ws (datum-anchor (ws "," ws datum-anchor)*)? ws "]"

content-hash ::= "[" ws uint (ws "," ws uint)* ws "]"

vec2 ::= "[" ws number ws "," ws number ws "]"

vec3 ::= "[" ws number ws "," ws number ws "," ws number ws "]"

vec4 ::= "[" ws number ws "," ws number ws "," ws number ws "," ws number ws "]"

mat4 ::= "[" ws vec4 ws "," ws vec4 ws "," ws vec4 ws "," ws vec4 ws "]"

opt-uint ::= uint | "null"

json-value ::= json-object | json-array | string | number | "true" | "false" | "null"

json-object ::= "{" ws (string ws ":" ws json-value (ws "," ws string ws ":" ws json-value)*)? ws "}"

json-array ::= "[" ws (json-value (ws "," ws json-value)*)? ws "]"

string ::= "\"" ([^"\\\x00-\x1f] | "\\" (["\\/bfnrt] | "u" [0-9a-fA-F] [0-9a-fA-F] [0-9a-fA-F] [0-9a-fA-F]))* "\""

number ::= ("-"? ([0-9] | [1-9] [0-9]*)) ("." [0-9]+)? ([eE] [+-]? [0-9]+)?

uint ::= "0" | [1-9] [0-9]*

ws ::= [ \t\n\r]*
"#;

/// Returns a GBNF grammar constraining local LLM decoding to valid [`AiToolCall`] JSON objects.
#[inline]
pub const fn tool_gbnf_grammar() -> &'static str {
    TOOL_CALL_GBNF
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use aecr_codes::{JurisdictionId, PurposeGroup};
    use aecr_cost::RegionCode;
    use aecr_pig::{
        Command, ConflictResolution, ContentHash, DatumAnchor, ElementGuid, NodeId, NodeKind,
        NodePayload, PigNode, VerificationTier,
    };

    use super::{
        AiToolCall, MAX_QUERY_LIMIT, McpToolDef, mcp_tool_definitions, parse_tool_call_json,
        tool_gbnf_grammar, tool_json_schema,
    };
    use crate::error::AiError;

    const ALL_TOOL_NAMES: [&str; 8] = [
        "query_by_bbox",
        "query_by_kind",
        "get_failing_verifications",
        "query_cost_rate",
        "query_code_thresholds",
        "propose_commands",
        "propose_rehost_orphan",
        "propose_conflict_resolution",
    ];

    fn sample_box_node() -> PigNode {
        PigNode {
            id: NodeId(10),
            guid: ElementGuid::from_seed(b"ai-schema-box"),
            name: "beam-b1".to_owned(),
            kind: NodeKind::SolidFeature,
            inputs: vec![NodeId(1)],
            anchors: vec![DatumAnchor::LevelDatum {
                level_id: NodeId(1),
                elevation_offset_m: 0.0,
            }],
            payload: NodePayload::BoxSolid {
                origin: [0.0, 0.0, 3.0],
                size: [6.0, 0.3, 0.6],
            },
            content_hash: ContentHash::ZERO,
        }
    }

    #[test]
    fn roundtrips_all_tool_call_variants_and_read_only_flags() -> Result<(), AiError> {
        let cases = vec![
            (
                AiToolCall::QueryByBbox {
                    min: [0.0, 0.0, 0.0],
                    max: [12.0, 8.0, 4.0],
                    limit: 25,
                },
                true,
            ),
            (
                AiToolCall::QueryByKind {
                    kind: NodeKind::SolidFeature,
                    limit: 10,
                },
                true,
            ),
            (
                AiToolCall::GetFailingVerifications {
                    tier: Some(VerificationTier::Tier1Commit),
                },
                true,
            ),
            (AiToolCall::GetFailingVerifications { tier: None }, true),
            (
                AiToolCall::QueryCostRate {
                    rate_code: "ISO-CONC-C25".to_owned(),
                    region: RegionCode::default(),
                },
                true,
            ),
            (
                AiToolCall::QueryCostRate {
                    rate_code: "JKR-CONC-G25".to_owned(),
                    region: RegionCode::new("my-10")?,
                },
                true,
            ),
            (
                AiToolCall::QueryCodeThresholds {
                    jurisdiction: JurisdictionId::iso_baseline(),
                    purpose_group: PurposeGroup::Office,
                },
                true,
            ),
            (
                AiToolCall::QueryCodeThresholds {
                    jurisdiction: JurisdictionId::new("my-sarawak-sbo")?,
                    purpose_group: PurposeGroup::Office,
                },
                true,
            ),
            (
                AiToolCall::ProposeCommands {
                    group_label: "add-beam-b1".to_owned(),
                    commands: vec![
                        Command::UpsertNode {
                            node: sample_box_node(),
                        },
                        Command::RemoveNode { id: NodeId(99) },
                    ],
                },
                false,
            ),
            (
                AiToolCall::ProposeRehostOrphan {
                    id: NodeId(10),
                    anchor_index: 0,
                    new_anchor: DatumAnchor::GridLine {
                        grid_id: NodeId(2),
                        offset_m: 0.25,
                    },
                },
                false,
            ),
            (
                AiToolCall::ProposeConflictResolution {
                    id: NodeId(10),
                    resolution: ConflictResolution::RelaxConstraint,
                },
                false,
            ),
        ];

        for (call, expected_read_only) in cases {
            assert_eq!(call.is_read_only(), expected_read_only);
            let encoded = serde_json::to_string(&call)?;
            assert!(encoded.contains(call.tool_name()));
            let decoded = parse_tool_call_json(&encoded)?;
            assert_eq!(decoded, call);
        }

        assert!(matches!(
            parse_tool_call_json("   "),
            Err(AiError::InvalidToolCall(_))
        ));
        let inverted = serde_json::to_string(&AiToolCall::QueryByBbox {
            min: [5.0, 0.0, 0.0],
            max: [1.0, 4.0, 3.0],
            limit: 10,
        })?;
        assert!(matches!(
            parse_tool_call_json(&inverted),
            Err(AiError::InvalidToolCall(_))
        ));
        let bad_jurisdiction = r#"{"tool":"query_code_thresholds","args":{"jurisdiction":"Bad/Id","purpose_group":"Office"}}"#;
        assert!(matches!(
            parse_tool_call_json(bad_jurisdiction),
            Err(AiError::InvalidToolCall(_))
        ));
        let bad_region =
            r#"{"tool":"query_cost_rate","args":{"rate_code":"ISO-CONC-C25","region":"X"}}"#;
        assert!(parse_tool_call_json(bad_region).is_err());
        Ok(())
    }

    #[test]
    fn json_schema_defines_draft_2020_12_and_all_eight_tools() -> Result<(), AiError> {
        let schema = tool_json_schema();
        assert_eq!(
            schema.get("$schema").and_then(|v| v.as_str()),
            Some("https://json-schema.org/draft/2020-12/schema")
        );
        let one_of = schema
            .get("oneOf")
            .and_then(|v| v.as_array())
            .ok_or_else(|| AiError::InvalidToolCall("missing schema oneOf".to_owned()))?;
        assert_eq!(one_of.len(), ALL_TOOL_NAMES.len());

        let serialized = serde_json::to_string(&schema)?;
        for name in ALL_TOOL_NAMES {
            assert!(serialized.contains(name), "missing tool name {name}");
        }
        assert!(serialized.contains("\"region\""));
        assert!(serialized.contains("\"jurisdiction\""));
        assert!(!serialized.contains("MalaysianState"));
        assert!(!serialized.contains("JurisdictionTrack"));
        assert!(!serialized.contains("PeninsularUbbl"));
        assert!(!serialized.contains("wp_kuala_lumpur"));

        let cost_schema = one_of
            .iter()
            .find(|v| v.get("title").and_then(|t| t.as_str()) == Some("query_cost_rate"))
            .ok_or_else(|| AiError::InvalidToolCall("missing query_cost_rate schema".to_owned()))?;
        assert_eq!(
            cost_schema
                .pointer("/properties/args/properties/region/type")
                .and_then(|v| v.as_str()),
            Some("string")
        );
        let code_schema = one_of
            .iter()
            .find(|v| v.get("title").and_then(|t| t.as_str()) == Some("query_code_thresholds"))
            .ok_or_else(|| {
                AiError::InvalidToolCall("missing query_code_thresholds schema".to_owned())
            })?;
        assert_eq!(
            code_schema
                .pointer("/properties/args/properties/jurisdiction/type")
                .and_then(|v| v.as_str()),
            Some("string")
        );
        assert_eq!(MAX_QUERY_LIMIT, 50);
        Ok(())
    }

    #[test]
    fn mcp_tool_definitions_expose_all_eight_tools_with_input_schema() -> Result<(), AiError> {
        let defs: Vec<McpToolDef> = mcp_tool_definitions();
        assert_eq!(defs.len(), ALL_TOOL_NAMES.len());
        let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ALL_TOOL_NAMES);

        for def in &defs {
            assert!(!def.description.trim().is_empty());
            assert_eq!(
                def.input_schema.get("$schema").and_then(|v| v.as_str()),
                Some("https://json-schema.org/draft/2020-12/schema")
            );
            assert_eq!(
                def.input_schema.get("type").and_then(|v| v.as_str()),
                Some("object")
            );
            assert!(def.input_schema.get("$defs").is_some());
            let json = serde_json::to_value(def)?;
            assert!(json.get("inputSchema").is_some());
            assert!(json.get("input_schema").is_none());
        }
        Ok(())
    }

    #[test]
    fn gbnf_grammar_defines_root_and_resolves_all_nonterminals() {
        let gbnf = tool_gbnf_grammar();
        assert!(!gbnf.trim().is_empty());
        assert!(gbnf.contains("root ::="));
        for name in ALL_TOOL_NAMES {
            assert!(gbnf.contains(name), "missing GBNF tool name {name}");
        }
        assert!(gbnf.contains("\\\"region\\\""));
        assert!(gbnf.contains("\\\"jurisdiction\\\""));
        assert!(!gbnf.contains("malaysian-state"));
        assert!(!gbnf.contains("jurisdiction-track"));

        let mut defined = BTreeSet::new();
        for line in gbnf.lines() {
            if let Some((lhs, _)) = line.split_once("::=") {
                defined.insert(lhs.trim());
            }
        }
        assert!(defined.contains("root"));

        for line in gbnf.lines() {
            let rhs = match line.split_once("::=") {
                Some((_, rhs)) => rhs,
                None => line,
            };
            for token in extract_bare_identifiers(rhs) {
                assert!(
                    defined.contains(token),
                    "undefined GBNF nonterminal '{token}'"
                );
            }
        }
    }

    fn extract_bare_identifiers(rhs: &str) -> Vec<&str> {
        let mut out = Vec::new();
        let bytes = rhs.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'"' => {
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == b'\\' {
                            i += 2;
                        } else if bytes[i] == b'"' {
                            i += 1;
                            break;
                        } else {
                            i += 1;
                        }
                    }
                }
                b'[' => {
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == b'\\' {
                            i += 2;
                        } else if bytes[i] == b']' {
                            i += 1;
                            break;
                        } else {
                            i += 1;
                        }
                    }
                }
                b'a'..=b'z' => {
                    let start = i;
                    while i < bytes.len()
                        && (bytes[i].is_ascii_lowercase()
                            || bytes[i].is_ascii_digit()
                            || bytes[i] == b'-')
                    {
                        i += 1;
                    }
                    out.push(&rhs[start..i]);
                }
                _ => i += 1,
            }
        }
        out
    }
}
