//! Parametric gable, sloped-parapet, and stepped architectural walls on exact rational B-Rep
//! solids with hosted openings and quantity takeoff.

use aecr_cost::{ElementInput, ElementKind, WallTakeoff, WorkSection};
use aecr_pig::{ElementGuid, NodeId};
use cadr::brep::BrepModel;
use cadr::predicates::ExactRational;
use serde::{Deserialize, Serialize};

use crate::error::ArchError;
use crate::geom::{ExactPoint3, make_planar_polyhedron_exact, subtract_cutters};
use crate::opening::OpeningSpec;
use crate::wall::{BuiltWall, WallAssembly, build_opening_cutters, validate_openings_overlap};

const BOUND_TOL: f64 = 1e-12;
const PROFILE_TOL: f64 = 1e-9;
const MIN_WALL_LEN_M: f64 = 1e-6;

/// Parametric specification of a straight wall with a piecewise-linear top elevation profile.
///
/// Supports symmetric or asymmetric gable peaks, sloped parapets, and stepped wall tops.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GableWallSpec {
    /// Human-readable gable wall identifier (for example, `"WALL-GABLE-01"`).
    pub id: String,
    /// Persistent 22-character buildingSMART IFC GlobalId.
    pub guid: ElementGuid,
    /// Centerline start point `[x, y]` in plan meters (`m`).
    pub start: [f64; 2],
    /// Centerline end point `[x, y]` in plan meters (`m`).
    pub end: [f64; 2],
    /// Wall base elevation in world meters (`m`).
    pub base_elevation_m: f64,
    /// Sorted `[s_along_m, height_above_base_m]` vertices defining the top elevation profile.
    pub top_profile: Vec<[f64; 2]>,
    /// Multi-layer material build-up defining total wall thickness.
    pub assembly: WallAssembly,
    /// Hosted door and window openings subtracted from the wall solid.
    pub openings: Vec<OpeningSpec>,
    /// Governing building work section for wall area measurement.
    pub work_section: WorkSection,
    /// Schedule rate code referencing the active rate book.
    pub rate_code: String,
}

impl GableWallSpec {
    /// Constructs a symmetric gable wall peaking at mid-span from `[start, end]`.
    #[allow(clippy::too_many_arguments)]
    pub fn symmetric_gable(
        id: impl Into<String>,
        guid: ElementGuid,
        start: [f64; 2],
        end: [f64; 2],
        base_elevation_m: f64,
        eave_height_m: f64,
        peak_height_m: f64,
        assembly: WallAssembly,
        work_section: WorkSection,
        rate_code: impl Into<String>,
    ) -> Self {
        let len = (end[0] - start[0]).hypot(end[1] - start[1]);
        Self {
            id: id.into(),
            guid,
            start,
            end,
            base_elevation_m,
            top_profile: vec![
                [0.0, eave_height_m],
                [0.5 * len, peak_height_m],
                [len, eave_height_m],
            ],
            assembly,
            openings: Vec::new(),
            work_section,
            rate_code: rate_code.into(),
        }
    }

    /// Returns the horizontal centerline length of the wall in meters (`m`).
    pub fn length_m(&self) -> f64 {
        (self.end[0] - self.start[0]).hypot(self.end[1] - self.start[1])
    }

    /// Computes the gross vertical elevation area (`m^2`) by trapezoidal integration of
    /// `top_profile`.
    pub fn elevation_area_m2(&self) -> f64 {
        if self.top_profile.len() < 2 {
            return 0.0;
        }
        let mut area = 0.0_f64;
        for w in self.top_profile.windows(2) {
            let ds = w[1][0] - w[0][0];
            let avg_h = 0.5 * (w[0][1] + w[1][1]);
            let term = ds * avg_h;
            if term.is_finite() && ds >= 0.0 {
                area += term;
            }
        }
        area.max(0.0)
    }

