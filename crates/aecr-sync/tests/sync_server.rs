//! Integration tests for the `aecr-sync` HTTP/WebSocket synchronization server.

#![cfg(feature = "server")]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};

use aecr_pig::{
    ActorId, CheckKind, Command, CommandBus, ContentHash, ElementGuid, NodeId, NodeKind,
    NodePayload, PigNode, RevisionId, Sha256Hasher, VerificationPipeline, VerificationTier,
};
use aecr_sync::{
    AcquireWorksetRequest, BorrowRequest, CdeState, ContainerId, ContainerMetadata,
    CreateProjectRequest, DeltaEnvelope, ForceRelinquishRequest, ForceRelinquishResponse,
    GrantBorrowRequest, GrantBorrowResponse, HealthResponse, ListProjectsResponse, PresenceFrame,
    ProjectSummary, PromoteContainerRequest, PromoteContainerResponse, PushDeltaRequest,
    PushDeltaResponse, ReleaseWorksetRequest, RequestBorrowResponse, RoomStateResponse,
    SuitabilityCode, SyncApplyOutcome, SyncClientMessage, SyncEvent, SyncServer, SyncServerState,
    apply_delta, export_delta, promote_to_published, promote_to_shared, serve_bound,
};
use axum::body::Bytes;
use axum::http::{Method, Request, StatusCode, header};
use futures_util::{SinkExt as _, StreamExt as _};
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

struct TestMultiServer {
    addr: SocketAddr,
    shutdown_tx: Option<oneshot::Sender<()>>,
    handle: JoinHandle<Result<(), std::io::Error>>,
}

