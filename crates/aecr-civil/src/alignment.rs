//! Horizontal and vertical 3D road corridor alignments with Fresnel clothoid transitions.

use std::f64::consts::TAU;

use aecr_cost::{ElementInput, ElementKind, MeasureUnit, RoadCorridorTakeoff};
use aecr_pig::{ElementGuid, NodeId};
use serde::{Deserialize, Serialize};

use crate::error::CivilError;

const CONTINUITY_POS_TOL_M: f64 = 1e-6;
const CONTINUITY_ANG_TOL_RAD: f64 = 1e-6;
const CONTINUITY_ELEV_TOL_M: f64 = 1e-6;
const CONTINUITY_GRADE_TOL: f64 = 1e-6;
const RANGE_EPS: f64 = 1e-9;

/// Positive-half nodes and weights for 16-point Gauss-Legendre quadrature on `[-1, 1]`.
const GL16_HALF: [(f64, f64); 8] = [
    (9.894_009_349_916_499e-1, 2.715_245_941_175_406e-2),
    (9.445_750_230_732_326e-1, 6.225_352_393_864_778e-2),
    (8.656_312_023_878_318e-1, 9.515_851_168_249_29e-2),
    (7.554_044_083_550_03e-1, 1.246_289_712_555_339_5e-1),
    (6.178_762_444_026_438e-1, 1.495_959_888_165_768_2e-1),
    (4.580_167_776_572_274e-1, 1.691_565_193_950_025_6e-1),
    (2.816_035_507_792_589e-1, 1.826_034_150_449_236e-1),
    (9.501_250_983_763_744e-2, 1.894_506_104_550_684_7e-1),
];

/// Direction of curvature for a horizontal [`CircularArc`](HorizontalElement::CircularArc).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnSign {
    /// Curves counter-clockwise relative to forward travel (azimuth decreases).
    Left,
    /// Curves clockwise relative to forward travel (azimuth increases).
    Right,
}

/// Planar geometric segment of a road or rail centerline in `(east, north)` coordinates.
///
/// Azimuth is measured clockwise from North in radians (`0 = +North`, `pi/2 = +East`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HorizontalElement {
    /// Straight tangent segment of constant azimuth.
    Tangent {
        /// Start `[east, north]` coordinate in meters (`m`).
        start: [f64; 2],
        /// Forward azimuth clockwise from North in radians.
        azimuth_rad: f64,
        /// Segment arc length in meters (`m`, strictly positive).
        length_m: f64,
    },
    /// Constant-radius circular curve segment.
    CircularArc {
        /// Start `[east, north]` coordinate in meters (`m`).
        start: [f64; 2],
        /// Tangent azimuth at start, clockwise from North in radians.
        azimuth_rad: f64,
        /// Curve radius in meters (`m`, strictly positive).
        radius_m: f64,
        /// Arc length in meters (`m`, strictly positive).
        length_m: f64,
        /// Deflection direction along forward chainage.
        turn: TurnSign,
    },
    /// Euler / Cornu clothoid spiral with linearly varying curvature `k(s)`.
    ///
    /// Positive curvature increases azimuth (right turn); negative curvature decreases
    /// azimuth (left turn).
    ClothoidSpiral {
        /// Start `[east, north]` coordinate in meters (`m`).
        start: [f64; 2],
        /// Tangent azimuth at start, clockwise from North in radians.
        azimuth_rad: f64,
        /// Spiral arc length in meters (`m`, strictly positive).
        length_m: f64,
        /// Curvature `1/R` at `s = 0` in `1/m`.
        start_curvature: f64,
        /// Curvature `1/R` at `s = length_m` in `1/m`.
        end_curvature: f64,
    },
}

/// Vertical profile element parameterized by chainage `m` and dimensionless grade `m/m`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum VerticalElement {
    /// Constant-slope tangent grade extending from `start_ch_m` until the next element.
    Grade {
        /// Start chainage in meters (`m`).
        start_ch_m: f64,
        /// Elevation at `start_ch_m` in meters (`m`).
        start_elev_m: f64,
        /// Dimensionless longitudinal slope `dz/ds` (`0.03 = +3%`).
        grade: f64,
    },
    /// Equal-tangent symmetric vertical parabolic curve from PVC to PVT.
    VerticalParabola {
        /// Point of Vertical Curvature (PVC) chainage in meters (`m`).
        pvc_ch_m: f64,
        /// Elevation at PVC in meters (`m`).
        pvc_elev_m: f64,
        /// Horizontal curve length from PVC to PVT in meters (`m`, strictly positive).
        length_m: f64,
        /// Entry grade `g1` at PVC (dimensionless `m/m`).
        g1: f64,
        /// Exit grade `g2` at PVT (dimensionless `m/m`).
        g2: f64,
    },
}

