//! Stacked floating Model Tree card grouping PIG elements by `NodeKind` with `OverlayState` badges.

use aecr_pig::NodeKind;
use aecr_view::OverlayState;
use dioxus_native::prelude::*;

use crate::state::AppState;
use crate::viewport_bridge::{SharedViewportBridge, sync_bridge};

/// Hierarchical element browser card grouped by [`NodeKind`].
#[component]
pub fn ProjectTree() -> Element {
    let mut state = use_context::<Signal<AppState>>();
    let bridge = use_context::<CopyValue<SharedViewportBridge>>();

    let (grouped, selected, overlay_map) = {
        let app = state.read();
        (
            app.nodes_grouped_by_kind(),
            app.selected.clone(),
            app.overlay_states.clone(),
        )
    };
    let total_nodes: usize = grouped.values().map(Vec::len).sum();

    rsx! {
        section { class: "studio-card tree-card",
            div { class: "card-header",
                div { class: "card-title-group",
                    span { class: "drag-grip", "⋮⋮" }
                    span { class: "card-title", "Model Tree" }
                }
                span { class: "pill-badge badge-muted tabular-nums", "{total_nodes}" }
            }
            div { class: "card-scroll",
                for (kind, nodes) in grouped {
                    div { key: "{kind:?}",
                        div { class: "tree-group-header", "{kind_label(kind)}" }
                        for node in nodes {
                            {
                                let id = node.id;
                                let is_selected = selected.contains(&id);
                                let overlay = overlay_map
                                    .get(&id)
                                    .copied()
                                    .unwrap_or(OverlayState::Unchanged);
                                let row_class = if is_selected {
                                    "tree-row tree-row-selected"
                                } else {
                                    "tree-row"
                                };
                                let (badge_class, badge_text) = overlay_badge(overlay);
                                rsx! {
                                    div {
                                        key: "{id.get()}",
                                        class: "{row_class}",
                                        onclick: move |_| {
                                            let mut app = state.write();
                                            app.select_node(Some(id));
                                            sync_bridge(&bridge.read(), &app);
                                        },
                                        span { class: "tree-row-name", "{node.name}" }
                                        span { class: "pill-badge {badge_class}", "{badge_text}" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn kind_label(kind: NodeKind) -> &'static str {
    match kind {
        NodeKind::Datum => "Datums",
        NodeKind::Parameter => "Parameters",
        NodeKind::SketchConstraint => "Constraints",
        NodeKind::SolidFeature => "Solids",
        NodeKind::Assembly => "Assemblies",
        NodeKind::Opening => "Openings",
        NodeKind::Space => "Spaces",
    }
}

fn overlay_badge(state: OverlayState) -> (&'static str, &'static str) {
    match state {
        OverlayState::Unchanged => ("badge-muted", "OK"),
        OverlayState::Added => ("badge-success", "ADD"),
        OverlayState::Modified => ("badge-warning", "MOD"),
        OverlayState::Deleted => ("badge-danger", "DEL"),
        OverlayState::Selected => ("badge-accent", "SEL"),
        OverlayState::FailingCheck => ("badge-danger", "FAIL"),
    }
}
