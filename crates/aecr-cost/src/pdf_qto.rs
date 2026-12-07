//! 2D vector/PDF quantity takeoff, scale calibration, and 3D BIM reconciliation.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::error::CostError;

const MIN_CALIBRATION_SEGMENT_MM: f64 = 1e-9;
const MIN_AREA_M2: f64 = 1e-12;
const ZERO_TOLERANCE: f64 = 1e-12;

/// Sheet-space (millimeters) to world-space (meters) linear scale calibration.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PdfScaleCalibration {
    /// Conversion multiplier from sheet millimeters to world meters (`m / mm`).
    meters_per_sheet_mm: f64,
    /// Reference segment length on the PDF sheet in millimeters.
    reference_sheet_mm: f64,
    /// Known real-world length of the reference segment in meters.
    reference_world_m: f64,
}

impl PdfScaleCalibration {
    /// Calibrates sheet-to-world scale from two known sheet points `p0`, `p1` (in millimeters)
    /// and their measured real-world distance `real_length_m` (in meters).
    pub fn from_known_segment(
        p0: [f64; 2],
        p1: [f64; 2],
        real_length_m: f64,
    ) -> Result<Self, CostError> {
        validate_point_mm("calibration.p0", p0)?;
        validate_point_mm("calibration.p1", p1)?;
        if !real_length_m.is_finite() || real_length_m <= 0.0 {
            return Err(CostError::InvalidGeometry {
                element_id: "calibration".to_owned(),
                reason: format!("real_length_m must be finite and > 0, got {real_length_m}"),
            });
        }
        let dx = p1[0] - p0[0];
        let dy = p1[1] - p0[1];
        let seg_mm = dx.hypot(dy);
        if !seg_mm.is_finite() || seg_mm <= MIN_CALIBRATION_SEGMENT_MM {
            return Err(CostError::InvalidGeometry {
                element_id: "calibration".to_owned(),
                reason: "calibration segment endpoints must be distinct".to_owned(),
            });
        }
        Ok(Self {
            meters_per_sheet_mm: real_length_m / seg_mm,
            reference_sheet_mm: seg_mm,
            reference_world_m: real_length_m,
        })
    }

    /// Creates a scale calibration directly from an architectural drawing scale denominator `1:N`
    /// (for example `100.0` for `1:100`, where `1 mm` on sheet equals `0.1 m` in world space).
    pub fn from_scale_denominator(denominator: f64) -> Result<Self, CostError> {
        if !denominator.is_finite() || denominator <= 0.0 {
            return Err(CostError::InvalidGeometry {
                element_id: "calibration".to_owned(),
                reason: format!("scale denominator must be finite and > 0, got {denominator}"),
            });
        }
        let meters_per_sheet_mm = denominator * 1e-3;
        Ok(Self {
            meters_per_sheet_mm,
            reference_sheet_mm: 1.0,
            reference_world_m: meters_per_sheet_mm,
        })
    }

    /// Returns the linear conversion multiplier from sheet millimeters to world meters.
    #[inline]
    pub const fn meters_per_sheet_mm(&self) -> f64 {
        self.meters_per_sheet_mm
    }

    /// Returns the equivalent architectural scale denominator `N` in `1:N`.
    #[inline]
    pub fn scale_denominator(&self) -> f64 {
        self.meters_per_sheet_mm * 1000.0
    }

    /// Returns the reference segment length in sheet millimeters.
    #[inline]
    pub const fn reference_sheet_mm(&self) -> f64 {
        self.reference_sheet_mm
    }

    /// Returns the reference real-world length in meters.
    #[inline]
    pub const fn reference_world_m(&self) -> f64 {
        self.reference_world_m
    }

    /// Converts a 2D sheet point in millimeters into world meters.
    #[inline]
    pub fn sheet_to_world_m(&self, pt_mm: [f64; 2]) -> [f64; 2] {
        [
            pt_mm[0] * self.meters_per_sheet_mm,
            pt_mm[1] * self.meters_per_sheet_mm,
        ]
    }

    /// Converts a length in sheet millimeters into world meters.
    #[inline]
    pub fn length_mm_to_m(&self, length_mm: f64) -> f64 {
        length_mm * self.meters_per_sheet_mm
    }

