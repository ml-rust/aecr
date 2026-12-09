//! Parametric curtain wall grids, mullions, panels, B-Rep solid generation, and quantity takeoff.

use std::collections::BTreeMap;

use cadr::brep::BrepModel;
use serde::{Deserialize, Serialize};

use crate::error::ArchError;
use crate::geom::make_prism_at;

const GEOM_TOL: f64 = 1e-9;
const MIN_SPAN_M: f64 = 1e-6;
const DEFAULT_DOOR_THICKNESS_M: f64 = 0.05;

/// Subdivision rule for vertical mullions or horizontal transoms in a curtain wall grid.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum CurtainGridSpacing {
    /// Uniform bay spacing in meters (`m`, strictly positive).
    FixedDistance(f64),
    /// Equal subdivision into a fixed number of bays (`>= 1`).
    FixedCount(usize),
    /// Explicit ascending gridline offsets from the wall start or base in meters (`m`).
    ExplicitOffsets(Vec<f64>),
}

/// Cross-section profile shared by vertical mullions and horizontal transoms.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MullionProfile {
    /// Face width of the mullion in meters (`m`, strictly positive).
    pub width_m: f64,
    /// Depth of the mullion perpendicular to the wall plane in meters (`m`, strictly positive).
    pub depth_m: f64,
    /// Material specification identifier.
    pub material: String,
}

/// Functional panel infill assigned to a curtain wall grid cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum CurtainPanelKind {
    /// Insulated glazing unit panel with thickness and thermal transmittance.
    Glazed {
        /// Glazing thickness in meters (`m`, strictly positive).
        thickness_m: f64,
        /// Thermal transmittance in `W/(m^2*K)` (strictly positive).
        u_value_w_m2k: f64,
    },
    /// Opaque insulated spandrel panel.
    Spandrel {
        /// Spandrel thickness in meters (`m`, strictly positive).
        thickness_m: f64,
        /// Material specification identifier.
        material: String,
    },
    /// Ventilation louver panel.
    Louver {
        /// Louver assembly thickness in meters (`m`, strictly positive).
        thickness_m: f64,
        /// Free ventilation area ratio in `(0.0, 1.0]`.
        free_area_ratio: f64,
    },
    /// Integrated curtain-wall door panel.
    DoorPanel {
        /// Door leaf width in meters (`m`, strictly positive).
        width_m: f64,
        /// Door leaf height in meters (`m`, strictly positive).
        height_m: f64,
    },
}

/// Parametric specification of a straight curtain wall with mullions, transoms, and panels.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CurtainWallSpec {
    /// Human-readable curtain wall name.
    pub name: String,
    /// Centerline start point `[x, y]` in plan meters (`m`).
    pub start_xy: [f64; 2],
    /// Centerline end point `[x, y]` in plan meters (`m`).
    pub end_xy: [f64; 2],
    /// Base elevation in world meters (`m`).
    pub base_z_m: f64,
    /// Total curtain wall height in meters (`m`, strictly positive).
    pub height_m: f64,
    /// Vertical mullion grid spacing along the wall span.
    pub vertical_grid: CurtainGridSpacing,
    /// Horizontal transom grid spacing along the wall height.
    pub horizontal_grid: CurtainGridSpacing,
    /// Cross-section profile shared by mullions and transoms.
    pub mullion: MullionProfile,
    /// Default panel infill assigned to every grid cell.
    pub default_panel: CurtainPanelKind,
    /// Per-cell `(column, row)` panel overrides (`0`-indexed from start and base).
    #[serde(default, with = "cell_key_map_serde")]
    pub panel_overrides: BTreeMap<(usize, usize), CurtainPanelKind>,
    /// Merged grid cell spans mapping origin `(col, row)` to `(col_span, row_span)`.
    #[serde(default, with = "cell_key_map_serde")]
    pub merged_cells: BTreeMap<(usize, usize), (usize, usize)>,
    /// Per-gridline mullion/transom profile overrides keyed by `"V{idx}"` or `"H{idx}"`.
    #[serde(default)]
    pub mullion_overrides: BTreeMap<String, MullionProfile>,
}

mod cell_key_map_serde {
    use std::collections::BTreeMap;

    use serde::de::Error as _;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub(super) fn serialize<S, V>(
        map: &BTreeMap<(usize, usize), V>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
        V: Serialize,
    {
        let str_map: BTreeMap<String, &V> = map
            .iter()
            .map(|((col, row), val)| (format!("{col},{row}"), val))
            .collect();
        str_map.serialize(serializer)
    }

    pub(super) fn deserialize<'de, D, V>(
        deserializer: D,
    ) -> Result<BTreeMap<(usize, usize), V>, D::Error>
    where
        D: Deserializer<'de>,
        V: Deserialize<'de>,
    {
        let str_map = BTreeMap::<String, V>::deserialize(deserializer)?;
        let mut out = BTreeMap::new();
        for (key, val) in str_map {
            let Some((c_str, r_str)) = key.split_once(',') else {
                return Err(D::Error::custom(format!(
                    "invalid curtain cell key '{key}', expected 'col,row'"
                )));
            };
            let col = c_str
                .parse::<usize>()
                .map_err(|_| D::Error::custom(format!("invalid column index in '{key}'")))?;
            let row = r_str
                .parse::<usize>()
                .map_err(|_| D::Error::custom(format!("invalid row index in '{key}'")))?;
            out.insert((col, row), val);
        }
        Ok(out)
    }
}

