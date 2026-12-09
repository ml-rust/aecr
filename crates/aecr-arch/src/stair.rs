//! Stepped staircase flights, landings, radial winder stairs, exact B-Rep builders, and
//! international stair geometry checks.

use std::f64::consts::{FRAC_PI_2, PI};

use aecr_codes::{
    ClauseCitation, CodeError, ComplianceFinding, PurposeGroup, Severity, StatutoryRulePack,
};
use aecr_pig::{ElementGuid, NodeId};
use cadr::brep::{BrepModel, SolidId};
use serde::{Deserialize, Serialize};

use crate::error::ArchError;
use crate::geom::{make_planar_polyhedron, make_prism_at};

const EPS: f64 = 1e-9;
const MM_TO_M: f64 = 0.001;

const MAX_RISER_MM: f64 = 180.0;
const MIN_GOING_MM: f64 = 255.0;
const MIN_2R_PLUS_G_MM: f64 = 550.0;
const MAX_2R_PLUS_G_MM: f64 = 700.0;
const MIN_RISERS_PER_FLIGHT: u32 = 2;
const MAX_RISERS_PER_FLIGHT: u32 = 16;
const MAX_PITCH_DEG: f64 = 42.0;

const ACCESSIBLE_MAX_RISER_MM: f64 = 150.0;
const ACCESSIBLE_MIN_GOING_MM: f64 = 300.0;
const ACCESSIBLE_MAX_NOSING_MM: f64 = 25.0;
const ACCESSIBLE_MIN_LANDING_MM: f64 = 1200.0;
const WINDER_MIN_INNER_GOING_MM: f64 = 50.0;

/// Horizontal intermediate or terminal staircase landing slab.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StairLanding {
    /// Human-readable landing identifier (for example, `"LND-MID"`).
    pub id: String,
    /// Origin corner `[x, y, z_top]` at the landing walking surface in world meters (`m`).
    pub origin: [f64; 3],
    /// Horizontal travel direction `[dx, dy]` along `length_mm`.
    pub direction: [f64; 2],
    /// Clear unobstructed landing length along travel direction in millimeters (`mm`).
    pub length_mm: f64,
    /// Landing clear width perpendicular to travel direction in millimeters (`mm`).
    pub width_mm: f64,
    /// Structural slab thickness extending downward from `origin[2]` in millimeters (`mm`).
    pub thickness_mm: f64,
}

impl StairLanding {
    /// Validates finite positive landing dimensions and direction vector.
    pub fn validate(&self) -> Result<(), ArchError> {
        if self.id.trim().is_empty() {
            return Err(ArchError::InvalidStairGeometry(
                "landing id must not be empty".to_owned(),
            ));
        }
        if !self.origin.iter().all(|v| v.is_finite())
            || !self.direction[0].is_finite()
            || !self.direction[1].is_finite()
            || !self.length_mm.is_finite()
            || self.length_mm <= 0.0
            || !self.width_mm.is_finite()
            || self.width_mm <= 0.0
            || !self.thickness_mm.is_finite()
            || self.thickness_mm <= 0.0
        {
            return Err(ArchError::InvalidStairGeometry(format!(
                "landing '{}' has non-finite or non-positive geometry",
                self.id
            )));
        }
        let dir_len = self.direction[0].hypot(self.direction[1]);
        if !dir_len.is_finite() || dir_len <= 1e-9 {
            return Err(ArchError::InvalidStairGeometry(format!(
                "landing '{}' direction vector must be non-zero",
                self.id
            )));
        }
        Ok(())
    }
}

/// Sloped stepped staircase flight between floor and landing levels.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StairFlight {
    /// Human-readable flight identifier (for example, `"FLT-01"`).
    pub id: String,
    /// Bottom tread start point `[x, y, z_base]` in world meters (`m`).
    pub origin: [f64; 3],
    /// Horizontal run direction `[dx, dy]` in plan.
    pub direction: [f64; 2],
    /// Number of vertical risers in this flight.
    pub riser_count: u32,
    /// Individual riser height in millimeters (`mm`).
    pub riser_height_mm: f64,
    /// Individual tread going depth in millimeters (`mm`).
    pub tread_going_mm: f64,
    /// Clear unobstructed flight width between walls or handrails in millimeters (`mm`).
    pub clear_width_mm: f64,
    /// Structural waist thickness measured normal to the pitch soffit in millimeters (`mm`).
    pub waist_thickness_mm: f64,
    /// Tread nosing projection in millimeters (`mm`).
    pub nosing_mm: f64,
}

impl StairFlight {
    /// Returns the pitch angle of the flight in degrees (`atan2(riser, going)`).
    pub fn pitch_deg(&self) -> f64 {
        self.riser_height_mm.atan2(self.tread_going_mm).to_degrees()
    }

    /// Returns the total vertical rise of the flight in meters (`m`).
    pub fn total_rise_m(&self) -> f64 {
        f64::from(self.riser_count) * self.riser_height_mm * MM_TO_M
    }

    /// Returns the horizontal run length across `riser_count` treads in meters (`m`).
    pub fn total_run_m(&self) -> f64 {
        f64::from(self.riser_count) * self.tread_going_mm * MM_TO_M
    }

    /// Validates finite positive flight geometry and non-zero run direction.
    pub fn validate(&self) -> Result<(), ArchError> {
        if self.id.trim().is_empty() {
            return Err(ArchError::InvalidStairGeometry(
                "flight id must not be empty".to_owned(),
            ));
        }
        if self.riser_count == 0 {
            return Err(ArchError::InvalidStairGeometry(format!(
                "flight '{}' riser_count must be >= 1",
                self.id
            )));
        }
        if !self.origin.iter().all(|v| v.is_finite())
            || !self.direction[0].is_finite()
            || !self.direction[1].is_finite()
            || !self.riser_height_mm.is_finite()
            || self.riser_height_mm <= 0.0
            || !self.tread_going_mm.is_finite()
            || self.tread_going_mm <= 0.0
            || !self.clear_width_mm.is_finite()
            || self.clear_width_mm <= 0.0
            || !self.waist_thickness_mm.is_finite()
            || self.waist_thickness_mm <= 0.0
            || !self.nosing_mm.is_finite()
            || self.nosing_mm < 0.0
        {
            return Err(ArchError::InvalidStairGeometry(format!(
                "flight '{}' has non-finite or invalid dimensions",
                self.id
            )));
        }
        let dir_len = self.direction[0].hypot(self.direction[1]);
        if !dir_len.is_finite() || dir_len <= 1e-9 {
            return Err(ArchError::InvalidStairGeometry(format!(
                "flight '{}' direction vector must be non-zero",
                self.id
            )));
        }
        Ok(())
    }
}

