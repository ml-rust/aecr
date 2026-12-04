//! Habitable room statutory compliance, local-authority manual review overlays, and top-level engine.

use crate::accessibility::evaluate_accessibility_rules;
use crate::error::CodeError;
use crate::fire::evaluate_fire_rules;
use crate::jurisdiction::AuthorityId;
use crate::model::BuildingComplianceInput;
use crate::report::{ComplianceFinding, ComplianceReport, Severity};
use crate::rules::{LocalOverlayRule, StatutoryRulePack};

const EPS: f64 = 1e-9;

/// Top-level config-driven statutory compliance evaluation engine.
#[derive(Debug, Clone, Copy, Default)]
pub struct ComplianceEngine;

impl ComplianceEngine {
    /// Evaluates `input` against an explicitly supplied [`StatutoryRulePack`].
    pub fn evaluate(
        input: &BuildingComplianceInput,
        pack: &StatutoryRulePack,
    ) -> Result<ComplianceReport, CodeError> {
        pack.validate()?;
        input.validate()?;
        validate_jurisdiction_alignment(input, pack)?;

        let mut findings = evaluate_fire_rules(input, pack)?;
        findings.extend(evaluate_accessibility_rules(input, pack)?);
        findings.extend(evaluate_habitable_rules(input, pack)?);

        Ok(ComplianceReport::new(
            input.project_name.clone(),
            input.jurisdiction.clone(),
            input.local_authority.clone(),
            findings,
        ))
    }

    /// Evaluates `input` against the built-in [`StatutoryRulePack`] matching `input.jurisdiction`.
    pub fn evaluate_builtin(
        input: &BuildingComplianceInput,
    ) -> Result<ComplianceReport, CodeError> {
        let pack = StatutoryRulePack::builtin(&input.jurisdiction.0)?;
        Self::evaluate(input, &pack)
    }
}

/// Evaluates habitable room lighting, ventilation, ceiling height, and manual review overlays.
pub fn evaluate_habitable_rules(
    input: &BuildingComplianceInput,
    pack: &StatutoryRulePack,
) -> Result<Vec<ComplianceFinding>, CodeError> {
    validate_jurisdiction_alignment(input, pack)?;
    input.validate_habitable()?;

    let hab = &pack.statutory_habitable;
    let min_ceiling_mm = hab
        .min_ceiling_height_mm_by_purpose
        .get(&input.purpose_group)
        .copied()
        .ok_or_else(|| {
            CodeError::RuleEvalError(format!(
                "missing minimum ceiling height for {:?}",
                input.purpose_group
            ))
        })?;

    let mut findings = Vec::with_capacity(input.habitable_rooms.len() * 3);
    evaluate_habitable_rooms(input, hab, min_ceiling_mm, &mut findings);

    let default_overlay = pack
        .local_authority_overlays
        .get(AuthorityId::DEFAULT)
        .ok_or_else(|| {
            CodeError::RuleEvalError(format!(
                "missing `{}` local authority overlay",
                AuthorityId::DEFAULT
            ))
        })?;
    append_manual_review_findings(input, default_overlay, &mut findings);

    if !input.local_authority.is_default()
        && let Some(authority_overlay) = pack
            .local_authority_overlays
            .get(input.local_authority.as_str())
    {
        append_manual_review_findings(input, authority_overlay, &mut findings);
    }

    Ok(findings)
}

