//! Blackboard pre-injection, System-1 turn intent gating, fast direct typed tool
//! execution, 3 least-privilege delegated specialist workers, calibrated deterministic
//! context compaction, `ActivityBus` synchronization, and zero-`unsafe` versioned `rkyv`
//! session persistence over [`AecAxpHost`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use axp_proto::{JobStatusProto, SessionId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;

use crate::activity::{ActivityBus, ActivityPhase, ActorKind};
use crate::engine::{
    STATE_URI_CIVIL_SUMMARY, STATE_URI_COORDINATION_SUMMARY, STATE_URI_DOCUMENT_HISTORY,
    STATE_URI_DRAWING_REVIEW, STATE_URI_PROJECT_SUMMARY, STATE_URI_SELECTION_ACTIVE,
    STATE_URI_TIMELINER_STATUS, STATE_URI_VERIFICATION_STATUS, STATE_URI_VIEWPORT_CAMERA,
};
use crate::error::AecrAxpError;
use crate::llm::{
    APPROVAL_GATED_COMMIT_CAPABILITY, AssistantStreamEvent, CAMERA_CONTROL_CAPABILITY,
    DEFAULT_RUN_TOOL_WAIT_MS, HTTP_CHAT_TIMEOUT, LlmChatResponse, LlmConfig, LlmUsage,
    MAX_STREAM_PREVIEW_CHARS, build_http_client, emit_stream_event, join_endpoint,
    normalize_assistant_tool_calls, parse_tool_arguments, preview_arguments,
    send_chat_completion_round, truncate_preview, validate_base_url, write_private_file_atomic,
};
use crate::meta_tools::AecAxpHost;
use crate::provider::AEC_CAPABILITY_NAMES;

/// Maximum LLM completion rounds permitted inside a delegated specialist worker.
pub const WORKER_MAX_ROUNDS: usize = 4;

/// Shared maximum number of tool invocations permitted across a single user turn.
pub const SHARED_TURN_TOOL_BUDGET: usize = 20;

/// Context utilization percentage at which automatic compaction triggers.
pub const COMPACTION_TRIGGER_PERCENT: usize = 80;

/// Target context utilization percentage after compaction completes.
pub const COMPACTION_TARGET_PERCENT: usize = 55;

/// Binary magic header prefixing persisted `rkyv` session archives.
pub const SESSION_MAGIC: &[u8; 8] = b"AECRSES1";

/// Schema version stored in [`PersistedSession::version`].
pub const PERSISTED_SESSION_VERSION: u32 = 1;

/// Fixed token overhead accounting for base system prompt and active tool schemas.
const FIXED_SCHEMA_OVERHEAD_TOKENS: usize = 360;

/// Built-in AECR BIM engineering skill prompt guiding tool selection and spatial conventions.
pub const AEC_ASSISTANT_SKILL: &str = "\
AECR BIM AI Assistant. Use typed tools (`aec_*`) or `delegate_worker` (`modeler`|`analyst_and_coordination`|`cost_and_schedule`).
1. Consult first on open-ended questions; do not mutate the BIM graph until specs are given or confirmed.
2. Spatial coordinates and dimensions (`origin_m`, `size_m`, `delta_m`) are in SI meters (`m`).
3. Doors and windows require a valid `host_id` referencing an existing wall or host solid.
4. Use `aec_batch_mutate` with `$alias` / `$last` for multi-element changes in one undo frame.
Reply concisely in the user's language without mentioning internal workers or tool names.";

/// System prompt for a fresh-context delegated specialist worker.
const WORKER_SYSTEM_PROMPT: &str = "\
You are a focused AECR BIM specialist worker.
Execute ONLY the assigned sub-task using your scoped typed tools, then return a concise summary \
with exact revision tags, node IDs, numeric engineering metrics, and output paths.";

/// Modeler specialist worker capability scope (geometry authoring, placement, undo/redo, camera).
pub const MODELER_CAPABILITIES: &[&str] = &[
    "aec.query_elements",
    "aec.get_element_details",
    "aec.place_family",
    "aec.batch_mutate",
    "aec.propose_add_wall",
    "aec.propose_resize_member",
    "aec.propose_add_beam",
    "aec.undo",
    "aec.redo",
    "aec.lookup_material",
    "aec.set_camera",
];

/// Analyst and coordination specialist worker capability scope (verification, clashes, civil, thermal, rendering).
pub const ANALYST_AND_COORDINATION_CAPABILITIES: &[&str] = &[
    "aec.query_elements",
    "aec.get_element_details",
    "aec.get_failing_verifications",
    "aec.list_clashes",
    "aec.audit_model",
    "aec.get_thermal_summary",
    "aec.analyze_sewerage",
    "aec.render_plan_view",
    "aec.render_still",
    "aec.list_workspace_files",
    "aec.set_camera",
];

/// Cost and schedule specialist worker capability scope (5D BOQ, CSV export, materials, 4D TimeLiner).
pub const COST_AND_SCHEDULE_CAPABILITIES: &[&str] = &[
    "aec.query_elements",
    "aec.get_element_details",
    "aec.get_cost_summary",
    "aec.export_boq_csv",
    "aec.get_timeliner_status",
    "aec.lookup_material",
    "aec.list_workspace_files",
];

/// Read-only inspection and analysis capabilities permitted under [`TurnIntent::AnalyzeReadOnly`].
const READ_ONLY_ANALYSIS_CAPABILITIES: &[&str] = &[
    "aec.query_elements",
    "aec.get_element_details",
    "aec.get_failing_verifications",
    "aec.get_cost_summary",
    "aec.list_clashes",
    "aec.get_timeliner_status",
    "aec.get_thermal_summary",
    "aec.lookup_material",
    "aec.analyze_sewerage",
    "aec.audit_model",
    "aec.render_plan_view",
    "aec.render_still",
    "aec.list_workspace_files",
];

/// Delegated specialist worker scope aligned to AECR BIM disciplines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerKind {
    /// Parametric BIM element placement, batching, wall/beam proposals, undo/redo, and framing.
    Modeler,
    /// Verification diagnostics, clash coordination, full model audit, thermal, sewerage, and rendering.
    AnalystAndCoordination,
    /// 5D Bill of Quantities takeoff, CSV export, material lookup, and 4D TimeLiner schedule status.
    CostAndSchedule,
}

impl WorkerKind {
    /// Returns the canonical snake_case identifier for this worker.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Modeler => "modeler",
            Self::AnalystAndCoordination => "analyst_and_coordination",
            Self::CostAndSchedule => "cost_and_schedule",
        }
    }

    /// Parses a worker identifier (`"modeler"`, `"analyst_and_coordination"`, or `"cost_and_schedule"`).
    #[must_use]
    pub fn from_str_name(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "modeler" => Some(Self::Modeler),
            "analyst_and_coordination" => Some(Self::AnalystAndCoordination),
            "cost_and_schedule" => Some(Self::CostAndSchedule),
            _ => None,
        }
    }

    /// Returns the explicit least-privilege capability allowlist granted to this worker.
    #[must_use]
    pub const fn capabilities(self) -> &'static [&'static str] {
        match self {
            Self::Modeler => MODELER_CAPABILITIES,
            Self::AnalystAndCoordination => ANALYST_AND_COORDINATION_CAPABILITIES,
            Self::CostAndSchedule => COST_AND_SCHEDULE_CAPABILITIES,
        }
    }

    /// Maps this worker scope to its corresponding [`ActorKind`] on [`ActivityBus`].
    #[must_use]
    pub const fn actor_kind(self) -> ActorKind {
        match self {
            Self::Modeler => ActorKind::WorkerModeler,
            Self::AnalystAndCoordination => ActorKind::WorkerAnalystAndCoordination,
            Self::CostAndSchedule => ActorKind::WorkerCostAndSchedule,
        }
    }
}

/// Converts a dotted AXP capability name (e.g. `aec.place_family`) to an OpenAI
/// function identifier (`aec_place_family`).
#[must_use]
pub fn capability_to_openai_name(cap_name: &str) -> String {
    cap_name.replace('.', "_")
}

/// Resolves an OpenAI function identifier (`aec_place_family`) back to its registered
/// AXP capability name (`aec.place_family`), excluding destructive commit capabilities.
#[must_use]
pub fn openai_to_capability_name(openai_name: &str) -> Option<&'static str> {
    for &cap in AEC_CAPABILITY_NAMES {
        if is_destructive_or_reset_name(cap) {
            continue;
        }
        if cap.len() == openai_name.len()
            && cap
                .bytes()
                .zip(openai_name.bytes())
                .all(|(a, b)| (a == b'.' && b == b'_') || a == b)
        {
            return Some(cap);
        }
    }
    None
}

fn is_destructive_or_reset_name(cap_name: &str) -> bool {
    cap_name == APPROVAL_GATED_COMMIT_CAPABILITY || cap_name.ends_with(".reset")
}

