//! Headless integration tests for `aecr-axp` LLM client hardening, SSRF URL guard,
//! `is_loopback_host` IPv6 handling, System-1 intent gating, least-privilege workers,
//! deterministic context compaction, zero-`unsafe` versioned `rkyv` persistence +
//! quarantine, and end-to-end `AssistantHarness` orchestration over local mock HTTP.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use aecr_axp::{
    AEC_CAPABILITY_NAMES, ANALYST_AND_COORDINATION_CAPABILITIES, ActivityBus, ActivityPhase,
    AecAxpHost, AecrAxpError, AssistantHarness, AssistantStreamEvent, BimSessionEngine,
    COST_AND_SCHEDULE_CAPABILITIES, ChatTurn, ContextBudgetStatus, LlmConfig, LlmProviderPreset,
    LlmUsage, MAX_LLM_RESPONSE_BYTES, MODELER_CAPABILITIES, NarrativeMemory,
    PERSISTED_SESSION_VERSION, PersistedSession, PersistedTurn, PinnedFacts, SESSION_MAGIC,
    SessionMemory, TurnIntent, WorkerKind, axp_meta_tools_schema, build_blackboard_context,
    capability_to_openai_name, classify_turn_intent, compact_session_memory, estimate_tokens,
    is_loopback_host, load_persisted_session_rkyv, openai_to_capability_name,
    project_capabilities_to_openai_tools, save_persisted_session_rkyv,
    select_direct_tools_for_prompt, send_chat_completion, test_connection, validate_base_url,
};
use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use serde_json::{Value, json};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn validate_base_url_enforces_ssrf_matrix() -> TestResult {
    // Accepted HTTPS remote and HTTP loopback endpoints
    assert_eq!(
        validate_base_url("https://api.openai.com/v1")?.as_str(),
        "https://api.openai.com/v1"
    );
    assert_eq!(
        validate_base_url("https://api.openai.com/v1/")?.as_str(),
        "https://api.openai.com/v1"
    );
    assert_eq!(
        validate_base_url("https://ollama.com/v1")?.as_str(),
        "https://ollama.com/v1"
    );
    assert_eq!(
        validate_base_url("http://127.0.0.1:8080/v1")?.as_str(),
        "http://127.0.0.1:8080/v1"
    );
    assert_eq!(
        validate_base_url("http://localhost:11434/v1")?.as_str(),
        "http://localhost:11434/v1"
    );
    assert_eq!(
        validate_base_url("http://LOCALHOST:11434/v1")?.as_str(),
        "http://localhost:11434/v1"
    );
    assert_eq!(
        validate_base_url("http://[::1]:11434/v1")?.as_str(),
        "http://[::1]:11434/v1"
    );

    // Rejected SSRF, credentialed, query/fragment, malformed, and non-HTTP(S) URLs
    for bad in [
        "",
        "   ",
        "not-a-url",
        "http://example.com/v1",
        "http://169.254.169.254/latest/meta-data",
        "http://0.0.0.0:8080/v1",
        "https://user:pass@api.openai.com/v1",
        "https://user@api.openai.com/v1",
        "https://:secret@api.openai.com/v1",
        "https://api.openai.com/v1?token=leak",
        "http://127.0.0.1:8080/v1#frag",
        "file:///etc/passwd",
        "ftp://api.openai.com/v1",
    ] {
        assert!(
            validate_base_url(bad).is_err(),
            "expected validate_base_url to reject `{bad}`"
        );
    }

    Ok(())
}

#[test]
fn loopback_host_handles_ipv6_unbracketed_and_rejects_malformed() {
    assert!(is_loopback_host("::1"));
    assert!(is_loopback_host("  ::1  "));
    assert!(is_loopback_host("[::1]"));
    assert!(is_loopback_host("[::1]:4100"));
    assert!(is_loopback_host("127.0.0.1"));
    assert!(is_loopback_host("127.0.0.1:4100"));
    assert!(is_loopback_host("localhost"));
    assert!(is_loopback_host("LOCALHOST:8080"));

    assert!(!is_loopback_host(""));
    assert!(!is_loopback_host("::1:8080"));
    assert!(!is_loopback_host("[::1]:abc"));
    assert!(!is_loopback_host("[::1]extra"));
    assert!(!is_loopback_host("evil.example.com:4100"));
}

