//! Synchronous JSON-RPC 2.0 Model Context Protocol (MCP) stdio server for `aecr`.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use aecr_ai::{
    AiError, McpContext, McpRouter, McpToolDef, SpatialDiffSession, mcp_tool_definitions,
    parse_tool_call_json,
};
use aecr_codes::{
    BuildingComplianceInput, ComplianceEngine, ComplianceReport, JurisdictionId, StatutoryRulePack,
};
use aecr_cost::{BoqCompiler, BoqDocument, ElementInput, RateBook, RegionCode};
use aecr_pig::{ActorId, CommandBus, CommandRecord, VerificationPipeline, VerificationState};
use aecr_sync::{ContainerId, SyncError};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::cli::PermissionSet;
use crate::commands::{
    CommandOutput, ExitCode, canonicalize_workspace_root, current_utc_ns, extract_box_elements,
    load_rate_book, load_rate_book_scoped, load_rule_pack, pipeline_from_project,
    resolve_pack_spec_scoped, resolve_scoped_path,
};
use crate::error::CliError;
use crate::project::{DEFAULT_RATE_PACK, ProjectFile};

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
const DEFAULT_CONTAINER_CODE: &str = "PRJ1-ARC-ZZ-01-M3-A-0001";
const JSONRPC_PARSE_ERROR: i64 = -32700;
const JSONRPC_INVALID_REQUEST: i64 = -32600;
const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
const JSONRPC_INVALID_PARAMS: i64 = -32602;
const JSONRPC_INTERNAL_ERROR: i64 = -32603;
const JSONRPC_PERMISSION_DENIED: i64 = -32001;

/// Mutable server state shared across MCP JSON-RPC 2.0 requests in a stdio session.
#[derive(Debug, Clone)]
pub struct McpServerState {
    project_path: Option<PathBuf>,
    project: ProjectFile,
    bus: CommandBus,
    pipeline: VerificationPipeline,
    rate_book: RateBook,
    session: SpatialDiffSession,
    actor: String,
    auto_commit: bool,
    scope_root: Option<PathBuf>,
    allow: PermissionSet,
}

impl McpServerState {
    /// Loads an `.aecr` project from `project_path` or initializes a neutral in-memory project.
    pub fn load_or_default(
        project_path: Option<&Path>,
        actor: impl Into<String>,
        auto_commit: bool,
    ) -> Result<Self, CliError> {
        Self::load_or_default_scoped(
            project_path,
            actor,
            auto_commit,
            None,
            PermissionSet::default(),
        )
    }

    /// Loads an `.aecr` project with explicit workspace `--root` confinement and `--allow`
    /// permission enforcement.
    pub fn load_or_default_scoped(
        project_path: Option<&Path>,
        actor: impl Into<String>,
        auto_commit: bool,
        scope_root: Option<&Path>,
        allow: PermissionSet,
    ) -> Result<Self, CliError> {
        let actor = actor.into();
        if actor.trim().is_empty() {
            return Err(CliError::Usage("actor must not be empty".to_owned()));
        }
        if project_path.is_some() && !allow.read {
            return Err(CliError::Usage(
                "mcp-stdio --project requires 'read' permission (--allow)".to_owned(),
            ));
        }
        if auto_commit && (!allow.edit || !allow.save) {
            return Err(CliError::Usage(
                "mcp-stdio --auto-commit requires 'edit' and 'save' permissions (--allow)"
                    .to_owned(),
            ));
        }

        let canon_root = match scope_root {
            Some(root) => Some(canonicalize_workspace_root(root)?),
            None => None,
        };

        let (project, bus, pipeline, rate_book, stored_path) = match project_path {
            Some(path) => {
                let resolved_path = match canon_root.as_deref() {
                    Some(root) => resolve_scoped_path(root, path)?,
                    None => path.to_path_buf(),
                };
                let project = ProjectFile::load(&resolved_path)?;
                let bus = project.to_command_bus()?;
                let pipeline = pipeline_from_project(&project, bus.graph().revision())?;
                let rate_book = load_rate_book_scoped(&project.rate_pack, canon_root.as_deref())?;
                (project, bus, pipeline, rate_book, Some(resolved_path))
            }
            None => {
                let container_id = ContainerId::parse(DEFAULT_CONTAINER_CODE)?;
                let project = ProjectFile::new_default(
                    "AECR Workspace",
                    container_id,
                    RegionCode::default_region(),
                    DEFAULT_RATE_PACK,
                    JurisdictionId::iso_baseline(),
                );
                let rate_book = load_rate_book_scoped(&project.rate_pack, canon_root.as_deref())?;
                (
                    project,
                    CommandBus::new(),
                    VerificationPipeline::new(),
                    rate_book,
                    None,
                )
            }
        };

        Ok(Self {
            project_path: stored_path,
            project,
            bus,
            pipeline,
            rate_book,
            session: SpatialDiffSession::new(),
            actor,
            auto_commit,
            scope_root: canon_root,
            allow,
        })
    }

