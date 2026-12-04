//! Fire safety, means of escape, compartmentation, and BOMBA riser/lift compliance evaluator.

use crate::error::CodeError;
use crate::model::BuildingComplianceInput;
use crate::report::{ComplianceFinding, Severity};
use crate::rules::StatutoryRulePack;

const EPS: f64 = 1e-9;

/// Evaluates fire safety rules against `pack` and returns cited [`ComplianceFinding`] items.
pub fn evaluate_fire_rules(
    input: &BuildingComplianceInput,
    pack: &StatutoryRulePack,
) -> Result<Vec<ComplianceFinding>, CodeError> {
    input.validate_fire()?;

    let td_rule = pack
        .fire_safety
        .travel_distances
        .get(&input.purpose_group)
        .ok_or_else(|| {
            CodeError::RuleEvalError(format!(
                "missing travel distance rule for {:?}",
                input.purpose_group
            ))
        })?;
    let comp_rule = pack
        .fire_safety
        .compartments
        .get(&input.purpose_group)
        .ok_or_else(|| {
            CodeError::RuleEvalError(format!(
                "missing compartment rule for {:?}",
                input.purpose_group
            ))
        })?;
    let stair_rule = pack
        .fire_safety
        .staircases
        .get(&input.purpose_group)
        .ok_or_else(|| {
            CodeError::RuleEvalError(format!(
                "missing staircase rule for {:?}",
                input.purpose_group
            ))
        })?;

    let mut findings = Vec::with_capacity(
        input.escape_routes.len() + input.compartments.len() * 2 + input.staircases.len() + 4,
    );

    evaluate_escape_routes(input, pack, td_rule, &mut findings);
    evaluate_compartments(input, pack, comp_rule, &mut findings);
    evaluate_staircases(input, pack, stair_rule, &mut findings);
    evaluate_exit_count(input, pack, stair_rule.min_exit_count, &mut findings);
    evaluate_height_installations(input, pack, &mut findings);

    Ok(findings)
}

fn evaluate_escape_routes(
    input: &BuildingComplianceInput,
    pack: &StatutoryRulePack,
    td_rule: &crate::rules::TravelDistanceRule,
    findings: &mut Vec<ComplianceFinding>,
) {
    for route in &input.escape_routes {
        let (rule_id, kind, max_m) = match (route.is_dead_end, input.sprinklered) {
            (true, false) => (
                "FIRE_TRAVEL_DEAD_END",
                "dead-end (unsprinklered)",
                td_rule.dead_end_unsprinklered_m,
            ),
            (true, true) => (
                "FIRE_TRAVEL_DEAD_END",
                "dead-end (sprinklered)",
                td_rule.dead_end_sprinklered_m,
            ),
            (false, false) => (
                "FIRE_TRAVEL_TWO_WAY",
                "two-way (unsprinklered)",
                td_rule.two_way_unsprinklered_m,
            ),
            (false, true) => (
                "FIRE_TRAVEL_TWO_WAY",
                "two-way (sprinklered)",
                td_rule.two_way_sprinklered_m,
            ),
        };
        let d = route.travel_distance_m;
        let ok = d <= max_m + EPS;
        let id = &route.element_id;
        let message = if ok {
            format!("Escape route {id} satisfies {kind} travel limit ({d:.2} m <= {max_m:.2} m).")
        } else {
            format!("Escape route {id} exceeds {kind} travel limit ({d:.2} m > {max_m:.2} m).")
        };
        findings.push(ComplianceFinding {
            rule_id: rule_id.to_owned(),
            severity: Severity::from_pass(ok),
            citation: pack.fire_safety.travel_distance_citation.clone(),
            element_id: Some(route.element_id.clone()),
            node_id: route.node_id,
            global_id: route.global_id.clone(),
            measured: format!("{d:.2} m"),
            required: format!("<= {max_m:.2} m ({kind})"),
            message,
        });
    }
}

