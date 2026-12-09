//! Parallel 3D sweep-and-prune narrow-phase clash detection, clustering, and revision reconciliation.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use aecr_pig::{ElementGuid, NodeKind};
#[cfg(feature = "rayon")]
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use super::error::CoordinationError;
use super::links::{DisciplineTag, LinkedElement, LinkedModel};
use super::narrow_phase::evaluate_element_pair;

/// Geometric classification of a detected spatial interference.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum ClashKind {
    /// Physical solid overlap with positive penetration depth in meters.
    Hard {
        /// Minimum translation depth to separate the intersecting geometries in meters.
        penetration_m: f64,
    },
    /// Minimum separation distance is strictly below the required rule clearance.
    Clearance {
        /// Measured Euclidean separation between surfaces in meters.
        distance_m: f64,
        /// Required clearance threshold specified by the active [`ClashRule`] in meters.
        required_clearance_m: f64,
    },
    /// Coincident duplicate element occupying the same bounding volume and node kind.
    Duplicate,
}

/// Coordination workflow status persisted across model revisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ClashStatus {
    /// Newly detected or unresolved interference requiring engineering action.
    Active,
    /// Interference inspected by a coordinator and queued for design resolution.
    Reviewed,
    /// Intentional or accepted interference (for example, sleeved penetration) kept suppressed.
    Approved,
    /// Previously detected interference that no longer collides in the latest revision.
    Resolved,
}

impl fmt::Display for ClashStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Active => f.write_str("Active"),
            Self::Reviewed => f.write_str("Reviewed"),
            Self::Approved => f.write_str("Approved"),
            Self::Resolved => f.write_str("Resolved"),
        }
    }
}

/// Discipline-pair interference rule governing clearance, category filters, and tolerance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClashRule {
    /// Human-readable rule name (for example, `"Struct vs Mech Hard"`).
    pub name: String,
    /// First engineering discipline participating in the pair check.
    pub discipline_a: DisciplineTag,
    /// Second engineering discipline participating in the pair check.
    pub discipline_b: DisciplineTag,
    /// Required minimum clearance in meters (`0.0` for hard-clash-only rules).
    pub clearance_m: f64,
    /// Geometric tolerance in meters below which grazing contact is ignored.
    pub tolerance_m: f64,
    /// Optional category allow-list (empty allows all categories).
    #[serde(default)]
    pub include_categories: Vec<String>,
    /// Optional category deny-list applied after `include_categories`.
    #[serde(default)]
    pub exclude_categories: Vec<String>,
    /// Whether distinct elements inside the same [`LinkedModel`] can clash (`false` by default).
    #[serde(default)]
    pub allow_self_clash: bool,
}

impl Default for ClashRule {
    fn default() -> Self {
        Self {
            name: String::new(),
            discipline_a: DisciplineTag::Architecture,
            discipline_b: DisciplineTag::Structure,
            clearance_m: 0.0,
            tolerance_m: 0.005,
            include_categories: Vec::new(),
            exclude_categories: Vec::new(),
            allow_self_clash: false,
        }
    }
}

/// Persistent clash record tracked across multi-discipline model revisions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClashRecord {
    /// Stable clash identifier within the [`ClashSession`] (for example, `"CLASH-0001"`).
    pub id: String,
    /// Name of the [`ClashRule`] that produced this record.
    pub rule_name: String,
    /// Identifier of the first [`LinkedModel`].
    pub link_a: String,
    /// Persistent IFC GlobalId of the first clashing element.
    pub guid_a: ElementGuid,
    /// Identifier of the second [`LinkedModel`].
    pub link_b: String,
    /// Persistent IFC GlobalId of the second clashing element.
    pub guid_b: ElementGuid,
    /// Geometric interference classification (`Hard`, `Clearance`, or `Duplicate`).
    pub kind: ClashKind,
    /// Host-world 3D coordinate `[x, y, z]` of the interference midpoint in meters.
    pub clash_point: [f64; 3],
    /// Workflow disposition carried forward across revisions.
    pub status: ClashStatus,
    /// Optional engineer or discipline lead assigned to resolve the clash.
    pub assignee: Option<String>,
    /// Optional coordination note or engineering justification.
    pub comment: Option<String>,
    /// First coordination revision in which this clash was detected.
    pub first_seen_rev: u32,
    /// Most recent coordination revision in which this clash was detected.
    pub last_seen_rev: u32,
}

/// Spatial coordination cluster grouping nearby clashes into one review issue.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClashCluster {
    /// Deterministic cluster identifier (for example, `"CLUSTER-0001"`).
    pub id: String,
    /// Centroid `[x, y, z]` of all clash points in this cluster in meters.
    pub centroid: [f64; 3],
    /// Minimum corner `[x, y, z]` of the cluster bounding box in meters.
    pub aabb_min: [f64; 3],
    /// Maximum corner `[x, y, z]` of the cluster bounding box in meters.
    pub aabb_max: [f64; 3],
    /// Ordered clash identifiers belonging to this cluster.
    pub clash_ids: Vec<String>,
    /// Distinct involved element GlobalIds across all clashes in this cluster.
    pub involved_guids: Vec<ElementGuid>,
    /// Total number of clashes in this cluster.
    pub clash_count: usize,
}

/// Summary counts returned by [`ClashSession::detect_and_reconcile`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ClashReconcileReport {
    /// Coordination revision processed.
    pub revision: u32,
    /// Count of newly opened clashes in this revision.
    pub new_clashes: usize,
    /// Count of existing clashes that remain colliding (including remapped GUIDs).
    pub persisting_clashes: usize,
    /// Count of previously non-resolved clashes transitioned to [`ClashStatus::Resolved`].
    pub resolved_clashes: usize,
    /// Total count of non-resolved clashes after reconciliation.
    pub active_total: usize,
}

/// Stateful clash detection and revision-reconciliation session.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ClashSession {
    clashes: Vec<ClashRecord>,
    next_seq: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct CanonicalPairKey {
    rule_name: String,
    first_link: String,
    first_guid: ElementGuid,
    second_link: String,
    second_guid: ElementGuid,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct DetectedHit {
    kind: ClashKind,
    clash_point: [f64; 3],
}

struct SweepItem<'a> {
    link_id: &'a str,
    discipline: &'a DisciplineTag,
    elem: &'a LinkedElement,
}