    /// Converts an area in sheet square millimeters into world square meters.
    #[inline]
    pub fn area_mm2_to_m2(&self, area_mm2: f64) -> f64 {
        area_mm2 * self.meters_per_sheet_mm * self.meters_per_sheet_mm
    }
}

/// Measured quantity variant produced by a 2D PDF takeoff mark.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum TakeoffItemKind {
    /// Discrete count of symbol or marker placements.
    Count(usize),
    /// Linear length in world meters measured along a polyline.
    LinearM(f64),
    /// Planar area in world square meters measured via the Shoelace formula.
    AreaM2(f64),
}

impl TakeoffItemKind {
    /// Returns the numeric quantity value in its native measurement unit.
    #[inline]
    pub fn quantity_value(&self) -> f64 {
        match *self {
            Self::Count(n) => n as f64,
            Self::LinearM(m) | Self::AreaM2(m) => m,
        }
    }

    /// Returns the canonical unit label (`nr`, `m`, or `m2`).
    #[inline]
    pub const fn unit_label(&self) -> &'static str {
        match self {
            Self::Count(_) => "nr",
            Self::LinearM(_) => "m",
            Self::AreaM2(_) => "m2",
        }
    }
}

/// Single calibrated 2D takeoff measurement recorded on a [`PdfTakeoffSheet`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TakeoffMeasurement {
    /// Stable measurement identifier unique within a takeoff sheet.
    pub id: String,
    /// Human-readable description of the measured takeoff item.
    pub label: String,
    /// Trade or BOQ category key used for grouping and 3D model reconciliation.
    pub category: String,
    /// Unit cost rate applied per count, linear meter, or square meter.
    pub unit_rate: f64,
    /// Computed quantity kind and magnitude.
    pub kind: TakeoffItemKind,
    /// Sheet-space vertices or marker coordinates in millimeters.
    pub points_mm: Vec<[f64; 2]>,
}

impl TakeoffMeasurement {
    /// Returns the extended cost (`quantity * unit_rate`) for this measurement.
    #[inline]
    pub fn cost_total(&self) -> f64 {
        self.kind.quantity_value() * self.unit_rate
    }
}

/// Reconciliation outcome comparing 2D PDF takeoff quantities against 3D BIM model quantities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TakeoffReconciliationStatus {
    /// 2D takeoff quantity agrees with the 3D BIM model within the tolerance band.
    WithinTolerance,
    /// 2D takeoff claims more quantity than the 3D BIM model beyond the tolerance band.
    OverClaimed,
    /// 2D takeoff reports less quantity than the 3D BIM model beyond the tolerance band.
    UnderClaimed,
    /// Category exists in the 2D takeoff but has no corresponding 3D BIM model entry.
    MissingIn3D,
    /// Category exists in the 3D BIM model but was omitted from the 2D takeoff.
    MissingIn2D,
}

/// Per-category reconciliation row comparing 2D PDF takeoff against 3D BIM quantities.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TakeoffReconciliationRow {
    /// Trade or BOQ category key.
    pub category: String,
    /// Aggregated 2D PDF takeoff quantity.
    pub quantity_2d: f64,
    /// Reference 3D BIM model quantity.
    pub quantity_3d: f64,
    /// Signed variance (`quantity_2d - quantity_3d`).
    pub variance: f64,
    /// Signed percentage variance relative to `quantity_3d`, or `None` when `quantity_3d == 0`.
    pub variance_pct: Option<f64>,
    /// Reconciliation status classification.
    pub status: TakeoffReconciliationStatus,
    /// `true` when the row exceeds `tolerance_pct` or is missing on one side.
    pub flagged: bool,
}

/// Calibrated 2D PDF vector takeoff sheet accumulating counts, polylines, and polygons.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PdfTakeoffSheet {
    /// Drawing sheet identifier (for example `"A-101"`).
    pub sheet_id: String,
    /// Active sheet-mm to world-m scale calibration.
    pub calibration: PdfScaleCalibration,
    /// Recorded takeoff measurements in insertion order.
    pub measurements: Vec<TakeoffMeasurement>,
}