impl CurtainWallSpec {
    /// Splits vertical bay `col_idx` at fractional position `ratio` in `(0.05..0.95)`,
    /// materializing [`CurtainGridSpacing::ExplicitOffsets`] if needed.
    pub fn split_vertical_bay(&mut self, col_idx: usize, ratio: f64) -> Result<(), ArchError> {
        if !ratio.is_finite() || !(0.05..0.95).contains(&ratio) {
            return Err(ArchError::InvalidDimensions(format!(
                "vertical bay split ratio must be finite and in (0.05..0.95), got {ratio}"
            )));
        }
        let length_m = (self.end_xy[0] - self.start_xy[0]).hypot(self.end_xy[1] - self.start_xy[1]);
        if !length_m.is_finite() || length_m <= MIN_SPAN_M {
            return Err(ArchError::InvalidDimensions(format!(
                "curtain wall '{}' span length must exceed {MIN_SPAN_M} m",
                self.name
            )));
        }
        let u_lines = compute_gridlines(&self.vertical_grid, length_m, "vertical_grid")?;
        let cols = u_lines.len().saturating_sub(1);
        if col_idx >= cols {
            return Err(ArchError::InvalidDimensions(format!(
                "vertical bay index {col_idx} out of bounds for {cols} columns"
            )));
        }

        let new_u = u_lines[col_idx] + ratio * (u_lines[col_idx + 1] - u_lines[col_idx]);
        let mut interior = Vec::with_capacity(u_lines.len().saturating_sub(1));
        for (i, &u) in u_lines.iter().enumerate() {
            if i > 0 && i + 1 < u_lines.len() {
                interior.push(u);
            }
            if i == col_idx {
                interior.push(new_u);
            }
        }

        let mut candidate = self.clone();
        candidate.vertical_grid = CurtainGridSpacing::ExplicitOffsets(interior);
        candidate.panel_overrides = self
            .panel_overrides
            .iter()
            .map(|(&(c, r), panel)| {
                let nc = if c > col_idx { c + 1 } else { c };
                ((nc, r), panel.clone())
            })
            .collect();
        candidate.merged_cells = self
            .merged_cells
            .iter()
            .map(|(&(c, r), &(cs, rs))| {
                if c > col_idx {
                    ((c + 1, r), (cs, rs))
                } else if col_idx < c + cs {
                    ((c, r), (cs + 1, rs))
                } else {
                    ((c, r), (cs, rs))
                }
            })
            .collect();

        let _ = resolve_grid(&candidate)?;
        *self = candidate;
        Ok(())
    }

    /// Splits horizontal bay `row_idx` at fractional position `ratio` in `(0.05..0.95)`,
    /// materializing [`CurtainGridSpacing::ExplicitOffsets`] if needed.
    pub fn split_horizontal_bay(&mut self, row_idx: usize, ratio: f64) -> Result<(), ArchError> {
        if !ratio.is_finite() || !(0.05..0.95).contains(&ratio) {
            return Err(ArchError::InvalidDimensions(format!(
                "horizontal bay split ratio must be finite and in (0.05..0.95), got {ratio}"
            )));
        }
        if !self.height_m.is_finite() || self.height_m <= MIN_SPAN_M {
            return Err(ArchError::InvalidDimensions(format!(
                "curtain wall '{}' height must exceed {MIN_SPAN_M} m",
                self.name
            )));
        }
        let z_lines = compute_gridlines(&self.horizontal_grid, self.height_m, "horizontal_grid")?;
        let rows = z_lines.len().saturating_sub(1);
        if row_idx >= rows {
            return Err(ArchError::InvalidDimensions(format!(
                "horizontal bay index {row_idx} out of bounds for {rows} rows"
            )));
        }

        let new_z = z_lines[row_idx] + ratio * (z_lines[row_idx + 1] - z_lines[row_idx]);
        let mut interior = Vec::with_capacity(z_lines.len().saturating_sub(1));
        for (i, &z) in z_lines.iter().enumerate() {
            if i > 0 && i + 1 < z_lines.len() {
                interior.push(z);
            }
            if i == row_idx {
                interior.push(new_z);
            }
        }

        let mut candidate = self.clone();
        candidate.horizontal_grid = CurtainGridSpacing::ExplicitOffsets(interior);
        candidate.panel_overrides = self
            .panel_overrides
            .iter()
            .map(|(&(c, r), panel)| {
                let nr = if r > row_idx { r + 1 } else { r };
                ((c, nr), panel.clone())
            })
            .collect();
        candidate.merged_cells = self
            .merged_cells
            .iter()
            .map(|(&(c, r), &(cs, rs))| {
                if r > row_idx {
                    ((c, r + 1), (cs, rs))
                } else if row_idx < r + rs {
                    ((c, r), (cs, rs + 1))
                } else {
                    ((c, r), (cs, rs))
                }
            })
            .collect();

        let _ = resolve_grid(&candidate)?;
        *self = candidate;
        Ok(())
    }

    /// Merges a rectangular block of adjacent bays starting at `(col, row)` with span
    /// `(col_span, row_span)`, validating grid bounds and non-overlap and suppressing interior
    /// mullions/transoms inside the merged cell.
    pub fn merge_adjacent_bays(
        &mut self,
        col: usize,
        row: usize,
        col_span: usize,
        row_span: usize,
    ) -> Result<(), ArchError> {
        if col_span == 0 || row_span == 0 || (col_span == 1 && row_span == 1) {
            return Err(ArchError::InvalidDimensions(format!(
                "merged cell span ({col_span}, {row_span}) must cover at least 2 bays"
            )));
        }
        let grid = resolve_grid(self)?;
        let cols = grid.bay_u_ranges.len();
        let rows = grid.bay_z_ranges.len();
        let col_end = col.checked_add(col_span).ok_or_else(|| {
            ArchError::InvalidDimensions("merged cell column span overflows usize".to_owned())
        })?;
        let row_end = row.checked_add(row_span).ok_or_else(|| {
            ArchError::InvalidDimensions("merged cell row span overflows usize".to_owned())
        })?;
        if col_end > cols || row_end > rows {
            return Err(ArchError::InvalidDimensions(format!(
                "merged cell ({col}, {row})+{col_span}x{row_span} exceeds {cols}x{rows} grid"
            )));
        }

        for (&(mc, mr), &(mcs, mrs)) in &self.merged_cells {
            if col < mc + mcs && mc < col_end && row < mr + mrs && mr < row_end {
                return Err(ArchError::InvalidDimensions(format!(
                    "merged cell ({col}, {row})+{col_span}x{row_span} overlaps existing merge ({mc}, {mr})+{mcs}x{mrs}"
                )));
            }
        }

        let mut candidate = self.clone();
        candidate
            .merged_cells
            .insert((col, row), (col_span, row_span));
        candidate.panel_overrides.retain(|&(c, r), _| {
            !(c >= col && c < col_end && r >= row && r < row_end && (c, r) != (col, row))
        });

        let _ = resolve_grid(&candidate)?;
        *self = candidate;
        Ok(())
    }

