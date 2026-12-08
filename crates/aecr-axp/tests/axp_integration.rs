//! Headless integration tests for `aecr-axp` covering `BimSessionEngine`, `AecAxpHost`,
//! all 6 LLM meta-tools, `$var`/`@alias.id`/`$last` atomic batching + undo/redo,
//! `place_family`, 2D/3D CPU rendering (SVG + PNG + UTF-8/CJK), `audit_model`,
//! `ActivityBus` SSE replay, DNS-rebinding `Host`/`Origin` rejection, and symlink-escape rejection.

#![forbid(unsafe_code)]

use std::sync::Arc;

use aecr_axp::{
    AEC_CAPABILITY_NAMES, AEC_STATE_URIS, ActivityBus, ActivityPhase, ActorKind, AecAxpHost,
    AecrAxpError, BatchMutateRequest, BatchOperation, BimSessionEngine, CameraCommand, FamilyKind,
    HUMAN_ACTIVE_TTL_MS, NodeRef, PlaceFamilyRequest, PlanRenderOptions, StillRenderOptions,
    StudioAutomationState, UiTreeSnapshot, batch_mutate, build_automation_router,
    list_workspace_files_in_root, make_node, place_family, render_plan_png, render_plan_svg,
    render_still_png, render_still_svg, run_full_model_audit, serve_loopback_axp,
};
use aecr_pig::{Command, NodeKind, NodePayload};
use axp_proto::JobStatusProto;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use tower::ServiceExt;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn engine_seeded_demo_and_ten_state_uris() -> TestResult {
    let tmp = tempfile::tempdir()?;
    std::fs::write(tmp.path().join("model.ifc"), b"ISO-10303-21;")?;
    let engine = Arc::new(BimSessionEngine::new_seeded_demo().with_workspace_root(tmp.path()));
    let host = AecAxpHost::new(Arc::clone(&engine))?;
    let (sid, _tok) = host.open_session(tmp.path(), None)?;

    let uris: Vec<String> = AEC_STATE_URIS.iter().map(|s| (*s).to_owned()).collect();
    assert_eq!(uris.len(), 10);
    let batch = host.read_state(&sid, &uris)?;
    assert_eq!(batch.entries.len(), 10);

    // Built-geometry-first auto-fit camera command
    let view = engine.queue_camera_command(CameraCommand::FitBuiltGeometry { margin_ratio: 1.25 });
    assert_eq!(view.camera_label, "Fit Built Geometry");
    assert!(view.eye_m[2] > 0.0);
    let queued = engine.drain_camera_commands();
    assert_eq!(queued.len(), 1);
    Ok(())
}

