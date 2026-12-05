//! Sovereign AI Agent HTTP client (`blazr` / OpenAI-compatible `/v1/chat/completions` + MCP tools).

use aecr_ai::{AiToolCall, mcp_tool_definitions, parse_tool_call_json};
use serde_json::{Value, json};

use crate::ai_bridge::{AiLogEntry, run_ai_tool_call};
use crate::error::AppError;
use crate::state::AppState;

const DEFAULT_BASE_URL: &str = "http://127.0.0.1:8080/v1";
const DEFAULT_MODEL: &str = "default";
const DEFAULT_MAX_TOKENS: u32 = 1024;
const DEFAULT_TEMPERATURE: f32 = 0.0;

const SYSTEM_PROMPT: &str = "You are AECR Studio's Sovereign AEC/BIM engineering assistant. \
Inspect the Parametric Intent Graph using read-only MCP tools (query_by_bbox, query_by_kind, \
get_failing_verifications, query_cost_rate, query_code_thresholds). Propose geometry or graph \
changes exclusively via propose_commands, propose_rehost_orphan, or propose_conflict_resolution \
so every edit stages safely into the Spatial Diff review session.";

/// Endpoint and generation configuration for a Sovereign AI (`blazr` / OpenAI-compatible) server.
#[derive(Debug, Clone, PartialEq)]
pub struct AiEndpointConfig {
    /// Base URL of the OpenAI-compatible API (for example, `"http://127.0.0.1:8080/v1"`).
    pub base_url: String,
    /// Model identifier sent in the `/chat/completions` request payload.
    pub model: String,
    /// Optional bearer token sent via `Authorization: Bearer <key>`.
    pub api_key: Option<String>,
    /// Maximum number of completion tokens requested from the server.
    pub max_tokens: u32,
    /// Sampling temperature (`0.0` for deterministic tool calling).
    pub temperature: f32,
}

impl Default for AiEndpointConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_BASE_URL.to_owned(),
            model: DEFAULT_MODEL.to_owned(),
            api_key: None,
            max_tokens: DEFAULT_MAX_TOKENS,
            temperature: DEFAULT_TEMPERATURE,
        }
    }
}

impl AiEndpointConfig {
    /// Returns the full `/chat/completions` endpoint URL derived from `base_url`.
    #[must_use]
    pub fn chat_completions_url(&self) -> String {
        let trimmed = self.base_url.trim().trim_end_matches('/');
        format!("{trimmed}/chat/completions")
    }
}

/// Parsed assistant text and validated MCP tool calls from a `/v1/chat/completions` response.
#[derive(Debug, Clone, PartialEq)]
pub struct AiCompletionOutcome {
    /// Optional assistant natural-language message content.
    pub assistant_text: Option<String>,
    /// Ordered list of validated `aecr-ai` MCP tool calls requested by the model.
    pub tool_calls: Vec<AiToolCall>,
}

/// Builds an OpenAI-compatible `/v1/chat/completions` request body with all `aecr-ai` MCP tools.
#[must_use]
pub fn build_chat_request(prompt: &str, config: &AiEndpointConfig) -> Value {
    let tools: Vec<Value> = mcp_tool_definitions()
        .into_iter()
        .map(|def| {
            json!({
                "type": "function",
                "function": {
                    "name": def.name,
                    "description": def.description,
                    "parameters": def.input_schema,
                }
            })
        })
        .collect();

    json!({
        "model": config.model,
        "temperature": config.temperature,
        "max_tokens": config.max_tokens,
        "messages": [
            {
                "role": "system",
                "content": SYSTEM_PROMPT,
            },
            {
                "role": "user",
                "content": prompt,
            }
        ],
        "tools": tools,
        "tool_choice": "auto",
    })
}

