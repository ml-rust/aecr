//! Deterministic Bill of Quantities (BOQ) compiler, Tier 0 drag delta, and VO diffing.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;

use serde::{Deserialize, Serialize};

use crate::element::ElementInput;
use crate::error::CostError;
use crate::mycesmm2::measure_mycesmm2;
use crate::rates::{MalaysianState, RateBook};
use crate::smm2::{DeductionRecord, measure_smm2};
use crate::units::{
    MeasureUnit, MeasurementStandard, compute_amount_sen, format_myr_from_sen, round_qty,
};

type BoqLineKey = (MeasurementStandard, String, String, String);

/// Compiled, deterministically ordered Bill of Quantities line item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoqLineItem {
    /// 1-based sequential line item number.
    pub item_no: usize,
    /// Governing measurement standard (`Smm2` or `MyCesmm2`).
    pub standard: MeasurementStandard,
    /// Trade section or civil class heading.
    pub section_label: String,
    /// Rate code referencing the active rate book.
    pub rate_code: String,
    /// Standard or overridden BOQ item description.
    pub description: String,
    /// Measurement unit (`m`, `m2`, `m3`, `tonne`, `nr`, etc.).
    pub unit: MeasureUnit,
    /// Aggregated gross quantity before SMM2 deductions.
    pub gross_qty: f64,
    /// Aggregated quantity deducted for SMM2 openings or voids `> 0.50 m2`.
    pub deducted_qty: f64,
    /// Aggregated net billable quantity (`gross_qty - deducted_qty`).
    pub net_qty: f64,
    /// State-adjusted unit rate in integer MYR sen.
    pub rate_sen: i64,
    /// Extended line total in integer MYR sen (`net_qty * rate_sen`, rounded to sen).
    pub amount_sen: i64,
    /// Deterministic audit trail of all evaluated SMM2 openings and voids.
    pub deductions: Vec<DeductionRecord>,
    /// Sorted application element identifiers contributing to this BOQ line.
    pub element_ids: Vec<String>,
    /// Sorted IFC GlobalIds contributing to this BOQ line.
    pub global_ids: Vec<String>,
}

/// Subtotal summary grouped by `(standard, section_label)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElementalSummary {
    /// Measurement standard of the trade or civil section.
    pub standard: MeasurementStandard,
    /// Trade section or civil class heading.
    pub section_label: String,
    /// Number of BOQ line items in this section.
    pub line_count: usize,
    /// Exact integer-sen subtotal across all lines in this section.
    pub total_sen: i64,
}

/// Complete compiled Bill of Quantities document with elemental summary and integer-sen total.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoqDocument {
    /// Project or package title.
    pub project_name: String,
    /// Malaysian state or Federal Territory used to scale base rates.
    pub state: MalaysianState,
    /// Rate pack edition label used during compilation.
    pub rate_pack_edition: String,
    /// Deterministically sorted BOQ line items.
    pub lines: Vec<BoqLineItem>,
    /// Deterministically sorted trade/civil elemental summaries.
    pub elemental_summary: Vec<ElementalSummary>,
    /// Grand BOQ total in integer MYR sen.
    pub total_sen: i64,
}

impl BoqDocument {
    /// Formats `total_sen` as an exact MYR currency string.
    #[inline]
    pub fn total_myr(&self) -> String {
        format_myr_from_sen(self.total_sen)
    }
}

/// Variation Order (VO) classification for one BOQ line across revisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoqChangeKind {
    /// Line item added in the revised BOQ.
    Added,
    /// Line item completely omitted from the revised BOQ.
    Omitted,
    /// Line item retained with modified quantity, unit rate, or extended amount.
    Modified,
}

