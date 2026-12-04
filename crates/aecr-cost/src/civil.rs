//! Civil engineering quantity takeoff rules (earthworks, pipe trenches, road corridors, drainage).

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::building::ensure_positive_finite;
use crate::element::{ElementInput, ElementKind};
use crate::error::CostError;
use crate::units::{MeasureUnit, round_qty};

/// Civil engineering work classes (for example, CESMM4 / MyCESMM2 Class A..Class X).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CivilClass {
    /// Class A: General Items.
    ClassA,
    /// Class B: Ground Investigation.
    ClassB,
    /// Class D: Demolition and Site Clearance.
    ClassD,
    /// Class E: Earthworks.
    ClassE,
    /// Class G: Concrete Work.
    ClassG,
    /// Class I: Pipework — Pipes.
    ClassI,
    /// Class J: Pipework — Fittings and Valves.
    ClassJ,
    /// Class K: Pipework — Manholes, Pipework Ancillaries, and Drainage.
    ClassK,
    /// Class R: Roads and Pavings.
    ClassR,
    /// Class X: Miscellaneous Work.
    ClassX,
}

impl CivilClass {
    /// Returns the short civil class identifier (for example, `"Class E"`).
    #[inline]
    pub const fn code(self) -> &'static str {
        match self {
            Self::ClassA => "Class A",
            Self::ClassB => "Class B",
            Self::ClassD => "Class D",
            Self::ClassE => "Class E",
            Self::ClassG => "Class G",
            Self::ClassI => "Class I",
            Self::ClassJ => "Class J",
            Self::ClassK => "Class K",
            Self::ClassR => "Class R",
            Self::ClassX => "Class X",
        }
    }

    /// Returns the canonical civil class heading.
    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ClassA => "Class A: General Items",
            Self::ClassB => "Class B: Ground Investigation",
            Self::ClassD => "Class D: Demolition and Site Clearance",
            Self::ClassE => "Class E: Earthworks",
            Self::ClassG => "Class G: Concrete Work",
            Self::ClassI => "Class I: Pipework - Pipes",
            Self::ClassJ => "Class J: Pipework - Fittings and Valves",
            Self::ClassK => "Class K: Pipework - Manholes and Drainage",
            Self::ClassR => "Class R: Roads and Pavings",
            Self::ClassX => "Class X: Miscellaneous Work",
        }
    }
}

impl fmt::Display for CivilClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Pipe trench invert depth bands in metric increments (`1.5 m` steps).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum TrenchDepthBand {
    /// Depth exceeding `0.0 m` and not exceeding `1.5 m`.
    #[serde(rename = "0_to_1_5m")]
    D0To1_5m,
    /// Depth exceeding `1.5 m` and not exceeding `3.0 m`.
    #[serde(rename = "1_5_to_3_0m")]
    D1_5To3_0m,
    /// Depth exceeding `3.0 m` and not exceeding `4.5 m`.
    #[serde(rename = "3_0_to_4_5m")]
    D3_0To4_5m,
    /// Depth exceeding `4.5 m`.
    #[serde(rename = "over_4_5m")]
    Over4_5m,
}

impl TrenchDepthBand {
    /// Maps a trench invert depth in meters (`> 0.0`) to its metric depth band.
    pub fn from_depth_m(depth_m: f64) -> Result<Self, CostError> {
        if !depth_m.is_finite() || depth_m <= 0.0 {
            return Err(CostError::InvalidGeometry {
                element_id: "trench-depth".to_owned(),
                reason: format!("trench depth must be finite and > 0 (got {depth_m})"),
            });
        }
        if depth_m <= 1.5 {
            Ok(Self::D0To1_5m)
        } else if depth_m <= 3.0 {
            Ok(Self::D1_5To3_0m)
        } else if depth_m <= 4.5 {
            Ok(Self::D3_0To4_5m)
        } else {
            Ok(Self::Over4_5m)
        }
    }

    /// Returns the human-readable trench depth band label.
    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::D0To1_5m => "depth not exceeding 1.5m",
            Self::D1_5To3_0m => "depth 1.5m - 3.0m",
            Self::D3_0To4_5m => "depth 3.0m - 4.5m",
            Self::Over4_5m => "depth exceeding 4.5m",
        }
    }
}

impl fmt::Display for TrenchDepthBand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Deterministic civil measured quantity result for a civil engineering element.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CivilMeasuredQuantity {
    /// Civil work class (`Class A`..`Class X`).
    pub civil_class: CivilClass,
    /// Section heading preserving cut/fill earthworks separation when applicable.
    pub section_label: String,
    /// Rate code referencing the active rate book.
    pub rate_code: String,
    /// Item description carried by the element (may be empty prior to rate book lookup).
    pub description: String,
    /// Measurement unit (`m`, `m2`, `m3`, `nr`, etc.).
    pub unit: MeasureUnit,
    /// Net measured civil quantity.
    pub qty: f64,
    /// Nominal pipe diameter in millimeters (`dn_mm`), when applicable.
    pub dn_mm: Option<u32>,
    /// Classified pipe trench depth band, when applicable.
    pub depth_band: Option<TrenchDepthBand>,
    /// Earthwork polarity (`Some(true)` = Cut, `Some(false)` = Fill, `None` = non-earthwork).
    pub is_cut: Option<bool>,
    /// Contributing application element identifiers.
    pub element_ids: Vec<String>,
    /// Contributing IFC GlobalIds (`ElementGuid` strings) for 1:1 BIM traceability.
    pub global_ids: Vec<String>,
}