    /// Creates a clean in-memory [`McpServerState`] with no backing `.aecr` file on disk.
    pub fn in_memory(actor: impl Into<String>, auto_commit: bool) -> Result<Self, CliError> {
        Self::load_or_default(None, actor, auto_commit)
    }

    /// Returns the optional `.aecr` project path associated with this session.
    #[inline]
    pub fn project_path(&self) -> Option<&Path> {
        self.project_path.as_deref()
    }

    /// Returns the active [`ProjectFile`] snapshot and metadata.
    #[inline]
    pub const fn project(&self) -> &ProjectFile {
        &self.project
    }

    /// Returns the authoritative [`CommandBus`] for this session.
    #[inline]
    pub const fn bus(&self) -> &CommandBus {
        &self.bus
    }

    /// Returns the active [`VerificationPipeline`] for this session.
    #[inline]
    pub const fn pipeline(&self) -> &VerificationPipeline {
        &self.pipeline
    }

    /// Returns the loaded [`RateBook`] used for cost queries and BOQ compilation.
    #[inline]
    pub const fn rate_book(&self) -> &RateBook {
        &self.rate_book
    }

    /// Returns the active dry-run [`SpatialDiffSession`].
    #[inline]
    pub const fn session(&self) -> &SpatialDiffSession {
        &self.session
    }

    /// Returns the actor identifier recorded on committed transactions.
    #[inline]
    pub fn actor(&self) -> &str {
        &self.actor
    }

    /// Returns `true` when staged proposals commit immediately without manual review.
    #[inline]
    pub const fn auto_commit(&self) -> bool {
        self.auto_commit
    }

    /// Returns the workspace `--root` confinement directory, if configured.
    #[inline]
    pub fn scope_root(&self) -> Option<&Path> {
        self.scope_root.as_deref()
    }

    /// Returns the active [`PermissionSet`] enforced on MCP tool calls.
    #[inline]
    pub const fn permissions(&self) -> PermissionSet {
        self.allow
    }

    fn ensure_mutable_container(&self) -> Result<(), CliError> {
        if self.project.container.is_immutable() {
            return Err(CliError::Sync(SyncError::ContainerLocked(
                self.project.container.state,
            )));
        }
        Ok(())
    }

    fn commit_accepted_groups(
        &mut self,
        actor_override: Option<&str>,
    ) -> Result<Option<CommandRecord>, CliError> {
        self.ensure_mutable_container()?;
        let actor = actor_override.unwrap_or(&self.actor);
        let record =
            self.session
                .commit_accepted(&mut self.bus, ActorId::new(actor), current_utc_ns())?;
        if let Some(rec) = &record {
            self.pipeline.mark_stale_for_nodes(&rec.affected_nodes);
        }
        self.persist_committed_state()?;
        Ok(record)
    }

    fn persist_committed_state(&mut self) -> Result<(), CliError> {
        self.project.sync_from_bus(&self.bus);
        self.project.verifications = self.pipeline.records().values().cloned().collect();
        if let Some(path) = &self.project_path {
            self.project.save(path)?;
        }
        Ok(())
    }
}

/// Runs the synchronous JSON-RPC 2.0 MCP server over standard input and standard output.
pub fn run_mcp_stdio_cmd(
    project_path: Option<&Path>,
    actor: &str,
    auto_commit: bool,
) -> Result<CommandOutput, CliError> {
    run_mcp_stdio_cmd_scoped(
        project_path,
        actor,
        auto_commit,
        None,
        PermissionSet::default(),
    )
}

