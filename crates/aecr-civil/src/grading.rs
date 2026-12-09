//! 3D feature lines, site grading to surface/elevation/distance, and cut-fill balancing.

use serde::{Deserialize, Serialize};
use solvr::optimize::bisect_predicate;

use crate::earthworks::{EarthworkSummary, compute_cut_fill_tin};
use crate::error::CivilError;
use crate::tin::{TinSurface, barycentric_2d, orient2d};

/// Bisection steps used to refine the batter daylight distance.
const DAYLIGHT_BISECT_ITERATIONS: usize = 48;

const DUP_XY_EPS: f64 = 1e-9;
const AREA_EPS: f64 = 1e-12;

/// 3D civil grading feature line composed of ordered `[x, y, z]` vertices.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeatureLine3D {
    /// Ordered 3D vertices `[x, y, z]` in meters (`m`).
    vertices: Vec<[f64; 3]>,
    /// Whether the final vertex connects back to the first vertex to form a closed loop.
    closed: bool,
}

impl FeatureLine3D {
    /// Constructs and validates a [`FeatureLine3D`] from 3D vertices.
    pub fn new(vertices: Vec<[f64; 3]>, closed: bool) -> Result<Self, CivilError> {
        let min_verts = if closed { 3 } else { 2 };
        if vertices.len() < min_verts {
            return Err(CivilError::InvalidGrading(format!(
                "feature line requires at least {min_verts} vertices (got {})",
                vertices.len()
            )));
        }
        for (i, v) in vertices.iter().enumerate() {
            if !v[0].is_finite() || !v[1].is_finite() || !v[2].is_finite() {
                return Err(CivilError::InvalidGrading(format!(
                    "feature line vertex {i} has non-finite coordinate: {v:?}"
                )));
            }
        }
        let seg_count = if closed {
            vertices.len()
        } else {
            vertices.len() - 1
        };
        for i in 0..seg_count {
            let a = vertices[i];
            let b = vertices[(i + 1) % vertices.len()];
            let d2 = (b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2);
            if d2 <= DUP_XY_EPS * DUP_XY_EPS {
                return Err(CivilError::InvalidGrading(format!(
                    "feature line segment {i} has zero horizontal length"
                )));
            }
        }
        Ok(Self { vertices, closed })
    }

    /// Returns the ordered 3D vertices `[x, y, z]`.
    #[inline]
    pub fn vertices(&self) -> &[[f64; 3]] {
        &self.vertices
    }

    /// Returns `true` when this feature line forms a closed loop.
    #[inline]
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Returns the cumulative 2D horizontal station (`m`) at each vertex (plus closing station if closed).
    pub fn stations_m(&self) -> Vec<f64> {
        let n = self.vertices.len();
        let mut stations = Vec::with_capacity(if self.closed { n + 1 } else { n });
        let mut acc = 0.0;
        stations.push(0.0);
        let seg_count = if self.closed { n } else { n - 1 };
        for i in 0..seg_count {
            let a = self.vertices[i];
            let b = self.vertices[(i + 1) % n];
            acc += ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt();
            stations.push(acc);
        }
        stations
    }

    /// Returns the total 2D horizontal length of the feature line in meters (`m`).
    pub fn total_length_m(&self) -> f64 {
        self.stations_m().last().copied().unwrap_or(0.0)
    }

    /// Returns the longitudinal grade `dz/ds` (`m/m`) of segment `segment_idx`, if in bounds.
    pub fn grade_of_segment(&self, segment_idx: usize) -> Option<f64> {
        let n = self.vertices.len();
        let seg_count = if self.closed { n } else { n.saturating_sub(1) };
        if segment_idx >= seg_count {
            return None;
        }
        let a = self.vertices[segment_idx];
        let b = self.vertices[(segment_idx + 1) % n];
        let ds = ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt();
        if ds <= DUP_XY_EPS {
            None
        } else {
            Some((b[2] - a[2]) / ds)
        }
    }