impl PdfTakeoffSheet {
    /// Creates an empty calibrated takeoff sheet.
    pub fn new(
        sheet_id: impl Into<String>,
        calibration: PdfScaleCalibration,
    ) -> Result<Self, CostError> {
        let sheet_id = sheet_id.into();
        if sheet_id.trim().is_empty() {
            return Err(CostError::InvalidGeometry {
                element_id: "sheet_id".to_owned(),
                reason: "sheet_id must not be empty".to_owned(),
            });
        }
        Ok(Self {
            sheet_id,
            calibration,
            measurements: Vec::new(),
        })
    }

    /// Records a discrete count measurement from sheet marker coordinates (in millimeters).
    pub fn add_count(
        &mut self,
        id: impl Into<String>,
        label: impl Into<String>,
        category: impl Into<String>,
        unit_rate: f64,
        points_mm: Vec<[f64; 2]>,
    ) -> Result<&TakeoffMeasurement, CostError> {
        let id = id.into();
        let label = label.into();
        let category = category.into();
        validate_measurement_meta(&id, &category, unit_rate)?;
        if points_mm.is_empty() {
            return Err(CostError::InvalidGeometry {
                element_id: id,
                reason: "count takeoff requires at least 1 marker point".to_owned(),
            });
        }
        for &pt in &points_mm {
            validate_point_mm(&id, pt)?;
        }
        let kind = TakeoffItemKind::Count(points_mm.len());
        self.measurements.push(TakeoffMeasurement {
            id,
            label,
            category,
            unit_rate,
            kind,
            points_mm,
        });
        let last_idx = self.measurements.len() - 1;
        Ok(&self.measurements[last_idx])
    }

    /// Records a calibrated linear measurement along an open polyline (vertices in millimeters).
    pub fn add_polyline(
        &mut self,
        id: impl Into<String>,
        label: impl Into<String>,
        category: impl Into<String>,
        unit_rate: f64,
        vertices_mm: Vec<[f64; 2]>,
    ) -> Result<&TakeoffMeasurement, CostError> {
        let id = id.into();
        let label = label.into();
        let category = category.into();
        validate_measurement_meta(&id, &category, unit_rate)?;
        if vertices_mm.len() < 2 {
            return Err(CostError::InvalidGeometry {
                element_id: id,
                reason: "polyline takeoff requires at least 2 vertices".to_owned(),
            });
        }
        for &pt in &vertices_mm {
            validate_point_mm(&id, pt)?;
        }
        let length_mm = polyline_length_mm(&vertices_mm);
        let length_m = self.calibration.length_mm_to_m(length_mm);
        if !length_m.is_finite() || length_m <= 0.0 {
            return Err(CostError::InvalidGeometry {
                element_id: id,
                reason: "polyline takeoff has zero total length".to_owned(),
            });
        }
        self.measurements.push(TakeoffMeasurement {
            id,
            label,
            category,
            unit_rate,
            kind: TakeoffItemKind::LinearM(length_m),
            points_mm: vertices_mm,
        });
        let last_idx = self.measurements.len() - 1;
        Ok(&self.measurements[last_idx])
    }

    /// Records a calibrated planar area measurement from a closed polygon (vertices in millimeters)
    /// using the exact Shoelace formula.
    pub fn add_polygon(
        &mut self,
        id: impl Into<String>,
        label: impl Into<String>,
        category: impl Into<String>,
        unit_rate: f64,
        vertices_mm: Vec<[f64; 2]>,
    ) -> Result<&TakeoffMeasurement, CostError> {
        let id = id.into();
        let label = label.into();
        let category = category.into();
        validate_measurement_meta(&id, &category, unit_rate)?;
        if vertices_mm.len() < 3 {
            return Err(CostError::InvalidGeometry {
                element_id: id,
                reason: "polygon takeoff requires at least 3 vertices".to_owned(),
            });
        }
        for &pt in &vertices_mm {
            validate_point_mm(&id, pt)?;
        }
        let area_mm2 = shoelace_area_mm2(&vertices_mm);
        let area_m2 = self.calibration.area_mm2_to_m2(area_mm2);
        if !area_m2.is_finite() || area_m2 <= MIN_AREA_M2 {
            return Err(CostError::InvalidGeometry {
                element_id: id,
                reason: "polygon takeoff is degenerate (zero area)".to_owned(),
            });
        }
        self.measurements.push(TakeoffMeasurement {
            id,
            label,
            category,
            unit_rate,
            kind: TakeoffItemKind::AreaM2(area_m2),
            points_mm: vertices_mm,
        });
        let last_idx = self.measurements.len() - 1;
        Ok(&self.measurements[last_idx])
    }

