//! Cloth Simulation Filter (CSF) for bare-earth ground point classification and TIN generation.
//!
//! Implements the inverted-surface cloth simulation algorithm: inverts point elevations (`-z`),
//! drapes a rigid spring-mass cloth grid under gravity over the inverted terrain height map,
//! classifies points within `class_threshold_m` of the settled cloth as ASPRS Class 2 ground
//! (`classification = 2`) versus off-ground (`classification = 1`), and optionally triangulates
//! the bare-earth points into a [`TinSurface`].

use std::collections::HashMap;

use crate::error::CivilError;
use crate::las::LAS_GROUND_CLASS;
use crate::octree::PointSample;
use crate::tin::TinSurface;
use numr::runtime::cpu::{CpuClient, CpuDevice, CpuRuntime};
use numr::tensor::Tensor;
use serde::{Deserialize, Serialize};
use solvr::spatial::{CsfAlgorithms, CsfConfig as SolvrCsfConfig};

/// ASPRS classification code assigned to off-ground (unclassified) points by CSF.
pub const CSF_OFF_GROUND_CLASS: u8 = 1;

/// Configuration parameters for the Cloth Simulation Filter ([`classify_ground_csf`]).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CsfConfig {
    /// Horizontal spacing between adjacent cloth particles in meters (`> 0.0`).
    pub cloth_resolution_m: f64,
    /// Number of internal spring-relaxation stiffness passes per iteration (`1..=3`).
    pub rigidness: usize,
    /// Integration time step `dt` (`> 0.0`).
    pub time_step: f64,
    /// Gravity acceleration scale applied per step (`> 0.0`).
    pub gravity: f64,
    /// Maximum cloth settling iterations (`>= 1`).
    pub max_iterations: usize,
    /// Maximum vertical distance in meters from the cloth surface to classify as ground (`> 0.0`).
    pub class_threshold_m: f64,
}

impl Default for CsfConfig {
    fn default() -> Self {
        Self {
            cloth_resolution_m: 1.0,
            rigidness: 2,
            time_step: 0.65,
            gravity: 0.2,
            max_iterations: 500,
            class_threshold_m: 0.5,
        }
    }
}

impl CsfConfig {
    /// Validates CSF simulation parameters.
    pub fn validate(&self) -> Result<(), CivilError> {
        if !self.cloth_resolution_m.is_finite() || self.cloth_resolution_m <= 0.0 {
            return Err(CivilError::InvalidTerrain(format!(
                "CSF cloth_resolution_m must be finite and > 0, got {}",
                self.cloth_resolution_m
            )));
        }
        if !(1..=3).contains(&self.rigidness) {
            return Err(CivilError::InvalidTerrain(format!(
                "CSF rigidness must be in 1..=3, got {}",
                self.rigidness
            )));
        }
        if !self.time_step.is_finite() || self.time_step <= 0.0 {
            return Err(CivilError::InvalidTerrain(format!(
                "CSF time_step must be finite and > 0, got {}",
                self.time_step
            )));
        }
        if !self.gravity.is_finite() || self.gravity <= 0.0 {
            return Err(CivilError::InvalidTerrain(format!(
                "CSF gravity must be finite and > 0, got {}",
                self.gravity
            )));
        }
        if self.max_iterations == 0 {
            return Err(CivilError::InvalidTerrain(
                "CSF max_iterations must be >= 1".to_owned(),
            ));
        }
        if !self.class_threshold_m.is_finite() || self.class_threshold_m <= 0.0 {
            return Err(CivilError::InvalidTerrain(format!(
                "CSF class_threshold_m must be finite and > 0, got {}",
                self.class_threshold_m
            )));
        }
        Ok(())
    }
}