/// Complete multi-flight staircase specification with stair geometry and accessibility metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StairSpec {
    /// Human-readable staircase identifier (for example, `"STAIR-CORE-01"`).
    pub id: String,
    /// Persistent 22-character buildingSMART IFC GlobalId.
    pub guid: ElementGuid,
    /// Ordered staircase flights.
    pub flights: Vec<StairFlight>,
    /// Intermediate and terminal staircase landings.
    pub landings: Vec<StairLanding>,
    /// `true` when the stair serves an accessible route subject to ISO 21542 accessibility rules.
    pub is_accessible_route: bool,
    /// `true` when risers are solid/closed (no open-riser gaps).
    pub has_closed_risers: bool,
    /// `true` when continuous handrails are provided on both sides.
    pub has_handrails_both_sides: bool,
}

impl StairSpec {
    /// Validates staircase identifier, flights, and landings.
    pub fn validate(&self) -> Result<(), ArchError> {
        if self.id.trim().is_empty() {
            return Err(ArchError::InvalidStairGeometry(
                "stair id must not be empty".to_owned(),
            ));
        }
        if self.flights.is_empty() {
            return Err(ArchError::InvalidStairGeometry(format!(
                "stair '{}' must contain at least one flight",
                self.id
            )));
        }
        for flight in &self.flights {
            flight.validate()?;
        }
        for landing in &self.landings {
            landing.validate()?;
        }
        Ok(())
    }

    /// Builds watertight stepped flight solids and landing slab solids in one [`BrepModel`],
    /// verifying every solid via `check_manifold_and_euler`.
    pub fn build_brep(&self) -> Result<(BrepModel, Vec<SolidId>), ArchError> {
        self.validate()?;
        let mut model = BrepModel::new();
        let mut solids = Vec::with_capacity(self.flights.len() + self.landings.len());

        for flight in &self.flights {
            let sid = build_flight_solid(&mut model, flight)?;
            let _ = model.check_manifold_and_euler(sid)?;
            solids.push(sid);
        }

        for landing in &self.landings {
            let sid = build_landing_solid(&mut model, landing)?;
            let _ = model.check_manifold_and_euler(sid)?;
            solids.push(sid);
        }

        Ok((model, solids))
    }

    /// Evaluates staircase clear width against `pack`, baseline stair geometry limits, and
    /// accessible stair geometry checks (when `is_accessible_route` is `true`).
    pub fn check_compliance(
        &self,
        purpose_group: PurposeGroup,
        pack: &StatutoryRulePack,
        node_id: Option<NodeId>,
    ) -> Result<Vec<ComplianceFinding>, ArchError> {
        self.validate()?;
        pack.validate()?;

        let stair_rule = pack
            .fire_safety
            .staircases
            .get(&purpose_group)
            .ok_or_else(|| {
                CodeError::RuleEvalError(format!(
                    "missing staircase clear width rule for {purpose_group:?}"
                ))
            })?;

        let (width_cite, stair_cite, accessible_cite) = build_stair_citations(pack);

        let mut findings = Vec::new();
        let mut max_flight_width_mm = 0.0_f64;

        let ctx = StairCheckCtx {
            width_cite: &width_cite,
            stair_cite: &stair_cite,
            accessible_cite: &accessible_cite,
            node_id,
            guid: &self.guid,
        };

        for flight in &self.flights {
            max_flight_width_mm = max_flight_width_mm.max(flight.clear_width_mm);
            evaluate_flight_compliance(
                flight,
                stair_rule.min_clear_width_mm,
                self.is_accessible_route,
                &ctx,
                &mut findings,
            );
        }

        for landing in &self.landings {
            evaluate_landing_compliance(
                landing,
                max_flight_width_mm,
                self.is_accessible_route,
                &ctx,
                &mut findings,
            );
        }

        if self.is_accessible_route {
            evaluate_accessible_stair_flags(
                &self.id,
                self.has_closed_risers,
                self.has_handrails_both_sides,
                &ctx,
                &mut findings,
            );
        }

        Ok(findings)
    }
}

/// Turn angle and handedness for a [`WinderStairSpec`] radial winder zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WinderTurnKind {
    /// Quarter-turn (90 degree) radial winder turning clockwise or counter-clockwise in plan.
    LTurn90 {
        /// `true` for a clockwise turn in plan; `false` for counter-clockwise.
        clockwise: bool,
    },
    /// Half-turn (180 degree) radial winder turning clockwise or counter-clockwise in plan.
    UTurn180 {
        /// `true` for a clockwise U-turn in plan; `false` for counter-clockwise.
        clockwise: bool,
    },
}