fn evaluate_compartments(
    input: &BuildingComplianceInput,
    pack: &StatutoryRulePack,
    comp_rule: &crate::rules::CompartmentRule,
    findings: &mut Vec<ComplianceFinding>,
) {
    for comp in &input.compartments {
        let id = &comp.element_id;
        let area = comp.floor_area_m2;
        let max_area = comp_rule.max_floor_area_m2;
        let area_ok = area <= max_area + EPS;
        let area_msg = if area_ok {
            format!("Compartment {id} floor area {area:.2} m2 is within max {max_area:.2} m2.")
        } else {
            format!("Compartment {id} floor area {area:.2} m2 exceeds max {max_area:.2} m2.")
        };
        findings.push(ComplianceFinding {
            rule_id: "FIRE_COMPARTMENT_AREA".to_owned(),
            severity: Severity::from_pass(area_ok),
            citation: pack.fire_safety.compartment_citation.clone(),
            element_id: Some(comp.element_id.clone()),
            node_id: comp.node_id,
            global_id: comp.global_id.clone(),
            measured: format!("{area:.2} m2"),
            required: format!("<= {max_area:.2} m2"),
            message: area_msg,
        });

        let frp = comp.fire_resistance_hours;
        let min_frp = comp_rule.min_fire_resistance_hours;
        let frp_ok = frp + EPS >= min_frp;
        let frp_msg = if frp_ok {
            format!("Compartment {id} fire resistance {frp:.2} h meets minimum {min_frp:.2} h.")
        } else {
            format!("Compartment {id} fire resistance {frp:.2} h is below minimum {min_frp:.2} h.")
        };
        findings.push(ComplianceFinding {
            rule_id: "FIRE_COMPARTMENT_FRP".to_owned(),
            severity: Severity::from_pass(frp_ok),
            citation: pack.fire_safety.compartment_citation.clone(),
            element_id: Some(comp.element_id.clone()),
            node_id: comp.node_id,
            global_id: comp.global_id.clone(),
            measured: format!("{frp:.2} h"),
            required: format!(">= {min_frp:.2} h"),
            message: frp_msg,
        });
    }
}

fn evaluate_staircases(
    input: &BuildingComplianceInput,
    pack: &StatutoryRulePack,
    stair_rule: &crate::rules::StaircaseRule,
    findings: &mut Vec<ComplianceFinding>,
) {
    let min_w = stair_rule.min_clear_width_mm;
    for stair in &input.staircases {
        let id = &stair.element_id;
        let width = stair.clear_width_mm;
        let width_ok = width + EPS >= min_w;
        let message = if width_ok {
            format!("Staircase {id} clear width {width:.1} mm meets minimum {min_w:.1} mm.")
        } else {
            format!("Staircase {id} clear width {width:.1} mm is below minimum {min_w:.1} mm.")
        };
        findings.push(ComplianceFinding {
            rule_id: "FIRE_STAIRCASE_WIDTH".to_owned(),
            severity: Severity::from_pass(width_ok),
            citation: pack.fire_safety.staircase_citation.clone(),
            element_id: Some(stair.element_id.clone()),
            node_id: stair.node_id,
            global_id: stair.global_id.clone(),
            measured: format!("{width:.1} mm"),
            required: format!(">= {min_w:.1} mm"),
            message,
        });
    }
}

fn evaluate_exit_count(
    input: &BuildingComplianceInput,
    pack: &StatutoryRulePack,
    min_exits: usize,
    findings: &mut Vec<ComplianceFinding>,
) {
    let count = input.staircases.len();
    let multi_storey = input.topmost_occupied_floor_m > 0.0;
    let group = input.purpose_group;
    let (severity, required, message) = if !multi_storey {
        (
            Severity::Pass,
            "not required (single-storey ground floor)".to_owned(),
            "Single-storey ground building requires no upper-floor exit staircases.".to_owned(),
        )
    } else if count >= min_exits {
        (
            Severity::Pass,
            format!(">= {min_exits} exit staircase(s)"),
            format!("Provided {count} exit staircase(s) meets minimum {min_exits} for {group}."),
        )
    } else {
        (
            Severity::Fail,
            format!(">= {min_exits} exit staircase(s)"),
            format!("Provided {count} exit staircase(s) is below {min_exits} for {group}."),
        )
    };

    findings.push(ComplianceFinding {
        rule_id: "FIRE_EXIT_COUNT".to_owned(),
        severity,
        citation: pack.fire_safety.staircase_citation.clone(),
        element_id: None,
        node_id: None,
        global_id: None,
        measured: format!("{count} staircase(s)"),
        required,
        message,
    });
}