    /// Evaluates `([x, y, z], grade)` at horizontal station `station_m` in `[0, total_length_m]`.
    pub fn sample_at_station(&self, station_m: f64) -> Result<([f64; 3], f64), CivilError> {
        let stations = self.stations_m();
        let total = stations.last().copied().unwrap_or(0.0);
        if !station_m.is_finite() || station_m < -1e-9 || station_m > total + 1e-9 {
            return Err(CivilError::InvalidGrading(format!(
                "station {station_m} m is outside [0, {total}]"
            )));
        }
        let s = station_m.clamp(0.0, total);
        let n = self.vertices.len();
        let seg_count = stations.len() - 1;
        let idx = stations
            .partition_point(|&st| st < s)
            .saturating_sub(1)
            .min(seg_count - 1);
        let s0 = stations[idx];
        let s1 = stations[idx + 1];
        let ds = (s1 - s0).max(DUP_XY_EPS);
        let t = ((s - s0) / ds).clamp(0.0, 1.0);

        let a = self.vertices[idx % n];
        let b = self.vertices[(idx + 1) % n];
        let pt = [
            a[0] + t * (b[0] - a[0]),
            a[1] + t * (b[1] - a[1]),
            a[2] + t * (b[2] - a[2]),
        ];
        let grade = (b[2] - a[2]) / ds;
        Ok((pt, grade))
    }

    /// Updates the elevation `z` of vertex `idx` in place.
    pub fn set_vertex_elevation(&mut self, idx: usize, elev_m: f64) -> Result<(), CivilError> {
        if !elev_m.is_finite() {
            return Err(CivilError::InvalidGrading(
                "vertex elevation must be finite".to_owned(),
            ));
        }
        let len = self.vertices.len();
        let v = self.vertices.get_mut(idx).ok_or_else(|| {
            CivilError::InvalidGrading(format!(
                "vertex index {idx} out of bounds for {len} vertices"
            ))
        })?;
        v[2] = elev_m;
        Ok(())
    }

    /// Shifts all vertex elevations vertically by `delta_z_m` in place.
    pub fn shift_elevation(&mut self, delta_z_m: f64) -> Result<(), CivilError> {
        if !delta_z_m.is_finite() {
            return Err(CivilError::InvalidGrading(
                "elevation shift must be finite".to_owned(),
            ));
        }
        for v in &mut self.vertices {
            v[2] += delta_z_m;
        }
        Ok(())
    }

    /// Returns a cloned feature line with all vertex elevations shifted by `delta_z_m`.
    pub fn with_elevation_shift(&self, delta_z_m: f64) -> Result<Self, CivilError> {
        let mut cloned = self.clone();
        cloned.shift_elevation(delta_z_m)?;
        Ok(cloned)
    }
}

/// Projection termination mode for site grading from a [`FeatureLine3D`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GradingTarget {
    /// Project cut/fill batter slopes until intersecting the existing ground surface.
    ToSurface,
    /// Project cut/fill batter slopes until reaching a fixed target elevation in meters (`m`).
    ToElevation(f64),
    /// Project cut/fill batter slopes for a fixed horizontal distance in meters (`m`).
    ToDistance(f64),
}

/// Lateral side to project grading slopes from a [`FeatureLine3D`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GradingSide {
    /// Outward from a closed feature line polygon (defaults to right side for open lines).
    #[default]
    Outward,
    /// Left of forward vertex progression.
    Left,
    /// Right of forward vertex progression.
    Right,
}

/// Specification controlling batter slopes, target criteria, and daylight sampling density.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GradingSpec {
    /// Grading projection target mode.
    pub target: GradingTarget,
    /// Cut batter horizontal-to-vertical ratio (`H:1V`, strictly positive).
    pub cut_slope_h_to_v: f64,
    /// Fill batter horizontal-to-vertical ratio (`H:1V`, strictly positive).
    pub fill_slope_h_to_v: f64,
    /// Maximum sampling interval along the feature line for daylight rays (`m`, strictly positive).
    pub daylight_interval_m: f64,
    /// Lateral side to project grading slopes.
    #[serde(default)]
    pub side: GradingSide,
}