    /// Assigns a custom [`MullionProfile`] to `grid_key` (for example, `"V1"` for vertical
    /// gridline 1 or `"H0"` for horizontal transom 0).
    pub fn swap_mullion_profile(
        &mut self,
        grid_key: impl Into<String>,
        profile: MullionProfile,
    ) -> Result<(), ArchError> {
        let key = grid_key.into();
        if key.trim().is_empty() {
            return Err(ArchError::InvalidDimensions(
                "mullion override grid_key must not be empty".to_owned(),
            ));
        }
        validate_mullion_profile(&profile, &key)?;

        let mut candidate = self.clone();
        candidate.mullion_overrides.insert(key, profile);
        let _ = resolve_grid(&candidate)?;
        *self = candidate;
        Ok(())
    }

    /// Replaces the panel at `(col, row)` with a [`CurtainPanelKind::DoorPanel`], validating
    /// bounds, merged-cell ownership, and clear opening fit.
    pub fn replace_panel_with_door(
        &mut self,
        col: usize,
        row: usize,
        door_kind: CurtainPanelKind,
    ) -> Result<(), ArchError> {
        if !matches!(door_kind, CurtainPanelKind::DoorPanel { .. }) {
            return Err(ArchError::InvalidDimensions(
                "replace_panel_with_door requires CurtainPanelKind::DoorPanel".to_owned(),
            ));
        }
        validate_panel_kind(&door_kind, format_args!("door_panel[({col}, {row})]"))?;
        if let Some((origin, _)) = covering_merge(&self.merged_cells, col, row)
            && origin != (col, row)
        {
            return Err(ArchError::InvalidDimensions(format!(
                "cell ({col}, {row}) is covered by merged cell origin ({}, {})",
                origin.0, origin.1
            )));
        }

        let mut candidate = self.clone();
        candidate.panel_overrides.insert((col, row), door_kind);
        let _ = resolve_grid(&candidate)?;
        *self = candidate;
        Ok(())
    }
}

/// Quantity takeoff summary for a curtain wall.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CurtainWallTakeoff {
    /// Total number of panel cells in the curtain wall grid.
    pub panel_count: usize,
    /// Total net glazed panel area in square meters (`m^2`).
    pub glazed_area_m2: f64,
    /// Total net spandrel panel area in square meters (`m^2`).
    pub spandrel_area_m2: f64,
    /// Total net louver panel area in square meters (`m^2`).
    pub louver_area_m2: f64,
    /// Total linear length of all vertical mullions and horizontal transoms in meters (`m`).
    pub total_mullion_length_m: f64,
    /// Total material volume of all mullions and transoms in cubic meters (`m^3`).
    pub mullion_volume_m3: f64,
}

struct ResolvedGrid {
    tangent: [f64; 2],
    normal: [f64; 2],
    v_spans: Vec<(f64, f64)>,
    h_spans: Vec<(f64, f64)>,
    v_profiles: Vec<MullionProfile>,
    h_profiles: Vec<MullionProfile>,
    bay_u_ranges: Vec<(f64, f64)>,
    bay_z_ranges: Vec<(f64, f64)>,
}

fn validate_mullion_profile(profile: &MullionProfile, label: &str) -> Result<(), ArchError> {
    if !profile.width_m.is_finite()
        || profile.width_m <= 0.0
        || !profile.depth_m.is_finite()
        || profile.depth_m <= 0.0
        || profile.material.trim().is_empty()
    {
        return Err(ArchError::InvalidDimensions(format!(
            "mullion profile '{label}' must have finite positive width/depth and non-empty material"
        )));
    }
    Ok(())
}

fn lookup_mullion_profile(
    spec: &CurtainWallSpec,
    axis_upper: char,
    axis_lower: char,
    idx: usize,
) -> &MullionProfile {
    let key_upper = format!("{axis_upper}{idx}");
    if let Some(p) = spec.mullion_overrides.get(&key_upper) {
        return p;
    }
    let key_lower = format!("{axis_lower}{idx}");
    spec.mullion_overrides
        .get(&key_lower)
        .unwrap_or(&spec.mullion)
}

fn covering_merge(
    merged_cells: &BTreeMap<(usize, usize), (usize, usize)>,
    col: usize,
    row: usize,
) -> Option<((usize, usize), (usize, usize))> {
    for (&(mc, mr), &(cs, rs)) in merged_cells {
        if col >= mc && col < mc + cs && row >= mr && row < mr + rs {
            return Some(((mc, mr), (cs, rs)));
        }
    }
    None
}

fn is_vertical_mullion_omitted(
    merged_cells: &BTreeMap<(usize, usize), (usize, usize)>,
    v_idx: usize,
    row: usize,
) -> bool {
    merged_cells
        .iter()
        .any(|(&(mc, mr), &(cs, rs))| v_idx > mc && v_idx < mc + cs && row >= mr && row < mr + rs)
}

fn is_horizontal_transom_omitted(
    merged_cells: &BTreeMap<(usize, usize), (usize, usize)>,
    h_idx: usize,
    col: usize,
) -> bool {
    merged_cells
        .iter()
        .any(|(&(mc, mr), &(cs, rs))| col >= mc && col < mc + cs && h_idx > mr && h_idx < mr + rs)
}