/// Evaluated 3D alignment state at a single chainage station.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AlignmentSample {
    /// Station chainage along the horizontal centerline in meters (`m`).
    pub chainage_m: f64,
    /// World Easting coordinate in meters (`m`).
    pub east_m: f64,
    /// World Northing coordinate in meters (`m`).
    pub north_m: f64,
    /// Design finished road/formation elevation in meters (`m`).
    pub elev_m: f64,
    /// Forward horizontal azimuth clockwise from North in radians `[0, 2*pi)`.
    pub azimuth_rad: f64,
    /// Instantaneous longitudinal vertical grade `dz/ds` (dimensionless).
    pub grade: f64,
}

/// Validated `C1`-continuous 2D horizontal alignment composed of tangents, arcs, and clothoids.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HorizontalAlignment {
    elements: Vec<HorizontalElement>,
    cumulative_lengths_m: Vec<f64>,
    total_length_m: f64,
}

/// Validated `C1`-continuous vertical profile composed of constant grades and vertical parabolas.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerticalProfile {
    elements: Vec<VerticalElement>,
}

/// Continuous 3D civil corridor alignment pairing horizontal geometry and vertical profile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Alignment3D {
    horizontal: Vec<HorizontalElement>,
    vertical: Vec<VerticalElement>,
    cumulative_lengths_m: Vec<f64>,
    total_length_m: f64,
}

impl HorizontalElement {
    /// Validates geometry parameters of this horizontal segment.
    pub fn validate(&self) -> Result<(), CivilError> {
        match *self {
            Self::Tangent {
                start,
                azimuth_rad,
                length_m,
            } => {
                if !start[0].is_finite()
                    || !start[1].is_finite()
                    || !azimuth_rad.is_finite()
                    || !length_m.is_finite()
                    || length_m <= 0.0
                {
                    return Err(CivilError::InvalidAlignment(
                        "tangent requires finite start/azimuth and positive length_m".to_owned(),
                    ));
                }
            }
            Self::CircularArc {
                start,
                azimuth_rad,
                radius_m,
                length_m,
                ..
            } => {
                if !start[0].is_finite()
                    || !start[1].is_finite()
                    || !azimuth_rad.is_finite()
                    || !radius_m.is_finite()
                    || radius_m <= 0.0
                    || !length_m.is_finite()
                    || length_m <= 0.0
                {
                    return Err(CivilError::InvalidAlignment(
                        "circular arc requires finite start/azimuth and positive radius_m/length_m"
                            .to_owned(),
                    ));
                }
            }
            Self::ClothoidSpiral {
                start,
                azimuth_rad,
                length_m,
                start_curvature,
                end_curvature,
            } => {
                if !start[0].is_finite()
                    || !start[1].is_finite()
                    || !azimuth_rad.is_finite()
                    || !length_m.is_finite()
                    || length_m <= 0.0
                    || !start_curvature.is_finite()
                    || !end_curvature.is_finite()
                {
                    return Err(CivilError::InvalidAlignment(
                        "clothoid spiral requires finite start/azimuth/curvatures and positive length_m"
                            .to_owned(),
                    ));
                }
            }
        }
        Ok(())
    }

    /// Returns the horizontal segment arc length in meters (`m`).
    pub fn length_m(&self) -> f64 {
        match *self {
            Self::Tangent { length_m, .. }
            | Self::CircularArc { length_m, .. }
            | Self::ClothoidSpiral { length_m, .. } => length_m,
        }
    }

    /// Returns the starting `[east, north]` coordinate in meters (`m`).
    pub fn start_xy(&self) -> [f64; 2] {
        match *self {
            Self::Tangent { start, .. }
            | Self::CircularArc { start, .. }
            | Self::ClothoidSpiral { start, .. } => start,
        }
    }

    /// Returns the starting azimuth in radians normalized to `[0, 2*pi)`.
    pub fn start_azimuth_rad(&self) -> f64 {
        let az = match *self {
            Self::Tangent { azimuth_rad, .. }
            | Self::CircularArc { azimuth_rad, .. }
            | Self::ClothoidSpiral { azimuth_rad, .. } => azimuth_rad,
        };
        normalize_azimuth(az)
    }