/// Projects `capabilities` into OpenAI function-calling tool schemas using live
/// session-scoped descriptions and JSON Schemas from `host`.
///
/// Unless `allow_destructive` is `true`, excludes destructive or approval-gated capabilities
/// (such as `aec.stage_spatial_diff_commit` and any capability flagged destructive/requires_approval).
pub fn project_capabilities_to_openai_tools(
    host: &AecAxpHost,
    session_id: &SessionId,
    capabilities: &[&str],
    allow_destructive: bool,
) -> Result<Vec<Value>, AecrAxpError> {
    let mut filtered: Vec<&str> = Vec::new();
    for &cap in capabilities {
        if !allow_destructive && is_destructive_or_reset_name(cap) {
            continue;
        }
        if !filtered.contains(&cap) {
            filtered.push(cap);
        }
    }
    if filtered.is_empty() {
        return Ok(Vec::new());
    }

    let index = host.find_tools(session_id, None, Some("aec"), Some(256))?;
    let desc_map: BTreeMap<String, String> = index
        .entries
        .into_iter()
        .map(|entry| (entry.name, entry.desc))
        .collect();

    let visible: Vec<String> = filtered
        .into_iter()
        .filter(|&name| desc_map.contains_key(name))
        .map(str::to_owned)
        .collect();
    if visible.is_empty() {
        return Ok(Vec::new());
    }

    let details = host.inspect_tools(session_id, &visible)?;
    let mut tools = Vec::with_capacity(visible.len());
    for cap_name in visible {
        let Some(detail) = details.capabilities.get(&cap_name) else {
            continue;
        };
        if !allow_destructive
            && detail
                .annotations
                .is_some_and(|ann| ann.destructive || ann.requires_approval)
        {
            continue;
        }
        let description = desc_map
            .get(&cap_name)
            .map(String::as_str)
            .filter(|d| !d.is_empty())
            .unwrap_or(detail.signature.as_str());
        tools.push(json!({
            "type": "function",
            "function": {
                "name": capability_to_openai_name(&cap_name),
                "description": description,
                "parameters": detail.schema,
            }
        }));
    }
    Ok(tools)
}

/// Returns the OpenAI function schema for `delegate_worker`.
#[must_use]
pub fn delegate_worker_tool_schema() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": "delegate_worker",
            "description": "Delegate a focused sub-task to a least-privilege fresh-context specialist worker ('modeler' for BIM geometry/placement/undo, 'analyst_and_coordination' for audits/clashes/thermal/sewerage/renders, 'cost_and_schedule' for 5D BOQ/CSV/materials/4D schedule).",
            "parameters": {
                "type": "object",
                "properties": {
                    "worker": {
                        "type": "string",
                        "enum": ["modeler", "analyst_and_coordination", "cost_and_schedule"],
                        "description": "Target specialist worker scope."
                    },
                    "task": {
                        "type": "string",
                        "description": "Self-contained BIM engineering sub-task for the worker."
                    }
                },
                "required": ["worker", "task"],
                "additionalProperties": false
            }
        }
    })
}

/// System-1 deterministic turn-intent classification gating which AXP tools the LLM may see.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnIntent {
    /// Open-ended design request or pure advice question: strip all tools so the model consults first.
    ConsultOnly,
    /// Read-only inspection, audit, clash, cost, schedule, or rendering query: expose read-only tools only.
    AnalyzeReadOnly,
    /// Explicit numeric specifications, modeling/edit command, or user confirmation: unlock write tools.
    ExecuteWrite,
}

fn extract_raw_user_request(prompt: &str) -> &str {
    prompt
        .rsplit_once("[User Request]")
        .map(|(_, tail)| tail.trim())
        .unwrap_or_else(|| prompt.trim())
}

fn is_aec_unit(unit: &str) -> bool {
    matches!(
        unit,
        "mm" | "cm"
            | "m"
            | "m2"
            | "m3"
            | "sqm"
            | "sqft"
            | "ft"
            | "feet"
            | "in"
            | "inch"
            | "inches"
            | "deg"
            | "degree"
            | "degrees"
            | "°"
            | "n"
            | "kn"
            | "kg"
            | "mpa"
            | "kpa"
            | "pa"
            | "w"
            | "kw"
            | "ls"
            | "day"
            | "days"
            | "%"
    )
}

fn has_numeric_spec(lower: &str) -> bool {
    let raw_tokens: Vec<&str> = lower
        .split(|c: char| !(c.is_alphanumeric() || matches!(c, '.' | '°' | '%' | '×' | '-')))
        .map(|s| s.trim_matches(|c: char| matches!(c, '.' | '-')))
        .filter(|s| !s.is_empty())
        .collect();

    for (idx, tok) in raw_tokens.iter().enumerate() {
        if !tok.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            continue;
        }
        let mut saw_dot = false;
        let mut split_at = 0;
        for (byte_idx, ch) in tok.char_indices() {
            if ch.is_ascii_digit() {
                split_at = byte_idx + ch.len_utf8();
            } else if ch == '.' && !saw_dot {
                saw_dot = true;
                split_at = byte_idx + ch.len_utf8();
            } else {
                break;
            }
        }
        let suffix = &tok[split_at..];
        if !suffix.is_empty() {
            if is_aec_unit(suffix) {
                return true;
            }
            if let Some(rest) = suffix
                .strip_prefix('x')
                .or_else(|| suffix.strip_prefix('×'))
                && rest.chars().next().is_some_and(|c| c.is_ascii_digit())
            {
                return true;
            }
        } else if let Some(next_tok) = raw_tokens.get(idx + 1)
            && (is_aec_unit(next_tok) || matches!(*next_tok, "x" | "×"))
        {
            return true;
        }
    }
    false
}

/// Deterministic System-1 intent gate classifying a user prompt before tool schemas are exposed.
#[must_use]
pub fn classify_turn_intent(prompt: &str) -> TurnIntent {
    let raw = extract_raw_user_request(prompt);
    let lower = raw.to_ascii_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    let has_any_word = |needles: &[&str]| needles.iter().any(|n| words.contains(n));
    let has_any_phrase = |phrases: &[&[&str]]| {
        phrases
            .iter()
            .any(|p| !p.is_empty() && words.windows(p.len()).any(|win| win == *p))
    };

    let has_explicit_write_verb = has_any_word(&[
        // English BIM write/modeling/camera commands
        "add",
        "place",
        "insert",
        "resize",
        "move",
        "shift",
        "translate",
        "delete",
        "remove",
        "undo",
        "redo",
        "mutate",
        "batch",
        "stage",
        "propose",
        "set",
        "change",
        "update",
        "modify",
        "widen",
        "raise",
        "lower",
        "orbit",
        "pan",
        "zoom",
        "focus",
        // Bahasa Malaysia BIM write/confirm commands
        "tambah",
        "letak",
        "buang",
        "ubah",
        "tukar",
        "alihkan",
        "besarkan",
        "kecilkan",
        "teruskan",
        "buatkan",
        "bina",
        "setuju",
    ]) || has_any_phrase(&[&["fit", "view"], &["set", "camera"]]);

    let is_question = lower.trim_end().ends_with('?');
    let trimmed_standalone = lower.trim().trim_end_matches(['!', '.']);
    let has_leading_confirm = !is_question
        && words
            .first()
            .is_some_and(|w| matches!(*w, "yes" | "yep" | "ok" | "okay" | "sure" | "ya"));
    let has_confirmation = has_any_phrase(&[
        &["go", "ahead"],
        &["sounds", "good"],
        &["looks", "good"],
        &["build", "it"],
        &["do", "it"],
        &["make", "it"],
    ]) || has_any_word(&["proceed", "confirm", "approve"])
        || has_leading_confirm
        || matches!(
            trimmed_standalone,
            "yes"
                | "yep"
                | "ok"
                | "okay"
                | "sure"
                | "go"
                | "build"
                | "proceed"
                | "ya"
                | "setuju"
                | "teruskan"
        );

    if has_numeric_spec(&lower) || has_explicit_write_verb || has_confirmation {
        return TurnIntent::ExecuteWrite;
    }

    let has_analysis_intent = has_any_word(&[
        // English read-only inspection, audit, coordination, cost, schedule, thermal, civil, render
        "audit",
        "check",
        "inspect",
        "review",
        "verify",
        "verification",
        "failing",
        "compliant",
        "compliance",
        "clash",
        "clashes",
        "collision",
        "interference",
        "clearance",
        "hygiene",
        "cost",
        "boq",
        "quantity",
        "quantities",
        "takeoff",
        "schedule",
        "timeliner",
        "thermal",
        "ottv",
        "wwr",
        "sewer",
        "sewerage",
        "hydraulics",
        "render",
        "still",
        "preview",
        "history",
        "elements",
        "details",
        "strong",
        "strength",
        "stress",
        "status",
        "summary",
        "lookup",
        "properties",
        "embodied",
        "carbon",
        // Bahasa Malaysia analysis & inspection
        "semak",
        "kuat",
        "tebal",
        "ketebalan",
        "selamat",
        "periksa",
        "kira",
        "kos",
        "jadual",
        "pelanggaran",
        "haba",
        "saliran",
    ]) || has_any_phrase(&[
        &["list", "files"],
        &["wall", "thickness"],
        &["safety", "factor"],
        &["code", "compliance"],
        &["plan", "view"],
        &["bill", "of", "quantities"],
    ]);

    if has_analysis_intent {
        return TurnIntent::AnalyzeReadOnly;
    }

    TurnIntent::ConsultOnly
}

