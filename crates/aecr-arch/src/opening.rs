//! Hosted wall openings (doors and windows) with B-Rep cutters, code checks, and quantity takeoff.

use aecr_codes::DoorInput;
use aecr_cost::{
    ElementInput, ElementKind, FittingTakeoff, OpeningCutout, WallTakeoff, WorkSection,
};
use aecr_pig::{ElementGuid, NodeId, NodePhase, PhaseId};
use serde::{Deserialize, Serialize};

use crate::error::ArchError;

const BOUND_TOL: f64 = 1e-12;
const CUTTER_SKIN_MARGIN_M: f64 = 0.10;

/// Architectural swing or operation convention for a hosted door leaf.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DoorSwing {
    /// Single leaf hinged on left, swinging inward.
    LeftIn,
    /// Single leaf hinged on left, swinging outward.
    LeftOut,
    /// Single leaf hinged on right, swinging inward.
    RightIn,
    /// Single leaf hinged on right, swinging outward.
    RightOut,
    /// Double-leaf hinged door set.
    Double,
    /// Sliding leaf door set.
    Sliding,
}

/// Parametric classification of a hosted wall opening.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum OpeningKind {
    /// Door opening carrying swing, entrance role, and accessible clear leaf width.
    Door {
        /// Leaf swing or sliding configuration.
        swing: DoorSwing,
        /// `true` for principal/main entrance doors (`900 mm` min under ISO 21542 baseline).
        is_main_entrance: bool,
        /// Effective unobstructed clear leaf opening width in millimeters (`mm`).
        leaf_clear_width_mm: f64,
    },
    /// Window opening carrying glazed daylight and openable ventilation area ratios.
    Window {
        /// Fraction of gross opening area transmitting daylight (`0.0..=1.0`).
        glazing_ratio: f64,
        /// Fraction of gross opening area openable for natural ventilation (`0.0..=1.0`).
        openable_vent_ratio: f64,
    },
    /// Overhead roof or slab skylight opening transmitting zenithal daylight.
    Skylight,
}

/// Parametric specification of a roof- or slab-hosted skylight opening.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkylightSpec {
    /// Human-readable skylight identifier (for example, `"SKY-01"`).
    pub id: String,
    /// Persistent 22-character buildingSMART IFC GlobalId.
    pub guid: ElementGuid,
    /// Plan center coordinates `[x, y]` in world meters (`m`).
    pub center_xy_m: [f64; 2],
    /// Opening width along world X in meters (`m`, strictly positive).
    pub width_m: f64,
    /// Opening length along world Y in meters (`m`, strictly positive).
    pub length_m: f64,
    /// Upstand curb height above the host top surface in meters (`m`, non-negative).
    pub curb_height_m: f64,
    /// Glazing thermal transmittance in `W/(m^2*K)` (strictly positive).
    pub u_value_w_m2k: f64,
}

impl SkylightSpec {
    /// Validates skylight identifier, finite plan coordinates, dimensions, curb height, and U-value.
    pub fn validate(&self) -> Result<(), ArchError> {
        if self.id.trim().is_empty() {
            return Err(ArchError::InvalidDimensions(
                "skylight id must not be empty".to_owned(),
            ));
        }
        if !self.center_xy_m[0].is_finite()
            || !self.center_xy_m[1].is_finite()
            || !self.width_m.is_finite()
            || self.width_m <= 0.0
            || !self.length_m.is_finite()
            || self.length_m <= 0.0
            || !self.curb_height_m.is_finite()
            || self.curb_height_m < 0.0
            || !self.u_value_w_m2k.is_finite()
            || self.u_value_w_m2k <= 0.0
        {
            return Err(ArchError::InvalidDimensions(format!(
                "skylight '{}' has invalid coordinates, dimensions, curb height, or U-value",
                self.id
            )));
        }
        Ok(())
    }

    /// Returns the CCW 2D plan footprint rectangle `[x, y]` in world meters (`m`).
    pub fn footprint_2d(&self) -> [[f64; 2]; 4] {
        let half_w = 0.5 * self.width_m;
        let half_l = 0.5 * self.length_m;
        let cx = self.center_xy_m[0];
        let cy = self.center_xy_m[1];
        [
            [cx - half_w, cy - half_l],
            [cx + half_w, cy - half_l],
            [cx + half_w, cy + half_l],
            [cx - half_w, cy + half_l],
        ]
    }

    /// Returns the horizontal glazed daylight opening area in square meters (`m^2`).
    pub fn daylight_area_m2(&self) -> f64 {
        let area = self.width_m * self.length_m;
        if area.is_finite() && area > 0.0 {
            area
        } else {
            0.0
        }
    }

