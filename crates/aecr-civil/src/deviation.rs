//! Cloud-to-Model signed deviation analysis (with local `f64` triangle BVH and `rayon`
//! parallelism) and 4D construction progress scan comparison.

use std::fmt::Write as _;

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::error::CivilError;
use crate::octree::PointSample;

/// Tolerance band assigned to a cloud-to-model deviation sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviationBand {
    /// Absolute deviation `<= tolerance.ok_m` (green).
    Ok,
    /// Absolute deviation in `(tolerance.ok_m, tolerance.warn_m]` (amber).
    Warn,
    /// Absolute deviation `> tolerance.warn_m` (red).
    Fail,
}

impl DeviationBand {
    /// Returns the standard 8-bit RGBA visualization color for this tolerance band.
    #[must_use]
    pub const fn rgba(self) -> [u8; 4] {
        match self {
            Self::Ok => [34, 197, 94, 255],
            Self::Warn => [245, 158, 11, 255],
            Self::Fail => [239, 68, 68, 255],
        }
    }

    /// Returns the lowercase CSV label for this tolerance band.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::Fail => "fail",
        }
    }
}

/// Reference BIM/CAD design triangle in world `f64` meters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelTriangle {
    /// First vertex `[x, y, z]` in meters.
    pub v0: [f64; 3],
    /// Second vertex `[x, y, z]` in meters.
    pub v1: [f64; 3],
    /// Third vertex `[x, y, z]` in meters.
    pub v2: [f64; 3],
    /// Optional explicit outward unit normal; derived from `(v1 - v0) x (v2 - v0)` when `None`.
    pub normal: Option<[f64; 3]>,
    /// Optional BIM element identifier associated with this triangle.
    pub element_id: Option<String>,
}

impl ModelTriangle {
    /// Creates a [`ModelTriangle`] with an automatically derived right-hand outward normal.
    #[must_use]
    pub fn new(v0: [f64; 3], v1: [f64; 3], v2: [f64; 3]) -> Self {
        Self {
            v0,
            v1,
            v2,
            normal: None,
            element_id: None,
        }
    }

    /// Returns the unit outward normal of this triangle, or `None` if degenerate.
    #[must_use]
    pub fn unit_normal(&self) -> Option<[f64; 3]> {
        if let Some(n) = self.normal {
            return normalize3(n);
        }
        let e1 = sub3(self.v1, self.v0);
        let e2 = sub3(self.v2, self.v0);
        normalize3(cross3(e1, e2))
    }
}

/// Tolerance thresholds separating [`DeviationBand::Ok`], [`DeviationBand::Warn`], and
/// [`DeviationBand::Fail`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DeviationTolerance {
    /// Maximum absolute deviation in meters classified as `Ok` (default `0.005 m` = 5 mm).
    pub ok_m: f64,
    /// Maximum absolute deviation in meters classified as `Warn` (default `0.015 m` = 15 mm).
    pub warn_m: f64,
}

impl Default for DeviationTolerance {
    fn default() -> Self {
        Self {
            ok_m: 0.005,
            warn_m: 0.015,
        }
    }
}

impl DeviationTolerance {
    /// Classifies an absolute deviation in meters into a [`DeviationBand`].
    #[must_use]
    pub fn classify(self, abs_dist_m: f64) -> DeviationBand {
        if abs_dist_m <= self.ok_m {
            DeviationBand::Ok
        } else if abs_dist_m <= self.warn_m {
            DeviationBand::Warn
        } else {
            DeviationBand::Fail
        }
    }
}

/// Configuration for [`compute_cloud_to_model_deviation`].
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct DeviationConfig {
    /// Band thresholds for `Ok`, `Warn`, and `Fail`.
    pub tolerance: DeviationTolerance,
    /// Optional maximum search distance in meters; points farther than this are omitted.
    pub max_search_dist_m: Option<f64>,
}

