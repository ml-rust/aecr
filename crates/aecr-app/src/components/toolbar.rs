//! Top workbench toolbar: Undo/Redo, render modes, camera projection, fit view, and section box.

use aecr_view::{ProjectionMode, RenderMode};
use dioxus_native::prelude::*;

use crate::state::AppState;
use crate::viewport_bridge::{SharedViewportBridge, sync_bridge};

/// Top command bar for authoring history and 3D viewport modes.
#[component]
pub fn Toolbar() -> Element {
    let mut state = use_context::<Signal<AppState>>();
    let bridge = use_context::<CopyValue<SharedViewportBridge>>();

    let (can_undo, can_redo, has_selection, render_mode, is_ortho, section_enabled) = {
        let app = state.read();
        (
            app.bus.can_undo(),
            app.bus.can_redo(),
            !app.selected.is_empty(),
            app.render_mode,
            matches!(app.camera.projection, ProjectionMode::Orthographic { .. }),
            app.section_enabled,
        )
    };

    let modes = [
        (RenderMode::PbrLite, "PBR"),
        (RenderMode::Clay, "Clay"),
        (RenderMode::Wireframe, "Wire"),
        (RenderMode::DiffOverlay, "Diff"),
    ];

    rsx! {
        header { class: "toolbar",
            div { class: "toolbar-group",
                button {
                    class: "btn",
                    disabled: !can_undo,
                    onclick: move |_| run_toolbar_action(state, bridge, "Undo", AppState::undo),
                    "Undo"
                }
                button {
                    class: "btn",
                    disabled: !can_redo,
                    onclick: move |_| run_toolbar_action(state, bridge, "Redo", AppState::redo),
                    "Redo"
                }
            }

            div { class: "toolbar-sep" }

            div { class: "toolbar-group",
                for (mode, label) in modes {
                    button {
                        key: "{label}",
                        class: if render_mode == mode { "btn btn-active" } else { "btn" },
                        onclick: move |_| {
                            let mut app = state.write();
                            app.set_render_mode(mode);
                            sync_bridge(&bridge.read(), &app);
                        },
                        "{label}"
                    }
                }
            }

            div { class: "toolbar-sep" }

            div { class: "toolbar-group",
                button {
                    class: if is_ortho { "btn btn-active" } else { "btn" },
                    onclick: move |_| run_toolbar_action(state, bridge, "Projection", AppState::toggle_projection),
                    if is_ortho { "Ortho" } else { "Persp" }
                }
                button {
                    class: "btn",
                    onclick: move |_| run_toolbar_action(state, bridge, "Fit view", AppState::fit_view),
                    "Fit View"
                }
                button {
                    class: if section_enabled { "btn btn-active" } else { "btn" },
                    onclick: move |_| {
                        let mut app = state.write();
                        app.toggle_section_box();
                        sync_bridge(&bridge.read(), &app);
                    },
                    "Section Box"
                }
            }

            div { class: "toolbar-sep" }

            div { class: "toolbar-group",
                button {
                    class: "btn",
                    onclick: move |_| {
                        run_toolbar_action(
                            state,
                            bridge,
                            "Tier 2 physics",
                            AppState::run_tier2_verification,
                        );
                    },
                    "Run Tier 2 Physics"
                }
                button {
                    class: "btn btn-reject",
                    disabled: !has_selection,
                    onclick: move |_| run_toolbar_action(state, bridge, "Delete", AppState::delete_selected),
                    "Delete"
                }
            }
        }
    }
}

fn run_toolbar_action<T, E: std::fmt::Display>(
    mut state: Signal<AppState>,
    bridge: CopyValue<SharedViewportBridge>,
    label: &str,
    op: impl FnOnce(&mut AppState) -> Result<T, E>,
) {
    let mut app = state.write();
    if let Err(err) = op(&mut app) {
        app.status_message = format!("{label} error: {err}");
    }
    sync_bridge(&bridge.read(), &app);
}
