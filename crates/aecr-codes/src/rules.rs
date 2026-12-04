//! Externalized JSON statutory rule packs for global baseline and regional building codes.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::error::CodeError;
use crate::jurisdiction::{AuthorityId, ClauseCitation, JurisdictionId, PurposeGroup};

const ISO_BASELINE_JSON: &str = include_str!("../../../data/packs/iso/baseline_building_code.json");
const MY_PENINSULAR_UBBL_JSON: &str =
    include_str!("../../../data/packs/my/peninsular_ubbl_1984_2021.json");
const MY_SARAWAK_SBO_JSON: &str = include_str!("../../../data/packs/my/sarawak_sbo_1994.json");
const MY_SABAH_BY_LAWS_JSON: &str = include_str!("../../../data/packs/my/sabah_by_laws.json");

const BUILTIN_IDS: [&str; 4] = [
    "iso-baseline",
    "my-peninsular-ubbl",
    "my-sarawak-sbo",
    "my-sabah-bylaws",
];

/// Travel distance limits (`m`) for a [`PurposeGroup`] under sprinklered and unsprinklered states.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TravelDistanceRule {
    /// Maximum dead-end travel distance in meters without automatic sprinklers.
    pub dead_end_unsprinklered_m: f64,
    /// Maximum dead-end travel distance in meters with automatic sprinklers.
    pub dead_end_sprinklered_m: f64,
    /// Maximum two-way (alternative exit) travel distance in meters without sprinklers.
    pub two_way_unsprinklered_m: f64,
    /// Maximum two-way (alternative exit) travel distance in meters with sprinklers.
    pub two_way_sprinklered_m: f64,
}

/// Compartment size and fire-resistance period rule for a [`PurposeGroup`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompartmentRule {
    /// Maximum permitted floor area of a single fire compartment in square meters (`m2`).
    pub max_floor_area_m2: f64,
    /// Minimum required fire resistance period (FRP) in hours.
    pub min_fire_resistance_hours: f64,
}

/// Minimum exit staircase width and exit count rule for a [`PurposeGroup`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StaircaseRule {
    /// Minimum clear staircase width in millimeters (`mm`).
    pub min_clear_width_mm: f64,
    /// Minimum required number of independent exit staircases for multi-storey buildings.
    pub min_exit_count: usize,
}

/// Single height-triggered fire installation rule (fire lift or wet riser).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HeightThresholdRule {
    /// Statutory clause citation governing this installation requirement.
    pub citation: ClauseCitation,
    /// Exclusive topmost occupied floor height threshold (`topmost_occupied_floor_m > threshold`).
    pub min_topmost_floor_m: f64,
}

/// Height-band rule governing dry rising fire mains (`min_exclusive < h <= max_inclusive`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DryRiserRule {
    /// Statutory clause citation governing dry riser provision.
    pub citation: ClauseCitation,
    /// Exclusive lower bound of topmost occupied floor height in meters (`m`).
    pub min_topmost_floor_exclusive_m: f64,
    /// Inclusive upper bound above which a wet riser supersedes a dry riser in meters (`m`).
    pub max_topmost_floor_inclusive_m: f64,
}

/// Statutory fire safety and active fire-protection compliance thresholds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FireSafetyRules {
    /// Citation for means-of-escape travel distance limits.
    pub travel_distance_citation: ClauseCitation,
    /// Travel distance limits keyed by [`PurposeGroup`].
    pub travel_distances: BTreeMap<PurposeGroup, TravelDistanceRule>,
    /// Citation for fire compartmentation area and fire-resistance rules.
    pub compartment_citation: ClauseCitation,
    /// Compartment floor area and fire resistance rules keyed by [`PurposeGroup`].
    pub compartments: BTreeMap<PurposeGroup, CompartmentRule>,
    /// Citation for exit staircase width and exit count rules.
    pub staircase_citation: ClauseCitation,
    /// Staircase requirements keyed by [`PurposeGroup`].
    pub staircases: BTreeMap<PurposeGroup, StaircaseRule>,
    /// Dedicated fireman/firefighters lift height threshold rule.
    pub fire_lift: HeightThresholdRule,
    /// Dry riser height-band threshold rule.
    pub dry_riser: DryRiserRule,
    /// Wet riser height threshold rule.
    pub wet_riser: HeightThresholdRule,
}

