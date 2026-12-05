//! Integration tests for the `aecr-sync` HTTP/WebSocket synchronization server.

#![cfg(feature = "server")]

use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll};

use aecr_pig::{
    ActorId, CheckKind, Command, CommandBus, ContentHash, ElementGuid, NodeId, NodeKind,
    NodePayload, PigNode, RevisionId, Sha256Hasher, VerificationPipeline, VerificationTier,
};
use aecr_sync::{
    AcquireWorksetRequest, CdeState, ContainerId, ContainerMetadata, DeltaEnvelope, HealthResponse,
    PushDeltaRequest, PushDeltaResponse, ReleaseWorksetRequest, RoomStateResponse, SuitabilityCode,
    SyncApplyOutcome, SyncEvent, SyncServerState, apply_delta, export_delta, promote_to_published,
    promote_to_shared, serve_bound,
};
use axum::body::Bytes;
use axum::http::{Method, Request, StatusCode, header};
use futures_util::StreamExt as _;
use http_body_util::{BodyExt as _, Full};
use hyper::client::conn::http1;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;

type TestError = Box<dyn std::error::Error + Send + Sync>;
type TestResult<T = ()> = Result<T, TestError>;

struct HyperIo<T> {
    inner: T,
}

impl<T: AsyncRead + Unpin> hyper::rt::Read for HyperIo<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        mut buf: hyper::rt::ReadBufCursor<'_>,
    ) -> Poll<std::io::Result<()>> {
        let mut scratch = [0_u8; 8192];
        let cap = buf.remaining().min(scratch.len());
        if cap == 0 {
            return Poll::Ready(Ok(()));
        }
        let mut read_buf = tokio::io::ReadBuf::new(&mut scratch[..cap]);
        match Pin::new(&mut self.inner).poll_read(cx, &mut read_buf) {
            Poll::Ready(Ok(())) => {
                buf.put_slice(read_buf.filled());
                Poll::Ready(Ok(()))
            }
            Poll::Ready(Err(err)) => Poll::Ready(Err(err)),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl<T: AsyncWrite + Unpin> hyper::rt::Write for HyperIo<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

struct TestServer {
    addr: SocketAddr,
    shutdown_tx: Option<oneshot::Sender<()>>,
    handle: JoinHandle<Result<(), std::io::Error>>,
}

impl TestServer {
    async fn start(state: SyncServerState) -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let handle = tokio::spawn(async move {
            serve_bound(listener, state, async move {
                let _ = shutdown_rx.await;
            })
            .await
        });
        Ok(Self {
            addr,
            shutdown_tx: Some(shutdown_tx),
            handle,
        })
    }

    async fn shutdown(mut self) -> TestResult {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        self.handle.await??;
        Ok(())
    }
}

async fn send_http(
    addr: SocketAddr,
    method: Method,
    path_and_query: &str,
    body: Option<Vec<u8>>,
) -> TestResult<(StatusCode, Bytes)> {
    let stream = TcpStream::connect(addr).await?;
    let (mut sender, conn) = http1::handshake(HyperIo { inner: stream }).await?;
    let conn_task = tokio::spawn(conn);

    let mut builder = Request::builder()
        .method(method)
        .uri(path_and_query)
        .header(header::HOST, addr.to_string())
        .header(header::CONNECTION, "close");

    let payload = match body {
        Some(bytes) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Full::new(Bytes::from(bytes))
        }
        None => Full::new(Bytes::new()),
    };

    let req = builder.body(payload)?;
    let res = sender.send_request(req).await?;
    let status = res.status();
    let collected = res.into_body().collect().await?.to_bytes();
    drop(sender);
    conn_task.await??;
    Ok((status, collected))
}

async fn get_json<T: DeserializeOwned>(
    addr: SocketAddr,
    path_and_query: &str,
) -> TestResult<(StatusCode, T)> {
    let (status, bytes) = send_http(addr, Method::GET, path_and_query, None).await?;
    let parsed = serde_json::from_slice(&bytes)?;
    Ok((status, parsed))
}

