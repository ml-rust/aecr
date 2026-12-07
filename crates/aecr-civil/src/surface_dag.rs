//! Reactive [`SurfaceDefinition`] edit DAG with SHA-256 content-hash caching.
//!
//! Models civil terrain surfaces as an ordered sequence of declarative [`SurfaceEditOp`]
//! operations (point clouds, breaklines, boundary clips, elevation shifts, and pasted
//! surfaces). [`SurfaceDefinition::evaluate`] hashes the operation stack via
//! [`aecr_pig::Sha256Hasher`], skips triangulation whenever the digest is unchanged, and
//! rebuilds deterministically whenever any operation is added, modified, or removed.

use std::collections::HashMap;

use aecr_pig::Sha256Hasher;
use serde::{Deserialize, Serialize};

use crate::error::CivilError;
use crate::tin::{
    TinSurface, point_in_or_on_polygon, polygon_signed_area2, recover_constraint_edge,
    validate_simple_polygon,
};

const XY_MERGE_EPS: f64 = 1e-9;

/// Declarative terrain build operation applied in order by [`SurfaceDefinition`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", content = "data", rename_all = "snake_case")]
pub enum SurfaceEditOp {
    /// Adds 3D survey points `[x, y, z]` (meters); later points override earlier elevations at the same XY.
    AddPoints(Vec<[f64; 3]>),
    /// Adds a 3D polyline breakline (`>= 2` vertices) enforced as constrained TIN edges.
    AddBreakline(Vec<[f64; 3]>),
    /// Clips the triangulated surface to triangles whose centroids lie inside or on the 2D polygon.
    ClipBoundary(Vec<[f64; 2]>),
    /// Shifts the elevation of all previously accumulated surface vertices by `delta_z` meters.
    RaiseLower(f64),
    /// Pastes another [`TinSurface`] onto the current surface, overriding elevations within its footprint.
    PasteSurface(TinSurface),
}

/// Reactive civil terrain definition storing ordered [`SurfaceEditOp`] edits and a content-hashed cache.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SurfaceDefinition {
    /// Ordered sequence of declarative surface edits.
    pub ops: Vec<SurfaceEditOp>,
    #[serde(skip)]
    cached_hash: Option<String>,
    #[serde(skip)]
    cached_surface: Option<TinSurface>,
    #[serde(skip)]
    rebuild_count: u64,
}

impl SurfaceDefinition {
    /// Creates an empty [`SurfaceDefinition`] with no edit operations.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a [`SurfaceDefinition`] initialized with `ops`.
    #[must_use]
    pub fn with_ops(ops: Vec<SurfaceEditOp>) -> Self {
        Self {
            ops,
            cached_hash: None,
            cached_surface: None,
            rebuild_count: 0,
        }
    }

    /// Returns the ordered slice of [`SurfaceEditOp`] operations.
    #[must_use]
    pub fn ops(&self) -> &[SurfaceEditOp] {
        &self.ops
    }

    /// Appends an edit operation to the end of the definition.
    pub fn push_op(&mut self, op: SurfaceEditOp) {
        self.ops.push(op);
    }

    /// Inserts an edit operation at `index`, returning an error if `index > self.ops.len()`.
    pub fn insert_op(&mut self, index: usize, op: SurfaceEditOp) -> Result<(), CivilError> {
        if index > self.ops.len() {
            return Err(CivilError::InvalidTerrain(format!(
                "insert_op index {index} out of bounds for {} ops",
                self.ops.len()
            )));
        }
        self.ops.insert(index, op);
        Ok(())
    }

    /// Replaces the edit operation at `index`, returning the previous operation.
    pub fn replace_op(
        &mut self,
        index: usize,
        op: SurfaceEditOp,
    ) -> Result<SurfaceEditOp, CivilError> {
        let len = self.ops.len();
        let slot = self.ops.get_mut(index).ok_or_else(|| {
            CivilError::InvalidTerrain(format!(
                "replace_op index {index} out of bounds for {len} ops"
            ))
        })?;
        Ok(std::mem::replace(slot, op))
    }

    /// Removes and returns the edit operation at `index`.
    pub fn remove_op(&mut self, index: usize) -> Result<SurfaceEditOp, CivilError> {
        if index >= self.ops.len() {
            return Err(CivilError::InvalidTerrain(format!(
                "remove_op index {index} out of bounds for {} ops",
                self.ops.len()
            )));
        }
        Ok(self.ops.remove(index))
    }

    /// Removes all edit operations from the definition.
    pub fn clear_ops(&mut self) {
        self.ops.clear();
    }

