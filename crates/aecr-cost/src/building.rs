//! Configurable building quantity takeoff rules (walls, slabs, formwork, rebar, fittings, linear work).

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::element::{
    ElementInput, ElementKind, OpeningCutout, RebarTakeoff, SlabTakeoff, WallTakeoff,
};
use crate::error::CostError;
use crate::units::{
    MeasureUnit, MeasurementConfig, kg_to_tonne, rebar_nominal_mass_kg_per_m, round_qty,
};

/// Building trade work sections for elemental Bill of Quantities grouping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkSection {
    /// Preliminaries and general conditions.
    Preliminaries,
    /// Piling and deep foundations.
    Piling,
    /// Excavation and earthwork.
    ExcavationAndEarthwork,
    /// In-situ and precast concrete work.
    ConcreteWork,
    /// Formwork and shuttering.
    Formwork,
    /// Steel bar and fabric reinforcement.
    Reinforcement,
    /// Brickwork and blockwork masonry.
    BrickworkAndBlockwork,
    /// Roofing and waterproofing.
    Roofing,
    /// Carpentry, joinery, and ironmongery.
    CarpentryAndJoinery,
    /// Structural and architectural metalwork.
    Metalwork,
    /// Plastering, screeding, and wall/floor finishes.
    PlasteringAndFinishes,
    /// Glazing works.
    Glazing,
    /// Painting and decorating.
    Painting,
    /// Plumbing and MEP services.
    PlumbingAndMep,
}

impl WorkSection {
    /// Returns the human-readable building trade section heading.
    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Preliminaries => "Preliminaries",
            Self::Piling => "Piling",
            Self::ExcavationAndEarthwork => "Excavation and Earthwork",
            Self::ConcreteWork => "Concrete Work",
            Self::Formwork => "Formwork",
            Self::Reinforcement => "Reinforcement",
            Self::BrickworkAndBlockwork => "Brickwork and Blockwork",
            Self::Roofing => "Roofing",
            Self::CarpentryAndJoinery => "Carpentry and Joinery",
            Self::Metalwork => "Metalwork",
            Self::PlasteringAndFinishes => "Plastering and Finishes",
            Self::Glazing => "Glazing",
            Self::Painting => "Painting",
            Self::PlumbingAndMep => "Plumbing and MEP",
        }
    }
}

impl fmt::Display for WorkSection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Audit record capturing the deduction decision for one opening or structural void.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeductionRecord {
    /// Identifier of the opening or void evaluated.
    pub opening_id: String,
    /// Plan or elevation area of the opening in square meters (`m2`).
    pub area_m2: f64,
    /// `true` if `area_m2` exceeded the configured threshold and was deducted; `false` otherwise.
    pub deducted: bool,
    /// Measurement rule citation governing the decision.
    pub rule_citation: String,
}

/// Deterministic building measured quantity result for an element or aggregated BOQ line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeasuredQuantity {
    /// Building work section classifying this measurement.
    pub work_section: WorkSection,
    /// Rate code referencing the active rate book.
    pub rate_code: String,
    /// Item description carried by the element (may be empty prior to rate book lookup).
    pub description: String,
    /// Measurement unit for `gross_qty`, `deducted_qty`, and `net_qty`.
    pub unit: MeasureUnit,
    /// Gross measured quantity before opening or void deductions.
    pub gross_qty: f64,
    /// Total quantity deducted for openings or voids exceeding the configured threshold.
    pub deducted_qty: f64,
    /// Net billable quantity (`gross_qty - deducted_qty`).
    pub net_qty: f64,
    /// Per-opening audit trail for every evaluated opening or structural void.
    pub deductions: Vec<DeductionRecord>,
    /// Contributing application element identifiers.
    pub element_ids: Vec<String>,
    /// Contributing IFC GlobalIds (`ElementGuid` strings) for 1:1 BIM traceability.
    pub global_ids: Vec<String>,
}

pub(crate) fn ensure_positive_finite(
    element_id: &str,
    field: &str,
    val: f64,
) -> Result<f64, CostError> {
    if !val.is_finite() || val <= 0.0 {
        return Err(CostError::InvalidGeometry {
            element_id: element_id.to_owned(),
            reason: format!("{field} must be finite and > 0 (got {val})"),
        });
    }
    Ok(val)
}