async fn post_json<B: Serialize>(
    addr: SocketAddr,
    path: &str,
    body: &B,
) -> TestResult<(StatusCode, Bytes)> {
    let encoded = serde_json::to_vec(body)?;
    send_http(addr, Method::POST, path, Some(encoded)).await
}

async fn next_ws_event<S>(ws: &mut S) -> TestResult<SyncEvent>
where
    S: futures_util::Stream<Item = Result<WsMessage, tokio_tungstenite::tungstenite::Error>>
        + Unpin,
{
    while let Some(frame) = ws.next().await {
        match frame? {
            WsMessage::Text(text) => {
                let event = serde_json::from_str::<SyncEvent>(text.as_str())?;
                return Ok(event);
            }
            WsMessage::Ping(_) | WsMessage::Pong(_) | WsMessage::Frame(_) => continue,
            WsMessage::Binary(bin) => {
                let event = serde_json::from_slice::<SyncEvent>(&bin)?;
                return Ok(event);
            }
            WsMessage::Close(_) => {
                return Err("websocket closed before receiving expected SyncEvent".into());
            }
        }
    }
    Err("websocket stream ended unexpectedly".into())
}

fn sample_box(id: u64, width: f64) -> PigNode {
    PigNode {
        id: NodeId(id),
        guid: ElementGuid::from_seed(&id.to_le_bytes()),
        name: format!("elem_{id}"),
        kind: NodeKind::SolidFeature,
        inputs: Vec::new(),
        anchors: Vec::new(),
        payload: NodePayload::BoxSolid {
            origin: [0.0, 0.0, 0.0],
            size: [width, 0.25, 3.0],
        },
        content_hash: ContentHash::ZERO,
    }
}

fn seeded_room() -> TestResult<(CommandBus, ContainerMetadata, ContentHash)> {
    let mut bus = CommandBus::new();
    let _ = bus.apply_batch(
        ActorId::new("lead"),
        100,
        vec![
            Command::UpsertNode {
                node: sample_box(1, 3.0),
            },
            Command::UpsertNode {
                node: sample_box(2, 4.0),
            },
        ],
    )?;
    let base_root = bus.graph().root_hash();
    let container_id = ContainerId::parse("PRJ1-ARC-ZZ-01-M3-A-0001")?;
    let meta =
        ContainerMetadata::new_wip(container_id, "P01.01", bus.graph().revision(), base_root);
    Ok((bus, meta, base_root))
}

