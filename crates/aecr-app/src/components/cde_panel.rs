//! ISO 19650 Common Data Environment (CDE) workset borrow locks and promotion gate panel.

use aecr_sync::CdeState;
use dioxus_native::prelude::*;

use crate::cde::PromotionDecision;
use crate::state::AppState;
use crate::sync_http::{sync_remote_pull, sync_remote_push_as};
use crate::viewport_bridge::{SharedViewportBridge, sync_bridge};

/// ISO 19650 CDE status, workset borrow locks, and promotion controls.
#[component]
pub fn CdePanel() -> Element {
    let mut state = use_context::<Signal<AppState>>();
    let bridge = use_context::<CopyValue<SharedViewportBridge>>();
    let mut sync_busy = use_signal(|| false);

    let (
        container_code,
        cde_state,
        suitability,
        revision,
        actor,
        has_sync_url,
        sync_url_label,
        sync_summary,
        leases,
        has_selection,
        gate_decision,
    ) = {
        let app = state.read();
        let cde_state = app.cde.state();
        let gate_decision = match cde_state {
            CdeState::WorkInProgress => Some(app.check_cde_promotion(CdeState::Shared)),
            CdeState::Shared => Some(app.check_cde_promotion(CdeState::Published)),
            CdeState::Published | CdeState::Archived => None,
        };
        let sync_url_label = app.cde.sync_url.as_deref().map_or_else(
            || "Sync Server: offline (use 'sync-url <url>')".to_owned(),
            |u| format!("Sync Server: {u}"),
        );
        (
            app.cde.container_id().canonical_code(),
            cde_state,
            app.cde.metadata.suitability,
            app.cde.metadata.revision.clone(),
            app.cde.actor.as_str().to_owned(),
            app.cde.sync_url.is_some(),
            sync_url_label,
            app.cde.last_sync_summary.clone(),
            app.cde.active_leases(),
            !app.selected.is_empty(),
            gate_decision,
        )
    };

    let has_leases = !leases.is_empty();
    let is_busy = *sync_busy.read();

    let state_badge = match cde_state {
        CdeState::WorkInProgress => "badge-modified",
        CdeState::Shared => "badge-selected",
        CdeState::Published => "badge-added",
        CdeState::Archived => "badge-unchanged",
    };

    let (gate_label, gate_badge, gate_reasons) = match (cde_state, gate_decision) {
        (CdeState::WorkInProgress, Some(PromotionDecision::Allowed)) => {
            ("Gate (WIP -> Shared): READY", "badge-added", Vec::new())
        }
        (CdeState::WorkInProgress, Some(PromotionDecision::Blocked(reasons))) => {
            ("Gate (WIP -> Shared): BLOCKED", "badge-failing", reasons)
        }
        (CdeState::Shared, Some(PromotionDecision::Allowed)) => (
            "Gate (Shared -> Published): READY",
            "badge-added",
            Vec::new(),
        ),
        (CdeState::Shared, Some(PromotionDecision::Blocked(reasons))) => (
            "Gate (Shared -> Published): BLOCKED",
            "badge-failing",
            reasons,
        ),
        (CdeState::Published, _) => ("Container Published (Immutable)", "badge-added", Vec::new()),
        (CdeState::Archived, _) | (_, None) => (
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

            div { class: "cde-meta-row",
                span { class: "inspector-value-mono", "{sync_url_label}" }
                if has_sync_url {
                    div { class: "toolbar-group",
                        button {
                            class: "btn btn-active",
                            disabled: is_busy,
                            onclick: move |_| {
                                let Some(url) = state.read().cde.sync_url.clone() else {
                                    return;
                                };
                                let (bus_snapshot, actor_id) = {
                                    let app = state.read();
                                    (app.bus.clone(), app.cde.actor.clone())
                                };
                                sync_busy.set(true);
                                state.write().status_message = format!("Pushing deltas to {url}...");
                                spawn(async move {
                                    let result = sync_remote_push_as(&url, &actor_id, &bus_snapshot).await;
                                    {
                                        let mut app = state.write();
                                        match result {
                                            Ok(msg) => set_sync_status(&mut app, msg),
                                            Err(err) => {
                                                set_sync_status(&mut app, format!("Push error: {err}"));
                                            }
                                        }
                                    }
                                    sync_busy.set(false);
                                });
                            },
                            if is_busy { "Syncing..." } else { "Push" }
                        }
                        button {
                            class: "btn",
                            disabled: is_busy,
                            onclick: move |_| {
                                let Some(url) = state.read().cde.sync_url.clone() else {
                                    return;
                                };
                                let mut bus_snapshot = state.read().bus.clone();
                                sync_busy.set(true);
                                state.write().status_message = format!("Pulling deltas from {url}...");
                                spawn(async move {
                                    let result = sync_remote_pull(&url, &mut bus_snapshot).await;
                                    {
                                        let mut app = state.write();
                                        match result {
                                            Ok(applied) => {
                                                if applied > 0 {
                                                    app.bus = bus_snapshot;
                                                    let rev = app.bus.graph().revision();
                                                    let root = app.bus.graph().root_hash();
                                                    app.cde.sync_graph_head(rev, root);
                                                    if let Err(err) = app.rebuild_cpu_scene() {
                                                        app.status_message =
                                                            format!("Pull scene rebuild error: {err}");
                                                    } else {
                                                        let msg = format!(
                                                            "Pulled {applied} transaction(s) -> rev {}",
                                                            rev.get()
                                                        );
                                                        set_sync_status(&mut app, msg);
                                                        sync_bridge(&bridge.read(), &app);
                                                    }
                                                } else {
                                                    set_sync_status(
                                                        &mut app,
                                                        "Already up to date with sync server"
                                                            .to_owned(),
                                                    );
                                                }
                                            }
                                            Err(err) => {
                                                set_sync_status(&mut app, format!("Pull error: {err}"));
                                            }
                                        }
                                    }
                                    sync_busy.set(false);
                                });
                            },
                            "Pull"
                        }
                    }
                }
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

fn set_sync_status(app: &mut AppState, msg: String) {
    app.cde.last_sync_summary = msg.clone();
    app.status_message = msg;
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
