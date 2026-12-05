//! Bottom tabbed dock: Diagnostics, AI Diff & MCP Tools, 5D Cost BOQ, CDE Sync, and Command Log.

use aecr_cost::format_minor_units;
use aecr_pig::VerificationState;
use dioxus_native::prelude::*;

use crate::components::ai_panel::AiPanel;
use crate::components::cde_panel::CdePanel;
use crate::state::{AppState, DockTab};

/// Tabbed bottom engineering dock.
#[component]
pub fn BottomDock() -> Element {
    let mut state = use_context::<Signal<AppState>>();
    let active_tab = state.read().active_dock_tab;

    let tabs = [
        (DockTab::Diagnostics, "Diagnostics"),
        (DockTab::AiDiff, "AI Diff & Tools"),
        (DockTab::CostBoq, "Cost BOQ"),
        (DockTab::CdeSync, "CDE Sync"),
        (DockTab::CommandLog, "Command Log"),
    ];

    rsx! {
        section { class: "dock-panel",
            div { class: "dock-tabs",
                for (tab, label) in tabs {
                    button {
                        key: "{label}",
                        class: if active_tab == tab { "btn btn-active" } else { "btn" },
                        onclick: move |_| {
                            state.write().active_dock_tab = tab;
                        },
                        "{label}"
                    }
                }
            }
            div { class: "panel-scroll",
                match active_tab {
                    DockTab::Diagnostics => rsx! { DiagnosticsTab {} },
                    DockTab::AiDiff => rsx! { AiPanel {} },
                    DockTab::CostBoq => rsx! { CostBoqTab {} },
                    DockTab::CdeSync => rsx! { CdePanel {} },
                    DockTab::CommandLog => rsx! { CommandLogTab {} },
                }
            }
        }
    }
}

#[component]
fn DiagnosticsTab() -> Element {
    let state = use_context::<Signal<AppState>>();
    let records: Vec<_> = state
        .read()
        .verification
        .records()
        .values()
        .cloned()
        .collect();

    rsx! {
        table { class: "dock-table",
            thead {
                tr {
                    th { "Check" }
                    th { "Tier" }
                    th { "State" }
                    th { "Rev" }
                    th { "Diagnostics" }
                }
            }
            tbody {
                for rec in records {
                    {
                        let badge = match rec.state {
                            VerificationState::FreshPass => "badge-added",
                            VerificationState::FreshFail => "badge-failing",
                            VerificationState::Stale | VerificationState::Unchecked => "badge-modified",
                        };
                        let summary = if rec.diagnostics.is_empty() {
                            "No findings".to_owned()
                        } else {
                            rec.diagnostics
                                .iter()
                                .map(|d| format!("[{}] {}", d.code, d.message))
                                .collect::<Vec<_>>()
                                .join(" | ")
                        };
                        rsx! {
                            tr { key: "{rec.check:?}",
                                td { "{rec.check:?}" }
                                td { "{rec.tier:?}" }
                                td { span { class: "badge {badge}", "{rec.state:?}" } }
                                td { "{rec.revision.get()}" }
                                td { "{summary}" }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn CostBoqTab() -> Element {
    let state = use_context::<Signal<AppState>>();
    let boq = state.read().boq.clone();

    match boq {
        Some(doc) => {
            let total = doc.total_formatted();
            let currency = doc.currency.0.clone();
            rsx! {
                div {
                    div { class: "inspector-value-mono", style: "margin-bottom: 6px;",
                        "Total ({currency}): {total} · Region: {doc.region.as_str()} · Lines: {doc.lines.len()}"
                    }
                    table { class: "dock-table",
                        thead {
                            tr {
                                th { "#" }
                                th { "Code" }
                                th { "Description" }
                                th { "Net Qty" }
                                th { "Unit" }
                                th { "Amount ({currency})" }
                            }
                        }
                        tbody {
                            for line in doc.lines {
                                {
                                    let amount = format_minor_units(line.amount_minor, &doc.currency);
                                    rsx! {
                                        tr { key: "{line.item_no}",
                                            td { "{line.item_no}" }
                                            td { "{line.rate_code}" }
                                            td { "{line.description}" }
                                            td { "{line.net_qty:.2}" }
                                            td { "{line.unit:?}" }
                                            td { "{amount}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        None => rsx! {
            div { class: "empty-hint", "No BOQ compiled for the current scene." }
        },
    }
}

#[component]
fn CommandLogTab() -> Element {
    let state = use_context::<Signal<AppState>>();
    let history = state.read().bus.history().to_vec();

    rsx! {
        table { class: "dock-table",
            thead {
                tr {
                    th { "Seq" }
                    th { "Rev" }
                    th { "Actor" }
                    th { "Commands" }
                    th { "Affected" }
                    th { "Post Hash" }
                }
            }
            tbody {
                for rec in history.into_iter().rev() {
                    {
                        let short_hash: String = rec.post_root_hash.to_hex().chars().take(12).collect();
                        rsx! {
                            tr { key: "{rec.seq}",
                                td { "{rec.seq}" }
                                td { "{rec.revision.get()}" }
                                td { "{rec.actor.as_str()}" }
                                td { "{rec.commands.len()}" }
                                td { "{rec.affected_nodes.len()}" }
                                td { "{short_hash}" }
                            }
                        }
                    }
                }
            }
        }
    }
}
