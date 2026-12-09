//! Layered building code stacks, JSON/TOML amendment merging, field provenance, and MEP sizing tables.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::error::CodeError;
use crate::jurisdiction::{AuthorityId, ClauseCitation, JurisdictionId, PurposeGroup};
use crate::model::BuildingComplianceInput;
use crate::report::ComplianceReport;
use crate::rules::{LocalOverlayRule, ManualReviewClause, StatutoryRulePack};
use crate::statutory::ComplianceEngine;

const ISO_MEP_SIZING_TABLES_JSON: &str = include_str!("../packs/iso/mep_sizing_tables.json");

/// Precedence tier of a layered building code amendment.
///
/// Layers merge strictly in ascending variant order:
/// `Base -> NationalAnnex -> MunicipalOrUtility -> Project`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum CodeLayerTier {
    /// International or model baseline code layer.
    Base,
    /// National adoption or statutory national annex layer.
    NationalAnnex,
    /// Municipal authority, state ordinance, or utility provider overlay.
    MunicipalOrUtility,
    /// Project-specific client brief or stricter employer requirement layer.
    Project,
}

impl fmt::Display for CodeLayerTier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::Base => "Base",
            Self::NationalAnnex => "NationalAnnex",
            Self::MunicipalOrUtility => "MunicipalOrUtility",
            Self::Project => "Project",
        };
        f.write_str(label)
    }
}

/// Serialization format of a raw [`CodeAmendmentLayer`] document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CodeAmendmentFormat {
    /// Standard JSON amendment payload.
    Json,
    /// Standard TOML amendment payload.
    Toml,
}

/// MEP engineering design limits governed by statutory and utility building codes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MepCodeLimits {
    /// Governing citation for the MEP code limits.
    pub citation: ClauseCitation,
    /// Maximum domestic water pipe velocity in meters per second (`m/s`).
    pub max_water_velocity_m_s: f64,
    /// Minimum gravity drainage pipe gradient as a percentage (`%`).
    pub min_drainage_slope_percent: f64,
    /// Minimum potable water supply pressure at fixtures in kilopascals (`kPa`).
    pub min_supply_pressure_kpa: f64,
    /// Maximum potable water supply pressure at fixtures in kilopascals (`kPa`).
    pub max_supply_pressure_kpa: f64,
    /// Maximum voltage drop on lighting final circuits as a percentage (`%`).
    pub max_voltage_drop_lighting_percent: f64,
    /// Maximum voltage drop on power final circuits as a percentage (`%`).
    pub max_voltage_drop_power_percent: f64,
    /// Maximum HVAC branch duct air velocity in meters per second (`m/s`).
    pub max_duct_velocity_m_s: f64,
    /// Minimum outdoor fresh air supply per occupant in liters per second (`L/s`).
    pub min_fresh_air_l_s_per_person: f64,
}

impl MepCodeLimits {
    /// Returns ISO/IEC-aligned baseline MEP engineering limits.
    pub fn iso_baseline() -> Self {
        Self {
            citation: ClauseCitation::new(
                "ISO 17772-1 / EN 806-3 / IEC 60364-5-52 MEP Baseline",
                "Water Velocity, Pressure, Drainage, Voltage Drop & Fresh Air Limits",
                "ISO/IEC Baseline",
            ),
            max_water_velocity_m_s: 2.0,
            min_drainage_slope_percent: 1.0,
            min_supply_pressure_kpa: 100.0,
            max_supply_pressure_kpa: 500.0,
            max_voltage_drop_lighting_percent: 3.0,
            max_voltage_drop_power_percent: 5.0,
            max_duct_velocity_m_s: 6.0,
            min_fresh_air_l_s_per_person: 10.0,
        }
    }

    /// Validates citation non-emptiness, finite positive thresholds, and pressure band ordering.
    pub fn validate(&self) -> Result<(), CodeError> {
        validate_citation_fields(&self.citation, "mep_limits.citation")?;
        validate_positive_f64(
            self.max_water_velocity_m_s,
            "mep_limits.max_water_velocity_m_s",
        )?;
        validate_positive_f64(
            self.min_drainage_slope_percent,
            "mep_limits.min_drainage_slope_percent",
        )?;
        validate_positive_f64(
            self.min_supply_pressure_kpa,
            "mep_limits.min_supply_pressure_kpa",
        )?;
        validate_positive_f64(
            self.max_supply_pressure_kpa,
            "mep_limits.max_supply_pressure_kpa",
        )?;
        if self.max_supply_pressure_kpa < self.min_supply_pressure_kpa {
            return Err(CodeError::InvalidRulePack(
                "mep_limits.max_supply_pressure_kpa must be >= min_supply_pressure_kpa".to_owned(),
            ));
        }
        validate_positive_f64(
            self.max_voltage_drop_lighting_percent,
            "mep_limits.max_voltage_drop_lighting_percent",
        )?;
        validate_positive_f64(
            self.max_voltage_drop_power_percent,
            "mep_limits.max_voltage_drop_power_percent",
        )?;
        validate_positive_f64(
            self.max_duct_velocity_m_s,
            "mep_limits.max_duct_velocity_m_s",
        )?;
        validate_positive_f64(
            self.min_fresh_air_l_s_per_person,
            "mep_limits.min_fresh_air_l_s_per_person",
        )?;
        Ok(())
    }
}

impl Default for MepCodeLimits {
    fn default() -> Self {
        Self::iso_baseline()
    }
}

/// Strict citation replacement payload rejecting unknown keys during deserialization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClauseCitationAmendment {
    /// Statute, building code, ordinance, or technical standard title.
    pub statute: String,
    /// Specific section, clause, schedule, or article reference.
    pub clause: String,
    /// Gazette edition, amendment reference, or standard publication year.
    pub edition: String,
}

impl ClauseCitationAmendment {
    /// Converts this amendment into a [`ClauseCitation`].
    pub fn into_citation(self) -> ClauseCitation {
        ClauseCitation::new(self.statute, self.clause, self.edition)
    }

    fn validate(&self, context: &str) -> Result<(), CodeError> {
        if self.statute.trim().is_empty()
            || self.clause.trim().is_empty()
            || self.edition.trim().is_empty()
        {
            return Err(CodeError::InvalidRulePack(format!(
                "citation for {context} must have non-empty statute, clause, and edition"
            )));
        }
        Ok(())
    }
}

/// Partial override for a single [`PurposeGroup`] travel distance rule.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TravelDistanceAmendment {
    /// Override for maximum unsprinklered dead-end travel distance (`m`).
    #[serde(default)]
    pub dead_end_unsprinklered_m: Option<f64>,
    /// Override for maximum sprinklered dead-end travel distance (`m`).
    #[serde(default)]
    pub dead_end_sprinklered_m: Option<f64>,
    /// Override for maximum unsprinklered two-way travel distance (`m`).
    #[serde(default)]
    pub two_way_unsprinklered_m: Option<f64>,
    /// Override for maximum sprinklered two-way travel distance (`m`).
    #[serde(default)]
    pub two_way_sprinklered_m: Option<f64>,
}

/// Partial override for a single [`PurposeGroup`] fire compartment rule.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompartmentAmendment {
    /// Override for maximum single compartment floor area (`m2`).
    #[serde(default)]
    pub max_floor_area_m2: Option<f64>,
    /// Override for minimum fire resistance period (`hours`).
    #[serde(default)]
    pub min_fire_resistance_hours: Option<f64>,
}

/// Partial override for a single [`PurposeGroup`] exit staircase rule.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StaircaseAmendment {
    /// Override for minimum clear staircase width (`mm`).
    #[serde(default)]
    pub min_clear_width_mm: Option<f64>,
    /// Override for minimum required independent exit staircases.
    #[serde(default)]
    pub min_exit_count: Option<usize>,
}

/// Partial override for a height-triggered fire installation rule.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeightThresholdAmendment {
    /// Replacement statutory clause citation.
    #[serde(default)]
    pub citation: Option<ClauseCitationAmendment>,
    /// Override for topmost occupied floor height threshold (`m`).
    #[serde(default)]
    pub min_topmost_floor_m: Option<f64>,
}

