//! Three-tier verification state machine, diagnostics, waivers, and CDE promotion gate.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::error::PigError;
use crate::ids::{ActorId, NodeId, RevisionId};

/// Verification freshness state for deterministic and background physics/code checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum VerificationState {
    /// Check has not run for this pipeline yet.
    Unchecked,
    /// Upstream PIG node changed after the last check completed.
    Stale,
    /// Check matches the current PIG revision and passed without error diagnostics.
    FreshPass,
    /// Check matches the current PIG revision and reported one or more error diagnostics.
    FreshFail,
}

/// Execution latency tier for the deterministic verifier pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum VerificationTier {
    /// Synchronous drag preview (`< 16 ms`): constraints, GPU rigid transform, coarse AABB.
    Tier0Sync,
    /// Asynchronous commit (`< 250 ms`): dirty B-Rep rebuild, narrow clash, exact takeoff.
    Tier1Commit,
    /// Background snapshot worker: global FEA, 2D shallow-water hydraulics, thermal/MEP loops.
    Tier2Background,
}

/// Classification of deterministic engineering, geometry, and statutory verification checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum CheckKind {
    /// 2D/3D parametric geometric constraint solver satisfaction.
    ConstraintSystem,
    /// Fast broad-phase axis-aligned bounding-box clash screen.
    CoarseAabbClash,
    /// Incremental dirty-node B-Rep solid rebuild and Euler manifold check.
    BrepRebuild,
    /// Exact narrow-phase B-Rep / triangle interference check.
    NarrowClash,
    /// Deterministic geometric quantity takeoff compilation.
    GeometricTakeoff,
    /// Deterministic statutory and building code algebraic rule evaluation.
    AlgebraicCodeCheck,
    /// Background finite-element structural analysis over full snapshot.
    GlobalFea,
    /// Background 2D shallow-water stormwater and drainage simulation.
    Hydraulics2d,
    /// Background MEP thermal load and envelope thermal transfer checks.
    MepThermal,
    /// Background electrical AC power flow, IEC 60909 short-circuit, and cable sizing checks.
    ElectricalPower,
    /// Background MEP pressurized pipe network GGA hydraulic balance and velocity checks.
    MepHydraulics,
    /// Background fire sprinkler remote-area hydraulic and water-supply checks.
    FireSprinkler,
    /// Background ISO 3382 room acoustics reverberation time and IEC 60268-16 STI checks.
    MepAcoustics,
}

impl CheckKind {
    /// Returns the canonical latency tier associated with this check kind.
    pub const fn default_tier(self) -> VerificationTier {
        match self {
            Self::ConstraintSystem | Self::CoarseAabbClash => VerificationTier::Tier0Sync,
            Self::BrepRebuild
            | Self::NarrowClash
            | Self::GeometricTakeoff
            | Self::AlgebraicCodeCheck => VerificationTier::Tier1Commit,
            Self::GlobalFea
            | Self::Hydraulics2d
            | Self::MepThermal
            | Self::ElectricalPower
            | Self::MepHydraulics
            | Self::FireSprinkler
            | Self::MepAcoustics => VerificationTier::Tier2Background,
        }
    }
}

/// Severity level for verification diagnostics emitted by a check pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum DiagnosticSeverity {
    /// Informational note that does not block CDE promotion.
    Info,
    /// Non-blocking warning requiring review or acknowledgment.
    Warning,
    /// Blocking verification failure preventing WIP-to-Shared promotion unless waived.
    Error,
}

/// Actionable engineering or statutory diagnostic emitted by a verification check.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Diagnostic {
    /// Optional PIG node identifier responsible for this diagnostic.
    pub node: Option<NodeId>,
    /// Stable machine-readable diagnostic or statutory clause code.
    pub code: String,
    /// Human-readable description of the violation or notice.
    pub message: String,
    /// Severity level determining whether promotion to Shared is blocked.
    pub severity: DiagnosticSeverity,
}

/// Signed engineering waiver authorizing promotion over a specific check at an exact revision.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WaiverRecord {
    /// Verification check waived by the signer.
    pub check: CheckKind,
    /// Responsible engineer or authority signing the waiver.
    pub signer: ActorId,
    /// Explicit engineering justification recorded in the audit trail.
    pub reason: String,
    /// Exact PIG revision covered by this waiver; later edits invalidate it automatically.
    pub revision: RevisionId,
}

/// Structured result produced by a verification check pass, ready for [`VerificationPipeline`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationResult {
    /// Verification check identifier.
    pub check: CheckKind,
    /// Execution tier associated with this check.
    pub tier: VerificationTier,
    /// Snapshot revision evaluated by this check.
    pub revision: RevisionId,
    /// Resulting pass/fail freshness state.
    pub state: VerificationState,
    /// Diagnostics emitted during the check run.
    pub diagnostics: Vec<Diagnostic>,
}