#[test]
fn redacted_secret_and_llm_config_env_disk_roundtrip() -> TestResult {
    use aecr_axp::RedactedSecret;

    let secret = RedactedSecret::new("sk-live-secret-998877");
    assert_eq!(format!("{secret}"), "[REDACTED]");
    assert_eq!(format!("{secret:?}"), "[REDACTED]");
    assert_eq!(secret.expose(), "sk-live-secret-998877");

    let mut cfg = LlmConfig::from_preset(LlmProviderPreset::OpenAi);
    cfg.api_key = Some(secret);
    let dump = format!("{cfg:?}");
    assert!(!dump.contains("sk-live-secret-998877"));
    assert!(dump.contains("[REDACTED]"));
    assert_eq!(LlmProviderPreset::BlazrLocal.label(), "Blazr (Local)");
    assert_eq!(LlmProviderPreset::OllamaCloud.label(), "Ollama Cloud");

    // Env-sourced API keys must never be persisted to disk.
    let mut env_map = BTreeMap::new();
    env_map.insert("OLLAMA_API_KEY".to_owned(), "ollama-env-key".to_owned());
    env_map.insert(
        "AECR_LLM_ALLOW_CAMERA_CONTROL".to_owned(),
        "false".to_owned(),
    );
    let env_cfg = LlmConfig::from_env_lookup(|k| env_map.get(k).cloned());
    assert_eq!(env_cfg.preset, LlmProviderPreset::OllamaCloud);
    assert!(env_cfg.api_key_from_env);
    assert!(!env_cfg.allow_camera_control);

    let dir = tempfile::tempdir()?;
    let env_path = dir.path().join("nested").join("assistant-env.json");
    env_cfg.save_to_disk(&env_path)?;
    let raw_env = std::fs::read_to_string(&env_path)?;
    assert!(!raw_env.contains("ollama-env-key"));
    let loaded_env = LlmConfig::load_from_disk(&env_path)?;
    assert!(loaded_env.api_key.is_none());
    assert!(!loaded_env.allow_camera_control);

    // User-configured API key round-trips cleanly with 0600 mode on Unix.
    let mut user_cfg = LlmConfig::from_preset(LlmProviderPreset::OllamaCloud);
    user_cfg.api_key = Some(RedactedSecret::new("user-saved-secret"));
    let user_path = dir.path().join("assistant-user.json");
    user_cfg.save_to_disk(&user_path)?;
    let loaded_user = LlmConfig::load_from_disk(&user_path)?;
    assert_eq!(loaded_user, user_cfg);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&user_path)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    Ok(())
}

#[test]
fn intent_gate_tool_projection_and_worker_least_privilege() -> TestResult {
    // 1. System-1 TurnIntent classification (English, Bahasa Malaysia, and false-positive guards)
    assert_eq!(
        classify_turn_intent("I want to design an office building. Can you help me?"),
        TurnIntent::ConsultOnly
    );
    assert_eq!(
        classify_turn_intent("What concrete grade is best?"),
        TurnIntent::ConsultOnly
    );
    assert_eq!(
        classify_turn_intent("Whole building setup in 2026"),
        TurnIntent::ConsultOnly
    );
    assert_eq!(
        classify_turn_intent("Check model clashes and code compliance"),
        TurnIntent::AnalyzeReadOnly
    );
    assert_eq!(
        classify_turn_intent("Semak pelanggaran dan kos projek"),
        TurnIntent::AnalyzeReadOnly
    );
    assert_eq!(
        classify_turn_intent("Add a 4.5 m partition wall at [4, 2, 0]"),
        TurnIntent::ExecuteWrite
    );
    assert_eq!(
        classify_turn_intent("Sounds good, go ahead!"),
        TurnIntent::ExecuteWrite
    );
    assert_eq!(
        classify_turn_intent("Ya, teruskan"),
        TurnIntent::ExecuteWrite
    );

    // 2. Capability naming and meta-tool exclusion of approve_job
    assert_eq!(
        capability_to_openai_name("aec.place_family"),
        "aec_place_family"
    );
    assert_eq!(
        openai_to_capability_name("aec_place_family"),
        Some("aec.place_family")
    );
    assert_eq!(
        openai_to_capability_name("aec_stage_spatial_diff_commit"),
        None
    );

    let meta = axp_meta_tools_schema();
    assert_eq!(meta.len(), 5);
    assert!(
        !meta
            .iter()
            .any(|t| t.pointer("/function/name").and_then(Value::as_str) == Some("approve_job"))
    );

    // 3. Direct tool projection strips destructive commit unless explicitly allowed
    let engine = Arc::new(BimSessionEngine::new_seeded_demo());
    let host = AecAxpHost::new(engine)?;
    let tmp = tempfile::tempdir()?;
    let (sid, _tok) = host.open_session(tmp.path(), None)?;

    let safe_tools = project_capabilities_to_openai_tools(
        &host,
        &sid,
        &[
            "aec.place_family",
            "aec.stage_spatial_diff_commit",
            "aec.audit_model",
        ],
        false,
    )?;
    assert_eq!(safe_tools.len(), 2);

    let explicit_tools = project_capabilities_to_openai_tools(
        &host,
        &sid,
        &["aec.place_family", "aec.stage_spatial_diff_commit"],
        true,
    )?;
    assert_eq!(explicit_tools.len(), 2);

    // 4. Blackboard context contains live project & verification snapshots
    let blackboard = build_blackboard_context(&host, &sid);
    assert!(blackboard.contains("state://project/summary"));
    assert!(blackboard.contains("Meridian Office"));

    // 5. Intent-selected direct tools always stay within 5..=7 and omit destructive commit
    for prompt in [
        "Place a wall",
        "Audit clashes and sewerage hydraulics",
        "Export BOQ CSV and check schedule",
        "Render isometric still and plan view",
    ] {
        let selected = select_direct_tools_for_prompt(prompt);
        assert!((5..=7).contains(&selected.len()));
        assert!(!selected.contains(&"aec.stage_spatial_diff_commit"));
    }

    // 6. Three WorkerKinds cover all 22 non-destructive capabilities and enforce least privilege
    let union: BTreeSet<&str> = MODELER_CAPABILITIES
        .iter()
        .chain(ANALYST_AND_COORDINATION_CAPABILITIES.iter())
        .chain(COST_AND_SCHEDULE_CAPABILITIES.iter())
        .copied()
        .collect();
    assert_eq!(union.len(), AEC_CAPABILITY_NAMES.len() - 1);
    assert!(!union.contains("aec.stage_spatial_diff_commit"));

    assert!(!COST_AND_SCHEDULE_CAPABILITIES.contains(&"aec.place_family"));
    assert!(!ANALYST_AND_COORDINATION_CAPABILITIES.contains(&"aec.place_family"));
    assert!(!MODELER_CAPABILITIES.contains(&"aec.export_boq_csv"));

    // Runtime child session attenuation check
    let (child_sid, _tier, _child_tok) =
        host.delegate_child_session(&sid, WorkerKind::CostAndSchedule.capabilities(), Some(60))?;
    let child_idx = host.find_tools(&child_sid, None, Some("aec"), Some(50))?;
    let child_names: BTreeSet<&str> = child_idx.entries.iter().map(|e| e.name.as_str()).collect();
    assert!(child_names.contains("aec.get_cost_summary"));
    assert!(!child_names.contains("aec.place_family"));
    let _ = host.close(&sid)?;

    Ok(())
}