#[tokio::test]
async fn host_six_meta_tools_and_delegation() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let engine = Arc::new(BimSessionEngine::new_seeded_demo().with_workspace_root(tmp.path()));
    let host = AecAxpHost::new(Arc::clone(&engine))?;
    let (sid, _tok) = host.open_session(tmp.path(), None)?;

    // 1. find_tools
    let index = host.find_tools(&sid, None, Some("aec"), Some(50))?;
    assert_eq!(index.entries.len(), AEC_CAPABILITY_NAMES.len());

    // 2. inspect_tools
    let described = host.inspect_tools(
        &sid,
        &[
            "aec.render_plan_view".to_owned(),
            "aec.batch_mutate".to_owned(),
        ],
    )?;
    assert_eq!(described.capabilities.len(), 2);

    // 3. read_state
    let state = host.read_state(&sid, &["state://project/summary".to_owned()])?;
    assert_eq!(state.entries.len(), 1);

    // 4. run_tool + 6. read_artifact (byte-range slicing on BOQ CSV)
    let export_resp = host
        .run_tool(
            &sid,
            "aec.export_boq_csv",
            json!({}),
            false,
            None,
            Some(2_000),
        )
        .await?;
    assert_eq!(export_resp.status, Some(JobStatusProto::Exited { code: 0 }));
    let out = export_resp.result.ok_or("missing export_boq_csv result")?;
    let artifact_id = out
        .get("artifact_id")
        .and_then(Value::as_str)
        .ok_or("missing artifact_id")?;
    let slice = host.read_artifact(artifact_id, Some(0), Some(32))?;
    assert_eq!(slice.bytes.len(), 32);
    assert_eq!(slice.media_type, "text/csv");

    // 5. dry_run preview of approval-gated aec.stage_spatial_diff_commit + sewerage + plan render
    let _stage = host
        .run_tool(
            &sid,
            "aec.propose_add_wall",
            json!({ "name": "Staged Partition", "origin_m": [4.0, 2.0, 0.0], "size_m": [0.2, 4.0, 3.0] }),
            false,
            None,
            Some(2_000),
        )
        .await?;

    let commit_dry = host
        .run_tool(
            &sid,
            "aec.stage_spatial_diff_commit",
            json!({ "accept_all_pending": true }),
            true,
            None,
            Some(2_000),
        )
        .await?;
    assert_eq!(commit_dry.status, Some(JobStatusProto::Exited { code: 0 }));
    let dry_res = commit_dry.result.ok_or("missing dry-run commit result")?;
    assert_eq!(
        dry_res.get("pending_groups").and_then(Value::as_u64),
        Some(1)
    );

    // aec.render_plan_view via host emits SVG artifact
    let plan_resp = host
        .run_tool(
            &sid,
            "aec.render_plan_view",
            json!({ "format": "svg", "width": 512, "height": 384, "level_label": "一階平面図" }),
            false,
            None,
            Some(2_000),
        )
        .await?;
    assert_eq!(plan_resp.status, Some(JobStatusProto::Exited { code: 0 }));
    let plan_art = plan_resp
        .result
        .as_ref()
        .and_then(|v| v.get("artifact_id"))
        .and_then(Value::as_str)
        .ok_or("missing plan render artifact_id")?;
    let plan_slice = host.read_artifact(plan_art, None, None)?;
    assert_eq!(plan_slice.media_type, "image/svg+xml");
    assert!(String::from_utf8_lossy(&plan_slice.bytes).contains("一階平面図"));

    // aec.analyze_sewerage via host
    let sew_resp = host
        .run_tool(
            &sid,
            "aec.analyze_sewerage",
            json!({ "code": "msig_vol3" }),
            false,
            None,
            Some(2_000),
        )
        .await?;
    assert_eq!(sew_resp.status, Some(JobStatusProto::Exited { code: 0 }));

    // Delegated child session least-privilege check
    let (child_sid, _tier, _child_tok) =
        host.delegate_child_session(&sid, &["aec.query_elements"], Some(60))?;
    let child_index = host.find_tools(&child_sid, None, Some("aec"), Some(50))?;
    assert_eq!(child_index.entries.len(), 1);
    assert_eq!(child_index.entries[0].name, "aec.query_elements");
    let denied = host
        .run_tool(
            &child_sid,
            "aec.propose_add_wall",
            json!({ "name": "Unauthorized Wall" }),
            false,
            None,
            Some(2_000),
        )
        .await;
    assert!(denied.is_err());
    let _ = host.close(&sid)?;
    Ok(())
}

#[test]
fn batch_mutate_intra_batch_refs_dry_run_and_atomic_undo_redo() -> TestResult {
    let engine = BimSessionEngine::new_seeded_demo();
    let initial_count = engine.read_world(|w| w.bus.graph().nodes().len());
    let initial_rev = engine.revision();

    let req = BatchMutateRequest {
        label: "Add partition wall + hosted door + window".to_owned(),
        operations: vec![
            BatchOperation::PlaceFamily {
                alias: Some("wall_1".to_owned()),
                family: FamilyKind::Wall,
                name: "Interior Partition W1".to_owned(),
                origin_m: [6.0, 2.0, 0.0],
                size_m: Some([6.0, 0.20, 3.2]),
                host_id: None,
                level_id: Some(NodeRef::Id(1)),
            },
            BatchOperation::PlaceFamily {
                alias: Some("door_1".to_owned()),
                family: FamilyKind::Door,
                name: "Office Door D1".to_owned(),
                origin_m: [7.5, 2.0, 0.0],
                size_m: None,
                host_id: Some(NodeRef::Ref("@wall_1.id".to_owned())),
                level_id: None,
            },
            BatchOperation::PlaceFamily {
                alias: Some("win_1".to_owned()),
                family: FamilyKind::Window,
                name: "Interior Glazing W1".to_owned(),
                origin_m: [9.5, 2.0, 1.0],
                size_m: None,
                host_id: Some(NodeRef::Ref("$wall_1".to_owned())),
                level_id: None,
            },
            BatchOperation::MoveNode {
                node_id: NodeRef::Ref("$last".to_owned()),
                delta_m: [0.25, 0.0, 0.0],
            },
        ],
        expected_revision: Some(initial_rev),
        dry_run: true,
    };

    // Dry-run does not mutate live graph
    let preview = batch_mutate(&engine, &req)?;
    assert!(preview.dry_run);
    assert_eq!(
        engine.read_world(|w| w.bus.graph().nodes().len()),
        initial_count
    );
    assert_eq!(engine.revision(), initial_rev);

    // Commit atomically in 1 undo frame
    let mut commit_req = req;
    commit_req.dry_run = false;
    let outcome = batch_mutate(&engine, &commit_req)?;
    assert!(!outcome.dry_run);
    assert!(outcome.aliases.contains_key("wall_1"));
    assert!(outcome.aliases.contains_key("door_1"));
    assert!(outcome.aliases.contains_key("win_1"));
    assert_eq!(
        engine.read_world(|w| w.bus.graph().nodes().len()),
        initial_count + 3
    );

    // Single undo reverts all 3 added elements atomically
    let _ = engine.undo()?;
    assert_eq!(
        engine.read_world(|w| w.bus.graph().nodes().len()),
        initial_count
    );

    // Single redo restores all 3 elements atomically
    let _ = engine.redo()?;
    assert_eq!(
        engine.read_world(|w| w.bus.graph().nodes().len()),
        initial_count + 3
    );
    Ok(())
}

