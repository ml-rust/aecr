//! Parametric flat, mono-pitch, gable, and dormer roofs on exact rational B-Rep solids with
//! quantity takeoff.

use std::collections::HashSet;
use std::f64::consts::FRAC_PI_2;

use aecr_cost::{ElementInput, ElementKind, OpeningCutout, WallTakeoff, WorkSection};
use aecr_pig::{ElementGuid, NodeId};
use cadr::brep::{BrepModel, SolidId};
use serde::{Deserialize, Serialize};

use crate::error::ArchError;
use crate::geom::{make_planar_polyhedron, make_prism_at, subtract_cutters};
use crate::opening::SkylightSpec;

/// Footprint edge identifying the elevated edge of a [`RoofProfile::MonoPitch`] roof.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RoofEdge {
    /// Minimum-X boundary (`x = min_xy[0] - overhang_m`).
    MinX,
    /// Maximum-X boundary (`x = max_xy[0] + overhang_m`).
    MaxX,
    /// Minimum-Y boundary (`y = min_xy[1] - overhang_m`).
    MinY,
    /// Maximum-Y boundary (`y = max_xy[1] + overhang_m`).
    MaxY,
}

/// Roof geometry profile classification.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum RoofProfile {
    /// Horizontal or low-slope roof slab with drainage slope in radians.
    Flat {
        /// Roof drainage slope in radians (`0.0 <= slope_rad < pi/2`).
        slope_rad: f64,
    },
    /// Single-slope shed roof rising toward `high_edge` at `pitch_deg`.
    MonoPitch {
        /// Roof pitch angle above horizontal in degrees (`0 < pitch_deg < 90`).
        pitch_deg: f64,
        /// Elevated perimeter edge of the mono-pitch slope.
        high_edge: RoofEdge,
    },
    /// Symmetric dual-slope gable roof peaking along a centered ridge.
    Gable {
        /// Roof slope pitch angle above horizontal in degrees (`0 < pitch_deg < 90`).
        pitch_deg: f64,
        /// `true` when the ridge runs parallel to the X-axis; `false` for Y-axis ridge.
        ridge_along_x: bool,
    },
}

/// Parametric specification of a flat, mono-pitch, or gable architectural roof assembly.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoofSpec {
    /// Human-readable roof identifier (for example, `"ROOF-MAIN"`).
    pub id: String,
    /// Persistent 22-character buildingSMART IFC GlobalId.
    pub guid: ElementGuid,
    /// Bottom eave soffit elevation in world meters (`m`).
    pub eave_elevation_m: f64,
    /// Minimum plan footprint corner `[x, y]` before overhang in meters (`m`).
    pub min_xy: [f64; 2],
    /// Maximum plan footprint corner `[x, y]` before overhang in meters (`m`).
    pub max_xy: [f64; 2],
    /// Uniform perimeter eave overhang beyond `[min_xy, max_xy]` in meters (`m`).
    pub overhang_m: f64,
    /// Normal roof deck thickness in meters (`m`).
    pub thickness_m: f64,
    /// Roof profile parameters (`Flat`, `MonoPitch`, or `Gable`).
    pub profile: RoofProfile,
    /// Schedule rate code referencing the active rate book.
    pub rate_code: String,
    /// Hosted roof skylights subtracted from the roof solid and emitted as glazing takeoff items.
    #[serde(default)]
    pub skylights: Vec<SkylightSpec>,
}

impl RoofSpec {
    /// Validates footprint bounds, overhang, thickness, and roof profile slope angles.
    pub fn validate(&self) -> Result<(), ArchError> {
        if self.id.trim().is_empty() {
            return Err(ArchError::InvalidRoofGeometry(
                "roof id must not be empty".to_owned(),
            ));
        }
        if !self.eave_elevation_m.is_finite()
            || !self.min_xy[0].is_finite()
            || !self.min_xy[1].is_finite()
            || !self.max_xy[0].is_finite()
            || !self.max_xy[1].is_finite()
            || !self.overhang_m.is_finite()
            || self.overhang_m < 0.0
            || !self.thickness_m.is_finite()
            || self.thickness_m <= 0.0
        {
            return Err(ArchError::InvalidRoofGeometry(format!(
                "roof '{}' has non-finite or invalid scalar dimensions",
                self.id
            )));
        }
        if self.min_xy[0] >= self.max_xy[0] || self.min_xy[1] >= self.max_xy[1] {
            return Err(ArchError::InvalidRoofGeometry(format!(
                "roof '{}' min_xy {:?} must be strictly less than max_xy {:?}",
                self.id, self.min_xy, self.max_xy
            )));
        }

        match self.profile {
            RoofProfile::Flat { slope_rad } => {
                if !slope_rad.is_finite() || slope_rad < 0.0 || slope_rad >= FRAC_PI_2 {
                    return Err(ArchError::InvalidRoofGeometry(format!(
                        "roof '{}' flat slope_rad must be in [0, pi/2), got {slope_rad}",
                        self.id
                    )));
                }
            }
            RoofProfile::MonoPitch { pitch_deg, .. } | RoofProfile::Gable { pitch_deg, .. } => {
                if !pitch_deg.is_finite() || pitch_deg <= 0.0 || pitch_deg >= 90.0 {
                    return Err(ArchError::InvalidRoofGeometry(format!(
                        "roof '{}' pitch_deg must be in (0, 90), got {pitch_deg}",
                        self.id
                    )));
                }
            }
        }

        let x0 = self.min_xy[0] - self.overhang_m;
        let x1 = self.max_xy[0] + self.overhang_m;
        let y0 = self.min_xy[1] - self.overhang_m;
        let y1 = self.max_xy[1] + self.overhang_m;
        for (i, sky) in self.skylights.iter().enumerate() {
            sky.validate()?;
            let sx0 = sky.center_xy_m[0] - 0.5 * sky.width_m;
            let sx1 = sky.center_xy_m[0] + 0.5 * sky.width_m;
            let sy0 = sky.center_xy_m[1] - 0.5 * sky.length_m;
            let sy1 = sky.center_xy_m[1] + 0.5 * sky.length_m;
            if sx0 <= x0 + 1e-6 || sx1 >= x1 - 1e-6 || sy0 <= y0 + 1e-6 || sy1 >= y1 - 1e-6 {
                return Err(ArchError::InvalidRoofGeometry(format!(
                    "skylight '{}' footprint lies outside roof '{}' bounds",
                    sky.id, self.id
                )));
            }
            for other in self.skylights.iter().skip(i + 1) {
                let ox0 = other.center_xy_m[0] - 0.5 * other.width_m;
                let ox1 = other.center_xy_m[0] + 0.5 * other.width_m;
                let oy0 = other.center_xy_m[1] - 0.5 * other.length_m;
                let oy1 = other.center_xy_m[1] + 0.5 * other.length_m;
                if sx0 < ox1 - 1e-6 && ox0 < sx1 - 1e-6 && sy0 < oy1 - 1e-6 && oy0 < sy1 - 1e-6 {
                    return Err(ArchError::InvalidRoofGeometry(format!(
                        "skylights '{}' and '{}' overlap on roof '{}'",
                        sky.id, other.id, self.id
                    )));
                }
            }
        }
        Ok(())
    }

    /// Returns plan footprint area (`m2`) including `overhang_m`.
    pub fn footprint_area_m2(&self) -> f64 {
        let dx = (self.max_xy[0] - self.min_xy[0] + 2.0 * self.overhang_m).max(0.0);
        let dy = (self.max_xy[1] - self.min_xy[1] + 2.0 * self.overhang_m).max(0.0);
        dx * dy
    }