/// Per-line Variation Order comparison between a baseline and revised BOQ.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoqDiffItem {
    /// Variation classification (`Added`, `Omitted`, or `Modified`).
    pub change: BoqChangeKind,
    /// Measurement standard of the BOQ line.
    pub standard: MeasurementStandard,
    /// Trade section or civil class heading.
    pub section_label: String,
    /// Rate code of the BOQ line.
    pub rate_code: String,
    /// Item description of the BOQ line.
    pub description: String,
    /// Measurement unit of the line item.
    pub unit: MeasureUnit,
    /// Net quantity in the baseline BOQ (`0.0` when `Added`).
    pub baseline_qty: f64,
    /// Net quantity in the revised BOQ (`0.0` when `Omitted`).
    pub revised_qty: f64,
    /// Quantity change (`revised_qty - baseline_qty`).
    pub delta_qty: f64,
    /// Unit rate in the baseline BOQ in sen (`0` when `Added`).
    pub baseline_rate_sen: i64,
    /// Unit rate in the revised BOQ in sen (`0` when `Omitted`).
    pub revised_rate_sen: i64,
    /// Extended amount in the baseline BOQ in sen (`0` when `Added`).
    pub baseline_amount_sen: i64,
    /// Extended amount in the revised BOQ in sen (`0` when `Omitted`).
    pub revised_amount_sen: i64,
    /// Net cost variation in integer sen (`revised_amount_sen - baseline_amount_sen`).
    pub delta_amount_sen: i64,
}

/// Complete Variation Order (VO) delta report between two [`BoqDocument`] revisions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoqDiff {
    /// Grand total of the baseline BOQ in sen.
    pub baseline_total_sen: i64,
    /// Grand total of the revised BOQ in sen.
    pub revised_total_sen: i64,
    /// Net variation in sen (`revised_total_sen - baseline_total_sen`).
    pub net_variation_sen: i64,
    /// Total value of additions (`delta_amount_sen > 0`) in sen.
    pub additions_sen: i64,
    /// Non-negative magnitude of omissions (`delta_amount_sen < 0`) in sen.
    pub omissions_sen: i64,
    /// Deterministically ordered list of changed BOQ items.
    pub items: Vec<BoqDiffItem>,
}

struct MeasuredEntry {
    standard: MeasurementStandard,
    section_label: String,
    rate_code: String,
    description: String,
    unit: MeasureUnit,
    gross_qty: f64,
    deducted_qty: f64,
    net_qty: f64,
    rate_sen: i64,
    deductions: Vec<DeductionRecord>,
    element_ids: Vec<String>,
    global_ids: Vec<String>,
}

type EntrySortKey<'a> = (
    MeasurementStandard,
    &'a str,
    &'a str,
    &'a str,
    &'a [String],
    &'a [String],
    u64,
    u64,
);

fn entry_sort_key(entry: &MeasuredEntry) -> EntrySortKey<'_> {
    (
        entry.standard,
        &entry.section_label,
        &entry.rate_code,
        &entry.description,
        &entry.element_ids,
        &entry.global_ids,
        entry.net_qty.to_bits(),
        entry.gross_qty.to_bits(),
    )
}

fn deduction_sort_key(deduction: &DeductionRecord) -> (&str, u64, bool, &str) {
    (
        &deduction.opening_id,
        deduction.area_m2.to_bits(),
        deduction.deducted,
        &deduction.rule_citation,
    )
}

struct LineAccumulator {
    unit: MeasureUnit,
    gross_qty: f64,
    deducted_qty: f64,
    net_qty: f64,
    rate_sen: i64,
    deductions: Vec<DeductionRecord>,
    element_ids: Vec<String>,
    global_ids: Vec<String>,
}

/// Deterministic Malaysian SMM2 / MyCESMM2 Bill of Quantities compiler.
#[derive(Debug, Clone)]
pub struct BoqCompiler {
    rate_book: RateBook,
    state: MalaysianState,
}

impl BoqCompiler {
    /// Creates a [`BoqCompiler`] backed by `rate_book` and priced for `state`.
    pub fn new(rate_book: RateBook, state: MalaysianState) -> Self {
        Self { rate_book, state }
    }