    /// Aggregates measured quantities by category key.
    pub fn category_quantities(&self) -> BTreeMap<String, f64> {
        let mut totals = BTreeMap::new();
        for item in &self.measurements {
            *totals.entry(item.category.clone()).or_insert(0.0) += item.kind.quantity_value();
        }
        totals
    }

    /// Aggregates extended costs (`quantity * unit_rate`) by category key.
    pub fn category_costs(&self) -> BTreeMap<String, f64> {
        let mut costs = BTreeMap::new();
        for item in &self.measurements {
            *costs.entry(item.category.clone()).or_insert(0.0) += item.cost_total();
        }
        costs
    }

    /// Returns the total extended cost across all measurements on this sheet.
    pub fn total_cost(&self) -> f64 {
        self.measurements
            .iter()
            .map(TakeoffMeasurement::cost_total)
            .sum()
    }

    /// Reconciles 2D PDF takeoff category totals against 3D BIM `model_quantities`,
    /// flagging subcontractor over-claims, under-claims, or missing categories beyond `tolerance_pct`.
    pub fn reconcile_against_3d(
        &self,
        model_quantities: &BTreeMap<String, f64>,
        tolerance_pct: f64,
    ) -> Vec<TakeoffReconciliationRow> {
        let tol = if tolerance_pct.is_finite() {
            tolerance_pct.abs()
        } else {
            0.0
        };
        let totals_2d = self.category_quantities();
        let mut categories = BTreeSet::new();
        for key in totals_2d.keys() {
            categories.insert(key.clone());
        }
        for key in model_quantities.keys() {
            categories.insert(key.clone());
        }

        let mut rows = Vec::with_capacity(categories.len());
        for category in categories {
            let opt_2d = totals_2d.get(&category).copied();
            let opt_3d = model_quantities.get(&category).copied();
            let q2d = opt_2d.unwrap_or(0.0);
            let q3d = opt_3d.unwrap_or(0.0);
            let variance = q2d - q3d;

            let (variance_pct, status, flagged) = match (opt_2d, opt_3d) {
                (Some(_), None) => (
                    None,
                    TakeoffReconciliationStatus::MissingIn3D,
                    q2d.abs() > ZERO_TOLERANCE,
                ),
                (None, Some(_)) => (
                    Some(-100.0),
                    TakeoffReconciliationStatus::MissingIn2D,
                    q3d.abs() > ZERO_TOLERANCE,
                ),
                (Some(_), Some(_)) => {
                    if q3d.abs() <= ZERO_TOLERANCE {
                        if q2d.abs() <= ZERO_TOLERANCE {
                            (
                                Some(0.0),
                                TakeoffReconciliationStatus::WithinTolerance,
                                false,
                            )
                        } else if q2d > 0.0 {
                            (None, TakeoffReconciliationStatus::OverClaimed, true)
                        } else {
                            (None, TakeoffReconciliationStatus::UnderClaimed, true)
                        }
                    } else {
                        let pct = (variance / q3d) * 100.0;
                        if pct > tol {
                            (Some(pct), TakeoffReconciliationStatus::OverClaimed, true)
                        } else if pct < -tol {
                            (Some(pct), TakeoffReconciliationStatus::UnderClaimed, true)
                        } else {
                            (
                                Some(pct),
                                TakeoffReconciliationStatus::WithinTolerance,
                                false,
                            )
                        }
                    }
                }
                (None, None) => (
                    Some(0.0),
                    TakeoffReconciliationStatus::WithinTolerance,
                    false,
                ),
            };

            rows.push(TakeoffReconciliationRow {
                category,
                quantity_2d: q2d,
                quantity_3d: q3d,
                variance,
                variance_pct,
                status,
                flagged,
            });
        }
        rows
    }
}

/// Computes the exact unsigned planar area of a 2D polygon in square millimeters
/// using the Shoelace (Gauss area) formula.
pub fn shoelace_area_mm2(vertices: &[[f64; 2]]) -> f64 {
    if vertices.len() < 3 {
        return 0.0;
    }
    let mut sum = 0.0_f64;
    let n = vertices.len();
    for i in 0..n {
        let a = vertices[i];
        let b = vertices[(i + 1) % n];
        sum += a[0] * b[1] - b[0] * a[1];
    }
    0.5 * sum.abs()
}