fn vertical_mullion_z_segments(
    spec: &CurtainWallSpec,
    grid: &ResolvedGrid,
    v_idx: usize,
) -> Vec<(f64, f64)> {
    let cols = grid.bay_u_ranges.len();
    let rows = grid.bay_z_ranges.len();
    let full = (spec.base_z_m, spec.base_z_m + spec.height_m);
    if v_idx == 0 || v_idx == cols || spec.merged_cells.is_empty() {
        return vec![full];
    }

    let mut segments = Vec::new();
    let mut run_start: Option<usize> = None;
    for r in 0..rows {
        let omitted = is_vertical_mullion_omitted(&spec.merged_cells, v_idx, r);
        match (omitted, run_start) {
            (false, None) => run_start = Some(r),
            (true, Some(start)) => {
                let z0 = if start == 0 {
                    spec.base_z_m
                } else {
                    grid.h_spans[start].0
                };
                let z1 = grid.h_spans[r].1;
                segments.push((z0, z1));
                run_start = None;
            }
            _ => {}
        }
    }
    if let Some(start) = run_start {
        let z0 = if start == 0 {
            spec.base_z_m
        } else {
            grid.h_spans[start].0
        };
        segments.push((z0, spec.base_z_m + spec.height_m));
    }
    segments
}

fn compute_gridlines(
    spacing: &CurtainGridSpacing,
    span_m: f64,
    axis_label: &str,
) -> Result<Vec<f64>, ArchError> {
    match spacing {
        CurtainGridSpacing::FixedDistance(step) => {
            if !step.is_finite() || *step <= 0.0 {
                return Err(ArchError::InvalidDimensions(format!(
                    "{axis_label} FixedDistance must be finite and > 0, got {step}"
                )));
            }
            let mut lines = vec![0.0];
            let mut cur = *step;
            while cur < span_m - GEOM_TOL {
                lines.push(cur);
                cur += *step;
            }
            lines.push(span_m);
            Ok(lines)
        }
        CurtainGridSpacing::FixedCount(count) => {
            if *count == 0 {
                return Err(ArchError::InvalidDimensions(format!(
                    "{axis_label} FixedCount must be >= 1"
                )));
            }
            let mut lines = Vec::with_capacity(*count + 1);
            for i in 0..*count {
                lines.push(span_m * (i as f64) / (*count as f64));
            }
            lines.push(span_m);
            Ok(lines)
        }
        CurtainGridSpacing::ExplicitOffsets(offsets) => {
            let mut lines = Vec::with_capacity(offsets.len() + 2);
            lines.push(0.0);
            for (idx, &offset) in offsets.iter().enumerate() {
                if !offset.is_finite() || offset < -GEOM_TOL || offset > span_m + GEOM_TOL {
                    return Err(ArchError::InvalidDimensions(format!(
                        "{axis_label} explicit offset[{idx}] ({offset}) is outside [0, {span_m}]"
                    )));
                }
                let clamped = offset.clamp(0.0, span_m);
                let prev = *lines.last().ok_or_else(|| {
                    ArchError::InvalidDimensions("missing initial gridline".to_owned())
                })?;
                if (clamped - prev).abs() <= GEOM_TOL {
                    if clamped <= GEOM_TOL || (span_m - clamped).abs() <= GEOM_TOL {
                        continue;
                    }
                    return Err(ArchError::InvalidDimensions(format!(
                        "{axis_label} explicit offset[{idx}] ({offset}) duplicates previous gridline"
                    )));
                }
                if clamped < prev {
                    return Err(ArchError::InvalidDimensions(format!(
                        "{axis_label} explicit offsets must be strictly ascending"
                    )));
                }
                lines.push(clamped);
            }
            let last = *lines
                .last()
                .ok_or_else(|| ArchError::InvalidDimensions("missing final gridline".to_owned()))?;
            if (span_m - last).abs() > GEOM_TOL {
                lines.push(span_m);
            }
            if lines.len() < 2 {
                return Err(ArchError::InvalidDimensions(format!(
                    "{axis_label} grid requires at least 2 gridlines"
                )));
            }
            Ok(lines)
        }
    }
}

fn validate_panel_kind(
    panel: &CurtainPanelKind,
    label: impl std::fmt::Display,
) -> Result<(), ArchError> {
    match panel {
        CurtainPanelKind::Glazed {
            thickness_m,
            u_value_w_m2k,
        } => {
            if !thickness_m.is_finite()
                || *thickness_m <= 0.0
                || !u_value_w_m2k.is_finite()
                || *u_value_w_m2k <= 0.0
            {
                return Err(ArchError::InvalidDimensions(format!(
                    "{label} Glazed panel requires finite positive thickness and U-value"
                )));
            }
        }
        CurtainPanelKind::Spandrel {
            thickness_m,
            material,
        } => {
            if !thickness_m.is_finite() || *thickness_m <= 0.0 || material.trim().is_empty() {
                return Err(ArchError::InvalidDimensions(format!(
                    "{label} Spandrel panel requires finite positive thickness and non-empty material"
                )));
            }
        }
        CurtainPanelKind::Louver {
            thickness_m,
            free_area_ratio,
        } => {
            if !thickness_m.is_finite()
                || *thickness_m <= 0.0
                || !free_area_ratio.is_finite()
                || *free_area_ratio <= 0.0
                || *free_area_ratio > 1.0
            {
                return Err(ArchError::InvalidDimensions(format!(
                    "{label} Louver panel requires finite positive thickness and free_area_ratio in (0, 1]"
                )));
            }
        }
        CurtainPanelKind::DoorPanel { width_m, height_m } => {
            if !width_m.is_finite() || *width_m <= 0.0 || !height_m.is_finite() || *height_m <= 0.0
            {
                return Err(ArchError::InvalidDimensions(format!(
                    "{label} DoorPanel requires finite positive width and height"
                )));
            }
        }
    }
    Ok(())
}

