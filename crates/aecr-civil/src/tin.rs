//! Survey terrain TIN surfaces, Delaunay triangulation, DEM grids, and grading pads.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use hydr::grid::CartesianGrid;
use numr::dtype::DType;
use numr::runtime::cpu::{CpuClient, CpuDevice, CpuRuntime};
use numr::tensor::Tensor;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use solvr::spatial::DelaunayAlgorithms;

use crate::error::CivilError;

const GEOM_EPS: f64 = 1e-9;
const AREA_EPS: f64 = 1e-14;
const DUP_XY_EPS: f64 = 1e-11;

/// Civil infrastructure discipline layer within `aecr-civil`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CivilDomain {
    /// Survey TIN surfaces, DEM grids, and site grading pads.
    Terrain,
    /// Horizontal and vertical road corridor alignments.
    Alignment,
    /// Cut-and-fill earthworks takeoff and Civil Class E measurement.
    Earthworks,
    /// Regional polynomial IDF storms and `hydr` detention pond routing.
    Stormwater,
}

/// 2D uniform-grid spatial index mapping grid cells to overlapping TIN triangle indices.
///
/// Enables `O(1)` average-time point elevation queries and `O(T)` AABB overlap queries
/// without scanning every triangle in the surface.
#[derive(Debug, Clone)]
pub struct TinSpatialIndex {
    nx: usize,
    ny: usize,
    bounds_xy: ([f64; 2], [f64; 2]),
    inv_cell_w: f64,
    inv_cell_h: f64,
    cell_offsets: Vec<usize>,
    cell_triangles: Vec<usize>,
}

impl TinSpatialIndex {
    /// Builds a uniform 2D grid index over `triangles` referencing `vertices`.
    pub fn build(
        vertices: &[[f64; 3]],
        triangles: &[[usize; 3]],
        bounds_xy: ([f64; 2], [f64; 2]),
    ) -> Self {
        let ([min_x, min_y], [max_x, max_y]) = bounds_xy;
        let span_x = (max_x - min_x).max(1e-12);
        let span_y = (max_y - min_y).max(1e-12);

        if triangles.is_empty() {
            return Self {
                nx: 1,
                ny: 1,
                bounds_xy,
                inv_cell_w: 1.0 / span_x,
                inv_cell_h: 1.0 / span_y,
                cell_offsets: vec![0, 0],
                cell_triangles: Vec::new(),
            };
        }

        let target_cells = (triangles.len() as f64 / 2.0).max(1.0);
        let aspect = (span_x / span_y).clamp(1e-3, 1e3);
        let nx = (target_cells * aspect).sqrt().round().clamp(1.0, 1024.0) as usize;
        let ny = (target_cells / aspect).sqrt().round().clamp(1.0, 1024.0) as usize;
        let inv_cell_w = nx as f64 / span_x;
        let inv_cell_h = ny as f64 / span_y;
        let num_cells = nx * ny;

        let mut counts = vec![0usize; num_cells];
        let mut tri_ranges = Vec::with_capacity(triangles.len());

        for (t_idx, &[i0, i1, i2]) in triangles.iter().enumerate() {
            let (Some(&p0), Some(&p1), Some(&p2)) =
                (vertices.get(i0), vertices.get(i1), vertices.get(i2))
            else {
                continue;
            };
            let tx0 = p0[0].min(p1[0]).min(p2[0]) - GEOM_EPS;
            let ty0 = p0[1].min(p1[1]).min(p2[1]) - GEOM_EPS;
            let tx1 = p0[0].max(p1[0]).max(p2[0]) + GEOM_EPS;
            let ty1 = p0[1].max(p1[1]).max(p2[1]) + GEOM_EPS;

            let ix0 = ((tx0 - min_x) * inv_cell_w)
                .floor()
                .clamp(0.0, (nx - 1) as f64) as usize;
            let ix1 = ((tx1 - min_x) * inv_cell_w)
                .floor()
                .clamp(0.0, (nx - 1) as f64) as usize;
            let iy0 = ((ty0 - min_y) * inv_cell_h)
                .floor()
                .clamp(0.0, (ny - 1) as f64) as usize;
            let iy1 = ((ty1 - min_y) * inv_cell_h)
                .floor()
                .clamp(0.0, (ny - 1) as f64) as usize;

            tri_ranges.push((t_idx, ix0, ix1, iy0, iy1));
            for iy in iy0..=iy1 {
                let row = iy * nx;
                for ix in ix0..=ix1 {
                    counts[row + ix] += 1;
                }
            }
        }

        let mut cell_offsets = Vec::with_capacity(num_cells + 1);
        let mut total_entries = 0usize;
        cell_offsets.push(0);
        for &c in &counts {
            total_entries += c;
            cell_offsets.push(total_entries);
        }

        let mut write_cursor = cell_offsets[..num_cells].to_vec();
        let mut cell_triangles = vec![0usize; total_entries];
        for (t_idx, ix0, ix1, iy0, iy1) in tri_ranges {
            for iy in iy0..=iy1 {
                let row = iy * nx;
                for ix in ix0..=ix1 {
                    let cell = row + ix;
                    let pos = write_cursor[cell];
                    cell_triangles[pos] = t_idx;
                    write_cursor[cell] = pos + 1;
                }
            }
        }

        Self {
            nx,
            ny,
            bounds_xy,
            inv_cell_w,
            inv_cell_h,
            cell_offsets,
            cell_triangles,
        }
    }

    /// Returns the `(nx, ny)` uniform grid cell dimensions.
    #[inline]
    pub fn dimensions(&self) -> (usize, usize) {
        (self.nx, self.ny)
    }

    /// Returns the slice of candidate triangle indices in the cell containing `(x, y)`.
    #[inline]
    pub fn candidates_at(&self, x: f64, y: f64) -> &[usize] {
        let ([min_x, min_y], [max_x, max_y]) = self.bounds_xy;
        if x < min_x - GEOM_EPS
            || x > max_x + GEOM_EPS
            || y < min_y - GEOM_EPS
            || y > max_y + GEOM_EPS
        {
            return &[];
        }
        let ix = ((x - min_x) * self.inv_cell_w)
            .floor()
            .clamp(0.0, (self.nx - 1) as f64) as usize;
        let iy = ((y - min_y) * self.inv_cell_h)
            .floor()
            .clamp(0.0, (self.ny - 1) as f64) as usize;
        let cell = iy * self.nx + ix;
        let start = self.cell_offsets[cell];
        let end = self.cell_offsets[cell + 1];
        &self.cell_triangles[start..end]
    }

    /// Populates `out` with deduplicated candidate triangle indices overlapping `aabb`.
    pub fn query_aabb(&self, aabb: ([f64; 2], [f64; 2]), out: &mut Vec<usize>) {
        out.clear();
        let ([min_x, min_y], [max_x, max_y]) = self.bounds_xy;
        if aabb.1[0] < min_x - GEOM_EPS
            || aabb.0[0] > max_x + GEOM_EPS
            || aabb.1[1] < min_y - GEOM_EPS
            || aabb.0[1] > max_y + GEOM_EPS
        {
            return;
        }
        let ix0 = ((aabb.0[0] - GEOM_EPS - min_x) * self.inv_cell_w)
            .floor()
            .clamp(0.0, (self.nx - 1) as f64) as usize;
        let ix1 = ((aabb.1[0] + GEOM_EPS - min_x) * self.inv_cell_w)
            .floor()
            .clamp(0.0, (self.nx - 1) as f64) as usize;
        let iy0 = ((aabb.0[1] - GEOM_EPS - min_y) * self.inv_cell_h)
            .floor()
            .clamp(0.0, (self.ny - 1) as f64) as usize;
        let iy1 = ((aabb.1[1] + GEOM_EPS - min_y) * self.inv_cell_h)
            .floor()
            .clamp(0.0, (self.ny - 1) as f64) as usize;

        if ix0 == ix1 && iy0 == iy1 {
            let cell = iy0 * self.nx + ix0;
            out.extend_from_slice(
                &self.cell_triangles[self.cell_offsets[cell]..self.cell_offsets[cell + 1]],
            );
            return;
        }

        for iy in iy0..=iy1 {
            let row = iy * self.nx;
            for ix in ix0..=ix1 {
                let cell = row + ix;
                out.extend_from_slice(
                    &self.cell_triangles[self.cell_offsets[cell]..self.cell_offsets[cell + 1]],
                );
            }
        }
        out.sort_unstable();
        out.dedup();
    }
}

