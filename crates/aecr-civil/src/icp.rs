//! Point-to-plane Iterative Closest Point (ICP) 3D scan registration.
//!
//! Estimates target surface normals via local k-NN PCA (`f64` 3x3 symmetric Jacobi
//! eigendecomposition), matches correspondences via a spatial hash grid, linearizes
//! point-to-plane residuals into `6x6` normal equations solved by partial-pivoting
//! Gaussian elimination, and updates `SE(3)` via the Rodrigues exponential map.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::error::CivilError;
use crate::octree::PointSample;

/// Configuration for point-to-plane ICP registration.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct IcpConfig {
    /// Maximum number of Gauss-Newton ICP iterations (`>= 1`).
    pub max_iterations: usize,
    /// Convergence tolerance in meters for step norm and RMS delta (`> 0.0`).
    pub tolerance_m: f64,
    /// Maximum Euclidean correspondence distance in meters (`> 0.0`).
    pub max_correspondence_dist_m: f64,
    /// Number of nearest target neighbors used for PCA normal estimation (`>= 3`).
    pub normal_k_neighbors: usize,
}

impl Default for IcpConfig {
    fn default() -> Self {
        Self {
            max_iterations: 50,
            tolerance_m: 1e-5,
            max_correspondence_dist_m: 1.0,
            normal_k_neighbors: 10,
        }
    }
}

impl IcpConfig {
    /// Validates ICP solver parameters.
    pub fn validate(&self) -> Result<(), CivilError> {
        if self.max_iterations == 0 {
            return Err(CivilError::InvalidTerrain(
                "ICP max_iterations must be >= 1".to_owned(),
            ));
        }
        if !self.tolerance_m.is_finite() || self.tolerance_m <= 0.0 {
            return Err(CivilError::InvalidTerrain(format!(
                "ICP tolerance_m must be finite and > 0, got {}",
                self.tolerance_m
            )));
        }
        if !self.max_correspondence_dist_m.is_finite() || self.max_correspondence_dist_m <= 0.0 {
            return Err(CivilError::InvalidTerrain(format!(
                "ICP max_correspondence_dist_m must be finite and > 0, got {}",
                self.max_correspondence_dist_m
            )));
        }
        if self.normal_k_neighbors < 3 {
            return Err(CivilError::InvalidTerrain(format!(
                "ICP normal_k_neighbors must be >= 3, got {}",
                self.normal_k_neighbors
            )));
        }
        Ok(())
    }
}

/// 3D rigid-body `SE(3)` transformation (`p' = rotation * p + translation`) in `f64` meters.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RigidTransform3D {
    /// `3x3` proper orthogonal rotation matrix (row-major).
    pub rotation: [[f64; 3]; 3],
    /// 3D translation vector `[tx, ty, tz]` in meters.
    pub translation: [f64; 3],
}

impl Default for RigidTransform3D {
    fn default() -> Self {
        Self::identity()
    }
}

impl RigidTransform3D {
    /// Returns the identity rigid transformation.
    #[must_use]
    pub const fn identity() -> Self {
        Self {
            rotation: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            translation: [0.0, 0.0, 0.0],
        }
    }

    /// Constructs a rigid transformation from a rotation vector `omega` (axis * angle_rad)
    /// using the exact Rodrigues exponential map and a translation vector `translation`.
    #[must_use]
    pub fn from_rodrigues(omega: [f64; 3], translation: [f64; 3]) -> Self {
        Self {
            rotation: rodrigues_exp(omega),
            translation,
        }
    }

    /// Applies `self` to point `p` (`R * p + t`).
    #[must_use]
    pub fn apply(&self, p: [f64; 3]) -> [f64; 3] {
        let r = &self.rotation;
        let t = &self.translation;
        [
            r[0][0] * p[0] + r[0][1] * p[1] + r[0][2] * p[2] + t[0],
            r[1][0] * p[0] + r[1][1] * p[1] + r[1][2] * p[2] + t[1],
            r[2][0] * p[0] + r[2][1] * p[1] + r[2][2] * p[2] + t[2],
        ]
    }