/// Intent-selects 5–7 direct typed AECR capabilities for `prompt` (never destructive commit).
#[must_use]
pub fn select_direct_tools_for_prompt(prompt: &str) -> Vec<&'static str> {
    let lower = prompt.to_ascii_lowercase();
    let has_any = |needles: &[&str]| needles.iter().any(|n| lower.contains(n));

    let cost_schedule_match = has_any(&[
        "cost",
        "boq",
        "price",
        "budget",
        "takeoff",
        "csv",
        "schedule",
        "timeliner",
        "day",
        "duration",
        "wbs",
    ]);
    let analysis_match = has_any(&[
        "clash",
        "audit",
        "verify",
        "verification",
        "code",
        "compliance",
        "hygiene",
        "thermal",
        "ottv",
        "wwr",
        "sewer",
        "sewerage",
        "pipe",
        "drain",
        "hydraulic",
    ]);
    let render_match = has_any(&[
        "render",
        "plan",
        "still",
        "png",
        "svg",
        "view",
        "camera",
        "isometric",
        "orbit",
        "screenshot",
    ]);

    let mut selected: Vec<&'static str> = Vec::with_capacity(7);
    let mut push_unique = |cap: &'static str| {
        if !is_destructive_or_reset_name(cap) && !selected.contains(&cap) && selected.len() < 7 {
            selected.push(cap);
        }
    };

    if cost_schedule_match {
        for cap in [
            "aec.get_cost_summary",
            "aec.export_boq_csv",
            "aec.get_timeliner_status",
            "aec.lookup_material",
            "aec.query_elements",
            "aec.get_element_details",
            "aec.list_workspace_files",
        ] {
            push_unique(cap);
        }
    } else if analysis_match {
        for cap in [
            "aec.audit_model",
            "aec.list_clashes",
            "aec.get_failing_verifications",
            "aec.get_thermal_summary",
            "aec.analyze_sewerage",
            "aec.query_elements",
            "aec.set_camera",
        ] {
            push_unique(cap);
        }
    } else if render_match {
        for cap in [
            "aec.render_plan_view",
            "aec.render_still",
            "aec.set_camera",
            "aec.query_elements",
            "aec.get_element_details",
            "aec.audit_model",
        ] {
            push_unique(cap);
        }
    } else {
        for cap in [
            "aec.place_family",
            "aec.batch_mutate",
            "aec.propose_add_wall",
            "aec.propose_resize_member",
            "aec.query_elements",
            "aec.undo",
            "aec.set_camera",
        ] {
            push_unique(cap);
        }
    }

    selected
}

/// Deterministic session facts updated directly from engine state and tool outputs.
#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
#[rkyv(derive(Debug))]
pub struct PinnedFacts {
    /// Latest authoritative document revision tag (for example `"rev-2-d0"`).
    pub revision_tag: String,
    /// Active storey level name, if present.
    pub active_level: Option<String>,
    /// Primary active selection label or node identifier, if present.
    pub active_selection: Option<String>,
    /// Last inspected material grade or preset identifier, if any.
    pub material: Option<String>,
    /// Workspace paths exported or generated during this session.
    pub exported_paths: Vec<String>,
    /// Content-addressed AXP artifact identifiers produced during this session.
    pub artifact_ids: Vec<String>,
}

impl PinnedFacts {
    /// Refreshes deterministic facts from the live blackboard snapshots on `host`.
    pub fn refresh_from_blackboard(&mut self, host: &AecAxpHost, session_id: &SessionId) {
        let uris = vec![
            STATE_URI_PROJECT_SUMMARY.to_owned(),
            STATE_URI_SELECTION_ACTIVE.to_owned(),
            STATE_URI_VIEWPORT_CAMERA.to_owned(),
        ];
        let Ok(batch) = host.read_state(session_id, &uris) else {
            return;
        };
        if let Some(summary) = batch.entries.get(STATE_URI_PROJECT_SUMMARY)
            && let Some(rev) = summary.value.get("revision_tag").and_then(Value::as_str)
        {
            self.revision_tag = rev.to_owned();
        }
        if let Some(selection) = batch.entries.get(STATE_URI_SELECTION_ACTIVE) {
            if let Some(level) = selection
                .value
                .get("placement_level")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                self.active_level = Some(level.to_owned());
            }
            if let Some(node_id) = selection
                .value
                .get("primary_node_id")
                .and_then(Value::as_u64)
            {
                let label = selection
                    .value
                    .get("primary_name")
                    .and_then(Value::as_str)
                    .map(|name| format!("node:{node_id} ({name})"))
                    .unwrap_or_else(|| format!("node:{node_id}"));
                self.active_selection = Some(label);
            }
        }
        if let Some(camera) = batch.entries.get(STATE_URI_VIEWPORT_CAMERA)
            && let Some(level) = camera
                .value
                .pointer("/active_view/active_level")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
        {
            self.active_level = Some(level.to_owned());
        }
    }

    /// Updates pinned facts deterministically from a completed tool result payload.
    pub fn record_tool_output(
        &mut self,
        cap_name: &str,
        result: Option<&Value>,
        revision: Option<&str>,
        artifact_ids: &[String],
    ) {
        if let Some(rev) = revision {
            self.revision_tag = rev.to_owned();
        }
        for aid in artifact_ids {
            if !aid.is_empty() && !self.artifact_ids.contains(aid) {
                self.artifact_ids.push(aid.clone());
            }
        }
        let Some(val) = result else {
            return;
        };
        if let Some(rev) = val
            .get("revision_tag")
            .or_else(|| val.get("revision"))
            .and_then(Value::as_str)
        {
            self.revision_tag = rev.to_owned();
        }
        if cap_name == "aec.lookup_material"
            && let Some(mat) = val
                .get("id")
                .or_else(|| val.get("grade"))
                .or_else(|| val.get("name"))
                .and_then(Value::as_str)
        {
            self.material = Some(mat.to_owned());
        }
        if let Some(path) = val.get("path").and_then(Value::as_str)
            && !path.trim().is_empty()
            && !self.exported_paths.iter().any(|p| p == path)
        {
            self.exported_paths.push(path.to_owned());
        }
        if let Some(aid) = val.get("artifact_id").and_then(Value::as_str)
            && !aid.trim().is_empty()
            && !self.artifact_ids.iter().any(|existing| existing == aid)
        {
            self.artifact_ids.push(aid.to_owned());
        }
    }
}

/// Compact narrative summary of session intent, constraints, and decisions.
#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
#[rkyv(derive(Debug))]
pub struct NarrativeMemory {
    /// High-level engineering objective of the session.
    pub goal: String,
    /// Persistent design constraints (dimensions, building codes, materials, tolerances).
    pub constraints: Vec<String>,
    /// Completed engineering decisions and outcomes.
    pub decisions: Vec<String>,
}

/// Combined deterministic pinned facts and compact narrative memory.
#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
#[rkyv(derive(Debug))]
pub struct SessionMemory {
    /// Deterministic facts synchronized from engine state and tool outputs.
    pub pinned: PinnedFacts,
    /// Narrative goal, constraints, and decisions folded from compacted turns.
    pub narrative: NarrativeMemory,
}

impl SessionMemory {
    /// Renders a compact plain-text representation suitable for system-context injection.
    #[must_use]
    pub fn render_compact(&self) -> String {
        let mut lines = Vec::new();
        lines.push(format!(
            "PinnedFacts: rev={}, level={}, selection={}, material={}",
            if self.pinned.revision_tag.is_empty() {
                "rev-0-d0"
            } else {
                &self.pinned.revision_tag
            },
            self.pinned.active_level.as_deref().unwrap_or("Level 01"),
            self.pinned.active_selection.as_deref().unwrap_or("none"),
            self.pinned.material.as_deref().unwrap_or("default"),
        ));
        if !self.pinned.exported_paths.is_empty() {
            lines.push(format!("Paths: {}", self.pinned.exported_paths.join(", ")));
        }
        if !self.pinned.artifact_ids.is_empty() {
            lines.push(format!(
                "Artifacts: {}",
                self.pinned.artifact_ids.join(", ")
            ));
        }
        if !self.narrative.goal.trim().is_empty() {
            lines.push(format!("Goal: {}", self.narrative.goal.trim()));
        }
        if !self.narrative.constraints.is_empty() {
            lines.push(format!(
                "Constraints: {}",
                self.narrative.constraints.join(" | ")
            ));
        }
        if !self.narrative.decisions.is_empty() {
            lines.push(format!(
                "Decisions: {}",
                self.narrative.decisions.join(" | ")
            ));
        }
        lines.join("\n")
    }
}

/// Single persisted chat turn stored inside [`PersistedSession`].
///
/// Tool JSON payloads are stored as UTF-8 `String` values rather than `serde_json::Value`
/// so the full structure derives zero-`unsafe` `rkyv` serialization and `bytecheck`.
#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
#[rkyv(derive(Debug))]
pub struct PersistedTurn {
    /// OpenAI chat message role (`"user"`, `"assistant"`, or `"tool"`).
    pub role: String,
    /// Message text content.
    pub content: String,
    /// Optional UTF-8 JSON string recording assistant tool calls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls_json: Option<String>,
    /// Optional UTF-8 JSON string recording tool call outputs or correlation metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_results_json: Option<String>,
}

impl PersistedTurn {
    /// Constructs a plain text turn with no attached tool JSON payloads.
    #[must_use]
    pub fn text(role: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: role.into(),
            content: content.into(),
            tool_calls_json: None,
            tool_results_json: None,
        }
    }
}

/// Versioned `rkyv` session archive storing pinned facts, narrative memory,
/// retained turns, and token accounting.
#[derive(
    Debug,
    Clone,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