pub(crate) fn ensure_non_negative_finite(
    element_id: &str,
    field: &str,
    val: f64,
) -> Result<f64, CostError> {
    if !val.is_finite() || val < 0.0 {
        return Err(CostError::InvalidGeometry {
            element_id: element_id.to_owned(),
            reason: format!("{field} must be finite and >= 0 (got {val})"),
        });
    }
    Ok(val)
}

fn evaluate_openings(
    element_id: &str,
    openings: &[OpeningCutout],
    threshold_m2: f64,
    citation_deducted: &str,
    citation_kept: &str,
) -> Result<(f64, Vec<DeductionRecord>), CostError> {
    let mut deducted_area_m2 = 0.0_f64;
    let mut records = Vec::with_capacity(openings.len());

    for opening in openings {
        let width_m = ensure_positive_finite(element_id, "opening.width_m", opening.width_m)?;
        let height_m = ensure_positive_finite(element_id, "opening.height_m", opening.height_m)?;
        let raw_area = width_m * height_m;
        let deducted = raw_area > threshold_m2;
        if deducted {
            deducted_area_m2 += raw_area;
        }
        records.push(DeductionRecord {
            opening_id: opening.opening_id.clone(),
            area_m2: round_qty(raw_area, 6),
            deducted,
            rule_citation: if deducted {
                citation_deducted.to_owned()
            } else {
                citation_kept.to_owned()
            },
        });
    }

    Ok((deducted_area_m2, records))
}

fn measure_wall(
    element: &ElementInput,
    wall: &WallTakeoff,
    threshold_m2: f64,
) -> Result<MeasuredQuantity, CostError> {
    let element_id = &element.element_id;
    let length_m = ensure_positive_finite(element_id, "wall.length_m", wall.length_m)?;
    let height_m = ensure_positive_finite(element_id, "wall.height_m", wall.height_m)?;
    let _thickness_m = ensure_positive_finite(element_id, "wall.thickness_m", wall.thickness_m)?;

    let gross_area = length_m * height_m;
    let citation_deducted = format!("Building wall rule: opening > {threshold_m2:.2} m2 deducted");
    let citation_kept = format!("Building wall rule: opening <= {threshold_m2:.2} m2 not deducted");
    let (deducted_area, deductions) = evaluate_openings(
        element_id,
        &wall.openings,
        threshold_m2,
        &citation_deducted,
        &citation_kept,
    )?;

    if deducted_area > gross_area {
        return Err(CostError::InvalidGeometry {
            element_id: element_id.clone(),
            reason: format!(
                "deducted opening area ({deducted_area:.4} m2) exceeds gross wall area \
                 ({gross_area:.4} m2)"
            ),
        });
    }

    let (element_ids, global_ids) = element.trace_ids();
    Ok(MeasuredQuantity {
        work_section: wall.work_section,
        rate_code: element.rate_code.clone(),
        description: element.description.clone(),
        unit: MeasureUnit::M2,
        gross_qty: round_qty(gross_area, 6),
        deducted_qty: round_qty(deducted_area, 6),
        net_qty: round_qty(gross_area - deducted_area, 6),
        deductions,
        element_ids,
        global_ids,
    })
}