    /// Composes `self` after `rhs`: `(self * rhs)(p) = self.apply(rhs.apply(p))`.
    #[must_use]
    pub fn compose(&self, rhs: &Self) -> Self {
        let a = &self.rotation;
        let b = &rhs.rotation;
        let mut rot = [[0.0; 3]; 3];
        for i in 0..3 {
            for j in 0..3 {
                rot[i][j] = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
            }
        }
        let trans = self.apply(rhs.translation);
        Self {
            rotation: rot,
            translation: trans,
        }
    }

    /// Returns the inverse rigid transformation (`R^T`, `-R^T * t`).
    #[must_use]
    pub fn inverse(&self) -> Self {
        let r = &self.rotation;
        let rt = [
            [r[0][0], r[1][0], r[2][0]],
            [r[0][1], r[1][1], r[2][1]],
            [r[0][2], r[1][2], r[2][2]],
        ];
        let t = self.translation;
        let inv_t = [
            -(rt[0][0] * t[0] + rt[0][1] * t[1] + rt[0][2] * t[2]),
            -(rt[1][0] * t[0] + rt[1][1] * t[1] + rt[1][2] * t[2]),
            -(rt[2][0] * t[0] + rt[2][1] * t[1] + rt[2][2] * t[2]),
        ];
        Self {
            rotation: rt,
            translation: inv_t,
        }
    }
}

/// Convergence report returned by point-to-plane ICP registration.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct IcpReport {
    /// Estimated rigid transform aligning `source` onto `target`.
    pub transform: RigidTransform3D,
    /// Root-mean-square point-to-plane residual across inlier correspondences in meters.
    pub rms_residual_m: f64,
    /// Number of Gauss-Newton iterations executed.
    pub iterations: usize,
    /// Whether the solver met the convergence criterion within `max_iterations`.
    pub converged: bool,
    /// Number of matched inlier correspondences at the final iteration.
    pub inlier_count: usize,
}

/// Registers `source` [`PointSample`] points onto `target` [`PointSample`] points using
/// point-to-plane ICP.
pub fn register_icp_point_to_plane(
    source: &[PointSample],
    target: &[PointSample],
    config: &IcpConfig,
) -> Result<IcpReport, CivilError> {
    let src_xyz: Vec<[f64; 3]> = source.iter().map(|p| p.xyz_m).collect();
    let tgt_xyz: Vec<[f64; 3]> = target.iter().map(|p| p.xyz_m).collect();
    register_icp_point_to_plane_xyz(&src_xyz, &tgt_xyz, config)
}

