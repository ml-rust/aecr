//! Right-hand property inspector for selected PIG node payloads and 6-face `SectionBox` controls.

use aecr_pig::{NodeId, NodePayload};
use aecr_view::{FACE_MAX_X, FACE_MAX_Y, FACE_MAX_Z, FACE_MIN_X, FACE_MIN_Y, FACE_MIN_Z};
use dioxus_native::prelude::*;

use crate::state::AppState;
use crate::viewport_bridge::{SharedViewportBridge, sync_bridge};

/// Property inspector for the selected element and active section clipping planes.
#[component]
pub fn Inspector() -> Element {
    let mut state = use_context::<Signal<AppState>>();
    let bridge = use_context::<CopyValue<SharedViewportBridge>>();

    let (selected_node, section_box, section_enabled) = {
        let app = state.read();
        let node = app
            .primary_selected()
            .and_then(|id| app.bus.graph().get(id).cloned());
        (node, app.section_box, app.section_enabled)
    };

    let faces = [
        (FACE_MIN_X, "-X", section_box.min[0]),
        (FACE_MAX_X, "+X", section_box.max[0]),
        (FACE_MIN_Y, "-Y", section_box.min[1]),
        (FACE_MAX_Y, "+Y", section_box.max[1]),
        (FACE_MIN_Z, "-Z", section_box.min[2]),
        (FACE_MAX_Z, "+Z", section_box.max[2]),
    ];

    rsx! {
        aside { class: "inspector-panel",
            div { class: "panel-header",
                span { "Inspector" }
            }
            div { class: "panel-scroll",
                if let Some(node) = selected_node {
                    {
                        let node_id = node.id;
                        let short_hash: String = node.content_hash.to_hex().chars().take(10).collect();
                        let guid_str = node.guid.as_str().to_owned();
                        rsx! {
                            div { class: "section-title", "Element Metadata" }
                            div { class: "form-grid",
                                span { class: "inspector-field-label", "Name" }
                                span { class: "inspector-value-mono", "{node.name}" }
                                span { class: "inspector-field-label", "Node ID" }
                                span { class: "inspector-value-mono", "#{node_id.get()}" }
                                span { class: "inspector-field-label", "Kind" }
                                span { class: "inspector-value-mono", "{node.kind:?}" }
                                span { class: "inspector-field-label", "GUID" }
                                span { class: "inspector-value-mono", "{guid_str}" }
                                span { class: "inspector-field-label", "Hash" }
                                span { class: "inspector-value-mono", "{short_hash}" }
                            }
                            PayloadEditor { node_id, payload: node.payload }
                        }
                    }
                } else {
                    div { class: "empty-hint", "Select an element in the Project Tree or 3D Viewport." }
                }

                div { class: "section-title",
                    if section_enabled { "Section Box (Active)" } else { "Section Box (Inactive)" }
                }
                for (face_idx, label, coord) in faces {
                    {
                        let is_active = section_box.active[face_idx];
                        rsx! {
                            div { key: "{label}", class: "section-face-row",
                                input {
                                    r#type: "checkbox",
                                    checked: is_active,
                                    onchange: move |_| {
                                        let mut app = state.write();
                                        let next = !app.section_box.active[face_idx];
                                        if let Err(err) = app.set_section_face_active(face_idx, next) {
                                            app.status_message = format!("Section error: {err}");
                                        }
                                        sync_bridge(&bridge.read(), &app);
                                    },
                                }
                                span { class: "inspector-value-mono", "{label}" }
                                input {
                                    class: "num-input",
                                    r#type: "number",
                                    step: "0.25",
                                    value: "{coord:.2}",
                                    onchange: move |evt| {
                                        if let Ok(val) = evt.value().trim().parse::<f64>() {
                                            let mut app = state.write();
                                            if let Err(err) = app.set_section_face_offset(face_idx, val) {
                                                app.status_message = format!("Section error: {err}");
                                            }
                                            sync_bridge(&bridge.read(), &app);
                                        }
                                    },
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn apply_payload_edit(
    mut state: Signal<AppState>,
    bridge: CopyValue<SharedViewportBridge>,
    node_id: NodeId,
    payload: NodePayload,
) {
    let mut app = state.write();
    if let Err(err) = app.set_payload(node_id, payload) {
        app.status_message = format!("Edit error: {err}");
    }
    sync_bridge(&bridge.read(), &app);
}

#[component]
fn PayloadEditor(node_id: NodeId, payload: NodePayload) -> Element {
    let state = use_context::<Signal<AppState>>();
    let bridge = use_context::<CopyValue<SharedViewportBridge>>();

    match payload {
        NodePayload::BoxSolid { origin, size } => {
            rsx! {
                div { class: "section-title", "Box Solid (m)" }
                div { class: "form-grid",
                    span { class: "inspector-field-label", "Origin" }
                    div { class: "vec3-row",
                        for axis in 0..3 {
                            input {
                                key: "box-o-{axis}",
                                class: "num-input",
                                r#type: "number",
                                step: "0.1",
                                value: "{origin[axis]:.3}",
                                onchange: move |evt| {
                                    if let Ok(v) = evt.value().trim().parse::<f64>() {
                                        let mut next = origin;
                                        next[axis] = v;
                                        apply_payload_edit(
                                            state,
                                            bridge,
                                            node_id,
                                            NodePayload::BoxSolid {
                                                origin: next,
                                                size,
                                            },
                                        );
                                    }
                                },
                            }
                        }
                    }
                    span { class: "inspector-field-label", "Size" }
                    div { class: "vec3-row",
                        for axis in 0..3 {
                            input {
                                key: "box-s-{axis}",
                                class: "num-input",
                                r#type: "number",
                                step: "0.1",
                                value: "{size[axis]:.3}",
                                onchange: move |evt| {
                                    if let Ok(v) = evt.value().trim().parse::<f64>() {
                                        let mut next = size;
                                        next[axis] = v;
                                        apply_payload_edit(
                                            state,
                                            bridge,
                                            node_id,
                                            NodePayload::BoxSolid {
                                                origin,
                                                size: next,
                                            },
                                        );
                                    }
                                },
                            }
                        }
                    }
                }
            }
        }
        NodePayload::CylinderSolid {
            origin,
            axis,
            radius,
            height,
        } => {
            rsx! {
                div { class: "section-title", "Cylinder Solid (m)" }
                div { class: "form-grid",
                    span { class: "inspector-field-label", "Radius" }
                    input {
                        class: "num-input",
                        r#type: "number",
                        step: "0.05",
                        value: "{radius:.3}",
                        onchange: move |evt| {
                            if let Ok(v) = evt.value().trim().parse::<f64>() {
                                apply_payload_edit(
                                    state,
                                    bridge,
                                    node_id,
                                    NodePayload::CylinderSolid {
                                        origin,
                                        axis,
                                        radius: v,
                                        height,
                                    },
                                );
                            }
                        },
                    }
                    span { class: "inspector-field-label", "Height" }
                    input {
                        class: "num-input",
                        r#type: "number",
                        step: "0.1",
                        value: "{height:.3}",
                        onchange: move |evt| {
                            if let Ok(v) = evt.value().trim().parse::<f64>() {
                                apply_payload_edit(
                                    state,
                                    bridge,
                                    node_id,
                                    NodePayload::CylinderSolid {
                                        origin,
                                        axis,
                                        radius,
                                        height: v,
                                    },
                                );
                            }
                        },
                    }
                }
            }
        }
        NodePayload::ScalarParam { value, unit } => {
            rsx! {
                div { class: "section-title", "Scalar Parameter ({unit})" }
                div { class: "form-grid",
                    span { class: "inspector-field-label", "Value" }
                    input {
                        class: "num-input",
                        r#type: "number",
                        step: "0.1",
                        value: "{value:.3}",
                        onchange: move |evt| {
                            if let Ok(v) = evt.value().trim().parse::<f64>() {
                                apply_payload_edit(
                                    state,
                                    bridge,
                                    node_id,
                                    NodePayload::ScalarParam {
                                        value: v,
                                        unit: unit.clone(),
                                    },
                                );
                            }
                        },
                    }
                }
            }
        }
        other => rsx! {
            div { class: "section-title", "Payload" }
            div { class: "inspector-value-mono", "{other:?}" }
        },
    }
}
