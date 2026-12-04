//! Typed building compliance input model with 1:1 PIG node and IFC GlobalId traceability.

use aecr_pig::{ElementGuid, NodeId};
use serde::{Deserialize, Serialize};

use crate::error::CodeError;
use crate::jurisdiction::{AuthorityId, JurisdictionId, PurposeGroup};

/// Fire compartment geometry and fire-resistance rating input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompartmentInput {
    /// Human-readable building element identifier.
    pub element_id: String,
    /// Optional Parametric Intent Graph node identifier for 1:1 traceability.
    pub node_id: Option<NodeId>,
    /// Optional 22-character compressed IFC GlobalId for 1:1 traceability.
    pub global_id: Option<ElementGuid>,
    /// Compartment net floor area in square meters (`m2`).
    pub floor_area_m2: f64,
    /// Provided fire resistance period (FRP) of compartment boundaries in hours.
    pub fire_resistance_hours: f64,
}

/// Escape path segment or egress route evaluated against travel-distance limits.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EscapeRouteInput {
    /// Human-readable escape route identifier.
    pub element_id: String,
    /// Optional Parametric Intent Graph node identifier for 1:1 traceability.
    pub node_id: Option<NodeId>,
    /// Optional 22-character compressed IFC GlobalId for 1:1 traceability.
    pub global_id: Option<ElementGuid>,
    /// Measured travel distance along the escape path in meters (`m`).
    pub travel_distance_m: f64,
    /// `true` for dead-end single-direction travel; `false` when two-way alternative exits exist.
    pub is_dead_end: bool,
}

/// Protected or exit staircase evaluated for clear width and exit count.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StaircaseInput {
    /// Human-readable staircase identifier.
    pub element_id: String,
    /// Optional Parametric Intent Graph node identifier for 1:1 traceability.
    pub node_id: Option<NodeId>,
    /// Optional 22-character compressed IFC GlobalId for 1:1 traceability.
    pub global_id: Option<ElementGuid>,
    /// Clear unobstructed width between walls or handrails in millimeters (`mm`).
    pub clear_width_mm: f64,
}

/// Door opening evaluated for accessible clear opening width.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DoorInput {
    /// Human-readable door identifier.
    pub element_id: String,
    /// Optional Parametric Intent Graph node identifier for 1:1 traceability.
    pub node_id: Option<NodeId>,
    /// Optional 22-character compressed IFC GlobalId for 1:1 traceability.
    pub global_id: Option<ElementGuid>,
    /// Effective clear leaf opening width in millimeters (`mm`).
    pub clear_width_mm: f64,
    /// `true` for principal/main entrance doors; `false` for internal accessible doors.
    pub is_main_entrance: bool,
}

/// Circulation corridor evaluated for accessible clear width.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CorridorInput {
    /// Human-readable corridor identifier.
    pub element_id: String,
    /// Optional Parametric Intent Graph node identifier for 1:1 traceability.
    pub node_id: Option<NodeId>,
    /// Optional 22-character compressed IFC GlobalId for 1:1 traceability.
    pub global_id: Option<ElementGuid>,
    /// Clear unobstructed corridor width in millimeters (`mm`).
    pub clear_width_mm: f64,
}

/// Accessible ramp evaluated for maximum slope (`rise / run`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RampInput {
    /// Human-readable ramp identifier.
    pub element_id: String,
    /// Optional Parametric Intent Graph node identifier for 1:1 traceability.
    pub node_id: Option<NodeId>,
    /// Optional 22-character compressed IFC GlobalId for 1:1 traceability.
    pub global_id: Option<ElementGuid>,
    /// Vertical elevation rise of the ramp flight in millimeters (`mm`).
    pub rise_mm: f64,
    /// Horizontal plan run length of the ramp flight in millimeters (`mm`).
    pub run_mm: f64,
}

/// Accessible sanitary facility evaluated for wheelchair turning circle diameter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccessibleToiletInput {
    /// Human-readable accessible toilet identifier.
    pub element_id: String,
    /// Optional Parametric Intent Graph node identifier for 1:1 traceability.
    pub node_id: Option<NodeId>,
    /// Optional 22-character compressed IFC GlobalId for 1:1 traceability.
    pub global_id: Option<ElementGuid>,
    /// Clear unobstructed wheelchair turning circle diameter in millimeters (`mm`).
    pub turning_diameter_mm: f64,
}

