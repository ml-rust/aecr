//! Tile-local normal-guided RANSAC Scan-to-BIM primitive extraction (planes and cylinders)
//! with `rayon` tile parallelism and cross-tile coplanar/coaxial merging.

use std::collections::BTreeMap;

use numr::runtime::cpu::{CpuClient, CpuDevice, CpuRuntime};
use numr::tensor::Tensor;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use solvr::spatial::{IcpAlgorithms, RansacAlgorithms, RansacConfig as SolvrRansacConfig};

use crate::error::CivilError;
use crate::octree::OctreeTile;

/// Configuration for tile-local RANSAC Scan-to-BIM extraction ([`extract_primitives_from_tiles`]).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RansacConfig {
    /// Deterministic voxel grid leaf size in meters for per-tile downsampling (`> 0.0`).
    pub voxel_size_m: f64,
    /// Number of nearest neighbors used for per-tile PCA normal estimation (`>= 3`).
    pub normal_k_neighbors: usize,
    /// Maximum point-to-plane distance in meters for plane inliers (`> 0.0`).
    pub plane_distance_threshold_m: f64,
    /// Maximum radial distance error in meters for cylinder inliers (`> 0.0`).
    pub cylinder_distance_threshold_m: f64,
    /// Maximum angle in degrees between point normal and candidate primitive normal (`(0, 90)`).
    pub normal_angle_threshold_deg: f64,
    /// Minimum inlier count to accept an extracted plane (`>= 3`).
    pub min_plane_inliers: usize,
    /// Minimum inlier count to accept an extracted cylinder (`>= 6`).
    pub min_cylinder_inliers: usize,
    /// Maximum RANSAC trials per plane extraction round (`>= 1`).
    pub max_plane_iterations: usize,
    /// Maximum RANSAC trials per cylinder extraction round (`>= 1`).
    pub max_cylinder_iterations: usize,
    /// Minimum accepted cylinder radius in meters (`> 0.0`).
    pub min_cylinder_radius_m: f64,
    /// Maximum accepted cylinder radius in meters (`> min_cylinder_radius_m`).
    pub max_cylinder_radius_m: f64,
    /// Maximum angle in degrees for cross-tile coplanar/coaxial primitive merging.
    pub merge_angle_deg: f64,
    /// Maximum plane/axis/radius offset in meters for cross-tile primitive merging.
    pub merge_offset_m: f64,
    /// Deterministic PRNG seed for reproducible RANSAC sampling.
    pub seed: u64,
}

impl Default for RansacConfig {
    fn default() -> Self {
        Self {
            voxel_size_m: 0.03,
            normal_k_neighbors: 12,
            plane_distance_threshold_m: 0.015,
            cylinder_distance_threshold_m: 0.015,
            normal_angle_threshold_deg: 15.0,
            min_plane_inliers: 40,
            min_cylinder_inliers: 30,
            max_plane_iterations: 400,
            max_cylinder_iterations: 600,
            min_cylinder_radius_m: 0.025,
            max_cylinder_radius_m: 1.0,
            merge_angle_deg: 3.0,
            merge_offset_m: 0.020,
            seed: 0xAEC2_2026,
        }
    }
}

