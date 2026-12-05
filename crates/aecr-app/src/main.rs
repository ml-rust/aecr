//! Desktop launcher binary for the `aecr` pure-Rust Dioxus Native workbench.

use dioxus_native::{LogicalSize, WindowAttributes, launch_cfg};

fn main() {
    let window_attrs = WindowAttributes::default()
        .with_title("AECR Studio — Parametric BIM Workbench")
        .with_surface_size(LogicalSize::new(1440.0, 900.0));
    launch_cfg(aecr_app::RootApp, Vec::new(), vec![Box::new(window_attrs)]);
}