impl GradingSpec {
    /// Validates slope ratios, sampling interval, and target parameters.
    pub fn validate(&self) -> Result<(), CivilError> {
        if !self.cut_slope_h_to_v.is_finite() || self.cut_slope_h_to_v <= 0.0 {
            return Err(CivilError::InvalidGrading(format!(
                "cut_slope_h_to_v must be finite and positive (got {})",
                self.cut_slope_h_to_v
            )));
        }
        if !self.fill_slope_h_to_v.is_finite() || self.fill_slope_h_to_v <= 0.0 {
            return Err(CivilError::InvalidGrading(format!(
                "fill_slope_h_to_v must be finite and positive (got {})",
                self.fill_slope_h_to_v
            )));
        }
        if !self.daylight_interval_m.is_finite() || self.daylight_interval_m <= 0.0 {
            return Err(CivilError::InvalidGrading(format!(
                "daylight_interval_m must be finite and positive (got {})",
                self.daylight_interval_m
            )));
        }
        match self.target {
            GradingTarget::ToSurface => {}
            GradingTarget::ToElevation(z) => {
                if !z.is_finite() {
                    return Err(CivilError::InvalidGrading(
                        "ToElevation target must be finite".to_owned(),
                    ));
                }
            }
            GradingTarget::ToDistance(d) => {
                if !d.is_finite() || d <= 0.0 {
                    return Err(CivilError::InvalidGrading(format!(
                        "ToDistance target must be finite and positive (got {d})"
                    )));
                }
            }
        }
        Ok(())
    }
}

/// Output of [`GradingEngine`] containing the daylight polyline, graded TIN, and earthworks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GradingResult {
    /// 3D daylight (toe/top-of-slope) polyline vertices `[x, y, z]` in meters (`m`).
    pub daylight_polyline: Vec<[f64; 3]>,
    /// Proposed graded TIN covering the pad interior (when closed) and batter slopes.
    pub graded_tin: TinSurface,
    /// Cut, fill, net earthwork volumes and graded overlap area against existing ground.
    pub earthwork: EarthworkSummary,
    /// Vertical elevation shift (`m`) applied to the input feature line (`0.0` for direct grading).
    pub applied_elevation_shift_m: f64,
}

/// Site grading and cut-fill earthwork balancing engine.
pub struct GradingEngine;

impl GradingEngine {
    /// Grades `feature_line` according to `spec` against `existing_ground`, returning the
    /// daylight polyline, proposed graded TIN, and exact TIN-to-TIN cut/fill earthworks.
    pub fn grade_to_surface(
        feature_line: &FeatureLine3D,
        spec: &GradingSpec,
        existing_ground: &TinSurface,
    ) -> Result<GradingResult, CivilError> {
        spec.validate()?;
        let densified = densify_feature_line(feature_line, spec.daylight_interval_m);
        let normals = compute_projection_normals(&densified, feature_line.closed, spec.side)?;

        let mut daylight_polyline = Vec::with_capacity(densified.len());
        for (&pt, &dir) in densified.iter().zip(normals.iter()) {
            let dl = project_daylight_vertex(pt, dir, spec, existing_ground)?;
            daylight_polyline.push(dl);
        }

        let graded_tin = build_graded_tin(&densified, &daylight_polyline, feature_line.closed)?;
        let earthwork = compute_cut_fill_tin(existing_ground, &graded_tin)?;

        Ok(GradingResult {
            daylight_polyline,
            graded_tin,
            earthwork,
            applied_elevation_shift_m: 0.0,
        })
    }

