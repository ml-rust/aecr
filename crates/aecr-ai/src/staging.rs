//! Deterministic dry-run Spatial Diff Staging over `aecr-pig` and `aecr-cost`.

use std::collections::BTreeMap;

use aecr_cost::{
    BoqCompiler, CostError, CurrencyCode, ElementInput, MeasureUnit, MeasurementStandard, RateBook,
    RegionCode, WorkSection, from_pig_box_node,
};
use aecr_pig::{
    ActorId, Command, CommandBus, CommandRecord, ContentHash, NodeId, NodePayload, PigNode,
};
use serde::{Deserialize, Serialize};

use crate::error::AiError;

/// Review state of one staged AI proposal group in Spatial Diff Mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiffReviewStatus {
    /// Awaiting engineer review in 3D/2D ghost overlay.
    Pending,
    /// Accepted by the engineer for commit onto the Command Bus.
    Accepted,
    /// Rejected and discarded without mutating the PIG.
    Rejected,
}

/// Previewed, non-committed mutation group produced by dry-run Spatial Diff Staging.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StagedDiffGroup {
    /// Unique monotonic identifier assigned to this staged group within the session.
    pub id: u64,
    /// Human-readable label summarizing the proposed change.
    pub label: String,
    /// Current engineer review status (`Pending`, `Accepted`, or `Rejected`).
    pub status: DiffReviewStatus,
    /// Ordered PIG commands validated in the dry-run preview.
    pub commands: Vec<Command>,
    /// Sorted identifiers of nodes newly added by this group.
    pub added_nodes: Vec<NodeId>,
    /// Sorted identifiers of existing nodes whose state or hash changed in this group.
    pub modified_nodes: Vec<NodeId>,
    /// Sorted identifiers of existing nodes removed by this group.
    pub removed_nodes: Vec<NodeId>,
    /// Optional signed integer minor-unit BOQ cost delta across affected `BoxSolid` nodes.
    pub estimated_cost_delta_minor: Option<i64>,
    /// ISO 4217 currency code for `estimated_cost_delta_minor`, when computed.
    pub currency: Option<CurrencyCode>,
    /// Exact SHA-256 graph root hash resulting from applying this group cleanly.
    pub preview_root_hash: ContentHash,
}

/// Non-mutating Spatial Diff Staging session gating AI proposals before Command Bus commit.
#[derive(Debug, Clone)]
pub struct SpatialDiffSession {
    next_group_id: u64,
    groups: Vec<StagedDiffGroup>,
}

impl Default for SpatialDiffSession {
    fn default() -> Self {
        Self::new()
    }
}

impl SpatialDiffSession {
    /// Creates an empty [`SpatialDiffSession`] with 1-based group identifiers.
    pub fn new() -> Self {
        Self {
            next_group_id: 1,
            groups: Vec::new(),
        }
    }

    /// Validates `commands` on a cloned preview [`CommandBus`] without mutating `bus`.
    ///
    /// Computes exact added, modified, and removed node lists, the resulting `preview_root_hash`,
    /// and an optional integer minor-unit cost delta (with currency) for `BoxSolid` nodes when
    /// `rate_book` and `region` are provided.
    pub fn stage_commands(
        &mut self,
        label: String,
        commands: Vec<Command>,
        bus: &CommandBus,
        rate_book: Option<&RateBook>,
        region: Option<&RegionCode>,
    ) -> Result<&StagedDiffGroup, AiError> {
        let mut preview_bus = bus.clone();
        let _preview_record =
            preview_bus.apply_batch(ActorId::new("ai-preview"), 0, commands.clone())?;

        let pre_nodes = bus.graph().nodes();
        let post_nodes = preview_bus.graph().nodes();
        let (added_nodes, modified_nodes, removed_nodes) = diff_node_sets(pre_nodes, post_nodes);

        let (estimated_cost_delta_minor, currency) = estimate_box_cost_delta_minor(
            pre_nodes,
            post_nodes,
            &added_nodes,
            &modified_nodes,
            &removed_nodes,
            rate_book,
            region,
        )?;

        let id = self.next_group_id;
        self.next_group_id = self.next_group_id.saturating_add(1);

        let group = StagedDiffGroup {
            id,
            label,
            status: DiffReviewStatus::Pending,
            commands,
            added_nodes,
            modified_nodes,
            removed_nodes,
            estimated_cost_delta_minor,
            currency,
            preview_root_hash: preview_bus.graph().root_hash(),
        };
        self.groups.push(group);
        self.groups.last().ok_or(AiError::GroupNotFound(id))
    }