    /// Evaluates `([east, north], azimuth_rad)` at local arc distance `s` in `[0, length_m]`.
    pub fn sample_local(&self, s: f64) -> Result<([f64; 2], f64), CivilError> {
        self.validate()?;
        let len = self.length_m();
        if !s.is_finite() || s < -RANGE_EPS || s > len + RANGE_EPS {
            return Err(CivilError::InvalidAlignment(format!(
                "local arc distance {s} m is outside [0, {len}]"
            )));
        }
        let s_clamped = s.clamp(0.0, len);

        match *self {
            Self::Tangent {
                start, azimuth_rad, ..
            } => {
                let east = start[0] + s_clamped * azimuth_rad.sin();
                let north = start[1] + s_clamped * azimuth_rad.cos();
                Ok(([east, north], normalize_azimuth(azimuth_rad)))
            }
            Self::CircularArc {
                start,
                azimuth_rad,
                radius_m,
                turn,
                ..
            } => {
                let sign = match turn {
                    TurnSign::Right => 1.0,
                    TurnSign::Left => -1.0,
                };
                let theta = sign * s_clamped / radius_m;
                let half = 0.5 * theta;
                let mid_az = azimuth_rad + half;
                let chord_factor = 2.0 * sign * radius_m * half.sin();
                let east = start[0] + chord_factor * mid_az.sin();
                let north = start[1] + chord_factor * mid_az.cos();
                Ok(([east, north], normalize_azimuth(azimuth_rad + theta)))
            }
            Self::ClothoidSpiral {
                start,
                azimuth_rad,
                length_m,
                start_curvature,
                end_curvature,
            } => {
                let rate = (end_curvature - start_curvature) / length_m;
                let delta_az_bound = (start_curvature * s_clamped).abs()
                    + (0.5 * rate * s_clamped * s_clamped).abs();
                let panels = ((delta_az_bound / 0.5).ceil() as usize).max(1);
                let step = s_clamped / panels as f64;
                let mut de = 0.0;
                let mut dn = 0.0;
                for p in 0..panels {
                    let a = p as f64 * step;
                    let b = (p + 1) as f64 * step;
                    let mid = 0.5 * (a + b);
                    let half = 0.5 * (b - a);
                    for &(xi, wi) in &GL16_HALF {
                        for sgn in [-1.0, 1.0] {
                            let u = mid + sgn * half * xi;
                            let az_u = azimuth_rad + start_curvature * u + 0.5 * rate * u * u;
                            de += wi * half * az_u.sin();
                            dn += wi * half * az_u.cos();
                        }
                    }
                }
                let end_az =
                    azimuth_rad + start_curvature * s_clamped + 0.5 * rate * s_clamped * s_clamped;
                Ok(([start[0] + de, start[1] + dn], normalize_azimuth(end_az)))
            }
        }
    }

    /// Evaluates the terminal `([east, north], azimuth_rad)` pose of this element.
    pub fn end_pose(&self) -> Result<([f64; 2], f64), CivilError> {
        self.sample_local(self.length_m())
    }
}

impl VerticalElement {
    /// Validates parameters of this vertical profile element.
    pub fn validate(&self) -> Result<(), CivilError> {
        match *self {
            Self::Grade {
                start_ch_m,
                start_elev_m,
                grade,
            } => {
                if !start_ch_m.is_finite() || !start_elev_m.is_finite() || !grade.is_finite() {
                    return Err(CivilError::InvalidAlignment(
                        "vertical grade requires finite start_ch_m, start_elev_m, and grade"
                            .to_owned(),
                    ));
                }
            }
            Self::VerticalParabola {
                pvc_ch_m,
                pvc_elev_m,
                length_m,
                g1,
                g2,
            } => {
                if !pvc_ch_m.is_finite()
                    || !pvc_elev_m.is_finite()
                    || !length_m.is_finite()
                    || length_m <= 0.0
                    || !g1.is_finite()
                    || !g2.is_finite()
                {
                    return Err(CivilError::InvalidAlignment(
                        "vertical parabola requires finite parameters and positive length_m"
                            .to_owned(),
                    ));
                }
            }
        }
        Ok(())
    }

    /// Returns the start chainage of this element in meters (`m`).
    pub fn start_ch_m(&self) -> f64 {
        match *self {
            Self::Grade { start_ch_m, .. } => start_ch_m,
            Self::VerticalParabola { pvc_ch_m, .. } => pvc_ch_m,
        }
    }

    /// Returns the starting elevation in meters (`m`).
    pub fn start_elev_m(&self) -> f64 {
        match *self {
            Self::Grade { start_elev_m, .. } => start_elev_m,
            Self::VerticalParabola { pvc_elev_m, .. } => pvc_elev_m,
        }
    }

    /// Returns the starting longitudinal grade at [`start_ch_m`](Self::start_ch_m).
    pub fn start_grade(&self) -> f64 {
        match *self {
            Self::Grade { grade, .. } => grade,
            Self::VerticalParabola { g1, .. } => g1,
        }
    }