impl ClashSession {
    /// Creates an empty [`ClashSession`].
    pub fn new() -> Self {
        Self {
            clashes: Vec::new(),
            next_seq: 1,
        }
    }

    /// Returns all tracked clash records (including resolved history).
    #[inline]
    pub fn clashes(&self) -> &[ClashRecord] {
        &self.clashes
    }

    /// Looks up a clash record by its stable `clash_id`.
    pub fn get(&self, clash_id: &str) -> Option<&ClashRecord> {
        self.clashes.iter().find(|c| c.id == clash_id)
    }

    /// Records a persistent engineering decision (`status`, `assignee`, `comment`) on `clash_id`.
    pub fn set_decision(
        &mut self,
        clash_id: &str,
        status: ClashStatus,
        assignee: Option<String>,
        comment: Option<String>,
    ) -> Result<(), CoordinationError> {
        let Some(rec) = self.clashes.iter_mut().find(|c| c.id == clash_id) else {
            return Err(CoordinationError::InvalidModel(format!(
                "clash id '{clash_id}' not found in session"
            )));
        };
        rec.status = status;
        rec.assignee = assignee;
        rec.comment = comment;
        Ok(())
    }

    /// Runs X-axis sweep-and-prune broad-phase and parallel exact narrow-phase clash detection
    /// across `links` under `rules`, then reconciles results against existing session records.
    ///
    /// Existing records have their `guid_a` and `guid_b` mapped through `guid_remaps` before
    /// canonical matching so engineering decisions (`status`, `assignee`, `comment`,
    /// `first_seen_rev`) survive exporter GUID mutations. Previously active/reviewed/approved
    /// clashes that no longer collide transition to [`ClashStatus::Resolved`].
    pub fn detect_and_reconcile(
        &mut self,
        links: &[LinkedModel],
        rules: &[ClashRule],
        guid_remaps: &BTreeMap<ElementGuid, ElementGuid>,
        revision: u32,
    ) -> ClashReconcileReport {
        // 1. Remap existing records through guid_remaps and index by canonical key.
        let mut existing_by_key: BTreeMap<CanonicalPairKey, usize> = BTreeMap::new();
        for (idx, rec) in self.clashes.iter_mut().enumerate() {
            let mapped_a = remap_guid(&rec.guid_a, guid_remaps);
            let mapped_b = remap_guid(&rec.guid_b, guid_remaps);
            let key = canonical_key(&rec.rule_name, &rec.link_a, mapped_a, &rec.link_b, mapped_b);
            rec.link_a = key.first_link.clone();
            rec.guid_a = key.first_guid.clone();
            rec.link_b = key.second_link.clone();
            rec.guid_b = key.second_guid.clone();
            existing_by_key.insert(key, idx);
        }

        // 2. Detect all current clashes via X-axis sweep-and-prune + parallel narrow-phase.
        let mut detected_by_key: BTreeMap<CanonicalPairKey, DetectedHit> = BTreeMap::new();
        for rule in rules {
            for (key, hit) in detect_rule_clashes(links, rule) {
                detected_by_key.entry(key).or_insert(hit);
            }
        }

        // 3. Reconcile detected hits with existing session records.
        let mut matched_existing = vec![false; self.clashes.len()];
        let mut new_clashes = 0_usize;
        let mut persisting_clashes = 0_usize;

        for (key, hit) in detected_by_key {
            if let Some(&idx) = existing_by_key.get(&key) {
                if let Some(slot) = matched_existing.get_mut(idx) {
                    *slot = true;
                }
                if let Some(rec) = self.clashes.get_mut(idx) {
                    if rec.status == ClashStatus::Resolved {
                        rec.status = ClashStatus::Active;
                    }
                    rec.kind = hit.kind;
                    rec.clash_point = hit.clash_point;
                    rec.last_seen_rev = revision;
                    persisting_clashes += 1;
                }
            } else {
                let id = format!("CLASH-{:04}", self.next_seq);
                self.next_seq = self.next_seq.saturating_add(1);
                self.clashes.push(ClashRecord {
                    id,
                    rule_name: key.rule_name,
                    link_a: key.first_link,
                    guid_a: key.first_guid,
                    link_b: key.second_link,
                    guid_b: key.second_guid,
                    kind: hit.kind,
                    clash_point: hit.clash_point,
                    status: ClashStatus::Active,
                    assignee: None,
                    comment: None,
                    first_seen_rev: revision,
                    last_seen_rev: revision,
                });
                new_clashes += 1;
            }
        }

        // 4. Transition unmatched existing records to Resolved.
        let mut resolved_clashes = 0_usize;
        for (rec, was_matched) in self.clashes.iter_mut().zip(matched_existing) {
            if !was_matched && rec.status != ClashStatus::Resolved {
                rec.status = ClashStatus::Resolved;
                resolved_clashes += 1;
            }
        }

        // Preserve deterministic ordering across (clash_id, elem_a, elem_b).
        self.clashes.sort_by(|a, b| {
            a.id.cmp(&b.id)
                .then_with(|| a.guid_a.cmp(&b.guid_a))
                .then_with(|| a.guid_b.cmp(&b.guid_b))
        });

        let active_total = self
            .clashes
            .iter()
            .filter(|c| c.status != ClashStatus::Resolved)
            .count();

        ClashReconcileReport {
            revision,
            new_clashes,
            persisting_clashes,
            resolved_clashes,
            active_total,
        }
    }
}