/// Parametric specification of a winder staircase with straight entry/exit flights and radial
/// pie-slice winder steps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WinderStairSpec {
    /// Human-readable winder staircase identifier (for example, `"STAIR-WINDER-01"`).
    pub id: String,
    /// Persistent 22-character buildingSMART IFC GlobalId.
    pub guid: ElementGuid,
    /// Bottom entry tread start point `[x, y, z_base]` in world meters (`m`).
    pub origin: [f64; 3],
    /// Horizontal entry run direction `[dx, dy]` in plan.
    pub entry_direction: [f64; 2],
    /// Turn angle (90 deg L-turn or 180 deg U-turn) and handedness.
    pub turn: WinderTurnKind,
    /// Clear unobstructed stair width in millimeters (`mm`).
    pub clear_width_mm: f64,
    /// Number of vertical risers in the straight entry flight before the winder turn.
    pub entry_flight_risers: u32,
    /// Number of radial winder risers across the turn angle.
    pub winder_risers: u32,
    /// Number of vertical risers in the straight exit flight after the winder turn.
    pub exit_flight_risers: u32,
    /// Individual riser height across all steps in millimeters (`mm`).
    pub riser_height_mm: f64,
    /// Individual tread going depth for straight flights in millimeters (`mm`).
    pub tread_going_mm: f64,
    /// Structural waist/slab thickness in millimeters (`mm`).
    pub waist_thickness_mm: f64,
    /// Designed minimum winder tread going at the inner turn edge in millimeters (`mm`).
    pub min_inner_tread_going_mm: f64,
    /// `true` when the stair serves an accessible route (winders are prohibited on accessible routes).
    pub is_accessible_route: bool,
    /// `true` when risers are solid/closed (no open-riser gaps).
    pub has_closed_risers: bool,
    /// `true` when continuous handrails are provided on both sides.
    pub has_handrails_both_sides: bool,
}

impl WinderStairSpec {
    /// Returns the straight pitch angle of the entry/exit flights in degrees.
    pub fn pitch_deg(&self) -> f64 {
        self.riser_height_mm.atan2(self.tread_going_mm).to_degrees()
    }

    /// Returns the total vertical rise across entry, winder, and exit risers in meters (`m`).
    pub fn total_rise_m(&self) -> f64 {
        let total = self.entry_flight_risers + self.winder_risers + self.exit_flight_risers;
        f64::from(total) * self.riser_height_mm * MM_TO_M
    }

    /// Validates winder stair dimensions, entry direction, and radial step counts.
    pub fn validate(&self) -> Result<(), ArchError> {
        if self.id.trim().is_empty() {
            return Err(ArchError::InvalidStairGeometry(
                "winder stair id must not be empty".to_owned(),
            ));
        }
        if !self.origin.iter().all(|v| v.is_finite())
            || !self.entry_direction[0].is_finite()
            || !self.entry_direction[1].is_finite()
            || !self.clear_width_mm.is_finite()
            || self.clear_width_mm <= 0.0
            || !self.riser_height_mm.is_finite()
            || self.riser_height_mm <= 0.0
            || !self.tread_going_mm.is_finite()
            || self.tread_going_mm <= 0.0
            || !self.waist_thickness_mm.is_finite()
            || self.waist_thickness_mm <= 0.0
            || !self.min_inner_tread_going_mm.is_finite()
            || self.min_inner_tread_going_mm < 0.0
        {
            return Err(ArchError::InvalidStairGeometry(format!(
                "winder stair '{}' has non-finite or invalid dimensions",
                self.id
            )));
        }
        let dir_len = self.entry_direction[0].hypot(self.entry_direction[1]);
        if !dir_len.is_finite() || dir_len <= 1e-9 {
            return Err(ArchError::InvalidStairGeometry(format!(
                "winder stair '{}' entry_direction must be non-zero",
                self.id
            )));
        }
        let min_winders = match self.turn {
            WinderTurnKind::LTurn90 { .. } => 1,
            WinderTurnKind::UTurn180 { .. } => 2,
        };
        if self.winder_risers < min_winders {
            return Err(ArchError::InvalidStairGeometry(format!(
                "winder stair '{}' requires at least {min_winders} winder_risers for {:?}",
                self.id, self.turn
            )));
        }
        Ok(())
    }