/// Habitable room evaluated for natural lighting, natural ventilation, and ceiling height.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HabitableRoomInput {
    /// Human-readable room identifier.
    pub element_id: String,
    /// Optional Parametric Intent Graph node identifier for 1:1 traceability.
    pub node_id: Option<NodeId>,
    /// Optional 22-character compressed IFC GlobalId for 1:1 traceability.
    pub global_id: Option<ElementGuid>,
    /// Clear room floor area in square meters (`m2`).
    pub floor_area_m2: f64,
    /// Aggregate glazed/opening area providing natural daylight in square meters (`m2`).
    pub natural_lighting_area_m2: f64,
    /// Aggregate unobstructed openable area providing natural ventilation in square meters (`m2`).
    pub natural_ventilation_area_m2: f64,
    /// Clear floor-to-ceiling height in millimeters (`mm`).
    pub ceiling_height_mm: f64,
}

/// Complete building compliance input evaluated by [`ComplianceEngine`](crate::statutory::ComplianceEngine).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BuildingComplianceInput {
    /// Project or submission name recorded in the compliance report.
    pub project_name: String,
    /// Governing statutory or building-code jurisdiction identifier (for example, `"iso-baseline"`).
    pub jurisdiction: JurisdictionId,
    /// Local authority overlay identifier within `jurisdiction` (for example, `"default"`).
    pub local_authority: AuthorityId,
    /// Primary occupancy purpose group of the building.
    pub purpose_group: PurposeGroup,
    /// Height of the topmost occupied floor above fire appliance access level in meters (`m`).
    pub topmost_occupied_floor_m: f64,
    /// Whether the building is protected by an approved automatic sprinkler system.
    pub sprinklered: bool,
    /// Whether a dedicated firefighter's lift is provided.
    pub has_fire_lift: bool,
    /// Whether a dry rising fire main system is provided.
    pub has_dry_riser: bool,
    /// Whether a wet rising fire main system is provided.
    pub has_wet_riser: bool,
    /// Fire compartments to evaluate.
    pub compartments: Vec<CompartmentInput>,
    /// Escape routes to evaluate.
    pub escape_routes: Vec<EscapeRouteInput>,
    /// Exit staircases to evaluate.
    pub staircases: Vec<StaircaseInput>,
    /// Doors to evaluate for accessible clear opening width.
    pub doors: Vec<DoorInput>,
    /// Corridors to evaluate for accessible clear width.
    pub corridors: Vec<CorridorInput>,
    /// Ramps to evaluate for maximum accessible gradient.
    pub ramps: Vec<RampInput>,
    /// Accessible toilets to evaluate for wheelchair turning circle diameter.
    pub accessible_toilets: Vec<AccessibleToiletInput>,
    /// Habitable rooms to evaluate for daylighting, ventilation, and ceiling height.
    pub habitable_rooms: Vec<HabitableRoomInput>,
}

impl BuildingComplianceInput {
    /// Validates building header parameters, jurisdiction IDs, and all element metrics across every discipline.
    pub fn validate(&self) -> Result<(), CodeError> {
        if self.project_name.trim().is_empty() {
            return Err(CodeError::MissingBuildingMetric(
                "project_name must not be empty".to_owned(),
            ));
        }
        self.jurisdiction.validate()?;
        self.local_authority.validate()?;
        self.validate_fire()?;
        self.validate_accessibility()?;
        self.validate_habitable()?;
        Ok(())
    }

    /// Validates fire-safety building parameters and element metrics.
    pub fn validate_fire(&self) -> Result<(), CodeError> {
        require_non_negative_finite(
            self.topmost_occupied_floor_m,
            "building",
            "topmost_occupied_floor_m",
        )?;
        for comp in &self.compartments {
            require_non_empty_id(&comp.element_id, "compartment.element_id")?;
            require_positive_finite(comp.floor_area_m2, &comp.element_id, "floor_area_m2")?;
            require_non_negative_finite(
                comp.fire_resistance_hours,
                &comp.element_id,
                "fire_resistance_hours",
            )?;
        }
        for route in &self.escape_routes {
            require_non_empty_id(&route.element_id, "escape_route.element_id")?;
            require_non_negative_finite(
                route.travel_distance_m,
                &route.element_id,
                "travel_distance_m",
            )?;
        }
        for stair in &self.staircases {
            require_non_empty_id(&stair.element_id, "staircase.element_id")?;
            require_non_negative_finite(stair.clear_width_mm, &stair.element_id, "clear_width_mm")?;
        }
        Ok(())
    }