    /// Returns the pricing [`MalaysianState`].
    #[inline]
    pub const fn state(&self) -> MalaysianState {
        self.state
    }

    /// Returns a reference to the active [`RateBook`].
    #[inline]
    pub const fn rate_book(&self) -> &RateBook {
        &self.rate_book
    }

    /// Measures, validates, and prices one [`ElementInput`] for Tier 0 preview (`< 16 ms`).
    pub fn estimate_element_sen(&self, element: &ElementInput) -> Result<i64, CostError> {
        let entry = self.measure_and_price(element)?;
        compute_amount_sen(entry.net_qty, entry.rate_sen)
    }

    /// Computes the fast Tier 0 signed MYR-sen delta between `before` and `after` states.
    pub fn estimate_delta_sen(
        &self,
        before: Option<&ElementInput>,
        after: Option<&ElementInput>,
    ) -> Result<i64, CostError> {
        let before_sen = match before {
            Some(el) => self.estimate_element_sen(el)?,
            None => 0,
        };
        let after_sen = match after {
            Some(el) => self.estimate_element_sen(el)?,
            None => 0,
        };
        after_sen
            .checked_sub(before_sen)
            .ok_or_else(|| CostError::InvalidGeometry {
                element_id: after
                    .or(before)
                    .map_or_else(|| "delta".to_owned(), |e| e.element_id.clone()),
                reason: "cost delta overflows signed 64-bit sen".to_owned(),
            })
    }

    /// Compiles a slice of [`ElementInput`] items into a byte-deterministic [`BoqDocument`].
    pub fn compile(
        &self,
        project_name: &str,
        elements: &[ElementInput],
    ) -> Result<BoqDocument, CostError> {
        let mut measured = Vec::with_capacity(elements.len());
        for element in elements {
            measured.push(self.measure_and_price(element)?);
        }

        // Canonicalize element order before aggregation so float additions and vector contents
        // stay identical across any permutation of input elements.
        measured.sort_by(|a, b| entry_sort_key(a).cmp(&entry_sort_key(b)));

        let mut grouped: BTreeMap<BoqLineKey, LineAccumulator> = BTreeMap::new();
        for entry in measured {
            let key = (
                entry.standard,
                entry.section_label,
                entry.rate_code,
                entry.description,
            );
            match grouped.entry(key) {
                Entry::Occupied(mut occupied) => {
                    let expected_unit = occupied.get().unit;
                    if expected_unit != entry.unit {
                        return Err(CostError::UnitMismatch {
                            code: occupied.key().2.clone(),
                            expected: expected_unit,
                            actual: entry.unit,
                        });
                    }
                    let acc = occupied.get_mut();
                    acc.gross_qty += entry.gross_qty;
                    acc.deducted_qty += entry.deducted_qty;
                    acc.net_qty += entry.net_qty;
                    acc.deductions.extend(entry.deductions);
                    acc.element_ids.extend(entry.element_ids);
                    acc.global_ids.extend(entry.global_ids);
                }
                Entry::Vacant(vacant) => {
                    vacant.insert(LineAccumulator {
                        unit: entry.unit,
                        gross_qty: entry.gross_qty,
                        deducted_qty: entry.deducted_qty,
                        net_qty: entry.net_qty,
                        rate_sen: entry.rate_sen,
                        deductions: entry.deductions,
                        element_ids: entry.element_ids,
                        global_ids: entry.global_ids,
                    });
                }
            }
        }

        let mut lines = Vec::with_capacity(grouped.len());
        let mut sections: BTreeMap<(MeasurementStandard, String), (usize, i64)> = BTreeMap::new();
        let mut total_sen = 0_i64;

        for (idx, ((standard, section_label, rate_code, description), mut acc)) in
            grouped.into_iter().enumerate()
        {
            acc.deductions
                .sort_by(|a, b| deduction_sort_key(a).cmp(&deduction_sort_key(b)));
            acc.element_ids.sort();
            acc.global_ids.sort();

            let gross_qty = round_qty(acc.gross_qty, 6);
            let deducted_qty = round_qty(acc.deducted_qty, 6);
            let net_qty = round_qty(acc.net_qty, 6);
            let amount_sen = compute_amount_sen(net_qty, acc.rate_sen)?;

            total_sen =
                total_sen
                    .checked_add(amount_sen)
                    .ok_or_else(|| CostError::InvalidGeometry {
                        element_id: rate_code.clone(),
                        reason: "BOQ grand total overflows signed 64-bit sen".to_owned(),
                    })?;

            let sec_entry = sections
                .entry((standard, section_label.clone()))
                .or_insert((0, 0));
            sec_entry.0 += 1;
            sec_entry.1 =
                sec_entry
                    .1
                    .checked_add(amount_sen)
                    .ok_or_else(|| CostError::InvalidGeometry {
                        element_id: rate_code.clone(),
                        reason: "elemental summary total overflows signed 64-bit sen".to_owned(),
                    })?;

            lines.push(BoqLineItem {
                item_no: idx + 1,
                standard,
                section_label,
                rate_code,
                description,
                unit: acc.unit,
                gross_qty,
                deducted_qty,
                net_qty,
                rate_sen: acc.rate_sen,
                amount_sen,
                deductions: acc.deductions,
                element_ids: acc.element_ids,
                global_ids: acc.global_ids,
            });
        }

        let elemental_summary = sections
            .into_iter()
            .map(
                |((standard, section_label), (line_count, sec_total_sen))| ElementalSummary {
                    standard,
                    section_label,
                    line_count,
                    total_sen: sec_total_sen,
                },
            )
            .collect();

        Ok(BoqDocument {
            project_name: project_name.to_owned(),
            state: self.state,
            rate_pack_edition: self.rate_book.edition.clone(),
            lines,
            elemental_summary,
            total_sen,
        })
    }