#[rkyv(derive(Debug))]
pub struct PersistedSession {
    /// Archive format version ([`PERSISTED_SESSION_VERSION`]).
    pub version: u32,
    /// Deterministic pinned facts.
    pub pinned: PinnedFacts,
    /// Compact narrative memory.
    pub narrative: NarrativeMemory,
    /// Retained conversation turns.
    pub turns: Vec<PersistedTurn>,
    /// Last provider-reported prompt token count (`0` when unavailable).
    pub last_prompt_tokens: u32,
    /// Number of completed context compactions in this session.
    pub compacted_count: u32,
}

/// Current context window utilization metrics for an [`AssistantHarness`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextBudgetStatus {
    /// Estimated or provider-anchored tokens currently occupying the context window.
    pub used_tokens: usize,
    /// Configured context limit in tokens.
    pub limit_tokens: usize,
    /// Integer utilization percentage (`used_tokens * 100 / limit_tokens`).
    pub percent: usize,
    /// Number of context compactions performed in this session.
    pub compacted_count: u32,
}

/// Report returned by [`compact_session_memory`] and [`AssistantHarness::compact_now`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionReport {
    /// Estimated context tokens before compaction.
    pub before_tokens: usize,
    /// Estimated context tokens after compaction.
    pub after_tokens: usize,
    /// Number of older turns folded into narrative memory.
    pub turns_folded: usize,
    /// `true` when compaction was skipped (for example, zero uncompacted turns).
    pub skipped: bool,
}

/// Estimates token count for `text` using the calibrated character-class formula:
/// `ceil(ascii_alpha / 3.5 + punct_or_digits / 1.8 + non_ascii_bytes / 1.5)`.
#[must_use]
pub fn estimate_tokens(text: &str) -> usize {
    let mut ascii_alpha = 0_usize;
    let mut punct_or_digits = 0_usize;
    let mut non_ascii_bytes = 0_usize;
    for ch in text.chars() {
        if ch.is_ascii_digit() || ch.is_ascii_punctuation() {
            punct_or_digits += 1;
        } else if ch.is_ascii() {
            ascii_alpha += 1;
        } else {
            non_ascii_bytes += ch.len_utf8();
        }
    }
    let raw = (ascii_alpha as f64) / 3.5
        + (punct_or_digits as f64) / 1.8
        + (non_ascii_bytes as f64) / 1.5;
    raw.ceil() as usize
}

fn estimate_turn_tokens(turn: &PersistedTurn) -> usize {
    4_usize
        .saturating_add(estimate_tokens(&turn.content))
        .saturating_add(turn.tool_calls_json.as_deref().map_or(0, estimate_tokens))
        .saturating_add(turn.tool_results_json.as_deref().map_or(0, estimate_tokens))
}

fn estimate_session_tokens(memory: &SessionMemory, turns: &[PersistedTurn]) -> usize {
    let mut total = FIXED_SCHEMA_OVERHEAD_TOKENS
        .saturating_add(estimate_tokens(AEC_ASSISTANT_SKILL))
        .saturating_add(estimate_tokens(&memory.render_compact()));
    for turn in turns {
        total = total.saturating_add(estimate_turn_tokens(turn));
    }
    total
}

fn fold_turns_deterministically(
    existing: &NarrativeMemory,
    folded: &[PersistedTurn],
) -> NarrativeMemory {
    let mut goal = existing.goal.clone();
    let mut constraints: BTreeSet<String> = existing.constraints.iter().cloned().collect();
    let mut decisions: Vec<String> = existing.decisions.clone();

    for turn in folded {
        let preview = truncate_preview(turn.content.trim(), 96);
        if preview.is_empty() {
            continue;
        }
        if turn.role == "user" {
            if goal.is_empty() {
                goal = preview;
            } else if constraints.len() < 4 {
                constraints.insert(preview);
            }
        } else if turn.role == "assistant" && decisions.len() < 4 {
            decisions.push(preview);
        }
    }

    NarrativeMemory {
        goal,
        constraints: constraints.into_iter().collect(),
        decisions,
    }
}

/// Deterministically compacts `turns` into `memory.narrative` down to `<= COMPACTION_TARGET_PERCENT`
/// (55%) of `limit_tokens`, while preserving [`PinnedFacts`] and existing constraints verbatim.
pub fn compact_session_memory(
    memory: &mut SessionMemory,
    turns: &mut Vec<PersistedTurn>,
    limit_tokens: usize,
    last_prompt_tokens: &mut Option<usize>,
    compacted_count: &mut u32,
) -> CompactionReport {
    let effective_limit = limit_tokens.max(1);
    let local_before = estimate_session_tokens(memory, turns);
    let before_tokens = match *last_prompt_tokens {
        Some(reported) => local_before.max(reported),
        None => local_before,
    };
    let target_tokens = effective_limit.saturating_mul(COMPACTION_TARGET_PERCENT) / 100;

    if turns.is_empty() {
        return CompactionReport {
            before_tokens,
            after_tokens: before_tokens,
            turns_folded: 0,
            skipped: true,
        };
    }

    // Phase 1: prune verbose tool JSON payloads and long prose in older turns first.
    let mut pruned_any = false;
    let keep_unpruned_tail = 2_usize;
    let prune_limit = turns.len().saturating_sub(keep_unpruned_tail);
    for turn in turns.iter_mut().take(prune_limit) {
        if turn.tool_calls_json.is_some() {
            turn.tool_calls_json = None;
            pruned_any = true;
        }
        if turn.tool_results_json.is_some() {
            turn.tool_results_json = None;
            pruned_any = true;
        }
        if turn.content.len() > 600 {
            let compact = truncate_preview(&turn.content, 240);
            turn.content = format!("{compact} [pruned]");
            pruned_any = true;
        }
    }

    let after_prune = estimate_session_tokens(memory, turns);
    if pruned_any && after_prune <= target_tokens {
        *last_prompt_tokens = None;
        *compacted_count = compacted_count.saturating_add(1);
        return CompactionReport {
            before_tokens,
            after_tokens: after_prune,
            turns_folded: 0,
            skipped: false,
        };
    }

    // Phase 2: fold older turns into NarrativeMemory, keeping latest 4 turns (shrinking to 2 if needed).
    let mut keep_count = if turns.len() > 4 {
        4
    } else if turns.len() > 2 {
        2
    } else {
        0
    };

    if keep_count == 4 {
        let tail_tokens: usize = turns[turns.len() - 4..]
            .iter()
            .map(estimate_turn_tokens)
            .sum();
        let projected = FIXED_SCHEMA_OVERHEAD_TOKENS
            .saturating_add(estimate_tokens(AEC_ASSISTANT_SKILL))
            .saturating_add(estimate_tokens(&memory.render_compact()))
            .saturating_add(tail_tokens);
        if projected > target_tokens {
            keep_count = 2;
        }
    }

    let fold_len = turns.len().saturating_sub(keep_count);
    if fold_len == 0 && !pruned_any {
        return CompactionReport {
            before_tokens,
            after_tokens: before_tokens,
            turns_folded: 0,
            skipped: true,
        };
    }

    let turns_folded = fold_len;
    if fold_len > 0 {
        memory.narrative = fold_turns_deterministically(&memory.narrative, &turns[..fold_len]);
        turns.drain(..fold_len);
    }

    if estimate_session_tokens(memory, turns) > target_tokens && turns.len() > 2 {
        let extra = turns.len() - 2;
        turns.drain(..extra);
    }
    if estimate_session_tokens(memory, turns) > target_tokens {
        for turn in turns.iter_mut() {
            turn.tool_calls_json = None;
            turn.tool_results_json = None;
            if turn.content.len() > 200 {
                turn.content = format!("{} [compacted]", truncate_preview(&turn.content, 120));
            }
        }
    }
    while estimate_session_tokens(memory, turns) > target_tokens
        && memory.narrative.decisions.len() > 1
    {
        memory.narrative.decisions.pop();
    }
    if estimate_session_tokens(memory, turns) > target_tokens && !turns.is_empty() {
        turns.clear();
    }

    *last_prompt_tokens = None;
    *compacted_count = compacted_count.saturating_add(1);
    let after_tokens = estimate_session_tokens(memory, turns);

    CompactionReport {
        before_tokens,
        after_tokens,
        turns_folded,
        skipped: false,
    }
}

/// Persists `session` to `path` with the `AECRSES1` magic header, zero-`unsafe` `rkyv` binary
/// encoding, `0600` Unix permissions, `sync_all`, and atomic `rename`.
pub fn save_persisted_session_rkyv(
    session: &PersistedSession,
    path: &Path,
) -> Result<(), AecrAxpError> {
    let encoded = rkyv::to_bytes::<rkyv::rancor::Error>(session)
        .map_err(|err| AecrAxpError::Filesystem(format!("failed to encode rkyv session: {err}")))?;

    let mut payload = Vec::with_capacity(SESSION_MAGIC.len().saturating_add(encoded.len()));
    payload.extend_from_slice(SESSION_MAGIC);
    payload.extend_from_slice(encoded.as_slice());

    write_private_file_atomic(path, &payload)
}

