//! Root AECR Studio shell component providing reactive state, dual-theme stylesheets,
//! configurable presets for screenshot capture, and global shortcuts.

use std::sync::Arc;

use dioxus_native::prelude::*;
use dioxus_native::winit::event::{ElementState, WindowEvent};
use dioxus_native::winit::keyboard::ModifiersState;
use dioxus_native::winit::window::Window;

use crate::components::command_palette::CommandPalette;
use crate::components::header::Header;
use crate::components::inspector::Inspector;
use crate::components::model_views::{
    AiDiffView, ClashCoordView, CodeAuditView, CommandLogView, CostBoq5DView, PlanSheet2DView,
    SyncCdeView,
};
use crate::components::project_tree::ProjectTree;
use crate::components::sidebar::Sidebar;
use crate::components::status_bar::StatusBar;
use crate::components::viewport::Viewport;
use crate::shortcuts::{KeyChord, match_shortcut};
use crate::state::{AppState, StudioView, ThemeMode};
use crate::viewport_bridge::{SharedViewportBridge, new_shared_bridge, sync_bridge};

const TOKENS_CSS: &str = include_str!("../../assets/tokens.css");
const LAYOUT_CSS: &str = include_str!("../../assets/layout.css");
const THEME_CSS: &str = include_str!("../../assets/theme.css");

/// Launch configuration for [`StudioRoot`] allowing preset [`StudioView`] and [`ThemeMode`].
#[derive(Props, Clone, PartialEq, Eq)]
pub struct StudioRootProps {
    /// Initial workspace view rendered in the main studio canvas.
    #[props(default = StudioView::Model3D)]
    pub initial_view: StudioView,
    /// Initial color theme (`Dark` or `Light`).
    #[props(default = ThemeMode::Dark)]
    pub initial_theme: ThemeMode,
    /// Whether the `Cmd+K` command palette modal starts open (used by headless screenshot presets).
    #[props(default)]
    pub open_command_palette: bool,
}

/// Top-level zero-arg Dioxus Native component for desktop launcher and default tests.
#[component]
pub fn RootApp() -> Element {
    rsx! {
        StudioRoot {
            initial_view: StudioView::Model3D,
            initial_theme: ThemeMode::Dark,
        }
    }
}

/// Configurable AECR Studio shell accepting initial [`StudioView`] and [`ThemeMode`] presets.
#[component]
pub fn StudioRoot(props: StudioRootProps) -> Element {
    let initial_view = props.initial_view;
    let initial_theme = props.initial_theme;
    let open_command_palette = props.open_command_palette;

    let init_result = use_hook(|| {
        AppState::with_rich_demo_scene()
            .map(|mut s| {
                s.set_theme(initial_theme);
                s.set_studio_view(initial_view);
                s.set_command_palette_open(open_command_palette);
                s
            })
            .map_err(|e| e.to_string())
    });

    let initial_state = match init_result {
        Ok(state) => state,
        Err(err) => {
            return rsx! {
                style { "{TOKENS_CSS}" }
                style { "{LAYOUT_CSS}" }
                style { "{THEME_CSS}" }
                div { class: "studio-shell", "data-theme": initial_theme.as_attr(),
                    div { class: "empty-hint", "Failed to initialize AECR Studio: {err}" }
                }
            };
        }
    };

    let state = use_context_provider(|| Signal::new(initial_state));
    let bridge: CopyValue<SharedViewportBridge> = use_context_provider(|| {
        let snapshot = state.read();
        CopyValue::new(new_shared_bridge(&snapshot))
    });

    let (active_view, active_theme, palette_open) = {
        let current = state.read();
        sync_bridge(&bridge.read(), &current);
        (
            current.studio_view,
            current.theme,
            current.command_palette_open,
        )
    };

    let has_window = try_consume_context::<Arc<dyn Window>>().is_some();

    rsx! {
        style { "{TOKENS_CSS}" }
        style { "{LAYOUT_CSS}" }
        style { "{THEME_CSS}" }
        if has_window {
            GlobalShortcutsHost {}
        }
        div { class: "studio-shell", "data-theme": active_theme.as_attr(),
            Sidebar {}
            div { class: "studio-main-column",
                Header {}
                main { class: "studio-workspace",
                    match active_view {
                        StudioView::Model3D => rsx! {
                            div { class: "model3d-layout",
                                div { class: "model3d-canvas-col",
                                    Viewport {}
                                }
                                aside { class: "model3d-right-col",
                                    ProjectTree {}
                                    Inspector {}
                                }
                            }
                        },
                        StudioView::PlanSheet2D => rsx! { PlanSheet2DView {} },
                        StudioView::CostBoq5D => rsx! { CostBoq5DView {} },
                        StudioView::CodeAudit => rsx! { CodeAuditView {} },
                        StudioView::AiDiff => rsx! { AiDiffView {} },
                        StudioView::SyncCde => rsx! { SyncCdeView {} },
                        StudioView::ClashCoord => rsx! { ClashCoordView {} },
                        StudioView::CommandLog => rsx! { CommandLogView {} },
                    }
                }
                StatusBar {}
            }
            if palette_open {
                CommandPalette {}
            }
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

    use super::{RootApp, StudioRoot, StudioRootProps};
    use crate::components::ai_panel::AiPanel;
    use crate::components::cde_panel::CdePanel;
    use crate::state::{AppState, StudioView, ThemeMode};
    use crate::viewport_bridge::{SharedViewportBridge, new_shared_bridge};

    #[test]
    fn root_app_headless_vdom_rebuilds_without_window() {
        let mut dom = VirtualDom::new(RootApp);
        dom.rebuild_in_place();
    }

    #[test]
    fn all_studio_views_and_both_themes_rebuild_cleanly() {
        for theme in [ThemeMode::Dark, ThemeMode::Light] {
            for view in StudioView::ALL {
                let mut dom = VirtualDom::new_with_props(
                    StudioRoot,
                    StudioRootProps {
                        initial_view: view,
                        initial_theme: theme,
                        open_command_palette: false,
                    },
                );
                dom.rebuild_in_place();
            }
            let mut palette_dom = VirtualDom::new_with_props(
                StudioRoot,
                StudioRootProps {
                    initial_view: StudioView::Model3D,
                    initial_theme: theme,
                    open_command_palette: true,
                },
            );
            palette_dom.rebuild_in_place();
        }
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
