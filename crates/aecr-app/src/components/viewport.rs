//! Center 3D CAD/BIM viewport hosting [`AecrViewportWidget`], pointer orbit/pan/zoom/pick, and HUD.

use aecr_view::ProjectionMode;
use dioxus_native::CustomWidgetAttr;
use dioxus_native::prelude::dioxus_html::input_data::MouseButton;
use dioxus_native::prelude::*;

use crate::state::AppState;
use crate::viewport_bridge::{AecrViewportWidget, SharedViewportBridge, bridge_size, sync_bridge};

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

/// Interactive 3D viewport bound to `aecr-view::WgpuScenePipeline` and `SceneBvh`.
#[component]
pub fn Viewport() -> Element {
    let mut state = use_context::<Signal<AppState>>();
    let bridge = use_context::<CopyValue<SharedViewportBridge>>();
    let mut drag = use_signal(PointerDragState::default);

    let widget_attr = use_hook(|| {
        let widget = AecrViewportWidget::new(bridge.read().clone());
        CustomWidgetAttr::new(widget)
    });

    let (mode_label, proj_label, distance, tri_count, selected_label) = {
        let app = state.read();
        let proj = match app.camera.projection {
            ProjectionMode::Perspective { .. } => "Persp",
            ProjectionMode::Orthographic { .. } => "Ortho",
        };
        let sel = match app.primary_selected() {
            Some(id) => app
                .bus
                .graph()
                .get(id)
                .map_or_else(|| format!("#{}", id.get()), |n| n.name.clone()),
            None => "None".to_owned(),
        };
        (
            format!("{:?}", app.render_mode),
            proj,
            app.camera.distance,
            app.bvh.triangle_count(),
            sel,
        )
    };

    rsx! {
        main {
            class: "viewport-host",
            onmousedown: move |evt| {
                let coords = evt.element_coordinates();
                let btn = evt.trigger_button();
                let shift = evt.modifiers().shift();
                let kind = match btn {
                    Some(MouseButton::Auxiliary | MouseButton::Secondary) => DragKind::Pan,
                    Some(MouseButton::Primary) if shift => DragKind::Pan,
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
            div { class: "viewport-hud",
                span { "{proj_label}" }
                span { "{mode_label}" }
                span { "d={distance:.2}m" }
                span { "{tri_count} tris" }
                span { "Sel: {selected_label}" }
            }
        }
    }
}
