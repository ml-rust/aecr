//! Live open-session Studio MCP JSON-RPC 2.0 HTTP server attached directly to [`AppState`].
//!
//! Exposes 5 live AECR Studio session control tools (`studio_get_session`, `studio_select_nodes`,
//! `studio_set_view`, `studio_get_clashes`, `studio_stage_proposal`) alongside all 8 canonical
//! `aecr-ai` MCP tools (13 tools total) over `POST /mcp` and `GET /health`.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use aecr_ai::{DiffReviewStatus, mcp_tool_definitions, parse_tool_call_json};
use aecr_pig::NodeId;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Map, Value, json};

use crate::ai_bridge::{run_ai_tool_call, run_ai_tool_json};
use crate::error::AppError;
use crate::state::{AppState, StudioView};

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
const SERVER_NAME: &str = "aecr-studio-live-mcp";

const JSONRPC_INVALID_REQUEST: i64 = -32600;
const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
const JSONRPC_INVALID_PARAMS: i64 = -32602;
const JSONRPC_INTERNAL_ERROR: i64 = -32603;

/// Returns all 13 MCP tool descriptors exposed by the live AECR Studio server:
/// 5 open-session Studio tools plus all 8 canonical `aecr-ai` tools.
#[must_use]
pub fn live_studio_mcp_tools() -> Vec<Value> {
    let mut tools = vec![
        json!({
            "name": "studio_get_session",
            "description": "Inspect live AECR Studio session state including active view, role, theme, PIG revision, root hash, selection, active clashes, pending diff groups, and linked model count.",
            "inputSchema": {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "additionalProperties": false,
                "properties": {}
            }
        }),
        json!({
            "name": "studio_select_nodes",
            "description": "Replace the active 3D viewport selection set with the provided PIG NodeId list.",
            "inputSchema": {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "additionalProperties": false,
                "required": ["node_ids"],
                "properties": {
                    "node_ids": {
                        "type": "array",
                        "items": { "type": "integer", "minimum": 0 }
                    }
                }
            }
        }),
        json!({
            "name": "studio_set_view",
            "description": "Switch the active AECR Studio view (3d, 2d, boq, audit, ai-diff, sync-cde, clash-coord, log).",
            "inputSchema": {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "additionalProperties": false,
                "required": ["view"],
                "properties": {
                    "view": {
                        "type": "string",
                        "enum": [
                            "3d",
                            "2d",
                            "boq",
                            "audit",
                            "ai-diff",
                            "sync-cde",
                            "clash-coord",
                            "log",
                            "model-3d",
                            "plan-2d",
                            "cost-boq",
                            "code-audit",
                            "command-log"
                        ]
                    }
                }
            }
        }),
        json!({
            "name": "studio_get_clashes",
            "description": "Return current 3D clash records from ClashSession and federated linked model summaries.",
            "inputSchema": {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "additionalProperties": false,
                "properties": {}
            }
        }),
        json!({
            "name": "studio_stage_proposal",
            "description": "Stage a mutating AiToolCall proposal into SpatialDiffSession, updating 3D ghost overlays and switching to StudioView::AiDiff.",
            "inputSchema": {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {
                    "proposal": { "type": "object" },
                    "tool": { "type": "string" },
                    "args": { "type": "object" }
                }
            }
        }),
    ];

    for def in mcp_tool_definitions() {
        if let Ok(val) = serde_json::to_value(def) {
            tools.push(val);
        }
    }

    tools
}

