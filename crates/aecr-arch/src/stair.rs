//! Stepped staircase flights, landings, exact B-Rep builders, and international stair geometry checks.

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
            evaluate_accessible_stair_compliance(self, &ctx, &mut findings);
        }

        Ok(findings)
    }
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

fn evaluate_flight_compliance(
    flight: &StairFlight,
    min_pack_width_mm: f64,
    is_accessible_route: bool,
    ctx: &StairCheckCtx<'_>,
    findings: &mut Vec<ComplianceFinding>,
) {
    let id = &flight.id;

    let width_ok = flight.clear_width_mm + EPS >= min_pack_width_mm;
    ctx.push(
        findings,
        "FIRE_STAIRCASE_WIDTH",
        width_ok,
        ctx.width_cite,
        id,
        format!("{:.1} mm", flight.clear_width_mm),
        format!(">= {min_pack_width_mm:.1} mm"),
        if width_ok {
            format!(
                "Flight {id} clear width {:.1} mm meets {min_pack_width_mm:.1} mm.",
                flight.clear_width_mm
            )
        } else {
            format!(
                "Flight {id} clear width {:.1} mm is below {min_pack_width_mm:.1} mm.",
                flight.clear_width_mm
            )
        },
    );

    let riser_ok = flight.riser_height_mm <= MAX_RISER_MM + EPS;
    ctx.push(
        findings,
        "STAIR_RISER",
        riser_ok,
        ctx.stair_cite,
        id,
        format!("{:.1} mm", flight.riser_height_mm),
        format!("<= {MAX_RISER_MM:.1} mm"),
        if riser_ok {
            format!(
                "Flight {id} riser {:.1} mm meets <= {MAX_RISER_MM:.1} mm.",
                flight.riser_height_mm
            )
        } else {
            format!(
                "Flight {id} riser {:.1} mm exceeds {MAX_RISER_MM:.1} mm.",
                flight.riser_height_mm
            )
        },
    );

    let going_ok = flight.tread_going_mm + EPS >= MIN_GOING_MM;
    ctx.push(
        findings,
        "STAIR_GOING",
        going_ok,
        ctx.stair_cite,
        id,
        format!("{:.1} mm", flight.tread_going_mm),
        format!(">= {MIN_GOING_MM:.1} mm"),
        if going_ok {
            format!(
                "Flight {id} going {:.1} mm meets >= {MIN_GOING_MM:.1} mm.",
                flight.tread_going_mm
            )
        } else {
            format!(
                "Flight {id} going {:.1} mm is below {MIN_GOING_MM:.1} mm.",
                flight.tread_going_mm
            )
        },
    );

    let two_r_plus_g = 2.0 * flight.riser_height_mm + flight.tread_going_mm;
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

    let pitch_deg = flight.pitch_deg();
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
        evaluate_accessible_flight_compliance(flight, ctx, findings);
    }
}

fn evaluate_accessible_flight_compliance(
    flight: &StairFlight,
    ctx: &StairCheckCtx<'_>,
    findings: &mut Vec<ComplianceFinding>,
) {
    let id = &flight.id;

    let acc_riser_ok = flight.riser_height_mm <= ACCESSIBLE_MAX_RISER_MM + EPS;
    ctx.push(
        findings,
        "ACCESSIBILITY_STAIR_RISER",
        acc_riser_ok,
        ctx.accessible_cite,
        id,
        format!("{:.1} mm", flight.riser_height_mm),
        format!("<= {ACCESSIBLE_MAX_RISER_MM:.1} mm"),
        if acc_riser_ok {
            format!(
                "Accessible flight {id} riser {:.1} mm meets <= {ACCESSIBLE_MAX_RISER_MM:.1} mm.",
                flight.riser_height_mm
            )
        } else {
            format!(
                "Accessible flight {id} riser {:.1} mm exceeds {ACCESSIBLE_MAX_RISER_MM:.1} mm.",
                flight.riser_height_mm
            )
        },
    );

    let acc_going_ok = flight.tread_going_mm + EPS >= ACCESSIBLE_MIN_GOING_MM;
    ctx.push(
        findings,
        "ACCESSIBILITY_STAIR_GOING",
        acc_going_ok,
        ctx.accessible_cite,
        id,
        format!("{:.1} mm", flight.tread_going_mm),
        format!(">= {ACCESSIBLE_MIN_GOING_MM:.1} mm"),
        if acc_going_ok {
            format!(
                "Accessible flight {id} going {:.1} mm meets >= {ACCESSIBLE_MIN_GOING_MM:.1} mm.",
                flight.tread_going_mm
            )
        } else {
            format!(
                "Accessible flight {id} going {:.1} mm is below {ACCESSIBLE_MIN_GOING_MM:.1} mm.",
                flight.tread_going_mm
            )
        },
    );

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

fn evaluate_accessible_stair_compliance(
    stair: &StairSpec,
    ctx: &StairCheckCtx<'_>,
    findings: &mut Vec<ComplianceFinding>,
) {
    ctx.push(
        findings,
        "ACCESSIBILITY_STAIR_CLOSED_RISERS",
        stair.has_closed_risers,
        ctx.accessible_cite,
        &stair.id,
        if stair.has_closed_risers {
            "closed risers"
        } else {
            "open risers"
        }
        .to_owned(),
        "closed risers required".to_owned(),
        if stair.has_closed_risers {
            format!("Accessible stair {} provides closed risers.", stair.id)
        } else {
            format!(
                "Accessible stair {} has open risers prohibited on accessible routes.",
                stair.id
            )
        },
    );
    ctx.push(
        findings,
        "ACCESSIBILITY_STAIR_HANDRAILS",
        stair.has_handrails_both_sides,
        ctx.accessible_cite,
        &stair.id,
        if stair.has_handrails_both_sides {
            "both sides"
        } else {
            "missing side handrail"
        }
        .to_owned(),
        "continuous handrails on both sides".to_owned(),
        if stair.has_handrails_both_sides {
            format!(
                "Accessible stair {} provides continuous handrails on both sides.",
                stair.id
            )
        } else {
            format!(
                "Accessible stair {} lacks continuous handrails on both sides.",
                stair.id
            )
        },
    );
}

#[cfg(test)]
mod tests {
    use aecr_codes::{PurposeGroup, Severity, StatutoryRulePack};
    use aecr_pig::{ElementGuid, NodeId};

    use super::{StairFlight, StairLanding, StairSpec};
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
}