/// Partial override for a dry rising fire main height-band rule.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DryRiserAmendment {
    /// Replacement statutory clause citation.
    #[serde(default)]
    pub citation: Option<ClauseCitationAmendment>,
    /// Override for exclusive lower height bound (`m`).
    #[serde(default)]
    pub min_topmost_floor_exclusive_m: Option<f64>,
    /// Override for inclusive upper height bound (`m`).
    #[serde(default)]
    pub max_topmost_floor_inclusive_m: Option<f64>,
}

/// Partial fire-safety overrides inside a [`CodeAmendmentLayer`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FireSafetyAmendment {
    /// Replacement citation for travel distance rules.
    #[serde(default)]
    pub travel_distance_citation: Option<ClauseCitationAmendment>,
    /// Per-occupancy travel distance threshold overrides.
    #[serde(default)]
    pub travel_distances: BTreeMap<PurposeGroup, TravelDistanceAmendment>,
    /// Replacement citation for fire compartmentation rules.
    #[serde(default)]
    pub compartment_citation: Option<ClauseCitationAmendment>,
    /// Per-occupancy compartment threshold overrides.
    #[serde(default)]
    pub compartments: BTreeMap<PurposeGroup, CompartmentAmendment>,
    /// Replacement citation for exit staircase rules.
    #[serde(default)]
    pub staircase_citation: Option<ClauseCitationAmendment>,
    /// Per-occupancy exit staircase threshold overrides.
    #[serde(default)]
    pub staircases: BTreeMap<PurposeGroup, StaircaseAmendment>,
    /// Partial override for the firefighters lift height threshold.
    #[serde(default)]
    pub fire_lift: Option<HeightThresholdAmendment>,
    /// Partial override for the dry riser height-band rule.
    #[serde(default)]
    pub dry_riser: Option<DryRiserAmendment>,
    /// Partial override for the wet riser height threshold.
    #[serde(default)]
    pub wet_riser: Option<HeightThresholdAmendment>,
}

/// Partial universal-design and accessibility overrides inside a [`CodeAmendmentLayer`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccessibilityAmendment {
    /// Replacement citation for ramp gradient rules.
    #[serde(default)]
    pub ramp_citation: Option<ClauseCitationAmendment>,
    /// Override for maximum ramp gradient run denominator (`1:D`).
    #[serde(default)]
    pub max_ramp_gradient_denominator: Option<f64>,
    /// Replacement citation for door clear width rules.
    #[serde(default)]
    pub door_citation: Option<ClauseCitationAmendment>,
    /// Override for minimum internal door clear width (`mm`).
    #[serde(default)]
    pub min_internal_door_clear_width_mm: Option<f64>,
    /// Override for minimum main entrance door clear width (`mm`).
    #[serde(default)]
    pub min_main_entrance_door_clear_width_mm: Option<f64>,
    /// Replacement citation for corridor width rules.
    #[serde(default)]
    pub corridor_citation: Option<ClauseCitationAmendment>,
    /// Override for minimum corridor clear width (`mm`).
    #[serde(default)]
    pub min_corridor_clear_width_mm: Option<f64>,
    /// Replacement citation for accessible toilet turning circle rules.
    #[serde(default)]
    pub toilet_citation: Option<ClauseCitationAmendment>,
    /// Override for minimum accessible toilet turning diameter (`mm`).
    #[serde(default)]
    pub min_accessible_toilet_turning_diameter_mm: Option<f64>,
}

/// Partial habitable room overrides inside a [`CodeAmendmentLayer`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HabitableAmendment {
    /// Replacement citation for natural lighting rules.
    #[serde(default)]
    pub lighting_citation: Option<ClauseCitationAmendment>,
    /// Override for minimum natural lighting proportion (`%`).
    #[serde(default)]
    pub min_natural_lighting_percent: Option<f64>,
    /// Replacement citation for natural ventilation rules.
    #[serde(default)]
    pub ventilation_citation: Option<ClauseCitationAmendment>,
    /// Override for minimum natural ventilation proportion (`%`).
    #[serde(default)]
    pub min_natural_ventilation_percent: Option<f64>,
    /// Replacement citation for minimum ceiling height rules.
    #[serde(default)]
    pub ceiling_height_citation: Option<ClauseCitationAmendment>,
    /// Per-occupancy minimum ceiling height overrides (`mm`).
    #[serde(default)]
    pub min_ceiling_height_mm_by_purpose: BTreeMap<PurposeGroup, f64>,
}

/// Strict manual review clause payload inside a [`LocalOverlayAmendment`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManualReviewClauseAmendment {
    /// Stable machine-readable rule identifier emitted in findings.
    pub rule_id: String,
    /// Statutory or local-authority directive citation.
    pub citation: ClauseCitationAmendment,
    /// Optional minimum topmost occupied floor height (`m`) above which this review applies.
    #[serde(default)]
    pub min_topmost_floor_m: Option<f64>,
    /// Optional list of applicable [`PurposeGroup`] values (empty applies to all groups).
    #[serde(default)]
    pub purpose_groups: Vec<PurposeGroup>,
    /// Summary of the required authority or qualified-person submission action.
    pub required: String,
    /// Actionable guidance emitted with the manual review finding.
    pub message: String,
}

impl ManualReviewClauseAmendment {
    fn into_clause(self) -> ManualReviewClause {
        ManualReviewClause {
            rule_id: self.rule_id,
            citation: self.citation.into_citation(),
            min_topmost_floor_m: self.min_topmost_floor_m,
            purpose_groups: self.purpose_groups,
            required: self.required,
            message: self.message,
        }
    }
}

/// Strict local authority overlay amendment adding or updating manual-review clauses.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalOverlayAmendment {
    /// Official name of the local authority, municipality, or regulatory board.
    #[serde(default)]
    pub authority_name: Option<String>,
    /// Discretionary clauses appended or replaced by `rule_id`.
    #[serde(default)]
    pub manual_review_clauses: Vec<ManualReviewClauseAmendment>,
}

/// Partial MEP code limit overrides inside a [`CodeAmendmentLayer`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MepCodeLimitsAmendment {
    /// Replacement citation for MEP code limits.
    #[serde(default)]
    pub citation: Option<ClauseCitationAmendment>,
    /// Override for maximum domestic water velocity (`m/s`).
    #[serde(default)]
    pub max_water_velocity_m_s: Option<f64>,
    /// Override for minimum drainage slope (`%`).
    #[serde(default)]
    pub min_drainage_slope_percent: Option<f64>,
    /// Override for minimum supply pressure (`kPa`).
    #[serde(default)]
    pub min_supply_pressure_kpa: Option<f64>,
    /// Override for maximum supply pressure (`kPa`).
    #[serde(default)]
    pub max_supply_pressure_kpa: Option<f64>,
    /// Override for maximum lighting circuit voltage drop (`%`).
    #[serde(default)]
    pub max_voltage_drop_lighting_percent: Option<f64>,
    /// Override for maximum power circuit voltage drop (`%`).
    #[serde(default)]
    pub max_voltage_drop_power_percent: Option<f64>,
    /// Override for maximum HVAC branch duct velocity (`m/s`).
    #[serde(default)]
    pub max_duct_velocity_m_s: Option<f64>,
    /// Override for minimum outdoor fresh air per person (`L/s`).
    #[serde(default)]
    pub min_fresh_air_l_s_per_person: Option<f64>,
}