fn measure_slab(
    element: &ElementInput,
    slab: &SlabTakeoff,
    threshold_m2: f64,
) -> Result<MeasuredQuantity, CostError> {
    let element_id = &element.element_id;
    let area_m2 = ensure_positive_finite(element_id, "slab.area_m2", slab.area_m2)?;
    let thickness_m = ensure_positive_finite(element_id, "slab.thickness_m", slab.thickness_m)?;
    let perimeter_m = ensure_non_negative_finite(element_id, "slab.perimeter_m", slab.perimeter_m)?;

    let citation_deducted =
        format!("Building slab rule: structural void > {threshold_m2:.2} m2 deducted");
    let citation_kept =
        format!("Building slab rule: structural void <= {threshold_m2:.2} m2 not deducted");
    let (deducted_void_area, deductions) = evaluate_openings(
        element_id,
        &slab.voids,
        threshold_m2,
        &citation_deducted,
        &citation_kept,
    )?;

    if deducted_void_area > area_m2 {
        return Err(CostError::InvalidGeometry {
            element_id: element_id.clone(),
            reason: format!(
                "deducted void area ({deducted_void_area:.4} m2) exceeds gross slab area \
                 ({area_m2:.4} m2)"
            ),
        });
    }

    let (element_ids, global_ids) = element.trace_ids();
    let is_formwork = slab.measure_formwork || slab.work_section == WorkSection::Formwork;
    if is_formwork {
        let gross_m2 = area_m2 + perimeter_m * thickness_m;
        let net_m2 = gross_m2 - deducted_void_area;
        Ok(MeasuredQuantity {
            work_section: WorkSection::Formwork,
            rate_code: element.rate_code.clone(),
            description: element.description.clone(),
            unit: MeasureUnit::M2,
            gross_qty: round_qty(gross_m2, 6),
            deducted_qty: round_qty(deducted_void_area, 6),
            net_qty: round_qty(net_m2, 6),
            deductions,
            element_ids,
            global_ids,
        })
    } else {
        let gross_m3 = area_m2 * thickness_m;
        let deducted_m3 = deducted_void_area * thickness_m;
        let net_m3 = gross_m3 - deducted_m3;
        Ok(MeasuredQuantity {
            work_section: slab.work_section,
            rate_code: element.rate_code.clone(),
            description: element.description.clone(),
            unit: MeasureUnit::M3,
            gross_qty: round_qty(gross_m3, 6),
            deducted_qty: round_qty(deducted_m3, 6),
            net_qty: round_qty(net_m3, 6),
            deductions,
            element_ids,
            global_ids,
        })
    }
}

fn measure_rebar(
    element: &ElementInput,
    rebar: &RebarTakeoff,
) -> Result<MeasuredQuantity, CostError> {
    let element_id = &element.element_id;
    let bar_length_m =
        ensure_positive_finite(element_id, "rebar.bar_length_m", rebar.bar_length_m)?;
    if rebar.bar_count == 0 {
        return Err(CostError::InvalidGeometry {
            element_id: element_id.clone(),
            reason: "rebar.bar_count must be > 0".to_owned(),
        });
    }
    if !rebar.lap_factor.is_finite() || rebar.lap_factor < 1.0 {
        return Err(CostError::InvalidGeometry {
            element_id: element_id.clone(),
            reason: format!(
                "rebar.lap_factor must be finite and >= 1.0 (got {})",
                rebar.lap_factor
            ),
        });
    }
    let unit_mass_kg_per_m = rebar_nominal_mass_kg_per_m(rebar.bar_diameter_mm)?;
    let total_kg =
        bar_length_m * f64::from(rebar.bar_count) * rebar.lap_factor * unit_mass_kg_per_m;
    let tonnes = round_qty(kg_to_tonne(total_kg), 6);
    let (element_ids, global_ids) = element.trace_ids();

    Ok(MeasuredQuantity {
        work_section: WorkSection::Reinforcement,
        rate_code: element.rate_code.clone(),
        description: element.description.clone(),
        unit: MeasureUnit::Tonne,
        gross_qty: tonnes,
        deducted_qty: 0.0,
        net_qty: tonnes,
        deductions: Vec::new(),
        element_ids,
        global_ids,
    })
}