    /// Converts this skylight into an [`aecr_cost::OpeningCutout`] for host area/volume deduction.
    pub fn to_opening_cutout(&self) -> OpeningCutout {
        OpeningCutout {
            opening_id: self.id.clone(),
            width_m: self.width_m,
            height_m: self.length_m,
        }
    }

    /// Emits a [`WorkSection::Glazing`] [`aecr_cost::ElementInput`] measuring the skylight
    /// daylight opening area in square meters (`m^2`).
    pub fn to_cost_input(&self, node_id: Option<NodeId>) -> ElementInput {
        ElementInput {
            element_id: self.id.clone(),
            node_id,
            global_id: Some(self.guid.clone()),
            rate_code: "ISO-SKYLIGHT".to_owned(),
            description: format!(
                "Skylight {:.2}x{:.2}m (curb {:.2}m, U={:.2} W/m2K)",
                self.width_m, self.length_m, self.curb_height_m, self.u_value_w_m2k
            ),
            kind: ElementKind::Wall(WallTakeoff {
                work_section: WorkSection::Glazing,
                length_m: self.width_m,
                height_m: self.length_m,
                thickness_m: self.curb_height_m.max(0.02),
                openings: Vec::new(),
            }),
        }
    }
}

/// Parametric specification of a door or window hosted inside a wall element.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpeningSpec {
    /// Human-readable opening identifier (for example, `"DR-01"` or `"WIN-01"`).
    pub id: String,
    /// Persistent 22-character buildingSMART IFC GlobalId.
    pub guid: ElementGuid,
    /// Identifier of the host wall owning this opening.
    pub host_wall_id: String,
    /// Door or window domain classification and statutory parameters.
    pub kind: OpeningKind,
    /// Distance from host wall start along centerline to opening start in meters (`m`).
    pub offset_along_m: f64,
    /// Structural opening width along the host wall in meters (`m`).
    pub width_m: f64,
    /// Sill elevation measured above host wall base elevation in meters (`m`).
    pub sill_m: f64,
    /// Head elevation measured above host wall base elevation in meters (`m`).
    pub head_m: f64,
    /// Frame depth across the wall thickness in meters (`m`).
    pub frame_depth_m: f64,
    /// Schedule rate code for pricing the fitted door or window assembly.
    pub rate_code: String,
    /// Optional construction and demolition phase lifecycle for this opening.
    #[serde(default)]
    pub phase: Option<NodePhase>,
}

impl OpeningSpec {
    /// Validates opening dimensions, domain parameters, and containment inside a wall of
    /// `(wall_length_m, wall_height_m)`.
    pub fn validate_in_wall(
        &self,
        wall_length_m: f64,
        wall_height_m: f64,
    ) -> Result<(), ArchError> {
        if self.id.trim().is_empty() {
            return Err(ArchError::InvalidDimensions(
                "opening id must not be empty".to_owned(),
            ));
        }
        if !wall_length_m.is_finite()
            || wall_length_m <= 0.0
            || !wall_height_m.is_finite()
            || wall_height_m <= 0.0
        {
            return Err(ArchError::InvalidDimensions(format!(
                "wall bounds must be positive and finite, got ({wall_length_m}, {wall_height_m})"
            )));
        }
        self.validate_dimensions()?;

        if self.offset_along_m < -BOUND_TOL
            || self.offset_along_m + self.width_m > wall_length_m + BOUND_TOL
            || self.sill_m < -BOUND_TOL
            || self.head_m > wall_height_m + BOUND_TOL
        {
            return Err(ArchError::OpeningOutOfWallBounds {
                opening_id: self.id.clone(),
                wall_id: self.host_wall_id.clone(),
            });
        }
        Ok(())
    }

