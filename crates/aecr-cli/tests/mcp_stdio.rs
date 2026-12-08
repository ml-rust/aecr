//! Integration tests for the `aecr-cli` JSON-RPC 2.0 MCP stdio server.

use std::io::{Cursor, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use aecr_cli::cli::PermissionSet;
use aecr_cli::mcp::{McpServerState, run_mcp_stdio};
use aecr_cli::project::{DEFAULT_RATE_PACK, ProjectFile};
use aecr_codes::JurisdictionId;
use aecr_cost::RegionCode;
use aecr_pig::{Command, ContentHash, ElementGuid, NodeId, NodeKind, NodePayload, PigNode};
use aecr_sync::ContainerId;
use serde_json::{Value, json};

type TestError = Box<dyn std::error::Error + Send + Sync>;
type TestResult<T = ()> = Result<T, TestError>;

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    fn create(label: &str) -> TestResult<Self> {
        let seq = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "aecr_mcp_test_{label}_{}_{ns}_{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir)?;
        Ok(Self { path: dir })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn parse_tool_text_json(resp: &Value) -> TestResult<(bool, Value)> {
    let result = resp
        .get("result")
        .ok_or_else(|| format!("missing result in response: {resp}"))?;
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .ok_or("missing isError boolean")?;
    let text = result
        .pointer("/content/0/text")
        .and_then(Value::as_str)
        .ok_or("missing content[0].text")?;
    let payload = serde_json::from_str::<Value>(text)?;
    Ok((is_error, payload))
}

fn sample_slab_command(id: u64, seed: &[u8]) -> Command {
    Command::UpsertNode {
        node: PigNode {
            id: NodeId(id),
            guid: ElementGuid::from_seed(seed),
            name: format!("slab-{id}"),
            kind: NodeKind::SolidFeature,
            inputs: Vec::new(),
            anchors: Vec::new(),
            payload: NodePayload::BoxSolid {
                origin: [0.0, 0.0, 0.0],
                size: [5.0, 4.0, 0.2],
            },
            content_hash: ContentHash::ZERO,
        },
    }
}

#[test]
fn in_memory_mcp_stdio_script_covers_all_tools_errors_and_aecr_reload_parity() -> TestResult {
    let tmp = TempTestDir::create("in_memory")?;
    let project_path = tmp.path().join("project.aecr");
    let container_id = ContainerId::parse("PRJ1-ARC-ZZ-01-M3-A-0001")?;
    let initial_project = ProjectFile::new_default(
        "MCP Script Tower",
        container_id,
        RegionCode::default_region(),
        DEFAULT_RATE_PACK,
        JurisdictionId::iso_baseline(),
    );
    initial_project.save(&project_path)?;
    let initial_bytes = std::fs::read(&project_path)?;

    let propose_cmd = sample_slab_command(1, b"mcp-script-slab-1");
    let compliance_input = json!({
        "project_name": "MCP Script Tower",
        "jurisdiction": "iso-baseline",
        "local_authority": "default",
        "purpose_group": "Office",
        "topmost_occupied_floor_m": 12.0,
        "sprinklered": false,
        "has_fire_lift": false,
        "has_dry_riser": false,
        "has_wet_riser": false,
        "compartments": [],
        "escape_routes": [],
        "staircases": [
            { "element_id": "ST-1", "node_id": null, "global_id": null, "clear_width_mm": 1150.0 },
            { "element_id": "ST-2", "node_id": null, "global_id": null, "clear_width_mm": 1150.0 }
        ],
        "doors": [],
        "corridors": [],
        "ramps": [],
        "accessible_toilets": [],
        "habitable_rooms": []
    });

    let requests = vec![
        "{not-valid-json".to_owned(),
        serde_json::to_string(&json!({
            "jsonrpc": "1.0",
            "id": 0,
            "method": "ping"
        }))?,
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "unknown/method"
        }))?,
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "nonexistent_tool", "arguments": {} }
        }))?,
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "test-client", "version": "0.1.0" }
            }
        }))?,
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))?,
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "ping"
        }))?,
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/list"
        }))?,
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "query_cost_rate",
                "arguments": { "rate_code": "ISO-CONC-C25", "region": "DEFAULT" }
            }
        }))?,
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "query_code_thresholds",
                "arguments": { "jurisdiction": "my-sarawak-sbo", "purpose_group": "Office" }
            }
        }))?,
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "tools/call",
            "params": {
                "name": "propose_commands",
                "arguments": {
                    "group_label": "stage-slab-1",
                    "commands": [propose_cmd]
                }
            }
        }))?,
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {
                "name": "pig_project_info",
                "arguments": {}
            }
        }))?,
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "pig_apply_review",
                "arguments": { "group_id": 1, "decision": "accept", "commit": true }
            }
        }))?,
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {
                "name": "query_by_bbox",
                "arguments": { "min": [0.0, 0.0, 0.0], "max": [10.0, 10.0, 1.0], "limit": 10 }
            }
        }))?,
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": {
                "name": "cost_compile_boq",
                "arguments": {}
            }
        }))?,
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "tools/call",
            "params": {
                "name": "codes_evaluate",
                "arguments": { "input": compliance_input }
            }
        }))?,
    ];

    let script = format!("{}\n", requests.join("\n"));
    let mut output_bytes = Vec::new();
    let mut state = McpServerState::load_or_default(Some(&project_path), "mcp-tester", false)?;
    run_mcp_stdio(
        Cursor::new(script.as_bytes()),
        &mut output_bytes,
        &mut state,
    )?;

    let output_text = String::from_utf8(output_bytes)?;
    let responses: Vec<Value> = output_text
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<Vec<_>, _>>()?;

    // 15 responses for 16 lines because notifications/initialized must emit zero lines.
    assert_eq!(responses.len(), 15);

    assert_eq!(
        responses[0].pointer("/error/code").and_then(Value::as_i64),
        Some(-32700)
    );
    assert_eq!(
        responses[1].pointer("/error/code").and_then(Value::as_i64),
        Some(-32600)
    );
    assert_eq!(
        responses[2].pointer("/error/code").and_then(Value::as_i64),
        Some(-32601)
    );
    assert_eq!(
        responses[3].pointer("/error/code").and_then(Value::as_i64),
        Some(-32602)
    );

    assert_eq!(
        responses[4]
            .pointer("/result/protocolVersion")
            .and_then(Value::as_str),
        Some("2024-11-05")
    );
    assert_eq!(
        responses[4]
            .pointer("/result/capabilities/tools/listChanged")
            .and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(responses[5].get("id").and_then(Value::as_i64), Some(4));
    assert_eq!(responses[5].get("result"), Some(&json!({})));

    let tools = responses[6]
        .pointer("/result/tools")
        .and_then(Value::as_array)
        .ok_or("missing tools array")?;
    assert_eq!(tools.len(), 12);
    for expected in [
        "query_by_bbox",
        "query_by_kind",
        "get_failing_verifications",
        "query_cost_rate",
        "query_code_thresholds",
        "propose_commands",
        "propose_rehost_orphan",
        "propose_conflict_resolution",
        "pig_project_info",
        "pig_apply_review",
        "codes_evaluate",
        "cost_compile_boq",
    ] {
        assert!(
            tools
                .iter()
                .any(|tool| tool.get("name").and_then(Value::as_str) == Some(expected)),
            "missing tool {expected}"
        );
    }

    let (err_rate, rate_payload) = parse_tool_text_json(&responses[7])?;
    assert!(!err_rate);
    assert_eq!(
        rate_payload.get("rate_minor").and_then(Value::as_i64),
        Some(14_500)
    );

    let (err_code_thr, code_thr_payload) = parse_tool_text_json(&responses[8])?;
    assert!(!err_code_thr);
    assert_eq!(
        code_thr_payload
            .pointer("/habitable/min_ceiling_height_mm")
            .and_then(Value::as_f64),
        Some(2750.0)
    );

    let (err_propose, propose_payload) = parse_tool_text_json(&responses[9])?;
    assert!(!err_propose);
    assert_eq!(
        propose_payload.get("committed").and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        propose_payload
            .pointer("/preview/estimated_cost_delta_minor")
            .and_then(Value::as_i64),
        Some(58_000)
    );

    let (err_info, info_payload) = parse_tool_text_json(&responses[10])?;
    assert!(!err_info);
    assert_eq!(
        info_payload.get("node_count").and_then(Value::as_u64),
        Some(0)
    );
    assert_eq!(
        info_payload
            .get("staged_groups")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1)
    );

    let (err_review, review_payload) = parse_tool_text_json(&responses[11])?;
    assert!(!err_review);
    assert_eq!(
        review_payload.get("committed").and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        review_payload.get("revision").and_then(Value::as_u64),
        Some(1)
    );
    assert_eq!(
        review_payload.get("node_count").and_then(Value::as_u64),
        Some(1)
    );

    let (err_bbox, bbox_payload) = parse_tool_text_json(&responses[12])?;
    assert!(!err_bbox);
    assert_eq!(
        bbox_payload.get("returned").and_then(Value::as_u64),
        Some(1)
    );

    let (err_boq, boq_payload) = parse_tool_text_json(&responses[13])?;
    assert!(!err_boq);
    assert_eq!(
        boq_payload.get("total_minor").and_then(Value::as_i64),
        Some(58_000)
    );
    assert_eq!(
        boq_payload.get("total_formatted").and_then(Value::as_str),
        Some("580.00")
    );

    let (err_codes, codes_payload) = parse_tool_text_json(&responses[14])?;
    assert!(!err_codes);
    assert_eq!(
        codes_payload
            .get("verification_state")
            .and_then(Value::as_str),
        Some("FreshPass")
    );
    assert_eq!(
        codes_payload
            .pointer("/summary/failed")
            .and_then(Value::as_u64),
        Some(0)
    );

    // Reload .aecr from disk and check root hash and replay parity with live server state.
    assert_ne!(std::fs::read(&project_path)?, initial_bytes);
    let reloaded = ProjectFile::load(&project_path)?;
    assert_eq!(reloaded.snapshot.revision, state.bus().graph().revision());
    assert_eq!(reloaded.snapshot.root_hash, state.bus().graph().root_hash());
    assert_eq!(reloaded.history.len(), 1);
    let replayed = reloaded.to_command_bus()?;
    assert_eq!(
        replayed.graph().root_hash(),
        state.bus().graph().root_hash()
    );

    Ok(())
}

