//! Parametric 3D reinforcing bar cage generation reconciled 1:1 with BS 8666:2020 schedules.
//!
//! Generates 3D bar centerline polylines for beams, columns, and pad footings with exact nominal
//! cover (`c_nom`), BS 8666 mandrel bend radii (`4d` for `d <= 16 mm`, `7d` for `d > 16 mm`),
//! 135-degree seismic hooks on closed links (`Shape51`), optional 90-degree end anchorage hooks
//! (`Shape21`), denser end-zone transverse link spacing, and exact mass/BBS reconciliation.

mod builders;
mod splice;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::CostError;
pub use crate::rebar::{
    BarBendingSchedule, Bs8666ShapeCode, MAX_BAR_DIAMETER_MM, MIN_BAR_DIAMETER_MM, RebarEntry,
    RebarGrade,
};
use crate::rebar::{compile_bbs, cutting_length_mm, min_mandrel_radius_mm, validate_diameter_mm};

/// BS 4449 / BS 8666:2020 unit mass factor (`0.006165 kg / (m * mm^2)`).
pub const REBAR_MASS_FACTOR_KG_PER_M_MM2: f64 = 0.006_165;

/// Standard BS 8666:2020 reinforcing bar mill stock length in meters (`12.0 m`).
pub const STANDARD_BS8666_STOCK_LENGTH_M: f64 = 12.0;

/// Default lap splice overlap multiplier in bar diameters (`40 * d`) per Eurocode 2 Clause 8.7.3.
pub const DEFAULT_LAP_DIAMETER_MULTIPLIER: f64 = 40.0;

/// Standard ribbed reinforcing bar diameter `H10` (`10 mm`).
pub const H10: u16 = 10;

/// Standard ribbed reinforcing bar diameter `H12` (`12 mm`).
pub const H12: u16 = 12;

/// Standard ribbed reinforcing bar diameter `H16` (`16 mm`).
pub const H16: u16 = 16;

/// Standard ribbed reinforcing bar diameter `H20` (`20 mm`).
pub const H20: u16 = 20;

/// Standard ribbed reinforcing bar diameter `H25` (`25 mm`).
pub const H25: u16 = 25;

const COVER_TOL_M: f64 = 1.0e-12;
const MM_TO_M: f64 = 1.0e-3;
const M_TO_MM: f64 = 1.0e3;

/// Structural reinforced concrete member classification for 3D cage generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RebarMemberKind {
    /// Horizontal rectangular beam (`X = length_m`, `Y = width_m`, `Z = depth_m`).
    Beam,
    /// Vertical rectangular column (`X = width_m`, `Y = depth_m`, `Z = length_m`).
    Column,
    /// Isolated rectangular pad footing (`X = width_m`, `Y = length_m`, `Z = depth_m`).
    PadFooting,
}

/// Parametric specification for generating a 3D reinforcing bar cage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RebarSpec {
    /// Structural member kind (`Beam`, `Column`, or `PadFooting`).
    pub kind: RebarMemberKind,
    /// Structural member reference label used in BS 8666 schedules (for example, `"B-101"`).
    pub member_ref: String,
    /// Section width (beam/column) or X plan dimension (pad footing) in meters (`m`).
    pub width_m: f64,
    /// Section depth (beam/column) or footing thickness (pad footing) in meters (`m`).
    pub depth_m: f64,
    /// Span (beam), height (column), or Y plan dimension (pad footing) in meters (`m`).
    pub length_m: f64,
    /// Nominal concrete cover `c_nom` to the outermost bar face in meters (`m`).
    pub cover_m: f64,
    /// Top longitudinal bars (beam), `+Y` face bars (column), or optional top mat bars per axis (pad footing).
    pub top_bar_count: u32,
    /// Nominal diameter of top bars in millimeters (`mm`).
    pub top_bar_dia_mm: u16,
    /// Bottom longitudinal bars (beam), `-Y` face bars (column), or bottom X-layer bars (pad footing).
    pub bottom_bar_count: u32,
    /// Nominal diameter of bottom bars in millimeters (`mm`).
    pub bottom_bar_dia_mm: u16,
    /// Intermediate side-face longitudinal bars (beam/column) or bottom Y-layer bars (pad footing; `0` mirrors `bottom_bar_count`).
    pub side_bar_count: u32,
    /// Nominal diameter of side or orthogonal footing bars in millimeters (`mm`).
    pub side_bar_dia_mm: u16,
    /// Nominal diameter of closed transverse links/stirrups in millimeters (`mm`).
    pub link_dia_mm: u16,
    /// Mid-span / mid-height transverse link spacing in meters (`m`).
    pub link_spacing_mid_m: f64,
    /// Optional denser seismic/shear link spacing in the member end zones in meters (`m`).
    pub link_spacing_end_m: Option<f64>,
    /// Optional length of each end shear/confinement zone from clear member ends in meters (`m`).
    pub end_zone_length_m: Option<f64>,
    /// Emit 90-degree BS 8666 end anchorage hooks (`Shape21`) on main bars instead of straight bars (`Shape00`).
    pub end_hooks: bool,
    /// Reinforcing steel grade per BS 4449 / BS 8666:2020 (defaults to [`RebarGrade::B500B`]).
    pub grade: RebarGrade,
    /// Optional maximum mill stock cut length in meters (`m`, typically [`STANDARD_BS8666_STOCK_LENGTH_M`]) for automatic lap splice splitting of straight `Shape 00` longitudinal bars.
    #[serde(default)]
    pub max_stock_length_m: Option<f64>,
}