/// Triangulated Irregular Network (TIN) surface in world `[east, north, elev]` coordinates.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TinSurface {
    /// Surface vertices `[x, y, z]` in meters.
    pub vertices: Vec<[f64; 3]>,
    /// Counter-clockwise 2D triangle vertex index triples into [`vertices`](Self::vertices).
    pub triangles: Vec<[usize; 3]>,
    /// Local coordinate origin shift `[x0, y0, z0]` subtracted prior to Delaunay triangulation.
    pub origin_shift_m: [f64; 3],
    /// Planar bounding box `([min_x, min_y], [max_x, max_y])` in world coordinates.
    pub bounds_xy: ([f64; 2], [f64; 2]),
    /// Lazily initialized 2D uniform-grid spatial index accelerating point and AABB queries.
    #[serde(skip)]
    spatial_index: OnceLock<TinSpatialIndex>,
}

impl PartialEq for TinSurface {
    fn eq(&self, other: &Self) -> bool {
        self.vertices == other.vertices
            && self.triangles == other.triangles
            && self.origin_shift_m == other.origin_shift_m
            && self.bounds_xy == other.bounds_xy
    }
}

/// Uniform Cartesian Digital Elevation Model (DEM) sampled from a [`TinSurface`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DemGrid {
    /// Number of grid columns (`x` direction).
    pub nx: usize,
    /// Number of grid rows (`y` direction).
    pub ny: usize,
    /// Cell width in meters (`m`).
    pub dx: f64,
    /// Cell height in meters (`m`).
    pub dy: f64,
    /// World `[min_x, min_y]` lower-left corner of the grid in meters.
    pub origin_xy: [f64; 2],
    /// Row-major cell-center elevations (`iy * nx + ix`), `None` outside the TIN hull.
    pub elevations_m: Vec<Option<f64>>,
}

/// Closed 2D grading pad footprint with constant formation level and cut/fill batter slopes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GradingPad {
    /// Closed polygon footprint vertices `[x, y]` in meters (`>= 3` vertices).
    pub footprint_xy: Vec<[f64; 2]>,
    /// Target finished formation elevation in meters (`m`).
    pub target_elev_m: f64,
    /// Cut batter horizontal-to-vertical ratio (`1V : H_cut`, strictly positive).
    pub cut_slope_h_to_v: f64,
    /// Fill batter horizontal-to-vertical ratio (`1V : H_fill`, strictly positive).
    pub fill_slope_h_to_v: f64,
}

/// Result of balancing a [`GradingPad`] formation elevation to equalize cut and fill volumes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PadBalanceResult {
    /// Balanced finished formation elevation in meters (`m`).
    pub balanced_elev_m: f64,
    /// Total excavation (cut) volume at the balanced elevation (`m3`).
    pub cut_volume_m3: f64,
    /// Total embankment (fill) volume at the balanced elevation (`m3`).
    pub fill_volume_m3: f64,
    /// Net earthwork balance (`cut_volume_m3 - fill_volume_m3`, in `m3`).
    pub net_volume_m3: f64,
    /// Number of bisection iterations performed.
    pub iterations: usize,
    /// Proposed graded [`TinSurface`] constructed at `balanced_elev_m`.
    pub graded_tin: TinSurface,
}

impl TinSurface {
    /// Triangulates 3D survey points `[x, y, z]` using 2D Delaunay triangulation via `solvr`.
    ///
    /// Coordinates are shifted by `origin_shift_m` before calling `DelaunayAlgorithms::delaunay`
    /// on `CpuRuntime` so large national grid coordinates retain full floating-point precision.
    pub fn from_points_delaunay(points: &[[f64; 3]]) -> Result<Self, CivilError> {
        if points.len() < 3 {
            return Err(CivilError::InvalidTerrain(
                "TIN requires at least 3 survey points".to_owned(),
            ));
        }

        let TinExtents {
            origin_shift_m,
            bounds_xy,
        } = validate_points_and_bounds(points)?;
        check_no_duplicate_xy(points)?;

        let n = points.len();
        let mut xy_local = Vec::with_capacity(n * 2);
        for p in points {
            xy_local.push(p[0] - origin_shift_m[0]);
            xy_local.push(p[1] - origin_shift_m[1]);
        }

        let device = CpuDevice::new();
        let client = CpuClient::new(device.clone());
        let tensor = Tensor::<CpuRuntime>::from_slice(&xy_local, &[n, 2], &device)?;
        if tensor.dtype() != DType::F64 {
            return Err(CivilError::InvalidTerrain(format!(
                "expected F64 coordinate tensor, got {:?}",
                tensor.dtype()
            )));
        }

        let delaunay = client
            .delaunay(&tensor)
            .map_err(|err| CivilError::Solvr(err.to_string()))?;
        let raw_simplices: Vec<i64> = delaunay.simplices.try_to_vec()?;
        if !raw_simplices.len().is_multiple_of(3) {
            return Err(CivilError::Solvr(
                "Delaunay simplices length is not divisible by 3".to_owned(),
            ));
        }

        let span_x = (bounds_xy.1[0] - bounds_xy.0[0]).max(1.0);
        let span_y = (bounds_xy.1[1] - bounds_xy.0[1]).max(1.0);
        let area_tol = 1e-13 * span_x * span_y;

        let mut triangles = Vec::with_capacity(raw_simplices.len() / 3);
        let (chunks, _) = raw_simplices.as_chunks::<3>();
        for chunk in chunks {
            let i0 = usize::try_from(chunk[0]).map_err(|_| {
                CivilError::Solvr(format!("negative simplex vertex index {}", chunk[0]))
            })?;
            let i1 = usize::try_from(chunk[1]).map_err(|_| {
                CivilError::Solvr(format!("negative simplex vertex index {}", chunk[1]))
            })?;
            let i2 = usize::try_from(chunk[2]).map_err(|_| {
                CivilError::Solvr(format!("negative simplex vertex index {}", chunk[2]))
            })?;
            if i0 >= n || i1 >= n || i2 >= n || i0 == i1 || i1 == i2 || i2 == i0 {
                return Err(CivilError::Solvr(format!(
                    "invalid Delaunay simplex [{i0}, {i1}, {i2}] for {n} points"
                )));
            }
            let signed2 = orient2d(
                [points[i0][0], points[i0][1]],
                [points[i1][0], points[i1][1]],
                [points[i2][0], points[i2][1]],
            );
            if signed2.abs() <= area_tol {
                continue;
            }
            if signed2 > 0.0 {
                triangles.push([i0, i1, i2]);
            } else {
                triangles.push([i0, i2, i1]);
            }
        }

        if triangles.is_empty() {
            return Err(CivilError::InvalidTerrain(
                "Delaunay triangulation produced no non-degenerate triangles".to_owned(),
            ));
        }

        Ok(Self {
            vertices: points.to_vec(),
            triangles,
            origin_shift_m,
            bounds_xy,
            spatial_index: OnceLock::new(),
        })
    }