    /// Computes a deterministic Variation Order diff between `baseline` and `revised` BOQs.
    pub fn diff_boq(baseline: &BoqDocument, revised: &BoqDocument) -> BoqDiff {
        diff_boq(baseline, revised)
    }

    fn measure_and_price(&self, element: &ElementInput) -> Result<MeasuredEntry, CostError> {
        let rate_item =
            self.rate_book
                .get(&element.rate_code)
                .ok_or_else(|| CostError::UnknownRateCode {
                    code: element.rate_code.clone(),
                })?;
        let rate_sen = self
            .rate_book
            .rate_sen_for(&element.rate_code, self.state)?;
        let expected_standard = element.standard();

        if rate_item.standard != expected_standard {
            return Err(CostError::InvalidRatePack {
                reason: format!(
                    "rate '{}' is {} but element '{}' requires {}",
                    element.rate_code, rate_item.standard, element.element_id, expected_standard
                ),
            });
        }

        struct RawMeasurement {
            section_label: String,
            raw_desc: String,
            unit: MeasureUnit,
            gross_qty: f64,
            deducted_qty: f64,
            net_qty: f64,
            deductions: Vec<DeductionRecord>,
            element_ids: Vec<String>,
            global_ids: Vec<String>,
        }

        let raw = match expected_standard {
            MeasurementStandard::Smm2 => {
                let measured = measure_smm2(element)?;
                RawMeasurement {
                    section_label: measured.work_section.label().to_owned(),
                    raw_desc: measured.description,
                    unit: measured.unit,
                    gross_qty: measured.gross_qty,
                    deducted_qty: measured.deducted_qty,
                    net_qty: measured.net_qty,
                    deductions: measured.deductions,
                    element_ids: measured.element_ids,
                    global_ids: measured.global_ids,
                }
            }
            MeasurementStandard::MyCesmm2 => {
                let measured = measure_mycesmm2(element)?;
                RawMeasurement {
                    section_label: measured.section_label,
                    raw_desc: measured.description,
                    unit: measured.unit,
                    gross_qty: measured.qty,
                    deducted_qty: 0.0,
                    net_qty: measured.qty,
                    deductions: Vec::new(),
                    element_ids: measured.element_ids,
                    global_ids: measured.global_ids,
                }
            }
        };

        if rate_item.unit != raw.unit {
            return Err(CostError::UnitMismatch {
                code: element.rate_code.clone(),
                expected: rate_item.unit,
                actual: raw.unit,
            });
        }

        let description = if raw.raw_desc.trim().is_empty() {
            rate_item.description.clone()
        } else {
            raw.raw_desc
        };

        Ok(MeasuredEntry {
            standard: expected_standard,
            section_label: raw.section_label,
            rate_code: element.rate_code.clone(),
            description,
            unit: raw.unit,
            gross_qty: raw.gross_qty,
            deducted_qty: raw.deducted_qty,
            net_qty: raw.net_qty,
            rate_sen,
            deductions: raw.deductions,
            element_ids: raw.element_ids,
            global_ids: raw.global_ids,
        })
    }
}