impl DeviationConfig {
    /// Validates deviation tolerance and search radius parameters.
    pub fn validate(&self) -> Result<(), CivilError> {
        if !self.tolerance.ok_m.is_finite() || self.tolerance.ok_m < 0.0 {
            return Err(CivilError::InvalidTerrain(format!(
                "deviation tolerance ok_m must be finite and >= 0, got {}",
                self.tolerance.ok_m
            )));
        }
        if !self.tolerance.warn_m.is_finite() || self.tolerance.warn_m < self.tolerance.ok_m {
            return Err(CivilError::InvalidTerrain(format!(
                "deviation tolerance warn_m ({}) must be finite and >= ok_m ({})",
                self.tolerance.warn_m, self.tolerance.ok_m
            )));
        }
        if let Some(d) = self.max_search_dist_m
            && (!d.is_finite() || d <= 0.0)
        {
            return Err(CivilError::InvalidTerrain(format!(
                "deviation max_search_dist_m must be finite and > 0, got {d}"
            )));
        }
        Ok(())
    }
}

/// Per-point signed deviation measurement against the nearest [`ModelTriangle`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DeviationSample {
    /// Index into the input point slice.
    pub point_index: usize,
    /// Original point coordinates `[x, y, z]` in meters.
    pub xyz_m: [f64; 3],
    /// Closest point on the reference model mesh in meters.
    pub closest_point_m: [f64; 3],
    /// Signed distance along the closest triangle's outward normal in meters.
    pub signed_distance_m: f64,
    /// Absolute Euclidean distance to the closest triangle in meters.
    pub abs_distance_m: f64,
    /// Index of the closest [`ModelTriangle`] in the input triangle slice.
    pub triangle_index: usize,
    /// Assigned tolerance band.
    pub band: DeviationBand,
    /// 8-bit RGBA visualization color corresponding to `band`.
    pub rgba: [u8; 4],
}

/// Aggregate statistical summary of a [`DeviationReport`].
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct DeviationSummary {
    /// Total evaluated point samples.
    pub sample_count: usize,
    /// Number of samples in [`DeviationBand::Ok`].
    pub ok_count: usize,
    /// Number of samples in [`DeviationBand::Warn`].
    pub warn_count: usize,
    /// Number of samples in [`DeviationBand::Fail`].
    pub fail_count: usize,
    /// Arithmetic mean of signed deviations in meters.
    pub mean_signed_m: f64,
    /// Root-mean-square deviation in meters.
    pub rms_m: f64,
    /// Minimum signed deviation in meters.
    pub min_signed_m: f64,
    /// Maximum signed deviation in meters.
    pub max_signed_m: f64,
    /// 95th percentile absolute deviation in meters.
    pub p95_abs_m: f64,
}

/// Complete cloud-to-model signed deviation report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviationReport {
    /// Per-point signed deviation results ordered by `point_index`.
    pub samples: Vec<DeviationSample>,
    /// Aggregate deviation statistics.
    pub summary: DeviationSummary,
}

impl DeviationReport {
    /// Formats all deviation samples as RFC 4180 CSV text.
    #[must_use]
    pub fn to_csv(&self) -> String {
        let mut out = String::with_capacity(128 + self.samples.len() * 88);
        out.push_str(
            "point_index,x_m,y_m,z_m,signed_distance_m,abs_distance_m,triangle_index,band,r,g,b,a\n",
        );
        for s in &self.samples {
            let _ = writeln!(
                out,
                "{},{:.6},{:.6},{:.6},{:.6},{:.6},{},{},{},{},{},{}",
                s.point_index,
                s.xyz_m[0],
                s.xyz_m[1],
                s.xyz_m[2],
                s.signed_distance_m,
                s.abs_distance_m,
                s.triangle_index,
                s.band.as_str(),
                s.rgba[0],
                s.rgba[1],
                s.rgba[2],
                s.rgba[3],
            );
        }
        out
    }
}

