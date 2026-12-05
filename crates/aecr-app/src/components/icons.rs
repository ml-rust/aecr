//! Crisp inline 16x16 Lucide-style stroke SVG icon components with zero external font dependencies.

use dioxus_native::prelude::*;

/// Isometric 3D cube icon for brand mark and 3D Model view.
#[component]
pub fn IconCube() -> Element {
    rsx! {
        svg {
            class: "studio-icon",
            width: "16",
            height: "16",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "1.8",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            path { d: "M21 16V8a2 2 0 0 0-1-1.73l-7-4a2 2 0 0 0-2 0l-7 4A2 2 0 0 0 3 8v8a2 2 0 0 0 1 1.73l7 4a2 2 0 0 0 2 0l7-4A2 2 0 0 0 21 16z" }
            polyline { points: "3.27 6.96 12 12.01 20.73 6.96" }
            line { x1: "12", y1: "22.08", x2: "12", y2: "12" }
        }
    }
}

/// Layered sheets icon for 2D Plan Sheet view.
#[component]
pub fn IconLayers() -> Element {
    rsx! {
        svg {
            class: "studio-icon",
            width: "16",
            height: "16",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "1.8",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            polygon { points: "12 2 2 7 12 12 22 7 12 2" }
            polyline { points: "2 17 12 22 22 17" }
            polyline { points: "2 12 12 17 22 12" }
        }
    }
}

/// Tabular grid icon for 5D Cost BOQ view.
#[component]
pub fn IconTable() -> Element {
    rsx! {
        svg {
            class: "studio-icon",
            width: "16",
            height: "16",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "1.8",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            rect { x: "3", y: "3", width: "18", height: "18", rx: "2", ry: "2" }
            line { x1: "3", y1: "9", x2: "21", y2: "9" }
            line { x1: "3", y1: "15", x2: "21", y2: "15" }
            line { x1: "9", y1: "3", x2: "9", y2: "21" }
        }
    }
}

/// Shield check icon for Code Audit & Physics verification view.
#[component]
pub fn IconShield() -> Element {
    rsx! {
        svg {
            class: "studio-icon",
            width: "16",
            height: "16",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "1.8",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            path { d: "M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z" }
            polyline { points: "9 12 11 14 15 10" }
        }
    }
}

/// Sparkles icon for Sovereign AI Spatial Diff view.
#[component]
pub fn IconSparkles() -> Element {
    rsx! {
        svg {
            class: "studio-icon",
            width: "16",
            height: "16",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "1.8",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            path { d: "M12 3l1.9 5.1L19 10l-5.1 1.9L12 17l-1.9-5.1L5 10l5.1-1.9L12 3z" }
            path { d: "M5 3v4" }
            path { d: "M3 5h4" }
            path { d: "M19 17v4" }
            path { d: "M17 19h4" }
        }
    }
}

/// Branch icon for ISO 19650 Sync & CDE view.
#[component]
pub fn IconGitBranch() -> Element {
    rsx! {
        svg {
            class: "studio-icon",
            width: "16",
            height: "16",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "1.8",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            line { x1: "6", y1: "3", x2: "6", y2: "15" }
            circle { cx: "18", cy: "6", r: "3" }
            circle { cx: "6", cy: "18", r: "3" }
            path { d: "M18 9a9 9 0 0 1-9 9" }
        }
    }
}

/// Terminal prompt icon for Command Log view.
#[component]
pub fn IconTerminal() -> Element {
    rsx! {
        svg {
            class: "studio-icon",
            width: "16",
            height: "16",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "1.8",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            polyline { points: "4 17 10 11 4 5" }
            line { x1: "12", y1: "19", x2: "20", y2: "19" }
        }
    }
}