#[test]
fn session_memory_compaction_reduces_80_to_55_preserving_pinned_facts() {
    assert_eq!(estimate_tokens(""), 0);
    assert!(estimate_tokens("Add a 4.5 m wall on Level 01") > 5);

    let mut memory = SessionMemory {
        pinned: PinnedFacts {
            revision_tag: "rev-9-d0".to_owned(),
            active_level: Some("Level 02".to_owned()),
            active_selection: Some("node:15 (Column C1)".to_owned()),
            material: Some("c30_37".to_owned()),
            exported_paths: vec!["out/boq.csv".to_owned()],
            artifact_ids: vec!["art-abc123".to_owned()],
        },
        narrative: NarrativeMemory {
            goal: String::new(),
            constraints: vec!["UBBL-fire-rating-2h".to_owned()],
            decisions: Vec::new(),
        },
    };

    let filler =
        "Placed structural column C1 0.4 m x 0.4 m x 3.6 m; checked clash clearance >= 50 mm; "
            .repeat(12);
    let mut turns = Vec::new();
    for idx in 0..8 {
        turns.push(PersistedTurn {
            role: "user".to_owned(),
            content: format!("Turn {idx} request: {filler}"),
            tool_calls_json: Some(json!([{ "name": "aec_place_family" }]).to_string()),
            tool_results_json: Some(json!({ "ok": true, "blob": filler }).to_string()),
        });
        turns.push(PersistedTurn::text(
            "assistant",
            format!("Turn {idx} completed: {filler}"),
        ));
    }

    let mut last_prompt_tokens = Some(1_750_usize);
    let mut compacted_count = 0_u32;
    let limit_tokens = 2_000_usize;

    let report = compact_session_memory(
        &mut memory,
        &mut turns,
        limit_tokens,
        &mut last_prompt_tokens,
        &mut compacted_count,
    );

    assert!(!report.skipped);
    assert!(report.before_tokens * 100 >= limit_tokens * 80);
    assert!(
        report.after_tokens * 100 <= limit_tokens * 55,
        "expected <= 55% after compaction, got {}/{} ({}%)",
        report.after_tokens,
        limit_tokens,
        report.after_tokens * 100 / limit_tokens
    );
    assert_eq!(compacted_count, 1);
    assert_eq!(last_prompt_tokens, None);
    assert_eq!(memory.pinned.revision_tag, "rev-9-d0");
    assert_eq!(memory.pinned.exported_paths, vec!["out/boq.csv".to_owned()]);
    assert_eq!(memory.pinned.artifact_ids, vec!["art-abc123".to_owned()]);
    assert!(
        memory
            .narrative
            .constraints
            .iter()
            .any(|c| c == "UBBL-fire-rating-2h")
    );

    let mut harness = AssistantHarness::new();
    harness.record_usage(LlmUsage {
        prompt_tokens: 1_900,
        completion_tokens: 20,
        total_tokens: 1_920,
    });
    let mut cfg = LlmConfig::from_preset(LlmProviderPreset::OllamaLocal);
    cfg.context_limit_tokens = 2_000;
    let status: ContextBudgetStatus = harness.context_usage(&cfg);
    assert_eq!(status.used_tokens, 1_900);
    assert_eq!(status.percent, 95);
}

