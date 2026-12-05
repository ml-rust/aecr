//! Clean `28px` studio status bar displaying revision telemetry, discipline role, element count,
//! and active color theme.

use dioxus_native::prelude::*;

use crate::state::AppState;

/// Bottom studio telemetry status bar (`28px`).
#[component]
pub fn StatusBar() -> Element {
    let state = use_context::<Signal<AppState>>();
    let (role_label, rev, short_hash, node_count, theme_label, status_msg) = {
        let app = state.read();
        (
            app.workspace_role.label(),
            app.bus.graph().revision().get(),
            app.short_root_hash(),
            app.bus.graph().nodes().len(),
            app.theme.label(),
            app.status_message.clone(),
        )
    };

    rsx! {
        footer { class: "studio-status-bar",
            div { class: "status-group",
                span { class: "status-dot dot-success" }
                span { class: "tabular-nums", "Connected · Rev {rev} · #{short_hash}" }
                span { class: "status-sep", "|" }
                span { "{role_label}" }
            }
            div { class: "status-group",
                span { class: "status-msg", "{status_msg}" }
                span { class: "status-sep", "|" }
                span { class: "tabular-nums", "{node_count} elements · {theme_label}" }
            }
        }
    }
}
