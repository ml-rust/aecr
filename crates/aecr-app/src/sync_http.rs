//! Live HTTP synchronization client connecting `AECR Studio` to `aecr-sync --features server`.

use std::time::{SystemTime, UNIX_EPOCH};

use aecr_pig::{ActorId, CommandBus, ContentHash, NodeId, RevisionId};
use aecr_sync::{CdeState, DeltaEnvelope, SyncApplyOutcome, SyncError, apply_delta, export_delta};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};

use crate::cde::DEFAULT_ACTOR;
use crate::error::AppError;

#[derive(Debug, Deserialize)]
struct HealthWire {
    status: String,
    revision: RevisionId,
    root_hash: String,
    cde_state: CdeState,
}

#[derive(Debug, Serialize)]
struct AcquireWorksetWireReq<'a> {
    actor: &'a ActorId,
    nodes: Vec<u64>,
    timestamp_utc_ns: u64,
}

#[derive(Debug, Deserialize)]
struct AcquireWorksetWireResp {
    actor: ActorId,
    nodes: Vec<NodeId>,
}

#[derive(Debug, Serialize)]
struct ReleaseWorksetWireReq<'a> {
    actor: &'a ActorId,
    nodes: Option<Vec<u64>>,
}

#[derive(Debug, Deserialize)]
struct ReleaseWorksetWireResp {
    actor: ActorId,
    released: Vec<NodeId>,
}

#[derive(Debug, Serialize)]
struct PushDeltaWireReq<'a> {
    actor: &'a ActorId,
    envelope: &'a DeltaEnvelope,
}

#[derive(Debug, Deserialize)]
struct PushDeltaWireResp {
    outcome: SyncApplyOutcome,
    revision: RevisionId,
    root_hash: String,
}

#[derive(Debug, Deserialize)]
struct ErrorWire {
    error: String,
}

/// Checks remote sync server health (`GET /health`) and returns a concise status summary.
pub async fn sync_health(base_url: &str) -> Result<String, AppError> {
    let base = normalize_base_url(base_url)?;
    let client = build_client()?;
    let health = fetch_health(&client, base).await?;
    let short_hash = health.root_hash.get(..12).unwrap_or(&health.root_hash);
    Ok(format!(
        "{} (rev {}, {}, root {short_hash})",
        health.status,
        health.revision.get(),
        health.cde_state
    ))
}

/// Acquires exclusive remote workset borrow leases on `nodes` (`POST /worksets/acquire`).
pub async fn sync_remote_borrow(
    base_url: &str,
    actor: &ActorId,
    nodes: &[NodeId],
) -> Result<String, AppError> {
    if nodes.is_empty() {
        return Err(AppError::NoSelection);
    }
    let base = normalize_base_url(base_url)?;
    let client = build_client()?;
    let url = format!("{base}/worksets/acquire");
    let payload = AcquireWorksetWireReq {
        actor,
        nodes: nodes.iter().map(|id| id.get()).collect(),
        timestamp_utc_ns: now_utc_ns(),
    };

    let response = client
        .post(&url)
        .json(&payload)
        .send()
        .await
        .map_err(|err| AppError::SyncHttp(format!("POST {url} failed: {err}")))?;

    let resp: AcquireWorksetWireResp = decode_json_or_error(response, &url).await?;
    Ok(format!(
        "Borrowed {} remote node(s) as '{}'",
        resp.nodes.len(),
        resp.actor.as_str()
    ))
}

/// Releases remote workset borrow leases held by `actor` (`POST /worksets/release`).
///
/// Passing an empty `nodes` slice releases every lease held by `actor`.
pub async fn sync_remote_release(
    base_url: &str,
    actor: &ActorId,
    nodes: &[NodeId],
) -> Result<String, AppError> {
    let base = normalize_base_url(base_url)?;
    let client = build_client()?;
    let url = format!("{base}/worksets/release");
    let payload = ReleaseWorksetWireReq {
        actor,
        nodes: if nodes.is_empty() {
            None
        } else {
            Some(nodes.iter().map(|id| id.get()).collect())
        },
    };

    let response = client
        .post(&url)
        .json(&payload)
        .send()
        .await
        .map_err(|err| AppError::SyncHttp(format!("POST {url} failed: {err}")))?;

    let resp: ReleaseWorksetWireResp = decode_json_or_error(response, &url).await?;
    Ok(format!(
        "Released {} remote workset lock(s) for '{}'",
        resp.released.len(),
        resp.actor.as_str()
    ))
}

