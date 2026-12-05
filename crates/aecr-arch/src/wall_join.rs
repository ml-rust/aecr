//! Wall layer join priority resolution (`1..=5`), opening reveal wrapping, slanted walls, and
//! curved arc walls on `cadr::brep`.

use std::f64::consts::{FRAC_PI_2, PI};

use cadr::brep::BrepModel;
use serde::{Deserialize, Serialize};

use crate::error::ArchError;
use crate::geom::{make_planar_polyhedron, make_prism_at};

const ANGLE_TOL: f64 = 1e-6;
const MIN_SPAN_M: f64 = 1e-6;

/// Wall layer join priority (`1` = highest priority, `5` = lowest priority).
///
/// At wall intersections, lower numeric ranks cut through higher numeric ranks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum LayerPriority {
    /// Priority 1: primary load-bearing structural core.
    Structure = 1,
    /// Priority 2: rigid substrate or sheathing backing.
    Substrate = 2,
    /// Priority 3: thermal insulation or ventilated air cavity.
    ThermalAir = 3,
    /// Priority 4: primary exterior or interior finish layer.
    Finish1 = 4,
    /// Priority 5: secondary finish, skim coat, or membrane layer.
    Finish2 = 5,
}

impl LayerPriority {
    /// Returns the numeric priority rank in `1..=5` (`1` = highest priority).
    pub const fn rank(self) -> u8 {
        self as u8
    }

    /// Returns `true` when `self` has strictly higher join priority than `other`.
    pub const fn wins_over(self, other: Self) -> bool {
        self.rank() < other.rank()
    }
}

/// Geometric topology of a wall-to-wall intersection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WallJoinKind {
    /// L-corner join where equal-priority layers miter at half the join angle.
    LJoinMiter,
    /// L-corner join where wall A extends past equal-priority layers in wall B.
    LJoinButt,
    /// T-intersection where wall B terminates against continuous host wall A.
    TJoin,
    /// Cross intersection where wall A and wall B pass through each other.
    CrossJoin,
}

/// Specification for wrapping exterior or interior finish layers into an opening reveal.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RevealWrapSpec {
    /// Wrap exterior finish layers into the opening reveal.
    pub wrap_exterior: bool,
    /// Wrap interior finish layers into the opening reveal.
    pub wrap_interior: bool,
    /// Return depth along the opening jamb in meters (`m`, non-negative).
    pub return_depth_m: f64,
}

impl RevealWrapSpec {
    /// Checks that `return_depth_m` is finite and non-negative.
    pub fn validate(&self) -> Result<(), ArchError> {
        if !self.return_depth_m.is_finite() || self.return_depth_m < 0.0 {
            return Err(ArchError::InvalidDimensions(format!(
                "reveal return_depth_m must be finite and >= 0, got {}",
                self.return_depth_m
            )));
        }
        Ok(())
    }

    /// Returns the total wrapped reveal area (`m^2`) for an opening with perimeter
    /// `opening_perimeter_m` (`m`).
    pub fn wrapped_area_m2(&self, opening_perimeter_m: f64) -> Result<f64, ArchError> {
        self.validate()?;
        if !opening_perimeter_m.is_finite() || opening_perimeter_m < 0.0 {
            return Err(ArchError::InvalidDimensions(format!(
                "opening_perimeter_m must be finite and >= 0, got {opening_perimeter_m}"
            )));
        }
        let wrapped_sides = usize::from(self.wrap_exterior) + usize::from(self.wrap_interior);
        Ok((wrapped_sides as f64) * opening_perimeter_m * self.return_depth_m)
    }
}

/// Computed end-trim extension and miter cut angle for one wall layer at a join.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayerJoinTrim {
    /// Identifier of the wall owning this layer.
    pub wall_id: String,
    /// Layer name from the wall assembly.
    pub layer_name: String,
    /// Priority rank of the layer (`1..=5`).
    pub priority: LayerPriority,
    /// Length delta at the join (`> 0` extends, `< 0` trims back) in meters (`m`).
    pub extension_delta_m: f64,
    /// Miter cut angle in radians (`0.0` for square butt cut).
    pub miter_angle_rad: f64,
}

fn validate_layers(
    wall_id: &str,
    layers: &[(String, LayerPriority, f64)],
) -> Result<(), ArchError> {
    if wall_id.trim().is_empty() {
        return Err(ArchError::InvalidDimensions(
            "wall_id must not be empty".to_owned(),
        ));
    }
    if layers.is_empty() {
        return Err(ArchError::InvalidLayerAssembly(format!(
            "wall '{wall_id}' must contain at least one layer"
        )));
    }
    for (idx, (name, _, thickness)) in layers.iter().enumerate() {
        if !thickness.is_finite() || *thickness <= 0.0 {
            return Err(ArchError::InvalidLayerAssembly(format!(
                "wall '{wall_id}' layer {idx} ('{name}') thickness must be finite and > 0, got {thickness}"
            )));
        }
    }
    Ok(())
}