    /// Balances cut and fill volumes to within `tolerance_m3` by bisecting the vertical elevation
    /// shift applied to `feature_line`.
    pub fn balance_cut_fill(
        feature_line: &FeatureLine3D,
        spec: &GradingSpec,
        existing_ground: &TinSurface,
        tolerance_m3: f64,
    ) -> Result<GradingResult, CivilError> {
        spec.validate()?;
        if !tolerance_m3.is_finite() || tolerance_m3 <= 0.0 {
            return Err(CivilError::InvalidGrading(format!(
                "tolerance_m3 must be finite and positive (got {tolerance_m3})"
            )));
        }

        let mut base = Self::grade_to_surface(feature_line, spec, existing_ground)?;
        if base.earthwork.net_m3.abs() <= tolerance_m3 {
            return Ok(base);
        }

        // Estimate existing ground range beneath the feature line to bracket cut > fill and fill > cut.
        let mut z_ext_min = f64::INFINITY;
        let mut z_ext_max = f64::NEG_INFINITY;
        let mut z_fl_min = f64::INFINITY;
        let mut z_fl_max = f64::NEG_INFINITY;
        for &v in &feature_line.vertices {
            let ze = existing_ground
                .sample_elevation(v[0], v[1])
                .ok_or_else(|| {
                    CivilError::InvalidGrading(format!(
                        "feature line vertex ({}, {}) lies outside existing ground TIN",
                        v[0], v[1]
                    ))
                })?;
            z_ext_min = z_ext_min.min(ze);
            z_ext_max = z_ext_max.max(ze);
            z_fl_min = z_fl_min.min(v[2]);
            z_fl_max = z_fl_max.max(v[2]);
        }

        let span = (z_ext_max - z_ext_min).max(1.0);
        let mut dz_lo = (z_ext_min - z_fl_max) - 0.5 * span;
        let mut dz_hi = (z_ext_max - z_fl_min) + 0.5 * span;

        let eval_shift = |dz: f64| -> Result<GradingResult, CivilError> {
            let shifted = feature_line.with_elevation_shift(dz)?;
            let mut res = Self::grade_to_surface(&shifted, spec, existing_ground)?;
            res.applied_elevation_shift_m = dz;
            Ok(res)
        };

        // Ensure bracket endpoints succeed and bracket net_m3 = 0 (net decreases as dz increases).
        let mut res_lo = eval_shift(dz_lo);
        for _ in 0..8 {
            if let Ok(ref r) = res_lo
                && r.earthwork.net_m3 >= 0.0
            {
                break;
            }
            dz_lo *= 0.5;
            res_lo = eval_shift(dz_lo);
        }
        let mut res_hi = eval_shift(dz_hi);
        for _ in 0..8 {
            if let Ok(ref r) = res_hi
                && r.earthwork.net_m3 <= 0.0
            {
                break;
            }
            dz_hi *= 0.5;
            res_hi = eval_shift(dz_hi);
        }

        let lo_ok = res_lo?;
        let hi_ok = res_hi?;
        if lo_ok.earthwork.net_m3 < 0.0 || hi_ok.earthwork.net_m3 > 0.0 {
            return Err(CivilError::InvalidGrading(format!(
                "unable to bracket zero net earthwork (net at dz={dz_lo:.3} is {:.3} m3; net at dz={dz_hi:.3} is {:.3} m3)",
                lo_ok.earthwork.net_m3, hi_ok.earthwork.net_m3
            )));
        }

        let mut best = if lo_ok.earthwork.net_m3.abs() < hi_ok.earthwork.net_m3.abs() {
            lo_ok
        } else {
            hi_ok
        };
        if base.earthwork.net_m3.abs() < best.earthwork.net_m3.abs() {
            base.applied_elevation_shift_m = 0.0;
            best = base;
        }

        for _ in 0..48 {
            let dz_mid = 0.5 * (dz_lo + dz_hi);
            let res_mid = eval_shift(dz_mid)?;
            let net = res_mid.earthwork.net_m3;
            if net.abs() < best.earthwork.net_m3.abs() {
                best = res_mid;
            }
            if net.abs() <= tolerance_m3 || (dz_hi - dz_lo).abs() <= 1e-7 {
                return Ok(best);
            }
            if net > 0.0 {
                // Too much cut -> raise pad elevation.
                dz_lo = dz_mid;
            } else {
                // Too much fill -> lower pad elevation.
                dz_hi = dz_mid;
            }
        }

        Ok(best)
    }
}