#[test]
fn rkyv_session_roundtrip_permissions_and_incompatible_version_quarantine() -> TestResult {
    let dir = tempfile::tempdir()?;
    let session_path = dir.path().join("sessions").join("assistant.rkyv");

    let persisted = PersistedSession {
        version: PERSISTED_SESSION_VERSION,
        pinned: PinnedFacts {
            revision_tag: "rev-3-d0".to_owned(),
            active_level: Some("Level 01".to_owned()),
            active_selection: Some("node:11 (South Exterior Wall)".to_owned()),
            material: Some("c30_37".to_owned()),
            exported_paths: vec!["out/boq.csv".to_owned()],
            artifact_ids: vec!["art-deadbeef".to_owned()],
        },
        narrative: NarrativeMemory {
            goal: "Coordinate Level 01 interior partitions".to_owned(),
            constraints: vec!["Clear ceiling >= 2.8 m".to_owned()],
            decisions: vec!["Added interior wall W1".to_owned()],
        },
        turns: vec![
            PersistedTurn {
                role: "assistant".to_owned(),
                content: String::new(),
                tool_calls_json: Some(
                    json!([{ "id": "call_1", "name": "aec_place_family" }]).to_string(),
                ),
                tool_results_json: None,
            },
            PersistedTurn {
                role: "tool".to_owned(),
                content: json!({ "node_id": 101 }).to_string(),
                tool_calls_json: None,
                tool_results_json: Some(json!({ "tool_call_id": "call_1" }).to_string()),
            },
        ],
        last_prompt_tokens: 820,
        compacted_count: 1,
    };

    save_persisted_session_rkyv(&persisted, &session_path)?;
    assert!(session_path.is_file());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&session_path)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    let loaded = load_persisted_session_rkyv(&session_path)?;
    assert_eq!(loaded, persisted);

    // Incompatible version in PersistedSession -> moved to `.quarantine` + StructuredValidation error
    let incompatible_path = dir.path().join("incompatible_v99.rkyv");
    let mut v99 = persisted.clone();
    v99.version = PERSISTED_SESSION_VERSION + 98;
    save_persisted_session_rkyv(&v99, &incompatible_path)?;
    assert!(incompatible_path.is_file());

    let res = load_persisted_session_rkyv(&incompatible_path);
    assert!(matches!(
        res,
        Err(AecrAxpError::StructuredValidation { ref code, .. }) if code == "INCOMPATIBLE_SESSION_VERSION"
    ));
    assert!(!incompatible_path.exists());
    let quarantine_path = dir.path().join("incompatible_v99.rkyv.quarantine");
    assert!(quarantine_path.is_file());

    // Incompatible magic prefix AECRSES2 -> moved to `.quarantine` + StructuredValidation error
    let future_magic_path = dir.path().join("future_magic.rkyv");
    std::fs::write(&future_magic_path, b"AECRSES2payload")?;
    let res_magic = load_persisted_session_rkyv(&future_magic_path);
    assert!(matches!(
        res_magic,
        Err(AecrAxpError::StructuredValidation { ref code, .. }) if code == "INCOMPATIBLE_SESSION_VERSION"
    ));
    assert!(!future_magic_path.exists());
    assert!(dir.path().join("future_magic.rkyv.quarantine").is_file());

    // Corrupt magic and corrupt payload return InvalidInput without panic
    let bad_magic = dir.path().join("bad_magic.rkyv");
    std::fs::write(&bad_magic, b"BADMAGIC12345678")?;
    assert!(matches!(
        load_persisted_session_rkyv(&bad_magic),
        Err(AecrAxpError::InvalidInput(_))
    ));

    let bad_payload = dir.path().join("bad_payload.rkyv");
    let mut bad_bytes = Vec::from(SESSION_MAGIC.as_slice());
    bad_bytes.extend_from_slice(&[0xFF_u8; 32]);
    std::fs::write(&bad_payload, bad_bytes)?;
    assert!(matches!(
        load_persisted_session_rkyv(&bad_payload),
        Err(AecrAxpError::InvalidInput(_))
    ));

    Ok(())
}