    /// Evaluates `(elevation_m, grade)` at chainage `ch_m`.
    pub fn sample_at(&self, ch_m: f64) -> Result<(f64, f64), CivilError> {
        self.validate()?;
        if !ch_m.is_finite() {
            return Err(CivilError::InvalidAlignment(
                "vertical sample chainage must be finite".to_owned(),
            ));
        }
        match *self {
            Self::Grade {
                start_ch_m,
                start_elev_m,
                grade,
            } => {
                let dx = ch_m - start_ch_m;
                if dx < -RANGE_EPS {
                    return Err(CivilError::InvalidAlignment(format!(
                        "chainage {ch_m} precedes grade start {start_ch_m}"
                    )));
                }
                Ok((start_elev_m + grade * dx.max(0.0), grade))
            }
            Self::VerticalParabola {
                pvc_ch_m,
                pvc_elev_m,
                length_m,
                g1,
                g2,
            } => {
                let dx = ch_m - pvc_ch_m;
                if dx < -RANGE_EPS || dx > length_m + RANGE_EPS {
                    return Err(CivilError::InvalidAlignment(format!(
                        "chainage {ch_m} is outside parabola [{pvc_ch_m}, {}]",
                        pvc_ch_m + length_m
                    )));
                }
                let x = dx.clamp(0.0, length_m);
                let r = (g2 - g1) / length_m;
                let elev = pvc_elev_m + g1 * x + 0.5 * r * x * x;
                let grade = g1 + r * x;
                Ok((elev, grade))
            }
        }
    }

    /// Returns the PVT `(chainage_m, elev_m)` for a [`VerticalParabola`](Self::VerticalParabola).
    pub fn pvt_ch_elev(&self) -> Option<(f64, f64)> {
        match *self {
            Self::Grade { .. } => None,
            Self::VerticalParabola {
                pvc_ch_m,
                pvc_elev_m,
                length_m,
                g1,
                g2,
            } => Some((pvc_ch_m + length_m, pvc_elev_m + 0.5 * (g1 + g2) * length_m)),
        }
    }

    /// Returns the high/low turning point `(chainage_m, elev_m)` within a crest or sag parabola.
    pub fn turning_point(&self) -> Option<(f64, f64)> {
        let Self::VerticalParabola {
            pvc_ch_m,
            pvc_elev_m,
            length_m,
            g1,
            g2,
        } = *self
        else {
            return None;
        };
        let dg = g2 - g1;
        if dg.abs() <= 1e-15 {
            return None;
        }
        let x = -g1 * length_m / dg;
        if (0.0..=length_m).contains(&x) {
            let elev = pvc_elev_m + 0.5 * g1 * x;
            Some((pvc_ch_m + x, elev))
        } else {
            None
        }
    }
}

impl HorizontalAlignment {
    /// Builds and validates a `C1`-continuous [`HorizontalAlignment`] from ordered elements.
    pub fn new(elements: Vec<HorizontalElement>) -> Result<Self, CivilError> {
        let (cumulative_lengths_m, total_length_m) = validate_horizontal_chain(&elements)?;
        Ok(Self {
            elements,
            cumulative_lengths_m,
            total_length_m,
        })
    }

    /// Returns the total horizontal centerline length in meters (`m`).
    #[inline]
    pub fn total_length_m(&self) -> f64 {
        self.total_length_m
    }

    /// Returns the ordered horizontal alignment elements.
    #[inline]
    pub fn elements(&self) -> &[HorizontalElement] {
        &self.elements
    }

    /// Evaluates `([east_m, north_m], azimuth_rad)` at `chainage_m` in `[0, total_length_m]`.
    pub fn sample_at(&self, chainage_m: f64) -> Result<([f64; 2], f64), CivilError> {
        if self.elements.is_empty() {
            return Err(CivilError::InvalidAlignment(
                "horizontal alignment requires at least one element".to_owned(),
            ));
        }
        if !chainage_m.is_finite()
            || chainage_m < -RANGE_EPS
            || chainage_m > self.total_length_m + RANGE_EPS
        {
            return Err(CivilError::InvalidAlignment(format!(
                "chainage {chainage_m} m is outside [0, {}]",
                self.total_length_m
            )));
        }
        let ch = chainage_m.clamp(0.0, self.total_length_m);
        let idx = self
            .cumulative_lengths_m
            .partition_point(|&cum| cum + RANGE_EPS < ch)
            .min(self.elements.len() - 1);
        let prev_cum = if idx == 0 {
            0.0
        } else {
            self.cumulative_lengths_m[idx - 1]
        };
        let local_s = (ch - prev_cum).clamp(0.0, self.elements[idx].length_m());
        self.elements[idx].sample_local(local_s)
    }
}

impl VerticalProfile {
    /// Builds and validates a `C1`-continuous [`VerticalProfile`] from ordered vertical elements.
    pub fn new(elements: Vec<VerticalElement>) -> Result<Self, CivilError> {
        validate_vertical_profile(&elements, 0.0)?;
        Ok(Self { elements })
    }

    /// Returns the ordered vertical profile elements.
    #[inline]
    pub fn elements(&self) -> &[VerticalElement] {
        &self.elements
    }

