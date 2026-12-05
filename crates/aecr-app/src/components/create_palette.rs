//! Role-aware quick-authoring palette for Levels, Walls, Box Solids, and Cylinder Solids.

use dioxus_native::prelude::*;

use crate::state::{AppState, WorkspaceRole};
use crate::viewport_bridge::{SharedViewportBridge, sync_bridge};

/// Role-adapted element creation palette executing through `CommandBus`.
#[component]
pub fn CreatePalette() -> Element {
    let state = use_context::<Signal<AppState>>();
    let bridge = use_context::<CopyValue<SharedViewportBridge>>();

    let (role, next_idx) = {
        let app = state.read();
        (app.workspace_role, app.next_node_id().get())
    };

    let role_hint = match role {
        WorkspaceRole::Architecture => "Arch: Levels, Parametric Walls, Volumes",
        WorkspaceRole::Structure => "Struct: Columns, Slabs, Structural Solids",
        WorkspaceRole::Civil => "Civil: Pads, Datum Levels, Massing",
        WorkspaceRole::Mep => "MEP: Equipment Pads, Risers, Zones",
        WorkspaceRole::CostQs => "QS: Live 5D BOQ Takeoff Elements",
        WorkspaceRole::CodeReviewer => "Codes: Reference Elements & Audit Checks",
    };

    rsx! {
        div { class: "create-palette",
            span { class: "inspector-field-label", "{role_hint}" }
            div { class: "toolbar-group",
                button {
                    class: "btn",
                    onclick: move |_| {
                        let name = format!("Level {next_idx}");
                        let elev = 3.2 * ((next_idx % 4) as f64 + 1.0);
                        run_create_action(state, bridge, "level", |app| {
                            app.create_level(&name, elev)
                        });
                    },
                    "+ Level"
                }
                button {
                    class: "btn",
                    onclick: move |_| {
                        let name = format!("Wall {next_idx}");
                        let offset = ((next_idx % 6) as f64) * 0.6;
                        run_create_action(state, bridge, "wall", |app| {
                            app.create_wall(&name, [1.0, 2.0 + offset], [7.0, 2.0 + offset], 3.0, 0.2)
                        });
                    },
                    "+ Wall"
                }
                button {
                    class: "btn",
                    onclick: move |_| {
                        let name = format!("Box {next_idx}");
                        let offset = ((next_idx % 5) as f64) * 0.5;
                        run_create_action(state, bridge, "box", |app| {
                            app.create_box_solid(&name, [2.0 + offset, 2.0, 0.25], [1.5, 1.5, 1.0])
                        });
                    },
                    "+ Box"
                }
                button {
                    class: "btn",
                    onclick: move |_| {
                        let name = format!("Column {next_idx}");
                        let offset = ((next_idx % 5) as f64) * 0.6;
                        run_create_action(state, bridge, "cylinder", |app| {
                            app.create_cylinder_solid(
                                &name,
                                [3.0 + offset, 4.0, 0.25],
                                0.25,
                                3.2,
                            )
                        });
                    },
                    "+ Cylinder"
                }
            }
        }
    }
}

fn run_create_action<T, E: std::fmt::Display>(
    mut state: Signal<AppState>,
    bridge: CopyValue<SharedViewportBridge>,
    kind_label: &str,
    op: impl FnOnce(&mut AppState) -> Result<T, E>,
) {
    let mut app = state.write();
    if let Err(err) = op(&mut app) {
        app.status_message = format!("Create {kind_label} error: {err}");
    }
    sync_bridge(&bridge.read(), &app);
}