/// Parses `choices[0].message` from an OpenAI-compatible `/v1/chat/completions` JSON response.
pub fn parse_chat_tool_calls(response_json: &Value) -> Result<AiCompletionOutcome, AppError> {
    let message = response_json
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
        .and_then(Value::as_object)
        .ok_or_else(|| {
            AppError::AiClient("chat completion response missing choices[0].message".to_owned())
        })?;

    let assistant_text = message
        .get("content")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned);

    let mut tool_calls = Vec::new();
    if let Some(raw_calls) = message.get("tool_calls").and_then(Value::as_array) {
        for (idx, item) in raw_calls.iter().enumerate() {
            let func = item
                .get("function")
                .and_then(Value::as_object)
                .ok_or_else(|| {
                    AppError::AiClient(format!("tool_calls[{idx}] missing 'function' object"))
                })?;

            let name = func
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .ok_or_else(|| {
                    AppError::AiClient(format!("tool_calls[{idx}].function missing 'name'"))
                })?;

            let args_value = match func.get("arguments") {
                Some(Value::String(raw_args)) => {
                    let trimmed = raw_args.trim();
                    if trimmed.is_empty() {
                        json!({})
                    } else {
                        serde_json::from_str::<Value>(trimmed).map_err(|err| {
                            AppError::AiClient(format!(
                                "tool_calls[{idx}] invalid arguments JSON for '{name}': {err}"
                            ))
                        })?
                    }
                }
                Some(Value::Object(map)) => Value::Object(map.clone()),
                Some(Value::Null) | None => json!({}),
                Some(_) => {
                    return Err(AppError::AiClient(format!(
                        "tool_calls[{idx}].function.arguments must be a JSON string or object"
                    )));
                }
            };

            let envelope = json!({
                "tool": name,
                "args": args_value,
            });
            let parsed = parse_tool_call_json(&envelope.to_string())?;
            tool_calls.push(parsed);
        }
    }

    Ok(AiCompletionOutcome {
        assistant_text,
        tool_calls,
    })
}

/// Sends a natural-language prompt to `{base_url}/chat/completions` and parses the response.
pub async fn send_ai_prompt(
    prompt: &str,
    config: &AiEndpointConfig,
) -> Result<AiCompletionOutcome, AppError> {
    let trimmed_prompt = prompt.trim();
    if trimmed_prompt.is_empty() {
        return Err(AppError::InvalidInput(
            "AI prompt must not be empty".to_owned(),
        ));
    }
    if config.base_url.trim().is_empty() {
        return Err(AppError::InvalidInput(
            "AI endpoint base_url must not be empty".to_owned(),
        ));
    }

    let payload = build_chat_request(trimmed_prompt, config);
    let client = reqwest::Client::builder()
        .build()
        .map_err(|err| AppError::AiClient(format!("failed to construct HTTP client: {err}")))?;

    let url = config.chat_completions_url();
    let mut request = client.post(&url).json(&payload);
    if let Some(key) = config
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty())
    {
        request = request.bearer_auth(key);
    }

    let response = request
        .send()
        .await
        .map_err(|err| AppError::AiClient(format!("request to {url} failed: {err}")))?;

    let status = response.status();
    if !status.is_success() {
        let body = response
            .text()
            .await
            .unwrap_or_else(|_| "<unreadable error body>".to_owned());
        return Err(AppError::AiClient(format!(
            "HTTP {} from {url}: {body}",
            status.as_u16()
        )));
    }

    let response_json: Value = response
        .json()
        .await
        .map_err(|err| AppError::AiClient(format!("invalid JSON response from {url}: {err}")))?;

    parse_chat_tool_calls(&response_json)
}

/// Applies an [`AiCompletionOutcome`] to `state`, executing read tools, staging proposals, and logging assistant text.
pub fn apply_ai_outcome(
    state: &mut AppState,
    outcome: &AiCompletionOutcome,
) -> Result<String, AppError> {
    let mut read_count = 0usize;
    let mut staged_count = 0usize;

    for call in &outcome.tool_calls {
        let is_read = call.is_read_only();
        let _ = run_ai_tool_call(state, call.clone())?;
        if is_read {
            read_count += 1;
        } else {
            staged_count += 1;
        }
    }

    if let Some(text) = &outcome.assistant_text {
        let seq = (state.ai_log.len() as u64).saturating_add(1);
        let first_line = first_trimmed_line(text);
        let summary = match first_line.char_indices().nth(96) {
            Some((idx, _)) => format!("Assistant: {}...", &first_line[..idx]),
            None => format!("Assistant: {first_line}"),
        };
        state.ai_log.push(AiLogEntry {
            seq,
            tool_name: "assistant".to_owned(),
            is_read_only: true,
            summary,
            output: text.clone(),
        });
    }

    let summary = match (read_count, staged_count, outcome.assistant_text.as_deref()) {
        (0, 0, Some(text)) => {
            let line = first_trimmed_line(text);
            format!("AI response: {line}")
        }
        (0, 0, None) => "AI returned an empty completion".to_owned(),
        (r, s, _) if s > 0 && r > 0 => {
            format!("AI executed {r} query(s) and staged {s} proposal(s)")
        }
        (_, s, _) if s > 0 => format!("AI staged {s} proposal(s) into Spatial Diff"),
        (r, _, _) => format!("AI executed {r} read query(s)"),
    };
    state.status_message = summary.clone();
    Ok(summary)
}

