//! 2D parametric constraint-sketch family modeler backed by `cadr::constraints`.

use std::collections::BTreeMap;

use cadr::constraints::{
    Constraint, ConstraintStatus, ConstraintSystem, EntityId, Line2, Line2Id, Point2, Point2Id,
    PointRef2, SolveOptions,
};
use numr::dtype::DType;
use numr::runtime::cpu::{CpuClient, CpuDevice, CpuRuntime};
use serde::{Deserialize, Serialize};

use crate::error::PigError;
use crate::family::{
    FamilyCategory, FamilyDefinition, FamilyParamKind, FamilyParamSpec, FamilyParamValue,
    FamilyType,
};

const MIN_PROFILE_AREA_M2: f64 = 1e-12;

/// 2D sketch vertex with initial coordinates (in meters) and optional fixed-anchor flag.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SketchPoint2D {
    /// Initial X coordinate in meters.
    pub x: f64,
    /// Initial Y coordinate in meters.
    pub y: f64,
    /// When `true`, this point remains pinned at `(x, y)` during solving.
    pub fixed: bool,
}

impl SketchPoint2D {
    /// Creates a free 2D sketch vertex at `(x, y)` meters.
    #[inline]
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y, fixed: false }
    }

    /// Creates a fixed 2D sketch vertex pinned at `(x, y)` meters.
    #[inline]
    pub const fn fixed(x: f64, y: f64) -> Self {
        Self { x, y, fixed: true }
    }
}

/// Parametric 2D geometric constraint applied to point indices of a [`ConstraintSketch2D`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum SketchConstraint {
    /// Pins point `point` at its initial `(x, y)` coordinate.
    Fixed {
        /// Zero-based vertex index into [`ConstraintSketch2D::points`].
        point: usize,
    },
    /// Constrains segment `(p0, p1)` to be horizontal (`y1 == y0`).
    Horizontal {
        /// Start vertex index.
        p0: usize,
        /// End vertex index.
        p1: usize,
    },
    /// Constrains segment `(p0, p1)` to be vertical (`x1 == x0`).
    Vertical {
        /// Start vertex index.
        p0: usize,
        /// End vertex index.
        p1: usize,
    },
    /// Constrains Euclidean distance between `p0` and `p1` to `distance_m` meters.
    Distance {
        /// Start vertex index.
        p0: usize,
        /// End vertex index.
        p1: usize,
        /// Target Euclidean length in meters (`> 0`).
        distance_m: f64,
    },
    /// Constrains segments `(a0, a1)` and `(b0, b1)` to have equal Euclidean length.
    EqualLength {
        /// First segment start index.
        a0: usize,
        /// First segment end index.
        a1: usize,
        /// Second segment start index.
        b0: usize,
        /// Second segment end index.
        b1: usize,
    },
    /// Constrains segments `(a0, a1)` and `(b0, b1)` to be perpendicular (`dot == 0`).
    Perpendicular {
        /// First segment start index.
        a0: usize,
        /// First segment end index.
        a1: usize,
        /// Second segment start index.
        b0: usize,
        /// Second segment end index.
        b1: usize,
    },
}

/// Parametric 2D closed-profile constraint sketch extruded into a 3D BIM family profile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConstraintSketch2D {
    /// Human-readable sketch / profile name.
    pub name: String,
    /// Ordered closed-loop polygon vertices in meters.
    pub points: Vec<SketchPoint2D>,
    /// Geometric constraints enforced via `cadr::constraints::ConstraintSystem`.
    pub constraints: Vec<SketchConstraint>,
    /// Extrusion height along `+Z` in meters.
    pub extrusion_height_m: f64,
}

impl ConstraintSketch2D {
    /// Creates an empty parametric 2D sketch with target extrusion height `extrusion_height_m`.
    pub fn new(name: impl Into<String>, extrusion_height_m: f64) -> Self {
        Self {
            name: name.into(),
            points: Vec::new(),
            constraints: Vec::new(),
            extrusion_height_m,
        }
    }

    /// Appends a free 2D point `(x, y)` and returns its zero-based index.
    pub fn add_point(&mut self, x: f64, y: f64) -> usize {
        let idx = self.points.len();
        self.points.push(SketchPoint2D::new(x, y));
        idx
    }

    /// Appends a fixed 2D point `(x, y)` and returns its zero-based index.
    pub fn add_fixed_point(&mut self, x: f64, y: f64) -> usize {
        let idx = self.points.len();
        self.points.push(SketchPoint2D::fixed(x, y));
        idx
    }