    /// Evaluates `(elev_m, grade)` at `chainage_m`.
    pub fn sample_at(&self, chainage_m: f64) -> Result<(f64, f64), CivilError> {
        if self.elements.is_empty() {
            return Err(CivilError::InvalidAlignment(
                "vertical profile requires at least one element".to_owned(),
            ));
        }
        if !chainage_m.is_finite() {
            return Err(CivilError::InvalidAlignment(
                "vertical sample chainage must be finite".to_owned(),
            ));
        }
        let next_idx = self
            .elements
            .partition_point(|elem| elem.start_ch_m() <= chainage_m + RANGE_EPS);
        let v_idx = next_idx.saturating_sub(1);
        self.elements[v_idx].sample_at(chainage_m)
    }
}

impl Alignment3D {
    /// Builds and validates a `C1`-continuous [`Alignment3D`] from horizontal and vertical segments.
    pub fn new(
        horizontal: Vec<HorizontalElement>,
        vertical: Vec<VerticalElement>,
    ) -> Result<Self, CivilError> {
        let (cumulative_lengths_m, total_length_m) = validate_horizontal_chain(&horizontal)?;
        validate_vertical_profile(&vertical, total_length_m)?;

        Ok(Self {
            horizontal,
            vertical,
            cumulative_lengths_m,
            total_length_m,
        })
    }

    /// Combines a validated [`HorizontalAlignment`] and [`VerticalProfile`] into an [`Alignment3D`].
    pub fn from_components(
        horizontal: HorizontalAlignment,
        vertical: VerticalProfile,
    ) -> Result<Self, CivilError> {
        validate_vertical_profile(&vertical.elements, horizontal.total_length_m)?;
        Ok(Self {
            horizontal: horizontal.elements,
            vertical: vertical.elements,
            cumulative_lengths_m: horizontal.cumulative_lengths_m,
            total_length_m: horizontal.total_length_m,
        })
    }

    /// Clones the horizontal component of this alignment as a [`HorizontalAlignment`].
    pub fn to_horizontal_alignment(&self) -> HorizontalAlignment {
        HorizontalAlignment {
            elements: self.horizontal.clone(),
            cumulative_lengths_m: self.cumulative_lengths_m.clone(),
            total_length_m: self.total_length_m,
        }
    }

    /// Clones the vertical component of this alignment as a [`VerticalProfile`].
    pub fn to_vertical_profile(&self) -> VerticalProfile {
        VerticalProfile {
            elements: self.vertical.clone(),
        }
    }

    /// Returns the total horizontal centerline length in meters (`m`).
    #[inline]
    pub fn total_length_m(&self) -> f64 {
        self.total_length_m
    }

    /// Returns the ordered horizontal alignment elements.
    #[inline]
    pub fn horizontal(&self) -> &[HorizontalElement] {
        &self.horizontal
    }

    /// Returns the ordered vertical profile elements.
    #[inline]
    pub fn vertical(&self) -> &[VerticalElement] {
        &self.vertical
    }

    /// Evaluates 3D position, azimuth, and longitudinal grade at `chainage_m` in `[0, total_length_m]`.
    pub fn sample_at(&self, chainage_m: f64) -> Result<AlignmentSample, CivilError> {
        if self.horizontal.is_empty() || self.vertical.is_empty() {
            return Err(CivilError::InvalidAlignment(
                "alignment requires at least one horizontal and one vertical element".to_owned(),
            ));
        }
        if !chainage_m.is_finite()
            || chainage_m < -RANGE_EPS
            || chainage_m > self.total_length_m + RANGE_EPS
        {
            return Err(CivilError::InvalidAlignment(format!(
                "chainage {chainage_m} m is outside [0, {}]",
                self.total_length_m
            )));
        }
        let ch = chainage_m.clamp(0.0, self.total_length_m);

        let mut prev_cum = 0.0;
        let mut h_idx = self.horizontal.len() - 1;
        for (idx, &cum) in self.cumulative_lengths_m.iter().enumerate() {
            if ch <= cum + RANGE_EPS || idx + 1 == self.cumulative_lengths_m.len() {
                h_idx = idx;
                break;
            }
            prev_cum = cum;
        }
        let local_s = (ch - prev_cum).clamp(0.0, self.horizontal[h_idx].length_m());
        let ([east_m, north_m], azimuth_rad) = self.horizontal[h_idx].sample_local(local_s)?;

        let mut v_idx = 0;
        for (idx, elem) in self.vertical.iter().enumerate() {
            if ch + RANGE_EPS >= elem.start_ch_m() {
                v_idx = idx;
            } else {
                break;
            }
        }
        let (elev_m, grade) = self.vertical[v_idx].sample_at(ch)?;

        Ok(AlignmentSample {
            chainage_m: ch,
            east_m,
            north_m,
            elev_m,
            azimuth_rad,
            grade,
        })
    }