/// Groups spatially nearby clashes into connected [`ClashCluster`]s using Euclidean
/// proximity `radius_m` between `clash_point` coordinates.
#[must_use]
pub fn cluster_clashes_by_proximity(clashes: &[ClashRecord], radius_m: f64) -> Vec<ClashCluster> {
    if clashes.is_empty() {
        return Vec::new();
    }
    let radius = if radius_m.is_finite() && radius_m > 0.0 {
        radius_m
    } else {
        0.0
    };
    let radius_sq = radius * radius;
    let n = clashes.len();

    // Disjoint-set union over clash indices within `radius_m`.
    let mut parent: Vec<usize> = (0..n).collect();
    for (i, ci) in clashes.iter().enumerate() {
        let pa = ci.clash_point;
        for (j, cj) in clashes.iter().enumerate().skip(i + 1) {
            let pb = cj.clash_point;
            let dx = pa[0] - pb[0];
            let dy = pa[1] - pb[1];
            let dz = pa[2] - pb[2];
            if dx * dx + dy * dy + dz * dz <= radius_sq {
                dsu_union(&mut parent, i, j);
            }
        }
    }

    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for i in 0..n {
        let root = dsu_find(&mut parent, i);
        groups.entry(root).or_default().push(i);
    }

    let mut clusters: Vec<ClashCluster> = Vec::with_capacity(groups.len());

    for indices in groups.into_values() {
        let mut clash_ids = Vec::with_capacity(indices.len());
        let mut guid_set = BTreeSet::new();
        let mut aabb_min = [f64::INFINITY; 3];
        let mut aabb_max = [f64::NEG_INFINITY; 3];
        let mut sum = [0.0_f64; 3];

        for idx in indices {
            let c = &clashes[idx];
            clash_ids.push(c.id.clone());
            guid_set.insert(c.guid_a.clone());
            guid_set.insert(c.guid_b.clone());
            for k in 0..3 {
                sum[k] += c.clash_point[k];
                aabb_min[k] = aabb_min[k].min(c.clash_point[k]);
                aabb_max[k] = aabb_max[k].max(c.clash_point[k]);
            }
        }

        clash_ids.sort();
        clash_ids.dedup();
        let inv = 1.0 / (clash_ids.len().max(1) as f64);
        let centroid = [sum[0] * inv, sum[1] * inv, sum[2] * inv];
        let involved_guids: Vec<ElementGuid> = guid_set.into_iter().collect();
        clusters.push(ClashCluster {
            id: String::new(),
            centroid,
            aabb_min,
            aabb_max,
            clash_count: clash_ids.len(),
            clash_ids,
            involved_guids,
        });
    }

    clusters.sort_by(|a, b| a.clash_ids.first().cmp(&b.clash_ids.first()));
    for (idx, cluster) in clusters.iter_mut().enumerate() {
        cluster.id = format!("CLUSTER-{:04}", idx + 1);
    }
    clusters
}

fn dsu_find(parent: &mut [usize], mut x: usize) -> usize {
    while parent[x] != x {
        let gp = parent[parent[x]];
        parent[x] = gp;
        x = gp;
    }
    x
}

fn dsu_union(parent: &mut [usize], a: usize, b: usize) {
    let ra = dsu_find(parent, a);
    let rb = dsu_find(parent, b);
    if ra != rb {
        parent[rb] = ra;
    }
}

fn remap_guid<'a>(
    guid: &'a ElementGuid,
    guid_remaps: &'a BTreeMap<ElementGuid, ElementGuid>,
) -> &'a ElementGuid {
    guid_remaps.get(guid).unwrap_or(guid)
}

fn canonical_key(
    rule_name: &str,
    link_a: &str,
    guid_a: &ElementGuid,
    link_b: &str,
    guid_b: &ElementGuid,
) -> CanonicalPairKey {
    let left = (link_a, guid_a);
    let right = (link_b, guid_b);
    if left <= right {
        CanonicalPairKey {
            rule_name: rule_name.to_owned(),
            first_link: link_a.to_owned(),
            first_guid: guid_a.clone(),
            second_link: link_b.to_owned(),
            second_guid: guid_b.clone(),
        }
    } else {
        CanonicalPairKey {
            rule_name: rule_name.to_owned(),
            first_link: link_b.to_owned(),
            first_guid: guid_b.clone(),
            second_link: link_a.to_owned(),
            second_guid: guid_a.clone(),
        }
    }
}

fn node_kind_label(kind: NodeKind) -> &'static str {
    match kind {
        NodeKind::Datum => "Datum",
        NodeKind::Parameter => "Parameter",
        NodeKind::SketchConstraint => "SketchConstraint",
        NodeKind::SolidFeature => "SolidFeature",
        NodeKind::Assembly => "Assembly",
        NodeKind::Opening => "Opening",
        NodeKind::Space => "Space",
    }
}

fn elem_matches_category_list(elem: &LinkedElement, patterns: &[String]) -> bool {
    let kind_label = node_kind_label(elem.kind);
    patterns.iter().any(|pat| {
        let p = pat.trim();
        !p.is_empty()
            && (elem
                .category
                .as_deref()
                .is_some_and(|cat| cat.eq_ignore_ascii_case(p))
                || kind_label.eq_ignore_ascii_case(p))
    })
}

fn passes_category_filter(elem: &LinkedElement, rule: &ClashRule) -> bool {
    if !rule.include_categories.is_empty()
        && !elem_matches_category_list(elem, &rule.include_categories)
    {
        return false;
    }
    if !rule.exclude_categories.is_empty()
        && elem_matches_category_list(elem, &rule.exclude_categories)
    {
        return false;
    }
    true
}

fn collect_rule_candidates<'a>(
    links: &'a [LinkedModel],
    rule: &ClashRule,
    margin: f64,
) -> (Vec<SweepItem<'a>>, Vec<(usize, usize)>) {
    let mut items: Vec<SweepItem<'a>> = Vec::new();
    for link in links {
        if link.discipline == rule.discipline_a || link.discipline == rule.discipline_b {
            for elem in &link.elements {
                if passes_category_filter(elem, rule) {
                    items.push(SweepItem {
                        link_id: &link.id,
                        discipline: &link.discipline,
                        elem,
                    });
                }
            }
        }
    }

    items.sort_by(|a, b| {
        a.elem.aabb_min[0]
            .partial_cmp(&b.elem.aabb_min[0])
            .unwrap_or(Ordering::Equal)
            .then_with(|| a.link_id.cmp(b.link_id))
            .then_with(|| a.elem.guid.cmp(&b.elem.guid))
    });

    let mut candidates = Vec::new();
    for (i, a) in items.iter().enumerate() {
        let x_limit = a.elem.aabb_max[0] + margin;
        for (offset, b) in items.iter().skip(i + 1).enumerate() {
            if b.elem.aabb_min[0] > x_limit {
                break;
            }
            if a.link_id == b.link_id && (!rule.allow_self_clash || a.elem.guid == b.elem.guid) {
                continue;
            }
            let discipline_match = (*a.discipline == rule.discipline_a
                && *b.discipline == rule.discipline_b)
                || (*a.discipline == rule.discipline_b && *b.discipline == rule.discipline_a);
            if !discipline_match {
                continue;
            }
            // Fast Y/Z broad-phase pruning before pushing into parallel candidate list.
            if b.elem.aabb_min[1] > a.elem.aabb_max[1] + margin
                || a.elem.aabb_min[1] > b.elem.aabb_max[1] + margin
                || b.elem.aabb_min[2] > a.elem.aabb_max[2] + margin
                || a.elem.aabb_min[2] > b.elem.aabb_max[2] + margin
            {
                continue;
            }
            candidates.push((i, i + 1 + offset));
        }
    }

    (items, candidates)
}

