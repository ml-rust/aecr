//! Security-hardened loopback HTTP AXP/MCP and automation SSE routers enforcing
//! constant-time `Authorization: Bearer` checks and strict `Host`/`Origin` DNS-rebinding
//! protection.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axp_core::{AxpRuntime, ProviderRegistry};
use axp_transport::{AppState, ServerPolicy};
use axum::Json;
use axum::Router;
use axum::extract::{Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::get;
use futures_util::stream;
use serde::Deserialize;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::oneshot;
use url::Url;

use crate::activity::{
    ActivityBus, ActivityEvent, ActivitySnapshot, StudioAutomationState, UiTreeSnapshot,
};
use crate::engine::BimSessionEngine;
use crate::error::AecrAxpError;
use crate::provider::build_aec_provider_filtered;

/// Generates a fresh >=256-bit CSPRNG bearer token using OS randomness (`axp_core::CapToken`).
pub fn generate_loopback_token(_purpose: &str) -> Result<String, AecrAxpError> {
    Ok(axp_core::CapToken::generate()?.expose().to_owned())
}

/// Returns `true` when `host` (with optional `:port`) is a loopback host (`127.0.0.1`,
/// `localhost`, or `[::1]`/`::1`).
#[must_use]
pub fn is_loopback_host(host: &str) -> bool {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed == "::1" {
        return true;
    }
    let host_only = if let Some(rest) = trimmed.strip_prefix('[') {
        match rest.split_once(']') {
            Some((ipv6, suffix)) => {
                if let Some(port) = suffix.strip_prefix(':') {
                    if port.is_empty() || !port.chars().all(|c| c.is_ascii_digit()) {
                        return false;
                    }
                } else if !suffix.is_empty() {
                    return false;
                }
                ipv6
            }
            None => return false,
        }
    } else if let Some((h, port)) = trimmed.rsplit_once(':') {
        if h.contains(':') || port.is_empty() || !port.chars().all(|c| c.is_ascii_digit()) {
            return false;
        }
        h
    } else {
        trimmed
    };

    host_only.eq_ignore_ascii_case("localhost") || host_only == "127.0.0.1" || host_only == "::1"
}

/// Validates `Host` and `Origin` headers to block DNS-rebinding and cross-origin browser attacks.
pub fn check_loopback_host_and_origin(headers: &HeaderMap) -> Result<(), StatusCode> {
    let mut hosts = headers.get_all(header::HOST).iter();
    let Some(first_host) = hosts.next() else {
        return Err(StatusCode::FORBIDDEN);
    };
    if hosts.next().is_some() {
        return Err(StatusCode::FORBIDDEN);
    }
    let host_str = first_host.to_str().map_err(|_| StatusCode::FORBIDDEN)?;
    if !is_loopback_host(host_str) {
        return Err(StatusCode::FORBIDDEN);
    }

    let mut origins = headers.get_all(header::ORIGIN).iter();
    if let Some(first_origin) = origins.next() {
        if origins.next().is_some() {
            return Err(StatusCode::FORBIDDEN);
        }
        let origin_str = first_origin.to_str().map_err(|_| StatusCode::FORBIDDEN)?;
        let parsed = Url::parse(origin_str).map_err(|_| StatusCode::FORBIDDEN)?;
        if parsed.scheme() != "http"
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err(StatusCode::FORBIDDEN);
        }
        let Some(host_str) = parsed.host_str() else {
            return Err(StatusCode::FORBIDDEN);
        };
        if !is_loopback_host(host_str) {
            return Err(StatusCode::FORBIDDEN);
        }
    }
    Ok(())
}

async fn dns_rebinding_guard(req: Request, next: Next) -> Result<Response, StatusCode> {
    check_loopback_host_and_origin(req.headers())?;
    Ok(next.run(req).await)
}

