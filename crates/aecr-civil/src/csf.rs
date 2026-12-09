//! Cloth Simulation Filter (CSF) for bare-earth ground point classification and TIN generation.
//!
//! Implements the inverted-surface cloth simulation algorithm: inverts point elevations (`-z`),
//! drapes a rigid spring-mass cloth grid under gravity over the inverted terrain height map,
//! classifies points within `class_threshold_m` of the settled cloth as ASPRS Class 2 ground
//! (`classification = 2`) versus off-ground (`classification = 1`), and optionally triangulates
//! the bare-earth points into a [`TinSurface`].

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::error::CivilError;
use crate::las::LAS_GROUND_CLASS;
use crate::octree::PointSample;
use crate::tin::TinSurface;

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

    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut max_inv_z = f64::NEG_INFINITY;

    for p in points {
        let [x, y, z] = p.xyz_m;
        if !x.is_finite() || !y.is_finite() || !z.is_finite() {
            return Err(CivilError::InvalidTerrain(
                "CSF input point coordinates must be finite".to_owned(),
            ));
        }
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
        max_inv_z = max_inv_z.max(-z);
    }

    let res = config.cloth_resolution_m;
    let origin_x = min_x - res;
    let origin_y = min_y - res;
    let nx = (((max_x - min_x) / res).ceil() as usize).saturating_add(3);
    let ny = (((max_y - min_y) / res).ceil() as usize).saturating_add(3);
    let total_nodes = nx.checked_mul(ny).ok_or_else(|| {
        CivilError::InvalidTerrain("CSF cloth grid dimensions overflow usize".to_owned())
    })?;
    if total_nodes > 4_000_000 {
        return Err(CivilError::InvalidTerrain(format!(
            "CSF cloth grid ({nx}x{ny} = {total_nodes} nodes) exceeds 4M node safety cap; increase cloth_resolution_m"
        )));
    }

    // Build inverted-terrain height map: ground has the largest (-z) value per cloth node.
    let mut terrain_inv_z = vec![f64::NEG_INFINITY; total_nodes];
    for p in points {
        let ix =
            (((p.xyz_m[0] - origin_x) / res).round() as isize).clamp(0, (nx - 1) as isize) as usize;
        let iy =
            (((p.xyz_m[1] - origin_y) / res).round() as isize).clamp(0, (ny - 1) as isize) as usize;
        let idx = iy * nx + ix;
        let inv_z = -p.xyz_m[2];
        if inv_z > terrain_inv_z[idx] {
            terrain_inv_z[idx] = inv_z;
        }
    }

    let init_z = max_inv_z + 2.0;
    let mut z = vec![init_z; total_nodes];
    let mut z_prev = vec![init_z; total_nodes];
    let mut movable = vec![true; total_nodes];

    let gravity_step = config.gravity * config.time_step * config.time_step;
    let damping = 0.01;
    let mut iterations = 0usize;

    for iter in 0..config.max_iterations {
        iterations = iter + 1;
        let mut max_delta = 0.0f64;

        // 1. Gravity displacement (Verlet step) in -inv_z direction.
        for idx in 0..total_nodes {
            if !movable[idx] {
                continue;
            }
            let cur = z[idx];
            let vel = (cur - z_prev[idx]) * (1.0 - damping);
            let next = cur + vel - gravity_step;
            z_prev[idx] = cur;
            z[idx] = next;
        }

        // 2. Internal spring-relaxation stiffness passes.
        for _ in 0..config.rigidness {
            // Horizontal springs.
            for iy in 0..ny {
                let row = iy * nx;
                for ix in 0..(nx - 1) {
                    relax_spring(&mut z, &movable, row + ix, row + ix + 1);
                }
            }
            // Vertical springs.
            for iy in 0..(ny - 1) {
                let row = iy * nx;
                let next_row = (iy + 1) * nx;
                for ix in 0..nx {
                    relax_spring(&mut z, &movable, row + ix, next_row + ix);
                }
            }
        }

        // 3. Clamp against local inverted terrain height map.
        for idx in 0..total_nodes {
            if !movable[idx] {
                continue;
            }
            let floor_z = terrain_inv_z[idx];
            if floor_z.is_finite() && z[idx] <= floor_z {
                z[idx] = floor_z;
                z_prev[idx] = floor_z;
                movable[idx] = false;
            }
            let delta = (z[idx] - z_prev[idx]).abs();
            if delta > max_delta {
                max_delta = delta;
            }
        }

        if max_delta < 1e-4 {
            break;
        }
    }

    // Classify input points by vertical distance to bilinearly interpolated cloth surface.
    let mut ground_indices = Vec::new();
    let mut off_ground_indices = Vec::new();
    let mut classified_points = Vec::with_capacity(points.len());

    for (idx, p) in points.iter().enumerate() {
        let cloth_inv_z =
            sample_cloth_bilinear(&z, nx, ny, origin_x, origin_y, res, p.xyz_m[0], p.xyz_m[1]);
        let cloth_z = -cloth_inv_z;
        let dz = (p.xyz_m[2] - cloth_z).abs();
        let mut updated = *p;
        if dz <= config.class_threshold_m {
            updated.classification = LAS_GROUND_CLASS;
            ground_indices.push(idx);
        } else {
            updated.classification = CSF_OFF_GROUND_CLASS;
            off_ground_indices.push(idx);
        }
        classified_points.push(updated);
    }

    Ok(CsfResult {
        ground_indices,
        off_ground_indices,
        classified_points,
        iterations,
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

#[inline]
fn relax_spring(z: &mut [f64], movable: &[bool], a: usize, b: usize) {
    let ma = movable[a];
    let mb = movable[b];
    if !ma && !mb {
        return;
    }
    let diff = z[b] - z[a];
    if ma && mb {
        let half = 0.5 * diff;
        z[a] += half;
        z[b] -= half;
    } else if ma {
        z[a] += 0.875 * diff;
    } else {
        z[b] -= 0.875 * diff;
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn sample_cloth_bilinear(
    z: &[f64],
    nx: usize,
    ny: usize,
    origin_x: f64,
    origin_y: f64,
    res: f64,
    x: f64,
    y: f64,
) -> f64 {
    let fx = ((x - origin_x) / res).clamp(0.0, (nx - 1) as f64);
    let fy = ((y - origin_y) / res).clamp(0.0, (ny - 1) as f64);
    let ix0 = (fx.floor() as usize).min(nx - 1);
    let iy0 = (fy.floor() as usize).min(ny - 1);
    let ix1 = (ix0 + 1).min(nx - 1);
    let iy1 = (iy0 + 1).min(ny - 1);
    let tx = fx - (ix0 as f64);
    let ty = fy - (iy0 as f64);

    let z00 = z[iy0 * nx + ix0];
    let z10 = z[iy0 * nx + ix1];
    let z01 = z[iy1 * nx + ix0];
    let z11 = z[iy1 * nx + ix1];

    let z0 = z00 + (z10 - z00) * tx;
    let z1 = z01 + (z11 - z01) * tx;
    z0 + (z1 - z0) * ty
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