/// Single strictly-typed building code amendment layer in JSON or TOML.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodeAmendmentLayer {
    /// Precedence tier controlling merge order.
    pub tier: CodeLayerTier,
    /// Stable identifier of this amendment layer (for example, `"my-national-annex-2021"`).
    pub layer_id: String,
    /// Optional human-readable description of this amendment layer.
    #[serde(default)]
    pub description: Option<String>,
    /// Optional replacement jurisdiction identifier.
    #[serde(default)]
    pub jurisdiction: Option<JurisdictionId>,
    /// Optional replacement pack title.
    #[serde(default)]
    pub pack_name: Option<String>,
    /// Additional local authorities to register as supported.
    #[serde(default)]
    pub add_supported_authorities: Vec<AuthorityId>,
    /// Optional fire-safety rule overrides.
    #[serde(default)]
    pub fire_safety: Option<FireSafetyAmendment>,
    /// Optional accessibility rule overrides.
    #[serde(default)]
    pub accessibility: Option<AccessibilityAmendment>,
    /// Optional habitable room rule overrides.
    #[serde(default)]
    pub statutory_habitable: Option<HabitableAmendment>,
    /// Optional local-authority manual review overlay additions or updates.
    #[serde(default)]
    pub local_authority_overlays: BTreeMap<String, LocalOverlayAmendment>,
    /// Optional MEP engineering code limit overrides.
    #[serde(default)]
    pub mep_limits: Option<MepCodeLimitsAmendment>,
}

impl CodeAmendmentLayer {
    /// Parses and validates a [`CodeAmendmentLayer`] from JSON or TOML text.
    ///
    /// Unknown keys fail immediately due to `#[serde(deny_unknown_fields)]`.
    pub fn from_str_with_format(raw: &str, format: CodeAmendmentFormat) -> Result<Self, CodeError> {
        let layer: Self = match format {
            CodeAmendmentFormat::Json => serde_json::from_str(raw)?,
            CodeAmendmentFormat::Toml => toml::from_str(raw).map_err(|err| {
                CodeError::InvalidRulePack(format!("TOML amendment parse error: {err}"))
            })?,
        };
        layer.validate()?;
        Ok(layer)
    }

    /// Parses and validates a [`CodeAmendmentLayer`] from a JSON string.
    pub fn from_json_str(raw: &str) -> Result<Self, CodeError> {
        Self::from_str_with_format(raw, CodeAmendmentFormat::Json)
    }

    /// Parses and validates a [`CodeAmendmentLayer`] from a TOML string.
    pub fn from_toml_str(raw: &str) -> Result<Self, CodeError> {
        Self::from_str_with_format(raw, CodeAmendmentFormat::Toml)
    }

    /// Validates amendment identifiers, non-empty citations, and threshold positivity.
    pub fn validate(&self) -> Result<(), CodeError> {
        if self.layer_id.trim().is_empty() {
            return Err(CodeError::InvalidRulePack(
                "amendment layer_id must not be empty".to_owned(),
            ));
        }
        if let Some(jur) = &self.jurisdiction
            && let Err(err) = jur.validate()
        {
            return Err(CodeError::InvalidRulePack(err.to_string()));
        }
        if let Some(name) = &self.pack_name
            && name.trim().is_empty()
        {
            return Err(CodeError::InvalidRulePack(
                "amendment pack_name must not be empty".to_owned(),
            ));
        }
        for auth in &self.add_supported_authorities {
            if let Err(err) = auth.validate() {
                return Err(CodeError::InvalidRulePack(err.to_string()));
            }
        }
        if let Some(fire) = &self.fire_safety {
            validate_fire_amendment(fire)?;
        }
        if let Some(acc) = &self.accessibility {
            validate_accessibility_amendment(acc)?;
        }
        if let Some(hab) = &self.statutory_habitable {
            validate_habitable_amendment(hab)?;
        }
        for (auth_key, overlay) in &self.local_authority_overlays {
            if let Err(err) = AuthorityId::parse(auth_key) {
                return Err(CodeError::InvalidRulePack(format!(
                    "invalid overlay authority key `{auth_key}`: {err}"
                )));
            }
            if let Some(name) = &overlay.authority_name
                && name.trim().is_empty()
            {
                return Err(CodeError::InvalidRulePack(format!(
                    "overlay `{auth_key}` authority_name must not be empty"
                )));
            }
            for clause in &overlay.manual_review_clauses {
                if clause.rule_id.trim().is_empty() {
                    return Err(CodeError::InvalidRulePack(format!(
                        "overlay `{auth_key}` manual review rule_id must not be empty"
                    )));
                }
                clause.citation.validate(&clause.rule_id)?;
                if let Some(min_h) = clause.min_topmost_floor_m {
                    validate_positive_f64(
                        min_h,
                        &format!("{}.min_topmost_floor_m", clause.rule_id),
                    )?;
                }
            }
        }
        if let Some(mep) = &self.mep_limits {
            validate_mep_amendment(mep)?;
        }
        Ok(())
    }
}

/// Resolved statutory rule pack and MEP limits produced by merging a [`LayeredCodeStack`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedLayeredPack {
    /// Merged and validated statutory building code rule pack.
    pub pack: StatutoryRulePack,
    /// Merged and validated MEP engineering code limits.
    pub mep_limits: MepCodeLimits,
    /// Ordered audit trail of `(tier, layer_id)` applied during resolution.
    pub applied_layers: Vec<(CodeLayerTier, String)>,
    /// Per-field provenance map recording the winning [`CodeLayerTier`] for each dotted field path.
    pub provenance: BTreeMap<String, CodeLayerTier>,
}

impl ResolvedLayeredPack {
    /// Returns the winning [`CodeLayerTier`] for a dotted field path, if tracked.
    pub fn provenance_of(&self, field_path: &str) -> Option<CodeLayerTier> {
        self.provenance.get(field_path).copied()
    }

    /// Evaluates `input` against the resolved [`StatutoryRulePack`].
    pub fn evaluate(&self, input: &BuildingComplianceInput) -> Result<ComplianceReport, CodeError> {
        ComplianceEngine::evaluate(input, &self.pack)
    }
}

/// Composable stack of a base [`StatutoryRulePack`] and tiered [`CodeAmendmentLayer`] overlays.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayeredCodeStack {
    base: StatutoryRulePack,
    base_mep_limits: MepCodeLimits,
    layers: Vec<CodeAmendmentLayer>,
}

impl LayeredCodeStack {
    /// Creates a new [`LayeredCodeStack`] anchored on a validated base [`StatutoryRulePack`].
    pub fn new(base: StatutoryRulePack) -> Result<Self, CodeError> {
        base.validate()?;
        Ok(Self {
            base,
            base_mep_limits: MepCodeLimits::iso_baseline(),
            layers: Vec::new(),
        })
    }

    /// Creates a [`LayeredCodeStack`] anchored on a built-in [`StatutoryRulePack`] by identifier.
    pub fn from_builtin(id: &str) -> Result<Self, CodeError> {
        let base = StatutoryRulePack::builtin(id)?;
        Self::new(base)
    }

    /// Replaces the baseline [`MepCodeLimits`] after validating them.
    pub fn with_base_mep_limits(mut self, limits: MepCodeLimits) -> Result<Self, CodeError> {
        limits.validate()?;
        self.base_mep_limits = limits;
        Ok(self)
    }

    /// Validates and appends a [`CodeAmendmentLayer`] to this stack.
    pub fn add_layer(&mut self, layer: CodeAmendmentLayer) -> Result<(), CodeError> {
        layer.validate()?;
        self.layers.push(layer);
        Ok(())
    }

    /// Parses, validates, and appends a raw JSON or TOML amendment layer to this stack.
    pub fn add_layer_str(
        &mut self,
        raw: &str,
        format: CodeAmendmentFormat,
    ) -> Result<(), CodeError> {
        let layer = CodeAmendmentLayer::from_str_with_format(raw, format)?;
        self.layers.push(layer);
        Ok(())
    }

    /// Returns the currently registered amendment layers in insertion order.
    pub fn layers(&self) -> &[CodeAmendmentLayer] {
        &self.layers
    }

    /// Sorts all layers strictly by `Base -> NationalAnnex -> MunicipalOrUtility -> Project`,
    /// merges overrides with per-field provenance tracking, and validates the resolved pack.
    pub fn resolve(&self) -> Result<ResolvedLayeredPack, CodeError> {
        self.base.validate()?;
        self.base_mep_limits.validate()?;

        let mut sorted_layers = self.layers.clone();
        sorted_layers.sort_by_key(|layer| layer.tier);

        let mut pack = self.base.clone();
        let mut mep_limits = self.base_mep_limits.clone();
        let mut provenance = seed_base_provenance(&pack);
        let mut applied_layers = Vec::with_capacity(sorted_layers.len());

        for layer in sorted_layers {
            layer.validate()?;
            let tier = layer.tier;
            applied_layers.push((tier, layer.layer_id.clone()));
            apply_layer(&mut pack, &mut mep_limits, &mut provenance, layer, tier)?;
        }

        pack.validate()?;
        mep_limits.validate()?;

        Ok(ResolvedLayeredPack {
            pack,
            mep_limits,
            applied_layers,
            provenance,
        })
    }
}