fn resolve_grid(spec: &CurtainWallSpec) -> Result<ResolvedGrid, ArchError> {
    if spec.name.trim().is_empty() {
        return Err(ArchError::InvalidDimensions(
            "curtain wall name must not be empty".to_owned(),
        ));
    }
    if !spec.start_xy[0].is_finite()
        || !spec.start_xy[1].is_finite()
        || !spec.end_xy[0].is_finite()
        || !spec.end_xy[1].is_finite()
        || !spec.base_z_m.is_finite()
        || !spec.height_m.is_finite()
        || spec.height_m <= 0.0
    {
        return Err(ArchError::InvalidDimensions(format!(
            "curtain wall '{}' has non-finite or non-positive geometry",
            spec.name
        )));
    }
    validate_mullion_profile(&spec.mullion, &spec.name)?;
    for (key, profile) in &spec.mullion_overrides {
        if key.trim().is_empty() {
            return Err(ArchError::InvalidDimensions(
                "mullion_overrides key must not be empty".to_owned(),
            ));
        }
        validate_mullion_profile(profile, key)?;
    }

    let dx = spec.end_xy[0] - spec.start_xy[0];
    let dy = spec.end_xy[1] - spec.start_xy[1];
    let length_m = dx.hypot(dy);
    if !length_m.is_finite() || length_m <= MIN_SPAN_M {
        return Err(ArchError::InvalidDimensions(format!(
            "curtain wall '{}' span length must exceed {MIN_SPAN_M} m",
            spec.name
        )));
    }
    let tangent = [dx / length_m, dy / length_m];
    let normal = [-tangent[1], tangent[0]];

    let u_lines = compute_gridlines(&spec.vertical_grid, length_m, "vertical_grid")?;
    let z_lines = compute_gridlines(&spec.horizontal_grid, spec.height_m, "horizontal_grid")?;

    let mut v_profiles = Vec::with_capacity(u_lines.len());
    let mut v_spans = Vec::with_capacity(u_lines.len());
    for (idx, &u) in u_lines.iter().enumerate() {
        let profile = lookup_mullion_profile(spec, 'V', 'v', idx).clone();
        let w = profile.width_m;
        let half_w = 0.5 * w;
        let (u0, u1) = if idx == 0 {
            (0.0, w)
        } else if idx + 1 == u_lines.len() {
            (length_m - w, length_m)
        } else {
            (u - half_w, u + half_w)
        };
        v_profiles.push(profile);
        v_spans.push((u0, u1));
    }

    let mut h_profiles = Vec::with_capacity(z_lines.len());
    let mut h_spans = Vec::with_capacity(z_lines.len());
    for (idx, &z) in z_lines.iter().enumerate() {
        let profile = lookup_mullion_profile(spec, 'H', 'h', idx).clone();
        let w = profile.width_m;
        let half_w = 0.5 * w;
        let (z0, z1) = if idx == 0 {
            (spec.base_z_m, spec.base_z_m + w)
        } else if idx + 1 == z_lines.len() {
            (
                spec.base_z_m + spec.height_m - w,
                spec.base_z_m + spec.height_m,
            )
        } else {
            (spec.base_z_m + z - half_w, spec.base_z_m + z + half_w)
        };
        h_profiles.push(profile);
        h_spans.push((z0, z1));
    }

    let cols = v_spans.len().saturating_sub(1);
    let rows = h_spans.len().saturating_sub(1);

    let mut bay_u_ranges = Vec::with_capacity(cols);
    for (c, (left, right)) in v_spans.iter().zip(v_spans.iter().skip(1)).enumerate() {
        let u0 = left.1;
        let u1 = right.0;
        if u1 - u0 <= MIN_SPAN_M {
            return Err(ArchError::InvalidDimensions(format!(
                "curtain wall '{}' column {c} clear width ({:.4} m) is non-positive after mullion widths",
                spec.name,
                u1 - u0
            )));
        }
        bay_u_ranges.push((u0, u1));
    }

    let mut bay_z_ranges = Vec::with_capacity(rows);
    for (r, (bottom, top)) in h_spans.iter().zip(h_spans.iter().skip(1)).enumerate() {
        let z0 = bottom.1;
        let z1 = top.0;
        if z1 - z0 <= MIN_SPAN_M {
            return Err(ArchError::InvalidDimensions(format!(
                "curtain wall '{}' row {r} clear height ({:.4} m) is non-positive after transom widths",
                spec.name,
                z1 - z0
            )));
        }
        bay_z_ranges.push((z0, z1));
    }

    let merged_list: Vec<((usize, usize), (usize, usize))> = spec
        .merged_cells
        .iter()
        .map(|(&origin, &span)| (origin, span))
        .collect();
    for (i, &((c0, r0), (cs0, rs0))) in merged_list.iter().enumerate() {
        if cs0 == 0 || rs0 == 0 || (cs0 == 1 && rs0 == 1) {
            return Err(ArchError::InvalidDimensions(format!(
                "merged cell ({c0}, {r0}) span ({cs0}, {rs0}) must cover at least 2 bays"
            )));
        }
        let c0_end = c0.checked_add(cs0).ok_or_else(|| {
            ArchError::InvalidDimensions("merged cell column span overflows usize".to_owned())
        })?;
        let r0_end = r0.checked_add(rs0).ok_or_else(|| {
            ArchError::InvalidDimensions("merged cell row span overflows usize".to_owned())
        })?;
        if c0_end > cols || r0_end > rows {
            return Err(ArchError::InvalidDimensions(format!(
                "merged cell ({c0}, {r0})+{cs0}x{rs0} exceeds {cols}x{rows} grid"
            )));
        }
        for &((c1, r1), (cs1, rs1)) in merged_list.iter().skip(i + 1) {
            if c0 < c1 + cs1 && c1 < c0_end && r0 < r1 + rs1 && r1 < r0_end {
                return Err(ArchError::InvalidDimensions(format!(
                    "merged cells ({c0}, {r0})+{cs0}x{rs0} and ({c1}, {r1})+{cs1}x{rs1} overlap"
                )));
            }
        }
    }

    validate_panel_kind(&spec.default_panel, "default_panel")?;
    for (&(col, row), panel) in &spec.panel_overrides {
        if col >= cols || row >= rows {
            return Err(ArchError::InvalidDimensions(format!(
                "panel override ({col}, {row}) is out of bounds for {cols}x{rows} curtain wall grid"
            )));
        }
        validate_panel_kind(panel, format_args!("panel_overrides[({col}, {row})]"))?;
    }

    for col in 0..cols {
        for row in 0..rows {
            if let Some((origin, _)) = covering_merge(&spec.merged_cells, col, row)
                && origin != (col, row)
            {
                continue;
            }
            let (cs, rs) = spec
                .merged_cells
                .get(&(col, row))
                .copied()
                .unwrap_or((1, 1));
            let u0 = bay_u_ranges[col].0;
            let u1 = bay_u_ranges[col + cs - 1].1;
            let z0 = bay_z_ranges[row].0;
            let z1 = bay_z_ranges[row + rs - 1].1;
            let panel = spec
                .panel_overrides
                .get(&(col, row))
                .unwrap_or(&spec.default_panel);
            if let CurtainPanelKind::DoorPanel { width_m, height_m } = panel {
                let bay_w = u1 - u0;
                let bay_h = z1 - z0;
                if *width_m > bay_w + GEOM_TOL || *height_m > bay_h + GEOM_TOL {
                    return Err(ArchError::InvalidDimensions(format!(
                        "DoorPanel at ({col}, {row}) ({width_m}x{height_m} m) exceeds clear bay ({bay_w:.4}x{bay_h:.4} m)"
                    )));
                }
            }
        }
    }

    Ok(ResolvedGrid {
        tangent,
        normal,
        v_spans,
        h_spans,
        v_profiles,
        h_profiles,
        bay_u_ranges,
        bay_z_ranges,
    })
}