fn densify_feature_line(fl: &FeatureLine3D, max_interval_m: f64) -> Vec<[f64; 3]> {
    let mut verts = fl.vertices.clone();
    if fl.closed {
        let area2: f64 = (0..verts.len())
            .map(|i| {
                let a = verts[i];
                let b = verts[(i + 1) % verts.len()];
                a[0] * b[1] - b[0] * a[1]
            })
            .sum();
        if area2 < 0.0 {
            verts.reverse();
        }
    }

    let n = verts.len();
    let seg_count = if fl.closed { n } else { n - 1 };
    let mut out = Vec::with_capacity(n * 2);

    for i in 0..seg_count {
        let a = verts[i];
        let b = verts[(i + 1) % n];
        let seg_len = ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt();
        let steps = ((seg_len / max_interval_m).ceil() as usize).max(1);
        for k in 0..steps {
            let t = k as f64 / steps as f64;
            out.push([
                a[0] + t * (b[0] - a[0]),
                a[1] + t * (b[1] - a[1]),
                a[2] + t * (b[2] - a[2]),
            ]);
        }
    }
    if !fl.closed
        && let Some(&last) = verts.last()
    {
        out.push(last);
    }
    out
}

fn compute_projection_normals(
    pts: &[[f64; 3]],
    closed: bool,
    side: GradingSide,
) -> Result<Vec<[f64; 2]>, CivilError> {
    let m = pts.len();
    let use_left = matches!(side, GradingSide::Left);

    let edge_normal = |a: [f64; 3], b: [f64; 3]| -> Result<[f64; 2], CivilError> {
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let len = (dx * dx + dy * dy).sqrt();
        if len <= DUP_XY_EPS {
            return Err(CivilError::InvalidGrading(
                "zero-length densified feature line segment".to_owned(),
            ));
        }
        // For CCW closed loop, right normal [dy/len, -dx/len] points outward.
        if use_left {
            Ok([-dy / len, dx / len])
        } else {
            Ok([dy / len, -dx / len])
        }
    };

    let mut normals = Vec::with_capacity(m);
    for i in 0..m {
        if closed {
            let prev = pts[(i + m - 1) % m];
            let curr = pts[i];
            let next = pts[(i + 1) % m];
            let n1 = edge_normal(prev, curr)?;
            let n2 = edge_normal(curr, next)?;
            let bx = n1[0] + n2[0];
            let by = n1[1] + n2[1];
            let norm = (bx * bx + by * by).sqrt();
            if norm <= 1e-9 {
                normals.push(n2);
            } else {
                normals.push([bx / norm, by / norm]);
            }
        } else if i == 0 {
            normals.push(edge_normal(pts[0], pts[1])?);
        } else if i + 1 == m {
            normals.push(edge_normal(pts[m - 2], pts[m - 1])?);
        } else {
            let n1 = edge_normal(pts[i - 1], pts[i])?;
            let n2 = edge_normal(pts[i], pts[i + 1])?;
            let bx = n1[0] + n2[0];
            let by = n1[1] + n2[1];
            let norm = (bx * bx + by * by).sqrt();
            if norm <= 1e-9 {
                normals.push(n2);
            } else {
                normals.push([bx / norm, by / norm]);
            }
        }
    }
    Ok(normals)
}