    /// Computes the deterministic 64-character lowercase SHA-256 content hash of `self.ops`.
    #[must_use]
    pub fn content_hash_hex(&self) -> String {
        let mut hasher = Sha256Hasher::new();
        hasher.update(b"aecr-civil:surface-dag:v1");
        hasher.update(&(self.ops.len() as u64).to_le_bytes());
        for op in &self.ops {
            hash_edit_op(&mut hasher, op);
        }
        hasher.finalize().to_hex()
    }

    /// Returns the SHA-256 hex digest of the currently cached [`TinSurface`], if evaluated.
    #[must_use]
    pub fn cached_hash_hex(&self) -> Option<&str> {
        self.cached_hash.as_deref()
    }

    /// Returns `true` when the cached surface is absent or its hash differs from [`content_hash_hex`](Self::content_hash_hex).
    #[must_use]
    pub fn is_dirty(&self) -> bool {
        let current = self.content_hash_hex();
        self.cached_surface.is_none() || self.cached_hash.as_deref() != Some(current.as_str())
    }

    /// Returns the total number of full surface rebuilds executed by [`evaluate`](Self::evaluate).
    #[must_use]
    pub fn rebuild_count(&self) -> u64 {
        self.rebuild_count
    }

    /// Evaluates the operation DAG and returns a reference to the cached [`TinSurface`].
    ///
    /// If the deterministic SHA-256 digest of `self.ops` matches the cached surface digest,
    /// the cached [`TinSurface`] is returned immediately without re-triangulating.
    pub fn evaluate(&mut self) -> Result<&TinSurface, CivilError> {
        let digest = self.content_hash_hex();
        if self.cached_hash.as_deref() != Some(digest.as_str()) || self.cached_surface.is_none() {
            let built = evaluate_ops(&self.ops)?;
            self.cached_surface = Some(built);
            self.cached_hash = Some(digest);
            self.rebuild_count = self.rebuild_count.saturating_add(1);
        }
        self.cached_surface.as_ref().ok_or_else(|| {
            CivilError::InvalidTerrain("surface cache missing after evaluation".to_owned())
        })
    }
}

fn hash_f64(hasher: &mut Sha256Hasher, value: f64) {
    let canonical = if value == 0.0 { 0.0_f64 } else { value };
    hasher.update(&canonical.to_bits().to_le_bytes());
}

fn hash_edit_op(hasher: &mut Sha256Hasher, op: &SurfaceEditOp) {
    match op {
        SurfaceEditOp::AddPoints(points) => {
            hasher.update(&[1u8]);
            hasher.update(&(points.len() as u64).to_le_bytes());
            for p in points {
                hash_f64(hasher, p[0]);
                hash_f64(hasher, p[1]);
                hash_f64(hasher, p[2]);
            }
        }
        SurfaceEditOp::AddBreakline(points) => {
            hasher.update(&[2u8]);
            hasher.update(&(points.len() as u64).to_le_bytes());
            for p in points {
                hash_f64(hasher, p[0]);
                hash_f64(hasher, p[1]);
                hash_f64(hasher, p[2]);
            }
        }
        SurfaceEditOp::ClipBoundary(poly) => {
            hasher.update(&[3u8]);
            hasher.update(&(poly.len() as u64).to_le_bytes());
            for p in poly {
                hash_f64(hasher, p[0]);
                hash_f64(hasher, p[1]);
            }
        }
        SurfaceEditOp::RaiseLower(dz) => {
            hasher.update(&[4u8]);
            hash_f64(hasher, *dz);
        }
        SurfaceEditOp::PasteSurface(surface) => {
            hasher.update(&[5u8]);
            hasher.update(&(surface.vertices.len() as u64).to_le_bytes());
            for v in &surface.vertices {
                hash_f64(hasher, v[0]);
                hash_f64(hasher, v[1]);
                hash_f64(hasher, v[2]);
            }
            hasher.update(&(surface.triangles.len() as u64).to_le_bytes());
            for tri in &surface.triangles {
                hasher.update(&(tri[0] as u64).to_le_bytes());
                hasher.update(&(tri[1] as u64).to_le_bytes());
                hasher.update(&(tri[2] as u64).to_le_bytes());
            }
        }
    }
}