    /// Builds an [`aecr_cost::ElementInput`] (`ElementKind::RoadCorridor`) for Civil Class R BOQ compilation.
    #[allow(clippy::too_many_arguments)]
    pub fn to_road_corridor_cost_input(
        &self,
        element_id: impl Into<String>,
        rate_code: impl Into<String>,
        unit: MeasureUnit,
        width_m: f64,
        thickness_m: f64,
        node_id: Option<NodeId>,
        global_id: Option<ElementGuid>,
    ) -> Result<ElementInput, CivilError> {
        let length_m = self.total_length_m;
        if !length_m.is_finite() || length_m <= 0.0 {
            return Err(CivilError::InvalidAlignment(
                "alignment total_length_m must be finite and positive".to_owned(),
            ));
        }
        match unit {
            MeasureUnit::M => {
                if !width_m.is_finite()
                    || width_m < 0.0
                    || !thickness_m.is_finite()
                    || thickness_m < 0.0
                {
                    return Err(CivilError::InvalidAlignment(
                        "road corridor width_m and thickness_m must be finite and non-negative"
                            .to_owned(),
                    ));
                }
            }
            MeasureUnit::M2 => {
                if !width_m.is_finite()
                    || width_m <= 0.0
                    || !thickness_m.is_finite()
                    || thickness_m < 0.0
                {
                    return Err(CivilError::InvalidAlignment(
                        "road corridor M2 takeoff requires finite positive width_m".to_owned(),
                    ));
                }
            }
            MeasureUnit::M3 => {
                if !width_m.is_finite()
                    || width_m <= 0.0
                    || !thickness_m.is_finite()
                    || thickness_m <= 0.0
                {
                    return Err(CivilError::InvalidAlignment(
                        "road corridor M3 takeoff requires finite positive width_m and thickness_m"
                            .to_owned(),
                    ));
                }
            }
            other => {
                return Err(CivilError::InvalidAlignment(format!(
                    "road corridor Civil Class R unit must be m, m2, or m3 (got {other})"
                )));
            }
        }

        Ok(ElementInput {
            element_id: element_id.into(),
            node_id,
            global_id,
            rate_code: rate_code.into(),
            description: String::new(),
            kind: ElementKind::RoadCorridor(RoadCorridorTakeoff {
                unit,
                length_m,
                width_m,
                thickness_m,
            }),
        })
    }
}

#[inline]
fn normalize_azimuth(az: f64) -> f64 {
    let norm = az.rem_euclid(TAU);
    if (norm - TAU).abs() <= 1e-15 {
        0.0
    } else {
        norm
    }
}

#[inline]
fn angular_diff_rad(a: f64, b: f64) -> f64 {
    let diff = (a - b).rem_euclid(TAU);
    diff.min(TAU - diff)
}

fn validate_horizontal_chain(
    horizontal: &[HorizontalElement],
) -> Result<(Vec<f64>, f64), CivilError> {
    if horizontal.is_empty() {
        return Err(CivilError::InvalidAlignment(
            "alignment requires at least one horizontal element".to_owned(),
        ));
    }

    let mut cumulative_lengths_m = Vec::with_capacity(horizontal.len());
    let mut total_length_m = 0.0;
    let mut prev_pose: Option<([f64; 2], f64)> = None;

    for (idx, elem) in horizontal.iter().enumerate() {
        elem.validate()?;
        if let Some((end_xy, end_az)) = prev_pose {
            let start_xy = elem.start_xy();
            let start_az = elem.start_azimuth_rad();
            let pos_err =
                ((start_xy[0] - end_xy[0]).powi(2) + (start_xy[1] - end_xy[1]).powi(2)).sqrt();
            let ang_err = angular_diff_rad(start_az, end_az);
            if pos_err > CONTINUITY_POS_TOL_M || ang_err > CONTINUITY_ANG_TOL_RAD {
                return Err(CivilError::InvalidAlignment(format!(
                    "horizontal discontinuity at element {idx}: pos_err={pos_err:.3e} m, ang_err={ang_err:.3e} rad"
                )));
            }
        }
        prev_pose = Some(elem.end_pose()?);
        total_length_m += elem.length_m();
        cumulative_lengths_m.push(total_length_m);
    }

    Ok((cumulative_lengths_m, total_length_m))
}