#[test]
fn subprocess_mcp_stdio_pipe_roundtrips_json_rpc_requests() -> TestResult {
    let bin_path = option_env!("CARGO_BIN_EXE_aecr")
        .or(option_env!("CARGO_BIN_EXE_aecr-cli"))
        .ok_or("missing CARGO_BIN_EXE_aecr or CARGO_BIN_EXE_aecr-cli")?;

    let tmp = TempTestDir::create("subproc")?;
    let project_path = tmp.path().join("subproc.aecr");
    let container_id = ContainerId::parse("PRJ2-ARC-ZZ-01-M3-A-0002")?;
    let initial_project = ProjectFile::new_default(
        "Subprocess MCP Tower",
        container_id,
        RegionCode::default_region(),
        DEFAULT_RATE_PACK,
        JurisdictionId::iso_baseline(),
    );
    initial_project.save(&project_path)?;

    let mut child = ProcessCommand::new(bin_path)
        .arg("mcp-stdio")
        .arg("--project")
        .arg(&project_path)
        .arg("--actor")
        .arg("subproc-agent")
        .arg("--auto-commit")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    let mut stdin = child.stdin.take().ok_or("missing child stdin")?;
    let lines = [
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize"
        }))?,
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))?,
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list"
        }))?,
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "propose_commands",
                "arguments": {
                    "group_label": "auto-commit-slab",
                    "commands": [sample_slab_command(7, b"subproc-slab-7")]
                }
            }
        }))?,
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "query_by_bbox",
                "arguments": { "min": [0.0, 0.0, 0.0], "max": [10.0, 10.0, 1.0], "limit": 5 }
            }
        }))?,
    ];
    for line in &lines {
        writeln!(stdin, "{line}")?;
    }
    stdin.flush()?;
    drop(stdin);

    let output = child.wait_with_output()?;
    assert!(
        output.status.success(),
        "aecr mcp-stdio exited with {:?}, stderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());

    let stdout_text = String::from_utf8(output.stdout)?;
    let responses: Vec<Value> = stdout_text
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(responses.len(), 4);

    assert_eq!(
        responses[0]
            .pointer("/result/protocolVersion")
            .and_then(Value::as_str),
        Some("2024-11-05")
    );
    assert_eq!(
        responses[1]
            .pointer("/result/tools")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(12)
    );
    let (err_propose, propose_payload) = parse_tool_text_json(&responses[2])?;
    assert!(!err_propose);
    assert_eq!(
        propose_payload.get("committed").and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        propose_payload
            .get("auto_committed")
            .and_then(Value::as_bool),
        Some(true)
    );

    let (err_bbox, bbox_payload) = parse_tool_text_json(&responses[3])?;
    assert!(!err_bbox);
    assert_eq!(
        bbox_payload.get("returned").and_then(Value::as_u64),
        Some(1)
    );

    let reloaded = ProjectFile::load(&project_path)?;
    assert_eq!(reloaded.snapshot.nodes.len(), 1);
    assert_eq!(reloaded.history.len(), 1);
    assert_eq!(reloaded.history[0].actor.as_str(), "subproc-agent");

    Ok(())
}