    /// Returns true sloped roof surface area (`footprint_area / cos(pitch)`) in square meters
    /// (`m2`).
    pub fn sloped_area_m2(&self) -> f64 {
        let pitch_rad = match self.profile {
            RoofProfile::Flat { slope_rad } => slope_rad,
            RoofProfile::MonoPitch { pitch_deg, .. } | RoofProfile::Gable { pitch_deg, .. } => {
                pitch_deg.to_radians()
            }
        };
        let cos_p = pitch_rad.cos();
        if !cos_p.is_finite() || cos_p <= 0.0 {
            return 0.0;
        }
        self.footprint_area_m2() / cos_p
    }

    /// Returns total horizontal skylight daylight area hosted by this roof in square meters (`m2`).
    pub fn skylight_daylight_area_m2(&self) -> f64 {
        self.skylights
            .iter()
            .map(SkylightSpec::daylight_area_m2)
            .sum()
    }

    /// Builds the exact rational watertight roof solid in a [`BrepModel`], subtracting all hosted
    /// skylights via Boolean difference and verifying via `check_manifold_and_euler`.
    pub fn build_brep(&self) -> Result<(BrepModel, Vec<SolidId>), ArchError> {
        self.validate()?;
        let x0 = self.min_xy[0] - self.overhang_m;
        let x1 = self.max_xy[0] + self.overhang_m;
        let y0 = self.min_xy[1] - self.overhang_m;
        let y1 = self.max_xy[1] + self.overhang_m;

        let mut model = BrepModel::new();
        let mut solid = match self.profile {
            RoofProfile::Flat { slope_rad } => build_flat_solid(
                &mut model,
                [x0, x1],
                [y0, y1],
                self.eave_elevation_m,
                self.thickness_m,
                slope_rad,
            )?,
            RoofProfile::MonoPitch {
                pitch_deg,
                high_edge,
            } => build_monopitch_solid(
                &mut model,
                [x0, x1],
                [y0, y1],
                self.eave_elevation_m,
                self.thickness_m,
                pitch_deg.to_radians(),
                high_edge,
            )?,
            RoofProfile::Gable {
                pitch_deg,
                ridge_along_x,
            } => {
                let theta = pitch_deg.to_radians();
                build_dual_gable_solid(
                    &mut model,
                    [x0, x1],
                    [y0, y1],
                    self.eave_elevation_m,
                    self.thickness_m,
                    theta,
                    theta,
                    ridge_along_x,
                )?
            }
        };

        if !self.skylights.is_empty() {
            let max_span = (x1 - x0).max(y1 - y0);
            let pitch_rad = match self.profile {
                RoofProfile::Flat { slope_rad } => slope_rad,
                RoofProfile::MonoPitch { pitch_deg, .. } | RoofProfile::Gable { pitch_deg, .. } => {
                    pitch_deg.to_radians()
                }
            };
            let z_min = self.eave_elevation_m - 0.5;
            let cutter_h = max_span * pitch_rad.tan() + self.thickness_m / pitch_rad.cos() + 1.0;
            let mut cutters = Vec::with_capacity(self.skylights.len());
            for sky in &self.skylights {
                let mut cutter_model = BrepModel::new();
                let cutter_solid =
                    make_prism_at(&mut cutter_model, &sky.footprint_2d(), z_min, cutter_h)?;
                cutters.push((cutter_model, cutter_solid));
            }
            let (cut_model, cut_solid, _) = subtract_cutters(model, solid, &cutters)?;
            model = cut_model;
            solid = cut_solid;
        }

        let _ = model.check_manifold_and_euler(solid)?;
        Ok((model, vec![solid]))
    }

    /// Emits a [`WorkSection::Roofing`] [`ElementInput`] measuring `sloped_area_m2` in `m2`
    /// with hosted skylight cutouts attached for opening deduction.
    pub fn to_cost_input(&self, node_id: Option<NodeId>) -> ElementInput {
        let dx = (self.max_xy[0] - self.min_xy[0] + 2.0 * self.overhang_m).max(0.0);
        let openings: Vec<OpeningCutout> = self
            .skylights
            .iter()
            .map(SkylightSpec::to_opening_cutout)
            .collect();
        roofing_cost_input(
            self.id.clone(),
            node_id,
            self.guid.clone(),
            self.rate_code.clone(),
            dx,
            self.sloped_area_m2(),
            self.thickness_m,
            openings,
        )
    }

    /// Emits the [`WorkSection::Roofing`] [`ElementInput`] plus one [`WorkSection::Glazing`]
    /// daylight-area [`ElementInput`] for each hosted skylight.
    pub fn to_cost_inputs(&self, node_id: Option<NodeId>) -> Vec<ElementInput> {
        let mut inputs = Vec::with_capacity(1 + self.skylights.len());
        inputs.push(self.to_cost_input(node_id));
        for sky in &self.skylights {
            inputs.push(sky.to_cost_input(node_id));
        }
        inputs
    }
}

/// Roof geometry classification of a projecting roof dormer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DormerKind {
    /// Symmetric dual-slope gable dormer roof peaking along the dormer centerline.
    Gable,
    /// Single-slope shed dormer roof sloping downward toward the dormer front eave.
    Shed,
    /// Horizontal flat-roofed dormer projecting from the primary roof slope.
    Flat,
}

/// Parametric specification of a dormer projecting from a pitched [`DormerRoofSpec`] slope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DormerSpec {
    /// Human-readable dormer identifier (for example, `"DRM-01"`).
    pub id: String,
    /// Dormer roof shape (`Gable`, `Shed`, or `Flat`).
    pub kind: DormerKind,
    /// Center position along the main roof ridge measured from `base_roof.min_xy` in meters (`m`).
    pub center_along_ridge_m: f64,
    /// Exterior dormer width parallel to the main roof ridge in meters (`m`).
    pub width_m: f64,
    /// Elevation of the dormer sill above `base_roof.eave_elevation_m` in meters (`m`).
    pub sill_height_above_eave_m: f64,
    /// Vertical height of the dormer front and cheek walls above the sill in meters (`m`).
    pub wall_height_m: f64,
    /// Dormer roof slope angle in degrees (`0.0` for `Flat`; `(0, 90)` for `Gable`/`Shed`).
    pub pitch_deg: f64,
    /// Dormer roof eave overhang beyond dormer front and cheek walls in meters (`m`).
    pub overhang_m: f64,
    /// Thickness of each dormer cheek wall in meters (`m`).
    pub cheek_wall_thickness_m: f64,
}

/// Parametric specification of a dual/multi-pitch main roof with projecting dormers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DormerRoofSpec {
    /// Human-readable dormer roof identifier (for example, `"ROOF-DORMER-01"`).
    pub id: String,
    /// Persistent 22-character buildingSMART IFC GlobalId.
    pub guid: ElementGuid,
    /// Base pitched roof specification (`Gable` or `MonoPitch`).
    pub base_roof: RoofSpec,
    /// Optional secondary pitch angle in degrees (`(0, 90)`) for asymmetric dual-pitch roofs.
    pub secondary_pitch_deg: Option<f64>,
    /// Dormers projecting out of the primary roof slope.
    pub dormers: Vec<DormerSpec>,
}

struct SlopeFrame {
    r_origin: [f64; 2],
    u_r: [f64; 2],
    u_d: [f64; 2],
    det: f64,
    ridge_len: f64,
    d_ridge: f64,
    main_pitch_rad: f64,
    z_eave_top: f64,
}

impl SlopeFrame {
    fn map_rdz(&self, r: f64, d: f64, z: f64) -> [f64; 3] {
        [
            self.r_origin[0] + r * self.u_r[0] + d * self.u_d[0],
            self.r_origin[1] + r * self.u_r[1] + d * self.u_d[1],
            z,
        ]
    }
}

struct DormerMetrics {
    r_left: f64,
    r_right: f64,
    d_front: f64,
    d_back_eave: f64,
    d_back_top: f64,
    d_eave_bot: f64,
    d_eave_top: f64,
    d_ridge_bot: f64,
    d_ridge_top: f64,
    z_base: f64,
    z_dormer_eave: f64,
    z_eave: f64,
    z_ridge: f64,
    z_back_bot: f64,
    z_back_top: f64,
    theta_d: f64,
    dz_d: f64,
}

