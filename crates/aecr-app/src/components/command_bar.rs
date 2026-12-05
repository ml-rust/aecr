//! Rhino-style command bar docked above `StatusBar` with history navigation and live feedback.

use dioxus_native::prelude::*;

use crate::command_bar::execute_command_line;
use crate::state::AppState;
use crate::viewport_bridge::{SharedViewportBridge, sync_bridge};

/// Interactive Rhino-style command bar supporting history (`ArrowUp`/`ArrowDown`) and Enter submit.
#[component]
pub fn CommandBar() -> Element {
    let mut state = use_context::<Signal<AppState>>();
    let bridge = use_context::<CopyValue<SharedViewportBridge>>();

    let mut draft = use_signal(String::new);
    let mut history = use_signal(Vec::<String>::new);
    let mut history_cursor = use_signal(|| None::<usize>);
    let mut response = use_signal(|| "Type 'help' for commands".to_owned());

    let draft_val = draft.read().clone();
    let hint_val = response.read().clone();

    rsx! {
        div { class: "command-bar",
            span { class: "command-prompt", ">" }
            input {
                class: "command-input",
                r#type: "text",
                placeholder: "Command (e.g. wall W1 0,0 5,0 3.0 0.2 | verify | role qs | help)",
                value: "{draft_val}",
                oninput: move |evt| {
                    draft.set(evt.value());
                    history_cursor.set(None);
                },
                onkeydown: move |evt| {
                    match evt.key() {
                        Key::Named(NamedKey::Enter) => {
                            let line = draft.read().trim().to_owned();
                            if line.is_empty() {
                                return;
                            }
                            history.write().push(line.clone());
                            history_cursor.set(None);
                            draft.set(String::new());

                            let mut app = state.write();
                            match execute_command_line(&mut app, &line) {
                                Ok(msg) => response.set(msg),
                                Err(err) => {
                                    let err_msg = format!("Error: {err}");
                                    app.status_message = err_msg.clone();
                                    response.set(err_msg);
                                }
                            }
                            sync_bridge(&bridge.read(), &app);
                        }
                        Key::Named(NamedKey::ArrowUp) => {
                            let hist = history.read();
                            if hist.is_empty() {
                                return;
                            }
                            let next_idx = match *history_cursor.read() {
                                None => hist.len().saturating_sub(1),
                                Some(cur) => cur.saturating_sub(1),
                            };
                            if let Some(entry) = hist.get(next_idx) {
                                draft.set(entry.clone());
                                history_cursor.set(Some(next_idx));
                            }
                        }
                        Key::Named(NamedKey::ArrowDown) => {
                            let hist = history.read();
                            if hist.is_empty() {
                                return;
                            }
                            let cur = *history_cursor.read();
                            if let Some(idx) = cur {
                                let next_idx = idx.saturating_add(1);
                                if let Some(entry) = hist.get(next_idx) {
                                    draft.set(entry.clone());
                                    history_cursor.set(Some(next_idx));
                                } else {
                                    draft.set(String::new());
                                    history_cursor.set(None);
                                }
                            }
                        }
                        _ => {}
                    }
                },
            }
            span { class: "command-hint", "{hint_val}" }
        }
    }
}
