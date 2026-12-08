//! Integration tests for compressed chunked Merkle delta pushes, RAM-budget enforcement,
//! `DefaultBodyLimit` override, and WebSocket windowed backpressure negotiation.

#![cfg(feature = "server")]

use std::io::Write as _;
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll};

use aecr_pig::{
    ActorId, Command, CommandBus, ContentHash, ElementGuid, NodeId, NodeKind, NodePayload, PigNode,
    RevisionId,
};
use aecr_sync::{
    CHUNK_MAX_BYTES, ChunkedFrameEncoder, CommitChunkedPushRequest, CompressionCodec, ContainerId,
    ContainerMetadata, DEFAULT_RAM_BUDGET_BYTES, DeltaChunk, DeltaEnvelope, DeltaFrameHeader,
    FlowControlWindow, InitChunkedPushRequest, InitChunkedPushResponse, PushChunkResponse,
    PushDeltaRequest, PushDeltaResponse, RoomStateResponse, SyncApplyOutcome, SyncClientMessage,
    SyncError, SyncEvent, SyncServer, SyncServerState, compute_merkle_root, export_delta,
    serve_bound,
};
use axum::body::Bytes;
use axum::http::{Method, Request, StatusCode, header};
use flate2::Compression;
use flate2::write::DeflateEncoder;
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

async fn send_http(
    addr: SocketAddr,
    method: Method,
    path_and_query: &str,
    content_type: Option<&str>,
    body: Option<Bytes>,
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
            if let Some(ct) = content_type {
                builder = builder.header(header::CONTENT_TYPE, ct);
            }
            Full::new(bytes)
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
    let (status, bytes) = send_http(addr, Method::GET, path_and_query, None, None).await?;
    let parsed = serde_json::from_slice(&bytes)?;
    Ok((status, parsed))
}