/// Registers `source` 3D coordinates onto `target` 3D coordinates using point-to-plane ICP.
pub fn register_icp_point_to_plane_xyz(
    source: &[[f64; 3]],
    target: &[[f64; 3]],
    config: &IcpConfig,
) -> Result<IcpReport, CivilError> {
    config.validate()?;
    if source.len() < 6 || target.len() < 6 {
        return Err(CivilError::InvalidTerrain(format!(
            "ICP requires at least 6 source and 6 target points, got source={}, target={}",
            source.len(),
            target.len()
        )));
    }
    for &p in source.iter().chain(target.iter()) {
        if !p[0].is_finite() || !p[1].is_finite() || !p[2].is_finite() {
            return Err(CivilError::InvalidTerrain(
                "ICP input coordinates must be finite".to_owned(),
            ));
        }
    }

    let corr_cell = (config.max_correspondence_dist_m * 0.5).max(0.05);
    let target_grid = SpatialHashGrid::build(target, corr_cell);
    let target_normals = estimate_pca_normals(target, config.normal_k_neighbors.min(target.len()));

    let mut transform = RigidTransform3D::identity();
    let mut prev_rms = f64::INFINITY;
    let mut rms_residual_m = f64::INFINITY;
    let mut inlier_count = 0usize;
    let mut converged = false;
    let mut iterations = 0usize;
    let max_dist_sq = config.max_correspondence_dist_m * config.max_correspondence_dist_m;

    for iter in 0..config.max_iterations {
        iterations = iter + 1;
        let mut ata = [[0.0f64; 6]; 6];
        let mut atb = [0.0f64; 6];
        let mut sq_err_sum = 0.0f64;
        inlier_count = 0;

        for &s in source {
            let p = transform.apply(s);
            let Some((tgt_idx, _dist_sq)) = target_grid.nearest_within(p, target, max_dist_sq)
            else {
                continue;
            };
            let q = target[tgt_idx];
            let n = target_normals[tgt_idx];
            let diff = [p[0] - q[0], p[1] - q[1], p[2] - q[2]];
            let r = dot3(diff, n);
            sq_err_sum += r * r;
            inlier_count += 1;

            let c = cross3(p, n);
            let j = [c[0], c[1], c[2], n[0], n[1], n[2]];
            for row in 0..6 {
                atb[row] -= j[row] * r;
                for col in row..6 {
                    ata[row][col] += j[row] * j[col];
                }
            }
        }

        if inlier_count < 6 {
            return Err(CivilError::InvalidTerrain(format!(
                "ICP found only {inlier_count} inlier correspondences (minimum 6 required)"
            )));
        }

        for row in 0..6 {
            for col in 0..row {
                ata[row][col] = ata[col][row];
            }
            // Small Levenberg-Marquardt regularization prevents singularity on planar clouds.
            ata[row][row] += 1e-10;
        }

        rms_residual_m = (sq_err_sum / (inlier_count as f64)).sqrt();

        let Some(dx) = solve_linear_6x6(ata, atb) else {
            break;
        };

        let omega = [dx[0], dx[1], dx[2]];
        let delta_t = [dx[3], dx[4], dx[5]];
        let delta = RigidTransform3D::from_rodrigues(omega, delta_t);
        transform = delta.compose(&transform);

        let rot_step = (omega[0] * omega[0] + omega[1] * omega[1] + omega[2] * omega[2]).sqrt();
        let trans_step =
            (delta_t[0] * delta_t[0] + delta_t[1] * delta_t[1] + delta_t[2] * delta_t[2]).sqrt();
        let rms_delta = (prev_rms - rms_residual_m).abs();

        if (rot_step < config.tolerance_m && trans_step < config.tolerance_m)
            || rms_delta < config.tolerance_m * 0.1
        {
            // Recompute final RMS after applying the last update.
            let mut final_sq = 0.0;
            let mut final_inliers = 0usize;
            for &s in source {
                let p = transform.apply(s);
                if let Some((tgt_idx, _)) = target_grid.nearest_within(p, target, max_dist_sq) {
                    let q = target[tgt_idx];
                    let n = target_normals[tgt_idx];
                    let r = dot3([p[0] - q[0], p[1] - q[1], p[2] - q[2]], n);
                    final_sq += r * r;
                    final_inliers += 1;
                }
            }
            if final_inliers > 0 {
                rms_residual_m = (final_sq / (final_inliers as f64)).sqrt();
                inlier_count = final_inliers;
            }
            converged = true;
            break;
        }
        prev_rms = rms_residual_m;
    }

    Ok(IcpReport {
        transform,
        rms_residual_m,
        iterations,
        converged,
        inlier_count,
    })
}

/// Fast `f64` 3D spatial hash grid for bounded nearest-neighbor queries.
struct SpatialHashGrid {
    inv_cell: f64,
    cell_size: f64,
    cells: HashMap<(i64, i64, i64), Vec<usize>>,
}

impl SpatialHashGrid {
    fn build(points: &[[f64; 3]], cell_size: f64) -> Self {
        let cell_size = cell_size.max(1e-6);
        let inv_cell = 1.0 / cell_size;
        let mut cells: HashMap<(i64, i64, i64), Vec<usize>> = HashMap::new();
        for (idx, &p) in points.iter().enumerate() {
            let key = Self::cell_key(p, inv_cell);
            cells.entry(key).or_default().push(idx);
        }
        Self {
            inv_cell,
            cell_size,
            cells,
        }
    }