type BorrowedBoqKey<'a> = (MeasurementStandard, &'a str, &'a str, &'a str);

fn line_borrowed_key(line: &BoqLineItem) -> BorrowedBoqKey<'_> {
    (
        line.standard,
        &line.section_label,
        &line.rate_code,
        &line.description,
    )
}

/// Computes a deterministic Variation Order diff between `baseline` and `revised` BOQs.
pub fn diff_boq(baseline: &BoqDocument, revised: &BoqDocument) -> BoqDiff {
    let mut pairs: BTreeMap<BorrowedBoqKey<'_>, (Option<&BoqLineItem>, Option<&BoqLineItem>)> =
        BTreeMap::new();
    for line in &baseline.lines {
        pairs.entry(line_borrowed_key(line)).or_default().0 = Some(line);
    }
    for line in &revised.lines {
        pairs.entry(line_borrowed_key(line)).or_default().1 = Some(line);
    }

    let mut items = Vec::new();
    let mut additions_sen = 0_i64;
    let mut omissions_sen = 0_i64;

    for ((standard, section_label, rate_code, description), (base_opt, rev_opt)) in pairs {
        match (base_opt, rev_opt) {
            (None, Some(rev)) => {
                let delta_amount_sen = rev.amount_sen;
                accumulate_vo_totals(delta_amount_sen, &mut additions_sen, &mut omissions_sen);
                items.push(BoqDiffItem {
                    change: BoqChangeKind::Added,
                    standard,
                    section_label: section_label.to_owned(),
                    rate_code: rate_code.to_owned(),
                    description: description.to_owned(),
                    unit: rev.unit,
                    baseline_qty: 0.0,
                    revised_qty: rev.net_qty,
                    delta_qty: rev.net_qty,
                    baseline_rate_sen: 0,
                    revised_rate_sen: rev.rate_sen,
                    baseline_amount_sen: 0,
                    revised_amount_sen: rev.amount_sen,
                    delta_amount_sen,
                });
            }
            (Some(base), None) => {
                let delta_amount_sen = 0_i64.saturating_sub(base.amount_sen);
                accumulate_vo_totals(delta_amount_sen, &mut additions_sen, &mut omissions_sen);
                items.push(BoqDiffItem {
                    change: BoqChangeKind::Omitted,
                    standard,
                    section_label: section_label.to_owned(),
                    rate_code: rate_code.to_owned(),
                    description: description.to_owned(),
                    unit: base.unit,
                    baseline_qty: base.net_qty,
                    revised_qty: 0.0,
                    delta_qty: round_qty(-base.net_qty, 6),
                    baseline_rate_sen: base.rate_sen,
                    revised_rate_sen: 0,
                    baseline_amount_sen: base.amount_sen,
                    revised_amount_sen: 0,
                    delta_amount_sen,
                });
            }
            (Some(base), Some(rev)) => {
                let qty_changed = (base.net_qty - rev.net_qty).abs() > 1e-12;
                let rate_changed = base.rate_sen != rev.rate_sen;
                let amount_changed = base.amount_sen != rev.amount_sen;
                if qty_changed || rate_changed || amount_changed {
                    let delta_amount_sen = rev.amount_sen.saturating_sub(base.amount_sen);
                    accumulate_vo_totals(delta_amount_sen, &mut additions_sen, &mut omissions_sen);
                    items.push(BoqDiffItem {
                        change: BoqChangeKind::Modified,
                        standard,
                        section_label: section_label.to_owned(),
                        rate_code: rate_code.to_owned(),
                        description: description.to_owned(),
                        unit: rev.unit,
                        baseline_qty: base.net_qty,
                        revised_qty: rev.net_qty,
                        delta_qty: round_qty(rev.net_qty - base.net_qty, 6),
                        baseline_rate_sen: base.rate_sen,
                        revised_rate_sen: rev.rate_sen,
                        baseline_amount_sen: base.amount_sen,
                        revised_amount_sen: rev.amount_sen,
                        delta_amount_sen,
                    });
                }
            }
            (None, None) => {}
        }
    }

    BoqDiff {
        baseline_total_sen: baseline.total_sen,
        revised_total_sen: revised.total_sen,
        net_variation_sen: revised.total_sen.saturating_sub(baseline.total_sen),
        additions_sen,
        omissions_sen,
        items,
    }
}

