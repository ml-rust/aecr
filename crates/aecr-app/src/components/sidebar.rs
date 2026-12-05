//! Left navigation rail (`228px`) for AECR Studio workspace views, disciplines, and operations.

use aecr_ai::DiffReviewStatus;
use aecr_sync::CdeState;
use dioxus_native::prelude::*;

use crate::components::icons::{
    IconCompass, IconCube, IconGitBranch, IconLayers, IconShield, IconSparkles, IconTable,
    IconTerminal,
};
use crate::state::{AppState, StudioView, WorkspaceRole};
use crate::viewport_bridge::{SharedViewportBridge, sync_bridge};

/// Studio left navigation rail housing brand mark, workspace views, disciplines, and operations.
#[component]
pub fn Sidebar() -> Element {
    let mut state = use_context::<Signal<AppState>>();
    let bridge = use_context::<CopyValue<SharedViewportBridge>>();

    let (
        active_view,
        active_role,
        audit_badge,
        pending_diffs,
        active_clashes,
        cde_state,
        node_count,
    ) = {
        let app = state.read();
        let (_, fail, pending) = app.verification_summary();
        let diff_count = app
            .diff_session
            .groups()
            .iter()
            .filter(|g| g.status == DiffReviewStatus::Pending)
            .count();
        (
            app.studio_view,
            app.workspace_role,
            fail + pending,
            diff_count,
            app.active_clash_count(),
            app.cde.state(),
            app.bus.graph().nodes().len(),
        )
    };

    let cde_dot_class = match cde_state {
        CdeState::WorkInProgress => "status-dot dot-warning",
        CdeState::Shared => "status-dot dot-accent",
        CdeState::Published => "status-dot dot-success",
        CdeState::Archived => "status-dot dot-muted",
    };

    let disciplines = [
        WorkspaceRole::Architecture,
        WorkspaceRole::Structure,
        WorkspaceRole::Civil,
        WorkspaceRole::Mep,
    ];

    let mut select_view = move |view: StudioView| {
        let mut app = state.write();
        app.set_studio_view(view);
        sync_bridge(&bridge.read(), &app);
    };

    rsx! {
        aside { class: "studio-rail",
            div { class: "rail-brand",
                div { class: "brand-mark",
                    IconCube {}
                }
                div { class: "brand-copy",
                    span { class: "brand-title", "AECR Studio" }
                    span { class: "brand-subtitle", "Parametric BIM · {node_count} nodes" }
                }
            }

            div { class: "rail-scroll",
                div { class: "rail-section",
                    div { class: "rail-section-label", "WORKSPACE" }
                    button {
                        class: nav_item_class(active_view == StudioView::Model3D),
                        onclick: move |_| select_view(StudioView::Model3D),
                        span { class: "nav-item-main",
                            IconCube {}
                            span { "3D Model" }
                        }
                    }
                    button {
                        class: nav_item_class(active_view == StudioView::PlanSheet2D),
                        onclick: move |_| select_view(StudioView::PlanSheet2D),
                        span { class: "nav-item-main",
                            IconLayers {}
                            span { "2D Plan Sheet" }
                        }
                    }
                    button {
                        class: nav_item_class(active_view == StudioView::CostBoq5D),
                        onclick: move |_| select_view(StudioView::CostBoq5D),
                        span { class: "nav-item-main",
                            IconTable {}
                            span { "5D Cost BOQ" }
                        }
                    }
                    button {
                        class: nav_item_class(active_view == StudioView::CodeAudit),
                        onclick: move |_| select_view(StudioView::CodeAudit),
                        span { class: "nav-item-main",
                            IconShield {}
                            span { "Code Audit" }
                        }
                        if audit_badge > 0 {
                            span { class: "rail-badge badge-warning", "{audit_badge}" }
                        }
                    }
                }

                div { class: "rail-section",
                    div { class: "rail-section-label", "DISCIPLINES" }
                    for role in disciplines {
                        button {
                            key: "{role.short_code()}",
                            class: nav_item_class(active_role == role),
                            onclick: move |_| {
                                let mut app = state.write();
                                app.set_workspace_role(role);
                                sync_bridge(&bridge.read(), &app);
                            },
                            span { class: "nav-item-main",
                                span {
                                    class: if active_role == role {
                                        "discipline-dot discipline-dot-active"
                                    } else {
                                        "discipline-dot"
                                    },
                                }
                                span { "{role.label()}" }
                            }
                            if active_role == role {
                                span { class: "rail-pill-code", "{role.short_code()}" }
                            }
                        }
                    }
                }

                div { class: "rail-section",
                    div { class: "rail-section-label", "OPERATIONS" }
                    button {
                        class: nav_item_class(active_view == StudioView::AiDiff),
                        onclick: move |_| select_view(StudioView::AiDiff),
                        span { class: "nav-item-main",
                            IconSparkles {}
                            span { "AI Spatial Diff" }
                        }
                        if pending_diffs > 0 {
                            span { class: "rail-badge badge-accent", "{pending_diffs}" }
                        }
                    }
                    button {
                        class: nav_item_class(active_view == StudioView::SyncCde),
                        onclick: move |_| select_view(StudioView::SyncCde),
                        span { class: "nav-item-main",
                            IconGitBranch {}
                            span { "Sync & CDE" }
                        }
                        span { class: "{cde_dot_class}" }
                    }
                    button {
                        class: nav_item_class(active_view == StudioView::ClashCoord),
                        onclick: move |_| select_view(StudioView::ClashCoord),
                        span { class: "nav-item-main",
                            IconCompass {}
                            span { "Clash & Links" }
                        }
                        if active_clashes > 0 {
                            span { class: "rail-badge badge-danger", "{active_clashes}" }
                        }
                    }
                    button {
                        class: nav_item_class(active_view == StudioView::CommandLog),
                        onclick: move |_| select_view(StudioView::CommandLog),
                        span { class: "nav-item-main",
                            IconTerminal {}
                            span { "Command Log" }
                        }
                    }
                }
            }
        }
    }
}

fn nav_item_class(active: bool) -> &'static str {
    if active {
        "rail-item rail-item-active"
    } else {
        "rail-item"
    }
}