impl DormerRoofSpec {
    /// Validates main roof geometry, secondary pitch, and all projecting dormers.
    pub fn validate(&self) -> Result<(), ArchError> {
        if self.id.trim().is_empty() {
            return Err(ArchError::InvalidRoofGeometry(
                "dormer roof id must not be empty".to_owned(),
            ));
        }
        self.base_roof.validate()?;

        if let Some(p2) = self.secondary_pitch_deg
            && (!p2.is_finite() || p2 <= 0.0 || p2 >= 90.0)
        {
            return Err(ArchError::InvalidRoofGeometry(format!(
                "dormer roof '{}' secondary_pitch_deg must be in (0, 90), got {p2}",
                self.id
            )));
        }

        let frame = self.slope_frame()?;

        let mut seen_ids = HashSet::with_capacity(self.dormers.len());
        let mut r_spans: Vec<(&str, f64, f64)> = Vec::with_capacity(self.dormers.len());
        for dormer in &self.dormers {
            if !seen_ids.insert(dormer.id.as_str()) {
                return Err(ArchError::InvalidRoofGeometry(format!(
                    "dormer roof '{}' contains duplicate dormer id '{}'",
                    self.id, dormer.id
                )));
            }
            let metrics = compute_dormer_metrics(dormer, &frame, self.base_roof.thickness_m)?;
            r_spans.push((dormer.id.as_str(), metrics.r_left, metrics.r_right));
        }

        for (i, (id_a, a0, a1)) in r_spans.iter().enumerate() {
            for (id_b, b0, b1) in r_spans.iter().skip(i + 1) {
                if *a0 < *b1 - 1e-6 && *b0 < *a1 - 1e-6 {
                    return Err(ArchError::InvalidRoofGeometry(format!(
                        "dormers '{id_a}' and '{id_b}' overlap along main roof ridge"
                    )));
                }
            }
        }
        Ok(())
    }

    /// Returns total sloped roof surface area (`m^2`) across the main roof slopes and all
    /// dormer roofs.
    pub fn sloped_area_m2(&self) -> f64 {
        let main_area = self.main_sloped_area_m2();
        let Ok(frame) = self.slope_frame() else {
            return main_area;
        };
        let mut dormer_area = 0.0_f64;
        for dormer in &self.dormers {
            if let Ok(m) = compute_dormer_metrics(dormer, &frame, self.base_roof.thickness_m) {
                dormer_area += dormer_roof_sloped_area(dormer, &m);
            }
        }
        main_area + dormer_area
    }

    /// Builds the main dual/multi-pitch roof solid, each dormer's left and right cheek wall
    /// solids, and each dormer's roof solid in one [`BrepModel`], verifying every solid via
    /// `check_manifold_and_euler`.
    pub fn build_brep(&self) -> Result<(BrepModel, Vec<SolidId>), ArchError> {
        self.validate()?;
        let frame = self.slope_frame()?;
        let x0 = self.base_roof.min_xy[0] - self.base_roof.overhang_m;
        let x1 = self.base_roof.max_xy[0] + self.base_roof.overhang_m;
        let y0 = self.base_roof.min_xy[1] - self.base_roof.overhang_m;
        let y1 = self.base_roof.max_xy[1] + self.base_roof.overhang_m;
        let t = self.base_roof.thickness_m;
        let eave_z = self.base_roof.eave_elevation_m;

        let mut model = BrepModel::new();
        let mut solids = Vec::with_capacity(1 + 3 * self.dormers.len());

        let main_solid = match self.base_roof.profile {
            RoofProfile::Flat { slope_rad } => {
                build_flat_solid(&mut model, [x0, x1], [y0, y1], eave_z, t, slope_rad)?
            }
            RoofProfile::Gable {
                pitch_deg,
                ridge_along_x,
            } => {
                let p1 = pitch_deg.to_radians();
                let p2 = self.secondary_pitch_deg.unwrap_or(pitch_deg).to_radians();
                build_dual_gable_solid(
                    &mut model,
                    [x0, x1],
                    [y0, y1],
                    eave_z,
                    t,
                    p1,
                    p2,
                    ridge_along_x,
                )?
            }
            RoofProfile::MonoPitch {
                pitch_deg,
                high_edge,
            } => {
                let p1 = pitch_deg.to_radians();
                if let Some(p2_deg) = self.secondary_pitch_deg {
                    build_dual_monopitch_solid(
                        &mut model,
                        &frame,
                        x1 - x0,
                        y1 - y0,
                        high_edge,
                        eave_z,
                        t,
                        p1,
                        p2_deg.to_radians(),
                    )?
                } else {
                    build_monopitch_solid(&mut model, [x0, x1], [y0, y1], eave_z, t, p1, high_edge)?
                }
            }
        };
        let _ = model.check_manifold_and_euler(main_solid)?;
        solids.push(main_solid);

        for dormer in &self.dormers {
            let m = compute_dormer_metrics(dormer, &frame, t)?;
            let cw = dormer.cheek_wall_thickness_m;

            let left_cheek =
                build_cheek_wall_solid(&mut model, &frame, m.r_left, m.r_left + cw, &m)?;
            let _ = model.check_manifold_and_euler(left_cheek)?;
            solids.push(left_cheek);

            let right_cheek =
                build_cheek_wall_solid(&mut model, &frame, m.r_right - cw, m.r_right, &m)?;
            let _ = model.check_manifold_and_euler(right_cheek)?;
            solids.push(right_cheek);

            let dormer_roof = build_dormer_roof_solid(&mut model, &frame, dormer, &m, t)?;
            let _ = model.check_manifold_and_euler(dormer_roof)?;
            solids.push(dormer_roof);
        }

        Ok((model, solids))
    }

    /// Emits [`WorkSection::Roofing`] [`ElementInput`] entries for the main roof and each dormer
    /// roof summing to `sloped_area_m2()`.
    pub fn to_cost_inputs(&self, node_id: Option<NodeId>) -> Vec<ElementInput> {
        let mut inputs = Vec::with_capacity(1 + self.dormers.len());
        let main_dx = (self.base_roof.max_xy[0] - self.base_roof.min_xy[0]
            + 2.0 * self.base_roof.overhang_m)
            .max(0.0);
        inputs.push(roofing_cost_input(
            self.id.clone(),
            node_id,
            self.guid.clone(),
            self.base_roof.rate_code.clone(),
            main_dx,
            self.main_sloped_area_m2(),
            self.base_roof.thickness_m,
            self.base_roof
                .skylights
                .iter()
                .map(SkylightSpec::to_opening_cutout)
                .collect(),
        ));

        if let Ok(frame) = self.slope_frame() {
            for dormer in &self.dormers {
                if let Ok(m) = compute_dormer_metrics(dormer, &frame, self.base_roof.thickness_m) {
                    let span_m = dormer.width_m + 2.0 * dormer.overhang_m;
                    let area = dormer_roof_sloped_area(dormer, &m);
                    inputs.push(roofing_cost_input(
                        format!("{}-{}", self.id, dormer.id),
                        node_id,
                        self.guid.clone(),
                        self.base_roof.rate_code.clone(),
                        span_m,
                        area,
                        self.base_roof.thickness_m,
                        Vec::new(),
                    ));
                }
            }
        }
        inputs
    }

