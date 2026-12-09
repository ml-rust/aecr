//! Pure-Rust ASCII DXF 3D contour importer for survey TIN terrain construction.

#![forbid(unsafe_code)]

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::error::CivilError;
use crate::tin::TinSurface;

/// Configuration for importing 3D contour entities from an ASCII DXF document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DxfContourImportConfig {
    /// Minimum horizontal XY spacing in meters between retained sample points.
    pub min_point_spacing_m: f64,
    /// Optional DXF layer name filter (case-insensitive); `None` accepts all layers.
    pub layer_filter: Option<String>,
    /// Scale factor converting DXF drawing units into meters.
    pub unit_scale_to_m: f64,
}

impl Default for DxfContourImportConfig {
    fn default() -> Self {
        Self {
            min_point_spacing_m: 0.05,
            layer_filter: None,
            unit_scale_to_m: 1.0,
        }
    }
}

/// Summary statistics from parsing ASCII DXF contour entities.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DxfContourReport {
    /// Number of contour polyline entities (`LWPOLYLINE` and `POLYLINE`) imported.
    pub contour_polylines: usize,
    /// Total deduplicated 3D sample points retained.
    pub sample_points: usize,
    /// Minimum sampled elevation in meters.
    pub min_elevation_m: f64,
    /// Maximum sampled elevation in meters.
    pub max_elevation_m: f64,
    /// Number of candidate points skipped by XY spacing deduplication.
    pub skipped_duplicates: usize,
}

/// Parses 3D contour and survey points from an ASCII DXF `ENTITIES` section.
///
/// Supports `LWPOLYLINE` (group code `38` elevation with `10`/`20` vertices),
/// `POLYLINE`/`VERTEX` (`10`/`20`/`30`), `LINE` (`10`/`20`/`30` and `11`/`21`/`31`),
/// and `POINT` (`10`/`20`/`30`), scaling coordinates by `config.unit_scale_to_m`
/// and deduplicating XY points within `config.min_point_spacing_m`.
pub fn parse_dxf_contours(
    dxf_text: &str,
    config: &DxfContourImportConfig,
) -> Result<(Vec<[f64; 3]>, DxfContourReport), CivilError> {
    if !config.min_point_spacing_m.is_finite() || config.min_point_spacing_m < 0.0 {
        return Err(CivilError::InvalidTerrain(format!(
            "min_point_spacing_m must be finite and >= 0 (got {})",
            config.min_point_spacing_m
        )));
    }
    if !config.unit_scale_to_m.is_finite() || config.unit_scale_to_m <= 0.0 {
        return Err(CivilError::InvalidTerrain(format!(
            "unit_scale_to_m must be finite and > 0 (got {})",
            config.unit_scale_to_m
        )));
    }

    let mut pairs = DxfPairIter::new(dxf_text);
    let mut found_entities_section = false;
    let mut in_entities_section = false;
    let mut pending_section_name = false;

    let mut active = ActiveEntity::None;
    let mut dedup = PointDeduplicator::new(config.min_point_spacing_m);
    let mut contour_polylines = 0usize;

    while let Some((code, value)) = pairs.next_pair()? {
        if !in_entities_section {
            if code == 0 {
                pending_section_name = value.eq_ignore_ascii_case("SECTION");
            } else if pending_section_name && code == 2 {
                pending_section_name = false;
                if value.eq_ignore_ascii_case("ENTITIES") {
                    found_entities_section = true;
                    in_entities_section = true;
                }
            } else {
                pending_section_name = false;
            }
            continue;
        }

        if code == 0 {
            if value.eq_ignore_ascii_case("ENDSEC") || value.eq_ignore_ascii_case("EOF") {
                flush_entity(&mut active, config, &mut dedup, &mut contour_polylines)?;
                break;
            }

            if value.eq_ignore_ascii_case("VERTEX")
                && let ActiveEntity::Polyline {
                    default_z,
                    vertices,
                    in_vertex,
                    vx,
                    vy,
                    vz,
                    ..
                } = &mut active
            {
                if *in_vertex {
                    flush_polyline_vertex(*default_z, vertices, vx, vy, vz);
                }
                *in_vertex = true;
                *vx = None;
                *vy = None;
                *vz = None;
                continue;
            }

            if value.eq_ignore_ascii_case("SEQEND") {
                flush_entity(&mut active, config, &mut dedup, &mut contour_polylines)?;
                active = ActiveEntity::None;
                continue;
            }

            flush_entity(&mut active, config, &mut dedup, &mut contour_polylines)?;
            active = start_entity(value);
            continue;
        }

        feed_entity_group(&mut active, code, value)?;
    }

    if !found_entities_section {
        return Err(CivilError::InvalidTerrain(
            "DXF document does not contain an ENTITIES section".to_owned(),
        ));
    }

    flush_entity(&mut active, config, &mut dedup, &mut contour_polylines)?;

    if dedup.points.is_empty() {
        return Err(CivilError::InvalidTerrain(
            "DXF ENTITIES section yielded no contour sample points".to_owned(),
        ));
    }

    let report = DxfContourReport {
        contour_polylines,
        sample_points: dedup.points.len(),
        min_elevation_m: dedup.min_elevation_m,
        max_elevation_m: dedup.max_elevation_m,
        skipped_duplicates: dedup.skipped_duplicates,
    };

    Ok((dedup.points, report))
}