    /// Appends a geometric [`SketchConstraint`] to this sketch.
    pub fn add_constraint(&mut self, constraint: SketchConstraint) -> &mut Self {
        self.constraints.push(constraint);
        self
    }

    /// Solves the 2D constraint system using default `cadr::constraints::SolveOptions`
    /// and computes the extruded [`SolvedFamilyProfile`].
    pub fn solve(&self) -> Result<SolvedFamilyProfile, PigError> {
        self.solve_with_options(&SolveOptions::default())
    }

    /// Solves the 2D constraint system with explicit `options` and computes the extruded
    /// [`SolvedFamilyProfile`].
    pub fn solve_with_options(
        &self,
        options: &SolveOptions,
    ) -> Result<SolvedFamilyProfile, PigError> {
        if self.name.trim().is_empty() {
            return Err(PigError::InvalidParameter(
                "ConstraintSketch2D.name must not be empty".to_owned(),
            ));
        }
        if self.points.len() < 3 {
            return Err(PigError::InvalidParameter(format!(
                "ConstraintSketch2D '{}' requires at least 3 profile points, got {}",
                self.name,
                self.points.len()
            )));
        }
        if !self.extrusion_height_m.is_finite() || self.extrusion_height_m <= 0.0 {
            return Err(PigError::InvalidParameter(format!(
                "extrusion_height_m must be finite and > 0, got {}",
                self.extrusion_height_m
            )));
        }
        for (idx, pt) in self.points.iter().enumerate() {
            if !pt.x.is_finite() || !pt.y.is_finite() {
                return Err(PigError::InvalidParameter(format!(
                    "sketch point {idx} has non-finite coordinates ({}, {})",
                    pt.x, pt.y
                )));
            }
        }

        let mut sys = ConstraintSystem::new();
        let mut pt_ids: Vec<Point2Id> = Vec::with_capacity(self.points.len());
        for pt in &self.points {
            let id = sys.add_point2(Point2 {
                x: pt.x,
                y: pt.y,
                fixed: pt.fixed,
            })?;
            pt_ids.push(id);
        }

        let mut segment_lines: BTreeMap<(usize, usize), Line2Id> = BTreeMap::new();
        let mut get_or_create_line =
            |sys: &mut ConstraintSystem, p0: usize, p1: usize| -> Result<Line2Id, PigError> {
                validate_point_idx(p0, self.points.len())?;
                validate_point_idx(p1, self.points.len())?;
                if p0 == p1 {
                    return Err(PigError::InvalidParameter(format!(
                        "segment constraint endpoints must be distinct (got {p0})"
                    )));
                }
                if let Some(&line_id) = segment_lines.get(&(p0, p1)) {
                    return Ok(line_id);
                }
                let a = self.points[p0];
                let b = self.points[p1];
                let line_id = sys.add_line2(Line2 {
                    p1: [a.x, a.y],
                    p2: [b.x, b.y],
                    fixed: false,
                })?;
                sys.add_constraint(Constraint::Coincident(
                    PointRef2::LineStart(line_id),
                    PointRef2::Point(pt_ids[p0]),
                ))?;
                sys.add_constraint(Constraint::Coincident(
                    PointRef2::LineEnd(line_id),
                    PointRef2::Point(pt_ids[p1]),
                ))?;
                segment_lines.insert((p0, p1), line_id);
                Ok(line_id)
            };

        for &constraint in &self.constraints {
            match constraint {
                SketchConstraint::Fixed { point } => {
                    validate_point_idx(point, self.points.len())?;
                    sys.add_constraint(Constraint::Fixed(EntityId::Point2(pt_ids[point])))?;
                }
                SketchConstraint::Horizontal { p0, p1 } => {
                    let l = get_or_create_line(&mut sys, p0, p1)?;
                    sys.add_constraint(Constraint::Horizontal(l))?;
                }
                SketchConstraint::Vertical { p0, p1 } => {
                    let l = get_or_create_line(&mut sys, p0, p1)?;
                    sys.add_constraint(Constraint::Vertical(l))?;
                }
                SketchConstraint::Distance { p0, p1, distance_m } => {
                    validate_point_idx(p0, self.points.len())?;
                    validate_point_idx(p1, self.points.len())?;
                    if !distance_m.is_finite() || distance_m <= 0.0 {
                        return Err(PigError::InvalidParameter(format!(
                            "Distance constraint must be finite and > 0, got {distance_m}"
                        )));
                    }
                    sys.add_constraint(Constraint::Distance(
                        PointRef2::Point(pt_ids[p0]),
                        PointRef2::Point(pt_ids[p1]),
                        distance_m,
                    ))?;
                }
                SketchConstraint::EqualLength { a0, a1, b0, b1 } => {
                    let la = get_or_create_line(&mut sys, a0, a1)?;
                    let lb = get_or_create_line(&mut sys, b0, b1)?;
                    sys.add_constraint(Constraint::EqualLength(la, lb))?;
                }
                SketchConstraint::Perpendicular { a0, a1, b0, b1 } => {
                    let la = get_or_create_line(&mut sys, a0, a1)?;
                    let lb = get_or_create_line(&mut sys, b0, b1)?;
                    sys.add_constraint(Constraint::Perpendicular(la, lb))?;
                }
            }
        }

        let client = CpuClient::new(CpuDevice::new());
        let solved = sys.solve::<CpuRuntime>(&client, DType::F64, options)?;
        if solved.status == ConstraintStatus::Inconsistent {
            return Err(PigError::InvalidParameter(format!(
                "ConstraintSketch2D '{}' is geometrically inconsistent (residual {:.3e})",
                self.name, solved.residual_norm
            )));
        }

        let mut vertices = Vec::with_capacity(pt_ids.len());
        for &id in &pt_ids {
            let p = sys.point2(id)?;
            vertices.push([p.x, p.y]);
        }

        let area_m2 = shoelace_area_m2(&vertices);
        if !area_m2.is_finite() || area_m2 <= MIN_PROFILE_AREA_M2 {
            return Err(PigError::InvalidParameter(format!(
                "ConstraintSketch2D '{}' solved to a degenerate zero-area profile",
                self.name
            )));
        }
        let perimeter_m = closed_perimeter_m(&vertices);
        let (min_xy, max_xy) = bounding_box_2d(&vertices);
        let volume_m3 = area_m2 * self.extrusion_height_m;

        Ok(SolvedFamilyProfile {
            name: self.name.clone(),
            vertices,
            extrusion_height_m: self.extrusion_height_m,
            area_m2,
            perimeter_m,
            volume_m3,
            min_xy,
            max_xy,
            residual_norm: solved.residual_norm,
            iterations: solved.iterations,
            dof: solved.dof,
        })
    }
}

