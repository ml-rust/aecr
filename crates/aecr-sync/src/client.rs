//! WebSocket synchronization client with exponential backoff reconnect, flow-control credit
//! tracking, and 20 Hz outbound presence throttling.

use std::sync::{Arc, RwLock as StdRwLock};
use std::time::{Duration, Instant};

use futures_util::{SinkExt as _, StreamExt as _};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use crate::chunk::DEFAULT_RAM_BUDGET_BYTES;
use crate::error::SyncError;
use crate::protocol::{
    FlowControlWindow, HealthResponse, PresenceFrame, SyncClientMessage, SyncEvent,
};

const DEFAULT_WINDOW_BYTES: u32 = 8 * 1024 * 1024;
const DEFAULT_INITIAL_BACKOFF: Duration = Duration::from_millis(100);
const DEFAULT_MAX_BACKOFF: Duration = Duration::from_secs(10);
const DEFAULT_PRESENCE_MIN_INTERVAL: Duration = Duration::from_millis(50);
const DEFAULT_EVENT_CHANNEL_CAPACITY: usize = 256;
const OUTBOUND_CHANNEL_CAPACITY: usize = 256;

/// Configuration for [`SyncWsClient`] WebSocket connections, backoff, and flow control.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncClientConfig {
    /// WebSocket endpoint URL (for example, `"ws://127.0.0.1:8080/ws"`).
    pub ws_url: String,
    /// Optional HTTP base URL used for REST requests (derived from `ws_url` when `None`).
    pub http_base_url: Option<String>,
    /// Maximum per-frame RAM budget proposed during `Hello` negotiation.
    pub max_ram_budget_bytes: u64,
    /// Initial sliding flow-control window size in bytes.
    pub window_bytes: u32,
    /// Initial reconnect delay after a failed or dropped WebSocket connection.
    pub initial_backoff: Duration,
    /// Maximum exponential reconnect backoff cap.
    pub max_backoff: Duration,
    /// Minimum interval between outbound [`PresenceFrame`] sends (default 50 ms = 20 Hz).
    pub presence_min_interval: Duration,
    /// Capacity of the inbound [`SyncEvent`] channel.
    pub event_channel_capacity: usize,
}

impl SyncClientConfig {
    /// Creates a [`SyncClientConfig`] targeting `ws_url` with default budget, backoff, and 20 Hz
    /// presence throttling.
    pub fn new(ws_url: impl Into<String>) -> Self {
        Self {
            ws_url: ws_url.into(),
            http_base_url: None,
            max_ram_budget_bytes: DEFAULT_RAM_BUDGET_BYTES,
            window_bytes: DEFAULT_WINDOW_BYTES,
            initial_backoff: DEFAULT_INITIAL_BACKOFF,
            max_backoff: DEFAULT_MAX_BACKOFF,
            presence_min_interval: DEFAULT_PRESENCE_MIN_INTERVAL,
            event_channel_capacity: DEFAULT_EVENT_CHANNEL_CAPACITY,
        }
    }

    /// Resolves the HTTP base URL from `http_base_url` or by rewriting `ws://`/`wss://` on `ws_url`.
    pub fn resolved_http_base_url(&self) -> String {
        if let Some(ref base) = self.http_base_url {
            return base.trim_end_matches('/').to_owned();
        }
        let rewritten = if let Some(rest) = self.ws_url.strip_prefix("wss://") {
            format!("https://{rest}")
        } else if let Some(rest) = self.ws_url.strip_prefix("ws://") {
            format!("http://{rest}")
        } else {
            self.ws_url.clone()
        };
        rewritten
            .strip_suffix("/ws")
            .unwrap_or(&rewritten)
            .trim_end_matches('/')
            .to_owned()
    }
}

/// Asynchronous WebSocket synchronization client wrapping `tokio-tungstenite` with automatic
/// exponential-backoff reconnect, [`FlowControlWindow`] tracking, and 20 Hz presence throttling.
#[derive(Debug)]
pub struct SyncWsClient {
    config: SyncClientConfig,
    http: reqwest::Client,
    outbound_tx: mpsc::Sender<SyncClientMessage>,
    events_rx: Option<mpsc::Receiver<SyncEvent>>,
    flow_window: Arc<StdRwLock<FlowControlWindow>>,
    last_presence_sent: Arc<StdRwLock<Option<Instant>>>,
    shutdown_tx: watch::Sender<bool>,
    worker: Option<JoinHandle<()>>,
}

