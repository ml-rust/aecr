//! Sovereign AI MCP tool dispatch bridge and Spatial Diff Staging integration.

use aecr_ai::{AiToolCall, McpContext, McpRouter, mcp_tool_definitions, parse_tool_call_json};
use aecr_cost::format_minor_units;
use serde_json::json;

use crate::error::AppError;
use crate::state::{AppState, DockTab};

/// Recorded invocation and structured output of a Sovereign AI MCP tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiLogEntry {
    /// Monotonic 1-based sequence number in the current session.
    pub seq: u64,
    /// Canonical `snake_case` MCP tool name (for example, `"query_by_bbox"`).
    pub tool_name: String,
    /// `true` for read-only inspection queries, `false` for staged mutation proposals.
    pub is_read_only: bool,
    /// Concise one-line summary for UI badges and status telemetry.
    pub summary: String,
    /// Pretty-printed JSON result or staged diff summary.
    pub output: String,
}

/// Returns the canonical list of MCP tool names exposed by `aecr-ai`.
#[must_use]
pub fn list_mcp_tools() -> Vec<String> {
    mcp_tool_definitions()
        .into_iter()
        .map(|def| def.name)
        .collect()
}

/// Parses a JSON-encoded [`AiToolCall`] and executes it via [`run_ai_tool_call`].
pub fn run_ai_tool_json(state: &mut AppState, raw_json: &str) -> Result<String, AppError> {
    let call = parse_tool_call_json(raw_json)?;
    run_ai_tool_call(state, call)
}

/// Dispatches an [`AiToolCall`] through [`McpRouter`] against `state`.
///
/// Read-only calls execute against the live PIG graph, verification pipeline, and rate book,
/// returning formatted JSON and appending an [`AiLogEntry`]. Mutating proposal calls stage into
/// `state.diff_session` (updating 3D ghost overlays and switching to [`DockTab::AiDiff`]) without
/// mutating the live `CommandBus`.
pub fn run_ai_tool_call(state: &mut AppState, call: AiToolCall) -> Result<String, AppError> {
    let router = McpRouter::new();
    let tool_name = call.tool_name().to_owned();

    if call.is_read_only() {
        let ctx = McpContext::new(
            &state.bus,
            &state.verification,
            &state.rate_book,
            &state.region,
        );
        let value = router.dispatch_read(&call, &ctx)?;
        let output = serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
        let summary = summarize_read_result(&tool_name, &value);
        push_log_entry(state, tool_name, true, summary.clone(), output.clone());
        state.status_message = summary;
        Ok(output)
    } else {
        let group_id = {
            let ctx = McpContext::new(
                &state.bus,
                &state.verification,
                &state.rate_book,
                &state.region,
            );
            router.stage_proposal(call, &mut state.diff_session, &ctx)?
        };
        let label = state
            .diff_session
            .groups()
            .iter()
            .find(|g| g.id == group_id)
            .map_or_else(|| format!("group-{group_id}"), |g| g.label.clone());

        state.rebuild_cpu_scene()?;
        state.active_dock_tab = DockTab::AiDiff;

        let summary = format!("Staged AI proposal #{group_id} ({label})");
        let output = json!({
            "tool": tool_name,
            "staged_group_id": group_id,
            "label": label,
            "status": "Pending",
        })
        .to_string();
        push_log_entry(state, tool_name, false, summary.clone(), output);
        state.status_message = summary.clone();
        Ok(summary)
    }
}

/// Formats the current 5D BOQ summary as structured JSON and logs it to `state.ai_log`.
pub fn run_ai_boq_summary(state: &mut AppState) -> Result<String, AppError> {
    let payload = match &state.boq {
        Some(doc) => {
            let lines: Vec<serde_json::Value> = doc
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
                "tool": "get_cost_summary",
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
            "tool": "get_cost_summary",
            "currency": state.rate_book.currency.0,
            "region": state.region.as_str(),
            "total_minor": 0,
            "total_formatted": "0.00",
            "line_count": 0,
            "lines": [],
        }),
    };

    let output = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string());
    let summary = match &state.boq {
        Some(doc) => format!(
            "BOQ summary: {} {} ({} line(s))",
            doc.currency.0,
            doc.total_formatted(),
            doc.lines.len()
        ),
        None => "BOQ summary: no compiled document".to_owned(),
    };
    push_log_entry(
        state,
        "get_cost_summary".to_owned(),
        true,
        summary.clone(),
        output.clone(),
    );
    state.status_message = summary;
    Ok(output)
}

fn push_log_entry(
    state: &mut AppState,
    tool_name: String,
    is_read_only: bool,
    summary: String,
    output: String,
) {
    let seq = (state.ai_log.len() as u64).saturating_add(1);
    state.ai_log.push(AiLogEntry {
        seq,
        tool_name,
        is_read_only,
        summary,
        output,
    });
}

fn summarize_read_result(tool_name: &str, value: &serde_json::Value) -> String {
    match tool_name {
        "query_by_bbox" | "query_by_kind" => {
            let returned = value
                .get("returned")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            let total = value
                .get("total_matched")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(returned);
            format!("AI {tool_name}: returned {returned}/{total} node(s)")
        }
        "get_failing_verifications" => {
            let count = value
                .get("count")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            format!("AI {tool_name}: {count} failing check(s)")
        }
        "query_cost_rate" => {
            let code = value
                .get("rate_code")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("?");
            let formatted = value
                .get("formatted")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("?");
            format!("AI {tool_name}: {code} = {formatted}")
        }
        _ => format!("AI {tool_name}: ok"),
    }
}