#[tokio::test]
async fn test_connection_and_bounded_8mib_body_and_redirect_rejection() -> TestResult {
    async fn ok_models(headers: HeaderMap) -> Result<Json<Value>, (StatusCode, String)> {
        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok());
        if auth != Some("Bearer valid-token") {
            return Err((StatusCode::UNAUTHORIZED, "unauthorized".to_owned()));
        }
        Ok(Json(json!({
            "data": [{ "id": "qwen2.5-coder:14b" }, { "id": "blazr-default" }]
        })))
    }

    async fn redirect_models() -> impl IntoResponse {
        (
            StatusCode::FOUND,
            [(header::LOCATION, "http://127.0.0.1:9999/evil")],
            "redirect",
        )
    }

    async fn huge_models() -> String {
        "x".repeat(MAX_LLM_RESPONSE_BYTES + 128)
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let app = Router::new()
        .route("/v1/models", get(ok_models))
        .route("/redir/models", get(redirect_models))
        .route("/huge/models", get(huge_models));
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let ok_cfg = LlmConfig {
        base_url: format!("http://{addr}/v1"),
        api_key: Some("valid-token".into()),
        ..LlmConfig::from_preset(LlmProviderPreset::BlazrLocal)
    };
    let ok_res = test_connection(&ok_cfg).await?;
    assert!(ok_res.ok);
    assert_eq!(ok_res.status_code, 200);
    assert_eq!(ok_res.models_found, 2);

    // 401 never leaks secret token
    let bad_cfg = LlmConfig {
        api_key: Some("secret-wrong-token".into()),
        ..ok_cfg.clone()
    };
    let bad_res = test_connection(&bad_cfg).await?;
    assert!(!bad_res.ok);
    assert_eq!(bad_res.status_code, 401);
    assert!(!bad_res.message.contains("secret-wrong-token"));

    // Redirects are disabled (Policy::none): 302 is NOT followed
    let redir_cfg = LlmConfig {
        base_url: format!("http://{addr}/redir"),
        api_key: None,
        ..ok_cfg.clone()
    };
    let redir_res = test_connection(&redir_cfg).await?;
    assert!(!redir_res.ok);
    assert_eq!(redir_res.status_code, 302);

    // Responses exceeding 8 MiB are rejected by read_bounded_body
    let huge_cfg = LlmConfig {
        base_url: format!("http://{addr}/huge"),
        api_key: None,
        ..ok_cfg
    };
    let huge_res = test_connection(&huge_cfg).await;
    assert!(matches!(huge_res, Err(AecrAxpError::Llm(_))));

    server.abort();
    Ok(())
}