/// Runs the synchronous JSON-RPC 2.0 MCP server with explicit `--root` confinement and `--allow` permissions.
pub fn run_mcp_stdio_cmd_scoped(
    project_path: Option<&Path>,
    actor: &str,
    auto_commit: bool,
    scope_root: Option<&Path>,
    allow: PermissionSet,
) -> Result<CommandOutput, CliError> {
    let mut state = McpServerState::load_or_default_scoped(
        project_path,
        actor,
        auto_commit,
        scope_root,
        allow,
    )?;
    let stdin = std::io::stdin().lock();
    let stdout = std::io::stdout().lock();
    run_mcp_stdio(stdin, stdout, &mut state)?;
    Ok(CommandOutput {
        exit_code: ExitCode::Success.as_u8(),
        stdout: String::new(),
    })
}

/// Processes UTF-8 JSON-RPC 2.0 lines from `reader` until EOF and writes responses to `writer`.
pub fn run_mcp_stdio<R: BufRead, W: Write>(
    mut reader: R,
    mut writer: W,
    state: &mut McpServerState,
) -> Result<(), CliError> {
    let mut line_buf = Vec::new();
    loop {
        line_buf.clear();
        let bytes_read = reader.read_until(b'\n', &mut line_buf)?;
        if bytes_read == 0 {
            break;
        }
        let Ok(line) = std::str::from_utf8(&line_buf) else {
            let err = jsonrpc_error(
                Value::Null,
                JSONRPC_PARSE_ERROR,
                "Parse error: request line is not valid UTF-8",
            );
            write_response_line(&mut writer, &err)?;
            continue;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(response) = handle_jsonrpc_line(trimmed, state) {
            write_response_line(&mut writer, &response)?;
        }
    }
    Ok(())
}

fn write_response_line<W: Write>(writer: &mut W, response: &Value) -> Result<(), CliError> {
    let encoded = sonic_rs::to_vec(response)?;
    writer.write_all(&encoded)?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    Ok(())
}

fn handle_jsonrpc_line(line: &str, state: &mut McpServerState) -> Option<Value> {
    let parsed: Value = match sonic_rs::from_str(line) {
        Ok(val) => val,
        Err(err) => {
            return Some(jsonrpc_error(
                Value::Null,
                JSONRPC_PARSE_ERROR,
                format!("Parse error: {err}"),
            ));
        }
    };

    let Some(obj) = parsed.as_object() else {
        return Some(jsonrpc_error(
            Value::Null,
            JSONRPC_INVALID_REQUEST,
            "Invalid Request: expected JSON object",
        ));
    };

    let req_id = match extract_request_id(obj) {
        Ok(id_opt) => id_opt,
        Err(err_resp) => return Some(err_resp),
    };

    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        let id = req_id.unwrap_or(Value::Null);
        return Some(jsonrpc_error(
            id,
            JSONRPC_INVALID_REQUEST,
            "Invalid Request: 'jsonrpc' must equal '2.0'",
        ));
    }

    let Some(method) = obj
        .get("method")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
    else {
        let id = req_id.unwrap_or(Value::Null);
        return Some(jsonrpc_error(
            id,
            JSONRPC_INVALID_REQUEST,
            "Invalid Request: missing or invalid 'method'",
        ));
    };

    let params = obj.get("params");
    if let Some(p) = params
        && !matches!(p, Value::Object(_) | Value::Array(_) | Value::Null)
    {
        return req_id.map(|id| {
            jsonrpc_error(
                id,
                JSONRPC_INVALID_PARAMS,
                "Invalid params: 'params' must be an object, array, or null",
            )
        });
    }

    let id = req_id?;

    match method {
        "initialize" => {
            if let Err(msg) = expect_optional_object_params(params) {
                return Some(jsonrpc_error(id, JSONRPC_INVALID_PARAMS, msg));
            }
            Some(jsonrpc_result(id, initialize_result()))
        }
        "ping" => {
            if let Err(msg) = expect_optional_object_params(params) {
                return Some(jsonrpc_error(id, JSONRPC_INVALID_PARAMS, msg));
            }
            Some(jsonrpc_result(id, json!({})))
        }
        "tools/list" => {
            if let Err(msg) = expect_optional_object_params(params) {
                return Some(jsonrpc_error(id, JSONRPC_INVALID_PARAMS, msg));
            }
            Some(jsonrpc_result(id, json!({ "tools": mcp_tools_list() })))
        }
        "tools/call" => match dispatch_tools_call(params, state) {
            Ok(result) => match serde_json::to_value(result) {
                Ok(val) => Some(jsonrpc_result(id, val)),
                Err(err) => Some(jsonrpc_error(
                    id,
                    JSONRPC_INTERNAL_ERROR,
                    format!("Internal error serializing tool result: {err}"),
                )),
            },
            Err((code, msg)) => Some(jsonrpc_error(id, code, msg)),
        },
        _ => Some(jsonrpc_error(
            id,
            JSONRPC_METHOD_NOT_FOUND,
            format!("Method not found: {method}"),
        )),
    }
}