/// Universal design and accessibility thresholds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccessibilityRules {
    /// Citation for accessible ramp gradient rules.
    pub ramp_citation: ClauseCitation,
    /// Maximum ramp gradient expressed as run denominator `D` for `1:D` (e.g., `12.0` for `1:12`).
    pub max_ramp_gradient_denominator: f64,
    /// Citation for accessible door clear width rules.
    pub door_citation: ClauseCitation,
    /// Minimum clear opening width in millimeters (`mm`) for internal accessible doors.
    pub min_internal_door_clear_width_mm: f64,
    /// Minimum clear opening width in millimeters (`mm`) for main entrance accessible doors.
    pub min_main_entrance_door_clear_width_mm: f64,
    /// Citation for accessible corridor clear width rules.
    pub corridor_citation: ClauseCitation,
    /// Minimum unobstructed corridor width in millimeters (`mm`).
    pub min_corridor_clear_width_mm: f64,
    /// Citation for accessible toilet wheelchair turning circle rules.
    pub toilet_citation: ClauseCitation,
    /// Minimum unobstructed wheelchair turning diameter in millimeters (`mm`).
    pub min_accessible_toilet_turning_diameter_mm: f64,
}

/// Habitable room daylighting, natural ventilation, and ceiling height thresholds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HabitableRules {
    /// Citation for natural lighting area proportion rules.
    pub lighting_citation: ClauseCitation,
    /// Minimum glazed daylight opening area as a percentage of room floor area (`%`).
    pub min_natural_lighting_percent: f64,
    /// Citation for natural ventilation opening proportion rules.
    pub ventilation_citation: ClauseCitation,
    /// Minimum openable ventilation area as a percentage of room floor area (`%`).
    pub min_natural_ventilation_percent: f64,
    /// Citation for minimum clear room ceiling height rules.
    pub ceiling_height_citation: ClauseCitation,
    /// Minimum ceiling height in millimeters (`mm`) keyed by [`PurposeGroup`].
    pub min_ceiling_height_mm_by_purpose: BTreeMap<PurposeGroup, f64>,
}

/// Discretionary local-authority or qualified-person manual review clause.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ManualReviewClause {
    /// Stable machine-readable rule identifier emitted in findings.
    pub rule_id: String,
    /// Statutory or local-authority directive citation.
    pub citation: ClauseCitation,
    /// Optional minimum topmost occupied floor height (`m`) above which this review applies.
    pub min_topmost_floor_m: Option<f64>,
    /// Optional list of applicable [`PurposeGroup`] values (empty applies to all groups).
    pub purpose_groups: Vec<PurposeGroup>,
    /// Summary of the required authority or qualified-person submission action.
    pub required: String,
    /// Actionable guidance emitted with the [`ManualReview`](crate::report::Severity::ManualReview) finding.
    pub message: String,
}

/// Local authority manual-review overlay embedded within a [`StatutoryRulePack`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LocalOverlayRule {
    /// Official name of the local authority, municipality, or regulatory board.
    pub authority_name: String,
    /// Discretionary clauses surfaced as [`ManualReview`](crate::report::Severity::ManualReview) findings.
    pub manual_review_clauses: Vec<ManualReviewClause>,
}