fn evaluate_ops(ops: &[SurfaceEditOp]) -> Result<TinSurface, CivilError> {
    if ops.is_empty() {
        return Err(CivilError::InvalidTerrain(
            "SurfaceDefinition contains no edit operations".to_owned(),
        ));
    }

    let mut vertices: Vec<[f64; 3]> = Vec::new();
    let mut breakline_segments: Vec<([f64; 2], [f64; 2])> = Vec::new();
    let mut clip_polygons: Vec<Vec<[f64; 2]>> = Vec::new();
    let mut explicit_triangles: Option<Vec<[usize; 3]>> = None;

    for op in ops {
        match op {
            SurfaceEditOp::AddPoints(pts) => {
                for (i, p) in pts.iter().enumerate() {
                    if !p[0].is_finite() || !p[1].is_finite() || !p[2].is_finite() {
                        return Err(CivilError::InvalidTerrain(format!(
                            "AddPoints vertex {i} contains non-finite coordinate: {p:?}"
                        )));
                    }
                    upsert_vertex_xy(&mut vertices, *p);
                }
                explicit_triangles = None;
            }
            SurfaceEditOp::AddBreakline(poly) => {
                if poly.len() < 2 {
                    return Err(CivilError::InvalidTerrain(
                        "AddBreakline requires at least 2 vertices".to_owned(),
                    ));
                }
                for (i, p) in poly.iter().enumerate() {
                    if !p[0].is_finite() || !p[1].is_finite() || !p[2].is_finite() {
                        return Err(CivilError::InvalidTerrain(format!(
                            "AddBreakline vertex {i} contains non-finite coordinate: {p:?}"
                        )));
                    }
                    upsert_vertex_xy(&mut vertices, *p);
                }
                for pair in poly.windows(2) {
                    let a = [pair[0][0], pair[0][1]];
                    let b = [pair[1][0], pair[1][1]];
                    if (a[0] - b[0]).hypot(a[1] - b[1]) > XY_MERGE_EPS {
                        breakline_segments.push((a, b));
                    }
                }
                explicit_triangles = None;
            }
            SurfaceEditOp::ClipBoundary(raw_poly) => {
                let poly = validate_clip_polygon(raw_poly)?;
                clip_polygons.push(poly);
            }
            SurfaceEditOp::RaiseLower(dz) => {
                if !dz.is_finite() {
                    return Err(CivilError::InvalidTerrain(format!(
                        "RaiseLower delta_z must be finite (got {dz})"
                    )));
                }
                for v in &mut vertices {
                    v[2] += *dz;
                }
            }
            SurfaceEditOp::PasteSurface(other) => {
                if other.vertices.len() < 3 || other.triangles.is_empty() {
                    return Err(CivilError::InvalidTerrain(
                        "PasteSurface requires a valid TIN with >= 3 vertices and >= 1 triangle"
                            .to_owned(),
                    ));
                }
                if vertices.is_empty() && breakline_segments.is_empty() && clip_polygons.is_empty()
                {
                    vertices = other.vertices.clone();
                    explicit_triangles = Some(other.triangles.clone());
                } else {
                    explicit_triangles = None;
                    vertices.retain(|v| other.sample_elevation(v[0], v[1]).is_none());
                    for &ov in &other.vertices {
                        upsert_vertex_xy(&mut vertices, ov);
                    }
                    breakline_segments.retain(|&(a, b)| {
                        find_vertex_by_xy(&vertices, a).is_some()
                            && find_vertex_by_xy(&vertices, b).is_some()
                    });
                }
            }
        }
    }

    if vertices.len() < 3 {
        return Err(CivilError::InvalidTerrain(format!(
            "SurfaceDefinition produced {} vertices (need at least 3)",
            vertices.len()
        )));
    }

    let mut surface = if let Some(tris) = explicit_triangles {
        TinSurface::from_mesh(vertices, tris)?
    } else {
        TinSurface::from_points_delaunay(&vertices)?
    };

    if !breakline_segments.is_empty() {
        for (a, b) in breakline_segments {
            if let (Some(u), Some(v)) = (
                find_vertex_by_xy(&surface.vertices, a),
                find_vertex_by_xy(&surface.vertices, b),
            ) && u != v
            {
                recover_constraint_edge(&surface.vertices, &mut surface.triangles, u, v, 0)?;
            }
        }
        surface = TinSurface::from_mesh(surface.vertices, surface.triangles)?;
    }

    for clip_poly in &clip_polygons {
        surface = apply_clip_boundary(&surface, clip_poly)?;
    }

    Ok(surface)
}

fn upsert_vertex_xy(vertices: &mut Vec<[f64; 3]>, point: [f64; 3]) {
    if let Some(idx) = find_vertex_by_xy(vertices, [point[0], point[1]]) {
        vertices[idx][2] = point[2];
    } else {
        vertices.push(point);
    }
}

fn find_vertex_by_xy(vertices: &[[f64; 3]], xy: [f64; 2]) -> Option<usize> {
    vertices
        .iter()
        .position(|v| (v[0] - xy[0]).abs() <= XY_MERGE_EPS && (v[1] - xy[1]).abs() <= XY_MERGE_EPS)
}