    /// Marks the pending staged group `id` as [`DiffReviewStatus::Accepted`].
    pub fn accept_group(&mut self, id: u64) -> Result<(), AiError> {
        self.set_group_decision(id, DiffReviewStatus::Accepted)
    }

    /// Marks the pending staged group `id` as [`DiffReviewStatus::Rejected`].
    pub fn reject_group(&mut self, id: u64) -> Result<(), AiError> {
        self.set_group_decision(id, DiffReviewStatus::Rejected)
    }

    /// Returns all staged diff groups currently held in this session.
    #[inline]
    pub fn groups(&self) -> &[StagedDiffGroup] {
        &self.groups
    }

    /// Atomically commits all [`DiffReviewStatus::Accepted`] groups onto `bus`.
    ///
    /// Returns `Ok(None)` without touching `bus` if no groups are accepted. Committed groups are
    /// cleared from the session once `bus.apply_batch` succeeds.
    pub fn commit_accepted(
        &mut self,
        bus: &mut CommandBus,
        actor: ActorId,
        timestamp_utc_ns: u64,
    ) -> Result<Option<CommandRecord>, AiError> {
        let mut batch = Vec::new();
        for group in &self.groups {
            if group.status == DiffReviewStatus::Accepted {
                batch.extend(group.commands.iter().cloned());
            }
        }
        if batch.is_empty() {
            return Ok(None);
        }

        let record = bus.apply_batch(actor, timestamp_utc_ns, batch)?;
        self.groups
            .retain(|group| group.status != DiffReviewStatus::Accepted);
        Ok(Some(record))
    }

    fn set_group_decision(&mut self, id: u64, decision: DiffReviewStatus) -> Result<(), AiError> {
        let group = self
            .groups
            .iter_mut()
            .find(|group| group.id == id)
            .ok_or(AiError::GroupNotFound(id))?;
        if group.status != DiffReviewStatus::Pending {
            return Err(AiError::GroupAlreadyDecided(id));
        }
        group.status = decision;
        Ok(())
    }
}

fn diff_node_sets(
    pre_nodes: &BTreeMap<NodeId, PigNode>,
    post_nodes: &BTreeMap<NodeId, PigNode>,
) -> (Vec<NodeId>, Vec<NodeId>, Vec<NodeId>) {
    let mut added = Vec::new();
    let mut modified = Vec::new();
    let mut removed = Vec::new();

    for (&id, post_node) in post_nodes {
        match pre_nodes.get(&id) {
            None => added.push(id),
            Some(pre_node) if pre_node != post_node => modified.push(id),
            Some(_) => {}
        }
    }

    for &id in pre_nodes.keys() {
        if !post_nodes.contains_key(&id) {
            removed.push(id);
        }
    }

    (added, modified, removed)
}

fn estimate_box_cost_delta_minor(
    pre_nodes: &BTreeMap<NodeId, PigNode>,
    post_nodes: &BTreeMap<NodeId, PigNode>,
    added_nodes: &[NodeId],
    modified_nodes: &[NodeId],
    removed_nodes: &[NodeId],
    rate_book: Option<&RateBook>,
    region: Option<&RegionCode>,
) -> Result<(Option<i64>, Option<CurrencyCode>), AiError> {
    let (Some(book), Some(target_region)) = (rate_book, region) else {
        return Ok((None, None));
    };
    let Some((rate_code, work_section)) = select_box_rate(book) else {
        return Ok((None, None));
    };

    let compiler = BoqCompiler::new(book.clone(), target_region.clone());
    let mut has_box_solid = false;
    let mut total_delta_minor = 0_i64;

    for &id in added_nodes
        .iter()
        .chain(modified_nodes.iter())
        .chain(removed_nodes.iter())
    {
        let pre_el = match pre_nodes.get(&id) {
            Some(node) => box_to_element_input(node, rate_code, work_section)?,
            None => None,
        };
        let post_el = match post_nodes.get(&id) {
            Some(node) => box_to_element_input(node, rate_code, work_section)?,
            None => None,
        };
        if pre_el.is_none() && post_el.is_none() {
            continue;
        }
        has_box_solid = true;
        let delta = compiler.estimate_delta_minor(pre_el.as_ref(), post_el.as_ref())?;
        total_delta_minor =
            total_delta_minor
                .checked_add(delta)
                .ok_or_else(|| CostError::InvalidGeometry {
                    element_id: format!("node-{id}"),
                    reason: "staged cost delta overflows signed 64-bit minor units".to_owned(),
                })?;
    }

    if has_box_solid {
        Ok((Some(total_delta_minor), Some(book.currency.clone())))
    } else {
        Ok((None, None))
    }
}