    /// Constructs a [`TinSurface`] from explicit vertices and triangle index triples.
    ///
    /// Validates finite coordinates, index bounds, and non-degenerate area, orienting every
    /// triangle counter-clockwise in the XY plane.
    pub fn from_mesh(
        vertices: Vec<[f64; 3]>,
        mut triangles: Vec<[usize; 3]>,
    ) -> Result<Self, CivilError> {
        if vertices.len() < 3 {
            return Err(CivilError::InvalidTerrain(
                "TIN mesh requires at least 3 vertices".to_owned(),
            ));
        }
        if triangles.is_empty() {
            return Err(CivilError::InvalidTerrain(
                "TIN mesh requires at least 1 triangle".to_owned(),
            ));
        }
        let TinExtents {
            origin_shift_m,
            bounds_xy,
        } = validate_points_and_bounds(&vertices)?;
        let n = vertices.len();
        for tri in &mut triangles {
            let [i0, i1, i2] = *tri;
            if i0 >= n || i1 >= n || i2 >= n || i0 == i1 || i1 == i2 || i2 == i0 {
                return Err(CivilError::InvalidTerrain(format!(
                    "invalid triangle indices [{i0}, {i1}, {i2}] for {n} vertices"
                )));
            }
            let signed2 = orient2d(
                [vertices[i0][0], vertices[i0][1]],
                [vertices[i1][0], vertices[i1][1]],
                [vertices[i2][0], vertices[i2][1]],
            );
            if signed2.abs() <= AREA_EPS {
                return Err(CivilError::InvalidTerrain(format!(
                    "degenerate triangle [{i0}, {i1}, {i2}] has zero XY area"
                )));
            }
            if signed2 < 0.0 {
                *tri = [i0, i2, i1];
            }
        }

        Ok(Self {
            vertices,
            triangles,
            origin_shift_m,
            bounds_xy,
            spatial_index: OnceLock::new(),
        })
    }

    /// Returns a reference to the 2D uniform-grid [`TinSpatialIndex`], building it on first use.
    pub fn spatial_index(&self) -> &TinSpatialIndex {
        self.spatial_index
            .get_or_init(|| TinSpatialIndex::build(&self.vertices, &self.triangles, self.bounds_xy))
    }

    /// Rebuilds the cached [`TinSpatialIndex`] after in-place mutation of `vertices` or `triangles`.
    pub fn rebuild_spatial_index(&mut self) {
        let index = TinSpatialIndex::build(&self.vertices, &self.triangles, self.bounds_xy);
        let cell = OnceLock::new();
        let _ = cell.set(index);
        self.spatial_index = cell;
    }

    /// Samples elevation `z` at `(x, y)` using barycentric lookup accelerated by [`TinSpatialIndex`].
    ///
    /// Returns `None` when `(x, y)` is non-finite or lies outside the triangulated domain.
    pub fn sample_elevation(&self, x: f64, y: f64) -> Option<f64> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let ([min_x, min_y], [max_x, max_y]) = self.bounds_xy;
        if x < min_x - GEOM_EPS
            || x > max_x + GEOM_EPS
            || y < min_y - GEOM_EPS
            || y > max_y + GEOM_EPS
        {
            return None;
        }

        let candidates = self.spatial_index().candidates_at(x, y);
        for &tri_idx in candidates {
            let Some(&[i0, i1, i2]) = self.triangles.get(tri_idx) else {
                continue;
            };
            let (Some(&p0), Some(&p1), Some(&p2)) = (
                self.vertices.get(i0),
                self.vertices.get(i1),
                self.vertices.get(i2),
            ) else {
                continue;
            };
            if let Some((w0, w1, w2)) =
                barycentric_2d([p0[0], p0[1]], [p1[0], p1[1]], [p2[0], p2[1]], [x, y])
            {
                return Some(w0 * p0[2] + w1 * p1[2] + w2 * p2[2]);
            }
        }
        None
    }

    /// Samples this TIN onto an `nx x ny` uniform [`DemGrid`] compatible with `hydr::grid::CartesianGrid`.
    pub fn to_dem_grid(&self, nx: usize, ny: usize) -> Result<DemGrid, CivilError> {
        if nx == 0 || ny == 0 {
            return Err(CivilError::InvalidTerrain(format!(
                "DEM grid dimensions must be positive (got {nx}x{ny})"
            )));
        }
        let ([min_x, min_y], [max_x, max_y]) = self.bounds_xy;
        let dx = (max_x - min_x) / nx as f64;
        let dy = (max_y - min_y) / ny as f64;
        if !dx.is_finite() || dx <= 0.0 || !dy.is_finite() || dy <= 0.0 {
            return Err(CivilError::InvalidTerrain(format!(
                "TIN bounds have non-positive extent for DEM grid: dx={dx}, dy={dy}"
            )));
        }
        // Validate compatibility with hydr::grid::CartesianGrid immediately.
        let _ =
            CartesianGrid::new(nx, ny, dx, dy).map_err(|err| CivilError::Hydr(err.to_string()))?;

        let total = nx.checked_mul(ny).ok_or_else(|| {
            CivilError::InvalidTerrain(format!("DEM cell count {nx} * {ny} overflows"))
        })?;
        // Ensure spatial index is initialized once before parallel sampling.
        let _ = self.spatial_index();
        let elevations_m: Vec<Option<f64>> = (0..total)
            .into_par_iter()
            .map(|flat| {
                let iy = flat / nx;
                let ix = flat % nx;
                let cx = min_x + (ix as f64 + 0.5) * dx;
                let cy = min_y + (iy as f64 + 0.5) * dy;
                self.sample_elevation(cx, cy)
            })
            .collect();

        Ok(DemGrid {
            nx,
            ny,
            dx,
            dy,
            origin_xy: [min_x, min_y],
            elevations_m,
        })
    }
}

impl DemGrid {
    /// Builds the corresponding [`hydr::grid::CartesianGrid`] with matching dimensions and spacing.
    pub fn cartesian_grid(&self) -> Result<CartesianGrid, CivilError> {
        CartesianGrid::new(self.nx, self.ny, self.dx, self.dy)
            .map_err(|err| CivilError::Hydr(err.to_string()))
    }

    /// Returns the world `[x, y]` cell center coordinates for column `ix` and row `iy`.
    pub fn cell_center(&self, ix: usize, iy: usize) -> Option<[f64; 2]> {
        if ix >= self.nx || iy >= self.ny {
            return None;
        }
        Some([
            self.origin_xy[0] + (ix as f64 + 0.5) * self.dx,
            self.origin_xy[1] + (iy as f64 + 0.5) * self.dy,
        ])
    }

    /// Returns the sampled elevation in meters at column `ix` and row `iy`, if valid.
    pub fn elevation_at(&self, ix: usize, iy: usize) -> Option<f64> {
        if ix >= self.nx || iy >= self.ny {
            return None;
        }
        self.elevations_m.get(iy * self.nx + ix).copied().flatten()
    }
}