fn validate_clip_polygon(raw: &[[f64; 2]]) -> Result<Vec<[f64; 2]>, CivilError> {
    if raw.len() < 3 {
        return Err(CivilError::InvalidTerrain(
            "ClipBoundary polygon requires at least 3 vertices".to_owned(),
        ));
    }
    let mut poly: Vec<[f64; 2]> = Vec::with_capacity(raw.len());
    for (i, &p) in raw.iter().enumerate() {
        if !p[0].is_finite() || !p[1].is_finite() {
            return Err(CivilError::InvalidTerrain(format!(
                "ClipBoundary vertex {i} contains non-finite coordinate: {p:?}"
            )));
        }
        if let Some(&last) = poly.last()
            && (p[0] - last[0]).hypot(p[1] - last[1]) <= XY_MERGE_EPS
        {
            continue;
        }
        poly.push(p);
    }
    if poly.len() >= 2
        && let (Some(&first), Some(&last)) = (poly.first(), poly.last())
        && (first[0] - last[0]).hypot(first[1] - last[1]) <= XY_MERGE_EPS
    {
        poly.pop();
    }
    if poly.len() < 3 {
        return Err(CivilError::InvalidTerrain(
            "ClipBoundary polygon requires at least 3 distinct vertices".to_owned(),
        ));
    }
    let area2 = polygon_signed_area2(&poly);
    if area2.abs() <= 1e-8 {
        return Err(CivilError::InvalidTerrain(
            "ClipBoundary polygon has near-zero area".to_owned(),
        ));
    }
    if area2 < 0.0 {
        poly.reverse();
    }
    validate_simple_polygon(&poly, "ClipBoundary polygon")?;
    Ok(poly)
}

fn apply_clip_boundary(surface: &TinSurface, poly: &[[f64; 2]]) -> Result<TinSurface, CivilError> {
    let mut kept_tris = Vec::new();
    for &[i0, i1, i2] in &surface.triangles {
        let (Some(&p0), Some(&p1), Some(&p2)) = (
            surface.vertices.get(i0),
            surface.vertices.get(i1),
            surface.vertices.get(i2),
        ) else {
            continue;
        };
        let centroid = [(p0[0] + p1[0] + p2[0]) / 3.0, (p0[1] + p1[1] + p2[1]) / 3.0];
        if point_in_or_on_polygon(centroid, poly) {
            kept_tris.push([i0, i1, i2]);
        }
    }
    if kept_tris.is_empty() {
        return Err(CivilError::InvalidTerrain(
            "ClipBoundary removed all triangles from the surface".to_owned(),
        ));
    }

    let mut remap: HashMap<usize, usize> = HashMap::new();
    let mut new_verts = Vec::new();
    let mut new_tris = Vec::with_capacity(kept_tris.len());
    for [i0, i1, i2] in kept_tris {
        let mut map_v = |old: usize| -> usize {
            if let Some(&idx) = remap.get(&old) {
                idx
            } else {
                let idx = new_verts.len();
                new_verts.push(surface.vertices[old]);
                remap.insert(old, idx);
                idx
            }
        };
        let n0 = map_v(i0);
        let n1 = map_v(i1);
        let n2 = map_v(i2);
        new_tris.push([n0, n1, n2]);
    }

    TinSurface::from_mesh(new_verts, new_tris)
}

#[cfg(test)]
mod tests {
    use super::{SurfaceDefinition, SurfaceEditOp};
    use crate::error::CivilError;
    use crate::tin::TinSurface;

    fn base_points() -> Vec<[f64; 3]> {
        vec![
            [0.0, 0.0, 10.0],
            [100.0, 0.0, 10.0],
            [100.0, 100.0, 10.0],
            [0.0, 100.0, 10.0],
            [50.0, 50.0, 10.0],
        ]
    }

