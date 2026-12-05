//! Pure-Rust Dioxus Native desktop AEC/BIM workbench for `aecr`.

pub mod ai_bridge;
pub mod cde;
pub mod command_bar;
pub mod components;
pub mod error;
pub mod io;
pub mod shortcuts;
pub mod state;
pub mod viewport_bridge;

pub use ai_bridge::{
    AiLogEntry, list_mcp_tools, run_ai_boq_summary, run_ai_tool_call, run_ai_tool_json,
};
pub use cde::{CdeSession, PromotionDecision};
pub use command_bar::{ParsedCommand, execute_command_line, parse_command_line};
pub use components::RootApp;
pub use error::AppError;
pub use io::{
    SheetExportFormat, export_boq_csv, export_ifc_file, export_sheet_file, import_ifc_file,
    open_project_store, save_project_store,
};
pub use shortcuts::{KeyChord, ShortcutAction, match_shortcut};
pub use state::{AppState, DockTab, WorkspaceRole};
pub use viewport_bridge::{
    AecrViewportWidget, SharedViewportBridge, ViewportBridgeState, ViewportSnapshot,
};