fn accumulate_vo_totals(delta_sen: i64, additions_sen: &mut i64, omissions_sen: &mut i64) {
    if delta_sen >= 0 {
        *additions_sen = additions_sen.saturating_add(delta_sen);
    } else {
        *omissions_sen = omissions_sen.saturating_add(0_i64.saturating_sub(delta_sen));
    }
}

#[cfg(test)]
mod tests {
    use aecr_pig::{ContentHash, ElementGuid, NodeId, NodeKind, NodePayload, PigNode};

    use super::{BoqChangeKind, BoqCompiler, diff_boq};
    use crate::element::{
        EarthworkTakeoff, ElementInput, ElementKind, FittingTakeoff, OpeningCutout, WallTakeoff,
        from_pig_box_node,
    };
    use crate::error::CostError;
    use crate::rates::{MalaysianState, RateBook};
    use crate::smm2::WorkSection;

    fn sample_elements() -> Vec<ElementInput> {
        vec![
            ElementInput {
                element_id: "wall-n".to_owned(),
                node_id: None,
                global_id: Some(ElementGuid::from_seed(b"wall-n")),
                rate_code: "JKR-BRK-115".to_owned(),
                description: String::new(),
                kind: ElementKind::Wall(WallTakeoff {
                    work_section: WorkSection::BrickworkAndBlockwork,
                    length_m: 6.0,
                    height_m: 3.0,
                    thickness_m: 0.115,
                    openings: vec![OpeningCutout {
                        opening_id: "win-1".to_owned(),
                        width_m: 1.2,
                        height_m: 1.2,
                    }],
                }),
            },
            ElementInput {
                element_id: "door-1".to_owned(),
                node_id: None,
                global_id: Some(ElementGuid::from_seed(b"door-1")),
                rate_code: "JKR-DOOR-TIMBER".to_owned(),
                description: String::new(),
                kind: ElementKind::Fitting(FittingTakeoff {
                    work_section: WorkSection::CarpentryAndJoinery,
                    count: 2,
                }),
            },
            ElementInput {
                element_id: "cut-1".to_owned(),
                node_id: None,
                global_id: None,
                rate_code: "MYC-E-CUT".to_owned(),
                description: String::new(),
                kind: ElementKind::Earthwork(EarthworkTakeoff {
                    is_cut: true,
                    volume_m3: 100.0,
                }),
            },
        ]
    }