/// Handles a single JSON-RPC 2.0 MCP request (`initialize`, `ping`, `tools/list`, `tools/call`)
/// directly against the live [`AppState`].
#[must_use]
pub fn handle_live_mcp_rpc(state: &mut AppState, request: &Value) -> Value {
    let Some(obj) = request.as_object() else {
        return jsonrpc_error(
            &Value::Null,
            JSONRPC_INVALID_REQUEST,
            "Invalid Request: expected JSON object",
        );
    };

    let id = match extract_request_id(obj) {
        Ok(id) => id,
        Err(err_resp) => return err_resp,
    };

    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return jsonrpc_error(
            id,
            JSONRPC_INVALID_REQUEST,
            "Invalid Request: 'jsonrpc' must equal '2.0'",
        );
    }

    let Some(method) = obj
        .get("method")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
    else {
        return jsonrpc_error(
            id,
            JSONRPC_INVALID_REQUEST,
            "Invalid Request: missing or invalid 'method'",
        );
    };

    let params = obj.get("params");
    if let Some(p) = params
        && !matches!(p, Value::Object(_) | Value::Array(_) | Value::Null)
    {
        return jsonrpc_error(
            id,
            JSONRPC_INVALID_PARAMS,
            "Invalid params: 'params' must be an object, array, or null",
        );
    }

    match method {
        "initialize" => {
            if let Err(msg) = expect_optional_object_params(params) {
                return jsonrpc_error(id, JSONRPC_INVALID_PARAMS, msg);
            }
            jsonrpc_result(
                id,
                json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": {
                        "tools": {
                            "listChanged": false
                        }
                    },
                    "serverInfo": {
                        "name": SERVER_NAME,
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                }),
            )
        }
        "ping" => {
            if let Err(msg) = expect_optional_object_params(params) {
                return jsonrpc_error(id, JSONRPC_INVALID_PARAMS, msg);
            }
            jsonrpc_result(id, json!({}))
        }
        "tools/list" => {
            if let Err(msg) = expect_optional_object_params(params) {
                return jsonrpc_error(id, JSONRPC_INVALID_PARAMS, msg);
            }
            jsonrpc_result(id, json!({ "tools": live_studio_mcp_tools() }))
        }
        "tools/call" => match dispatch_tools_call(state, params) {
            Ok(result) => jsonrpc_result(id, result),
            Err((code, msg)) => jsonrpc_error(id, code, msg),
        },
        _ => jsonrpc_error(
            id,
            JSONRPC_METHOD_NOT_FOUND,
            format!("Method not found: {method}"),
        ),
    }
}

/// Builds an [`axum::Router`] exposing the live open-session Studio MCP server on
/// `GET /health` and `POST /mcp`.
pub fn live_mcp_router(shared: Arc<Mutex<AppState>>) -> Router {
    Router::new()
        .route("/health", get(health_handler))
        .route("/mcp", post(mcp_handler))
        .with_state(shared)
}

async fn health_handler(State(shared): State<Arc<Mutex<AppState>>>) -> (StatusCode, Json<Value>) {
    let Ok(guard) = shared.lock() else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "status": "error",
                "error": "AppState lock poisoned",
            })),
        );
    };

    (
        StatusCode::OK,
        Json(json!({
            "status": "ok",
            "server": SERVER_NAME,
            "tool_count": live_studio_mcp_tools().len(),
            "active_view": guard.studio_view.slug(),
            "revision": guard.bus.graph().revision().get(),
        })),
    )
}

async fn mcp_handler(
    State(shared): State<Arc<Mutex<AppState>>>,
    Json(request): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let Ok(mut guard) = shared.lock() else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(jsonrpc_error(
                &Value::Null,
                JSONRPC_INTERNAL_ERROR,
                "Internal error: AppState lock poisoned",
            )),
        );
    };

    let response = handle_live_mcp_rpc(&mut guard, &request);
    (StatusCode::OK, Json(response))
}