/// Computes exact `f64` signed cloud-to-model deviations in parallel using a local triangle BVH.
pub fn compute_cloud_to_model_deviation(
    points: &[PointSample],
    triangles: &[ModelTriangle],
    config: &DeviationConfig,
) -> Result<DeviationReport, CivilError> {
    config.validate()?;
    if triangles.is_empty() {
        return Err(CivilError::InvalidTerrain(
            "cloud-to-model deviation requires at least 1 model triangle".to_owned(),
        ));
    }
    for p in points {
        if !p.xyz_m[0].is_finite() || !p.xyz_m[1].is_finite() || !p.xyz_m[2].is_finite() {
            return Err(CivilError::InvalidTerrain(
                "deviation point coordinates must be finite".to_owned(),
            ));
        }
    }

    let bvh = TriBvh::build(triangles)?;
    let max_d2 = config.max_search_dist_m.map_or(f64::INFINITY, |d| d * d);

    let samples: Vec<DeviationSample> = points
        .par_iter()
        .enumerate()
        .filter_map(|(point_index, sample)| {
            let hit = bvh.nearest_point(sample.xyz_m, max_d2)?;
            let abs_distance_m = hit.dist_sq.sqrt();
            let diff = sub3(sample.xyz_m, hit.closest);
            let sign = if dot3(diff, hit.normal) >= 0.0 {
                1.0
            } else {
                -1.0
            };
            let signed_distance_m = sign * abs_distance_m;
            let band = config.tolerance.classify(abs_distance_m);
            Some(DeviationSample {
                point_index,
                xyz_m: sample.xyz_m,
                closest_point_m: hit.closest,
                signed_distance_m,
                abs_distance_m,
                triangle_index: hit.tri_index,
                band,
                rgba: band.rgba(),
            })
        })
        .collect();

    let summary = summarize_deviations(&samples);
    Ok(DeviationReport { samples, summary })
}

fn summarize_deviations(samples: &[DeviationSample]) -> DeviationSummary {
    if samples.is_empty() {
        return DeviationSummary::default();
    }
    let mut ok_count = 0usize;
    let mut warn_count = 0usize;
    let mut fail_count = 0usize;
    let mut signed_sum = 0.0f64;
    let mut sq_sum = 0.0f64;
    let mut min_signed_m = f64::INFINITY;
    let mut max_signed_m = f64::NEG_INFINITY;
    let mut abs_vals = Vec::with_capacity(samples.len());

    for s in samples {
        match s.band {
            DeviationBand::Ok => ok_count += 1,
            DeviationBand::Warn => warn_count += 1,
            DeviationBand::Fail => fail_count += 1,
        }
        signed_sum += s.signed_distance_m;
        sq_sum += s.signed_distance_m * s.signed_distance_m;
        min_signed_m = min_signed_m.min(s.signed_distance_m);
        max_signed_m = max_signed_m.max(s.signed_distance_m);
        abs_vals.push(s.abs_distance_m);
    }

    let p95_idx = (((abs_vals.len() - 1) as f64 * 0.95).round() as usize).min(abs_vals.len() - 1);
    let (_, p95_val, _) = abs_vals.select_nth_unstable_by(p95_idx, f64::total_cmp);
    let p95_abs_m = *p95_val;
    let n = samples.len() as f64;

    DeviationSummary {
        sample_count: samples.len(),
        ok_count,
        warn_count,
        fail_count,
        mean_signed_m: signed_sum / n,
        rms_m: (sq_sum / n).sqrt(),
        min_signed_m,
        max_signed_m,
        p95_abs_m,
    }
}

/// Axis-aligned bounding box descriptor of a scheduled BIM element for 4D progress tracking.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ElementProgressBox {
    /// Stable BIM element identifier.
    pub element_id: String,
    /// Minimum world AABB corner `[x, y, z]` in meters.
    pub aabb_min_m: [f64; 3],
    /// Maximum world AABB corner `[x, y, z]` in meters.
    pub aabb_max_m: [f64; 3],
    /// Minimum point count within `tolerance_m` of the element AABB required for `Installed`.
    pub min_points_installed: usize,
}

/// Construction progress classification derived from comparing `scan_t0` and `scan_t1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgressStatus {
    /// Element has sufficient in-tolerance scan support at `t1`.
    Installed,
    /// Element has partial in-tolerance scan support at `t1` (`0 < count < min_points_installed`).
    Partial,
    /// Element has no scan support in or near its design envelope at `t1`.
    Missing,
    /// Element has scan geometry nearby at `t1`, but shifted outside `tolerance_m`.
    OutOfTolerance,
}

/// Per-element 4D scan-vs-schedule progress report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ElementProgressReport {
    /// Stable BIM element identifier.
    pub element_id: String,
    /// Classified construction installation status at `t1`.
    pub status: ProgressStatus,
    /// Number of `scan_t0` points within `tolerance_m` of the element AABB.
    pub t0_point_count: usize,
    /// Number of `scan_t1` points within `tolerance_m` of the element AABB.
    pub t1_point_count: usize,
    /// Net change in supporting points (`t1_point_count - t0_point_count`).
    pub newly_added_points: isize,
    /// Clamped `[0.0, 1.0]` support ratio `t1_point_count / min_points_installed`.
    pub coverage_ratio: f64,
    /// Mean distance in meters of matched `t1` points from the element AABB.
    pub mean_offset_m: f64,
}