    #[inline]
    fn cell_key(p: [f64; 3], inv_cell: f64) -> (i64, i64, i64) {
        (
            (p[0] * inv_cell).floor() as i64,
            (p[1] * inv_cell).floor() as i64,
            (p[2] * inv_cell).floor() as i64,
        )
    }

    fn nearest_within(
        &self,
        query: [f64; 3],
        points: &[[f64; 3]],
        max_dist_sq: f64,
    ) -> Option<(usize, f64)> {
        let (cx, cy, cz) = Self::cell_key(query, self.inv_cell);
        let max_r = (max_dist_sq.sqrt() * self.inv_cell).ceil() as i64;
        let mut best_idx = None;
        let mut best_d2 = max_dist_sq;

        for r in 0..=max_r {
            if best_idx.is_some() && r > 0 {
                let min_possible = ((r - 1) as f64) * self.cell_size;
                if min_possible * min_possible > best_d2 {
                    break;
                }
            }
            for dx in -r..=r {
                for dy in -r..=r {
                    for dz in -r..=r {
                        if r > 0 && dx.abs() != r && dy.abs() != r && dz.abs() != r {
                            continue;
                        }
                        if let Some(bucket) = self.cells.get(&(cx + dx, cy + dy, cz + dz)) {
                            for &idx in bucket {
                                let d2 = dist_sq3(query, points[idx]);
                                if d2 <= best_d2 {
                                    best_d2 = d2;
                                    best_idx = Some(idx);
                                }
                            }
                        }
                    }
                }
            }
        }
        best_idx.map(|idx| (idx, best_d2))
    }
}

/// Estimates unit surface normals via local k-NN PCA and 3x3 symmetric Jacobi eigendecomposition.
pub(crate) fn estimate_pca_normals(points: &[[f64; 3]], k: usize) -> Vec<[f64; 3]> {
    let n = points.len();
    if n == 0 {
        return Vec::new();
    }
    let k = k.clamp(3, n);

    let mut min_p = [f64::INFINITY; 3];
    let mut max_p = [f64::NEG_INFINITY; 3];
    for &p in points {
        for a in 0..3 {
            min_p[a] = min_p[a].min(p[a]);
            max_p[a] = max_p[a].max(p[a]);
        }
    }
    let span = [
        (max_p[0] - min_p[0]).max(1e-3),
        (max_p[1] - min_p[1]).max(1e-3),
        (max_p[2] - min_p[2]).max(1e-3),
    ];
    let max_span = span[0].max(span[1]).max(span[2]);
    let approx_spacing = (max_span / (n as f64).sqrt()).max(1e-3);
    let cell_size = (approx_spacing * 2.5).max(0.02);
    let grid = SpatialHashGrid::build(points, cell_size);

    let mut normals = Vec::with_capacity(n);
    let mut neighbors: Vec<(f64, usize)> = Vec::with_capacity(k * 4);

    for &p in points {
        neighbors.clear();
        let (cx, cy, cz) = SpatialHashGrid::cell_key(p, grid.inv_cell);
        let mut found_enough = false;
        for r in 0..=4i64 {
            for dx in -r..=r {
                for dy in -r..=r {
                    for dz in -r..=r {
                        if r > 0 && dx.abs() != r && dy.abs() != r && dz.abs() != r {
                            continue;
                        }
                        if let Some(bucket) = grid.cells.get(&(cx + dx, cy + dy, cz + dz)) {
                            for &j in bucket {
                                neighbors.push((dist_sq3(p, points[j]), j));
                            }
                        }
                    }
                }
            }
            if neighbors.len() >= k {
                found_enough = true;
                break;
            }
        }
        if !found_enough {
            neighbors.clear();
            for (j, &q) in points.iter().enumerate() {
                neighbors.push((dist_sq3(p, q), j));
            }
        }
        if neighbors.len() > k {
            neighbors.select_nth_unstable_by(k, |a, b| a.0.total_cmp(&b.0));
            neighbors.truncate(k);
        }

        let count = neighbors.len() as f64;
        let mut mean = [0.0; 3];
        for &(_, idx) in &neighbors {
            mean[0] += points[idx][0];
            mean[1] += points[idx][1];
            mean[2] += points[idx][2];
        }
        mean[0] /= count;
        mean[1] /= count;
        mean[2] /= count;

        let mut cov = [[0.0; 3]; 3];
        for &(_, idx) in &neighbors {
            let d = [
                points[idx][0] - mean[0],
                points[idx][1] - mean[1],
                points[idx][2] - mean[2],
            ];
            for row in 0..3 {
                for col in row..3 {
                    cov[row][col] += d[row] * d[col];
                }
            }
        }
        cov[1][0] = cov[0][1];
        cov[2][0] = cov[0][2];
        cov[2][1] = cov[1][2];

        let normal = smallest_eigenvector_sym3(cov);
        normals.push(normal);
    }

    normals
}