#[cfg(test)]
mod tests {
    use aecr_ai::AiToolCall;
    use aecr_cost::RegionCode;
    use aecr_pig::{
        CheckKind, Command, ContentHash, Diagnostic, DiagnosticSeverity, ElementGuid, NodeId,
        NodeKind, NodePayload, PigNode,
    };
    use aecr_view::OverlayState;

    use super::{list_mcp_tools, run_ai_boq_summary, run_ai_tool_call, run_ai_tool_json};
    use crate::error::AppError;
    use crate::state::{AppState, DockTab};

    #[test]
    fn lists_all_canonical_mcp_tools() {
        let tools = list_mcp_tools();
        assert_eq!(tools.len(), 8);
        assert!(tools.iter().any(|t| t == "query_by_bbox"));
        assert!(tools.iter().any(|t| t == "get_failing_verifications"));
        assert!(tools.iter().any(|t| t == "propose_commands"));
    }

    #[test]
    fn dispatches_read_queries_and_records_ai_log() -> Result<(), AppError> {
        let mut state = AppState::with_demo_scene()?;
        let rev = state.bus.graph().revision();
        let _ = state.verification.record_result(
            CheckKind::AlgebraicCodeCheck,
            rev,
            rev,
            vec![Diagnostic {
                node: Some(NodeId(11)),
                code: "FIRE-EGRESS-02".to_owned(),
                message: "egress width non-compliant".to_owned(),
                severity: DiagnosticSeverity::Error,
            }],
        );

        let failing_json = run_ai_tool_call(
            &mut state,
            AiToolCall::GetFailingVerifications { tier: None },
        )?;
        assert!(failing_json.contains("FIRE-EGRESS-02"));
        assert_eq!(state.ai_log.len(), 1);
        assert!(state.ai_log[0].is_read_only);

        let bbox_json = run_ai_tool_call(
            &mut state,
            AiToolCall::QueryByBbox {
                min: [-1.0, -1.0, -1.0],
                max: [12.0, 10.0, 5.0],
                limit: 20,
            },
        )?;
        assert!(bbox_json.contains("Ground Slab"));
        assert_eq!(state.ai_log.len(), 2);

        let rate_json = run_ai_tool_call(
            &mut state,
            AiToolCall::QueryCostRate {
                rate_code: "ISO-CONC-C25".to_owned(),
                region: RegionCode::default(),
            },
        )?;
        assert!(rate_json.contains("145.00"));

        let boq_json = run_ai_boq_summary(&mut state)?;
        assert!(boq_json.contains("get_cost_summary"));
        assert_eq!(state.ai_log.len(), 4);
        Ok(())
    }

    #[test]
    fn stages_mutating_proposal_into_diff_session_then_accepts_and_commits() -> Result<(), AppError>
    {
        let mut state = AppState::with_demo_scene()?;
        let initial_nodes = state.bus.graph().nodes().len();
        let initial_groups = state.diff_session.groups().len();
        let prev_scene_rev = state.scene_revision;

        let new_id = NodeId(50);
        let proposal = AiToolCall::ProposeCommands {
            group_label: "Add Mezzanine Pad".to_owned(),
            commands: vec![Command::UpsertNode {
                node: PigNode {
                    id: new_id,
                    guid: ElementGuid::from_seed(b"ai-mezzanine-pad-50"),
                    name: "Mezzanine Pad".to_owned(),
                    kind: NodeKind::SolidFeature,
                    inputs: Vec::new(),
                    anchors: Vec::new(),
                    payload: NodePayload::BoxSolid {
                        origin: [2.0, 2.0, 1.8],
                        size: [3.0, 3.0, 0.2],
                    },
                    content_hash: ContentHash::ZERO,
                },
            }],
        };

        let summary = run_ai_tool_call(&mut state, proposal)?;
        assert!(summary.contains("Add Mezzanine Pad"));
        assert_eq!(state.bus.graph().nodes().len(), initial_nodes);
        assert_eq!(state.diff_session.groups().len(), initial_groups + 1);
        assert_eq!(state.active_dock_tab, DockTab::AiDiff);
        assert!(state.scene_revision > prev_scene_rev);
        assert_eq!(state.overlay_state_for(new_id), OverlayState::Added);

        let staged_id = state
            .diff_session
            .groups()
            .last()
            .map(|g| g.id)
            .ok_or_else(|| AppError::InvalidInput("missing staged group".to_owned()))?;
        state.accept_diff_group(staged_id)?;
        state.commit_accepted_diffs()?;
        assert_eq!(state.bus.graph().nodes().len(), initial_nodes + 1);
        assert!(state.bus.graph().get(new_id).is_some());

        // JSON entry point parses and dispatches cleanly.
        let json_out = run_ai_tool_json(
            &mut state,
            r#"{"tool":"get_failing_verifications","args":{"tier":null}}"#,
        )?;
        assert!(json_out.contains("get_failing_verifications"));
        Ok(())
    }
}