/// Compares baseline scan `scan_t0` against progress scan `scan_t1` across scheduled
/// [`ElementProgressBox`] envelopes with geometric tolerance `tolerance_m`.
#[must_use]
pub fn compare_scans_for_4d_progress(
    scan_t0: &[PointSample],
    scan_t1: &[PointSample],
    elements: &[ElementProgressBox],
    tolerance_m: f64,
) -> Vec<ElementProgressReport> {
    let tol = tolerance_m.max(0.0);
    let near_radius = (tol * 5.0).max(0.25);

    elements
        .par_iter()
        .map(|elem| {
            let min_req = elem.min_points_installed.max(1);
            let mut t0_count = 0usize;
            for p in scan_t0 {
                if point_aabb_distance_m(p.xyz_m, elem.aabb_min_m, elem.aabb_max_m) <= tol {
                    t0_count += 1;
                }
            }

            let mut t1_in_tol = 0usize;
            let mut t1_in_tol_dist_sum = 0.0f64;
            let mut t1_out_of_tol_near = 0usize;
            let mut t1_out_dist_sum = 0.0f64;

            for p in scan_t1 {
                let d = point_aabb_distance_m(p.xyz_m, elem.aabb_min_m, elem.aabb_max_m);
                if d <= tol {
                    t1_in_tol += 1;
                    t1_in_tol_dist_sum += d;
                } else if d <= near_radius {
                    t1_out_of_tol_near += 1;
                    t1_out_dist_sum += d;
                }
            }

            let status = if t1_in_tol >= min_req {
                ProgressStatus::Installed
            } else if t1_in_tol == 0 && t1_out_of_tol_near >= min_req {
                ProgressStatus::OutOfTolerance
            } else if t1_in_tol > 0 {
                ProgressStatus::Partial
            } else {
                ProgressStatus::Missing
            };

            let mean_offset_m = if t1_in_tol > 0 {
                t1_in_tol_dist_sum / (t1_in_tol as f64)
            } else if t1_out_of_tol_near > 0 {
                t1_out_dist_sum / (t1_out_of_tol_near as f64)
            } else {
                0.0
            };

            let coverage_ratio = ((t1_in_tol as f64) / (min_req as f64)).min(1.0);
            let newly_added_points = (t1_in_tol as isize) - (t0_count as isize);

            ElementProgressReport {
                element_id: elem.element_id.clone(),
                status,
                t0_point_count: t0_count,
                t1_point_count: t1_in_tol,
                newly_added_points,
                coverage_ratio,
                mean_offset_m,
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Local f64 Triangle BVH + Exact Closest-Point-on-Triangle
// ---------------------------------------------------------------------------

struct PreparedTri {
    v0: [f64; 3],
    v1: [f64; 3],
    v2: [f64; 3],
    normal: [f64; 3],
    aabb_min: [f64; 3],
    aabb_max: [f64; 3],
    centroid: [f64; 3],
    orig_index: usize,
}

enum BvhNodeKind {
    Leaf { start: usize, count: usize },
    Internal { left: usize, right: usize },
}

struct BvhNode {
    aabb_min: [f64; 3],
    aabb_max: [f64; 3],
    kind: BvhNodeKind,
}

struct NearestTriHit {
    closest: [f64; 3],
    normal: [f64; 3],
    dist_sq: f64,
    tri_index: usize,
}

struct TriBvh {
    tris: Vec<PreparedTri>,
    nodes: Vec<BvhNode>,
}

impl TriBvh {
    fn build(triangles: &[ModelTriangle]) -> Result<Self, CivilError> {
        let mut tris = Vec::with_capacity(triangles.len());
        for (orig_index, tri) in triangles.iter().enumerate() {
            for &v in &[tri.v0, tri.v1, tri.v2] {
                if !v[0].is_finite() || !v[1].is_finite() || !v[2].is_finite() {
                    return Err(CivilError::InvalidTerrain(format!(
                        "model triangle {orig_index} contains non-finite vertex coordinates"
                    )));
                }
            }
            let normal = tri.unit_normal().ok_or_else(|| {
                CivilError::InvalidTerrain(format!(
                    "model triangle {orig_index} is degenerate (zero area)"
                ))
            })?;
            let aabb_min = [
                tri.v0[0].min(tri.v1[0]).min(tri.v2[0]),
                tri.v0[1].min(tri.v1[1]).min(tri.v2[1]),
                tri.v0[2].min(tri.v1[2]).min(tri.v2[2]),
            ];
            let aabb_max = [
                tri.v0[0].max(tri.v1[0]).max(tri.v2[0]),
                tri.v0[1].max(tri.v1[1]).max(tri.v2[1]),
                tri.v0[2].max(tri.v1[2]).max(tri.v2[2]),
            ];
            let centroid = [
                (tri.v0[0] + tri.v1[0] + tri.v2[0]) / 3.0,
                (tri.v0[1] + tri.v1[1] + tri.v2[1]) / 3.0,
                (tri.v0[2] + tri.v1[2] + tri.v2[2]) / 3.0,
            ];
            tris.push(PreparedTri {
                v0: tri.v0,
                v1: tri.v1,
                v2: tri.v2,
                normal,
                aabb_min,
                aabb_max,
                centroid,
                orig_index,
            });
        }

        let mut nodes = Vec::with_capacity(tris.len().saturating_mul(2));
        let count = tris.len();
        build_bvh_recursive(&mut tris, &mut nodes, 0, count);
        Ok(Self { tris, nodes })
    }

    fn nearest_point(&self, query: [f64; 3], max_dist_sq: f64) -> Option<NearestTriHit> {
        if self.nodes.is_empty() {
            return None;
        }
        let mut best_d2 = max_dist_sq;
        let mut best_hit: Option<NearestTriHit> = None;
        let mut stack = Vec::with_capacity(64);
        stack.push(0usize);

        while let Some(node_idx) = stack.pop() {
            let node = &self.nodes[node_idx];
            if point_aabb_dist_sq(query, node.aabb_min, node.aabb_max) > best_d2 {
                continue;
            }
            match node.kind {
                BvhNodeKind::Leaf { start, count } => {
                    for tri in &self.tris[start..(start + count)] {
                        let closest = closest_point_on_triangle(query, tri.v0, tri.v1, tri.v2);
                        let d2 = dist_sq3(query, closest);
                        if d2 <= best_d2 {
                            best_d2 = d2;
                            best_hit = Some(NearestTriHit {
                                closest,
                                normal: tri.normal,
                                dist_sq: d2,
                                tri_index: tri.orig_index,
                            });
                        }
                    }
                }
                BvhNodeKind::Internal { left, right } => {
                    let dl = point_aabb_dist_sq(
                        query,
                        self.nodes[left].aabb_min,
                        self.nodes[left].aabb_max,
                    );
                    let dr = point_aabb_dist_sq(
                        query,
                        self.nodes[right].aabb_min,
                        self.nodes[right].aabb_max,
                    );
                    // Visit closer child first to tighten best_d2 quickly.
                    if dl < dr {
                        if dr <= best_d2 {
                            stack.push(right);
                        }
                        if dl <= best_d2 {
                            stack.push(left);
                        }
                    } else {
                        if dl <= best_d2 {
                            stack.push(left);
                        }
                        if dr <= best_d2 {
                            stack.push(right);
                        }
                    }
                }
            }
        }

        best_hit
    }
}

fn build_bvh_recursive(
    tris: &mut [PreparedTri],
    nodes: &mut Vec<BvhNode>,
    start: usize,
    end: usize,
) -> usize {
    let mut aabb_min = [f64::INFINITY; 3];
    let mut aabb_max = [f64::NEG_INFINITY; 3];
    let mut c_min = [f64::INFINITY; 3];
    let mut c_max = [f64::NEG_INFINITY; 3];

    for t in &tris[start..end] {
        for k in 0..3 {
            aabb_min[k] = aabb_min[k].min(t.aabb_min[k]);
            aabb_max[k] = aabb_max[k].max(t.aabb_max[k]);
            c_min[k] = c_min[k].min(t.centroid[k]);
            c_max[k] = c_max[k].max(t.centroid[k]);
        }
    }

    let count = end - start;
    let node_idx = nodes.len();
    if count <= 4 {
        nodes.push(BvhNode {
            aabb_min,
            aabb_max,
            kind: BvhNodeKind::Leaf { start, count },
        });
        return node_idx;
    }

    let extent = [
        c_max[0] - c_min[0],
        c_max[1] - c_min[1],
        c_max[2] - c_min[2],
    ];
    let axis = if extent[0] >= extent[1] && extent[0] >= extent[2] {
        0
    } else if extent[1] >= extent[2] {
        1
    } else {
        2
    };

    let mid = start + count / 2;
    tris[start..end].select_nth_unstable_by(mid - start, |a, b| {
        a.centroid[axis].total_cmp(&b.centroid[axis])
    });

    // Reserve placeholder slot before building children.
    nodes.push(BvhNode {
        aabb_min,
        aabb_max,
        kind: BvhNodeKind::Leaf { start: 0, count: 0 },
    });
    let left = build_bvh_recursive(tris, nodes, start, mid);
    let right = build_bvh_recursive(tris, nodes, mid, end);
    nodes[node_idx].kind = BvhNodeKind::Internal { left, right };
    node_idx
}

/// Exact `f64` closest point on triangle `(a, b, c)` to query point `p` (Voronoi region method).
fn closest_point_on_triangle(p: [f64; 3], a: [f64; 3], b: [f64; 3], c: [f64; 3]) -> [f64; 3] {
    let ab = sub3(b, a);
    let ac = sub3(c, a);
    let ap = sub3(p, a);

    let d1 = dot3(ab, ap);
    let d2 = dot3(ac, ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return a;
    }

    let bp = sub3(p, b);
    let d3 = dot3(ab, bp);
    let d4 = dot3(ac, bp);
    if d3 >= 0.0 && d4 <= d3 {
        return b;
    }

    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3);
        return add3(a, scale3(ab, v));
    }

    let cp = sub3(p, c);
    let d5 = dot3(ab, cp);
    let d6 = dot3(ac, cp);
    if d6 >= 0.0 && d5 <= d6 {
        return c;
    }

    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6);
        return add3(a, scale3(ac, w));
    }

    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        return add3(b, scale3(sub3(c, b), w));
    }

    let denom = 1.0 / (va + vb + vc);
    let v = vb * denom;
    let w = vc * denom;
    add3(a, add3(scale3(ab, v), scale3(ac, w)))
}