impl GradingPad {
    /// Grades this pad onto `existing` using `cut_slope_h_to_v` and `fill_slope_h_to_v`,
    /// returning a constrained proposed [`TinSurface`] covering the site.
    pub fn to_graded_tin(&self, existing: &TinSurface) -> Result<TinSurface, CivilError> {
        let base_poly = self.validated_ccw_footprint()?;
        let split_poly = split_pad_at_grade(&base_poly, self.target_elev_m, existing)?;
        let m = split_poly.len();

        let mut daylight_ring: Vec<Option<[f64; 3]>> = Vec::with_capacity(m);
        for i in 0..m {
            let p_prev = split_poly[(i + m - 1) % m];
            let p_curr = split_poly[i];
            let p_next = split_poly[(i + 1) % m];
            let dir = outward_vertex_bisector(p_prev, p_curr, p_next)?;
            let z_ext = existing
                .sample_elevation(p_curr[0], p_curr[1])
                .ok_or_else(|| {
                    CivilError::InvalidTerrain(format!(
                        "grading pad vertex ({}, {}) lies outside existing TIN",
                        p_curr[0], p_curr[1]
                    ))
                })?;
            let dz = z_ext - self.target_elev_m;
            if dz.abs() <= 1e-6 {
                daylight_ring.push(None);
            } else {
                let slope_h = if dz > 0.0 {
                    self.cut_slope_h_to_v
                } else {
                    self.fill_slope_h_to_v
                };
                let q = find_daylight_point(
                    existing,
                    p_curr,
                    dir,
                    self.target_elev_m,
                    slope_h,
                    dz > 0.0,
                )?;
                daylight_ring.push(Some(q));
            }
        }

        // Build outer footprint ring (using daylight points where offset, else pad points)
        // and verify non-self-intersection.
        let mut outer_xy = Vec::with_capacity(m);
        for i in 0..m {
            if let Some(q) = daylight_ring[i] {
                outer_xy.push([q[0], q[1]]);
            } else {
                outer_xy.push(split_poly[i]);
            }
        }
        validate_simple_polygon(&outer_xy, "daylight perimeter")?;

        let mut vertices: Vec<[f64; 3]> = Vec::new();
        for p in &split_poly {
            vertices.push([p[0], p[1], self.target_elev_m]);
        }

        let mut daylight_indices: Vec<usize> = Vec::with_capacity(m);
        for (i, q_opt) in daylight_ring.iter().enumerate() {
            if let Some(q) = q_opt {
                let idx = vertices.len();
                vertices.push(*q);
                daylight_indices.push(idx);
            } else {
                daylight_indices.push(i);
            }
        }

        for &v in &existing.vertices {
            let p = [v[0], v[1]];
            if point_in_or_on_polygon(p, &outer_xy) {
                continue;
            }
            let too_close = vertices.iter().any(|ev| {
                let dx = ev[0] - p[0];
                let dy = ev[1] - p[1];
                (dx * dx + dy * dy).sqrt() <= 1e-5
            });
            if !too_close {
                vertices.push(v);
            }
        }

        let mut surface = TinSurface::from_points_delaunay(&vertices)?;

        // Enforce pad edges, daylight edges, and radial batter spokes via Constrained Delaunay edge recovery.
        let mut constraints: Vec<(usize, usize)> = Vec::with_capacity(m * 3);
        for i in 0..m {
            let next = (i + 1) % m;
            constraints.push((i, next));
            if daylight_indices[i] != daylight_indices[next] {
                constraints.push((daylight_indices[i], daylight_indices[next]));
            }
            if daylight_indices[i] != i {
                constraints.push((i, daylight_indices[i]));
            }
        }

        for (u, v) in constraints {
            recover_constraint_edge(&surface.vertices, &mut surface.triangles, u, v, 0)?;
        }

        TinSurface::from_mesh(surface.vertices, surface.triangles)
    }

    /// Balances `target_elev_m` via bisection until `|cut_volume_m3 - fill_volume_m3| <= tolerance_m3`.
    ///
    /// Searches `[existing_min_z - 5.0, existing_max_z + 5.0]` by calling [`Self::to_graded_tin`]
    /// and [`crate::earthworks::compute_cut_fill_tin`] at each bisection midpoint.
    pub fn balance_cut_fill(
        &self,
        existing: &TinSurface,
        tolerance_m3: f64,
        max_iterations: usize,
    ) -> Result<PadBalanceResult, CivilError> {
        if !tolerance_m3.is_finite() || tolerance_m3 < 0.0 {
            return Err(CivilError::InvalidGrading(format!(
                "balance tolerance_m3 must be finite and >= 0 (got {tolerance_m3})"
            )));
        }
        if max_iterations == 0 {
            return Err(CivilError::InvalidGrading(
                "balance max_iterations must be at least 1".to_owned(),
            ));
        }
        if existing.vertices.is_empty() || existing.triangles.is_empty() {
            return Err(CivilError::InvalidTerrain(
                "existing TIN surface must contain at least one triangle".to_owned(),
            ));
        }

        let mut existing_min_z = f64::INFINITY;
        let mut existing_max_z = f64::NEG_INFINITY;
        for v in &existing.vertices {
            if !v[2].is_finite() {
                return Err(CivilError::InvalidTerrain(
                    "existing TIN contains non-finite elevation".to_owned(),
                ));
            }
            existing_min_z = existing_min_z.min(v[2]);
            existing_max_z = existing_max_z.max(v[2]);
        }

        let mut lo = existing_min_z - 5.0;
        let mut hi = existing_max_z + 5.0;
        let mut best: Option<PadBalanceResult> = None;

        for iter in 1..=max_iterations {
            let mid = 0.5 * (lo + hi);
            let mut candidate = self.clone();
            candidate.target_elev_m = mid;
            let graded = candidate.to_graded_tin(existing)?;
            let summary = crate::earthworks::compute_cut_fill_tin(existing, &graded)?;

            let result = PadBalanceResult {
                balanced_elev_m: mid,
                cut_volume_m3: summary.cut_m3,
                fill_volume_m3: summary.fill_m3,
                net_volume_m3: summary.net_m3,
                iterations: iter,
                graded_tin: graded,
            };

            if summary.net_m3.abs() <= tolerance_m3 {
                return Ok(result);
            }

            let net = summary.net_m3;
            let replace_best = best
                .as_ref()
                .is_none_or(|prev| net.abs() < prev.net_volume_m3.abs());
            if replace_best {
                best = Some(result);
            }

            // net_m3 = cut_m3 - fill_m3 decreases monotonically as target_elev_m increases.
            if net > 0.0 {
                lo = mid;
            } else {
                hi = mid;
            }

            if (hi - lo).abs() <= 1e-12 {
                break;
            }
        }

        best.ok_or_else(|| {
            CivilError::InvalidGrading("cut-fill balance produced no evaluation".to_owned())
        })
    }

    fn validated_ccw_footprint(&self) -> Result<Vec<[f64; 2]>, CivilError> {
        if !self.target_elev_m.is_finite() {
            return Err(CivilError::InvalidTerrain(
                "grading pad target_elev_m must be finite".to_owned(),
            ));
        }
        if !self.cut_slope_h_to_v.is_finite() || self.cut_slope_h_to_v <= 0.0 {
            return Err(CivilError::InvalidTerrain(format!(
                "cut_slope_h_to_v must be finite and > 0 (got {})",
                self.cut_slope_h_to_v
            )));
        }
        if !self.fill_slope_h_to_v.is_finite() || self.fill_slope_h_to_v <= 0.0 {
            return Err(CivilError::InvalidTerrain(format!(
                "fill_slope_h_to_v must be finite and > 0 (got {})",
                self.fill_slope_h_to_v
            )));
        }
        if self.footprint_xy.len() < 3 {
            return Err(CivilError::InvalidTerrain(
                "grading pad footprint requires at least 3 vertices".to_owned(),
            ));
        }
        for p in &self.footprint_xy {
            if !p[0].is_finite() || !p[1].is_finite() {
                return Err(CivilError::InvalidTerrain(
                    "grading pad footprint contains non-finite coordinate".to_owned(),
                ));
            }
        }

        let mut poly: Vec<[f64; 2]> = Vec::with_capacity(self.footprint_xy.len());
        for &p in &self.footprint_xy {
            if let Some(&last) = poly.last() {
                let d2 = (p[0] - last[0]).powi(2) + (p[1] - last[1]).powi(2);
                if d2 <= DUP_XY_EPS * DUP_XY_EPS {
                    continue;
                }
            }
            poly.push(p);
        }
        if poly.len() >= 2
            && let (Some(&first), Some(&last)) = (poly.first(), poly.last())
        {
            let d2 = (first[0] - last[0]).powi(2) + (first[1] - last[1]).powi(2);
            if d2 <= DUP_XY_EPS * DUP_XY_EPS {
                poly.pop();
            }
        }
        if poly.len() < 3 {
            return Err(CivilError::InvalidTerrain(
                "grading pad footprint requires at least 3 distinct vertices".to_owned(),
            ));
        }

        let area2 = polygon_signed_area2(&poly);
        if area2.abs() <= 1e-8 {
            return Err(CivilError::InvalidTerrain(
                "grading pad footprint has near-zero area".to_owned(),
            ));
        }
        if area2 < 0.0 {
            poly.reverse();
        }
        validate_simple_polygon(&poly, "grading pad footprint")?;
        Ok(poly)
    }
}

