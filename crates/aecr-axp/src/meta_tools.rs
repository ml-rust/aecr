//! `AecAxpHost` exposing the 6 thin LLM meta-tools (`find_tools`, `inspect_tools`,
//! `read_state`, `run_tool`, `approve_job`, `read_artifact`), live `HostStateStore`
//! synchronization, `ArtifactStore` byte-range slicing, and least-privilege
//! `delegate_child_session`.

use std::path::Path;
use std::sync::Arc;

use axp_core::{
    AxpRuntime, CapToken, CapabilitySet, ProviderRegistry, RuntimeCapability, SessionOptions,
};
use axp_proto::{
    ApprovalDecision, Capability, DescribeBatchResponse, EnforcementTier, IndexResponse, JobId,
    JobPayload, JobRespondResponse, JobStartRequest, JobStartResponse, SessionId,
    StateListResponse, StateReadBatchResponse,
};
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::engine::BimSessionEngine;
use crate::error::AecrAxpError;
use crate::provider::{all_aec_capabilities, build_aec_provider};

/// Content-addressed artifact metadata paired with a byte range slice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactSlice {
    /// Content-addressed lowercase hex digest.
    pub artifact_id: String,
    /// Media / MIME type (for example `"text/csv"`, `"image/svg+xml"`, `"image/png"`).
    pub media_type: String,
    /// Total byte length of the stored artifact.
    pub total_byte_len: u64,
    /// Inclusive start byte offset of this slice.
    pub start: u64,
    /// Exclusive end byte offset of this slice.
    pub end_exclusive: u64,
    /// Raw bytes for `[start, end_exclusive)`.
    pub bytes: Vec<u8>,
}

/// In-process AECR AXP host combining [`AxpRuntime`], authoritative [`BimSessionEngine`],
/// and the 6 thin LLM meta-tools (`find_tools`, `inspect_tools`, `read_state`, `run_tool`,
/// `approve_job`, `read_artifact`).
#[derive(Clone)]
pub struct AecAxpHost {
    runtime: Arc<AxpRuntime>,
    engine: Arc<BimSessionEngine>,
}

impl std::fmt::Debug for AecAxpHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AecAxpHost")
            .field("revision", &self.engine.revision())
            .finish_non_exhaustive()
    }
}

impl AecAxpHost {
    /// Creates a new in-process [`AecAxpHost`] wrapping `engine`, registers the `"aec"`
    /// provider, and publishes all 10 initial `HostStateStore` snapshots.
    pub fn new(engine: Arc<BimSessionEngine>) -> Result<Self, AecrAxpError> {
        let runtime = Arc::new(AxpRuntime::with_registry(ProviderRegistry::new()));
        let provider = build_aec_provider(Arc::clone(&engine), runtime.state().clone())?;
        runtime.register_provider(provider)?;
        engine.sync_state_store(runtime.state());
        Ok(Self { runtime, engine })
    }

    /// Borrows the underlying [`Arc<AxpRuntime>`].
    #[must_use]
    pub fn runtime(&self) -> &Arc<AxpRuntime> {
        &self.runtime
    }

    /// Borrows the authoritative [`Arc<BimSessionEngine>`].
    #[must_use]
    pub fn engine(&self) -> &Arc<BimSessionEngine> {
        &self.engine
    }

    /// Publishes all 10 live JSON state snapshots from [`BimSessionEngine`] into the runtime's
    /// [`axp_core::HostStateStore`].
    pub fn sync_state_store(&self) {
        self.engine.sync_state_store(self.runtime.state());
    }

    fn attach_engine_revision(&self, session_id: &SessionId) {
        let rev_tag = self.engine.revision_tag();
        if let Some(session_arc) = self.runtime.sessions().get(session_id) {
            let mut guard = session_arc
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.current_revision = Some(rev_tag);
        }
    }

    /// Opens a least-privilege session with `EnforcementTier::DevNone`,
    /// `SessionOptions { allow_in_process_providers: true }`, and explicit capability grants.
    pub fn open_session(
        &self,
        workspace: impl AsRef<Path>,
        capabilities: Option<CapabilitySet>,
    ) -> Result<(SessionId, CapToken), AecrAxpError> {
        let caps = capabilities.unwrap_or_else(|| CapabilitySet::new(all_aec_capabilities()));
        let (sid, token) = self.runtime.open_session(
            workspace,
            EnforcementTier::DevNone,
            caps,
            SessionOptions {
                allow_in_process_providers: true,
            },
        )?;
        self.sync_state_store();
        self.attach_engine_revision(&sid);
        Ok((sid, token))
    }

    /// Delegates a least-privilege child session restricted to `subset_tools` with optional TTL.
    pub fn delegate_child_session(
        &self,
        parent_id: &SessionId,
        subset_tools: &[&str],
        ttl_secs: Option<u64>,
    ) -> Result<(SessionId, EnforcementTier, CapToken), AecrAxpError> {
        let caps: Vec<Capability> = subset_tools
            .iter()
            .map(|name| Capability(format!("tool:{name}")))
            .collect();
        let (child_id, tier, token) =
            self.runtime
                .delegate_session(parent_id, &caps, ttl_secs, Some(true))?;
        self.attach_engine_revision(&child_id);
        Ok((child_id, tier, token))
    }