fn evaluate_height_installations(
    input: &BuildingComplianceInput,
    pack: &StatutoryRulePack,
    findings: &mut Vec<ComplianceFinding>,
) {
    evaluate_fire_lift(input, pack, findings);
    evaluate_dry_riser(input, pack, findings);
    evaluate_wet_riser(input, pack, findings);
}

fn evaluate_fire_lift(
    input: &BuildingComplianceInput,
    pack: &StatutoryRulePack,
    findings: &mut Vec<ComplianceFinding>,
) {
    let h = input.topmost_occupied_floor_m;
    let lift_min = pack.fire_safety.fire_lift.min_topmost_floor_m;
    let lift_req = h > lift_min;
    let lift_ok = !lift_req || input.has_fire_lift;
    let lift_msg = if !lift_req {
        format!("Fire lift not triggered at floor {h:.2} m (<= {lift_min:.2} m).")
    } else if input.has_fire_lift {
        format!("Dedicated fire lift provided for floor {h:.2} m (> {lift_min:.2} m).")
    } else {
        format!("Dedicated fire lift mandatory when floor {h:.2} m exceeds {lift_min:.2} m.")
    };
    findings.push(ComplianceFinding {
        rule_id: "FIRE_LIFT".to_owned(),
        severity: Severity::from_pass(lift_ok),
        citation: pack.fire_safety.fire_lift.citation.clone(),
        element_id: None,
        node_id: None,
        global_id: None,
        measured: format!("has_fire_lift={}, floor={h:.2} m", input.has_fire_lift),
        required: if lift_req {
            format!("fire lift required (topmost floor > {lift_min:.2} m)")
        } else {
            format!("not required (topmost floor <= {lift_min:.2} m)")
        },
        message: lift_msg,
    });
}

fn evaluate_dry_riser(
    input: &BuildingComplianceInput,
    pack: &StatutoryRulePack,
    findings: &mut Vec<ComplianceFinding>,
) {
    let h = input.topmost_occupied_floor_m;
    let dry_min = pack.fire_safety.dry_riser.min_topmost_floor_exclusive_m;
    let dry_max = pack.fire_safety.dry_riser.max_topmost_floor_inclusive_m;
    let dry_in_band = h > dry_min && h <= dry_max;
    let dry_ok = !dry_in_band || input.has_dry_riser || input.has_wet_riser;
    let dry_msg = if dry_in_band && dry_ok {
        format!("Dry rising main requirement satisfied for topmost floor {h:.2} m.")
    } else if dry_in_band {
        format!("Dry riser mandatory for floor {h:.2} m in ({dry_min:.2} m, {dry_max:.2} m].")
    } else if h > dry_max {
        format!("Dry riser superseded by wet riser at {h:.2} m (> {dry_max:.2} m).")
    } else {
        format!("Dry riser not required at topmost floor {h:.2} m (<= {dry_min:.2} m).")
    };
    findings.push(ComplianceFinding {
        rule_id: "FIRE_DRY_RISER".to_owned(),
        severity: Severity::from_pass(dry_ok),
        citation: pack.fire_safety.dry_riser.citation.clone(),
        element_id: None,
        node_id: None,
        global_id: None,
        measured: format!(
            "has_dry_riser={}, has_wet_riser={}, floor={h:.2} m",
            input.has_dry_riser, input.has_wet_riser
        ),
        required: if dry_in_band {
            format!("dry riser required ({dry_min:.2} m < floor <= {dry_max:.2} m)")
        } else if h > dry_max {
            format!("superseded by wet riser above {dry_max:.2} m")
        } else {
            format!("not required (topmost floor <= {dry_min:.2} m)")
        },
        message: dry_msg,
    });
}

