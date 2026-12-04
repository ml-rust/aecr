//! Habitable room statutory compliance, PBT manual review overlays, and top-level engine.

use crate::accessibility::evaluate_accessibility_rules;
use crate::error::CodeError;
use crate::fire::evaluate_fire_rules;
use crate::jurisdiction::LocalAuthorityOverlay;
use crate::model::BuildingComplianceInput;
use crate::report::{ComplianceFinding, ComplianceReport, Severity};
use crate::rules::{LocalAuthorityRuleOverlay, StatutoryRulePack};

const EPS: f64 = 1e-9;

/// Top-level Malaysian multi-jurisdiction statutory compliance evaluation engine.
#[derive(Debug, Clone, Copy, Default)]
pub struct ComplianceEngine;

impl ComplianceEngine {
    /// Evaluates `input` against the embedded [`StatutoryRulePack`] for `input.jurisdiction`.
    pub fn evaluate(input: &BuildingComplianceInput) -> Result<ComplianceReport, CodeError> {
        let pack = StatutoryRulePack::for_jurisdiction(input.jurisdiction)?;
        Self::evaluate_with_pack(input, &pack)
    }

    /// Evaluates `input` against an explicitly supplied [`StatutoryRulePack`].
    pub fn evaluate_with_pack(
        input: &BuildingComplianceInput,
        pack: &StatutoryRulePack,
    ) -> Result<ComplianceReport, CodeError> {
        validate_jurisdiction_alignment(input, pack)?;

        pack.validate()?;
        input.validate()?;

        let mut findings = evaluate_fire_rules(input, pack)?;
        findings.extend(evaluate_accessibility_rules(input, pack)?);
        findings.extend(evaluate_habitable_rules(input, pack)?);

        Ok(ComplianceReport::new(
            input.project_name.clone(),
            input.jurisdiction,
            input.local_authority,
            findings,
        ))
    }
}

/// Evaluates habitable room lighting, ventilation, ceiling height, and PBT manual review rules.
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
        .get(&LocalAuthorityOverlay::Default)
        .ok_or_else(|| {
            CodeError::RuleEvalError("missing Default local authority overlay".to_owned())
        })?;
    append_manual_review_findings(input, default_overlay, &mut findings);

    if input.local_authority != LocalAuthorityOverlay::Default {
        let authority_overlay = pack
            .local_authority_overlays
            .get(&input.local_authority)
            .ok_or_else(|| {
                CodeError::UnsupportedJurisdiction(format!(
                    "missing rule overlay for {:?}",
                    input.local_authority
                ))
            })?;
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
    if pack.jurisdiction != input.jurisdiction {
        return Err(CodeError::UnsupportedJurisdiction(format!(
            "rule pack jurisdiction {:?} does not match building jurisdiction {:?}",
            pack.jurisdiction, input.jurisdiction
        )));
    }
    if !input.jurisdiction.supports_authority(input.local_authority) {
        return Err(CodeError::UnsupportedJurisdiction(format!(
            "local authority {:?} is not supported under {:?}",
            input.local_authority, input.jurisdiction
        )));
    }
    Ok(())
}

fn append_manual_review_findings(
    input: &BuildingComplianceInput,
    overlay: &LocalAuthorityRuleOverlay,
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
                severity: Severity::ManualPspReview,
                citation: clause.citation.clone(),
                element_id: None,
                node_id: None,
                global_id: None,
                measured: format!("Pending {} PSP verification", overlay.authority_name),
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
    use crate::jurisdiction::{JurisdictionTrack, LocalAuthorityOverlay, PurposeGroup};
    use crate::model::{
        AccessibleToiletInput, BuildingComplianceInput, CompartmentInput, CorridorInput, DoorInput,
        EscapeRouteInput, HabitableRoomInput, RampInput, StaircaseInput,
    };
    use crate::report::Severity;

    fn full_sample_building(
        jurisdiction: JurisdictionTrack,
        local_authority: LocalAuthorityOverlay,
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
                element_id: "WC-OKU-01".to_owned(),
                node_id: Some(NodeId(17)),
                global_id: Some(ElementGuid::from_seed(b"wc-oku-01")),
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
    fn multi_jurisdiction_divergence_produces_distinct_citations() -> Result<(), CodeError> {
        let base_pen = full_sample_building(
            JurisdictionTrack::PeninsularUbbl,
            LocalAuthorityOverlay::Default,
        );
        let mut base_swk = base_pen.clone();
        base_swk.jurisdiction = JurisdictionTrack::SarawakSbo;
        let mut base_sbh = base_pen.clone();
        base_sbh.jurisdiction = JurisdictionTrack::SabahByLaws;

        let pen_default = ComplianceEngine::evaluate(&base_pen)?;
        let swk_default = ComplianceEngine::evaluate(&base_swk)?;
        let sbh_default = ComplianceEngine::evaluate(&base_sbh)?;
        assert_ne!(pen_default.findings, swk_default.findings);
        assert_ne!(swk_default.findings, sbh_default.findings);
        assert_ne!(pen_default.findings, sbh_default.findings);

        let peninsular = ComplianceEngine::evaluate(&full_sample_building(
            JurisdictionTrack::PeninsularUbbl,
            LocalAuthorityOverlay::Dbkl,
        ))?;
        let sarawak = ComplianceEngine::evaluate(&full_sample_building(
            JurisdictionTrack::SarawakSbo,
            LocalAuthorityOverlay::Dbku,
        ))?;
        let sabah = ComplianceEngine::evaluate(&full_sample_building(
            JurisdictionTrack::SabahByLaws,
            LocalAuthorityOverlay::Dbkk,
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
            JurisdictionTrack::PeninsularUbbl,
            LocalAuthorityOverlay::Default,
        );
        narrow_stair.staircases[0].clear_width_mm = 1080.0;
        let pen_narrow = ComplianceEngine::evaluate(&narrow_stair)?;
        assert_eq!(
            pen_narrow.verification_state(),
            VerificationState::FreshFail
        );

        narrow_stair.jurisdiction = JurisdictionTrack::SarawakSbo;
        let swk_narrow = ComplianceEngine::evaluate(&narrow_stair)?;
        assert_eq!(
            swk_narrow.verification_state(),
            VerificationState::FreshPass
        );
        Ok(())
    }

    #[test]
    fn habitable_lighting_ventilation_ceiling_and_manual_psp_review() -> Result<(), CodeError> {
        let mut input = full_sample_building(
            JurisdictionTrack::PeninsularUbbl,
            LocalAuthorityOverlay::Ppj,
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

        let report = ComplianceEngine::evaluate(&input)?;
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
        assert_eq!(ppj.map(|f| f.severity), Some(Severity::ManualPspReview));
        Ok(())
    }

    #[test]
    fn rejects_mismatched_local_authority_overlay() {
        let mismatched =
            full_sample_building(JurisdictionTrack::SarawakSbo, LocalAuthorityOverlay::Dbkl);
        let res = ComplianceEngine::evaluate(&mismatched);
        assert!(matches!(res, Err(CodeError::UnsupportedJurisdiction(_))));
    }
}
