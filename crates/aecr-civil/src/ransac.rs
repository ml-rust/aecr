//! Tile-local normal-guided RANSAC Scan-to-BIM primitive extraction (planes and cylinders)
//! with `rayon` tile parallelism and cross-tile coplanar/coaxial merging.

use std::collections::BTreeMap;

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::error::CivilError;
use crate::icp::{estimate_pca_normals, smallest_eigenvector_sym3};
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
        .collect();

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
) -> (Vec<ExtractedPlane>, Vec<ExtractedCylinder>) {
    let pts = voxel_downsample_tile(tile, config.voxel_size_m);
    if pts.len() < config.min_plane_inliers.min(config.min_cylinder_inliers) {
        return (Vec::new(), Vec::new());
    }

    let normals = estimate_pca_normals(&pts, config.normal_k_neighbors.min(pts.len()));
    let mut active: Vec<usize> = (0..pts.len()).collect();
    let mut rng = SplitMix64::new(config.seed ^ tile.tile_id.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let cos_thresh = config.normal_angle_threshold_deg.to_radians().cos();

    let mut planes = Vec::new();
    while active.len() >= config.min_plane_inliers {
        let Some((plane, inlier_pos)) =
            fit_best_plane_ransac(&pts, &normals, &active, config, cos_thresh, &mut rng)
        else {
            break;
        };
        planes.push(plane);
        remove_sorted_positions(&mut active, &inlier_pos);
    }

    let mut cylinders = Vec::new();
    while active.len() >= config.min_cylinder_inliers {
        let Some((cyl, inlier_pos)) =
            fit_best_cylinder_ransac(&pts, &normals, &active, config, cos_thresh, &mut rng)
        else {
            break;
        };
        cylinders.push(cyl);
        remove_sorted_positions(&mut active, &inlier_pos);
    }

    (planes, cylinders)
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

fn fit_best_plane_ransac(
    pts: &[[f64; 3]],
    normals: &[[f64; 3]],
    active: &[usize],
    config: &RansacConfig,
    cos_thresh: f64,
    rng: &mut SplitMix64,
) -> Option<(ExtractedPlane, Vec<usize>)> {
    let n_act = active.len();
    if n_act < config.min_plane_inliers {
        return None;
    }

    let mut best_count = 0usize;
    let mut best_model: Option<([f64; 3], f64)> = None;

    for _ in 0..config.max_plane_iterations {
        let a = rng.next_usize(n_act);
        let b = rng.next_usize(n_act);
        let c = rng.next_usize(n_act);
        if a == b || b == c || a == c {
            continue;
        }
        let i0 = active[a];
        let i1 = active[b];
        let i2 = active[c];
        let p0 = pts[i0];
        let Some(n) = normalize3(cross3(sub3(pts[i1], p0), sub3(pts[i2], p0))) else {
            continue;
        };

        // Fast normal-guided sample validation.
        if dot3(n, normals[i0]).abs() < cos_thresh
            || dot3(n, normals[i1]).abs() < cos_thresh
            || dot3(n, normals[i2]).abs() < cos_thresh
        {
            continue;
        }
        let d = dot3(n, p0);

        let mut count = 0usize;
        for &idx in active {
            if (dot3(n, pts[idx]) - d).abs() <= config.plane_distance_threshold_m
                && dot3(n, normals[idx]).abs() >= cos_thresh
            {
                count += 1;
            }
        }
        if count > best_count {
            best_count = count;
            best_model = Some((n, d));
        }
    }

    let (init_n, init_d) = best_model?;
    if best_count < config.min_plane_inliers {
        return None;
    }

    // Collect initial inliers and refine plane via PCA.
    let mut init_pts = Vec::with_capacity(best_count);
    for &idx in active {
        if (dot3(init_n, pts[idx]) - init_d).abs() <= config.plane_distance_threshold_m
            && dot3(init_n, normals[idx]).abs() >= cos_thresh
        {
            init_pts.push(pts[idx]);
        }
    }
    let (refined_n, refined_centroid) = fit_plane_pca(&init_pts)?;
    let refined_n = canonicalize_dir(refined_n);
    let refined_d = dot3(refined_n, refined_centroid);

    // Final inlier set and error metrics.
    let mut inlier_pos = Vec::with_capacity(best_count);
    let mut centroid = [0.0; 3];
    let mut aabb_min = [f64::INFINITY; 3];
    let mut aabb_max = [f64::NEG_INFINITY; 3];
    let mut sq_err = 0.0f64;

    for (pos, &idx) in active.iter().enumerate() {
        let p = pts[idx];
        let dist = dot3(refined_n, p) - refined_d;
        if dist.abs() <= config.plane_distance_threshold_m
            && dot3(refined_n, normals[idx]).abs() >= cos_thresh
        {
            inlier_pos.push(pos);
            sq_err += dist * dist;
            for k in 0..3 {
                centroid[k] += p[k];
                aabb_min[k] = aabb_min[k].min(p[k]);
                aabb_max[k] = aabb_max[k].max(p[k]);
            }
        }
    }

    if inlier_pos.len() < config.min_plane_inliers {
        return None;
    }
    let inv_n = 1.0 / (inlier_pos.len() as f64);
    centroid[0] *= inv_n;
    centroid[1] *= inv_n;
    centroid[2] *= inv_n;
    let offset_m = dot3(refined_n, centroid);
    let rms_error_m = (sq_err * inv_n).sqrt();

    Some((
        ExtractedPlane {
            normal: refined_n,
            offset_m,
            centroid_m: centroid,
            aabb_min_m: aabb_min,
            aabb_max_m: aabb_max,
            inlier_count: inlier_pos.len(),
            rms_error_m,
        },
        inlier_pos,
    ))
}

fn fit_best_cylinder_ransac(
    pts: &[[f64; 3]],
    normals: &[[f64; 3]],
    active: &[usize],
    config: &RansacConfig,
    cos_thresh: f64,
    rng: &mut SplitMix64,
) -> Option<(ExtractedCylinder, Vec<usize>)> {
    let n_act = active.len();
    if n_act < config.min_cylinder_inliers {
        return None;
    }

    let mut best_count = 0usize;
    let mut best_cand: Option<([f64; 3], [f64; 3], f64)> = None;

    for _ in 0..config.max_cylinder_iterations {
        let a = rng.next_usize(n_act);
        let b = rng.next_usize(n_act);
        if a == b {
            continue;
        }
        let i0 = active[a];
        let i1 = active[b];
        let n0 = normals[i0];
        let n1 = normals[i1];
        let cross_n = cross3(n0, n1);
        let cross_len = norm3(cross_n);
        if cross_len < 0.15 {
            continue;
        }
        let axis = scale3(cross_n, 1.0 / cross_len);
        let (u, v) = orthonormal_basis(axis);

        let p0 = pts[i0];
        let p1 = pts[i1];
        let p0_2d = [dot3(p0, u), dot3(p0, v)];
        let p1_2d = [dot3(p1, u), dot3(p1, v)];
        let Some(d0_2d) = normalize2([dot3(n0, u), dot3(n0, v)]) else {
            continue;
        };
        let Some(d1_2d) = normalize2([dot3(n1, u), dot3(n1, v)]) else {
            continue;
        };

        // Intersect 2D lines p0_2d + t0 * d0_2d = p1_2d + t1 * d1_2d.
        let det = d0_2d[0] * (-d1_2d[1]) - d0_2d[1] * (-d1_2d[0]);
        if det.abs() < 1e-6 {
            continue;
        }
        let rhs = [p1_2d[0] - p0_2d[0], p1_2d[1] - p0_2d[1]];
        let t0 = (rhs[0] * (-d1_2d[1]) - rhs[1] * (-d1_2d[0])) / det;
        let c_2d = [p0_2d[0] + t0 * d0_2d[0], p0_2d[1] + t0 * d0_2d[1]];

        let r0 = (p0_2d[0] - c_2d[0]).hypot(p0_2d[1] - c_2d[1]);
        let r1 = (p1_2d[0] - c_2d[0]).hypot(p1_2d[1] - c_2d[1]);
        let radius = 0.5 * (r0 + r1);
        if radius < config.min_cylinder_radius_m || radius > config.max_cylinder_radius_m {
            continue;
        }
        if (r0 - r1).abs() > config.cylinder_distance_threshold_m {
            continue;
        }

        let origin = add3(scale3(u, c_2d[0]), scale3(v, c_2d[1]));

        let mut count = 0usize;
        for &idx in active {
            let p = pts[idx];
            let rel = sub3(p, origin);
            let axial = dot3(rel, axis);
            let radial = sub3(rel, scale3(axis, axial));
            let rad_len = norm3(radial);
            if (rad_len - radius).abs() <= config.cylinder_distance_threshold_m && rad_len > 1e-6 {
                let rad_dir = scale3(radial, 1.0 / rad_len);
                if dot3(rad_dir, normals[idx]).abs() >= cos_thresh {
                    count += 1;
                }
            }
        }

        if count > best_count {
            best_count = count;
            best_cand = Some((origin, axis, radius));
        }
    }

    let (init_origin, init_axis, init_radius) = best_cand?;
    if best_count < config.min_cylinder_inliers {
        return None;
    }

    // Refine axis direction from smallest eigenvector of sum(n_i * n_i^T).
    let mut n_cov = [[0.0f64; 3]; 3];
    let mut init_pts = Vec::with_capacity(best_count);
    for &idx in active {
        let p = pts[idx];
        let rel = sub3(p, init_origin);
        let axial = dot3(rel, init_axis);
        let radial = sub3(rel, scale3(init_axis, axial));
        let rad_len = norm3(radial);
        if (rad_len - init_radius).abs() <= config.cylinder_distance_threshold_m && rad_len > 1e-6 {
            let rad_dir = scale3(radial, 1.0 / rad_len);
            if dot3(rad_dir, normals[idx]).abs() >= cos_thresh {
                init_pts.push(p);
                let n = normals[idx];
                for r in 0..3 {
                    for c in 0..3 {
                        n_cov[r][c] += n[r] * n[c];
                    }
                }
            }
        }
    }
    if init_pts.len() < config.min_cylinder_inliers {
        return None;
    }

    let ref_axis = canonicalize_dir(smallest_eigenvector_sym3(n_cov));
    let (u, v) = orthonormal_basis(ref_axis);
    let (cx, cy, ref_radius) = fit_circle_kasa_projected(&init_pts, u, v)?;
    if ref_radius < config.min_cylinder_radius_m || ref_radius > config.max_cylinder_radius_m {
        return None;
    }
    let base_origin = add3(scale3(u, cx), scale3(v, cy));

    // Re-collect final inliers and compute axial length + RMS radial error.
    let mut inlier_pos = Vec::with_capacity(best_count);
    let mut t_min = f64::INFINITY;
    let mut t_max = f64::NEG_INFINITY;
    let mut sq_err = 0.0f64;

    for (pos, &idx) in active.iter().enumerate() {
        let p = pts[idx];
        let rel = sub3(p, base_origin);
        let axial = dot3(rel, ref_axis);
        let radial = sub3(rel, scale3(ref_axis, axial));
        let rad_len = norm3(radial);
        let err = rad_len - ref_radius;
        if err.abs() <= config.cylinder_distance_threshold_m && rad_len > 1e-6 {
            let rad_dir = scale3(radial, 1.0 / rad_len);
            if dot3(rad_dir, normals[idx]).abs() >= cos_thresh {
                inlier_pos.push(pos);
                sq_err += err * err;
                t_min = t_min.min(axial);
                t_max = t_max.max(axial);
            }
        }
    }

    if inlier_pos.len() < config.min_cylinder_inliers {
        return None;
    }

    let t_mid = 0.5 * (t_min + t_max);
    let axis_origin_m = add3(base_origin, scale3(ref_axis, t_mid));
    let length_m = (t_max - t_min).max(0.0);
    let rms_error_m = (sq_err / (inlier_pos.len() as f64)).sqrt();

    Some((
        ExtractedCylinder {
            axis_origin_m,
            axis_dir: ref_axis,
            radius_m: ref_radius,
            length_m,
            inlier_count: inlier_pos.len(),
            rms_error_m,
        },
        inlier_pos,
    ))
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

fn fit_plane_pca(points: &[[f64; 3]]) -> Option<([f64; 3], [f64; 3])> {
    if points.len() < 3 {
        return None;
    }
    let inv_n = 1.0 / (points.len() as f64);
    let mut mean = [0.0; 3];
    for &p in points {
        mean[0] += p[0];
        mean[1] += p[1];
        mean[2] += p[2];
    }
    mean[0] *= inv_n;
    mean[1] *= inv_n;
    mean[2] *= inv_n;

    let mut cov = [[0.0; 3]; 3];
    for &p in points {
        let d = sub3(p, mean);
        for r in 0..3 {
            for c in r..3 {
                cov[r][c] += d[r] * d[c];
            }
        }
    }
    cov[1][0] = cov[0][1];
    cov[2][0] = cov[0][2];
    cov[2][1] = cov[1][2];

    let normal = smallest_eigenvector_sym3(cov);
    Some((normal, mean))
}

/// Algebraic Kåsa least-squares circle fit in 2D over points projected onto `(u, v)`:
/// solves `2*x*cx + 2*y*cy + c = x^2 + y^2`.
fn fit_circle_kasa_projected(
    pts: &[[f64; 3]],
    u: [f64; 3],
    v: [f64; 3],
) -> Option<(f64, f64, f64)> {
    if pts.len() < 3 {
        return None;
    }
    let mut ata = [[0.0f64; 3]; 3];
    let mut atb = [0.0f64; 3];
    for &p in pts {
        let x = dot3(p, u);
        let y = dot3(p, v);
        let row = [2.0 * x, 2.0 * y, 1.0];
        let rhs = x * x + y * y;
        for r in 0..3 {
            atb[r] += row[r] * rhs;
            for c in 0..3 {
                ata[r][c] += row[r] * row[c];
            }
        }
    }
    let sol = solve_linear_3x3(ata, atb)?;
    let cx = sol[0];
    let cy = sol[1];
    let r2 = cx * cx + cy * cy + sol[2];
    if r2 <= 0.0 || !r2.is_finite() {
        return None;
    }
    Some((cx, cy, r2.sqrt()))
}

fn solve_linear_3x3(mut a: [[f64; 3]; 3], mut b: [f64; 3]) -> Option<[f64; 3]> {
    for col in 0..3 {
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
        for row in (col + 1)..3 {
            let factor = a[row][col] / diag;
            a[row][col] = 0.0;
            for k in (col + 1)..3 {
                a[row][k] -= factor * a[col][k];
            }
            b[row] -= factor * b[col];
        }
    }
    let mut x = [0.0; 3];
    for row in (0..3).rev() {
        let mut sum = b[row];
        for k in (row + 1)..3 {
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

fn orthonormal_basis(axis: [f64; 3]) -> ([f64; 3], [f64; 3]) {
    let ref_vec = if axis[0].abs() < 0.9 {
        [1.0, 0.0, 0.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    let u = normalize3(cross3(axis, ref_vec)).unwrap_or([1.0, 0.0, 0.0]);
    let v = cross3(axis, u);
    (u, v)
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

struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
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
fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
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

#[inline]
fn normalize2(v: [f64; 2]) -> Option<[f64; 2]> {
    let len = v[0].hypot(v[1]);
    if len > 1e-15 && len.is_finite() {
        Some([v[0] / len, v[1] / len])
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