#[test]
fn mcp_stdio_enforces_root_confinement_and_allow_permissions() -> TestResult {
    let ws = TempTestDir::create("mcp_scope_ws")?;
    let outside = TempTestDir::create("mcp_scope_outside")?;

    let project_path = ws.path().join("scoped.aecr");
    let container_id = ContainerId::parse("PRJ3-ARC-ZZ-01-M3-A-0003")?;
    let initial_project = ProjectFile::new_default(
        "Scoped MCP Project",
        container_id.clone(),
        RegionCode::default_region(),
        DEFAULT_RATE_PACK,
        JurisdictionId::iso_baseline(),
    );
    initial_project.save(&project_path)?;
    let initial_bytes = std::fs::read(&project_path)?;

    // Project referencing an escaping rate_pack outside --root must be rejected on load
    let escaped_pack = outside.path().join("outside_rates");
    std::fs::write(&escaped_pack, "{}")?;
    let evil_project_path = ws.path().join("evil.aecr");
    let evil_project = ProjectFile::new_default(
        "Evil MCP Project",
        container_id,
        RegionCode::default_region(),
        escaped_pack.to_string_lossy().into_owned(),
        JurisdictionId::iso_baseline(),
    );
    evil_project.save(&evil_project_path)?;
    let load_escaped = McpServerState::load_or_default_scoped(
        Some(&evil_project_path),
        "mcp-tester",
        false,
        Some(ws.path()),
        PermissionSet::parse("read")?,
    );
    assert!(load_escaped.is_err());

    // Loading a project outside --root must be rejected
    let outside_proj = outside.path().join("outside.aecr");
    initial_project.save(&outside_proj)?;
    let load_outside = McpServerState::load_or_default_scoped(
        Some(&outside_proj),
        "mcp-tester",
        false,
        Some(ws.path()),
        PermissionSet::parse("read")?,
    );
    assert!(load_outside.is_err());

    // Read-only (--allow read) allows read tools, blocks mutations and pack escapes with JSON-RPC error
    let propose_cmd = sample_slab_command(11, b"mcp-readonly-denied");
    let compliance_input = json!({
        "project_name": "Scoped MCP Project",
        "jurisdiction": "iso-baseline",
        "local_authority": "default",
        "purpose_group": "Office",
        "topmost_occupied_floor_m": 12.0,
        "sprinklered": false,
        "has_fire_lift": false,
        "has_dry_riser": false,
        "has_wet_riser": false,
        "compartments": [],
        "escape_routes": [],
        "staircases": [
            { "element_id": "ST-1", "node_id": null, "global_id": null, "clear_width_mm": 1150.0 },
            { "element_id": "ST-2", "node_id": null, "global_id": null, "clear_width_mm": 1150.0 }
        ],
        "doors": [],
        "corridors": [],
        "ramps": [],
        "accessible_toilets": [],
        "habitable_rooms": []
    });

    let ro_requests = [
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "query_cost_rate",
                "arguments": { "rate_code": "ISO-CONC-C25", "region": "DEFAULT" }
            }
        }))?,
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "propose_commands",
                "arguments": {
                    "group_label": "blocked-write",
                    "commands": [propose_cmd.clone()]
                }
            }
        }))?,
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "pig_apply_review",
                "arguments": { "commit": true }
            }
        }))?,
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "codes_evaluate",
                "arguments": {
                    "input": compliance_input,
                    "rule_pack": "../outside_rules.json"
                }
            }
        }))?,
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "cost_compile_boq",
                "arguments": {
                    "rate_pack": "../outside_rates"
                }
            }
        }))?,
    ];
    let mut ro_state = McpServerState::load_or_default_scoped(
        Some(&project_path),
        "mcp-tester",
        false,
        Some(ws.path()),
        PermissionSet::parse("read")?,
    )?;
    let mut ro_out = Vec::new();
    run_mcp_stdio(
        Cursor::new(format!("{}\n", ro_requests.join("\n")).as_bytes()),
        &mut ro_out,
        &mut ro_state,
    )?;
    let ro_responses: Vec<Value> = String::from_utf8(ro_out)?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(ro_responses.len(), 5);
    let (err_q, _) = parse_tool_text_json(&ro_responses[0])?;
    assert!(!err_q);
    for denied in &ro_responses[1..] {
        assert_eq!(
            denied.pointer("/error/code").and_then(Value::as_i64),
            Some(-32001),
            "expected JSON-RPC -32001 error, got {denied}"
        );
    }
    assert!(ro_state.session().groups().is_empty());
    assert_eq!(std::fs::read(&project_path)?, initial_bytes);

    // --allow read,edit permits staging and non-committing review, but blocks commit=true save
    let edit_requests = [
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "propose_commands",
                "arguments": {
                    "group_label": "staged-only",
                    "commands": [propose_cmd]
                }
            }
        }))?,
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {
                "name": "pig_apply_review",
                "arguments": { "group_id": 1, "decision": "accept", "commit": true }
            }
        }))?,
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": {
                "name": "pig_apply_review",
                "arguments": { "group_id": 1, "decision": "accept", "commit": false }
            }
        }))?,
    ];
    let mut edit_state = McpServerState::load_or_default_scoped(
        Some(&project_path),
        "mcp-tester",
        false,
        Some(ws.path()),
        PermissionSet::parse("read,edit")?,
    )?;
    let mut edit_out = Vec::new();
    run_mcp_stdio(
        Cursor::new(format!("{}\n", edit_requests.join("\n")).as_bytes()),
        &mut edit_out,
        &mut edit_state,
    )?;
    let edit_responses: Vec<Value> = String::from_utf8(edit_out)?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(edit_responses.len(), 3);
    let (err_stage, stage_payload) = parse_tool_text_json(&edit_responses[0])?;
    assert!(!err_stage);
    assert_eq!(
        stage_payload.get("committed").and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        edit_responses[1]
            .pointer("/error/code")
            .and_then(Value::as_i64),
        Some(-32001)
    );
    let (err_review_no_commit, review_no_commit) = parse_tool_text_json(&edit_responses[2])?;
    assert!(!err_review_no_commit);
    assert_eq!(
        review_no_commit.get("committed").and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(std::fs::read(&project_path)?, initial_bytes);

    Ok(())
}
