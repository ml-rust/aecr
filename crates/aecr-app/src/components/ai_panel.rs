//! Sovereign AI MCP tool runner, call history log, and Spatial Diff review panel.

use aecr_ai::{AiToolCall, DiffReviewStatus, mcp_tool_definitions};
use aecr_cost::format_minor_units;
use dioxus_native::prelude::*;

use crate::ai_bridge::{run_ai_boq_summary, run_ai_tool_call, run_ai_tool_json};
use crate::state::AppState;
use crate::viewport_bridge::{SharedViewportBridge, sync_bridge};

const JSON_PLACEHOLDER: &str = r#"{"tool":"get_failing_verifications","args":{"tier":null}}"#;

/// Sovereign AI tool dispatch controls, MCP call log, and Spatial Diff Accept/Reject/Commit UI.
#[component]
pub fn AiPanel() -> Element {
    let mut state = use_context::<Signal<AppState>>();
    let bridge = use_context::<CopyValue<SharedViewportBridge>>();
    let mut json_input = use_signal(String::new);

    let tool_count = mcp_tool_definitions().len();
    let (groups, ai_log) = {
        let app = state.read();
        let recent_log: Vec<_> = app.ai_log.iter().rev().take(8).cloned().collect();
        (app.diff_session.groups().to_vec(), recent_log)
    };
    let has_accepted = groups
        .iter()
        .any(|g| g.status == DiffReviewStatus::Accepted);

    rsx! {
        div { class: "ai-panel",
            div { class: "ai-toolbar",
                span { class: "badge badge-selected", "MCP Tools: {tool_count}" }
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
                        let raw = json_input.read().clone();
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