fn quarantine_session_file(path: &Path) -> Result<PathBuf, AecrAxpError> {
    let mut os = path.as_os_str().to_os_string();
    os.push(".quarantine");
    let quarantine_path = PathBuf::from(os);
    #[cfg(not(unix))]
    let _ = std::fs::remove_file(&quarantine_path);
    std::fs::rename(path, &quarantine_path).map_err(|err| {
        AecrAxpError::Filesystem(format!(
            "failed to quarantine incompatible session `{}` to `{}`: {err}",
            path.display(),
            quarantine_path.display()
        ))
    })?;
    Ok(quarantine_path)
}

/// Reads and `bytecheck`-validates a [`PersistedSession`] archive from `path` with zero `unsafe`.
///
/// Incompatible schema versions are quarantined by renaming `path` to `<path>.quarantine`
/// and returning [`AecrAxpError::StructuredValidation`] (`INCOMPATIBLE_SESSION_VERSION`).
pub fn load_persisted_session_rkyv(path: &Path) -> Result<PersistedSession, AecrAxpError> {
    let raw = std::fs::read(path).map_err(|err| {
        AecrAxpError::Filesystem(format!("failed to read `{}`: {err}", path.display()))
    })?;

    if raw.len() < SESSION_MAGIC.len() {
        return Err(AecrAxpError::InvalidInput(format!(
            "corrupt or truncated session header in `{}`",
            path.display()
        )));
    }

    let header = &raw[..SESSION_MAGIC.len()];
    if header != SESSION_MAGIC {
        if header.starts_with(b"AECRSES") {
            let quarantine_path = quarantine_session_file(path)?;
            return Err(AecrAxpError::StructuredValidation {
                code: "INCOMPATIBLE_SESSION_VERSION".to_owned(),
                guid: None,
                field: Some("magic".to_owned()),
                hint: format!(
                    "quarantined incompatible session header to `{}`",
                    quarantine_path.display()
                ),
            });
        }
        return Err(AecrAxpError::InvalidInput(format!(
            "corrupt or unrecognized session magic header in `{}`",
            path.display()
        )));
    }

    let payload = &raw[SESSION_MAGIC.len()..];
    let mut aligned: rkyv::util::AlignedVec<16> =
        rkyv::util::AlignedVec::with_capacity(payload.len());
    aligned.extend_from_slice(payload);

    let session = rkyv::from_bytes::<PersistedSession, rkyv::rancor::Error>(aligned.as_slice())
        .map_err(|err| {
            AecrAxpError::InvalidInput(format!(
                "rkyv bytecheck validation failed for `{}`: {err}",
                path.display()
            ))
        })?;

    if session.version != PERSISTED_SESSION_VERSION {
        let quarantine_path = quarantine_session_file(path)?;
        return Err(AecrAxpError::StructuredValidation {
            code: "INCOMPATIBLE_SESSION_VERSION".to_owned(),
            guid: None,
            field: Some("version".to_owned()),
            hint: format!(
                "quarantined incompatible session v{} (expected v{}) to `{}`",
                session.version,
                PERSISTED_SESSION_VERSION,
                quarantine_path.display()
            ),
        });
    }

    Ok(session)
}

/// Stateful AI Assistant harness combining blackboard context pre-injection, System-1 intent
/// gating, fast direct typed tools, 3 least-privilege delegated specialist workers,
/// calibrated compaction (`80% -> 55%`), [`ActivityBus`] presence reporting, and `rkyv` persistence.
#[derive(Debug, Clone, Default)]
pub struct AssistantHarness {
    /// Combined deterministic pinned facts and compact narrative memory.
    pub memory: SessionMemory,
    /// Retained conversation turns.
    pub turns: Vec<PersistedTurn>,
    /// Last provider-reported prompt token count (cleared upon compaction).
    last_prompt_tokens: Option<usize>,
    /// Number of completed context compactions.
    compacted_count: u32,
}

impl AssistantHarness {
    /// Creates an empty [`AssistantHarness`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Exports the current harness state into a versioned [`PersistedSession`].
    #[must_use]
    pub fn to_persisted_session(&self) -> PersistedSession {
        PersistedSession {
            version: PERSISTED_SESSION_VERSION,
            pinned: self.memory.pinned.clone(),
            narrative: self.memory.narrative.clone(),
            turns: self.turns.clone(),
            last_prompt_tokens: u32::try_from(self.last_prompt_tokens.unwrap_or(0))
                .unwrap_or(u32::MAX),
            compacted_count: self.compacted_count,
        }
    }

    /// Reconstructs an [`AssistantHarness`] from a [`PersistedSession`].
    #[must_use]
    pub fn from_persisted_session(session: PersistedSession) -> Self {
        Self {
            memory: SessionMemory {
                pinned: session.pinned,
                narrative: session.narrative,
            },
            turns: session.turns,
            last_prompt_tokens: if session.last_prompt_tokens == 0 {
                None
            } else {
                Some(session.last_prompt_tokens as usize)
            },
            compacted_count: session.compacted_count,
        }
    }

    /// Saves this session atomically to `path` in `rkyv` binary format with `0600` Unix permissions.
    pub fn save_session_rkyv(&self, path: &Path) -> Result<(), AecrAxpError> {
        let persisted = self.to_persisted_session();
        save_persisted_session_rkyv(&persisted, path)
    }

    /// Loads and validates an [`AssistantHarness`] from an `rkyv` archive at `path`.
    pub fn load_session_rkyv(path: &Path) -> Result<Self, AecrAxpError> {
        let persisted = load_persisted_session_rkyv(path)?;
        Ok(Self::from_persisted_session(persisted))
    }

    /// Appends a plain text turn to the retained conversation history.
    pub fn push_turn(&mut self, role: impl Into<String>, content: impl Into<String>) {
        self.turns.push(PersistedTurn::text(role, content));
    }

    /// Appends a full [`PersistedTurn`] (including optional tool JSON payloads) to history.
    pub fn push_turn_full(&mut self, turn: PersistedTurn) {
        self.turns.push(turn);
    }

    /// Records the latest provider-reported token usage to anchor future budget estimates.
    pub fn record_usage(&mut self, usage: LlmUsage) {
        if usage.prompt_tokens > 0 {
            self.last_prompt_tokens = Some(usage.prompt_tokens);
        }
    }

    /// Returns current context window utilization anchored to provider `usage.prompt_tokens`
    /// when available.
    #[must_use]
    pub fn context_usage(&self, config: &LlmConfig) -> ContextBudgetStatus {
        let limit_tokens = config.context_limit_tokens.max(1);
        let local = estimate_session_tokens(&self.memory, &self.turns);
        let used_tokens = match self.last_prompt_tokens {
            Some(reported) => local.max(reported),
            None => local,
        };
        let percent = used_tokens.saturating_mul(100) / limit_tokens;
        ContextBudgetStatus {
            used_tokens,
            limit_tokens,
            percent,
            compacted_count: self.compacted_count,
        }
    }

    /// Runs deterministic compaction on this harness against `limit_tokens`.
    pub fn compact_deterministic(&mut self, limit_tokens: usize) -> CompactionReport {
        compact_session_memory(
            &mut self.memory,
            &mut self.turns,
            limit_tokens,
            &mut self.last_prompt_tokens,
            &mut self.compacted_count,
        )
    }

    /// Compacts older conversation turns deterministically down to `<= 55%` of
    /// `config.context_limit_tokens` while preserving [`PinnedFacts`] verbatim.
    pub async fn compact_now(
        &mut self,
        config: &LlmConfig,
    ) -> Result<CompactionReport, AecrAxpError> {
        Ok(self.compact_deterministic(config.context_limit_tokens))
    }

