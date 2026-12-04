//! Deterministic Bill of Quantities (BOQ) compiler, Tier 0 drag delta, and VO diffing.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;

use serde::{Deserialize, Serialize};

use crate::building::{DeductionRecord, measure_building};
use crate::civil::measure_civil;
use crate::element::ElementInput;
use crate::error::CostError;
use crate::rates::{RateBook, RegionCode};
use crate::units::{
    CurrencyCode, MeasureUnit, MeasurementConfig, MeasurementStandard, compute_amount_minor,
    format_minor_units, round_qty,
};

type BoqLineKey = (MeasurementStandard, String, String, String);

/// Compiled, deterministically ordered Bill of Quantities line item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoqLineItem {
    /// 1-based sequential line item number.
    pub item_no: usize,
    /// Governing measurement standard (`Building`, `Civil`, or `Custom`).
    pub standard: MeasurementStandard,
    /// Trade section or civil class heading.
    pub section_label: String,
    /// Rate code referencing the active rate book.
    pub rate_code: String,
    /// Standard or overridden BOQ item description.
    pub description: String,
    /// Measurement unit (`m`, `m2`, `m3`, `tonne`, `nr`, etc.).
    pub unit: MeasureUnit,
    /// Aggregated gross quantity before opening or void deductions.
    pub gross_qty: f64,
    /// Aggregated quantity deducted for openings or voids exceeding the configured threshold.
    pub deducted_qty: f64,
    /// Aggregated net billable quantity (`gross_qty - deducted_qty`).
    pub net_qty: f64,
    /// Region-adjusted unit rate in integer currency minor units.
    pub rate_minor: i64,
    /// Extended line total in integer currency minor units (`net_qty * rate_minor`, rounded).
    pub amount_minor: i64,
    /// Deterministic audit trail of all evaluated openings and structural voids.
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
    /// Exact integer minor-unit subtotal across all lines in this section.
    pub total_minor: i64,
}

/// Complete compiled Bill of Quantities document with elemental summary and minor-unit total.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoqDocument {
    /// Project or package title.
    pub project_name: String,
    /// Region code used to scale base rates.
    pub region: RegionCode,
    /// ISO 4217 currency code of all monetary fields in this document.
    pub currency: CurrencyCode,
    /// Rate pack edition label used during compilation.
    pub rate_pack_edition: String,
    /// Deterministically sorted BOQ line items.
    pub lines: Vec<BoqLineItem>,
    /// Deterministically sorted trade/civil elemental summaries.
    pub elemental_summary: Vec<ElementalSummary>,
    /// Grand BOQ total in integer currency minor units.
    pub total_minor: i64,
}

impl BoqDocument {
    /// Formats `total_minor` into a decimal string using `self.currency` precision.
    #[inline]
    pub fn total_formatted(&self) -> String {
        format_minor_units(self.total_minor, &self.currency)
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
    /// Unit rate in the baseline BOQ in minor units (`0` when `Added`).
    pub baseline_rate_minor: i64,
    /// Unit rate in the revised BOQ in minor units (`0` when `Omitted`).
    pub revised_rate_minor: i64,
    /// Extended amount in the baseline BOQ in minor units (`0` when `Added`).
    pub baseline_amount_minor: i64,
    /// Extended amount in the revised BOQ in minor units (`0` when `Omitted`).
    pub revised_amount_minor: i64,
    /// Net cost variation in integer minor units (`revised_amount_minor - baseline_amount_minor`).
    pub delta_amount_minor: i64,
}

/// Complete Variation Order (VO) delta report between two [`BoqDocument`] revisions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoqDiff {
    /// Grand total of the baseline BOQ in minor units.
    pub baseline_total_minor: i64,
    /// Grand total of the revised BOQ in minor units.
    pub revised_total_minor: i64,
    /// Net variation in minor units (`revised_total_minor - baseline_total_minor`).
    pub net_variation_minor: i64,
    /// Total value of additions (`delta_amount_minor > 0`) in minor units.
    pub additions_minor: i64,
    /// Non-negative magnitude of omissions (`delta_amount_minor < 0`) in minor units.
    pub omissions_minor: i64,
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
    rate_minor: i64,
    deductions: Vec<DeductionRecord>,
    element_ids: Vec<String>,
    global_ids: Vec<String>,
}