    #[test]
    fn surface_dag_caches_by_sha256_and_rebuilds_only_on_change() -> Result<(), CivilError> {
        let mut def = SurfaceDefinition::new();
        assert!(def.is_dirty());
        assert_eq!(def.rebuild_count(), 0);

        def.push_op(SurfaceEditOp::AddPoints(base_points()));
        let hash1 = def.content_hash_hex();
        assert_eq!(hash1.len(), 64);

        let z_first = def
            .evaluate()?
            .sample_elevation(25.0, 25.0)
            .ok_or_else(|| CivilError::InvalidTerrain("sample missed".to_owned()))?;
        assert!((z_first - 10.0).abs() < 1e-10);
        assert_eq!(def.rebuild_count(), 1);
        assert!(!def.is_dirty());
        assert_eq!(def.cached_hash_hex(), Some(hash1.as_str()));

        // Re-evaluating with unchanged ops must hit cache (rebuild_count stays 1).
        let _ = def.evaluate()?;
        assert_eq!(def.rebuild_count(), 1);

        // Appending RaiseLower changes hash and triggers deterministic rebuild.
        def.push_op(SurfaceEditOp::RaiseLower(2.5));
        assert!(def.is_dirty());
        let hash2 = def.content_hash_hex();
        assert_ne!(hash1, hash2);

        let z_raised = def
            .evaluate()?
            .sample_elevation(25.0, 25.0)
            .ok_or_else(|| CivilError::InvalidTerrain("raised sample missed".to_owned()))?;
        assert!((z_raised - 12.5).abs() < 1e-10);
        assert_eq!(def.rebuild_count(), 2);

        // Removing the RaiseLower op restores hash1 and rebuilds back to 10.0 m.
        let removed = def.remove_op(1)?;
        assert_eq!(removed, SurfaceEditOp::RaiseLower(2.5));
        assert_eq!(def.content_hash_hex(), hash1);
        let z_restored = def
            .evaluate()?
            .sample_elevation(25.0, 25.0)
            .ok_or_else(|| CivilError::InvalidTerrain("restored sample missed".to_owned()))?;
        assert!((z_restored - 10.0).abs() < 1e-10);
        assert_eq!(def.rebuild_count(), 3);
        Ok(())
    }

    #[test]
    fn surface_dag_applies_breakline_clip_and_paste_surface() -> Result<(), CivilError> {
        let mut def = SurfaceDefinition::with_ops(vec![
            SurfaceEditOp::AddPoints(vec![
                [0.0, 0.0, 10.0],
                [100.0, 0.0, 10.0],
                [100.0, 100.0, 10.0],
                [0.0, 100.0, 10.0],
            ]),
            // Elevated ridge breakline across diagonal.
            SurfaceEditOp::AddBreakline(vec![[20.0, 20.0, 15.0], [80.0, 80.0, 15.0]]),
        ]);

        let surf = def.evaluate()?;
        let z_ridge = surf
            .sample_elevation(50.0, 50.0)
            .ok_or_else(|| CivilError::InvalidTerrain("ridge sample missed".to_owned()))?;
        assert!(
            (z_ridge - 15.0).abs() < 1e-9,
            "expected breakline ridge elevation 15.0, got {z_ridge}"
        );

        // Paste a flat 20.0 m pad covering [30..70, 30..70].
        let pad_tin = TinSurface::from_points_delaunay(&[
            [30.0, 30.0, 20.0],
            [70.0, 30.0, 20.0],
            [70.0, 70.0, 20.0],
            [30.0, 70.0, 20.0],
        ])?;
        def.push_op(SurfaceEditOp::PasteSurface(pad_tin));

        let pasted = def.evaluate()?;
        let z_pad = pasted
            .sample_elevation(50.0, 50.0)
            .ok_or_else(|| CivilError::InvalidTerrain("pasted pad sample missed".to_owned()))?;
        assert!((z_pad - 20.0).abs() < 1e-9);

        // Clip to [25..75, 25..75] so far corner (5, 5) is excluded.
        def.push_op(SurfaceEditOp::ClipBoundary(vec![
            [25.0, 25.0],
            [75.0, 25.0],
            [75.0, 75.0],
            [25.0, 75.0],
        ]));
        let clipped = def.evaluate()?;
        assert!(clipped.sample_elevation(5.0, 5.0).is_none());
        let z_center = clipped
            .sample_elevation(50.0, 50.0)
            .ok_or_else(|| CivilError::InvalidTerrain("clipped center missed".to_owned()))?;
        assert!((z_center - 20.0).abs() < 1e-9);
        Ok(())
    }

    #[test]
    fn surface_dag_rejects_empty_and_out_of_bounds_edits() {
        let mut def = SurfaceDefinition::new();
        assert!(matches!(def.evaluate(), Err(CivilError::InvalidTerrain(_))));
        assert!(matches!(
            def.remove_op(0),
            Err(CivilError::InvalidTerrain(_))
        ));
        assert!(matches!(
            def.replace_op(0, SurfaceEditOp::RaiseLower(1.0)),
            Err(CivilError::InvalidTerrain(_))
        ));
        assert!(matches!(
            def.insert_op(2, SurfaceEditOp::RaiseLower(1.0)),
            Err(CivilError::InvalidTerrain(_))
        ));
    }
}
