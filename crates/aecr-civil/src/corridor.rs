//! Parametric corridor assembly sweeping, superelevation, daylighting, and end-area quantities.

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::alignment::{Alignment3D, HorizontalAlignment, VerticalProfile};
use crate::error::CivilError;
use crate::tin::{TinSurface, orient2d};

const AREA_EPS: f64 = 1e-12;
const CURB_FACE_BATTER_M: f64 = 0.005;
const DAYLIGHT_MIN_OFFSET_M: f64 = 0.01;

/// Parametric cross-section component placed on the left or right side of a corridor centerline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Subassembly {
    /// Travel lane or paved shoulder with cross slope and structural pavement depth.
    Lane {
        /// Horizontal lane width in meters (`m`, strictly positive).
        width_m: f64,
        /// Default cross slope `dz/dx` moving outward from centerline (e.g. `-0.02` for -2% crown).
        default_slope: f64,
        /// Structural pavement thickness in meters (`m`, non-negative).
        pavement_depth_m: f64,
        /// Whether superelevation from [`SuperelevationSchedule`] overrides `default_slope`.
        superelevate: bool,
    },
    /// Integral curb and gutter section.
    CurbAndGutter {
        /// Gutter pan horizontal width in meters (`m`, strictly positive).
        gutter_width_m: f64,
        /// Gutter cross slope `dz/dx` moving outward from centerline.
        gutter_slope: f64,
        /// Vertical curb reveal height in meters (`m`, strictly positive).
        curb_height_m: f64,
        /// Top curb horizontal width in meters (`m`, strictly positive).
        curb_width_m: f64,
    },
    /// Pedestrian sidewalk strip with cross slope and slab thickness.
    Sidewalk {
        /// Horizontal sidewalk width in meters (`m`, strictly positive).
        width_m: f64,
        /// Cross slope `dz/dx` moving outward from centerline.
        cross_slope: f64,
        /// Structural concrete slab thickness in meters (`m`, non-negative).
        depth_m: f64,
    },
    /// Trapezoidal roadside drainage ditch.
    Ditch {
        /// Foreslope horizontal-to-vertical ratio (`H:1V`, strictly positive).
        foreslope_h_to_v: f64,
        /// Ditch invert depth below hinge point in meters (`m`, strictly positive).
        depth_m: f64,
        /// Flat ditch bottom width in meters (`m`, non-negative).
        bottom_width_m: f64,
        /// Backslope horizontal-to-vertical ratio (`H:1V`, strictly positive).
        backslope_h_to_v: f64,
    },
    /// Cut/fill batter slope that daylights to an existing ground [`TinSurface`].
    DaylightSlope {
        /// Cut batter horizontal-to-vertical ratio (`H:1V`, strictly positive).
        cut_slope_h_to_v: f64,
        /// Fill batter horizontal-to-vertical ratio (`H:1V`, strictly positive).
        fill_slope_h_to_v: f64,
        /// Maximum horizontal daylight search distance in meters (`m`, strictly positive).
        max_width_m: f64,
    },
}