fn dispatch_tools_call(
    state: &mut AppState,
    params: Option<&Value>,
) -> Result<Value, (i64, String)> {
    let Some(obj) = params.and_then(Value::as_object) else {
        return Err((
            JSONRPC_INVALID_PARAMS,
            "Invalid params: tools/call requires an object".to_owned(),
        ));
    };

    let Some(name) = obj
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    else {
        return Err((
            JSONRPC_INVALID_PARAMS,
            "Invalid params: tools/call requires non-empty string 'name'".to_owned(),
        ));
    };

    let empty_args;
    let arguments = match obj.get("arguments") {
        None | Some(Value::Null) => {
            empty_args = Value::Object(Map::new());
            &empty_args
        }
        Some(v @ Value::Object(_)) => v,
        Some(_) => {
            return Err((
                JSONRPC_INVALID_PARAMS,
                "Invalid params: 'arguments' must be a JSON object".to_owned(),
            ));
        }
    };

    let outcome = match name {
        "studio_get_session" => Ok(tool_studio_get_session(state)),
        "studio_select_nodes" => tool_studio_select_nodes(state, arguments),
        "studio_set_view" => tool_studio_set_view(state, arguments),
        "studio_get_clashes" => tool_studio_get_clashes(state),
        "studio_stage_proposal" => tool_studio_stage_proposal(state, arguments),
        _ if is_canonical_ai_tool_name(name) => tool_canonical_ai(state, name, arguments),
        _ => {
            return Err((
                JSONRPC_INVALID_PARAMS,
                format!("Invalid params: unknown tool '{name}'"),
            ));
        }
    };

    match outcome {
        Ok(value) => {
            let text = serde_json::to_string(&value).map_err(|err| {
                (
                    JSONRPC_INTERNAL_ERROR,
                    format!("Internal error serializing tool output: {err}"),
                )
            })?;
            Ok(call_tool_ok(text))
        }
        Err(err) => Ok(call_tool_error(err.to_string())),
    }
}

fn tool_studio_get_session(state: &AppState) -> Value {
    let selected_node_ids: Vec<u64> = state.selected.iter().map(|id| id.get()).collect();
    let pending_diff_groups = count_pending_diff_groups(state);

    json!({
        "active_view": state.studio_view.slug(),
        "active_role": state.workspace_role.short_code(),
        "theme": state.theme.as_attr(),
        "revision": state.bus.graph().revision().get(),
        "root_hash": state.bus.graph().root_hash().to_hex(),
        "node_count": state.bus.graph().nodes().len(),
        "selected_node_ids": selected_node_ids,
        "active_clash_count": state.active_clash_count(),
        "pending_diff_groups": pending_diff_groups,
        "linked_model_count": state.linked_models.len(),
    })
}

fn tool_studio_select_nodes(state: &mut AppState, arguments: &Value) -> Result<Value, AppError> {
    let Some(raw_ids) = arguments.get("node_ids").and_then(Value::as_array) else {
        return Err(AppError::InvalidInput(
            "studio_select_nodes requires array field 'node_ids'".to_owned(),
        ));
    };

    let mut next_selected = BTreeSet::new();
    for entry in raw_ids {
        let Some(raw_u64) = entry.as_u64() else {
            return Err(AppError::InvalidInput(
                "studio_select_nodes 'node_ids' entries must be non-negative integers".to_owned(),
            ));
        };
        next_selected.insert(NodeId(raw_u64));
    }

    state.select_node(None);
    for id in &next_selected {
        state.toggle_select_node(*id);
    }

    let selected_ids: Vec<u64> = state.selected.iter().map(|id| id.get()).collect();
    state.status_message = if selected_ids.is_empty() {
        "Selection cleared via Live MCP".to_owned()
    } else {
        format!("Selected {} node(s) via Live MCP", selected_ids.len())
    };

    Ok(json!({
        "selected_node_ids": selected_ids,
        "count": state.selected.len(),
        "scene_revision": state.scene_revision,
    }))
}

fn tool_studio_set_view(state: &mut AppState, arguments: &Value) -> Result<Value, AppError> {
    let Some(raw_view) = arguments.get("view").and_then(Value::as_str) else {
        return Err(AppError::InvalidInput(
            "studio_set_view requires string field 'view'".to_owned(),
        ));
    };

    let view = parse_studio_view(raw_view).ok_or_else(|| {
        AppError::InvalidInput(format!(
            "unknown studio view '{raw_view}'; expected one of 3d, 2d, boq, audit, ai-diff, sync-cde, clash-coord, log"
        ))
    })?;

    state.set_studio_view(view);
    Ok(json!({
        "active_view": state.studio_view.slug(),
        "label": state.studio_view.label(),
        "scene_revision": state.scene_revision,
    }))
}