impl TestMultiServer {
    async fn start(server: SyncServer) -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let handle = tokio::spawn(async move {
            server
                .serve_bound(listener, async move {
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

static TEMP_DB_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDbGuard(PathBuf);

impl TempDbGuard {
    fn new(label: &str) -> Self {
        let seq = TEMP_DB_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "aecr_sync_integ_{label}_{}_{seq}.redb",
            std::process::id()
        ));
        Self(path)
    }
}

impl Drop for TempDbGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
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

#[tokio::test]
async fn redb_server_persists_commits_root_hash_and_borrow_leases_across_restart() -> TestResult {
    let db_guard = TempDbGuard::new("restart_roundtrip");
    let container_id = ContainerId::parse("PRJ1-ARC-ZZ-01-M3-A-0001")?;
    let project_id = "tower-a";

    let expected_root;
    let commit1_root;

    {
        let server1 = SyncServer::open(&db_guard.0)?;
        let http1 = TestMultiServer::start(server1.clone()).await?;

        // 1. Create room via POST /v1/projects
        let (create_status, create_bytes) = post_json(
            http1.addr,
            "/v1/projects",
            &CreateProjectRequest {
                project_id: Some(project_id.to_owned()),
                container_id: container_id.clone(),
                revision: Some("P01.01".to_owned()),
                snapshot: None,
            },
        )
        .await?;
        assert_eq!(create_status, StatusCode::CREATED);
        let created: ProjectSummary = serde_json::from_slice(&create_bytes)?;
        assert_eq!(created.project_id, project_id);

        // 2. Push 3 commits sequentially from client bus
        let mut client_bus = CommandBus::new();
        let alice = ActorId::new("alice");
        let _ = client_bus.apply_batch(
            alice.clone(),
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
        commit1_root = client_bus.graph().root_hash();
        let (p1_status, _) = post_json(
            http1.addr,
            &format!("/v1/projects/{project_id}/delta/push"),
            &PushDeltaRequest {
                actor: alice.clone(),
                envelope: export_delta(&client_bus, ContentHash::ZERO)?,
            },
        )
        .await?;
        assert_eq!(p1_status, StatusCode::OK);

        let _ = client_bus.apply(
            alice.clone(),
            200,
            Command::SetPayload {
                id: NodeId(1),
                payload: NodePayload::BoxSolid {
                    origin: [0.0, 0.0, 0.0],
                    size: [5.5, 0.25, 3.0],
                },
            },
        )?;
        let _ = client_bus.apply(
            alice.clone(),
            300,
            Command::UpsertNode {
                node: sample_box(3, 2.25),
            },
        )?;
        expected_root = client_bus.graph().root_hash();
        let (p2_status, p2_bytes) = post_json(
            http1.addr,
            &format!("/v1/projects/{project_id}/delta/push"),
            &PushDeltaRequest {
                actor: alice.clone(),
                envelope: export_delta(&client_bus, commit1_root)?,
            },
        )
        .await?;
        assert_eq!(p2_status, StatusCode::OK);
        let p2_resp: PushDeltaResponse = serde_json::from_slice(&p2_bytes)?;
        assert_eq!(p2_resp.revision, RevisionId(3));
        assert_eq!(p2_resp.root_hash, expected_root.to_hex());

        // 3. Acquire exclusive borrow lease and queue a borrow request
        let (acq_status, _) = post_json(
            http1.addr,
            &format!("/v1/projects/{project_id}/worksets/acquire"),
            &AcquireWorksetRequest {
                actor: alice,
                nodes: vec![1, 2],
                timestamp_utc_ns: 400,
            },
        )
        .await?;
        assert_eq!(acq_status, StatusCode::OK);

        let (req_status, _) = post_json(
            http1.addr,
            &format!("/v1/projects/{project_id}/worksets/request-borrow"),
            &BorrowRequest {
                requester: ActorId::new("bob"),
                node_id: NodeId(1),
                requested_at_ms: 500,
                reason: "adjust partition width".to_owned(),
            },
        )
        .await?;
        assert_eq!(req_status, StatusCode::OK);

        // Drop HTTP server and SyncServer completely before reopening from disk
        http1.shutdown().await?;
        drop(server1);
    }

    // 4. Reopen SyncServer::open(path) and verify commits, root_hash, and borrow leases survive
    let server2 = SyncServer::open(&db_guard.0)?;
    let http2 = TestMultiServer::start(server2).await?;

    let (list_status, list_resp): (StatusCode, ListProjectsResponse) =
        get_json(http2.addr, "/v1/projects").await?;
    assert_eq!(list_status, StatusCode::OK);
    assert_eq!(list_resp.projects.len(), 1);
    assert_eq!(
        list_resp.projects.first().map(|p| p.project_id.as_str()),
        Some(project_id)
    );

    let (health_status, health): (StatusCode, HealthResponse) =
        get_json(http2.addr, &format!("/v1/projects/{project_id}/health")).await?;
    assert_eq!(health_status, StatusCode::OK);
    assert_eq!(health.revision, RevisionId(3));
    assert_eq!(health.root_hash, expected_root.to_hex());

    let (state_status, room_state): (StatusCode, RoomStateResponse) =
        get_json(http2.addr, &format!("/v1/projects/{project_id}/state")).await?;
    assert_eq!(state_status, StatusCode::OK);
    assert_eq!(room_state.snapshot.root_hash, expected_root);
    assert_eq!(room_state.snapshot.nodes.len(), 3);
    assert_eq!(
        room_state.leases.get(&NodeId(1)).map(|l| l.owner.as_str()),
        Some("alice")
    );
    assert_eq!(
        room_state.leases.get(&NodeId(2)).map(|l| l.owner.as_str()),
        Some("alice")
    );
    assert_eq!(room_state.pending_requests.len(), 1);
    assert_eq!(
        room_state
            .pending_requests
            .first()
            .map(|r| r.requester.as_str()),
        Some("bob")
    );

    // Full delta history survives restart (pull from ZERO and from commit1_root).
    let (delta_status, full_delta): (StatusCode, DeltaEnvelope) = get_json(
        http2.addr,
        &format!(
            "/v1/projects/{project_id}/delta?since={}",
            ContentHash::ZERO.to_hex()
        ),
    )
    .await?;
    assert_eq!(delta_status, StatusCode::OK);
    assert_eq!(full_delta.records.len(), 3);
    assert_eq!(full_delta.target_root_hash, expected_root);

    let mut fresh_client = CommandBus::new();
    let outcome = apply_delta(&mut fresh_client, &full_delta)?;
    assert_eq!(
        outcome,
        SyncApplyOutcome::FastForwarded {
            applied_records: 3,
            new_root_hash: expected_root,
        }
    );

    // Surviving lease blocks Bob from acquiring NodeId(1) after restart -> 423 Locked.
    let (bob_acq_status, _) = post_json(
        http2.addr,
        &format!("/v1/projects/{project_id}/worksets/acquire"),
        &AcquireWorksetRequest {
            actor: ActorId::new("bob"),
            nodes: vec![1],
            timestamp_utc_ns: 600,
        },
    )
    .await?;
    assert_eq!(bob_acq_status, StatusCode::LOCKED);

    // Ephemeral SyncServer::new() remains isolated in memory.
    let ephemeral = SyncServer::new();
    assert!(ephemeral.list_rooms()?.is_empty());

    http2.shutdown().await
}

#[tokio::test]
async fn project_workset_queue_force_relinquish_and_remote_cde_promotion_persist() -> TestResult {
    let db_guard = TempDbGuard::new("workset_and_promote");
    let project_id = "bridge-west";
    let container_id = ContainerId::parse("BRG1-STR-ZZ-01-M3-S-0001")?;
    let alice = ActorId::new("alice");
    let bob = ActorId::new("bob");
    let carol = ActorId::new("carol");
    let admin = ActorId::new("bim-admin");

    {
        let server = SyncServer::open(&db_guard.0)?;
        let mut bus = CommandBus::new();
        let _ = bus.apply(
            alice.clone(),
            100,
            Command::UpsertNode {
                node: sample_box(10, 4.0),
            },
        )?;
        let meta = ContainerMetadata::new_wip(
            container_id,
            "P01.01",
            bus.graph().revision(),
            bus.graph().root_hash(),
        );
        let _ = server.create_room(project_id, bus, meta)?;
        let http = TestMultiServer::start(server.clone()).await?;

        // Alice acquires NodeId(10); Bob requests borrow; Carol cannot grant; Alice grants to Bob.
        let (acq_status, _) = post_json(
            http.addr,
            &format!("/v1/projects/{project_id}/worksets/acquire"),
            &AcquireWorksetRequest {
                actor: alice.clone(),
                nodes: vec![10],
                timestamp_utc_ns: 200,
            },
        )
        .await?;
        assert_eq!(acq_status, StatusCode::OK);

        let (req_status, req_bytes) = post_json(
            http.addr,
            &format!("/v1/projects/{project_id}/worksets/request-borrow"),
            &BorrowRequest {
                requester: bob.clone(),
                node_id: NodeId(10),
                requested_at_ms: 300,
                reason: "update girder depth".to_owned(),
            },
        )
        .await?;
        assert_eq!(req_status, StatusCode::OK);
        let req_resp: RequestBorrowResponse = serde_json::from_slice(&req_bytes)?;
        assert_eq!(req_resp.pending_requests.len(), 1);

        let (bad_grant_status, _) = post_json(
            http.addr,
            &format!("/v1/projects/{project_id}/worksets/grant-borrow"),
            &GrantBorrowRequest {
                granter: carol,
                requester: bob.clone(),
                node_id: NodeId(10),
                timestamp_utc_ns: 400,
            },
        )
        .await?;
        assert_eq!(bad_grant_status, StatusCode::LOCKED);

        let (grant_status, grant_bytes) = post_json(
            http.addr,
            &format!("/v1/projects/{project_id}/worksets/grant-borrow"),
            &GrantBorrowRequest {
                granter: alice.clone(),
                requester: bob.clone(),
                node_id: NodeId(10),
                timestamp_utc_ns: 450,
            },
        )
        .await?;
        assert_eq!(grant_status, StatusCode::OK);
        let grant_resp: GrantBorrowResponse = serde_json::from_slice(&grant_bytes)?;
        assert_eq!(grant_resp.lease.owner, bob);

        // Admin force-relinquish rejects empty reason, succeeds with valid reason.
        let (bad_force_status, _) = post_json(
            http.addr,
            &format!("/v1/projects/{project_id}/worksets/force-relinquish"),
            &ForceRelinquishRequest {
                admin: admin.clone(),
                node_id: NodeId(10),
                reason: "   ".to_owned(),
            },
        )
        .await?;
        assert_eq!(bad_force_status, StatusCode::BAD_REQUEST);

        let (force_status, force_bytes) = post_json(
            http.addr,
            &format!("/v1/projects/{project_id}/worksets/force-relinquish"),
            &ForceRelinquishRequest {
                admin,
                node_id: NodeId(10),
                reason: "shift handover".to_owned(),
            },
        )
        .await?;
        assert_eq!(force_status, StatusCode::OK);
        let force_resp: ForceRelinquishResponse = serde_json::from_slice(&force_bytes)?;
        assert_eq!(force_resp.evicted.map(|l| l.owner), Some(bob));

        // Remote CDE promotion: unchecked pipeline blocks Shared -> passing pipeline promotes to
        // Shared -> Published locks container.
        let mut failing_pipeline = VerificationPipeline::new();
        failing_pipeline.register_check(CheckKind::BrepRebuild, VerificationTier::Tier1Commit);
        let (blocked_status, _) = post_json(
            http.addr,
            &format!("/v1/projects/{project_id}/containers/promote"),
            &PromoteContainerRequest {
                target_state: CdeState::Shared,
                actor: alice.clone(),
                suitability: SuitabilityCode::S1,
                timestamp_utc_ns: 500,
                note: "unchecked".to_owned(),
                pipeline: Some(failing_pipeline.clone()),
                orphaned_anchors: 0,
                published_revision: None,
            },
        )
        .await?;
        assert_eq!(blocked_status, StatusCode::BAD_REQUEST);

        assert!(failing_pipeline.record_result(
            CheckKind::BrepRebuild,
            RevisionId(1),
            RevisionId(1),
            Vec::new(),
        ));
        let (shared_status, shared_bytes) = post_json(
            http.addr,
            &format!("/v1/projects/{project_id}/containers/promote"),
            &PromoteContainerRequest {
                target_state: CdeState::Shared,
                actor: alice.clone(),
                suitability: SuitabilityCode::S1,
                timestamp_utc_ns: 600,
                note: "coordination ready".to_owned(),
                pipeline: Some(failing_pipeline),
                orphaned_anchors: 0,
                published_revision: None,
            },
        )
        .await?;
        assert_eq!(shared_status, StatusCode::OK);
        let shared_resp: PromoteContainerResponse = serde_json::from_slice(&shared_bytes)?;
        assert_eq!(shared_resp.metadata.state, CdeState::Shared);

        let (pub_status, pub_bytes) = post_json(
            http.addr,
            &format!("/v1/projects/{project_id}/containers/promote"),
            &PromoteContainerRequest {
                target_state: CdeState::Published,
                actor: alice.clone(),
                suitability: SuitabilityCode::A1,
                timestamp_utc_ns: 700,
                note: "approved for construction".to_owned(),
                pipeline: None,
                orphaned_anchors: 0,
                published_revision: Some("C01".to_owned()),
            },
        )
        .await?;
        assert_eq!(pub_status, StatusCode::OK);
        let pub_resp: PromoteContainerResponse = serde_json::from_slice(&pub_bytes)?;
        assert_eq!(pub_resp.metadata.state, CdeState::Published);
        assert_eq!(pub_resp.metadata.revision, "C01");

        http.shutdown().await?;
        drop(server);
    }

    // Reopen and verify CDE metadata, audit trail, empty leases, and immutability survive.
    let reopened = SyncServer::open(&db_guard.0)?;
    let http2 = TestMultiServer::start(reopened).await?;

    let (state_status, room_state): (StatusCode, RoomStateResponse) =
        get_json(http2.addr, &format!("/v1/projects/{project_id}/state")).await?;
    assert_eq!(state_status, StatusCode::OK);
    assert_eq!(room_state.metadata.state, CdeState::Published);
    assert_eq!(room_state.metadata.revision, "C01");
    assert_eq!(room_state.metadata.audit_trail.len(), 2);
    assert!(room_state.leases.is_empty());
    assert!(room_state.pending_requests.is_empty());

    let (locked_acq, _) = post_json(
        http2.addr,
        &format!("/v1/projects/{project_id}/worksets/acquire"),
        &AcquireWorksetRequest {
            actor: alice,
            nodes: vec![10],
            timestamp_utc_ns: 800,
        },
    )
    .await?;
    assert_eq!(locked_acq, StatusCode::CONFLICT);

    http2.shutdown().await
}

#[tokio::test]
async fn presence_twenty_concurrent_actors_sub_10ms_p99_zero_redb_writes_and_zero_dropped_events()
-> TestResult {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use tokio::sync::Barrier;

    const ACTOR_COUNT: usize = 20;

    let db_guard = TempDbGuard::new("presence_20_actors");
    let (base_bus, meta, base_root) = seeded_room()?;
    let server = SyncServer::open(&db_guard.0)?;
    let _ = server.create_room("presence-room", base_bus.clone(), meta)?;
    let http = TestMultiServer::start(server).await?;

    let ws_url = format!("ws://{}/v1/projects/presence-room/ws", http.addr);
    let (mut observer_ws, _) = connect_async(&ws_url).await?;
    assert!(matches!(
        next_ws_event(&mut observer_ws).await?,
        SyncEvent::Welcome { .. }
    ));

    let mut actor_sockets = Vec::with_capacity(ACTOR_COUNT);
    for _ in 0..ACTOR_COUNT {
        let (mut ws, _) = connect_async(&ws_url).await?;
        assert!(matches!(
            next_ws_event(&mut ws).await?,
            SyncEvent::Welcome { .. }
        ));
        actor_sockets.push(ws);
    }

    // Snapshot raw redb bytes before the presence burst to verify zero persistent writes.
    let db_bytes_before = std::fs::read(&db_guard.0)?;

    let barrier = Arc::new(Barrier::new(ACTOR_COUNT));
    let send_times: Arc<Mutex<BTreeMap<String, Instant>>> = Arc::new(Mutex::new(BTreeMap::new()));
    let mut sender_handles = Vec::with_capacity(ACTOR_COUNT);

    for (idx, mut ws) in actor_sockets.into_iter().enumerate() {
        let barrier_clone = Arc::clone(&barrier);
        let send_times_clone = Arc::clone(&send_times);
        let handle = tokio::spawn(async move {
            let actor_name = format!("actor-{idx:02}");
            let frame = PresenceFrame {
                actor_id: ActorId::new(actor_name.clone()),
                display_name: format!("Collaborator {idx}"),
                color_rgba: [40, 120, 220, 255],
                camera_eye_mm: [idx as i64 * 1000, 2_000, 3_000],
                cursor_world_mm: [idx as i64 * 100, 500, 0],
                selected_node_ids: vec![NodeId(1)],
                seq: 1,
            };
            let payload = serde_json::to_string(&SyncClientMessage::Presence(frame))?;
            let _ = barrier_clone.wait().await;
            {
                let mut guard = send_times_clone
                    .lock()
                    .map_err(|_| "send_times lock poisoned")?;
                guard.insert(actor_name, Instant::now());
            }
            ws.send(WsMessage::Text(payload.into())).await?;
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(ws)
        });
        sender_handles.push(handle);
    }

    let mut latencies = Vec::with_capacity(ACTOR_COUNT);
    for _ in 0..ACTOR_COUNT {
        let event = tokio::time::timeout(Duration::from_secs(5), next_ws_event(&mut observer_ws))
            .await
            .map_err(|_| "timed out waiting for presence broadcast")??;
        let received_at = Instant::now();
        match event {
            SyncEvent::Presence(frame) => {
                let sent_at = {
                    let guard = send_times.lock().map_err(|_| "send_times lock poisoned")?;
                    guard
                        .get(frame.actor_id.as_str())
                        .copied()
                        .ok_or("missing send timestamp for presence actor")?
                };
                latencies.push(received_at.saturating_duration_since(sent_at));
            }
            other => {
                return Err(format!("expected SyncEvent::Presence, got {other:?}").into());
            }
        }
    }

    let mut returned_sockets = Vec::with_capacity(ACTOR_COUNT);
    for handle in sender_handles {
        returned_sockets.push(handle.await??);
    }
    for mut ws in returned_sockets {
        let _ = ws.close(None).await;
    }

    latencies.sort();
    let p99_idx = ((latencies.len() * 99).div_ceil(100)).saturating_sub(1);
    let p99 = latencies
        .get(p99_idx)
        .copied()
        .ok_or("empty latency vector")?;
    assert!(
        p99 < Duration::from_millis(10),
        "presence p99 latency {p99:?} exceeded 10 ms"
    );

    // Presence frames must perform zero redb writes.
    let db_bytes_after_presence = std::fs::read(&db_guard.0)?;
    assert_eq!(db_bytes_after_presence, db_bytes_before);

    // Authoritative borrow and delta events must not be dropped alongside presence traffic.
    let alice = ActorId::new("alice");
    let (acq_status, _) = post_json(
        http.addr,
        "/v1/projects/presence-room/worksets/acquire",
        &AcquireWorksetRequest {
            actor: alice.clone(),
            nodes: vec![1],
            timestamp_utc_ns: 1_000,
        },
    )
    .await?;
    assert_eq!(acq_status, StatusCode::OK);

    let mut alice_bus = base_bus;
    let _ = alice_bus.apply(
        alice.clone(),
        1_100,
        Command::SetPayload {
            id: NodeId(1),
            payload: NodePayload::BoxSolid {
                origin: [0.0, 0.0, 0.0],
                size: [4.5, 0.2, 3.0],
            },
        },
    )?;
    let delta = export_delta(&alice_bus, base_root)?;
    let (push_status, _) = post_json(
        http.addr,
        "/v1/projects/presence-room/delta/push",
        &PushDeltaRequest {
            actor: alice,
            envelope: delta,
        },
    )
    .await?;
    assert_eq!(push_status, StatusCode::OK);

    let mut saw_acquired = false;
    let mut saw_delta = false;
    while !(saw_acquired && saw_delta) {
        match next_ws_event(&mut observer_ws).await? {
            SyncEvent::WorksetAcquired { .. } => saw_acquired = true,
            SyncEvent::DeltaApplied { .. } => saw_delta = true,
            SyncEvent::Presence(_) => {}
            other => {
                return Err(
                    format!("unexpected event during authoritative check: {other:?}").into(),
                );
            }
        }
    }
    assert!(saw_acquired && saw_delta);

    let _ = observer_ws.close(None).await;
    drop(observer_ws);
    http.shutdown().await
}