fn extract_request_id(obj: &Map<String, Value>) -> Result<Option<Value>, Value> {
    match obj.get("id") {
        None => Ok(None),
        Some(id @ (Value::String(_) | Value::Number(_) | Value::Null)) => Ok(Some(id.clone())),
        Some(_) => Err(jsonrpc_error(
            Value::Null,
            JSONRPC_INVALID_REQUEST,
            "Invalid Request: 'id' must be a string, number, or null",
        )),
    }
}

fn expect_optional_object_params(params: Option<&Value>) -> Result<(), &'static str> {
    match params {
        None | Some(Value::Null | Value::Object(_)) => Ok(()),
        Some(_) => Err("Invalid params: expected JSON object or null"),
    }
}

fn jsonrpc_result(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn jsonrpc_error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into(),
        },
    })
}

fn initialize_result() -> Value {
    json!({
        "protocolVersion": MCP_PROTOCOL_VERSION,
        "capabilities": {
            "tools": {
                "listChanged": false
            }
        },
        "serverInfo": {
            "name": "aecr-mcp",
            "version": env!("CARGO_PKG_VERSION"),
        }
    })
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CallToolResult {
    content: Vec<TextContent>,
    is_error: bool,
}

#[derive(Debug, Serialize)]
struct TextContent {
    #[serde(rename = "type")]
    kind: &'static str,
    text: String,
}

impl CallToolResult {
    fn from_json(value: &Value) -> Result<Self, CliError> {
        Ok(Self {
            content: vec![TextContent {
                kind: "text",
                text: sonic_rs::to_string(value)?,
            }],
            is_error: false,
        })
    }

    fn error(message: String) -> Self {
        Self {
            content: vec![TextContent {
                kind: "text",
                text: message,
            }],
            is_error: true,
        }
    }
}

fn mcp_tools_list() -> Vec<McpToolDef> {
    let mut defs = mcp_tool_definitions();
    defs.extend([
        McpToolDef {
            name: "pig_project_info".to_owned(),
            description: "Inspect project metadata, PIG revision, root hash, and staged diffs."
                .to_owned(),
            input_schema: json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "additionalProperties": false,
                "properties": {}
            }),
        },
        McpToolDef {
            name: "pig_apply_review".to_owned(),
            description: "Accept or reject a staged diff group and optionally commit it."
                .to_owned(),
            input_schema: json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "group_id": { "type": "integer", "minimum": 1 },
                    "decision": { "type": "string", "enum": ["accept", "reject"] },
                    "commit": { "type": "boolean" },
                    "actor": { "type": "string", "minLength": 1 }
                }
            }),
        },
        McpToolDef {
            name: "codes_evaluate".to_owned(),
            description: "Evaluate a BuildingComplianceInput against a statutory rule pack."
                .to_owned(),
            input_schema: json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "additionalProperties": false,
                "required": ["input"],
                "properties": {
                    "input": { "type": "object" },
                    "jurisdiction": { "type": "string", "minLength": 1 },
                    "rule_pack": { "type": "string", "minLength": 1 }
                }
            }),
        },
        McpToolDef {
            name: "cost_compile_boq".to_owned(),
            description: "Compile a BOQ from the active PIG graph or ElementInput items."
                .to_owned(),
            input_schema: json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "region": { "type": "string", "minLength": 2, "maxLength": 32 },
                    "rate_pack": { "type": "string", "minLength": 1 },
                    "elements": { "type": "array", "items": { "type": "object" } },
                    "project_name": { "type": "string", "minLength": 1 }
                }
            }),
        },
    ]);
    defs
}

