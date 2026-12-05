//! ISO 19650 Common Data Environment (CDE) session, workset borrow locks, and promotion gate.

use aecr_pig::{
    ActorId, CheckKind, ContentHash, NodeId, RevisionId, VerificationPipeline, VerificationState,
    WaiverRecord,
};
use aecr_sync::{
    BorrowLease, CdeState, ContainerId, ContainerMetadata, SuitabilityCode, SyncError,
    WorksetRegistry, archive_container, promote_to_published, promote_to_shared,
};

use crate::error::AppError;

const DEFAULT_CONTAINER_ID: &str = "AECR-ARC-ZZ-00-M3-A-0001";
const DEFAULT_WIP_REVISION: &str = "P01.01";
pub(crate) const DEFAULT_ACTOR: &str = "local-engineer";

/// Outcome of evaluating the ISO 19650 CDE promotion gate against the verification pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromotionDecision {
    /// Target CDE transition is permitted without blocking diagnostics.
    Allowed,
    /// Target CDE transition is blocked by one or more lifecycle or verification errors.
    Blocked(Vec<String>),
}

impl PromotionDecision {
    /// Returns `true` when promotion is permitted.
    #[must_use]
    pub const fn is_allowed(&self) -> bool {
        matches!(self, Self::Allowed)
    }
}

/// ISO 19650 Common Data Environment session for the active workbench.
#[derive(Debug, Clone)]
pub struct CdeSession {
    /// ISO 19650 container metadata (ID, lifecycle state, suitability code, revision, audit trail).
    pub metadata: ContainerMetadata,
    /// Single-writer element workset borrow lease registry.
    pub worksets: WorksetRegistry,
    /// Active authoring actor identity.
    pub actor: ActorId,
    /// Optional remote CDE synchronization server endpoint URL.
    pub sync_url: Option<String>,
    /// Human-readable summary of the latest workset or CDE sync operation.
    pub last_sync_summary: String,
    published_seq: u32,
}

impl CdeSession {
    /// Creates a new WIP [`CdeSession`] bound to `revision` and `root_hash`.
    pub fn new_default(revision: RevisionId, root_hash: ContentHash) -> Result<Self, AppError> {
        let id = ContainerId::parse(DEFAULT_CONTAINER_ID)?;
        let metadata = ContainerMetadata::new_wip(id, DEFAULT_WIP_REVISION, revision, root_hash);
        Ok(Self {
            metadata,
            worksets: WorksetRegistry::new(),
            actor: ActorId::new(DEFAULT_ACTOR),
            sync_url: None,
            last_sync_summary: "Local WIP session (offline)".to_owned(),
            published_seq: 1,
        })
    }

    /// Returns the validated ISO 19650-2 container identifier.
    #[must_use]
    pub const fn container_id(&self) -> &ContainerId {
        &self.metadata.id
    }

    /// Returns the current ISO 19650 [`CdeState`].
    #[must_use]
    pub const fn state(&self) -> CdeState {
        self.metadata.state
    }

    /// Updates tracked graph revision and root hash while the container remains mutable.
    pub fn sync_graph_head(&mut self, revision: RevisionId, root_hash: ContentHash) {
        if !self.metadata.is_immutable() {
            self.metadata.graph_revision = revision;
            self.metadata.root_hash = root_hash;
        }
    }

    /// Configures the remote `aecr-sync` HTTP server base URL (stripping any trailing `/`).
    pub fn set_sync_url(&mut self, url: &str) -> Result<String, AppError> {
        let trimmed = crate::sync_http::normalize_base_url(url)?;
        self.sync_url = Some(trimmed.to_owned());
        self.last_sync_summary = format!("Sync server: {trimmed}");
        Ok(trimmed.to_owned())
    }

    /// Acquires exclusive single-writer borrow leases on `nodes` for the active actor.
    pub fn borrow_nodes(
        &mut self,
        nodes: &[NodeId],
        timestamp_utc_ns: u64,
    ) -> Result<usize, AppError> {
        if nodes.is_empty() {
            return Err(AppError::NoSelection);
        }
        if self.metadata.is_immutable() {
            return Err(SyncError::ContainerLocked(self.metadata.state).into());
        }
        self.worksets
            .acquire_batch(nodes, &self.actor, timestamp_utc_ns)?;
        let count = nodes.len();
        self.last_sync_summary = format!("Borrowed {count} node(s) as '{}'", self.actor.as_str());
        Ok(count)
    }