/// Exports local Merkle-DAG deltas from `bus` and pushes them to `POST /delta/push`.
///
/// Uses the actor from the latest pushed transaction record (falling back to `"local-engineer"`).
pub async fn sync_remote_push(base_url: &str, bus: &CommandBus) -> Result<String, AppError> {
    let actor = bus
        .history()
        .last()
        .map(|rec| rec.actor.clone())
        .unwrap_or_else(|| ActorId::new(DEFAULT_ACTOR));
    sync_remote_push_as(base_url, &actor, bus).await
}

/// Exports local Merkle-DAG deltas from `bus` and pushes them as `actor` to `POST /delta/push`.
pub async fn sync_remote_push_as(
    base_url: &str,
    actor: &ActorId,
    bus: &CommandBus,
) -> Result<String, AppError> {
    let base = normalize_base_url(base_url)?;
    let client = build_client()?;
    let health = fetch_health(&client, base).await?;
    let server_root = parse_hex_hash(&health.root_hash)?;
    let local_root = bus.graph().root_hash();

    if local_root == server_root {
        return Ok(format!(
            "Already up to date with server (rev {})",
            health.revision.get()
        ));
    }

    let envelope = match export_delta(bus, server_root) {
        Ok(env) => env,
        Err(SyncError::UnknownBaseHash(_)) => {
            let ancestor = find_common_ancestor(&client, base, bus)
                .await?
                .ok_or(SyncError::UnknownBaseHash(server_root))?;
            export_delta(bus, ancestor)?
        }
        Err(err) => return Err(err.into()),
    };

    let url = format!("{base}/delta/push");
    let payload = PushDeltaWireReq {
        actor,
        envelope: &envelope,
    };
    let response = client
        .post(&url)
        .json(&payload)
        .send()
        .await
        .map_err(|err| AppError::SyncHttp(format!("POST {url} failed: {err}")))?;

    let resp: PushDeltaWireResp = decode_json_or_error(response, &url).await?;
    let short_hash = resp.root_hash.get(..12).unwrap_or(&resp.root_hash);
    Ok(format!(
        "{} -> rev {} (root {short_hash})",
        format_apply_outcome(&resp.outcome),
        resp.revision.get()
    ))
}

/// Pulls missing Merkle-DAG deltas from `GET /delta?since=<root>` and merges them into `bus`.
///
/// Returns the number of remote transactions applied onto `bus` (`0` when already up to date).
pub async fn sync_remote_pull(base_url: &str, bus: &mut CommandBus) -> Result<usize, AppError> {
    let base = normalize_base_url(base_url)?;
    let client = build_client()?;
    let local_root = bus.graph().root_hash();

    let envelope = match fetch_delta(&client, base, local_root).await? {
        Some(env) => env,
        None => {
            let mut found = None;
            for rec in bus.history().iter().rev() {
                if let Some(env) = fetch_delta(&client, base, rec.pre_root_hash).await? {
                    found = Some(env);
                    break;
                }
            }
            found.ok_or(SyncError::UnknownBaseHash(local_root))?
        }
    };

    let outcome = apply_delta(bus, &envelope)?;
    let applied = match outcome {
        SyncApplyOutcome::AlreadyUpToDate => 0,
        SyncApplyOutcome::FastForwarded {
            applied_records, ..
        }
        | SyncApplyOutcome::MergedClean {
            applied_records, ..
        } => applied_records,
        SyncApplyOutcome::Conflicts {
            merged_non_conflicting,
            ..
        } => merged_non_conflicting,
    };
    Ok(applied)
}

pub(crate) fn normalize_base_url(base_url: &str) -> Result<&str, AppError> {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(AppError::InvalidInput(
            "sync server URL must not be empty".to_owned(),
        ));
    }
    Ok(trimmed)
}