    /// Builds straight entry/exit flight solids and radial pie-slice winder step solids in one
    /// [`BrepModel`], verifying every solid via `check_manifold_and_euler`.
    pub fn build_brep(&self) -> Result<(BrepModel, Vec<SolidId>), ArchError> {
        self.validate()?;

        let dir_len = self.entry_direction[0].hypot(self.entry_direction[1]);
        let ux = self.entry_direction[0] / dir_len;
        let uy = self.entry_direction[1] / dir_len;
        let v_left = [-uy, ux];

        let r_m = self.riser_height_mm * MM_TO_M;
        let g_m = self.tread_going_mm * MM_TO_M;
        let w_m = self.clear_width_mm * MM_TO_M;
        let wt_m = self.waist_thickness_mm * MM_TO_M;
        let g_in_m = self.min_inner_tread_going_mm * MM_TO_M;

        let total_solids = usize::from(self.entry_flight_risers > 0)
            + usize::try_from(self.winder_risers).unwrap_or(0)
            + usize::from(self.exit_flight_risers > 0);
        let mut model = BrepModel::new();
        let mut solids = Vec::with_capacity(total_solids);

        if self.entry_flight_risers > 0 {
            let entry_flight = StairFlight {
                id: format!("{}-ENTRY", self.id),
                origin: self.origin,
                direction: [ux, uy],
                riser_count: self.entry_flight_risers,
                riser_height_mm: self.riser_height_mm,
                tread_going_mm: self.tread_going_mm,
                clear_width_mm: self.clear_width_mm,
                waist_thickness_mm: self.waist_thickness_mm,
                nosing_mm: 0.0,
            };
            let sid = build_flight_solid(&mut model, &entry_flight)?;
            let _ = model.check_manifold_and_euler(sid)?;
            solids.push(sid);
        }

        let (total_turn, clockwise) = match self.turn {
            WinderTurnKind::LTurn90 { clockwise } => (FRAC_PI_2, clockwise),
            WinderTurnKind::UTurn180 { clockwise } => (PI, clockwise),
        };
        let delta_theta = total_turn / f64::from(self.winder_risers);
        let r_inner = if g_in_m > 0.0 {
            g_in_m / (2.0 * (0.5 * delta_theta).sin())
        } else {
            0.0
        };
        let r_outer = r_inner + w_m;

        let l_entry = f64::from(self.entry_flight_risers) * g_m;
        let z_winder_base = self.origin[2] + f64::from(self.entry_flight_risers) * r_m;
        let p_right = [self.origin[0] + l_entry * ux, self.origin[1] + l_entry * uy];
        let p_left = [p_right[0] + w_m * v_left[0], p_right[1] + w_m * v_left[1]];

        let (pivot, ang0, sign) = if clockwise {
            (
                [
                    p_right[0] - r_inner * v_left[0],
                    p_right[1] - r_inner * v_left[1],
                ],
                v_left[1].atan2(v_left[0]),
                -1.0_f64,
            )
        } else {
            (
                [
                    p_left[0] + r_inner * v_left[0],
                    p_left[1] + r_inner * v_left[1],
                ],
                (-v_left[1]).atan2(-v_left[0]),
                1.0_f64,
            )
        };

        let w_steps_f = f64::from(self.winder_risers);
        for k in 0..self.winder_risers {
            let a0 = ang0 + sign * total_turn * (f64::from(k) / w_steps_f);
            let a1 = ang0 + sign * total_turn * (f64::from(k + 1) / w_steps_f);
            let e0 = [a0.cos(), a0.sin()];
            let e1 = [a1.cos(), a1.sin()];

            let poly_2d = if r_inner > 0.0 {
                vec![
                    [pivot[0] + r_inner * e0[0], pivot[1] + r_inner * e0[1]],
                    [pivot[0] + r_outer * e0[0], pivot[1] + r_outer * e0[1]],
                    [pivot[0] + r_outer * e1[0], pivot[1] + r_outer * e1[1]],
                    [pivot[0] + r_inner * e1[0], pivot[1] + r_inner * e1[1]],
                ]
            } else {
                vec![
                    pivot,
                    [pivot[0] + r_outer * e0[0], pivot[1] + r_outer * e0[1]],
                    [pivot[0] + r_outer * e1[0], pivot[1] + r_outer * e1[1]],
                ]
            };

            let z_bot = z_winder_base + f64::from(k) * r_m - wt_m;
            let sid = make_prism_at(&mut model, &poly_2d, z_bot, r_m + wt_m)?;
            let _ = model.check_manifold_and_euler(sid)?;
            solids.push(sid);
        }

        if self.exit_flight_risers > 0 {
            let ang1 = ang0 + sign * total_turn;
            let e_end = [ang1.cos(), ang1.sin()];
            let u_exit = if clockwise {
                [e_end[1], -e_end[0]]
            } else {
                [-e_end[1], e_end[0]]
            };
            let exit_xy = if clockwise {
                [pivot[0] + r_inner * e_end[0], pivot[1] + r_inner * e_end[1]]
            } else {
                [pivot[0] + r_outer * e_end[0], pivot[1] + r_outer * e_end[1]]
            };
            let exit_z = z_winder_base + w_steps_f * r_m;
            let exit_flight = StairFlight {
                id: format!("{}-EXIT", self.id),
                origin: [exit_xy[0], exit_xy[1], exit_z],
                direction: u_exit,
                riser_count: self.exit_flight_risers,
                riser_height_mm: self.riser_height_mm,
                tread_going_mm: self.tread_going_mm,
                clear_width_mm: self.clear_width_mm,
                waist_thickness_mm: self.waist_thickness_mm,
                nosing_mm: 0.0,
            };
            let sid = build_flight_solid(&mut model, &exit_flight)?;
            let _ = model.check_manifold_and_euler(sid)?;
            solids.push(sid);
        }

        Ok((model, solids))
    }

    /// Evaluates winder staircase width, riser/going geometry, minimum inner-edge going, and
    /// accessible-route winder prohibitions against `pack`.
    pub fn check_compliance(
        &self,
        purpose_group: PurposeGroup,
        pack: &StatutoryRulePack,
        node_id: Option<NodeId>,
    ) -> Result<Vec<ComplianceFinding>, ArchError> {
        self.validate()?;
        pack.validate()?;

        let stair_rule = pack
            .fire_safety
            .staircases
            .get(&purpose_group)
            .ok_or_else(|| {
                CodeError::RuleEvalError(format!(
                    "missing staircase clear width rule for {purpose_group:?}"
                ))
            })?;

        let (width_cite, stair_cite, accessible_cite) = build_stair_citations(pack);
        let ctx = StairCheckCtx {
            width_cite: &width_cite,
            stair_cite: &stair_cite,
            accessible_cite: &accessible_cite,
            node_id,
            guid: &self.guid,
        };

        let mut findings = Vec::new();
        evaluate_flight_core_compliance(
            &self.id,
            self.clear_width_mm,
            self.riser_height_mm,
            self.tread_going_mm,
            stair_rule.min_clear_width_mm,
            self.is_accessible_route,
            &ctx,
            &mut findings,
        );

        let inner_ok = self.min_inner_tread_going_mm + EPS >= WINDER_MIN_INNER_GOING_MM;
        ctx.push(
            &mut findings,
            "STAIR_WINDER_INNER_GOING",
            inner_ok,
            ctx.stair_cite,
            &self.id,
            format!("{:.1} mm", self.min_inner_tread_going_mm),
            format!(">= {WINDER_MIN_INNER_GOING_MM:.1} mm"),
            if inner_ok {
                format!(
                    "Winder stair {} inner tread going {:.1} mm meets >= {WINDER_MIN_INNER_GOING_MM:.1} mm.",
                    self.id, self.min_inner_tread_going_mm
                )
            } else {
                format!(
                    "Winder stair {} inner tread going {:.1} mm is below {WINDER_MIN_INNER_GOING_MM:.1} mm.",
                    self.id, self.min_inner_tread_going_mm
                )
            },
        );

        if self.is_accessible_route {
            ctx.push(
                &mut findings,
                "ACCESSIBILITY_STAIR_NO_WINDERS",
                false,
                ctx.accessible_cite,
                &self.id,
                "tapered winder steps".to_owned(),
                "parallel straight treads only".to_owned(),
                format!(
                    "Accessible stair {} uses winder treads prohibited on accessible routes.",
                    self.id
                ),
            );
            evaluate_accessible_stair_flags(
                &self.id,
                self.has_closed_risers,
                self.has_handrails_both_sides,
                &ctx,
                &mut findings,
            );
        }

        Ok(findings)
    }
}