struct TinExtents {
    origin_shift_m: [f64; 3],
    bounds_xy: ([f64; 2], [f64; 2]),
}

fn validate_points_and_bounds(points: &[[f64; 3]]) -> Result<TinExtents, CivilError> {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut min_z = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;

    for (idx, p) in points.iter().enumerate() {
        if !p[0].is_finite() || !p[1].is_finite() || !p[2].is_finite() {
            return Err(CivilError::InvalidTerrain(format!(
                "point {idx} contains non-finite coordinate: {p:?}"
            )));
        }
        min_x = min_x.min(p[0]);
        min_y = min_y.min(p[1]);
        min_z = min_z.min(p[2]);
        max_x = max_x.max(p[0]);
        max_y = max_y.max(p[1]);
    }

    if (max_x - min_x) <= 0.0 || (max_y - min_y) <= 0.0 {
        return Err(CivilError::InvalidTerrain(
            "survey points are collinear or have zero planar span".to_owned(),
        ));
    }

    Ok(TinExtents {
        origin_shift_m: [min_x, min_y, min_z],
        bounds_xy: ([min_x, min_y], [max_x, max_y]),
    })
}

fn check_no_duplicate_xy(points: &[[f64; 3]]) -> Result<(), CivilError> {
    let mut sorted: Vec<(usize, f64, f64)> = points
        .iter()
        .enumerate()
        .map(|(i, p)| (i, p[0], p[1]))
        .collect();
    sorted.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.2.total_cmp(&b.2)));
    for i in 0..sorted.len() {
        let (idx_a, xa, ya) = sorted[i];
        for &(idx_b, xb, yb) in &sorted[i + 1..] {
            if xb - xa > DUP_XY_EPS {
                break;
            }
            if (yb - ya).abs() <= DUP_XY_EPS {
                return Err(CivilError::InvalidTerrain(format!(
                    "duplicate XY coordinates at points {idx_a} and {idx_b}: ({xa}, {ya})"
                )));
            }
        }
    }
    Ok(())
}

