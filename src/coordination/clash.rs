//! 3D sweep-and-prune hard/clearance clash detection and persistent revision reconciliation.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;

use aecr_pig::ElementGuid;
use serde::{Deserialize, Serialize};

use super::error::CoordinationError;
use super::links::{DisciplineTag, LinkedElement, LinkedModel};

const DUPLICATE_MIN_TOL_M: f64 = 1e-4;

/// Geometric classification of a detected spatial interference.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum ClashKind {
    /// Physical solid overlap with positive penetration depth in meters.
    Hard {
        /// Minimum translation depth along a principal axis to separate the AABBs in meters.
        penetration_m: f64,
    },
    /// Minimum separation distance is strictly below the required rule clearance.
    Clearance {
        /// Measured Euclidean separation between AABBs in meters.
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

/// Discipline-pair interference rule governing clearance and numerical tolerance.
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

    /// Runs X-axis sweep-and-prune broad-phase and exact AABB narrow-phase clash detection across
    /// `links` under `rules`, then reconciles results against existing session records.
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

        // 2. Detect all current clashes via X-axis sweep-and-prune + exact AABB narrow-phase.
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

fn detect_rule_clashes(
    links: &[LinkedModel],
    rule: &ClashRule,
) -> Vec<(CanonicalPairKey, DetectedHit)> {
    let margin = rule.clearance_m.max(0.0);
    let tol = rule.tolerance_m.max(0.0);

    let mut items: Vec<SweepItem<'_>> = Vec::new();
    for link in links {
        if link.discipline == rule.discipline_a || link.discipline == rule.discipline_b {
            for elem in &link.elements {
                items.push(SweepItem {
                    link_id: &link.id,
                    discipline: &link.discipline,
                    elem,
                });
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

    let mut hits = Vec::new();
    for (i, a) in items.iter().enumerate() {
        let x_limit = a.elem.aabb_max[0] + margin;
        for b in items.iter().skip(i + 1) {
            if b.elem.aabb_min[0] > x_limit {
                break;
            }
            if a.link_id == b.link_id && a.elem.guid == b.elem.guid {
                continue;
            }
            let discipline_match = (*a.discipline == rule.discipline_a
                && *b.discipline == rule.discipline_b)
                || (*a.discipline == rule.discipline_b && *b.discipline == rule.discipline_a);
            if !discipline_match {
                continue;
            }

            if let Some((kind, clash_point)) = evaluate_aabb_pair(a.elem, b.elem, margin, tol) {
                let key =
                    canonical_key(&rule.name, a.link_id, &a.elem.guid, b.link_id, &b.elem.guid);
                hits.push((key, DetectedHit { kind, clash_point }));
            }
        }
    }

    hits
}

fn evaluate_aabb_pair(
    a: &LinkedElement,
    b: &LinkedElement,
    clearance_m: f64,
    tolerance_m: f64,
) -> Option<(ClashKind, [f64; 3])> {
    let gx = (a.aabb_min[0] - b.aabb_max[0]).max(b.aabb_min[0] - a.aabb_max[0]);
    let gy = (a.aabb_min[1] - b.aabb_max[1]).max(b.aabb_min[1] - a.aabb_max[1]);
    let gz = (a.aabb_min[2] - b.aabb_max[2]).max(b.aabb_min[2] - a.aabb_max[2]);

    if gx < 0.0 && gy < 0.0 && gz < 0.0 {
        let pen = (-gx).min(-gy).min(-gz);
        let overlap_mid = [
            0.5 * (a.aabb_min[0].max(b.aabb_min[0]) + a.aabb_max[0].min(b.aabb_max[0])),
            0.5 * (a.aabb_min[1].max(b.aabb_min[1]) + a.aabb_max[1].min(b.aabb_max[1])),
            0.5 * (a.aabb_min[2].max(b.aabb_min[2]) + a.aabb_max[2].min(b.aabb_max[2])),
        ];

        let dup_tol = tolerance_m.max(DUPLICATE_MIN_TOL_M);
        let is_duplicate = a.kind == b.kind
            && (0..3).all(|k| {
                (a.aabb_min[k] - b.aabb_min[k]).abs() <= dup_tol
                    && (a.aabb_max[k] - b.aabb_max[k]).abs() <= dup_tol
            });
        if is_duplicate {
            return Some((ClashKind::Duplicate, overlap_mid));
        }

        if pen > tolerance_m {
            return Some((ClashKind::Hard { penetration_m: pen }, overlap_mid));
        }
        return None;
    }

    if clearance_m <= 0.0 {
        return None;
    }

    let dx = gx.max(0.0);
    let dy = gy.max(0.0);
    let dz = gz.max(0.0);
    let dist = (dx * dx + dy * dy + dz * dz).sqrt();
    if dist < clearance_m - tolerance_m {
        let mut pt = [0.0; 3];
        for k in 0..3 {
            let ca = if a.aabb_max[k] < b.aabb_min[k] {
                a.aabb_max[k]
            } else if b.aabb_max[k] < a.aabb_min[k] {
                a.aabb_min[k]
            } else {
                0.5 * (a.aabb_min[k].max(b.aabb_min[k]) + a.aabb_max[k].min(b.aabb_max[k]))
            };
            let cb = if b.aabb_max[k] < a.aabb_min[k] {
                b.aabb_max[k]
            } else if a.aabb_max[k] < b.aabb_min[k] {
                b.aabb_min[k]
            } else {
                ca
            };
            pt[k] = 0.5 * (ca + cb);
        }
        return Some((
            ClashKind::Clearance {
                distance_m: dist,
                required_clearance_m: clearance_m,
            },
            pt,
        ));
    }

    None
}
