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
    pub panel_overrides: BTreeMap<(usize, usize), CurtainPanelKind>,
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
    bay_u_ranges: Vec<(f64, f64)>,
    bay_z_ranges: Vec<(f64, f64)>,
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
    if !spec.mullion.width_m.is_finite()
        || spec.mullion.width_m <= 0.0
        || !spec.mullion.depth_m.is_finite()
        || spec.mullion.depth_m <= 0.0
        || spec.mullion.material.trim().is_empty()
    {
        return Err(ArchError::InvalidDimensions(format!(
            "curtain wall '{}' mullion profile must have finite positive width/depth and non-empty material",
            spec.name
        )));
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

    let w = spec.mullion.width_m;
    let half_w = 0.5 * w;

    let mut v_spans = Vec::with_capacity(u_lines.len());
    for (idx, &u) in u_lines.iter().enumerate() {
        let (u0, u1) = if idx == 0 {
            (0.0, w)
        } else if idx + 1 == u_lines.len() {
            (length_m - w, length_m)
        } else {
            (u - half_w, u + half_w)
        };
        v_spans.push((u0, u1));
    }

    let mut h_spans = Vec::with_capacity(z_lines.len());
    for (idx, &z) in z_lines.iter().enumerate() {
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
                "curtain wall '{}' column {c} clear width ({:.4} m) is non-positive after mullion width {w} m",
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
                "curtain wall '{}' row {r} clear height ({:.4} m) is non-positive after transom width {w} m",
                spec.name,
                z1 - z0
            )));
        }
        bay_z_ranges.push((z0, z1));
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

    for (col, &(u0, u1)) in bay_u_ranges.iter().enumerate() {
        for (row, &(z0, z1)) in bay_z_ranges.iter().enumerate() {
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
/// and infill panel in `spec`.
pub fn build_curtain_wall_breps(spec: &CurtainWallSpec) -> Result<Vec<BrepModel>, ArchError> {
    let grid = resolve_grid(spec)?;
    let cols = grid.bay_u_ranges.len();
    let rows = grid.bay_z_ranges.len();
    let total_solids = grid.v_spans.len() + grid.h_spans.len() * cols + cols * rows;
    let mut models = Vec::with_capacity(total_solids);

    for &u_range in &grid.v_spans {
        models.push(build_box_model(
            spec.start_xy,
            &grid,
            u_range,
            spec.mullion.depth_m,
            (spec.base_z_m, spec.base_z_m + spec.height_m),
        )?);
    }

    for &z_range in &grid.h_spans {
        for &u_range in &grid.bay_u_ranges {
            models.push(build_box_model(
                spec.start_xy,
                &grid,
                u_range,
                spec.mullion.depth_m,
                z_range,
            )?);
        }
    }

    for (col, &(u0, u1)) in grid.bay_u_ranges.iter().enumerate() {
        for (row, &(z0, z1)) in grid.bay_z_ranges.iter().enumerate() {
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

/// Computes panel areas, mullion linear length, and mullion material volume for `spec`.
pub fn curtain_wall_takeoff(spec: &CurtainWallSpec) -> Result<CurtainWallTakeoff, ArchError> {
    let grid = resolve_grid(spec)?;
    let cols = grid.bay_u_ranges.len();
    let rows = grid.bay_z_ranges.len();

    let mut glazed_area_m2 = 0.0_f64;
    let mut spandrel_area_m2 = 0.0_f64;
    let mut louver_area_m2 = 0.0_f64;

    for (col, &(u0, u1)) in grid.bay_u_ranges.iter().enumerate() {
        let bay_w = u1 - u0;
        for (row, &(z0, z1)) in grid.bay_z_ranges.iter().enumerate() {
            let bay_h = z1 - z0;
            let area = bay_w * bay_h;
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

    let vertical_length = (grid.v_spans.len() as f64) * spec.height_m;
    let clear_u_sum: f64 = grid.bay_u_ranges.iter().map(|&(u0, u1)| u1 - u0).sum();
    let horizontal_length = (grid.h_spans.len() as f64) * clear_u_sum;
    let total_mullion_length_m = vertical_length + horizontal_length;
    let mullion_volume_m3 = total_mullion_length_m * spec.mullion.width_m * spec.mullion.depth_m;

    Ok(CurtainWallTakeoff {
        panel_count: cols * rows,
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
}