impl RebarSpec {
    /// Creates a rectangular reinforced concrete beam reinforcement specification.
    #[allow(clippy::too_many_arguments)]
    pub fn beam(
        member_ref: impl Into<String>,
        width_m: f64,
        depth_m: f64,
        length_m: f64,
        cover_m: f64,
        top_bar_count: u32,
        top_bar_dia_mm: u16,
        bottom_bar_count: u32,
        bottom_bar_dia_mm: u16,
        link_dia_mm: u16,
        link_spacing_mid_m: f64,
    ) -> Self {
        Self {
            kind: RebarMemberKind::Beam,
            member_ref: member_ref.into(),
            width_m,
            depth_m,
            length_m,
            cover_m,
            top_bar_count,
            top_bar_dia_mm,
            bottom_bar_count,
            bottom_bar_dia_mm,
            side_bar_count: 0,
            side_bar_dia_mm: H12,
            link_dia_mm,
            link_spacing_mid_m,
            link_spacing_end_m: None,
            end_zone_length_m: None,
            end_hooks: false,
            grade: RebarGrade::B500B,
            max_stock_length_m: None,
        }
    }

    /// Creates a rectangular reinforced concrete column reinforcement specification.
    #[allow(clippy::too_many_arguments)]
    pub fn column(
        member_ref: impl Into<String>,
        width_m: f64,
        depth_m: f64,
        length_m: f64,
        cover_m: f64,
        top_bar_count: u32,
        bottom_bar_count: u32,
        bar_dia_mm: u16,
        link_dia_mm: u16,
        link_spacing_mid_m: f64,
    ) -> Self {
        Self {
            kind: RebarMemberKind::Column,
            member_ref: member_ref.into(),
            width_m,
            depth_m,
            length_m,
            cover_m,
            top_bar_count,
            top_bar_dia_mm: bar_dia_mm,
            bottom_bar_count,
            bottom_bar_dia_mm: bar_dia_mm,
            side_bar_count: 0,
            side_bar_dia_mm: bar_dia_mm,
            link_dia_mm,
            link_spacing_mid_m,
            link_spacing_end_m: None,
            end_zone_length_m: None,
            end_hooks: false,
            grade: RebarGrade::B500B,
            max_stock_length_m: None,
        }
    }

    /// Creates an isolated rectangular pad footing reinforcement specification.
    ///
    /// Sets both X (`bottom_bar_count`) and Y (`side_bar_count`) bottom mat counts to `bar_count`
    /// with diameter `bar_dia_mm`. Chain [`Self::with_side_bars`] to specify a distinct Y-layer
    /// count or diameter, and [`Self::with_top_bars`] to add a top mat.
    pub fn pad_footing(
        member_ref: impl Into<String>,
        width_m: f64,
        depth_m: f64,
        length_m: f64,
        cover_m: f64,
        bar_count: u32,
        bar_dia_mm: u16,
    ) -> Self {
        Self {
            kind: RebarMemberKind::PadFooting,
            member_ref: member_ref.into(),
            width_m,
            depth_m,
            length_m,
            cover_m,
            top_bar_count: 0,
            top_bar_dia_mm: bar_dia_mm,
            bottom_bar_count: bar_count,
            bottom_bar_dia_mm: bar_dia_mm,
            side_bar_count: bar_count,
            side_bar_dia_mm: bar_dia_mm,
            link_dia_mm: H10,
            link_spacing_mid_m: 0.20,
            link_spacing_end_m: None,
            end_zone_length_m: None,
            end_hooks: true,
            grade: RebarGrade::B500B,
            max_stock_length_m: None,
        }
    }