/// Sun icon for switching to Light theme.
#[component]
pub fn IconSun() -> Element {
    rsx! {
        svg {
            class: "studio-icon",
            width: "16",
            height: "16",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "1.8",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            circle { cx: "12", cy: "12", r: "4" }
            line { x1: "12", y1: "2", x2: "12", y2: "4" }
            line { x1: "12", y1: "20", x2: "12", y2: "22" }
            line { x1: "4.93", y1: "4.93", x2: "6.34", y2: "6.34" }
            line { x1: "17.66", y1: "17.66", x2: "19.07", y2: "19.07" }
            line { x1: "2", y1: "12", x2: "4", y2: "12" }
            line { x1: "20", y1: "12", x2: "22", y2: "12" }
            line { x1: "6.34", y1: "17.66", x2: "4.93", y2: "19.07" }
            line { x1: "19.07", y1: "4.93", x2: "17.66", y2: "6.34" }
        }
    }
}

/// Moon icon for switching to Dark theme.
#[component]
pub fn IconMoon() -> Element {
    rsx! {
        svg {
            class: "studio-icon",
            width: "16",
            height: "16",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "1.8",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            path { d: "M21 12.79A9 9 0 1 1 11.21 3 7 7 0 0 0 21 12.79z" }
        }
    }
}

/// Undo curved-left arrow icon.
#[component]
pub fn IconUndo() -> Element {
    rsx! {
        svg {
            class: "studio-icon",
            width: "16",
            height: "16",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "1.8",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            polyline { points: "9 14 4 9 9 4" }
            path { d: "M20 20v-7a4 4 0 0 0-4-4H4" }
        }
    }
}

/// Redo curved-right arrow icon.
#[component]
pub fn IconRedo() -> Element {
    rsx! {
        svg {
            class: "studio-icon",
            width: "16",
            height: "16",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "1.8",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            polyline { points: "15 14 20 9 15 4" }
            path { d: "M4 20v-7a4 4 0 0 1 4-4h12" }
        }
    }
}

/// Plus icon for creating BIM primitives.
#[component]
pub fn IconPlus() -> Element {
    rsx! {
        svg {
            class: "studio-icon",
            width: "16",
            height: "16",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "1.9",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            line { x1: "12", y1: "5", x2: "12", y2: "19" }
            line { x1: "5", y1: "12", x2: "19", y2: "12" }
        }
    }
}

/// Trash icon for deleting selected elements.
#[component]
pub fn IconTrash() -> Element {
    rsx! {
        svg {
            class: "studio-icon",
            width: "16",
            height: "16",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "1.8",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            polyline { points: "3 6 5 6 21 6" }
            path { d: "M19 6l-1 14a2 2 0 0 1-2 2H8a2 2 0 0 1-2-2L5 6" }
            path { d: "M10 11v6" }
            path { d: "M14 11v6" }
            path { d: "M9 6V4a1 1 0 0 1 1-1h4a1 1 0 0 1 1 1v2" }
        }
    }
}

/// Play triangle icon for running Tier 2 physics verification.
#[component]
pub fn IconPlay() -> Element {
    rsx! {
        svg {
            class: "studio-icon",
            width: "16",
            height: "16",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "1.9",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            polygon { points: "6 4 20 12 6 20 6 4" }
        }
    }
}

/// Search magnifying glass icon for the unified command bar.
#[component]
pub fn IconSearch() -> Element {
    rsx! {
        svg {
            class: "studio-icon",
            width: "16",
            height: "16",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "1.8",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            circle { cx: "11", cy: "11", r: "8" }
            line { x1: "21", y1: "21", x2: "16.65", y2: "16.65" }
        }
    }
}

/// Compass icon for camera orientation HUD.
#[component]
pub fn IconCompass() -> Element {
    rsx! {
        svg {
            class: "studio-icon",
            width: "16",
            height: "16",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "1.8",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            circle { cx: "12", cy: "12", r: "10" }
            polygon { points: "16.24 7.76 14.12 14.12 7.76 16.24 9.88 9.88 16.24 7.76" }
        }
    }
}