#[tokio::test]
async fn end_to_end_assistant_harness_and_meta_tools_against_local_mock() -> TestResult {
    #[derive(Clone)]
    struct MockServerState {
        step: Arc<AtomicUsize>,
    }

    async fn mock_chat(
        State(state): State<MockServerState>,
        Json(payload): Json<Value>,
    ) -> Result<impl IntoResponse, (StatusCode, String)> {
        let step = state.step.fetch_add(1, Ordering::SeqCst);
        let tools = payload
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let tool_names: Vec<String> = tools
            .iter()
            .filter_map(|t| {
                t.pointer("/function/name")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .collect();

        match step {
            // Step 0 (Harness Turn 1, Round 0, SSE): call aec_place_family directly
            0 => {
                if !tool_names.iter().any(|n| n == "aec_place_family")
                    || !tool_names.iter().any(|n| n == "delegate_worker")
                {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        format!("expected direct tools + delegate_worker, got {tool_names:?}"),
                    ));
                }
                let chunk = json!({
                    "choices": [{
                        "delta": {
                            "tool_calls": [{
                                "index": 0,
                                "id": "call_wall_1",
                                "type": "function",
                                "function": {
                                    "name": "aec_place_family",
                                    "arguments": json!({
                                        "family": "wall",
                                        "name": "Lobby Partition W1",
                                        "origin_m": [4.0, 2.0, 0.0],
                                        "size_m": [4.0, 0.2, 3.2],
                                        "level_id": 1
                                    }).to_string()
                                }
                            }]
                        }
                    }]
                });
                let body = format!("data: {chunk}\n\ndata: [DONE]\n\n");
                Ok((
                    [(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")],
                    body,
                )
                    .into_response())
            }
            // Step 1 (Harness Turn 1, Round 1, SSE): stream final TokenDeltas + usage
            1 => {
                let c1 = json!({ "choices": [{ "delta": { "content": "Placed Lobby " } }] });
                let c2 = json!({ "choices": [{ "delta": { "content": "Partition W1." } }] });
                let c3 = json!({
                    "choices": [],
                    "usage": { "prompt_tokens": 320, "completion_tokens": 14, "total_tokens": 334 }
                });
                let body = format!("data: {c1}\n\ndata: {c2}\n\ndata: {c3}\n\ndata: [DONE]\n\n");
                Ok((
                    [(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")],
                    body,
                )
                    .into_response())
            }
            // Step 2 (Harness Turn 2, Round 0, JSON): delegate to analyst_and_coordination worker
            2 => Ok(Json(json!({
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "content": null,
                        "tool_calls": [{
                            "id": "call_delegate_audit",
                            "type": "function",
                            "function": {
                                "name": "delegate_worker",
                                "arguments": json!({
                                    "worker": "analyst_and_coordination",
                                    "task": "Run full BIM model audit."
                                }).to_string()
                            }
                        }]
                    }
                }]
            }))
            .into_response()),
            // Step 3 (Worker Round 0): worker sees only scoped capabilities, no delegate_worker or aec_place_family
            3 => {
                if tool_names.iter().any(|n| n == "delegate_worker")
                    || tool_names.iter().any(|n| n == "aec_place_family")
                    || !tool_names.iter().any(|n| n == "aec_audit_model")
                {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        format!("unexpected worker toolset: {tool_names:?}"),
                    ));
                }
                Ok(Json(json!({
                    "choices": [{
                        "message": {
                            "role": "assistant",
                            "content": null,
                            "tool_calls": [{
                                "id": "call_worker_audit",
                                "type": "function",
                                "function": {
                                    "name": "aec_audit_model",
                                    "arguments": "{}"
                                }
                            }]
                        }
                    }]
                }))
                .into_response())
            }
            // Step 4 (Worker Round 1): worker returns audit summary
            4 => Ok(Json(json!({
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "content": "Full BIM model audit completed cleanly."
                    }
                }]
            }))
            .into_response()),
            // Step 5 (Harness Turn 2, Outer Round 1): final coordinator answer
            5 => Ok(Json(json!({
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "content": "Model audit verified after placing W1."
                    }
                }]
            }))
            .into_response()),
            // Step 6 (Harness Turn 3, ConsultOnly): tools array must be empty
            6 => {
                if !tool_names.is_empty() {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        format!("ConsultOnly must strip all tools, got {tool_names:?}"),
                    ));
                }
                Ok(Json(json!({
                    "choices": [{
                        "message": {
                            "role": "assistant",
                            "content": "Consider C30/37 concrete for typical office columns."
                        }
                    }]
                }))
                .into_response())
            }
            // Step 7 (Meta-tool send_chat_completion Round 0): verify 5 meta-tools & call run_tool
            7 => {
                if tool_names
                    != [
                        "find_tools",
                        "inspect_tools",
                        "read_state",
                        "run_tool",
                        "read_artifact",
                    ]
                {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        format!("unexpected meta-tools: {tool_names:?}"),
                    ));
                }
                Ok(Json(json!({
                    "choices": [{
                        "message": {
                            "role": "assistant",
                            "content": null,
                            "tool_calls": [{
                                "id": "call_meta_1",
                                "type": "function",
                                "function": {
                                    "name": "run_tool",
                                    "arguments": json!({
                                        "name": "aec.get_cost_summary",
                                        "params": {},
                                        "dry_run": false
                                    }).to_string()
                                }
                            }]
                        }
                    }]
                }))
                .into_response())
            }
            // Step 8 (Meta-tool send_chat_completion Round 1): final reply
            _ => Ok(Json(json!({
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "content": "Cost summary retrieved."
                    }
                }]
            }))
            .into_response()),
        }
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let state = MockServerState {
        step: Arc::new(AtomicUsize::new(0)),
    };
    let app = Router::new()
        .route("/v1/chat/completions", post(mock_chat))
        .with_state(state.clone());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let engine = Arc::new(BimSessionEngine::new_seeded_demo());
    let initial_rev = engine.revision();
    let host = AecAxpHost::new(Arc::clone(&engine))?;
    let tmp = tempfile::tempdir()?;
    let (sid, _tok) = host.open_session(tmp.path(), None)?;
    let activity = ActivityBus::new();

    let mut cfg = LlmConfig::from_preset(LlmProviderPreset::BlazrLocal);
    cfg.base_url = format!("http://{addr}/v1");

    let mut harness = AssistantHarness::new();
    let cancel = Arc::new(AtomicBool::new(false));

    // 1. Direct modeling call via SSE + TokenDelta + ActivityBus + revision increment
    let (tx1, mut rx1) = tokio::sync::mpsc::unbounded_channel();
    let resp1 = harness
        .chat_turn(
            &host,
            &sid,
            &cfg,
            "Add a 4.0 m lobby partition wall",
            Some(&activity),
            &cancel,
            Some(&tx1),
        )
        .await?;
    assert_eq!(resp1.reply, "Placed Lobby Partition W1.");
    assert_eq!(resp1.revision, initial_rev + 1);
    assert_eq!(resp1.tool_calls_made, vec!["aec.place_family".to_owned()]);
    assert_eq!(
        harness.memory.pinned.revision_tag,
        format!("rev-{}-d0", initial_rev + 1)
    );

    let mut ev1 = Vec::new();
    while let Ok(ev) = rx1.try_recv() {
        ev1.push(ev);
    }
    let deltas: String = ev1
        .iter()
        .filter_map(|e| match e {
            AssistantStreamEvent::TokenDelta { delta } => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(deltas, "Placed Lobby Partition W1.");
    assert!(ev1.iter().any(
        |e| matches!(e, AssistantStreamEvent::ToolStarted { tool, .. } if tool == "aec.place_family")
    ));
    let snap1 = activity.snapshot();
    assert!(!snap1.ai_active);

    // 2. Delegated worker round executes inside attenuated child session + resets worker Idle
    let (tx2, mut rx2) = tokio::sync::mpsc::unbounded_channel();
    let resp2 = harness
        .chat_turn(
            &host,
            &sid,
            &cfg,
            "Update and audit the model at rev 1 m",
            Some(&activity),
            &cancel,
            Some(&tx2),
        )
        .await?;
    assert_eq!(resp2.reply, "Model audit verified after placing W1.");
    assert!(
        resp2
            .tool_calls_made
            .contains(&"aec.audit_model".to_owned())
    );
    assert!(
        resp2
            .tool_calls_made
            .contains(&"delegate_worker:analyst_and_coordination".to_owned())
    );
    let mut ev2 = Vec::new();
    while let Ok(ev) = rx2.try_recv() {
        ev2.push(ev);
    }
    assert!(ev2.iter().any(|e| matches!(
        e,
        AssistantStreamEvent::WorkerStarted { worker, .. } if worker == "analyst_and_coordination"
    )));
    assert!(ev2.iter().any(|e| matches!(
        e,
        AssistantStreamEvent::WorkerFinished { worker, ok: true, .. } if worker == "analyst_and_coordination"
    )));
    let snap2 = activity.snapshot();
    assert!(!snap2.ai_active);
    assert!(snap2.active_workers.is_empty());

    // 3. ConsultOnly strips tools cleanly
    let resp3 = harness
        .chat_turn(
            &host,
            &sid,
            &cfg,
            "What concrete grade is best?",
            Some(&activity),
            &cancel,
            None,
        )
        .await?;
    assert!(resp3.reply.contains("C30/37"));

    // 4. Standalone send_chat_completion executes 5 meta-tools
    let meta_resp = send_chat_completion(
        &host,
        &sid,
        &cfg,
        &[ChatTurn {
            role: "user".to_owned(),
            content: "Hello".to_owned(),
        }],
        "Summarize project cost",
        &cancel,
        None,
    )
    .await?;
    assert_eq!(meta_resp.reply, "Cost summary retrieved.");
    assert_eq!(
        meta_resp.tool_calls_made,
        vec!["run_tool:aec.get_cost_summary".to_owned()]
    );

    // 5. Cooperative Arc<AtomicBool> cancellation aborts cleanly and resets ActivityBus
    let cancel_flag = Arc::new(AtomicBool::new(true));
    let (tx_cancel, mut rx_cancel) = tokio::sync::mpsc::unbounded_channel();
    let cancelled = harness
        .chat_turn(
            &host,
            &sid,
            &cfg,
            "Should cancel",
            Some(&activity),
            &cancel_flag,
            Some(&tx_cancel),
        )
        .await;
    assert!(matches!(cancelled, Err(AecrAxpError::Cancelled)));
    assert_eq!(
        rx_cancel.try_recv().ok(),
        Some(AssistantStreamEvent::Cancelled)
    );
    assert!(!activity.snapshot().ai_active);
    let replay = activity.replay_since(0);
    assert!(
        replay
            .iter()
            .any(|e| matches!(e.phase, ActivityPhase::Responded { .. }))
    );

    server.abort();
    Ok(())
}

#[tokio::test]
async fn allow_camera_control_false_strips_and_blocks_set_camera() -> TestResult {
    #[derive(Clone)]
    struct CamMockState {
        step: Arc<AtomicUsize>,
    }

    async fn mock_cam_chat(
        State(state): State<CamMockState>,
        Json(payload): Json<Value>,
    ) -> Result<Json<Value>, (StatusCode, String)> {
        let step = state.step.fetch_add(1, Ordering::SeqCst);
        let tools = payload
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let tool_names: Vec<String> = tools
            .iter()
            .filter_map(|t| {
                t.pointer("/function/name")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .collect();

        match step {
            // Harness round 0: aec_set_camera must be stripped from projected tools,
            // and calling it anyway must be rejected.
            0 => {
                if tool_names.iter().any(|n| n == "aec_set_camera") {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        "aec_set_camera must be excluded when allow_camera_control is false"
                            .to_owned(),
                    ));
                }
                Ok(Json(json!({
                    "choices": [{
                        "message": {
                            "role": "assistant",
                            "content": null,
                            "tool_calls": [{
                                "id": "call_cam_blocked",
                                "type": "function",
                                "function": {
                                    "name": "aec_set_camera",
                                    "arguments": json!({ "preset": "top" }).to_string()
                                }
                            }]
                        }
                    }]
                })))
            }
            // Harness round 1: verify tool rejection error message and reply
            1 => {
                let messages = payload
                    .get("messages")
                    .and_then(Value::as_array)
                    .ok_or_else(|| (StatusCode::BAD_REQUEST, "missing messages".to_owned()))?;
                let has_denial = messages.iter().any(|m| {
                    m.get("role").and_then(Value::as_str) == Some("tool")
                        && m.get("content")
                            .and_then(Value::as_str)
                            .is_some_and(|c| c.contains("not allowed"))
                });
                if !has_denial {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        "expected denial message for disallowed aec_set_camera".to_owned(),
                    ));
                }
                Ok(Json(json!({
                    "choices": [{
                        "message": {
                            "role": "assistant",
                            "content": "Camera control blocked as configured."
                        }
                    }]
                })))
            }
            // Meta-tool round 0: call run_tool on aec.set_camera
            2 => Ok(Json(json!({
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "content": null,
                        "tool_calls": [{
                            "id": "call_meta_cam",
                            "type": "function",
                            "function": {
                                "name": "run_tool",
                                "arguments": json!({
                                    "name": "aec.set_camera",
                                    "params": { "preset": "top" }
                                }).to_string()
                            }
                        }]
                    }
                }]
            }))),
            // Meta-tool round 1: verify meta-tool denial
            _ => {
                let messages = payload
                    .get("messages")
                    .and_then(Value::as_array)
                    .ok_or_else(|| (StatusCode::BAD_REQUEST, "missing messages".to_owned()))?;
                let has_denial = messages.iter().any(|m| {
                    m.get("role").and_then(Value::as_str) == Some("tool")
                        && m.get("content")
                            .and_then(Value::as_str)
                            .is_some_and(|c| c.contains("allow_camera_control"))
                });
                if !has_denial {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        "expected allow_camera_control denial in meta-tool output".to_owned(),
                    ));
                }
                Ok(Json(json!({
                    "choices": [{
                        "message": {
                            "role": "assistant",
                            "content": "Meta-tool camera control denied."
                        }
                    }]
                })))
            }
        }
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let state = CamMockState {
        step: Arc::new(AtomicUsize::new(0)),
    };
    let app = Router::new()
        .route("/v1/chat/completions", post(mock_cam_chat))
        .with_state(state);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let engine = Arc::new(BimSessionEngine::new_seeded_demo());
    let host = AecAxpHost::new(engine)?;
    let tmp = tempfile::tempdir()?;
    let (sid, _tok) = host.open_session(tmp.path(), None)?;

    let mut cfg = LlmConfig::from_preset(LlmProviderPreset::BlazrLocal);
    cfg.base_url = format!("http://{addr}/v1");
    cfg.allow_camera_control = false;

    let cancel = AtomicBool::new(false);
    let mut harness = AssistantHarness::new();
    let resp = harness
        .chat_turn(
            &host,
            &sid,
            &cfg,
            "Set camera view to top",
            None,
            &cancel,
            None,
        )
        .await?;
    assert_eq!(resp.reply, "Camera control blocked as configured.");

    let meta_resp =
        send_chat_completion(&host, &sid, &cfg, &[], "Set camera to top", &cancel, None).await?;
    assert_eq!(meta_resp.reply, "Meta-tool camera control denied.");

    server.abort();
    Ok(())
}