    /// Validates wall centerline, top profile vertices, layer assembly, and hosted openings.
    pub fn validate(&self) -> Result<(), ArchError> {
        if self.id.trim().is_empty() {
            return Err(ArchError::InvalidDimensions(
                "gable wall id must not be empty".to_owned(),
            ));
        }
        if !self.start[0].is_finite()
            || !self.start[1].is_finite()
            || !self.end[0].is_finite()
            || !self.end[1].is_finite()
            || !self.base_elevation_m.is_finite()
        {
            return Err(ArchError::InvalidDimensions(format!(
                "gable wall '{}' has non-finite coordinates or base elevation",
                self.id
            )));
        }

        let len = self.length_m();
        if !len.is_finite() || len <= MIN_WALL_LEN_M {
            return Err(ArchError::InvalidDimensions(format!(
                "gable wall '{}' length must be finite and > {MIN_WALL_LEN_M} m (got {len})",
                self.id
            )));
        }

        self.assembly.validate()?;
        self.validate_top_profile(len)?;

        let max_h = self
            .top_profile
            .iter()
            .map(|p| p[1])
            .fold(0.0_f64, f64::max);

        for opening in &self.openings {
            if !opening.host_wall_id.is_empty() && opening.host_wall_id != self.id {
                return Err(ArchError::OpeningOutOfWallBounds {
                    opening_id: opening.id.clone(),
                    wall_id: self.id.clone(),
                });
            }
            opening.validate_in_wall(len, max_h)?;

            let s0 = opening.offset_along_m;
            let s1 = opening.offset_along_m + opening.width_m;
            let min_top_h = self.min_height_over_span(s0, s1);
            if opening.head_m > min_top_h + BOUND_TOL {
                return Err(ArchError::OpeningOutOfWallBounds {
                    opening_id: opening.id.clone(),
                    wall_id: self.id.clone(),
                });
            }
        }

        validate_openings_overlap(&self.openings)?;
        Ok(())
    }

