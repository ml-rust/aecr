//! In-process `"aec"` AXP capability provider exposing all 14 baseline BIM capabilities
//! plus 10 extended capabilities (`aec.render_plan_view`, `aec.render_still`,
//! `aec.batch_mutate`, `aec.place_family`, `aec.audit_model`, `aec.set_camera`,
//! `aec.undo`, `aec.redo`, `aec.list_workspace_files`, `aec.validate_ids`).

use std::io::{Cursor, Read as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use aecr::coordination::ClashStatus;
use aecr::{IfcExportConfig, export_pig_to_ifc};
use aecr_ai::DiffReviewStatus;
use aecr_civil::SewerCodePreset;
use aecr_cost::format_minor_units;
use aecr_pig::{Command, NodeId, NodeKind, NodePayload, PigNode, PigSnapshot, VerificationState};
use axp_core::{
    Error as AxpError, HostStateStore, InProcessOutput, InProcessProvider, Provider,
    RuntimeCapability,
};
use axp_proto::{ApprovalDecision, CapabilityAnnotations};
use bytes::Bytes;
use ifcr::ids::{
    FacetKind, IdsEvalConfig, IdsLimits, IdsStatus, parse_ids_reader, validate_ids_reader,
};
use ifcr::step::ScanLimits;
use serde_json::{Value, json};

use crate::engine::{BimSessionEngine, CameraCommand, make_node};
use crate::error::AecrAxpError;
use crate::plan_render::{
    PlanRenderOptions, StillRenderOptions, render_plan_png, render_plan_svg, render_still_png,
    render_still_svg,
};
use crate::review::run_full_model_audit;
use crate::workflows::{
    BatchMutateRequest, FamilyKind, MAX_WORKSPACE_FILES, PlaceFamilyRequest, analyze_sewerage,
    batch_mutate, export_boq_csv, list_workspace_files_in_root, lookup_material, place_family,
};

/// Canonical list of all 24 capability names exposed by the in-process `"aec"` provider.
pub const AEC_CAPABILITY_NAMES: &[&str] = &[
    // 14 baseline capabilities
    "aec.query_elements",
    "aec.get_element_details",
    "aec.get_failing_verifications",
    "aec.get_cost_summary",
    "aec.list_clashes",
    "aec.get_timeliner_status",
    "aec.get_thermal_summary",
    "aec.lookup_material",
    "aec.analyze_sewerage",
    "aec.export_boq_csv",
    "aec.propose_add_wall",
    "aec.propose_resize_member",
    "aec.propose_add_beam",
    "aec.stage_spatial_diff_commit",
    // 10 extended capabilities
    "aec.render_plan_view",
    "aec.render_still",
    "aec.batch_mutate",
    "aec.place_family",
    "aec.audit_model",
    "aec.set_camera",
    "aec.undo",
    "aec.redo",
    "aec.list_workspace_files",
    "aec.validate_ids",
];

/// Canonical list of all 15 read-only capability names exposed by `"aec"`.
pub const READ_ONLY_AEC_CAPABILITY_NAMES: &[&str] = &[
    "aec.query_elements",
    "aec.get_element_details",
    "aec.get_failing_verifications",
    "aec.get_cost_summary",
    "aec.list_clashes",
    "aec.get_timeliner_status",
    "aec.get_thermal_summary",
    "aec.lookup_material",
    "aec.analyze_sewerage",
    "aec.export_boq_csv",
    "aec.render_plan_view",
    "aec.render_still",
    "aec.audit_model",
    "aec.list_workspace_files",
    "aec.validate_ids",
];

const MAX_IDS_FAILURES_PER_SPEC: usize = 200;

enum IdsInputSource {
    InlineXml(String),
    WorkspaceFile { root: PathBuf, rel_path: String },
}

enum IdsIfcSource {
    Loaded(Arc<[u8]>),
    PigExport {
        project_name: String,
        snapshot: Box<PigSnapshot>,
    },
}

fn validate_ids_path_in_workspace(root: &Path, ids_path: &str) -> Result<PathBuf, AecrAxpError> {
    let trimmed = ids_path.trim();
    if trimmed.is_empty() {
        return Err(AecrAxpError::InvalidInput(
            "parameter `ids_path` must not be empty".to_owned(),
        ));
    }
    if Path::new(trimmed).is_absolute() {
        return Err(AecrAxpError::Filesystem(format!(
            "path `{trimmed}` must be relative to workspace root"
        )));
    }
    let canon_root = std::fs::canonicalize(root).map_err(|err| {
        AecrAxpError::Filesystem(format!(
            "cannot canonicalize workspace root `{}`: {err}",
            root.display()
        ))
    })?;
    let candidate = canon_root.join(trimmed);
    let canon_target = std::fs::canonicalize(&candidate).map_err(|err| {
        AecrAxpError::Filesystem(format!(
            "cannot access IDS file `{trimmed}` inside workspace: {err}"
        ))
    })?;
    if !canon_target.starts_with(&canon_root) {
        return Err(AecrAxpError::Filesystem(format!(
            "path `{trimmed}` escapes workspace root via traversal or symlink"
        )));
    }
    let meta = std::fs::metadata(&canon_target).map_err(|err| {
        AecrAxpError::Filesystem(format!("cannot inspect IDS file `{trimmed}`: {err}"))
    })?;
    if !meta.is_file() {
        return Err(AecrAxpError::Filesystem(format!(
            "IDS path `{trimmed}` is not a regular file"
        )));
    }
    Ok(canon_target)
}

fn execute_validate_ids_blocking(
    ids_input: IdsInputSource,
    ifc_source: IdsIfcSource,
    eval_cfg: IdsEvalConfig,
) -> Result<Value, AecrAxpError> {
    let ids_limits = IdsLimits::default();
    let doc = match ids_input {
        IdsInputSource::InlineXml(xml) => {
            let mut cursor = Cursor::new(xml.as_bytes());
            parse_ids_reader(&mut cursor, &ids_limits)?
        }
        IdsInputSource::WorkspaceFile { root, rel_path } => {
            let canon_path = validate_ids_path_in_workspace(&root, &rel_path)?;
            let file = std::fs::File::open(&canon_path).map_err(|err| {
                AecrAxpError::Filesystem(format!("cannot open IDS file `{rel_path}`: {err}"))
            })?;
            let max_read =
                u64::try_from(ids_limits.max_xml_bytes.saturating_add(1)).unwrap_or(u64::MAX);
            let mut bounded = file.take(max_read);
            parse_ids_reader(&mut bounded, &ids_limits)?
        }
    };

    let scan_limits = ScanLimits::default();
    let (source, report) = match ifc_source {
        IdsIfcSource::Loaded(bytes) => {
            let mut cursor = Cursor::new(bytes.as_ref());
            let rep = validate_ids_reader(&mut cursor, &doc, &scan_limits, &eval_cfg)?;
            ("loaded_ifc", rep)
        }
        IdsIfcSource::PigExport {
            project_name,
            snapshot,
        } => {
            let export_cfg = IfcExportConfig {
                project_name,
                ..IfcExportConfig::default()
            };
            let step_text = export_pig_to_ifc(&snapshot, &export_cfg)?;
            let mut cursor = Cursor::new(step_text.as_bytes());
            let rep = validate_ids_reader(&mut cursor, &doc, &scan_limits, &eval_cfg)?;
            ("pig_export", rep)
        }
    };

    let status_str = match report.status {
        IdsStatus::Pass => "pass",
        IdsStatus::Fail => "fail",
    };
    let passed_specs = report
        .specifications
        .iter()
        .filter(|s| s.status == IdsStatus::Pass)
        .count();
    let failed_specs = report.specifications.len().saturating_sub(passed_specs);

    let specifications: Vec<Value> = report
        .specifications
        .iter()
        .map(|spec| {
            let total_failures = spec.failures.len();
            let failures_truncated = total_failures > MAX_IDS_FAILURES_PER_SPEC;
            let failures: Vec<Value> = spec
                .failures
                .iter()
                .take(MAX_IDS_FAILURES_PER_SPEC)
                .map(|failure| {
                    let kind = match failure.kind {
                        FacetKind::Entity => "entity",
                        FacetKind::Attribute => "attribute",
                        FacetKind::Property => "property",
                        FacetKind::PartOf => "part_of",
                        FacetKind::SpecificationCardinality => "specification_cardinality",
                    };
                    json!({
                        "entity_id": failure.entity_id,
                        "entity_type": failure.entity_type,
                        "kind": kind,
                        "reason": failure.reason,
                    })
                })
                .collect();
            json!({
                "name": spec.name,
                "identifier": spec.identifier,
                "status": match spec.status {
                    IdsStatus::Pass => "pass",
                    IdsStatus::Fail => "fail",
                },
                "applicable_count": spec.applicable_count,
                "passed_count": spec.passed_count,
                "failed_count": spec.failed_count,
                "total_failures": total_failures,
                "failures_truncated": failures_truncated,
                "failures": failures,
            })
        })
        .collect();

    Ok(json!({
        "source": source,
        "status": status_str,
        "ids_title": doc.info.title,
        "spec_count": report.specifications.len(),
        "passed_specs": passed_specs,
        "failed_specs": failed_specs,
        "specifications": specifications,
    }))
}

/// Returns `RuntimeCapability::Tool(...)` grants for every `"aec"` in-process capability.
#[must_use]
pub fn all_aec_capabilities() -> Vec<RuntimeCapability> {
    AEC_CAPABILITY_NAMES
        .iter()
        .map(|name| RuntimeCapability::Tool((*name).to_owned()))
        .collect()
}

/// Returns `RuntimeCapability::Tool(...)` grants for only read-only `"aec"` capabilities.
#[must_use]
pub fn read_only_aec_capabilities() -> Vec<RuntimeCapability> {
    READ_ONLY_AEC_CAPABILITY_NAMES
        .iter()
        .map(|name| RuntimeCapability::Tool((*name).to_owned()))
        .collect()
}

fn read_only_annotations() -> Option<CapabilityAnnotations> {
    Some(CapabilityAnnotations {
        read_only: true,
        destructive: false,
        idempotent: true,
        requires_approval: false,
    })
}

fn mutating_annotations(idempotent: bool) -> Option<CapabilityAnnotations> {
    Some(CapabilityAnnotations {
        read_only: false,
        destructive: false,
        idempotent,
        requires_approval: false,
    })
}

fn approval_mutating_annotations() -> Option<CapabilityAnnotations> {
    Some(CapabilityAnnotations {
        read_only: false,
        destructive: true,
        idempotent: false,
        requires_approval: true,
    })
}

fn empty_object_schema() -> Value {
    json!({
        "type": "object",
        "properties": {},
        "additionalProperties": false
    })
}

fn check_not_cancelled(token: &axp_core::CancellationToken) -> Result<(), AxpError> {
    if token.is_cancelled() {
        Err(AxpError::JobCancelled)
    } else {
        Ok(())
    }
}

fn required_string<'a>(params: &'a Value, field: &str) -> Result<&'a str, AxpError> {
    params
        .get(field)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| AxpError::InvalidParams {
            reason: format!("missing or empty string parameter `{field}`"),
        })
}