    /// Configures intermediate side-face longitudinal bars (beam/column) or Y-layer bars (footing).
    #[must_use]
    pub const fn with_side_bars(mut self, count: u32, dia_mm: u16) -> Self {
        self.side_bar_count = count;
        self.side_bar_dia_mm = dia_mm;
        self
    }

    /// Configures top longitudinal or top footing mat bars.
    #[must_use]
    pub const fn with_top_bars(mut self, count: u32, dia_mm: u16) -> Self {
        self.top_bar_count = count;
        self.top_bar_dia_mm = dia_mm;
        self
    }

    /// Configures denser seismic/shear link spacing in the member end zones.
    #[must_use]
    pub const fn with_end_zone_links(
        mut self,
        spacing_end_m: f64,
        zone_length_m: Option<f64>,
    ) -> Self {
        self.link_spacing_end_m = Some(spacing_end_m);
        self.end_zone_length_m = zone_length_m;
        self
    }

    /// Enables or disables 90-degree BS 8666 end anchorage hooks (`Shape21`) on main bars.
    #[must_use]
    pub const fn with_end_hooks(mut self, enabled: bool) -> Self {
        self.end_hooks = enabled;
        self
    }

    /// Sets the BS 4449 / BS 8666 reinforcing steel grade.
    #[must_use]
    pub const fn with_grade(mut self, grade: RebarGrade) -> Self {
        self.grade = grade;
        self
    }

    /// Sets the maximum stock cut length in meters (`m`) for automatic lap splice splitting.
    #[must_use]
    pub const fn with_stock_length_m(mut self, max_stock_length_m: f64) -> Self {
        self.max_stock_length_m = Some(max_stock_length_m);
        self
    }

    /// Returns the nominal concrete cover `c_nom` in meters (`m`).
    #[inline]
    pub const fn c_nom_m(&self) -> f64 {
        self.cover_m
    }
}

/// Single 3D reinforcing bar centerline polyline reconciled with BS 8666:2020.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RebarPolyline3D {
    /// Bar mark within the member (for example, `"01"`, `"02"`, `"03"`).
    pub bar_mark: String,
    /// Two-digit BS 8666:2020 shape code (`"00"`, `"11"`, `"21"`, `"51"`).
    pub shape_code: String,
    /// Structured BS 8666:2020 shape classification and leg dimensions in millimeters (`mm`).
    pub shape: Bs8666ShapeCode,
    /// Reinforcing steel grade per BS 4449 / BS 8666:2020.
    pub grade: RebarGrade,
    /// Nominal bar diameter in millimeters (`mm`).
    pub diameter_mm: u16,
    /// BS 8666:2020 minimum mandrel (former) diameter in millimeters (`4*d` for `d <= 16`, `7*d` for `d > 16`).
    pub mandrel_diameter_mm: f64,
    /// Centerline bend radius in millimeters (`mandrel_diameter_mm / 2 + d / 2`).
    pub centerline_bend_radius_mm: f64,
    /// Ordered 3D centerline vertices `[x, y, z]` in member-local meters (`m`).
    pub points_m: Vec<[f64; 3]>,
    /// Exact 3D centerline cut length in meters (`m`).
    pub cut_length_m: f64,
    /// Nominal bar mass in kilograms (`0.006165 * d_mm^2 * cut_length_m`).
    pub mass_kg: f64,
}

impl RebarPolyline3D {
    /// Returns the ordered 3D centerline points `[x, y, z]` in meters (`m`).
    #[inline]
    pub fn points(&self) -> &[[f64; 3]] {
        &self.points_m
    }

    /// Returns the BS 8666:2020 combined type and size string (for example, `"B20"` or `"B10"`).
    #[inline]
    pub fn type_size(&self) -> String {
        format!("{}{}", self.grade.code(), self.diameter_mm)
    }