impl VerificationResult {
    /// Constructs a [`VerificationResult`] for `check` at `revision` from its `diagnostics`.
    #[must_use]
    pub fn new(check: CheckKind, revision: RevisionId, diagnostics: Vec<Diagnostic>) -> Self {
        let has_errors = diagnostics
            .iter()
            .any(|diag| diag.severity == DiagnosticSeverity::Error);
        let state = if has_errors {
            VerificationState::FreshFail
        } else {
            VerificationState::FreshPass
        };
        Self {
            check,
            tier: check.default_tier(),
            revision,
            state,
            diagnostics,
        }
    }

    /// Returns `true` when this result passed without any [`DiagnosticSeverity::Error`].
    #[inline]
    #[must_use]
    pub const fn is_passed(&self) -> bool {
        matches!(self.state, VerificationState::FreshPass)
    }
}

/// Current verification status record tracked per [`CheckKind`] in [`VerificationPipeline`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationRecord {
    /// Verification check identifier.
    pub check: CheckKind,
    /// Assigned execution tier.
    pub tier: VerificationTier,
    /// Freshness and pass/fail state.
    pub state: VerificationState,
    /// Revision for which `state` and `diagnostics` were last computed.
    pub revision: RevisionId,
    /// Diagnostics emitted during the latest accepted check run.
    pub diagnostics: Vec<Diagnostic>,
    /// Optional signed waiver bound to a specific revision.
    pub waiver: Option<WaiverRecord>,
}

/// Stateful 3-tier verification tracker enforcing stale invalidation and CDE promotion gates.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationPipeline {
    records: BTreeMap<CheckKind, VerificationRecord>,
    watched_nodes: BTreeMap<CheckKind, BTreeSet<NodeId>>,
}

impl VerificationPipeline {
    /// Creates an empty [`VerificationPipeline`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `check` at `tier` as a global check invalidated by any graph edit.
    pub fn register_check(&mut self, check: CheckKind, tier: VerificationTier) {
        self.watched_nodes.entry(check).or_default();
        self.records
            .entry(check)
            .and_modify(|rec| rec.tier = tier)
            .or_insert_with(|| VerificationRecord {
                check,
                tier,
                state: VerificationState::Unchecked,
                revision: RevisionId::ZERO,
                diagnostics: Vec::new(),
                waiver: None,
            });
    }

    /// Registers `check` at `tier` watching a specific subset of PIG `nodes`.
    ///
    /// An empty `nodes` slice watches the whole graph globally.
    pub fn register_check_for_nodes(
        &mut self,
        check: CheckKind,
        tier: VerificationTier,
        nodes: &[NodeId],
    ) {
        self.register_check(check, tier);
        let entry = self.watched_nodes.entry(check).or_default();
        entry.clear();
        entry.extend(nodes.iter().copied());
    }

    /// Marks checks affected by `dirty_nodes` as [`VerificationState::Stale`].
    ///
    /// Checks in [`VerificationState::Unchecked`] stay unchecked until their first execution.
    pub fn mark_stale_for_nodes(&mut self, dirty_nodes: &[NodeId]) {
        if dirty_nodes.is_empty() {
            return;
        }
        for (check, rec) in &mut self.records {
            let watches = self.watched_nodes.get(check);
            let impacted = match watches {
                None => true,
                Some(set) if set.is_empty() => true,
                Some(set) => dirty_nodes.iter().any(|id| set.contains(id)),
            };
            if impacted {
                if matches!(
                    rec.state,
                    VerificationState::FreshPass | VerificationState::FreshFail
                ) {
                    rec.state = VerificationState::Stale;
                }
                rec.waiver = None;
            }
        }
    }

    /// Records the result of a completed verification pass.
    ///
    /// Background or delayed results whose `result_revision != current_revision` are silently
    /// dropped and return `false` so stale results never overwrite newer graph edits.
    pub fn record_result(
        &mut self,
        check: CheckKind,
        result_revision: RevisionId,
        current_revision: RevisionId,
        diagnostics: Vec<Diagnostic>,
    ) -> bool {
        if result_revision != current_revision {
            return false;
        }

        let has_errors = diagnostics
            .iter()
            .any(|diag| diag.severity == DiagnosticSeverity::Error);
        let state = if has_errors {
            VerificationState::FreshFail
        } else {
            VerificationState::FreshPass
        };

        let rec = self
            .records
            .entry(check)
            .or_insert_with(|| VerificationRecord {
                check,
                tier: check.default_tier(),
                state,
                revision: result_revision,
                diagnostics: Vec::new(),
                waiver: None,
            });
        rec.state = state;
        rec.revision = result_revision;
        rec.diagnostics = diagnostics;
        if rec
            .waiver
            .as_ref()
            .is_some_and(|waiver| waiver.revision != current_revision)
        {
            rec.waiver = None;
        }
        true
    }