impl SyncWsClient {
    /// Spawns a managed WebSocket connection loop using `config` and returns the client handle.
    pub fn connect(config: SyncClientConfig) -> Self {
        let cap = config.event_channel_capacity.max(1);
        let (events_tx, events_rx) = mpsc::channel(cap);
        let (outbound_tx, outbound_rx) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let flow_window = Arc::new(StdRwLock::new(FlowControlWindow::new(config.window_bytes)));
        let last_presence_sent = Arc::new(StdRwLock::new(None));

        let worker_cfg = config.clone();
        let worker_window = Arc::clone(&flow_window);
        let worker = tokio::spawn(run_ws_loop(
            worker_cfg,
            outbound_rx,
            events_tx,
            worker_window,
            shutdown_rx,
        ));

        Self {
            config,
            http: reqwest::Client::new(),
            outbound_tx,
            events_rx: Some(events_rx),
            flow_window,
            last_presence_sent,
            shutdown_tx,
            worker: Some(worker),
        }
    }

    /// Returns a reference to the active [`SyncClientConfig`].
    #[inline]
    pub const fn config(&self) -> &SyncClientConfig {
        &self.config
    }

    /// Returns the shared [`reqwest::Client`] for companion REST calls.
    #[inline]
    pub const fn http_client(&self) -> &reqwest::Client {
        &self.http
    }

    /// Queries the room `GET /health` endpoint via HTTP.
    pub async fn fetch_health(&self) -> Result<HealthResponse, SyncError> {
        let url = format!("{}/health", self.config.resolved_http_base_url());
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|err| SyncError::Transport(format!("HTTP GET {url} failed: {err}")))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(SyncError::Transport(format!(
                "HTTP GET {url} returned status {status}"
            )));
        }
        resp.json::<HealthResponse>()
            .await
            .map_err(|err| SyncError::Transport(format!("invalid health JSON from {url}: {err}")))
    }

    /// Returns a snapshot of the current [`FlowControlWindow`].
    pub fn flow_control_window(&self) -> Result<FlowControlWindow, SyncError> {
        self.flow_window
            .read()
            .map(|guard| *guard)
            .map_err(|_| SyncError::Transport("flow-control window lock poisoned".to_owned()))
    }

    /// Reserves `bytes` of send credit in the client [`FlowControlWindow`].
    pub fn reserve_send_credit(&self, bytes: u32) -> Result<(), SyncError> {
        let mut guard = self
            .flow_window
            .write()
            .map_err(|_| SyncError::Transport("flow-control window lock poisoned".to_owned()))?;
        guard.on_send(bytes)
    }

    /// Releases `credit_bytes` back into the client [`FlowControlWindow`].
    pub fn release_send_credit(&self, credit_bytes: u32) -> Result<(), SyncError> {
        let mut guard = self
            .flow_window
            .write()
            .map_err(|_| SyncError::Transport("flow-control window lock poisoned".to_owned()))?;
        guard.on_ack(credit_bytes);
        Ok(())
    }

    /// Queues a [`SyncClientMessage`] for transmission over the WebSocket connection.
    pub async fn send_message(&self, msg: SyncClientMessage) -> Result<(), SyncError> {
        if let SyncClientMessage::ChunkAck { credit_bytes, .. } = msg {
            self.release_send_credit(credit_bytes)?;
        }
        self.outbound_tx
            .send(msg)
            .await
            .map_err(|_| SyncError::Transport("WebSocket outbound channel closed".to_owned()))
    }

    /// Sends a [`SyncClientMessage::ChunkAck`] and updates local flow-control credits.
    pub async fn send_chunk_ack(
        &self,
        frame_id: [u8; 16],
        seq: u32,
        credit_bytes: u32,
    ) -> Result<(), SyncError> {
        self.send_message(SyncClientMessage::ChunkAck {
            frame_id,
            seq,
            credit_bytes,
        })
        .await
    }

    /// Sends an ephemeral [`PresenceFrame`] subject to the configured 20 Hz throttle.
    ///
    /// Returns `Ok(true)` when queued for transmission, or `Ok(false)` when throttled.
    pub async fn send_presence(&self, frame: PresenceFrame) -> Result<bool, SyncError> {
        let allowed = {
            let mut guard = self
                .last_presence_sent
                .write()
                .map_err(|_| SyncError::Transport("presence throttle lock poisoned".to_owned()))?;
            let now = Instant::now();
            let can_send = guard
                .is_none_or(|prev| now.duration_since(prev) >= self.config.presence_min_interval);
            if can_send {
                *guard = Some(now);
            }
            can_send
        };
        if !allowed {
            return Ok(false);
        }
        self.send_message(SyncClientMessage::Presence(frame))
            .await?;
        Ok(true)
    }

    /// Takes ownership of the inbound [`mpsc::Receiver<SyncEvent>`] channel.
    pub fn take_events(&mut self) -> Option<mpsc::Receiver<SyncEvent>> {
        self.events_rx.take()
    }

    /// Receives the next [`SyncEvent`] from the inbound channel, or `None` if taken or closed.
    pub async fn recv_event(&mut self) -> Option<SyncEvent> {
        match self.events_rx.as_mut() {
            Some(rx) => rx.recv().await,
            None => None,
        }
    }

    /// Signals the background WebSocket loop to stop and awaits its termination.
    pub async fn close(mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(worker) = self.worker.take() {
            let _ = worker.await;
        }
    }
}

