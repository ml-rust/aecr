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

    let (can_undo, can_redo, render_mode, is_ortho, section_enabled) = {
        let app = state.read();
        (
            app.bus.can_undo(),
            app.bus.can_redo(),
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
                    onclick: move |_| {
                        let mut app = state.write();
                        if let Err(err) = app.undo() {
                            app.status_message = format!("Undo error: {err}");
                        }
                        sync_bridge(&bridge.read(), &app);
                    },
                    "Undo"
                }
                button {
                    class: "btn",
                    disabled: !can_redo,
                    onclick: move |_| {
                        let mut app = state.write();
                        if let Err(err) = app.redo() {
                            app.status_message = format!("Redo error: {err}");
                        }
                        sync_bridge(&bridge.read(), &app);
                    },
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
                    onclick: move |_| {
                        let mut app = state.write();
                        if let Err(err) = app.toggle_projection() {
                            app.status_message = format!("Projection error: {err}");
                        }
                        sync_bridge(&bridge.read(), &app);
                    },
                    if is_ortho { "Ortho" } else { "Persp" }
                }
                button {
                    class: "btn",
                    onclick: move |_| {
                        let mut app = state.write();
                        if let Err(err) = app.fit_view() {
                            app.status_message = format!("Fit view error: {err}");
                        }
                        sync_bridge(&bridge.read(), &app);
                    },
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
        }
    }
}