/// Single `(units, flow_l_s)` breakpoint in a piecewise-linear plumbing sizing table.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SizingTablePoint {
    /// Fixture or loading units (`WSFU` or `LU`, strictly positive).
    pub units: f64,
    /// Peak simultaneous demand flow rate in liters per second (`L/s`).
    pub flow_l_s: f64,
}

/// Piecewise-linear plumbing demand sizing tables for IPC Table E103.3(2) and EN 806-3.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MepSizingTables {
    /// Citation for IPC Table E103.3(2) WSFU demand curves.
    pub ipc_citation: ClauseCitation,
    /// Citation for EN 806-3 loading unit (LU) demand curve.
    pub en_806_citation: ClauseCitation,
    /// IPC Table E103.3(2) breakpoints for predominantly flush-tank systems (`WSFU -> L/s`).
    pub ipc_e103_3_2_flush_tank: Vec<SizingTablePoint>,
    /// IPC Table E103.3(2) breakpoints for predominantly flushometer-valve systems (`WSFU -> L/s`).
    pub ipc_e103_3_2_flush_valve: Vec<SizingTablePoint>,
    /// EN 806-3 simplified method breakpoints (`LU -> L/s`).
    pub en_806_3_lu: Vec<SizingTablePoint>,
}

impl MepSizingTables {
    /// Loads and validates the embedded ISO/IPC/EN built-in plumbing sizing tables.
    pub fn builtin_iso() -> Result<Self, CodeError> {
        Self::from_json_str(ISO_MEP_SIZING_TABLES_JSON)
    }

    /// Parses and validates [`MepSizingTables`] from a JSON string.
    pub fn from_json_str(json: &str) -> Result<Self, CodeError> {
        let tables: Self = serde_json::from_str(json)?;
        tables.validate()?;
        Ok(tables)
    }

    /// Validates citations and monotonic positive breakpoints for all lookup curves.
    pub fn validate(&self) -> Result<(), CodeError> {
        validate_citation_fields(&self.ipc_citation, "mep_sizing_tables.ipc_citation")?;
        validate_citation_fields(&self.en_806_citation, "mep_sizing_tables.en_806_citation")?;
        validate_curve(&self.ipc_e103_3_2_flush_tank, "ipc_e103_3_2_flush_tank")?;
        validate_curve(&self.ipc_e103_3_2_flush_valve, "ipc_e103_3_2_flush_valve")?;
        validate_curve(&self.en_806_3_lu, "en_806_3_lu")?;
        Ok(())
    }

    /// Interpolates peak domestic water demand (`L/s`) for flush-tank `wsfu` via IPC Table E103.3(2).
    ///
    /// Returns `0.0` for `wsfu == 0.0`, linearly interpolates between `(0.0, 0.0)` and table
    /// breakpoints, and linearly extrapolates above the highest breakpoint using the final slope.
    pub fn lookup_wsfu_flush_tank_l_s(&self, wsfu: f64) -> Result<f64, CodeError> {
        interpolate_curve(&self.ipc_e103_3_2_flush_tank, wsfu, "wsfu_flush_tank")
    }

    /// Interpolates peak domestic water demand (`L/s`) for flush-valve `wsfu` via IPC Table E103.3(2).
    pub fn lookup_wsfu_flush_valve_l_s(&self, wsfu: f64) -> Result<f64, CodeError> {
        interpolate_curve(&self.ipc_e103_3_2_flush_valve, wsfu, "wsfu_flush_valve")
    }

    /// Interpolates peak domestic water demand (`L/s`) for EN 806-3 loading units (`lu`).
    pub fn lookup_en806_lu_l_s(&self, lu: f64) -> Result<f64, CodeError> {
        interpolate_curve(&self.en_806_3_lu, lu, "en_806_3_lu")
    }
}

fn seed_base_provenance(pack: &StatutoryRulePack) -> BTreeMap<String, CodeLayerTier> {
    let mut map = BTreeMap::new();
    let base = CodeLayerTier::Base;

    for key in [
        "jurisdiction",
        "pack_name",
        "supported_authorities",
        "fire_safety.travel_distance_citation",
        "fire_safety.compartment_citation",
        "fire_safety.staircase_citation",
        "fire_safety.fire_lift.citation",
        "fire_safety.fire_lift.min_topmost_floor_m",
        "fire_safety.dry_riser.citation",
        "fire_safety.dry_riser.min_topmost_floor_exclusive_m",
        "fire_safety.dry_riser.max_topmost_floor_inclusive_m",
        "fire_safety.wet_riser.citation",
        "fire_safety.wet_riser.min_topmost_floor_m",
        "accessibility.ramp_citation",
        "accessibility.max_ramp_gradient_denominator",
        "accessibility.door_citation",
        "accessibility.min_internal_door_clear_width_mm",
        "accessibility.min_main_entrance_door_clear_width_mm",
        "accessibility.corridor_citation",
        "accessibility.min_corridor_clear_width_mm",
        "accessibility.toilet_citation",
        "accessibility.min_accessible_toilet_turning_diameter_mm",
        "statutory_habitable.lighting_citation",
        "statutory_habitable.min_natural_lighting_percent",
        "statutory_habitable.ventilation_citation",
        "statutory_habitable.min_natural_ventilation_percent",
        "statutory_habitable.ceiling_height_citation",
        "mep_limits.citation",
        "mep_limits.max_water_velocity_m_s",
        "mep_limits.min_drainage_slope_percent",
        "mep_limits.min_supply_pressure_kpa",
        "mep_limits.max_supply_pressure_kpa",
        "mep_limits.max_voltage_drop_lighting_percent",
        "mep_limits.max_voltage_drop_power_percent",
        "mep_limits.max_duct_velocity_m_s",
        "mep_limits.min_fresh_air_l_s_per_person",
    ] {
        map.insert(key.to_owned(), base);
    }

    for group in PurposeGroup::all() {
        let g = purpose_group_key(group);
        for suffix in [
            "dead_end_unsprinklered_m",
            "dead_end_sprinklered_m",
            "two_way_unsprinklered_m",
            "two_way_sprinklered_m",
        ] {
            map.insert(format!("fire_safety.travel_distances.{g}.{suffix}"), base);
        }
        map.insert(
            format!("fire_safety.compartments.{g}.max_floor_area_m2"),
            base,
        );
        map.insert(
            format!("fire_safety.compartments.{g}.min_fire_resistance_hours"),
            base,
        );
        map.insert(
            format!("fire_safety.staircases.{g}.min_clear_width_mm"),
            base,
        );
        map.insert(format!("fire_safety.staircases.{g}.min_exit_count"), base);
        map.insert(
            format!("statutory_habitable.min_ceiling_height_mm_by_purpose.{g}"),
            base,
        );
    }

    for auth_key in pack.local_authority_overlays.keys() {
        map.insert(format!("local_authority_overlays.{auth_key}"), base);
    }

    map
}