fn validate_vertical_profile(
    vertical: &[VerticalElement],
    total_length_m: f64,
) -> Result<(), CivilError> {
    if vertical.is_empty() {
        return Err(CivilError::InvalidAlignment(
            "alignment requires at least one vertical element".to_owned(),
        ));
    }
    for elem in vertical {
        elem.validate()?;
    }
    if vertical[0].start_ch_m() > RANGE_EPS {
        return Err(CivilError::InvalidAlignment(format!(
            "vertical profile must start at or before chainage 0.0 m (starts at {})",
            vertical[0].start_ch_m()
        )));
    }

    for idx in 0..(vertical.len() - 1) {
        let curr = &vertical[idx];
        let next = &vertical[idx + 1];
        let next_ch = next.start_ch_m();
        let expected_end_ch = match *curr {
            VerticalElement::Grade { start_ch_m, .. } => {
                if next_ch <= start_ch_m + RANGE_EPS {
                    return Err(CivilError::InvalidAlignment(format!(
                        "vertical element {idx} start {} is not strictly before element {} start {next_ch}",
                        start_ch_m,
                        idx + 1
                    )));
                }
                next_ch
            }
            VerticalElement::VerticalParabola {
                pvc_ch_m, length_m, ..
            } => {
                let pvt_ch = pvc_ch_m + length_m;
                if (next_ch - pvt_ch).abs() > CONTINUITY_POS_TOL_M {
                    return Err(CivilError::InvalidAlignment(format!(
                        "vertical parabola {idx} ends at {pvt_ch} m but next element starts at {next_ch} m"
                    )));
                }
                pvt_ch
            }
        };

        let (elev_end, grade_end) = curr.sample_at(expected_end_ch)?;
        let elev_err = (next.start_elev_m() - elev_end).abs();
        let grade_err = (next.start_grade() - grade_end).abs();
        if elev_err > CONTINUITY_ELEV_TOL_M || grade_err > CONTINUITY_GRADE_TOL {
            return Err(CivilError::InvalidAlignment(format!(
                "vertical discontinuity at element {}: elev_err={elev_err:.3e} m, grade_err={grade_err:.3e}",
                idx + 1
            )));
        }
    }

    if let Some(VerticalElement::VerticalParabola {
        pvc_ch_m, length_m, ..
    }) = vertical.last()
    {
        let pvt_ch = pvc_ch_m + length_m;
        if pvt_ch < total_length_m - CONTINUITY_POS_TOL_M {
            return Err(CivilError::InvalidAlignment(format!(
                "trailing vertical parabola ends at {pvt_ch} m before alignment length {total_length_m} m"
            )));
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::f64::consts::FRAC_PI_2;

    use aecr_cost::{BoqCompiler, MeasureUnit, RateBook, RegionCode, measure_civil};
    use aecr_pig::{ElementGuid, NodeId};

    use super::{Alignment3D, HorizontalElement, TurnSign, VerticalElement, angular_diff_rad};
    use crate::error::CivilError;

    fn fresnel_series_origin_north(s: f64, end_curvature: f64, length_m: f64) -> [f64; 2] {
        let alpha = end_curvature / (2.0 * length_m);
        let mut east = 0.0;
        let mut north = 0.0;
        let mut fact_even = 1.0;
        for n in 0..24_usize {
            let sign = if n % 2 == 0 { 1.0 } else { -1.0 };
            if n > 0 {
                fact_even *= (2 * n - 1) as f64 * (2 * n) as f64;
            }
            let fact_odd = fact_even * (2 * n + 1) as f64;
            let n_term = sign * alpha.powi(2 * n as i32) * s.powi(4 * n as i32 + 1)
                / (fact_even * (4 * n + 1) as f64);
            let e_term = sign * alpha.powi(2 * n as i32 + 1) * s.powi(4 * n as i32 + 3)
                / (fact_odd * (4 * n + 3) as f64);
            north += n_term;
            east += e_term;
        }
        [east, north]
    }

    #[test]
    fn clothoid_matches_fresnel_power_series_to_sub_nanometer() -> Result<(), CivilError> {
        let len = 120.0;
        let k1 = 1.0 / 100.0;
        let spiral = HorizontalElement::ClothoidSpiral {
            start: [0.0, 0.0],
            azimuth_rad: 0.0,
            length_m: len,
            start_curvature: 0.0,
            end_curvature: k1,
        };
        for s in [25.0, 60.0, 120.0] {
            let (xy, az) = spiral.sample_local(s)?;
            let ref_xy = fresnel_series_origin_north(s, k1, len);
            assert!(
                (xy[0] - ref_xy[0]).abs() < 1e-12,
                "east error at s={s}: {}",
                (xy[0] - ref_xy[0]).abs()
            );
            assert!(
                (xy[1] - ref_xy[1]).abs() < 1e-12,
                "north error at s={s}: {}",
                (xy[1] - ref_xy[1]).abs()
            );
            let expected_az = 0.5 * k1 * s * s / len;
            assert!(angular_diff_rad(az, expected_az) < 1e-12);
        }
        Ok(())
    }

    #[test]
    fn alignment_3d_maintains_c1_continuity_parabola_and_class_r_takeoff() -> Result<(), CivilError>
    {
        // Tangent (100m North) -> Right Clothoid (60m, 0 -> 1/200) -> CircularArc (100m, R=200)
        // -> Exit Clothoid (60m, 1/200 -> 0) -> Trailing Tangent (80m).
        let h0 = HorizontalElement::Tangent {
            start: [1_000.0, 2_000.0],
            azimuth_rad: 0.0,
            length_m: 100.0,
        };
        let (p1, a1) = h0.end_pose()?;
        let h1 = HorizontalElement::ClothoidSpiral {
            start: p1,
            azimuth_rad: a1,
            length_m: 60.0,
            start_curvature: 0.0,
            end_curvature: 1.0 / 200.0,
        };
        let (p2, a2) = h1.end_pose()?;
        let h2 = HorizontalElement::CircularArc {
            start: p2,
            azimuth_rad: a2,
            radius_m: 200.0,
            length_m: 100.0,
            turn: TurnSign::Right,
        };
        let (p3, a3) = h2.end_pose()?;
        let h3 = HorizontalElement::ClothoidSpiral {
            start: p3,
            azimuth_rad: a3,
            length_m: 60.0,
            start_curvature: 1.0 / 200.0,
            end_curvature: 0.0,
        };
        let (p4, a4) = h3.end_pose()?;
        let h4 = HorizontalElement::Tangent {
            start: p4,
            azimuth_rad: a4,
            length_m: 80.0,
        };

        // Vertical: +4% grade (0..100m) -> Crest parabola (100..300m, +4% to -2%) -> -2% grade (300..400m).
        let v0 = VerticalElement::Grade {
            start_ch_m: 0.0,
            start_elev_m: 20.0,
            grade: 0.04,
        };
        let v1 = VerticalElement::VerticalParabola {
            pvc_ch_m: 100.0,
            pvc_elev_m: 24.0,
            length_m: 200.0,
            g1: 0.04,
            g2: -0.02,
        };
        let (pvt_ch, pvt_elev) = v1
            .pvt_ch_elev()
            .ok_or_else(|| CivilError::InvalidAlignment("missing PVT".to_owned()))?;
        let v2 = VerticalElement::Grade {
            start_ch_m: pvt_ch,
            start_elev_m: pvt_elev,
            grade: -0.02,
        };

        let align = Alignment3D::new(vec![h0, h1, h2, h3, h4], vec![v0, v1.clone(), v2])?;
        assert!((align.total_length_m() - 400.0).abs() < 1e-12);

        // Crest high point occurs at x = 0.04 * 200 / 0.06 = 133.333... m past PVC (ch = 233.333... m).
        let (crest_ch, crest_elev) = v1
            .turning_point()
            .ok_or_else(|| CivilError::InvalidAlignment("missing crest point".to_owned()))?;
        let s_crest = align.sample_at(crest_ch)?;
        assert!((s_crest.elev_m - crest_elev).abs() < 1e-10);
        assert!(s_crest.grade.abs() < 1e-12);

        // Check C1 continuity across the tangent -> spiral -> arc joins.
        let s_before = align.sample_at(160.0 - 1e-6)?;
        let s_at = align.sample_at(160.0)?;
        let s_after = align.sample_at(160.0 + 1e-6)?;
        let gap = ((s_at.east_m - s_before.east_m).powi(2)
            + (s_at.north_m - s_before.north_m).powi(2))
        .sqrt();
        assert!((gap - 1e-6).abs() < 1e-10);
        assert!(angular_diff_rad(s_at.azimuth_rad, s_after.azimuth_rad) < 1e-4);

        // Check CircularArc total turning angle = 60*0.5/200 + 100/200 + 60*0.5/200 = 0.80 rad.
        let s_end = align.sample_at(400.0)?;
        assert!(angular_diff_rad(s_end.azimuth_rad, 0.80) < 1e-10);
        assert!(s_end.azimuth_rad < FRAC_PI_2);

        // Feed RoadCorridorTakeoff into Civil Class R BOQ compiler.
        let input = align.to_road_corridor_cost_input(
            "road-main-acwc",
            "ISO-CIV-R-ACWC",
            MeasureUnit::M2,
            7.3,
            0.05,
            Some(NodeId(42)),
            Some(ElementGuid::from_seed(b"road-main-acwc")),
        )?;
        let measured = measure_civil(&input)?;
        assert!((measured.qty - 400.0 * 7.3).abs() < 1e-6);

        let book = RateBook::builtin_pack("iso/generic")?;
        let boq = BoqCompiler::new(book, RegionCode::default_region())
            .compile("Highway Pkg", &[input])?;
        assert_eq!(boq.lines.len(), 1);
        assert_eq!(boq.lines[0].rate_code, "ISO-CIV-R-ACWC");
        assert_eq!(boq.lines[0].amount_minor, 7_592_000);
        assert_eq!(boq.total_minor, 7_592_000);
        Ok(())
    }
}