    /// Executes one user turn using the blackboard, System-1 intent gate, fast direct typed
    /// tools, optional least-privilege [`WorkerKind`] delegation, auto-compaction (`80% -> 55%`),
    /// shared 20-call tool budget, [`ActivityBus`] events, and cooperative cancellation.
    #[allow(clippy::too_many_arguments)]
    pub async fn chat_turn(
        &mut self,
        host: &AecAxpHost,
        session_id: &SessionId,
        config: &LlmConfig,
        user_prompt: &str,
        activity: Option<&ActivityBus>,
        cancel: &AtomicBool,
        tx: Option<&UnboundedSender<AssistantStreamEvent>>,
    ) -> Result<LlmChatResponse, AecrAxpError> {
        let turn_started = Instant::now();
        if cancel.load(Ordering::Acquire) {
            emit_stream_event(tx, AssistantStreamEvent::Cancelled);
            publish_activity(activity, ActorKind::Assistant, ActivityPhase::Idle, None);
            return Err(AecrAxpError::Cancelled);
        }

        emit_stream_event(
            tx,
            AssistantStreamEvent::StatusUpdate {
                label: "Thinking...".to_owned(),
            },
        );
        publish_activity(
            activity,
            ActorKind::Assistant,
            ActivityPhase::Thinking {
                step: "Thinking...".to_owned(),
                elapsed_s: 0,
            },
            None,
        );

        let base_url = match validate_base_url(&config.base_url) {
            Ok(url) => url,
            Err(err) => {
                report_turn_error(activity, tx, &err);
                return Err(err);
            }
        };
        let client = match build_http_client(HTTP_CHAT_TIMEOUT) {
            Ok(c) => c,
            Err(err) => {
                report_turn_error(activity, tx, &err);
                return Err(err);
            }
        };

        // Sync pinned facts from live blackboard and check auto-compaction trigger (>= 80%).
        self.memory.pinned.refresh_from_blackboard(host, session_id);
        let budget = self.context_usage(config);
        if budget.used_tokens.saturating_mul(100)
            >= budget
                .limit_tokens
                .saturating_mul(COMPACTION_TRIGGER_PERCENT)
        {
            let report = self.compact_deterministic(config.context_limit_tokens);
            if !report.skipped {
                emit_stream_event(
                    tx,
                    AssistantStreamEvent::ContextCompacted {
                        before_tokens: report.before_tokens,
                        after_tokens: report.after_tokens,
                        turns_folded: report.turns_folded,
                    },
                );
            }
        }

        let blackboard_snippet = build_blackboard_context(host, session_id);
        let turn_intent = classify_turn_intent(user_prompt);
        let (tools, allowed_direct_caps, allow_delegate, gate_directive) = match turn_intent {
            TurnIntent::ConsultOnly => (
                Vec::new(),
                Vec::new(),
                false,
                "\n\n[System 1 Gate: CONSULT_ONLY — No write tools are enabled. Answer the engineering question or ask 2-3 brief clarifying questions with sensible defaults before modifying the BIM model.]",
            ),
            TurnIntent::AnalyzeReadOnly => {
                let tools = project_capabilities_to_openai_tools(
                    host,
                    session_id,
                    READ_ONLY_ANALYSIS_CAPABILITIES,
                    false,
                )?;
                (
                    tools,
                    READ_ONLY_ANALYSIS_CAPABILITIES.to_vec(),
                    false,
                    "\n\n[System 1 Gate: ANALYZE_READ_ONLY — Read-only analysis, audit, cost, schedule, and render tools are enabled. Do NOT mutate the BIM model; discuss findings and ask before changing elements.]",
                )
            }
            TurnIntent::ExecuteWrite => {
                let mut direct_caps = select_direct_tools_for_prompt(user_prompt);
                if !config.allow_camera_control {
                    direct_caps.retain(|c| *c != CAMERA_CONTROL_CAPABILITY);
                }
                let mut t =
                    project_capabilities_to_openai_tools(host, session_id, &direct_caps, false)?;
                t.push(delegate_worker_tool_schema());

                let allowed: Vec<&'static str> = AEC_CAPABILITY_NAMES
                    .iter()
                    .copied()
                    .filter(|cap| !is_destructive_or_reset_name(cap))
                    .filter(|cap| config.allow_camera_control || *cap != CAMERA_CONTROL_CAPABILITY)
                    .collect();
                (t, allowed, true, "")
            }
        };

        let system_content = format!(
            "{AEC_ASSISTANT_SKILL}{gate_directive}\n\n[SessionMemory]\n{}\n\n[Blackboard]\n{blackboard_snippet}",
            self.memory.render_compact()
        );

        let mut messages = Vec::with_capacity(self.turns.len() + 2);
        messages.push(json!({
            "role": "system",
            "content": system_content,
        }));
        append_persisted_turns_to_messages(&self.turns, &mut messages);
        messages.push(json!({
            "role": "user",
            "content": user_prompt,
        }));

        let endpoint = join_endpoint(&base_url, "chat/completions");
        let auth_key = config.bearer_token();
        let mut tool_calls_made = Vec::new();
        let mut tool_budget_remaining = SHARED_TURN_TOOL_BUDGET;
        let mut last_usage: Option<LlmUsage> = None;

        for round in 0..=config.max_tool_rounds {
            if cancel.load(Ordering::Acquire) {
                emit_stream_event(tx, AssistantStreamEvent::Cancelled);
                publish_activity(activity, ActorKind::Assistant, ActivityPhase::Idle, None);
                return Err(AecrAxpError::Cancelled);
            }
            if round > 0 {
                emit_stream_event(
                    tx,
                    AssistantStreamEvent::StatusUpdate {
                        label: "Reviewing results...".to_owned(),
                    },
                );
                publish_activity(
                    activity,
                    ActorKind::Assistant,
                    ActivityPhase::Thinking {
                        step: "Reviewing results...".to_owned(),
                        elapsed_s: turn_started.elapsed().as_secs(),
                    },
                    None,
                );
            }

            let parsed = match send_chat_completion_round(
                &client, &endpoint, auth_key, config, &messages, &tools, cancel, true, tx,
            )
            .await
            {
                Ok(p) => p,
                Err(AecrAxpError::Cancelled) => {
                    emit_stream_event(tx, AssistantStreamEvent::Cancelled);
                    publish_activity(activity, ActorKind::Assistant, ActivityPhase::Idle, None);
                    return Err(AecrAxpError::Cancelled);
                }
                Err(err) => {
                    publish_activity(
                        activity,
                        ActorKind::Assistant,
                        ActivityPhase::Error {
                            message: err.to_string(),
                        },
                        None,
                    );
                    return Err(err);
                }
            };

            if let Some(usage) = parsed.usage {
                last_usage = Some(usage);
                self.record_usage(usage);
            }

            let Some(choice) = parsed.choices.into_iter().next() else {
                let err = AecrAxpError::Llm("LLM response contained no choices".to_owned());
                report_turn_error(activity, tx, &err);
                return Err(err);
            };

            let incoming_calls = choice.message.tool_calls.unwrap_or_default();
            if incoming_calls.is_empty() {
                let reply = choice.message.content.unwrap_or_default();
                self.memory.pinned.refresh_from_blackboard(host, session_id);
                self.push_turn("user", user_prompt);
                self.push_turn("assistant", &reply);
                let revision = host.engine().revision();
                let rev_tag = host.engine().revision_tag();
                let elapsed_ms =
                    u64::try_from(turn_started.elapsed().as_millis()).unwrap_or(u64::MAX);
                publish_activity(
                    activity,
                    ActorKind::Assistant,
                    ActivityPhase::Responded {
                        rev: rev_tag,
                        actions: tool_calls_made.len(),
                        elapsed_ms,
                    },
                    None,
                );
                emit_stream_event(
                    tx,
                    AssistantStreamEvent::AssistantReply {
                        reply: reply.clone(),
                        rounds: round + 1,
                    },
                );
                return Ok(LlmChatResponse {
                    reply,
                    tool_calls_made,
                    revision,
                    usage: last_usage,
                });
            }

            if round == config.max_tool_rounds {
                let err = AecrAxpError::Llm(format!(
                    "exceeded max_tool_rounds ({})",
                    config.max_tool_rounds
                ));
                report_turn_error(activity, tx, &err);
                return Err(err);
            }

            let (normalized_calls, assistant_msg) =
                normalize_assistant_tool_calls(choice.message.content, incoming_calls, round);
            messages.push(assistant_msg);

            let mut chain_aborted_reason: Option<String> = None;

            for (call_id, call) in normalized_calls {
                if cancel.load(Ordering::Acquire) {
                    emit_stream_event(tx, AssistantStreamEvent::Cancelled);
                    publish_activity(activity, ActorKind::Assistant, ActivityPhase::Idle, None);
                    return Err(AecrAxpError::Cancelled);
                }

                if let Some(ref reason) = chain_aborted_reason {
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": call_id,
                        "content": json!({ "aborted": true, "reason": reason }).to_string(),
                    }));
                    continue;
                }