fn apply_layer(
    pack: &mut StatutoryRulePack,
    mep_limits: &mut MepCodeLimits,
    provenance: &mut BTreeMap<String, CodeLayerTier>,
    layer: CodeAmendmentLayer,
    tier: CodeLayerTier,
) -> Result<(), CodeError> {
    if let Some(jur) = layer.jurisdiction {
        pack.jurisdiction = jur;
        provenance.insert("jurisdiction".to_owned(), tier);
    }
    if let Some(name) = layer.pack_name {
        pack.pack_name = name;
        provenance.insert("pack_name".to_owned(), tier);
    }
    if !layer.add_supported_authorities.is_empty() {
        for auth in layer.add_supported_authorities {
            if !pack.supports_authority(&auth) {
                pack.supported_authorities.push(auth);
            }
        }
        provenance.insert("supported_authorities".to_owned(), tier);
    }

    if let Some(fire) = layer.fire_safety {
        apply_fire_amendment(&mut pack.fire_safety, provenance, fire, tier);
    }
    if let Some(acc) = layer.accessibility {
        apply_accessibility_amendment(&mut pack.accessibility, provenance, acc, tier);
    }
    if let Some(hab) = layer.statutory_habitable {
        apply_habitable_amendment(&mut pack.statutory_habitable, provenance, hab, tier);
    }

    for (auth_key, overlay_patch) in layer.local_authority_overlays {
        let auth_id = AuthorityId::parse(&auth_key)?;
        if !pack.supports_authority(&auth_id) {
            pack.supported_authorities.push(auth_id);
            provenance.insert("supported_authorities".to_owned(), tier);
        }
        let entry = pack
            .local_authority_overlays
            .entry(auth_key.clone())
            .or_insert_with(|| LocalOverlayRule {
                authority_name: auth_key.clone(),
                manual_review_clauses: Vec::new(),
            });
        if let Some(name) = overlay_patch.authority_name {
            entry.authority_name = name;
        }
        for clause_patch in overlay_patch.manual_review_clauses {
            let clause = clause_patch.into_clause();
            if let Some(existing) = entry
                .manual_review_clauses
                .iter_mut()
                .find(|c| c.rule_id == clause.rule_id)
            {
                *existing = clause;
            } else {
                entry.manual_review_clauses.push(clause);
            }
        }
        provenance.insert(format!("local_authority_overlays.{auth_key}"), tier);
    }

    if let Some(mep) = layer.mep_limits {
        apply_mep_amendment(mep_limits, provenance, mep, tier);
    }

    Ok(())
}

fn apply_fire_amendment(
    fire: &mut crate::rules::FireSafetyRules,
    provenance: &mut BTreeMap<String, CodeLayerTier>,
    patch: FireSafetyAmendment,
    tier: CodeLayerTier,
) {
    if let Some(c) = patch.travel_distance_citation {
        fire.travel_distance_citation = c.into_citation();
        provenance.insert("fire_safety.travel_distance_citation".to_owned(), tier);
    }
    for (group, td_patch) in patch.travel_distances {
        let g = purpose_group_key(group);
        if let Some(td) = fire.travel_distances.get_mut(&group) {
            if let Some(v) = td_patch.dead_end_unsprinklered_m {
                td.dead_end_unsprinklered_m = v;
                provenance.insert(
                    format!("fire_safety.travel_distances.{g}.dead_end_unsprinklered_m"),
                    tier,
                );
            }
            if let Some(v) = td_patch.dead_end_sprinklered_m {
                td.dead_end_sprinklered_m = v;
                provenance.insert(
                    format!("fire_safety.travel_distances.{g}.dead_end_sprinklered_m"),
                    tier,
                );
            }
            if let Some(v) = td_patch.two_way_unsprinklered_m {
                td.two_way_unsprinklered_m = v;
                provenance.insert(
                    format!("fire_safety.travel_distances.{g}.two_way_unsprinklered_m"),
                    tier,
                );
            }
            if let Some(v) = td_patch.two_way_sprinklered_m {
                td.two_way_sprinklered_m = v;
                provenance.insert(
                    format!("fire_safety.travel_distances.{g}.two_way_sprinklered_m"),
                    tier,
                );
            }
        }
    }

    if let Some(c) = patch.compartment_citation {
        fire.compartment_citation = c.into_citation();
        provenance.insert("fire_safety.compartment_citation".to_owned(), tier);
    }
    for (group, comp_patch) in patch.compartments {
        let g = purpose_group_key(group);
        if let Some(comp) = fire.compartments.get_mut(&group) {
            if let Some(v) = comp_patch.max_floor_area_m2 {
                comp.max_floor_area_m2 = v;
                provenance.insert(
                    format!("fire_safety.compartments.{g}.max_floor_area_m2"),
                    tier,
                );
            }
            if let Some(v) = comp_patch.min_fire_resistance_hours {
                comp.min_fire_resistance_hours = v;
                provenance.insert(
                    format!("fire_safety.compartments.{g}.min_fire_resistance_hours"),
                    tier,
                );
            }
        }
    }

    if let Some(c) = patch.staircase_citation {
        fire.staircase_citation = c.into_citation();
        provenance.insert("fire_safety.staircase_citation".to_owned(), tier);
    }
    for (group, stair_patch) in patch.staircases {
        let g = purpose_group_key(group);
        if let Some(stair) = fire.staircases.get_mut(&group) {
            if let Some(v) = stair_patch.min_clear_width_mm {
                stair.min_clear_width_mm = v;
                provenance.insert(
                    format!("fire_safety.staircases.{g}.min_clear_width_mm"),
                    tier,
                );
            }
            if let Some(v) = stair_patch.min_exit_count {
                stair.min_exit_count = v;
                provenance.insert(format!("fire_safety.staircases.{g}.min_exit_count"), tier);
            }
        }
    }

    if let Some(fl) = patch.fire_lift {
        if let Some(c) = fl.citation {
            fire.fire_lift.citation = c.into_citation();
            provenance.insert("fire_safety.fire_lift.citation".to_owned(), tier);
        }
        if let Some(v) = fl.min_topmost_floor_m {
            fire.fire_lift.min_topmost_floor_m = v;
            provenance.insert("fire_safety.fire_lift.min_topmost_floor_m".to_owned(), tier);
        }
    }
    if let Some(dr) = patch.dry_riser {
        if let Some(c) = dr.citation {
            fire.dry_riser.citation = c.into_citation();
            provenance.insert("fire_safety.dry_riser.citation".to_owned(), tier);
        }
        if let Some(v) = dr.min_topmost_floor_exclusive_m {
            fire.dry_riser.min_topmost_floor_exclusive_m = v;
            provenance.insert(
                "fire_safety.dry_riser.min_topmost_floor_exclusive_m".to_owned(),
                tier,
            );
        }
        if let Some(v) = dr.max_topmost_floor_inclusive_m {
            fire.dry_riser.max_topmost_floor_inclusive_m = v;
            provenance.insert(
                "fire_safety.dry_riser.max_topmost_floor_inclusive_m".to_owned(),
                tier,
            );
        }
    }
    if let Some(wr) = patch.wet_riser {
        if let Some(c) = wr.citation {
            fire.wet_riser.citation = c.into_citation();
            provenance.insert("fire_safety.wet_riser.citation".to_owned(), tier);
        }
        if let Some(v) = wr.min_topmost_floor_m {
            fire.wet_riser.min_topmost_floor_m = v;
            provenance.insert("fire_safety.wet_riser.min_topmost_floor_m".to_owned(), tier);
        }
    }
}

fn apply_accessibility_amendment(
    acc: &mut crate::rules::AccessibilityRules,
    provenance: &mut BTreeMap<String, CodeLayerTier>,
    patch: AccessibilityAmendment,
    tier: CodeLayerTier,
) {
    if let Some(c) = patch.ramp_citation {
        acc.ramp_citation = c.into_citation();
        provenance.insert("accessibility.ramp_citation".to_owned(), tier);
    }
    if let Some(v) = patch.max_ramp_gradient_denominator {
        acc.max_ramp_gradient_denominator = v;
        provenance.insert(
            "accessibility.max_ramp_gradient_denominator".to_owned(),
            tier,
        );
    }
    if let Some(c) = patch.door_citation {
        acc.door_citation = c.into_citation();
        provenance.insert("accessibility.door_citation".to_owned(), tier);
    }
    if let Some(v) = patch.min_internal_door_clear_width_mm {
        acc.min_internal_door_clear_width_mm = v;
        provenance.insert(
            "accessibility.min_internal_door_clear_width_mm".to_owned(),
            tier,
        );
    }
    if let Some(v) = patch.min_main_entrance_door_clear_width_mm {
        acc.min_main_entrance_door_clear_width_mm = v;
        provenance.insert(
            "accessibility.min_main_entrance_door_clear_width_mm".to_owned(),
            tier,
        );
    }
    if let Some(c) = patch.corridor_citation {
        acc.corridor_citation = c.into_citation();
        provenance.insert("accessibility.corridor_citation".to_owned(), tier);
    }
    if let Some(v) = patch.min_corridor_clear_width_mm {
        acc.min_corridor_clear_width_mm = v;
        provenance.insert("accessibility.min_corridor_clear_width_mm".to_owned(), tier);
    }
    if let Some(c) = patch.toilet_citation {
        acc.toilet_citation = c.into_citation();
        provenance.insert("accessibility.toilet_citation".to_owned(), tier);
    }
    if let Some(v) = patch.min_accessible_toilet_turning_diameter_mm {
        acc.min_accessible_toilet_turning_diameter_mm = v;
        provenance.insert(
            "accessibility.min_accessible_toilet_turning_diameter_mm".to_owned(),
            tier,
        );
    }
}