fn required_u64(params: &Value, field: &str) -> Result<u64, AxpError> {
    params
        .get(field)
        .and_then(Value::as_u64)
        .ok_or_else(|| AxpError::InvalidParams {
            reason: format!("missing or invalid unsigned integer parameter `{field}`"),
        })
}

fn optional_f64(params: &Value, field: &str) -> Option<f64> {
    params
        .get(field)
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
}

fn parse_vec3(params: &Value, field: &str, default: [f64; 3]) -> Result<[f64; 3], AxpError> {
    let Some(raw) = params.get(field) else {
        return Ok(default);
    };
    let arr = raw.as_array().ok_or_else(|| AxpError::InvalidParams {
        reason: format!("parameter `{field}` must be a 3-element numeric array"),
    })?;
    if arr.len() != 3 {
        return Err(AxpError::InvalidParams {
            reason: format!("parameter `{field}` must contain exactly 3 numbers"),
        });
    }
    let mut out = [0.0_f64; 3];
    for (idx, item) in arr.iter().enumerate() {
        let val = item.as_f64().ok_or_else(|| AxpError::InvalidParams {
            reason: format!("parameter `{field}[{idx}]` must be a finite number"),
        })?;
        if !val.is_finite() {
            return Err(AxpError::InvalidParams {
                reason: format!("parameter `{field}[{idx}]` must be finite"),
            });
        }
        out[idx] = val;
    }
    Ok(out)
}

fn node_summary_json(node: &PigNode) -> Value {
    let geometry = match &node.payload {
        NodePayload::BoxSolid { origin, size } => json!({
            "type": "BoxSolid",
            "origin_m": origin,
            "size_m": size,
            "volume_m3": (size[0] * size[1] * size[2]).abs(),
        }),
        NodePayload::Level { elevation_m, name } => json!({
            "type": "Level",
            "elevation_m": elevation_m,
            "level_name": name,
        }),
        NodePayload::GridAxis { start, end, label } => json!({
            "type": "GridAxis",
            "start_m": start,
            "end_m": end,
            "label": label,
        }),
        NodePayload::ScalarParam { value, unit } => json!({
            "type": "ScalarParam",
            "value": value,
            "unit": unit,
        }),
        other => json!({
            "type": format!("{other:?}").split('{').next().unwrap_or("Other").trim(),
        }),
    };
    json!({
        "id": node.id.0,
        "name": node.name,
        "kind": format!("{:?}", node.kind),
        "input_count": node.inputs.len(),
        "geometry": geometry,
    })
}

/// Builds the in-process `"aec"` [`Provider`] wired to `engine` and `state_store`.
pub fn build_aec_provider(
    engine: Arc<BimSessionEngine>,
    state_store: HostStateStore,
) -> Result<Arc<dyn Provider>, AecrAxpError> {
    build_aec_provider_filtered(engine, state_store, false)
}