#[tokio::test]
async fn borrow_lock_conflict_acquire_reject_and_release_handoff() -> TestResult {
    let (base_bus, meta, base_root) = seeded_room()?;
    let server = TestServer::start(SyncServerState::new(base_bus.clone(), meta)).await?;

    let (health_status, health): (StatusCode, HealthResponse) =
        get_json(server.addr, "/health").await?;
    assert_eq!(health_status, StatusCode::OK);
    assert_eq!(health.status, "ok");
    assert_eq!(health.revision, RevisionId(1));
    assert_eq!(health.root_hash, base_root.to_hex());
    assert_eq!(health.cde_state, CdeState::WorkInProgress);

    // Alice acquires exclusive lease on node 1 -> 200 OK.
    let (acq_status, _) = post_json(
        server.addr,
        "/worksets/acquire",
        &AcquireWorksetRequest {
            actor: ActorId::new("alice"),
            nodes: vec![1],
            timestamp_utc_ns: 200,
        },
    )
    .await?;
    assert_eq!(acq_status, StatusCode::OK);

    // Bob cannot acquire node 1 while Alice holds the lease -> 423 Locked.
    let (conflict_status, _) = post_json(
        server.addr,
        "/worksets/acquire",
        &AcquireWorksetRequest {
            actor: ActorId::new("bob"),
            nodes: vec![1, 2],
            timestamp_utc_ns: 210,
        },
    )
    .await?;
    assert_eq!(conflict_status, StatusCode::LOCKED);

    // Bob cannot push a delta touching Alice's borrowed node 1 -> 423 Locked.
    let mut bob_bus = base_bus;
    let _ = bob_bus.apply(
        ActorId::new("bob"),
        220,
        Command::SetPayload {
            id: NodeId(1),
            payload: NodePayload::BoxSolid {
                origin: [0.0, 0.0, 0.0],
                size: [9.0, 0.25, 3.0],
            },
        },
    )?;
    let bob_delta = export_delta(&bob_bus, base_root)?;
    let (push_locked_status, _) = post_json(
        server.addr,
        "/delta/push",
        &PushDeltaRequest {
            actor: ActorId::new("bob"),
            envelope: bob_delta,
        },
    )
    .await?;
    assert_eq!(push_locked_status, StatusCode::LOCKED);

    // Alice releases node 1 -> 200 OK; Bob can now acquire node 1 -> 200 OK.
    let (rel_status, _) = post_json(
        server.addr,
        "/worksets/release",
        &ReleaseWorksetRequest {
            actor: ActorId::new("alice"),
            nodes: Some(vec![1]),
        },
    )
    .await?;
    assert_eq!(rel_status, StatusCode::OK);

    let (bob_acq_status, _) = post_json(
        server.addr,
        "/worksets/acquire",
        &AcquireWorksetRequest {
            actor: ActorId::new("bob"),
            nodes: vec![1],
            timestamp_utc_ns: 230,
        },
    )
    .await?;
    assert_eq!(bob_acq_status, StatusCode::OK);

    let (state_status, room_state): (StatusCode, RoomStateResponse) =
        get_json(server.addr, "/state").await?;
    assert_eq!(state_status, StatusCode::OK);
    assert_eq!(
        room_state.leases.get(&NodeId(1)).map(|l| l.owner.as_str()),
        Some("bob")
    );

    server.shutdown().await
}