/// Computes the unit eigenvector corresponding to the smallest eigenvalue of a `3x3`
/// symmetric matrix using exact cyclic Jacobi rotations.
pub(crate) fn smallest_eigenvector_sym3(mut a: [[f64; 3]; 3]) -> [f64; 3] {
    let mut v = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

    for _ in 0..32 {
        // Find largest off-diagonal element.
        let mut p = 0usize;
        let mut q = 1usize;
        let mut max_off = a[0][1].abs();
        if a[0][2].abs() > max_off {
            max_off = a[0][2].abs();
            p = 0;
            q = 2;
        }
        if a[1][2].abs() > max_off {
            max_off = a[1][2].abs();
            p = 1;
            q = 2;
        }
        if max_off < 1e-15 {
            break;
        }

        let app = a[p][p];
        let aqq = a[q][q];
        let apq = a[p][q];
        let tau = (aqq - app) / (2.0 * apq);
        let t = if tau >= 0.0 {
            1.0 / (tau + (1.0 + tau * tau).sqrt())
        } else {
            -1.0 / (-tau + (1.0 + tau * tau).sqrt())
        };
        let c = 1.0 / (1.0 + t * t).sqrt();
        let s = t * c;

        a[p][p] = app - t * apq;
        a[q][q] = aqq + t * apq;
        a[p][q] = 0.0;
        a[q][p] = 0.0;

        for r in 0..3 {
            if r != p && r != q {
                let arp = a[r][p];
                let arq = a[r][q];
                a[r][p] = c * arp - s * arq;
                a[p][r] = a[r][p];
                a[r][q] = s * arp + c * arq;
                a[q][r] = a[r][q];
            }
        }
        for row in &mut v {
            let vrp = row[p];
            let vrq = row[q];
            row[p] = c * vrp - s * vrq;
            row[q] = s * vrp + c * vrq;
        }
    }

    let mut min_col = 0usize;
    if a[1][1] < a[min_col][min_col] {
        min_col = 1;
    }
    if a[2][2] < a[min_col][min_col] {
        min_col = 2;
    }
    let vec = [v[0][min_col], v[1][min_col], v[2][min_col]];
    normalize3(vec).unwrap_or([0.0, 0.0, 1.0])
}

/// Rodrigues exponential map `exp([omega]_x)` from `so(3)` to `SO(3)`.
fn rodrigues_exp(omega: [f64; 3]) -> [[f64; 3]; 3] {
    let theta_sq = omega[0] * omega[0] + omega[1] * omega[1] + omega[2] * omega[2];
    let (a, b) = if theta_sq < 1e-12 {
        (1.0 - theta_sq / 6.0, 0.5 - theta_sq / 24.0)
    } else {
        let theta = theta_sq.sqrt();
        (theta.sin() / theta, (1.0 - theta.cos()) / theta_sq)
    };

    let [wx, wy, wz] = omega;
    let k = [[0.0, -wz, wy], [wz, 0.0, -wx], [-wy, wx, 0.0]];
    let mut k2 = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            k2[i][j] = k[i][0] * k[0][j] + k[i][1] * k[1][j] + k[i][2] * k[2][j];
        }
    }

    let mut r = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            let eye = if i == j { 1.0 } else { 0.0 };
            r[i][j] = eye + a * k[i][j] + b * k2[i][j];
        }
    }
    r
}

