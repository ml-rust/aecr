//! 2D parametric constraint-sketch family modeler backed by `cadr::constraints`.

use std::collections::BTreeMap;
use std::f64::consts::TAU;

use cadr::brep::{
    BooleanOp, BrepModel, ExtrudeConfig, LoftSpec, OriginFeature, Profile2d, ProfileLoop2d,
    RevolveConfig, SolidId, SweepSpec, boolean_solids, extrude_profile, loft_solid,
    revolve_profile, sweep_solid,
};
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
    /// Constrains points `p1` and `p2` to coincide (`p1 == p2`).
    Coincident {
        /// First vertex index.
        p1: usize,
        /// Second vertex index.
        p2: usize,
    },
    /// Constrains segments `line1` and `line2` to be parallel (`cross == 0`).
    Parallel {
        /// First segment endpoint indices `(start, end)`.
        line1: (usize, usize),
        /// Second segment endpoint indices `(start, end)`.
        line2: (usize, usize),
    },
    /// Constrains the signed angle from `line1` to `line2` to `angle_rad` radians.
    Angle {
        /// First segment endpoint indices `(start, end)`.
        line1: (usize, usize),
        /// Second segment endpoint indices `(start, end)`.
        line2: (usize, usize),
        /// Target signed angle in radians.
        angle_rad: f64,
    },
}

/// Degrees-of-freedom and convergence diagnostic report for a solved [`ConstraintSketch2D`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SketchDofReport {
    /// Remaining free degrees of freedom reported by SVD Jacobian rank analysis.
    pub degrees_of_freedom: usize,
    /// `true` when the solved sketch still has unconstrained degrees of freedom.
    pub under_constrained: bool,
    /// `true` when the solved sketch contains redundant consistent constraints.
    pub over_constrained: bool,
    /// Final Euclidean residual norm (`||r||_2`) from `cadr::constraints`.
    pub residual: f64,
}

/// Parametric 3D solid generation operation applied to a [`SolvedFamilyProfile`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SketchFormOp {
    /// Linear extrusion of the 2D profile along `+Z` (or symmetrically about `z = 0`).
    Extrude {
        /// Total extrusion height in meters (`> 0`).
        height_m: f64,
        /// When `true`, extrudes symmetrically across `[-height_m / 2, +height_m / 2]`.
        symmetric: bool,
    },
    /// Solid of revolution of the 2D profile around a 3D axis.
    Revolve {
        /// Point `[x, y, z]` in meters lying on the revolution axis.
        axis_origin: [f64; 3],
        /// Non-zero revolution axis direction vector.
        axis_dir: [f64; 3],
        /// Angular sweep in radians (`0 < angle_rad <= 2*pi`).
        angle_rad: f64,
    },
    /// Rotation-minimizing sweep of the 2D profile along a 3D polyline spine.
    Sweep {
        /// Ordered 3D spine sample points `[x, y, z]` in meters.
        spine_3d: Vec<[f64; 3]>,
        /// Connects the end of the spine back to the start when `true`.
        closed_spine: bool,
    },
    /// Ruled loft/blend through ordered 3D cross-section polygons.
    Loft {
        /// Ordered 3D cross-section polygons (`>= 2` sections with matching vertex count).
        sections_3d: Vec<Vec<[f64; 3]>>,
    },
    /// Host extrusion cut by a boolean void extrusion via CSG difference.
    VoidCut {
        /// Host extrusion height along `+Z` in meters (`> 0`).
        host_height_m: f64,
        /// Closed 2D polygon vertices `[x, y]` in meters for the void cutter.
        void_profile_2d: Vec<[f64; 2]>,
        /// Lower Z bound of the void cutter in meters.
        void_z_min_m: f64,
        /// Upper Z bound of the void cutter in meters (`> void_z_min_m`).
        void_z_max_m: f64,
    },
}