fn tool_studio_get_clashes(state: &AppState) -> Result<Value, AppError> {
    let clashes = serde_json::to_value(state.clash_session.clashes())
        .map_err(|err| AppError::InvalidInput(format!("failed to serialize clashes: {err}")))?;

    let linked_models: Vec<Value> = state
        .linked_models
        .iter()
        .map(|model| {
            json!({
                "id": model.id,
                "name": model.name,
                "discipline": model.discipline.to_string(),
                "revision": model.revision,
                "element_count": model.elements.len(),
            })
        })
        .collect();

    Ok(json!({
        "active_clash_count": state.active_clash_count(),
        "total_clash_count": state.clash_session.clashes().len(),
        "clashes": clashes,
        "linked_models": linked_models,
    }))
}

fn tool_studio_stage_proposal(state: &mut AppState, arguments: &Value) -> Result<Value, AppError> {
    let raw_json = if let Some(inner) = arguments.get("proposal") {
        match inner {
            Value::String(s) => s.clone(),
            other => serde_json::to_string(other).map_err(|err| {
                AppError::InvalidInput(format!("invalid proposal JSON payload: {err}"))
            })?,
        }
    } else if arguments.get("tool").is_some() {
        serde_json::to_string(arguments).map_err(|err| {
            AppError::InvalidInput(format!("invalid AiToolCall JSON payload: {err}"))
        })?
    } else {
        return Err(AppError::InvalidInput(
            "studio_stage_proposal requires an AiToolCall JSON object (directly or under 'proposal')"
                .to_owned(),
        ));
    };

    let call = parse_tool_call_json(&raw_json)?;
    if call.is_read_only() {
        return Err(AppError::InvalidInput(format!(
            "studio_stage_proposal requires a mutating proposal tool, got read-only '{}'",
            call.tool_name()
        )));
    }

    let summary = run_ai_tool_call(state, call)?;
    state.set_studio_view(StudioView::AiDiff);

    let staged_group = state.diff_session.groups().last();
    let staged_group_id = staged_group.map(|g| g.id);
    let label = staged_group.map_or("", |g| g.label.as_str());
    let pending_diff_groups = count_pending_diff_groups(state);

    Ok(json!({
        "staged_group_id": staged_group_id,
        "label": label,
        "summary": summary,
        "active_view": state.studio_view.slug(),
        "pending_diff_groups": pending_diff_groups,
        "scene_revision": state.scene_revision,
    }))
}

fn tool_canonical_ai(
    state: &mut AppState,
    tool_name: &str,
    arguments: &Value,
) -> Result<Value, AppError> {
    let raw_json = json!({
        "tool": tool_name,
        "args": arguments,
    })
    .to_string();
    let output = run_ai_tool_json(state, &raw_json)?;
    match serde_json::from_str::<Value>(&output) {
        Ok(parsed) => Ok(parsed),
        Err(_) => Ok(json!({
            "tool": tool_name,
            "summary": output,
        })),
    }
}

fn is_canonical_ai_tool_name(name: &str) -> bool {
    matches!(
        name,
        "query_by_bbox"
            | "query_by_kind"
            | "get_failing_verifications"
            | "query_cost_rate"
            | "query_code_thresholds"
            | "propose_commands"
            | "propose_rehost_orphan"
            | "propose_conflict_resolution"
    )
}

fn parse_studio_view(raw: &str) -> Option<StudioView> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "3d" | "model-3d" => Some(StudioView::Model3D),
        "2d" | "plan-2d" => Some(StudioView::PlanSheet2D),
        "boq" | "cost-boq" => Some(StudioView::CostBoq5D),
        "audit" | "code-audit" => Some(StudioView::CodeAudit),
        "ai-diff" => Some(StudioView::AiDiff),
        "sync-cde" => Some(StudioView::SyncCde),
        "clash-coord" => Some(StudioView::ClashCoord),
        "log" | "command-log" => Some(StudioView::CommandLog),
        _ => None,
    }
}

fn count_pending_diff_groups(state: &AppState) -> usize {
    state
        .diff_session
        .groups()
        .iter()
        .filter(|g| g.status == DiffReviewStatus::Pending)
        .count()
}

fn extract_request_id(obj: &Map<String, Value>) -> Result<&Value, Value> {
    static NULL_VALUE: Value = Value::Null;
    match obj.get("id") {
        None => Ok(&NULL_VALUE),
        Some(id @ (Value::String(_) | Value::Number(_) | Value::Null)) => Ok(id),
        Some(_) => Err(jsonrpc_error(
            &Value::Null,
            JSONRPC_INVALID_REQUEST,
            "Invalid Request: 'id' must be a string, number, or null",
        )),
    }
}