/// Applies civil engineering measurement rules to a civil [`ElementInput`].
pub fn measure_civil(element: &ElementInput) -> Result<CivilMeasuredQuantity, CostError> {
    let element_id = &element.element_id;

    match &element.kind {
        ElementKind::Earthwork(ew) => {
            let volume_m3 =
                ensure_positive_finite(element_id, "earthwork.volume_m3", ew.volume_m3)?;
            let section_label = if ew.is_cut {
                "Class E: Earthworks (Cut)".to_owned()
            } else {
                "Class E: Earthworks (Fill)".to_owned()
            };
            let (element_ids, global_ids) = element.trace_ids();
            Ok(CivilMeasuredQuantity {
                civil_class: CivilClass::ClassE,
                section_label,
                rate_code: element.rate_code.clone(),
                description: element.description.clone(),
                unit: MeasureUnit::M3,
                qty: round_qty(volume_m3, 6),
                dn_mm: None,
                depth_band: None,
                is_cut: Some(ew.is_cut),
                element_ids,
                global_ids,
            })
        }
        ElementKind::PipeTrench(pipe) => {
            if pipe.dn_mm == 0 {
                return Err(CostError::InvalidGeometry {
                    element_id: element_id.clone(),
                    reason: "pipe.dn_mm must be > 0".to_owned(),
                });
            }
            let length_m = ensure_positive_finite(element_id, "pipe.length_m", pipe.length_m)?;
            let depth_m =
                ensure_positive_finite(element_id, "pipe.invert_depth_m", pipe.invert_depth_m)?;
            let depth_band = TrenchDepthBand::from_depth_m(depth_m)?;
            let (element_ids, global_ids) = element.trace_ids();

            Ok(CivilMeasuredQuantity {
                civil_class: pipe.civil_class,
                section_label: pipe.civil_class.label().to_owned(),
                rate_code: element.rate_code.clone(),
                description: element.description.clone(),
                unit: MeasureUnit::M,
                qty: round_qty(length_m, 6),
                dn_mm: Some(pipe.dn_mm),
                depth_band: Some(depth_band),
                is_cut: None,
                element_ids,
                global_ids,
            })
        }
        ElementKind::RoadCorridor(road) => {
            let length_m = ensure_positive_finite(element_id, "road.length_m", road.length_m)?;
            let qty = match road.unit {
                MeasureUnit::M => round_qty(length_m, 6),
                MeasureUnit::M2 => {
                    let w = ensure_positive_finite(element_id, "road.width_m", road.width_m)?;
                    round_qty(length_m * w, 6)
                }
                MeasureUnit::M3 => {
                    let w = ensure_positive_finite(element_id, "road.width_m", road.width_m)?;
                    let t =
                        ensure_positive_finite(element_id, "road.thickness_m", road.thickness_m)?;
                    round_qty(length_m * w * t, 6)
                }
                other => {
                    return Err(CostError::InvalidGeometry {
                        element_id: element_id.clone(),
                        reason: format!("road corridor unit must be m, m2, or m3 (got {other})"),
                    });
                }
            };
            let (element_ids, global_ids) = element.trace_ids();

            Ok(CivilMeasuredQuantity {
                civil_class: CivilClass::ClassR,
                section_label: CivilClass::ClassR.label().to_owned(),
                rate_code: element.rate_code.clone(),
                description: element.description.clone(),
                unit: road.unit,
                qty,
                dn_mm: None,
                depth_band: None,
                is_cut: None,
                element_ids,
                global_ids,
            })
        }
        ElementKind::Drainage {
            civil_class,
            length_m,
        } => {
            let len = ensure_positive_finite(element_id, "drainage.length_m", *length_m)?;
            let (element_ids, global_ids) = element.trace_ids();
            Ok(CivilMeasuredQuantity {
                civil_class: *civil_class,
                section_label: civil_class.label().to_owned(),
                rate_code: element.rate_code.clone(),
                description: element.description.clone(),
                unit: MeasureUnit::M,
                qty: round_qty(len, 6),
                dn_mm: None,
                depth_band: None,
                is_cut: None,
                element_ids,
                global_ids,
            })
        }
        ElementKind::Wall(_)
        | ElementKind::Slab(_)
        | ElementKind::Rebar(_)
        | ElementKind::Fitting(_)
        | ElementKind::Linear(_) => Err(CostError::InvalidGeometry {
            element_id: element_id.clone(),
            reason: "building element requires building measurement, not civil measurement"
                .to_owned(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::{CivilClass, TrenchDepthBand, measure_civil};
    use crate::element::{
        EarthworkTakeoff, ElementInput, ElementKind, PipeTrenchTakeoff, RoadCorridorTakeoff,
    };
    use crate::error::CostError;
    use crate::units::MeasureUnit;

    #[test]
    fn trench_depth_bands_classify_boundaries() -> Result<(), CostError> {
        assert_eq!(
            TrenchDepthBand::from_depth_m(1.5)?,
            TrenchDepthBand::D0To1_5m
        );
        assert_eq!(
            TrenchDepthBand::from_depth_m(1.51)?,
            TrenchDepthBand::D1_5To3_0m
        );
        assert_eq!(
            TrenchDepthBand::from_depth_m(3.0)?,
            TrenchDepthBand::D1_5To3_0m
        );
        assert_eq!(
            TrenchDepthBand::from_depth_m(4.5)?,
            TrenchDepthBand::D3_0To4_5m
        );
        assert_eq!(
            TrenchDepthBand::from_depth_m(4.51)?,
            TrenchDepthBand::Over4_5m
        );
        assert!(matches!(
            TrenchDepthBand::from_depth_m(0.0),
            Err(CostError::InvalidGeometry { .. })
        ));
        Ok(())
    }

    #[test]
    fn earthwork_cut_fill_pipe_road_and_drainage_measure_cleanly() -> Result<(), CostError> {
        let cut = ElementInput {
            element_id: "ew-cut".to_owned(),
            node_id: None,
            global_id: None,
            rate_code: "ISO-CIV-E-CUT".to_owned(),
            description: String::new(),
            kind: ElementKind::Earthwork(EarthworkTakeoff {
                is_cut: true,
                volume_m3: 250.0,
            }),
        };
        let fill = ElementInput {
            element_id: "ew-fill".to_owned(),
            node_id: None,
            global_id: None,
            rate_code: "ISO-CIV-E-FILL".to_owned(),
            description: String::new(),
            kind: ElementKind::Earthwork(EarthworkTakeoff {
                is_cut: false,
                volume_m3: 180.0,
            }),
        };

        let m_cut = measure_civil(&cut)?;
        let m_fill = measure_civil(&fill)?;
        assert_eq!(m_cut.is_cut, Some(true));
        assert_eq!(m_fill.is_cut, Some(false));
        assert_ne!(m_cut.section_label, m_fill.section_label);

        let pipe = ElementInput {
            element_id: "pipe-1".to_owned(),
            node_id: None,
            global_id: None,
            rate_code: "ISO-CIV-I-DN300-D2".to_owned(),
            description: String::new(),
            kind: ElementKind::PipeTrench(PipeTrenchTakeoff {
                civil_class: CivilClass::ClassI,
                dn_mm: 300,
                invert_depth_m: 2.2,
                length_m: 85.5,
            }),
        };
        let m_pipe = measure_civil(&pipe)?;
        assert_eq!(m_pipe.unit, MeasureUnit::M);
        assert_eq!(m_pipe.dn_mm, Some(300));
        assert_eq!(m_pipe.depth_band, Some(TrenchDepthBand::D1_5To3_0m));
        assert!((m_pipe.qty - 85.5).abs() < 1e-9);

        let road_area = ElementInput {
            element_id: "road-acwc".to_owned(),
            node_id: None,
            global_id: None,
            rate_code: "ISO-CIV-R-ACWC".to_owned(),
            description: String::new(),
            kind: ElementKind::RoadCorridor(RoadCorridorTakeoff {
                unit: MeasureUnit::M2,
                length_m: 120.0,
                width_m: 7.3,
                thickness_m: 0.05,
            }),
        };
        let m_road_area = measure_civil(&road_area)?;
        assert_eq!(m_road_area.unit, MeasureUnit::M2);
        assert!((m_road_area.qty - 876.0).abs() < 1e-9);

        let road_vol = ElementInput {
            element_id: "road-premix".to_owned(),
            node_id: None,
            global_id: None,
            rate_code: "ISO-CIV-R-PREMIX-M3".to_owned(),
            description: String::new(),
            kind: ElementKind::RoadCorridor(RoadCorridorTakeoff {
                unit: MeasureUnit::M3,
                length_m: 100.0,
                width_m: 7.0,
                thickness_m: 0.06,
            }),
        };
        let m_road_vol = measure_civil(&road_vol)?;
        assert_eq!(m_road_vol.unit, MeasureUnit::M3);
        assert!((m_road_vol.qty - 42.0).abs() < 1e-9);

        let drain = ElementInput {
            element_id: "drain-1".to_owned(),
            node_id: None,
            global_id: None,
            rate_code: "ISO-CIV-K-DRAIN-600".to_owned(),
            description: String::new(),
            kind: ElementKind::Drainage {
                civil_class: CivilClass::ClassK,
                length_m: 64.0,
            },
        };
        let m_drain = measure_civil(&drain)?;
        assert_eq!(m_drain.civil_class, CivilClass::ClassK);
        assert_eq!(m_drain.unit, MeasureUnit::M);
        assert!((m_drain.qty - 64.0).abs() < 1e-9);
        Ok(())
    }
}