/// Parses ASCII DXF contours and triangulates the retained points into a [`TinSurface`].
pub fn import_dxf_contours_to_tin(
    dxf_text: &str,
    config: &DxfContourImportConfig,
) -> Result<(TinSurface, DxfContourReport), CivilError> {
    let (points, report) = parse_dxf_contours(dxf_text, config)?;
    let tin = TinSurface::from_points_delaunay(&points)?;
    Ok((tin, report))
}

struct DxfPairIter<'a> {
    lines: std::str::Lines<'a>,
}

impl<'a> DxfPairIter<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            lines: text.lines(),
        }
    }

    fn next_pair(&mut self) -> Result<Option<(i32, &'a str)>, CivilError> {
        loop {
            let Some(code_line) = self.lines.next() else {
                return Ok(None);
            };
            let code_trimmed = code_line.trim();
            if code_trimmed.is_empty() {
                continue;
            }
            let code: i32 = code_trimmed.parse().map_err(|_| {
                CivilError::InvalidTerrain(format!("invalid DXF group code: '{code_trimmed}'"))
            })?;
            let value_line = self.lines.next().ok_or_else(|| {
                CivilError::InvalidTerrain(format!(
                    "unexpected end of DXF input after group code {code}"
                ))
            })?;
            return Ok(Some((code, value_line.trim())));
        }
    }
}

enum ActiveEntity {
    None,
    LwPolyline {
        layer: String,
        elevation: f64,
        vertices_xy: Vec<[f64; 2]>,
        pending_x: Option<f64>,
        pending_y: Option<f64>,
    },
    Polyline {
        layer: String,
        default_z: f64,
        vertices: Vec<[f64; 3]>,
        in_vertex: bool,
        vx: Option<f64>,
        vy: Option<f64>,
        vz: Option<f64>,
    },
    Line {
        layer: String,
        x1: Option<f64>,
        y1: Option<f64>,
        z1: f64,
        x2: Option<f64>,
        y2: Option<f64>,
        z2: f64,
    },
    Point {
        layer: String,
        x: Option<f64>,
        y: Option<f64>,
        z: f64,
    },
    Skipped,
}

fn start_entity(name: &str) -> ActiveEntity {
    if name.eq_ignore_ascii_case("LWPOLYLINE") {
        ActiveEntity::LwPolyline {
            layer: String::new(),
            elevation: 0.0,
            vertices_xy: Vec::new(),
            pending_x: None,
            pending_y: None,
        }
    } else if name.eq_ignore_ascii_case("POLYLINE") {
        ActiveEntity::Polyline {
            layer: String::new(),
            default_z: 0.0,
            vertices: Vec::new(),
            in_vertex: false,
            vx: None,
            vy: None,
            vz: None,
        }
    } else if name.eq_ignore_ascii_case("LINE") {
        ActiveEntity::Line {
            layer: String::new(),
            x1: None,
            y1: None,
            z1: 0.0,
            x2: None,
            y2: None,
            z2: 0.0,
        }
    } else if name.eq_ignore_ascii_case("POINT") {
        ActiveEntity::Point {
            layer: String::new(),
            x: None,
            y: None,
            z: 0.0,
        }
    } else {
        ActiveEntity::Skipped
    }
}