fn evaluate_wet_riser(
    input: &BuildingComplianceInput,
    pack: &StatutoryRulePack,
    findings: &mut Vec<ComplianceFinding>,
) {
    let h = input.topmost_occupied_floor_m;
    let wet_min = pack.fire_safety.wet_riser.min_topmost_floor_m;
    let wet_req = h > wet_min;
    let wet_ok = !wet_req || input.has_wet_riser;
    let wet_msg = if !wet_req {
        format!("Wet riser not required at topmost floor {h:.2} m (<= {wet_min:.2} m).")
    } else if input.has_wet_riser {
        format!("Wet rising main provided for floor {h:.2} m (> {wet_min:.2} m).")
    } else {
        format!("Wet rising main mandatory when floor {h:.2} m exceeds {wet_min:.2} m.")
    };
    findings.push(ComplianceFinding {
        rule_id: "FIRE_WET_RISER".to_owned(),
        severity: Severity::from_pass(wet_ok),
        citation: pack.fire_safety.wet_riser.citation.clone(),
        element_id: None,
        node_id: None,
        global_id: None,
        measured: format!("has_wet_riser={}, floor={h:.2} m", input.has_wet_riser),
        required: if wet_req {
            format!("wet riser required (topmost floor > {wet_min:.2} m)")
        } else {
            format!("not required (topmost floor <= {wet_min:.2} m)")
        },
        message: wet_msg,
    });
}

#[cfg(test)]
mod tests {
    use super::evaluate_fire_rules;
    use crate::error::CodeError;
    use crate::jurisdiction::{JurisdictionTrack, LocalAuthorityOverlay, PurposeGroup};
    use crate::model::{
        BuildingComplianceInput, CompartmentInput, EscapeRouteInput, StaircaseInput,
    };
    use crate::report::{ComplianceFinding, Severity};
    use crate::rules::StatutoryRulePack;

    fn has_finding(findings: &[ComplianceFinding], rule_id: &str, severity: Severity) -> bool {
        findings
            .iter()
            .any(|f| f.rule_id == rule_id && f.severity == severity)
    }

    fn has_elem_finding(
        findings: &[ComplianceFinding],
        rule_id: &str,
        element_id: &str,
        severity: Severity,
    ) -> bool {
        findings.iter().any(|f| {
            f.rule_id == rule_id
                && f.element_id.as_deref() == Some(element_id)
                && f.severity == severity
        })
    }

    fn base_office_building(topmost_floor_m: f64, sprinklered: bool) -> BuildingComplianceInput {
        BuildingComplianceInput {
            project_name: "Menara BOMBA Test".to_owned(),
            jurisdiction: JurisdictionTrack::PeninsularUbbl,
            local_authority: LocalAuthorityOverlay::Default,
            purpose_group: PurposeGroup::Office,
            topmost_occupied_floor_m: topmost_floor_m,
            sprinklered,
            has_fire_lift: false,
            has_dry_riser: false,
            has_wet_riser: false,
            compartments: Vec::new(),
            escape_routes: Vec::new(),
            staircases: vec![
                StaircaseInput {
                    element_id: "ST-1".to_owned(),
                    node_id: None,
                    global_id: None,
                    clear_width_mm: 1100.0,
                },
                StaircaseInput {
                    element_id: "ST-2".to_owned(),
                    node_id: None,
                    global_id: None,
                    clear_width_mm: 1100.0,
                },
            ],
            doors: Vec::new(),
            corridors: Vec::new(),
            ramps: Vec::new(),
            accessible_toilets: Vec::new(),
            habitable_rooms: Vec::new(),
        }
    }

    #[test]
    fn travel_distance_sprinklered_vs_unsprinklered_boundaries() -> Result<(), CodeError> {
        let pack = StatutoryRulePack::for_jurisdiction(JurisdictionTrack::PeninsularUbbl)?;

        let mut unsprinklered = base_office_building(12.0, false);
        unsprinklered.escape_routes = vec![
            EscapeRouteInput {
                element_id: "ER-DE".to_owned(),
                node_id: None,
                global_id: None,
                travel_distance_m: 18.0,
                is_dead_end: true,
            },
            EscapeRouteInput {
                element_id: "ER-2W".to_owned(),
                node_id: None,
                global_id: None,
                travel_distance_m: 55.0,
                is_dead_end: false,
            },
        ];
        let f_unspr = evaluate_fire_rules(&unsprinklered, &pack)?;
        assert!(has_finding(
            &f_unspr,
            "FIRE_TRAVEL_DEAD_END",
            Severity::Fail
        ));
        assert!(has_finding(&f_unspr, "FIRE_TRAVEL_TWO_WAY", Severity::Fail));

        let mut sprinklered = unsprinklered;
        sprinklered.sprinklered = true;
        let f_spr = evaluate_fire_rules(&sprinklered, &pack)?;
        assert!(has_finding(&f_spr, "FIRE_TRAVEL_DEAD_END", Severity::Pass));
        assert!(has_finding(&f_spr, "FIRE_TRAVEL_TWO_WAY", Severity::Pass));
        Ok(())
    }