/// Complete cited statutory compliance rule pack loaded from JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatutoryRulePack {
    /// Governing statutory jurisdiction identifier for this pack.
    pub jurisdiction: JurisdictionId,
    /// Human-readable pack title and edition summary.
    pub pack_name: String,
    /// Local authority identifiers supported by this rule pack (must contain `"default"`).
    pub supported_authorities: Vec<AuthorityId>,
    /// Fire safety and active protection rules.
    pub fire_safety: FireSafetyRules,
    /// Universal design and accessibility rules.
    pub accessibility: AccessibilityRules,
    /// Habitable room daylighting, ventilation, and ceiling height rules.
    pub statutory_habitable: HabitableRules,
    /// Local authority manual-review overlays keyed by authority identifier string.
    pub local_authority_overlays: BTreeMap<String, LocalOverlayRule>,
}

impl StatutoryRulePack {
    /// Parses and validates a [`StatutoryRulePack`] from a JSON string.
    pub fn from_json_str(json: &str) -> Result<Self, CodeError> {
        let pack: Self = serde_json::from_str(json)?;
        pack.validate()?;
        Ok(pack)
    }

    /// Loads an embedded built-in [`StatutoryRulePack`] by canonical identifier.
    ///
    /// Built-in identifiers are listed by [`StatutoryRulePack::builtin_ids`].
    pub fn builtin(id: &str) -> Result<Self, CodeError> {
        let raw = match id {
            "iso-baseline" => ISO_BASELINE_JSON,
            "my-peninsular-ubbl" => MY_PENINSULAR_UBBL_JSON,
            "my-sarawak-sbo" => MY_SARAWAK_SBO_JSON,
            "my-sabah-bylaws" => MY_SABAH_BY_LAWS_JSON,
            _ => {
                return Err(CodeError::UnsupportedJurisdiction(format!(
                    "unknown built-in statutory rule pack `{id}`"
                )));
            }
        };
        let pack = Self::from_json_str(raw)?;
        if pack.jurisdiction.as_str() != id {
            return Err(CodeError::InvalidRulePack(format!(
                "embedded pack jurisdiction `{}` does not match requested `{id}`",
                pack.jurisdiction
            )));
        }
        Ok(pack)
    }

    /// Returns all canonical built-in statutory rule pack identifiers.
    pub const fn builtin_ids() -> &'static [&'static str] {
        &BUILTIN_IDS
    }

    /// Returns `true` when `authority` is supported by this rule pack.
    pub fn supports_authority(&self, authority: &AuthorityId) -> bool {
        self.supported_authorities.iter().any(|a| a == authority)
    }

    /// Validates structural completeness, identifiers, citations, and threshold positivity.
    pub fn validate(&self) -> Result<(), CodeError> {
        if let Err(err) = self.jurisdiction.validate() {
            return Err(CodeError::InvalidRulePack(err.to_string()));
        }
        if self.pack_name.trim().is_empty() {
            return Err(CodeError::InvalidRulePack(
                "pack_name must not be empty".to_owned(),
            ));
        }

        validate_supported_authorities(&self.supported_authorities)?;
        validate_fire_safety(&self.fire_safety)?;
        validate_purpose_groups(&self.fire_safety, &self.statutory_habitable)?;
        validate_accessibility(&self.accessibility)?;
        validate_habitable(&self.statutory_habitable)?;
        validate_overlays(&self.supported_authorities, &self.local_authority_overlays)?;

        Ok(())
    }
}

fn validate_supported_authorities(authorities: &[AuthorityId]) -> Result<(), CodeError> {
    let mut seen = BTreeSet::new();
    for authority in authorities {
        if let Err(err) = authority.validate() {
            return Err(CodeError::InvalidRulePack(err.to_string()));
        }
        if !seen.insert(authority.as_str()) {
            return Err(CodeError::InvalidRulePack(format!(
                "duplicate supported_authorities entry `{authority}`"
            )));
        }
    }
    if !seen.contains(AuthorityId::DEFAULT) {
        return Err(CodeError::InvalidRulePack(format!(
            "supported_authorities must include `{}`",
            AuthorityId::DEFAULT
        )));
    }
    Ok(())
}