/// Builds a security-hardened loopback [`axum::Router`] for AXP + MCP backed by `runtime`,
/// enforcing bearer bootstrap token auth, workspace root confinement, and strict
/// `Host`/`Origin` DNS-rebinding rejection.
pub fn build_loopback_router(
    runtime: AxpRuntime,
    token: &str,
    workspace_root: impl AsRef<Path>,
) -> Result<Router, AecrAxpError> {
    let policy = ServerPolicy::default()
        .with_bootstrap_token(token)?
        .with_workspace_roots(vec![workspace_root])?;
    let router = axp_transport::build_router(AppState::with_runtime(runtime).with_policy(policy))
        .layer(middleware::from_fn(dns_rebinding_guard));
    Ok(router)
}

/// Endpoint address and ephemeral bearer token for a bound loopback AXP/MCP server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopbackServerInfo {
    /// Local bound socket address.
    pub addr: SocketAddr,
    /// Ephemeral >=256-bit CSPRNG bearer token required in `Authorization: Bearer <token>`.
    pub token: String,
}

/// Handle to a running background loopback AXP/MCP server with cooperative shutdown.
#[derive(Debug)]
pub struct LoopbackServerHandle {
    info: LoopbackServerInfo,
    shutdown_tx: Option<oneshot::Sender<()>>,
    join_handle: Option<tokio::task::JoinHandle<Result<(), AecrAxpError>>>,
}

impl LoopbackServerHandle {
    /// Returns the bound address and bearer token metadata.
    #[must_use]
    pub const fn info(&self) -> &LoopbackServerInfo {
        &self.info
    }

    /// Returns the bound local socket address.
    #[must_use]
    pub const fn addr(&self) -> SocketAddr {
        self.info.addr
    }

    /// Returns the ephemeral bearer token required for requests.
    #[must_use]
    pub fn token(&self) -> &str {
        &self.info.token
    }

    /// Signals graceful shutdown and awaits server completion.
    pub async fn shutdown(mut self) -> Result<(), AecrAxpError> {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.join_handle.take() {
            handle.await.map_err(|err| {
                AecrAxpError::InvalidInput(format!("loopback server task failed: {err}"))
            })??;
        }
        Ok(())
    }
}

impl Drop for LoopbackServerHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

async fn bind_loopback_server(
    engine: Arc<BimSessionEngine>,
    workspace_root: impl AsRef<Path>,
    bind_addr: &str,
    read_only: bool,
) -> Result<(tokio::net::TcpListener, Router, LoopbackServerInfo), AecrAxpError> {
    if !is_loopback_host(bind_addr) {
        return Err(AecrAxpError::InvalidInput(format!(
            "refusing non-loopback bind address `{bind_addr}` (expected 127.0.0.1, localhost, or [::1])"
        )));
    }

    let runtime = AxpRuntime::with_registry(ProviderRegistry::new());
    let provider =
        build_aec_provider_filtered(Arc::clone(&engine), runtime.state().clone(), read_only)?;
    runtime.register_provider(provider)?;
    engine.sync_state_store(runtime.state());

    let token = generate_loopback_token("aecr-cli")?;
    let router = build_loopback_router(runtime, &token, workspace_root)?;
    let listener = tokio::net::TcpListener::bind(bind_addr)
        .await
        .map_err(|err| {
            AecrAxpError::Filesystem(format!(
                "failed to bind loopback AXP/MCP listener on `{bind_addr}`: {err}"
            ))
        })?;
    let addr = listener.local_addr().map_err(|err| {
        AecrAxpError::Filesystem(format!(
            "failed to read local address for `{bind_addr}`: {err}"
        ))
    })?;

    Ok((listener, router, LoopbackServerInfo { addr, token }))
}

/// Binds a security-hardened loopback AXP/MCP server on `bind_addr`, invokes `on_bound`
/// with the bound address and ephemeral bearer token, and serves until `shutdown` resolves.
pub async fn serve_loopback_until_shutdown<F, S>(
    engine: Arc<BimSessionEngine>,
    workspace_root: impl AsRef<Path>,
    bind_addr: &str,
    on_bound: F,
    shutdown: S,
) -> Result<(), AecrAxpError>
where
    F: FnOnce(&LoopbackServerInfo),
    S: Future<Output = ()> + Send + 'static,
{
    serve_loopback_until_shutdown_filtered(
        engine,
        workspace_root,
        bind_addr,
        false,
        on_bound,
        shutdown,
    )
    .await
}