    /// Builds the exact rational B-Rep solid for this wall with all hosted openings subtracted,
    /// checking manifoldness and Euler-Poincare invariants.
    pub fn build_brep(&self) -> Result<BuiltWall, ArchError> {
        self.validate()?;
        let len = self.length_m();
        let dx = self.end[0] - self.start[0];
        let dy = self.end[1] - self.start[1];
        let ux = dx / len;
        let uy = dy / len;
        let nx = -uy;
        let ny = ux;
        let thickness = self.assembly.total_thickness_m();
        let half_t = 0.5 * thickness;

        let profile = simplified_profile(&self.top_profile, len);
        let m = profile.len();

        let l0 = [self.start[0] - half_t * nx, self.start[1] - half_t * ny];
        let l1 = [self.end[0] - half_t * nx, self.end[1] - half_t * ny];
        let r0 = [self.start[0] + half_t * nx, self.start[1] + half_t * ny];

        let l0_ex = [
            ExactRational::from_f64(l0[0])?,
            ExactRational::from_f64(l0[1])?,
        ];
        let l1_ex = [
            ExactRational::from_f64(l1[0])?,
            ExactRational::from_f64(l1[1])?,
        ];
        let r0_ex = [
            ExactRational::from_f64(r0[0])?,
            ExactRational::from_f64(r0[1])?,
        ];
        let d_ex = [&l1_ex[0] - &l0_ex[0], &l1_ex[1] - &l0_ex[1]];
        let r1_ex = [&r0_ex[0] + &d_ex[0], &r0_ex[1] + &d_ex[1]];
        let z_base_ex = ExactRational::from_f64(self.base_elevation_m)?;

        // Vertex layout:
        // 0: L_bot_start, 1: L_bot_end, 2: R_bot_end, 3: R_bot_start,
        // 4..4+m: L_top[0..m], 4+m..4+2m: R_top[0..m].
        let mut verts_ex: Vec<ExactPoint3> = Vec::with_capacity(4 + 2 * m);
        verts_ex.push([l0_ex[0].clone(), l0_ex[1].clone(), z_base_ex.clone()]);
        verts_ex.push([l1_ex[0].clone(), l1_ex[1].clone(), z_base_ex.clone()]);
        verts_ex.push([r1_ex[0].clone(), r1_ex[1].clone(), z_base_ex.clone()]);
        verts_ex.push([r0_ex[0].clone(), r0_ex[1].clone(), z_base_ex]);

        let mut l_top_xy = Vec::with_capacity(m);
        let mut r_top_xy = Vec::with_capacity(m);
        let mut z_top_ex = Vec::with_capacity(m);
        for (idx, &[s, h]) in profile.iter().enumerate() {
            let (lx, ly, rx, ry) = if idx == 0 {
                (
                    l0_ex[0].clone(),
                    l0_ex[1].clone(),
                    r0_ex[0].clone(),
                    r0_ex[1].clone(),
                )
            } else if idx + 1 == m {
                (
                    l1_ex[0].clone(),
                    l1_ex[1].clone(),
                    r1_ex[0].clone(),
                    r1_ex[1].clone(),
                )
            } else {
                let t_ex = ExactRational::from_f64(s / len)?;
                (
                    &l0_ex[0] + &(&t_ex * &d_ex[0]),
                    &l0_ex[1] + &(&t_ex * &d_ex[1]),
                    &r0_ex[0] + &(&t_ex * &d_ex[0]),
                    &r0_ex[1] + &(&t_ex * &d_ex[1]),
                )
            };
            l_top_xy.push([lx, ly]);
            r_top_xy.push([rx, ry]);
            z_top_ex.push(ExactRational::from_f64(self.base_elevation_m + h)?);
        }

        for ([lx, ly], z) in l_top_xy.into_iter().zip(&z_top_ex) {
            verts_ex.push([lx, ly, z.clone()]);
        }
        for ([rx, ry], z) in r_top_xy.into_iter().zip(z_top_ex) {
            verts_ex.push([rx, ry, z]);
        }

        let mut face_rings = Vec::with_capacity(4 + m);
        // Bottom face (outward -Z).
        face_rings.push(vec![0, 3, 2, 1]);

        // Front face on -normal side.
        let mut front = Vec::with_capacity(2 + m);
        front.push(0);
        front.push(1);
        for i in (0..m).rev() {
            front.push(4 + i);
        }
        face_rings.push(front);

        // Back face on +normal side.
        let mut back = Vec::with_capacity(2 + m);
        back.push(2);
        back.push(3);
        for i in 0..m {
            back.push(4 + m + i);
        }
        face_rings.push(back);

        // Start and end vertical cap faces.
        face_rings.push(vec![3, 0, 4, 4 + m]);
        face_rings.push(vec![1, 2, 4 + 2 * m - 1, 4 + m - 1]);

        // Top sloped/stepped faces along each top_profile segment.
        for i in 0..(m - 1) {
            face_rings.push(vec![4 + i, 4 + i + 1, 4 + m + i + 1, 4 + m + i]);
        }

        let mut base_model = BrepModel::new();
        let base_solid = make_planar_polyhedron_exact(&mut base_model, &verts_ex, &face_rings)?;

        let active_refs: Vec<&OpeningSpec> = self.openings.iter().collect();
        let cutters = build_opening_cutters(
            self.start,
            self.end,
            self.base_elevation_m,
            thickness,
            &active_refs,
        )?;
        let (model, solid, histories) = subtract_cutters(base_model, base_solid, &cutters)?;
        let report = model.check_manifold_and_euler(solid)?;

        Ok(BuiltWall {
            model,
            solid,
            report,
            histories,
        })
    }