    /// Records a structured [`VerificationResult`] if its revision matches `current_revision`.
    pub fn record_verification_result(
        &mut self,
        result: &VerificationResult,
        current_revision: RevisionId,
    ) -> bool {
        self.record_result(
            result.check,
            result.revision,
            current_revision,
            result.diagnostics.clone(),
        )
    }

    /// Attaches a signed [`WaiverRecord`] to a check for an explicit revision.
    pub fn waive_check(&mut self, waiver: WaiverRecord) -> Result<(), PigError> {
        if waiver.reason.trim().is_empty() {
            return Err(PigError::InvalidParameter(
                "waiver reason must not be empty".to_owned(),
            ));
        }
        let check = waiver.check;
        let rec = self
            .records
            .entry(check)
            .or_insert_with(|| VerificationRecord {
                check,
                tier: check.default_tier(),
                state: VerificationState::Unchecked,
                revision: RevisionId::ZERO,
                diagnostics: Vec::new(),
                waiver: None,
            });
        rec.waiver = Some(waiver);
        Ok(())
    }

    /// Evaluates whether the model at `current_revision` may promote from WIP to Shared CDE state.
    ///
    /// Rejects promotion when `orphaned_anchors > 0` or any registered check is unchecked, stale,
    /// or failing at `current_revision` without an active revision-matched [`WaiverRecord`].
    pub fn can_promote_to_shared(
        &self,
        current_revision: RevisionId,
        orphaned_anchors: usize,
    ) -> Result<(), Vec<Diagnostic>> {
        let mut blocking: Vec<Diagnostic> = Vec::new();

        if orphaned_anchors > 0 {
            blocking.push(check_error_diagnostic(
                "ORPHANED_ANCHORS",
                format!(
                    "{orphaned_anchors} orphaned datum anchor(s) must be rehosted before promotion"
                ),
            ));
        }

        for (&check, rec) in &self.records {
            let waived = matches!(&rec.waiver, Some(w) if w.revision == current_revision);
            if !waived {
                push_check_blocking_diagnostics(check, rec, current_revision, &mut blocking);
            }
        }

        if blocking.is_empty() {
            Ok(())
        } else {
            Err(blocking)
        }
    }

    /// Returns the [`VerificationRecord`] for `check`, if registered.
    #[inline]
    pub fn get(&self, check: CheckKind) -> Option<&VerificationRecord> {
        self.records.get(&check)
    }

    /// Returns all registered verification records ordered by [`CheckKind`].
    #[inline]
    pub fn records(&self) -> &BTreeMap<CheckKind, VerificationRecord> {
        &self.records
    }
}

fn check_error_diagnostic(code: &str, message: String) -> Diagnostic {
    Diagnostic {
        node: None,
        code: code.to_owned(),
        message,
        severity: DiagnosticSeverity::Error,
    }
}