/// Binds a security-hardened loopback AXP/MCP server on `bind_addr`, restricting registered
/// capabilities to read-only tools when `read_only` is `true`, and serves until `shutdown`.
pub async fn serve_loopback_until_shutdown_filtered<F, S>(
    engine: Arc<BimSessionEngine>,
    workspace_root: impl AsRef<Path>,
    bind_addr: &str,
    read_only: bool,
    on_bound: F,
    shutdown: S,
) -> Result<(), AecrAxpError>
where
    F: FnOnce(&LoopbackServerInfo),
    S: Future<Output = ()> + Send + 'static,
{
    let (listener, router, info) =
        bind_loopback_server(engine, workspace_root, bind_addr, read_only).await?;
    let bound_addr = info.addr;
    on_bound(&info);
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown)
        .await
        .map_err(|err| {
            AecrAxpError::Filesystem(format!(
                "loopback AXP/MCP server error on `{bound_addr}`: {err}"
            ))
        })
}

/// Spawns a security-hardened loopback AXP/MCP server on `bind_addr` and returns a
/// [`LoopbackServerHandle`] with its bound address, bearer token, and shutdown trigger.
pub async fn serve_loopback_axp(
    engine: Arc<BimSessionEngine>,
    workspace_root: impl AsRef<Path>,
    bind_addr: &str,
) -> Result<LoopbackServerHandle, AecrAxpError> {
    serve_loopback_axp_filtered(engine, workspace_root, bind_addr, false).await
}

/// Spawns a security-hardened loopback AXP/MCP server on `bind_addr`, restricting registered
/// capabilities to read-only tools when `read_only` is `true`.
pub async fn serve_loopback_axp_filtered(
    engine: Arc<BimSessionEngine>,
    workspace_root: impl AsRef<Path>,
    bind_addr: &str,
    read_only: bool,
) -> Result<LoopbackServerHandle, AecrAxpError> {
    let (listener, router, info) =
        bind_loopback_server(engine, workspace_root, bind_addr, read_only).await?;
    let bound_addr = info.addr;
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let join_handle = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await
            .map_err(|err| {
                AecrAxpError::Filesystem(format!(
                    "loopback AXP/MCP server error on `{bound_addr}`: {err}"
                ))
            })
    });
    Ok(LoopbackServerHandle {
        info,
        shutdown_tx: Some(shutdown_tx),
        join_handle: Some(join_handle),
    })
}

#[derive(Clone)]
struct AutomationRouterState {
    bus: Arc<ActivityBus>,
    bearer_token: Arc<str>,
}

#[derive(Debug, Deserialize)]
struct EventsQuery {
    since: Option<u64>,
}

/// Constant-time equality check over `blake3` digests to prevent token-length leakage.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let digest_a = blake3::hash(a);
    let digest_b = blake3::hash(b);
    let mut diff = 0_u8;
    for (&lhs, &rhs) in digest_a.as_bytes().iter().zip(digest_b.as_bytes().iter()) {
        diff |= lhs ^ rhs;
    }
    diff == 0
}