fn evaluate_habitable_rooms(
    input: &BuildingComplianceInput,
    hab: &crate::rules::HabitableRules,
    min_ceiling_mm: f64,
    findings: &mut Vec<ComplianceFinding>,
) {
    for room in &input.habitable_rooms {
        let id = &room.element_id;
        let area = room.floor_area_m2;
        let light_area = room.natural_lighting_area_m2;
        let light_pct = (light_area / area) * 100.0;
        let min_light = hab.min_natural_lighting_percent;
        let light_ok = light_pct + EPS >= min_light;
        let light_msg = if light_ok {
            format!("Room {id} natural lighting {light_pct:.2}% meets minimum {min_light:.1}%.")
        } else {
            format!("Room {id} natural lighting {light_pct:.2}% is below {min_light:.1}%.")
        };
        findings.push(ComplianceFinding {
            rule_id: "STATUTORY_NATURAL_LIGHTING".to_owned(),
            severity: Severity::from_pass(light_ok),
            citation: hab.lighting_citation.clone(),
            element_id: Some(room.element_id.clone()),
            node_id: room.node_id,
            global_id: room.global_id.clone(),
            measured: format!("{light_pct:.2}% ({light_area:.2} m2 / {area:.2} m2)"),
            required: format!(">= {min_light:.1}% of floor area"),
            message: light_msg,
        });

        let vent_area = room.natural_ventilation_area_m2;
        let vent_pct = (vent_area / area) * 100.0;
        let min_vent = hab.min_natural_ventilation_percent;
        let vent_ok = vent_pct + EPS >= min_vent;
        let vent_msg = if vent_ok {
            format!("Room {id} natural ventilation {vent_pct:.2}% meets minimum {min_vent:.1}%.")
        } else {
            format!("Room {id} natural ventilation {vent_pct:.2}% is below {min_vent:.1}%.")
        };
        findings.push(ComplianceFinding {
            rule_id: "STATUTORY_NATURAL_VENTILATION".to_owned(),
            severity: Severity::from_pass(vent_ok),
            citation: hab.ventilation_citation.clone(),
            element_id: Some(room.element_id.clone()),
            node_id: room.node_id,
            global_id: room.global_id.clone(),
            measured: format!("{vent_pct:.2}% ({vent_area:.2} m2 / {area:.2} m2)"),
            required: format!(">= {min_vent:.1}% of floor area"),
            message: vent_msg,
        });

        let h_mm = room.ceiling_height_mm;
        let height_ok = h_mm + EPS >= min_ceiling_mm;
        let height_msg = if height_ok {
            format!("Room {id} ceiling height {h_mm:.1} mm meets minimum {min_ceiling_mm:.1} mm.")
        } else {
            format!("Room {id} ceiling height {h_mm:.1} mm is below {min_ceiling_mm:.1} mm.")
        };
        findings.push(ComplianceFinding {
            rule_id: "STATUTORY_CEILING_HEIGHT".to_owned(),
            severity: Severity::from_pass(height_ok),
            citation: hab.ceiling_height_citation.clone(),
            element_id: Some(room.element_id.clone()),
            node_id: room.node_id,
            global_id: room.global_id.clone(),
            measured: format!("{h_mm:.1} mm"),
            required: format!(">= {min_ceiling_mm:.1} mm ({})", input.purpose_group),
            message: height_msg,
        });
    }
}

fn validate_jurisdiction_alignment(
    input: &BuildingComplianceInput,
    pack: &StatutoryRulePack,
) -> Result<(), CodeError> {
    input.jurisdiction.validate()?;
    input.local_authority.validate()?;
    if pack.jurisdiction != input.jurisdiction {
        return Err(CodeError::UnsupportedJurisdiction(format!(
            "rule pack jurisdiction `{}` does not match building jurisdiction `{}`",
            pack.jurisdiction, input.jurisdiction
        )));
    }
    if !pack.supports_authority(&input.local_authority) {
        return Err(CodeError::UnsupportedJurisdiction(format!(
            "local authority `{}` is not supported by rule pack `{}`",
            input.local_authority, pack.jurisdiction
        )));
    }
    Ok(())
}