/// Validated solved 2D profile and vertical extrusion metrics ready to build a [`FamilyDefinition`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SolvedFamilyProfile {
    /// Profile / family display name.
    pub name: String,
    /// Solved closed-loop 2D vertices `[x, y]` in meters.
    pub vertices: Vec<[f64; 2]>,
    /// Extrusion height along `+Z` in meters.
    pub extrusion_height_m: f64,
    /// Exact planar cross-section area in square meters (Shoelace formula).
    pub area_m2: f64,
    /// Exact closed cross-section perimeter in meters.
    pub perimeter_m: f64,
    /// Extruded solid volume in cubic meters (`area_m2 * extrusion_height_m`).
    pub volume_m3: f64,
    /// Minimum 2D profile corner `[min_x, min_y]` in meters.
    pub min_xy: [f64; 2],
    /// Maximum 2D profile corner `[max_x, max_y]` in meters.
    pub max_xy: [f64; 2],
    /// Final solver residual Euclidean norm from `cadr::constraints`.
    pub residual_norm: f64,
    /// Total Levenberg-Marquardt solver iterations executed.
    pub iterations: usize,
    /// Remaining degrees of freedom reported by SVD rank analysis.
    pub dof: usize,
}

impl SolvedFamilyProfile {
    /// Returns the 3D axis-aligned bounding box minimum `[min_x, min_y, 0.0]` in meters.
    #[inline]
    pub const fn bbox_min_m(&self) -> [f64; 3] {
        [self.min_xy[0], self.min_xy[1], 0.0]
    }

    /// Returns the 3D axis-aligned bounding box maximum `[max_x, max_y, extrusion_height_m]` in meters.
    #[inline]
    pub const fn bbox_max_m(&self) -> [f64; 3] {
        [self.max_xy[0], self.max_xy[1], self.extrusion_height_m]
    }

    /// Returns the profile bounding width (`max_x - min_x`) in meters.
    #[inline]
    pub fn width_m(&self) -> f64 {
        self.max_xy[0] - self.min_xy[0]
    }

    /// Returns the profile bounding depth (`max_y - min_y`) in meters.
    #[inline]
    pub fn depth_m(&self) -> f64 {
        self.max_xy[1] - self.min_xy[1]
    }