fn apply_habitable_amendment(
    hab: &mut crate::rules::HabitableRules,
    provenance: &mut BTreeMap<String, CodeLayerTier>,
    patch: HabitableAmendment,
    tier: CodeLayerTier,
) {
    if let Some(c) = patch.lighting_citation {
        hab.lighting_citation = c.into_citation();
        provenance.insert("statutory_habitable.lighting_citation".to_owned(), tier);
    }
    if let Some(v) = patch.min_natural_lighting_percent {
        hab.min_natural_lighting_percent = v;
        provenance.insert(
            "statutory_habitable.min_natural_lighting_percent".to_owned(),
            tier,
        );
    }
    if let Some(c) = patch.ventilation_citation {
        hab.ventilation_citation = c.into_citation();
        provenance.insert("statutory_habitable.ventilation_citation".to_owned(), tier);
    }
    if let Some(v) = patch.min_natural_ventilation_percent {
        hab.min_natural_ventilation_percent = v;
        provenance.insert(
            "statutory_habitable.min_natural_ventilation_percent".to_owned(),
            tier,
        );
    }
    if let Some(c) = patch.ceiling_height_citation {
        hab.ceiling_height_citation = c.into_citation();
        provenance.insert(
            "statutory_habitable.ceiling_height_citation".to_owned(),
            tier,
        );
    }
    for (group, v) in patch.min_ceiling_height_mm_by_purpose {
        hab.min_ceiling_height_mm_by_purpose.insert(group, v);
        provenance.insert(
            format!(
                "statutory_habitable.min_ceiling_height_mm_by_purpose.{}",
                purpose_group_key(group)
            ),
            tier,
        );
    }
}

fn apply_mep_amendment(
    mep: &mut MepCodeLimits,
    provenance: &mut BTreeMap<String, CodeLayerTier>,
    patch: MepCodeLimitsAmendment,
    tier: CodeLayerTier,
) {
    if let Some(c) = patch.citation {
        mep.citation = c.into_citation();
        provenance.insert("mep_limits.citation".to_owned(), tier);
    }
    if let Some(v) = patch.max_water_velocity_m_s {
        mep.max_water_velocity_m_s = v;
        provenance.insert("mep_limits.max_water_velocity_m_s".to_owned(), tier);
    }
    if let Some(v) = patch.min_drainage_slope_percent {
        mep.min_drainage_slope_percent = v;
        provenance.insert("mep_limits.min_drainage_slope_percent".to_owned(), tier);
    }
    if let Some(v) = patch.min_supply_pressure_kpa {
        mep.min_supply_pressure_kpa = v;
        provenance.insert("mep_limits.min_supply_pressure_kpa".to_owned(), tier);
    }
    if let Some(v) = patch.max_supply_pressure_kpa {
        mep.max_supply_pressure_kpa = v;
        provenance.insert("mep_limits.max_supply_pressure_kpa".to_owned(), tier);
    }
    if let Some(v) = patch.max_voltage_drop_lighting_percent {
        mep.max_voltage_drop_lighting_percent = v;
        provenance.insert(
            "mep_limits.max_voltage_drop_lighting_percent".to_owned(),
            tier,
        );
    }
    if let Some(v) = patch.max_voltage_drop_power_percent {
        mep.max_voltage_drop_power_percent = v;
        provenance.insert("mep_limits.max_voltage_drop_power_percent".to_owned(), tier);
    }
    if let Some(v) = patch.max_duct_velocity_m_s {
        mep.max_duct_velocity_m_s = v;
        provenance.insert("mep_limits.max_duct_velocity_m_s".to_owned(), tier);
    }
    if let Some(v) = patch.min_fresh_air_l_s_per_person {
        mep.min_fresh_air_l_s_per_person = v;
        provenance.insert("mep_limits.min_fresh_air_l_s_per_person".to_owned(), tier);
    }
}

fn validate_fire_amendment(fire: &FireSafetyAmendment) -> Result<(), CodeError> {
    if let Some(c) = &fire.travel_distance_citation {
        c.validate("fire_safety.travel_distance_citation")?;
    }
    for (group, td) in &fire.travel_distances {
        let g = purpose_group_key(*group);
        if let Some(v) = td.dead_end_unsprinklered_m {
            validate_positive_f64(v, &format!("travel_distances.{g}.dead_end_unsprinklered_m"))?;
        }
        if let Some(v) = td.dead_end_sprinklered_m {
            validate_positive_f64(v, &format!("travel_distances.{g}.dead_end_sprinklered_m"))?;
        }
        if let Some(v) = td.two_way_unsprinklered_m {
            validate_positive_f64(v, &format!("travel_distances.{g}.two_way_unsprinklered_m"))?;
        }
        if let Some(v) = td.two_way_sprinklered_m {
            validate_positive_f64(v, &format!("travel_distances.{g}.two_way_sprinklered_m"))?;
        }
    }
    if let Some(c) = &fire.compartment_citation {
        c.validate("fire_safety.compartment_citation")?;
    }
    for (group, comp) in &fire.compartments {
        let g = purpose_group_key(*group);
        if let Some(v) = comp.max_floor_area_m2 {
            validate_positive_f64(v, &format!("compartments.{g}.max_floor_area_m2"))?;
        }
        if let Some(v) = comp.min_fire_resistance_hours {
            validate_positive_f64(v, &format!("compartments.{g}.min_fire_resistance_hours"))?;
        }
    }
    if let Some(c) = &fire.staircase_citation {
        c.validate("fire_safety.staircase_citation")?;
    }
    for (group, stair) in &fire.staircases {
        let g = purpose_group_key(*group);
        if let Some(v) = stair.min_clear_width_mm {
            validate_positive_f64(v, &format!("staircases.{g}.min_clear_width_mm"))?;
        }
        if stair.min_exit_count == Some(0) {
            return Err(CodeError::InvalidRulePack(format!(
                "staircases.{g}.min_exit_count must be >= 1"
            )));
        }
    }
    if let Some(fl) = &fire.fire_lift {
        if let Some(c) = &fl.citation {
            c.validate("fire_safety.fire_lift.citation")?;
        }
        if let Some(v) = fl.min_topmost_floor_m {
            validate_positive_f64(v, "fire_safety.fire_lift.min_topmost_floor_m")?;
        }
    }
    if let Some(dr) = &fire.dry_riser {
        if let Some(c) = &dr.citation {
            c.validate("fire_safety.dry_riser.citation")?;
        }
        if let Some(v) = dr.min_topmost_floor_exclusive_m {
            validate_positive_f64(v, "fire_safety.dry_riser.min_topmost_floor_exclusive_m")?;
        }
        if let Some(v) = dr.max_topmost_floor_inclusive_m {
            validate_positive_f64(v, "fire_safety.dry_riser.max_topmost_floor_inclusive_m")?;
        }
    }
    if let Some(wr) = &fire.wet_riser {
        if let Some(c) = &wr.citation {
            c.validate("fire_safety.wet_riser.citation")?;
        }
        if let Some(v) = wr.min_topmost_floor_m {
            validate_positive_f64(v, "fire_safety.wet_riser.min_topmost_floor_m")?;
        }
    }
    Ok(())
}