fn check_bearer_auth(headers: &HeaderMap, expected_token: &str) -> Result<(), StatusCode> {
    let mut auths = headers.get_all(header::AUTHORIZATION).iter();
    let first_auth = auths.next().ok_or(StatusCode::UNAUTHORIZED)?;
    if auths.next().is_some() {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let raw = first_auth.to_str().map_err(|_| StatusCode::UNAUTHORIZED)?;
    let supplied = raw
        .strip_prefix("Bearer ")
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if constant_time_eq(supplied.as_bytes(), expected_token.as_bytes()) {
        Ok(())
    } else {
        Err(StatusCode::UNAUTHORIZED)
    }
}

/// Builds the opt-in loopback automation [`axum::Router`] exposing:
/// - `GET /v1/activity` -> [`ActivitySnapshot`]
/// - `GET /v1/events` -> `text/event-stream` SSE of [`ActivityEvent`] with `Last-Event-ID` / `?since=` replay
/// - `GET /v1/ui-tree` -> [`UiTreeSnapshot`]
/// - `GET /v1/state` -> [`StudioAutomationState`]
///
/// Enforces strict `Host`/`Origin` DNS-rebinding rejection (`403 Forbidden`) and
/// constant-time `Authorization: Bearer <token>` authentication (`401 Unauthorized`).
pub fn build_automation_router(
    bus: Arc<ActivityBus>,
    bearer_token: &str,
) -> Result<Router, AecrAxpError> {
    if bearer_token.trim().is_empty() {
        return Err(AecrAxpError::InvalidInput(
            "automation bearer token must not be empty".to_owned(),
        ));
    }
    let state = AutomationRouterState {
        bus,
        bearer_token: Arc::from(bearer_token),
    };
    Ok(Router::new()
        .route("/v1/activity", get(handle_activity))
        .route("/v1/events", get(handle_events))
        .route("/v1/ui-tree", get(handle_ui_tree))
        .route("/v1/state", get(handle_state))
        .with_state(state)
        .layer(middleware::from_fn(dns_rebinding_guard)))
}

async fn handle_activity(
    State(state): State<AutomationRouterState>,
    headers: HeaderMap,
) -> Result<Json<ActivitySnapshot>, StatusCode> {
    check_bearer_auth(&headers, &state.bearer_token)?;
    Ok(Json(state.bus.snapshot()))
}

async fn handle_ui_tree(
    State(state): State<AutomationRouterState>,
    headers: HeaderMap,
) -> Result<Json<UiTreeSnapshot>, StatusCode> {
    check_bearer_auth(&headers, &state.bearer_token)?;
    Ok(Json(state.bus.ui_tree()))
}

async fn handle_state(
    State(state): State<AutomationRouterState>,
    headers: HeaderMap,
) -> Result<Json<StudioAutomationState>, StatusCode> {
    check_bearer_auth(&headers, &state.bearer_token)?;
    Ok(Json(state.bus.studio_state()))
}

fn event_to_sse(ev: &ActivityEvent) -> Event {
    let payload = serde_json::to_string(ev).unwrap_or_else(|_| "{}".to_owned());
    Event::default()
        .id(ev.seq.to_string())
        .event("activity")
        .data(payload)
}

async fn handle_events(
    State(state): State<AutomationRouterState>,
    headers: HeaderMap,
    Query(query): Query<EventsQuery>,
) -> Result<Sse<impl futures_util::Stream<Item = Result<Event, Infallible>>>, StatusCode> {
    check_bearer_auth(&headers, &state.bearer_token)?;

    let header_since = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok());
    let since = match (header_since, query.since) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };

    let rx = state.bus.subscribe();
    let replay: VecDeque<ActivityEvent> = match since {
        Some(seq) => state.bus.replay_since(seq).into(),
        None => VecDeque::new(),
    };
    let last_sent = since.unwrap_or(0);

    let bus = Arc::clone(&state.bus);
    let sse_stream = stream::unfold(
        (bus, replay, rx, last_sent),
        |(bus, mut replay, mut rx, mut last_sent)| async move {
            if let Some(ev) = replay.pop_front() {
                last_sent = last_sent.max(ev.seq);
                return Some((Ok(event_to_sse(&ev)), (bus, replay, rx, last_sent)));
            }
            loop {
                match rx.recv().await {
                    Ok(ev) => {
                        if ev.seq <= last_sent {
                            continue;
                        }
                        last_sent = ev.seq;
                        return Some((Ok(event_to_sse(&ev)), (bus, replay, rx, last_sent)));
                    }
                    Err(RecvError::Lagged(_)) => {
                        replay.extend(bus.replay_since(last_sent));
                        if let Some(ev) = replay.pop_front() {
                            last_sent = last_sent.max(ev.seq);
                            return Some((Ok(event_to_sse(&ev)), (bus, replay, rx, last_sent)));
                        }
                    }
                    Err(RecvError::Closed) => return None,
                }
            }
        },
    );

    Ok(Sse::new(sse_stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(5))
            .text("keep-alive"),
    ))
}