fn evaluate_candidate(
    items: &[SweepItem<'_>],
    idx_a: usize,
    idx_b: usize,
    rule: &ClashRule,
    margin: f64,
    tol: f64,
) -> Option<(CanonicalPairKey, DetectedHit)> {
    let a = items.get(idx_a)?;
    let b = items.get(idx_b)?;
    let (kind, clash_point) = evaluate_element_pair(a.elem, b.elem, margin, tol)?;
    let key = canonical_key(&rule.name, a.link_id, &a.elem.guid, b.link_id, &b.elem.guid);
    Some((key, DetectedHit { kind, clash_point }))
}

fn detect_rule_clashes(
    links: &[LinkedModel],
    rule: &ClashRule,
) -> Vec<(CanonicalPairKey, DetectedHit)> {
    let margin = rule.clearance_m.max(0.0);
    let tol = rule.tolerance_m.max(0.0);
    let (items, candidates) = collect_rule_candidates(links, rule, margin);

    #[cfg(feature = "rayon")]
    let mut hits: Vec<(CanonicalPairKey, DetectedHit)> = candidates
        .par_iter()
        .filter_map(|&(idx_a, idx_b)| evaluate_candidate(&items, idx_a, idx_b, rule, margin, tol))
        .collect();

    #[cfg(not(feature = "rayon"))]
    let mut hits: Vec<(CanonicalPairKey, DetectedHit)> = candidates
        .iter()
        .filter_map(|&(idx_a, idx_b)| evaluate_candidate(&items, idx_a, idx_b, rule, margin, tol))
        .collect();

    hits.sort_by(|a, b| a.0.cmp(&b.0));
    hits
}

#[cfg(test)]
fn detect_rule_clashes_seq(
    links: &[LinkedModel],
    rule: &ClashRule,
) -> Vec<(CanonicalPairKey, DetectedHit)> {
    let margin = rule.clearance_m.max(0.0);
    let tol = rule.tolerance_m.max(0.0);
    let (items, candidates) = collect_rule_candidates(links, rule, margin);
    let mut hits: Vec<(CanonicalPairKey, DetectedHit)> = candidates
        .iter()
        .filter_map(|&(idx_a, idx_b)| evaluate_candidate(&items, idx_a, idx_b, rule, margin, tol))
        .collect();
    hits.sort_by(|a, b| a.0.cmp(&b.0));
    hits
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::f64::consts::FRAC_PI_4;

    use aecr_arch::{LayerFunction, WallAssembly, WallLayer, WallSpec};
    use aecr_cost::WorkSection;
    use aecr_pig::{
        ContentHash, DatumAnchor, ElementGuid, NodeId, NodeKind, NodePayload, PigGraph, PigNode,
        SharedCoordinates,
    };

    use super::{
        ClashKind, ClashRecord, ClashRule, ClashSession, ClashStatus, cluster_clashes_by_proximity,
        detect_rule_clashes, detect_rule_clashes_seq,
    };
    use crate::coordination::error::CoordinationError;
    use crate::coordination::links::{
        Cylinder, DisciplineTag, LinkedElement, LinkedModel, NarrowGeometry, OrientedBox,
    };

    fn test_err(msg: impl Into<String>) -> CoordinationError {
        CoordinationError::InvalidModel(msg.into())
    }

    fn make_link(id: &str, discipline: DisciplineTag, elements: Vec<LinkedElement>) -> LinkedModel {
        LinkedModel {
            id: id.to_owned(),
            name: id.to_owned(),
            discipline,
            revision: 1,
            shared_coords: SharedCoordinates::default(),
            elements,
        }
    }

    #[test]
    fn skewed_45deg_beams_with_overlapping_aabbs_clear_by_025m() -> Result<(), CoordinationError> {
        let s = FRAC_PI_4.sin();
        let c = FRAC_PI_4.cos();
        let ux = [c, s, 0.0];
        let uy = [-s, c, 0.0];
        let uz = [0.0, 0.0, 1.0];

        // Beam A along 45 deg in XY, width 0.40 m (hy = 0.20), height 0.80 m (hz = 0.40), length 6.0 m.
        let obb_a = OrientedBox::new([0.0, 0.0, 0.0], [ux, uy, uz], [3.0, 0.20, 0.40])?;
        // Beam B parallel to Beam A, shifted perpendicular in XY by 0.65 m -> 0.25 m surface gap.
        let center_b = [uy[0] * 0.65, uy[1] * 0.65, 0.0];
        let obb_b = OrientedBox::new(center_b, [ux, uy, uz], [3.0, 0.20, 0.40])?;

        let elem_a = LinkedElement::from_narrow_geometry(
            ElementGuid::from_seed(b"skew-beam-a"),
            "BEAM-45-A",
            NodeKind::SolidFeature,
            Some("Beam".to_owned()),
            Some("L01".to_owned()),
            6.0 * 0.4 * 0.8,
            NarrowGeometry::OrientedBox(obb_a),
        );
        let elem_b = LinkedElement::from_narrow_geometry(
            ElementGuid::from_seed(b"skew-beam-b"),
            "BEAM-45-B",
            NodeKind::SolidFeature,
            Some("Beam".to_owned()),
            Some("L01".to_owned()),
            6.0 * 0.4 * 0.8,
            NarrowGeometry::OrientedBox(obb_b),
        );

        // Confirm their AABBs overlap by > 0.5 m on every axis!
        for k in 0..3 {
            let aabb_ov = elem_a.aabb_max[k].min(elem_b.aabb_max[k])
                - elem_a.aabb_min[k].max(elem_b.aabb_min[k]);
            assert!(
                aabb_ov >= 0.5,
                "expected AABB overlap >= 0.5m on axis {k}, got {aabb_ov}"
            );
        }

        let links = vec![
            make_link("LINK-S1", DisciplineTag::Structure, vec![elem_a]),
            make_link("LINK-S2", DisciplineTag::Structure, vec![elem_b]),
        ];

        // 1. Hard-clash rule must report ZERO clashes.
        let hard_rule = ClashRule {
            name: "Hard Check".to_owned(),
            discipline_a: DisciplineTag::Structure,
            discipline_b: DisciplineTag::Structure,
            clearance_m: 0.0,
            tolerance_m: 0.005,
            ..ClashRule::default()
        };
        let mut session = ClashSession::new();
        let rep = session.detect_and_reconcile(&links, &[hard_rule], &BTreeMap::new(), 1);
        assert_eq!(rep.new_clashes, 0);
        assert!(session.clashes().is_empty());

        // 2. Clearance rule (0.50 m) must measure exact ~0.25 m clearance.
        let clear_rule = ClashRule {
            name: "Clearance Check".to_owned(),
            discipline_a: DisciplineTag::Structure,
            discipline_b: DisciplineTag::Structure,
            clearance_m: 0.50,
            tolerance_m: 0.005,
            ..ClashRule::default()
        };
        let rep2 = session.detect_and_reconcile(&links, &[clear_rule], &BTreeMap::new(), 2);
        assert_eq!(rep2.new_clashes, 1);
        let rec = session
            .clashes()
            .first()
            .ok_or_else(|| test_err("expected clearance clash"))?;
        match rec.kind {
            ClashKind::Clearance {
                distance_m,
                required_clearance_m,
            } => {
                assert!(
                    (distance_m - 0.25).abs() < 1e-6,
                    "expected ~0.25 m clearance, got {distance_m}"
                );
                assert!((required_clearance_m - 0.50).abs() < 1e-9);
            }
            other => {
                return Err(test_err(format!("expected Clearance, got {other:?}")));
            }
        }
        Ok(())
    }

    #[test]
    fn skewed_45deg_pipes_with_overlapping_aabbs_clear_by_025m() -> Result<(), CoordinationError> {
        let s = FRAC_PI_4.sin();
        let c = FRAC_PI_4.cos();
        // Pipe 1 rotated 45 deg in XZ plane through origin, radius 0.30 m.
        let cyl_a = Cylinder::new([-3.0 * c, 0.0, -3.0 * s], [3.0 * c, 0.0, 3.0 * s], 0.30)?;
        // Pipe 2 runs along Y, offset in (-s, 0, c) * 0.85 m -> center distance 0.85 m,
        // surface clearance = 0.85 - (0.30 + 0.30) = 0.25 m, while AABBs overlap by 0.60 m on all axes!
        let offset = [s * 0.85, 0.0, -c * 0.85];
        let cyl_b = Cylinder::new(
            [offset[0], -3.0, offset[2]],
            [offset[0], 3.0, offset[2]],
            0.30,
        )?;

        let elem_a = LinkedElement::from_narrow_geometry(
            ElementGuid::from_seed(b"skew-pipe-a"),
            "PIPE-45-A",
            NodeKind::SolidFeature,
            Some("Pipe".to_owned()),
            Some("L01".to_owned()),
            cyl_a.volume_m3(),
            NarrowGeometry::Cylinder(cyl_a),
        );
        let elem_b = LinkedElement::from_narrow_geometry(
            ElementGuid::from_seed(b"skew-pipe-b"),
            "PIPE-45-B",
            NodeKind::SolidFeature,
            Some("Pipe".to_owned()),
            Some("L01".to_owned()),
            cyl_b.volume_m3(),
            NarrowGeometry::Cylinder(cyl_b),
        );

        for k in 0..3 {
            let aabb_ov = elem_a.aabb_max[k].min(elem_b.aabb_max[k])
                - elem_a.aabb_min[k].max(elem_b.aabb_min[k]);
            assert!(
                aabb_ov >= 0.5,
                "expected pipe AABB overlap >= 0.5m on axis {k}, got {aabb_ov}"
            );
        }

        let links = vec![
            make_link("LINK-MEP", DisciplineTag::Mechanical, vec![elem_a]),
            make_link("LINK-PLUMB", DisciplineTag::Plumbing, vec![elem_b]),
        ];

        let hard_rule = ClashRule {
            name: "MEP Hard".to_owned(),
            discipline_a: DisciplineTag::Mechanical,
            discipline_b: DisciplineTag::Plumbing,
            clearance_m: 0.0,
            tolerance_m: 0.005,
            ..ClashRule::default()
        };
        assert!(detect_rule_clashes(&links, &hard_rule).is_empty());

        let clear_rule = ClashRule {
            name: "MEP Clearance".to_owned(),
            discipline_a: DisciplineTag::Mechanical,
            discipline_b: DisciplineTag::Plumbing,
            clearance_m: 0.50,
            tolerance_m: 0.005,
            ..ClashRule::default()
        };
        let hits = detect_rule_clashes(&links, &clear_rule);
        assert_eq!(hits.len(), 1);
        match hits[0].1.kind {
            ClashKind::Clearance { distance_m, .. } => {
                assert!(
                    (distance_m - 0.25).abs() < 1e-6,
                    "expected ~0.25 m cylinder clearance, got {distance_m}"
                );
            }
            other => {
                return Err(test_err(format!("expected Clearance, got {other:?}")));
            }
        }
        Ok(())
    }

    #[test]
    fn cylinder_obb_and_triangle_narrow_phase_checks() -> Result<(), CoordinationError> {
        let s = FRAC_PI_4.sin();
        let c = FRAC_PI_4.cos();
        let beam_obb = OrientedBox::new(
            [0.0, 0.0, 0.0],
            [[c, s, 0.0], [-s, c, 0.0], [0.0, 0.0, 1.0]],
            [3.0, 0.20, 0.40],
        )?;
        // Pipe parallel to beam, 0.25 m clear of beam's side face (0.20 + 0.15 + 0.25 = 0.60).
        let pipe_cyl = Cylinder::new(
            [-3.0 * c - s * 0.60, -3.0 * s + c * 0.60, 0.0],
            [3.0 * c - s * 0.60, 3.0 * s + c * 0.60, 0.0],
            0.15,
        )?;
        let beam = LinkedElement::from_narrow_geometry(
            ElementGuid::from_seed(b"cyl-obb-beam"),
            "BEAM-OBB",
            NodeKind::SolidFeature,
            Some("Beam".to_owned()),
            None,
            1.0,
            NarrowGeometry::OrientedBox(beam_obb),
        );
        let pipe = LinkedElement::from_narrow_geometry(
            ElementGuid::from_seed(b"cyl-obb-pipe"),
            "PIPE-CYL",
            NodeKind::SolidFeature,
            Some("Pipe".to_owned()),
            None,
            1.0,
            NarrowGeometry::Cylinder(pipe_cyl),
        );

        let links = vec![
            make_link("L-S", DisciplineTag::Structure, vec![beam]),
            make_link("L-M", DisciplineTag::Mechanical, vec![pipe]),
        ];
        let clear_rule = ClashRule {
            name: "Cyl vs OBB".to_owned(),
            discipline_a: DisciplineTag::Structure,
            discipline_b: DisciplineTag::Mechanical,
            clearance_m: 0.40,
            tolerance_m: 0.002,
            ..ClashRule::default()
        };
        let hits = detect_rule_clashes(&links, &clear_rule);
        assert_eq!(hits.len(), 1);
        match hits[0].1.kind {
            ClashKind::Clearance { distance_m, .. } => {
                assert!((distance_m - 0.25).abs() < 1e-6, "got {distance_m}");
            }
            other => return Err(test_err(format!("unexpected clash {other:?}"))),
        }

        // Triangle-Triangle (Moeller) crossing vs clearing + Triangle-AABB check.
        let tri_a = LinkedElement::from_narrow_geometry(
            ElementGuid::from_seed(b"tri-a"),
            "TRI-A",
            NodeKind::SolidFeature,
            Some("Roof".to_owned()),
            None,
            0.1,
            NarrowGeometry::Triangles(vec![[[0.0, 0.0, 0.0], [2.0, 0.0, 0.0], [1.0, 2.0, 0.0]]]),
        );
        let tri_b_cross = LinkedElement::from_narrow_geometry(
            ElementGuid::from_seed(b"tri-b-cross"),
            "TRI-B",
            NodeKind::SolidFeature,
            Some("Wall".to_owned()),
            None,
            0.1,
            NarrowGeometry::Triangles(vec![[[1.0, 0.5, -0.5], [1.0, 1.5, -0.5], [1.0, 1.0, 0.5]]]),
        );
        let tri_b_clear = LinkedElement::from_narrow_geometry(
            ElementGuid::from_seed(b"tri-b-clear"),
            "TRI-B-CLR",
            NodeKind::SolidFeature,
            Some("Wall".to_owned()),
            None,
            0.1,
            NarrowGeometry::Triangles(vec![[[0.0, 0.0, 0.30], [2.0, 0.0, 0.30], [1.0, 2.0, 0.30]]]),
        );
        let tri_links_hit = vec![
            make_link("LA", DisciplineTag::Architecture, vec![tri_a.clone()]),
            make_link("LS", DisciplineTag::Structure, vec![tri_b_cross]),
        ];
        let tri_hard = ClashRule {
            name: "Tri Hard".to_owned(),
            discipline_a: DisciplineTag::Architecture,
            discipline_b: DisciplineTag::Structure,
            clearance_m: 0.0,
            tolerance_m: 0.005,
            ..ClashRule::default()
        };
        assert_eq!(detect_rule_clashes(&tri_links_hit, &tri_hard).len(), 1);

        let tri_links_clr = vec![
            make_link("LA", DisciplineTag::Architecture, vec![tri_a]),
            make_link("LS", DisciplineTag::Structure, vec![tri_b_clear]),
        ];
        assert!(detect_rule_clashes(&tri_links_clr, &tri_hard).is_empty());
        let tri_clr_rule = ClashRule {
            clearance_m: 0.50,
            ..tri_hard
        };
        let tri_clr_hits = detect_rule_clashes(&tri_links_clr, &tri_clr_rule);
        assert_eq!(tri_clr_hits.len(), 1);
        match tri_clr_hits[0].1.kind {
            ClashKind::Clearance { distance_m, .. } => {
                assert!((distance_m - 0.30).abs() < 1e-6, "got {distance_m}");
            }
            other => return Err(test_err(format!("unexpected clash {other:?}"))),
        }

        Ok(())
    }

    #[test]
    fn parallel_detection_matches_sequential_deterministically() -> Result<(), CoordinationError> {
        let mut struct_elems = Vec::new();
        let mut mep_elems = Vec::new();
        for i in 0..80_usize {
            let x = (i as f64) * 0.8;
            let obb = OrientedBox::from_aabb([x, 0.0, 0.0], [x + 0.5, 2.0, 0.4]);
            struct_elems.push(LinkedElement::from_narrow_geometry(
                ElementGuid::from_seed(format!("par-beam-{i}").as_bytes()),
                format!("B-{i}"),
                NodeKind::SolidFeature,
                Some("Beam".to_owned()),
                None,
                0.4,
                NarrowGeometry::OrientedBox(obb),
            ));
            let cyl = Cylinder::new([x + 0.25, -0.5, 0.2], [x + 0.25, 2.5, 0.2], 0.12)?;
            mep_elems.push(LinkedElement::from_narrow_geometry(
                ElementGuid::from_seed(format!("par-pipe-{i}").as_bytes()),
                format!("P-{i}"),
                NodeKind::SolidFeature,
                Some("Pipe".to_owned()),
                None,
                0.15,
                NarrowGeometry::Cylinder(cyl),
            ));
        }

        let links = vec![
            make_link("LINK-STRUCT", DisciplineTag::Structure, struct_elems),
            make_link("LINK-MEP", DisciplineTag::Mechanical, mep_elems),
        ];
        let rule = ClashRule {
            name: "Parallel vs Seq".to_owned(),
            discipline_a: DisciplineTag::Structure,
            discipline_b: DisciplineTag::Mechanical,
            clearance_m: 0.15,
            tolerance_m: 0.002,
            ..ClashRule::default()
        };

        let par_hits = detect_rule_clashes(&links, &rule);
        let seq_hits = detect_rule_clashes_seq(&links, &rule);
        assert_eq!(par_hits.len(), seq_hits.len());
        assert!(!par_hits.is_empty());
        assert_eq!(par_hits, seq_hits);

        // Verify strict sorted ordering by canonical key.
        for pair in par_hits.windows(2) {
            assert!(pair[0].0 < pair[1].0);
        }
        Ok(())
    }

    #[test]
    fn category_filters_self_clash_and_serde_defaults() -> Result<(), CoordinationError> {
        let legacy_json = r#"{
            "name": "Legacy",
            "discipline_a": "Structure",
            "discipline_b": "Mechanical",
            "clearance_m": 0.0,
            "tolerance_m": 0.005
        }"#;
        let parsed: ClashRule = serde_json::from_str(legacy_json)
            .map_err(|err| test_err(format!("legacy ClashRule json: {err}")))?;
        assert!(parsed.include_categories.is_empty());
        assert!(parsed.exclude_categories.is_empty());
        assert!(!parsed.allow_self_clash);

        let beam = LinkedElement::from_narrow_geometry(
            ElementGuid::from_seed(b"cat-beam"),
            "BEAM-1",
            NodeKind::SolidFeature,
            Some("Beam".to_owned()),
            None,
            1.0,
            NarrowGeometry::OrientedBox(OrientedBox::from_aabb([0.0, 0.0, 0.0], [2.0, 1.0, 1.0])),
        );
        let slab = LinkedElement::from_narrow_geometry(
            ElementGuid::from_seed(b"cat-slab"),
            "SLAB-1",
            NodeKind::SolidFeature,
            Some("Slab".to_owned()),
            None,
            1.0,
            NarrowGeometry::OrientedBox(OrientedBox::from_aabb([0.5, 0.0, 0.0], [1.5, 1.0, 1.0])),
        );
        let links = vec![make_link(
            "L-STRUCT",
            DisciplineTag::Structure,
            vec![beam, slab],
        )];

        // Default allow_self_clash = false suppresses intra-link clashes.
        let no_self = ClashRule {
            name: "No Self".to_owned(),
            discipline_a: DisciplineTag::Structure,
            discipline_b: DisciplineTag::Structure,
            ..ClashRule::default()
        };
        assert!(detect_rule_clashes(&links, &no_self).is_empty());

        // allow_self_clash = true detects intra-link clashes, respecting exclude/include.
        let with_self = ClashRule {
            allow_self_clash: true,
            ..no_self.clone()
        };
        assert_eq!(detect_rule_clashes(&links, &with_self).len(), 1);

        let excl_slab = ClashRule {
            exclude_categories: vec!["Slab".to_owned()],
            ..with_self.clone()
        };
        assert!(detect_rule_clashes(&links, &excl_slab).is_empty());

        let incl_beam_only = ClashRule {
            include_categories: vec!["Beam".to_owned()],
            ..with_self
        };
        assert!(detect_rule_clashes(&links, &incl_beam_only).is_empty());

        Ok(())
    }

    #[test]
    fn proximity_clustering_groups_nearby_clashes_deterministically() {
        let make_clash = |id: &str, pt: [f64; 3], seed: &[u8]| ClashRecord {
            id: id.to_owned(),
            rule_name: "R1".to_owned(),
            link_a: "A".to_owned(),
            guid_a: ElementGuid::from_seed(seed),
            link_b: "B".to_owned(),
            guid_b: ElementGuid::from_seed(&[seed, b"-b"].concat()),
            kind: ClashKind::Hard { penetration_m: 0.1 },
            clash_point: pt,
            status: ClashStatus::Active,
            assignee: None,
            comment: None,
            first_seen_rev: 1,
            last_seen_rev: 1,
        };

        let clashes = vec![
            make_clash("CLASH-0001", [1.0, 1.0, 2.5], b"c1"),
            make_clash("CLASH-0002", [1.4, 1.2, 2.5], b"c2"),
            make_clash("CLASH-0003", [1.7, 1.3, 2.5], b"c3"),
            make_clash("CLASH-0004", [15.0, 20.0, 3.0], b"c4"),
            make_clash("CLASH-0005", [15.3, 20.1, 3.0], b"c5"),
        ];

        let clusters = cluster_clashes_by_proximity(&clashes, 0.8);
        assert_eq!(clusters.len(), 2);
        assert_eq!(clusters[0].id, "CLUSTER-0001");
        assert_eq!(
            clusters[0].clash_ids,
            vec!["CLASH-0001", "CLASH-0002", "CLASH-0003"]
        );
        assert_eq!(clusters[0].clash_count, 3);
        assert_eq!(clusters[0].involved_guids.len(), 6);

        assert_eq!(clusters[1].id, "CLUSTER-0002");
        assert_eq!(clusters[1].clash_ids, vec!["CLASH-0004", "CLASH-0005"]);
        assert_eq!(clusters[1].clash_count, 2);
        assert!((clusters[1].centroid[0] - 15.15).abs() < 1e-9);
    }

    #[test]
    fn pig_snapshot_rotated_wall_and_pipe_narrow_phase_plus_hard_clashes()
    -> Result<(), CoordinationError> {
        let s = FRAC_PI_4.sin();
        let c = FRAC_PI_4.cos();

        // Build a PIG snapshot with a 45 deg wall (thickness 0.20m) and a parallel pipe clearing by 0.25m.
        let mut g = PigGraph::new();
        g.insert_node(PigNode {
            id: NodeId(1),
            guid: ElementGuid::from_seed(b"pig-lvl-01"),
            name: "Level 01".to_owned(),
            kind: NodeKind::Datum,
            inputs: Vec::new(),
            anchors: Vec::new(),
            payload: NodePayload::Level {
                elevation_m: 0.0,
                name: "Level 01".to_owned(),
            },
            content_hash: ContentHash::ZERO,
        })?;
        let wall = WallSpec {
            id: "WALL-45".to_owned(),
            guid: ElementGuid::from_seed(b"pig-wall-45"),
            start: [-3.0 * c, -3.0 * s],
            end: [3.0 * c, 3.0 * s],
            base_anchor: DatumAnchor::LevelDatum {
                level_id: NodeId(1),
                elevation_offset_m: 0.0,
            },
            top_anchor: None,
            start_grid: None,
            end_grid: None,
            base_elevation_m: 0.0,
            height_m: 3.0,
            assembly: WallAssembly {
                name: "200mm Wall".to_owned(),
                layers: vec![WallLayer::new(
                    "Core",
                    LayerFunction::Core,
                    0.20,
                    "Concrete",
                )],
            },
            openings: Vec::new(),
            work_section: WorkSection::ConcreteWork,
            rate_code: "ISO-CONC".to_owned(),
            phase: None,
        };
        g.insert_node(
            wall.to_pig_node(NodeId(2), vec![NodeId(1)])
                .map_err(|err| test_err(format!("wall node: {err}")))?,
        )?;

        let mut g_mep = PigGraph::new();
        // Pipe parallel to wall shifted along normal (-s, c, 0) by 0.10 (half wall) + 0.10 (r) + 0.25 (gap) = 0.45m.
        g_mep.insert_node(PigNode {
            id: NodeId(10),
            guid: ElementGuid::from_seed(b"pig-pipe-45"),
            name: "PIPE-45".to_owned(),
            kind: NodeKind::SolidFeature,
            inputs: Vec::new(),
            anchors: Vec::new(),
            payload: NodePayload::CylinderSolid {
                origin: [-3.0 * c - s * 0.45, -3.0 * s + c * 0.45, 1.5],
                axis: [c, s, 0.0],
                radius: 0.10,
                height: 6.0,
            },
            content_hash: ContentHash::ZERO,
        })?;

        let host = SharedCoordinates::default();
        let arch_link = LinkedModel::from_pig_snapshot(
            "L-ARCH",
            "Arch",
            DisciplineTag::Architecture,
            1,
            &g.snapshot(),
            &host,
        )?;
        assert_eq!(arch_link.elements[0].level.as_deref(), Some("Level 01"));
        assert_eq!(arch_link.elements[0].category.as_deref(), Some("Wall"));
        let mep_link = LinkedModel::from_pig_snapshot(
            "L-MEP",
            "MEP",
            DisciplineTag::Mechanical,
            1,
            &g_mep.snapshot(),
            &host,
        )?;

        let hard_rule = ClashRule {
            name: "Hard".to_owned(),
            discipline_a: DisciplineTag::Architecture,
            discipline_b: DisciplineTag::Mechanical,
            clearance_m: 0.0,
            tolerance_m: 0.005,
            ..ClashRule::default()
        };
        assert!(detect_rule_clashes(&[arch_link.clone(), mep_link.clone()], &hard_rule).is_empty());

        let clear_rule = ClashRule {
            clearance_m: 0.40,
            ..hard_rule
        };
        let hits = detect_rule_clashes(&[arch_link, mep_link], &clear_rule);
        assert_eq!(hits.len(), 1);
        match hits[0].1.kind {
            ClashKind::Clearance { distance_m, .. } => {
                assert!((distance_m - 0.25).abs() < 1e-6, "got {distance_m}");
            }
            other => return Err(test_err(format!("unexpected clash {other:?}"))),
        }

        // Verify Cylinder-Cylinder EPA Hard clash & Triangle-AABB Hard clash.
        let c1 = LinkedElement::from_narrow_geometry(
            ElementGuid::from_seed(b"hard-cyl-1"),
            "C1",
            NodeKind::SolidFeature,
            None,
            None,
            1.0,
            NarrowGeometry::Cylinder(Cylinder::new([0.0, 0.0, 0.0], [4.0, 0.0, 0.0], 0.25)?),
        );
        let c2 = LinkedElement::from_narrow_geometry(
            ElementGuid::from_seed(b"hard-cyl-2"),
            "C2",
            NodeKind::SolidFeature,
            None,
            None,
            1.0,
            NarrowGeometry::Cylinder(Cylinder::new([2.0, -2.0, 0.30], [2.0, 2.0, 0.30], 0.25)?),
        );
        let cyl_links = vec![
            make_link("LA", DisciplineTag::Mechanical, vec![c1]),
            make_link("LB", DisciplineTag::Plumbing, vec![c2]),
        ];
        let cyl_hits = detect_rule_clashes(
            &cyl_links,
            &ClashRule {
                name: "Cyl Hard".to_owned(),
                discipline_a: DisciplineTag::Mechanical,
                discipline_b: DisciplineTag::Plumbing,
                ..ClashRule::default()
            },
        );
        assert_eq!(cyl_hits.len(), 1);
        match cyl_hits[0].1.kind {
            ClashKind::Hard { penetration_m } => {
                // Sum of radii = 0.50, center dist = 0.30 -> penetration = 0.20 m.
                assert!(
                    (penetration_m - 0.20).abs() < 1e-3,
                    "expected ~0.20m penetration, got {penetration_m}"
                );
            }
            other => return Err(test_err(format!("expected Hard clash, got {other:?}"))),
        }

        let tri_el = LinkedElement::from_narrow_geometry(
            ElementGuid::from_seed(b"tri-vs-aabb"),
            "TRI",
            NodeKind::SolidFeature,
            None,
            None,
            0.1,
            NarrowGeometry::Triangles(vec![[[0.0, 0.0, 0.5], [2.0, 0.0, 0.5], [1.0, 2.0, 0.5]]]),
        );
        let aabb_only = LinkedElement {
            guid: ElementGuid::from_seed(b"aabb-only-box"),
            name: "BOX".to_owned(),
            kind: NodeKind::SolidFeature,
            category: None,
            level: None,
            aabb_min: [0.5, 0.2, 0.0],
            aabb_max: [1.5, 1.2, 1.0],
            volume_m3: 1.0,
            centroid: [1.0, 0.7, 0.5],
            narrow_geometry: None,
        };
        let ta_links = vec![
            make_link("LT", DisciplineTag::Architecture, vec![tri_el]),
            make_link("LB", DisciplineTag::Structure, vec![aabb_only]),
        ];
        let ta_hits = detect_rule_clashes(
            &ta_links,
            &ClashRule {
                name: "Tri vs AABB".to_owned(),
                discipline_a: DisciplineTag::Architecture,
                discipline_b: DisciplineTag::Structure,
                ..ClashRule::default()
            },
        );
        assert_eq!(ta_hits.len(), 1);

        Ok(())
    }
}