#[tokio::test]
async fn crdt_disjoint_merge_and_live_ws_broadcast_converge_to_identical_root_hash() -> TestResult {
    let (base_bus, meta, base_root) = seeded_room()?;
    let server = TestServer::start(SyncServerState::new(base_bus.clone(), meta)).await?;

    let ws_url = format!("ws://{}/ws", server.addr);
    let (mut ws_a, _) = connect_async(&ws_url).await?;
    let (mut ws_b, _) = connect_async(&ws_url).await?;

    // Wait for Welcome on both clients before issuing HTTP writes to avoid missed broadcasts.
    let welcome_a = next_ws_event(&mut ws_a).await?;
    let welcome_b = next_ws_event(&mut ws_b).await?;
    assert_eq!(
        welcome_a,
        SyncEvent::Welcome {
            revision: RevisionId(1),
            root_hash: base_root.to_hex(),
            cde_state: CdeState::WorkInProgress,
        }
    );
    assert_eq!(welcome_a, welcome_b);

    // Unknown base hash returns 404 Not Found.
    let missing_hex = Sha256Hasher::digest(b"missing-base").to_hex();
    let (missing_status, _) = send_http(
        server.addr,
        Method::GET,
        &format!("/delta?since={missing_hex}"),
        None,
    )
    .await?;
    assert_eq!(missing_status, StatusCode::NOT_FOUND);

    // Client A edits NodeId(1); Client B independently edits NodeId(2) and adds NodeId(3).
    let mut bus_a = base_bus.clone();
    let mut bus_b = base_bus.clone();

    let (acq_a_status, _) = post_json(
        server.addr,
        "/worksets/acquire",
        &AcquireWorksetRequest {
            actor: ActorId::new("alice"),
            nodes: vec![1],
            timestamp_utc_ns: 200,
        },
    )
    .await?;
    assert_eq!(acq_a_status, StatusCode::OK);
    assert!(matches!(
        next_ws_event(&mut ws_a).await?,
        SyncEvent::WorksetAcquired { ref actor, .. } if actor.as_str() == "alice"
    ));
    assert!(matches!(
        next_ws_event(&mut ws_b).await?,
        SyncEvent::WorksetAcquired { ref actor, .. } if actor.as_str() == "alice"
    ));

    let _ = bus_a.apply(
        ActorId::new("alice"),
        250,
        Command::SetPayload {
            id: NodeId(1),
            payload: NodePayload::BoxSolid {
                origin: [0.0, 0.0, 0.0],
                size: [6.0, 0.25, 3.0],
            },
        },
    )?;
    let hash_after_a = bus_a.graph().root_hash();
    let delta_a = export_delta(&bus_a, base_root)?;

    let (push_a_status, push_a_bytes) = post_json(
        server.addr,
        "/delta/push",
        &PushDeltaRequest {
            actor: ActorId::new("alice"),
            envelope: delta_a,
        },
    )
    .await?;
    assert_eq!(push_a_status, StatusCode::OK);
    let push_a_res: PushDeltaResponse = serde_json::from_slice(&push_a_bytes)?;
    assert_eq!(
        push_a_res.outcome,
        SyncApplyOutcome::FastForwarded {
            applied_records: 1,
            new_root_hash: hash_after_a,
        }
    );

    assert!(matches!(
        next_ws_event(&mut ws_a).await?,
        SyncEvent::DeltaApplied { ref root_hash, .. } if *root_hash == hash_after_a.to_hex()
    ));
    assert!(matches!(
        next_ws_event(&mut ws_b).await?,
        SyncEvent::DeltaApplied { ref root_hash, .. } if *root_hash == hash_after_a.to_hex()
    ));

    // Client B acquires NodeId(2) and pushes a diverged disjoint delta from base_root.
    let (acq_b_status, _) = post_json(
        server.addr,
        "/worksets/acquire",
        &AcquireWorksetRequest {
            actor: ActorId::new("bob"),
            nodes: vec![2, 3],
            timestamp_utc_ns: 300,
        },
    )
    .await?;
    assert_eq!(acq_b_status, StatusCode::OK);
    assert!(matches!(
        next_ws_event(&mut ws_a).await?,
        SyncEvent::WorksetAcquired { ref actor, .. } if actor.as_str() == "bob"
    ));
    assert!(matches!(
        next_ws_event(&mut ws_b).await?,
        SyncEvent::WorksetAcquired { ref actor, .. } if actor.as_str() == "bob"
    ));

    let _ = bus_b.apply(
        ActorId::new("bob"),
        310,
        Command::SetPayload {
            id: NodeId(2),
            payload: NodePayload::BoxSolid {
                origin: [1.0, 0.0, 0.0],
                size: [4.5, 0.25, 3.0],
            },
        },
    )?;
    let _ = bus_b.apply(
        ActorId::new("bob"),
        320,
        Command::UpsertNode {
            node: sample_box(3, 1.5),
        },
    )?;
    let delta_b = export_delta(&bus_b, base_root)?;

    let (push_b_status, push_b_bytes) = post_json(
        server.addr,
        "/delta/push",
        &PushDeltaRequest {
            actor: ActorId::new("bob"),
            envelope: delta_b,
        },
    )
    .await?;
    assert_eq!(push_b_status, StatusCode::OK);
    let push_b_res: PushDeltaResponse = serde_json::from_slice(&push_b_bytes)?;
    let merged_root = match push_b_res.outcome {
        SyncApplyOutcome::MergedClean {
            applied_records,
            new_root_hash,
        } => {
            assert_eq!(applied_records, 2);
            new_root_hash
        }
        other => return Err(format!("expected MergedClean, got {other:?}").into()),
    };
    assert_eq!(push_b_res.root_hash, merged_root.to_hex());

    let ev_a = next_ws_event(&mut ws_a).await?;
    let ev_b = next_ws_event(&mut ws_b).await?;
    assert_eq!(ev_a, ev_b);
    assert!(matches!(
        ev_a,
        SyncEvent::DeltaApplied {
            ref actor,
            ref root_hash,
            outcome: SyncApplyOutcome::MergedClean { applied_records: 2, .. },
            ..
        } if actor.as_str() == "bob" && *root_hash == merged_root.to_hex()
    ));

    // Client A pulls delta since hash_after_a and fast-forwards; Client B pulls from base_root.
    let (pull_a_status, pull_a): (StatusCode, DeltaEnvelope) = get_json(
        server.addr,
        &format!("/delta?since={}", hash_after_a.to_hex()),
    )
    .await?;
    assert_eq!(pull_a_status, StatusCode::OK);
    let outcome_a = apply_delta(&mut bus_a, &pull_a)?;
    assert_eq!(
        outcome_a,
        SyncApplyOutcome::FastForwarded {
            applied_records: 2,
            new_root_hash: merged_root,
        }
    );

    let (pull_b_status, pull_b): (StatusCode, DeltaEnvelope) =
        get_json(server.addr, &format!("/delta?since={}", base_root.to_hex())).await?;
    assert_eq!(pull_b_status, StatusCode::OK);
    let mut synced_b = base_bus;
    let outcome_b = apply_delta(&mut synced_b, &pull_b)?;
    assert_eq!(
        outcome_b,
        SyncApplyOutcome::FastForwarded {
            applied_records: 3,
            new_root_hash: merged_root,
        }
    );

    let (state_status, room_state): (StatusCode, RoomStateResponse) =
        get_json(server.addr, "/state").await?;
    assert_eq!(state_status, StatusCode::OK);
    assert_eq!(bus_a.graph().root_hash(), merged_root);
    assert_eq!(synced_b.graph().root_hash(), merged_root);
    assert_eq!(room_state.snapshot.root_hash, merged_root);
    assert!(room_state.snapshot.nodes.contains_key(&NodeId(3)));

    ws_a.close(None).await?;
    ws_b.close(None).await?;
    server.shutdown().await
}