    #[test]
    fn compiles_pig_node_and_tracks_vo_diff_and_drag_delta() -> Result<(), CostError> {
        let book = RateBook::default_malaysia_combined()?;
        let compiler_selangor = BoqCompiler::new(book.clone(), MalaysianState::Selangor);
        let compiler_sarawak = BoqCompiler::new(book, MalaysianState::Sarawak);

        let pig_slab = PigNode {
            id: NodeId(101),
            guid: ElementGuid::from_seed(b"pig-slab-101"),
            name: "slab-101".to_owned(),
            kind: NodeKind::SolidFeature,
            inputs: Vec::new(),
            anchors: Vec::new(),
            payload: NodePayload::BoxSolid {
                origin: [0.0, 0.0, 0.0],
                size: [5.0, 4.0, 0.2],
            },
            content_hash: ContentHash::ZERO,
        };
        let slab_el = from_pig_box_node(&pig_slab, "JKR-CONC-G25", WorkSection::ConcreteWork)?;

        let mut baseline_els = sample_elements();
        baseline_els.push(slab_el.clone());

        let baseline_sel = compiler_selangor.compile("Project Alpha", &baseline_els)?;
        let baseline_swk = compiler_sarawak.compile("Project Alpha", &baseline_els)?;
        assert_eq!(baseline_sel.total_sen, 632_232);
        assert_eq!(baseline_swk.total_sen, 758_678);
        assert!(baseline_swk.total_sen > baseline_sel.total_sen);

        // Verify Tier 0 drag delta matches full compile delta for the dragged slab.
        let pig_slab_stretched = PigNode {
            payload: NodePayload::BoxSolid {
                origin: [0.0, 0.0, 0.0],
                size: [6.0, 4.0, 0.2],
            },
            ..pig_slab
        };
        let slab_stretched = from_pig_box_node(
            &pig_slab_stretched,
            "JKR-CONC-G25",
            WorkSection::ConcreteWork,
        )?;
        let delta_sen =
            compiler_selangor.estimate_delta_sen(Some(&slab_el), Some(&slab_stretched))?;
        assert_eq!(delta_sen, 27_600);

        // Revise BOQ: stretch slab (+0.8 m3 concrete), omit door-1, add paint.
        let mut revised_els = vec![
            baseline_els[0].clone(),
            baseline_els[2].clone(),
            slab_stretched,
        ];
        revised_els.push(ElementInput {
            element_id: "paint-n".to_owned(),
            node_id: None,
            global_id: None,
            rate_code: "JKR-PAINT-EMUL".to_owned(),
            description: String::new(),
            kind: ElementKind::Wall(WallTakeoff {
                work_section: WorkSection::Painting,
                length_m: 6.0,
                height_m: 3.0,
                thickness_m: 0.115,
                openings: Vec::new(),
            }),
        });

        let revised_sel = compiler_selangor.compile("Project Alpha", &revised_els)?;
        let vo = diff_boq(&baseline_sel, &revised_sel);
        assert_eq!(
            vo.net_variation_sen,
            revised_sel.total_sen - baseline_sel.total_sen
        );
        assert_eq!(vo.additions_sen - vo.omissions_sen, vo.net_variation_sen);
        assert_eq!(vo.items.len(), 3);
        let has_omitted_door = vo
            .items
            .iter()
            .any(|i| i.rate_code == "JKR-DOOR-TIMBER" && i.change == BoqChangeKind::Omitted);
        let has_modified_conc = vo
            .items
            .iter()
            .any(|i| i.rate_code == "JKR-CONC-G25" && i.change == BoqChangeKind::Modified);
        let has_added_paint = vo
            .items
            .iter()
            .any(|i| i.rate_code == "JKR-PAINT-EMUL" && i.change == BoqChangeKind::Added);
        assert!(has_omitted_door);
        assert!(has_modified_conc);
        assert!(has_added_paint);
        Ok(())
    }
}
