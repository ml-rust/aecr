//! Point-to-plane Iterative Closest Point (ICP) 3D scan registration.
//!
//! Delegates PCA surface normal estimation and `SE(3)` point-to-plane Gauss-Newton ICP
//! registration to `solvr::spatial::IcpAlgorithms` on `CpuRuntime`.

use numr::runtime::cpu::{CpuClient, CpuDevice, CpuRuntime};
use numr::tensor::Tensor;
use serde::{Deserialize, Serialize};
use solvr::spatial::{
    IcpAlgorithms, IcpConfig as SolvrIcpConfig, RigidTransform3D as SolvrRigidTransform3D,
};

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
        let tf = SolvrRigidTransform3D::from_rodrigues(omega, translation);
        Self {
            rotation: tf.rotation,
            translation: tf.translation,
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
    config.validate()?;
    if source.len() < 6 || target.len() < 6 {
        return Err(CivilError::InvalidTerrain(format!(
            "ICP requires at least 6 source and 6 target points, got source={}, target={}",
            source.len(),
            target.len()
        )));
    }
    let mut src_flat = Vec::with_capacity(source.len() * 3);
    for p in source {
        src_flat.extend_from_slice(&p.xyz_m);
    }
    let mut tgt_flat = Vec::with_capacity(target.len() * 3);
    for p in target {
        tgt_flat.extend_from_slice(&p.xyz_m);
    }
    register_icp_point_to_plane_flat(&src_flat, source.len(), &tgt_flat, target.len(), config)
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
    register_icp_point_to_plane_flat(
        source.as_flattened(),
        source.len(),
        target.as_flattened(),
        target.len(),
        config,
    )
}

fn register_icp_point_to_plane_flat(
    src_flat: &[f64],
    src_len: usize,
    tgt_flat: &[f64],
    tgt_len: usize,
    config: &IcpConfig,
) -> Result<IcpReport, CivilError> {
    let device = CpuDevice::new();
    let client = CpuClient::new(device.clone());
    let src_tensor = Tensor::<CpuRuntime>::from_slice(src_flat, &[src_len, 3], &device)
        .map_err(|e| CivilError::InvalidTerrain(e.to_string()))?;
    let tgt_tensor = Tensor::<CpuRuntime>::from_slice(tgt_flat, &[tgt_len, 3], &device)
        .map_err(|e| CivilError::InvalidTerrain(e.to_string()))?;
    let solvr_cfg = SolvrIcpConfig {
        max_iterations: config.max_iterations,
        tolerance: config.tolerance_m,
        max_correspondence_dist: config.max_correspondence_dist_m,
        normal_k_neighbors: config.normal_k_neighbors,
    };

    let result = client
        .register_icp_point_to_plane(&src_tensor, &tgt_tensor, &solvr_cfg)
        .map_err(|e| CivilError::InvalidTerrain(e.to_string()))?;

    Ok(IcpReport {
        transform: RigidTransform3D {
            rotation: result.transform.rotation,
            translation: result.transform.translation,
        },
        rms_residual_m: result.rms_residual,
        iterations: result.iterations,
        converged: result.converged,
        inlier_count: result.inlier_count,
    })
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