#[inline]
fn point_aabb_dist_sq(p: [f64; 3], min_v: [f64; 3], max_v: [f64; 3]) -> f64 {
    let mut sq = 0.0;
    for k in 0..3 {
        let lo = min_v[k].min(max_v[k]);
        let hi = min_v[k].max(max_v[k]);
        let d = if p[k] < lo {
            lo - p[k]
        } else if p[k] > hi {
            p[k] - hi
        } else {
            0.0
        };
        sq += d * d;
    }
    sq
}

#[inline]
fn point_aabb_distance_m(p: [f64; 3], min_v: [f64; 3], max_v: [f64; 3]) -> f64 {
    point_aabb_dist_sq(p, min_v, max_v).sqrt()
}

#[inline]
fn add3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
fn sub3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
fn scale3(a: [f64; 3], s: f64) -> [f64; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

#[inline]
fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn dist_sq3(a: [f64; 3], b: [f64; 3]) -> f64 {
    let d = sub3(a, b);
    dot3(d, d)
}

#[inline]
fn normalize3(v: [f64; 3]) -> Option<[f64; 3]> {
    let len = dot3(v, v).sqrt();
    if len > 1e-15 && len.is_finite() {
        Some([v[0] / len, v[1] / len, v[2] / len])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DeviationBand, DeviationConfig, DeviationTolerance, ElementProgressBox, ModelTriangle,
        ProgressStatus, compare_scans_for_4d_progress, compute_cloud_to_model_deviation,
    };
    use crate::error::CivilError;
    use crate::octree::PointSample;

    fn sample(xyz_m: [f64; 3]) -> PointSample {
        PointSample {
            xyz_m,
            intensity: 100,
            classification: 1,
            rgb: [200, 200, 200],
        }
    }

    #[test]
    fn analytical_offset_slab_deviation_and_csv() -> Result<(), CivilError> {
        // Horizontal slab at z = 0.0 with +Z outward normal, [0..10] x [0..10] m.
        let tris = vec![
            ModelTriangle::new([0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [10.0, 10.0, 0.0]),
            ModelTriangle::new([0.0, 0.0, 0.0], [10.0, 10.0, 0.0], [0.0, 10.0, 0.0]),
        ];

        let points = vec![
            sample([2.0, 3.0, 0.002]),  // +2 mm -> Ok
            sample([4.0, 5.0, 0.010]),  // +10 mm -> Warn
            sample([6.0, 7.0, -0.020]), // -20 mm -> Fail
        ];

        let config = DeviationConfig {
            tolerance: DeviationTolerance::default(),
            max_search_dist_m: None,
        };
        let report = compute_cloud_to_model_deviation(&points, &tris, &config)?;
        assert_eq!(report.samples.len(), 3);
        assert_eq!(report.summary.ok_count, 1);
        assert_eq!(report.summary.warn_count, 1);
        assert_eq!(report.summary.fail_count, 1);

        assert!((report.samples[0].signed_distance_m - 0.002).abs() < 1e-4);
        assert_eq!(report.samples[0].band, DeviationBand::Ok);

        assert!((report.samples[1].signed_distance_m - 0.010).abs() < 1e-4);
        assert_eq!(report.samples[1].band, DeviationBand::Warn);

        assert!((report.samples[2].signed_distance_m - (-0.020)).abs() < 1e-4);
        assert_eq!(report.samples[2].band, DeviationBand::Fail);

        let csv = report.to_csv();
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(lines.len(), 4);
        assert!(lines[0].starts_with("point_index,x_m,y_m,z_m,signed_distance_m"));
        assert!(lines[2].contains(",warn,"));
        assert!(lines[3].contains(",fail,"));
        Ok(())
    }

    #[test]
    fn four_d_scan_comparison_classifies_installed_partial_missing_and_out_of_tolerance() {
        let elements = vec![
            ElementProgressBox {
                element_id: "COL-A1".to_owned(),
                aabb_min_m: [0.0, 0.0, 0.0],
                aabb_max_m: [0.5, 0.5, 3.0],
                min_points_installed: 10,
            },
            ElementProgressBox {
                element_id: "COL-A2".to_owned(),
                aabb_min_m: [5.0, 0.0, 0.0],
                aabb_max_m: [5.5, 0.5, 3.0],
                min_points_installed: 10,
            },
            ElementProgressBox {
                element_id: "COL-A3".to_owned(),
                aabb_min_m: [10.0, 0.0, 0.0],
                aabb_max_m: [10.5, 0.5, 3.0],
                min_points_installed: 10,
            },
            ElementProgressBox {
                element_id: "COL-A4".to_owned(),
                aabb_min_m: [15.0, 0.0, 0.0],
                aabb_max_m: [15.5, 0.5, 3.0],
                min_points_installed: 10,
            },
        ];

        // Baseline scan t0: empty site.
        let scan_t0: Vec<PointSample> = Vec::new();

        // Progress scan t1:
        let mut scan_t1 = Vec::new();
        // COL-A1: 15 points inside -> Installed.
        for i in 0..15usize {
            scan_t1.push(sample([0.25, 0.25, 0.2 * i as f64]));
        }
        // COL-A2: 4 points inside -> Partial.
        for i in 0..4usize {
            scan_t1.push(sample([5.25, 0.25, 0.2 * i as f64]));
        }
        // COL-A3: 0 points -> Missing.
        // COL-A4: 15 points shifted by 0.12 m outside X (> 0.02 m tolerance, <= 0.25 m near radius) -> OutOfTolerance.
        for i in 0..15usize {
            scan_t1.push(sample([15.62, 0.25, 0.2 * i as f64]));
        }

        let reports = compare_scans_for_4d_progress(&scan_t0, &scan_t1, &elements, 0.02);
        assert_eq!(reports.len(), 4);
        assert_eq!(reports[0].status, ProgressStatus::Installed);
        assert_eq!(reports[0].t1_point_count, 15);
        assert_eq!(reports[0].newly_added_points, 15);

        assert_eq!(reports[1].status, ProgressStatus::Partial);
        assert_eq!(reports[1].t1_point_count, 4);

        assert_eq!(reports[2].status, ProgressStatus::Missing);
        assert_eq!(reports[2].t1_point_count, 0);

        assert_eq!(reports[3].status, ProgressStatus::OutOfTolerance);
        assert_eq!(reports[3].t1_point_count, 0);
        assert!(reports[3].mean_offset_m > 0.02);
    }
}