#[tokio::test]
async fn overlapping_edit_conflict_preserves_local_and_merges_disjoint() -> TestResult {
    let (base_bus, meta, base_root) = seeded_room()?;
    let server = TestServer::start(SyncServerState::new(base_bus.clone(), meta)).await?;

    let mut bus_a = base_bus.clone();
    let mut bus_b = base_bus;

    let _ = bus_a.apply(
        ActorId::new("alice"),
        200,
        Command::SetPayload {
            id: NodeId(1),
            payload: NodePayload::BoxSolid {
                origin: [0.0, 0.0, 0.0],
                size: [7.0, 0.25, 3.0],
            },
        },
    )?;
    let expected_a_node1_hash = bus_a
        .graph()
        .get(NodeId(1))
        .map(|n| n.content_hash)
        .ok_or("missing node 1 on alice branch")?;

    let (push_a_status, _) = post_json(
        server.addr,
        "/delta/push",
        &PushDeltaRequest {
            actor: ActorId::new("alice"),
            envelope: export_delta(&bus_a, base_root)?,
        },
    )
    .await?;
    assert_eq!(push_a_status, StatusCode::OK);

    // Bob also modifies NodeId(1) from base_root and creates disjoint NodeId(4).
    let _ = bus_b.apply(
        ActorId::new("bob"),
        210,
        Command::SetPayload {
            id: NodeId(1),
            payload: NodePayload::BoxSolid {
                origin: [0.0, 0.0, 0.0],
                size: [8.0, 0.25, 3.0],
            },
        },
    )?;
    let expected_b_node1_hash = bus_b
        .graph()
        .get(NodeId(1))
        .map(|n| n.content_hash)
        .ok_or("missing node 1 on bob branch")?;
    let _ = bus_b.apply(
        ActorId::new("bob"),
        220,
        Command::UpsertNode {
            node: sample_box(4, 2.5),
        },
    )?;

    let (push_b_status, push_b_bytes) = post_json(
        server.addr,
        "/delta/push",
        &PushDeltaRequest {
            actor: ActorId::new("bob"),
            envelope: export_delta(&bus_b, base_root)?,
        },
    )
    .await?;
    assert_eq!(push_b_status, StatusCode::OK);
    let push_b_res: PushDeltaResponse = serde_json::from_slice(&push_b_bytes)?;
    match push_b_res.outcome {
        SyncApplyOutcome::Conflicts {
            conflicts,
            merged_non_conflicting,
        } => {
            assert_eq!(merged_non_conflicting, 1);
            assert_eq!(conflicts.len(), 1);
            let conflict = conflicts.first().ok_or("missing conflict entry")?;
            assert_eq!(conflict.node_id, NodeId(1));
            assert_eq!(conflict.local_hash, Some(expected_a_node1_hash));
            assert_eq!(conflict.remote_hash, Some(expected_b_node1_hash));
        }
        other => return Err(format!("expected Conflicts, got {other:?}").into()),
    }

    let (state_status, room_state): (StatusCode, RoomStateResponse) =
        get_json(server.addr, "/state").await?;
    assert_eq!(state_status, StatusCode::OK);
    assert_eq!(
        room_state
            .snapshot
            .nodes
            .get(&NodeId(1))
            .map(|n| n.content_hash),
        Some(expected_a_node1_hash)
    );
    assert!(room_state.snapshot.nodes.contains_key(&NodeId(4)));

    server.shutdown().await
}