fn build_client() -> Result<reqwest::Client, AppError> {
    reqwest::Client::builder()
        .build()
        .map_err(|err| AppError::SyncHttp(format!("failed to construct HTTP client: {err}")))
}

async fn fetch_health(client: &reqwest::Client, base: &str) -> Result<HealthWire, AppError> {
    let url = format!("{base}/health");
    let response = client
        .get(&url)
        .send()
        .await
        .map_err(|err| AppError::SyncHttp(format!("GET {url} failed: {err}")))?;
    decode_json_or_error(response, &url).await
}

async fn fetch_delta(
    client: &reqwest::Client,
    base: &str,
    since: ContentHash,
) -> Result<Option<DeltaEnvelope>, AppError> {
    let url = format!("{base}/delta?since={}", since.to_hex());
    let response = client
        .get(&url)
        .send()
        .await
        .map_err(|err| AppError::SyncHttp(format!("GET {url} failed: {err}")))?;

    if response.status() == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let env: DeltaEnvelope = decode_json_or_error(response, &url).await?;
    Ok(Some(env))
}

async fn find_common_ancestor(
    client: &reqwest::Client,
    base: &str,
    bus: &CommandBus,
) -> Result<Option<ContentHash>, AppError> {
    for rec in bus.history().iter().rev() {
        if fetch_delta(client, base, rec.pre_root_hash)
            .await?
            .is_some()
        {
            return Ok(Some(rec.pre_root_hash));
        }
    }
    Ok(None)
}

async fn decode_json_or_error<T: for<'de> Deserialize<'de>>(
    response: reqwest::Response,
    url: &str,
) -> Result<T, AppError> {
    let status = response.status();
    if !status.is_success() {
        let body = response
            .text()
            .await
            .unwrap_or_else(|_| "<unreadable error body>".to_owned());
        let message = serde_json::from_str::<ErrorWire>(&body)
            .map(|e| e.error)
            .unwrap_or(body);
        return Err(AppError::SyncHttp(format!(
            "HTTP {} from {url}: {message}",
            status.as_u16()
        )));
    }

    response
        .json::<T>()
        .await
        .map_err(|err| AppError::SyncHttp(format!("invalid JSON response from {url}: {err}")))
}

fn format_apply_outcome(outcome: &SyncApplyOutcome) -> String {
    match outcome {
        SyncApplyOutcome::AlreadyUpToDate => "Already up to date".to_owned(),
        SyncApplyOutcome::FastForwarded {
            applied_records, ..
        } => format!("Pushed {applied_records} transaction(s) (fast-forward)"),
        SyncApplyOutcome::MergedClean {
            applied_records, ..
        } => format!("Merged {applied_records} transaction(s) cleanly"),
        SyncApplyOutcome::Conflicts {
            conflicts,
            merged_non_conflicting,
        } => format!(
            "Merged {merged_non_conflicting} transaction(s) with {} conflict(s)",
            conflicts.len()
        ),
    }
}

fn now_utc_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn parse_hex_hash(hex: &str) -> Result<ContentHash, AppError> {
    let bytes = hex.trim().as_bytes();
    if bytes.len() != 64 {
        return Err(AppError::SyncHttp(format!(
            "invalid 64-hex root hash from sync server: '{hex}'"
        )));
    }
    let mut out = [0_u8; 32];
    for (slot, &[hi, lo]) in out.iter_mut().zip(bytes.as_chunks::<2>().0) {
        let (Some(hi_n), Some(lo_n)) = (hex_nibble(hi), hex_nibble(lo)) else {
            return Err(AppError::SyncHttp(format!(
                "non-hex digit in root hash from sync server: '{hex}'"
            )));
        };
        *slot = (hi_n << 4) | lo_n;
    }
    Ok(ContentHash::from_bytes(out))
}

const fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use aecr_pig::{
        ActorId, Command, CommandBus, ContentHash, ElementGuid, NodeId, NodeKind, NodePayload,
        PigNode,
    };
    use aecr_sync::{CdeState, ContainerId, ContainerMetadata, SuitabilityCode, SyncServerState};
    use tokio::net::TcpListener;

    use super::{
        sync_health, sync_remote_borrow, sync_remote_pull, sync_remote_push, sync_remote_release,
    };
    use crate::error::AppError;

    fn sample_box(id: u64, width: f64) -> PigNode {
        PigNode {
            id: NodeId(id),
            guid: ElementGuid::from_seed(&id.to_le_bytes()),
            name: format!("Wall_{id}"),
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

    fn seeded_bus() -> Result<CommandBus, AppError> {
        let mut bus = CommandBus::new();
        let lead = ActorId::new("lead");
        let _ = bus.apply_batch(
            lead,
            100,
            vec![
                Command::UpsertNode {
                    node: sample_box(10, 4.0),
                },
                Command::UpsertNode {
                    node: sample_box(11, 5.0),
                },
            ],
        )?;
        Ok(bus)
    }

    async fn spawn_sync_server(
        bus: CommandBus,
        metadata: ContainerMetadata,
    ) -> Result<(String, SyncServerState, tokio::task::JoinHandle<()>), AppError> {
        let state = SyncServerState::new(bus, metadata);
        let app = aecr_sync::router(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok((format!("http://{addr}"), state, handle))
    }

    #[tokio::test]
    async fn multi_actor_borrow_conflict_release_handoff_push_pull_convergence()
    -> Result<(), AppError> {
        let seed = seeded_bus()?;
        let id = ContainerId::parse("AECR-ARC-ZZ-00-M3-A-0001")?;
        let meta = ContainerMetadata::new_wip(
            id,
            "P01.01",
            seed.graph().revision(),
            seed.graph().root_hash(),
        );
        let (base_url, server_state, server_handle) = spawn_sync_server(seed.clone(), meta).await?;

        let health = sync_health(&base_url).await?;
        assert!(health.starts_with("ok "));
        assert!(health.contains(&CdeState::WorkInProgress.to_string()));

        let alice = ActorId::new("alice-arch");
        let bob = ActorId::new("bob-struct");
        let mut bus_a = seed.clone();
        let mut bus_b = seed;

        // 1. Alice borrows NodeId(10); Bob is blocked with HTTP 423 Locked.
        let borrow_a = sync_remote_borrow(&base_url, &alice, &[NodeId(10)]).await?;
        assert!(borrow_a.contains("Borrowed 1"));

        let conflict = sync_remote_borrow(&base_url, &bob, &[NodeId(10)]).await;
        assert!(matches!(
            conflict,
            Err(AppError::SyncHttp(ref msg)) if msg.contains("HTTP 423")
        ));

        // 2. Alice mutates NodeId(10) and pushes to the server.
        let _ = bus_a.apply(
            alice.clone(),
            200,
            Command::SetPayload {
                id: NodeId(10),
                payload: NodePayload::BoxSolid {
                    origin: [0.0, 0.0, 0.0],
                    size: [6.5, 0.25, 3.0],
                },
            },
        )?;
        let push_a = sync_remote_push(&base_url, &bus_a).await?;
        assert!(push_a.contains("fast-forward"));

        // 3. Alice releases NodeId(10) so Bob can acquire the handoff lease.
        let rel_a = sync_remote_release(&base_url, &alice, &[NodeId(10)]).await?;
        assert!(rel_a.contains("Released 1"));

        let borrow_b = sync_remote_borrow(&base_url, &bob, &[NodeId(10)]).await?;
        assert!(borrow_b.contains("Borrowed 1"));

        // 4. Bob pulls Alice's edit and converges to identical Merkle root hash.
        let pulled_b = sync_remote_pull(&base_url, &mut bus_b).await?;
        assert_eq!(pulled_b, 1);
        assert_eq!(bus_b.graph().root_hash(), bus_a.graph().root_hash());

        // 5. Bob edits NodeId(10) and adds NodeId(12), pushes, and Alice pulls to converge.
        let _ = bus_b.apply(
            bob.clone(),
            300,
            Command::SetPayload {
                id: NodeId(10),
                payload: NodePayload::BoxSolid {
                    origin: [0.0, 0.0, 0.0],
                    size: [7.2, 0.30, 3.2],
                },
            },
        )?;
        let _ = bus_b.apply(
            bob.clone(),
            310,
            Command::UpsertNode {
                node: sample_box(12, 2.5),
            },
        )?;
        let push_b = sync_remote_push(&base_url, &bus_b).await?;
        assert!(push_b.contains("2 transaction(s)"));

        let pulled_a = sync_remote_pull(&base_url, &mut bus_a).await?;
        assert_eq!(pulled_a, 2);
        assert_eq!(bus_a.graph().root_hash(), bus_b.graph().root_hash());

        let server_root = server_state.room().read().await.bus.graph().root_hash();
        assert_eq!(bus_a.graph().root_hash(), server_root);
        assert_eq!(bus_b.graph().root_hash(), server_root);

        // 6. Re-pulling when already converged returns 0 applied records.
        let noop_pull = sync_remote_pull(&base_url, &mut bus_a).await?;
        assert_eq!(noop_pull, 0);

        let _ = sync_remote_release(&base_url, &bob, &[]).await?;
        server_handle.abort();
        Ok(())
    }

    #[tokio::test]
    async fn diverged_branches_converge_via_http_push_and_pull() -> Result<(), AppError> {
        let seed = seeded_bus()?;
        let id = ContainerId::parse("AECR-STR-ZZ-00-M3-S-0002")?;
        let meta = ContainerMetadata::new_wip(
            id,
            "P01.01",
            seed.graph().revision(),
            seed.graph().root_hash(),
        );
        let (base_url, server_state, server_handle) = spawn_sync_server(seed.clone(), meta).await?;

        let alice = ActorId::new("alice");
        let bob = ActorId::new("bob");
        let mut bus_a = seed.clone();
        let mut bus_b = seed;

        // Alice modifies NodeId(10) and pushes first.
        let _ = bus_a.apply(
            alice,
            200,
            Command::SetPayload {
                id: NodeId(10),
                payload: NodePayload::BoxSolid {
                    origin: [0.0, 0.0, 0.0],
                    size: [5.5, 0.25, 3.0],
                },
            },
        )?;
        let _ = sync_remote_push(&base_url, &bus_a).await?;

        // Bob modifies disjoint NodeId(11) without pulling first, then pushes -> clean merge on server.
        let _ = bus_b.apply(
            bob,
            250,
            Command::SetPayload {
                id: NodeId(11),
                payload: NodePayload::BoxSolid {
                    origin: [1.0, 0.0, 0.0],
                    size: [6.0, 0.25, 3.0],
                },
            },
        )?;
        let push_b = sync_remote_push(&base_url, &bus_b).await?;
        assert!(push_b.contains("Merged 1 transaction(s) cleanly"));

        // Both clients pull from server and converge to the exact same Merkle root hash.
        let _ = sync_remote_pull(&base_url, &mut bus_a).await?;
        let _ = sync_remote_pull(&base_url, &mut bus_b).await?;
        let server_root = server_state.room().read().await.bus.graph().root_hash();
        assert_eq!(bus_a.graph().root_hash(), server_root);
        assert_eq!(bus_b.graph().root_hash(), server_root);

        server_handle.abort();
        Ok(())
    }

    #[tokio::test]
    async fn immutable_published_container_rejects_borrow_with_http_409() -> Result<(), AppError> {
        let seed = seeded_bus()?;
        let id = ContainerId::parse("AECR-ARC-ZZ-00-M3-A-0003")?;
        let mut meta = ContainerMetadata::new_wip(
            id,
            "P01.01",
            seed.graph().revision(),
            seed.graph().root_hash(),
        );
        meta.state = CdeState::Published;
        meta.suitability = SuitabilityCode::A1;
        let (base_url, _server_state, server_handle) = spawn_sync_server(seed, meta).await?;

        let err = sync_remote_borrow(&base_url, &ActorId::new("alice"), &[NodeId(10)]).await;
        assert!(matches!(
            err,
            Err(AppError::SyncHttp(ref msg)) if msg.contains("HTTP 409")
        ));

        server_handle.abort();
        Ok(())
    }
}