    /// Validates accessibility element metrics.
    pub fn validate_accessibility(&self) -> Result<(), CodeError> {
        for door in &self.doors {
            require_non_empty_id(&door.element_id, "door.element_id")?;
            require_non_negative_finite(door.clear_width_mm, &door.element_id, "clear_width_mm")?;
        }
        for corridor in &self.corridors {
            require_non_empty_id(&corridor.element_id, "corridor.element_id")?;
            require_non_negative_finite(
                corridor.clear_width_mm,
                &corridor.element_id,
                "clear_width_mm",
            )?;
        }
        for ramp in &self.ramps {
            require_non_empty_id(&ramp.element_id, "ramp.element_id")?;
            require_non_negative_finite(ramp.rise_mm, &ramp.element_id, "rise_mm")?;
            require_positive_finite(ramp.run_mm, &ramp.element_id, "run_mm")?;
        }
        for toilet in &self.accessible_toilets {
            require_non_empty_id(&toilet.element_id, "accessible_toilet.element_id")?;
            require_non_negative_finite(
                toilet.turning_diameter_mm,
                &toilet.element_id,
                "turning_diameter_mm",
            )?;
        }
        Ok(())
    }

    /// Validates habitable room parameters.
    pub fn validate_habitable(&self) -> Result<(), CodeError> {
        for room in &self.habitable_rooms {
            require_non_empty_id(&room.element_id, "habitable_room.element_id")?;
            require_positive_finite(room.floor_area_m2, &room.element_id, "floor_area_m2")?;
            require_non_negative_finite(
                room.natural_lighting_area_m2,
                &room.element_id,
                "natural_lighting_area_m2",
            )?;
            require_non_negative_finite(
                room.natural_ventilation_area_m2,
                &room.element_id,
                "natural_ventilation_area_m2",
            )?;
            require_non_negative_finite(
                room.ceiling_height_mm,
                &room.element_id,
                "ceiling_height_mm",
            )?;
        }
        Ok(())
    }
}

fn require_non_empty_id(value: &str, field: &str) -> Result<(), CodeError> {
    if value.trim().is_empty() {
        return Err(CodeError::MissingBuildingMetric(format!(
            "{field} must not be empty"
        )));
    }
    Ok(())
}

fn require_non_negative_finite(value: f64, element_id: &str, field: &str) -> Result<(), CodeError> {
    if !value.is_finite() || value < 0.0 {
        return Err(CodeError::MissingBuildingMetric(format!(
            "{element_id}.{field} must be finite and >= 0.0 (got {value})"
        )));
    }
    Ok(())
}

fn require_positive_finite(value: f64, element_id: &str, field: &str) -> Result<(), CodeError> {
    if !value.is_finite() || value <= 0.0 {
        return Err(CodeError::MissingBuildingMetric(format!(
            "{element_id}.{field} must be finite and > 0.0 (got {value})"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{BuildingComplianceInput, RampInput};
    use crate::error::CodeError;
    use crate::jurisdiction::{AuthorityId, JurisdictionId, PurposeGroup};

    #[test]
    fn rejects_non_positive_ramp_run_empty_project_and_invalid_ids() {
        let mut input = BuildingComplianceInput {
            project_name: "   ".to_owned(),
            jurisdiction: JurisdictionId::iso_baseline(),
            local_authority: AuthorityId::default_authority(),
            purpose_group: PurposeGroup::Office,
            topmost_occupied_floor_m: 12.0,
            sprinklered: false,
            has_fire_lift: false,
            has_dry_riser: false,
            has_wet_riser: false,
            compartments: Vec::new(),
            escape_routes: Vec::new(),
            staircases: Vec::new(),
            doors: Vec::new(),
            corridors: Vec::new(),
            ramps: Vec::new(),
            accessible_toilets: Vec::new(),
            habitable_rooms: Vec::new(),
        };
        assert!(matches!(
            input.validate(),
            Err(CodeError::MissingBuildingMetric(_))
        ));

        input.project_name = "Baseline Office".to_owned();
        input.jurisdiction = JurisdictionId("INVALID".to_owned());
        assert!(matches!(
            input.validate(),
            Err(CodeError::UnsupportedJurisdiction(_))
        ));

        input.jurisdiction = JurisdictionId::iso_baseline();
        input.ramps.push(RampInput {
            element_id: "RMP-01".to_owned(),
            node_id: None,
            global_id: None,
            rise_mm: 150.0,
            run_mm: 0.0,
        });
        assert!(matches!(
            input.validate(),
            Err(CodeError::MissingBuildingMetric(_))
        ));
    }
}
