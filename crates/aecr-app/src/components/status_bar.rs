//! Bottom status bar showing PIG revision, root hash, element count, verification badge, and status.

use dioxus_native::prelude::*;

use crate::state::AppState;

/// Bottom workbench telemetry bar.
#[component]
pub fn StatusBar() -> Element {
    let state = use_context::<Signal<AppState>>();
    let (role_code, rev, short_hash, node_count, (pass, fail, pending), message) = {
        let app = state.read();
        (
            app.workspace_role.short_code(),
            app.bus.graph().revision().get(),
            app.short_root_hash(),
            app.bus.graph().nodes().len(),
            app.verification_summary(),
            app.status_message.clone(),
        )
    };

    let (badge_class, badge_text) = if fail > 0 {
        ("badge-failing", format!("FAIL {fail}"))
    } else if pending > 0 {
        ("badge-modified", format!("STALE {pending}"))
    } else {
        ("badge-added", format!("PASS {pass}"))
    };

    rsx! {
        footer { class: "status-bar",
            div { class: "status-group",
                span { class: "badge badge-selected", "{role_code}" }
                span { "rev {rev}" }
                span { "hash {short_hash}" }
                span { "{node_count} elements" }
                span { class: "badge {badge_class}", "{badge_text}" }
            }
            div { class: "status-group",
                span { "{message}" }
            }
        }
    }
}
