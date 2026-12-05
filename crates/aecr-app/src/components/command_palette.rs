//! Commercial-grade `Cmd+K` Command Palette modal with categorized fuzzy-filtered actions,
//! crisp inline SVG icons, right-aligned shortcut chips, and live workbench dispatch.

use dioxus_native::prelude::*;

use crate::components::icons::{
    IconCompass, IconCube, IconGitBranch, IconLayers, IconMoon, IconPlay, IconRedo, IconSearch,
    IconShield, IconSparkles, IconSun, IconTable, IconTerminal, IconUndo,
};
use crate::io::{
    export_bbs_csv, export_bcf3_file, export_boq_xlsx, export_dossier_pdf, export_saf_file,
    export_sld_svg_file, export_to_temp_status,
};
use crate::state::{AppState, StudioView, ThemeMode};
use crate::viewport_bridge::{SharedViewportBridge, sync_bridge};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PaletteCategory {
    Navigation,
    AuthoringAndView,
    EngineeringAndExports,
}

impl PaletteCategory {
    const ALL: [Self; 3] = [
        Self::Navigation,
        Self::AuthoringAndView,
        Self::EngineeringAndExports,
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::Navigation => "NAVIGATION",
            Self::AuthoringAndView => "AUTHORING & VIEW",
            Self::EngineeringAndExports => "ENGINEERING & EXPORTS",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PaletteIcon {
    Cube,
    Layers,
    Table,
    Shield,
    Sparkles,
    GitBranch,
    Undo,
    Redo,
    Compass,
    SectionBox,
    Theme,
    Play,
    Terminal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PaletteAction {
    Navigate(StudioView),
    Undo,
    Redo,
    FitView,
    ToggleSectionBox,
    ToggleTheme,
    RunTier2Physics,
    ExportBoqXlsx,
    ExportBbsCsv,
    ExportDossierPdf,
    ExportSafJson,
    ExportSldSvg,
    ExportBcfZip,
}

#[derive(Debug, Clone, Copy)]
struct PaletteEntry {
    id: &'static str,
    category: PaletteCategory,
    label: &'static str,
    shortcut: Option<&'static str>,
    icon: PaletteIcon,
    action: PaletteAction,
}

const PALETTE_ENTRIES: &[PaletteEntry] = &[
    PaletteEntry {
        id: "nav-3d-model",
        category: PaletteCategory::Navigation,
        label: "3D Model",
        shortcut: None,
        icon: PaletteIcon::Cube,
        action: PaletteAction::Navigate(StudioView::Model3D),
    },
    PaletteEntry {
        id: "nav-2d-sheet",
        category: PaletteCategory::Navigation,
        label: "2D Plan Sheet",
        shortcut: None,
        icon: PaletteIcon::Layers,
        action: PaletteAction::Navigate(StudioView::PlanSheet2D),
    },
    PaletteEntry {
        id: "nav-5d-boq",
        category: PaletteCategory::Navigation,
        label: "5D Cost BOQ",
        shortcut: None,
        icon: PaletteIcon::Table,
        action: PaletteAction::Navigate(StudioView::CostBoq5D),
    },
    PaletteEntry {
        id: "nav-code-audit",
        category: PaletteCategory::Navigation,
        label: "Code Audit & Physics",
        shortcut: None,
        icon: PaletteIcon::Shield,
        action: PaletteAction::Navigate(StudioView::CodeAudit),
    },
    PaletteEntry {
        id: "nav-ai-diff",
        category: PaletteCategory::Navigation,
        label: "AI Spatial Diff",
        shortcut: None,
        icon: PaletteIcon::Sparkles,
        action: PaletteAction::Navigate(StudioView::AiDiff),
    },
    PaletteEntry {
        id: "nav-sync-cde",
        category: PaletteCategory::Navigation,
        label: "Sync & ISO 19650 CDE",
        shortcut: None,
        icon: PaletteIcon::GitBranch,
        action: PaletteAction::Navigate(StudioView::SyncCde),
    },
    PaletteEntry {
        id: "nav-clash-coord",
        category: PaletteCategory::Navigation,
        label: "Clash & Linked Models",
        shortcut: None,
        icon: PaletteIcon::Compass,
        action: PaletteAction::Navigate(StudioView::ClashCoord),
    },
    PaletteEntry {
        id: "act-undo",
        category: PaletteCategory::AuthoringAndView,
        label: "Undo Last Command",
        shortcut: Some("Ctrl+Z"),
        icon: PaletteIcon::Undo,
        action: PaletteAction::Undo,
    },
    PaletteEntry {
        id: "act-redo",
        category: PaletteCategory::AuthoringAndView,
        label: "Redo Command",
        shortcut: Some("Ctrl+Y"),
        icon: PaletteIcon::Redo,
        action: PaletteAction::Redo,
    },
    PaletteEntry {
        id: "act-fit-view",
        category: PaletteCategory::AuthoringAndView,
        label: "Fit Camera to Scene",
        shortcut: Some("F"),
        icon: PaletteIcon::Compass,
        action: PaletteAction::FitView,
    },
    PaletteEntry {
        id: "act-section-box",
        category: PaletteCategory::AuthoringAndView,
        label: "Toggle Section Box",
        shortcut: Some("X"),
        icon: PaletteIcon::SectionBox,
        action: PaletteAction::ToggleSectionBox,
    },
    PaletteEntry {
        id: "act-theme",
        category: PaletteCategory::AuthoringAndView,
        label: "Switch Dark / Light Theme",
        shortcut: None,
        icon: PaletteIcon::Theme,
        action: PaletteAction::ToggleTheme,
    },
    PaletteEntry {
        id: "eng-tier2-physics",
        category: PaletteCategory::EngineeringAndExports,
        label: "Run Tier 2 Physics Verification",
        shortcut: None,
        icon: PaletteIcon::Play,
        action: PaletteAction::RunTier2Physics,
    },
    PaletteEntry {
        id: "eng-export-boq-xlsx",
        category: PaletteCategory::EngineeringAndExports,
        label: "Export BOQ (.xlsx)",
        shortcut: None,
        icon: PaletteIcon::Table,
        action: PaletteAction::ExportBoqXlsx,
    },
    PaletteEntry {
        id: "eng-export-bbs-csv",
        category: PaletteCategory::EngineeringAndExports,
        label: "Export Bar Bending Schedule (BS 8666 CSV)",
        shortcut: None,
        icon: PaletteIcon::Table,
        action: PaletteAction::ExportBbsCsv,
    },
    PaletteEntry {
        id: "eng-export-dossier-pdf",
        category: PaletteCategory::EngineeringAndExports,
        label: "Export Calculation Dossier (PDF/A-2b)",
        shortcut: None,
        icon: PaletteIcon::Shield,
        action: PaletteAction::ExportDossierPdf,
    },
    PaletteEntry {
        id: "eng-export-saf-json",
        category: PaletteCategory::EngineeringAndExports,
        label: "Export Structural Analytical Format (SAF JSON)",
        shortcut: None,
        icon: PaletteIcon::Terminal,
        action: PaletteAction::ExportSafJson,
    },
    PaletteEntry {
        id: "eng-export-sld-svg",
        category: PaletteCategory::EngineeringAndExports,
        label: "Export Electrical Single-Line Diagram (SLD SVG)",
        shortcut: None,
        icon: PaletteIcon::Shield,
        action: PaletteAction::ExportSldSvg,
    },
    PaletteEntry {
        id: "eng-export-bcf-zip",
        category: PaletteCategory::EngineeringAndExports,
        label: "Export BCF 3.0 Issues (.bcfzip)",
        shortcut: None,
        icon: PaletteIcon::Compass,
        action: PaletteAction::ExportBcfZip,
    },
];

/// Centered `Cmd+K` Command Palette modal overlay.
#[component]
pub fn CommandPalette() -> Element {
    let mut state = use_context::<Signal<AppState>>();
    let bridge = use_context::<CopyValue<SharedViewportBridge>>();
    let mut query = use_signal(String::new);

    let active_theme = state.read().theme;
    let query_text = query.read().clone();

    let matching_entries: Vec<&'static PaletteEntry> = PALETTE_ENTRIES
        .iter()
        .filter(|entry| {
            fuzzy_matches(&query_text, entry.label)
                || fuzzy_matches(&query_text, entry.category.label())
        })
        .collect();
    let total_matches = matching_entries.len();
    let first_match_action = matching_entries.first().map(|entry| entry.action);
    let first_match_id = matching_entries.first().map(|entry| entry.id);

    let mut run_action = move |action: PaletteAction| {
        let mut app = state.write();
        execute_palette_action(&mut app, action);
        app.set_command_palette_open(false);
        sync_bridge(&bridge.read(), &app);
    };

    rsx! {
        div {
            class: "cmd-palette-backdrop",
            onclick: move |_| {
                state.write().set_command_palette_open(false);
            },
            div {
                class: "cmd-palette-card",
                onclick: move |evt| {
                    evt.stop_propagation();
                },
                div { class: "cmd-palette-search",
                    span { class: "cmd-palette-search-icon",
                        IconSearch {}
                    }
                    div { class: "cmd-palette-input-wrap",
                        input {
                            class: "cmd-palette-input",
                            r#type: "text",
                            placeholder: "Type a command or search actions...",
                            value: "{query_text}",
                            oninput: move |evt| query.set(evt.value()),
                            onkeydown: move |evt| {
                                match evt.key() {
                                    Key::Named(NamedKey::Escape) => {
                                        state.write().set_command_palette_open(false);
                                    }
                                    Key::Named(NamedKey::Enter) => {
                                        if let Some(action) = first_match_action {
                                            run_action(action);
                                        }
                                    }
                                    _ => {}
                                }
                            },
                        }
                        if query_text.is_empty() {
                            span {
                                class: "cmd-palette-placeholder",
                                "Type a command or search actions..."
                            }
                        }
                    }
                    button {
                        class: "cmd-palette-esc",
                        r#type: "button",
                        title: "Close Command Palette (Esc)",
                        onclick: move |_| {
                            state.write().set_command_palette_open(false);
                        },
                        "ESC"
                    }
                }

                div { class: "cmd-palette-body",
                    if matching_entries.is_empty() {
                        div { class: "cmd-palette-empty",
                            "No commands match \"{query_text}\""
                        }
                    } else {
                        for category in PaletteCategory::ALL {
                            {
                                let cat_items: Vec<&'static PaletteEntry> = matching_entries
                                    .iter()
                                    .copied()
                                    .filter(|entry| entry.category == category)
                                    .collect();
                                if cat_items.is_empty() {
                                    rsx! {}
                                } else {
                                    let cat_label = category.label();
                                    rsx! {
                                        div { key: "{cat_label}", class: "cmd-palette-group",
                                            div { class: "cmd-palette-group-label", "{cat_label}" }
                                            for entry in cat_items {
                                                {
                                                    let is_first = first_match_id == Some(entry.id);
                                                    let row_class = if is_first {
                                                        "cmd-palette-row cmd-palette-row-active"
                                                    } else {
                                                        "cmd-palette-row"
                                                    };
                                                    let action = entry.action;
                                                    let icon = entry.icon;
                                                    let label = entry.label;
                                                    let shortcut = entry.shortcut;
                                                    rsx! {
                                                        button {
                                                            key: "{entry.id}",
                                                            class: "{row_class}",
                                                            r#type: "button",
                                                            onclick: move |_| run_action(action),
                                                            span { class: "cmd-palette-row-main",
                                                                span { class: "cmd-palette-icon",
                                                                    {render_palette_icon(icon, active_theme)}
                                                                }
                                                                span { class: "cmd-palette-label truncate", "{label}" }
                                                            }
                                                            if let Some(kbd) = shortcut {
                                                                kbd { class: "cmd-palette-kbd", "{kbd}" }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                div { class: "cmd-palette-footer",
                    div { class: "cmd-palette-footer-hints",
                        span { class: "cmd-palette-hint",
                            kbd { class: "cmd-palette-kbd", "Enter" }
                            " Run action"
                        }
                        span { class: "cmd-palette-hint",
                            kbd { class: "cmd-palette-kbd", "Esc" }
                            " Close"
                        }
                    }
                    span { class: "cmd-palette-count tabular-nums",
                        "{total_matches} actions"
                    }
                }
            }
        }
    }
}

fn render_palette_icon(icon: PaletteIcon, theme: ThemeMode) -> Element {
    match icon {
        PaletteIcon::Cube => rsx! { IconCube {} },
        PaletteIcon::Layers | PaletteIcon::SectionBox => rsx! { IconLayers {} },
        PaletteIcon::Table => rsx! { IconTable {} },
        PaletteIcon::Shield => rsx! { IconShield {} },
        PaletteIcon::Sparkles => rsx! { IconSparkles {} },
        PaletteIcon::GitBranch => rsx! { IconGitBranch {} },
        PaletteIcon::Undo => rsx! { IconUndo {} },
        PaletteIcon::Redo => rsx! { IconRedo {} },
        PaletteIcon::Compass => rsx! { IconCompass {} },
        PaletteIcon::Theme => match theme {
            ThemeMode::Dark => rsx! { IconSun {} },
            ThemeMode::Light => rsx! { IconMoon {} },
        },
        PaletteIcon::Play => rsx! { IconPlay {} },
        PaletteIcon::Terminal => rsx! { IconTerminal {} },
    }
}

/// Case-insensitive subsequence fuzzy match ignoring query whitespace.
fn fuzzy_matches(query: &str, candidate: &str) -> bool {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return true;
    }
    let mut cand_chars = candidate.chars().map(|ch| ch.to_ascii_lowercase());
    trimmed
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .map(|ch| ch.to_ascii_lowercase())
        .all(|q_ch| cand_chars.any(|c_ch| c_ch == q_ch))
}

fn execute_palette_action(app: &mut AppState, action: PaletteAction) {
    match action {
        PaletteAction::Navigate(view) => {
            app.set_studio_view(view);
            app.status_message = format!("View: {}", view.label());
        }
        PaletteAction::Undo => {
            if let Err(err) = app.undo() {
                app.status_message = format!("Undo error: {err}");
            }
        }
        PaletteAction::Redo => {
            if let Err(err) = app.redo() {
                app.status_message = format!("Redo error: {err}");
            }
        }
        PaletteAction::FitView => {
            if let Err(err) = app.fit_view() {
                app.status_message = format!("Fit camera error: {err}");
            }
        }
        PaletteAction::ToggleSectionBox => {
            app.toggle_section_box();
        }
        PaletteAction::ToggleTheme => {
            app.toggle_theme();
        }
        PaletteAction::RunTier2Physics => {
            if let Err(err) = app.run_tier2_verification() {
                app.status_message = format!("Physics error: {err}");
            }
        }
        PaletteAction::ExportBoqXlsx => {
            export_to_temp_status(app, "aecr_boq", "xlsx", "BOQ XLSX", "XLSX", export_boq_xlsx);
        }
        PaletteAction::ExportBbsCsv => {
            export_to_temp_status(app, "aecr_bbs", "csv", "BBS CSV", "BBS", export_bbs_csv);
        }
        PaletteAction::ExportDossierPdf => {
            export_to_temp_status(
                app,
                "aecr_dossier",
                "pdf",
                "Calculation Dossier PDF/A-2b",
                "Dossier",
                export_dossier_pdf,
            );
        }
        PaletteAction::ExportSafJson => {
            export_to_temp_status(
                app,
                "aecr_structural",
                "saf.json",
                "SAF JSON",
                "SAF",
                export_saf_file,
            );
        }
        PaletteAction::ExportSldSvg => {
            export_to_temp_status(
                app,
                "aecr_sld",
                "svg",
                "Electrical SLD SVG",
                "SLD",
                export_sld_svg_file,
            );
        }
        PaletteAction::ExportBcfZip => {
            export_to_temp_status(
                app,
                "aecr_clashes",
                "bcfzip",
                "BCF 3.0 Issues",
                "BCF",
                export_bcf3_file,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{PALETTE_ENTRIES, PaletteAction, execute_palette_action, fuzzy_matches};
    use crate::error::AppError;
    use crate::state::{AppState, StudioView, ThemeMode};

    #[test]
    fn fuzzy_matcher_handles_empty_subsequence_and_misses() {
        assert!(fuzzy_matches("", "3D Model"));
        assert!(fuzzy_matches("   ", "5D Cost BOQ"));
        assert!(fuzzy_matches("boq", "Export BOQ (.xlsx)"));
        assert!(fuzzy_matches(
            "bbs",
            "Export Bar Bending Schedule (BS 8666 CSV)"
        ));
        assert!(fuzzy_matches("t2p", "Run Tier 2 Physics Verification"));
        assert!(!fuzzy_matches("zzz", "3D Model"));
    }

    #[test]
    fn palette_entries_cover_all_nineteen_commands() {
        assert_eq!(PALETTE_ENTRIES.len(), 19);
    }

    #[test]
    fn palette_actions_dispatch_navigation_view_physics_and_exports() -> Result<(), AppError> {
        let mut state = AppState::with_demo_scene()?;

        execute_palette_action(&mut state, PaletteAction::Navigate(StudioView::CostBoq5D));
        assert_eq!(state.studio_view, StudioView::CostBoq5D);

        execute_palette_action(&mut state, PaletteAction::ToggleSectionBox);
        assert!(state.section_enabled);

        execute_palette_action(&mut state, PaletteAction::ToggleTheme);
        assert_eq!(state.theme, ThemeMode::Light);

        execute_palette_action(&mut state, PaletteAction::RunTier2Physics);
        assert!(state.last_tier2_report.is_some());

        execute_palette_action(&mut state, PaletteAction::ExportBoqXlsx);
        assert!(state.status_message.starts_with("Exported BOQ XLSX"));

        execute_palette_action(&mut state, PaletteAction::ExportBbsCsv);
        assert!(state.status_message.starts_with("Exported BBS CSV"));

        execute_palette_action(&mut state, PaletteAction::ExportDossierPdf);
        assert!(
            state
                .status_message
                .starts_with("Exported Calculation Dossier PDF/A-2b")
        );

        execute_palette_action(&mut state, PaletteAction::ExportSafJson);
        assert!(state.status_message.starts_with("Exported SAF JSON"));

        execute_palette_action(&mut state, PaletteAction::ExportSldSvg);
        assert!(
            state
                .status_message
                .starts_with("Exported Electrical SLD SVG")
        );

        execute_palette_action(&mut state, PaletteAction::Navigate(StudioView::ClashCoord));
        assert_eq!(state.studio_view, StudioView::ClashCoord);

        execute_palette_action(&mut state, PaletteAction::ExportBcfZip);
        assert!(state.status_message.starts_with("Exported BCF 3.0 Issues"));
        Ok(())
    }
}