fn feed_entity_group(active: &mut ActiveEntity, code: i32, value: &str) -> Result<(), CivilError> {
    match active {
        ActiveEntity::None | ActiveEntity::Skipped => Ok(()),
        ActiveEntity::LwPolyline {
            layer,
            elevation,
            vertices_xy,
            pending_x,
            pending_y,
        } => {
            match code {
                8 => *layer = value.to_owned(),
                38 => *elevation = parse_f64(value, code)?,
                10 => {
                    let x = parse_f64(value, code)?;
                    if let Some(y) = pending_y.take() {
                        vertices_xy.push([x, y]);
                        *pending_x = None;
                    } else {
                        *pending_x = Some(x);
                    }
                }
                20 => {
                    let y = parse_f64(value, code)?;
                    if let Some(x) = pending_x.take() {
                        vertices_xy.push([x, y]);
                        *pending_y = None;
                    } else {
                        *pending_y = Some(y);
                    }
                }
                _ => {}
            }
            Ok(())
        }
        ActiveEntity::Polyline {
            layer,
            default_z,
            in_vertex,
            vx,
            vy,
            vz,
            ..
        } => {
            if *in_vertex {
                match code {
                    10 => *vx = Some(parse_f64(value, code)?),
                    20 => *vy = Some(parse_f64(value, code)?),
                    30 => *vz = Some(parse_f64(value, code)?),
                    _ => {}
                }
            } else {
                match code {
                    8 => *layer = value.to_owned(),
                    30 => *default_z = parse_f64(value, code)?,
                    _ => {}
                }
            }
            Ok(())
        }
        ActiveEntity::Line {
            layer,
            x1,
            y1,
            z1,
            x2,
            y2,
            z2,
        } => {
            match code {
                8 => *layer = value.to_owned(),
                10 => *x1 = Some(parse_f64(value, code)?),
                20 => *y1 = Some(parse_f64(value, code)?),
                30 => *z1 = parse_f64(value, code)?,
                11 => *x2 = Some(parse_f64(value, code)?),
                21 => *y2 = Some(parse_f64(value, code)?),
                31 => *z2 = parse_f64(value, code)?,
                _ => {}
            }
            Ok(())
        }
        ActiveEntity::Point { layer, x, y, z } => {
            match code {
                8 => *layer = value.to_owned(),
                10 => *x = Some(parse_f64(value, code)?),
                20 => *y = Some(parse_f64(value, code)?),
                30 => *z = parse_f64(value, code)?,
                _ => {}
            }
            Ok(())
        }
    }
}

fn flush_polyline_vertex(
    default_z: f64,
    vertices: &mut Vec<[f64; 3]>,
    vx: &mut Option<f64>,
    vy: &mut Option<f64>,
    vz: &mut Option<f64>,
) {
    if let (Some(x), Some(y)) = (vx.take(), vy.take()) {
        let z = vz.take().unwrap_or(default_z);
        vertices.push([x, y, z]);
    } else {
        *vz = None;
    }
}

fn flush_entity(
    active: &mut ActiveEntity,
    config: &DxfContourImportConfig,
    dedup: &mut PointDeduplicator,
    contour_polylines: &mut usize,
) -> Result<(), CivilError> {
    let entity = std::mem::replace(active, ActiveEntity::None);
    let scale = config.unit_scale_to_m;

    match entity {
        ActiveEntity::None | ActiveEntity::Skipped => Ok(()),
        ActiveEntity::LwPolyline {
            layer,
            elevation,
            mut vertices_xy,
            pending_x,
            pending_y,
        } => {
            if let (Some(x), Some(y)) = (pending_x, pending_y) {
                vertices_xy.push([x, y]);
            }
            if !layer_matches(&layer, config.layer_filter.as_deref()) || vertices_xy.is_empty() {
                return Ok(());
            }
            *contour_polylines += 1;
            for [x, y] in vertices_xy {
                dedup.insert([x * scale, y * scale, elevation * scale])?;
            }
            Ok(())
        }
        ActiveEntity::Polyline {
            layer,
            default_z,
            mut vertices,
            in_vertex,
            mut vx,
            mut vy,
            mut vz,
        } => {
            if in_vertex {
                flush_polyline_vertex(default_z, &mut vertices, &mut vx, &mut vy, &mut vz);
            }
            if !layer_matches(&layer, config.layer_filter.as_deref()) || vertices.is_empty() {
                return Ok(());
            }
            *contour_polylines += 1;
            for [x, y, z] in vertices {
                dedup.insert([x * scale, y * scale, z * scale])?;
            }
            Ok(())
        }
        ActiveEntity::Line {
            layer,
            x1,
            y1,
            z1,
            x2,
            y2,
            z2,
        } => {
            if !layer_matches(&layer, config.layer_filter.as_deref()) {
                return Ok(());
            }
            if let (Some(ax), Some(ay)) = (x1, y1) {
                dedup.insert([ax * scale, ay * scale, z1 * scale])?;
            }
            if let (Some(bx), Some(by)) = (x2, y2) {
                dedup.insert([bx * scale, by * scale, z2 * scale])?;
            }
            Ok(())
        }
        ActiveEntity::Point { layer, x, y, z } => {
            if !layer_matches(&layer, config.layer_filter.as_deref()) {
                return Ok(());
            }
            if let (Some(px), Some(py)) = (x, y) {
                dedup.insert([px * scale, py * scale, z * scale])?;
            }
            Ok(())
        }
    }
}

