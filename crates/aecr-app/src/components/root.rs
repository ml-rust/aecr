//! Root workbench shell component providing reactive state, stylesheets, and global shortcuts.

use std::sync::Arc;

use dioxus_native::prelude::*;
use dioxus_native::winit::event::{ElementState, WindowEvent};
use dioxus_native::winit::keyboard::ModifiersState;
use dioxus_native::winit::window::Window;

use crate::components::bottom_dock::BottomDock;
use crate::components::command_bar::CommandBar;
use crate::components::create_palette::CreatePalette;
use crate::components::inspector::Inspector;
use crate::components::project_tree::ProjectTree;
use crate::components::status_bar::StatusBar;
use crate::components::toolbar::Toolbar;
use crate::components::viewport::Viewport;
use crate::components::workspace_switcher::WorkspaceSwitcher;
use crate::shortcuts::{KeyChord, match_shortcut};
use crate::state::AppState;
use crate::viewport_bridge::{SharedViewportBridge, new_shared_bridge, sync_bridge};

const TOKENS_CSS: &str = include_str!("../../assets/tokens.css");
const LAYOUT_CSS: &str = include_str!("../../assets/layout.css");
const THEME_CSS: &str = include_str!("../../assets/theme.css");

/// Top-level Dioxus Native component for the `aecr` AEC/BIM desktop workbench.
#[component]
pub fn RootApp() -> Element {
    let init_result = use_hook(|| AppState::with_demo_scene().map_err(|e| e.to_string()));
    let initial_state = match init_result {
        Ok(state) => state,
        Err(err) => {
            return rsx! {
                style { "{TOKENS_CSS}" }
                style { "{LAYOUT_CSS}" }
                style { "{THEME_CSS}" }
                div { class: "workbench-shell",
                    div { class: "empty-hint", "Failed to initialize workbench: {err}" }
                }
            };
        }
    };

    let state = use_context_provider(|| Signal::new(initial_state));
    let bridge: CopyValue<SharedViewportBridge> = use_context_provider(|| {
        let snapshot = state.read();
        CopyValue::new(new_shared_bridge(&snapshot))
    });

    {
        let current = state.read();
        sync_bridge(&bridge.read(), &current);
    }

    let has_window = try_consume_context::<Arc<dyn Window>>().is_some();

    rsx! {
        style { "{TOKENS_CSS}" }
        style { "{LAYOUT_CSS}" }
        style { "{THEME_CSS}" }
        if has_window {
            GlobalShortcutsHost {}
        }
        div { class: "workbench-shell",
            Toolbar {}
            WorkspaceSwitcher {}
            CreatePalette {}
            ProjectTree {}
            Viewport {}
            Inspector {}
            BottomDock {}
            CommandBar {}
            StatusBar {}
        }
    }
}

#[component]
fn GlobalShortcutsHost() -> Element {
    let mut state = use_context::<Signal<AppState>>();
    let bridge = use_context::<CopyValue<SharedViewportBridge>>();
    let mut modifiers = use_signal(ModifiersState::empty);

    dioxus_native::use_window_event(move |event, _target| match event {
        WindowEvent::ModifiersChanged(mods) => {
            modifiers.set(mods.state());
        }
        WindowEvent::KeyboardInput {
            event: key_event, ..
        } => {
            if key_event.state == ElementState::Pressed
                && !key_event.repeat
                && let Some(chord) = KeyChord::from_winit(key_event, *modifiers.read())
                && let Some(action) = match_shortcut(&chord)
            {
                let mut app = state.write();
                if let Err(err) = app.execute_shortcut(action) {
                    app.status_message = format!("Shortcut error: {err}");
                }
                sync_bridge(&bridge.read(), &app);
            }
        }
        _ => {}
    });

    rsx! {}
}

#[cfg(test)]
mod tests {
    use dioxus_native::prelude::*;

    use super::RootApp;
    use crate::components::ai_panel::AiPanel;
    use crate::components::cde_panel::CdePanel;
    use crate::state::AppState;
    use crate::viewport_bridge::{SharedViewportBridge, new_shared_bridge};

    #[test]
    fn root_app_headless_vdom_rebuilds_without_window() {
        let mut dom = VirtualDom::new(RootApp);
        dom.rebuild_in_place();
    }

    #[component]
    fn CdeAndAiPanelsHarness() -> Element {
        let Ok(initial_state) = AppState::with_demo_scene() else {
            return rsx! {};
        };
        let state = use_context_provider(|| Signal::new(initial_state));
        let _bridge: CopyValue<SharedViewportBridge> = use_context_provider(|| {
            let snapshot = state.read();
            CopyValue::new(new_shared_bridge(&snapshot))
        });
        rsx! {
            CdePanel {}
            AiPanel {}
        }
    }

    #[test]
    fn cde_and_ai_panels_headless_vdom_rebuild_cleanly() {
        let mut dom = VirtualDom::new(CdeAndAiPanelsHarness);
        dom.rebuild_in_place();
    }
}
