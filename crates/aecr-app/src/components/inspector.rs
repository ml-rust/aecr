//! Stacked floating right-column Property Inspector card with `Attributes | Geometry | Section`
//! tabs, tabular numeric inputs, and `Borrow` / `Delete` action footer.

use aecr_pig::{NodeId, NodePayload};
use aecr_view::{FACE_MAX_X, FACE_MAX_Y, FACE_MAX_Z, FACE_MIN_X, FACE_MIN_Y, FACE_MIN_Z};
use dioxus_native::prelude::*;

use crate::components::icons::IconTrash;
use crate::state::AppState;
use crate::viewport_bridge::{SharedViewportBridge, sync_bridge};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum InspectorTab {
    #[default]
    Attributes,
    Geometry,
    Section,
}

/// Floating property inspector card for the selected PIG element and 6-face section box.
#[component]
pub fn Inspector() -> Element {
    let mut state = use_context::<Signal<AppState>>();
    let bridge = use_context::<CopyValue<SharedViewportBridge>>();
    let mut active_tab = use_signal(InspectorTab::default);

    let (selected_node, section_box, section_enabled, has_selection) = {
        let app = state.read();
        let node = app
            .primary_selected()
            .and_then(|id| app.bus.graph().get(id).cloned());
        (
            node,
            app.section_box,
            app.section_enabled,
            !app.selected.is_empty(),
        )
    };

    let tab = *active_tab.read();
    let faces = [
        (FACE_MIN_X, "-X", section_box.min[0]),
        (FACE_MAX_X, "+X", section_box.max[0]),
        (FACE_MIN_Y, "-Y", section_box.min[1]),
        (FACE_MAX_Y, "+Y", section_box.max[1]),
        (FACE_MIN_Z, "-Z", section_box.min[2]),
        (FACE_MAX_Z, "+Z", section_box.max[2]),
    ];

    rsx! {
        section { class: "studio-card inspector-card",
            div { class: "card-header",
                div { class: "card-title-group",
                    span { class: "drag-grip", "⋮⋮" }
                    span { class: "card-title", "Inspector" }
                }
                if let Some(ref node) = selected_node {
                    span { class: "pill-badge badge-accent", "#{node.id.get()}" }
                }
            }

            div { class: "card-tabs",
                button {
                    class: tab_btn_class(tab == InspectorTab::Attributes),
                    onclick: move |_| active_tab.set(InspectorTab::Attributes),
                    "Attributes"
                }
                button {
                    class: tab_btn_class(tab == InspectorTab::Geometry),
                    onclick: move |_| active_tab.set(InspectorTab::Geometry),
                    "Geometry"
                }
                button {
                    class: tab_btn_class(tab == InspectorTab::Section),
                    onclick: move |_| active_tab.set(InspectorTab::Section),
                    "Section"
                }
            }

            div { class: "card-scroll",
                match tab {
                    InspectorTab::Attributes => {
                        if let Some(node) = selected_node {
                            let short_hash: String =
                                node.content_hash.to_hex().chars().take(12).collect();
                            let guid_str = node.guid.as_str().to_owned();
                            rsx! {
                                div { class: "form-grid",
                                    span { class: "field-label", "Name" }
                                    span { class: "field-value-mono", "{node.name}" }
                                    span { class: "field-label", "Node ID" }
                                    span { class: "field-value-mono tabular-nums", "#{node.id.get()}" }
                                    span { class: "field-label", "Kind" }
                                    span { class: "field-value-mono", "{node.kind:?}" }
                                    span { class: "field-label", "GUID" }
                                    span { class: "field-value-mono truncate", "{guid_str}" }
                                    span { class: "field-label", "Hash" }
                                    span { class: "field-value-mono tabular-nums", "{short_hash}" }
                                    span { class: "field-label", "Inputs" }
                                    span { class: "field-value-mono tabular-nums", "{node.inputs.len()} dep(s)" }
                                }
                            }
                        } else {
                            rsx! {
                                div { class: "empty-hint", "Select an element in the Model Tree or 3D Viewport." }
                            }
                        }
                    }
                    InspectorTab::Geometry => {
                        if let Some(node) = selected_node {
                            rsx! {
                                PayloadEditor { node_id: node.id, payload: node.payload }
                            }
                        } else {
                            rsx! {
                                div { class: "empty-hint", "Select a solid or parameter to edit geometry." }
                            }
                        }
                    }
                    InspectorTab::Section => rsx! {
                        div { class: "section-toggle-row",
                            span { class: "field-label", "Section Box Clipping" }
                            button {
                                class: if section_enabled { "btn btn-active" } else { "btn" },
                                onclick: move |_| {
                                    let mut app = state.write();
                                    app.toggle_section_box();
                                    sync_bridge(&bridge.read(), &app);
                                },
                                if section_enabled { "Active" } else { "Inactive" }
                            }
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
                                        span { class: "field-value-mono", "{label}" }
                                        input {
                                            class: "num-input tabular-nums",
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
                    },
                }
            }

            div { class: "card-footer",
                button {
                    class: "btn",
                    disabled: !has_selection,
                    onclick: move |_| {
                        let mut app = state.write();
                        if let Err(err) = app.borrow_selected() {
                            app.status_message = format!("Borrow error: {err}");
                        }
                    },
                    "Borrow"
                }
                button {
                    class: "btn btn-danger",
                    disabled: !has_selection,
                    onclick: move |_| {
                        let mut app = state.write();
                        if let Err(err) = app.delete_selected() {
                            app.status_message = format!("Delete error: {err}");
                        }
                        sync_bridge(&bridge.read(), &app);
                    },
                    IconTrash {}
                    span { "Delete" }
                }
            }
        }
    }
}

fn tab_btn_class(active: bool) -> &'static str {
    if active {
        "card-tab card-tab-active"
    } else {
        "card-tab"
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
                div { class: "section-subtitle", "Box Solid (m)" }
                div { class: "form-grid",
                    span { class: "field-label", "Origin" }
                    div { class: "vec3-row",
                        for axis in 0..3 {
                            input {
                                key: "box-o-{axis}",
                                class: "num-input tabular-nums",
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
                    span { class: "field-label", "Size" }
                    div { class: "vec3-row",
                        for axis in 0..3 {
                            input {
                                key: "box-s-{axis}",
                                class: "num-input tabular-nums",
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
                div { class: "section-subtitle", "Cylinder Solid (m)" }
                div { class: "form-grid",
                    span { class: "field-label", "Radius" }
                    input {
                        class: "num-input tabular-nums",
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
                    span { class: "field-label", "Height" }
                    input {
                        class: "num-input tabular-nums",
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
                div { class: "section-subtitle", "Scalar Parameter ({unit})" }
                div { class: "form-grid",
                    span { class: "field-label", "Value" }
                    input {
                        class: "num-input tabular-nums",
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
            div { class: "section-subtitle", "Payload" }
            div { class: "field-value-mono", "{other:?}" }
        },
    }
}
