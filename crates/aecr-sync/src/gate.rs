//! ISO 19650 CDE promotion gates backed by [`aecr_pig::VerificationPipeline`].

use aecr_pig::{ActorId, ContentHash, PigError, RevisionId, VerificationPipeline};

use crate::error::SyncError;
use crate::iso19650::{CdeState, ContainerMetadata, SuitabilityCode, TransitionRecord};

/// Promotes a container from [`CdeState::WorkInProgress`] to [`CdeState::Shared`].
///
/// Calls [`VerificationPipeline::can_promote_to_shared`] directly and blocks with
/// [`SyncError::PromotionBlocked`] if any check is unchecked, stale, or failing without an
/// active revision-matched waiver, or if `orphaned_anchors > 0`.
#[allow(clippy::too_many_arguments)]
pub fn promote_to_shared(
    meta: &mut ContainerMetadata,
    pipeline: &VerificationPipeline,
    current_revision: RevisionId,
    orphaned_anchors: usize,
    root_hash: ContentHash,
    actor: ActorId,
    suitability: SuitabilityCode,
    timestamp_utc_ns: u64,
    note: impl Into<String>,
) -> Result<TransitionRecord, SyncError> {
    meta.id.validate()?;
    meta.validate_transition(CdeState::Shared, suitability)?;
    pipeline
        .can_promote_to_shared(current_revision, orphaned_anchors)
        .map_err(SyncError::PromotionBlocked)?;

    let from_state = meta.state;
    meta.state = CdeState::Shared;
    meta.suitability = suitability;
    meta.graph_revision = current_revision;
    meta.root_hash = root_hash;

    Ok(push_transition_record(
        meta,
        from_state,
        CdeState::Shared,
        suitability,
        actor,
        timestamp_utc_ns,
        note.into(),
    ))
}

/// Promotes a container from [`CdeState::Shared`] to [`CdeState::Published`] with `A1..A4`.
///
/// Once published, the container becomes immutable against authoring mutations and further
/// non-archival transitions.
pub fn promote_to_published(
    meta: &mut ContainerMetadata,
    actor: ActorId,
    suitability: SuitabilityCode,
    published_revision: impl Into<String>,
    timestamp_utc_ns: u64,
    note: impl Into<String>,
) -> Result<TransitionRecord, SyncError> {
    meta.id.validate()?;
    meta.validate_transition(CdeState::Published, suitability)?;

    let rev = published_revision.into();
    if rev.trim().is_empty() {
        return Err(
            PigError::InvalidParameter("published revision must not be empty".to_owned()).into(),
        );
    }

    let from_state = meta.state;
    meta.state = CdeState::Published;
    meta.suitability = suitability;
    meta.revision = rev;

    Ok(push_transition_record(
        meta,
        from_state,
        CdeState::Published,
        suitability,
        actor,
        timestamp_utc_ns,
        note.into(),
    ))
}

/// Archives a [`CdeState::Published`] container into [`CdeState::Archived`] with [`SuitabilityCode::Cr`].
pub fn archive_container(
    meta: &mut ContainerMetadata,
    actor: ActorId,
    timestamp_utc_ns: u64,
    note: impl Into<String>,
) -> Result<TransitionRecord, SyncError> {
    meta.id.validate()?;
    meta.validate_transition(CdeState::Archived, SuitabilityCode::Cr)?;

    let from_state = meta.state;
    meta.state = CdeState::Archived;
    meta.suitability = SuitabilityCode::Cr;

    Ok(push_transition_record(
        meta,
        from_state,
        CdeState::Archived,
        SuitabilityCode::Cr,
        actor,
        timestamp_utc_ns,
        note.into(),
    ))
}

fn push_transition_record(
    meta: &mut ContainerMetadata,
    from_state: CdeState,
    to_state: CdeState,
    suitability: SuitabilityCode,
    actor: ActorId,
    timestamp_utc_ns: u64,
    note: String,
) -> TransitionRecord {
    let record = TransitionRecord {
        from_state,
        to_state,
        suitability,
        revision: meta.revision.clone(),
        actor,
        timestamp_utc_ns,
        root_hash: meta.root_hash,
        note,
    };
    meta.audit_trail.push(record.clone());
    record
}

#[cfg(test)]
mod tests {
    use aecr_pig::{
        ActorId, CheckKind, ContentHash, Diagnostic, DiagnosticSeverity, NodeId, RevisionId,
        Sha256Hasher, VerificationPipeline, VerificationTier, WaiverRecord,
    };

    use super::{archive_container, promote_to_published, promote_to_shared};
    use crate::error::SyncError;
    use crate::iso19650::{CdeState, ContainerId, ContainerMetadata, SuitabilityCode};