fn push_check_blocking_diagnostics(
    check: CheckKind,
    rec: &VerificationRecord,
    current_revision: RevisionId,
    blocking: &mut Vec<Diagnostic>,
) {
    if rec.revision != current_revision {
        let code = match rec.state {
            VerificationState::Unchecked => "CHECK_UNCHECKED",
            VerificationState::Stale
            | VerificationState::FreshPass
            | VerificationState::FreshFail => "CHECK_STALE",
        };
        blocking.push(check_error_diagnostic(
            code,
            format!(
                "check {check:?} is at revision {} instead of {current_revision}",
                rec.revision
            ),
        ));
        return;
    }

    match rec.state {
        VerificationState::FreshPass => {}
        VerificationState::Unchecked => blocking.push(check_error_diagnostic(
            "CHECK_UNCHECKED",
            format!("check {check:?} has not run for revision {current_revision}"),
        )),
        VerificationState::Stale => blocking.push(check_error_diagnostic(
            "CHECK_STALE",
            format!("check {check:?} is stale for revision {current_revision}"),
        )),
        VerificationState::FreshFail => {
            let mut pushed = false;
            for diag in &rec.diagnostics {
                if diag.severity == DiagnosticSeverity::Error {
                    blocking.push(diag.clone());
                    pushed = true;
                }
            }
            if !pushed {
                blocking.push(check_error_diagnostic(
                    "CHECK_FAILED",
                    format!("check {check:?} failed at revision {current_revision}"),
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CheckKind, Diagnostic, DiagnosticSeverity, VerificationPipeline, VerificationResult,
        VerificationState, VerificationTier, WaiverRecord,
    };
    use crate::error::PigError;
    use crate::ids::{ActorId, NodeId, RevisionId};

    #[test]
    fn stale_invalidation_and_stale_tier2_result_rejection() -> Result<(), PigError> {
        let mut pipeline = VerificationPipeline::new();
        pipeline.register_check(CheckKind::BrepRebuild, VerificationTier::Tier1Commit);
        pipeline.register_check_for_nodes(
            CheckKind::GlobalFea,
            VerificationTier::Tier2Background,
            &[NodeId(1), NodeId(2)],
        );

        let rev1 = RevisionId(1);
        assert!(pipeline.record_result(CheckKind::BrepRebuild, rev1, rev1, Vec::new()));
        assert!(pipeline.record_result(CheckKind::GlobalFea, rev1, rev1, Vec::new()));
        assert!(pipeline.can_promote_to_shared(rev1, 0).is_ok());

        // Orphaned anchors block promotion even when all checks pass.
        assert!(pipeline.can_promote_to_shared(rev1, 2).is_err());

        // Edit affecting NodeId(10) invalidates global BrepRebuild, leaves scoped GlobalFea fresh.
        pipeline.mark_stale_for_nodes(&[NodeId(10)]);
        assert_eq!(
            pipeline.get(CheckKind::BrepRebuild).map(|rec| rec.state),
            Some(VerificationState::Stale)
        );
        assert_eq!(
            pipeline.get(CheckKind::GlobalFea).map(|rec| rec.state),
            Some(VerificationState::FreshPass)
        );

        // Edit affecting NodeId(2) marks GlobalFea stale; late rev1 result is dropped.
        let rev2 = RevisionId(2);
        pipeline.mark_stale_for_nodes(&[NodeId(2)]);
        assert_eq!(
            pipeline.get(CheckKind::GlobalFea).map(|rec| rec.state),
            Some(VerificationState::Stale)
        );
        assert!(!pipeline.record_result(CheckKind::GlobalFea, rev1, rev2, Vec::new()));
        assert_eq!(
            pipeline.get(CheckKind::GlobalFea).map(|rec| rec.state),
            Some(VerificationState::Stale)
        );

        // Fresh result at rev2 updates cleanly; failing BrepRebuild blocks until waived.
        assert!(pipeline.record_result(CheckKind::GlobalFea, rev2, rev2, Vec::new()));
        assert!(pipeline.record_result(
            CheckKind::BrepRebuild,
            rev2,
            rev2,
            vec![Diagnostic {
                node: Some(NodeId(10)),
                code: "BREP_NON_MANIFOLD".to_owned(),
                message: "edge radial degree 3".to_owned(),
                severity: DiagnosticSeverity::Error,
            }],
        ));
        assert!(pipeline.can_promote_to_shared(rev2, 0).is_err());

        // Empty waiver reason is rejected.
        assert!(matches!(
            pipeline.waive_check(WaiverRecord {
                check: CheckKind::BrepRebuild,
                signer: ActorId::new("lead-eng"),
                reason: "   ".to_owned(),
                revision: rev2,
            }),
            Err(PigError::InvalidParameter(_))
        ));

        // Valid revision-matched waiver unblocks promotion for rev2, then expires at rev3.
        pipeline.waive_check(WaiverRecord {
            check: CheckKind::BrepRebuild,
            signer: ActorId::new("lead-eng"),
            reason: "Temporary construction joint modeling tolerance".to_owned(),
            revision: rev2,
        })?;
        assert!(pipeline.can_promote_to_shared(rev2, 0).is_ok());

        assert_eq!(
            CheckKind::ElectricalPower.default_tier(),
            VerificationTier::Tier2Background
        );
        assert_eq!(
            CheckKind::MepHydraulics.default_tier(),
            VerificationTier::Tier2Background
        );
        assert_eq!(
            CheckKind::FireSprinkler.default_tier(),
            VerificationTier::Tier2Background
        );

        let rev3 = RevisionId(3);
        assert!(pipeline.can_promote_to_shared(rev3, 0).is_err());
        Ok(())
    }

    #[test]
    fn hydraulics_2d_verification_result_records_into_pipeline() {
        let rev = RevisionId(4);
        let result = VerificationResult::new(
            CheckKind::Hydraulics2d,
            rev,
            vec![Diagnostic {
                node: None,
                code: "HYDRAULICS_CONTINUITY_OK".to_owned(),
                message: "continuity error 0.02% < 1%".to_owned(),
                severity: DiagnosticSeverity::Info,
            }],
        );
        assert_eq!(result.check, CheckKind::Hydraulics2d);
        assert_eq!(result.tier, VerificationTier::Tier2Background);
        assert!(result.is_passed());

        let mut pipeline = VerificationPipeline::new();
        pipeline.register_check(CheckKind::Hydraulics2d, VerificationTier::Tier2Background);
        assert!(pipeline.record_verification_result(&result, rev));
        assert!(pipeline.can_promote_to_shared(rev, 0).is_ok());

        // Stale revision result is rejected cleanly.
        assert!(!pipeline.record_verification_result(&result, RevisionId(5)));
    }
}