fn project_daylight_vertex(
    pt: [f64; 3],
    dir: [f64; 2],
    spec: &GradingSpec,
    existing: &TinSurface,
) -> Result<[f64; 3], CivilError> {
    match spec.target {
        GradingTarget::ToElevation(target_z) => {
            let dz = target_z - pt[2];
            let slope_h = if dz >= 0.0 {
                spec.cut_slope_h_to_v
            } else {
                spec.fill_slope_h_to_v
            };
            let dist = dz.abs() * slope_h;
            Ok([pt[0] + dist * dir[0], pt[1] + dist * dir[1], target_z])
        }
        GradingTarget::ToDistance(dist) => {
            let z_ext = existing.sample_elevation(pt[0], pt[1]).unwrap_or(pt[2]);
            let z_out = if z_ext > pt[2] {
                pt[2] + dist / spec.cut_slope_h_to_v
            } else {
                pt[2] - dist / spec.fill_slope_h_to_v
            };
            Ok([pt[0] + dist * dir[0], pt[1] + dist * dir[1], z_out])
        }
        GradingTarget::ToSurface => {
            let z_ext_0 = existing.sample_elevation(pt[0], pt[1]).ok_or_else(|| {
                CivilError::InvalidGrading(format!(
                    "feature line point ({}, {}) lies outside existing ground TIN",
                    pt[0], pt[1]
                ))
            })?;
            let dz0 = z_ext_0 - pt[2];
            if dz0.abs() <= 1e-6 {
                return Ok([pt[0], pt[1], z_ext_0]);
            }
            let is_cut = dz0 > 0.0;
            let slope_h = if is_cut {
                spec.cut_slope_h_to_v
            } else {
                spec.fill_slope_h_to_v
            };

            let ([min_x, min_y], [max_x, max_y]) = existing.bounds_xy;
            let diag = ((max_x - min_x).powi(2) + (max_y - min_y).powi(2)).sqrt();
            if diag <= 0.0 {
                return Err(CivilError::InvalidGrading(
                    "existing TIN has zero planar extent".to_owned(),
                ));
            }

            let eval_gap = |d: f64| -> Option<(f64, f64)> {
                let px = pt[0] + d * dir[0];
                let py = pt[1] + d * dir[1];
                let z_ext = existing.sample_elevation(px, py)?;
                let z_bat = if is_cut {
                    pt[2] + d / slope_h
                } else {
                    pt[2] - d / slope_h
                };
                let gap = if is_cut { z_ext - z_bat } else { z_bat - z_ext };
                Some((gap, z_ext))
            };

            let gap_positive = |d: f64| matches!(eval_gap(d), Some((gap, _)) if gap > 0.0);

            let steps = 256usize;
            let step_d = diag / steps as f64;
            let mut d_prev = 0.0;
            for k in 1..=steps {
                let d_curr = k as f64 * step_d;
                match eval_gap(d_curr) {
                    Some((gap_curr, z_curr)) => {
                        if gap_curr <= 0.0 {
                            let d_star = bisect_predicate(
                                gap_positive,
                                d_prev,
                                d_curr,
                                DAYLIGHT_BISECT_ITERATIONS,
                            );
                            let px = pt[0] + d_star * dir[0];
                            let py = pt[1] + d_star * dir[1];
                            let pz = existing.sample_elevation(px, py).unwrap_or(z_curr);
                            return Ok([px, py, pz]);
                        }
                        d_prev = d_curr;
                    }
                    None => {
                        let mut lo = d_prev;
                        let mut hi = d_curr;
                        for _ in 0..48 {
                            let mid = 0.5 * (lo + hi);
                            if eval_gap(mid).is_some() {
                                lo = mid;
                            } else {
                                hi = mid;
                            }
                        }
                        if let Some((gap_edge, z_edge)) = eval_gap(lo)
                            && gap_edge <= 0.0
                        {
                            let d_star = bisect_predicate(
                                gap_positive,
                                d_prev,
                                lo,
                                DAYLIGHT_BISECT_ITERATIONS,
                            );
                            let px = pt[0] + d_star * dir[0];
                            let py = pt[1] + d_star * dir[1];
                            let pz = existing.sample_elevation(px, py).unwrap_or(z_edge);
                            return Ok([px, py, pz]);
                        }
                        return Err(CivilError::InvalidGrading(format!(
                            "grading slope 1:{slope_h} from ({}, {}) exits existing TIN before daylighting",
                            pt[0], pt[1]
                        )));
                    }
                }
            }
            Err(CivilError::InvalidGrading(format!(
                "grading slope 1:{slope_h} from ({}, {}) failed to daylight within TIN extent",
                pt[0], pt[1]
            )))
        }
    }
}