    #[test]
    fn compartment_and_staircase_width_boundaries() -> Result<(), CodeError> {
        let pack = StatutoryRulePack::for_jurisdiction(JurisdictionTrack::PeninsularUbbl)?;
        let mut input = base_office_building(12.0, false);
        input.purpose_group = PurposeGroup::Shop;
        input.compartments = vec![
            CompartmentInput {
                element_id: "CMP-OK".to_owned(),
                node_id: None,
                global_id: None,
                floor_area_m2: 2000.0,
                fire_resistance_hours: 2.0,
            },
            CompartmentInput {
                element_id: "CMP-BAD".to_owned(),
                node_id: None,
                global_id: None,
                floor_area_m2: 2100.0,
                fire_resistance_hours: 1.5,
            },
        ];
        input.staircases = vec![
            StaircaseInput {
                element_id: "ST-OK".to_owned(),
                node_id: None,
                global_id: None,
                clear_width_mm: 1100.0,
            },
            StaircaseInput {
                element_id: "ST-NARROW".to_owned(),
                node_id: None,
                global_id: None,
                clear_width_mm: 1000.0,
            },
        ];

        let findings = evaluate_fire_rules(&input, &pack)?;
        assert!(has_elem_finding(
            &findings,
            "FIRE_COMPARTMENT_AREA",
            "CMP-OK",
            Severity::Pass
        ));
        assert!(has_elem_finding(
            &findings,
            "FIRE_COMPARTMENT_AREA",
            "CMP-BAD",
            Severity::Fail
        ));
        assert!(has_elem_finding(
            &findings,
            "FIRE_COMPARTMENT_FRP",
            "CMP-BAD",
            Severity::Fail
        ));
        assert!(has_elem_finding(
            &findings,
            "FIRE_STAIRCASE_WIDTH",
            "ST-NARROW",
            Severity::Fail
        ));
        assert!(has_finding(&findings, "FIRE_EXIT_COUNT", Severity::Pass));

        let mut single_stair = base_office_building(12.0, false);
        single_stair.staircases.truncate(1);
        let single_findings = evaluate_fire_rules(&single_stair, &pack)?;
        assert!(has_finding(
            &single_findings,
            "FIRE_EXIT_COUNT",
            Severity::Fail
        ));
        Ok(())
    }

    #[test]
    fn fire_lift_dry_riser_and_wet_riser_height_boundaries() -> Result<(), CodeError> {
        let pack = StatutoryRulePack::for_jurisdiction(JurisdictionTrack::PeninsularUbbl)?;

        let h18 = base_office_building(18.0, false);
        let f18 = evaluate_fire_rules(&h18, &pack)?;
        assert!(f18.iter().all(|f| f.severity == Severity::Pass));

        let h24_missing = base_office_building(24.0, false);
        let f24_missing = evaluate_fire_rules(&h24_missing, &pack)?;
        assert!(has_finding(&f24_missing, "FIRE_LIFT", Severity::Fail));
        assert!(has_finding(&f24_missing, "FIRE_DRY_RISER", Severity::Fail));
        assert!(has_finding(&f24_missing, "FIRE_WET_RISER", Severity::Pass));

        let mut h30_dry = base_office_building(30.0, false);
        h30_dry.has_fire_lift = true;
        h30_dry.has_dry_riser = true;
        let f30_dry = evaluate_fire_rules(&h30_dry, &pack)?;
        assert!(f30_dry.iter().all(|f| f.severity == Severity::Pass));

        let mut h30_5_dry_only = base_office_building(30.5, false);
        h30_5_dry_only.has_fire_lift = true;
        h30_5_dry_only.has_dry_riser = true;
        let f30_5_fail = evaluate_fire_rules(&h30_5_dry_only, &pack)?;
        assert!(has_finding(&f30_5_fail, "FIRE_WET_RISER", Severity::Fail));

        let mut h30_5_wet = h30_5_dry_only;
        h30_5_wet.has_wet_riser = true;
        let f30_5_pass = evaluate_fire_rules(&h30_5_wet, &pack)?;
        assert!(f30_5_pass.iter().all(|f| f.severity == Severity::Pass));
        Ok(())
    }
}