#[tokio::test]
async fn chat_turn_error_path_resets_activity_bus_cleanly() -> TestResult {
    let engine = Arc::new(BimSessionEngine::new_seeded_demo());
    let host = AecAxpHost::new(engine)?;
    let activity = ActivityBus::new();
    let cancel = AtomicBool::new(false);
    let mut cfg = LlmConfig::from_preset(LlmProviderPreset::BlazrLocal);
    cfg.base_url = "http://127.0.0.1:1/v1".to_owned();

    let mut harness = AssistantHarness::new();
    let bad_sid = axp_proto::SessionId("s_nonexistent".to_owned());

    // AnalyzeReadOnly path triggers `?` on project_capabilities_to_openai_tools
    let (tx_ro, mut rx_ro) = tokio::sync::mpsc::unbounded_channel();
    let err_ro = harness
        .chat_turn(
            &host,
            &bad_sid,
            &cfg,
            "Audit the model",
            Some(&activity),
            &cancel,
            Some(&tx_ro),
        )
        .await;
    assert!(err_ro.is_err());
    assert!(!activity.snapshot().ai_active);
    assert!(activity.snapshot().current_step.is_none());
    let seq_after_ro = activity.snapshot().last_seq;
    assert!(
        activity
            .replay_since(0)
            .iter()
            .any(|e| e.seq == seq_after_ro && matches!(e.phase, ActivityPhase::Error { .. }))
    );
    let mut saw_ro_err = false;
    while let Ok(ev) = rx_ro.try_recv() {
        if matches!(ev, AssistantStreamEvent::Error(_)) {
            saw_ro_err = true;
        }
    }
    assert!(saw_ro_err);

    // ExecuteWrite path also resets ActivityBus on `?` error
    let (tx_w, mut rx_w) = tokio::sync::mpsc::unbounded_channel();
    let err_w = harness
        .chat_turn(
            &host,
            &bad_sid,
            &cfg,
            "Add a 4.0 m concrete partition wall",
            Some(&activity),
            &cancel,
            Some(&tx_w),
        )
        .await;
    assert!(err_w.is_err());
    assert!(!activity.snapshot().ai_active);
    assert!(activity.snapshot().current_step.is_none());
    let seq_after_w = activity.snapshot().last_seq;
    assert!(
        activity
            .replay_since(seq_after_ro)
            .iter()
            .any(|e| e.seq == seq_after_w && matches!(e.phase, ActivityPhase::Error { .. }))
    );
    let mut saw_w_err = false;
    while let Ok(ev) = rx_w.try_recv() {
        if matches!(ev, AssistantStreamEvent::Error(_)) {
            saw_w_err = true;
        }
    }
    assert!(saw_w_err);
    Ok(())
}