    /// Emits building [`ElementInput`] entries for the gable wall elevation area (with opening
    /// cutouts) and each hosted door or window fitting.
    pub fn to_cost_inputs(&self, node_id: Option<NodeId>) -> Vec<ElementInput> {
        let len = self.length_m();
        let area = self.elevation_area_m2();
        let avg_height_m = if len > 0.0 { area / len } else { 0.0 };
        let cutouts = self
            .openings
            .iter()
            .map(OpeningSpec::to_opening_cutout)
            .collect();

        let mut inputs = Vec::with_capacity(1 + self.openings.len());
        inputs.push(ElementInput {
            element_id: self.id.clone(),
            node_id,
            global_id: Some(self.guid.clone()),
            rate_code: self.rate_code.clone(),
            description: String::new(),
            kind: ElementKind::Wall(WallTakeoff {
                work_section: self.work_section,
                length_m: len,
                height_m: avg_height_m,
                thickness_m: self.assembly.total_thickness_m(),
                openings: cutouts,
            }),
        });

        for opening in &self.openings {
            inputs.push(opening.to_cost_fitting(node_id));
        }
        inputs
    }

    fn validate_top_profile(&self, len: f64) -> Result<(), ArchError> {
        if self.top_profile.len() < 2 {
            return Err(ArchError::InvalidDimensions(format!(
                "gable wall '{}' top_profile requires at least 2 vertices",
                self.id
            )));
        }

        for (idx, &[s, h]) in self.top_profile.iter().enumerate() {
            if !s.is_finite()
                || !h.is_finite()
                || h <= 0.0
                || s < -PROFILE_TOL
                || s > len + PROFILE_TOL
            {
                return Err(ArchError::InvalidDimensions(format!(
                    "gable wall '{}' top_profile[{idx}] = [{s}, {h}] is invalid for length {len}",
                    self.id
                )));
            }
            if !(self.base_elevation_m + h).is_finite() {
                return Err(ArchError::InvalidDimensions(format!(
                    "gable wall '{}' top elevation overflows finite f64",
                    self.id
                )));
            }
        }

        let first_s = self.top_profile[0][0];
        let last_s = self.top_profile[self.top_profile.len() - 1][0];
        if first_s.abs() > PROFILE_TOL || (last_s - len).abs() > PROFILE_TOL {
            return Err(ArchError::InvalidDimensions(format!(
                "gable wall '{}' top_profile must span [0.0, {len}], got [{first_s}, {last_s}]",
                self.id
            )));
        }

        let mut prev_vertical = false;
        for (idx, w) in self.top_profile.windows(2).enumerate() {
            let ds = w[1][0] - w[0][0];
            let dh = (w[1][1] - w[0][1]).abs();
            if ds < -PROFILE_TOL {
                return Err(ArchError::InvalidDimensions(format!(
                    "gable wall '{}' top_profile must be sorted along wall length at index {idx}",
                    self.id
                )));
            }
            if ds <= PROFILE_TOL && dh <= PROFILE_TOL {
                return Err(ArchError::InvalidDimensions(format!(
                    "gable wall '{}' top_profile contains duplicate vertex at index {idx}",
                    self.id
                )));
            }
            let is_vertical = ds <= PROFILE_TOL;
            if is_vertical && (idx == 0 || idx + 2 == self.top_profile.len()) {
                return Err(ArchError::InvalidDimensions(format!(
                    "gable wall '{}' top_profile must not step vertically at wall ends",
                    self.id
                )));
            }
            if is_vertical && prev_vertical {
                return Err(ArchError::InvalidDimensions(format!(
                    "gable wall '{}' top_profile has consecutive vertical steps at index {idx}",
                    self.id
                )));
            }
            prev_vertical = is_vertical;
        }
        Ok(())
    }

    fn min_height_over_span(&self, s0: f64, s1: f64) -> f64 {
        let mut min_h = f64::INFINITY;
        for w in self.top_profile.windows(2) {
            let a_s = w[0][0];
            let a_h = w[0][1];
            let b_s = w[1][0];
            let b_h = w[1][1];
            let ds = b_s - a_s;
            if ds <= PROFILE_TOL {
                continue;
            }
            if b_s <= s0 + PROFILE_TOL || a_s >= s1 - PROFILE_TOL {
                continue;
            }
            let u0 = s0.max(a_s);
            let u1 = s1.min(b_s);
            let t0 = ((u0 - a_s) / ds).clamp(0.0, 1.0);
            let t1 = ((u1 - a_s) / ds).clamp(0.0, 1.0);
            let h0 = a_h + t0 * (b_h - a_h);
            let h1 = a_h + t1 * (b_h - a_h);
            min_h = min_h.min(h0).min(h1);
        }
        min_h
    }
}