    /// Builds a validated [`FamilyDefinition`] with typed dimensional parameters and a default type
    /// populated from this solved parametric sketch profile.
    pub fn to_family_definition(
        &self,
        family_id: impl Into<String>,
        category: FamilyCategory,
    ) -> Result<FamilyDefinition, PigError> {
        let family_id = family_id.into();
        let vertices_json = serde_json::to_string(&self.vertices)?;
        let width_m = self.width_m();
        let depth_m = self.depth_m();

        let parameter_specs = vec![
            FamilyParamSpec {
                name: "width_m".to_owned(),
                kind: FamilyParamKind::LengthM,
                is_type_parameter: true,
                default_value: FamilyParamValue::LengthM(width_m),
                formula: None,
            },
            FamilyParamSpec {
                name: "depth_m".to_owned(),
                kind: FamilyParamKind::LengthM,
                is_type_parameter: true,
                default_value: FamilyParamValue::LengthM(depth_m),
                formula: None,
            },
            FamilyParamSpec {
                name: "height_m".to_owned(),
                kind: FamilyParamKind::LengthM,
                is_type_parameter: false,
                default_value: FamilyParamValue::LengthM(self.extrusion_height_m),
                formula: None,
            },
            FamilyParamSpec {
                name: "profile_area_m2".to_owned(),
                kind: FamilyParamKind::AreaM2,
                is_type_parameter: true,
                default_value: FamilyParamValue::AreaM2(self.area_m2),
                formula: None,
            },
            FamilyParamSpec {
                name: "perimeter_m".to_owned(),
                kind: FamilyParamKind::LengthM,
                is_type_parameter: true,
                default_value: FamilyParamValue::LengthM(self.perimeter_m),
                formula: None,
            },
            FamilyParamSpec {
                name: "profile_vertices_json".to_owned(),
                kind: FamilyParamKind::Text,
                is_type_parameter: true,
                default_value: FamilyParamValue::Text(vertices_json.clone()),
                formula: None,
            },
        ];

        let mut type_params = BTreeMap::new();
        type_params.insert("width_m".to_owned(), FamilyParamValue::LengthM(width_m));
        type_params.insert("depth_m".to_owned(), FamilyParamValue::LengthM(depth_m));
        type_params.insert(
            "profile_area_m2".to_owned(),
            FamilyParamValue::AreaM2(self.area_m2),
        );
        type_params.insert(
            "perimeter_m".to_owned(),
            FamilyParamValue::LengthM(self.perimeter_m),
        );
        type_params.insert(
            "profile_vertices_json".to_owned(),
            FamilyParamValue::Text(vertices_json),
        );

        let mut types = BTreeMap::new();
        types.insert(
            "default".to_owned(),
            FamilyType {
                type_id: "default".to_owned(),
                name: format!("{} Default", self.name),
                parameters: type_params,
            },
        );

        let def = FamilyDefinition {
            family_id,
            name: self.name.clone(),
            category,
            hosted: matches!(category, FamilyCategory::Door | FamilyCategory::Window),
            parameter_specs,
            types,
        };
        def.validate()?;
        Ok(def)
    }
}

fn validate_point_idx(idx: usize, count: usize) -> Result<(), PigError> {
    if idx >= count {
        return Err(PigError::InvalidParameter(format!(
            "sketch point index {idx} out of bounds for {count} points"
        )));
    }
    Ok(())
}

fn shoelace_area_m2(vertices: &[[f64; 2]]) -> f64 {
    let n = vertices.len();
    if n < 3 {
        return 0.0;
    }
    let mut sum = 0.0_f64;
    for i in 0..n {
        let a = vertices[i];
        let b = vertices[(i + 1) % n];
        sum += a[0] * b[1] - b[0] * a[1];
    }
    0.5 * sum.abs()
}

fn closed_perimeter_m(vertices: &[[f64; 2]]) -> f64 {
    let n = vertices.len();
    if n < 2 {
        return 0.0;
    }
    let mut total = 0.0_f64;
    for i in 0..n {
        let a = vertices[i];
        let b = vertices[(i + 1) % n];
        total += (b[0] - a[0]).hypot(b[1] - a[1]);
    }
    total
}

fn bounding_box_2d(vertices: &[[f64; 2]]) -> ([f64; 2], [f64; 2]) {
    let mut min_xy = [f64::INFINITY, f64::INFINITY];
    let mut max_xy = [f64::NEG_INFINITY, f64::NEG_INFINITY];
    for &[x, y] in vertices {
        min_xy[0] = min_xy[0].min(x);
        min_xy[1] = min_xy[1].min(y);
        max_xy[0] = max_xy[0].max(x);
        max_xy[1] = max_xy[1].max(y);
    }
    (min_xy, max_xy)
}