fn expect_optional_object_params(params: Option<&Value>) -> Result<(), &'static str> {
    match params {
        None | Some(Value::Null | Value::Object(_)) => Ok(()),
        Some(_) => Err("Invalid params: expected JSON object or null"),
    }
}

fn jsonrpc_result(id: &Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn jsonrpc_error(id: &Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into(),
        },
    })
}

fn call_tool_ok(text: String) -> Value {
    json!({
        "content": [{
            "type": "text",
            "text": text,
        }],
        "isError": false,
    })
}

fn call_tool_error(message: String) -> Value {
    json!({
        "content": [{
            "type": "text",
            "text": message,
        }],
        "isError": true,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::{Arc, Mutex};

    use aecr_pig::{Command, ContentHash, ElementGuid, NodeId, NodeKind, NodePayload, PigNode};
    use aecr_view::{OverlayState, RenderMode};
    use serde_json::{Value, json};
    use tokio::net::TcpListener;

    use super::{handle_live_mcp_rpc, live_mcp_router, live_studio_mcp_tools};
    use crate::error::AppError;
    use crate::state::{AppState, StudioView};

    fn parse_tool_result_json(rpc_resp: &Value) -> Result<Value, AppError> {
        let is_error = rpc_resp
            .get("result")
            .and_then(|r| r.get("isError"))
            .and_then(Value::as_bool)
            .ok_or_else(|| AppError::InvalidInput(format!("missing isError in {rpc_resp}")))?;
        if is_error {
            return Err(AppError::InvalidInput(format!(
                "tool returned error: {rpc_resp}"
            )));
        }
        let text = rpc_resp
            .get("result")
            .and_then(|r| r.get("content"))
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|item| item.get("text"))
            .and_then(Value::as_str)
            .ok_or_else(|| AppError::InvalidInput(format!("missing text content in {rpc_resp}")))?;
        serde_json::from_str(text)
            .map_err(|err| AppError::InvalidInput(format!("invalid tool JSON payload: {err}")))
    }

    async fn post_mcp(
        client: &reqwest::Client,
        url: &str,
        payload: &Value,
    ) -> Result<Value, AppError> {
        let response = client
            .post(url)
            .json(payload)
            .send()
            .await
            .map_err(|err| AppError::SyncHttp(format!("POST {url} failed: {err}")))?;
        if !response.status().is_success() {
            return Err(AppError::SyncHttp(format!(
                "POST {url} returned HTTP {}",
                response.status().as_u16()
            )));
        }
        response
            .json::<Value>()
            .await
            .map_err(|err| AppError::SyncHttp(format!("invalid JSON from {url}: {err}")))
    }

    #[test]
    fn live_studio_mcp_tools_exposes_13_unique_tools() {
        let tools = live_studio_mcp_tools();
        assert_eq!(tools.len(), 13);

        let names: BTreeSet<&str> = tools
            .iter()
            .filter_map(|t| t.get("name").and_then(Value::as_str))
            .collect();
        assert_eq!(names.len(), 13);
        for required in [
            "studio_get_session",
            "studio_select_nodes",
            "studio_set_view",
            "studio_get_clashes",
            "studio_stage_proposal",
            "query_by_bbox",
            "query_by_kind",
            "get_failing_verifications",
            "query_cost_rate",
            "query_code_thresholds",
            "propose_commands",
            "propose_rehost_orphan",
            "propose_conflict_resolution",
        ] {
            assert!(names.contains(required), "missing MCP tool '{required}'");
        }
    }

    #[test]
    fn handle_live_mcp_rpc_validates_errors_and_dispatches_canonical_ai_tools()
    -> Result<(), AppError> {
        let mut state = AppState::with_demo_scene()?;

        // Invalid JSON-RPC version returns -32600.
        let bad_ver = handle_live_mcp_rpc(
            &mut state,
            &json!({ "jsonrpc": "1.0", "id": 1, "method": "ping" }),
        );
        assert_eq!(
            bad_ver
                .get("error")
                .and_then(|e| e.get("code"))
                .and_then(Value::as_i64),
            Some(-32600)
        );

        // Unknown method returns -32601.
        let unknown_method = handle_live_mcp_rpc(
            &mut state,
            &json!({ "jsonrpc": "2.0", "id": 2, "method": "nope/method" }),
        );
        assert_eq!(
            unknown_method
                .get("error")
                .and_then(|e| e.get("code"))
                .and_then(Value::as_i64),
            Some(-32601)
        );

        // Unknown tool returns -32602.
        let unknown_tool = handle_live_mcp_rpc(
            &mut state,
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": "nonexistent_tool", "arguments": {} }
            }),
        );
        assert_eq!(
            unknown_tool
                .get("error")
                .and_then(|e| e.get("code"))
                .and_then(Value::as_i64),
            Some(-32602)
        );

        // Canonical aecr-ai tool dispatches cleanly via ai_bridge::run_ai_tool_json.
        let bbox_resp = handle_live_mcp_rpc(
            &mut state,
            &json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "query_by_bbox",
                    "arguments": {
                        "min": [-1.0, -1.0, -1.0],
                        "max": [14.0, 10.0, 5.0],
                        "limit": 20
                    }
                }
            }),
        );
        let bbox_payload = parse_tool_result_json(&bbox_resp)?;
        let returned = bbox_payload
            .get("returned")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        assert!(returned > 0);
        assert_eq!(state.ai_log.len(), 1);

        // Read-only AiToolCall passed to studio_stage_proposal returns isError: true.
        let bad_stage = handle_live_mcp_rpc(
            &mut state,
            &json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "studio_stage_proposal",
                    "arguments": {
                        "tool": "get_failing_verifications",
                        "args": { "tier": null }
                    }
                }
            }),
        );
        assert_eq!(
            bad_stage
                .get("result")
                .and_then(|r| r.get("isError"))
                .and_then(Value::as_bool),
            Some(true)
        );
        Ok(())
    }

    #[tokio::test]
    async fn live_mcp_http_server_inspects_selection_switches_view_and_stages_diff()
    -> Result<(), AppError> {
        let state = AppState::with_demo_scene()?;
        let initial_scene_rev = state.scene_revision;
        let initial_diff_groups = state.diff_session.groups().len();
        let shared = Arc::new(Mutex::new(state));

        let router = live_mcp_router(Arc::clone(&shared));
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let base_url = format!("http://{addr}");
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = reqwest::Client::builder()
            .build()
            .map_err(|err| AppError::SyncHttp(format!("failed to build reqwest client: {err}")))?;

        // 0. Health endpoint.
        let health_resp = client
            .get(format!("{base_url}/health"))
            .send()
            .await
            .map_err(|err| AppError::SyncHttp(format!("GET /health failed: {err}")))?;
        assert!(health_resp.status().is_success());
        let health_json: Value = health_resp
            .json()
            .await
            .map_err(|err| AppError::SyncHttp(format!("invalid /health JSON: {err}")))?;
        assert_eq!(
            health_json.get("status").and_then(Value::as_str),
            Some("ok")
        );
        assert_eq!(
            health_json.get("tool_count").and_then(Value::as_u64),
            Some(13)
        );

        let mcp_url = format!("{base_url}/mcp");

        // 1. initialize
        let init_resp = post_mcp(
            &client,
            &mcp_url,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {}
            }),
        )
        .await?;
        assert_eq!(
            init_resp
                .get("result")
                .and_then(|r| r.get("serverInfo"))
                .and_then(|s| s.get("name"))
                .and_then(Value::as_str),
            Some("aecr-studio-live-mcp")
        );

        // 2. tools/list (13 tools)
        let list_resp = post_mcp(
            &client,
            &mcp_url,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/list",
                "params": {}
            }),
        )
        .await?;
        let tools_arr = list_resp
            .get("result")
            .and_then(|r| r.get("tools"))
            .and_then(Value::as_array)
            .ok_or_else(|| AppError::InvalidInput("missing tools array".to_owned()))?;
        assert_eq!(tools_arr.len(), 13);

        // 3. studio_get_session
        let session_resp = post_mcp(
            &client,
            &mcp_url,
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "studio_get_session",
                    "arguments": {}
                }
            }),
        )
        .await?;
        let session = parse_tool_result_json(&session_resp)?;
        assert_eq!(
            session.get("active_view").and_then(Value::as_str),
            Some("model-3d")
        );
        assert_eq!(
            session.get("active_role").and_then(Value::as_str),
            Some("ARCH")
        );
        assert_eq!(session.get("theme").and_then(Value::as_str), Some("dark"));
        assert_eq!(
            session.get("linked_model_count").and_then(Value::as_u64),
            Some(3)
        );
        assert_eq!(session.get("selected_node_ids"), Some(&json!([14])));

        // 4. studio_select_nodes
        let select_resp = post_mcp(
            &client,
            &mcp_url,
            &json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "studio_select_nodes",
                    "arguments": { "node_ids": [14, 15] }
                }
            }),
        )
        .await?;
        let select_payload = parse_tool_result_json(&select_resp)?;
        assert_eq!(
            select_payload.get("selected_node_ids"),
            Some(&json!([14, 15]))
        );
        let rev_after_select = select_payload
            .get("scene_revision")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        assert!(rev_after_select > initial_scene_rev);

        // 5. studio_set_view
        let view_resp = post_mcp(
            &client,
            &mcp_url,
            &json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "studio_set_view",
                    "arguments": { "view": "clash-coord" }
                }
            }),
        )
        .await?;
        let view_payload = parse_tool_result_json(&view_resp)?;
        assert_eq!(
            view_payload.get("active_view").and_then(Value::as_str),
            Some("clash-coord")
        );

        // 6. studio_get_clashes
        let clashes_resp = post_mcp(
            &client,
            &mcp_url,
            &json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": {
                    "name": "studio_get_clashes",
                    "arguments": {}
                }
            }),
        )
        .await?;
        let clashes_payload = parse_tool_result_json(&clashes_resp)?;
        let active_clashes = clashes_payload
            .get("active_clash_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        assert!(active_clashes > 0);
        let linked_len = clashes_payload
            .get("linked_models")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        assert_eq!(linked_len, 3);

        // 7. studio_stage_proposal
        let proposed_id = NodeId(77);
        let proposal_cmd = Command::UpsertNode {
            node: PigNode {
                id: proposed_id,
                guid: ElementGuid::from_seed(b"live-mcp-proposed-canopy-77"),
                name: "Entry Canopy (Live MCP)".to_owned(),
                kind: NodeKind::SolidFeature,
                inputs: vec![NodeId(1)],
                anchors: Vec::new(),
                payload: NodePayload::BoxSolid {
                    origin: [12.0, 2.0, 3.1],
                    size: [2.2, 4.0, 0.18],
                },
                content_hash: ContentHash::ZERO,
            },
        };
        let stage_resp = post_mcp(
            &client,
            &mcp_url,
            &json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": {
                    "name": "studio_stage_proposal",
                    "arguments": {
                        "tool": "propose_commands",
                        "args": {
                            "group_label": "Add Entry Canopy",
                            "commands": [proposal_cmd]
                        }
                    }
                }
            }),
        )
        .await?;
        let stage_payload = parse_tool_result_json(&stage_resp)?;
        assert_eq!(
            stage_payload.get("active_view").and_then(Value::as_str),
            Some("ai-diff")
        );
        assert_eq!(
            stage_payload.get("label").and_then(Value::as_str),
            Some("Add Entry Canopy")
        );

        // Verify live AppState reflects selection, view, ghost overlay, and staged diff group.
        {
            let guard = shared
                .lock()
                .map_err(|_| AppError::InvalidInput("AppState lock poisoned".to_owned()))?;
            assert_eq!(guard.studio_view, StudioView::AiDiff);
            assert_eq!(guard.render_mode, RenderMode::DiffOverlay);
            assert!(guard.selected.contains(&NodeId(14)));
            assert!(guard.selected.contains(&NodeId(15)));
            assert_eq!(guard.diff_session.groups().len(), initial_diff_groups + 1);
            assert_eq!(guard.overlay_state_for(proposed_id), OverlayState::Added);
        }

        server_handle.abort();
        Ok(())
    }
}