                if tool_budget_remaining == 0 {
                    let msg = json!({
                        "error": format!("shared turn tool budget ({SHARED_TURN_TOOL_BUDGET}) exhausted")
                    })
                    .to_string();
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": call_id,
                        "content": msg,
                    }));
                    chain_aborted_reason = Some("shared turn tool budget exhausted".to_owned());
                    continue;
                }

                if call.function.name == "delegate_worker" {
                    if !allow_delegate {
                        let msg =
                            "worker delegation is disabled in the current turn intent".to_owned();
                        messages.push(json!({
                            "role": "tool",
                            "tool_call_id": call_id,
                            "content": json!({ "error": msg }).to_string(),
                        }));
                        chain_aborted_reason = Some(msg);
                        continue;
                    }

                    let args = match parse_tool_arguments(&call.function.arguments) {
                        Ok(v) => v,
                        Err(err) => {
                            let output = json!({ "error": err.to_string() }).to_string();
                            messages.push(json!({
                                "role": "tool",
                                "tool_call_id": call_id,
                                "content": output,
                            }));
                            chain_aborted_reason = Some(err.to_string());
                            continue;
                        }
                    };
                    let worker_name = args
                        .get("worker")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let task = args
                        .get("task")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .trim();

                    let Some(worker_kind) = WorkerKind::from_str_name(worker_name) else {
                        let output = json!({
                            "error": format!(
                                "unsupported worker `{worker_name}`; expected `modeler`, `analyst_and_coordination`, or `cost_and_schedule`"
                            )
                        })
                        .to_string();
                        messages.push(json!({
                            "role": "tool",
                            "tool_call_id": call_id,
                            "content": output,
                        }));
                        chain_aborted_reason = Some("invalid worker kind".to_owned());
                        continue;
                    };
                    if task.is_empty() {
                        let output =
                            json!({ "error": "missing non-empty `task` for `delegate_worker`" })
                                .to_string();
                        messages.push(json!({
                            "role": "tool",
                            "tool_call_id": call_id,
                            "content": output,
                        }));
                        chain_aborted_reason = Some("empty worker task".to_owned());
                        continue;
                    }

                    let worker_outcome = self
                        .run_delegated_worker(
                            host,
                            session_id,
                            &client,
                            &endpoint,
                            config,
                            worker_kind,
                            task,
                            &mut tool_budget_remaining,
                            &mut tool_calls_made,
                            activity,
                            cancel,
                            tx,
                        )
                        .await;

                    match worker_outcome {
                        Ok((ok, summary)) => {
                            tool_calls_made
                                .push(format!("delegate_worker:{}", worker_kind.as_str()));
                            messages.push(json!({
                                "role": "tool",
                                "tool_call_id": call_id,
                                "content": json!({
                                    "worker": worker_kind.as_str(),
                                    "ok": ok,
                                    "summary": summary,
                                }).to_string(),
                            }));
                            if !ok {
                                chain_aborted_reason = Some(format!(
                                    "worker `{}` reported failure",
                                    worker_kind.as_str()
                                ));
                            }
                        }
                        Err(AecrAxpError::Cancelled) => {
                            emit_stream_event(tx, AssistantStreamEvent::Cancelled);
                            publish_activity(
                                activity,
                                ActorKind::Assistant,
                                ActivityPhase::Idle,
                                None,
                            );
                            return Err(AecrAxpError::Cancelled);
                        }
                        Err(err) => {
                            let reason = err.to_string();
                            messages.push(json!({
                                "role": "tool",
                                "tool_call_id": call_id,
                                "content": json!({
                                    "worker": worker_kind.as_str(),
                                    "ok": false,
                                    "error": reason,
                                }).to_string(),
                            }));
                            chain_aborted_reason = Some(reason);
                        }
                    }
                    continue;
                }

                tool_budget_remaining = tool_budget_remaining.saturating_sub(1);
                let (label, ok, dry_run_hit, output) = dispatch_direct_tool(
                    host,
                    session_id,
                    &mut self.memory.pinned,
                    &allowed_direct_caps,
                    ActorKind::Assistant,
                    &call.function.name,
                    &call.function.arguments,
                    activity,
                    tx,
                )
                .await;

                tool_calls_made.push(label);
                messages.push(json!({
                    "role": "tool",
                    "tool_call_id": call_id,
                    "content": output,
                }));

                if !ok {
                    chain_aborted_reason = Some(format!("tool `{}` failed", call.function.name));
                } else if dry_run_hit {
                    chain_aborted_reason = Some(format!(
                        "tool `{}` ran with dry_run=true; stopping downstream chain",
                        call.function.name
                    ));
                }
            }
        }

        let err = AecrAxpError::Llm(format!(
            "exceeded max_tool_rounds ({})",
            config.max_tool_rounds
        ));
        report_turn_error(activity, tx, &err);
        Err(err)
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_delegated_worker(
        &mut self,
        host: &AecAxpHost,
        parent_sid: &SessionId,
        client: &reqwest::Client,
        endpoint: &str,
        config: &LlmConfig,
        worker_kind: WorkerKind,
        task: &str,
        tool_budget_remaining: &mut usize,
        tool_calls_made: &mut Vec<String>,
        activity: Option<&ActivityBus>,
        cancel: &AtomicBool,
        tx: Option<&UnboundedSender<AssistantStreamEvent>>,
    ) -> Result<(bool, String), AecrAxpError> {
        let worker_actor = worker_kind.actor_kind();
        emit_stream_event(
            tx,
            AssistantStreamEvent::StatusUpdate {
                label: "Delegating BIM specialist task...".to_owned(),
            },
        );
        emit_stream_event(
            tx,
            AssistantStreamEvent::WorkerStarted {
                worker: worker_kind.as_str().to_owned(),
                task: truncate_preview(task, MAX_STREAM_PREVIEW_CHARS),
            },
        );
        publish_activity(
            activity,
            worker_actor,
            ActivityPhase::Thinking {
                step: truncate_preview(task, 120),
                elapsed_s: 0,
            },
            None,
        );

        let allowed_caps: Vec<&'static str> = worker_kind
            .capabilities()
            .iter()
            .copied()
            .filter(|cap| !is_destructive_or_reset_name(cap))
            .filter(|cap| config.allow_camera_control || *cap != CAMERA_CONTROL_CAPABILITY)
            .collect();

        let (child_sid, _tier, _child_token) =
            match host.delegate_child_session(parent_sid, &allowed_caps, Some(300)) {
                Ok(res) => res,
                Err(err) => {
                    publish_activity(
                        activity,
                        worker_actor,
                        ActivityPhase::Error {
                            message: err.to_string(),
                        },
                        None,
                    );
                    emit_stream_event(
                        tx,
                        AssistantStreamEvent::WorkerFinished {
                            worker: worker_kind.as_str().to_owned(),
                            ok: false,
                            summary: truncate_preview(&err.to_string(), MAX_STREAM_PREVIEW_CHARS),
                        },
                    );
                    return Err(err);
                }
            };

        let worker_result = self
            .run_worker_loop(
                host,
                &child_sid,
                client,
                endpoint,
                config,
                worker_kind,
                &allowed_caps,
                task,
                tool_budget_remaining,
                tool_calls_made,
                activity,
                cancel,
                tx,
            )
            .await;

        // Always close the attenuated child session on completion, error, or cancellation.
        let _ = host.close(&child_sid);

        match worker_result {
            Ok((ok, summary)) => {
                let phase = if ok {
                    ActivityPhase::Idle
                } else {
                    ActivityPhase::Error {
                        message: truncate_preview(&summary, MAX_STREAM_PREVIEW_CHARS),
                    }
                };
                publish_activity(activity, worker_actor, phase, None);
                emit_stream_event(
                    tx,
                    AssistantStreamEvent::WorkerFinished {
                        worker: worker_kind.as_str().to_owned(),
                        ok,
                        summary: truncate_preview(&summary, MAX_STREAM_PREVIEW_CHARS),
                    },
                );
                Ok((ok, summary))
            }
            Err(AecrAxpError::Cancelled) => {
                publish_activity(activity, worker_actor, ActivityPhase::Idle, None);
                emit_stream_event(
                    tx,
                    AssistantStreamEvent::WorkerFinished {
                        worker: worker_kind.as_str().to_owned(),
                        ok: false,
                        summary: "cancelled".to_owned(),
                    },
                );
                Err(AecrAxpError::Cancelled)
            }
            Err(err) => {
                let summary = truncate_preview(&err.to_string(), MAX_STREAM_PREVIEW_CHARS);
                publish_activity(
                    activity,
                    worker_actor,
                    ActivityPhase::Error {
                        message: summary.clone(),
                    },
                    None,
                );
                emit_stream_event(
                    tx,
                    AssistantStreamEvent::WorkerFinished {
                        worker: worker_kind.as_str().to_owned(),
                        ok: false,
                        summary,
                    },
                );
                Err(err)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_worker_loop(
        &mut self,
        host: &AecAxpHost,
        child_sid: &SessionId,
        client: &reqwest::Client,
        endpoint: &str,
        config: &LlmConfig,
        worker_kind: WorkerKind,
        allowed_caps: &[&'static str],
        task: &str,
        tool_budget_remaining: &mut usize,
        tool_calls_made: &mut Vec<String>,
        activity: Option<&ActivityBus>,
        cancel: &AtomicBool,
        tx: Option<&UnboundedSender<AssistantStreamEvent>>,
    ) -> Result<(bool, String), AecrAxpError> {
        let worker_actor = worker_kind.actor_kind();
        let tools = project_capabilities_to_openai_tools(host, child_sid, allowed_caps, false)?;
        let blackboard = build_blackboard_context(host, child_sid);
        let auth_key = config.bearer_token();

        let mut messages = vec![
            json!({
                "role": "system",
                "content": format!(
                    "{WORKER_SYSTEM_PROMPT}\n\n[PinnedFacts]\n{}\n\n[Blackboard]\n{blackboard}",
                    self.memory.render_compact()
                ),
            }),
            json!({
                "role": "user",
                "content": task,
            }),
        ];

        for round in 0..=WORKER_MAX_ROUNDS {
            if cancel.load(Ordering::Acquire) {
                return Err(AecrAxpError::Cancelled);
            }
            if round > 0 {
                emit_stream_event(
                    tx,
                    AssistantStreamEvent::StatusUpdate {
                        label: "Reviewing worker results...".to_owned(),
                    },
                );
                publish_activity(
                    activity,
                    worker_actor,
                    ActivityPhase::Thinking {
                        step: "Reviewing worker results...".to_owned(),
                        elapsed_s: 0,
                    },
                    None,
                );
            }

            let parsed = send_chat_completion_round(
                client, endpoint, auth_key, config, &messages, &tools, cancel, false, tx,
            )
            .await?;

            let Some(choice) = parsed.choices.into_iter().next() else {
                return Ok((false, "worker received no LLM choices".to_owned()));
            };

            let incoming_calls = choice.message.tool_calls.unwrap_or_default();
            if incoming_calls.is_empty() {
                let summary = choice.message.content.unwrap_or_default();
                self.memory.pinned.refresh_from_blackboard(host, child_sid);
                return Ok((true, summary));
            }

            if round == WORKER_MAX_ROUNDS {
                return Ok((
                    false,
                    format!("worker exceeded max rounds ({WORKER_MAX_ROUNDS})"),
                ));
            }

            let (normalized_calls, assistant_msg) =
                normalize_assistant_tool_calls(choice.message.content, incoming_calls, round);
            messages.push(assistant_msg);

            let mut aborted_reason: Option<String> = None;

            for (call_id, call) in normalized_calls {
                if cancel.load(Ordering::Acquire) {
                    return Err(AecrAxpError::Cancelled);
                }
                if let Some(ref reason) = aborted_reason {
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": call_id,
                        "content": json!({ "aborted": true, "reason": reason }).to_string(),
                    }));
                    continue;
                }
                if *tool_budget_remaining == 0 {
                    return Ok((
                        false,
                        format!("shared turn tool budget ({SHARED_TURN_TOOL_BUDGET}) exhausted"),
                    ));
                }

                *tool_budget_remaining = tool_budget_remaining.saturating_sub(1);
                let (label, ok, dry_run_hit, output) = dispatch_direct_tool(
                    host,
                    child_sid,
                    &mut self.memory.pinned,
                    allowed_caps,
                    worker_actor,
                    &call.function.name,
                    &call.function.arguments,
                    activity,
                    tx,
                )
                .await;

                tool_calls_made.push(label);
                messages.push(json!({
                    "role": "tool",
                    "tool_call_id": call_id,
                    "content": output,
                }));

                if !ok {
                    aborted_reason = Some(format!("worker tool `{}` failed", call.function.name));
                } else if dry_run_hit {
                    aborted_reason = Some(format!(
                        "worker tool `{}` executed dry_run=true; stopping downstream chain",
                        call.function.name
                    ));
                }
            }
        }

        Ok((
            false,
            format!("worker exceeded max rounds ({WORKER_MAX_ROUNDS})"),
        ))
    }
}