    /// Releases borrow leases held by the active actor on `nodes` (or all held leases if `nodes` is empty).
    pub fn release_nodes(&mut self, nodes: &[NodeId]) -> Result<usize, AppError> {
        let released = if nodes.is_empty() {
            self.worksets.release_all_for(&self.actor).len()
        } else {
            self.worksets.check_editable(nodes, &self.actor)?;
            let mut count = 0_usize;
            for &node in nodes {
                if self.worksets.owner_of(node) == Some(&self.actor) {
                    self.worksets.release(node, &self.actor)?;
                    count += 1;
                }
            }
            count
        };
        self.last_sync_summary = format!(
            "Released {released} workset lock(s) for '{}'",
            self.actor.as_str()
        );
        Ok(released)
    }

    /// Returns all active borrow leases sorted by [`NodeId`].
    #[must_use]
    pub fn active_leases(&self) -> Vec<(NodeId, BorrowLease)> {
        self.worksets
            .leases()
            .iter()
            .map(|(&id, lease)| (id, lease.clone()))
            .collect()
    }

    /// Evaluates whether the container can promote to `target` under ISO 19650 and verification rules.
    #[must_use]
    pub fn check_promotion(
        &self,
        verifier: &VerificationPipeline,
        current_revision: RevisionId,
        orphaned_anchors: usize,
        target: CdeState,
    ) -> PromotionDecision {
        let suitability = default_suitability_for(target);
        if let Err(err) = self.metadata.validate_transition(target, suitability) {
            return PromotionDecision::Blocked(vec![err.to_string()]);
        }
        if target == CdeState::Shared
            && let Err(diags) = verifier.can_promote_to_shared(current_revision, orphaned_anchors)
        {
            let reasons = diags
                .into_iter()
                .map(|d| format!("[{}] {}", d.code, d.message))
                .collect();
            return PromotionDecision::Blocked(reasons);
        }
        PromotionDecision::Allowed
    }

    /// Transitions the container to `target`, recording an optional signed waiver for `WIP -> Shared`.
    #[allow(clippy::too_many_arguments)]
    pub fn promote(
        &mut self,
        verifier: &mut VerificationPipeline,
        current_revision: RevisionId,
        orphaned_anchors: usize,
        root_hash: ContentHash,
        target: CdeState,
        waiver: Option<String>,
        timestamp_utc_ns: u64,
    ) -> Result<CdeState, AppError> {
        let waiver_reason = waiver.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let note = match waiver_reason {
            Some(reason) => format!("Promoted to {target} (waiver: {reason})"),
            None => format!("Promoted to {target}"),
        };

        match target {
            CdeState::Shared => {
                if let Some(reason) = waiver_reason {
                    let checks_to_waive: Vec<CheckKind> = verifier
                        .records()
                        .iter()
                        .filter(|(_, rec)| {
                            rec.revision != current_revision
                                || rec.state != VerificationState::FreshPass
                        })
                        .map(|(&check, _)| check)
                        .collect();
                    for check in checks_to_waive {
                        verifier.waive_check(WaiverRecord {
                            check,
                            signer: self.actor.clone(),
                            reason: reason.to_owned(),
                            revision: current_revision,
                        })?;
                    }
                }
                let _ = promote_to_shared(
                    &mut self.metadata,
                    verifier,
                    current_revision,
                    orphaned_anchors,
                    root_hash,
                    self.actor.clone(),
                    SuitabilityCode::S1,
                    timestamp_utc_ns,
                    note,
                )?;
            }
            CdeState::Published => {
                let pub_rev = format!("C{:02}", self.published_seq);
                let _ = promote_to_published(
                    &mut self.metadata,
                    self.actor.clone(),
                    SuitabilityCode::A1,
                    pub_rev,
                    timestamp_utc_ns,
                    note,
                )?;
                self.published_seq = self.published_seq.saturating_add(1);
            }
            CdeState::Archived => {
                let _ = archive_container(
                    &mut self.metadata,
                    self.actor.clone(),
                    timestamp_utc_ns,
                    note,
                )?;
            }
            CdeState::WorkInProgress => {
                return Err(SyncError::InvalidTransition {
                    from: self.metadata.state,
                    to: target,
                    suitability: SuitabilityCode::S0,
                }
                .into());
            }
        }

        self.last_sync_summary = format!(
            "CDE state -> {} ({}, rev {})",
            self.metadata.state, self.metadata.suitability, self.metadata.revision
        );
        Ok(self.metadata.state)
    }
}