    /// Computes the 2D plan polygon (CCW) and `(z_base, height)` for the opening B-Rep cutter,
    /// extending `+0.10 m` past each wall face to prevent coplanar zero-thickness skins.
    pub fn cutter_polygon_and_z(
        &self,
        wall_start: [f64; 2],
        wall_end: [f64; 2],
        wall_base_elevation_m: f64,
        wall_thickness_m: f64,
    ) -> Result<(Vec<[f64; 2]>, f64, f64), ArchError> {
        self.validate_dimensions()?;
        if !wall_base_elevation_m.is_finite()
            || !wall_thickness_m.is_finite()
            || wall_thickness_m <= 0.0
        {
            return Err(ArchError::InvalidDimensions(format!(
                "invalid wall base/thickness ({wall_base_elevation_m}, {wall_thickness_m})"
            )));
        }

        let dx = wall_end[0] - wall_start[0];
        let dy = wall_end[1] - wall_start[1];
        let wall_len = dx.hypot(dy);
        if !wall_len.is_finite() || wall_len <= 0.0 {
            return Err(ArchError::InvalidDimensions(
                "host wall centerline must have positive finite length".to_owned(),
            ));
        }

        let ux = dx / wall_len;
        let uy = dy / wall_len;
        let nx = -uy;
        let ny = ux;
        let half_d = wall_thickness_m * 0.5 + CUTTER_SKIN_MARGIN_M;

        let s0 = self.offset_along_m;
        let s1 = self.offset_along_m + self.width_m;

        let poly = vec![
            [
                wall_start[0] + s0 * ux - half_d * nx,
                wall_start[1] + s0 * uy - half_d * ny,
            ],
            [
                wall_start[0] + s1 * ux - half_d * nx,
                wall_start[1] + s1 * uy - half_d * ny,
            ],
            [
                wall_start[0] + s1 * ux + half_d * nx,
                wall_start[1] + s1 * uy + half_d * ny,
            ],
            [
                wall_start[0] + s0 * ux + half_d * nx,
                wall_start[1] + s0 * uy + half_d * ny,
            ],
        ];
        let z_base = wall_base_elevation_m + self.sill_m;
        let height = self.head_m - self.sill_m;
        if !z_base.is_finite() || !height.is_finite() || height <= 0.0 {
            return Err(ArchError::InvalidDimensions(
                "opening cutter z_base or height is invalid".to_owned(),
            ));
        }

        Ok((poly, z_base, height))
    }

    /// Returns `true` when this opening exists at the completion of `active_phase`.
    pub fn is_active_in_phase(&self, active_phase: PhaseId) -> bool {
        match self.phase {
            None => true,
            Some(p) => {
                p.created <= active_phase
                    && p.demolished
                        .is_none_or(|demolished| demolished > active_phase)
            }
        }
    }

    /// Converts a door opening into an [`aecr_codes::DoorInput`]; returns `None` for windows.
    pub fn to_code_door_input(&self, node_id: Option<NodeId>) -> Option<DoorInput> {
        match self.kind {
            OpeningKind::Door {
                is_main_entrance,
                leaf_clear_width_mm,
                ..
            } => Some(DoorInput {
                element_id: self.id.clone(),
                node_id,
                global_id: Some(self.guid.clone()),
                clear_width_mm: leaf_clear_width_mm,
                is_main_entrance,
            }),
            OpeningKind::Window { .. } | OpeningKind::Skylight => None,
        }
    }

    /// Computes `(natural_lighting_area_m2, natural_ventilation_area_m2)` for habitable room checks.
    pub fn daylight_vent_areas_m2(&self) -> (f64, f64) {
        let gross = (self.width_m * (self.head_m - self.sill_m)).max(0.0);
        if !gross.is_finite() {
            return (0.0, 0.0);
        }
        match self.kind {
            OpeningKind::Window {
                glazing_ratio,
                openable_vent_ratio,
            } => (
                (gross * glazing_ratio).max(0.0),
                (gross * openable_vent_ratio).max(0.0),
            ),
            OpeningKind::Skylight => (gross, 0.0),
            OpeningKind::Door { .. } => (0.0, 0.0),
        }
    }

    /// Converts this opening into an [`aecr_cost::OpeningCutout`] for wall area deduction checks.
    pub fn to_opening_cutout(&self) -> OpeningCutout {
        OpeningCutout {
            opening_id: self.id.clone(),
            width_m: self.width_m,
            height_m: (self.head_m - self.sill_m).max(0.0),
        }
    }

    /// Converts this opening into an enumerated fitting [`aecr_cost::ElementInput`].
    pub fn to_cost_fitting(&self, node_id: Option<NodeId>) -> ElementInput {
        let work_section = match self.kind {
            OpeningKind::Door { .. } => WorkSection::CarpentryAndJoinery,
            OpeningKind::Window { .. } | OpeningKind::Skylight => WorkSection::Glazing,
        };
        ElementInput {
            element_id: self.id.clone(),
            node_id,
            global_id: Some(self.guid.clone()),
            rate_code: self.rate_code.clone(),
            description: String::new(),
            kind: ElementKind::Fitting(FittingTakeoff {
                work_section,
                count: 1,
            }),
        }
    }