type EntrySortKey<'a> = (
    &'a MeasurementStandard,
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
        &entry.standard,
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
    rate_minor: i64,
    deductions: Vec<DeductionRecord>,
    element_ids: Vec<String>,
    global_ids: Vec<String>,
}

/// Deterministic Bill of Quantities compiler driven by a [`RateBook`], [`RegionCode`],
/// and [`MeasurementConfig`].
#[derive(Debug, Clone)]
pub struct BoqCompiler {
    rate_book: RateBook,
    region: RegionCode,
    config: MeasurementConfig,
}

impl BoqCompiler {
    /// Creates a [`BoqCompiler`] backed by `rate_book`, priced for `region`,
    /// using [`MeasurementConfig::default`].
    pub fn new(rate_book: RateBook, region: RegionCode) -> Self {
        Self::with_config(rate_book, region, MeasurementConfig::default())
    }

    /// Creates a [`BoqCompiler`] with an explicit [`MeasurementConfig`].
    pub fn with_config(rate_book: RateBook, region: RegionCode, config: MeasurementConfig) -> Self {
        let normalized_region = if let Ok(normalized) = RegionCode::new(&region.0) {
            normalized
        } else {
            region
        };
        Self {
            rate_book,
            region: normalized_region,
            config,
        }
    }

    /// Returns the pricing [`RegionCode`].
    #[inline]
    pub const fn region(&self) -> &RegionCode {
        &self.region
    }

    /// Returns a reference to the active [`RateBook`].
    #[inline]
    pub const fn rate_book(&self) -> &RateBook {
        &self.rate_book
    }

    /// Returns a reference to the active [`MeasurementConfig`].
    #[inline]
    pub const fn config(&self) -> &MeasurementConfig {
        &self.config
    }

    /// Measures, validates, and prices one [`ElementInput`] for Tier 0 preview (`< 16 ms`).
    pub fn estimate_element_minor(&self, element: &ElementInput) -> Result<i64, CostError> {
        let entry = self.measure_and_price(element)?;
        compute_amount_minor(entry.net_qty, entry.rate_minor)
    }

    /// Computes the fast Tier 0 signed minor-unit delta between `before` and `after` states.
    pub fn estimate_delta_minor(
        &self,
        before: Option<&ElementInput>,
        after: Option<&ElementInput>,
    ) -> Result<i64, CostError> {
        let before_minor = match before {
            Some(el) => self.estimate_element_minor(el)?,
            None => 0,
        };
        let after_minor = match after {
            Some(el) => self.estimate_element_minor(el)?,
            None => 0,
        };
        after_minor
            .checked_sub(before_minor)
            .ok_or_else(|| CostError::InvalidGeometry {
                element_id: after
                    .or(before)
                    .map_or_else(|| "delta".to_owned(), |e| e.element_id.clone()),
                reason: "cost delta overflows signed 64-bit minor units".to_owned(),
            })
    }