const fn default_suitability_for(state: CdeState) -> SuitabilityCode {
    match state {
        CdeState::WorkInProgress => SuitabilityCode::S0,
        CdeState::Shared => SuitabilityCode::S1,
        CdeState::Published => SuitabilityCode::A1,
        CdeState::Archived => SuitabilityCode::Cr,
    }
}

#[cfg(test)]
mod tests {
    use aecr_pig::{ActorId, CheckKind, Diagnostic, DiagnosticSeverity, NodeId, VerificationTier};
    use aecr_sync::{CdeState, SyncError};

    use super::PromotionDecision;
    use crate::error::AppError;
    use crate::state::AppState;

    #[test]
    fn borrow_conflict_blocks_second_actor_and_release_allows_handoff() -> Result<(), AppError> {
        let mut state = AppState::with_demo_scene()?;
        state.select_node(Some(NodeId(10)));

        let borrowed = state.borrow_selected()?;
        assert_eq!(borrowed, 1);
        assert_eq!(
            state.cde.worksets.owner_of(NodeId(10)),
            Some(&state.cde.actor)
        );

        // Second actor cannot acquire or release NodeId(10) while held by local-engineer.
        let second = ActorId::new("peer-structural");
        let conflict = state.cde.worksets.acquire(NodeId(10), second.clone(), 999);
        assert!(matches!(
            conflict,
            Err(SyncError::ElementBorrowed {
                node: NodeId(10),
                ..
            })
        ));

        // Release hands off cleanly so second actor can acquire it.
        let released = state.release_selected()?;
        assert_eq!(released, 1);
        assert_eq!(state.cde.worksets.owner_of(NodeId(10)), None);

        state
            .cde
            .worksets
            .acquire(NodeId(10), second.clone(), 1000)?;
        assert_eq!(state.cde.worksets.owner_of(NodeId(10)), Some(&second));
        Ok(())
    }

    #[test]
    fn promotion_gate_blocks_stale_or_failing_and_unblocks_after_tier2_or_waiver()
    -> Result<(), AppError> {
        let mut state = AppState::with_demo_scene()?;

        // Register an unchecked Tier 2 check: WIP -> Shared must be blocked.
        state
            .verification
            .register_check(CheckKind::GlobalFea, VerificationTier::Tier2Background);
        let decision = state.check_cde_promotion(CdeState::Shared);
        assert!(matches!(decision, PromotionDecision::Blocked(ref r) if !r.is_empty()));
        assert!(matches!(
            state.promote_cde(CdeState::Shared, None),
            Err(AppError::Sync(SyncError::PromotionBlocked(_)))
        ));
        assert_eq!(state.cde.state(), CdeState::WorkInProgress);

        // Running live Tier 2 verification refreshes Tier 2 checks and unblocks WIP -> Shared.
        let _ = state.run_tier2_verification()?;
        assert_eq!(
            state.check_cde_promotion(CdeState::Shared),
            PromotionDecision::Allowed
        );
        let promoted = state.promote_cde(CdeState::Shared, None)?;
        assert_eq!(promoted, CdeState::Shared);

        // Shared -> Published succeeds and locks the container against further edits/borrows.
        let published = state.promote_cde(CdeState::Published, None)?;
        assert_eq!(published, CdeState::Published);
        state.select_node(Some(NodeId(10)));
        assert!(matches!(
            state.borrow_selected(),
            Err(AppError::Sync(SyncError::ContainerLocked(
                CdeState::Published
            )))
        ));

        // Fresh state with a failing check: blocked without waiver, unblocked with explicit waiver.
        let mut state2 = AppState::with_demo_scene()?;
        let rev = state2.bus.graph().revision();
        let _ = state2.verification.record_result(
            CheckKind::AlgebraicCodeCheck,
            rev,
            rev,
            vec![Diagnostic {
                node: Some(NodeId(11)),
                code: "UBBL_38".to_owned(),
                message: "corridor width below statutory minimum".to_owned(),
                severity: DiagnosticSeverity::Error,
            }],
        );
        assert!(matches!(
            state2.promote_cde(CdeState::Shared, None),
            Err(AppError::Sync(SyncError::PromotionBlocked(_)))
        ));
        let waived = state2.promote_cde(
            CdeState::Shared,
            Some("Approved heritage corridor exemption".to_owned()),
        )?;
        assert_eq!(waived, CdeState::Shared);
        Ok(())
    }
}