fn layer_matches(layer: &str, filter: Option<&str>) -> bool {
    match filter {
        None => true,
        Some(expected) => layer.eq_ignore_ascii_case(expected.trim()),
    }
}

fn parse_f64(value: &str, code: i32) -> Result<f64, CivilError> {
    let parsed: f64 = value.parse().map_err(|_| {
        CivilError::InvalidTerrain(format!(
            "invalid numeric DXF value '{value}' for group code {code}"
        ))
    })?;
    if !parsed.is_finite() {
        return Err(CivilError::InvalidTerrain(format!(
            "non-finite DXF coordinate '{value}' for group code {code}"
        )));
    }
    Ok(parsed)
}

struct PointDeduplicator {
    points: Vec<[f64; 3]>,
    skipped_duplicates: usize,
    min_elevation_m: f64,
    max_elevation_m: f64,
    spacing_sq: f64,
    cell_size: f64,
    origin_xy: Option<[f64; 2]>,
    grid: HashMap<(i64, i64), Vec<usize>>,
}

impl PointDeduplicator {
    fn new(min_point_spacing_m: f64) -> Self {
        Self {
            points: Vec::new(),
            skipped_duplicates: 0,
            min_elevation_m: f64::INFINITY,
            max_elevation_m: f64::NEG_INFINITY,
            spacing_sq: min_point_spacing_m * min_point_spacing_m,
            cell_size: min_point_spacing_m.max(1e-9),
            origin_xy: None,
            grid: HashMap::new(),
        }
    }