/// Builds the in-process `"aec"` [`Provider`] wired to `engine` and `state_store`,
/// registering only read-only capabilities when `read_only` is `true`.
pub fn build_aec_provider_filtered(
    engine: Arc<BimSessionEngine>,
    state_store: HostStateStore,
    read_only: bool,
) -> Result<Arc<dyn Provider>, AecrAxpError> {
    let mut builder = InProcessProvider::builder("aec");

    // 1. aec.query_elements
    {
        let eng = Arc::clone(&engine);
        builder = builder.capability_with_meta(
            "aec.query_elements",
            "Search model elements by optional category kind, name substring, or result limit",
            "aec.query_elements(kind?: string, name_contains?: string, limit?: integer): ElementList",
            json!({
                "type": "object",
                "properties": {
                    "kind": { "type": "string" },
                    "name_contains": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500 }
                },
                "additionalProperties": false
            }),
            None,
            read_only_annotations(),
            move |params, ctx| {
                let eng = Arc::clone(&eng);
                let params_owned = params.clone();
                Box::pin(async move {
                    check_not_cancelled(&ctx.cancel_token)?;
                    let kind_filter = params_owned
                        .get("kind")
                        .and_then(Value::as_str)
                        .map(str::to_ascii_lowercase);
                    let name_filter = params_owned
                        .get("name_contains")
                        .and_then(Value::as_str)
                        .map(str::to_ascii_lowercase);
                    let limit = usize::try_from(
                        params_owned
                            .get("limit")
                            .and_then(Value::as_u64)
                            .unwrap_or(50),
                    )
                    .unwrap_or(50);

                    let (total_matched, elements) = eng.read_world(|w| {
                        let nodes = w.bus.graph().nodes();
                        let mut total = 0usize;
                        let mut limited = Vec::with_capacity(limit.min(nodes.len()));
                        for node in nodes.values() {
                            let kind_ok = kind_filter.as_ref().is_none_or(|k| {
                                format!("{:?}", node.kind).to_ascii_lowercase().contains(k)
                            });
                            let name_ok = name_filter
                                .as_ref()
                                .is_none_or(|n| node.name.to_ascii_lowercase().contains(n));
                            if kind_ok && name_ok {
                                total += 1;
                                if limited.len() < limit {
                                    limited.push(node_summary_json(node));
                                }
                            }
                        }
                        (total, limited)
                    });
                    InProcessOutput::json(&json!({
                        "total_matched": total_matched,
                        "returned": elements.len(),
                        "elements": elements,
                    }))
                })
            },
        );
    }

    // 2. aec.get_element_details
    {
        let eng = Arc::clone(&engine);
        builder = builder.capability_with_meta(
            "aec.get_element_details",
            "Inspect geometry, dependencies, hash, and selection status for one model node",
            "aec.get_element_details(node_id: integer): ElementDetails",
            json!({
                "type": "object",
                "properties": {
                    "node_id": { "type": "integer", "minimum": 1 }
                },
                "required": ["node_id"],
                "additionalProperties": false
            }),
            None,
            read_only_annotations(),
            move |params, ctx| {
                let eng = Arc::clone(&eng);
                let params_owned = params.clone();
                Box::pin(async move {
                    check_not_cancelled(&ctx.cancel_token)?;
                    let raw_id = required_u64(&params_owned, "node_id")?;
                    let payload = eng.read_world(|w| -> Result<Value, AxpError> {
                        let node = w.bus.graph().get(NodeId(raw_id)).ok_or_else(|| {
                            AxpError::InvalidParams {
                                reason: format!("node {raw_id} not found in active PIG graph"),
                            }
                        })?;
                        let raw_id_str = raw_id.to_string();
                        let selected = w.selected_ids.iter().any(|s| s == &raw_id_str);
                        let inputs: Vec<u64> = node.inputs.iter().map(|id| id.0).collect();
                        Ok(json!({
                            "element": node_summary_json(node),
                            "selected": selected,
                            "inputs": inputs,
                            "content_hash": format!("{:?}", node.content_hash),
                        }))
                    })?;
                    InProcessOutput::json(&payload)
                })
            },
        );
    }

    // 3. aec.get_failing_verifications
    {
        let eng = Arc::clone(&engine);
        builder = builder.capability_with_meta(
            "aec.get_failing_verifications",
            "List failing structural, geometric, or regulatory verification diagnostics",
            "aec.get_failing_verifications(): FailingVerificationReport",
            empty_object_schema(),
            None,
            read_only_annotations(),
            move |_params, ctx| {
                let eng = Arc::clone(&eng);
                Box::pin(async move {
                    check_not_cancelled(&ctx.cancel_token)?;
                    let payload = eng.read_world(|w| {
                        let mut findings = Vec::new();
                        for (kind, entry) in w.verification.records() {
                            for diag in &entry.diagnostics {
                                findings.push(json!({
                                    "check_kind": format!("{kind:?}"),
                                    "state": format!("{:?}", entry.state),
                                    "node_id": diag.node.map(|n| n.0),
                                    "code": diag.code,
                                    "message": diag.message,
                                    "severity": format!("{:?}", diag.severity),
                                }));
                            }
                        }
                        let failed_checks = w
                            .verification
                            .records()
                            .values()
                            .filter(|e| matches!(e.state, VerificationState::FreshFail))
                            .count();
                        json!({
                            "failed_check_count": failed_checks,
                            "diagnostic_count": findings.len(),
                            "diagnostics": findings,
                        })
                    });
                    InProcessOutput::json(&payload)
                })
            },
        );
    }

    // 4. aec.get_cost_summary
    {
        let eng = Arc::clone(&engine);
        builder = builder.capability_with_meta(
            "aec.get_cost_summary",
            "Return compiled 5D Bill of Quantities totals, currency, and line items",
            "aec.get_cost_summary(): CostSummary",
            empty_object_schema(),
            None,
            read_only_annotations(),
            move |_params, ctx| {
                let eng = Arc::clone(&eng);
                Box::pin(async move {
                    check_not_cancelled(&ctx.cancel_token)?;
                    let payload = eng.read_world(|w| match &w.boq {
                        Some(doc) => {
                            let lines: Vec<Value> = doc
                                .lines
                                .iter()
                                .map(|line| {
                                    json!({
                                        "item_no": line.item_no,
                                        "rate_code": line.rate_code,
                                        "description": line.description,
                                        "net_qty": line.net_qty,
                                        "unit": format!("{:?}", line.unit),
                                        "amount_minor": line.amount_minor,
                                        "amount_formatted": format_minor_units(line.amount_minor, &doc.currency),
                                    })
                                })
                                .collect();
                            json!({
                                "project": doc.project_name,
                                "currency": doc.currency.0,
                                "region": doc.region.as_str(),
                                "total_minor": doc.total_minor,
                                "total_formatted": doc.total_formatted(),
                                "line_count": doc.lines.len(),
                                "lines": lines,
                            })
                        }
                        None => json!({
                            "project": w.project_title,
                            "currency": w.rate_book.currency.0,
                            "region": w.region.as_str(),
                            "total_minor": 0,
                            "total_formatted": "0.00",
                            "line_count": 0,
                            "lines": [],
                        }),
                    });
                    InProcessOutput::json(&payload)
                })
            },
        );
    }

    // 5. aec.list_clashes
    {
        let eng = Arc::clone(&engine);
        builder = builder.capability_with_meta(
            "aec.list_clashes",
            "List active multi-discipline coordination clashes with clearance and status",
            "aec.list_clashes(only_open?: boolean): ClashList",
            json!({
                "type": "object",
                "properties": {
                    "only_open": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
            None,
            read_only_annotations(),
            move |params, ctx| {
                let eng = Arc::clone(&eng);
                let only_open = params
                    .get("only_open")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                Box::pin(async move {
                    check_not_cancelled(&ctx.cancel_token)?;
                    let payload = eng.read_world(|w| {
                        let clashes: Vec<Value> = w
                            .clash_session
                            .clashes()
                            .iter()
                            .filter(|rec| !only_open || matches!(rec.status, ClashStatus::Active))
                            .map(|rec| {
                                json!({
                                    "id": rec.id,
                                    "status": format!("{:?}", rec.status),
                                    "kind": format!("{:?}", rec.kind),
                                    "clash_point_m": rec.clash_point,
                                })
                            })
                            .collect();
                        json!({
                            "total_clashes": w.clash_session.clashes().len(),
                            "returned": clashes.len(),
                            "clashes": clashes,
                        })
                    });
                    InProcessOutput::json(&payload)
                })
            },
        );
    }

    // 6. aec.get_timeliner_status
    {
        let eng = Arc::clone(&engine);
        builder = builder.capability_with_meta(
            "aec.get_timeliner_status",
            "Read active 4D construction schedule day, duration, and task summary",
            "aec.get_timeliner_status(): TimeLinerStatus",
            empty_object_schema(),
            None,
            read_only_annotations(),
            move |_params, ctx| {
                let eng = Arc::clone(&eng);
                Box::pin(async move {
                    check_not_cancelled(&ctx.cancel_token)?;
                    InProcessOutput::json(&eng.state_timeliner_status())
                })
            },
        );
    }

    // 7. aec.get_thermal_summary
    {
        let eng = Arc::clone(&engine);
        builder = builder.capability_with_meta(
            "aec.get_thermal_summary",
            "Compute deterministic envelope surface area, wall-to-floor ratio, and baseline OTTV/cooling estimate",
            "aec.get_thermal_summary(): ThermalSummary",
            empty_object_schema(),
            None,
            read_only_annotations(),
            move |_params, ctx| {
                let eng = Arc::clone(&eng);
                Box::pin(async move {
                    check_not_cancelled(&ctx.cancel_token)?;
                    let payload = eng.read_world(|w| {
                        let mut wall_area_m2 = 0.0_f64;
                        let mut opening_area_m2 = 0.0_f64;
                        let mut floor_area_m2 = 0.0_f64;
                        for node in w.bus.graph().nodes().values() {
                            if let NodePayload::BoxSolid { size, .. } = node.payload {
                                let name_lc = node.name.to_ascii_lowercase();
                                if matches!(node.kind, NodeKind::Opening) {
                                    opening_area_m2 += size[0].max(size[1]).abs() * size[2].abs();
                                } else if name_lc.contains("slab") {
                                    floor_area_m2 += (size[0] * size[1]).abs();
                                } else if name_lc.contains("wall") {
                                    wall_area_m2 += size[0].max(size[1]).abs() * size[2].abs();
                                }
                            }
                        }
                        let gross_facade = (wall_area_m2 + opening_area_m2).max(1.0);
                        let wwr = (opening_area_m2 / gross_facade).clamp(0.0, 0.95);
                        let overall_ottv = 18.0 + 52.0 * wwr;
                        let max_ottv = 50.0;
                        let peak_cooling_kw = (floor_area_m2.max(10.0) * 0.085) + overall_ottv * 0.15;
                        json!({
                            "overall_ottv_w_m2": overall_ottv,
                            "max_ottv_w_m2": max_ottv,
                            "overall_wwr": wwr,
                            "wall_area_m2": wall_area_m2,
                            "opening_area_m2": opening_area_m2,
                            "floor_area_m2": floor_area_m2,
                            "peak_cooling_kw": peak_cooling_kw,
                            "code_compliant": overall_ottv <= max_ottv,
                        })
                    });
                    InProcessOutput::json(&payload)
                })
            },
        );
    }

    // 8. aec.lookup_material
    {
        builder = builder.capability_with_meta(
            "aec.lookup_material",
            "Resolve EC2/EC3 BIM grade or preset ID to density, stiffness, PBR color, and embodied carbon",
            "aec.lookup_material(grade_or_id: string, volume_m3?: number): MaterialCard",
            json!({
                "type": "object",
                "properties": {
                    "grade_or_id": { "type": "string", "minLength": 1 },
                    "volume_m3": { "type": "number", "exclusiveMinimum": 0.0 }
                },
                "required": ["grade_or_id"],
                "additionalProperties": false
            }),
            None,
            read_only_annotations(),
            move |params, ctx| {
                let params_owned = params.clone();
                Box::pin(async move {
                    check_not_cancelled(&ctx.cancel_token)?;
                    let grade_or_id = required_string(&params_owned, "grade_or_id")?;
                    let volume_m3 = optional_f64(&params_owned, "volume_m3").unwrap_or(1.0);
                    let card = lookup_material(grade_or_id, volume_m3)
                        .map_err(|err| err.into_axp_error())?;
                    InProcessOutput::json(&card)
                })
            },
        );
    }

    // 9. aec.analyze_sewerage
    {
        let eng = Arc::clone(&engine);
        let store = state_store.clone();
        builder = builder.capability_with_meta(
            "aec.analyze_sewerage",
            "Evaluate sanitary gravity sewer hydraulics, backdrops, and terminal pump station under global design codes",
            "aec.analyze_sewerage(code?: \"en_752\" | \"ten_states_us\" | \"msig_vol3\"): SewerageAnalysis",
            json!({
                "type": "object",
                "properties": {
                    "code": {
                        "type": "string",
                        "enum": ["en_752", "ten_states_us", "msig_vol3"]
                    }
                },
                "additionalProperties": false
            }),
            None,
            read_only_annotations(),
            move |params, ctx| {
                let eng = Arc::clone(&eng);
                let store = store.clone();
                let code_param = params
                    .get("code")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                Box::pin(async move {
                    check_not_cancelled(&ctx.cancel_token)?;
                    let preset = match code_param {
                        Some(raw) => SewerCodePreset::parse_slug(&raw).ok_or_else(|| {
                            AxpError::InvalidParams {
                                reason: format!(
                                    "unsupported sewerage code '{raw}'; expected en_752, ten_states_us, or msig_vol3"
                                ),
                            }
                        })?,
                        None => eng.read_world(|w| w.sewer_code_preset),
                    };
                    let (network_report, pumping_station_report, summary) =
                        analyze_sewerage(preset).map_err(|err| err.into_axp_error())?;
                    if !read_only && !ctx.dry_run {
                        eng.write_world(|w| {
                            w.sewer_code_preset = preset;
                            w.sewerage_summary = Some(summary.clone());
                        });
                        eng.sync_state_store(&store);
                    }
                    InProcessOutput::json(&json!({
                        "code_slug": preset.slug(),
                        "code_name": network_report.code_name,
                        "total_pe": network_report.total_pe,
                        "outfall_pwwf_ls": network_report.outfall_pwwf_m3s * 1_000.0,
                        "passes_all_checks": summary.passes_all_checks,
                        "summary": summary,
                        "network_report": network_report,
                        "pumping_station_report": pumping_station_report,
                    }))
                })
            },
        );
    }

    // 10. aec.export_boq_csv
    {
        let eng = Arc::clone(&engine);
        builder = builder.capability_with_meta(
            "aec.export_boq_csv",
            "Generate detailed 5D takeoff CSV and emit a content-addressed AXP artifact",
            "aec.export_boq_csv(): ArtifactExportResult",
            empty_object_schema(),
            None,
            read_only_annotations(),
            move |_params, ctx| {
                let eng = Arc::clone(&eng);
                Box::pin(async move {
                    check_not_cancelled(&ctx.cancel_token)?;
                    let (csv_text, row_count) = export_boq_csv(&eng);
                    let emitter = ctx.emitter.ok_or_else(|| AxpError::JobSpawn {
                        reason: "CSV artifact export requires an active job emitter".to_owned(),
                    })?;
                    let meta = emitter.emit_artifact("text/csv", Bytes::from(csv_text))?;
                    InProcessOutput::json(&json!({
                        "artifact_id": meta.id,
                        "media_type": meta.media_type,
                        "byte_len": meta.byte_len,
                        "row_count": row_count,
                    }))
                })
            },
        );
    }

    if !read_only {
        // 11. aec.propose_add_wall
        {
            let eng = Arc::clone(&engine);
            let store = state_store.clone();
            builder = builder.capability_with_meta(
            "aec.propose_add_wall",
            "Stage a proposed parametric wall solid into the Spatial Diff review session",
            "aec.propose_add_wall(name: string, origin_m?: number[3], size_m?: number[3]): ProposalOutcome",
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "origin_m": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3 },
                    "size_m": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3 }
                },
                "required": ["name"],
                "additionalProperties": false
            }),
            None,
            mutating_annotations(false),
            move |params, ctx| {
                let eng = Arc::clone(&eng);
                let store = store.clone();
                let params_owned = params.clone();
                Box::pin(async move {
                    check_not_cancelled(&ctx.cancel_token)?;
                    let name = required_string(&params_owned, "name")?.to_owned();
                    let origin = parse_vec3(&params_owned, "origin_m", [17.75, 0.20, 0.0])?;
                    let size = parse_vec3(&params_owned, "size_m", [0.25, 5.60, 3.60])?;
                    if size.iter().any(|v| *v <= 0.0) {
                        return Err(AxpError::InvalidParams {
                            reason: "wall `size_m` dimensions must all be positive".to_owned(),
                        });
                    }
                    let rev_before = eng.revision_tag();
                    let (new_id, group_id) = eng.write_world(|w| -> Result<(NodeId, Option<u64>), AxpError> {
                        let new_id = w.next_free_node_id();
                        if ctx.dry_run {
                            return Ok((new_id, None));
                        }
                        let cmd = Command::UpsertNode {
                            node: make_node(
                                new_id.0,
                                name.clone(),
                                NodeKind::SolidFeature,
                                Vec::new(),
                                NodePayload::BoxSolid { origin, size },
                            ),
                        };
                        let gid = w
                            .diff_session
                            .stage_commands(
                                format!("Add {name}"),
                                vec![cmd],
                                &w.bus,
                                Some(&w.rate_book),
                                Some(&w.region),
                            )
                            .map_err(|err| AxpError::JobSpawn {
                                reason: err.to_string(),
                            })?
                            .id;
                        Ok((new_id, Some(gid)))
                    })?;

                    if ctx.dry_run {
                        return InProcessOutput::json(&json!({
                            "dry_run": true,
                            "proposed_node_id": new_id.0,
                            "name": name,
                            "origin_m": origin,
                            "size_m": size,
                            "volume_m3": size[0] * size[1] * size[2],
                            "current_revision": rev_before,
                        }));
                    }
                    let rev_after = eng.revision_tag();
                    eng.sync_state_store(&store);
                    let gid = group_id.unwrap_or(0);
                    let payload = json!({
                        "dry_run": false,
                        "staged_group_id": gid,
                        "proposed_node_id": new_id.0,
                        "name": name,
                        "status": "Pending",
                        "revision": rev_after,
                    });
                    Ok(InProcessOutput::json(&payload)?
                        .with_revision(rev_after)
                        .with_undo_token(format!("undo-diff-group-{gid}")))
                })
            },
        );
        }

        // 12. aec.propose_resize_member
        {
            let eng = Arc::clone(&engine);
            let store = state_store.clone();
            builder = builder.capability_with_meta(
            "aec.propose_resize_member",
            "Stage a cross-section resize for an existing structural box solid element",
            "aec.propose_resize_member(node_id: integer, width_m: number, depth_m: number): ProposalOutcome",
            json!({
                "type": "object",
                "properties": {
                    "node_id": { "type": "integer", "minimum": 1 },
                    "width_m": { "type": "number", "exclusiveMinimum": 0 },
                    "depth_m": { "type": "number", "exclusiveMinimum": 0 }
                },
                "required": ["node_id", "width_m", "depth_m"],
                "additionalProperties": false
            }),
            None,
            mutating_annotations(true),
            move |params, ctx| {
                let eng = Arc::clone(&eng);
                let store = store.clone();
                let params_owned = params.clone();
                Box::pin(async move {
                    check_not_cancelled(&ctx.cancel_token)?;
                    let raw_id = required_u64(&params_owned, "node_id")?;
                    let width_m = optional_f64(&params_owned, "width_m").ok_or_else(|| {
                        AxpError::InvalidParams {
                            reason: "missing or invalid `width_m`".to_owned(),
                        }
                    })?;
                    let depth_m = optional_f64(&params_owned, "depth_m").ok_or_else(|| {
                        AxpError::InvalidParams {
                            reason: "missing or invalid `depth_m`".to_owned(),
                        }
                    })?;
                    if width_m <= 0.0 || depth_m <= 0.0 {
                        return Err(AxpError::InvalidParams {
                            reason: "`width_m` and `depth_m` must be positive".to_owned(),
                        });
                    }
                    let rev_before = eng.revision_tag();
                    struct ResizeResult {
                        name: String,
                        old_size: [f64; 3],
                        new_size: [f64; 3],
                        group_id: Option<u64>,
                    }
                    let res = eng.write_world(|w| -> Result<ResizeResult, AxpError> {
                        let existing = w
                            .bus
                            .graph()
                            .get(NodeId(raw_id))
                            .cloned()
                            .ok_or_else(|| AxpError::InvalidParams {
                                reason: format!("node {raw_id} not found"),
                            })?;
                        let NodePayload::BoxSolid { origin, size } = existing.payload else {
                            return Err(AxpError::InvalidParams {
                                reason: format!("node {raw_id} is not a resizable BoxSolid"),
                            });
                        };
                        let new_size = [width_m, depth_m, size[2]];
                        if ctx.dry_run {
                            return Ok(ResizeResult {
                                name: existing.name,
                                old_size: size,
                                new_size,
                                group_id: None,
                            });
                        }
                        let mut updated = existing.clone();
                        updated.payload = NodePayload::BoxSolid {
                            origin,
                            size: new_size,
                        };
                        let gid = w
                            .diff_session
                            .stage_commands(
                                format!("Resize {} to {:.2}x{:.2} m", existing.name, width_m, depth_m),
                                vec![Command::UpsertNode { node: updated }],
                                &w.bus,
                                Some(&w.rate_book),
                                Some(&w.region),
                            )
                            .map_err(|err| AxpError::JobSpawn {
                                reason: err.to_string(),
                            })?
                            .id;
                        Ok(ResizeResult {
                            name: existing.name,
                            old_size: size,
                            new_size,
                            group_id: Some(gid),
                        })
                    })?;

                    if ctx.dry_run {
                        return InProcessOutput::json(&json!({
                            "dry_run": true,
                            "node_id": raw_id,
                            "name": res.name,
                            "old_size_m": res.old_size,
                            "new_size_m": res.new_size,
                            "current_revision": rev_before,
                        }));
                    }
                    let rev_after = eng.revision_tag();
                    eng.sync_state_store(&store);
                    let gid = res.group_id.unwrap_or(0);
                    let payload = json!({
                        "dry_run": false,
                        "staged_group_id": gid,
                        "node_id": raw_id,
                        "new_size_m": res.new_size,
                        "status": "Pending",
                        "revision": rev_after,
                    });
                    Ok(InProcessOutput::json(&payload)?
                        .with_revision(rev_after)
                        .with_undo_token(format!("undo-diff-group-{gid}")))
                })
            },
        );
        }

        // 13. aec.propose_add_beam
        {
            let eng = Arc::clone(&engine);
            let store = state_store.clone();
            builder = builder.capability_with_meta(
            "aec.propose_add_beam",
            "Stage a proposed structural beam solid into the Spatial Diff review session",
            "aec.propose_add_beam(name: string, origin_m?: number[3], size_m?: number[3]): ProposalOutcome",
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "origin_m": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3 },
                    "size_m": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3 }
                },
                "required": ["name"],
                "additionalProperties": false
            }),
            None,
            mutating_annotations(false),
            move |params, ctx| {
                let eng = Arc::clone(&eng);
                let store = store.clone();
                let params_owned = params.clone();
                Box::pin(async move {
                    check_not_cancelled(&ctx.cancel_token)?;
                    let name = required_string(&params_owned, "name")?.to_owned();
                    let origin = parse_vec3(&params_owned, "origin_m", [6.0, 6.0, 3.20])?;
                    let size = parse_vec3(&params_owned, "size_m", [6.0, 0.30, 0.50])?;
                    if size.iter().any(|v| *v <= 0.0) {
                        return Err(AxpError::InvalidParams {
                            reason: "beam `size_m` dimensions must all be positive".to_owned(),
                        });
                    }
                    let rev_before = eng.revision_tag();
                    let (new_id, group_id) = eng.write_world(|w| -> Result<(NodeId, Option<u64>), AxpError> {
                        let new_id = w.next_free_node_id();
                        if ctx.dry_run {
                            return Ok((new_id, None));
                        }
                        let cmd = Command::UpsertNode {
                            node: make_node(
                                new_id.0,
                                name.clone(),
                                NodeKind::SolidFeature,
                                Vec::new(),
                                NodePayload::BoxSolid { origin, size },
                            ),
                        };
                        let gid = w
                            .diff_session
                            .stage_commands(
                                format!("Add Beam {name}"),
                                vec![cmd],
                                &w.bus,
                                Some(&w.rate_book),
                                Some(&w.region),
                            )
                            .map_err(|err| AxpError::JobSpawn {
                                reason: err.to_string(),
                            })?
                            .id;
                        Ok((new_id, Some(gid)))
                    })?;

                    if ctx.dry_run {
                        return InProcessOutput::json(&json!({
                            "dry_run": true,
                            "proposed_node_id": new_id.0,
                            "name": name,
                            "origin_m": origin,
                            "size_m": size,
                            "current_revision": rev_before,
                        }));
                    }
                    let rev_after = eng.revision_tag();
                    eng.sync_state_store(&store);
                    let gid = group_id.unwrap_or(0);
                    let payload = json!({
                        "dry_run": false,
                        "staged_group_id": gid,
                        "proposed_node_id": new_id.0,
                        "name": name,
                        "status": "Pending",
                        "revision": rev_after,
                    });
                    Ok(InProcessOutput::json(&payload)?
                        .with_revision(rev_after)
                        .with_undo_token(format!("undo-diff-group-{gid}")))
                })
            },
        );
        }

        // 14. aec.stage_spatial_diff_commit (requires explicit approval)
        {
            let eng = Arc::clone(&engine);
            let store = state_store.clone();
            builder = builder.capability_with_meta(
            "aec.stage_spatial_diff_commit",
            "Commit accepted Spatial Diff proposals into the live graph after caller approval",
            "aec.stage_spatial_diff_commit(accept_all_pending?: boolean): CommitDiffOutcome",
            json!({
                "type": "object",
                "properties": {
                    "accept_all_pending": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
            None,
            approval_mutating_annotations(),
            move |params, ctx| {
                let eng = Arc::clone(&eng);
                let store = store.clone();
                let accept_all_pending = params
                    .get("accept_all_pending")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                Box::pin(async move {
                    check_not_cancelled(&ctx.cancel_token)?;
                    let (pending_ids, accepted_count, rev_before) = eng.read_world(|w| {
                        let pending: Vec<u64> = w
                            .diff_session
                            .groups()
                            .iter()
                            .filter(|g| g.status == DiffReviewStatus::Pending)
                            .map(|g| g.id)
                            .collect();
                        let accepted = w
                            .diff_session
                            .groups()
                            .iter()
                            .filter(|g| g.status == DiffReviewStatus::Accepted)
                            .count();
                        let rev_tag =
                            format!("rev-{}-d{}", eng.revision(), w.diff_session.groups().len());
                        (pending, accepted, rev_tag)
                    });

                    if ctx.dry_run {
                        return InProcessOutput::json(&json!({
                            "dry_run": true,
                            "accepted_groups": accepted_count,
                            "pending_groups": pending_ids.len(),
                            "accept_all_pending": accept_all_pending,
                            "current_revision": rev_before,
                        }));
                    }

                    // No lock held across `.await`!
                    let emitter = ctx.emitter.ok_or_else(|| AxpError::JobSpawn {
                        reason: "spatial diff commit requires an active approval emitter"
                            .to_owned(),
                    })?;
                    let approval = emitter
                        .request_approval(
                            "Commit Spatial Diff proposals to live PIG graph",
                            "Applies accepted Spatial Diff proposals to the transactional CommandBus.",
                            None,
                        )
                        .await?;

                    match approval.decision {
                        ApprovalDecision::Approve => {
                            if accept_all_pending && !pending_ids.is_empty() {
                                eng.write_world(|w| {
                                    for gid in &pending_ids {
                                        let _ = w.diff_session.accept_group(*gid);
                                    }
                                });
                            }
                            let outcome = eng
                                .commit_accepted_spatial_diffs(
                                    "aec-axp-commit",
                                    "Commit Spatial Diff proposals",
                                )
                                .map_err(|err| err.into_axp_error())?;
                            let (committed, committed_count, rev_after) = match outcome {
                                Some(commit) => (true, commit.command_count, commit.revision_tag),
                                None => (false, 0, eng.revision_tag()),
                            };
                            eng.sync_state_store(&store);
                            let payload = json!({
                                "approved": true,
                                "committed": committed,
                                "committed_commands": committed_count,
                                "revision": rev_after,
                            });
                            let undo_token = format!("undo-commit-{rev_after}");
                            Ok(InProcessOutput::json(&payload)?
                                .with_revision(rev_after)
                                .with_undo_token(undo_token))
                        }
                        other => InProcessOutput::json(&json!({
                            "approved": false,
                            "committed": false,
                            "decision": format!("{other:?}"),
                        })),
                    }
                })
            },
        );
        }
    }

    // 15. aec.render_plan_view (headless CPU 2D floor-plan SVG / PNG renderer)
    {
        let eng = Arc::clone(&engine);
        builder = builder.capability_with_meta(
            "aec.render_plan_view",
            "Render a headless CPU 2D architectural floor-plan SVG or PNG for visual audit",
            "aec.render_plan_view(format?: \"svg\"|\"png\", width?: integer, height?: integer, cut_elevation_m?: number, level_label?: string, dark_mode?: boolean): PlanRenderResult",
            json!({
                "type": "object",
                "properties": {
                    "format": { "type": "string", "enum": ["svg", "png"] },
                    "width": { "type": "integer", "minimum": 128, "maximum": 4096 },
                    "height": { "type": "integer", "minimum": 128, "maximum": 4096 },
                    "cut_elevation_m": { "type": "number" },
                    "level_label": { "type": "string" },
                    "show_grid": { "type": "boolean" },
                    "show_labels": { "type": "boolean" },
                    "dark_mode": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
            None,
            read_only_annotations(),
            move |params, ctx| {
                let eng = Arc::clone(&eng);
                let params_owned = params.clone();
                Box::pin(async move {
                    check_not_cancelled(&ctx.cancel_token)?;
                    let format = params_owned
                        .get("format")
                        .and_then(Value::as_str)
                        .unwrap_or("svg");
                    let opts = PlanRenderOptions {
                        width: params_owned
                            .get("width")
                            .and_then(Value::as_u64)
                            .and_then(|v| u32::try_from(v).ok())
                            .unwrap_or(960),
                        height: params_owned
                            .get("height")
                            .and_then(Value::as_u64)
                            .and_then(|v| u32::try_from(v).ok())
                            .unwrap_or(640),
                        cut_elevation_m: optional_f64(&params_owned, "cut_elevation_m"),
                        level_label: params_owned
                            .get("level_label")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned),
                        show_grid: params_owned
                            .get("show_grid")
                            .and_then(Value::as_bool)
                            .unwrap_or(true),
                        show_labels: params_owned
                            .get("show_labels")
                            .and_then(Value::as_bool)
                            .unwrap_or(true),
                        dark_mode: params_owned
                            .get("dark_mode")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    };

                    let (media_type, bytes) = eng.read_world(|w| -> Result<(&'static str, Vec<u8>), AxpError> {
                        if format == "png" {
                            let png_bytes = render_plan_png(w.bus.graph(), &opts)
                                .map_err(|err| err.into_axp_error())?;
                            Ok(("image/png", png_bytes))
                        } else {
                            let svg = render_plan_svg(w.bus.graph(), &opts)
                                .map_err(|err| err.into_axp_error())?;
                            Ok(("image/svg+xml", svg.into_bytes()))
                        }
                    })?;

                    let byte_len = bytes.len();
                    let artifact_id = if let Some(emitter) = ctx.emitter {
                        Some(emitter.emit_artifact(media_type, Bytes::from(bytes))?.id)
                    } else {
                        None
                    };
                    InProcessOutput::json(&json!({
                        "format": format,
                        "media_type": media_type,
                        "width": opts.width,
                        "height": opts.height,
                        "byte_len": byte_len,
                        "artifact_id": artifact_id,
                    }))
                })
            },
        );
    }

    // 16. aec.render_still (headless CPU 3D isometric/wireframe preview)
    {
        let eng = Arc::clone(&engine);
        builder = builder.capability_with_meta(
            "aec.render_still",
            "Render a headless CPU 3D isometric shaded/wireframe SVG or PNG preview",
            "aec.render_still(format?: \"svg\"|\"png\", width?: integer, height?: integer, azimuth_deg?: number, elevation_deg?: number, wireframe?: boolean, dark_mode?: boolean): StillRenderResult",
            json!({
                "type": "object",
                "properties": {
                    "format": { "type": "string", "enum": ["svg", "png"] },
                    "width": { "type": "integer", "minimum": 128, "maximum": 4096 },
                    "height": { "type": "integer", "minimum": 128, "maximum": 4096 },
                    "azimuth_deg": { "type": "number" },
                    "elevation_deg": { "type": "number" },
                    "wireframe": { "type": "boolean" },
                    "dark_mode": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
            None,
            read_only_annotations(),
            move |params, ctx| {
                let eng = Arc::clone(&eng);
                let params_owned = params.clone();
                Box::pin(async move {
                    check_not_cancelled(&ctx.cancel_token)?;
                    let format = params_owned
                        .get("format")
                        .and_then(Value::as_str)
                        .unwrap_or("png");
                    let opts = StillRenderOptions {
                        width: params_owned
                            .get("width")
                            .and_then(Value::as_u64)
                            .and_then(|v| u32::try_from(v).ok())
                            .unwrap_or(960),
                        height: params_owned
                            .get("height")
                            .and_then(Value::as_u64)
                            .and_then(|v| u32::try_from(v).ok())
                            .unwrap_or(640),
                        azimuth_deg: optional_f64(&params_owned, "azimuth_deg").unwrap_or(45.0),
                        elevation_deg: optional_f64(&params_owned, "elevation_deg").unwrap_or(35.264),
                        wireframe: params_owned
                            .get("wireframe")
                            .and_then(Value::as_bool)
                            .unwrap_or(true),
                        dark_mode: params_owned
                            .get("dark_mode")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    };

                    let (media_type, bytes) = eng.read_world(|w| -> Result<(&'static str, Vec<u8>), AxpError> {
                        if format == "svg" {
                            let svg = render_still_svg(w.bus.graph(), &opts)
                                .map_err(|err| err.into_axp_error())?;
                            Ok(("image/svg+xml", svg.into_bytes()))
                        } else {
                            let png_bytes = render_still_png(w.bus.graph(), &opts)
                                .map_err(|err| err.into_axp_error())?;
                            Ok(("image/png", png_bytes))
                        }
                    })?;

                    let byte_len = bytes.len();
                    let artifact_id = if let Some(emitter) = ctx.emitter {
                        Some(emitter.emit_artifact(media_type, Bytes::from(bytes))?.id)
                    } else {
                        None
                    };
                    InProcessOutput::json(&json!({
                        "format": format,
                        "media_type": media_type,
                        "width": opts.width,
                        "height": opts.height,
                        "byte_len": byte_len,
                        "artifact_id": artifact_id,
                    }))
                })
            },
        );
    }

    if !read_only {
        // 17. aec.batch_mutate
        {
            let eng = Arc::clone(&engine);
            let store = state_store.clone();
            builder = builder.capability_with_meta(
            "aec.batch_mutate",
            "Execute N BIM mutations with intra-batch $var/@alias.id/$last references in one atomic undo frame",
            "aec.batch_mutate(label: string, operations: BatchOperation[], expected_revision?: integer): BatchMutateOutcome",
            json!({
                "type": "object",
                "properties": {
                    "label": { "type": "string" },
                    "operations": { "type": "array", "minItems": 1 },
                    "expected_revision": { "type": "integer" }
                },
                "required": ["label", "operations"],
                "additionalProperties": true
            }),
            None,
            mutating_annotations(false),
            move |params, ctx| {
                let eng = Arc::clone(&eng);
                let store = store.clone();
                let params_owned = params.clone();
                Box::pin(async move {
                    check_not_cancelled(&ctx.cancel_token)?;
                    let mut req: BatchMutateRequest = serde_json::from_value(params_owned)
                        .map_err(|err| AxpError::InvalidParams {
                            reason: format!("invalid batch_mutate payload: {err}"),
                        })?;
                    if ctx.dry_run {
                        req.dry_run = true;
                    }
                    let outcome = batch_mutate(&eng, &req).map_err(|err| err.into_axp_error())?;
                    if !outcome.dry_run {
                        eng.sync_state_store(&store);
                    }
                    let rev = outcome.revision_tag.clone();
                    let mut out = InProcessOutput::json(&outcome)?;
                    if !outcome.dry_run {
                        out = out.with_revision(rev);
                    }
                    Ok(out)
                })
            },
        );
        }

        // 18. aec.place_family
        {
            let eng = Arc::clone(&engine);
            let store = state_store.clone();
            builder = builder.capability_with_meta(
            "aec.place_family",
            "Place a parametric architectural, structural, or MEP family element with host validation",
            "aec.place_family(family: string, name: string, origin_m: number[3], size_m?: number[3], host_id?: integer): PlaceFamilyOutcome",
            json!({
                "type": "object",
                "properties": {
                    "family": { "type": "string" },
                    "name": { "type": "string" },
                    "origin_m": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3 },
                    "size_m": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3 },
                    "host_id": { "type": "integer", "minimum": 1 },
                    "level_id": { "type": "integer", "minimum": 1 }
                },
                "required": ["family", "name", "origin_m"],
                "additionalProperties": false
            }),
            None,
            mutating_annotations(false),
            move |params, ctx| {
                let eng = Arc::clone(&eng);
                let store = store.clone();
                let params_owned = params.clone();
                Box::pin(async move {
                    check_not_cancelled(&ctx.cancel_token)?;
                    let family_raw = required_string(&params_owned, "family")?;
                    let family = FamilyKind::parse(family_raw).ok_or_else(|| {
                        AxpError::InvalidParams {
                            reason: format!("unsupported family kind `{family_raw}`"),
                        }
                    })?;
                    let name = required_string(&params_owned, "name")?.to_owned();
                    let origin_m = parse_vec3(&params_owned, "origin_m", [0.0, 0.0, 0.0])?;
                    let size_m = if params_owned.get("size_m").is_some() {
                        Some(parse_vec3(&params_owned, "size_m", family.default_size_m())?)
                    } else {
                        None
                    };
                    let host_id = params_owned.get("host_id").and_then(Value::as_u64);
                    let level_id = params_owned.get("level_id").and_then(Value::as_u64);
                    let req = PlaceFamilyRequest {
                        family,
                        name,
                        origin_m,
                        size_m,
                        host_id,
                        level_id,
                        dry_run: ctx.dry_run,
                    };
                    let outcome = place_family(&eng, &req).map_err(|err| err.into_axp_error())?;
                    if !outcome.dry_run {
                        eng.sync_state_store(&store);
                    }
                    let rev = outcome.revision_tag.clone();
                    let mut out = InProcessOutput::json(&outcome)?;
                    if !outcome.dry_run {
                        out = out.with_revision(rev);
                    }
                    Ok(out)
                })
            },
        );
        }
    }

    // 19. aec.audit_model
    {
        let eng = Arc::clone(&engine);
        builder = builder.capability_with_meta(
            "aec.audit_model",
            "Run deterministic BIM verification, clash, code, drawing readiness, and hygiene auditors",
            "aec.audit_model(): ModelAuditReport",
            empty_object_schema(),
            None,
            read_only_annotations(),
            move |_params, ctx| {
                let eng = Arc::clone(&eng);
                Box::pin(async move {
                    check_not_cancelled(&ctx.cancel_token)?;
                    let report = run_full_model_audit(&eng);
                    InProcessOutput::json(&report)
                })
            },
        );
    }

    if !read_only {
        // 20. aec.set_camera
        {
            let eng = Arc::clone(&engine);
            let store = state_store.clone();
            builder = builder.capability_with_meta(
            "aec.set_camera",
            "Queue a viewport camera preset, explicit orbit, built-geometry auto-fit, or node focus command",
            "aec.set_camera(preset?: string, eye_m?: number[3], target_m?: number[3], fit_built_geometry?: boolean, focus_node_ids?: integer[]): ActiveViewSnapshot",
            json!({
                "type": "object",
                "properties": {
                    "preset": { "type": "string" },
                    "eye_m": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3 },
                    "target_m": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3 },
                    "up": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3 },
                    "label": { "type": "string" },
                    "fit_built_geometry": { "type": "boolean" },
                    "margin_ratio": { "type": "number" },
                    "focus_node_ids": { "type": "array", "items": { "type": "integer" } }
                },
                "additionalProperties": false
            }),
            None,
            mutating_annotations(true),
            move |params, ctx| {
                let eng = Arc::clone(&eng);
                let store = store.clone();
                let params_owned = params.clone();
                Box::pin(async move {
                    check_not_cancelled(&ctx.cancel_token)?;
                    let cmd = if params_owned
                        .get("fit_built_geometry")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                    {
                        CameraCommand::FitBuiltGeometry {
                            margin_ratio: optional_f64(&params_owned, "margin_ratio").unwrap_or(1.25),
                        }
                    } else if let Some(ids) = params_owned
                        .get("focus_node_ids")
                        .and_then(Value::as_array)
                    {
                        let node_ids: Vec<u64> = ids.iter().filter_map(Value::as_u64).collect();
                        CameraCommand::FocusNodes { node_ids }
                    } else if let Some(preset) = params_owned.get("preset").and_then(Value::as_str) {
                        CameraCommand::Preset {
                            name: preset.to_owned(),
                        }
                    } else if params_owned.get("eye_m").is_some() {
                        let eye_m = parse_vec3(&params_owned, "eye_m", [26.0, -18.0, 18.0])?;
                        let target_m = parse_vec3(&params_owned, "target_m", [9.0, 6.0, 2.0])?;
                        let up = parse_vec3(&params_owned, "up", [0.0, 0.0, 1.0])?;
                        let label = params_owned
                            .get("label")
                            .and_then(Value::as_str)
                            .unwrap_or("Custom Orbit")
                            .to_owned();
                        CameraCommand::SetOrbit {
                            eye_m,
                            target_m,
                            up,
                            label,
                        }
                    } else {
                        CameraCommand::FitBuiltGeometry { margin_ratio: 1.25 }
                    };

                    let snapshot = eng.queue_camera_command(cmd);
                    eng.sync_state_store(&store);
                    InProcessOutput::json(&snapshot)
                })
            },
        );
        }

        // 21. aec.undo
        {
            let eng = Arc::clone(&engine);
            let store = state_store.clone();
            builder = builder.capability_with_meta(
                "aec.undo",
                "Undo the most recent atomic BIM mutation frame",
                "aec.undo(): CommitOutcome",
                empty_object_schema(),
                None,
                mutating_annotations(false),
                move |_params, ctx| {
                    let eng = Arc::clone(&eng);
                    let store = store.clone();
                    Box::pin(async move {
                        check_not_cancelled(&ctx.cancel_token)?;
                        let outcome = eng.undo().map_err(|err| err.into_axp_error())?;
                        eng.sync_state_store(&store);
                        let rev = outcome.revision_tag.clone();
                        Ok(InProcessOutput::json(&outcome)?.with_revision(rev))
                    })
                },
            );
        }

        // 22. aec.redo
        {
            let eng = Arc::clone(&engine);
            let store = state_store.clone();
            builder = builder.capability_with_meta(
                "aec.redo",
                "Redo the most recently undone atomic BIM mutation frame",
                "aec.redo(): CommitOutcome",
                empty_object_schema(),
                None,
                mutating_annotations(false),
                move |_params, ctx| {
                    let eng = Arc::clone(&eng);
                    let store = store.clone();
                    Box::pin(async move {
                        check_not_cancelled(&ctx.cancel_token)?;
                        let outcome = eng.redo().map_err(|err| err.into_axp_error())?;
                        eng.sync_state_store(&store);
                        let rev = outcome.revision_tag.clone();
                        Ok(InProcessOutput::json(&outcome)?.with_revision(rev))
                    })
                },
            );
        }
    }

    // 23. aec.list_workspace_files
    {
        let eng = Arc::clone(&engine);
        builder = builder.capability_with_meta(
            "aec.list_workspace_files",
            "List project files inside the configured workspace root with symlink-escape protection",
            "aec.list_workspace_files(subdir?: string, limit?: integer): WorkspaceListing",
            json!({
                "type": "object",
                "properties": {
                    "subdir": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500 }
                },
                "additionalProperties": false
            }),
            None,
            read_only_annotations(),
            move |params, ctx| {
                let eng = Arc::clone(&eng);
                let params_owned = params.clone();
                Box::pin(async move {
                    check_not_cancelled(&ctx.cancel_token)?;
                    let root = eng.workspace_root().ok_or_else(|| AxpError::InvalidParams {
                        reason: "no workspace root configured on BimSessionEngine".to_owned(),
                    })?;
                    let subdir = params_owned.get("subdir").and_then(Value::as_str);
                    let limit = params_owned
                        .get("limit")
                        .and_then(Value::as_u64)
                        .and_then(|v| usize::try_from(v).ok())
                        .unwrap_or(MAX_WORKSPACE_FILES);
                    let listing = list_workspace_files_in_root(&root, subdir, limit)
                        .map_err(|err| err.into_axp_error())?;
                    InProcessOutput::json(&listing)
                })
            },
        );
    }

    // 24. aec.validate_ids
    {
        let eng = Arc::clone(&engine);
        builder = builder.capability_with_meta(
            "aec.validate_ids",
            "Validate the loaded IFC STEP file or live PIG IFC4.3 export against a buildingSMART IDS 1.0 specification",
            "aec.validate_ids(ids_xml?: string, ids_path?: string, use_loaded_ifc?: boolean, real_tolerance?: number): IdsValidationReport",
            json!({
                "type": "object",
                "properties": {
                    "ids_xml": { "type": "string" },
                    "ids_path": { "type": "string" },
                    "use_loaded_ifc": { "type": "boolean" },
                    "real_tolerance": { "type": "number", "minimum": 0.0 }
                },
                "additionalProperties": false
            }),
            None,
            read_only_annotations(),
            move |params, ctx| {
                let eng = Arc::clone(&eng);
                let params_owned = params.clone();
                Box::pin(async move {
                    check_not_cancelled(&ctx.cancel_token)?;
                    let ids_xml = params_owned
                        .get("ids_xml")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_owned);
                    let ids_path = params_owned
                        .get("ids_path")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_owned);

                    let ids_input = match (ids_xml, ids_path) {
                        (Some(xml), None) => IdsInputSource::InlineXml(xml),
                        (None, Some(rel_path)) => {
                            let root =
                                eng.workspace_root().ok_or_else(|| AxpError::InvalidParams {
                                    reason: "no workspace root configured on BimSessionEngine"
                                        .to_owned(),
                                })?;
                            IdsInputSource::WorkspaceFile { root, rel_path }
                        }
                        (Some(_), Some(_)) => {
                            return Err(AxpError::InvalidParams {
                                reason: "provide either `ids_xml` or `ids_path`, not both"
                                    .to_owned(),
                            });
                        }
                        (None, None) => {
                            return Err(AxpError::InvalidParams {
                                reason: "one of `ids_xml` or `ids_path` must be provided"
                                    .to_owned(),
                            });
                        }
                    };

                    let eval_cfg = if let Some(raw_tol) = params_owned.get("real_tolerance") {
                        let tol = raw_tol.as_f64().ok_or_else(|| AxpError::InvalidParams {
                            reason: "parameter `real_tolerance` must be a finite non-negative number"
                                .to_owned(),
                        })?;
                        if !tol.is_finite() || tol < 0.0 {
                            return Err(AxpError::InvalidParams {
                                reason: "parameter `real_tolerance` must be finite and >= 0"
                                    .to_owned(),
                            });
                        }
                        IdsEvalConfig {
                            real_tolerance: tol,
                        }
                    } else {
                        IdsEvalConfig::default()
                    };

                    let use_loaded = params_owned
                        .get("use_loaded_ifc")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);

                    let ifc_source = if use_loaded
                        && let Some(bytes) = eng.loaded_ifc_bytes()
                    {
                        IdsIfcSource::Loaded(bytes)
                    } else {
                        let (project_name, snapshot) = eng.read_world(|w| {
                            (w.project_title.clone(), w.bus.graph().snapshot())
                        });
                        IdsIfcSource::PigExport {
                            project_name,
                            snapshot: Box::new(snapshot),
                        }
                    };

                    let report_json = tokio::task::spawn_blocking(move || {
                        execute_validate_ids_blocking(ids_input, ifc_source, eval_cfg)
                    })
                    .await
                    .map_err(|err| AxpError::JobSpawn {
                        reason: format!("IDS validation worker failed: {err}"),
                    })?
                    .map_err(|err| err.into_axp_error())?;

                    InProcessOutput::json(&report_json)
                })
            },
        );
    }

    Ok(Arc::new(builder.build()?))
}