    fn validate_dimensions(&self) -> Result<(), ArchError> {
        if !self.offset_along_m.is_finite()
            || !self.width_m.is_finite()
            || self.width_m <= 0.0
            || !self.sill_m.is_finite()
            || !self.head_m.is_finite()
            || self.head_m <= self.sill_m
            || !self.frame_depth_m.is_finite()
            || self.frame_depth_m <= 0.0
        {
            return Err(ArchError::InvalidDimensions(format!(
                "opening '{}' has invalid dimensions",
                self.id
            )));
        }

        match self.kind {
            OpeningKind::Door {
                leaf_clear_width_mm,
                ..
            } => {
                if !leaf_clear_width_mm.is_finite() || leaf_clear_width_mm <= 0.0 {
                    return Err(ArchError::InvalidDimensions(format!(
                        "door '{}' leaf_clear_width_mm must be finite and > 0",
                        self.id
                    )));
                }
            }
            OpeningKind::Window {
                glazing_ratio,
                openable_vent_ratio,
            } => {
                if !glazing_ratio.is_finite()
                    || !(0.0..=1.0).contains(&glazing_ratio)
                    || !openable_vent_ratio.is_finite()
                    || !(0.0..=1.0).contains(&openable_vent_ratio)
                {
                    return Err(ArchError::InvalidDimensions(format!(
                        "window '{}' glazing/vent ratios must be in 0.0..=1.0",
                        self.id
                    )));
                }
            }
            OpeningKind::Skylight => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use aecr_codes::{
        AuthorityId, BuildingComplianceInput, ComplianceEngine, JurisdictionId, PurposeGroup,
        Severity, StatutoryRulePack,
    };
    use aecr_pig::{ElementGuid, NodeId};

    use super::{DoorSwing, OpeningKind, OpeningSpec};
    use crate::error::ArchError;

    fn sample_door(clear_width_mm: f64) -> OpeningSpec {
        OpeningSpec {
            id: "DR-MAIN".to_owned(),
            guid: ElementGuid::from_seed(b"opening-dr-main"),
            host_wall_id: "W-01".to_owned(),
            kind: OpeningKind::Door {
                swing: DoorSwing::LeftIn,
                is_main_entrance: true,
                leaf_clear_width_mm: clear_width_mm,
            },
            offset_along_m: 0.5,
            width_m: 1.0,
            sill_m: 0.0,
            head_m: 2.1,
            frame_depth_m: 0.15,
            rate_code: "ISO-DOOR-TIMBER".to_owned(),
            phase: None,
        }
    }

    #[test]
    fn door_bridges_to_compliance_engine_and_window_daylight() -> Result<(), ArchError> {
        let pass_door = sample_door(920.0);
        let Some(door_input) = pass_door.to_code_door_input(Some(NodeId(42))) else {
            return Err(ArchError::InvalidDimensions(
                "expected DoorInput for door opening".to_owned(),
            ));
        };

        let compliance_in = BuildingComplianceInput {
            project_name: "Door Check".to_owned(),
            jurisdiction: JurisdictionId::iso_baseline(),
            local_authority: AuthorityId::default_authority(),
            purpose_group: PurposeGroup::Office,
            topmost_occupied_floor_m: 0.0,
            sprinklered: false,
            has_fire_lift: false,
            has_dry_riser: false,
            has_wet_riser: false,
            compartments: Vec::new(),
            escape_routes: Vec::new(),
            staircases: Vec::new(),
            doors: vec![door_input],
            corridors: Vec::new(),
            ramps: Vec::new(),
            accessible_toilets: Vec::new(),
            habitable_rooms: Vec::new(),
        };
        let pack = StatutoryRulePack::builtin("iso-baseline")?;
        let report = ComplianceEngine::evaluate(&compliance_in, &pack)?;
        let door_finding = report
            .findings
            .iter()
            .find(|f| f.element_id.as_deref() == Some("DR-MAIN"));
        assert_eq!(door_finding.map(|f| f.severity), Some(Severity::Pass));
        assert_eq!(
            door_finding.map(|f| f.rule_id.as_str()),
            Some("ACCESSIBILITY_DOOR_CLEAR_WIDTH")
        );

        let win = OpeningSpec {
            id: "WIN-01".to_owned(),
            guid: ElementGuid::from_seed(b"opening-win-01"),
            host_wall_id: "W-01".to_owned(),
            kind: OpeningKind::Window {
                glazing_ratio: 0.85,
                openable_vent_ratio: 0.50,
            },
            offset_along_m: 2.0,
            width_m: 1.5,
            sill_m: 0.9,
            head_m: 2.1,
            frame_depth_m: 0.10,
            rate_code: "ISO-WIN-ALUM".to_owned(),
            phase: None,
        };
        assert!(win.to_code_door_input(None).is_none());
        let (light, vent) = win.daylight_vent_areas_m2();
        assert!((light - 1.53).abs() < 1e-12);
        assert!((vent - 0.90).abs() < 1e-12);

        let oob = win.validate_in_wall(3.0, 3.0);
        assert!(matches!(oob, Err(ArchError::OpeningOutOfWallBounds { .. })));
        Ok(())
    }
}