fn validate_fire_safety(fire: &FireSafetyRules) -> Result<(), CodeError> {
    validate_citation(&fire.travel_distance_citation, "travel_distance")?;
    validate_citation(&fire.compartment_citation, "compartment")?;
    validate_citation(&fire.staircase_citation, "staircase")?;
    validate_citation(&fire.fire_lift.citation, "fire_lift")?;
    validate_citation(&fire.dry_riser.citation, "dry_riser")?;
    validate_citation(&fire.wet_riser.citation, "wet_riser")?;

    validate_positive(
        fire.fire_lift.min_topmost_floor_m,
        "fire_lift.min_topmost_floor_m",
    )?;
    validate_positive(
        fire.dry_riser.min_topmost_floor_exclusive_m,
        "dry_riser.min_topmost_floor_exclusive_m",
    )?;
    validate_positive(
        fire.dry_riser.max_topmost_floor_inclusive_m,
        "dry_riser.max_topmost_floor_inclusive_m",
    )?;
    if fire.dry_riser.max_topmost_floor_inclusive_m < fire.dry_riser.min_topmost_floor_exclusive_m {
        return Err(CodeError::InvalidRulePack(
            "dry_riser max_topmost_floor_inclusive_m must be >= min_topmost_floor_exclusive_m"
                .to_owned(),
        ));
    }
    validate_positive(
        fire.wet_riser.min_topmost_floor_m,
        "wet_riser.min_topmost_floor_m",
    )
}

fn validate_purpose_groups(
    fire: &FireSafetyRules,
    habitable: &HabitableRules,
) -> Result<(), CodeError> {
    for group in PurposeGroup::all() {
        let td = fire.travel_distances.get(&group).ok_or_else(|| {
            CodeError::InvalidRulePack(format!("missing travel_distances entry for {group:?}"))
        })?;
        validate_positive(td.dead_end_unsprinklered_m, "dead_end_unsprinklered_m")?;
        validate_positive(td.dead_end_sprinklered_m, "dead_end_sprinklered_m")?;
        validate_positive(td.two_way_unsprinklered_m, "two_way_unsprinklered_m")?;
        validate_positive(td.two_way_sprinklered_m, "two_way_sprinklered_m")?;

        let comp = fire.compartments.get(&group).ok_or_else(|| {
            CodeError::InvalidRulePack(format!("missing compartments entry for {group:?}"))
        })?;
        validate_positive(comp.max_floor_area_m2, "max_floor_area_m2")?;
        validate_positive(comp.min_fire_resistance_hours, "min_fire_resistance_hours")?;

        let stair = fire.staircases.get(&group).ok_or_else(|| {
            CodeError::InvalidRulePack(format!("missing staircases entry for {group:?}"))
        })?;
        validate_positive(stair.min_clear_width_mm, "min_clear_width_mm")?;
        if stair.min_exit_count == 0 {
            return Err(CodeError::InvalidRulePack(format!(
                "staircases[{group:?}].min_exit_count must be >= 1"
            )));
        }

        let ceiling_mm = habitable
            .min_ceiling_height_mm_by_purpose
            .get(&group)
            .copied()
            .ok_or_else(|| {
                CodeError::InvalidRulePack(format!(
                    "missing min_ceiling_height_mm_by_purpose entry for {group:?}"
                ))
            })?;
        validate_positive(ceiling_mm, "min_ceiling_height_mm_by_purpose")?;
    }
    Ok(())
}

fn validate_accessibility(acc: &AccessibilityRules) -> Result<(), CodeError> {
    validate_citation(&acc.ramp_citation, "ramp")?;
    validate_citation(&acc.door_citation, "door")?;
    validate_citation(&acc.corridor_citation, "corridor")?;
    validate_citation(&acc.toilet_citation, "toilet")?;
    validate_positive(
        acc.max_ramp_gradient_denominator,
        "max_ramp_gradient_denominator",
    )?;
    validate_positive(
        acc.min_internal_door_clear_width_mm,
        "min_internal_door_clear_width_mm",
    )?;
    validate_positive(
        acc.min_main_entrance_door_clear_width_mm,
        "min_main_entrance_door_clear_width_mm",
    )?;
    validate_positive(
        acc.min_corridor_clear_width_mm,
        "min_corridor_clear_width_mm",
    )?;
    validate_positive(
        acc.min_accessible_toilet_turning_diameter_mm,
        "min_accessible_toilet_turning_diameter_mm",
    )
}