    fn main_sloped_area_m2(&self) -> f64 {
        let x_span = (self.base_roof.max_xy[0] - self.base_roof.min_xy[0]
            + 2.0 * self.base_roof.overhang_m)
            .max(0.0);
        let y_span = (self.base_roof.max_xy[1] - self.base_roof.min_xy[1]
            + 2.0 * self.base_roof.overhang_m)
            .max(0.0);
        match self.base_roof.profile {
            RoofProfile::Flat { .. } => self.base_roof.sloped_area_m2(),
            RoofProfile::Gable {
                pitch_deg,
                ridge_along_x,
            } => {
                let p1 = pitch_deg.to_radians();
                let p2 = self.secondary_pitch_deg.unwrap_or(pitch_deg).to_radians();
                let (ridge_span, perp_span) = if ridge_along_x {
                    (x_span, y_span)
                } else {
                    (y_span, x_span)
                };
                let t1 = p1.tan();
                let t2 = p2.tan();
                let denom = t1 + t2;
                if !denom.is_finite() || denom <= 0.0 {
                    return 0.0;
                }
                let w1 = perp_span * t2 / denom;
                let w2 = perp_span * t1 / denom;
                ridge_span * (w1 / p1.cos() + w2 / p2.cos())
            }
            RoofProfile::MonoPitch { pitch_deg, .. } => {
                if let Some(p2_deg) = self.secondary_pitch_deg {
                    let p1 = pitch_deg.to_radians();
                    let p2 = p2_deg.to_radians();
                    let half_fp = 0.5 * x_span * y_span;
                    half_fp / p1.cos() + half_fp / p2.cos()
                } else {
                    self.base_roof.sloped_area_m2()
                }
            }
        }
    }