/// Validated 3D B-Rep solid produced from a [`SolvedFamilyProfile`] and [`SketchFormOp`].
#[derive(Debug, Clone)]
pub struct BuiltFamilyForm {
    /// Resulting B-Rep solid model.
    pub brep: BrepModel,
    /// Solid identifier within [`Self::brep`].
    pub solid_id: SolidId,
    /// Exact enclosed solid volume in cubic meters.
    pub volume_m3: f64,
    /// `true` when `BrepModel::check_manifold_and_euler` passed.
    pub is_euler_manifold: bool,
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
        let (profile, _) = self.solve_with_options_and_dof(&SolveOptions::default())?;
        Ok(profile)
    }

    /// Solves the 2D constraint system using default `cadr::constraints::SolveOptions`
    /// and returns both the [`SolvedFamilyProfile`] and [`SketchDofReport`].
    pub fn solve_with_dof(&self) -> Result<(SolvedFamilyProfile, SketchDofReport), PigError> {
        self.solve_with_options_and_dof(&SolveOptions::default())
    }

    /// Solves the 2D constraint system with explicit `options` and computes the extruded
    /// [`SolvedFamilyProfile`].
    pub fn solve_with_options(
        &self,
        options: &SolveOptions,
    ) -> Result<SolvedFamilyProfile, PigError> {
        let (profile, _) = self.solve_with_options_and_dof(options)?;
        Ok(profile)
    }

    /// Solves the 2D constraint system with explicit `options` and returns both the
    /// [`SolvedFamilyProfile`] and [`SketchDofReport`].
    pub fn solve_with_options_and_dof(
        &self,
        options: &SolveOptions,
    ) -> Result<(SolvedFamilyProfile, SketchDofReport), PigError> {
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
                SketchConstraint::Coincident { p1, p2 } => {
                    validate_point_idx(p1, self.points.len())?;
                    validate_point_idx(p2, self.points.len())?;
                    sys.add_constraint(Constraint::Coincident(
                        PointRef2::Point(pt_ids[p1]),
                        PointRef2::Point(pt_ids[p2]),
                    ))?;
                }
                SketchConstraint::Parallel { line1, line2 } => {
                    let l1 = get_or_create_line(&mut sys, line1.0, line1.1)?;
                    let l2 = get_or_create_line(&mut sys, line2.0, line2.1)?;
                    sys.add_constraint(Constraint::Parallel(l1, l2))?;
                }
                SketchConstraint::Angle {
                    line1,
                    line2,
                    angle_rad,
                } => {
                    if !angle_rad.is_finite() {
                        return Err(PigError::InvalidParameter(format!(
                            "Angle constraint angle_rad must be finite, got {angle_rad}"
                        )));
                    }
                    let l1 = get_or_create_line(&mut sys, line1.0, line1.1)?;
                    let l2 = get_or_create_line(&mut sys, line2.0, line2.1)?;
                    sys.add_constraint(Constraint::Angle(l1, l2, angle_rad))?;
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

        let dof_report = SketchDofReport {
            degrees_of_freedom: solved.dof,
            under_constrained: matches!(solved.status, ConstraintStatus::UnderConstrained { .. })
                || solved.dof > 0,
            over_constrained: matches!(solved.status, ConstraintStatus::OverConstrained { .. })
                || solved.redundant > 0,
            residual: solved.residual_norm,
        };

        Ok((
            SolvedFamilyProfile {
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
            },
            dof_report,
        ))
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

    /// Generates a manifold, Euler-validated 3D B-Rep solid from this solved 2D profile
    /// using the requested [`SketchFormOp`] (`Extrude`, `Revolve`, `Sweep`, `Loft`, or `VoidCut`).
    pub fn build_form_brep(&self, op: &SketchFormOp) -> Result<BuiltFamilyForm, PigError> {
        match op {
            SketchFormOp::Extrude {
                height_m,
                symmetric,
            } => {
                if !height_m.is_finite() || *height_m <= 0.0 {
                    return Err(PigError::InvalidParameter(format!(
                        "SketchFormOp::Extrude height_m must be finite and > 0, got {height_m}"
                    )));
                }
                let outer = ProfileLoop2d::polygon(&self.vertices)?;
                let profile = Profile2d::xy(outer, Vec::new())?;
                let mut brep = BrepModel::new();
                let (solid_id, _) = extrude_profile(
                    &mut brep,
                    &profile,
                    ExtrudeConfig::new(*height_m, *symmetric, OriginFeature::new(1, 0)),
                )?;
                let report = brep.check_manifold_and_euler(solid_id)?;
                Ok(BuiltFamilyForm {
                    brep,
                    solid_id,
                    volume_m3: report.volume,
                    is_euler_manifold: true,
                })
            }
            SketchFormOp::Revolve {
                axis_origin,
                axis_dir,
                angle_rad,
            } => {
                validate_vec3_finite(*axis_origin, "SketchFormOp::Revolve.axis_origin")?;
                validate_vec3_finite(*axis_dir, "SketchFormOp::Revolve.axis_dir")?;
                if !angle_rad.is_finite() || *angle_rad <= 0.0 || *angle_rad > TAU + 1e-12 {
                    return Err(PigError::InvalidParameter(format!(
                        "SketchFormOp::Revolve angle_rad must be finite in (0, TAU], got {angle_rad}"
                    )));
                }
                let (plane_origin, u_axis, v_axis) =
                    revolve_profile_plane(*axis_origin, *axis_dir)?;
                let outer = ProfileLoop2d::polygon(&self.vertices)?;
                let profile = Profile2d::new(plane_origin, u_axis, v_axis, outer, Vec::new())?;
                let mut brep = BrepModel::new();
                let (solid_id, _) = revolve_profile(
                    &mut brep,
                    &profile,
                    RevolveConfig::new(
                        *axis_origin,
                        *axis_dir,
                        *angle_rad,
                        OriginFeature::new(1, 0),
                    ),
                )?;
                let report = brep.check_manifold_and_euler(solid_id)?;
                Ok(BuiltFamilyForm {
                    brep,
                    solid_id,
                    volume_m3: report.volume,
                    is_euler_manifold: true,
                })
            }
            SketchFormOp::Sweep {
                spine_3d,
                closed_spine,
            } => {
                let profile_2d = ensure_ccw_2d(&self.vertices);
                let spec = SweepSpec {
                    profile_2d,
                    spine_3d: spine_3d.clone(),
                    closed_spine: *closed_spine,
                };
                let (brep, solid_id) = sweep_solid(&spec)?;
                let report = brep.check_manifold_and_euler(solid_id)?;
                Ok(BuiltFamilyForm {
                    brep,
                    solid_id,
                    volume_m3: report.volume,
                    is_euler_manifold: true,
                })
            }
            SketchFormOp::Loft { sections_3d } => {
                let spec = LoftSpec {
                    sections: sections_3d.clone(),
                };
                let (brep, solid_id) = loft_solid(&spec)?;
                let report = brep.check_manifold_and_euler(solid_id)?;
                Ok(BuiltFamilyForm {
                    brep,
                    solid_id,
                    volume_m3: report.volume,
                    is_euler_manifold: true,
                })
            }
            SketchFormOp::VoidCut {
                host_height_m,
                void_profile_2d,
                void_z_min_m,
                void_z_max_m,
            } => {
                if !host_height_m.is_finite() || *host_height_m <= 0.0 {
                    return Err(PigError::InvalidParameter(format!(
                        "SketchFormOp::VoidCut host_height_m must be finite and > 0, got {host_height_m}"
                    )));
                }
                if !void_z_min_m.is_finite()
                    || !void_z_max_m.is_finite()
                    || *void_z_max_m <= *void_z_min_m
                {
                    return Err(PigError::InvalidParameter(format!(
                        "SketchFormOp::VoidCut requires finite void_z_max_m > void_z_min_m, got [{void_z_min_m}, {void_z_max_m}]"
                    )));
                }
                if void_profile_2d.len() < 3 {
                    return Err(PigError::InvalidParameter(format!(
                        "SketchFormOp::VoidCut void_profile_2d requires at least 3 vertices, got {}",
                        void_profile_2d.len()
                    )));
                }

                let host_outer = ProfileLoop2d::polygon(&self.vertices)?;
                let host_profile = Profile2d::xy(host_outer, Vec::new())?;
                let mut host_model = BrepModel::new();
                let (host_solid, _) = extrude_profile(
                    &mut host_model,
                    &host_profile,
                    ExtrudeConfig::new(*host_height_m, false, OriginFeature::new(1, 0)),
                )?;

                let void_outer = ProfileLoop2d::polygon(void_profile_2d)?;
                let void_profile = Profile2d::new(
                    [0.0, 0.0, *void_z_min_m],
                    [1.0, 0.0, 0.0],
                    [0.0, 1.0, 0.0],
                    void_outer,
                    Vec::new(),
                )?;
                let mut void_model = BrepModel::new();
                let (void_solid, _) = extrude_profile(
                    &mut void_model,
                    &void_profile,
                    ExtrudeConfig::new(
                        *void_z_max_m - *void_z_min_m,
                        false,
                        OriginFeature::new(2, 0),
                    ),
                )?;

                let (brep, _) = boolean_solids(
                    &host_model,
                    host_solid,
                    &void_model,
                    void_solid,
                    BooleanOp::Difference,
                )?;
                let Some((solid_id, _)) = brep.solids.iter().next() else {
                    return Err(PigError::InvalidParameter(
                        "SketchFormOp::VoidCut boolean difference produced an empty solid"
                            .to_owned(),
                    ));
                };
                let report = brep.check_manifold_and_euler(solid_id)?;
                Ok(BuiltFamilyForm {
                    brep,
                    solid_id,
                    volume_m3: report.volume,
                    is_euler_manifold: true,
                })
            }
        }
    }
}

fn validate_vec3_finite(v: [f64; 3], label: &str) -> Result<(), PigError> {
    if !v[0].is_finite() || !v[1].is_finite() || !v[2].is_finite() {
        return Err(PigError::InvalidParameter(format!(
            "{label} must have finite components, got {v:?}"
        )));
    }
    Ok(())
}

fn ensure_ccw_2d(vertices: &[[f64; 2]]) -> Vec<[f64; 2]> {
    let n = vertices.len();
    let mut signed_twice = 0.0_f64;
    for i in 0..n {
        let a = vertices[i];
        let b = vertices[(i + 1) % n];
        signed_twice += a[0] * b[1] - b[0] * a[1];
    }
    let mut out = vertices.to_vec();
    if signed_twice < 0.0 {
        out.reverse();
    }
    out
}

type PlaneFrame3 = ([f64; 3], [f64; 3], [f64; 3]);

fn revolve_profile_plane(
    axis_origin: [f64; 3],
    axis_dir: [f64; 3],
) -> Result<PlaneFrame3, PigError> {
    let len =
        (axis_dir[0] * axis_dir[0] + axis_dir[1] * axis_dir[1] + axis_dir[2] * axis_dir[2]).sqrt();
    if !len.is_finite() || len <= 1e-12 {
        return Err(PigError::InvalidParameter(
            "SketchFormOp::Revolve axis_dir must be non-zero".to_owned(),
        ));
    }
    let v_axis = [axis_dir[0] / len, axis_dir[1] / len, axis_dir[2] / len];
    if v_axis[2].abs() <= 1e-9 {
        return Ok(([0.0, 0.0, axis_origin[2]], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]));
    }
    let ref_v = if v_axis[0].abs() < 0.9 {
        [1.0, 0.0, 0.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    let dot_rv = ref_v[0] * v_axis[0] + ref_v[1] * v_axis[1] + ref_v[2] * v_axis[2];
    let raw_u = [
        ref_v[0] - dot_rv * v_axis[0],
        ref_v[1] - dot_rv * v_axis[1],
        ref_v[2] - dot_rv * v_axis[2],
    ];
    let u_len = (raw_u[0] * raw_u[0] + raw_u[1] * raw_u[1] + raw_u[2] * raw_u[2]).sqrt();
    if !u_len.is_finite() || u_len <= 1e-12 {
        return Err(PigError::InvalidParameter(
            "failed to construct orthonormal profile plane for revolve axis".to_owned(),
        ));
    }
    let u_axis = [raw_u[0] / u_len, raw_u[1] / u_len, raw_u[2] / u_len];
    let w_axis = [
        u_axis[1] * v_axis[2] - u_axis[2] * v_axis[1],
        u_axis[2] * v_axis[0] - u_axis[0] * v_axis[2],
        u_axis[0] * v_axis[1] - u_axis[1] * v_axis[0],
    ];
    let w_offset =
        axis_origin[0] * w_axis[0] + axis_origin[1] * w_axis[1] + axis_origin[2] * w_axis[2];
    let plane_origin = [
        w_axis[0] * w_offset,
        w_axis[1] * w_offset,
        w_axis[2] * w_offset,
    ];
    Ok((plane_origin, u_axis, v_axis))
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
    use std::f64::consts::{FRAC_PI_3, PI, TAU};

    use super::{ConstraintSketch2D, SketchConstraint, SketchFormOp};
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

    #[test]
    fn solves_coincident_parallel_angle_and_reports_dof() -> Result<(), PigError> {
        // Parallelogram with base 1.0 m, side 0.8 m, 60 deg angle, plus a coincident closing point.
        let mut sketch = ConstraintSketch2D::new("Skewed Pier", 2.0);
        let p0 = sketch.add_fixed_point(0.0, 0.0);
        let p1 = sketch.add_point(0.95, 0.04);
        let p2 = sketch.add_point(1.42, 0.66);
        let p3 = sketch.add_point(0.38, 0.72);
        let p4 = sketch.add_point(0.05, -0.05);

        sketch
            .add_constraint(SketchConstraint::Horizontal { p0, p1 })
            .add_constraint(SketchConstraint::Distance {
                p0,
                p1,
                distance_m: 1.0,
            })
            .add_constraint(SketchConstraint::Distance {
                p0,
                p1: p3,
                distance_m: 0.8,
            })
            .add_constraint(SketchConstraint::Angle {
                line1: (p0, p1),
                line2: (p0, p3),
                angle_rad: FRAC_PI_3,
            })
            .add_constraint(SketchConstraint::Parallel {
                line1: (p0, p1),
                line2: (p3, p2),
            })
            .add_constraint(SketchConstraint::Parallel {
                line1: (p0, p3),
                line2: (p1, p2),
            })
            .add_constraint(SketchConstraint::Coincident { p1: p0, p2: p4 });

        let (solved, dof) = sketch.solve_with_dof()?;
        assert!(dof.residual < 1e-8);
        assert_eq!(dof.degrees_of_freedom, 0);
        assert!(!dof.under_constrained);
        assert!((solved.vertices[p4][0] - solved.vertices[p0][0]).abs() < 1e-8);
        assert!((solved.vertices[p4][1] - solved.vertices[p0][1]).abs() < 1e-8);
        let expected_area = 1.0 * 0.8 * FRAC_PI_3.sin();
        assert!((solved.area_m2 - expected_area).abs() < 1e-6);

        // Under-constrained triangle reports positive DOF.
        let mut under = ConstraintSketch2D::new("Underconstrained Triangle", 1.0);
        let u0 = under.add_fixed_point(0.0, 0.0);
        let u1 = under.add_point(1.0, 0.0);
        let _u2 = under.add_point(0.5, 1.0);
        under.add_constraint(SketchConstraint::Horizontal { p0: u0, p1: u1 });
        let (_, under_dof) = under.solve_with_dof()?;
        assert!(under_dof.under_constrained);
        assert!(under_dof.degrees_of_freedom > 0);
        Ok(())
    }

    #[test]
    fn builds_all_five_euler_manifold_family_forms_with_volume_parity() -> Result<(), PigError> {
        // 1. Extrude: 0.60 m x 0.40 m x 3.60 m => 0.864 m^3.
        let mut rect = ConstraintSketch2D::new("Rect Column", 3.6);
        let r0 = rect.add_fixed_point(0.0, 0.0);
        let r1 = rect.add_point(0.60, 0.0);
        let r2 = rect.add_point(0.60, 0.40);
        let r3 = rect.add_point(0.0, 0.40);
        rect.add_constraint(SketchConstraint::Horizontal { p0: r0, p1: r1 })
            .add_constraint(SketchConstraint::Vertical { p0: r1, p1: r2 })
            .add_constraint(SketchConstraint::Horizontal { p0: r2, p1: r3 })
            .add_constraint(SketchConstraint::Vertical { p0: r3, p1: r0 })
            .add_constraint(SketchConstraint::Distance {
                p0: r0,
                p1: r1,
                distance_m: 0.60,
            })
            .add_constraint(SketchConstraint::Distance {
                p0: r1,
                p1: r2,
                distance_m: 0.40,
            });
        let solved_rect = rect.solve()?;
        let extrude = solved_rect.build_form_brep(&SketchFormOp::Extrude {
            height_m: 3.6,
            symmetric: true,
        })?;
        assert!(extrude.is_euler_manifold);
        assert!((extrude.volume_m3 - 0.864).abs() < 1e-6);

        // 2. Revolve: [0.5, 1.0] x [0.0, 2.0] revolved 2*pi around +Z => pi * (1.0^2 - 0.5^2) * 2.0 = 1.5 * pi.
        let mut rev_sketch = ConstraintSketch2D::new("Annular Drum", 1.0);
        let a0 = rev_sketch.add_fixed_point(0.5, 0.0);
        let a1 = rev_sketch.add_fixed_point(1.0, 0.0);
        let a2 = rev_sketch.add_fixed_point(1.0, 2.0);
        let a3 = rev_sketch.add_fixed_point(0.5, 2.0);
        rev_sketch.add_constraint(SketchConstraint::Distance {
            p0: a0,
            p1: a1,
            distance_m: 0.5,
        });
        let _ = (a2, a3);
        let solved_rev = rev_sketch.solve()?;
        let revolve = solved_rev.build_form_brep(&SketchFormOp::Revolve {
            axis_origin: [0.0, 0.0, 0.0],
            axis_dir: [0.0, 0.0, 1.0],
            angle_rad: TAU,
        })?;
        assert!(revolve.is_euler_manifold);
        let expected_revolve_vol = 1.5 * PI;
        assert!((revolve.volume_m3 - expected_revolve_vol).abs() < 1e-4);

        // 3. Sweep: 0.20 m x 0.20 m square swept 5.0 m along +Z => 0.20 m^3.
        let mut sw_sketch = ConstraintSketch2D::new("Swept Rail", 1.0);
        let s0 = sw_sketch.add_fixed_point(-0.10, -0.10);
        let s1 = sw_sketch.add_fixed_point(0.10, -0.10);
        let _s2 = sw_sketch.add_fixed_point(0.10, 0.10);
        let _s3 = sw_sketch.add_fixed_point(-0.10, 0.10);
        sw_sketch.add_constraint(SketchConstraint::Distance {
            p0: s0,
            p1: s1,
            distance_m: 0.20,
        });
        let solved_sw = sw_sketch.solve()?;
        let sweep = solved_sw.build_form_brep(&SketchFormOp::Sweep {
            spine_3d: vec![[0.0, 0.0, 0.0], [0.0, 0.0, 2.5], [0.0, 0.0, 5.0]],
            closed_spine: false,
        })?;
        assert!(sweep.is_euler_manifold);
        assert!((sweep.volume_m3 - 0.20).abs() < 1e-6);

        // 4. Loft: square frustum from 1.0x1.0 (z=0) to 0.5x0.5 (z=3) => (3/3)*(1 + 0.25 + 0.5) = 1.75 m^3.
        let loft = solved_sw.build_form_brep(&SketchFormOp::Loft {
            sections_3d: vec![
                vec![
                    [-0.5, -0.5, 0.0],
                    [0.5, -0.5, 0.0],
                    [0.5, 0.5, 0.0],
                    [-0.5, 0.5, 0.0],
                ],
                vec![
                    [-0.25, -0.25, 3.0],
                    [0.25, -0.25, 3.0],
                    [0.25, 0.25, 3.0],
                    [-0.25, 0.25, 3.0],
                ],
            ],
        })?;
        assert!(loft.is_euler_manifold);
        assert!((loft.volume_m3 - 1.75).abs() < 1e-6);

        // 5. VoidCut: 1.0x1.0x2.0 host (2.0 m^3) minus 0.4x0.4 through-void (0.32 m^3) => 1.68 m^3.
        let mut host_sketch = ConstraintSketch2D::new("Perforated Block", 2.0);
        let h0 = host_sketch.add_fixed_point(0.0, 0.0);
        let h1 = host_sketch.add_fixed_point(1.0, 0.0);
        let _h2 = host_sketch.add_fixed_point(1.0, 1.0);
        let _h3 = host_sketch.add_fixed_point(0.0, 1.0);
        host_sketch.add_constraint(SketchConstraint::Distance {
            p0: h0,
            p1: h1,
            distance_m: 1.0,
        });
        let solved_host = host_sketch.solve()?;
        let void_cut = solved_host.build_form_brep(&SketchFormOp::VoidCut {
            host_height_m: 2.0,
            void_profile_2d: vec![[0.3, 0.3], [0.7, 0.3], [0.7, 0.7], [0.3, 0.7]],
            void_z_min_m: -0.1,
            void_z_max_m: 2.1,
        })?;
        assert!(void_cut.is_euler_manifold);
        assert!((void_cut.volume_m3 - 1.68).abs() < 1e-6);

        Ok(())
    }
}