/// Output of bare-earth ground classification via [`classify_ground_csf`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CsfResult {
    /// Indices into the input point slice classified as bare-earth ground (`classification = 2`).
    pub ground_indices: Vec<usize>,
    /// Indices into the input point slice classified as off-ground (`classification = 1`).
    pub off_ground_indices: Vec<usize>,
    /// Copy of input points with updated ASPRS `classification` (`2` = ground, `1` = off-ground).
    pub classified_points: Vec<PointSample>,
    /// Number of cloth simulation iterations executed before convergence or cap.
    pub iterations: usize,
}

/// Classifies `points` into bare-earth ground (`classification = 2`) and off-ground
/// (`classification = 1`) using the Cloth Simulation Filter.
pub fn classify_ground_csf(
    points: &[PointSample],
    config: &CsfConfig,
) -> Result<CsfResult, CivilError> {
    config.validate()?;
    if points.is_empty() {
        return Err(CivilError::InvalidTerrain(
            "CSF requires at least 1 input point".to_owned(),
        ));
    }

    let mut flat = Vec::with_capacity(points.len() * 3);
    for p in points {
        flat.extend_from_slice(&p.xyz_m);
    }

    let device = CpuDevice::new();
    let client = CpuClient::new(device.clone());
    let pts_tensor = Tensor::<CpuRuntime>::from_slice(&flat, &[points.len(), 3], &device)
        .map_err(|e| CivilError::InvalidTerrain(e.to_string()))?;
    let solvr_cfg = SolvrCsfConfig {
        cloth_resolution: config.cloth_resolution_m,
        rigidness: config.rigidness,
        time_step: config.time_step,
        gravity: config.gravity,
        max_iterations: config.max_iterations,
        class_threshold: config.class_threshold_m,
    };

    let solvr_res = client
        .classify_ground_csf(&pts_tensor, &solvr_cfg)
        .map_err(|e| CivilError::InvalidTerrain(e.to_string()))?;

    let classified_points = points
        .iter()
        .zip(solvr_res.ground_mask.iter())
        .map(|(p, &is_ground)| {
            let mut updated = *p;
            updated.classification = if is_ground {
                LAS_GROUND_CLASS
            } else {
                CSF_OFF_GROUND_CLASS
            };
            updated
        })
        .collect();

    Ok(CsfResult {
        ground_indices: solvr_res.ground_indices,
        off_ground_indices: solvr_res.off_ground_indices,
        classified_points,
        iterations: solvr_res.iterations,
    })
}

/// Runs [`classify_ground_csf`] and constructs a Delaunay [`TinSurface`] from the extracted
/// bare-earth ground points (deduplicating co-located XY coordinates by retaining the lowest Z).
pub fn build_ground_tin_from_csf(
    points: &[PointSample],
    config: &CsfConfig,
) -> Result<(CsfResult, TinSurface), CivilError> {
    let result = classify_ground_csf(points, config)?;
    if result.ground_indices.len() < 3 {
        return Err(CivilError::InvalidTerrain(format!(
            "CSF extracted only {} ground points; TIN requires at least 3",
            result.ground_indices.len()
        )));
    }

    // Deduplicate XY coordinates within 1e-6 m, retaining the lowest bare-earth elevation.
    let mut unique_xy: HashMap<(i64, i64), [f64; 3]> =
        HashMap::with_capacity(result.ground_indices.len());
    for &idx in &result.ground_indices {
        let p = points[idx].xyz_m;
        let key = ((p[0] * 1e6).round() as i64, (p[1] * 1e6).round() as i64);
        unique_xy
            .entry(key)
            .and_modify(|existing| {
                if p[2] < existing[2] {
                    *existing = p;
                }
            })
            .or_insert(p);
    }

    let mut ground_xyz: Vec<[f64; 3]> = unique_xy.into_values().collect();
    // Deterministic ordering for reproducible Delaunay triangulation.
    ground_xyz.sort_unstable_by(|a, b| {
        a[0].total_cmp(&b[0])
            .then_with(|| a[1].total_cmp(&b[1]))
            .then_with(|| a[2].total_cmp(&b[2]))
    });

    let tin = TinSurface::from_points_delaunay(&ground_xyz)?;
    Ok((result, tin))
}

