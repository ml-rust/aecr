//! Headless AXP host runtime, single-authority [`BimSessionEngine`], deterministic BIM
//! workflows, CPU 2D/3D visual audit renderers, structured review auditors, real-time
//! [`ActivityBus`], and security-hardened loopback routers for AECR.

#![forbid(unsafe_code)]

pub mod activity;
pub mod engine;
pub mod error;
pub mod harness;
pub mod llm;
pub mod meta_tools;
pub mod plan_render;
pub mod provider;
pub mod review;
pub mod server;
pub mod workflows;

pub use activity::{
    ACTIVITY_RING_CAPACITY, ActivityBus, ActivityEvent, ActivityPhase, ActivitySnapshot, ActorKind,
    HUMAN_ACTIVE_TTL_MS, StudioAutomationState, UiElementRect, UiTreeSnapshot, WindowGeometry,
    now_unix_ms,
};
pub use engine::{
    AEC_STATE_URIS, ActiveViewSnapshot, BimSessionEngine, BimWorld, CameraCommand, CommandHistory,
    CommitOutcome, DryRunPreview, EngineEvent, HistoryEntry, STATE_URI_CIVIL_SUMMARY,
    STATE_URI_COORDINATION_SUMMARY, STATE_URI_DOCUMENT_HISTORY, STATE_URI_DRAWING_REVIEW,
    STATE_URI_PROJECT_SUMMARY, STATE_URI_SELECTION_ACTIVE, STATE_URI_TIMELINER_STATUS,
    STATE_URI_VERIFICATION_STATUS, STATE_URI_VIEWPORT_CAMERA, STATE_URI_WORKSPACE_FILES, make_node,
};
pub use error::AecrAxpError;
pub use harness::{
    AEC_ASSISTANT_SKILL, ANALYST_AND_COORDINATION_CAPABILITIES, AssistantHarness,
    COMPACTION_TARGET_PERCENT, COMPACTION_TRIGGER_PERCENT, COST_AND_SCHEDULE_CAPABILITIES,
    CompactionReport, ContextBudgetStatus, MODELER_CAPABILITIES, NarrativeMemory,
    PERSISTED_SESSION_VERSION, PersistedSession, PersistedTurn, PinnedFacts, SESSION_MAGIC,
    SHARED_TURN_TOOL_BUDGET, SessionMemory, TurnIntent, WORKER_MAX_ROUNDS, WorkerKind,
    build_blackboard_context, capability_to_openai_name, classify_turn_intent,
    compact_session_memory, delegate_worker_tool_schema, estimate_tokens,
    load_persisted_session_rkyv, openai_to_capability_name, project_capabilities_to_openai_tools,
    save_persisted_session_rkyv, select_direct_tools_for_prompt,
};
pub use llm::{
    AssistantStreamEvent, ChatTurn, ConnectionTestResult, HTTP_CHAT_TIMEOUT, HTTP_CONNECT_TIMEOUT,
    HTTP_PROBE_TIMEOUT, LlmChatResponse, LlmConfig, LlmProviderPreset, LlmUsage,
    MAX_LLM_RESPONSE_BYTES, RedactedSecret, axp_meta_tools_schema, read_bounded_body,
    send_chat_completion, test_connection, validate_base_url,
};
pub use meta_tools::{AecAxpHost, ArtifactSlice, capability_set_for_tools};
pub use plan_render::{
    PlanRenderOptions, StillRenderOptions, render_plan_png, render_plan_svg, render_still_png,
    render_still_svg, xml_escape,
};
pub use provider::{
    AEC_CAPABILITY_NAMES, READ_ONLY_AEC_CAPABILITY_NAMES, all_aec_capabilities, build_aec_provider,
    build_aec_provider_filtered, read_only_aec_capabilities,
};
pub use review::{
    AuditFinding, AuditSeverity, BimHygieneReport, ClashReviewReport, CodeComplianceReport,
    DrawingReviewReport, ModelAuditReport, RepairProposal, VerificationReviewReport,
    audit_bim_hygiene, audit_clashes, audit_code_compliance, audit_drawing_readiness,
    audit_verification, run_full_model_audit,
};
pub use server::{
    LoopbackServerHandle, LoopbackServerInfo, build_automation_router, build_loopback_router,
    check_loopback_host_and_origin, generate_loopback_token, is_loopback_host, serve_loopback_axp,
    serve_loopback_axp_filtered, serve_loopback_until_shutdown,
    serve_loopback_until_shutdown_filtered,
};
pub use workflows::{
    BatchMutateOutcome, BatchMutateRequest, BatchOperation, FamilyKind, MAX_WORKSPACE_FILES,
    NodeRef, PlaceFamilyOutcome, PlaceFamilyRequest, WorkspaceFileEntry, WorkspaceListing,
    analyze_sewerage, batch_mutate, export_boq_csv, list_workspace_files_in_root, lookup_material,
    place_family,
};