#[test]
fn place_family_validates_host_for_openings() -> TestResult {
    let engine = BimSessionEngine::new_seeded_demo();

    // Door without host_id must fail with StructuredValidation
    let missing_host = place_family(
        &engine,
        &PlaceFamilyRequest {
            family: FamilyKind::Door,
            name: "Orphan Door".to_owned(),
            origin_m: [2.0, 0.0, 0.0],
            size_m: None,
            host_id: None,
            level_id: None,
            dry_run: false,
        },
    );
    assert!(matches!(
        missing_host,
        Err(AecrAxpError::StructuredValidation { ref code, .. }) if code == "MISSING_HOST_ID"
    ));

    // Door hosted on valid South Exterior Wall (node 11) succeeds
    let placed = place_family(
        &engine,
        &PlaceFamilyRequest {
            family: FamilyKind::Door,
            name: "Side Exit Door".to_owned(),
            origin_m: [2.0, 0.0, 0.0],
            size_m: None,
            host_id: Some(11),
            level_id: Some(1),
            dry_run: false,
        },
    )?;
    assert_eq!(placed.host_id, Some(11));

    // MEP equipment placement succeeds without host
    let mep = place_family(
        &engine,
        &PlaceFamilyRequest {
            family: FamilyKind::MepEquipment,
            name: "AHU-01".to_owned(),
            origin_m: [14.0, 9.0, 0.0],
            size_m: Some([1.4, 0.9, 1.6]),
            host_id: None,
            level_id: Some(1),
            dry_run: false,
        },
    )?;
    assert_eq!(mep.family, FamilyKind::MepEquipment);
    Ok(())
}

#[test]
fn headless_plan_and_still_render_svg_png_with_utf8_cjk() -> TestResult {
    let engine = BimSessionEngine::new_seeded_demo();
    // Add an element with engineering symbols (′, ″, ±, Ø) and CJK characters + XML chars
    let _ = place_family(
        &engine,
        &PlaceFamilyRequest {
            family: FamilyKind::Wall,
            name: "主墙体 Ø200 ±5mm 12′6″ <A&B>".to_owned(),
            origin_m: [4.0, 4.0, 0.0],
            size_m: Some([3.0, 0.25, 3.0]),
            host_id: None,
            level_id: Some(1),
            dry_run: false,
        },
    )?;

    let plan_opts = PlanRenderOptions {
        width: 640,
        height: 480,
        level_label: Some("一階平面図 — Level 01 (±0.00m)".to_owned()),
        ..PlanRenderOptions::default()
    };

    let (svg, png_bytes, still_svg, still_png) = engine.read_world(|w| {
        let g = w.bus.graph();
        let s = render_plan_svg(g, &plan_opts);
        let p = render_plan_png(g, &plan_opts);
        let st_opts = StillRenderOptions {
            width: 512,
            height: 384,
            ..StillRenderOptions::default()
        };
        let ss = render_still_svg(g, &st_opts);
        let sp = render_still_png(g, &st_opts);
        (s, p, ss, sp)
    });

    let svg = svg?;
    assert!(svg.starts_with("<svg "));
    assert!(svg.contains("一階平面図"));
    assert!(svg.contains("主墙体 Ø200 ±5mm 12′6″ &lt;A&amp;B&gt;"));

    let png_bytes = png_bytes?;
    assert!(png_bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]));

    let still_svg = still_svg?;
    assert!(still_svg.contains("<polygon "));

    let still_png = still_png?;
    assert!(still_png.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]));
    Ok(())
}

#[test]
fn audit_model_detects_hygiene_and_attaches_repair_proposals() -> TestResult {
    let engine = BimSessionEngine::new_seeded_demo();
    // Inject an unhosted opening directly into PIG
    let orphan = make_node(
        901,
        "Floating Window",
        NodeKind::Opening,
        Vec::new(),
        NodePayload::BoxSolid {
            origin: [1.0, 1.0, 1.0],
            size: [1.2, 0.2, 1.2],
        },
    );
    let _ = engine.apply_atomic_batch(
        "test",
        "Inject orphan opening",
        vec![Command::UpsertNode { node: orphan }],
        None,
    )?;

    let report = run_full_model_audit(&engine);
    let unhosted = report
        .hygiene
        .findings
        .iter()
        .find(|f| f.code == "HYGIENE_UNHOSTED_OPENING");
    assert!(unhosted.is_some());
    let finding = unhosted.ok_or("expected unhosted opening finding")?;
    assert_eq!(finding.element_id, Some(901));
    assert!(finding.repair_proposal.is_some());
    Ok(())
}