/// Resolves per-layer end extensions and miter angles for two intersecting multi-layer walls.
///
/// Higher-priority layers (lower numeric [`LayerPriority`] rank) extend through lower-priority
/// layers in the opposing wall. Equal-priority layers miter at `join_angle_rad / 2.0` under
/// [`WallJoinKind::LJoinMiter`].
pub fn resolve_wall_join(
    wall_a_id: &str,
    layers_a: &[(String, LayerPriority, f64)],
    wall_b_id: &str,
    layers_b: &[(String, LayerPriority, f64)],
    join_angle_rad: f64,
    kind: WallJoinKind,
) -> Result<Vec<LayerJoinTrim>, ArchError> {
    validate_layers(wall_a_id, layers_a)?;
    validate_layers(wall_b_id, layers_b)?;

    if !join_angle_rad.is_finite()
        || join_angle_rad <= ANGLE_TOL
        || join_angle_rad >= PI - ANGLE_TOL
    {
        return Err(ArchError::InvalidDimensions(format!(
            "join_angle_rad must be finite and strictly within (0, PI), got {join_angle_rad}"
        )));
    }

    let sin_angle = join_angle_rad.sin();
    let half_angle = 0.5 * join_angle_rad;
    let mut trims = Vec::with_capacity(layers_a.len() + layers_b.len());

    let mut push_side = |is_wall_a: bool,
                         wall_id: &str,
                         own_layers: &[(String, LayerPriority, f64)],
                         other_layers: &[(String, LayerPriority, f64)]| {
        for (name, prio, _) in own_layers {
            let mut worse_other = 0.0_f64;
            let mut better_other = 0.0_f64;
            let mut equal_other = 0.0_f64;
            let mut has_equal = false;

            for (_, other_prio, other_t) in other_layers {
                if prio.wins_over(*other_prio) {
                    worse_other += *other_t;
                } else if other_prio.wins_over(*prio) {
                    better_other += *other_t;
                } else {
                    equal_other += *other_t;
                    has_equal = true;
                }
            }

            let (extension_delta_m, miter_angle_rad) = match kind {
                WallJoinKind::LJoinMiter => {
                    let delta = (worse_other - better_other) / (2.0 * sin_angle);
                    let miter = if has_equal { half_angle } else { 0.0 };
                    (delta, miter)
                }
                WallJoinKind::LJoinButt => {
                    let delta = if is_wall_a {
                        (worse_other + equal_other - better_other) / (2.0 * sin_angle)
                    } else {
                        (worse_other - better_other - equal_other) / (2.0 * sin_angle)
                    };
                    (delta, 0.0)
                }
                WallJoinKind::TJoin => {
                    if is_wall_a {
                        (0.0, 0.0)
                    } else {
                        let delta = (worse_other - better_other) / (2.0 * sin_angle);
                        (delta, 0.0)
                    }
                }
                WallJoinKind::CrossJoin => {
                    let delta = if better_other > 0.0 {
                        -better_other / sin_angle
                    } else {
                        0.0
                    };
                    (delta, 0.0)
                }
            };

            trims.push(LayerJoinTrim {
                wall_id: wall_id.to_owned(),
                layer_name: name.clone(),
                priority: *prio,
                extension_delta_m,
                miter_angle_rad,
            });
        }
    };

    push_side(true, wall_a_id, layers_a, layers_b);
    push_side(false, wall_b_id, layers_b, layers_a);
    Ok(trims)
}

/// Parametric specification of a straight wall tilted out of vertical by `tilt_rad`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SlantedWallSpec {
    /// Base centerline start point `[x, y]` in plan meters (`m`).
    pub start_xy: [f64; 2],
    /// Base centerline end point `[x, y]` in plan meters (`m`).
    pub end_xy: [f64; 2],
    /// Base elevation in world meters (`m`).
    pub base_z_m: f64,
    /// Vertical height of the wall in meters (`m`, strictly positive).
    pub height_m: f64,
    /// Horizontal wall thickness perpendicular to the centerline in meters (`m`, strictly positive).
    pub thickness_m: f64,
    /// Tilt angle from vertical in radians (`|tilt_rad| < PI / 2`), leaning along the wall normal.
    pub tilt_rad: f64,
}