fn build_graded_tin(
    inner: &[[f64; 3]],
    outer: &[[f64; 3]],
    closed: bool,
) -> Result<TinSurface, CivilError> {
    let m = inner.len();
    let mut vertices = Vec::with_capacity(m * 2);
    vertices.extend_from_slice(inner);
    vertices.extend_from_slice(outer);

    let mut triangles = Vec::with_capacity(m * 3);

    // For closed pads, ear-clip the interior polygon so pad earthworks are integrated exactly.
    if closed && m >= 3 {
        ear_clip_polygon(&vertices, (0..m).collect(), &mut triangles)?;
    }

    // Add batter slope quad strip between inner feature line and outer daylight polyline.
    let seg_count = if closed { m } else { m - 1 };
    for i in 0..seg_count {
        let i_next = (i + 1) % m;
        let o = m + i;
        let o_next = m + i_next;
        push_ccw_tri(&vertices, &mut triangles, i, o, o_next);
        push_ccw_tri(&vertices, &mut triangles, i, o_next, i_next);
    }

    TinSurface::from_mesh(vertices, triangles)
}

#[inline]
fn push_ccw_tri(
    vertices: &[[f64; 3]],
    triangles: &mut Vec<[usize; 3]>,
    i0: usize,
    i1: usize,
    i2: usize,
) {
    let s2 = orient2d(
        [vertices[i0][0], vertices[i0][1]],
        [vertices[i1][0], vertices[i1][1]],
        [vertices[i2][0], vertices[i2][1]],
    );
    if s2.abs() > AREA_EPS {
        if s2 > 0.0 {
            triangles.push([i0, i1, i2]);
        } else {
            triangles.push([i0, i2, i1]);
        }
    }
}

