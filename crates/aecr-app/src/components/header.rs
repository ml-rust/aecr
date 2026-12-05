//! Unified top header (`48px`) with ISO 19650 container pill, interactive command palette,
//! physics execution, theme switcher, and actor badge.

use aecr_sync::CdeState;
use dioxus_native::prelude::*;

use crate::command_bar::execute_command_line;
use crate::components::icons::{IconMoon, IconPlay, IconRedo, IconSearch, IconSun, IconUndo};
use crate::state::{AppState, ThemeMode};
use crate::viewport_bridge::{SharedViewportBridge, sync_bridge};

/// Unified top studio header (`48px`).
#[component]
pub fn Header() -> Element {
    let mut state = use_context::<Signal<AppState>>();
    let bridge = use_context::<CopyValue<SharedViewportBridge>>();
    let mut command_draft = use_signal(String::new);

    let (container_code, cde_state, can_undo, can_redo, theme, actor_initial) = {
        let app = state.read();
        let initial = app
            .cde
            .actor
            .as_str()
            .chars()
            .next()
            .map_or('A', |ch| ch.to_ascii_uppercase());
        (
            app.cde.container_id().canonical_code(),
            app.cde.state(),
            app.bus.can_undo(),
            app.bus.can_redo(),
            app.theme,
            initial,
        )
    };

    let (cde_pill_class, cde_short, dot_class) = match cde_state {
        CdeState::WorkInProgress => ("pill-badge badge-warning", "WIP", "status-dot dot-warning"),
        CdeState::Shared => ("pill-badge badge-accent", "SHARED", "status-dot dot-accent"),
        CdeState::Published => (
            "pill-badge badge-success",
            "PUBLISHED",
            "status-dot dot-success",
        ),
        CdeState::Archived => ("pill-badge badge-muted", "ARCHIVED", "status-dot dot-muted"),
    };

    let draft_val = command_draft.read().clone();

    rsx! {
        header { class: "studio-header",
            div { class: "header-left",
                div { class: "container-pill",
                    span { class: "{dot_class}" }
                    span { class: "container-project", "Office Block" }
                    span { class: "container-sep", "·" }
                    span { class: "container-code", "{container_code}" }
                    span { class: "{cde_pill_class}", "{cde_short}" }
                }
            }

            div { class: "header-center",
                div { class: "command-pill",
                    IconSearch {}
                    div { class: "header-search-wrap",
                        input {
                            class: "command-pill-input",
                            r#type: "text",
                            placeholder: "Search or run command...",
                            value: "{draft_val}",
                            oninput: move |evt| command_draft.set(evt.value()),
                            onkeydown: move |evt| {
                                if evt.key() == Key::Named(NamedKey::Enter) {
                                    let line = command_draft.read().trim().to_owned();
                                    if line.is_empty() {
                                        return;
                                    }
                                    command_draft.set(String::new());
                                    let mut app = state.write();
                                    if let Err(err) = execute_command_line(&mut app, &line) {
                                        app.status_message = format!("Command error: {err}");
                                    }
                                    sync_bridge(&bridge.read(), &app);
                                }
                            },
                        }
                        if draft_val.is_empty() {
                            span { class: "header-search-placeholder", "Search or run command..." }
                        }
                    }
                    button {
                        class: "kbd-chip kbd-chip-btn",
                        r#type: "button",
                        title: "Open Command Palette (Cmd+K)",
                        onclick: move |_| {
                            state.write().toggle_command_palette();
                        },
                        "Cmd K"
                    }
                }
            }

            div { class: "header-right",
                button {
                    class: "icon-btn",
                    title: "Undo",
                    disabled: !can_undo,
                    onclick: move |_| {
                        let mut app = state.write();
                        if let Err(err) = app.undo() {
                            app.status_message = format!("Undo error: {err}");
                        }
                        sync_bridge(&bridge.read(), &app);
                    },
                    IconUndo {}
                }
                button {
                    class: "icon-btn",
                    title: "Redo",
                    disabled: !can_redo,
                    onclick: move |_| {
                        let mut app = state.write();
                        if let Err(err) = app.redo() {
                            app.status_message = format!("Redo error: {err}");
                        }
                        sync_bridge(&bridge.read(), &app);
                    },
                    IconRedo {}
                }
                button {
                    class: "btn-primary-pill",
                    onclick: move |_| {
                        let mut app = state.write();
                        if let Err(err) = app.run_tier2_verification() {
                            app.status_message = format!("Physics error: {err}");
                        }
                        sync_bridge(&bridge.read(), &app);
                    },
                    IconPlay {}
                    span { "Run Physics" }
                }
                button {
                    class: "icon-btn",
                    title: if theme == ThemeMode::Dark { "Switch to Light Theme" } else { "Switch to Dark Theme" },
                    onclick: move |_| {
                        let mut app = state.write();
                        app.toggle_theme();
                        sync_bridge(&bridge.read(), &app);
                    },
                    if theme == ThemeMode::Dark {
                        IconSun {}
                    } else {
                        IconMoon {}
                    }
                }
                div { class: "actor-avatar", title: "Active Author", "{actor_initial}" }
            }
        }
    }
}