fn is_building_or_custom(standard: &MeasurementStandard) -> bool {
    matches!(
        standard,
        MeasurementStandard::Building | MeasurementStandard::Custom(_)
    )
}

fn select_box_rate(book: &RateBook) -> Option<(&str, WorkSection)> {
    for preferred in ["ISO-CONC-C25", "JKR-CONC-G25"] {
        if let Some(item) = book
            .get(preferred)
            .filter(|item| item.unit == MeasureUnit::M3 && is_building_or_custom(&item.standard))
        {
            return Some((item.code.as_str(), WorkSection::ConcreteWork));
        }
    }
    if let Some(item) = book
        .items
        .values()
        .find(|item| is_building_or_custom(&item.standard) && item.unit == MeasureUnit::M3)
    {
        return Some((item.code.as_str(), WorkSection::ConcreteWork));
    }
    book.items
        .values()
        .find(|item| is_building_or_custom(&item.standard) && item.unit == MeasureUnit::M2)
        .map(|item| (item.code.as_str(), WorkSection::BrickworkAndBlockwork))
}

fn box_to_element_input(
    node: &PigNode,
    rate_code: &str,
    work_section: WorkSection,
) -> Result<Option<ElementInput>, AiError> {
    let NodePayload::BoxSolid { size, .. } = node.payload else {
        return Ok(None);
    };
    if !size.iter().all(|&dim| dim.is_finite() && dim > 0.0) {
        return Ok(None);
    }
    Ok(Some(from_pig_box_node(node, rate_code, work_section)?))
}

#[cfg(test)]
mod tests {
    use aecr_cost::{CurrencyCode, RateBook, RegionCode};
    use aecr_pig::{
        ActorId, Command, CommandBus, ContentHash, ElementGuid, NodeId, NodeKind, NodePayload,
        PigNode,
    };

    use super::{DiffReviewStatus, SpatialDiffSession};
    use crate::error::AiError;

    fn sample_box(id: u64, size: [f64; 3]) -> PigNode {
        PigNode {
            id: NodeId(id),
            guid: ElementGuid::from_seed(&id.to_le_bytes()),
            name: format!("slab-{id}"),
            kind: NodeKind::SolidFeature,
            inputs: Vec::new(),
            anchors: Vec::new(),
            payload: NodePayload::BoxSolid {
                origin: [0.0, 0.0, 0.0],
                size,
            },
            content_hash: ContentHash::ZERO,
        }
    }

