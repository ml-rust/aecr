//! Pure-Rust Dioxus Native desktop AEC/BIM studio (`AECR Studio`) for `aecr`.

pub mod ai_bridge;
pub mod ai_client;
pub mod cde;
pub mod command_bar;
pub mod components;
pub mod error;
pub mod io;
pub mod live_mcp;
pub mod screenshots;
pub mod shortcuts;
pub mod state;
pub mod sync_http;
pub mod viewport_bridge;

pub use ai_bridge::{
    AiLogEntry, list_mcp_tools, run_ai_boq_summary, run_ai_tool_call, run_ai_tool_json,
};
pub use ai_client::{
    AiCompletionOutcome, AiEndpointConfig, apply_ai_outcome, build_chat_request,
    parse_chat_tool_calls, send_ai_prompt,
};
pub use cde::{CdeSession, PromotionDecision};
pub use command_bar::{ParsedCommand, execute_command_line, parse_command_line};
pub use components::{RootApp, StudioRoot, StudioRootProps};
pub use error::AppError;
pub use io::{
    PavilionDuctSummary, SheetExportFormat, autosave_project_draft, compile_plan_sheet_bytes,
    export_boq_csv, export_ifc_file, export_sheet_file, export_sld_svg_file, import_ifc_file,
    open_project_store, pavilion_duct_summary, recover_project_store, save_project_store,
};
pub use live_mcp::{handle_live_mcp_rpc, live_mcp_router, live_studio_mcp_tools};
pub use shortcuts::{KeyChord, ShortcutAction, match_shortcut};
pub use state::{AppState, DockTab, StudioView, ThemeMode, WorkspaceRole};
pub use sync_http::{
    sync_health, sync_remote_borrow, sync_remote_pull, sync_remote_push, sync_remote_push_as,
    sync_remote_release,
};
pub use viewport_bridge::{
    AecrViewportWidget, SharedViewportBridge, ViewportBridgeState, ViewportSnapshot,
    render_cpu_rgba8,
};