fn build_stair_citations(
    pack: &StatutoryRulePack,
) -> (ClauseCitation, ClauseCitation, ClauseCitation) {
    let width_cite = pack.fire_safety.staircase_citation.clone();
    let stair_cite = ClauseCitation::new(
        pack.fire_safety.staircase_citation.statute.clone(),
        "Staircase Geometry (Riser, Going, Pitch & Landings)",
        pack.fire_safety.staircase_citation.edition.clone(),
    );
    let accessible_cite = ClauseCitation::new(
        pack.accessibility.corridor_citation.statute.clone(),
        "Accessible Staircase Geometry & Handrails",
        pack.accessibility.corridor_citation.edition.clone(),
    );
    (width_cite, stair_cite, accessible_cite)
}

fn build_flight_solid(model: &mut BrepModel, flight: &StairFlight) -> Result<SolidId, ArchError> {
    let dir_len = flight.direction[0].hypot(flight.direction[1]);
    let ux = flight.direction[0] / dir_len;
    let uy = flight.direction[1] / dir_len;
    let vx = -uy;
    let vy = ux;

    let r = flight.riser_height_mm * MM_TO_M;
    let g = flight.tread_going_mm * MM_TO_M;
    let w = flight.clear_width_mm * MM_TO_M;
    let wt = flight.waist_thickness_mm * MM_TO_M;
    let dz_waist = wt * r.hypot(g) / g;

    let n = usize::try_from(flight.riser_count).map_err(|_| {
        ArchError::InvalidStairGeometry("riser_count exceeds platform usize".to_owned())
    })?;
    let total_run = f64::from(flight.riser_count) * g;
    let total_rise = f64::from(flight.riser_count) * r;

    let mut profile_sz = Vec::with_capacity(2 * n + 3);
    profile_sz.push([0.0, -dz_waist]);
    profile_sz.push([total_run, total_rise - dz_waist]);
    profile_sz.push([total_run, total_rise]);

    for k in (1..=flight.riser_count).rev() {
        let s_front = f64::from(k - 1) * g;
        let z_top = f64::from(k) * r;
        let z_bot = f64::from(k - 1) * r;
        profile_sz.push([s_front, z_top]);
        profile_sz.push([s_front, z_bot]);
    }

    let m = profile_sz.len();
    let mut vertices = Vec::with_capacity(2 * m);
    for &[s, z] in &profile_sz {
        vertices.push([
            flight.origin[0] + s * ux,
            flight.origin[1] + s * uy,
            flight.origin[2] + z,
        ]);
    }
    for &[s, z] in &profile_sz {
        vertices.push([
            flight.origin[0] + s * ux + w * vx,
            flight.origin[1] + s * uy + w * vy,
            flight.origin[2] + z,
        ]);
    }

    let mut face_rings = Vec::with_capacity(m + 2);
    face_rings.push((0..m).collect());
    face_rings.push((m..2 * m).rev().collect());
    for i in 0..m {
        let next = (i + 1) % m;
        face_rings.push(vec![i, m + i, m + next, next]);
    }

    make_planar_polyhedron(model, &vertices, &face_rings)
}

fn build_landing_solid(
    model: &mut BrepModel,
    landing: &StairLanding,
) -> Result<SolidId, ArchError> {
    let dir_len = landing.direction[0].hypot(landing.direction[1]);
    let ux = landing.direction[0] / dir_len;
    let uy = landing.direction[1] / dir_len;
    let vx = -uy;
    let vy = ux;

    let l = landing.length_mm * MM_TO_M;
    let w = landing.width_mm * MM_TO_M;
    let t = landing.thickness_mm * MM_TO_M;
    let ox = landing.origin[0];
    let oy = landing.origin[1];

    let poly_2d = [
        [ox, oy],
        [ox + l * ux, oy + l * uy],
        [ox + l * ux + w * vx, oy + l * uy + w * vy],
        [ox + w * vx, oy + w * vy],
    ];
    let z_base = landing.origin[2] - t;
    make_prism_at(model, &poly_2d, z_base, t)
}

struct StairCheckCtx<'a> {
    width_cite: &'a ClauseCitation,
    stair_cite: &'a ClauseCitation,
    accessible_cite: &'a ClauseCitation,
    node_id: Option<NodeId>,
    guid: &'a ElementGuid,
}