impl Drop for SyncWsClient {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(worker) = self.worker.take() {
            worker.abort();
        }
    }
}

async fn run_ws_loop(
    config: SyncClientConfig,
    mut outbound_rx: mpsc::Receiver<SyncClientMessage>,
    events_tx: mpsc::Sender<SyncEvent>,
    flow_window: Arc<StdRwLock<FlowControlWindow>>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut backoff = config.initial_backoff.max(Duration::from_millis(1));
    let max_backoff = config.max_backoff.max(backoff);

    loop {
        if *shutdown_rx.borrow() {
            break;
        }

        let connect_result = tokio::select! {
            res = connect_async(&config.ws_url) => res,
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
                continue;
            }
        };

        let Ok((ws_stream, _)) = connect_result else {
            if wait_backoff(&mut shutdown_rx, backoff).await {
                break;
            }
            backoff = next_backoff(backoff, max_backoff);
            continue;
        };

        backoff = config.initial_backoff.max(Duration::from_millis(1));
        let (mut ws_write, mut ws_read) = ws_stream.split();

        let hello = SyncClientMessage::Hello {
            max_ram_budget_bytes: config.max_ram_budget_bytes,
            window_bytes: config.window_bytes,
        };
        if let Ok(json) = serde_json::to_string(&hello)
            && ws_write.send(WsMessage::Text(json.into())).await.is_err()
        {
            if wait_backoff(&mut shutdown_rx, backoff).await {
                break;
            }
            backoff = next_backoff(backoff, max_backoff);
            continue;
        }

        let mut disconnected = false;
        while !disconnected {
            tokio::select! {
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        let _ = ws_write.send(WsMessage::Close(None)).await;
                        return;
                    }
                }
                outgoing = outbound_rx.recv() => {
                    let Some(msg) = outgoing else {
                        let _ = ws_write.send(WsMessage::Close(None)).await;
                        return;
                    };
                    if let Ok(json) = serde_json::to_string(&msg)
                        && ws_write.send(WsMessage::Text(json.into())).await.is_err()
                    {
                        disconnected = true;
                    }
                }
                incoming = ws_read.next() => {
                    match incoming {
                        Some(Ok(WsMessage::Text(text))) => {
                            if let Ok(event) = serde_json::from_str::<SyncEvent>(text.as_str()) {
                                update_flow_window_from_event(&flow_window, &event);
                                if events_tx.send(event).await.is_err() {
                                    return;
                                }
                            }
                        }
                        Some(Ok(WsMessage::Binary(bin))) => {
                            if let Ok(event) = serde_json::from_slice::<SyncEvent>(&bin) {
                                update_flow_window_from_event(&flow_window, &event);
                                if events_tx.send(event).await.is_err() {
                                    return;
                                }
                            }
                        }
                        Some(Ok(WsMessage::Ping(payload))) => {
                            if ws_write.send(WsMessage::Pong(payload)).await.is_err() {
                                disconnected = true;
                            }
                        }
                        Some(Ok(WsMessage::Pong(_) | WsMessage::Frame(_))) => {}
                        Some(Ok(WsMessage::Close(_))) | Some(Err(_)) | None => {
                            disconnected = true;
                        }
                    }
                }
            }
        }

        if *shutdown_rx.borrow() {
            break;
        }
        if wait_backoff(&mut shutdown_rx, backoff).await {
            break;
        }
        backoff = next_backoff(backoff, max_backoff);
    }
}