fn oriented_rect_2d(
    origin: [f64; 2],
    tangent: [f64; 2],
    normal: [f64; 2],
    u0: f64,
    u1: f64,
    half_depth: f64,
) -> [[f64; 2]; 4] {
    let pt = |u: f64, v: f64| -> [f64; 2] {
        [
            origin[0] + u * tangent[0] + v * normal[0],
            origin[1] + u * tangent[1] + v * normal[1],
        ]
    };
    [
        pt(u0, -half_depth),
        pt(u1, -half_depth),
        pt(u1, half_depth),
        pt(u0, half_depth),
    ]
}

fn build_box_model(
    origin: [f64; 2],
    grid: &ResolvedGrid,
    u_range: (f64, f64),
    depth_m: f64,
    z_range: (f64, f64),
) -> Result<BrepModel, ArchError> {
    let footprint = oriented_rect_2d(
        origin,
        grid.tangent,
        grid.normal,
        u_range.0,
        u_range.1,
        0.5 * depth_m,
    );
    let mut model = BrepModel::new();
    let _ = make_prism_at(&mut model, &footprint, z_range.0, z_range.1 - z_range.0)?;
    Ok(model)
}

/// Builds closed, Euler-valid B-Rep solids for every vertical mullion, horizontal transom,
/// and infill panel in `spec`, respecting `merged_cells` and `mullion_overrides`.
pub fn build_curtain_wall_breps(spec: &CurtainWallSpec) -> Result<Vec<BrepModel>, ArchError> {
    let grid = resolve_grid(spec)?;
    let cols = grid.bay_u_ranges.len();
    let rows = grid.bay_z_ranges.len();
    let total_solids = grid.v_spans.len() + grid.h_spans.len() * cols + cols * rows;
    let mut models = Vec::with_capacity(total_solids);

    for (v_idx, &u_range) in grid.v_spans.iter().enumerate() {
        let depth_m = grid.v_profiles[v_idx].depth_m;
        for z_range in vertical_mullion_z_segments(spec, &grid, v_idx) {
            models.push(build_box_model(
                spec.start_xy,
                &grid,
                u_range,
                depth_m,
                z_range,
            )?);
        }
    }

    for (h_idx, &z_range) in grid.h_spans.iter().enumerate() {
        let depth_m = grid.h_profiles[h_idx].depth_m;
        for (col, &u_range) in grid.bay_u_ranges.iter().enumerate() {
            if h_idx > 0
                && h_idx < rows
                && is_horizontal_transom_omitted(&spec.merged_cells, h_idx, col)
            {
                continue;
            }
            models.push(build_box_model(
                spec.start_xy,
                &grid,
                u_range,
                depth_m,
                z_range,
            )?);
        }
    }

    for col in 0..cols {
        for row in 0..rows {
            if let Some((origin, _)) = covering_merge(&spec.merged_cells, col, row)
                && origin != (col, row)
            {
                continue;
            }
            let (cs, rs) = spec
                .merged_cells
                .get(&(col, row))
                .copied()
                .unwrap_or((1, 1));
            let u0 = grid.bay_u_ranges[col].0;
            let u1 = grid.bay_u_ranges[col + cs - 1].1;
            let z0 = grid.bay_z_ranges[row].0;
            let z1 = grid.bay_z_ranges[row + rs - 1].1;

            let panel = spec
                .panel_overrides
                .get(&(col, row))
                .unwrap_or(&spec.default_panel);
            let (u_range, z_range, thickness) = match panel {
                CurtainPanelKind::Glazed { thickness_m, .. }
                | CurtainPanelKind::Spandrel { thickness_m, .. }
                | CurtainPanelKind::Louver { thickness_m, .. } => {
                    ((u0, u1), (z0, z1), *thickness_m)
                }
                CurtainPanelKind::DoorPanel { width_m, height_m } => {
                    let mid_u = 0.5 * (u0 + u1);
                    let half_w = 0.5 * width_m;
                    let leaf_t = DEFAULT_DOOR_THICKNESS_M.min(spec.mullion.depth_m);
                    (
                        (mid_u - half_w, mid_u + half_w),
                        (z0, z0 + height_m),
                        leaf_t,
                    )
                }
            };
            models.push(build_box_model(
                spec.start_xy,
                &grid,
                u_range,
                thickness,
                z_range,
            )?);
        }
    }

    Ok(models)
}