fn validate_habitable(hab: &HabitableRules) -> Result<(), CodeError> {
    validate_citation(&hab.lighting_citation, "lighting")?;
    validate_citation(&hab.ventilation_citation, "ventilation")?;
    validate_citation(&hab.ceiling_height_citation, "ceiling_height")?;
    validate_positive(
        hab.min_natural_lighting_percent,
        "min_natural_lighting_percent",
    )?;
    validate_positive(
        hab.min_natural_ventilation_percent,
        "min_natural_ventilation_percent",
    )
}

fn validate_overlays(
    supported_authorities: &[AuthorityId],
    overlays: &BTreeMap<String, LocalOverlayRule>,
) -> Result<(), CodeError> {
    if !overlays.contains_key(AuthorityId::DEFAULT) {
        return Err(CodeError::InvalidRulePack(format!(
            "local_authority_overlays must contain `{}`",
            AuthorityId::DEFAULT
        )));
    }

    for (authority_key, overlay) in overlays {
        if let Err(err) = AuthorityId::parse(authority_key) {
            return Err(CodeError::InvalidRulePack(format!(
                "invalid local_authority_overlays key `{authority_key}`: {err}"
            )));
        }
        if !supported_authorities
            .iter()
            .any(|auth| auth.as_str() == authority_key)
        {
            return Err(CodeError::InvalidRulePack(format!(
                "overlay `{authority_key}` is not listed in supported_authorities"
            )));
        }
        if overlay.authority_name.trim().is_empty() {
            return Err(CodeError::InvalidRulePack(format!(
                "overlay `{authority_key}` authority_name must not be empty"
            )));
        }
        for clause in &overlay.manual_review_clauses {
            if clause.rule_id.trim().is_empty() {
                return Err(CodeError::InvalidRulePack(format!(
                    "overlay `{authority_key}` has empty manual review rule_id"
                )));
            }
            validate_citation(&clause.citation, &clause.rule_id)?;
            if let Some(min_h) = clause.min_topmost_floor_m {
                validate_positive_prefixed(min_h, &clause.rule_id, "min_topmost_floor_m")?;
            }
        }
    }

    Ok(())
}

fn validate_citation(citation: &ClauseCitation, context: &str) -> Result<(), CodeError> {
    if citation.statute.trim().is_empty()
        || citation.clause.trim().is_empty()
        || citation.edition.trim().is_empty()
    {
        return Err(CodeError::InvalidRulePack(format!(
            "citation for {context} must have non-empty statute, clause, and edition"
        )));
    }
    Ok(())
}

fn validate_positive(value: f64, label: &str) -> Result<(), CodeError> {
    if !value.is_finite() || value <= 0.0 {
        return Err(CodeError::InvalidRulePack(format!(
            "{label} must be finite and > 0.0 (got {value})"
        )));
    }
    Ok(())
}