fn validate_accessibility_amendment(acc: &AccessibilityAmendment) -> Result<(), CodeError> {
    if let Some(c) = &acc.ramp_citation {
        c.validate("accessibility.ramp_citation")?;
    }
    if let Some(v) = acc.max_ramp_gradient_denominator {
        validate_positive_f64(v, "accessibility.max_ramp_gradient_denominator")?;
    }
    if let Some(c) = &acc.door_citation {
        c.validate("accessibility.door_citation")?;
    }
    if let Some(v) = acc.min_internal_door_clear_width_mm {
        validate_positive_f64(v, "accessibility.min_internal_door_clear_width_mm")?;
    }
    if let Some(v) = acc.min_main_entrance_door_clear_width_mm {
        validate_positive_f64(v, "accessibility.min_main_entrance_door_clear_width_mm")?;
    }
    if let Some(c) = &acc.corridor_citation {
        c.validate("accessibility.corridor_citation")?;
    }
    if let Some(v) = acc.min_corridor_clear_width_mm {
        validate_positive_f64(v, "accessibility.min_corridor_clear_width_mm")?;
    }
    if let Some(c) = &acc.toilet_citation {
        c.validate("accessibility.toilet_citation")?;
    }
    if let Some(v) = acc.min_accessible_toilet_turning_diameter_mm {
        validate_positive_f64(v, "accessibility.min_accessible_toilet_turning_diameter_mm")?;
    }
    Ok(())
}

fn validate_habitable_amendment(hab: &HabitableAmendment) -> Result<(), CodeError> {
    if let Some(c) = &hab.lighting_citation {
        c.validate("statutory_habitable.lighting_citation")?;
    }
    if let Some(v) = hab.min_natural_lighting_percent {
        validate_positive_f64(v, "statutory_habitable.min_natural_lighting_percent")?;
    }
    if let Some(c) = &hab.ventilation_citation {
        c.validate("statutory_habitable.ventilation_citation")?;
    }
    if let Some(v) = hab.min_natural_ventilation_percent {
        validate_positive_f64(v, "statutory_habitable.min_natural_ventilation_percent")?;
    }
    if let Some(c) = &hab.ceiling_height_citation {
        c.validate("statutory_habitable.ceiling_height_citation")?;
    }
    for (group, &v) in &hab.min_ceiling_height_mm_by_purpose {
        validate_positive_f64(
            v,
            &format!(
                "statutory_habitable.min_ceiling_height_mm_by_purpose.{}",
                purpose_group_key(*group)
            ),
        )?;
    }
    Ok(())
}

fn validate_mep_amendment(mep: &MepCodeLimitsAmendment) -> Result<(), CodeError> {
    if let Some(c) = &mep.citation {
        c.validate("mep_limits.citation")?;
    }
    if let Some(v) = mep.max_water_velocity_m_s {
        validate_positive_f64(v, "mep_limits.max_water_velocity_m_s")?;
    }
    if let Some(v) = mep.min_drainage_slope_percent {
        validate_positive_f64(v, "mep_limits.min_drainage_slope_percent")?;
    }
    if let Some(v) = mep.min_supply_pressure_kpa {
        validate_positive_f64(v, "mep_limits.min_supply_pressure_kpa")?;
    }
    if let Some(v) = mep.max_supply_pressure_kpa {
        validate_positive_f64(v, "mep_limits.max_supply_pressure_kpa")?;
    }
    if let Some(v) = mep.max_voltage_drop_lighting_percent {
        validate_positive_f64(v, "mep_limits.max_voltage_drop_lighting_percent")?;
    }
    if let Some(v) = mep.max_voltage_drop_power_percent {
        validate_positive_f64(v, "mep_limits.max_voltage_drop_power_percent")?;
    }
    if let Some(v) = mep.max_duct_velocity_m_s {
        validate_positive_f64(v, "mep_limits.max_duct_velocity_m_s")?;
    }
    if let Some(v) = mep.min_fresh_air_l_s_per_person {
        validate_positive_f64(v, "mep_limits.min_fresh_air_l_s_per_person")?;
    }
    Ok(())
}