    fn insert(&mut self, point: [f64; 3]) -> Result<(), CivilError> {
        if !point[0].is_finite() || !point[1].is_finite() || !point[2].is_finite() {
            return Err(CivilError::InvalidTerrain(format!(
                "scaled DXF point contains non-finite coordinate: {point:?}"
            )));
        }
        let origin = *self.origin_xy.get_or_insert([point[0], point[1]]);
        let cx = ((point[0] - origin[0]) / self.cell_size).floor() as i64;
        let cy = ((point[1] - origin[1]) / self.cell_size).floor() as i64;

        for dy in -1..=1 {
            for dx in -1..=1 {
                if let Some(bucket) = self.grid.get(&(cx + dx, cy + dy)) {
                    for &idx in bucket {
                        let existing = self.points[idx];
                        let d2 =
                            (point[0] - existing[0]).powi(2) + (point[1] - existing[1]).powi(2);
                        if d2 <= self.spacing_sq {
                            self.skipped_duplicates += 1;
                            return Ok(());
                        }
                    }
                }
            }
        }

        let idx = self.points.len();
        self.points.push(point);
        self.min_elevation_m = self.min_elevation_m.min(point[2]);
        self.max_elevation_m = self.max_elevation_m.max(point[2]);
        self.grid.entry((cx, cy)).or_default().push(idx);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{DxfContourImportConfig, import_dxf_contours_to_tin, parse_dxf_contours};
    use crate::error::CivilError;

    fn build_synthetic_contour_dxf() -> String {
        // Plane z = 10.0 + 0.04 * y across x in [0, 100], y in [0, 100].
        // Contours at y = 0 (z = 10 m), y = 50 (z = 12 m), y = 100 (z = 14 m),
        // plus 3D POINT spot elevations, a 3D POLYLINE/VERTEX, and a LINE.
        let mut dxf = String::from("0\nSECTION\n2\nENTITIES\n");

        // LWPOLYLINE contours at z = 10 m, 12 m, 14 m on layer CONTOURS.
        for (y, elev) in [(0.0_f64, 10.0_f64), (50.0, 12.0), (100.0, 14.0)] {
            dxf.push_str("0\nLWPOLYLINE\n8\nCONTOURS\n38\n");
            dxf.push_str(&format!("{elev}\n"));
            for ix in 0..=5 {
                let x = ix as f64 * 20.0;
                dxf.push_str(&format!("10\n{x}\n20\n{y}\n"));
            }
        }

        // Duplicate vertex within min_point_spacing_m (0.02 m from (20.0, 50.0)) to test dedup.
        dxf.push_str("0\nPOINT\n8\nCONTOURS\n10\n20.02\n20\n50.0\n30\n12.0\n");

        // Interior 3D POINT spot elevations lying on z = 10.0 + 0.04 * y.
        for (x, y) in [
            (25.0_f64, 25.0_f64),
            (75.0, 25.0),
            (25.0, 75.0),
            (75.0, 75.0),
        ] {
            let z = 10.0 + 0.04 * y;
            dxf.push_str(&format!(
                "0\nPOINT\n8\nCONTOURS\n10\n{x}\n20\n{y}\n30\n{z}\n"
            ));
        }

        // 3D POLYLINE/VERTEX along y = 25 m on an unrelated layer to verify layer filtering too.
        dxf.push_str("0\nPOLYLINE\n8\nOTHER\n30\n11.0\n");
        dxf.push_str("0\nVERTEX\n10\n50.0\n20\n25.0\n30\n11.0\n");
        dxf.push_str("0\nVERTEX\n10\n90.0\n20\n25.0\n30\n11.0\n");
        dxf.push_str("0\nSEQEND\n");

        // 3D LINE on layer CONTOURS along y = 75 m.
        dxf.push_str(
            "0\nLINE\n8\nCONTOURS\n10\n50.0\n20\n75.0\n30\n13.0\n11\n90.0\n21\n75.0\n31\n13.0\n",
        );

        dxf.push_str("0\nENDSEC\n0\nEOF\n");
        dxf
    }

    #[test]
    fn dxf_multi_contour_imports_to_accurate_tin() -> Result<(), CivilError> {
        let dxf = build_synthetic_contour_dxf();
        let config = DxfContourImportConfig::default();

        let (tin, report) = import_dxf_contours_to_tin(&dxf, &config)?;
        assert_eq!(report.contour_polylines, 4);
        assert_eq!(report.skipped_duplicates, 1);
        assert_eq!(report.sample_points, 26);
        assert!((report.min_elevation_m - 10.0).abs() < 1e-9);
        assert!((report.max_elevation_m - 14.0).abs() < 1e-9);

        // Interpolate across contours and verify < 0.05 m accuracy against z = 10 + 0.04 * y.
        for (px, py) in [
            (10.0, 12.5),
            (50.0, 37.5),
            (63.0, 62.5),
            (85.0, 87.5),
            (40.0, 50.0),
        ] {
            let sampled = tin.sample_elevation(px, py).ok_or_else(|| {
                CivilError::InvalidTerrain(format!("missing TIN sample at ({px}, {py})"))
            })?;
            let expected = 10.0 + 0.04 * py;
            assert!(
                (sampled - expected).abs() < 0.05,
                "elevation mismatch at ({px}, {py}): sampled {sampled}, expected {expected}"
            );
        }
        Ok(())
    }

    #[test]
    fn dxf_layer_filter_and_unit_scale_apply_cleanly() -> Result<(), CivilError> {
        let dxf = build_synthetic_contour_dxf();
        let config = DxfContourImportConfig {
            min_point_spacing_m: 0.05,
            layer_filter: Some("contours".to_owned()),
            unit_scale_to_m: 0.001,
        };

        let (points, report) = parse_dxf_contours(&dxf, &config)?;
        assert_eq!(report.contour_polylines, 3);
        assert!((report.min_elevation_m - 0.010).abs() < 1e-9);
        assert!((report.max_elevation_m - 0.014).abs() < 1e-9);
        // At 0.001 scale, points are 0.02 m apart horizontally (< 0.05 m spacing),
        // so deduplication filters densely packed scaled vertices while preserving valid points.
        assert!(!points.is_empty());
        assert!(report.skipped_duplicates >= 1);
        Ok(())
    }
}