enum ToolCallFailure {
    JsonRpc(i64, String),
    Tool(CliError),
}

impl From<CliError> for ToolCallFailure {
    fn from(err: CliError) -> Self {
        Self::Tool(err)
    }
}

impl From<serde_json::Error> for ToolCallFailure {
    fn from(err: serde_json::Error) -> Self {
        Self::Tool(CliError::from(err))
    }
}

impl From<sonic_rs::Error> for ToolCallFailure {
    fn from(err: sonic_rs::Error) -> Self {
        Self::Tool(CliError::from(err))
    }
}

impl From<aecr_ai::AiError> for ToolCallFailure {
    fn from(err: aecr_ai::AiError) -> Self {
        Self::Tool(CliError::from(err))
    }
}

impl From<aecr_codes::CodeError> for ToolCallFailure {
    fn from(err: aecr_codes::CodeError) -> Self {
        Self::Tool(CliError::from(err))
    }
}

impl From<aecr_cost::CostError> for ToolCallFailure {
    fn from(err: aecr_cost::CostError) -> Self {
        Self::Tool(CliError::from(err))
    }
}

fn require_mcp_perm(allowed: bool, op: &str, tool: &str) -> Result<(), ToolCallFailure> {
    if !allowed {
        return Err(ToolCallFailure::JsonRpc(
            JSONRPC_PERMISSION_DENIED,
            format!("tool '{tool}' denied: requires '{op}' permission (--allow)"),
        ));
    }
    Ok(())
}

fn resolve_mcp_pack_spec(
    spec: &str,
    builtin_ids: &[&str],
    state: &McpServerState,
    tool: &str,
) -> Result<String, ToolCallFailure> {
    if spec.trim().is_empty() {
        return Err(ToolCallFailure::Tool(CliError::Usage(
            "pack identifier or path must not be empty".to_owned(),
        )));
    }
    let resolved = resolve_pack_spec_scoped(spec, builtin_ids, state.scope_root.as_deref())
        .map_err(|err| ToolCallFailure::JsonRpc(JSONRPC_PERMISSION_DENIED, err.to_string()))?;
    if !builtin_ids.contains(&resolved.as_str()) {
        require_mcp_perm(state.allow.read, "read", tool)?;
    }
    Ok(resolved)
}

fn dispatch_tools_call(
    params: Option<&Value>,
    state: &mut McpServerState,
) -> Result<CallToolResult, (i64, String)> {
    let Some(obj) = params.and_then(Value::as_object) else {
        return Err((
            JSONRPC_INVALID_PARAMS,
            "Invalid params: tools/call requires an object".to_owned(),
        ));
    };

    let Some(name) = obj
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    else {
        return Err((
            JSONRPC_INVALID_PARAMS,
            "Invalid params: tools/call requires non-empty string 'name'".to_owned(),
        ));
    };

    let arguments = match obj.get("arguments") {
        None | Some(Value::Null) => Value::Object(Map::new()),
        Some(v @ Value::Object(_)) => v.clone(),
        Some(_) => {
            return Err((
                JSONRPC_INVALID_PARAMS,
                "Invalid params: 'arguments' must be a JSON object".to_owned(),
            ));
        }
    };

    let outcome = match name {
        "pig_project_info" => {
            tool_pig_project_info(arguments, state).map_err(ToolCallFailure::from)
        }
        "pig_apply_review" => tool_pig_apply_review(arguments, state),
        "codes_evaluate" => tool_codes_evaluate(arguments, state),
        "cost_compile_boq" => tool_cost_compile_boq(arguments, state),
        _ if is_ai_tool_name(name) => dispatch_ai_tool(name, arguments, state),
        _ => {
            return Err((
                JSONRPC_INVALID_PARAMS,
                format!("Invalid params: unknown tool '{name}'"),
            ));
        }
    };

    match outcome {
        Ok(value) => CallToolResult::from_json(&value).map_err(|err| {
            (
                JSONRPC_INTERNAL_ERROR,
                format!("Internal error serializing tool output: {err}"),
            )
        }),
        Err(ToolCallFailure::JsonRpc(code, msg)) => Err((code, msg)),
        Err(ToolCallFailure::Tool(err)) => Ok(CallToolResult::error(err.to_string())),
    }
}