    fn slope_frame(&self) -> Result<SlopeFrame, ArchError> {
        let x0 = self.base_roof.min_xy[0] - self.base_roof.overhang_m;
        let x1 = self.base_roof.max_xy[0] + self.base_roof.overhang_m;
        let y0 = self.base_roof.min_xy[1] - self.base_roof.overhang_m;
        let y1 = self.base_roof.max_xy[1] + self.base_roof.overhang_m;
        let t = self.base_roof.thickness_m;

        match self.base_roof.profile {
            RoofProfile::Flat { .. } => {
                if self.secondary_pitch_deg.is_some() || !self.dormers.is_empty() {
                    return Err(ArchError::InvalidRoofGeometry(format!(
                        "dormer roof '{}' cannot attach dormers or secondary pitch to a Flat base roof",
                        self.id
                    )));
                }
                Ok(SlopeFrame {
                    r_origin: [self.base_roof.min_xy[0], y0],
                    u_r: [1.0, 0.0],
                    u_d: [0.0, 1.0],
                    det: 1.0,
                    ridge_len: self.base_roof.max_xy[0] - self.base_roof.min_xy[0],
                    d_ridge: y1 - y0,
                    main_pitch_rad: 0.0,
                    z_eave_top: self.base_roof.eave_elevation_m + t,
                })
            }
            RoofProfile::Gable {
                pitch_deg,
                ridge_along_x,
            } => {
                let p1 = pitch_deg.to_radians();
                let p2 = self.secondary_pitch_deg.unwrap_or(pitch_deg).to_radians();
                let span_perp = if ridge_along_x { y1 - y0 } else { x1 - x0 };
                let t1 = p1.tan();
                let t2 = p2.tan();
                let dz1 = t / p1.cos();
                let dz2 = t / p2.cos();
                let d_ridge = span_perp * t2 / (t1 + t2);
                let d_top_ridge = (span_perp * t2 + dz2 - dz1) / (t1 + t2);
                if !(d_top_ridge > 1e-6 && d_top_ridge < span_perp - 1e-6) {
                    return Err(ArchError::InvalidRoofGeometry(format!(
                        "dormer roof '{}' dual-pitch ridge collapses outside roof footprint",
                        self.id
                    )));
                }
                let (r_origin, u_r, u_d, ridge_len) = if ridge_along_x {
                    (
                        [self.base_roof.min_xy[0], y0],
                        [1.0, 0.0],
                        [0.0, 1.0],
                        self.base_roof.max_xy[0] - self.base_roof.min_xy[0],
                    )
                } else {
                    (
                        [x0, self.base_roof.min_xy[1]],
                        [0.0, 1.0],
                        [1.0, 0.0],
                        self.base_roof.max_xy[1] - self.base_roof.min_xy[1],
                    )
                };
                Ok(SlopeFrame {
                    r_origin,
                    u_r,
                    u_d,
                    det: u_r[0] * u_d[1] - u_r[1] * u_d[0],
                    ridge_len,
                    d_ridge,
                    main_pitch_rad: p1,
                    z_eave_top: self.base_roof.eave_elevation_m + dz1,
                })
            }
            RoofProfile::MonoPitch {
                pitch_deg,
                high_edge,
            } => {
                let p1 = pitch_deg.to_radians();
                let dz1 = t / p1.cos();
                let span_perp = match high_edge {
                    RoofEdge::MinX | RoofEdge::MaxX => x1 - x0,
                    RoofEdge::MinY | RoofEdge::MaxY => y1 - y0,
                };
                let d_ridge = if let Some(p2_deg) = self.secondary_pitch_deg {
                    let p2 = p2_deg.to_radians();
                    let dz2 = t / p2.cos();
                    let d_top_mid = if (p1 - p2).abs() <= 1e-12 {
                        0.5 * span_perp
                    } else {
                        0.5 * span_perp + (dz2 - dz1) / (p1.tan() - p2.tan())
                    };
                    if !(d_top_mid > 1e-6 && d_top_mid < span_perp - 1e-6) {
                        return Err(ArchError::InvalidRoofGeometry(format!(
                            "dormer roof '{}' dual-pitch break collapses outside roof footprint",
                            self.id
                        )));
                    }
                    0.5 * span_perp
                } else {
                    span_perp
                };
                let (r_origin, u_r, u_d, ridge_len) = match high_edge {
                    RoofEdge::MaxX => (
                        [x0, self.base_roof.min_xy[1]],
                        [0.0, 1.0],
                        [1.0, 0.0],
                        self.base_roof.max_xy[1] - self.base_roof.min_xy[1],
                    ),
                    RoofEdge::MinX => (
                        [x1, self.base_roof.min_xy[1]],
                        [0.0, 1.0],
                        [-1.0, 0.0],
                        self.base_roof.max_xy[1] - self.base_roof.min_xy[1],
                    ),
                    RoofEdge::MaxY => (
                        [self.base_roof.min_xy[0], y0],
                        [1.0, 0.0],
                        [0.0, 1.0],
                        self.base_roof.max_xy[0] - self.base_roof.min_xy[0],
                    ),
                    RoofEdge::MinY => (
                        [self.base_roof.min_xy[0], y1],
                        [1.0, 0.0],
                        [0.0, -1.0],
                        self.base_roof.max_xy[0] - self.base_roof.min_xy[0],
                    ),
                };
                Ok(SlopeFrame {
                    r_origin,
                    u_r,
                    u_d,
                    det: u_r[0] * u_d[1] - u_r[1] * u_d[0],
                    ridge_len,
                    d_ridge,
                    main_pitch_rad: p1,
                    z_eave_top: self.base_roof.eave_elevation_m + dz1,
                })
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn roofing_cost_input(
    element_id: String,
    node_id: Option<NodeId>,
    global_id: ElementGuid,
    rate_code: String,
    length_m: f64,
    sloped_area_m2: f64,
    thickness_m: f64,
    openings: Vec<OpeningCutout>,
) -> ElementInput {
    let height_m = if length_m > 0.0 {
        sloped_area_m2 / length_m
    } else {
        0.0
    };
    ElementInput {
        element_id,
        node_id,
        global_id: Some(global_id),
        rate_code,
        description: String::new(),
        kind: ElementKind::Wall(WallTakeoff {
            work_section: WorkSection::Roofing,
            length_m,
            height_m,
            thickness_m,
            openings,
        }),
    }
}

fn compute_dormer_metrics(
    dormer: &DormerSpec,
    frame: &SlopeFrame,
    roof_thickness_m: f64,
) -> Result<DormerMetrics, ArchError> {
    if dormer.id.trim().is_empty() {
        return Err(ArchError::InvalidRoofGeometry(
            "dormer id must not be empty".to_owned(),
        ));
    }
    if !dormer.center_along_ridge_m.is_finite()
        || !dormer.width_m.is_finite()
        || dormer.width_m <= 0.0
        || !dormer.sill_height_above_eave_m.is_finite()
        || dormer.sill_height_above_eave_m < 0.0
        || !dormer.wall_height_m.is_finite()
        || dormer.wall_height_m <= 0.0
        || !dormer.pitch_deg.is_finite()
        || !dormer.overhang_m.is_finite()
        || dormer.overhang_m < 0.0
        || !dormer.cheek_wall_thickness_m.is_finite()
        || dormer.cheek_wall_thickness_m <= 0.0
    {
        return Err(ArchError::InvalidRoofGeometry(format!(
            "dormer '{}' has non-finite or invalid scalar dimensions",
            dormer.id
        )));
    }
    if 2.0 * dormer.cheek_wall_thickness_m >= dormer.width_m - 1e-6 {
        return Err(ArchError::InvalidRoofGeometry(format!(
            "dormer '{}' cheek wall thicknesses exceed dormer width",
            dormer.id
        )));
    }

    let r_left = dormer.center_along_ridge_m - 0.5 * dormer.width_m;
    let r_right = dormer.center_along_ridge_m + 0.5 * dormer.width_m;
    if !(r_left >= -1e-9 && r_right <= frame.ridge_len + 1e-9) {
        return Err(ArchError::InvalidRoofGeometry(format!(
            "dormer '{}' span [{r_left:.3}, {r_right:.3}] exceeds ridge length {:.3}",
            dormer.id, frame.ridge_len
        )));
    }

    let main_pitch_deg = frame.main_pitch_rad.to_degrees();
    match dormer.kind {
        DormerKind::Flat => {
            if dormer.pitch_deg < 0.0 || dormer.pitch_deg >= main_pitch_deg {
                return Err(ArchError::InvalidRoofGeometry(format!(
                    "flat dormer '{}' pitch_deg must be in [0, {main_pitch_deg:.2}), got {}",
                    dormer.id, dormer.pitch_deg
                )));
            }
        }
        DormerKind::Shed => {
            if dormer.pitch_deg <= 0.0 || dormer.pitch_deg >= main_pitch_deg {
                return Err(ArchError::InvalidRoofGeometry(format!(
                    "shed dormer '{}' pitch_deg must be in (0, {main_pitch_deg:.2}), got {}",
                    dormer.id, dormer.pitch_deg
                )));
            }
        }
        DormerKind::Gable => {
            if dormer.pitch_deg <= 0.0 || dormer.pitch_deg >= 90.0 {
                return Err(ArchError::InvalidRoofGeometry(format!(
                    "gable dormer '{}' pitch_deg must be in (0, 90), got {}",
                    dormer.id, dormer.pitch_deg
                )));
            }
        }
    }

    let tan_main = frame.main_pitch_rad.tan();
    let d_front = dormer.sill_height_above_eave_m / tan_main;
    let d0 = d_front - dormer.overhang_m;
    let z_base = frame.z_eave_top + d_front * tan_main;
    let z_dormer_eave = z_base + dormer.wall_height_m;

    let theta_d = dormer.pitch_deg.to_radians();
    let tan_d = theta_d.tan();
    let dz_d = roof_thickness_m / theta_d.cos();

    let (
        d_back_eave,
        d_back_top,
        d_eave_bot,
        d_eave_top,
        d_ridge_bot,
        d_ridge_top,
        z_eave,
        z_ridge,
        z_back_bot,
        z_back_top,
    ) = match dormer.kind {
        DormerKind::Flat | DormerKind::Shed => {
            let d_back = d_front + dormer.wall_height_m / (tan_main - tan_d);
            let d_top = d_front + (dormer.wall_height_m + dz_d) / (tan_main - tan_d);
            let z_b = z_dormer_eave + (d_back - d_front) * tan_d;
            let z_t = z_b + (d_top - d_back) * tan_main;
            (
                d_back,
                d_top,
                d_back,
                d_top,
                d_back,
                d_top,
                z_dormer_eave,
                z_dormer_eave,
                z_b,
                z_t,
            )
        }
        DormerKind::Gable => {
            let d_cheek_back = d_front + dormer.wall_height_m / tan_main;
            let z_eave_val = z_dormer_eave - dormer.overhang_m * tan_d;
            let z_ridge_val = z_dormer_eave + 0.5 * dormer.width_m * tan_d;
            let d_eb = d_front + (z_eave_val - z_base) / tan_main;
            let d_et = d_front + (z_eave_val + dz_d - z_base) / tan_main;
            let d_rb = d_front + (z_ridge_val - z_base) / tan_main;
            let d_rt = d_front + (z_ridge_val + dz_d - z_base) / tan_main;
            if !d_eb.is_finite() || d_eb <= d0 + 1e-6 {
                return Err(ArchError::InvalidRoofGeometry(format!(
                    "gable dormer '{}' overhang drops eave below main roof front",
                    dormer.id
                )));
            }
            (
                d_cheek_back,
                d_rt,
                d_eb,
                d_et,
                d_rb,
                d_rt,
                z_eave_val,
                z_ridge_val,
                z_dormer_eave,
                z_dormer_eave,
            )
        }
    };

    if !d_back_top.is_finite() || d_back_top > frame.d_ridge + 1e-6 {
        return Err(ArchError::InvalidRoofGeometry(format!(
            "dormer '{}' back intersection ({d_back_top:.3} m) exceeds main roof ridge ({:.3} m)",
            dormer.id, frame.d_ridge
        )));
    }

    Ok(DormerMetrics {
        r_left,
        r_right,
        d_front,
        d_back_eave,
        d_back_top,
        d_eave_bot,
        d_eave_top,
        d_ridge_bot,
        d_ridge_top,
        z_base,
        z_dormer_eave,
        z_eave,
        z_ridge,
        z_back_bot,
        z_back_top,
        theta_d,
        dz_d,
    })
}

fn dormer_roof_sloped_area(dormer: &DormerSpec, m: &DormerMetrics) -> f64 {
    let w_total = dormer.width_m + 2.0 * dormer.overhang_m;
    let d0 = m.d_front - dormer.overhang_m;
    match dormer.kind {
        DormerKind::Flat | DormerKind::Shed => {
            let depth = (m.d_back_top - d0).max(0.0);
            (w_total * depth) / m.theta_d.cos()
        }
        DormerKind::Gable => {
            let avg_depth = 0.5 * ((m.d_eave_top - d0) + (m.d_ridge_top - d0));
            (w_total * avg_depth.max(0.0)) / m.theta_d.cos()
        }
    }
}

fn make_rd_polyhedron(
    model: &mut BrepModel,
    frame: &SlopeFrame,
    verts_rdz: &[[f64; 3]],
    face_rings: &[Vec<usize>],
) -> Result<SolidId, ArchError> {
    let verts_world: Vec<[f64; 3]> = verts_rdz
        .iter()
        .map(|&[r, d, z]| frame.map_rdz(r, d, z))
        .collect();
    if frame.det < 0.0 {
        let flipped: Vec<Vec<usize>> = face_rings
            .iter()
            .map(|ring| ring.iter().copied().rev().collect())
            .collect();
        make_planar_polyhedron(model, &verts_world, &flipped)
    } else {
        make_planar_polyhedron(model, &verts_world, face_rings)
    }
}

fn build_cheek_wall_solid(
    model: &mut BrepModel,
    frame: &SlopeFrame,
    ra: f64,
    rb: f64,
    m: &DormerMetrics,
) -> Result<SolidId, ArchError> {
    let verts_rdz = [
        [ra, m.d_front, m.z_base],
        [ra, m.d_back_eave, m.z_back_bot],
        [ra, m.d_front, m.z_dormer_eave],
        [rb, m.d_front, m.z_base],
        [rb, m.d_back_eave, m.z_back_bot],
        [rb, m.d_front, m.z_dormer_eave],
    ];
    let faces = vec![
        vec![0, 2, 1],
        vec![3, 4, 5],
        vec![0, 3, 5, 2],
        vec![2, 5, 4, 1],
        vec![0, 1, 4, 3],
    ];
    make_rd_polyhedron(model, frame, &verts_rdz, &faces)
}

fn build_dormer_roof_solid(
    model: &mut BrepModel,
    frame: &SlopeFrame,
    dormer: &DormerSpec,
    m: &DormerMetrics,
    roof_thickness_m: f64,
) -> Result<SolidId, ArchError> {
    let r0 = m.r_left - dormer.overhang_m;
    let r1 = m.r_right + dormer.overhang_m;
    let d0 = m.d_front - dormer.overhang_m;

    match dormer.kind {
        DormerKind::Flat => {
            if dormer.pitch_deg == 0.0 {
                let verts_rdz = [
                    [r0, d0, m.z_dormer_eave],
                    [r1, d0, m.z_dormer_eave],
                    [r1, m.d_back_eave, m.z_dormer_eave],
                    [r0, m.d_back_eave, m.z_dormer_eave],
                    [r0, d0, m.z_dormer_eave + roof_thickness_m],
                    [r1, d0, m.z_dormer_eave + roof_thickness_m],
                    [r1, m.d_back_top, m.z_dormer_eave + roof_thickness_m],
                    [r0, m.d_back_top, m.z_dormer_eave + roof_thickness_m],
                ];
                let faces = vec![
                    vec![0, 3, 2, 1],
                    vec![4, 5, 6, 7],
                    vec![0, 1, 5, 4],
                    vec![2, 3, 7, 6],
                    vec![1, 2, 6, 5],
                    vec![3, 0, 4, 7],
                ];
                make_rd_polyhedron(model, frame, &verts_rdz, &faces)
            } else {
                build_shed_dormer_roof(model, frame, dormer, m, r0, r1, d0)
            }
        }
        DormerKind::Shed => build_shed_dormer_roof(model, frame, dormer, m, r0, r1, d0),
        DormerKind::Gable => {
            let r_mid = dormer.center_along_ridge_m;
            let z_eb = m.z_eave;
            let z_rb = m.z_ridge;
            let z_et = z_eb + m.dz_d;
            let z_rt = z_rb + m.dz_d;
            let verts_rdz = [
                [r0, d0, z_eb],
                [r_mid, d0, z_rb],
                [r1, d0, z_eb],
                [r1, m.d_eave_bot, z_eb],
                [r_mid, m.d_ridge_bot, z_rb],
                [r0, m.d_eave_bot, z_eb],
                [r0, d0, z_et],
                [r_mid, d0, z_rt],
                [r1, d0, z_et],
                [r1, m.d_eave_top, z_et],
                [r_mid, m.d_ridge_top, z_rt],
                [r0, m.d_eave_top, z_et],
            ];
            let faces = vec![
                vec![0, 5, 4, 1],
                vec![1, 4, 3, 2],
                vec![6, 7, 10, 11],
                vec![7, 8, 9, 10],
                vec![5, 0, 6, 11],
                vec![2, 3, 9, 8],
                vec![0, 1, 2, 8, 7, 6],
                vec![3, 4, 5, 11, 10, 9],
            ];
            make_rd_polyhedron(model, frame, &verts_rdz, &faces)
        }
    }
}

fn build_shed_dormer_roof(
    model: &mut BrepModel,
    frame: &SlopeFrame,
    dormer: &DormerSpec,
    m: &DormerMetrics,
    r0: f64,
    r1: f64,
    d0: f64,
) -> Result<SolidId, ArchError> {
    let z0_bot = m.z_dormer_eave - dormer.overhang_m * m.theta_d.tan();
    let z0_top = z0_bot + m.dz_d;
    let verts_rdz = [
        [r0, d0, z0_bot],
        [r1, d0, z0_bot],
        [r1, m.d_back_eave, m.z_back_bot],
        [r0, m.d_back_eave, m.z_back_bot],
        [r0, d0, z0_top],
        [r1, d0, z0_top],
        [r1, m.d_back_top, m.z_back_top],
        [r0, m.d_back_top, m.z_back_top],
    ];
    let faces = vec![
        vec![0, 3, 2, 1],
        vec![4, 5, 6, 7],
        vec![0, 1, 5, 4],
        vec![2, 3, 7, 6],
        vec![1, 2, 6, 5],
        vec![3, 0, 4, 7],
    ];
    make_rd_polyhedron(model, frame, &verts_rdz, &faces)
}

fn build_flat_solid(
    model: &mut BrepModel,
    xs: [f64; 2],
    ys: [f64; 2],
    eave_z: f64,
    thickness_m: f64,
    slope_rad: f64,
) -> Result<SolidId, ArchError> {
    if slope_rad == 0.0 {
        let rect = [
            [xs[0], ys[0]],
            [xs[1], ys[0]],
            [xs[1], ys[1]],
            [xs[0], ys[1]],
        ];
        make_prism_at(model, &rect, eave_z, thickness_m)
    } else {
        build_monopitch_solid(
            model,
            xs,
            ys,
            eave_z,
            thickness_m,
            slope_rad,
            RoofEdge::MaxX,
        )
    }
}

fn build_monopitch_solid(
    model: &mut BrepModel,
    xs: [f64; 2],
    ys: [f64; 2],
    eave_z: f64,
    thickness_m: f64,
    theta_rad: f64,
    high_edge: RoofEdge,
) -> Result<SolidId, ArchError> {
    let [x0, x1] = xs;
    let [y0, y1] = ys;
    let tan_p = theta_rad.tan();
    let dz = thickness_m / theta_rad.cos();

    let (z00, z10, z11, z01) = match high_edge {
        RoofEdge::MaxX => {
            let z_hi = eave_z + (x1 - x0) * tan_p;
            (eave_z, z_hi, z_hi, eave_z)
        }
        RoofEdge::MinX => {
            let z_hi = eave_z + (x1 - x0) * tan_p;
            (z_hi, eave_z, eave_z, z_hi)
        }
        RoofEdge::MaxY => {
            let z_hi = eave_z + (y1 - y0) * tan_p;
            (eave_z, eave_z, z_hi, z_hi)
        }
        RoofEdge::MinY => {
            let z_hi = eave_z + (y1 - y0) * tan_p;
            (z_hi, z_hi, eave_z, eave_z)
        }
    };

    let vertices = [
        [x0, y0, z00],
        [x1, y0, z10],
        [x1, y1, z11],
        [x0, y1, z01],
        [x0, y0, z00 + dz],
        [x1, y0, z10 + dz],
        [x1, y1, z11 + dz],
        [x0, y1, z01 + dz],
    ];
    let faces = vec![
        vec![0, 3, 2, 1],
        vec![4, 5, 6, 7],
        vec![0, 1, 5, 4],
        vec![1, 2, 6, 5],
        vec![2, 3, 7, 6],
        vec![3, 0, 4, 7],
    ];

    make_planar_polyhedron(model, &vertices, &faces)
}

#[allow(clippy::too_many_arguments)]
fn build_dual_gable_solid(
    model: &mut BrepModel,
    xs: [f64; 2],
    ys: [f64; 2],
    eave_z: f64,
    thickness_m: f64,
    theta_1: f64,
    theta_2: f64,
    ridge_along_x: bool,
) -> Result<SolidId, ArchError> {
    let [x0, x1] = xs;
    let [y0, y1] = ys;
    let t1 = theta_1.tan();
    let t2 = theta_2.tan();
    let dz1 = thickness_m / theta_1.cos();
    let dz2 = thickness_m / theta_2.cos();

    if ridge_along_x {
        let y_mid = y0 + (y1 - y0) * t2 / (t1 + t2);
        let z_ridge = eave_z + (y_mid - y0) * t1;
        let y_top_mid = (y0 * t1 + y1 * t2 + dz2 - dz1) / (t1 + t2);
        let z_top_ridge = eave_z + (y_top_mid - y0) * t1 + dz1;
        let vertices = [
            [x0, y0, eave_z],
            [x1, y0, eave_z],
            [x1, y_mid, z_ridge],
            [x1, y1, eave_z],
            [x0, y1, eave_z],
            [x0, y_mid, z_ridge],
            [x0, y0, eave_z + dz1],
            [x1, y0, eave_z + dz1],
            [x1, y_top_mid, z_top_ridge],
            [x1, y1, eave_z + dz2],
            [x0, y1, eave_z + dz2],
            [x0, y_top_mid, z_top_ridge],
        ];
        let faces = vec![
            vec![0, 5, 2, 1],
            vec![5, 4, 3, 2],
            vec![6, 7, 8, 11],
            vec![11, 8, 9, 10],
            vec![0, 1, 7, 6],
            vec![3, 4, 10, 9],
            vec![1, 2, 3, 9, 8, 7],
            vec![4, 5, 0, 6, 11, 10],
        ];
        make_planar_polyhedron(model, &vertices, &faces)
    } else {
        let x_mid = x0 + (x1 - x0) * t2 / (t1 + t2);
        let z_ridge = eave_z + (x_mid - x0) * t1;
        let x_top_mid = (x0 * t1 + x1 * t2 + dz2 - dz1) / (t1 + t2);
        let z_top_ridge = eave_z + (x_top_mid - x0) * t1 + dz1;
        let vertices = [
            [x0, y0, eave_z],
            [x_mid, y0, z_ridge],
            [x1, y0, eave_z],
            [x1, y1, eave_z],
            [x_mid, y1, z_ridge],
            [x0, y1, eave_z],
            [x0, y0, eave_z + dz1],
            [x_top_mid, y0, z_top_ridge],
            [x1, y0, eave_z + dz2],
            [x1, y1, eave_z + dz2],
            [x_top_mid, y1, z_top_ridge],
            [x0, y1, eave_z + dz1],
        ];
        let faces = vec![
            vec![0, 5, 4, 1],
            vec![1, 4, 3, 2],
            vec![6, 7, 10, 11],
            vec![7, 8, 9, 10],
            vec![5, 0, 6, 11],
            vec![2, 3, 9, 8],
            vec![0, 1, 2, 8, 7, 6],
            vec![3, 4, 5, 11, 10, 9],
        ];
        make_planar_polyhedron(model, &vertices, &faces)
    }
}

#[allow(clippy::too_many_arguments)]
fn build_dual_monopitch_solid(
    model: &mut BrepModel,
    frame: &SlopeFrame,
    x_span: f64,
    y_span: f64,
    high_edge: RoofEdge,
    eave_z: f64,
    thickness_m: f64,
    theta_1: f64,
    theta_2: f64,
) -> Result<SolidId, ArchError> {
    let (r_span, d_span, r_start) = match high_edge {
        RoofEdge::MinX | RoofEdge::MaxX => (y_span, x_span, -0.5 * (y_span - frame.ridge_len)),
        RoofEdge::MinY | RoofEdge::MaxY => (x_span, y_span, -0.5 * (x_span - frame.ridge_len)),
    };
    let r_end = r_start + r_span;
    let d_mid = 0.5 * d_span;
    let t1 = theta_1.tan();
    let t2 = theta_2.tan();
    let dz1 = thickness_m / theta_1.cos();
    let dz2 = thickness_m / theta_2.cos();
    let z_mid = eave_z + d_mid * t1;
    let z_hi = z_mid + (d_span - d_mid) * t2;
    let d_top_mid = if (theta_1 - theta_2).abs() <= 1e-12 {
        d_mid
    } else {
        d_mid + (dz2 - dz1) / (t1 - t2)
    };
    let z_top_mid = eave_z + d_top_mid * t1 + dz1;

    let verts_rdz = [
        [r_start, 0.0, eave_z],
        [r_end, 0.0, eave_z],
        [r_end, d_mid, z_mid],
        [r_start, d_mid, z_mid],
        [r_end, d_span, z_hi],
        [r_start, d_span, z_hi],
        [r_start, 0.0, eave_z + dz1],
        [r_end, 0.0, eave_z + dz1],
        [r_end, d_top_mid, z_top_mid],
        [r_start, d_top_mid, z_top_mid],
        [r_end, d_span, z_hi + dz2],
        [r_start, d_span, z_hi + dz2],
    ];
    let faces = vec![
        vec![0, 3, 2, 1],
        vec![3, 5, 4, 2],
        vec![6, 7, 8, 9],
        vec![9, 8, 10, 11],
        vec![0, 1, 7, 6],
        vec![4, 5, 11, 10],
        vec![5, 3, 0, 6, 9, 11],
        vec![1, 2, 4, 10, 8, 7],
    ];
    make_rd_polyhedron(model, frame, &verts_rdz, &faces)
}

#[cfg(test)]
mod tests {
    use aecr_cost::{MeasureUnit, MeasurementConfig, WorkSection, measure_building};
    use aecr_pig::{ElementGuid, NodeId};

    use super::{DormerKind, DormerRoofSpec, DormerSpec, RoofEdge, RoofProfile, RoofSpec};
    use crate::error::ArchError;
    use crate::opening::SkylightSpec;

    fn make_roof(id: &str, profile: RoofProfile) -> RoofSpec {
        RoofSpec {
            id: id.to_owned(),
            guid: ElementGuid::from_seed(id.as_bytes()),
            eave_elevation_m: 6.0,
            min_xy: [0.0, 0.0],
            max_xy: [10.0, 8.0],
            overhang_m: 0.5,
            thickness_m: 0.15,
            profile,
            rate_code: "ISO-ROOF-METAL".to_owned(),
            skylights: Vec::new(),
        }
    }

    #[test]
    fn flat_monopitch_and_gable_roofs_satisfy_euler_and_sloped_area() -> Result<(), ArchError> {
        let flat = make_roof("ROOF-FLAT", RoofProfile::Flat { slope_rad: 0.0 });
        let (m_flat, s_flat) = flat.build_brep()?;
        let r_flat = m_flat.check_manifold_and_euler(s_flat[0])?;
        assert_eq!(r_flat.genus, 0);
        // Footprint with 0.5 m overhang: 11.0 * 9.0 = 99.0 m2.
        assert!((flat.footprint_area_m2() - 99.0).abs() < 1e-12);
        assert!((flat.sloped_area_m2() - 99.0).abs() < 1e-12);
        assert!((r_flat.volume - 99.0 * 0.15).abs() < 1e-9);

        let sloped_flat = make_roof("ROOF-FLAT-SLOPE", RoofProfile::Flat { slope_rad: 0.05 });
        let (m_sf, s_sf) = sloped_flat.build_brep()?;
        let r_sf = m_sf.check_manifold_and_euler(s_sf[0])?;
        assert_eq!(r_sf.genus, 0);
        assert!((sloped_flat.sloped_area_m2() - 99.0 / 0.05_f64.cos()).abs() < 1e-12);

        for edge in [
            RoofEdge::MinX,
            RoofEdge::MaxX,
            RoofEdge::MinY,
            RoofEdge::MaxY,
        ] {
            let mono = make_roof(
                "ROOF-MONO",
                RoofProfile::MonoPitch {
                    pitch_deg: 20.0,
                    high_edge: edge,
                },
            );
            let (m_mono, s_mono) = mono.build_brep()?;
            let r_mono = m_mono.check_manifold_and_euler(s_mono[0])?;
            assert_eq!(r_mono.genus, 0);
            let expected_area = 99.0 / 20.0_f64.to_radians().cos();
            assert!((mono.sloped_area_m2() - expected_area).abs() < 1e-12);
            assert!((r_mono.volume - expected_area * 0.15).abs() < 1e-9);
        }

        for ridge_along_x in [true, false] {
            let gable = make_roof(
                "ROOF-GABLE",
                RoofProfile::Gable {
                    pitch_deg: 30.0,
                    ridge_along_x,
                },
            );
            let (m_gable, s_gable) = gable.build_brep()?;
            let r_gable = m_gable.check_manifold_and_euler(s_gable[0])?;
            assert_eq!(r_gable.genus, 0);
            assert_eq!(r_gable.vertices, 12);
            assert_eq!(r_gable.edges, 18);
            assert_eq!(r_gable.faces, 8);
            let expected_area = 99.0 / 30.0_f64.to_radians().cos();
            assert!((gable.sloped_area_m2() - expected_area).abs() < 1e-12);
            assert!((r_gable.volume - expected_area * 0.15).abs() < 1e-9);

            let qty = measure_building(
                &gable.to_cost_input(Some(NodeId(50))),
                &MeasurementConfig::default(),
            )?;
            assert_eq!(qty.work_section, WorkSection::Roofing);
            assert_eq!(qty.unit, MeasureUnit::M2);
            assert!((qty.net_qty - expected_area).abs() < 1e-5);
        }
        Ok(())
    }

    #[test]
    fn dormer_roof_gable_and_shed_brep_euler_and_sloped_area() -> Result<(), ArchError> {
        let base_roof = RoofSpec {
            id: "BASE-GABLE".to_owned(),
            guid: ElementGuid::from_seed(b"dormer-base-gable"),
            eave_elevation_m: 6.0,
            min_xy: [0.0, 0.0],
            max_xy: [12.0, 10.0],
            overhang_m: 0.5,
            thickness_m: 0.15,
            profile: RoofProfile::Gable {
                pitch_deg: 40.0,
                ridge_along_x: true,
            },
            rate_code: "ISO-ROOF-METAL".to_owned(),
            skylights: Vec::new(),
        };

        let gable_dormer = DormerSpec {
            id: "DRM-GABLE".to_owned(),
            kind: DormerKind::Gable,
            center_along_ridge_m: 3.5,
            width_m: 2.0,
            sill_height_above_eave_m: 1.0,
            wall_height_m: 1.4,
            pitch_deg: 30.0,
            overhang_m: 0.25,
            cheek_wall_thickness_m: 0.15,
        };

        let shed_dormer = DormerSpec {
            id: "DRM-SHED".to_owned(),
            kind: DormerKind::Shed,
            center_along_ridge_m: 8.5,
            width_m: 3.0,
            sill_height_above_eave_m: 1.0,
            wall_height_m: 1.2,
            pitch_deg: 15.0,
            overhang_m: 0.20,
            cheek_wall_thickness_m: 0.15,
        };

        let spec = DormerRoofSpec {
            id: "DORMER-ROOF-01".to_owned(),
            guid: ElementGuid::from_seed(b"dormer-roof-01"),
            base_roof: base_roof.clone(),
            secondary_pitch_deg: Some(32.0),
            dormers: vec![gable_dormer, shed_dormer],
        };

        let (model, solids) = spec.build_brep()?;
        // 1 main dual-pitch roof + 2 * (2 cheek walls + 1 dormer roof) = 7 solids.
        assert_eq!(solids.len(), 7);
        for &sid in &solids {
            let rep = model.check_manifold_and_euler(sid)?;
            assert_eq!(rep.euler_characteristic, 2);
            assert_eq!(rep.genus, 0);
            assert!(rep.volume > 0.0);
        }

        let total_sloped = spec.sloped_area_m2();
        let main_only = DormerRoofSpec {
            id: "MAIN-ONLY".to_owned(),
            guid: ElementGuid::from_seed(b"dormer-main-only"),
            base_roof,
            secondary_pitch_deg: Some(32.0),
            dormers: Vec::new(),
        };
        assert!(total_sloped > main_only.sloped_area_m2());

        let cost_inputs = spec.to_cost_inputs(Some(NodeId(60)));
        assert_eq!(cost_inputs.len(), 3);
        let mut measured_sum = 0.0_f64;
        for item in &cost_inputs {
            let qty = measure_building(item, &MeasurementConfig::default())?;
            assert_eq!(qty.work_section, WorkSection::Roofing);
            assert_eq!(qty.unit, MeasureUnit::M2);
            measured_sum += qty.net_qty;
        }
        assert!((measured_sum - total_sloped).abs() < 1e-4);

        // Flat dormer on a Y-axis ridge roof.
        let mut flat_dormer_roof = spec.clone();
        flat_dormer_roof.base_roof.profile = RoofProfile::Gable {
            pitch_deg: 38.0,
            ridge_along_x: false,
        };
        flat_dormer_roof.secondary_pitch_deg = None;
        flat_dormer_roof.dormers = vec![DormerSpec {
            id: "DRM-FLAT".to_owned(),
            kind: DormerKind::Flat,
            center_along_ridge_m: 5.0,
            width_m: 2.4,
            sill_height_above_eave_m: 1.1,
            wall_height_m: 1.2,
            pitch_deg: 0.0,
            overhang_m: 0.2,
            cheek_wall_thickness_m: 0.15,
        }];
        let (flat_model, flat_solids) = flat_dormer_roof.build_brep()?;
        assert_eq!(flat_solids.len(), 4);
        for &sid in &flat_solids {
            let rep = flat_model.check_manifold_and_euler(sid)?;
            assert_eq!(rep.euler_characteristic, 2);
            assert_eq!(rep.genus, 0);
        }
        Ok(())
    }

    #[test]
    fn roof_hosted_skylight_reduces_volume_and_emits_cost_takeoff() -> Result<(), ArchError> {
        let base = make_roof("ROOF-SKY", RoofProfile::Flat { slope_rad: 0.0 });
        let (m_orig, s_orig) = base.build_brep()?;
        let orig_vol = m_orig.check_manifold_and_euler(s_orig[0])?.volume;

        let mut with_sky = base;
        with_sky.skylights.push(SkylightSpec {
            id: "SKY-01".to_owned(),
            guid: ElementGuid::from_seed(b"roof-sky-01"),
            center_xy_m: [5.0, 4.0],
            width_m: 2.0,
            length_m: 1.5,
            curb_height_m: 0.15,
            u_value_w_m2k: 1.3,
        });

        let (m_cut, s_cut) = with_sky.build_brep()?;
        let rep = m_cut.check_manifold_and_euler(s_cut[0])?;
        assert_eq!(rep.genus, 1);
        assert_eq!(rep.inner_loops, 2);
        let opening_vol = 2.0 * 1.5 * with_sky.thickness_m;
        assert!((rep.volume - (orig_vol - opening_vol)).abs() < 1e-9);
        assert!((with_sky.skylight_daylight_area_m2() - 3.0).abs() < 1e-12);

        let cost_inputs = with_sky.to_cost_inputs(Some(NodeId(70)));
        assert_eq!(cost_inputs.len(), 2);

        let roof_qty = measure_building(&cost_inputs[0], &MeasurementConfig::default())?;
        assert_eq!(roof_qty.work_section, WorkSection::Roofing);
        assert_eq!(roof_qty.unit, MeasureUnit::M2);
        assert!((roof_qty.gross_qty - 99.0).abs() < 1e-9);
        assert!((roof_qty.deducted_qty - 3.0).abs() < 1e-9);
        assert!((roof_qty.net_qty - 96.0).abs() < 1e-9);

        let sky_qty = measure_building(&cost_inputs[1], &MeasurementConfig::default())?;
        assert_eq!(sky_qty.work_section, WorkSection::Glazing);
        assert_eq!(sky_qty.unit, MeasureUnit::M2);
        assert!((sky_qty.net_qty - 3.0).abs() < 1e-9);
        Ok(())
    }
}