/// Computes panel areas, mullion linear length, and mullion material volume for `spec`,
/// respecting `merged_cells` and `mullion_overrides`.
pub fn curtain_wall_takeoff(spec: &CurtainWallSpec) -> Result<CurtainWallTakeoff, ArchError> {
    let grid = resolve_grid(spec)?;
    let cols = grid.bay_u_ranges.len();
    let rows = grid.bay_z_ranges.len();

    let mut panel_count = 0_usize;
    let mut glazed_area_m2 = 0.0_f64;
    let mut spandrel_area_m2 = 0.0_f64;
    let mut louver_area_m2 = 0.0_f64;

    for col in 0..cols {
        for row in 0..rows {
            if let Some((origin, _)) = covering_merge(&spec.merged_cells, col, row)
                && origin != (col, row)
            {
                continue;
            }
            let (cs, rs) = spec
                .merged_cells
                .get(&(col, row))
                .copied()
                .unwrap_or((1, 1));
            let bay_w = grid.bay_u_ranges[col + cs - 1].1 - grid.bay_u_ranges[col].0;
            let bay_h = grid.bay_z_ranges[row + rs - 1].1 - grid.bay_z_ranges[row].0;
            let area = bay_w * bay_h;
            panel_count += 1;

            let panel = spec
                .panel_overrides
                .get(&(col, row))
                .unwrap_or(&spec.default_panel);
            match panel {
                CurtainPanelKind::Glazed { .. } => glazed_area_m2 += area,
                CurtainPanelKind::Spandrel { .. } => spandrel_area_m2 += area,
                CurtainPanelKind::Louver { .. } => louver_area_m2 += area,
                CurtainPanelKind::DoorPanel { .. } => {}
            }
        }
    }

    let mut total_mullion_length_m = 0.0_f64;
    let mut mullion_volume_m3 = 0.0_f64;

    for v_idx in 0..grid.v_spans.len() {
        let profile = &grid.v_profiles[v_idx];
        let cross_area = profile.width_m * profile.depth_m;
        for (z0, z1) in vertical_mullion_z_segments(spec, &grid, v_idx) {
            let len = z1 - z0;
            total_mullion_length_m += len;
            mullion_volume_m3 += len * cross_area;
        }
    }

    for h_idx in 0..grid.h_spans.len() {
        let profile = &grid.h_profiles[h_idx];
        let cross_area = profile.width_m * profile.depth_m;
        for (col, &(u0, u1)) in grid.bay_u_ranges.iter().enumerate() {
            if h_idx > 0
                && h_idx < rows
                && is_horizontal_transom_omitted(&spec.merged_cells, h_idx, col)
            {
                continue;
            }
            let len = u1 - u0;
            total_mullion_length_m += len;
            mullion_volume_m3 += len * cross_area;
        }
    }

    Ok(CurtainWallTakeoff {
        panel_count,
        glazed_area_m2,
        spandrel_area_m2,
        louver_area_m2,
        total_mullion_length_m,
        mullion_volume_m3,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use crate::error::ArchError;

    use super::{
        CurtainGridSpacing, CurtainPanelKind, CurtainWallSpec, MullionProfile,
        build_curtain_wall_breps, curtain_wall_takeoff,
    };

    fn sample_spec() -> CurtainWallSpec {
        let mut overrides = BTreeMap::new();
        overrides.insert(
            (0, 0),
            CurtainPanelKind::DoorPanel {
                width_m: 1.0,
                height_m: 1.8,
            },
        );
        overrides.insert(
            (1, 1),
            CurtainPanelKind::Spandrel {
                thickness_m: 0.08,
                material: "Insulated Aluminium".to_owned(),
            },
        );
        overrides.insert(
            (2, 1),
            CurtainPanelKind::Louver {
                thickness_m: 0.10,
                free_area_ratio: 0.55,
            },
        );

        CurtainWallSpec {
            name: "CW-SOUTH-01".to_owned(),
            start_xy: [0.0, 0.0],
            end_xy: [6.0, 0.0],
            base_z_m: 0.0,
            height_m: 4.0,
            vertical_grid: CurtainGridSpacing::FixedCount(3),
            horizontal_grid: CurtainGridSpacing::FixedDistance(2.0),
            mullion: MullionProfile {
                width_m: 0.06,
                depth_m: 0.15,
                material: "Anodized Aluminium".to_owned(),
            },
            default_panel: CurtainPanelKind::Glazed {
                thickness_m: 0.028,
                u_value_w_m2k: 1.4,
            },
            panel_overrides: overrides,
            merged_cells: BTreeMap::new(),
            mullion_overrides: BTreeMap::new(),
        }
    }

    #[test]
    fn builds_euler_valid_mullions_and_panels() -> Result<(), ArchError> {
        let spec = sample_spec();
        let models = build_curtain_wall_breps(&spec)?;
        // 4 vertical mullions + 3*3 horizontal transoms + 3*2 panels = 19 solids
        assert_eq!(models.len(), 19);

        for model in &models {
            assert_eq!(model.solids.len(), 1);
            let Some((solid_id, _)) = model.solids.iter().next() else {
                return Err(ArchError::InvalidDimensions("missing solid".to_owned()));
            };
            let report = model.check_manifold_and_euler(solid_id)?;
            assert_eq!(report.euler_characteristic, 2);
            assert!(report.volume > 0.0);
        }
        Ok(())
    }

    #[test]
    fn takeoff_matches_panel_areas_and_mullion_volume() -> Result<(), ArchError> {
        let spec = sample_spec();
        let takeoff = curtain_wall_takeoff(&spec)?;
        assert_eq!(takeoff.panel_count, 6);
        assert!(takeoff.glazed_area_m2 > 0.0);
        assert!(takeoff.spandrel_area_m2 > 0.0);
        assert!(takeoff.louver_area_m2 > 0.0);

        let models = build_curtain_wall_breps(&spec)?;
        let mut brep_mullion_vol = 0.0_f64;
        for model in models.iter().take(13) {
            let Some((solid_id, _)) = model.solids.iter().next() else {
                return Err(ArchError::InvalidDimensions("missing solid".to_owned()));
            };
            brep_mullion_vol += model.check_manifold_and_euler(solid_id)?.volume;
        }
        assert!((brep_mullion_vol - takeoff.mullion_volume_m3).abs() < 1e-6);
        Ok(())
    }

    #[test]
    fn explicit_offsets_and_rotated_wall_build() -> Result<(), ArchError> {
        let mut spec = sample_spec();
        spec.end_xy = [3.0, 4.0]; // length = 5.0 m
        spec.vertical_grid = CurtainGridSpacing::ExplicitOffsets(vec![1.5, 3.5]);
        spec.horizontal_grid = CurtainGridSpacing::ExplicitOffsets(vec![2.2]);
        spec.panel_overrides.clear();

        let models = build_curtain_wall_breps(&spec)?;
        // 4 verticals + 3*3 transoms + 3*2 panels = 19 solids
        assert_eq!(models.len(), 19);
        Ok(())
    }

    #[test]
    fn rejects_invalid_door_and_out_of_bounds_override() {
        let mut spec = sample_spec();
        spec.panel_overrides.insert(
            (5, 0),
            CurtainPanelKind::Glazed {
                thickness_m: 0.02,
                u_value_w_m2k: 1.2,
            },
        );
        assert!(build_curtain_wall_breps(&spec).is_err());

        let mut oversized_door = sample_spec();
        oversized_door.panel_overrides.insert(
            (0, 0),
            CurtainPanelKind::DoorPanel {
                width_m: 3.0,
                height_m: 1.5,
            },
        );
        assert!(build_curtain_wall_breps(&oversized_door).is_err());
    }

    #[test]
    fn interactive_split_merge_mullion_swap_and_door_replacement() -> Result<(), ArchError> {
        let mut spec = CurtainWallSpec {
            name: "CW-INTERACTIVE-01".to_owned(),
            start_xy: [0.0, 0.0],
            end_xy: [6.0, 0.0],
            base_z_m: 0.0,
            height_m: 4.0,
            vertical_grid: CurtainGridSpacing::FixedCount(3),
            horizontal_grid: CurtainGridSpacing::FixedCount(2),
            mullion: MullionProfile {
                width_m: 0.06,
                depth_m: 0.15,
                material: "Anodized Aluminium".to_owned(),
            },
            default_panel: CurtainPanelKind::Glazed {
                thickness_m: 0.028,
                u_value_w_m2k: 1.4,
            },
            panel_overrides: BTreeMap::new(),
            merged_cells: BTreeMap::new(),
            mullion_overrides: BTreeMap::new(),
        };

        // 1. Split vertical bay 1 at 0.5 -> 4 columns: [0, 2, 3, 4, 6].
        spec.split_vertical_bay(1, 0.5)?;
        assert!(matches!(
            spec.vertical_grid,
            CurtainGridSpacing::ExplicitOffsets(ref v) if v.len() == 3
        ));
        assert!(spec.split_vertical_bay(0, 0.02).is_err());

        // 2. Split horizontal bay 1 at 0.5 -> 3 rows: [0, 2, 3, 4].
        spec.split_horizontal_bay(1, 0.5)?;
        assert!(matches!(
            spec.horizontal_grid,
            CurtainGridSpacing::ExplicitOffsets(ref h) if h.len() == 2
        ));

        // 3. Merge two adjacent bays at (0, 0) spanning 2 columns x 1 row -> covers (0,0) and (1,0).
        spec.merge_adjacent_bays(0, 0, 2, 1)?;
        // Overlapping merge must be rejected.
        assert!(spec.merge_adjacent_bays(1, 0, 2, 1).is_err());

        // 4. Swap vertical mullion V2 (at u = 3.0 m) to a heavier structural mullion profile.
        spec.swap_mullion_profile(
            "V2",
            MullionProfile {
                width_m: 0.10,
                depth_m: 0.24,
                material: "Structural Steel".to_owned(),
            },
        )?;

        // 5. Replace the merged (0, 0) bay with a wide double DoorPanel (2.4 m x 1.8 m).
        spec.replace_panel_with_door(
            0,
            0,
            CurtainPanelKind::DoorPanel {
                width_m: 2.4,
                height_m: 1.8,
            },
        )?;
        // Covered sub-cell (1, 0) cannot receive a separate door.
        assert!(
            spec.replace_panel_with_door(
                1,
                0,
                CurtainPanelKind::DoorPanel {
                    width_m: 0.5,
                    height_m: 1.0,
                },
            )
            .is_err()
        );

        let models = build_curtain_wall_breps(&spec)?;
        // Verticals: V0, V1 (rows 1..=2 only), V2, V3, V4 => 5 vertical solids.
        // Horizontals: 4 rows * 4 cols = 16 horizontal transom solids (merge is 2x1, no internal transom).
        // Panels: 4*3 - 1 = 11 panels.
        // Total = 5 + 16 + 11 = 32 solids.
        assert_eq!(models.len(), 32);

        for model in &models {
            assert_eq!(model.solids.len(), 1);
            let Some((solid_id, _)) = model.solids.iter().next() else {
                return Err(ArchError::InvalidDimensions("missing solid".to_owned()));
            };
            let report = model.check_manifold_and_euler(solid_id)?;
            assert_eq!(report.euler_characteristic, 2);
            assert!(report.volume > 0.0);
        }

        let takeoff = curtain_wall_takeoff(&spec)?;
        assert_eq!(takeoff.panel_count, 11);
        assert!(takeoff.glazed_area_m2 > 0.0);
        assert!((takeoff.spandrel_area_m2).abs() < 1e-12);
        assert!((takeoff.louver_area_m2).abs() < 1e-12);

        // First 21 solids are mullions + transoms; their exact B-Rep volume must match takeoff.
        let mut brep_mullion_vol = 0.0_f64;
        for model in models.iter().take(21) {
            let Some((solid_id, _)) = model.solids.iter().next() else {
                return Err(ArchError::InvalidDimensions("missing solid".to_owned()));
            };
            brep_mullion_vol += model.check_manifold_and_euler(solid_id)?.volume;
        }
        assert!((brep_mullion_vol - takeoff.mullion_volume_m3).abs() < 1e-6);

        // Verify serde backward compatibility (default empty merged_cells / mullion_overrides).
        let json = serde_json::to_string(&spec)?;
        let decoded: CurtainWallSpec = serde_json::from_str(&json)?;
        assert_eq!(decoded, spec);
        Ok(())
    }
}