    /// Compiles a slice of [`ElementInput`] items into a byte-deterministic [`BoqDocument`].
    pub fn compile(
        &self,
        project_name: &str,
        elements: &[ElementInput],
    ) -> Result<BoqDocument, CostError> {
        self.config.validate()?;
        let _ = self.rate_book.region_factor_bps(&self.region)?;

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
                        rate_minor: entry.rate_minor,
                        deductions: entry.deductions,
                        element_ids: entry.element_ids,
                        global_ids: entry.global_ids,
                    });
                }
            }
        }

        let mut lines = Vec::with_capacity(grouped.len());
        let mut sections: BTreeMap<(MeasurementStandard, String), (usize, i64)> = BTreeMap::new();
        let mut total_minor = 0_i64;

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
            let amount_minor = compute_amount_minor(net_qty, acc.rate_minor)?;

            total_minor = total_minor.checked_add(amount_minor).ok_or_else(|| {
                CostError::InvalidGeometry {
                    element_id: rate_code.clone(),
                    reason: "BOQ grand total overflows signed 64-bit minor units".to_owned(),
                }
            })?;

            let sec_entry = sections
                .entry((standard.clone(), section_label.clone()))
                .or_insert((0, 0));
            sec_entry.0 += 1;
            sec_entry.1 = sec_entry.1.checked_add(amount_minor).ok_or_else(|| {
                CostError::InvalidGeometry {
                    element_id: rate_code.clone(),
                    reason: "elemental summary total overflows signed 64-bit minor units"
                        .to_owned(),
                }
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
                rate_minor: acc.rate_minor,
                amount_minor,
                deductions: acc.deductions,
                element_ids: acc.element_ids,
                global_ids: acc.global_ids,
            });
        }

        let elemental_summary = sections
            .into_iter()
            .map(
                |((standard, section_label), (line_count, sec_total_minor))| ElementalSummary {
                    standard,
                    section_label,
                    line_count,
                    total_minor: sec_total_minor,
                },
            )
            .collect();

        Ok(BoqDocument {
            project_name: project_name.to_owned(),
            region: self.region.clone(),
            currency: self.rate_book.currency.clone(),
            rate_pack_edition: self.rate_book.edition.clone(),
            lines,
            elemental_summary,
            total_minor,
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
        let rate_minor = self
            .rate_book
            .rate_minor_for(&element.rate_code, &self.region)?;
        let geometry_standard = element.standard();

        let entry_standard = match &rate_item.standard {
            MeasurementStandard::Building => {
                if geometry_standard != MeasurementStandard::Building {
                    return Err(CostError::InvalidRatePack {
                        reason: format!(
                            "rate '{}' is {} but element '{}' requires {}",
                            element.rate_code,
                            rate_item.standard,
                            element.element_id,
                            geometry_standard
                        ),
                    });
                }
                MeasurementStandard::Building
            }
            MeasurementStandard::Civil => {
                if geometry_standard != MeasurementStandard::Civil {
                    return Err(CostError::InvalidRatePack {
                        reason: format!(
                            "rate '{}' is {} but element '{}' requires {}",
                            element.rate_code,
                            rate_item.standard,
                            element.element_id,
                            geometry_standard
                        ),
                    });
                }
                MeasurementStandard::Civil
            }
            MeasurementStandard::Custom(name) => MeasurementStandard::Custom(name.clone()),
        };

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

        let raw = match geometry_standard {
            MeasurementStandard::Building | MeasurementStandard::Custom(_) => {
                let measured = measure_building(element, &self.config)?;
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
            MeasurementStandard::Civil => {
                let measured = measure_civil(element)?;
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
            standard: entry_standard,
            section_label: raw.section_label,
            rate_code: element.rate_code.clone(),
            description,
            unit: raw.unit,
            gross_qty: raw.gross_qty,
            deducted_qty: raw.deducted_qty,
            net_qty: raw.net_qty,
            rate_minor,
            deductions: raw.deductions,
            element_ids: raw.element_ids,
            global_ids: raw.global_ids,
        })
    }
}

type BorrowedBoqKey<'a> = (&'a MeasurementStandard, &'a str, &'a str, &'a str);

fn line_borrowed_key(line: &BoqLineItem) -> BorrowedBoqKey<'_> {
    (
        &line.standard,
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
    let mut additions_minor = 0_i64;
    let mut omissions_minor = 0_i64;

    for ((standard, section_label, rate_code, description), (base_opt, rev_opt)) in pairs {
        match (base_opt, rev_opt) {
            (None, Some(rev)) => {
                let delta_amount_minor = rev.amount_minor;
                accumulate_vo_totals(
                    delta_amount_minor,
                    &mut additions_minor,
                    &mut omissions_minor,
                );
                items.push(BoqDiffItem {
                    change: BoqChangeKind::Added,
                    standard: standard.clone(),
                    section_label: section_label.to_owned(),
                    rate_code: rate_code.to_owned(),
                    description: description.to_owned(),
                    unit: rev.unit,
                    baseline_qty: 0.0,
                    revised_qty: rev.net_qty,
                    delta_qty: rev.net_qty,
                    baseline_rate_minor: 0,
                    revised_rate_minor: rev.rate_minor,
                    baseline_amount_minor: 0,
                    revised_amount_minor: rev.amount_minor,
                    delta_amount_minor,
                });
            }
            (Some(base), None) => {
                let delta_amount_minor = 0_i64.saturating_sub(base.amount_minor);
                accumulate_vo_totals(
                    delta_amount_minor,
                    &mut additions_minor,
                    &mut omissions_minor,
                );
                items.push(BoqDiffItem {
                    change: BoqChangeKind::Omitted,
                    standard: standard.clone(),
                    section_label: section_label.to_owned(),
                    rate_code: rate_code.to_owned(),
                    description: description.to_owned(),
                    unit: base.unit,
                    baseline_qty: base.net_qty,
                    revised_qty: 0.0,
                    delta_qty: round_qty(-base.net_qty, 6),
                    baseline_rate_minor: base.rate_minor,
                    revised_rate_minor: 0,
                    baseline_amount_minor: base.amount_minor,
                    revised_amount_minor: 0,
                    delta_amount_minor,
                });
            }
            (Some(base), Some(rev)) => {
                let qty_changed = (base.net_qty - rev.net_qty).abs() > 1e-12;
                let rate_changed = base.rate_minor != rev.rate_minor;
                let amount_changed = base.amount_minor != rev.amount_minor;
                if qty_changed || rate_changed || amount_changed {
                    let delta_amount_minor = rev.amount_minor.saturating_sub(base.amount_minor);
                    accumulate_vo_totals(
                        delta_amount_minor,
                        &mut additions_minor,
                        &mut omissions_minor,
                    );
                    items.push(BoqDiffItem {
                        change: BoqChangeKind::Modified,
                        standard: standard.clone(),
                        section_label: section_label.to_owned(),
                        rate_code: rate_code.to_owned(),
                        description: description.to_owned(),
                        unit: rev.unit,
                        baseline_qty: base.net_qty,
                        revised_qty: rev.net_qty,
                        delta_qty: round_qty(rev.net_qty - base.net_qty, 6),
                        baseline_rate_minor: base.rate_minor,
                        revised_rate_minor: rev.rate_minor,
                        baseline_amount_minor: base.amount_minor,
                        revised_amount_minor: rev.amount_minor,
                        delta_amount_minor,
                    });
                }
            }
            (None, None) => {}
        }
    }

    BoqDiff {
        baseline_total_minor: baseline.total_minor,
        revised_total_minor: revised.total_minor,
        net_variation_minor: revised.total_minor.saturating_sub(baseline.total_minor),
        additions_minor,
        omissions_minor,
        items,
    }
}

fn accumulate_vo_totals(delta_minor: i64, additions_minor: &mut i64, omissions_minor: &mut i64) {
    if delta_minor >= 0 {
        *additions_minor = additions_minor.saturating_add(delta_minor);
    } else {
        *omissions_minor = omissions_minor.saturating_add(0_i64.saturating_sub(delta_minor));
    }
}

#[cfg(test)]
mod tests {
    use aecr_pig::{ContentHash, ElementGuid, NodeId, NodeKind, NodePayload, PigNode};

    use super::{BoqChangeKind, BoqCompiler, diff_boq};
    use crate::building::WorkSection;
    use crate::element::{
        EarthworkTakeoff, ElementInput, ElementKind, FittingTakeoff, OpeningCutout, WallTakeoff,
        from_pig_box_node,
    };
    use crate::error::CostError;
    use crate::rates::{RateBook, RegionCode};
    use crate::units::{CurrencyCode, MeasurementConfig, MeasurementStandard};

    fn iso_sample_elements() -> Vec<ElementInput> {
        vec![
            ElementInput {
                element_id: "wall-n".to_owned(),
                node_id: None,
                global_id: Some(ElementGuid::from_seed(b"wall-n")),
                rate_code: "ISO-BRK-115".to_owned(),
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
                rate_code: "ISO-DOOR-TIMBER".to_owned(),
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
                rate_code: "ISO-CIV-E-CUT".to_owned(),
                description: String::new(),
                kind: ElementKind::Earthwork(EarthworkTakeoff {
                    is_cut: true,
                    volume_m3: 100.0,
                }),
            },
        ]
    }

    fn my_sample_elements() -> Vec<ElementInput> {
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
    fn compiles_iso_generic_usd_pack_and_respects_custom_threshold() -> Result<(), CostError> {
        let iso_book = RateBook::builtin_pack("iso/generic")?;
        let compiler = BoqCompiler::new(iso_book.clone(), RegionCode::default());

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
        let slab_el = from_pig_box_node(&pig_slab, "ISO-CONC-C25", WorkSection::ConcreteWork)?;

        let mut els = iso_sample_elements();
        els.push(slab_el.clone());

        let doc = compiler.compile("Global Project", &els)?;
        assert_eq!(doc.currency, CurrencyCode::usd());
        assert_eq!(doc.region, RegionCode::default());
        assert_eq!(doc.total_minor, 320_992);
        assert_eq!(doc.total_formatted(), "3209.92");

        let pig_slab_stretched = PigNode {
            payload: NodePayload::BoxSolid {
                origin: [0.0, 0.0, 0.0],
                size: [6.0, 4.0, 0.2],
            },
            ..pig_slab
        };
        let slab_stretched = from_pig_box_node(
            &pig_slab_stretched,
            "ISO-CONC-C25",
            WorkSection::ConcreteWork,
        )?;
        assert_eq!(
            compiler.estimate_delta_minor(Some(&slab_el), Some(&slab_stretched))?,
            11_600
        );

        let custom_cfg = MeasurementConfig::with_opening_deduction_threshold_m2(2.0)?;
        let custom_compiler = BoqCompiler::with_config(iso_book, RegionCode::default(), custom_cfg);
        let wall_only = &els[0..1];
        let wall_doc = custom_compiler.compile("Custom Threshold", wall_only)?;
        // 18.0 m2 gross, 1.44 m2 opening <= 2.0 m2 so not deducted: 18 * 3200 = 57_600.
        assert_eq!(wall_doc.total_minor, 57_600);
        Ok(())
    }

    #[test]
    fn compiles_optional_malaysia_pack_and_tracks_vo_diff() -> Result<(), CostError> {
        let mut book = RateBook::builtin_pack("my/jkr-building")?;
        let civil = RateBook::builtin_pack("my/mycesmm2-civil")?;
        book.merge(&civil)?;

        let compiler_my10 = BoqCompiler::new(book.clone(), RegionCode::new("MY-10")?);
        let compiler_my13 = BoqCompiler::new(book, RegionCode::new("MY-13")?);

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

        let mut baseline_els = my_sample_elements();
        baseline_els.push(slab_el.clone());

        let baseline_my10 = compiler_my10.compile("Project Alpha", &baseline_els)?;
        let baseline_my13 = compiler_my13.compile("Project Alpha", &baseline_els)?;
        assert_eq!(baseline_my10.currency, CurrencyCode::new("MYR")?);
        assert_eq!(baseline_my10.total_minor, 632_232);
        assert_eq!(baseline_my13.total_minor, 758_678);
        assert!(baseline_my13.total_minor > baseline_my10.total_minor);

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
        let delta_minor =
            compiler_my10.estimate_delta_minor(Some(&slab_el), Some(&slab_stretched))?;
        assert_eq!(delta_minor, 27_600);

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

        let revised_my10 = compiler_my10.compile("Project Alpha", &revised_els)?;
        let vo = diff_boq(&baseline_my10, &revised_my10);
        assert_eq!(
            vo.net_variation_minor,
            revised_my10.total_minor - baseline_my10.total_minor
        );
        assert_eq!(
            vo.additions_minor - vo.omissions_minor,
            vo.net_variation_minor
        );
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

    #[test]
    fn compiles_custom_standard_rate_pack() -> Result<(), CostError> {
        let json = r#"{
            "pack_id": "csi-custom",
            "edition": "CSI MasterFormat Custom",
            "citation": "CSI MasterFormat",
            "currency": "USD",
            "region_factors_bps": { "US-CA": 11000 },
            "items": [
                {
                    "code": "CSI-04-BRK",
                    "standard": "CSI",
                    "section": "masonry",
                    "description": "Clay masonry wall",
                    "unit": "m2",
                    "base_rate_minor": 5000,
                    "citation": "CSI 04 21 13"
                }
            ]
        }"#;
        let book = RateBook::from_json_str(json)?;
        let compiler = BoqCompiler::new(book, RegionCode::new("US-CA")?);
        let wall = ElementInput {
            element_id: "w-1".to_owned(),
            node_id: None,
            global_id: None,
            rate_code: "CSI-04-BRK".to_owned(),
            description: String::new(),
            kind: ElementKind::Wall(WallTakeoff {
                work_section: WorkSection::BrickworkAndBlockwork,
                length_m: 4.0,
                height_m: 3.0,
                thickness_m: 0.115,
                openings: Vec::new(),
            }),
        };
        let doc = compiler.compile("CA Project", &[wall])?;
        assert_eq!(doc.lines.len(), 1);
        assert_eq!(
            doc.lines[0].standard,
            MeasurementStandard::Custom("CSI".to_owned())
        );
        // 12.0 m2 * (5000 * 1.10 = 5500 minor/m2) = 66_000 minor units ($660.00).
        assert_eq!(doc.total_minor, 66_000);
        Ok(())
    }
}