/// Builds a compact JSON blackboard context snapshot from AECR's live `HostStateStore` URIs.
#[must_use]
pub fn build_blackboard_context(host: &AecAxpHost, session_id: &SessionId) -> String {
    let uris = vec![
        STATE_URI_PROJECT_SUMMARY.to_owned(),
        STATE_URI_SELECTION_ACTIVE.to_owned(),
        STATE_URI_VIEWPORT_CAMERA.to_owned(),
        STATE_URI_DOCUMENT_HISTORY.to_owned(),
        STATE_URI_COORDINATION_SUMMARY.to_owned(),
        STATE_URI_VERIFICATION_STATUS.to_owned(),
        STATE_URI_TIMELINER_STATUS.to_owned(),
        STATE_URI_CIVIL_SUMMARY.to_owned(),
        STATE_URI_DRAWING_REVIEW.to_owned(),
    ];
    let Ok(mut batch) = host.read_state(session_id, &uris) else {
        return "{}".to_owned();
    };
    let mut compact = BTreeMap::new();
    for uri in uris {
        if let Some(entry) = batch.entries.remove(&uri) {
            compact.insert(uri, entry.value);
        }
    }
    serde_json::to_string(&compact).unwrap_or_else(|_| "{}".to_owned())
}

fn append_persisted_turns_to_messages(turns: &[PersistedTurn], messages: &mut Vec<Value>) {
    for (idx, turn) in turns.iter().enumerate() {
        if turn.role == "assistant"
            && let Some(ref raw_calls) = turn.tool_calls_json
            && let Ok(parsed_calls) = serde_json::from_str::<Value>(raw_calls)
            && parsed_calls.as_array().is_some_and(|arr| !arr.is_empty())
            && turns.get(idx + 1).is_some_and(|next| next.role == "tool")
        {
            messages.push(json!({
                "role": "assistant",
                "content": if turn.content.is_empty() { Value::Null } else { Value::String(turn.content.clone()) },
                "tool_calls": parsed_calls,
            }));
            continue;
        }
        if turn.role == "tool"
            && let Some(ref raw_res) = turn.tool_results_json
            && let Ok(parsed) = serde_json::from_str::<Value>(raw_res)
            && let Some(call_id) = parsed.get("tool_call_id").and_then(Value::as_str)
        {
            messages.push(json!({
                "role": "tool",
                "tool_call_id": call_id,
                "content": turn.content,
            }));
            continue;
        }
        messages.push(json!({
            "role": turn.role,
            "content": turn.content,
        }));
    }
}

fn publish_activity(
    activity: Option<&ActivityBus>,
    actor: ActorKind,
    phase: ActivityPhase,
    detail: Option<String>,
) {
    if let Some(bus) = activity {
        let _ = bus.publish(actor, phase, detail);
    }
}

fn report_turn_error(
    activity: Option<&ActivityBus>,
    tx: Option<&UnboundedSender<AssistantStreamEvent>>,
    err: &AecrAxpError,
) {
    let msg = err.to_string();
    emit_stream_event(tx, AssistantStreamEvent::Error(msg.clone()));
    publish_activity(
        activity,
        ActorKind::Assistant,
        ActivityPhase::Error { message: msg },
        None,
    );
}

fn executing_tool_status_label(cap_name: &str) -> &'static str {
    match cap_name {
        "aec.place_family"
        | "aec.batch_mutate"
        | "aec.propose_add_wall"
        | "aec.propose_resize_member"
        | "aec.propose_add_beam"
        | "aec.undo"
        | "aec.redo" => "Modeling BIM elements...",
        "aec.audit_model" | "aec.list_clashes" | "aec.get_failing_verifications" => {
            "Auditing coordination and code checks..."
        }
        "aec.get_cost_summary" | "aec.export_boq_csv" | "aec.get_timeliner_status" => {
            "Checking 4D schedule and 5D cost..."
        }
        "aec.get_thermal_summary" => "Evaluating thermal performance...",
        "aec.analyze_sewerage" => "Analyzing civil sewerage...",
        "aec.render_plan_view" | "aec.render_still" => "Rendering architectural preview...",
        "aec.set_camera" => "Adjusting viewport camera...",
        "aec.lookup_material" => "Looking up material properties...",
        "aec.query_elements" | "aec.get_element_details" | "aec.list_workspace_files" => {
            "Inspecting BIM project..."
        }
        _ => "Running BIM tool...",
    }
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_direct_tool(
    host: &AecAxpHost,
    session_id: &SessionId,
    pinned: &mut PinnedFacts,
    allowed_caps: &[&'static str],
    actor: ActorKind,
    openai_name: &str,
    raw_args: &Value,
    activity: Option<&ActivityBus>,
    tx: Option<&UnboundedSender<AssistantStreamEvent>>,
) -> (String, bool, bool, String) {
    let Some(cap_name) = openai_to_capability_name(openai_name) else {
        let err_json = json!({
            "error": format!("unsupported or disallowed tool `{openai_name}`")
        })
        .to_string();
        return (openai_name.to_owned(), false, false, err_json);
    };

    if !allowed_caps.contains(&cap_name) {
        let err_json = json!({
            "error": format!("capability `{cap_name}` is not allowed in the active scope")
        })
        .to_string();
        return (cap_name.to_owned(), false, false, err_json);
    }

    let friendly_label = executing_tool_status_label(cap_name);
    emit_stream_event(
        tx,
        AssistantStreamEvent::StatusUpdate {
            label: friendly_label.to_owned(),
        },
    );
    let detail = preview_arguments(raw_args, MAX_STREAM_PREVIEW_CHARS);
    emit_stream_event(
        tx,
        AssistantStreamEvent::ToolStarted {
            tool: cap_name.to_owned(),
            detail: detail.clone(),
        },
    );
    publish_activity(
        activity,
        actor,
        ActivityPhase::ToolRunning {
            tool: cap_name.to_owned(),
            label: friendly_label.trim_end_matches('.').to_owned(),
        },
        Some(detail),
    );

    let started = Instant::now();
    let args = match parse_tool_arguments(raw_args) {
        Ok(v) => v,
        Err(err) => {
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            let output = json!({ "error": err.to_string() }).to_string();
            emit_stream_event(
                tx,
                AssistantStreamEvent::ToolFinished {
                    tool: cap_name.to_owned(),
                    ok: false,
                    elapsed_ms,
                    summary: truncate_preview(&output, MAX_STREAM_PREVIEW_CHARS),
                },
            );
            return (cap_name.to_owned(), false, false, output);
        }
    };

    let dry_run = args
        .get("dry_run")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let expected_revision: Option<String> = None;

    let run_res = host
        .run_tool(
            session_id,
            cap_name,
            args,
            dry_run,
            expected_revision,
            Some(DEFAULT_RUN_TOOL_WAIT_MS),
        )
        .await;

    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    let (ok, output) = match run_res {
        Ok(resp) => {
            let exited_ok = matches!(resp.status, Some(JobStatusProto::Exited { code: 0 }));
            let artifact_ids: Vec<String> = resp
                .artifacts
                .iter()
                .map(|a| a.artifact_id.clone())
                .collect();
            pinned.record_tool_output(
                cap_name,
                resp.result.as_ref(),
                resp.revision.as_deref(),
                &artifact_ids,
            );
            let serialized = serde_json::to_string(&resp)
                .unwrap_or_else(|err| json!({ "error": err.to_string() }).to_string());
            (exited_ok, serialized)
        }
        Err(err) => (false, json!({ "error": err.to_string() }).to_string()),
    };

    emit_stream_event(
        tx,
        AssistantStreamEvent::ToolFinished {
            tool: cap_name.to_owned(),
            ok,
            elapsed_ms,
            summary: truncate_preview(&output, MAX_STREAM_PREVIEW_CHARS),
        },
    );

    (cap_name.to_owned(), ok, dry_run, output)
}