/// Applies configurable building measurement rules to an [`ElementInput`].
pub fn measure_building(
    element: &ElementInput,
    config: &MeasurementConfig,
) -> Result<MeasuredQuantity, CostError> {
    config.validate()?;
    let threshold_m2 = config.opening_deduction_threshold_m2;
    let element_id = &element.element_id;

    match &element.kind {
        ElementKind::Wall(wall) => measure_wall(element, wall, threshold_m2),
        ElementKind::Slab(slab) => measure_slab(element, slab, threshold_m2),
        ElementKind::Rebar(rebar) => measure_rebar(element, rebar),
        ElementKind::Fitting(fitting) => {
            if fitting.count == 0 {
                return Err(CostError::InvalidGeometry {
                    element_id: element_id.clone(),
                    reason: "fitting.count must be > 0".to_owned(),
                });
            }
            let qty = f64::from(fitting.count);
            let (element_ids, global_ids) = element.trace_ids();
            Ok(MeasuredQuantity {
                work_section: fitting.work_section,
                rate_code: element.rate_code.clone(),
                description: element.description.clone(),
                unit: MeasureUnit::Nr,
                gross_qty: qty,
                deducted_qty: 0.0,
                net_qty: qty,
                deductions: Vec::new(),
                element_ids,
                global_ids,
            })
        }
        ElementKind::Linear(linear) => {
            let length_m = ensure_positive_finite(element_id, "linear.length_m", linear.length_m)?;
            let rounded = round_qty(length_m, 6);
            let (element_ids, global_ids) = element.trace_ids();
            Ok(MeasuredQuantity {
                work_section: linear.work_section,
                rate_code: element.rate_code.clone(),
                description: element.description.clone(),
                unit: MeasureUnit::M,
                gross_qty: rounded,
                deducted_qty: 0.0,
                net_qty: rounded,
                deductions: Vec::new(),
                element_ids,
                global_ids,
            })
        }
        ElementKind::Earthwork(_)
        | ElementKind::PipeTrench(_)
        | ElementKind::RoadCorridor(_)
        | ElementKind::Drainage { .. } => Err(CostError::InvalidGeometry {
            element_id: element_id.clone(),
            reason: "civil element requires civil measurement, not building measurement".to_owned(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::{WorkSection, measure_building};
    use crate::element::{
        ElementInput, ElementKind, FittingTakeoff, LinearTakeoff, OpeningCutout, RebarTakeoff,
        SlabTakeoff, WallTakeoff,
    };
    use crate::error::CostError;
    use crate::units::{MeasureUnit, MeasurementConfig};

    #[test]
    fn building_opening_deduction_respects_default_and_custom_thresholds() -> Result<(), CostError>
    {
        let wall = ElementInput {
            element_id: "wall-test".to_owned(),
            node_id: None,
            global_id: None,
            rate_code: "ISO-BRK-115".to_owned(),
            description: "115mm clay brick wall".to_owned(),
            kind: ElementKind::Wall(WallTakeoff {
                work_section: WorkSection::BrickworkAndBlockwork,
                length_m: 4.0,
                height_m: 3.0,
                thickness_m: 0.115,
                openings: vec![
                    OpeningCutout {
                        opening_id: "op-049".to_owned(),
                        width_m: 0.7,
                        height_m: 0.7,
                    },
                    OpeningCutout {
                        opening_id: "op-050".to_owned(),
                        width_m: 0.5,
                        height_m: 1.0,
                    },
                    OpeningCutout {
                        opening_id: "op-051".to_owned(),
                        width_m: 0.51,
                        height_m: 1.0,
                    },
                    OpeningCutout {
                        opening_id: "op-105".to_owned(),
                        width_m: 1.05,
                        height_m: 1.0,
                    },
                ],
            }),
        };

        let default_cfg = MeasurementConfig::default();
        let qty_default = measure_building(&wall, &default_cfg)?;
        assert_eq!(qty_default.unit, MeasureUnit::M2);
        assert!((qty_default.gross_qty - 12.0).abs() < 1e-9);
        assert!((qty_default.deducted_qty - 1.56).abs() < 1e-9);
        assert!((qty_default.net_qty - 10.44).abs() < 1e-9);
        assert_eq!(qty_default.deductions.len(), 4);
        assert!(!qty_default.deductions[0].deducted);
        assert!(!qty_default.deductions[1].deducted);
        assert!(qty_default.deductions[2].deducted);
        assert!(qty_default.deductions[3].deducted);
        assert!(qty_default.deductions[2].rule_citation.contains("0.50 m2"));

        let custom_cfg = MeasurementConfig::with_opening_deduction_threshold_m2(1.0)?;
        let qty_custom = measure_building(&wall, &custom_cfg)?;
        assert!((qty_custom.deducted_qty - 1.05).abs() < 1e-9);
        assert!((qty_custom.net_qty - 10.95).abs() < 1e-9);
        assert!(!qty_custom.deductions[2].deducted);
        assert!(qty_custom.deductions[3].deducted);
        assert!(qty_custom.deductions[3].rule_citation.contains("1.00 m2"));
        Ok(())
    }

    #[test]
    fn building_slab_concrete_formwork_rebar_fittings_and_linear() -> Result<(), CostError> {
        let cfg = MeasurementConfig::default();
        let voids = vec![
            OpeningCutout {
                opening_id: "small-pipe".to_owned(),
                width_m: 0.5,
                height_m: 1.0,
            },
            OpeningCutout {
                opening_id: "shaft-void".to_owned(),
                width_m: 2.0,
                height_m: 1.0,
            },
        ];

        let concrete = ElementInput {
            element_id: "slab-c".to_owned(),
            node_id: None,
            global_id: None,
            rate_code: "ISO-CONC-C25".to_owned(),
            description: String::new(),
            kind: ElementKind::Slab(SlabTakeoff {
                work_section: WorkSection::ConcreteWork,
                area_m2: 20.0,
                thickness_m: 0.2,
                perimeter_m: 18.0,
                measure_formwork: false,
                voids: voids.clone(),
            }),
        };
        let conc_qty = measure_building(&concrete, &cfg)?;
        assert_eq!(conc_qty.unit, MeasureUnit::M3);
        assert!((conc_qty.gross_qty - 4.0).abs() < 1e-9);
        assert!((conc_qty.deducted_qty - 0.4).abs() < 1e-9);
        assert!((conc_qty.net_qty - 3.6).abs() < 1e-9);

        let formwork = ElementInput {
            element_id: "slab-fw".to_owned(),
            node_id: None,
            global_id: None,
            rate_code: "ISO-FORM-SOFFIT".to_owned(),
            description: String::new(),
            kind: ElementKind::Slab(SlabTakeoff {
                work_section: WorkSection::Formwork,
                area_m2: 20.0,
                thickness_m: 0.2,
                perimeter_m: 18.0,
                measure_formwork: true,
                voids,
            }),
        };
        let fw_qty = measure_building(&formwork, &cfg)?;
        assert_eq!(fw_qty.unit, MeasureUnit::M2);
        assert!((fw_qty.gross_qty - 23.6).abs() < 1e-9);
        assert!((fw_qty.deducted_qty - 2.0).abs() < 1e-9);
        assert!((fw_qty.net_qty - 21.6).abs() < 1e-9);

        let rebar = ElementInput {
            element_id: "rebar-1".to_owned(),
            node_id: None,
            global_id: None,
            rate_code: "ISO-REBAR-HY".to_owned(),
            description: String::new(),
            kind: ElementKind::Rebar(RebarTakeoff {
                bar_diameter_mm: 12,
                bar_length_m: 6.0,
                bar_count: 10,
                lap_factor: 1.1,
            }),
        };
        let rebar_qty = measure_building(&rebar, &cfg)?;
        assert_eq!(rebar_qty.unit, MeasureUnit::Tonne);
        assert!((rebar_qty.net_qty - 0.058608).abs() < 1e-9);

        let door = ElementInput {
            element_id: "door-1".to_owned(),
            node_id: None,
            global_id: None,
            rate_code: "ISO-DOOR-TIMBER".to_owned(),
            description: String::new(),
            kind: ElementKind::Fitting(FittingTakeoff {
                work_section: WorkSection::CarpentryAndJoinery,
                count: 3,
            }),
        };
        let door_qty = measure_building(&door, &cfg)?;
        assert_eq!(door_qty.unit, MeasureUnit::Nr);
        assert!((door_qty.net_qty - 3.0).abs() < 1e-9);

        let skirt = ElementInput {
            element_id: "skirt-1".to_owned(),
            node_id: None,
            global_id: None,
            rate_code: "ISO-TRIM-SKIRT".to_owned(),
            description: String::new(),
            kind: ElementKind::Linear(LinearTakeoff {
                work_section: WorkSection::PlasteringAndFinishes,
                length_m: 14.25,
            }),
        };
        let skirt_qty = measure_building(&skirt, &cfg)?;
        assert_eq!(skirt_qty.unit, MeasureUnit::M);
        assert!((skirt_qty.net_qty - 14.25).abs() < 1e-9);
        Ok(())
    }
}