#[cfg(test)]
mod tests {
    use super::{ConstraintSketch2D, SketchConstraint};
    use crate::error::PigError;
    use crate::family::FamilyCategory;

    #[test]
    fn solves_parametric_rectangle_column_and_builds_family_definition() -> Result<(), PigError> {
        // Perturbed initial guess for a 0.60 m x 0.40 m rectangular RC column, 3.60 m tall.
        let mut sketch = ConstraintSketch2D::new("RC Column 600x400", 3.6);
        let p0 = sketch.add_fixed_point(0.0, 0.0);
        let p1 = sketch.add_point(0.52, 0.06);
        let p2 = sketch.add_point(0.55, 0.48);
        let p3 = sketch.add_point(-0.04, 0.35);

        sketch
            .add_constraint(SketchConstraint::Horizontal { p0, p1 })
            .add_constraint(SketchConstraint::Vertical { p0: p1, p1: p2 })
            .add_constraint(SketchConstraint::Horizontal { p0: p2, p1: p3 })
            .add_constraint(SketchConstraint::Vertical { p0: p3, p1: p0 })
            .add_constraint(SketchConstraint::Distance {
                p0,
                p1,
                distance_m: 0.60,
            })
            .add_constraint(SketchConstraint::Distance {
                p0: p1,
                p1: p2,
                distance_m: 0.40,
            });

        let solved = sketch.solve()?;
        assert!(solved.residual_norm < 1e-8);
        assert!((solved.area_m2 - 0.24).abs() < 1e-7);
        assert!((solved.perimeter_m - 2.0).abs() < 1e-7);
        assert!((solved.volume_m3 - 0.24 * 3.6).abs() < 1e-7);
        assert!((solved.width_m() - 0.60).abs() < 1e-7);
        assert!((solved.depth_m() - 0.40).abs() < 1e-7);
        assert_eq!(solved.bbox_max_m()[2], 3.6);

        let family = solved.to_family_definition("col-rc-600x400", FamilyCategory::Column)?;
        assert_eq!(family.category, FamilyCategory::Column);
        assert!(!family.hosted);
        assert!(family.types.contains_key("default"));
        assert!(family.param_spec("profile_area_m2").is_some());
        Ok(())
    }

    #[test]
    fn solves_equal_length_and_perpendicular_square_pier() -> Result<(), PigError> {
        let mut sketch = ConstraintSketch2D::new("Square Pier 500", 4.0);
        let p0 = sketch.add_point(0.0, 0.0);
        let p1 = sketch.add_point(0.45, 0.03);
        let p2 = sketch.add_point(0.48, 0.55);
        let p3 = sketch.add_point(0.02, 0.52);

        sketch
            .add_constraint(SketchConstraint::Fixed { point: p0 })
            .add_constraint(SketchConstraint::Horizontal { p0, p1 })
            .add_constraint(SketchConstraint::Distance {
                p0,
                p1,
                distance_m: 0.50,
            })
            .add_constraint(SketchConstraint::Perpendicular {
                a0: p0,
                a1: p1,
                b0: p1,
                b1: p2,
            })
            .add_constraint(SketchConstraint::EqualLength {
                a0: p0,
                a1: p1,
                b0: p1,
                b1: p2,
            })
            .add_constraint(SketchConstraint::Horizontal { p0: p2, p1: p3 })
            .add_constraint(SketchConstraint::Vertical { p0: p3, p1: p0 });

        let solved = sketch.solve()?;
        assert!(solved.residual_norm < 1e-8);
        assert!((solved.area_m2 - 0.25).abs() < 1e-6);
        assert!((solved.perimeter_m - 2.0).abs() < 1e-6);
        assert!((solved.volume_m3 - 1.0).abs() < 1e-6);
        Ok(())
    }

    #[test]
    fn rejects_inconsistent_overconstrained_sketch() {
        let mut sketch = ConstraintSketch2D::new("Conflicting Profile", 3.0);
        let p0 = sketch.add_fixed_point(0.0, 0.0);
        let p1 = sketch.add_point(1.0, 0.0);
        let p2 = sketch.add_point(1.0, 1.0);
        sketch
            .add_constraint(SketchConstraint::Distance {
                p0,
                p1,
                distance_m: 1.0,
            })
            .add_constraint(SketchConstraint::Distance {
                p0,
                p1,
                distance_m: 2.5,
            })
            .add_constraint(SketchConstraint::Distance {
                p0: p1,
                p1: p2,
                distance_m: 1.0,
            });

        assert!(sketch.solve().is_err());
    }
}