fn is_ai_tool_name(name: &str) -> bool {
    matches!(
        name,
        "query_by_bbox"
            | "query_by_kind"
            | "get_failing_verifications"
            | "query_cost_rate"
            | "query_code_thresholds"
            | "propose_commands"
            | "propose_rehost_orphan"
            | "propose_conflict_resolution"
    )
}

fn is_mutating_ai_tool_name(name: &str) -> bool {
    matches!(
        name,
        "propose_commands" | "propose_rehost_orphan" | "propose_conflict_resolution"
    )
}

fn dispatch_ai_tool(
    name: &str,
    arguments: Value,
    state: &mut McpServerState,
) -> Result<Value, ToolCallFailure> {
    if is_mutating_ai_tool_name(name) {
        require_mcp_perm(state.allow.edit, "edit", name)?;
        if state.auto_commit {
            require_mcp_perm(state.allow.save, "save", name)?;
        }
    }

    let tagged = json!({ "tool": name, "args": arguments });
    let call = parse_tool_call_json(&sonic_rs::to_string(&tagged)?)?;
    let router = McpRouter::new();

    if call.is_read_only() {
        let ctx = McpContext::new(
            &state.bus,
            &state.pipeline,
            &state.rate_book,
            &state.project.region,
        );
        return Ok(router.dispatch_read(&call, &ctx)?);
    }

    require_mcp_perm(state.allow.edit, "edit", name)?;
    if state.auto_commit {
        require_mcp_perm(state.allow.save, "save", name)?;
    }

    let group_id = {
        let ctx = McpContext::new(
            &state.bus,
            &state.pipeline,
            &state.rate_book,
            &state.project.region,
        );
        router.stage_proposal(call, &mut state.session, &ctx)?
    };
    let preview = state
        .session
        .groups()
        .iter()
        .find(|g| g.id == group_id)
        .cloned()
        .ok_or(AiError::GroupNotFound(group_id))?;

    if !state.auto_commit {
        return Ok(json!({
            "tool": name,
            "committed": false,
            "auto_committed": false,
            "preview": preview,
        }));
    }

    state.ensure_mutable_container()?;
    state.session.accept_group(group_id)?;
    let record = state.commit_accepted_groups(None)?;

    Ok(json!({
        "tool": name,
        "committed": true,
        "auto_committed": true,
        "revision": state.bus.graph().revision().get(),
        "root_hash": state.bus.graph().root_hash().to_hex(),
        "node_count": state.bus.graph().nodes().len(),
        "preview": preview,
        "record": record,
    }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyArgs {}

fn tool_pig_project_info(arguments: Value, state: &McpServerState) -> Result<Value, CliError> {
    let _: EmptyArgs = serde_json::from_value(arguments)?;
    Ok(json!({
        "tool": "pig_project_info",
        "project_path": state.project_path.as_ref().map(|p| p.display().to_string()),
        "name": state.project.name,
        "container": state.project.container.id.canonical_code(),
        "cde_state": state.project.container.state.to_string(),
        "suitability": state.project.container.suitability.to_string(),
        "container_revision": state.project.container.revision,
        "revision": state.bus.graph().revision().get(),
        "root_hash": state.bus.graph().root_hash().to_hex(),
        "node_count": state.bus.graph().nodes().len(),
        "region": state.project.region,
        "rate_pack": state.project.rate_pack,
        "jurisdiction": state.project.jurisdiction,
        "history_len": state.bus.history().len(),
        "staged_groups": state.session.groups(),
    }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ReviewDecision {
    Accept,
    Reject,
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PigApplyReviewArgs {
    group_id: Option<u64>,
    decision: Option<ReviewDecision>,
    #[serde(default = "default_true")]
    commit: bool,
    actor: Option<String>,
}

fn tool_pig_apply_review(
    arguments: Value,
    state: &mut McpServerState,
) -> Result<Value, ToolCallFailure> {
    require_mcp_perm(state.allow.edit, "edit", "pig_apply_review")?;
    let args: PigApplyReviewArgs = serde_json::from_value(arguments)?;
    if args.commit {
        require_mcp_perm(state.allow.save, "save", "pig_apply_review")?;
    }
    if args.group_id.is_some() != args.decision.is_some() {
        return Err(ToolCallFailure::Tool(CliError::Usage(
            "pig_apply_review requires both 'group_id' and 'decision' when deciding a group"
                .to_owned(),
        )));
    }

    if let Some(custom) = args.actor.as_deref()
        && custom.trim().is_empty()
    {
        return Err(ToolCallFailure::Tool(CliError::Usage(
            "actor must not be empty".to_owned(),
        )));
    }

    if let (Some(group_id), Some(decision)) = (args.group_id, args.decision) {
        match decision {
            ReviewDecision::Accept => state.session.accept_group(group_id)?,
            ReviewDecision::Reject => state.session.reject_group(group_id)?,
        }
    }

    let has_accepted = state
        .session
        .groups()
        .iter()
        .any(|g| g.status == aecr_ai::DiffReviewStatus::Accepted);

    let committed_record = if args.commit && has_accepted {
        state.commit_accepted_groups(args.actor.as_deref())?
    } else {
        None
    };

    Ok(json!({
        "tool": "pig_apply_review",
        "group_id": args.group_id,
        "decision": args.decision,
        "committed": committed_record.is_some(),
        "revision": state.bus.graph().revision().get(),
        "root_hash": state.bus.graph().root_hash().to_hex(),
        "node_count": state.bus.graph().nodes().len(),
        "pending_groups": state.session.groups().len(),
        "record": committed_record,
    }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CodesEvaluateArgs {
    input: BuildingComplianceInput,
    jurisdiction: Option<JurisdictionId>,
    rule_pack: Option<String>,
}

#[derive(Debug, Serialize)]
struct CodesToolOutput {
    tool: &'static str,
    verification_state: VerificationState,
    #[serde(flatten)]
    report: ComplianceReport,
}

fn tool_codes_evaluate(arguments: Value, state: &McpServerState) -> Result<Value, ToolCallFailure> {
    let args: CodesEvaluateArgs = serde_json::from_value(arguments)?;
    let mut input = args.input;
    if let Some(jurisdiction) = args.jurisdiction {
        input.jurisdiction = jurisdiction;
    }
    let pack = match args.rule_pack.as_deref() {
        Some(spec) => {
            let resolved = resolve_mcp_pack_spec(
                spec,
                StatutoryRulePack::builtin_ids(),
                state,
                "codes_evaluate",
            )?;
            load_rule_pack(&resolved)?
        }
        None => StatutoryRulePack::builtin(input.jurisdiction.as_str())?,
    };
    let report = ComplianceEngine::evaluate(&input, &pack)?;
    let output = CodesToolOutput {
        tool: "codes_evaluate",
        verification_state: report.verification_state(),
        report,
    };
    Ok(serde_json::to_value(output)?)
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct CostCompileBoqArgs {
    region: Option<RegionCode>,
    rate_pack: Option<String>,
    elements: Option<Vec<ElementInput>>,
    project_name: Option<String>,
}

#[derive(Debug, Serialize)]
struct BoqToolOutput {
    tool: &'static str,
    total_formatted: String,
    #[serde(flatten)]
    document: BoqDocument,
}

fn tool_cost_compile_boq(
    arguments: Value,
    state: &McpServerState,
) -> Result<Value, ToolCallFailure> {
    let args: CostCompileBoqArgs = serde_json::from_value(arguments)?;
    let region = args.region.unwrap_or_else(|| state.project.region.clone());
    let rate_book = match args.rate_pack.as_deref() {
        Some(spec) => {
            let resolved = resolve_mcp_pack_spec(
                spec,
                RateBook::builtin_pack_ids(),
                state,
                "cost_compile_boq",
            )?;
            load_rate_book(&resolved)?
        }
        None => state.rate_book.clone(),
    };
    let project_name = match args.project_name.as_deref() {
        Some(name) if !name.trim().is_empty() => name,
        Some(_) => {
            return Err(ToolCallFailure::Tool(CliError::Usage(
                "project_name must not be empty".to_owned(),
            )));
        }
        None => state.project.name.as_str(),
    };
    let elements = match args.elements {
        Some(list) => list,
        None => extract_box_elements(state.bus.graph().nodes().values(), &rate_book)?,
    };
    let compiler = BoqCompiler::new(rate_book, region);
    let document = compiler.compile(project_name, &elements)?;
    let output = BoqToolOutput {
        tool: "cost_compile_boq",
        total_formatted: document.total_formatted(),
        document,
    };
    Ok(serde_json::to_value(output)?)
}