/// Computes the exact Euclidean length of an open 2D polyline in millimeters.
pub fn polyline_length_mm(vertices: &[[f64; 2]]) -> f64 {
    vertices
        .windows(2)
        .map(|seg| (seg[1][0] - seg[0][0]).hypot(seg[1][1] - seg[0][1]))
        .sum()
}

fn validate_point_mm(element_id: &str, pt: [f64; 2]) -> Result<(), CostError> {
    if !pt[0].is_finite() || !pt[1].is_finite() {
        return Err(CostError::InvalidGeometry {
            element_id: element_id.to_owned(),
            reason: format!("non-finite sheet coordinate [{}, {}]", pt[0], pt[1]),
        });
    }
    Ok(())
}

fn validate_measurement_meta(id: &str, category: &str, unit_rate: f64) -> Result<(), CostError> {
    if id.trim().is_empty() {
        return Err(CostError::InvalidGeometry {
            element_id: "measurement".to_owned(),
            reason: "measurement id must not be empty".to_owned(),
        });
    }
    if category.trim().is_empty() {
        return Err(CostError::InvalidGeometry {
            element_id: id.to_owned(),
            reason: "measurement category must not be empty".to_owned(),
        });
    }
    if !unit_rate.is_finite() || unit_rate < 0.0 {
        return Err(CostError::InvalidGeometry {
            element_id: id.to_owned(),
            reason: format!("unit_rate must be finite and >= 0, got {unit_rate}"),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{
        PdfScaleCalibration, PdfTakeoffSheet, TakeoffItemKind, TakeoffReconciliationStatus,
        polyline_length_mm, shoelace_area_mm2,
    };
    use crate::error::CostError;

    #[test]
    fn scale_calibration_from_known_segment_and_denominator() -> Result<(), CostError> {
        // 1:100 architectural plan: 50 mm on sheet = 5.0 m real-world span.
        let cal = PdfScaleCalibration::from_known_segment([10.0, 20.0], [60.0, 20.0], 5.0)?;
        assert!((cal.meters_per_sheet_mm() - 0.1).abs() < 1e-12);
        assert!((cal.scale_denominator() - 100.0).abs() < 1e-9);
        assert!((cal.length_mm_to_m(120.0) - 12.0).abs() < 1e-12);
        assert!((cal.area_mm2_to_m2(1000.0) - 10.0).abs() < 1e-12);

        let cal_denom = PdfScaleCalibration::from_scale_denominator(50.0)?;
        assert!((cal_denom.meters_per_sheet_mm() - 0.05).abs() < 1e-12);

        // Reject degenerate zero-length segment and non-positive real length.
        assert!(PdfScaleCalibration::from_known_segment([5.0, 5.0], [5.0, 5.0], 2.0).is_err());
        assert!(PdfScaleCalibration::from_known_segment([0.0, 0.0], [10.0, 0.0], 0.0).is_err());
        Ok(())
    }

    #[test]
    fn shoelace_area_and_polyline_length_and_costs() -> Result<(), CostError> {
        // 1:100 scale: 1 mm on sheet = 0.1 m world.
        let cal = PdfScaleCalibration::from_known_segment([0.0, 0.0], [100.0, 0.0], 10.0)?;
        let mut sheet = PdfTakeoffSheet::new("A-101", cal)?;

        // L-shaped slab polygon in mm: 100x80 outer minus 40x30 notch = 8000 - 1200 = 6800 mm^2 -> 68 m^2.
        let l_poly = vec![
            [0.0, 0.0],
            [100.0, 0.0],
            [100.0, 50.0],
            [60.0, 50.0],
            [60.0, 80.0],
            [0.0, 80.0],
        ];
        assert!((shoelace_area_mm2(&l_poly) - 6800.0).abs() < 1e-9);
        let slab = sheet.add_polygon("Q-1", "Level 1 Slab", "slab_m2", 185.0, l_poly)?;
        assert_eq!(slab.kind, TakeoffItemKind::AreaM2(68.0));
        assert!((slab.cost_total() - 68.0 * 185.0).abs() < 1e-9);

        // Partition wall polyline: 60 mm + 80 mm = 140 mm -> 14.0 m.
        let wall_pts = vec![[0.0, 0.0], [60.0, 0.0], [60.0, 80.0]];
        assert!((polyline_length_mm(&wall_pts) - 140.0).abs() < 1e-9);
        let wall = sheet.add_polyline("Q-2", "Internal Partition", "wall_m", 120.0, wall_pts)?;
        assert_eq!(wall.kind, TakeoffItemKind::LinearM(14.0));

        // 4 doors counted.
        let doors = sheet.add_count(
            "Q-3",
            "Single Leaf Timber Doors",
            "door_nr",
            650.0,
            vec![[10.0, 10.0], [20.0, 10.0], [30.0, 10.0], [40.0, 10.0]],
        )?;
        assert_eq!(doors.kind, TakeoffItemKind::Count(4));

        let expected_total = 68.0 * 185.0 + 14.0 * 120.0 + 4.0 * 650.0;
        assert!((sheet.total_cost() - expected_total).abs() < 1e-9);
        Ok(())
    }

    #[test]
    fn reconciles_2d_takeoff_against_3d_bim_and_flags_claims() -> Result<(), CostError> {
        let cal = PdfScaleCalibration::from_scale_denominator(100.0)?;
        let mut sheet = PdfTakeoffSheet::new("S-201", cal)?;

        // 100 mm x 100 mm -> 100 m^2 claimed in 2D.
        sheet.add_polygon(
            "SLAB-1",
            "Floor Slab",
            "slab_m2",
            200.0,
            vec![[0.0, 0.0], [100.0, 0.0], [100.0, 100.0], [0.0, 100.0]],
        )?;
        // 50 mm -> 5.0 m claimed in 2D.
        sheet.add_polyline(
            "WALL-1",
            "Wall",
            "wall_m",
            100.0,
            vec![[0.0, 0.0], [50.0, 0.0]],
        )?;
        // 3 doors claimed in 2D.
        sheet.add_count(
            "DOOR-1",
            "Doors",
            "door_nr",
            500.0,
            vec![[1.0, 1.0], [2.0, 2.0], [3.0, 3.0]],
        )?;
        // Extra category only in 2D.
        sheet.add_count(
            "SIGN-1",
            "Wayfinding Signs",
            "sign_nr",
            80.0,
            vec![[5.0, 5.0]],
        )?;

        let mut model_3d = BTreeMap::new();
        model_3d.insert("slab_m2".to_owned(), 85.0); // +17.65% over-claim -> flagged
        model_3d.insert("wall_m".to_owned(), 5.1); // -1.96% within 3% tolerance -> ok
        model_3d.insert("door_nr".to_owned(), 5.0); // -40.0% under-claim -> flagged
        model_3d.insert("column_nr".to_owned(), 12.0); // missing in 2D -> flagged

        let rows = sheet.reconcile_against_3d(&model_3d, 3.0);
        assert_eq!(rows.len(), 5);

        let by_cat: BTreeMap<&str, _> = rows.iter().map(|r| (r.category.as_str(), r)).collect();

        let slab_row = by_cat.get("slab_m2");
        assert!(slab_row.is_some());
        if let Some(r) = slab_row {
            assert_eq!(r.status, TakeoffReconciliationStatus::OverClaimed);
            assert!(r.flagged);
            assert!((r.variance - 15.0).abs() < 1e-9);
        }

        let wall_row = by_cat.get("wall_m");
        assert!(wall_row.is_some());
        if let Some(r) = wall_row {
            assert_eq!(r.status, TakeoffReconciliationStatus::WithinTolerance);
            assert!(!r.flagged);
        }

        let door_row = by_cat.get("door_nr");
        assert!(door_row.is_some());
        if let Some(r) = door_row {
            assert_eq!(r.status, TakeoffReconciliationStatus::UnderClaimed);
            assert!(r.flagged);
        }

        let sign_row = by_cat.get("sign_nr");
        assert!(sign_row.is_some());
        if let Some(r) = sign_row {
            assert_eq!(r.status, TakeoffReconciliationStatus::MissingIn3D);
            assert!(r.flagged);
        }

        let col_row = by_cat.get("column_nr");
        assert!(col_row.is_some());
        if let Some(r) = col_row {
            assert_eq!(r.status, TakeoffReconciliationStatus::MissingIn2D);
            assert!(r.flagged);
        }
        Ok(())
    }
}
