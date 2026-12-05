//! Role-based workspace switcher adapting default dock focus, creation palette, and status badge.

use dioxus_native::prelude::*;

use crate::state::{AppState, WorkspaceRole};
use crate::viewport_bridge::{SharedViewportBridge, sync_bridge};

/// Horizontal discipline workspace switcher bar.
#[component]
pub fn WorkspaceSwitcher() -> Element {
    let mut state = use_context::<Signal<AppState>>();
    let bridge = use_context::<CopyValue<SharedViewportBridge>>();
    let active_role = state.read().workspace_role;

    rsx! {
        nav { class: "workspace-switcher",
            for role in WorkspaceRole::ALL {
                button {
                    key: "{role.short_code()}",
                    class: if active_role == role { "btn btn-active" } else { "btn" },
                    onclick: move |_| {
                        let mut app = state.write();
                        app.set_workspace_role(role);
                        sync_bridge(&bridge.read(), &app);
                    },
                    "{role.label()}"
                }
            }
        }
    }
}