fn ear_clip_polygon(
    verts: &[[f64; 3]],
    mut rem: Vec<usize>,
    out: &mut Vec<[usize; 3]>,
) -> Result<(), CivilError> {
    while rem.len() > 3 {
        let m = rem.len();
        let mut clipped = None;
        for i in 0..m {
            let a = rem[(i + m - 1) % m];
            let b = rem[i];
            let c = rem[(i + 1) % m];
            let pa = [verts[a][0], verts[a][1]];
            let pb = [verts[b][0], verts[b][1]];
            let pc = [verts[c][0], verts[c][1]];
            if orient2d(pa, pb, pc) <= AREA_EPS {
                continue;
            }
            let contains_other = rem.iter().enumerate().any(|(j, &vj)| {
                if j == (i + m - 1) % m || j == i || j == (i + 1) % m {
                    return false;
                }
                barycentric_2d(pa, pb, pc, [verts[vj][0], verts[vj][1]]).is_some()
            });
            if !contains_other {
                clipped = Some((i, [a, b, c]));
                break;
            }
        }
        let (idx, tri) = clipped.ok_or_else(|| {
            CivilError::InvalidGrading(
                "failed to triangulate closed feature line interior".to_owned(),
            )
        })?;
        out.push(tri);
        rem.remove(idx);
    }
    if rem.len() == 3 {
        push_ccw_tri(verts, out, rem[0], rem[1], rem[2]);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{FeatureLine3D, GradingEngine, GradingSide, GradingSpec, GradingTarget};
    use crate::error::CivilError;
    use crate::tin::TinSurface;

    #[test]
    fn feature_line_station_grade_and_elevation_editing() -> Result<(), CivilError> {
        let mut fl = FeatureLine3D::new(
            vec![[0.0, 0.0, 10.0], [100.0, 0.0, 12.0], [100.0, 50.0, 11.0]],
            false,
        )?;
        assert!((fl.total_length_m() - 150.0).abs() < 1e-9);
        assert_eq!(fl.grade_of_segment(0), Some(0.02));
        assert_eq!(fl.grade_of_segment(1), Some(-0.02));

        let (pt, grade) = fl.sample_at_station(50.0)?;
        assert!((pt[0] - 50.0).abs() < 1e-9);
        assert!((pt[2] - 11.0).abs() < 1e-9);
        assert!((grade - 0.02).abs() < 1e-9);

        fl.set_vertex_elevation(1, 14.0)?;
        assert_eq!(fl.grade_of_segment(0), Some(0.04));
        Ok(())
    }

    #[test]
    fn grading_to_surface_and_cut_fill_balance_converge_to_zero_net() -> Result<(), CivilError> {
        // Sloped existing terrain z = 10.0 + 0.05 * x over [0, 120] x [0, 120].
        let existing = TinSurface::from_mesh(
            vec![
                [0.0, 0.0, 10.0],
                [120.0, 0.0, 16.0],
                [120.0, 120.0, 16.0],
                [0.0, 120.0, 10.0],
            ],
            vec![[0, 1, 2], [0, 2, 3]],
        )?;

        // Flat pad initially too high (z = 14.5 m -> net fill).
        let pad = FeatureLine3D::new(
            vec![
                [40.0, 40.0, 14.5],
                [80.0, 40.0, 14.5],
                [80.0, 80.0, 14.5],
                [40.0, 80.0, 14.5],
            ],
            true,
        )?;
        let spec = GradingSpec {
            target: GradingTarget::ToSurface,
            cut_slope_h_to_v: 1.5,
            fill_slope_h_to_v: 2.0,
            daylight_interval_m: 10.0,
            side: GradingSide::Outward,
        };

        let initial = GradingEngine::grade_to_surface(&pad, &spec, &existing)?;
        assert!(initial.earthwork.fill_m3 > initial.earthwork.cut_m3);
        assert!(initial.earthwork.net_m3 < -1_000.0);

        let balanced = GradingEngine::balance_cut_fill(&pad, &spec, &existing, 1.0)?;
        assert!(
            balanced.earthwork.net_m3.abs() <= 1.0,
            "expected balanced net within 1.0 m3, got {}",
            balanced.earthwork.net_m3
        );
        // Balanced elevation should be near terrain midpoint z ~ 13.0 m (shift ~ -1.5 m).
        assert!(balanced.applied_elevation_shift_m < -1.0);
        assert!(balanced.applied_elevation_shift_m > -2.0);
        Ok(())
    }

    #[test]
    fn grading_to_elevation_and_distance_targets_work() -> Result<(), CivilError> {
        let existing = TinSurface::from_mesh(
            vec![
                [0.0, 0.0, 10.0],
                [100.0, 0.0, 10.0],
                [100.0, 100.0, 10.0],
                [0.0, 100.0, 10.0],
            ],
            vec![[0, 1, 2], [0, 2, 3]],
        )?;
        let line = FeatureLine3D::new(vec![[20.0, 50.0, 12.0], [80.0, 50.0, 12.0]], false)?;

        let elev_spec = GradingSpec {
            target: GradingTarget::ToElevation(10.0),
            cut_slope_h_to_v: 1.5,
            fill_slope_h_to_v: 2.0,
            daylight_interval_m: 20.0,
            side: GradingSide::Right,
        };
        let elev_res = GradingEngine::grade_to_surface(&line, &elev_spec, &existing)?;
        // 2 m drop at 2H:1V -> 4 m horizontal offset to y = 46.0 m, z = 10.0 m.
        for pt in &elev_res.daylight_polyline {
            assert!((pt[1] - 46.0).abs() < 1e-6);
            assert!((pt[2] - 10.0).abs() < 1e-6);
        }

        let dist_spec = GradingSpec {
            target: GradingTarget::ToDistance(6.0),
            cut_slope_h_to_v: 1.5,
            fill_slope_h_to_v: 3.0,
            daylight_interval_m: 20.0,
            side: GradingSide::Left,
        };
        let dist_res = GradingEngine::grade_to_surface(&line, &dist_spec, &existing)?;
        // 6 m left at 3H:1V fill -> y = 56.0 m, z = 10.0 m.
        for pt in &dist_res.daylight_polyline {
            assert!((pt[1] - 56.0).abs() < 1e-6);
            assert!((pt[2] - 10.0).abs() < 1e-6);
        }
        Ok(())
    }
}