impl RansacConfig {
    /// Validates RANSAC primitive extraction parameters.
    pub fn validate(&self) -> Result<(), CivilError> {
        if !self.voxel_size_m.is_finite() || self.voxel_size_m <= 0.0 {
            return Err(CivilError::InvalidTerrain(format!(
                "RANSAC voxel_size_m must be finite and > 0, got {}",
                self.voxel_size_m
            )));
        }
        if self.normal_k_neighbors < 3 {
            return Err(CivilError::InvalidTerrain(format!(
                "RANSAC normal_k_neighbors must be >= 3, got {}",
                self.normal_k_neighbors
            )));
        }
        if !self.plane_distance_threshold_m.is_finite() || self.plane_distance_threshold_m <= 0.0 {
            return Err(CivilError::InvalidTerrain(
                "RANSAC plane_distance_threshold_m must be finite and > 0".to_owned(),
            ));
        }
        if !self.cylinder_distance_threshold_m.is_finite()
            || self.cylinder_distance_threshold_m <= 0.0
        {
            return Err(CivilError::InvalidTerrain(
                "RANSAC cylinder_distance_threshold_m must be finite and > 0".to_owned(),
            ));
        }
        if !self.normal_angle_threshold_deg.is_finite()
            || self.normal_angle_threshold_deg <= 0.0
            || self.normal_angle_threshold_deg >= 90.0
        {
            return Err(CivilError::InvalidTerrain(
                "RANSAC normal_angle_threshold_deg must be in (0, 90)".to_owned(),
            ));
        }
        if self.min_plane_inliers < 3 || self.min_cylinder_inliers < 6 {
            return Err(CivilError::InvalidTerrain(
                "RANSAC requires min_plane_inliers >= 3 and min_cylinder_inliers >= 6".to_owned(),
            ));
        }
        if self.max_plane_iterations == 0 || self.max_cylinder_iterations == 0 {
            return Err(CivilError::InvalidTerrain(
                "RANSAC iteration limits must be >= 1".to_owned(),
            ));
        }
        if !self.min_cylinder_radius_m.is_finite()
            || !self.max_cylinder_radius_m.is_finite()
            || self.min_cylinder_radius_m <= 0.0
            || self.max_cylinder_radius_m <= self.min_cylinder_radius_m
        {
            return Err(CivilError::InvalidTerrain(
                "RANSAC cylinder radius bounds must satisfy 0 < min < max".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Extracted planar architectural/structural primitive (wall or slab).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ExtractedPlane {
    /// Canonicalized unit plane normal `[nx, ny, nz]`.
    pub normal: [f64; 3],
    /// Signed plane offset `d = dot(normal, p)` in meters.
    pub offset_m: f64,
    /// Mean world coordinate of all supporting inliers in meters.
    pub centroid_m: [f64; 3],
    /// Minimum world AABB corner of supporting inliers in meters.
    pub aabb_min_m: [f64; 3],
    /// Maximum world AABB corner of supporting inliers in meters.
    pub aabb_max_m: [f64; 3],
    /// Total number of supporting inlier points across merged tiles.
    pub inlier_count: usize,
    /// Root-mean-square orthogonal point-to-plane residual in meters.
    pub rms_error_m: f64,
}

/// Extracted cylindrical MEP/structural primitive (pipe or circular column).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ExtractedCylinder {
    /// Midpoint on the cylinder centerline axis in world meters.
    pub axis_origin_m: [f64; 3],
    /// Canonicalized unit cylinder axis direction `[ax, ay, az]`.
    pub axis_dir: [f64; 3],
    /// Fitted cylinder radius in meters.
    pub radius_m: f64,
    /// Axial span of supporting inliers along `axis_dir` in meters.
    pub length_m: f64,
    /// Total number of supporting inlier points across merged tiles.
    pub inlier_count: usize,
    /// Root-mean-square radial residual in meters.
    pub rms_error_m: f64,
}

/// Merged Scan-to-BIM geometric primitives extracted from a slice of [`OctreeTile`] payloads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScanToBimExtraction {
    /// Coplanar-merged planar primitives sorted by descending `inlier_count`.
    pub planes: Vec<ExtractedPlane>,
    /// Coaxial-merged cylindrical primitives sorted by descending `inlier_count`.
    pub cylinders: Vec<ExtractedCylinder>,
    /// Number of input octree tiles processed.
    pub tiles_processed: usize,
}

/// Extracts planar (walls/slabs) and cylindrical (pipes/columns) BIM primitives from `tiles`
/// in parallel using tile-local voxel downsampling, PCA normals, and normal-guided RANSAC,
/// then merges coplanar planes and coaxial cylinders across tile boundaries.
pub fn extract_primitives_from_tiles(
    tiles: &[OctreeTile],
    config: &RansacConfig,
) -> Result<ScanToBimExtraction, CivilError> {
    config.validate()?;

    let per_tile: Vec<(Vec<ExtractedPlane>, Vec<ExtractedCylinder>)> = tiles
        .par_iter()
        .map(|tile| extract_tile_primitives(tile, config))
        .collect::<Result<Vec<_>, CivilError>>()?;

    let mut raw_planes = Vec::new();
    let mut raw_cylinders = Vec::new();
    for (p, c) in per_tile {
        raw_planes.extend(p);
        raw_cylinders.extend(c);
    }

    let planes = merge_coplanar_planes(raw_planes, config.merge_angle_deg, config.merge_offset_m);
    let cylinders =
        merge_coaxial_cylinders(raw_cylinders, config.merge_angle_deg, config.merge_offset_m);

    Ok(ScanToBimExtraction {
        planes,
        cylinders,
        tiles_processed: tiles.len(),
    })
}

fn extract_tile_primitives(
    tile: &OctreeTile,
    config: &RansacConfig,
) -> Result<(Vec<ExtractedPlane>, Vec<ExtractedCylinder>), CivilError> {
    let pts = voxel_downsample_tile(tile, config.voxel_size_m);
    if pts.len() < config.min_plane_inliers.min(config.min_cylinder_inliers) {
        return Ok((Vec::new(), Vec::new()));
    }

    let device = CpuDevice::new();
    let client = CpuClient::new(device.clone());
    let pts_tensor = Tensor::<CpuRuntime>::from_slice(pts.as_flattened(), &[pts.len(), 3], &device)
        .map_err(|e| CivilError::InvalidTerrain(e.to_string()))?;
    let Ok(normals_tensor) =
        client.estimate_normals(&pts_tensor, config.normal_k_neighbors.min(pts.len()))
    else {
        return Ok((Vec::new(), Vec::new()));
    };
    let normals_flat = normals_tensor.to_vec::<f64>();
    let normals = normals_flat.as_chunks::<3>().0;

    let mut active: Vec<usize> = (0..pts.len()).collect();
    let mut round_seed = config.seed ^ tile.tile_id.wrapping_mul(0x9E37_79B9_7F4A_7C15);

    let build_active_tensors =
        |active: &[usize]| -> Result<(Tensor<CpuRuntime>, Tensor<CpuRuntime>), CivilError> {
            let mut p_flat = Vec::with_capacity(active.len() * 3);
            let mut n_flat = Vec::with_capacity(active.len() * 3);
            for &idx in active {
                p_flat.extend_from_slice(&pts[idx]);
                n_flat.extend_from_slice(&normals[idx]);
            }
            let p_tensor = Tensor::<CpuRuntime>::from_slice(&p_flat, &[active.len(), 3], &device)
                .map_err(|e| CivilError::InvalidTerrain(e.to_string()))?;
            let n_tensor = Tensor::<CpuRuntime>::from_slice(&n_flat, &[active.len(), 3], &device)
                .map_err(|e| CivilError::InvalidTerrain(e.to_string()))?;
            Ok((p_tensor, n_tensor))
        };

    let mut planes = Vec::new();
    while active.len() >= config.min_plane_inliers {
        let (act_pts, act_norms) = build_active_tensors(&active)?;
        let solvr_cfg = SolvrRansacConfig {
            distance_threshold: config.plane_distance_threshold_m,
            normal_angle_threshold_deg: config.normal_angle_threshold_deg,
            min_inliers: config.min_plane_inliers,
            max_iterations: config.max_plane_iterations,
            min_radius: config.min_cylinder_radius_m,
            max_radius: config.max_cylinder_radius_m,
            normal_k_neighbors: config.normal_k_neighbors.min(active.len()),
            seed: round_seed,
        };
        round_seed = round_seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let Ok(Some(fit)) = client.fit_plane_ransac(&act_pts, Some(&act_norms), &solvr_cfg) else {
            break;
        };
        let mut aabb_min_m = [f64::INFINITY; 3];
        let mut aabb_max_m = [f64::NEG_INFINITY; 3];
        for &pos in &fit.inlier_indices {
            let p = pts[active[pos]];
            for axis in 0..3 {
                aabb_min_m[axis] = aabb_min_m[axis].min(p[axis]);
                aabb_max_m[axis] = aabb_max_m[axis].max(p[axis]);
            }
        }
        planes.push(ExtractedPlane {
            normal: fit.normal,
            offset_m: fit.offset,
            centroid_m: fit.centroid,
            aabb_min_m,
            aabb_max_m,
            inlier_count: fit.inlier_indices.len(),
            rms_error_m: fit.rms_residual,
        });
        remove_sorted_positions(&mut active, &fit.inlier_indices);
    }

    let mut cylinders = Vec::new();
    while active.len() >= config.min_cylinder_inliers {
        let (act_pts, act_norms) = build_active_tensors(&active)?;
        let solvr_cfg = SolvrRansacConfig {
            distance_threshold: config.cylinder_distance_threshold_m,
            normal_angle_threshold_deg: config.normal_angle_threshold_deg,
            min_inliers: config.min_cylinder_inliers,
            max_iterations: config.max_cylinder_iterations,
            min_radius: config.min_cylinder_radius_m,
            max_radius: config.max_cylinder_radius_m,
            normal_k_neighbors: config.normal_k_neighbors.min(active.len()),
            seed: round_seed,
        };
        round_seed = round_seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let Ok(Some(fit)) = client.fit_cylinder_ransac(&act_pts, Some(&act_norms), &solvr_cfg)
        else {
            break;
        };
        let t_mid = 0.5 * (fit.height_min + fit.height_max);
        let axis_origin_m = add3(fit.axis_point, scale3(fit.axis_dir, t_mid));
        let length_m = (fit.height_max - fit.height_min).max(0.0);
        cylinders.push(ExtractedCylinder {
            axis_origin_m,
            axis_dir: fit.axis_dir,
            radius_m: fit.radius,
            length_m,
            inlier_count: fit.inlier_indices.len(),
            rms_error_m: fit.rms_residual,
        });
        remove_sorted_positions(&mut active, &fit.inlier_indices);
    }

    Ok((planes, cylinders))
}

fn voxel_downsample_tile(tile: &OctreeTile, voxel_size_m: f64) -> Vec<[f64; 3]> {
    let inv = 1.0 / voxel_size_m;
    let mut voxels: BTreeMap<(i64, i64, i64), ([f64; 3], usize)> = BTreeMap::new();
    for idx in 0..tile.len() {
        let Some(p) = tile.reconstruct_world_m(idx) else {
            continue;
        };
        let key = (
            (p[0] * inv).floor() as i64,
            (p[1] * inv).floor() as i64,
            (p[2] * inv).floor() as i64,
        );
        voxels
            .entry(key)
            .and_modify(|(sum, count)| {
                sum[0] += p[0];
                sum[1] += p[1];
                sum[2] += p[2];
                *count += 1;
            })
            .or_insert((p, 1));
    }
    voxels
        .into_values()
        .map(|(sum, count)| {
            let inv_c = 1.0 / (count as f64);
            [sum[0] * inv_c, sum[1] * inv_c, sum[2] * inv_c]
        })
        .collect()
}

fn merge_coplanar_planes(
    mut planes: Vec<ExtractedPlane>,
    merge_angle_deg: f64,
    merge_offset_m: f64,
) -> Vec<ExtractedPlane> {
    planes.sort_unstable_by_key(|a| std::cmp::Reverse(a.inlier_count));
    let cos_merge = merge_angle_deg.to_radians().cos();
    let mut merged: Vec<ExtractedPlane> = Vec::new();

    for cand in planes {
        let mut target_idx = None;
        for (idx, existing) in merged.iter().enumerate() {
            let dot = dot3(existing.normal, cand.normal);
            if dot.abs() < cos_merge {
                continue;
            }
            let d1 = (dot3(existing.normal, cand.centroid_m) - existing.offset_m).abs();
            let d2 = (dot3(cand.normal, existing.centroid_m) - cand.offset_m).abs();
            if d1 <= merge_offset_m && d2 <= merge_offset_m {
                target_idx = Some(idx);
                break;
            }
        }

        if let Some(idx) = target_idx {
            let e = &mut merged[idx];
            let w1 = e.inlier_count as f64;
            let w2 = cand.inlier_count as f64;
            let w_tot = w1 + w2;
            let sign = if dot3(e.normal, cand.normal) >= 0.0 {
                1.0
            } else {
                -1.0
            };
            let blended_n = [
                e.normal[0] * w1 + sign * cand.normal[0] * w2,
                e.normal[1] * w1 + sign * cand.normal[1] * w2,
                e.normal[2] * w1 + sign * cand.normal[2] * w2,
            ];
            let normal = canonicalize_dir(normalize3(blended_n).unwrap_or(e.normal));
            let centroid_m = [
                (e.centroid_m[0] * w1 + cand.centroid_m[0] * w2) / w_tot,
                (e.centroid_m[1] * w1 + cand.centroid_m[1] * w2) / w_tot,
                (e.centroid_m[2] * w1 + cand.centroid_m[2] * w2) / w_tot,
            ];
            let offset_m = dot3(normal, centroid_m);
            let aabb_min_m = [
                e.aabb_min_m[0].min(cand.aabb_min_m[0]),
                e.aabb_min_m[1].min(cand.aabb_min_m[1]),
                e.aabb_min_m[2].min(cand.aabb_min_m[2]),
            ];
            let aabb_max_m = [
                e.aabb_max_m[0].max(cand.aabb_max_m[0]),
                e.aabb_max_m[1].max(cand.aabb_max_m[1]),
                e.aabb_max_m[2].max(cand.aabb_max_m[2]),
            ];
            let rms_error_m = ((w1 * e.rms_error_m * e.rms_error_m
                + w2 * cand.rms_error_m * cand.rms_error_m)
                / w_tot)
                .sqrt();
            *e = ExtractedPlane {
                normal,
                offset_m,
                centroid_m,
                aabb_min_m,
                aabb_max_m,
                inlier_count: e.inlier_count + cand.inlier_count,
                rms_error_m,
            };
        } else {
            merged.push(cand);
        }
    }

    merged.sort_unstable_by_key(|a| std::cmp::Reverse(a.inlier_count));
    merged
}

fn merge_coaxial_cylinders(
    mut cylinders: Vec<ExtractedCylinder>,
    merge_angle_deg: f64,
    merge_offset_m: f64,
) -> Vec<ExtractedCylinder> {
    cylinders.sort_unstable_by_key(|a| std::cmp::Reverse(a.inlier_count));
    let cos_merge = merge_angle_deg.to_radians().cos();
    let mut merged: Vec<ExtractedCylinder> = Vec::new();

    for cand in cylinders {
        let mut target_idx = None;
        for (idx, existing) in merged.iter().enumerate() {
            let dot = dot3(existing.axis_dir, cand.axis_dir);
            if dot.abs() < cos_merge {
                continue;
            }
            if (existing.radius_m - cand.radius_m).abs() > merge_offset_m {
                continue;
            }
            let diff = sub3(cand.axis_origin_m, existing.axis_origin_m);
            let axial = dot3(diff, existing.axis_dir);
            let perp = sub3(diff, scale3(existing.axis_dir, axial));
            if norm3(perp) <= merge_offset_m {
                target_idx = Some(idx);
                break;
            }
        }

        if let Some(idx) = target_idx {
            let e = &mut merged[idx];
            let w1 = e.inlier_count as f64;
            let w2 = cand.inlier_count as f64;
            let w_tot = w1 + w2;
            let sign = if dot3(e.axis_dir, cand.axis_dir) >= 0.0 {
                1.0
            } else {
                -1.0
            };
            let blended_dir = [
                e.axis_dir[0] * w1 + sign * cand.axis_dir[0] * w2,
                e.axis_dir[1] * w1 + sign * cand.axis_dir[1] * w2,
                e.axis_dir[2] * w1 + sign * cand.axis_dir[2] * w2,
            ];
            let axis_dir = canonicalize_dir(normalize3(blended_dir).unwrap_or(e.axis_dir));
            let base = [
                (e.axis_origin_m[0] * w1 + cand.axis_origin_m[0] * w2) / w_tot,
                (e.axis_origin_m[1] * w1 + cand.axis_origin_m[1] * w2) / w_tot,
                (e.axis_origin_m[2] * w1 + cand.axis_origin_m[2] * w2) / w_tot,
            ];
            // Combine axial intervals along merged axis_dir.
            let t1_mid = dot3(sub3(e.axis_origin_m, base), axis_dir);
            let t2_mid = dot3(sub3(cand.axis_origin_m, base), axis_dir);
            let t_min = (t1_mid - 0.5 * e.length_m).min(t2_mid - 0.5 * cand.length_m);
            let t_max = (t1_mid + 0.5 * e.length_m).max(t2_mid + 0.5 * cand.length_m);
            let axis_origin_m = add3(base, scale3(axis_dir, 0.5 * (t_min + t_max)));
            let length_m = (t_max - t_min).max(0.0);
            let radius_m = (e.radius_m * w1 + cand.radius_m * w2) / w_tot;
            let rms_error_m = ((w1 * e.rms_error_m * e.rms_error_m
                + w2 * cand.rms_error_m * cand.rms_error_m)
                / w_tot)
                .sqrt();

            *e = ExtractedCylinder {
                axis_origin_m,
                axis_dir,
                radius_m,
                length_m,
                inlier_count: e.inlier_count + cand.inlier_count,
                rms_error_m,
            };
        } else {
            merged.push(cand);
        }
    }

    merged.sort_unstable_by_key(|a| std::cmp::Reverse(a.inlier_count));
    merged
}

fn remove_sorted_positions(active: &mut Vec<usize>, sorted_pos: &[usize]) {
    if sorted_pos.is_empty() {
        return;
    }
    let mut skip_cursor = 0usize;
    let mut write_idx = 0usize;
    for read_idx in 0..active.len() {
        if skip_cursor < sorted_pos.len() && sorted_pos[skip_cursor] == read_idx {
            skip_cursor += 1;
        } else {
            active[write_idx] = active[read_idx];
            write_idx += 1;
        }
    }
    active.truncate(write_idx);
}

#[inline]
fn canonicalize_dir(v: [f64; 3]) -> [f64; 3] {
    let mut best_idx = 0usize;
    let mut best_abs = v[0].abs();
    for (i, &val) in v.iter().enumerate().skip(1) {
        let a = val.abs();
        if a > best_abs {
            best_abs = a;
            best_idx = i;
        }
    }
    if best_abs > 0.0 && v[best_idx] < 0.0 {
        [-v[0], -v[1], -v[2]]
    } else {
        v
    }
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
fn norm3(v: [f64; 3]) -> f64 {
    dot3(v, v).sqrt()
}

#[inline]
fn normalize3(v: [f64; 3]) -> Option<[f64; 3]> {
    let len = norm3(v);
    if len > 1e-15 && len.is_finite() {
        Some([v[0] / len, v[1] / len, v[2] / len])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use std::f64::consts::TAU;

    use super::{RansacConfig, dot3, extract_primitives_from_tiles};
    use crate::error::CivilError;
    use crate::octree::OctreeTile;

    fn make_tile(tile_id: u64, pts: &[[f64; 3]]) -> OctreeTile {
        let mut aabb_min = [f64::INFINITY; 3];
        let mut aabb_max = [f64::NEG_INFINITY; 3];
        for &p in pts {
            for k in 0..3 {
                aabb_min[k] = aabb_min[k].min(p[k]);
                aabb_max[k] = aabb_max[k].max(p[k]);
            }
        }
        let origin = [
            0.5 * (aabb_min[0] + aabb_max[0]),
            0.5 * (aabb_min[1] + aabb_max[1]),
            0.5 * (aabb_min[2] + aabb_max[2]),
        ];
        let local_xyz_f32: Vec<[f32; 3]> = pts
            .iter()
            .map(|&p| {
                [
                    (p[0] - origin[0]) as f32,
                    (p[1] - origin[1]) as f32,
                    (p[2] - origin[2]) as f32,
                ]
            })
            .collect();
        let n = pts.len();
        OctreeTile {
            tile_id,
            morton_prefix: tile_id,
            depth: 1,
            tile_origin_m: origin,
            aabb_min_m: aabb_min,
            aabb_max_m: aabb_max,
            local_xyz_f32,
            local_xyz_u16: vec![[0, 0, 0]; n],
            tile_scale_m: [1e-4, 1e-4, 1e-4],
            intensity: vec![100; n],
            classification: vec![1; n],
            rgb: vec![[180, 180, 180]; n],
        }
    }

    fn noise_2mm(seed: usize) -> f64 {
        // Deterministic pseudo-noise in [-0.002, +0.002] m.
        let h = (seed as u64)
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let unit = ((h >> 33) as f64) / ((1u64 << 31) as f64); // [0, 1)
        (unit * 2.0 - 1.0) * 0.002
    }

    #[test]
    fn ransac_recovers_four_wall_room_and_two_pipes_across_tiles() -> Result<(), CivilError> {
        let mut all_pts = Vec::new();
        let mut seq = 1usize;

        // Four room walls: x=0, x=6, y=0, y=5, z in [0.1..2.9] m (step 0.2 m).
        for iz in 0..15usize {
            let z = 0.1 + iz as f64 * 0.2;
            for iy in 0..24usize {
                let y = 0.15 + iy as f64 * 0.2;
                all_pts.push([0.0 + noise_2mm(seq), y, z]);
                seq += 1;
                all_pts.push([6.0 + noise_2mm(seq), y, z]);
                seq += 1;
            }
            for ix in 0..29usize {
                let x = 0.15 + ix as f64 * 0.2;
                all_pts.push([x, 0.0 + noise_2mm(seq), z]);
                seq += 1;
                all_pts.push([x, 5.0 + noise_2mm(seq), z]);
                seq += 1;
            }
        }

        // Pipe 1: vertical pipe along Z at (2.0, 2.0), radius = 0.15 m.
        let pipe1_r = 0.15;
        for iz in 0..25usize {
            let z = 0.2 + iz as f64 * 0.1;
            for ia in 0..24usize {
                let ang = (ia as f64 / 24.0) * TAU;
                let r = pipe1_r + noise_2mm(seq);
                seq += 1;
                all_pts.push([2.0 + r * ang.cos(), 2.0 + r * ang.sin(), z]);
            }
        }

        // Pipe 2: horizontal pipe along X at (y = 3.5, z = 2.0), radius = 0.12 m.
        let pipe2_r = 0.12;
        for ix in 0..30usize {
            let x = 1.0 + ix as f64 * 0.1;
            for ia in 0..24usize {
                let ang = (ia as f64 / 24.0) * TAU;
                let r = pipe2_r + noise_2mm(seq);
                seq += 1;
                all_pts.push([x, 3.5 + r * ang.cos(), 2.0 + r * ang.sin()]);
            }
        }

        // Split across 2 spatial tiles (x < 3.0 and x >= 3.0) to exercise cross-tile merging.
        let tile0_pts: Vec<[f64; 3]> = all_pts.iter().copied().filter(|p| p[0] < 3.0).collect();
        let tile1_pts: Vec<[f64; 3]> = all_pts.iter().copied().filter(|p| p[0] >= 3.0).collect();
        let tiles = vec![make_tile(0, &tile0_pts), make_tile(1, &tile1_pts)];

        let config = RansacConfig {
            voxel_size_m: 0.02,
            normal_k_neighbors: 10,
            plane_distance_threshold_m: 0.015,
            cylinder_distance_threshold_m: 0.015,
            normal_angle_threshold_deg: 15.0,
            min_plane_inliers: 100,
            min_cylinder_inliers: 100,
            max_plane_iterations: 500,
            max_cylinder_iterations: 800,
            min_cylinder_radius_m: 0.05,
            max_cylinder_radius_m: 0.5,
            merge_angle_deg: 3.0,
            merge_offset_m: 0.020,
            seed: 42,
        };

        let result = extract_primitives_from_tiles(&tiles, &config)?;
        assert_eq!(result.tiles_processed, 2);
        assert_eq!(
            result.planes.len(),
            4,
            "expected 4 merged walls, got {}",
            result.planes.len()
        );
        assert_eq!(
            result.cylinders.len(),
            2,
            "expected 2 merged pipes, got {}",
            result.cylinders.len()
        );

        let expected_walls: &[([f64; 3], f64)] = &[
            ([1.0, 0.0, 0.0], 0.0),
            ([1.0, 0.0, 0.0], 6.0),
            ([0.0, 1.0, 0.0], 0.0),
            ([0.0, 1.0, 0.0], 5.0),
        ];
        for &(exp_n, exp_d) in expected_walls {
            let matched = result.planes.iter().any(|p| {
                let d_n = dot3(p.normal, exp_n);
                let ang_deg = d_n.abs().min(1.0).acos().to_degrees();
                let sign = if d_n < 0.0 { -1.0 } else { 1.0 };
                let d_err = (p.offset_m * sign - exp_d).abs();
                ang_deg < 1.0 && d_err < 0.010 && p.rms_error_m < 0.010
            });
            assert!(
                matched,
                "failed to match expected wall normal={exp_n:?}, offset={exp_d}"
            );
        }

        let expected_pipes: &[([f64; 3], f64)] =
            &[([0.0, 0.0, 1.0], pipe1_r), ([1.0, 0.0, 0.0], pipe2_r)];
        for &(exp_axis, exp_r) in expected_pipes {
            let matched = result.cylinders.iter().any(|c| {
                let ang_deg = dot3(c.axis_dir, exp_axis)
                    .abs()
                    .min(1.0)
                    .acos()
                    .to_degrees();
                let r_err = (c.radius_m - exp_r).abs();
                ang_deg < 1.0 && r_err < 0.010 && c.rms_error_m < 0.010
            });
            assert!(
                matched,
                "failed to match expected pipe axis={exp_axis:?}, radius={exp_r}"
            );
        }

        Ok(())
    }
}
