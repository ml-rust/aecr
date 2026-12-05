//! Sovereign AI MCP tool runner, call history log, and Spatial Diff review panel.

use aecr_ai::{AiToolCall, DiffReviewStatus};
use aecr_cost::format_minor_units;
use dioxus_native::prelude::*;

use crate::ai_bridge::{run_ai_boq_summary, run_ai_tool_call, run_ai_tool_json};
use crate::ai_client::{apply_ai_outcome, send_ai_prompt};
use crate::live_mcp::live_studio_mcp_tools;
use crate::state::AppState;
use crate::viewport_bridge::{SharedViewportBridge, sync_bridge};

const JSON_PLACEHOLDER: &str = r#"{"tool":"get_failing_verifications","args":{"tier":null}}"#;
const PROMPT_PLACEHOLDER: &str = "Ask blazr / AI...";

/// Sovereign AI tool dispatch controls, MCP call log, and Spatial Diff Accept/Reject/Commit UI.
#[component]
pub fn AiPanel() -> Element {
    let mut state = use_context::<Signal<AppState>>();
    let bridge = use_context::<CopyValue<SharedViewportBridge>>();
    let mut prompt_input = use_signal(String::new);
    let mut ai_busy = use_signal(|| false);
    let mut json_input = use_signal(String::new);

    let tool_count = live_studio_mcp_tools().len();
    let (groups, ai_log, endpoint_header) = {
        let app = state.read();
        let recent_log: Vec<_> = app.ai_log.iter().rev().take(8).cloned().collect();
        (
            app.diff_session.groups().to_vec(),
            recent_log,
            format!(
                "Endpoint: {} · Model: {}",
                app.ai_endpoint.base_url, app.ai_endpoint.model
            ),
        )
    };
    let has_accepted = groups
        .iter()
        .any(|g| g.status == DiffReviewStatus::Accepted);
    let is_busy = *ai_busy.read();

    rsx! {
        div { class: "ai-panel",
            div { class: "ai-toolbar",
                span { class: "badge badge-selected", "Sovereign AI" }
                span { class: "inspector-field-label", "{endpoint_header}" }
            }

            div { class: "ai-json-row",
                input {
                    class: "command-input",
                    r#type: "text",
                    placeholder: PROMPT_PLACEHOLDER,
                    disabled: is_busy,
                    value: "{prompt_input}",
                    oninput: move |evt| prompt_input.set(evt.value()),
                }
                button {
                    class: "btn btn-active",
                    disabled: is_busy,
                    onclick: move |_| {
                        let prompt = prompt_input.read().trim().to_owned();
                        if prompt.is_empty() {
                            state.write().status_message = "AI prompt must not be empty".to_owned();
                            return;
                        }
                        let config = state.read().ai_endpoint.clone();
                        ai_busy.set(true);
                        state.write().status_message = format!("Asking {}...", config.model);
                        spawn(async move {
                            let result = send_ai_prompt(&prompt, &config).await;
                            {
                                let mut app = state.write();
                                match result {
                                    Ok(outcome) => {
                                        if let Err(err) = apply_ai_outcome(&mut app, &outcome) {
                                            app.status_message = format!("AI apply error: {err}");
                                        } else {
                                            sync_bridge(&bridge.read(), &app);
                                        }
                                    }
                                    Err(err) => {
                                        app.status_message = format!("AI request error: {err}");
                                    }
                                }
                            }
                            ai_busy.set(false);
                        });
                    },
                    if is_busy { "Sending..." } else { "Ask AI" }
                }
            }

            div { class: "ai-toolbar",
                span { class: "badge badge-selected", "LIVE MCP: {tool_count} TOOLS" }
                button {
                    class: "btn",
                    onclick: move |_| {
                        run_ai_action(state, None, "AI", |app| {
                            run_ai_tool_call(
                                app,
                                AiToolCall::GetFailingVerifications { tier: None },
                            )
                        });
                    },
                    "Failing Checks"
                }
                button {
                    class: "btn",
                    onclick: move |_| run_ai_action(state, None, "AI", run_ai_boq_summary),
                    "Cost Summary"
                }
                button {
                    class: "btn",
                    onclick: move |_| {
                        run_ai_action(state, None, "AI", |app| {
                            run_ai_tool_call(
                                app,
                                AiToolCall::QueryByBbox {
                                    min: [-1000.0, -1000.0, -1000.0],
                                    max: [1000.0, 1000.0, 1000.0],
                                    limit: 50,
                                },
                            )
                        });
                    },
                    "Query All BBox"
                }
                button {
                    class: "btn btn-active",
                    disabled: !has_accepted,
                    onclick: move |_| {
                        run_ai_action(
                            state,
                            Some(bridge),
                            "Commit",
                            AppState::commit_accepted_diffs,
                        );
                    },
                    "Commit Accepted"
                }
            }

            div { class: "ai-json-row",
                input {
                    class: "command-input",
                    r#type: "text",
                    placeholder: JSON_PLACEHOLDER,
                    value: "{json_input}",
                    oninput: move |evt| json_input.set(evt.value()),
                }
                button {
                    class: "btn btn-active",
                    onclick: move |_| {
                        let raw = json_input.read();
                        let mut app = state.write();
                        if let Err(err) = run_ai_tool_json(&mut app, &raw) {
                            app.status_message = format!("AI tool error: {err}");
                        } else {
                            sync_bridge(&bridge.read(), &app);
                        }
                    },
                    "Run Tool"
                }
            }

            if groups.is_empty() {
                div { class: "empty-hint", "No staged AI Spatial Diff groups." }
            } else {
                for group in groups {
                    {
                        let gid = group.id;
                        let cost_label = match (group.estimated_cost_delta_minor, group.currency.as_ref()) {
                            (Some(delta), Some(cur)) => format!("{} {}", cur.0, format_minor_units(delta, cur)),
                            _ => "N/A".to_owned(),
                        };
                        let diff_summary = format!(
                            "+{} / ~{} / -{} nodes · Cost delta: {} · Status: {:?}",
                            group.added_nodes.len(),
                            group.modified_nodes.len(),
                            group.removed_nodes.len(),
                            cost_label,
                            group.status
                        );
                        rsx! {
                            div { key: "{gid}", class: "diff-card",
                                div {
                                    strong { "#{gid} {group.label}" }
                                    div { class: "inspector-field-label", "{diff_summary}" }
                                }
                                div { class: "toolbar-group",
                                    button {
                                        class: "btn btn-accept",
                                        disabled: group.status != DiffReviewStatus::Pending,
                                        onclick: move |_| {
                                            run_ai_action(state, Some(bridge), "Accept", |app| {
                                                app.accept_diff_group(gid)
                                            });
                                        },
                                        "Accept"
                                    }
                                    button {
                                        class: "btn btn-reject",
                                        disabled: group.status != DiffReviewStatus::Pending,
                                        onclick: move |_| {
                                            run_ai_action(state, Some(bridge), "Reject", |app| {
                                                app.reject_diff_group(gid)
                                            });
                                        },
                                        "Reject"
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if !ai_log.is_empty() {
                div { class: "ai-log-list",
                    for entry in ai_log {
                        {
                            let kind_badge = if entry.is_read_only {
                                "badge-selected"
                            } else {
                                "badge-added"
                            };
                            let kind_text = if entry.is_read_only { "READ" } else { "STAGE" };
                            rsx! {
                                div { key: "{entry.seq}", class: "ai-log-entry",
                                    div { class: "toolbar-group",
                                        span { class: "badge {kind_badge}", "{kind_text}" }
                                        span { class: "inspector-value-mono", "#{entry.seq} {entry.tool_name}" }
                                        span { class: "inspector-field-label", "{entry.summary}" }
                                    }
                                    pre { class: "ai-log-output", "{entry.output}" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn run_ai_action<T, E: std::fmt::Display>(
    mut state: Signal<AppState>,
    bridge: Option<CopyValue<SharedViewportBridge>>,
    label: &str,
    op: impl FnOnce(&mut AppState) -> Result<T, E>,
) {
    let mut app = state.write();
    if let Err(err) = op(&mut app) {
        app.status_message = format!("{label} error: {err}");
    }
    if let Some(bridge) = bridge {
        sync_bridge(&bridge.read(), &app);
    }
}