impl Subassembly {
    /// Validates geometric parameters of this subassembly.
    pub fn validate(&self) -> Result<(), CivilError> {
        match *self {
            Self::Lane {
                width_m,
                default_slope,
                pavement_depth_m,
                ..
            } => {
                if !width_m.is_finite()
                    || width_m <= 0.0
                    || !default_slope.is_finite()
                    || !pavement_depth_m.is_finite()
                    || pavement_depth_m < 0.0
                {
                    return Err(CivilError::InvalidCorridor(
                        "lane requires positive width_m, finite default_slope, and non-negative pavement_depth_m"
                            .to_owned(),
                    ));
                }
            }
            Self::CurbAndGutter {
                gutter_width_m,
                gutter_slope,
                curb_height_m,
                curb_width_m,
            } => {
                if !gutter_width_m.is_finite()
                    || gutter_width_m <= 0.0
                    || !gutter_slope.is_finite()
                    || !curb_height_m.is_finite()
                    || curb_height_m <= 0.0
                    || !curb_width_m.is_finite()
                    || curb_width_m <= 0.0
                {
                    return Err(CivilError::InvalidCorridor(
                        "curb_and_gutter requires positive gutter/curb dimensions and finite slope"
                            .to_owned(),
                    ));
                }
            }
            Self::Sidewalk {
                width_m,
                cross_slope,
                depth_m,
            } => {
                if !width_m.is_finite()
                    || width_m <= 0.0
                    || !cross_slope.is_finite()
                    || !depth_m.is_finite()
                    || depth_m < 0.0
                {
                    return Err(CivilError::InvalidCorridor(
                        "sidewalk requires positive width_m, finite cross_slope, and non-negative depth_m"
                            .to_owned(),
                    ));
                }
            }
            Self::Ditch {
                foreslope_h_to_v,
                depth_m,
                bottom_width_m,
                backslope_h_to_v,
            } => {
                if !foreslope_h_to_v.is_finite()
                    || foreslope_h_to_v <= 0.0
                    || !depth_m.is_finite()
                    || depth_m <= 0.0
                    || !bottom_width_m.is_finite()
                    || bottom_width_m < 0.0
                    || !backslope_h_to_v.is_finite()
                    || backslope_h_to_v <= 0.0
                {
                    return Err(CivilError::InvalidCorridor(
                        "ditch requires positive slopes/depth and non-negative bottom_width_m"
                            .to_owned(),
                    ));
                }
            }
            Self::DaylightSlope {
                cut_slope_h_to_v,
                fill_slope_h_to_v,
                max_width_m,
            } => {
                if !cut_slope_h_to_v.is_finite()
                    || cut_slope_h_to_v <= 0.0
                    || !fill_slope_h_to_v.is_finite()
                    || fill_slope_h_to_v <= 0.0
                    || !max_width_m.is_finite()
                    || max_width_m <= 0.0
                {
                    return Err(CivilError::InvalidCorridor(
                        "daylight_slope requires positive cut_slope_h_to_v, fill_slope_h_to_v, and max_width_m"
                            .to_owned(),
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Cross-section assembly composed of ordered left and right [`Subassembly`] chains.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Assembly {
    /// Human-readable assembly name (e.g. `"TwoLaneUrban"`).
    pub name: String,
    /// Left-side subassemblies ordered from centerline outward.
    pub left: Vec<Subassembly>,
    /// Right-side subassemblies ordered from centerline outward.
    pub right: Vec<Subassembly>,
}

impl Assembly {
    /// Validates that the assembly has at least one subassembly and all components are valid.
    pub fn validate(&self) -> Result<(), CivilError> {
        if self.left.is_empty() && self.right.is_empty() {
            return Err(CivilError::InvalidCorridor(
                "assembly requires at least one left or right subassembly".to_owned(),
            ));
        }
        for sub in &self.left {
            sub.validate()?;
        }
        for sub in &self.right {
            sub.validate()?;
        }
        Ok(())
    }
}

/// Superelevation control station specifying left and right cross slopes at a chainage.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SuperelevationStation {
    /// Station chainage in meters (`m`).
    pub chainage_m: f64,
    /// Left-side cross slope `dz/dx` moving outward from centerline (e.g. `+0.04` for +4% high side).
    pub left_slope: f64,
    /// Right-side cross slope `dz/dx` moving outward from centerline (e.g. `-0.04` for -4% low side).
    pub right_slope: f64,
}

/// Piecewise-linear superelevation transition schedule along a corridor alignment.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SuperelevationSchedule {
    /// Ordered superelevation control stations (strictly increasing `chainage_m`).
    pub stations: Vec<SuperelevationStation>,
}

impl SuperelevationSchedule {
    /// Validates station finiteness and strictly increasing chainage order.
    pub fn validate(&self) -> Result<(), CivilError> {
        let mut prev_ch: Option<f64> = None;
        for st in &self.stations {
            if !st.chainage_m.is_finite()
                || !st.left_slope.is_finite()
                || !st.right_slope.is_finite()
            {
                return Err(CivilError::InvalidCorridor(
                    "superelevation station requires finite chainage and slopes".to_owned(),
                ));
            }
            if let Some(prev) = prev_ch
                && st.chainage_m <= prev
            {
                return Err(CivilError::InvalidCorridor(format!(
                    "superelevation stations must have strictly increasing chainage ({prev} >= {})",
                    st.chainage_m
                )));
            }
            prev_ch = Some(st.chainage_m);
        }
        Ok(())
    }

    /// Interpolates `(left_slope, right_slope)` at `chainage_m`, returning `None` if schedule is empty.
    pub fn slope_at(&self, chainage_m: f64) -> Option<(f64, f64)> {
        let first = self.stations.first()?;
        if self.stations.len() == 1 || chainage_m <= first.chainage_m {
            return Some((first.left_slope, first.right_slope));
        }
        let last = self.stations.last()?;
        if chainage_m >= last.chainage_m {
            return Some((last.left_slope, last.right_slope));
        }
        let idx = self
            .stations
            .partition_point(|st| st.chainage_m < chainage_m);
        let a = self.stations[idx - 1];
        let b = self.stations[idx];
        if (chainage_m - b.chainage_m).abs() <= 1e-12 {
            return Some((b.left_slope, b.right_slope));
        }
        let t = (chainage_m - a.chainage_m) / (b.chainage_m - a.chainage_m);
        Some((
            a.left_slope + t * (b.left_slope - a.left_slope),
            a.right_slope + t * (b.right_slope - a.right_slope),
        ))
    }
}

/// Input specification for sweeping a parametric corridor along an alignment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CorridorSpec {
    /// Cross-section assembly to sweep along the alignment.
    pub assembly: Assembly,
    /// Station sampling interval in meters (`m`, strictly positive).
    pub station_interval_m: f64,
    /// Optional start chainage in meters (`m`, defaults to `0.0`).
    pub start_chainage_m: Option<f64>,
    /// Optional end chainage in meters (`m`, defaults to `alignment.total_length_m()`).
    pub end_chainage_m: Option<f64>,
    /// Superelevation transition schedule applied to superelevated lanes.
    pub superelevation: SuperelevationSchedule,
}

/// Evaluated 3D cross-section at a single corridor station.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CorridorSection {
    /// Station chainage in meters (`m`).
    pub chainage_m: f64,
    /// World `[east, north, elev]` centerline coordinate in meters (`m`).
    pub centerline: [f64; 3],
    /// Forward horizontal azimuth clockwise from North in radians.
    pub azimuth_rad: f64,
    /// Applied superelevation slope on the left side, if scheduled.
    pub left_slope_applied: Option<f64>,
    /// Applied superelevation slope on the right side, if scheduled.
    pub right_slope_applied: Option<f64>,
    /// Signed lateral offsets from centerline in meters (`< 0` left, `0` center, `> 0` right).
    pub offsets_m: Vec<f64>,
    /// World `[east, north, elev]` cross-section vertices ordered left-to-right.
    pub points_3d: Vec<[f64; 3]>,
    /// Cross-sectional excavation (cut) area against existing ground (`m2`).
    pub cut_area_m2: f64,
    /// Cross-sectional embankment (fill) area against existing ground (`m2`).
    pub fill_area_m2: f64,
    /// Cross-sectional pavement and sidewalk structural layer area (`m2`).
    pub pavement_area_m2: f64,
}

/// Output of [`CorridorEngine::sweep`] containing cross-sections, proposed TIN, and quantities.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CorridorResult {
    /// Ordered cross-sections swept along the corridor.
    pub sections: Vec<CorridorSection>,
    /// Triangulated proposed corridor surface mesh.
    pub surface: TinSurface,
    /// Total excavation (cut) volume via average end-area method (`m3`).
    pub cut_volume_m3: f64,
    /// Total embankment (fill) volume via average end-area method (`m3`).
    pub fill_volume_m3: f64,
    /// Net earthwork balance (`cut_volume_m3 - fill_volume_m3`, `m3`).
    pub net_volume_m3: f64,
    /// Total structural pavement and sidewalk layer volume via average end-area method (`m3`).
    pub pavement_volume_m3: f64,
    /// Swept corridor length from first to last station in meters (`m`).
    pub total_length_m: f64,
}

/// Parametric corridor sweep engine.
pub struct CorridorEngine;

impl CorridorEngine {
    /// Sweeps `spec.assembly` along `alignment` and `profile`, optionally daylighting to `existing_ground`.
    pub fn sweep(
        alignment: &HorizontalAlignment,
        profile: &VerticalProfile,
        spec: &CorridorSpec,
        existing_ground: Option<&TinSurface>,
    ) -> Result<CorridorResult, CivilError> {
        spec.assembly.validate()?;
        spec.superelevation.validate()?;
        if !spec.station_interval_m.is_finite() || spec.station_interval_m <= 0.0 {
            return Err(CivilError::InvalidCorridor(format!(
                "station_interval_m must be finite and positive (got {})",
                spec.station_interval_m
            )));
        }

        let total_len = alignment.total_length_m();
        let start_ch = spec.start_chainage_m.unwrap_or(0.0);
        let end_ch = spec.end_chainage_m.unwrap_or(total_len);
        if !start_ch.is_finite()
            || !end_ch.is_finite()
            || start_ch < 0.0
            || end_ch > total_len + 1e-9
            || end_ch <= start_ch
        {
            return Err(CivilError::InvalidCorridor(format!(
                "corridor station range [{start_ch}, {end_ch}] is invalid for alignment length {total_len}"
            )));
        }

        let stations = build_station_list(start_ch, end_ch, spec.station_interval_m);
        if stations.len() < 2 {
            return Err(CivilError::InvalidCorridor(
                "corridor sweep requires at least 2 stations".to_owned(),
            ));
        }

        // Pre-warm spatial index once before parallel station evaluation.
        if let Some(eg) = existing_ground {
            let _ = eg.spatial_index();
        }

        let sections: Vec<CorridorSection> = stations
            .par_iter()
            .map(|&ch| evaluate_section(alignment, profile, spec, existing_ground, ch))
            .collect::<Result<Vec<_>, _>>()?;

        let mut cut_volume_m3 = 0.0;
        let mut fill_volume_m3 = 0.0;
        let mut pavement_volume_m3 = 0.0;
        for pair in sections.windows(2) {
            let ds = pair[1].chainage_m - pair[0].chainage_m;
            cut_volume_m3 += 0.5 * (pair[0].cut_area_m2 + pair[1].cut_area_m2) * ds;
            fill_volume_m3 += 0.5 * (pair[0].fill_area_m2 + pair[1].fill_area_m2) * ds;
            pavement_volume_m3 += 0.5 * (pair[0].pavement_area_m2 + pair[1].pavement_area_m2) * ds;
        }

        let surface = build_corridor_tin(&sections)?;

        Ok(CorridorResult {
            sections,
            surface,
            cut_volume_m3,
            fill_volume_m3,
            net_volume_m3: cut_volume_m3 - fill_volume_m3,
            pavement_volume_m3,
            total_length_m: end_ch - start_ch,
        })
    }

    /// Convenience wrapper sweeping an [`Alignment3D`] directly.
    pub fn sweep_alignment3d(
        alignment: &Alignment3D,
        spec: &CorridorSpec,
        existing_ground: Option<&TinSurface>,
    ) -> Result<CorridorResult, CivilError> {
        let horiz = alignment.to_horizontal_alignment();
        let vert = alignment.to_vertical_profile();
        Self::sweep(&horiz, &vert, spec, existing_ground)
    }
}

fn build_station_list(start_ch: f64, end_ch: f64, interval_m: f64) -> Vec<f64> {
    let span = end_ch - start_ch;
    let steps = (span / interval_m).floor() as usize;
    let mut stations = Vec::with_capacity(steps + 2);
    for k in 0..=steps {
        let ch = start_ch + k as f64 * interval_m;
        if ch < end_ch - 1e-6 {
            stations.push(ch);
        }
    }
    stations.push(end_ch);
    stations
}

fn evaluate_section(
    alignment: &HorizontalAlignment,
    profile: &VerticalProfile,
    spec: &CorridorSpec,
    existing_ground: Option<&TinSurface>,
    chainage_m: f64,
) -> Result<CorridorSection, CivilError> {
    let ([east, north], azimuth_rad) = alignment.sample_at(chainage_m)?;
    let (elev, _grade) = profile.sample_at(chainage_m)?;
    let centerline = [east, north, elev];

    // Forward tangent is [sin(az), cos(az)]; right unit normal is [cos(az), -sin(az)].
    let right_normal = [azimuth_rad.cos(), -azimuth_rad.sin()];
    let left_normal = [-right_normal[0], -right_normal[1]];

    let super_slopes = spec.superelevation.slope_at(chainage_m);
    let left_super = super_slopes.map(|(l, _)| l);
    let right_super = super_slopes.map(|(_, r)| r);

    let (mut left_pts, left_pave) = evaluate_side(
        centerline,
        left_normal,
        -1.0,
        &spec.assembly.left,
        left_super,
        existing_ground,
    );
    let (right_pts, right_pave) = evaluate_side(
        centerline,
        right_normal,
        1.0,
        &spec.assembly.right,
        right_super,
        existing_ground,
    );

    // Order left-to-right: reversed left points, centerline, right points.
    left_pts.reverse();
    let total_pts = left_pts.len() + 1 + right_pts.len();
    let mut offsets_m = Vec::with_capacity(total_pts);
    let mut points_3d = Vec::with_capacity(total_pts);

    for (off, pt) in left_pts {
        offsets_m.push(off);
        points_3d.push(pt);
    }
    offsets_m.push(0.0);
    points_3d.push(centerline);
    for (off, pt) in right_pts {
        offsets_m.push(off);
        points_3d.push(pt);
    }

    let (cut_area_m2, fill_area_m2) = match existing_ground {
        Some(eg) => compute_section_cut_fill_areas(&offsets_m, &points_3d, eg),
        None => (0.0, 0.0),
    };

    Ok(CorridorSection {
        chainage_m,
        centerline,
        azimuth_rad,
        left_slope_applied: left_super,
        right_slope_applied: right_super,
        offsets_m,
        points_3d,
        cut_area_m2,
        fill_area_m2,
        pavement_area_m2: left_pave + right_pave,
    })
}

fn evaluate_side(
    centerline: [f64; 3],
    outward_normal: [f64; 2],
    offset_sign: f64,
    subassemblies: &[Subassembly],
    super_slope: Option<f64>,
    existing_ground: Option<&TinSurface>,
) -> (Vec<(f64, [f64; 3])>, f64) {
    let mut pts = Vec::with_capacity(subassemblies.len() * 2 + 2);
    let mut dist = 0.0_f64;
    let mut z = centerline[2];
    let mut pave_area = 0.0_f64;

    let push_pt = |pts: &mut Vec<(f64, [f64; 3])>, d: f64, elev: f64| {
        let world = [
            centerline[0] + d * outward_normal[0],
            centerline[1] + d * outward_normal[1],
            elev,
        ];
        pts.push((offset_sign * d, world));
    };

    for sub in subassemblies {
        match *sub {
            Subassembly::Lane {
                width_m,
                default_slope,
                pavement_depth_m,
                superelevate,
            } => {
                let slope = if superelevate {
                    super_slope.unwrap_or(default_slope)
                } else {
                    default_slope
                };
                dist += width_m;
                z += slope * width_m;
                pave_area += width_m * pavement_depth_m;
                push_pt(&mut pts, dist, z);
            }
            Subassembly::CurbAndGutter {
                gutter_width_m,
                gutter_slope,
                curb_height_m,
                curb_width_m,
            } => {
                dist += gutter_width_m;
                z += gutter_slope * gutter_width_m;
                push_pt(&mut pts, dist, z);

                // Small horizontal batter keeps curb-face triangles non-degenerate in XY.
                let face_dx = CURB_FACE_BATTER_M.min(0.1 * curb_width_m);
                dist += face_dx;
                z += curb_height_m;
                push_pt(&mut pts, dist, z);

                dist += (curb_width_m - face_dx).max(CURB_FACE_BATTER_M);
                push_pt(&mut pts, dist, z);
            }
            Subassembly::Sidewalk {
                width_m,
                cross_slope,
                depth_m,
            } => {
                dist += width_m;
                z += cross_slope * width_m;
                pave_area += width_m * depth_m;
                push_pt(&mut pts, dist, z);
            }
            Subassembly::Ditch {
                foreslope_h_to_v,
                depth_m,
                bottom_width_m,
                backslope_h_to_v,
            } => {
                dist += foreslope_h_to_v * depth_m;
                z -= depth_m;
                push_pt(&mut pts, dist, z);

                if bottom_width_m > 1e-6 {
                    dist += bottom_width_m;
                    push_pt(&mut pts, dist, z);
                }

                dist += backslope_h_to_v * depth_m;
                z += depth_m;
                push_pt(&mut pts, dist, z);
            }
            Subassembly::DaylightSlope {
                cut_slope_h_to_v,
                fill_slope_h_to_v,
                max_width_m,
            } => {
                let hinge_xy = [
                    centerline[0] + dist * outward_normal[0],
                    centerline[1] + dist * outward_normal[1],
                ];
                let (dl_dist, dl_z) = match existing_ground {
                    Some(eg) => solve_corridor_daylight(
                        eg,
                        hinge_xy,
                        outward_normal,
                        z,
                        cut_slope_h_to_v,
                        fill_slope_h_to_v,
                        max_width_m,
                    ),
                    None => (DAYLIGHT_MIN_OFFSET_M.min(max_width_m), z),
                };
                dist += dl_dist;
                z = dl_z;
                push_pt(&mut pts, dist, z);
            }
        }
    }

    (pts, pave_area)
}

fn solve_corridor_daylight(
    existing: &TinSurface,
    hinge_xy: [f64; 2],
    dir: [f64; 2],
    hinge_z: f64,
    cut_slope_h_to_v: f64,
    fill_slope_h_to_v: f64,
    max_width_m: f64,
) -> (f64, f64) {
    let Some(z_ext_0) = existing.sample_elevation(hinge_xy[0], hinge_xy[1]) else {
        return (DAYLIGHT_MIN_OFFSET_M.min(max_width_m), hinge_z);
    };
    let dz0 = z_ext_0 - hinge_z;
    if dz0.abs() <= 1e-6 {
        let d_min = DAYLIGHT_MIN_OFFSET_M.min(max_width_m);
        let z_min = existing
            .sample_elevation(hinge_xy[0] + d_min * dir[0], hinge_xy[1] + d_min * dir[1])
            .unwrap_or(hinge_z);
        return (d_min, z_min);
    }

    let is_cut = dz0 > 0.0;
    let slope_h = if is_cut {
        cut_slope_h_to_v
    } else {
        fill_slope_h_to_v
    };
    let eval_gap = |d: f64| -> Option<(f64, f64)> {
        let px = hinge_xy[0] + d * dir[0];
        let py = hinge_xy[1] + d * dir[1];
        let z_ext = existing.sample_elevation(px, py)?;
        let z_bat = if is_cut {
            hinge_z + d / slope_h
        } else {
            hinge_z - d / slope_h
        };
        let gap = if is_cut { z_ext - z_bat } else { z_bat - z_ext };
        Some((gap, z_ext))
    };

    let steps = 64usize;
    let step_d = max_width_m / steps as f64;
    let mut d_prev = 0.0;
    for k in 1..=steps {
        let d_curr = k as f64 * step_d;
        match eval_gap(d_curr) {
            Some((gap_curr, z_curr)) => {
                if gap_curr <= 0.0 {
                    let mut lo = d_prev;
                    let mut hi = d_curr;
                    for _ in 0..28 {
                        let mid = 0.5 * (lo + hi);
                        if let Some((g_mid, _)) = eval_gap(mid) {
                            if g_mid > 0.0 {
                                lo = mid;
                            } else {
                                hi = mid;
                            }
                        } else {
                            hi = mid;
                        }
                    }
                    let d_star = (0.5 * (lo + hi)).max(DAYLIGHT_MIN_OFFSET_M.min(max_width_m));
                    let z_star = existing
                        .sample_elevation(
                            hinge_xy[0] + d_star * dir[0],
                            hinge_xy[1] + d_star * dir[1],
                        )
                        .unwrap_or(z_curr);
                    return (d_star, z_star);
                }
                d_prev = d_curr;
            }
            None => {
                let d_clamped = d_prev.max(DAYLIGHT_MIN_OFFSET_M.min(max_width_m));
                let z_bat = if is_cut {
                    hinge_z + d_clamped / slope_h
                } else {
                    hinge_z - d_clamped / slope_h
                };
                return (d_clamped, z_bat);
            }
        }
    }

    let z_end = if is_cut {
        hinge_z + max_width_m / slope_h
    } else {
        hinge_z - max_width_m / slope_h
    };
    (max_width_m, z_end)
}

fn compute_section_cut_fill_areas(
    offsets_m: &[f64],
    points_3d: &[[f64; 3]],
    existing: &TinSurface,
) -> (f64, f64) {
    let mut cut = 0.0;
    let mut fill = 0.0;
    let n = offsets_m.len().min(points_3d.len());
    if n < 2 {
        return (0.0, 0.0);
    }

    let mut dzs = Vec::with_capacity(n);
    for pt in &points_3d[..n] {
        let dz = existing.sample_elevation(pt[0], pt[1]).map(|ze| pt[2] - ze);
        dzs.push(dz);
    }

    for i in 0..(n - 1) {
        let (Some(dz0), Some(dz1)) = (dzs[i], dzs[i + 1]) else {
            continue;
        };
        let dx = (offsets_m[i + 1] - offsets_m[i]).abs();
        if dx <= 1e-12 {
            continue;
        }
        if dz0 >= 0.0 && dz1 >= 0.0 {
            fill += 0.5 * (dz0 + dz1) * dx;
        } else if dz0 <= 0.0 && dz1 <= 0.0 {
            cut += 0.5 * (-(dz0 + dz1)) * dx;
        } else {
            // Exact split at zero crossing along segment.
            let t = dz0 / (dz0 - dz1);
            let dx0 = dx * t;
            let dx1 = dx - dx0;
            if dz0 > 0.0 {
                fill += 0.5 * dz0 * dx0;
                cut += 0.5 * (-dz1) * dx1;
            } else {
                cut += 0.5 * (-dz0) * dx0;
                fill += 0.5 * dz1 * dx1;
            }
        }
    }

    (cut, fill)
}

fn build_corridor_tin(sections: &[CorridorSection]) -> Result<TinSurface, CivilError> {
    let n_sec = sections.len();
    let pts_per_sec = sections.first().map(|s| s.points_3d.len()).unwrap_or(0);
    if n_sec < 2 || pts_per_sec < 2 {
        return Err(CivilError::InvalidCorridor(
            "corridor TIN requires at least 2 sections with at least 2 vertices each".to_owned(),
        ));
    }

    let mut vertices = Vec::with_capacity(n_sec * pts_per_sec);
    for sec in sections {
        if sec.points_3d.len() != pts_per_sec {
            return Err(CivilError::InvalidCorridor(
                "inconsistent vertex count across corridor sections".to_owned(),
            ));
        }
        vertices.extend_from_slice(&sec.points_3d);
    }

    let mut triangles = Vec::with_capacity((n_sec - 1) * (pts_per_sec - 1) * 2);
    for s in 0..(n_sec - 1) {
        let row0 = s * pts_per_sec;
        let row1 = (s + 1) * pts_per_sec;
        for j in 0..(pts_per_sec - 1) {
            let v00 = row0 + j;
            let v01 = row0 + j + 1;
            let v10 = row1 + j;
            let v11 = row1 + j + 1;

            push_valid_ccw_triangle(&vertices, &mut triangles, v00, v01, v11);
            push_valid_ccw_triangle(&vertices, &mut triangles, v00, v11, v10);
        }
    }

    TinSurface::from_mesh(vertices, triangles)
}

#[inline]
fn push_valid_ccw_triangle(
    vertices: &[[f64; 3]],
    triangles: &mut Vec<[usize; 3]>,
    i0: usize,
    i1: usize,
    i2: usize,
) {
    let p0 = [vertices[i0][0], vertices[i0][1]];
    let p1 = [vertices[i1][0], vertices[i1][1]];
    let p2 = [vertices[i2][0], vertices[i2][1]];
    let s2 = orient2d(p0, p1, p2);
    if s2.abs() > AREA_EPS {
        if s2 > 0.0 {
            triangles.push([i0, i1, i2]);
        } else {
            triangles.push([i0, i2, i1]);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::f64::consts::FRAC_PI_2;
    use std::time::Instant;

    use super::{
        Assembly, CorridorEngine, CorridorSpec, Subassembly, SuperelevationSchedule,
        SuperelevationStation,
    };
    use crate::alignment::{
        HorizontalAlignment, HorizontalElement, TurnSign, VerticalElement, VerticalProfile,
    };
    use crate::error::CivilError;
    use crate::tin::TinSurface;

    fn standard_road_assembly() -> Assembly {
        let half = vec![
            Subassembly::Lane {
                width_m: 3.6,
                default_slope: -0.02,
                pavement_depth_m: 0.25,
                superelevate: true,
            },
            Subassembly::CurbAndGutter {
                gutter_width_m: 0.45,
                gutter_slope: -0.04,
                curb_height_m: 0.15,
                curb_width_m: 0.15,
            },
            Subassembly::Sidewalk {
                width_m: 1.5,
                cross_slope: 0.02,
                depth_m: 0.12,
            },
            Subassembly::DaylightSlope {
                cut_slope_h_to_v: 1.5,
                fill_slope_h_to_v: 2.0,
                max_width_m: 30.0,
            },
        ];
        Assembly {
            name: "TwoLaneUrban".to_owned(),
            left: half.clone(),
            right: half,
        }
    }

    #[test]
    fn corridor_sweep_computes_superelevation_daylight_and_end_area_volumes()
    -> Result<(), CivilError> {
        let horiz = HorizontalAlignment::new(vec![HorizontalElement::Tangent {
            start: [0.0, 0.0],
            azimuth_rad: FRAC_PI_2, // Due East (+X)
            length_m: 200.0,
        }])?;
        let vert = VerticalProfile::new(vec![VerticalElement::Grade {
            start_ch_m: 0.0,
            start_elev_m: 12.0,
            grade: 0.0,
        }])?;

        // Flat existing ground at z = 10.0 m -> 2.0 m fill everywhere along corridor.
        let existing = TinSurface::from_mesh(
            vec![
                [-50.0, -50.0, 10.0],
                [250.0, -50.0, 10.0],
                [250.0, 50.0, 10.0],
                [-50.0, 50.0, 10.0],
            ],
            vec![[0, 1, 2], [0, 2, 3]],
        )?;

        let spec = CorridorSpec {
            assembly: standard_road_assembly(),
            station_interval_m: 20.0,
            start_chainage_m: None,
            end_chainage_m: None,
            superelevation: SuperelevationSchedule {
                stations: vec![
                    SuperelevationStation {
                        chainage_m: 0.0,
                        left_slope: -0.02,
                        right_slope: -0.02,
                    },
                    SuperelevationStation {
                        chainage_m: 100.0,
                        left_slope: 0.04,
                        right_slope: -0.04,
                    },
                    SuperelevationStation {
                        chainage_m: 200.0,
                        left_slope: -0.02,
                        right_slope: -0.02,
                    },
                ],
            },
        };

        let result = CorridorEngine::sweep(&horiz, &vert, &spec, Some(&existing))?;
        assert_eq!(result.sections.len(), 11);
        assert!((result.total_length_m - 200.0).abs() < 1e-9);
        assert!(result.cut_volume_m3 < 1e-6);
        assert!(result.fill_volume_m3 > 4_000.0);

        // Pavement volume: 2 * (3.6 * 0.25 + 1.5 * 0.12) * 200 = 2 * (0.90 + 0.18) * 200 = 432.0 m3.
        assert!(
            (result.pavement_volume_m3 - 432.0).abs() < 1e-9,
            "expected 432.0 m3 pavement, got {}",
            result.pavement_volume_m3
        );

        // Check superelevation at mid-station ch = 100 m.
        let mid = &result.sections[5];
        let left_sl = mid.left_slope_applied.ok_or_else(|| {
            CivilError::InvalidCorridor("expected left superelevation slope".to_owned())
        })?;
        let right_sl = mid.right_slope_applied.ok_or_else(|| {
            CivilError::InvalidCorridor("expected right superelevation slope".to_owned())
        })?;
        assert!((left_sl - 0.04).abs() < 1e-12);
        assert!((right_sl + 0.04).abs() < 1e-12);
        // Daylight endpoints must tie onto z = 10.0 m existing ground.
        let left_dl = mid.points_3d[0];
        let right_dl = mid.points_3d[mid.points_3d.len() - 1];
        assert!((left_dl[2] - 10.0).abs() < 1e-5);
        assert!((right_dl[2] - 10.0).abs() < 1e-5);
        Ok(())
    }

    #[test]
    fn corridor_10km_at_10m_spacing_sweeps_under_500ms() -> Result<(), CivilError> {
        let t1 = HorizontalElement::Tangent {
            start: [0.0, 0.0],
            azimuth_rad: FRAC_PI_2,
            length_m: 4_000.0,
        };
        let (p1, az1) = t1.end_pose()?;
        let arc = HorizontalElement::CircularArc {
            start: p1,
            azimuth_rad: az1,
            radius_m: 2_000.0,
            length_m: 2_000.0,
            turn: TurnSign::Left,
        };
        let (p2, az2) = arc.end_pose()?;
        let t2 = HorizontalElement::Tangent {
            start: p2,
            azimuth_rad: az2,
            length_m: 4_000.0,
        };
        let horiz = HorizontalAlignment::new(vec![t1, arc, t2])?;
        assert!((horiz.total_length_m() - 10_000.0).abs() < 1e-6);

        let vert = VerticalProfile::new(vec![
            VerticalElement::Grade {
                start_ch_m: 0.0,
                start_elev_m: 50.0,
                grade: 0.01,
            },
            VerticalElement::VerticalParabola {
                pvc_ch_m: 4_500.0,
                pvc_elev_m: 95.0,
                length_m: 1_000.0,
                g1: 0.01,
                g2: -0.01,
            },
            VerticalElement::Grade {
                start_ch_m: 5_500.0,
                start_elev_m: 95.0,
                grade: -0.01,
            },
        ])?;

        // Build a large existing ground TIN covering the full 10 km corridor.
        let existing = TinSurface::from_mesh(
            vec![
                [-500.0, -500.0, 48.0],
                [12_000.0, -500.0, 48.0],
                [12_000.0, 6_000.0, 96.0],
                [-500.0, 6_000.0, 96.0],
            ],
            vec![[0, 1, 2], [0, 2, 3]],
        )?;

        let spec = CorridorSpec {
            assembly: standard_road_assembly(),
            station_interval_m: 10.0,
            start_chainage_m: None,
            end_chainage_m: None,
            superelevation: SuperelevationSchedule::default(),
        };

        let start = Instant::now();
        let result = CorridorEngine::sweep(&horiz, &vert, &spec, Some(&existing))?;
        let elapsed_ms = start.elapsed().as_secs_f64() * 1e3;

        assert_eq!(result.sections.len(), 1_001);
        assert!(result.surface.triangles.len() >= 10_000);
        assert!(
            elapsed_ms < 500.0,
            "10 km corridor sweep took {elapsed_ms:.2} ms (limit 500 ms)"
        );
        Ok(())
    }
}