    /// Returns the nominal bar cross-sectional area in square meters (`m^2`) for IFC export.
    #[inline]
    pub fn cross_section_area_m2(&self) -> f64 {
        let d_m = f64::from(self.diameter_mm) * MM_TO_M;
        std::f64::consts::FRAC_PI_4 * d_m * d_m
    }

    /// Returns the BS 8666:2020 Clause 7.3 nominal cutting length rounded up to `25 mm`.
    pub fn bs8666_cutting_length_mm(&self) -> Result<u32, CostError> {
        cutting_length_mm(&self.shape, self.diameter_mm)
    }
}

/// Complete 3D parametric reinforcing bar cage for a concrete structural member.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RebarCage3D {
    /// Structural member kind (`Beam`, `Column`, or `PadFooting`).
    pub kind: RebarMemberKind,
    /// Structural member reference label (for example, `"B-101"`).
    pub member_ref: String,
    /// Concrete cross-section width (beam/column) or X plan dimension (pad footing) in meters (`m`).
    pub width_m: f64,
    /// Concrete cross-section depth (beam/column) or footing thickness (pad footing) in meters (`m`).
    pub depth_m: f64,
    /// Concrete span (beam), height (column), or Y plan dimension (pad footing) in meters (`m`).
    pub length_m: f64,
    /// Nominal concrete cover `c_nom` in meters (`m`).
    pub cover_m: f64,
    /// Reinforcing steel grade.
    pub grade: RebarGrade,
    /// Axis-aligned member concrete bounds `([0, 0, 0], [dim_x, dim_y, dim_z])` in meters (`m`).
    pub concrete_bounds_m: ([f64; 3], [f64; 3]),
    /// All generated 3D bar centerline polylines in deterministic order.
    pub bars: Vec<RebarPolyline3D>,
}

impl RebarCage3D {
    /// Generates a 3D reinforcing bar cage according to `spec.kind`.
    pub fn generate(spec: &RebarSpec) -> Result<Self, CostError> {
        match spec.kind {
            RebarMemberKind::Beam => Self::generate_beam(spec),
            RebarMemberKind::Column => Self::generate_column(spec),
            RebarMemberKind::PadFooting => Self::generate_pad_footing(spec),
        }
    }

    /// Generates a 3D reinforcing bar cage for a rectangular concrete beam.
    pub fn generate_beam(spec: &RebarSpec) -> Result<Self, CostError> {
        builders::build_beam(spec)
    }

    /// Generates a 3D reinforcing bar cage for a rectangular concrete column.
    pub fn generate_column(spec: &RebarSpec) -> Result<Self, CostError> {
        builders::build_column(spec)
    }

    /// Generates a 3D reinforcing bar cage for an isolated rectangular pad footing.
    pub fn generate_pad_footing(spec: &RebarSpec) -> Result<Self, CostError> {
        builders::build_pad_footing(spec)
    }

    /// Returns the total steel mass across all bars in kilograms (`kg`).
    pub fn total_mass_kg(&self) -> f64 {
        self.bars.iter().map(|b| b.mass_kg).sum()
    }

    /// Returns the total centerline bar length across all bars in meters (`m`).
    pub fn total_length_m(&self) -> f64 {
        self.bars.iter().map(|b| b.cut_length_m).sum()
    }

    /// Returns the total number of individual 3D bar polylines in this cage.
    #[inline]
    pub fn bar_count(&self) -> usize {
        self.bars.len()
    }

    /// Returns the gross concrete member volume in cubic meters (`m^3`).
    #[inline]
    pub fn concrete_volume_m3(&self) -> f64 {
        self.width_m * self.depth_m * self.length_m
    }

    /// Returns the reinforcement density ratio (`total_mass_kg / concrete_volume_m3`) in `kg/m^3`.
    pub fn rebar_ratio_kg_per_m3(&self) -> f64 {
        let vol = self.concrete_volume_m3();
        if vol > 0.0 && vol.is_finite() {
            self.total_mass_kg() / vol
        } else {
            0.0
        }
    }

    /// Returns total reinforcement mass in kilograms grouped by nominal bar diameter (`mm`).
    pub fn mass_by_diameter_kg(&self) -> BTreeMap<u16, f64> {
        let mut by_dia = BTreeMap::new();
        for bar in &self.bars {
            *by_dia.entry(bar.diameter_mm).or_insert(0.0) += bar.mass_kg;
        }
        by_dia
    }