fn simplified_profile(raw: &[[f64; 2]], len: f64) -> Vec<[f64; 2]> {
    let mut snapped: Vec<[f64; 2]> = raw.to_vec();
    if let Some(first) = snapped.first_mut() {
        first[0] = 0.0;
    }
    if let Some(last) = snapped.last_mut() {
        last[0] = len;
    }
    let mut out: Vec<[f64; 2]> = Vec::with_capacity(snapped.len());
    for pt in snapped {
        while out.len() >= 2 {
            let a = out[out.len() - 2];
            let b = out[out.len() - 1];
            let cross = (b[0] - a[0]) * (pt[1] - a[1]) - (b[1] - a[1]) * (pt[0] - a[0]);
            let dot = (b[0] - a[0]) * (pt[0] - b[0]) + (b[1] - a[1]) * (pt[1] - b[1]);
            if cross.abs() <= 1e-12 && dot > 0.0 {
                let _ = out.pop();
            } else {
                break;
            }
        }
        out.push(pt);
    }
    out
}

#[cfg(test)]
mod tests {
    use aecr_cost::{BoqCompiler, RateBook, RegionCode, WorkSection};
    use aecr_pig::{ElementGuid, NodeId};

    use super::GableWallSpec;
    use crate::error::ArchError;
    use crate::opening::{DoorSwing, OpeningKind, OpeningSpec};
    use crate::wall::{LayerFunction, WallAssembly, WallLayer};

    fn brick_assembly() -> WallAssembly {
        WallAssembly {
            name: "200mm Brick Wall".to_owned(),
            layers: vec![WallLayer::new(
                "Clay Brick",
                LayerFunction::Core,
                0.20,
                "Brick",
            )],
        }
    }

    #[test]
    fn symmetric_gable_area_brep_and_opening_subtraction() -> Result<(), ArchError> {
        let mut wall = GableWallSpec::symmetric_gable(
            "GABLE-01",
            ElementGuid::from_seed(b"gable-wall-01"),
            [0.0, 0.0],
            [6.0, 0.0],
            0.0,
            3.0,
            5.0,
            brick_assembly(),
            WorkSection::BrickworkAndBlockwork,
            "ISO-BRK-115",
        );

        // Trapezoidal area: 2 * (3.0 * 0.5 * (3.0 + 5.0)) = 24.0 m2.
        assert!((wall.elevation_area_m2() - 24.0).abs() < 1e-12);

        let door = OpeningSpec {
            id: "G-DR-01".to_owned(),
            guid: ElementGuid::from_seed(b"gable-door-01"),
            host_wall_id: "GABLE-01".to_owned(),
            kind: OpeningKind::Door {
                swing: DoorSwing::LeftIn,
                is_main_entrance: true,
                leaf_clear_width_mm: 920.0,
            },
            offset_along_m: 2.5,
            width_m: 1.0,
            sill_m: 0.0,
            head_m: 2.2,
            frame_depth_m: 0.20,
            rate_code: "ISO-DOOR-TIMBER".to_owned(),
            phase: None,
        };
        wall.openings.push(door);

        let built = wall.build_brep()?;
        let rep = built.model.check_manifold_and_euler(built.solid)?;
        assert_eq!(rep.genus, 0);
        assert_eq!(built.histories.len(), 1);
        let expected_vol = (24.0 - 1.0 * 2.2) * 0.20;
        assert!((rep.volume - expected_vol).abs() < 1e-9);

        // Window extending above the sloped gable eave must fail bounds validation.
        let mut bad_wall = wall.clone();
        bad_wall.openings.push(OpeningSpec {
            id: "G-WIN-OOB".to_owned(),
            guid: ElementGuid::from_seed(b"gable-win-oob"),
            host_wall_id: "GABLE-01".to_owned(),
            kind: OpeningKind::Window {
                glazing_ratio: 0.85,
                openable_vent_ratio: 0.50,
            },
            offset_along_m: 0.2,
            width_m: 1.0,
            sill_m: 1.0,
            head_m: 3.5,
            frame_depth_m: 0.10,
            rate_code: "ISO-WIN-ALUM".to_owned(),
            phase: None,
        });
        assert!(matches!(
            bad_wall.validate(),
            Err(ArchError::OpeningOutOfWallBounds { .. })
        ));

        let book = RateBook::builtin_pack("iso/generic")?;
        let compiler = BoqCompiler::new(book, RegionCode::default_region());
        let boq = compiler.compile("Gable Wall", &wall.to_cost_inputs(Some(NodeId(15))))?;
        let wall_line = boq
            .lines
            .iter()
            .find(|l| l.rate_code == "ISO-BRK-115")
            .ok_or_else(|| ArchError::InvalidDimensions("missing gable wall line".to_owned()))?;
        assert!((wall_line.gross_qty - 24.0).abs() < 1e-9);
        assert!((wall_line.net_qty - 21.8).abs() < 1e-9);
        Ok(())
    }