    #[test]
    fn promotion_gate_blocks_stale_or_failing_checks_and_unblocks_when_fresh_or_waived()
    -> Result<(), SyncError> {
        let id = ContainerId::parse("PRJ1-ARC-ZZ-01-M3-A-0001")?;
        let mut meta =
            ContainerMetadata::new_wip(id, "P01.01", RevisionId::ZERO, ContentHash::ZERO);
        let mut pipeline = VerificationPipeline::new();
        pipeline.register_check(CheckKind::BrepRebuild, VerificationTier::Tier1Commit);
        pipeline.register_check(CheckKind::AlgebraicCodeCheck, VerificationTier::Tier1Commit);

        let rev1 = RevisionId(1);
        let hash1 = Sha256Hasher::digest(b"rev1");
        let lead = ActorId::new("lead-architect");

        // Unchecked pipeline blocks WIP -> Shared.
        assert!(matches!(
            promote_to_shared(
                &mut meta,
                &pipeline,
                rev1,
                0,
                hash1,
                lead.clone(),
                SuitabilityCode::S1,
                1_000,
                "attempt unchecked",
            ),
            Err(SyncError::PromotionBlocked(_))
        ));
        assert_eq!(meta.state, CdeState::WorkInProgress);
        assert!(meta.audit_trail.is_empty());

        // Orphaned anchors block promotion even if all checks pass.
        assert!(pipeline.record_result(CheckKind::BrepRebuild, rev1, rev1, Vec::new()));
        assert!(pipeline.record_result(CheckKind::AlgebraicCodeCheck, rev1, rev1, Vec::new()));
        assert!(matches!(
            promote_to_shared(
                &mut meta,
                &pipeline,
                rev1,
                1,
                hash1,
                lead.clone(),
                SuitabilityCode::S1,
                1_100,
                "orphaned anchor",
            ),
            Err(SyncError::PromotionBlocked(_))
        ));

        // Failing check at rev2 blocks promotion until waived; stale check also blocks.
        let rev2 = RevisionId(2);
        let hash2 = Sha256Hasher::digest(b"rev2");
        pipeline.mark_stale_for_nodes(&[NodeId(1)]);
        assert!(matches!(
            promote_to_shared(
                &mut meta,
                &pipeline,
                rev2,
                0,
                hash2,
                lead.clone(),
                SuitabilityCode::S1,
                1_200,
                "stale checks",
            ),
            Err(SyncError::PromotionBlocked(_))
        ));

        assert!(pipeline.record_result(CheckKind::BrepRebuild, rev2, rev2, Vec::new()));
        assert!(pipeline.record_result(
            CheckKind::AlgebraicCodeCheck,
            rev2,
            rev2,
            vec![Diagnostic {
                node: Some(NodeId(1)),
                code: "UBBL_38".to_owned(),
                message: "corridor width below minimum".to_owned(),
                severity: DiagnosticSeverity::Error,
            }],
        ));
        assert!(matches!(
            promote_to_shared(
                &mut meta,
                &pipeline,
                rev2,
                0,
                hash2,
                lead.clone(),
                SuitabilityCode::S1,
                1_300,
                "failing code check",
            ),
            Err(SyncError::PromotionBlocked(_))
        ));

        // Waiving at rev2 unblocks WIP -> Shared.
        pipeline.waive_check(WaiverRecord {
            check: CheckKind::AlgebraicCodeCheck,
            signer: ActorId::new("principal-checker"),
            reason: "Existing heritage corridor exemption".to_owned(),
            revision: rev2,
        })?;
        let shared_tx = promote_to_shared(
            &mut meta,
            &pipeline,
            rev2,
            0,
            hash2,
            lead.clone(),
            SuitabilityCode::S2,
            1_400,
            "Issued for information",
        )?;
        assert_eq!(shared_tx.from_state, CdeState::WorkInProgress);
        assert_eq!(shared_tx.to_state, CdeState::Shared);
        assert_eq!(shared_tx.suitability, SuitabilityCode::S2);
        assert_eq!(meta.state, CdeState::Shared);
        assert_eq!(meta.graph_revision, rev2);
        assert_eq!(meta.root_hash, hash2);
        assert!(!meta.is_immutable());

        // Publish and archive enforce immutability lock afterward.
        let pub_tx = promote_to_published(
            &mut meta,
            lead.clone(),
            SuitabilityCode::A1,
            "C01",
            2_000,
            "Approved for construction",
        )?;
        assert_eq!(pub_tx.to_state, CdeState::Published);
        assert_eq!(meta.revision, "C01");
        assert!(meta.is_immutable());

        assert!(matches!(
            promote_to_shared(
                &mut meta,
                &pipeline,
                rev2,
                0,
                hash2,
                lead.clone(),
                SuitabilityCode::S1,
                2_100,
                "cannot re-share published",
            ),
            Err(SyncError::ContainerLocked(CdeState::Published))
        ));

        let arch_tx = archive_container(&mut meta, lead.clone(), 3_000, "Record archived")?;
        assert_eq!(arch_tx.to_state, CdeState::Archived);
        assert_eq!(arch_tx.suitability, SuitabilityCode::Cr);
        assert!(meta.is_immutable());
        assert_eq!(meta.audit_trail.len(), 3);

        assert!(matches!(
            archive_container(&mut meta, lead, 3_100, "double archive"),
            Err(SyncError::ContainerLocked(CdeState::Archived))
        ));
        Ok(())
    }
}