/// Builds an exact tilted hexahedral B-Rep solid (`V - E + F = 2`) for `spec`.
pub fn build_slanted_wall_brep(spec: &SlantedWallSpec) -> Result<BrepModel, ArchError> {
    if !spec.start_xy[0].is_finite()
        || !spec.start_xy[1].is_finite()
        || !spec.end_xy[0].is_finite()
        || !spec.end_xy[1].is_finite()
        || !spec.base_z_m.is_finite()
        || !spec.height_m.is_finite()
        || spec.height_m <= 0.0
        || !spec.thickness_m.is_finite()
        || spec.thickness_m <= 0.0
        || !spec.tilt_rad.is_finite()
        || spec.tilt_rad.abs() >= FRAC_PI_2 - ANGLE_TOL
    {
        return Err(ArchError::InvalidDimensions(
            "slanted wall dimensions must be finite, positive, and |tilt_rad| < PI/2".to_owned(),
        ));
    }

    let dx = spec.end_xy[0] - spec.start_xy[0];
    let dy = spec.end_xy[1] - spec.start_xy[1];
    let len = dx.hypot(dy);
    if !len.is_finite() || len <= MIN_SPAN_M {
        return Err(ArchError::InvalidDimensions(format!(
            "slanted wall span length must exceed {MIN_SPAN_M} m"
        )));
    }

    let nx = -dy / len;
    let ny = dx / len;
    let half_t = 0.5 * spec.thickness_m;
    let shift = spec.height_m * spec.tilt_rad.tan();
    let z0 = spec.base_z_m;
    let z1 = spec.base_z_m + spec.height_m;
    if !shift.is_finite() || !z1.is_finite() {
        return Err(ArchError::InvalidDimensions(
            "slanted wall top geometry overflows finite f64".to_owned(),
        ));
    }

    let sx = spec.start_xy[0];
    let sy = spec.start_xy[1];
    let ex = spec.end_xy[0];
    let ey = spec.end_xy[1];

    let vertices = [
        [sx - half_t * nx, sy - half_t * ny, z0],
        [ex - half_t * nx, ey - half_t * ny, z0],
        [ex + half_t * nx, ey + half_t * ny, z0],
        [sx + half_t * nx, sy + half_t * ny, z0],
        [sx + (shift - half_t) * nx, sy + (shift - half_t) * ny, z1],
        [ex + (shift - half_t) * nx, ey + (shift - half_t) * ny, z1],
        [ex + (shift + half_t) * nx, ey + (shift + half_t) * ny, z1],
        [sx + (shift + half_t) * nx, sy + (shift + half_t) * ny, z1],
    ];

    let face_rings = [
        vec![0, 3, 2, 1],
        vec![4, 5, 6, 7],
        vec![0, 1, 5, 4],
        vec![2, 3, 7, 6],
        vec![1, 2, 6, 5],
        vec![3, 0, 4, 7],
    ];

    let mut model = BrepModel::new();
    let _ = make_planar_polyhedron(&mut model, &vertices, &face_rings)?;
    Ok(model)
}

/// Parametric specification of a curved wall following a circular arc in plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArcWallSpec {
    /// Center of curvature `[x, y]` in plan meters (`m`).
    pub center_xy: [f64; 2],
    /// Centerline radius in meters (`m`, strictly greater than `thickness_m / 2.0`).
    pub radius_m: f64,
    /// Arc start angle in radians.
    pub start_angle_rad: f64,
    /// Arc end angle in radians (`0 < |end - start| < 2 * PI`).
    pub end_angle_rad: f64,
    /// Base elevation in world meters (`m`).
    pub base_z_m: f64,
    /// Wall height in meters (`m`, strictly positive).
    pub height_m: f64,
    /// Wall thickness in meters (`m`, strictly positive).
    pub thickness_m: f64,
    /// Number of chord segments approximating the arc (`>= 1`).
    pub segments: usize,
}

