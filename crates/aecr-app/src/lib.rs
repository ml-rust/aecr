//! Pure-Rust Dioxus Native desktop AEC/BIM workbench for `aecr`.

pub mod components;
pub mod error;
pub mod shortcuts;
pub mod state;
pub mod viewport_bridge;

pub use components::RootApp;
pub use error::AppError;
pub use shortcuts::{KeyChord, ShortcutAction, match_shortcut};
pub use state::{AppState, DockTab};
pub use viewport_bridge::{
    AecrViewportWidget, SharedViewportBridge, ViewportBridgeState, ViewportSnapshot,
};