    /// Groups identical bar marks into BS 8666:2020 [`RebarEntry`] records for 1:1 BBS export.
    pub fn to_bbs_entries(&self) -> Result<Vec<RebarEntry>, CostError> {
        type GroupKey = (String, String, u16, u64, u64, u64);
        let mut grouped: BTreeMap<GroupKey, (RebarGrade, Bs8666ShapeCode, u32)> = BTreeMap::new();

        for bar in &self.bars {
            let (a, b, c) = bar.shape.dimensions_mm();
            let key = (
                bar.bar_mark.clone(),
                bar.shape_code.clone(),
                bar.diameter_mm,
                quantize_tenth_mm(a),
                quantize_tenth_mm(b.unwrap_or(0.0)),
                quantize_tenth_mm(c.unwrap_or(0.0)),
            );
            let entry = grouped.entry(key).or_insert((bar.grade, bar.shape, 0));
            entry.2 = entry
                .2
                .checked_add(1)
                .ok_or_else(|| CostError::InvalidGeometry {
                    element_id: self.member_ref.clone(),
                    reason: "bar count overflows u32 during BBS aggregation".to_owned(),
                })?;
        }

        let mut entries = Vec::with_capacity(grouped.len());
        for ((bar_mark, _, diameter_mm, _, _, _), (grade, shape, bars_per_member)) in grouped {
            entries.push(RebarEntry {
                member_ref: self.member_ref.clone(),
                bar_mark,
                grade,
                diameter_mm,
                shape,
                num_members: 1,
                bars_per_member,
            });
        }
        Ok(entries)
    }

    /// Compiles this 3D cage directly into a 1:1 BS 8666:2020 [`BarBendingSchedule`].
    pub fn compile_bbs(&self, project_name: &str) -> Result<BarBendingSchedule, CostError> {
        let entries = self.to_bbs_entries()?;
        compile_bbs(project_name, &entries)
    }

    /// Verifies all geometric, cover, mandrel radius, finiteness, and mass reconciliation invariants.
    pub fn validate_invariants(&self) -> Result<(), CostError> {
        let (min_b, max_b) = self.concrete_bounds_m;
        for coord in min_b.into_iter().chain(max_b) {
            if !coord.is_finite() {
                return Err(CostError::InvalidGeometry {
                    element_id: self.member_ref.clone(),
                    reason: "concrete_bounds_m contains non-finite value".to_owned(),
                });
            }
        }
        if !self.cover_m.is_finite() || self.cover_m <= 0.0 {
            return Err(CostError::InvalidGeometry {
                element_id: self.member_ref.clone(),
                reason: format!("cover_m must be finite and > 0 (got {})", self.cover_m),
            });
        }

        let mut summed_mass = 0.0_f64;
        for bar in &self.bars {
            if bar.points_m.len() < 2 {
                return Err(CostError::InvalidGeometry {
                    element_id: format!("{}-{}", self.member_ref, bar.bar_mark),
                    reason: "rebar polyline must contain at least 2 points".to_owned(),
                });
            }
            let expected_mandrel = mandrel_diameter_mm(bar.diameter_mm)?;
            if (bar.mandrel_diameter_mm - expected_mandrel).abs() > 1.0e-9 {
                return Err(CostError::InvalidGeometry {
                    element_id: format!("{}-{}", self.member_ref, bar.bar_mark),
                    reason: format!(
                        "mandrel diameter {} mm violates BS 8666 minimum {} mm",
                        bar.mandrel_diameter_mm, expected_mandrel
                    ),
                });
            }
            let expected_center_r = centerline_bend_radius_mm(bar.diameter_mm)?;
            if (bar.centerline_bend_radius_mm - expected_center_r).abs() > 1.0e-9 {
                return Err(CostError::InvalidGeometry {
                    element_id: format!("{}-{}", self.member_ref, bar.bar_mark),
                    reason: format!(
                        "centerline bend radius {} mm does not match BS 8666 radius {} mm",
                        bar.centerline_bend_radius_mm, expected_center_r
                    ),
                });
            }

            let half_d = 0.5 * f64::from(bar.diameter_mm) * MM_TO_M;
            for pt in &bar.points_m {
                for (axis, &coord) in pt.iter().enumerate() {
                    if !coord.is_finite() {
                        return Err(CostError::InvalidGeometry {
                            element_id: format!("{}-{}", self.member_ref, bar.bar_mark),
                            reason: format!("non-finite coordinate on axis {axis}"),
                        });
                    }
                    let lo = min_b[axis] + self.cover_m + half_d;
                    let hi = max_b[axis] - self.cover_m - half_d;
                    if coord < lo - COVER_TOL_M || coord > hi + COVER_TOL_M {
                        return Err(CostError::InvalidGeometry {
                            element_id: format!("{}-{}", self.member_ref, bar.bar_mark),
                            reason: format!(
                                "bar coordinate {coord:.6} m on axis {axis} violates cover bounds [{lo:.6}, {hi:.6}]"
                            ),
                        });
                    }
                }
            }

            let poly_len = polyline_length_m(&bar.points_m);
            if !bar.cut_length_m.is_finite() || (bar.cut_length_m - poly_len).abs() > 1.0e-9 {
                return Err(CostError::InvalidGeometry {
                    element_id: format!("{}-{}", self.member_ref, bar.bar_mark),
                    reason: format!(
                        "cut_length_m ({}) disagrees with polyline length ({poly_len})",
                        bar.cut_length_m
                    ),
                });
            }
            let expected_mass = rebar_mass_kg(bar.diameter_mm, bar.cut_length_m)?;
            if !bar.mass_kg.is_finite() || (bar.mass_kg - expected_mass).abs() > 1.0e-9 {
                return Err(CostError::InvalidGeometry {
                    element_id: format!("{}-{}", self.member_ref, bar.bar_mark),
                    reason: format!(
                        "mass_kg ({}) disagrees with 0.006165*d^2*L ({expected_mass})",
                        bar.mass_kg
                    ),
                });
            }
            summed_mass += bar.mass_kg;
        }

        if (self.total_mass_kg() - summed_mass).abs() > 1.0e-9 {
            return Err(CostError::InvalidGeometry {
                element_id: self.member_ref.clone(),
                reason: "cage total_mass_kg fails mass conservation".to_owned(),
            });
        }
        Ok(())
    }
}