#[cfg(test)]
mod tests {
    use super::{CsfConfig, build_ground_tin_from_csf};
    use crate::error::CivilError;
    use crate::las::LAS_GROUND_CLASS;
    use crate::octree::PointSample;

    #[test]
    fn csf_classifies_sloped_terrain_vs_building_and_vegetation_and_builds_tin()
    -> Result<(), CivilError> {
        let mut points = Vec::new();
        let mut is_true_ground = Vec::new();

        // 1. Sloped bare-earth terrain over [0..30] x [0..30] m with 1 m spacing.
        for ix in 0..=30usize {
            for iy in 0..=30usize {
                let x = ix as f64;
                let y = iy as f64;
                let ground_z = 10.0 + 0.08 * x + 0.05 * y;

                // Building footprint at [10..16] x [10..16] replaces ground points with roof.
                if (10..=16).contains(&ix) && (10..=16).contains(&iy) {
                    points.push(PointSample {
                        xyz_m: [x, y, ground_z + 8.0],
                        intensity: 150,
                        classification: 0,
                        rgb: [180, 180, 180],
                    });
                    is_true_ground.push(false);
                } else {
                    points.push(PointSample {
                        xyz_m: [x, y, ground_z],
                        intensity: 100,
                        classification: 0,
                        rgb: [120, 90, 60],
                    });
                    is_true_ground.push(true);
                }
            }
        }

        // 2. Elevated vegetation canopy points scattered above terrain.
        for i in 0..60usize {
            let x = 2.0 + ((i * 7) % 26) as f64 + 0.3;
            let y = 2.0 + ((i * 11) % 26) as f64 + 0.4;
            let ground_z = 10.0 + 0.08 * x + 0.05 * y;
            let canopy_h = 3.5 + (i % 5) as f64 * 0.8;
            points.push(PointSample {
                xyz_m: [x, y, ground_z + canopy_h],
                intensity: 80,
                classification: 0,
                rgb: [40, 140, 50],
            });
            is_true_ground.push(false);
        }

        let config = CsfConfig {
            cloth_resolution_m: 1.0,
            rigidness: 3,
            time_step: 0.65,
            gravity: 0.2,
            max_iterations: 400,
            class_threshold_m: 0.5,
        };

        let (res, tin) = build_ground_tin_from_csf(&points, &config)?;
        assert!(!res.ground_indices.is_empty());
        assert!(!res.off_ground_indices.is_empty());

        let mut tp = 0usize;
        let mut fp = 0usize;
        let mut fn_count = 0usize;
        for (idx, &truth) in is_true_ground.iter().enumerate() {
            let pred = res.classified_points[idx].classification == LAS_GROUND_CLASS;
            match (pred, truth) {
                (true, true) => tp += 1,
                (true, false) => fp += 1,
                (false, true) => fn_count += 1,
                (false, false) => {}
            }
        }
        let precision = tp as f64 / (tp + fp).max(1) as f64;
        let recall = tp as f64 / (tp + fn_count).max(1) as f64;
        let f1 = 2.0 * precision * recall / (precision + recall).max(1e-12);
        assert!(
            f1 > 0.95,
            "CSF ground F1 ({f1:.4}) below 0.95 (tp={tp}, fp={fp}, fn={fn_count})"
        );

        // Verify valid TinSurface was built and evaluates accurately on the sloped ground.
        assert!(!tin.triangles.is_empty());
        let eval_z = tin.sample_elevation(5.5, 5.5).ok_or_else(|| {
            CivilError::InvalidTerrain("TIN failed to evaluate at (5.5, 5.5)".to_owned())
        })?;
        let expected_z = 10.0 + 0.08 * 5.5 + 0.05 * 5.5;
        assert!(
            (eval_z - expected_z).abs() < 0.05,
            "TIN elevation {eval_z} deviates from expected {expected_z}"
        );

        Ok(())
    }
}