    /// Closes a session and any delegated child sessions, returning cancelled job count.
    pub fn close(&self, session_id: &SessionId) -> Result<usize, AecrAxpError> {
        Ok(self.runtime.close_session(session_id)?)
    }

    /// Lists available host state URIs for `session_id`, optionally filtered by `prefix`.
    pub fn list_state(
        &self,
        session_id: &SessionId,
        prefix: Option<&str>,
    ) -> Result<StateListResponse, AecrAxpError> {
        Ok(self.runtime.list_state(session_id, prefix)?)
    }

    // ── The 6 Thin LLM Meta-Tools ────────────────────────────────────────────

    /// Meta-tool 1 (`find_tools`): discovers session-visible capabilities by query and namespace.
    pub fn find_tools(
        &self,
        session_id: &SessionId,
        query: Option<&str>,
        namespace: Option<&str>,
        limit: Option<usize>,
    ) -> Result<IndexResponse, AecrAxpError> {
        Ok(self
            .runtime
            .index_filtered_with_query(session_id, namespace, query, None, limit)?)
    }

    /// Meta-tool 2 (`inspect_tools`): fetches signatures, JSON Schemas, and annotations on demand.
    pub fn inspect_tools(
        &self,
        session_id: &SessionId,
        names: &[String],
    ) -> Result<DescribeBatchResponse, AecrAxpError> {
        Ok(self.runtime.describe_batch(session_id, names)?)
    }

    /// Meta-tool 3 (`read_state`): reads one or more live host state snapshots by URI.
    pub fn read_state(
        &self,
        session_id: &SessionId,
        uris: &[String],
    ) -> Result<StateReadBatchResponse, AecrAxpError> {
        self.sync_state_store();
        Ok(self.runtime.read_state_batch(session_id, uris)?)
    }

    /// Meta-tool 4 (`run_tool`): invokes a named capability with optional dry-run,
    /// optimistic revision guard, and bounded synchronous wait.
    pub async fn run_tool(
        &self,
        session_id: &SessionId,
        name: impl Into<String>,
        params: Value,
        dry_run: bool,
        expected_revision: Option<String>,
        wait_ms: Option<u64>,
    ) -> Result<JobStartResponse, AecrAxpError> {
        let req = JobStartRequest {
            session_id: session_id.clone(),
            cap_token: String::new(),
            payload: JobPayload::Capability {
                name: name.into(),
                params,
            },
            cwd: None,
            capabilities: Vec::new(),
            idempotency_key: None,
            dry_run,
            expected_revision,
            wait_ms,
        };
        Ok(self.runtime.start_job_response(&req).await?)
    }

    /// Meta-tool 5 (`approve_job`): resolves a pending approval prompt on a paused job.
    pub fn approve_job(
        &self,
        session_id: &SessionId,
        job_id: &JobId,
        approval_id: impl Into<String>,
        decision: ApprovalDecision,
        input: Option<Value>,
    ) -> Result<JobRespondResponse, AecrAxpError> {
        Ok(self
            .runtime
            .respond_approval(session_id, job_id, approval_id, decision, input)?)
    }

    /// Meta-tool 6 (`read_artifact`): reads a content-addressed artifact or byte range
    /// `[start_byte, end_byte)` from the runtime's [`axp_core::ArtifactStore`].
    pub fn read_artifact(
        &self,
        artifact_id: &str,
        start_byte: Option<u64>,
        end_byte: Option<u64>,
    ) -> Result<ArtifactSlice, AecrAxpError> {
        let store = self.runtime.artifacts();
        let artifact = store.get(artifact_id).ok_or_else(|| {
            AecrAxpError::ArtifactNotFound(format!("AXP artifact `{artifact_id}` not found"))
        })?;
        let total = artifact.meta.byte_len;
        let range_start = start_byte.unwrap_or(0);
        let range_end = end_byte.unwrap_or(total);
        let slice: Bytes = store
            .get_range(artifact_id, range_start, range_end)
            .ok_or_else(|| {
                AecrAxpError::ArtifactNotFound(format!(
                    "invalid byte range [{range_start}, {range_end}) for artifact `{artifact_id}` (len {total})"
                ))
            })?;

        Ok(ArtifactSlice {
            artifact_id: artifact.meta.id,
            media_type: artifact.meta.media_type,
            total_byte_len: total,
            start: range_start,
            end_exclusive: range_end,
            bytes: slice.to_vec(),
        })
    }
}

/// Builds a [`CapabilitySet`] restricted to `tool_names`.
#[must_use]
pub fn capability_set_for_tools(tool_names: &[&str]) -> CapabilitySet {
    CapabilitySet::new(
        tool_names
            .iter()
            .map(|name| RuntimeCapability::Tool((*name).to_owned()))
            .collect(),
    )
}