fn validate_positive_prefixed(value: f64, prefix: &str, field: &str) -> Result<(), CodeError> {
    if !value.is_finite() || value <= 0.0 {
        return Err(CodeError::InvalidRulePack(format!(
            "{prefix}.{field} must be finite and > 0.0 (got {value})"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{LocalOverlayRule, ManualReviewClause, StatutoryRulePack};
    use crate::error::CodeError;
    use crate::jurisdiction::{AuthorityId, ClauseCitation, JurisdictionId};

    #[test]
    fn all_builtin_packs_load_and_validate() -> Result<(), CodeError> {
        let ids = StatutoryRulePack::builtin_ids();
        assert_eq!(
            ids,
            [
                "iso-baseline",
                "my-peninsular-ubbl",
                "my-sarawak-sbo",
                "my-sabah-bylaws",
            ]
            .as_slice()
        );
        for &id in ids {
            let pack = StatutoryRulePack::builtin(id)?;
            assert_eq!(pack.jurisdiction.as_str(), id);
            assert!(pack.supports_authority(&AuthorityId::default_authority()));
        }

        let unknown = StatutoryRulePack::builtin("unknown-pack");
        assert!(matches!(
            unknown,
            Err(CodeError::UnsupportedJurisdiction(_))
        ));
        Ok(())
    }

    #[test]
    fn loads_custom_user_defined_json_pack() -> Result<(), CodeError> {
        let mut custom = StatutoryRulePack::builtin("iso-baseline")?;
        custom.jurisdiction = JurisdictionId::new("eu-sample")?;
        custom.pack_name = "Synthetic EU Sample Building Code Pack".to_owned();
        custom
            .supported_authorities
            .push(AuthorityId::new("de-berlin")?);
        custom.local_authority_overlays.insert(
            "de-berlin".to_owned(),
            LocalOverlayRule {
                authority_name: "Berlin Bauaufsicht".to_owned(),
                manual_review_clauses: vec![ManualReviewClause {
                    rule_id: "EU_BERLIN_SOLAR_ROOF".to_owned(),
                    citation: ClauseCitation::new(
                        "Solargesetz Berlin",
                        "Section 3",
                        "2023 Edition",
                    ),
                    min_topmost_floor_m: None,
                    purpose_groups: Vec::new(),
                    required: "Solar roof readiness verification".to_owned(),
                    message: "Verify solar PV roof coverage under Berlin municipal rules."
                        .to_owned(),
                }],
            },
        );

        let json = serde_json::to_string_pretty(&custom)?;
        let reloaded = StatutoryRulePack::from_json_str(&json)?;
        assert_eq!(reloaded.jurisdiction.as_str(), "eu-sample");
        assert!(reloaded.supports_authority(&AuthorityId::new("de-berlin")?));
        assert!(reloaded.local_authority_overlays.contains_key("de-berlin"));
        Ok(())
    }

    #[test]
    fn rejects_invalid_json_negative_thresholds_and_bad_authorities() -> Result<(), CodeError> {
        let bad_json = StatutoryRulePack::from_json_str("{not valid json");
        assert!(matches!(bad_json, Err(CodeError::Json(_))));

        let base = StatutoryRulePack::builtin("iso-baseline")?;

        let mut negative = base.clone();
        negative.accessibility.min_corridor_clear_width_mm = -10.0;
        let bad_threshold = StatutoryRulePack::from_json_str(&serde_json::to_string(&negative)?);
        assert!(matches!(bad_threshold, Err(CodeError::InvalidRulePack(_))));

        let mut missing_default_auth = base.clone();
        missing_default_auth.supported_authorities.clear();
        let bad_auths =
            StatutoryRulePack::from_json_str(&serde_json::to_string(&missing_default_auth)?);
        assert!(matches!(bad_auths, Err(CodeError::InvalidRulePack(_))));

        let mut unlisted_overlay = base.clone();
        unlisted_overlay.local_authority_overlays.insert(
            "gla".to_owned(),
            LocalOverlayRule {
                authority_name: "Greater London Authority".to_owned(),
                manual_review_clauses: Vec::new(),
            },
        );
        let bad_overlay =
            StatutoryRulePack::from_json_str(&serde_json::to_string(&unlisted_overlay)?);
        assert!(matches!(bad_overlay, Err(CodeError::InvalidRulePack(_))));

        let mut invalid_jurisdiction = base;
        invalid_jurisdiction.jurisdiction = JurisdictionId(String::new());
        let bad_id =
            StatutoryRulePack::from_json_str(&serde_json::to_string(&invalid_jurisdiction)?);
        assert!(matches!(bad_id, Err(CodeError::InvalidRulePack(_))));
        Ok(())
    }
}
