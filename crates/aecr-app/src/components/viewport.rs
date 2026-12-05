//! Rounded 3D BIM viewport card hosting [`AecrViewportWidget`], floating toolbars,
//! pointer orbit/pan/zoom/pick, compass/scale HUD, and AI Diff call-to-action pill.

use aecr_ai::DiffReviewStatus;
use aecr_view::{ProjectionMode, RenderMode};
use dioxus_native::CustomWidgetAttr;
use dioxus_native::prelude::dioxus_html::input_data::MouseButton;
use dioxus_native::prelude::*;

use crate::components::icons::{IconCompass, IconPlus, IconSparkles};
use crate::state::{AppState, StudioView};
use crate::viewport_bridge::{AecrViewportWidget, SharedViewportBridge, bridge_size, sync_bridge};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum ViewportTool {
    Select,
    #[default]
    Orbit,
    Pan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum DragKind {
    #[default]
    None,
    Orbit,
    Pan,
}

#[derive(Debug, Clone, Copy, Default)]
struct PointerDragState {
    kind: DragKind,
    last_x: f64,
    last_y: f64,
    moved_px: f64,
}

/// Interactive 3D BIM viewport card with floating studio toolbars and HUD.
#[component]
pub fn Viewport(#[props(default = false)] compact: bool) -> Element {
    let mut state = use_context::<Signal<AppState>>();
    let bridge = use_context::<CopyValue<SharedViewportBridge>>();
    let mut drag = use_signal(PointerDragState::default);
    let mut tool = use_signal(|| ViewportTool::Orbit);

    let widget_attr = use_hook(|| {
        let widget = AecrViewportWidget::new(bridge.read().clone());
        CustomWidgetAttr::new(widget)
    });

    let (
        render_mode,
        is_ortho,
        section_enabled,
        target,
        distance,
        tri_count,
        selected_label,
        pending_diffs,
        studio_view,
    ) = {
        let app = state.read();
        let ortho = matches!(app.camera.projection, ProjectionMode::Orthographic { .. });
        let sel = match app.primary_selected() {
            Some(id) => app
                .bus
                .graph()
                .get(id)
                .map_or_else(|| format!("#{}", id.get()), |n| n.name.clone()),
            None => "None".to_owned(),
        };
        let diffs = app
            .diff_session
            .groups()
            .iter()
            .filter(|g| g.status == DiffReviewStatus::Pending)
            .count();
        (
            app.render_mode,
            ortho,
            app.section_enabled,
            app.camera.target,
            app.camera.distance,
            app.bvh.triangle_count(),
            sel,
            diffs,
            app.studio_view,
        )
    };

    let is_compact = compact || studio_view == StudioView::AiDiff;

    let active_tool = *tool.read();
    let render_modes = [
        (RenderMode::PbrLite, "PBR-Lite"),
        (RenderMode::Clay, "Clay"),
        (RenderMode::Wireframe, "Wire"),
        (RenderMode::DiffOverlay, "Diff"),
    ];

    rsx! {
        section { class: "viewport-card",
            div { class: "viewport-top-hud",
                div { class: "segmented-group",
                    button {
                        class: seg_btn_class(active_tool == ViewportTool::Select),
                        onclick: move |_| tool.set(ViewportTool::Select),
                        "Select"
                    }
                    button {
                        class: seg_btn_class(active_tool == ViewportTool::Orbit),
                        onclick: move |_| tool.set(ViewportTool::Orbit),
                        "Orbit"
                    }
                    button {
                        class: seg_btn_class(active_tool == ViewportTool::Pan),
                        onclick: move |_| tool.set(ViewportTool::Pan),
                        "Pan"
                    }
                    button {
                        class: seg_btn_class(section_enabled),
                        onclick: move |_| {
                            let mut app = state.write();
                            app.toggle_section_box();
                            sync_bridge(&bridge.read(), &app);
                        },
                        "Section"
                    }
                }

                if !is_compact {
                    div { class: "segmented-group",
                        button {
                            class: "seg-btn seg-btn-icon",
                            onclick: move |_| {
                                let mut app = state.write();
                                let n = app.next_node_id().get();
                                let offset = f64::from((n % 5) as u32) * 0.8;
                                if let Err(err) = app.create_wall(
                                    &format!("Wall W{n}"),
                                    [1.0 + offset, 2.0],
                                    [6.0 + offset, 2.0],
                                    3.2,
                                    0.25,
                                ) {
                                    app.status_message = format!("Wall error: {err}");
                                }
                                sync_bridge(&bridge.read(), &app);
                            },
                            IconPlus {}
                            span { "Wall" }
                        }
                        button {
                            class: "seg-btn seg-btn-icon",
                            onclick: move |_| {
                                let mut app = state.write();
                                let n = app.next_node_id().get();
                                let offset = f64::from((n % 5) as u32) * 1.2;
                                if let Err(err) = app.create_box_solid(
                                    &format!("Mass B{n}"),
                                    [2.0 + offset, 2.0, 0.25],
                                    [1.6, 1.4, 2.4],
                                ) {
                                    app.status_message = format!("Box error: {err}");
                                }
                                sync_bridge(&bridge.read(), &app);
                            },
                            IconPlus {}
                            span { "Box" }
                        }
                        button {
                            class: "seg-btn seg-btn-icon",
                            onclick: move |_| {
                                let mut app = state.write();
                                let n = app.next_node_id().get();
                                let offset = f64::from((n % 5) as u32) * 1.1;
                                if let Err(err) = app.create_cylinder_solid(
                                    &format!("Column C{n}"),
                                    [3.5 + offset, 4.0, 0.25],
                                    0.24,
                                    3.2,
                                ) {
                                    app.status_message = format!("Cylinder error: {err}");
                                }
                                sync_bridge(&bridge.read(), &app);
                            },
                            IconPlus {}
                            span { "Cyl" }
                        }
                    }
                }

                div { class: "segmented-group",
                    for (mode, label) in render_modes {
                        button {
                            key: "{label}",
                            class: seg_btn_class(render_mode == mode),
                            onclick: move |_| {
                                let mut app = state.write();
                                app.set_render_mode(mode);
                                sync_bridge(&bridge.read(), &app);
                            },
                            "{label}"
                        }
                    }
                }

                div { class: "segmented-group",
                    button {
                        class: seg_btn_class(!is_ortho),
                        onclick: move |_| {
                            let mut app = state.write();
                            if matches!(app.camera.projection, ProjectionMode::Orthographic { .. })
                                && let Err(err) = app.toggle_projection()
                            {
                                app.status_message = format!("Projection error: {err}");
                            }
                            sync_bridge(&bridge.read(), &app);
                        },
                        "Persp"
                    }
                    button {
                        class: seg_btn_class(is_ortho),
                        onclick: move |_| {
                            let mut app = state.write();
                            if matches!(app.camera.projection, ProjectionMode::Perspective { .. })
                                && let Err(err) = app.toggle_projection()
                            {
                                app.status_message = format!("Projection error: {err}");
                            }
                            sync_bridge(&bridge.read(), &app);
                        },
                        "Ortho"
                    }
                }
            }

            div {
                class: "viewport-canvas-stage",
                onmousedown: move |evt| {
                    let coords = evt.element_coordinates();
                    let btn = evt.trigger_button();
                    let shift = evt.modifiers().shift();
                    let current_tool = *tool.read();
                    let kind = match btn {
                        Some(MouseButton::Auxiliary | MouseButton::Secondary) => DragKind::Pan,
                        Some(MouseButton::Primary) if shift || current_tool == ViewportTool::Pan => {
                            DragKind::Pan
                        }
                        Some(MouseButton::Primary) => DragKind::Orbit,
                        _ => DragKind::None,
                    };
                    if let Some((w, h)) = bridge_size(&bridge.read()) {
                        state.write().set_viewport_size(w, h);
                    }
                    drag.set(PointerDragState {
                        kind,
                        last_x: coords.x,
                        last_y: coords.y,
                        moved_px: 0.0,
                    });
                },
                onmousemove: move |evt| {
                    let current_drag = *drag.read();
                    if current_drag.kind == DragKind::None {
                        return;
                    }
                    let coords = evt.element_coordinates();
                    let dx = coords.x - current_drag.last_x;
                    let dy = coords.y - current_drag.last_y;
                    let step = dx.hypot(dy);

                    drag.set(PointerDragState {
                        kind: current_drag.kind,
                        last_x: coords.x,
                        last_y: coords.y,
                        moved_px: current_drag.moved_px + step,
                    });

                    let mut app = state.write();
                    let res = match current_drag.kind {
                        DragKind::Orbit => app.orbit_by(dx, dy),
                        DragKind::Pan => app.pan_by(dx, dy),
                        DragKind::None => Ok(()),
                    };
                    if let Err(err) = res {
                        app.status_message = format!("Camera error: {err}");
                    }
                    sync_bridge(&bridge.read(), &app);
                },
                onmouseup: move |evt| {
                    let current_drag = *drag.read();
                    drag.set(PointerDragState::default());
                    if current_drag.kind == DragKind::Orbit && current_drag.moved_px < 4.0 {
                        let coords = evt.element_coordinates();
                        let mut app = state.write();
                        if let Some((w, h)) = bridge_size(&bridge.read()) {
                            app.set_viewport_size(w, h);
                        }
                        if let Err(err) = app.pick_at(coords.x, coords.y) {
                            app.status_message = format!("Pick error: {err}");
                        }
                        sync_bridge(&bridge.read(), &app);
                    }
                },
                onwheel: move |evt| {
                    let delta_y = evt.delta().strip_units().y;
                    let mut app = state.write();
                    if let Err(err) = app.zoom_by(delta_y) {
                        app.status_message = format!("Zoom error: {err}");
                    }
                    sync_bridge(&bridge.read(), &app);
                },
                object {
                    class: "viewport-surface",
                    data: widget_attr,
                }
            }

            div { class: "viewport-bottom-left-hud",
                div { class: "segmented-group",
                    button {
                        class: "seg-btn",
                        title: "Zoom In",
                        onclick: move |_| {
                            let mut app = state.write();
                            if let Err(err) = app.zoom_by(-1.0) {
                                app.status_message = format!("Zoom error: {err}");
                            }
                            sync_bridge(&bridge.read(), &app);
                        },
                        "+"
                    }
                    button {
                        class: "seg-btn",
                        title: "Zoom Out",
                        onclick: move |_| {
                            let mut app = state.write();
                            if let Err(err) = app.zoom_by(1.0) {
                                app.status_message = format!("Zoom error: {err}");
                            }
                            sync_bridge(&bridge.read(), &app);
                        },
                        "−"
                    }
                    button {
                        class: "seg-btn",
                        title: "Fit Scene",
                        onclick: move |_| {
                            let mut app = state.write();
                            if let Err(err) = app.fit_view() {
                                app.status_message = format!("Fit error: {err}");
                            }
                            sync_bridge(&bridge.read(), &app);
                        },
                        "Fit"
                    }
                    span { class: "compass-chip",
                        IconCompass {}
                        span { "▲ N" }
                    }
                }
                div { class: "scale-bar-chip",
                    span { class: "scale-bar-line" }
                    span { class: "tabular-nums", "5 m" }
                }
            }

            if pending_diffs > 0 {
                button {
                    class: "viewport-diff-cta",
                    onclick: move |_| {
                        let mut app = state.write();
                        app.set_studio_view(StudioView::AiDiff);
                        sync_bridge(&bridge.read(), &app);
                    },
                    IconSparkles {}
                    span { "Review AI Diff ({pending_diffs})" }
                }
            }

            div { class: "viewport-footer-strip",
                span { class: "tabular-nums",
                    "Target ({target[0]:.1}, {target[1]:.1}, {target[2]:.1}) m"
                }
                span { class: "tabular-nums", "Dist {distance:.2} m" }
                span { class: "tabular-nums", "{tri_count} tris" }
                span { "Selected: {selected_label}" }
            }
        }
    }
}

fn seg_btn_class(active: bool) -> &'static str {
    if active {
        "seg-btn seg-btn-active"
    } else {
        "seg-btn"
    }
}