fn validate_arc_wall(spec: &ArcWallSpec) -> Result<f64, ArchError> {
    if !spec.center_xy[0].is_finite()
        || !spec.center_xy[1].is_finite()
        || !spec.radius_m.is_finite()
        || !spec.start_angle_rad.is_finite()
        || !spec.end_angle_rad.is_finite()
        || !spec.base_z_m.is_finite()
        || !spec.height_m.is_finite()
        || spec.height_m <= 0.0
        || !spec.thickness_m.is_finite()
        || spec.thickness_m <= 0.0
    {
        return Err(ArchError::InvalidDimensions(
            "arc wall dimensions must be finite and positive".to_owned(),
        ));
    }
    if spec.segments == 0 {
        return Err(ArchError::InvalidDimensions(
            "arc wall segments must be >= 1".to_owned(),
        ));
    }
    if spec.radius_m <= 0.5 * spec.thickness_m + MIN_SPAN_M {
        return Err(ArchError::InvalidDimensions(format!(
            "arc wall radius ({}) must exceed half thickness ({})",
            spec.radius_m,
            0.5 * spec.thickness_m
        )));
    }
    let sweep = (spec.end_angle_rad - spec.start_angle_rad).abs();
    if !sweep.is_finite() || sweep <= ANGLE_TOL || sweep >= 2.0 * PI - ANGLE_TOL {
        return Err(ArchError::InvalidDimensions(format!(
            "arc wall sweep angle must be strictly within (0, 2*PI), got {sweep}"
        )));
    }
    Ok(sweep)
}

/// Builds a segmented curved wall B-Rep prism (`V - E + F = 2`) with outer and inner arc faces.
pub fn build_arc_wall_brep(spec: &ArcWallSpec) -> Result<BrepModel, ArchError> {
    let _ = validate_arc_wall(spec)?;
    let r_out = spec.radius_m + 0.5 * spec.thickness_m;
    let r_in = spec.radius_m - 0.5 * spec.thickness_m;
    let delta = spec.end_angle_rad - spec.start_angle_rad;
    let seg_f = spec.segments as f64;

    let mut poly_2d = Vec::with_capacity(2 * (spec.segments + 1));
    for i in 0..=spec.segments {
        let theta = spec.start_angle_rad + delta * (i as f64) / seg_f;
        poly_2d.push([
            spec.center_xy[0] + r_out * theta.cos(),
            spec.center_xy[1] + r_out * theta.sin(),
        ]);
    }
    for i in (0..=spec.segments).rev() {
        let theta = spec.start_angle_rad + delta * (i as f64) / seg_f;
        poly_2d.push([
            spec.center_xy[0] + r_in * theta.cos(),
            spec.center_xy[1] + r_in * theta.sin(),
        ]);
    }

    let mut model = BrepModel::new();
    let _ = make_prism_at(&mut model, &poly_2d, spec.base_z_m, spec.height_m)?;
    Ok(model)
}

/// Computes the exact analytical centerline elevation area (`m^2`) and solid volume (`m^3`) of an
/// [`ArcWallSpec`].
pub fn arc_wall_area_and_volume(spec: &ArcWallSpec) -> Result<(f64, f64), ArchError> {
    let sweep = validate_arc_wall(spec)?;
    let arc_length_m = spec.radius_m * sweep;
    let area_m2 = arc_length_m * spec.height_m;
    let volume_m3 = area_m2 * spec.thickness_m;
    Ok((area_m2, volume_m3))
}

#[cfg(test)]
mod tests {
    use std::f64::consts::{FRAC_PI_2, FRAC_PI_4};

    use crate::error::ArchError;

    use super::{
        ArcWallSpec, LayerPriority, RevealWrapSpec, SlantedWallSpec, WallJoinKind,
        arc_wall_area_and_volume, build_arc_wall_brep, build_slanted_wall_brep, resolve_wall_join,
    };

    #[test]
    fn layer_priority_ordering_and_miter_resolution() -> Result<(), ArchError> {
        assert!(LayerPriority::Structure.wins_over(LayerPriority::Substrate));
        assert!(LayerPriority::Substrate.wins_over(LayerPriority::ThermalAir));
        assert!(LayerPriority::ThermalAir.wins_over(LayerPriority::Finish1));
        assert!(LayerPriority::Finish1.wins_over(LayerPriority::Finish2));

        let wall_a = vec![
            ("Core".to_owned(), LayerPriority::Structure, 0.20),
            ("Plaster".to_owned(), LayerPriority::Finish1, 0.02),
        ];
        let wall_b = vec![
            ("Core".to_owned(), LayerPriority::Structure, 0.20),
            ("Plaster".to_owned(), LayerPriority::Finish1, 0.02),
        ];

        let trims = resolve_wall_join(
            "W-A",
            &wall_a,
            "W-B",
            &wall_b,
            FRAC_PI_2,
            WallJoinKind::LJoinMiter,
        )?;
        assert_eq!(trims.len(), 4);
        for trim in &trims {
            assert!((trim.miter_angle_rad - FRAC_PI_4).abs() < 1e-12);
        }
        // Structure beats Finish1 in the other wall -> positive extension delta
        assert!(trims[0].extension_delta_m > 0.0);
        // Finish1 loses to Structure in the other wall -> negative extension delta
        assert!(trims[1].extension_delta_m < 0.0);
        Ok(())
    }