fn first_trimmed_line(text: &str) -> &str {
    text.lines().next().unwrap_or(text).trim()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use aecr_ai::mcp_tool_definitions;
    use aecr_pig::{Command, ContentHash, ElementGuid, NodeId, NodeKind, NodePayload, PigNode};
    use aecr_view::OverlayState;
    use axum::routing::post;
    use axum::{Json, Router};
    use serde_json::{Value, json};
    use tokio::net::TcpListener;

    use super::{
        AiEndpointConfig, apply_ai_outcome, build_chat_request, parse_chat_tool_calls,
        send_ai_prompt,
    };
    use crate::error::AppError;
    use crate::state::{AppState, DockTab};

    #[test]
    fn builds_openai_request_with_all_mcp_tools() -> Result<(), AppError> {
        let config = AiEndpointConfig::default();
        assert_eq!(
            config.chat_completions_url(),
            "http://127.0.0.1:8080/v1/chat/completions"
        );

        let req = build_chat_request("Check failing verifications and add a plinth", &config);
        assert_eq!(req.get("model").and_then(Value::as_str), Some("default"));
        assert_eq!(req.get("tool_choice").and_then(Value::as_str), Some("auto"));

        let messages = req
            .get("messages")
            .and_then(Value::as_array)
            .ok_or_else(|| AppError::InvalidInput("missing messages array".to_owned()))?;
        assert_eq!(messages.len(), 2);
        assert_eq!(
            messages[0].get("role").and_then(Value::as_str),
            Some("system")
        );
        assert_eq!(
            messages[1].get("role").and_then(Value::as_str),
            Some("user")
        );

        let tools = req
            .get("tools")
            .and_then(Value::as_array)
            .ok_or_else(|| AppError::InvalidInput("missing tools array".to_owned()))?;
        let expected_defs = mcp_tool_definitions();
        assert_eq!(tools.len(), expected_defs.len());

        let emitted_names: BTreeSet<&str> = tools
            .iter()
            .filter_map(|t| {
                assert_eq!(t.get("type").and_then(Value::as_str), Some("function"));
                let func = t.get("function")?;
                assert!(func.get("parameters").is_some());
                func.get("name").and_then(Value::as_str)
            })
            .collect();
        for def in &expected_defs {
            assert!(emitted_names.contains(def.name.as_str()));
        }
        Ok(())
    }

    #[test]
    fn parses_tool_calls_and_applies_read_and_mutating_proposals_into_spatial_diff()
    -> Result<(), AppError> {
        let mut state = AppState::with_demo_scene()?;
        let initial_groups = state.diff_session.groups().len();
        let initial_nodes = state.bus.graph().nodes().len();

        let proposed_id = NodeId(77);
        let propose_args = json!({
            "group_label": "Add AI Canopy Beam",
            "commands": [
                Command::UpsertNode {
                    node: PigNode {
                        id: proposed_id,
                        guid: ElementGuid::from_seed(b"ai-canopy-beam-77"),
                        name: "AI Canopy Beam".to_owned(),
                        kind: NodeKind::SolidFeature,
                        inputs: Vec::new(),
                        anchors: Vec::new(),
                        payload: NodePayload::BoxSolid {
                            origin: [1.0, 1.0, 3.2],
                            size: [4.0, 0.3, 0.3],
                        },
                        content_hash: ContentHash::ZERO,
                    },
                }
            ]
        });

        let response = json!({
            "id": "chatcmpl-test-1",
            "object": "chat.completion",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "Checked verifications and staged the canopy beam proposal.",
                    "tool_calls": [
                        {
                            "id": "call_1",
                            "type": "function",
                            "function": {
                                "name": "get_failing_verifications",
                                "arguments": "{\"tier\":null}"
                            }
                        },
                        {
                            "id": "call_2",
                            "type": "function",
                            "function": {
                                "name": "propose_commands",
                                "arguments": propose_args.to_string()
                            }
                        }
                    ]
                },
                "finish_reason": "tool_calls"
            }]
        });

        let outcome = parse_chat_tool_calls(&response)?;
        assert_eq!(outcome.tool_calls.len(), 2);
        assert!(outcome.assistant_text.is_some());

        let summary = apply_ai_outcome(&mut state, &outcome)?;
        assert!(summary.contains("1 query(s)"));
        assert!(summary.contains("1 proposal(s)"));
        assert_eq!(state.bus.graph().nodes().len(), initial_nodes);
        assert_eq!(state.diff_session.groups().len(), initial_groups + 1);
        assert_eq!(state.active_dock_tab, DockTab::AiDiff);
        assert_eq!(state.overlay_state_for(proposed_id), OverlayState::Added);
        // 1 read tool + 1 staged proposal + 1 assistant message log entry.
        assert_eq!(state.ai_log.len(), 3);
        assert_eq!(state.ai_log[2].tool_name, "assistant");
        Ok(())
    }

    #[tokio::test]
    async fn in_process_axum_mock_blazr_server_roundtrips_chat_completion_and_stages_diff()
    -> Result<(), AppError> {
        let proposed_id = NodeId(88);
        let propose_args = json!({
            "group_label": "Mock Blazr Entry Wall",
            "commands": [
                Command::UpsertNode {
                    node: PigNode {
                        id: proposed_id,
                        guid: ElementGuid::from_seed(b"mock-blazr-entry-wall-88"),
                        name: "Mock Entry Wall".to_owned(),
                        kind: NodeKind::SolidFeature,
                        inputs: Vec::new(),
                        anchors: Vec::new(),
                        payload: NodePayload::BoxSolid {
                            origin: [6.0, 0.2, 0.3],
                            size: [3.0, 0.25, 3.0],
                        },
                        content_hash: ContentHash::ZERO,
                    },
                }
            ]
        });
        let propose_args_str = propose_args.to_string();

        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |Json(req_body): Json<Value>| {
                let args_str = propose_args_str.clone();
                async move {
                    let has_tools = req_body
                        .get("tools")
                        .and_then(Value::as_array)
                        .is_some_and(|t| t.len() == 8);
                    let content = if has_tools {
                        "Staged Mock Blazr Entry Wall for review."
                    } else {
                        "Missing tools in request."
                    };
                    Json(json!({
                        "id": "chatcmpl-blazr-local",
                        "object": "chat.completion",
                        "choices": [{
                            "index": 0,
                            "message": {
                                "role": "assistant",
                                "content": content,
                                "tool_calls": [{
                                    "id": "call_blazr_1",
                                    "type": "function",
                                    "function": {
                                        "name": "propose_commands",
                                        "arguments": args_str
                                    }
                                }]
                            },
                            "finish_reason": "tool_calls"
                        }]
                    }))
                }
            }),
        );

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let config = AiEndpointConfig {
            base_url: format!("http://{addr}/v1"),
            model: "blazr-local-q4".to_owned(),
            api_key: Some("sovereign-test-token".to_owned()),
            max_tokens: 512,
            temperature: 0.0,
        };

        let outcome = send_ai_prompt("Stage an entry wall on the south bay", &config).await?;
        assert_eq!(outcome.tool_calls.len(), 1);
        assert_eq!(
            outcome.assistant_text.as_deref(),
            Some("Staged Mock Blazr Entry Wall for review.")
        );

        let mut state = AppState::with_demo_scene()?;
        let initial_groups = state.diff_session.groups().len();
        let initial_nodes = state.bus.graph().nodes().len();

        let summary = apply_ai_outcome(&mut state, &outcome)?;
        assert!(summary.contains("staged 1 proposal(s)"));
        assert_eq!(state.bus.graph().nodes().len(), initial_nodes);
        assert_eq!(state.diff_session.groups().len(), initial_groups + 1);
        assert_eq!(state.overlay_state_for(proposed_id), OverlayState::Added);
        assert!(
            state
                .diff_session
                .groups()
                .iter()
                .any(|g| g.label == "Mock Blazr Entry Wall")
        );

        server_handle.abort();
        Ok(())
    }
}