fn validate_citation_fields(citation: &ClauseCitation, context: &str) -> Result<(), CodeError> {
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

fn validate_positive_f64(value: f64, label: &str) -> Result<(), CodeError> {
    if !value.is_finite() || value <= 0.0 {
        return Err(CodeError::InvalidRulePack(format!(
            "{label} must be finite and > 0.0 (got {value})"
        )));
    }
    Ok(())
}

fn validate_curve(points: &[SizingTablePoint], label: &str) -> Result<(), CodeError> {
    if points.len() < 2 {
        return Err(CodeError::InvalidRulePack(format!(
            "sizing table `{label}` requires at least 2 breakpoints"
        )));
    }
    let mut prev_units = 0.0_f64;
    let mut prev_flow = 0.0_f64;
    for (idx, pt) in points.iter().enumerate() {
        if !pt.units.is_finite() || pt.units <= prev_units {
            return Err(CodeError::InvalidRulePack(format!(
                "sizing table `{label}` breakpoint {idx} units ({}) must be strictly ascending > {prev_units}",
                pt.units
            )));
        }
        if !pt.flow_l_s.is_finite() || pt.flow_l_s < prev_flow || pt.flow_l_s <= 0.0 {
            return Err(CodeError::InvalidRulePack(format!(
                "sizing table `{label}` breakpoint {idx} flow_l_s ({}) must be finite and non-decreasing > 0",
                pt.flow_l_s
            )));
        }
        prev_units = pt.units;
        prev_flow = pt.flow_l_s;
    }
    Ok(())
}

fn interpolate_curve(
    points: &[SizingTablePoint],
    units: f64,
    label: &str,
) -> Result<f64, CodeError> {
    if !units.is_finite() || units < 0.0 {
        return Err(CodeError::MissingBuildingMetric(format!(
            "{label} units must be finite and >= 0.0 (got {units})"
        )));
    }
    if units == 0.0 {
        return Ok(0.0);
    }
    let first = points
        .first()
        .ok_or_else(|| CodeError::InvalidRulePack(format!("sizing table `{label}` is empty")))?;
    if units <= first.units {
        return Ok(first.flow_l_s * (units / first.units));
    }
    for window in points.windows(2) {
        let lo = window[0];
        let hi = window[1];
        if units <= hi.units {
            let t = (units - lo.units) / (hi.units - lo.units);
            return Ok(lo.flow_l_s + t * (hi.flow_l_s - lo.flow_l_s));
        }
    }
    let [.., p0, p1] = *points else {
        return Err(CodeError::InvalidRulePack(format!(
            "sizing table `{label}` requires at least 2 breakpoints"
        )));
    };
    let slope = (p1.flow_l_s - p0.flow_l_s) / (p1.units - p0.units);
    Ok(p1.flow_l_s + slope * (units - p1.units))
}

const fn purpose_group_key(group: PurposeGroup) -> &'static str {
    match group {
        PurposeGroup::SmallResidential => "SmallResidential",
        PurposeGroup::Institutional => "Institutional",
        PurposeGroup::OtherResidential => "OtherResidential",
        PurposeGroup::Office => "Office",
        PurposeGroup::Shop => "Shop",
        PurposeGroup::Factory => "Factory",
        PurposeGroup::PlaceOfAssembly => "PlaceOfAssembly",
        PurposeGroup::StorageAndGeneral => "StorageAndGeneral",
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CodeAmendmentFormat, CodeAmendmentLayer, CodeLayerTier, LayeredCodeStack, MepSizingTables,
    };
    use crate::error::CodeError;
    use crate::jurisdiction::PurposeGroup;

    #[test]
    fn merges_json_and_toml_layers_in_strict_tier_order_with_provenance() -> Result<(), CodeError> {
        let mut stack = LayeredCodeStack::from_builtin("iso-baseline")?;

        // Deliberately register Project before NationalAnnex and MunicipalOrUtility to verify
        // strict tier precedence sorting (Base -> NationalAnnex -> MunicipalOrUtility -> Project).
        let project_toml = r#"
tier = "Project"
layer_id = "proj-hq-2026"
description = "Employer stricter corridor and voltage drop standards"

[accessibility]
min_corridor_clear_width_mm = 1600.0

[mep_limits]
max_voltage_drop_lighting_percent = 2.0
"#;

        let national_json = r#"{
  "tier": "NationalAnnex",
  "layer_id": "na-sample-2025",
  "accessibility": {
    "min_corridor_clear_width_mm": 1350.0,
    "min_internal_door_clear_width_mm": 900.0
  },
  "fire_safety": {
    "staircases": {
      "Office": {
        "min_clear_width_mm": 1200.0
      }
    }
  }
}"#;

        let municipal_toml = r#"
tier = "MunicipalOrUtility"
layer_id = "muni-metro-water"
add_supported_authorities = ["metro-authority"]

[accessibility]
min_corridor_clear_width_mm = 1500.0

[mep_limits]
max_water_velocity_m_s = 1.8
min_supply_pressure_kpa = 150.0

[local_authority_overlays.metro-authority]
authority_name = "Metro Building & Water Authority"
"#;

        stack.add_layer_str(project_toml, CodeAmendmentFormat::Toml)?;
        stack.add_layer_str(national_json, CodeAmendmentFormat::Json)?;
        stack.add_layer_str(municipal_toml, CodeAmendmentFormat::Toml)?;

        let resolved = stack.resolve()?;

        assert_eq!(
            resolved.applied_layers,
            vec![
                (CodeLayerTier::NationalAnnex, "na-sample-2025".to_owned()),
                (
                    CodeLayerTier::MunicipalOrUtility,
                    "muni-metro-water".to_owned()
                ),
                (CodeLayerTier::Project, "proj-hq-2026".to_owned()),
            ]
        );

        // Project overrides MunicipalOrUtility and NationalAnnex on corridor width.
        assert!((resolved.pack.accessibility.min_corridor_clear_width_mm - 1600.0).abs() < 1e-12);
        assert_eq!(
            resolved.provenance_of("accessibility.min_corridor_clear_width_mm"),
            Some(CodeLayerTier::Project)
        );

        // NationalAnnex wins where higher tiers did not override.
        assert!(
            (resolved.pack.accessibility.min_internal_door_clear_width_mm - 900.0).abs() < 1e-12
        );
        assert_eq!(
            resolved.provenance_of("accessibility.min_internal_door_clear_width_mm"),
            Some(CodeLayerTier::NationalAnnex)
        );
        assert_eq!(
            resolved.provenance_of("fire_safety.staircases.Office.min_clear_width_mm"),
            Some(CodeLayerTier::NationalAnnex)
        );
        let office_stair = resolved
            .pack
            .fire_safety
            .staircases
            .get(&PurposeGroup::Office)
            .ok_or_else(|| CodeError::InvalidRulePack("missing Office staircase".to_owned()))?;
        assert!((office_stair.min_clear_width_mm - 1200.0).abs() < 1e-12);

        // MunicipalOrUtility wins for water velocity and supply pressure.
        assert!((resolved.mep_limits.max_water_velocity_m_s - 1.8).abs() < 1e-12);
        assert_eq!(
            resolved.provenance_of("mep_limits.max_water_velocity_m_s"),
            Some(CodeLayerTier::MunicipalOrUtility)
        );
        assert!((resolved.mep_limits.max_voltage_drop_lighting_percent - 2.0).abs() < 1e-12);
        assert_eq!(
            resolved.provenance_of("mep_limits.max_voltage_drop_lighting_percent"),
            Some(CodeLayerTier::Project)
        );

        // Unchanged base fields retain Base provenance.
        assert_eq!(
            resolved.provenance_of("accessibility.max_ramp_gradient_denominator"),
            Some(CodeLayerTier::Base)
        );
        Ok(())
    }

    #[test]
    fn rejects_unknown_keys_invalid_thresholds_and_empty_citations() -> Result<(), CodeError> {
        let unknown_json = r#"{
  "tier": "Project",
  "layer_id": "bad-unknown",
  "unknown_top_field": 123
}"#;
        assert!(matches!(
            CodeAmendmentLayer::from_json_str(unknown_json),
            Err(CodeError::Json(_))
        ));

        let unknown_toml = r#"
tier = "NationalAnnex"
layer_id = "bad-toml-nested"

[accessibility]
nonexistent_limit_mm = 999.0
"#;
        assert!(matches!(
            CodeAmendmentLayer::from_toml_str(unknown_toml),
            Err(CodeError::InvalidRulePack(_))
        ));

        let negative_threshold = r#"
tier = "Project"
layer_id = "bad-threshold"

[accessibility]
min_corridor_clear_width_mm = -50.0
"#;
        assert!(matches!(
            CodeAmendmentLayer::from_toml_str(negative_threshold),
            Err(CodeError::InvalidRulePack(_))
        ));

        let empty_citation = r#"{
  "tier": "NationalAnnex",
  "layer_id": "bad-citation",
  "accessibility": {
    "door_citation": {
      "statute": "National Code",
      "clause": "",
      "edition": "2025"
    }
  }
}"#;
        assert!(matches!(
            CodeAmendmentLayer::from_json_str(empty_citation),
            Err(CodeError::InvalidRulePack(_))
        ));

        // Cross-field merged validation: dry riser max < min must fail on resolve.
        let mut stack = LayeredCodeStack::from_builtin("iso-baseline")?;
        stack.add_layer_str(
            r#"
tier = "Project"
layer_id = "bad-dry-riser-band"

[fire_safety.dry_riser]
min_topmost_floor_exclusive_m = 40.0
"#,
            CodeAmendmentFormat::Toml,
        )?;
        assert!(matches!(
            stack.resolve(),
            Err(CodeError::InvalidRulePack(_))
        ));

        // Cross-field MEP pressure validation: min_supply_pressure_kpa > max_supply_pressure_kpa.
        let mut mep_stack = LayeredCodeStack::from_builtin("iso-baseline")?;
        mep_stack.add_layer_str(
            r#"
tier = "Project"
layer_id = "bad-pressure-band"

[mep_limits]
min_supply_pressure_kpa = 600.0
"#,
            CodeAmendmentFormat::Toml,
        )?;
        assert!(matches!(
            mep_stack.resolve(),
            Err(CodeError::InvalidRulePack(_))
        ));
        Ok(())
    }

    #[test]
    fn builtin_mep_sizing_tables_interpolate_ipc_and_en806_cleanly() -> Result<(), CodeError> {
        let tables = MepSizingTables::builtin_iso()?;

        // Exact breakpoints.
        assert!((tables.lookup_wsfu_flush_tank_l_s(0.0)? - 0.0).abs() < 1e-12);
        assert!((tables.lookup_wsfu_flush_tank_l_s(10.0)? - 0.92).abs() < 1e-12);
        assert!((tables.lookup_wsfu_flush_valve_l_s(10.0)? - 1.58).abs() < 1e-12);
        assert!((tables.lookup_en806_lu_l_s(20.0)? - 0.70).abs() < 1e-12);

        // Piecewise-linear midpoint interpolation: WSFU 15 (1.14) to 20 (1.32) -> 17.5 = 1.23.
        assert!((tables.lookup_wsfu_flush_tank_l_s(17.5)? - 1.23).abs() < 1e-12);

        // Flush-valve demand exceeds flush-tank demand at equal WSFU.
        assert!(
            tables.lookup_wsfu_flush_valve_l_s(35.0)? > tables.lookup_wsfu_flush_tank_l_s(35.0)?
        );

        // Monotonic above highest breakpoint.
        assert!(tables.lookup_en806_lu_l_s(6000.0)? > tables.lookup_en806_lu_l_s(5000.0)?);

        // Rejects negative and non-finite inputs.
        assert!(matches!(
            tables.lookup_wsfu_flush_tank_l_s(-1.0),
            Err(CodeError::MissingBuildingMetric(_))
        ));
        assert!(matches!(
            tables.lookup_en806_lu_l_s(f64::NAN),
            Err(CodeError::MissingBuildingMetric(_))
        ));
        Ok(())
    }
}