    #[test]
    fn dry_run_staging_preserves_live_bus_and_commits_only_accepted_groups() -> Result<(), AiError>
    {
        let mut bus = CommandBus::new();
        let _ = bus.apply(
            ActorId::new("human-eng"),
            100,
            Command::UpsertNode {
                node: sample_box(1, [5.0, 4.0, 0.2]),
            },
        )?;
        let live_root_before = bus.graph().root_hash();
        let live_rev_before = bus.graph().revision();

        let rate_book = RateBook::builtin_pack("iso/generic")?;
        let region = RegionCode::default();
        let mut session = SpatialDiffSession::new();

        // Group 1: stretch slab-1 from 4.0 m3 to 4.8 m3 (+0.8 m3 * 14_500 = +11_600 minor USD).
        let (group1_id, group1_hash) = {
            let group1 = session.stage_commands(
                "stretch-slab-1".to_owned(),
                vec![Command::SetPayload {
                    id: NodeId(1),
                    payload: NodePayload::BoxSolid {
                        origin: [0.0, 0.0, 0.0],
                        size: [6.0, 4.0, 0.2],
                    },
                }],
                &bus,
                Some(&rate_book),
                Some(&region),
            )?;
            assert_eq!(group1.status, DiffReviewStatus::Pending);
            assert_eq!(group1.modified_nodes, vec![NodeId(1)]);
            assert!(group1.added_nodes.is_empty());
            assert!(group1.removed_nodes.is_empty());
            assert_eq!(group1.estimated_cost_delta_minor, Some(11_600));
            assert_eq!(group1.currency, Some(CurrencyCode::usd()));
            assert_ne!(group1.preview_root_hash, live_root_before);
            (group1.id, group1.preview_root_hash)
        };

        // Group 2: add slab-2 (5.0 * 4.0 * 0.2 = 4.0 m3 -> +58_000 minor USD).
        let group2_id = {
            let group2 = session.stage_commands(
                "add-slab-2".to_owned(),
                vec![Command::UpsertNode {
                    node: sample_box(2, [5.0, 4.0, 0.2]),
                }],
                &bus,
                Some(&rate_book),
                Some(&region),
            )?;
            assert_eq!(group2.added_nodes, vec![NodeId(2)]);
            assert_eq!(group2.estimated_cost_delta_minor, Some(58_000));
            assert_eq!(group2.currency, Some(CurrencyCode::usd()));
            group2.id
        };

        // Live bus must remain strictly untouched throughout dry-run staging.
        assert_eq!(bus.graph().root_hash(), live_root_before);
        assert_eq!(bus.graph().revision(), live_rev_before);
        assert!(bus.graph().get(NodeId(2)).is_none());
        assert_eq!(session.groups().len(), 2);

        // Invalid batch must fail during dry-run validation and leave live bus & session intact.
        let bad_stage = session.stage_commands(
            "bad-remove".to_owned(),
            vec![Command::RemoveNode { id: NodeId(999) }],
            &bus,
            None,
            None,
        );
        assert!(bad_stage.is_err());
        assert_eq!(bus.graph().root_hash(), live_root_before);
        assert_eq!(session.groups().len(), 2);

        // Accept group 1, reject group 2; reject double-decision and unknown IDs.
        session.accept_group(group1_id)?;
        session.reject_group(group2_id)?;
        assert!(matches!(
            session.reject_group(group1_id),
            Err(AiError::GroupAlreadyDecided(id)) if id == group1_id
        ));
        assert!(matches!(
            session.accept_group(42),
            Err(AiError::GroupNotFound(42))
        ));

        let committed = session
            .commit_accepted(&mut bus, ActorId::new("reviewer"), 200)?
            .ok_or(AiError::GroupNotFound(group1_id))?;

        assert_eq!(committed.post_root_hash, group1_hash);
        assert_eq!(bus.graph().root_hash(), group1_hash);
        assert!(bus.graph().get(NodeId(2)).is_none());

        // Subsequent commit with no accepted groups is a clean no-op.
        assert!(
            session
                .commit_accepted(&mut bus, ActorId::new("reviewer"), 300)?
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn dry_run_staging_supports_regional_pack_and_non_box_deltas() -> Result<(), AiError> {
        let mut bus = CommandBus::new();
        let _ = bus.apply(
            ActorId::new("human-eng"),
            100,
            Command::UpsertNode {
                node: sample_box(1, [5.0, 4.0, 0.2]),
            },
        )?;

        let my_book = RateBook::builtin_pack("my/jkr-building")?;
        let my13 = RegionCode::new("MY-13")?;
        let mut session = SpatialDiffSession::new();

        // +0.8 m3 * (34_500 * 1.2 = 41_400) = +33_120 minor MYR.
        let group_my = session.stage_commands(
            "stretch-slab-sarawak".to_owned(),
            vec![Command::SetPayload {
                id: NodeId(1),
                payload: NodePayload::BoxSolid {
                    origin: [0.0, 0.0, 0.0],
                    size: [6.0, 4.0, 0.2],
                },
            }],
            &bus,
            Some(&my_book),
            Some(&my13),
        )?;
        assert_eq!(group_my.estimated_cost_delta_minor, Some(33_120));
        assert_eq!(group_my.currency, Some(CurrencyCode::new("MYR")?));

        let datum_node = PigNode {
            id: NodeId(10),
            guid: ElementGuid::from_seed(b"datum-10"),
            name: "level-01".to_owned(),
            kind: NodeKind::Datum,
            inputs: Vec::new(),
            anchors: Vec::new(),
            payload: NodePayload::Level {
                elevation_m: 3.5,
                name: "L01".to_owned(),
            },
            content_hash: ContentHash::ZERO,
        };
        let group_datum = session.stage_commands(
            "add-level-datum".to_owned(),
            vec![Command::UpsertNode { node: datum_node }],
            &bus,
            Some(&my_book),
            Some(&my13),
        )?;
        assert_eq!(group_datum.estimated_cost_delta_minor, None);
        assert_eq!(group_datum.currency, None);
        Ok(())
    }
}