fn update_flow_window_from_event(
    flow_window: &Arc<StdRwLock<FlowControlWindow>>,
    event: &SyncEvent,
) {
    if let SyncEvent::Negotiated { window_bytes, .. } = *event
        && let Ok(mut guard) = flow_window.write()
    {
        *guard = FlowControlWindow::new(window_bytes);
    }
}

async fn wait_backoff(shutdown_rx: &mut watch::Receiver<bool>, delay: Duration) -> bool {
    tokio::select! {
        () = tokio::time::sleep(delay) => *shutdown_rx.borrow(),
        changed = shutdown_rx.changed() => changed.is_err() || *shutdown_rx.borrow(),
    }
}

fn next_backoff(current: Duration, max: Duration) -> Duration {
    current.saturating_mul(2).min(max)
}

#[cfg(all(test, feature = "server"))]
mod tests {
    use std::time::Duration;

    use aecr_pig::{ActorId, CommandBus, NodeId};
    use tokio::net::TcpListener;
    use tokio::sync::oneshot;

    use super::{SyncClientConfig, SyncWsClient};
    use crate::iso19650::{ContainerId, ContainerMetadata};
    use crate::protocol::{PresenceFrame, SyncEvent};
    use crate::server::SyncServer;

    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

    #[tokio::test]
    async fn ws_client_loopback_handshake_flow_control_and_presence() -> TestResult {
        let server = SyncServer::new();
        let bus = CommandBus::new();
        let cid = ContainerId::parse("PRJ1-ARC-ZZ-01-M3-A-0001")?;
        let meta = ContainerMetadata::new_wip(
            cid,
            "P01.01",
            bus.graph().revision(),
            bus.graph().root_hash(),
        );
        let _ = server.create_room("prj-ws", bus, meta)?;

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let srv_clone = server.clone();
        let srv_handle = tokio::spawn(async move {
            srv_clone
                .serve_bound(listener, async move {
                    let _ = shutdown_rx.await;
                })
                .await
        });

        let ws_url = format!("ws://{addr}/v1/projects/prj-ws/ws");
        let mut cfg = SyncClientConfig::new(&ws_url);
        cfg.window_bytes = 4 * 1024 * 1024;
        let mut client = SyncWsClient::connect(cfg);

        // Expect Welcome followed by Negotiated from automatic Hello handshake.
        let mut saw_welcome = false;
        let mut saw_negotiated = false;
        for _ in 0..2 {
            let ev = tokio::time::timeout(Duration::from_secs(5), client.recv_event())
                .await?
                .ok_or("client event channel closed during handshake")?;
            match ev {
                SyncEvent::Welcome { .. } => saw_welcome = true,
                SyncEvent::Negotiated { window_bytes, .. } => {
                    assert_eq!(window_bytes, 4 * 1024 * 1024);
                    saw_negotiated = true;
                }
                other => return Err(format!("unexpected handshake event: {other:?}").into()),
            }
        }
        assert!(saw_welcome && saw_negotiated);

        // Flow-control credit tracking works locally and via ChunkAck.
        client.reserve_send_credit(1024)?;
        assert_eq!(client.flow_control_window()?.in_flight_bytes(), 1024);
        client.send_chunk_ack([1_u8; 16], 0, 1024).await?;
        assert_eq!(client.flow_control_window()?.in_flight_bytes(), 0);

        // Presence frame sends once and throttles immediate second send within 50 ms (20 Hz).
        let frame = PresenceFrame {
            actor_id: ActorId::new("alice"),
            display_name: "Alice".to_owned(),
            color_rgba: [10, 200, 120, 255],
            camera_eye_mm: [1_000, 2_000, 3_000],
            cursor_world_mm: [100, 200, 300],
            selected_node_ids: vec![NodeId(7)],
            seq: 1,
        };
        assert!(client.send_presence(frame.clone()).await?);
        assert!(!client.send_presence(frame.clone()).await?);

        let received = tokio::time::timeout(Duration::from_secs(5), client.recv_event())
            .await?
            .ok_or("missing presence echo event")?;
        assert_eq!(received, SyncEvent::Presence(frame));

        let health = client.fetch_health().await?;
        assert_eq!(health.status, "ok");

        client.close().await;
        let _ = shutdown_tx.send(());
        srv_handle.await??;
        Ok(())
    }
}