#[tokio::test]
async fn immutable_published_container_rejects_acquire_and_push_with_409_conflict() -> TestResult {
    let (base_bus, mut meta, base_root) = seeded_room()?;
    let mut pipeline = VerificationPipeline::new();
    pipeline.register_check(CheckKind::BrepRebuild, VerificationTier::Tier1Commit);
    let _ = pipeline.record_result(
        CheckKind::BrepRebuild,
        base_bus.graph().revision(),
        base_bus.graph().revision(),
        Vec::new(),
    );
    let lead = ActorId::new("lead");
    let _ = promote_to_shared(
        &mut meta,
        &pipeline,
        base_bus.graph().revision(),
        0,
        base_root,
        lead.clone(),
        SuitabilityCode::S1,
        1_000,
        "shared for coordination",
    )?;
    let _ = promote_to_published(
        &mut meta,
        lead,
        SuitabilityCode::A1,
        "C01",
        2_000,
        "published for construction",
    )?;
    assert!(meta.is_immutable());

    let server = TestServer::start(SyncServerState::new(base_bus.clone(), meta)).await?;

    let (health_status, health): (StatusCode, HealthResponse) =
        get_json(server.addr, "/health").await?;
    assert_eq!(health_status, StatusCode::OK);
    assert_eq!(health.cde_state, CdeState::Published);

    let (acq_status, _) = post_json(
        server.addr,
        "/worksets/acquire",
        &AcquireWorksetRequest {
            actor: ActorId::new("alice"),
            nodes: vec![1],
            timestamp_utc_ns: 3_000,
        },
    )
    .await?;
    assert_eq!(acq_status, StatusCode::CONFLICT);

    let mut client_bus = base_bus;
    let _ = client_bus.apply(
        ActorId::new("alice"),
        3_100,
        Command::SetPayload {
            id: NodeId(1),
            payload: NodePayload::BoxSolid {
                origin: [0.0, 0.0, 0.0],
                size: [9.0, 0.25, 3.0],
            },
        },
    )?;
    let (push_status, _) = post_json(
        server.addr,
        "/delta/push",
        &PushDeltaRequest {
            actor: ActorId::new("alice"),
            envelope: export_delta(&client_bus, base_root)?,
        },
    )
    .await?;
    assert_eq!(push_status, StatusCode::CONFLICT);

    server.shutdown().await
}