    #[test]
    fn rotated_sloped_and_stepped_gable_walls_satisfy_euler() -> Result<(), ArchError> {
        let mut rotated = GableWallSpec::symmetric_gable(
            "GABLE-ROT",
            ElementGuid::from_seed(b"gable-rot"),
            [1.0, 2.0],
            [4.0, 6.0], // length = 5.0 m
            0.5,
            3.0,
            4.5,
            brick_assembly(),
            WorkSection::BrickworkAndBlockwork,
            "ISO-BRK-115",
        );
        rotated.openings.push(OpeningSpec {
            id: "ROT-WIN".to_owned(),
            guid: ElementGuid::from_seed(b"gable-rot-win"),
            host_wall_id: "GABLE-ROT".to_owned(),
            kind: OpeningKind::Window {
                glazing_ratio: 0.80,
                openable_vent_ratio: 0.40,
            },
            offset_along_m: 1.75,
            width_m: 1.5,
            sill_m: 0.9,
            head_m: 2.1,
            frame_depth_m: 0.10,
            rate_code: "ISO-WIN-ALUM".to_owned(),
            phase: None,
        });
        let built_rot = rotated.build_brep()?;
        let rep_rot = built_rot.model.check_manifold_and_euler(built_rot.solid)?;
        assert_eq!(rep_rot.genus, 1);
        assert_eq!(rep_rot.inner_loops, 2);
        let expected_rot_vol = (rotated.elevation_area_m2() - 1.5 * 1.2) * 0.20;
        assert!((rep_rot.volume - expected_rot_vol).abs() < 1e-9);

        // Stepped wall profile: [0, 3.0] -> [3.0, 3.0] -> [3.0, 4.2] -> [6.0, 4.2].
        let stepped = GableWallSpec {
            id: "STEPPED-01".to_owned(),
            guid: ElementGuid::from_seed(b"stepped-wall"),
            start: [0.0, 0.0],
            end: [6.0, 0.0],
            base_elevation_m: 0.0,
            top_profile: vec![[0.0, 3.0], [3.0, 3.0], [3.0, 4.2], [6.0, 4.2]],
            assembly: brick_assembly(),
            openings: Vec::new(),
            work_section: WorkSection::BrickworkAndBlockwork,
            rate_code: "ISO-BRK-115".to_owned(),
        };
        assert!((stepped.elevation_area_m2() - 21.6).abs() < 1e-12);
        let built_step = stepped.build_brep()?;
        let rep_step = built_step
            .model
            .check_manifold_and_euler(built_step.solid)?;
        assert_eq!(rep_step.euler_characteristic, 2);
        assert!((rep_step.volume - 21.6 * 0.20).abs() < 1e-9);
        Ok(())
    }
}