#[tokio::test]
async fn automation_router_sse_replay_auth_and_dns_rebinding_guard() -> TestResult {
    let bus = Arc::new(ActivityBus::new());
    bus.publish_at(
        ActorKind::Human,
        ActivityPhase::Typing {
            target_id: "assistant.input".to_owned(),
        },
        None,
        1_000,
    );
    let snap_active = bus.snapshot_at(1_500);
    assert!(snap_active.human_active);
    let snap_expired = bus.snapshot_at(1_000 + HUMAN_ACTIVE_TTL_MS + 10);
    assert!(!snap_expired.human_active);

    bus.publish_at(
        ActorKind::Assistant,
        ActivityPhase::ToolRunning {
            tool: "aec.audit_model".to_owned(),
            label: "Auditing BIM model".to_owned(),
        },
        None,
        2_000,
    );
    bus.set_ui_tree(UiTreeSnapshot::default());
    bus.set_studio_state(StudioAutomationState {
        project_title: "Meridian Office".to_owned(),
        revision: 1,
        element_count: 15,
        ..StudioAutomationState::default()
    });

    let token = "test-secret-token-256bit";
    let router = build_automation_router(Arc::clone(&bus), token)?;

    // 1. Reject missing auth (401)
    let res_unauth = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/activity")
                .header(header::HOST, "127.0.0.1:4100")
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(res_unauth.status(), StatusCode::UNAUTHORIZED);

    // 2. Reject DNS-rebinding Host header (403)
    let res_bad_host = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/activity")
                .header(header::HOST, "evil.example.com:4100")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(res_bad_host.status(), StatusCode::FORBIDDEN);

    // 3. Reject cross-origin Origin header (403)
    let res_bad_origin = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/state")
                .header(header::HOST, "localhost:4100")
                .header(header::ORIGIN, "https://attacker.tld")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(res_bad_origin.status(), StatusCode::FORBIDDEN);

    // 4. Valid loopback Host + Origin + Bearer succeeds (200)
    let res_ok = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/state")
                .header(header::HOST, "127.0.0.1:4100")
                .header(header::ORIGIN, "http://127.0.0.1:4100")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(res_ok.status(), StatusCode::OK);

    // 5. SSE replay via ?since=1 returns event seq 2
    let replayed = bus.replay_since(1);
    assert_eq!(replayed.len(), 1);
    assert_eq!(replayed[0].seq, 2);
    let res_sse = router
        .oneshot(
            Request::builder()
                .uri("/v1/events?since=1")
                .header(header::HOST, "127.0.0.1:4100")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(res_sse.status(), StatusCode::OK);
    Ok(())
}

#[test]
fn workspace_discovery_rejects_traversal_and_symlink_escape() -> TestResult {
    let ws = tempfile::tempdir()?;
    let outside = tempfile::tempdir()?;
    let secret = outside.path().join("secret.txt");
    std::fs::write(&secret, b"top-secret")?;
    std::fs::write(ws.path().join("inside.ifc"), b"IFC4")?;

    #[cfg(unix)]
    {
        let link = ws.path().join("escape_link.txt");
        std::os::unix::fs::symlink(&secret, &link)?;
    }

    let listing = list_workspace_files_in_root(ws.path(), None, 500)?;
    assert_eq!(listing.files.len(), 1);
    assert_eq!(listing.files[0].relative_path, "inside.ifc");

    let traversal = list_workspace_files_in_root(ws.path(), Some(".."), 500);
    assert!(matches!(traversal, Err(AecrAxpError::Filesystem(_))));
    Ok(())
}

#[tokio::test]
async fn serve_loopback_axp_rejects_non_loopback_and_shuts_down_cleanly() -> TestResult {
    let ws = tempfile::tempdir()?;
    let engine = Arc::new(BimSessionEngine::new_seeded_demo().with_workspace_root(ws.path()));

    let rejected = serve_loopback_axp(Arc::clone(&engine), ws.path(), "0.0.0.0:4100").await;
    assert!(matches!(rejected, Err(AecrAxpError::InvalidInput(_))));

    let handle = serve_loopback_axp(engine, ws.path(), "127.0.0.1:0").await?;
    assert!(handle.addr().ip().is_loopback());
    assert_eq!(handle.token().len(), 64);
    handle.shutdown().await?;
    Ok(())
}