    #[test]
    fn higher_priority_extends_through_lower_priority() -> Result<(), ArchError> {
        let structural_wall = vec![("RC Core".to_owned(), LayerPriority::Structure, 0.25)];
        let partition_wall = vec![("Gypsum".to_owned(), LayerPriority::Finish1, 0.10)];

        let trims = resolve_wall_join(
            "W-STR",
            &structural_wall,
            "W-FIN",
            &partition_wall,
            FRAC_PI_2,
            WallJoinKind::LJoinMiter,
        )?;
        assert_eq!(trims.len(), 2);
        assert!((trims[0].extension_delta_m - 0.05).abs() < 1e-12);
        assert_eq!(trims[0].miter_angle_rad, 0.0);
        assert!((trims[1].extension_delta_m + 0.125).abs() < 1e-12);
        assert_eq!(trims[1].miter_angle_rad, 0.0);
        Ok(())
    }

    #[test]
    fn t_join_and_cross_join_behave_consistently() -> Result<(), ArchError> {
        let host = vec![("Core".to_owned(), LayerPriority::Structure, 0.20)];
        let stem = vec![("Finish".to_owned(), LayerPriority::Finish2, 0.10)];

        let t_trims =
            resolve_wall_join("HOST", &host, "STEM", &stem, FRAC_PI_2, WallJoinKind::TJoin)?;
        assert_eq!(t_trims[0].extension_delta_m, 0.0);
        assert!((t_trims[1].extension_delta_m + 0.10).abs() < 1e-12);

        let x_trims = resolve_wall_join(
            "HOST",
            &host,
            "STEM",
            &stem,
            FRAC_PI_2,
            WallJoinKind::CrossJoin,
        )?;
        assert_eq!(x_trims[0].extension_delta_m, 0.0);
        assert!((x_trims[1].extension_delta_m + 0.20).abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn reveal_wrap_computes_wrapped_area() -> Result<(), ArchError> {
        let wrap = RevealWrapSpec {
            wrap_exterior: true,
            wrap_interior: true,
            return_depth_m: 0.15,
        };
        let area = wrap.wrapped_area_m2(6.0)?;
        assert!((area - 1.8).abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn slanted_wall_brep_is_euler_valid_with_exact_volume() -> Result<(), ArchError> {
        let spec = SlantedWallSpec {
            start_xy: [0.0, 0.0],
            end_xy: [5.0, 0.0],
            base_z_m: 0.0,
            height_m: 3.0,
            thickness_m: 0.25,
            tilt_rad: 0.2,
        };
        let model = build_slanted_wall_brep(&spec)?;
        let Some((solid_id, _)) = model.solids.iter().next() else {
            return Err(ArchError::InvalidDimensions("missing solid".to_owned()));
        };
        let report = model.check_manifold_and_euler(solid_id)?;
        assert_eq!(report.euler_characteristic, 2);
        assert_eq!(report.vertices, 8);
        assert_eq!(report.edges, 12);
        assert_eq!(report.faces, 6);
        // Cavalieri's principle: shearing horizontally preserves exact volume (5 * 3 * 0.25 = 3.75)
        assert!((report.volume - 3.75).abs() < 1e-6);
        Ok(())
    }

    #[test]
    fn arc_wall_brep_is_euler_valid_and_matches_analytical_volume() -> Result<(), ArchError> {
        let spec = ArcWallSpec {
            center_xy: [0.0, 0.0],
            radius_m: 4.0,
            start_angle_rad: 0.0,
            end_angle_rad: FRAC_PI_2,
            base_z_m: 0.0,
            height_m: 3.0,
            thickness_m: 0.30,
            segments: 24,
        };
        let model = build_arc_wall_brep(&spec)?;
        let Some((solid_id, _)) = model.solids.iter().next() else {
            return Err(ArchError::InvalidDimensions("missing solid".to_owned()));
        };
        let report = model.check_manifold_and_euler(solid_id)?;
        assert_eq!(report.euler_characteristic, 2);
        assert_eq!(
            report.vertices as isize - report.edges as isize + report.faces as isize,
            2
        );

        let (area_m2, volume_m3) = arc_wall_area_and_volume(&spec)?;
        let expected_area = 4.0 * FRAC_PI_2 * 3.0;
        assert!((area_m2 - expected_area).abs() < 1e-9);
        assert!((volume_m3 - expected_area * 0.30).abs() < 1e-9);
        // Segmented prism volume converges closely to exact annular-sector volume
        assert!((report.volume - volume_m3).abs() / volume_m3 < 1e-3);
        Ok(())
    }
}