async fn post_json<B: Serialize>(
    addr: SocketAddr,
    path: &str,
    body: &B,
) -> TestResult<(StatusCode, Bytes)> {
    let encoded = Bytes::from(serde_json::to_vec(body)?);
    send_http(
        addr,
        Method::POST,
        path,
        Some("application/json"),
        Some(encoded),
    )
    .await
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

fn pseudo_random_ascii(seed: &[u8], len: usize) -> String {
    let mut raw = vec![0_u8; len];
    let mut hasher = blake3::Hasher::new();
    hasher.update(seed);
    hasher.finalize_xof().fill(&mut raw);
    const ALPHABET: &[u8; 64] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz_-";
    let mut out = String::with_capacity(len);
    for b in raw {
        let idx = (b & 0x3f) as usize;
        if let Some(&ch) = ALPHABET.get(idx) {
            out.push(ch as char);
        }
    }
    out
}

fn seeded_room() -> TestResult<(CommandBus, ContainerMetadata, ContentHash)> {
    let mut bus = CommandBus::new();
    let _ = bus.apply(
        ActorId::new("lead"),
        100,
        Command::UpsertNode {
            node: PigNode {
                id: NodeId(1),
                guid: ElementGuid::from_seed(b"seed-node-1"),
                name: "seed_1".to_owned(),
                kind: NodeKind::SolidFeature,
                inputs: Vec::new(),
                anchors: Vec::new(),
                payload: NodePayload::BoxSolid {
                    origin: [0.0, 0.0, 0.0],
                    size: [3.0, 0.25, 3.0],
                },
                content_hash: ContentHash::ZERO,
            },
        },
    )?;
    let base_root = bus.graph().root_hash();
    let container_id = ContainerId::parse("PRJ1-ARC-ZZ-01-M3-A-0001")?;
    let meta =
        ContainerMetadata::new_wip(container_id, "P01.01", bus.graph().revision(), base_root);
    Ok((bus, meta, base_root))
}

fn build_large_delta_envelope(
    base_bus: &CommandBus,
    base_root: ContentHash,
) -> TestResult<(CommandBus, DeltaEnvelope)> {
    let mut remote = base_bus.clone();
    let alice = ActorId::new("alice");
    let mut cmds = Vec::new();
    for idx in 10_u64..=16_u64 {
        let blob = pseudo_random_ascii(&idx.to_le_bytes(), 920_000);
        cmds.push(Command::UpsertNode {
            node: PigNode {
                id: NodeId(idx),
                guid: ElementGuid::from_seed(&idx.to_le_bytes()),
                name: format!("large_elem_{idx}"),
                kind: NodeKind::SolidFeature,
                inputs: Vec::new(),
                anchors: Vec::new(),
                payload: NodePayload::CustomJson(serde_json::Value::String(blob)),
                content_hash: ContentHash::ZERO,
            },
        });
    }
    let _ = remote.apply_batch(alice, 200, cmds)?;
    let envelope = export_delta(&remote, base_root)?;
    assert!(envelope.to_json()?.len() > 5 * 1024 * 1024);
    Ok((remote, envelope))
}

#[tokio::test]
async fn chunked_large_delta_push_overrides_body_limit_negotiates_ws_and_commits() -> TestResult {
    let (base_bus, meta, base_root) = seeded_room()?;
    let (remote_bus, large_envelope) = build_large_delta_envelope(&base_bus, base_root)?;
    let expected_root = remote_bus.graph().root_hash();

    let mut over_limit_body = serde_json::to_vec(&PushDeltaRequest {
        actor: ActorId::new("alice"),
        envelope: export_delta(&base_bus, base_root)?,
    })?;
    over_limit_body.resize(2 * 1024 * 1024 + 1, b' ');

    let server = TestServer::start(SyncServerState::new(base_bus, meta)).await?;

    // 1. Connect WebSocket, receive Welcome, negotiate Hello -> Negotiated.
    let ws_url = format!("ws://{}/ws", server.addr);
    let (mut ws, _) = connect_async(&ws_url).await?;
    assert!(matches!(
        next_ws_event(&mut ws).await?,
        SyncEvent::Welcome {
            revision: RevisionId(1),
            ..
        }
    ));

    let hello = serde_json::to_string(&SyncClientMessage::Hello {
        max_ram_budget_bytes: 512 * 1024 * 1024,
        window_bytes: 8 * 1024 * 1024,
    })?;
    ws.send(WsMessage::Text(hello.into())).await?;

    let negotiated_window_bytes = match next_ws_event(&mut ws).await? {
        SyncEvent::Negotiated {
            accepted_ram_budget_bytes,
            max_chunk_bytes,
            window_bytes,
        } => {
            assert_eq!(accepted_ram_budget_bytes, DEFAULT_RAM_BUDGET_BYTES);
            assert_eq!(max_chunk_bytes as usize, CHUNK_MAX_BYTES);
            assert_eq!(window_bytes, 8 * 1024 * 1024);
            window_bytes
        }
        other => return Err(format!("expected SyncEvent::Negotiated, got {other:?}").into()),
    };

    // 2. Standard unchunked /delta/push rejects >2 MiB body under Axum's default body limit.
    let (unchunked_status, _) = send_http(
        server.addr,
        Method::POST,
        "/delta/push",
        Some("application/json"),
        Some(Bytes::from(over_limit_body)),
    )
    .await?;
    assert_eq!(unchunked_status, StatusCode::PAYLOAD_TOO_LARGE);

    // 3. Encode >5 MiB DeltaEnvelope into Deflate chunks >2 MiB each (exercising 8 MiB limit).
    let envelope_json = large_envelope.to_json()?;
    let (header, chunks) = ChunkedFrameEncoder::encode(
        envelope_json.as_bytes(),
        2_500_000,
        CompressionCodec::Deflate,
    )?;
    assert!(chunks.len() >= 2);
    assert!(chunks.iter().any(|c| c.payload.len() > 2 * 1024 * 1024));

    let (init_status, init_bytes) = post_json(
        server.addr,
        "/delta/push/init",
        &InitChunkedPushRequest {
            actor: ActorId::new("alice"),
            header: header.clone(),
            max_ram_budget_bytes: None,
        },
    )
    .await?;
    assert_eq!(init_status, StatusCode::OK);
    let init_resp: InitChunkedPushResponse = serde_json::from_slice(&init_bytes)?;
    assert_eq!(init_resp.frame_id, header.frame_id);
    assert_eq!(
        init_resp.accepted_ram_budget_bytes,
        DEFAULT_RAM_BUDGET_BYTES
    );

    // 4. Stream chunks with FlowControlWindow backpressure + WS ChunkAck.
    let mut window = FlowControlWindow::new(negotiated_window_bytes);
    for chunk in &chunks {
        let len_u32 = u32::try_from(chunk.payload.len())?;
        assert!(window.can_send(len_u32));
        window.on_send(len_u32)?;

        let wire = chunk.to_wire_bytes()?;
        let (chunk_status, chunk_bytes) = send_http(
            server.addr,
            Method::POST,
            "/delta/push/chunk",
            Some("application/octet-stream"),
            Some(wire),
        )
        .await?;
        assert_eq!(chunk_status, StatusCode::OK);
        let chunk_resp: PushChunkResponse = serde_json::from_slice(&chunk_bytes)?;
        assert_eq!(chunk_resp.seq, chunk.seq);

        let ack_json = serde_json::to_string(&SyncClientMessage::ChunkAck {
            frame_id: chunk.frame_id,
            seq: chunk.seq,
            credit_bytes: len_u32,
        })?;
        ws.send(WsMessage::Text(ack_json.into())).await?;
        window.on_ack(len_u32);
        assert_eq!(window.in_flight_bytes(), 0);
    }

    // 5. Commit chunked frame and verify DeltaApplied broadcast + authoritative graph root hash.
    let (commit_status, commit_bytes) = post_json(
        server.addr,
        "/delta/push/commit",
        &CommitChunkedPushRequest {
            frame_id: header.frame_id,
            actor: Some(ActorId::new("alice")),
        },
    )
    .await?;
    assert_eq!(commit_status, StatusCode::OK);
    let commit_resp: PushDeltaResponse = serde_json::from_slice(&commit_bytes)?;
    assert_eq!(
        commit_resp.outcome,
        SyncApplyOutcome::FastForwarded {
            applied_records: 1,
            new_root_hash: expected_root,
        }
    );
    assert_eq!(commit_resp.root_hash, expected_root.to_hex());

    assert!(matches!(
        next_ws_event(&mut ws).await?,
        SyncEvent::DeltaApplied { ref root_hash, .. } if *root_hash == expected_root.to_hex()
    ));

    let (state_status, room_state): (StatusCode, RoomStateResponse) =
        get_json(server.addr, "/state").await?;
    assert_eq!(state_status, StatusCode::OK);
    assert_eq!(room_state.snapshot.root_hash, expected_root);
    assert!(room_state.snapshot.nodes.contains_key(&NodeId(16)));

    ws.close(None).await?;
    server.shutdown().await
}

#[tokio::test]
async fn multi_project_chunked_push_json_chunks_and_integrity_budget_rejections() -> TestResult {
    let (base_bus, meta, base_root) = seeded_room()?;
    let multi = SyncServer::new();
    let project_id = "tower-chunked";
    let _ = multi.create_room(project_id, base_bus.clone(), meta.clone())?;
    let http_multi = TestMultiServer::start(multi).await?;

    // Valid JSON-chunked delta push via /v1/projects/{id}/delta/push/{init,chunk,commit}.
    let mut client_bus = base_bus.clone();
    let _ = client_bus.apply(
        ActorId::new("alice"),
        250,
        Command::SetPayload {
            id: NodeId(1),
            payload: NodePayload::CustomJson(serde_json::Value::String(pseudo_random_ascii(
                b"json-route",
                120_000,
            ))),
        },
    )?;
    let small_env = export_delta(&client_bus, base_root)?;
    let (ok_header, ok_chunks) = ChunkedFrameEncoder::encode(
        small_env.to_json()?.as_bytes(),
        32 * 1024,
        CompressionCodec::Deflate,
    )?;
    assert!(ok_chunks.len() >= 2);

    let (init_ok, _) = post_json(
        http_multi.addr,
        &format!("/v1/projects/{project_id}/delta/push/init"),
        &InitChunkedPushRequest {
            actor: ActorId::new("alice"),
            header: ok_header.clone(),
            max_ram_budget_bytes: None,
        },
    )
    .await?;
    assert_eq!(init_ok, StatusCode::OK);

    for chunk in ok_chunks {
        let (c_status, _) = post_json(
            http_multi.addr,
            &format!("/v1/projects/{project_id}/delta/push/chunk"),
            &chunk,
        )
        .await?;
        assert_eq!(c_status, StatusCode::OK);
    }

    let (commit_ok, commit_bytes) = post_json(
        http_multi.addr,
        &format!("/v1/projects/{project_id}/delta/push/commit"),
        &CommitChunkedPushRequest {
            frame_id: ok_header.frame_id,
            actor: None,
        },
    )
    .await?;
    assert_eq!(commit_ok, StatusCode::OK);
    let resp: PushDeltaResponse = serde_json::from_slice(&commit_bytes)?;
    assert_eq!(resp.root_hash, client_bus.graph().root_hash().to_hex());

    http_multi.shutdown().await?;

    // Rejection checks on tight-budget SyncServerState (1 MiB RAM limit).
    let tight_state = SyncServerState::new(base_bus, meta).with_max_ram_budget(1024 * 1024);
    let server = TestServer::start(tight_state).await?;

    // 1. Upfront BudgetExceeded -> 413 Payload Too Large on /delta/push/init.
    let over_budget_header = DeltaFrameHeader {
        frame_id: [1_u8; 16],
        full_blake3: [0_u8; 32],
        merkle_root: [0_u8; 32],
        total_compressed_len: 512 * 1024,
        total_uncompressed_len: 2 * 1024 * 1024,
        chunk_count: 1,
        codec: CompressionCodec::Deflate,
    };
    let (budget_status, _) = post_json(
        server.addr,
        "/delta/push/init",
        &InitChunkedPushRequest {
            actor: ActorId::new("alice"),
            header: over_budget_header,
            max_ram_budget_bytes: None,
        },
    )
    .await?;
    assert_eq!(budget_status, StatusCode::PAYLOAD_TOO_LARGE);

    // 2. Per-chunk tamper rejection (422) and Merkle root mismatch on commit (422).
    let payload = vec![b'X'; 100_000];
    let (tamper_header, tamper_chunks) =
        ChunkedFrameEncoder::encode(&payload, 32 * 1024, CompressionCodec::None)?;
    let (t_init_status, _) = post_json(
        server.addr,
        "/delta/push/init",
        &InitChunkedPushRequest {
            actor: ActorId::new("alice"),
            header: tamper_header.clone(),
            max_ram_budget_bytes: None,
        },
    )
    .await?;
    assert_eq!(t_init_status, StatusCode::OK);

    let mut bad_digest_chunk = tamper_chunks
        .first()
        .cloned()
        .ok_or("missing chunk 0 in tamper test")?;
    if let Some(first) = bad_digest_chunk.payload.first_mut() {
        *first ^= 0xff;
    }
    let (tamper_chunk_status, _) =
        post_json(server.addr, "/delta/push/chunk", &bad_digest_chunk).await?;
    assert_eq!(tamper_chunk_status, StatusCode::UNPROCESSABLE_ENTITY);

    // Recompute chunk_blake3 on modified chunk 0 so chunk push passes, then commit fails Merkle.
    for (idx, mut chunk) in tamper_chunks.into_iter().enumerate() {
        if idx == 0 {
            if let Some(first) = chunk.payload.first_mut() {
                *first ^= 0xff;
            }
            chunk.chunk_blake3 = *blake3::hash(&chunk.payload).as_bytes();
        }
        let (ok_c, _) = post_json(server.addr, "/delta/push/chunk", &chunk).await?;
        assert_eq!(ok_c, StatusCode::OK);
    }
    let (merkle_fail_status, _) = post_json(
        server.addr,
        "/delta/push/commit",
        &CommitChunkedPushRequest {
            frame_id: tamper_header.frame_id,
            actor: None,
        },
    )
    .await?;
    assert_eq!(merkle_fail_status, StatusCode::UNPROCESSABLE_ENTITY);

    // 3. Zip-bomb bounded decompression over HTTP /delta/push/commit -> 413 Payload Too Large.
    let bomb_raw = vec![0_u8; 256 * 1024];
    let mut enc = DeflateEncoder::new(Vec::new(), Compression::best());
    enc.write_all(&bomb_raw)?;
    let bomb_comp = enc.finish()?;
    let bomb_digest = *blake3::hash(&bomb_comp).as_bytes();
    let bomb_frame_id = [42_u8; 16];
    let bomb_header = DeltaFrameHeader {
        frame_id: bomb_frame_id,
        full_blake3: *blake3::hash(&bomb_raw).as_bytes(),
        merkle_root: compute_merkle_root(&[bomb_digest]),
        total_compressed_len: bomb_comp.len() as u64,
        total_uncompressed_len: 128,
        chunk_count: 1,
        codec: CompressionCodec::Deflate,
    };
    let (b_init, _) = post_json(
        server.addr,
        "/delta/push/init",
        &InitChunkedPushRequest {
            actor: ActorId::new("alice"),
            header: bomb_header,
            max_ram_budget_bytes: None,
        },
    )
    .await?;
    assert_eq!(b_init, StatusCode::OK);

    let (b_chunk, _) = post_json(
        server.addr,
        "/delta/push/chunk",
        &DeltaChunk {
            frame_id: bomb_frame_id,
            seq: 0,
            chunk_blake3: bomb_digest,
            payload: bomb_comp,
        },
    )
    .await?;
    assert_eq!(b_chunk, StatusCode::OK);

    let (b_commit, _) = post_json(
        server.addr,
        "/delta/push/commit",
        &CommitChunkedPushRequest {
            frame_id: bomb_frame_id,
            actor: None,
        },
    )
    .await?;
    assert_eq!(b_commit, StatusCode::PAYLOAD_TOO_LARGE);

    server.shutdown().await
}

#[test]
fn flow_control_window_backpressure_blocks_until_ack() -> Result<(), SyncError> {
    let mut window = FlowControlWindow::new(2048);
    assert!(window.can_send(1024));
    window.on_send(1024)?;
    assert!(window.can_send(1024));
    window.on_send(1024)?;
    assert_eq!(window.in_flight_bytes(), 2048);
    assert!(!window.can_send(512));
    assert!(matches!(
        window.on_send(512),
        Err(SyncError::BudgetExceeded {
            requested: 2560,
            limit: 2048,
        })
    ));

    window.on_ack(1024);
    assert_eq!(window.in_flight_bytes(), 1024);
    assert!(window.can_send(512));
    window.on_send(512)?;
    assert_eq!(window.in_flight_bytes(), 1536);
    Ok(())
}