impl StairCheckCtx<'_> {
    #[allow(clippy::too_many_arguments)]
    fn push(
        &self,
        findings: &mut Vec<ComplianceFinding>,
        rule_id: &str,
        passed: bool,
        citation: &ClauseCitation,
        element_id: &str,
        measured: String,
        required: String,
        message: String,
    ) {
        findings.push(ComplianceFinding {
            rule_id: rule_id.to_owned(),
            severity: Severity::from_pass(passed),
            citation: citation.clone(),
            element_id: Some(element_id.to_owned()),
            node_id: self.node_id,
            global_id: Some(self.guid.clone()),
            measured,
            required,
            message,
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn evaluate_flight_core_compliance(
    id: &str,
    clear_width_mm: f64,
    riser_height_mm: f64,
    tread_going_mm: f64,
    min_pack_width_mm: f64,
    is_accessible_route: bool,
    ctx: &StairCheckCtx<'_>,
    findings: &mut Vec<ComplianceFinding>,
) {
    let width_ok = clear_width_mm + EPS >= min_pack_width_mm;
    ctx.push(
        findings,
        "FIRE_STAIRCASE_WIDTH",
        width_ok,
        ctx.width_cite,
        id,
        format!("{clear_width_mm:.1} mm"),
        format!(">= {min_pack_width_mm:.1} mm"),
        if width_ok {
            format!(
                "Flight {id} clear width {clear_width_mm:.1} mm meets {min_pack_width_mm:.1} mm."
            )
        } else {
            format!(
                "Flight {id} clear width {clear_width_mm:.1} mm is below {min_pack_width_mm:.1} mm."
            )
        },
    );

    let riser_ok = riser_height_mm <= MAX_RISER_MM + EPS;
    ctx.push(
        findings,
        "STAIR_RISER",
        riser_ok,
        ctx.stair_cite,
        id,
        format!("{riser_height_mm:.1} mm"),
        format!("<= {MAX_RISER_MM:.1} mm"),
        if riser_ok {
            format!("Flight {id} riser {riser_height_mm:.1} mm meets <= {MAX_RISER_MM:.1} mm.")
        } else {
            format!("Flight {id} riser {riser_height_mm:.1} mm exceeds {MAX_RISER_MM:.1} mm.")
        },
    );

    let going_ok = tread_going_mm + EPS >= MIN_GOING_MM;
    ctx.push(
        findings,
        "STAIR_GOING",
        going_ok,
        ctx.stair_cite,
        id,
        format!("{tread_going_mm:.1} mm"),
        format!(">= {MIN_GOING_MM:.1} mm"),
        if going_ok {
            format!("Flight {id} going {tread_going_mm:.1} mm meets >= {MIN_GOING_MM:.1} mm.")
        } else {
            format!("Flight {id} going {tread_going_mm:.1} mm is below {MIN_GOING_MM:.1} mm.")
        },
    );

    let two_r_plus_g = 2.0 * riser_height_mm + tread_going_mm;
    let comfort_ok =
        two_r_plus_g + EPS >= MIN_2R_PLUS_G_MM && two_r_plus_g <= MAX_2R_PLUS_G_MM + EPS;
    ctx.push(
        findings,
        "STAIR_2R_PLUS_G",
        comfort_ok,
        ctx.stair_cite,
        id,
        format!("{two_r_plus_g:.1} mm"),
        format!("{MIN_2R_PLUS_G_MM:.0}..={MAX_2R_PLUS_G_MM:.0} mm"),
        if comfort_ok {
            format!("Flight {id} 2R + G = {two_r_plus_g:.1} mm satisfies 550..=700 mm.")
        } else {
            format!("Flight {id} 2R + G = {two_r_plus_g:.1} mm is outside 550..=700 mm.")
        },
    );

    let pitch_deg = riser_height_mm.atan2(tread_going_mm).to_degrees();
    let pitch_ok = pitch_deg <= MAX_PITCH_DEG + EPS;
    ctx.push(
        findings,
        "STAIR_PITCH",
        pitch_ok,
        ctx.stair_cite,
        id,
        format!("{pitch_deg:.2} deg"),
        format!("<= {MAX_PITCH_DEG:.1} deg"),
        if pitch_ok {
            format!("Flight {id} pitch {pitch_deg:.2} deg meets <= {MAX_PITCH_DEG:.1} deg.")
        } else {
            format!("Flight {id} pitch {pitch_deg:.2} deg exceeds {MAX_PITCH_DEG:.1} deg.")
        },
    );

    if is_accessible_route {
        let acc_riser_ok = riser_height_mm <= ACCESSIBLE_MAX_RISER_MM + EPS;
        ctx.push(
            findings,
            "ACCESSIBILITY_STAIR_RISER",
            acc_riser_ok,
            ctx.accessible_cite,
            id,
            format!("{riser_height_mm:.1} mm"),
            format!("<= {ACCESSIBLE_MAX_RISER_MM:.1} mm"),
            if acc_riser_ok {
                format!(
                    "Accessible flight {id} riser {riser_height_mm:.1} mm meets <= {ACCESSIBLE_MAX_RISER_MM:.1} mm."
                )
            } else {
                format!(
                    "Accessible flight {id} riser {riser_height_mm:.1} mm exceeds {ACCESSIBLE_MAX_RISER_MM:.1} mm."
                )
            },
        );

        let acc_going_ok = tread_going_mm + EPS >= ACCESSIBLE_MIN_GOING_MM;
        ctx.push(
            findings,
            "ACCESSIBILITY_STAIR_GOING",
            acc_going_ok,
            ctx.accessible_cite,
            id,
            format!("{tread_going_mm:.1} mm"),
            format!(">= {ACCESSIBLE_MIN_GOING_MM:.1} mm"),
            if acc_going_ok {
                format!(
                    "Accessible flight {id} going {tread_going_mm:.1} mm meets >= {ACCESSIBLE_MIN_GOING_MM:.1} mm."
                )
            } else {
                format!(
                    "Accessible flight {id} going {tread_going_mm:.1} mm is below {ACCESSIBLE_MIN_GOING_MM:.1} mm."
                )
            },
        );
    }
}

fn evaluate_flight_compliance(
    flight: &StairFlight,
    min_pack_width_mm: f64,
    is_accessible_route: bool,
    ctx: &StairCheckCtx<'_>,
    findings: &mut Vec<ComplianceFinding>,
) {
    let id = &flight.id;
    evaluate_flight_core_compliance(
        id,
        flight.clear_width_mm,
        flight.riser_height_mm,
        flight.tread_going_mm,
        min_pack_width_mm,
        is_accessible_route,
        ctx,
        findings,
    );

    let risers_ok = (MIN_RISERS_PER_FLIGHT..=MAX_RISERS_PER_FLIGHT).contains(&flight.riser_count);
    ctx.push(
        findings,
        "STAIR_RISER_COUNT",
        risers_ok,
        ctx.stair_cite,
        id,
        format!("{} risers", flight.riser_count),
        format!("{MIN_RISERS_PER_FLIGHT}..={MAX_RISERS_PER_FLIGHT} risers"),
        if risers_ok {
            format!(
                "Flight {id} riser count {} satisfies 2..=16.",
                flight.riser_count
            )
        } else {
            format!(
                "Flight {id} riser count {} is outside 2..=16.",
                flight.riser_count
            )
        },
    );

    if is_accessible_route {
        let acc_nosing_ok = flight.nosing_mm <= ACCESSIBLE_MAX_NOSING_MM + EPS;
        ctx.push(
            findings,
            "ACCESSIBILITY_STAIR_NOSING",
            acc_nosing_ok,
            ctx.accessible_cite,
            id,
            format!("{:.1} mm", flight.nosing_mm),
            format!("<= {ACCESSIBLE_MAX_NOSING_MM:.1} mm"),
            if acc_nosing_ok {
                format!(
                    "Accessible flight {id} nosing {:.1} mm meets <= {ACCESSIBLE_MAX_NOSING_MM:.1} mm.",
                    flight.nosing_mm
                )
            } else {
                format!(
                    "Accessible flight {id} nosing {:.1} mm exceeds {ACCESSIBLE_MAX_NOSING_MM:.1} mm.",
                    flight.nosing_mm
                )
            },
        );
    }
}

fn evaluate_landing_compliance(
    landing: &StairLanding,
    max_flight_width_mm: f64,
    is_accessible_route: bool,
    ctx: &StairCheckCtx<'_>,
    findings: &mut Vec<ComplianceFinding>,
) {
    let len_mm = landing.length_mm;
    let lid = &landing.id;
    let landing_ok = len_mm + EPS >= max_flight_width_mm;
    ctx.push(
        findings,
        "STAIR_LANDING_LENGTH",
        landing_ok,
        ctx.stair_cite,
        lid,
        format!("{len_mm:.1} mm"),
        format!(">= {max_flight_width_mm:.1} mm"),
        if landing_ok {
            format!("Landing {lid} length {len_mm:.1} mm meets {max_flight_width_mm:.1} mm.")
        } else {
            format!("Landing {lid} length {len_mm:.1} mm is below {max_flight_width_mm:.1} mm.")
        },
    );

    if is_accessible_route {
        let acc_ok = len_mm + EPS >= ACCESSIBLE_MIN_LANDING_MM;
        ctx.push(
            findings,
            "ACCESSIBILITY_STAIR_LANDING_LENGTH",
            acc_ok,
            ctx.accessible_cite,
            lid,
            format!("{len_mm:.1} mm"),
            format!(">= {ACCESSIBLE_MIN_LANDING_MM:.1} mm"),
            if acc_ok {
                format!("Landing {lid} ({len_mm:.1} mm) meets {ACCESSIBLE_MIN_LANDING_MM:.1} mm.")
            } else {
                format!(
                    "Landing {lid} ({len_mm:.1} mm) is below {ACCESSIBLE_MIN_LANDING_MM:.1} mm."
                )
            },
        );
    }
}

fn evaluate_accessible_stair_flags(
    stair_id: &str,
    has_closed_risers: bool,
    has_handrails_both_sides: bool,
    ctx: &StairCheckCtx<'_>,
    findings: &mut Vec<ComplianceFinding>,
) {
    ctx.push(
        findings,
        "ACCESSIBILITY_STAIR_CLOSED_RISERS",
        has_closed_risers,
        ctx.accessible_cite,
        stair_id,
        if has_closed_risers {
            "closed risers"
        } else {
            "open risers"
        }
        .to_owned(),
        "closed risers required".to_owned(),
        if has_closed_risers {
            format!("Accessible stair {stair_id} provides closed risers.")
        } else {
            format!("Accessible stair {stair_id} has open risers prohibited on accessible routes.")
        },
    );
    ctx.push(
        findings,
        "ACCESSIBILITY_STAIR_HANDRAILS",
        has_handrails_both_sides,
        ctx.accessible_cite,
        stair_id,
        if has_handrails_both_sides {
            "both sides"
        } else {
            "missing side handrail"
        }
        .to_owned(),
        "continuous handrails on both sides".to_owned(),
        if has_handrails_both_sides {
            format!("Accessible stair {stair_id} provides continuous handrails on both sides.")
        } else {
            format!("Accessible stair {stair_id} lacks continuous handrails on both sides.")
        },
    );
}

#[cfg(test)]
mod tests {
    use aecr_codes::{PurposeGroup, Severity, StatutoryRulePack};
    use aecr_pig::{ElementGuid, NodeId};

    use super::{StairFlight, StairLanding, StairSpec, WinderStairSpec, WinderTurnKind};
    use crate::error::ArchError;

    fn compliant_accessible_stair() -> StairSpec {
        StairSpec {
            id: "ST-CORE-A".to_owned(),
            guid: ElementGuid::from_seed(b"stair-core-a"),
            flights: vec![StairFlight {
                id: "FLT-01".to_owned(),
                origin: [0.0, 0.0, 0.0],
                direction: [1.0, 0.0],
                riser_count: 10,
                riser_height_mm: 150.0,
                tread_going_mm: 300.0,
                clear_width_mm: 1200.0,
                waist_thickness_mm: 150.0,
                nosing_mm: 20.0,
            }],
            landings: vec![StairLanding {
                id: "LND-TOP".to_owned(),
                origin: [3.0, 0.0, 1.5],
                direction: [1.0, 0.0],
                length_mm: 1200.0,
                width_mm: 1200.0,
                thickness_mm: 200.0,
            }],
            is_accessible_route: true,
            has_closed_risers: true,
            has_handrails_both_sides: true,
        }
    }

    #[test]
    fn stair_brep_and_compliance() -> Result<(), ArchError> {
        let stair = compliant_accessible_stair();
        let (model, solids) = stair.build_brep()?;
        assert_eq!(solids.len(), 2);

        let flight_rep = model.check_manifold_and_euler(solids[0])?;
        assert_eq!(flight_rep.genus, 0);
        let r: f64 = 0.15;
        let g: f64 = 0.30;
        let w: f64 = 1.20;
        let wt: f64 = 0.15;
        let expected_flight_vol = w * 10.0 * (0.5 * g * r + wt * r.hypot(g));
        assert!((flight_rep.volume - expected_flight_vol).abs() < 1e-9);

        let landing_rep = model.check_manifold_and_euler(solids[1])?;
        assert_eq!(landing_rep.genus, 0);
        assert!((landing_rep.volume - (1.2 * 1.2 * 0.2)).abs() < 1e-12);

        let pack = StatutoryRulePack::builtin("iso-baseline")?;
        let findings = stair.check_compliance(PurposeGroup::Office, &pack, Some(NodeId(30)))?;
        assert!(!findings.is_empty());
        assert!(findings.iter().all(|f| f.severity == Severity::Pass));
        assert!(
            findings
                .iter()
                .any(|f| f.citation.statute.contains("ISO 21542"))
        );

        let mut steep_narrow = stair;
        steep_narrow.flights[0].riser_height_mm = 195.0;
        steep_narrow.flights[0].tread_going_mm = 220.0;
        let fail_findings =
            steep_narrow.check_compliance(PurposeGroup::Office, &pack, Some(NodeId(31)))?;

        let riser_fail = fail_findings
            .iter()
            .find(|f| f.rule_id == "STAIR_RISER")
            .map(|f| f.severity);
        let going_fail = fail_findings
            .iter()
            .find(|f| f.rule_id == "STAIR_GOING")
            .map(|f| f.severity);
        assert_eq!(riser_fail, Some(Severity::Fail));
        assert_eq!(going_fail, Some(Severity::Fail));
        Ok(())
    }

    #[test]
    fn winder_stair_l_and_u_turns_brep_and_compliance() -> Result<(), ArchError> {
        let l_turn = WinderStairSpec {
            id: "WND-L90".to_owned(),
            guid: ElementGuid::from_seed(b"winder-l90"),
            origin: [0.0, 0.0, 0.0],
            entry_direction: [1.0, 0.0],
            turn: WinderTurnKind::LTurn90 { clockwise: true },
            clear_width_mm: 1200.0,
            entry_flight_risers: 3,
            winder_risers: 3,
            exit_flight_risers: 4,
            riser_height_mm: 170.0,
            tread_going_mm: 270.0,
            waist_thickness_mm: 150.0,
            min_inner_tread_going_mm: 65.0,
            is_accessible_route: false,
            has_closed_risers: true,
            has_handrails_both_sides: true,
        };

        let (m_l, s_l) = l_turn.build_brep()?;
        // 1 entry flight + 3 winder steps + 1 exit flight = 5 solids.
        assert_eq!(s_l.len(), 5);
        for &sid in &s_l {
            let rep = m_l.check_manifold_and_euler(sid)?;
            assert_eq!(rep.euler_characteristic, 2);
            assert_eq!(rep.genus, 0);
            assert!(rep.volume > 0.0);
        }

        // Verify analytical volume of winder step 0.
        let delta = std::f64::consts::FRAC_PI_2 / 3.0;
        let r_in = 0.065 / (2.0 * (0.5 * delta).sin());
        let r_out = r_in + 1.20;
        let expected_step_vol = 0.5 * (r_out * r_out - r_in * r_in) * delta.sin() * (0.17 + 0.15);
        let step0_rep = m_l.check_manifold_and_euler(s_l[1])?;
        assert!((step0_rep.volume - expected_step_vol).abs() < 1e-9);

        let pack = StatutoryRulePack::builtin("iso-baseline")?;
        let pass_findings =
            l_turn.check_compliance(PurposeGroup::Office, &pack, Some(NodeId(40)))?;
        assert!(!pass_findings.is_empty());
        assert!(pass_findings.iter().all(|f| f.severity == Severity::Pass));

        // Inner-edge going below 50 mm must fail STAIR_WINDER_INNER_GOING.
        let mut narrow_inner = l_turn.clone();
        narrow_inner.min_inner_tread_going_mm = 30.0;
        let inner_fail_findings =
            narrow_inner.check_compliance(PurposeGroup::Office, &pack, Some(NodeId(41)))?;
        let inner_sev = inner_fail_findings
            .iter()
            .find(|f| f.rule_id == "STAIR_WINDER_INNER_GOING")
            .map(|f| f.severity);
        assert_eq!(inner_sev, Some(Severity::Fail));

        // Accessible route with winders must fail ACCESSIBILITY_STAIR_NO_WINDERS.
        let mut acc_winder = l_turn;
        acc_winder.is_accessible_route = true;
        let acc_findings =
            acc_winder.check_compliance(PurposeGroup::Office, &pack, Some(NodeId(42)))?;
        let acc_sev = acc_findings
            .iter()
            .find(|f| f.rule_id == "ACCESSIBILITY_STAIR_NO_WINDERS")
            .map(|f| f.severity);
        assert_eq!(acc_sev, Some(Severity::Fail));

        // 180-degree counter-clockwise U-turn winder with 6 winder steps.
        let u_turn = WinderStairSpec {
            id: "WND-U180".to_owned(),
            guid: ElementGuid::from_seed(b"winder-u180"),
            origin: [1.0, 2.0, 0.0],
            entry_direction: [0.0, 1.0],
            turn: WinderTurnKind::UTurn180 { clockwise: false },
            clear_width_mm: 1000.0,
            entry_flight_risers: 4,
            winder_risers: 6,
            exit_flight_risers: 4,
            riser_height_mm: 165.0,
            tread_going_mm: 280.0,
            waist_thickness_mm: 150.0,
            min_inner_tread_going_mm: 55.0,
            is_accessible_route: false,
            has_closed_risers: true,
            has_handrails_both_sides: true,
        };
        let (m_u, s_u) = u_turn.build_brep()?;
        assert_eq!(s_u.len(), 8);
        for &sid in &s_u {
            let rep = m_u.check_manifold_and_euler(sid)?;
            assert_eq!(rep.euler_characteristic, 2);
            assert_eq!(rep.genus, 0);
            assert!(rep.volume > 0.0);
        }
        Ok(())
    }
}
