//! ISO 19650 Common Data Environment (CDE) workset borrow locks and promotion gate panel.

use aecr_sync::CdeState;
use dioxus_native::prelude::*;

use crate::cde::PromotionDecision;
use crate::state::AppState;

/// ISO 19650 CDE status, workset borrow locks, and promotion controls.
#[component]
pub fn CdePanel() -> Element {
    let state = use_context::<Signal<AppState>>();

    let (
        container_code,
        cde_state,
        suitability,
        revision,
        actor,
        sync_summary,
        leases,
        has_selection,
        shared_decision,
        published_decision,
    ) = {
        let app = state.read();
        (
            app.cde.container_id().canonical_code(),
            app.cde.state(),
            app.cde.metadata.suitability,
            app.cde.metadata.revision.clone(),
            app.cde.actor.as_str().to_owned(),
            app.cde.last_sync_summary.clone(),
            app.cde.active_leases(),
            !app.selected.is_empty(),
            app.check_cde_promotion(CdeState::Shared),
            app.check_cde_promotion(CdeState::Published),
        )
    };

    let has_leases = !leases.is_empty();

    let state_badge = match cde_state {
        CdeState::WorkInProgress => "badge-modified",
        CdeState::Shared => "badge-selected",
        CdeState::Published => "badge-added",
        CdeState::Archived => "badge-unchanged",
    };

    let (gate_label, gate_badge, gate_reasons) = match cde_state {
        CdeState::WorkInProgress => match &shared_decision {
            PromotionDecision::Allowed => {
                ("Gate (WIP -> Shared): READY", "badge-added", Vec::new())
            }
            PromotionDecision::Blocked(reasons) => (
                "Gate (WIP -> Shared): BLOCKED",
                "badge-failing",
                reasons.clone(),
            ),
        },
        CdeState::Shared => match &published_decision {
            PromotionDecision::Allowed => (
                "Gate (Shared -> Published): READY",
                "badge-added",
                Vec::new(),
            ),
            PromotionDecision::Blocked(reasons) => (
                "Gate (Shared -> Published): BLOCKED",
                "badge-failing",
                reasons.clone(),
            ),
        },
        CdeState::Published => ("Container Published (Immutable)", "badge-added", Vec::new()),
        CdeState::Archived => (
            "Container Archived (Immutable)",
            "badge-unchanged",
            Vec::new(),
        ),
    };

    rsx! {
        div { class: "cde-panel",
            div { class: "cde-header",
                div { class: "toolbar-group",
                    span { class: "inspector-value-mono", "{container_code}" }
                    span { class: "badge {state_badge}", "{cde_state}" }
                    span { class: "badge badge-unchanged", "{suitability} · {revision}" }
                    span { class: "inspector-field-label", "Actor: {actor}" }
                }
                div { class: "toolbar-group",
                    button {
                        class: "btn",
                        disabled: !has_selection || cde_state == CdeState::Published || cde_state == CdeState::Archived,
                        onclick: move |_| run_cde_action(state, "Borrow", AppState::borrow_selected),
                        "Borrow Selected"
                    }
                    button {
                        class: "btn",
                        disabled: !has_leases,
                        onclick: move |_| run_cde_action(state, "Release", AppState::release_selected),
                        "Release Selected"
                    }
                    button {
                        class: "btn btn-accept",
                        disabled: cde_state != CdeState::WorkInProgress,
                        onclick: move |_| {
                            run_cde_action(state, "Promote", |app| {
                                app.promote_cde(CdeState::Shared, None)
                            });
                        },
                        "Promote -> Shared"
                    }
                    button {
                        class: "btn btn-active",
                        disabled: cde_state != CdeState::Shared,
                        onclick: move |_| {
                            run_cde_action(state, "Publish", |app| {
                                app.promote_cde(CdeState::Published, None)
                            });
                        },
                        "Promote -> Published"
                    }
                }
            }

            div { class: "cde-meta-row",
                span { class: "badge {gate_badge}", "{gate_label}" }
                span { class: "inspector-field-label", "{sync_summary}" }
            }

            if !gate_reasons.is_empty() {
                div { class: "cde-blockers",
                    for reason in gate_reasons {
                        div { key: "{reason}", class: "inspector-field-label", "• {reason}" }
                    }
                }
            }

            if leases.is_empty() {
                div { class: "empty-hint", "No active workset borrow locks." }
            } else {
                table { class: "dock-table",
                    thead {
                        tr {
                            th { "Node" }
                            th { "Owner" }
                            th { "Acquired (ns)" }
                        }
                    }
                    tbody {
                        for (node_id, lease) in leases {
                            tr { key: "{node_id.get()}",
                                td { "#{node_id.get()}" }
                                td { "{lease.owner.as_str()}" }
                                td { "{lease.acquired_utc_ns}" }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn run_cde_action<T, E: std::fmt::Display>(
    mut state: Signal<AppState>,
    label: &str,
    op: impl FnOnce(&mut AppState) -> Result<T, E>,
) {
    let mut app = state.write();
    if let Err(err) = op(&mut app) {
        app.status_message = format!("{label} error: {err}");
    }
}