#[inline]
pub(crate) fn orient2d(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

#[inline]
pub(crate) fn barycentric_2d(
    a: [f64; 2],
    b: [f64; 2],
    c: [f64; 2],
    p: [f64; 2],
) -> Option<(f64, f64, f64)> {
    let ux = b[0] - a[0];
    let uy = b[1] - a[1];
    let vx = c[0] - a[0];
    let vy = c[1] - a[1];
    let wx = p[0] - a[0];
    let wy = p[1] - a[1];
    let det = ux * vy - uy * vx;
    if det.abs() <= 1e-15 {
        return None;
    }
    let w1 = (wx * vy - wy * vx) / det;
    let w2 = (ux * wy - uy * wx) / det;
    let w0 = 1.0 - w1 - w2;
    if w0 >= -GEOM_EPS && w1 >= -GEOM_EPS && w2 >= -GEOM_EPS {
        Some((w0, w1, w2))
    } else {
        None
    }
}

pub(crate) fn polygon_signed_area2(poly: &[[f64; 2]]) -> f64 {
    let m = poly.len();
    let mut sum = 0.0;
    for i in 0..m {
        let a = poly[i];
        let b = poly[(i + 1) % m];
        sum += a[0] * b[1] - b[0] * a[1];
    }
    sum
}

pub(crate) fn validate_simple_polygon(poly: &[[f64; 2]], label: &str) -> Result<(), CivilError> {
    let m = poly.len();
    for i in 0..m {
        let a0 = poly[i];
        let a1 = poly[(i + 1) % m];
        for j in (i + 2)..m {
            if i == 0 && j == m - 1 {
                continue;
            }
            let b0 = poly[j];
            let b1 = poly[(j + 1) % m];
            if segments_intersect_closed(a0, a1, b0, b1) {
                return Err(CivilError::InvalidTerrain(format!(
                    "{label} self-intersects between edges {i} and {j}"
                )));
            }
        }
    }
    Ok(())
}

fn segments_intersect_closed(a0: [f64; 2], a1: [f64; 2], b0: [f64; 2], b1: [f64; 2]) -> bool {
    let d1 = orient2d(b0, b1, a0);
    let d2 = orient2d(b0, b1, a1);
    let d3 = orient2d(a0, a1, b0);
    let d4 = orient2d(a0, a1, b1);

    if ((d1 > GEOM_EPS && d2 < -GEOM_EPS) || (d1 < -GEOM_EPS && d2 > GEOM_EPS))
        && ((d3 > GEOM_EPS && d4 < -GEOM_EPS) || (d3 < -GEOM_EPS && d4 > GEOM_EPS))
    {
        return true;
    }

    let on_seg = |p: [f64; 2], q: [f64; 2], r: [f64; 2]| {
        r[0] >= p[0].min(q[0]) - GEOM_EPS
            && r[0] <= p[0].max(q[0]) + GEOM_EPS
            && r[1] >= p[1].min(q[1]) - GEOM_EPS
            && r[1] <= p[1].max(q[1]) + GEOM_EPS
    };

    (d1.abs() <= GEOM_EPS && on_seg(b0, b1, a0))
        || (d2.abs() <= GEOM_EPS && on_seg(b0, b1, a1))
        || (d3.abs() <= GEOM_EPS && on_seg(a0, a1, b0))
        || (d4.abs() <= GEOM_EPS && on_seg(a0, a1, b1))
}

fn split_pad_at_grade(
    poly: &[[f64; 2]],
    target_elev_m: f64,
    existing: &TinSurface,
) -> Result<Vec<[f64; 2]>, CivilError> {
    let m = poly.len();
    let mut out = Vec::with_capacity(m);
    for i in 0..m {
        let a = poly[i];
        let b = poly[(i + 1) % m];
        let za = existing.sample_elevation(a[0], a[1]).ok_or_else(|| {
            CivilError::InvalidTerrain(format!(
                "grading pad vertex ({}, {}) lies outside existing TIN",
                a[0], a[1]
            ))
        })?;
        let zb = existing.sample_elevation(b[0], b[1]).ok_or_else(|| {
            CivilError::InvalidTerrain(format!(
                "grading pad vertex ({}, {}) lies outside existing TIN",
                b[0], b[1]
            ))
        })?;
        out.push(a);

        let da = za - target_elev_m;
        let db = zb - target_elev_m;
        if (da > 1e-6 && db < -1e-6) || (da < -1e-6 && db > 1e-6) {
            let mut t_lo = 0.0;
            let mut t_hi = 1.0;
            let mut f_lo = da;
            for _ in 0..60 {
                let t_mid = 0.5 * (t_lo + t_hi);
                let mx = a[0] + t_mid * (b[0] - a[0]);
                let my = a[1] + t_mid * (b[1] - a[1]);
                let zm = existing.sample_elevation(mx, my).ok_or_else(|| {
                    CivilError::InvalidTerrain(format!(
                        "pad edge ({}, {}) -> ({}, {}) exits existing TIN",
                        a[0], a[1], b[0], b[1]
                    ))
                })?;
                let fm = zm - target_elev_m;
                if (f_lo > 0.0 && fm > 0.0) || (f_lo < 0.0 && fm < 0.0) {
                    t_lo = t_mid;
                    f_lo = fm;
                } else {
                    t_hi = t_mid;
                }
            }
            let t = 0.5 * (t_lo + t_hi);
            let cx = a[0] + t * (b[0] - a[0]);
            let cy = a[1] + t * (b[1] - a[1]);
            let len_a = ((cx - a[0]).powi(2) + (cy - a[1]).powi(2)).sqrt();
            let len_b = ((cx - b[0]).powi(2) + (cy - b[1]).powi(2)).sqrt();
            if len_a > 1e-5 && len_b > 1e-5 {
                out.push([cx, cy]);
            }
        }
    }
    Ok(out)
}

fn outward_vertex_bisector(
    p_prev: [f64; 2],
    p_curr: [f64; 2],
    p_next: [f64; 2],
) -> Result<[f64; 2], CivilError> {
    let n1 = edge_outward_normal_ccw(p_prev, p_curr)?;
    let n2 = edge_outward_normal_ccw(p_curr, p_next)?;
    let bx = n1[0] + n2[0];
    let by = n1[1] + n2[1];
    let norm = (bx * bx + by * by).sqrt();
    if norm <= 1e-9 {
        Ok(n2)
    } else {
        Ok([bx / norm, by / norm])
    }
}

fn edge_outward_normal_ccw(a: [f64; 2], b: [f64; 2]) -> Result<[f64; 2], CivilError> {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let len = (dx * dx + dy * dy).sqrt();
    if len <= 1e-12 {
        return Err(CivilError::InvalidTerrain(
            "zero-length grading pad edge".to_owned(),
        ));
    }
    Ok([dy / len, -dx / len])
}

fn find_daylight_point(
    existing: &TinSurface,
    origin: [f64; 2],
    dir: [f64; 2],
    target_elev_m: f64,
    slope_h_to_v: f64,
    is_cut: bool,
) -> Result<[f64; 3], CivilError> {
    let ([min_x, min_y], [max_x, max_y]) = existing.bounds_xy;
    let diag = ((max_x - min_x).powi(2) + (max_y - min_y).powi(2)).sqrt();
    if diag <= 0.0 {
        return Err(CivilError::InvalidTerrain(
            "existing TIN has zero bounding extent".to_owned(),
        ));
    }

    let eval_gap = |d: f64| -> Option<(f64, f64)> {
        let px = origin[0] + d * dir[0];
        let py = origin[1] + d * dir[1];
        let z_ext = existing.sample_elevation(px, py)?;
        let z_batter = if is_cut {
            target_elev_m + d / slope_h_to_v
        } else {
            target_elev_m - d / slope_h_to_v
        };
        let gap = if is_cut {
            z_ext - z_batter
        } else {
            z_batter - z_ext
        };
        Some((gap, z_ext))
    };

    let steps = 256_usize;
    let step_d = diag / steps as f64;
    let mut d_prev = 0.0;
    for k in 1..=steps {
        let d_curr = k as f64 * step_d;
        match eval_gap(d_curr) {
            Some((gap_curr, z_curr)) => {
                if gap_curr <= 0.0 {
                    let d_star = bisect_daylight_distance(&eval_gap, d_prev, d_curr);
                    let px = origin[0] + d_star * dir[0];
                    let py = origin[1] + d_star * dir[1];
                    let pz = existing.sample_elevation(px, py).unwrap_or(z_curr);
                    return Ok([px, py, pz]);
                }
                d_prev = d_curr;
            }
            None => {
                // Binary search to exact hull boundary and check whether daylight occurs before exiting.
                let mut lo = d_prev;
                let mut hi = d_curr;
                for _ in 0..50 {
                    let mid = 0.5 * (lo + hi);
                    if eval_gap(mid).is_some() {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                if let Some((gap_edge, _)) = eval_gap(lo)
                    && gap_edge <= 0.0
                {
                    let d_star = bisect_daylight_distance(&eval_gap, d_prev, lo);
                    let px = origin[0] + d_star * dir[0];
                    let py = origin[1] + d_star * dir[1];
                    let pz = existing.sample_elevation(px, py).ok_or_else(|| {
                        CivilError::InvalidTerrain(
                            "daylight point exited existing TIN during refinement".to_owned(),
                        )
                    })?;
                    return Ok([px, py, pz]);
                }
                return Err(CivilError::InvalidTerrain(format!(
                    "batter slope 1:{slope_h_to_v} from pad vertex ({}, {}) does not daylight within existing terrain",
                    origin[0], origin[1]
                )));
            }
        }
    }

    Err(CivilError::InvalidTerrain(format!(
        "batter slope 1:{slope_h_to_v} from pad vertex ({}, {}) failed to daylight within terrain extent",
        origin[0], origin[1]
    )))
}

fn bisect_daylight_distance<F>(eval_gap: &F, mut lo: f64, mut hi: f64) -> f64
where
    F: Fn(f64) -> Option<(f64, f64)>,
{
    for _ in 0..60 {
        let mid = 0.5 * (lo + hi);
        if let Some((gap_mid, _)) = eval_gap(mid) {
            if gap_mid > 0.0 {
                lo = mid;
            } else {
                hi = mid;
            }
        } else {
            hi = mid;
        }
    }
    0.5 * (lo + hi)
}

pub(crate) fn point_in_or_on_polygon(p: [f64; 2], poly: &[[f64; 2]]) -> bool {
    let m = poly.len();
    let mut inside = false;
    for i in 0..m {
        let a = poly[i];
        let b = poly[(i + 1) % m];
        if orient2d(a, b, p).abs() <= 1e-8
            && p[0] >= a[0].min(b[0]) - 1e-8
            && p[0] <= a[0].max(b[0]) + 1e-8
            && p[1] >= a[1].min(b[1]) - 1e-8
            && p[1] <= a[1].max(b[1]) + 1e-8
        {
            return true;
        }
        let cond = (a[1] > p[1]) != (b[1] > p[1]);
        if cond {
            let x_int = a[0] + (p[1] - a[1]) * (b[0] - a[0]) / (b[1] - a[1]);
            if p[0] < x_int {
                inside = !inside;
            }
        }
    }
    inside
}

fn has_undirected_edge(triangles: &[[usize; 3]], u: usize, v: usize) -> bool {
    triangles.iter().any(|tri| {
        for k in 0..3 {
            let a = tri[k];
            let b = tri[(k + 1) % 3];
            if (a == u && b == v) || (a == v && b == u) {
                return true;
            }
        }
        false
    })
}

fn proper_segment_intersection(a0: [f64; 2], a1: [f64; 2], b0: [f64; 2], b1: [f64; 2]) -> bool {
    let d1 = orient2d(b0, b1, a0);
    let d2 = orient2d(b0, b1, a1);
    let d3 = orient2d(a0, a1, b0);
    let d4 = orient2d(a0, a1, b1);
    ((d1 > GEOM_EPS && d2 < -GEOM_EPS) || (d1 < -GEOM_EPS && d2 > GEOM_EPS))
        && ((d3 > GEOM_EPS && d4 < -GEOM_EPS) || (d3 < -GEOM_EPS && d4 > GEOM_EPS))
}

fn triangle_crosses_open_segment(verts: &[[f64; 3]], tri: [usize; 3], u: usize, v: usize) -> bool {
    let pu = [verts[u][0], verts[u][1]];
    let pv = [verts[v][0], verts[v][1]];
    for k in 0..3 {
        let a = tri[k];
        let b = tri[(k + 1) % 3];
        if a == u || a == v || b == u || b == v {
            continue;
        }
        let pa = [verts[a][0], verts[a][1]];
        let pb = [verts[b][0], verts[b][1]];
        if proper_segment_intersection(pu, pv, pa, pb) {
            return true;
        }
    }
    false
}

pub(crate) fn recover_constraint_edge(
    verts: &[[f64; 3]],
    triangles: &mut Vec<[usize; 3]>,
    u: usize,
    v: usize,
    depth: usize,
) -> Result<(), CivilError> {
    if u == v || has_undirected_edge(triangles, u, v) {
        return Ok(());
    }
    if depth > verts.len() {
        return Err(CivilError::InvalidTerrain(
            "constrained edge recovery exceeded maximum recursion depth".to_owned(),
        ));
    }

    // Check for any vertex lying collinearly on open segment (u, v).
    let pu = [verts[u][0], verts[u][1]];
    let pv = [verts[v][0], verts[v][1]];
    let ux = pv[0] - pu[0];
    let uy = pv[1] - pu[1];
    let len2 = ux * ux + uy * uy;
    if len2 <= 1e-24 {
        return Ok(());
    }
    let len = len2.sqrt();
    let mut best_w: Option<(f64, usize)> = None;
    for (w, vw) in verts.iter().enumerate() {
        if w == u || w == v {
            continue;
        }
        let pw = [vw[0], vw[1]];
        let perp = orient2d(pu, pv, pw).abs() / len;
        if perp <= 1e-8 {
            let proj = ((pw[0] - pu[0]) * ux + (pw[1] - pu[1]) * uy) / len2;
            if proj > 1e-8 && proj < 1.0 - 1e-8 {
                let replace = best_w.is_none_or(|(best_t, _)| proj < best_t);
                if replace {
                    best_w = Some((proj, w));
                }
            }
        }
    }
    if let Some((_, w)) = best_w {
        recover_constraint_edge(verts, triangles, u, w, depth + 1)?;
        recover_constraint_edge(verts, triangles, w, v, depth + 1)?;
        return Ok(());
    }

    let mut bad_mask = vec![false; triangles.len()];
    let mut bad_count = 0usize;
    let mut directed_counts: HashSet<(usize, usize)> = HashSet::new();
    for (idx, &tri) in triangles.iter().enumerate() {
        if triangle_crosses_open_segment(verts, tri, u, v) {
            bad_mask[idx] = true;
            bad_count += 1;
            for k in 0..3 {
                directed_counts.insert((tri[k], tri[(k + 1) % 3]));
            }
        }
    }

    if bad_count == 0 {
        return Err(CivilError::InvalidTerrain(format!(
            "constrained segment ({u}, {v}) could not be recovered inside TIN convex hull"
        )));
    }

    let mut next_map: HashMap<usize, usize> = HashMap::new();
    for &(a, b) in &directed_counts {
        if !directed_counts.contains(&(b, a)) && next_map.insert(a, b).is_some() {
            return Err(CivilError::InvalidTerrain(
                "non-manifold cavity boundary during constrained edge recovery".to_owned(),
            ));
        }
    }

    // Walk right chain (u -> ... -> v) and left chain (v -> ... -> u) of the CCW cavity boundary.
    let right_chain = trace_chain(&next_map, u, v)?;
    let left_chain = trace_chain(&next_map, v, u)?;

    let mut kept = Vec::with_capacity(triangles.len() - bad_count);
    for (idx, &tri) in triangles.iter().enumerate() {
        if !bad_mask[idx] {
            kept.push(tri);
        }
    }
    *triangles = kept;

    triangulate_cavity_chain(verts, &right_chain, triangles)?;
    triangulate_cavity_chain(verts, &left_chain, triangles)?;
    Ok(())
}

fn trace_chain(
    next_map: &HashMap<usize, usize>,
    start: usize,
    goal: usize,
) -> Result<Vec<usize>, CivilError> {
    let mut chain = vec![start];
    let mut curr = start;
    for _ in 0..=next_map.len() {
        let &nxt = next_map.get(&curr).ok_or_else(|| {
            CivilError::InvalidTerrain("broken cavity boundary during edge recovery".to_owned())
        })?;
        chain.push(nxt);
        if nxt == goal {
            return Ok(chain);
        }
        curr = nxt;
    }
    Err(CivilError::InvalidTerrain(
        "cycle while tracing cavity boundary during edge recovery".to_owned(),
    ))
}

fn triangulate_cavity_chain(
    verts: &[[f64; 3]],
    chain: &[usize],
    out_triangles: &mut Vec<[usize; 3]>,
) -> Result<(), CivilError> {
    if chain.len() < 3 {
        return Err(CivilError::InvalidTerrain(
            "cavity chain requires at least 3 vertices".to_owned(),
        ));
    }
    let mut rem = chain.to_vec();
    let signed2: f64 = (0..rem.len())
        .map(|i| {
            let a = verts[rem[i]];
            let b = verts[rem[(i + 1) % rem.len()]];
            a[0] * b[1] - b[0] * a[1]
        })
        .sum();
    if signed2 < 0.0 {
        rem.reverse();
    }

    while rem.len() > 3 {
        let m = rem.len();
        let mut clipped = None;
        for i in 0..m {
            let i_prev = rem[(i + m - 1) % m];
            let i_curr = rem[i];
            let i_next = rem[(i + 1) % m];
            let pa = [verts[i_prev][0], verts[i_prev][1]];
            let pb = [verts[i_curr][0], verts[i_curr][1]];
            let pc = [verts[i_next][0], verts[i_next][1]];
            if orient2d(pa, pb, pc) <= 1e-13 {
                continue;
            }
            let contains_other = rem.iter().enumerate().any(|(j, &vj)| {
                if j == (i + m - 1) % m || j == i || j == (i + 1) % m {
                    return false;
                }
                let pj = [verts[vj][0], verts[vj][1]];
                barycentric_2d(pa, pb, pc, pj).is_some()
            });
            if !contains_other {
                clipped = Some((i, [i_prev, i_curr, i_next]));
                break;
            }
        }
        let (idx, tri) = clipped.ok_or_else(|| {
            CivilError::InvalidTerrain("failed to ear-clip cavity polygon".to_owned())
        })?;
        out_triangles.push(tri);
        rem.remove(idx);
    }

    if rem.len() == 3 {
        let pa = [verts[rem[0]][0], verts[rem[0]][1]];
        let pb = [verts[rem[1]][0], verts[rem[1]][1]];
        let pc = [verts[rem[2]][0], verts[rem[2]][1]];
        let s2 = orient2d(pa, pb, pc);
        if s2.abs() > AREA_EPS {
            if s2 > 0.0 {
                out_triangles.push([rem[0], rem[1], rem[2]]);
            } else {
                out_triangles.push([rem[0], rem[2], rem[1]]);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{CivilDomain, GradingPad, TinSurface};
    use crate::error::CivilError;

    #[test]
    fn civil_domains_are_distinct() {
        assert_ne!(CivilDomain::Terrain, CivilDomain::Stormwater);
        assert_ne!(CivilDomain::Alignment, CivilDomain::Earthworks);
    }

    #[test]
    fn delaunay_tin_interpolates_sloped_plane_and_builds_dem_grid() -> Result<(), CivilError> {
        // Plane z = 10.0 + 0.04 * x + 0.03 * y shifted by large projected grid coordinates.
        let x0 = 425_000.0;
        let y0 = 340_000.0;
        let plane = |dx: f64, dy: f64| [x0 + dx, y0 + dy, 10.0 + 0.04 * dx + 0.03 * dy];
        let pts = vec![
            plane(0.0, 0.0),
            plane(100.0, 0.0),
            plane(100.0, 80.0),
            plane(0.0, 80.0),
            plane(45.0, 35.0),
            plane(75.0, 55.0),
        ];

        let tin = TinSurface::from_points_delaunay(&pts)?;
        assert_eq!(tin.origin_shift_m, [x0, y0, 10.0]);
        assert_eq!(tin.bounds_xy, ([x0, y0], [x0 + 100.0, y0 + 80.0]));

        let z_mid = tin
            .sample_elevation(x0 + 52.5, y0 + 41.0)
            .ok_or_else(|| CivilError::InvalidTerrain("interior sample missed".to_owned()))?;
        let expected_mid = 10.0 + 0.04 * 52.5 + 0.03 * 41.0;
        assert!((z_mid - expected_mid).abs() < 1e-10);
        assert!(tin.sample_elevation(x0 - 1.0, y0 + 10.0).is_none());

        let dem = tin.to_dem_grid(10, 8)?;
        let hydr_grid = dem.cartesian_grid()?;
        assert_eq!(hydr_grid.dimensions(), (10, 8));
        assert!((hydr_grid.spacing().0 - 10.0).abs() < 1e-12);
        assert!((hydr_grid.spacing().1 - 10.0).abs() < 1e-12);
        let z_cell = dem
            .elevation_at(5, 4)
            .ok_or_else(|| CivilError::InvalidTerrain("DEM cell missing".to_owned()))?;
        let expected_cell = 10.0 + 0.04 * 55.0 + 0.03 * 45.0;
        assert!((z_cell - expected_cell).abs() < 1e-10);
        Ok(())
    }

    #[test]
    fn grading_pad_produces_exact_flat_formation_and_daylight_batters() -> Result<(), CivilError> {
        let existing_pts = vec![
            [0.0, 0.0, 10.0],
            [100.0, 0.0, 15.0],
            [100.0, 100.0, 15.0],
            [0.0, 100.0, 10.0],
            [50.0, 50.0, 12.5],
        ];
        let existing = TinSurface::from_points_delaunay(&existing_pts)?;
        let pad = GradingPad {
            footprint_xy: vec![[30.0, 30.0], [70.0, 30.0], [70.0, 70.0], [30.0, 70.0]],
            target_elev_m: 12.5,
            cut_slope_h_to_v: 1.5,
            fill_slope_h_to_v: 2.0,
        };
        let graded = pad.to_graded_tin(&existing)?;

        // Pad interior must be flat at target elevation 12.5 m everywhere.
        for (px, py) in [(50.0, 50.0), (35.0, 65.0), (65.0, 35.0), (30.5, 30.5)] {
            let z = graded
                .sample_elevation(px, py)
                .ok_or_else(|| CivilError::InvalidTerrain("pad sample missing".to_owned()))?;
            assert!(
                (z - 12.5).abs() < 1e-9,
                "expected 12.5 at ({px}, {py}), got {z}"
            );
        }

        // Far corner outside daylight limit stays on undisturbed existing plane z = 10 + 0.05*x.
        let z_far = graded
            .sample_elevation(2.0, 2.0)
            .ok_or_else(|| CivilError::InvalidTerrain("far sample missing".to_owned()))?;
        assert!((z_far - 10.1).abs() < 1e-9);
        Ok(())
    }

    #[test]
    fn grading_pad_balance_cut_fill_converges_on_sloped_site() -> Result<(), CivilError> {
        let existing_pts = vec![
            [0.0, 0.0, 10.0],
            [100.0, 0.0, 15.0],
            [100.0, 100.0, 15.0],
            [0.0, 100.0, 10.0],
            [50.0, 50.0, 12.5],
        ];
        let existing = TinSurface::from_points_delaunay(&existing_pts)?;
        let pad = GradingPad {
            footprint_xy: vec![[30.0, 30.0], [70.0, 30.0], [70.0, 70.0], [30.0, 70.0]],
            target_elev_m: 14.0,
            cut_slope_h_to_v: 1.5,
            fill_slope_h_to_v: 2.0,
        };

        let balanced = pad.balance_cut_fill(&existing, 0.5, 40)?;
        assert!(balanced.iterations >= 1 && balanced.iterations <= 40);
        assert!(
            balanced.net_volume_m3.abs() < 1.0,
            "expected |net_volume_m3| < 1.0, got {}",
            balanced.net_volume_m3
        );
        assert!(balanced.cut_volume_m3 > 0.0 && balanced.fill_volume_m3 > 0.0);
        assert!((balanced.cut_volume_m3 - balanced.fill_volume_m3).abs() < 1.0);
        assert!(balanced.balanced_elev_m > 10.0 && balanced.balanced_elev_m < 15.0);

        let pad_center_z = balanced
            .graded_tin
            .sample_elevation(50.0, 50.0)
            .ok_or_else(|| CivilError::InvalidTerrain("balanced pad center missing".to_owned()))?;
        assert!((pad_center_z - balanced.balanced_elev_m).abs() < 1e-9);
        Ok(())
    }

    #[test]
    fn delaunay_100k_points_and_spatial_index_queries() -> Result<(), CivilError> {
        use std::time::Instant;

        let nx = 400usize;
        let ny = 250usize;
        let mut pts = Vec::with_capacity(nx * ny);
        for iy in 0..ny {
            for ix in 0..nx {
                // Deterministic pseudo-jitter avoids cocircular degeneracies on regular grids.
                let hash = ((ix * 73_856_093) ^ (iy * 19_349_663)) & 0xFFFF;
                let jitter_x = if ix == 0 || ix + 1 == nx {
                    0.0
                } else {
                    (hash as f64 / 65_536.0 - 0.5) * 0.4
                };
                let jitter_y = if iy == 0 || iy + 1 == ny {
                    0.0
                } else {
                    (((hash.wrapping_mul(31)) & 0xFFFF) as f64 / 65_536.0 - 0.5) * 0.4
                };
                let x = ix as f64 * 2.5 + jitter_x;
                let y = iy as f64 * 4.0 + jitter_y;
                let z = 10.0 + 0.02 * x + 0.015 * y;
                pts.push([x, y, z]);
            }
        }
        assert_eq!(pts.len(), 100_000);

        let t0 = Instant::now();
        let tin = TinSurface::from_points_delaunay(&pts)?;
        let tri_ms = t0.elapsed().as_secs_f64() * 1e3;
        assert!(tin.triangles.len() > 190_000);

        let t1 = Instant::now();
        let idx = tin.spatial_index();
        let idx_ms = t1.elapsed().as_secs_f64() * 1e3;
        let (gx, gy) = idx.dimensions();
        assert!(gx > 1 && gy > 1);

        let t2 = Instant::now();
        for k in 0..10_000usize {
            let x = 5.0 + ((k * 37) % 980) as f64;
            let y = 5.0 + ((k * 53) % 980) as f64;
            let z = tin
                .sample_elevation(x, y)
                .ok_or_else(|| CivilError::InvalidTerrain("100k TIN sample missed".to_owned()))?;
            let expected = 10.0 + 0.02 * x + 0.015 * y;
            assert!(
                (z - expected).abs() < 1e-8,
                "elevation mismatch at ({x}, {y}): {z} vs {expected}"
            );
        }
        let query_ms = t2.elapsed().as_secs_f64() * 1e3;
        assert!(
            query_ms < 500.0,
            "10k spatial-indexed queries took {query_ms:.2} ms (tri={tri_ms:.2} ms, idx={idx_ms:.2} ms)"
        );
        Ok(())
    }
}