/// Solves a `6x6` linear system `A x = b` via Gaussian elimination with partial pivoting.
fn solve_linear_6x6(mut a: [[f64; 6]; 6], mut b: [f64; 6]) -> Option<[f64; 6]> {
    for col in 0..6 {
        let mut pivot_row = col;
        let mut pivot_val = a[col][col].abs();
        for (row, a_row) in a.iter().enumerate().skip(col + 1) {
            let v = a_row[col].abs();
            if v > pivot_val {
                pivot_val = v;
                pivot_row = row;
            }
        }
        if pivot_val < 1e-14 || !pivot_val.is_finite() {
            return None;
        }
        if pivot_row != col {
            a.swap(col, pivot_row);
            b.swap(col, pivot_row);
        }

        let diag = a[col][col];
        for row in (col + 1)..6 {
            let factor = a[row][col] / diag;
            a[row][col] = 0.0;
            for k in (col + 1)..6 {
                a[row][k] -= factor * a[col][k];
            }
            b[row] -= factor * b[col];
        }
    }

    let mut x = [0.0f64; 6];
    for row in (0..6).rev() {
        let mut sum = b[row];
        for k in (row + 1)..6 {
            sum -= a[row][k] * x[k];
        }
        let val = sum / a[row][row];
        if !val.is_finite() {
            return None;
        }
        x[row] = val;
    }
    Some(x)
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
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    dx * dx + dy * dy + dz * dz
}

#[inline]
fn normalize3(v: [f64; 3]) -> Option<[f64; 3]> {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if len > 1e-15 && len.is_finite() {
        Some([v[0] / len, v[1] / len, v[2] / len])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{IcpConfig, RigidTransform3D, register_icp_point_to_plane};
    use crate::error::CivilError;
    use crate::octree::PointSample;

    fn sample(xyz_m: [f64; 3]) -> PointSample {
        PointSample {
            xyz_m,
            intensity: 100,
            classification: 1,
            rgb: [128, 128, 128],
        }
    }

    #[test]
    fn icp_point_to_plane_converges_on_rotated_translated_l_corner() -> Result<(), CivilError> {
        // Construct a 3-plane L-corner (floor z=0, wall x=0, wall y=0) constraining all 6 DoF.
        let mut target = Vec::new();
        for i in 1..=12usize {
            for j in 1..=12usize {
                let u = i as f64 * 0.25;
                let v = j as f64 * 0.25;
                target.push(sample([u, v, 0.0])); // floor
                target.push(sample([0.0, u, v])); // wall X=0
                target.push(sample([u, 0.0, v])); // wall Y=0
            }
        }

        // Apply known rigid perturbation: 5 deg rotation about Z + [0.12, -0.08, 0.05] m.
        let angle_rad = 5.0_f64.to_radians();
        let true_src_to_tgt =
            RigidTransform3D::from_rodrigues([0.0, 0.0, angle_rad], [0.12, -0.08, 0.05]);
        let tgt_to_src = true_src_to_tgt.inverse();

        let source: Vec<PointSample> = target
            .iter()
            .map(|p| sample(tgt_to_src.apply(p.xyz_m)))
            .collect();

        let config = IcpConfig {
            max_iterations: 60,
            tolerance_m: 1e-6,
            max_correspondence_dist_m: 1.5,
            normal_k_neighbors: 10,
        };

        let report = register_icp_point_to_plane(&source, &target, &config)?;
        assert!(report.converged, "ICP did not converge");
        assert!(
            report.rms_residual_m < 0.001,
            "ICP RMS residual {} m exceeds 1 mm",
            report.rms_residual_m
        );
        assert!(report.inlier_count >= source.len() * 9 / 10);

        // Verify recovered translation matches ground truth within 2 mm.
        for k in 0..3 {
            assert!(
                (report.transform.translation[k] - true_src_to_tgt.translation[k]).abs() < 2e-3,
                "translation[{k}] mismatch: got {}, expected {}",
                report.transform.translation[k],
                true_src_to_tgt.translation[k]
            );
        }

        Ok(())
    }
}