/// Returns the BS 8666:2020 Table 2 minimum bending mandrel (former) diameter in millimeters (`mm`):
/// `4 * d` for `d <= 16 mm`, `7 * d` for `d > 16 mm`.
pub fn mandrel_diameter_mm(diameter_mm: u16) -> Result<f64, CostError> {
    Ok(2.0 * min_mandrel_radius_mm(diameter_mm)?)
}

/// Returns the BS 8666:2020 minimum centerline bend radius in millimeters (`mm`):
/// `2.5 * d` for `d <= 16 mm`, `4.0 * d` for `d > 16 mm`.
pub fn centerline_bend_radius_mm(diameter_mm: u16) -> Result<f64, CostError> {
    let d = validate_diameter_mm(diameter_mm)?;
    Ok(min_mandrel_radius_mm(diameter_mm)? + 0.5 * d)
}

/// Computes the exact Euclidean polyline length in meters (`m`).
pub fn polyline_length_m(points_m: &[[f64; 3]]) -> f64 {
    points_m
        .windows(2)
        .map(|seg| {
            let dx = seg[1][0] - seg[0][0];
            let dy = seg[1][1] - seg[0][1];
            let dz = seg[1][2] - seg[0][2];
            (dx * dx + dy * dy + dz * dz).sqrt()
        })
        .sum()
}

/// Computes BS 4449 / BS 8666 nominal bar mass in kilograms (`0.006165 * d_mm^2 * cut_length_m`).
pub fn rebar_mass_kg(diameter_mm: u16, cut_length_m: f64) -> Result<f64, CostError> {
    let d = validate_diameter_mm(diameter_mm)?;
    if !cut_length_m.is_finite() || cut_length_m <= 0.0 {
        return Err(CostError::InvalidGeometry {
            element_id: format!("rebar-dia-{diameter_mm}mm"),
            reason: format!("cut_length_m must be finite and > 0 (got {cut_length_m})"),
        });
    }
    Ok(REBAR_MASS_FACTOR_KG_PER_M_MM2 * d * d * cut_length_m)
}

fn quantize_tenth_mm(v_mm: f64) -> u64 {
    if !v_mm.is_finite() || v_mm <= 0.0 {
        0
    } else {
        (v_mm * 10.0).round() as u64
    }
}