fn append_manual_review_findings(
    input: &BuildingComplianceInput,
    overlay: &LocalOverlayRule,
    findings: &mut Vec<ComplianceFinding>,
) {
    for clause in &overlay.manual_review_clauses {
        let height_applies = clause
            .min_topmost_floor_m
            .is_none_or(|min_h| input.topmost_occupied_floor_m > min_h);
        let purpose_applies = clause.purpose_groups.is_empty()
            || clause.purpose_groups.contains(&input.purpose_group);
        if height_applies && purpose_applies {
            findings.push(ComplianceFinding {
                rule_id: clause.rule_id.clone(),
                severity: Severity::ManualReview,
                citation: clause.citation.clone(),
                element_id: None,
                node_id: None,
                global_id: None,
                measured: format!("Pending {} manual review", overlay.authority_name),
                required: clause.required.clone(),
                message: clause.message.clone(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use aecr_pig::{ElementGuid, NodeId, VerificationState};

    use super::ComplianceEngine;
    use crate::error::CodeError;
    use crate::jurisdiction::{AuthorityId, ClauseCitation, JurisdictionId, PurposeGroup};
    use crate::model::{
        AccessibleToiletInput, BuildingComplianceInput, CompartmentInput, CorridorInput, DoorInput,
        EscapeRouteInput, HabitableRoomInput, RampInput, StaircaseInput,
    };
    use crate::report::Severity;
    use crate::rules::{LocalOverlayRule, ManualReviewClause, StatutoryRulePack};

    fn full_sample_building(
        jurisdiction: JurisdictionId,
        local_authority: AuthorityId,
    ) -> BuildingComplianceInput {
        BuildingComplianceInput {
            project_name: "Multi-Jurisdiction Civic Tower".to_owned(),
            jurisdiction,
            local_authority,
            purpose_group: PurposeGroup::Office,
            topmost_occupied_floor_m: 24.0,
            sprinklered: false,
            has_fire_lift: true,
            has_dry_riser: true,
            has_wet_riser: false,
            compartments: vec![CompartmentInput {
                element_id: "CMP-L01".to_owned(),
                node_id: Some(NodeId(10)),
                global_id: Some(ElementGuid::from_seed(b"cmp-l01")),
                floor_area_m2: 1800.0,
                fire_resistance_hours: 1.5,
            }],
            escape_routes: vec![EscapeRouteInput {
                element_id: "ER-L01".to_owned(),
                node_id: Some(NodeId(11)),
                global_id: Some(ElementGuid::from_seed(b"er-l01")),
                travel_distance_m: 32.0,
                is_dead_end: false,
            }],
            staircases: vec![
                StaircaseInput {
                    element_id: "ST-CORE-A".to_owned(),
                    node_id: Some(NodeId(12)),
                    global_id: Some(ElementGuid::from_seed(b"st-core-a")),
                    clear_width_mm: 1150.0,
                },
                StaircaseInput {
                    element_id: "ST-CORE-B".to_owned(),
                    node_id: Some(NodeId(13)),
                    global_id: Some(ElementGuid::from_seed(b"st-core-b")),
                    clear_width_mm: 1150.0,
                },
            ],
            doors: vec![DoorInput {
                element_id: "DR-MAIN".to_owned(),
                node_id: Some(NodeId(14)),
                global_id: Some(ElementGuid::from_seed(b"dr-main")),
                clear_width_mm: 920.0,
                is_main_entrance: true,
            }],
            corridors: vec![CorridorInput {
                element_id: "COR-L01".to_owned(),
                node_id: Some(NodeId(15)),
                global_id: Some(ElementGuid::from_seed(b"cor-l01")),
                clear_width_mm: 1500.0,
            }],
            ramps: vec![RampInput {
                element_id: "RMP-EXT".to_owned(),
                node_id: Some(NodeId(16)),
                global_id: Some(ElementGuid::from_seed(b"rmp-ext")),
                rise_mm: 300.0,
                run_mm: 3600.0,
            }],
            accessible_toilets: vec![AccessibleToiletInput {
                element_id: "WC-ACC-01".to_owned(),
                node_id: Some(NodeId(17)),
                global_id: Some(ElementGuid::from_seed(b"wc-acc-01")),
                turning_diameter_mm: 1550.0,
            }],
            habitable_rooms: vec![HabitableRoomInput {
                element_id: "RM-OFC-01".to_owned(),
                node_id: Some(NodeId(18)),
                global_id: Some(ElementGuid::from_seed(b"rm-ofc-01")),
                floor_area_m2: 40.0,
                natural_lighting_area_m2: 4.5,
                natural_ventilation_area_m2: 2.2,
                ceiling_height_mm: 2800.0,
            }],
        }
    }

    #[test]
    fn iso_baseline_and_custom_json_pack_evaluation() -> Result<(), CodeError> {
        let iso_input = full_sample_building(
            JurisdictionId::iso_baseline(),
            AuthorityId::default_authority(),
        );
        let iso_pack = StatutoryRulePack::builtin("iso-baseline")?;
        let via_pack = ComplianceEngine::evaluate(&iso_input, &iso_pack)?;
        let via_builtin = ComplianceEngine::evaluate_builtin(&iso_input)?;
        assert_eq!(via_pack, via_builtin);
        assert_eq!(via_pack.verification_state(), VerificationState::FreshPass);
        assert_eq!(via_pack.summary.manual_review, 2);
        assert!(
            via_pack
                .findings
                .iter()
                .any(|f| f.citation.statute.contains("ISO 21542"))
        );

        let mut custom = iso_pack;
        custom.jurisdiction = JurisdictionId::new("eu-sample")?;
        custom.pack_name = "Synthetic EU Sample Rule Pack".to_owned();
        custom
            .supported_authorities
            .push(AuthorityId::new("de-berlin")?);
        if let Some(office_stair) = custom.fire_safety.staircases.get_mut(&PurposeGroup::Office) {
            office_stair.min_clear_width_mm = 1250.0;
        }
        custom
            .statutory_habitable
            .min_ceiling_height_mm_by_purpose
            .insert(PurposeGroup::Office, 2900.0);
        custom.local_authority_overlays.insert(
            "de-berlin".to_owned(),
            LocalOverlayRule {
                authority_name: "Berlin Bauaufsicht".to_owned(),
                manual_review_clauses: vec![ManualReviewClause {
                    rule_id: "EU_BERLIN_SOLAR_ROOF".to_owned(),
                    citation: ClauseCitation::new(
                        "Berlin Building Directive",
                        "Article 12",
                        "2025 Edition",
                    ),
                    min_topmost_floor_m: None,
                    purpose_groups: Vec::new(),
                    required: "Municipal solar PV readiness endorsement".to_owned(),
                    message: "Confirm roof PV allocation with Berlin Bauaufsicht.".to_owned(),
                }],
            },
        );

        let custom_json = serde_json::to_string(&custom)?;
        let loaded_eu = StatutoryRulePack::from_json_str(&custom_json)?;

        let eu_input = full_sample_building(
            JurisdictionId::new("eu-sample")?,
            AuthorityId::new("de-berlin")?,
        );
        let eu_report = ComplianceEngine::evaluate(&eu_input, &loaded_eu)?;
        assert_eq!(eu_report.verification_state(), VerificationState::FreshFail);
        assert!(
            eu_report
                .findings
                .iter()
                .any(|f| { f.rule_id == "FIRE_STAIRCASE_WIDTH" && f.severity == Severity::Fail })
        );
        assert!(
            eu_report.findings.iter().any(|f| {
                f.rule_id == "STATUTORY_CEILING_HEIGHT" && f.severity == Severity::Fail
            })
        );
        assert!(eu_report.findings.iter().any(|f| {
            f.rule_id == "EU_BERLIN_SOLAR_ROOF"
                && f.severity == Severity::ManualReview
                && f.measured.contains("Berlin Bauaufsicht")
        }));
        Ok(())
    }

    #[test]
    fn multi_pack_divergence_across_regional_packs() -> Result<(), CodeError> {
        let base_pen = full_sample_building(
            JurisdictionId::new("my-peninsular-ubbl")?,
            AuthorityId::default_authority(),
        );
        let mut base_swk = base_pen.clone();
        base_swk.jurisdiction = JurisdictionId::new("my-sarawak-sbo")?;
        let mut base_sbh = base_pen.clone();
        base_sbh.jurisdiction = JurisdictionId::new("my-sabah-bylaws")?;

        let pen_default = ComplianceEngine::evaluate_builtin(&base_pen)?;
        let swk_default = ComplianceEngine::evaluate_builtin(&base_swk)?;
        let sbh_default = ComplianceEngine::evaluate_builtin(&base_sbh)?;
        assert_ne!(pen_default.findings, swk_default.findings);
        assert_ne!(swk_default.findings, sbh_default.findings);
        assert_ne!(pen_default.findings, sbh_default.findings);

        let peninsular = ComplianceEngine::evaluate_builtin(&full_sample_building(
            JurisdictionId::new("my-peninsular-ubbl")?,
            AuthorityId::new("dbkl")?,
        ))?;
        let sarawak = ComplianceEngine::evaluate_builtin(&full_sample_building(
            JurisdictionId::new("my-sarawak-sbo")?,
            AuthorityId::new("dbku")?,
        ))?;
        let sabah = ComplianceEngine::evaluate_builtin(&full_sample_building(
            JurisdictionId::new("my-sabah-bylaws")?,
            AuthorityId::new("dbkk")?,
        ))?;

        assert_eq!(
            peninsular.verification_state(),
            VerificationState::FreshPass
        );
        assert_eq!(sarawak.verification_state(), VerificationState::FreshPass);
        assert_eq!(sabah.verification_state(), VerificationState::FreshPass);

        let pen_statutes: Vec<&str> = peninsular
            .findings
            .iter()
            .map(|f| f.citation.statute.as_str())
            .collect();
        let swk_statutes: Vec<&str> = sarawak
            .findings
            .iter()
            .map(|f| f.citation.statute.as_str())
            .collect();
        let sbh_statutes: Vec<&str> = sabah
            .findings
            .iter()
            .map(|f| f.citation.statute.as_str())
            .collect();

        assert!(
            pen_statutes
                .iter()
                .any(|s| s.contains("1984 (2021 Amendment)"))
        );
        assert!(
            swk_statutes
                .iter()
                .any(|s| s.contains("Sarawak Building Ordinance 1994"))
        );
        assert!(sbh_statutes.iter().any(|s| s.contains("Sabah")));
        assert_ne!(pen_statutes, swk_statutes);
        assert_ne!(swk_statutes, sbh_statutes);
        assert_ne!(pen_statutes, sbh_statutes);

        let mut narrow_stair = full_sample_building(
            JurisdictionId::new("my-peninsular-ubbl")?,
            AuthorityId::default_authority(),
        );
        narrow_stair.staircases[0].clear_width_mm = 1080.0;
        let pen_narrow = ComplianceEngine::evaluate_builtin(&narrow_stair)?;
        assert_eq!(
            pen_narrow.verification_state(),
            VerificationState::FreshFail
        );

        narrow_stair.jurisdiction = JurisdictionId::new("my-sarawak-sbo")?;
        let swk_narrow = ComplianceEngine::evaluate_builtin(&narrow_stair)?;
        assert_eq!(
            swk_narrow.verification_state(),
            VerificationState::FreshPass
        );
        Ok(())
    }

    #[test]
    fn habitable_lighting_ventilation_ceiling_and_manual_review() -> Result<(), CodeError> {
        let mut input = full_sample_building(
            JurisdictionId::new("my-peninsular-ubbl")?,
            AuthorityId::new("ppj")?,
        );
        input.purpose_group = PurposeGroup::SmallResidential;
        input.habitable_rooms = vec![
            HabitableRoomInput {
                element_id: "RM-PASS".to_owned(),
                node_id: Some(NodeId(101)),
                global_id: None,
                floor_area_m2: 20.0,
                natural_lighting_area_m2: 2.0,
                natural_ventilation_area_m2: 1.0,
                ceiling_height_mm: 2500.0,
            },
            HabitableRoomInput {
                element_id: "RM-FAIL".to_owned(),
                node_id: Some(NodeId(102)),
                global_id: None,
                floor_area_m2: 20.0,
                natural_lighting_area_m2: 1.8,
                natural_ventilation_area_m2: 0.9,
                ceiling_height_mm: 2400.0,
            },
        ];

        let report = ComplianceEngine::evaluate_builtin(&input)?;
        assert_eq!(report.verification_state(), VerificationState::FreshFail);
        assert!(report.summary.manual_review >= 1);

        let room_fail_rules: Vec<&str> = report
            .findings
            .iter()
            .filter(|f| f.element_id.as_deref() == Some("RM-FAIL"))
            .filter(|f| f.severity == Severity::Fail)
            .map(|f| f.rule_id.as_str())
            .collect();
        assert_eq!(
            room_fail_rules,
            vec![
                "STATUTORY_NATURAL_LIGHTING",
                "STATUTORY_NATURAL_VENTILATION",
                "STATUTORY_CEILING_HEIGHT",
            ]
        );

        let ppj = report
            .findings
            .iter()
            .find(|f| f.rule_id == "PSP_PPJ_PUDG_CONTROL");
        assert_eq!(ppj.map(|f| f.severity), Some(Severity::ManualReview));
        Ok(())
    }

    #[test]
    fn rejects_mismatched_jurisdiction_and_unsupported_authority() -> Result<(), CodeError> {
        let mismatched_auth = full_sample_building(
            JurisdictionId::new("my-sarawak-sbo")?,
            AuthorityId::new("dbkl")?,
        );
        assert!(matches!(
            ComplianceEngine::evaluate_builtin(&mismatched_auth),
            Err(CodeError::UnsupportedJurisdiction(_))
        ));

        let iso_pack = StatutoryRulePack::builtin("iso-baseline")?;
        let unsupported_iso_auth =
            full_sample_building(JurisdictionId::iso_baseline(), AuthorityId::new("nyc-dob")?);
        assert!(matches!(
            ComplianceEngine::evaluate(&unsupported_iso_auth, &iso_pack),
            Err(CodeError::UnsupportedJurisdiction(_))
        ));

        let wrong_pack_input = full_sample_building(
            JurisdictionId::new("us-ibc-2024")?,
            AuthorityId::default_authority(),
        );
        assert!(matches!(
            ComplianceEngine::evaluate(&wrong_pack_input, &iso_pack),
            Err(CodeError::UnsupportedJurisdiction(_))
        ));
        Ok(())
    }
}
