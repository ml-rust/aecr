//! Universal design and accessibility compliance evaluator.

use crate::error::CodeError;
use crate::model::BuildingComplianceInput;
use crate::report::{ComplianceFinding, Severity};
use crate::rules::StatutoryRulePack;

const EPS: f64 = 1e-9;

/// Evaluates universal design accessibility rules against `pack` and emits cited findings.
pub fn evaluate_accessibility_rules(
    input: &BuildingComplianceInput,
    pack: &StatutoryRulePack,
) -> Result<Vec<ComplianceFinding>, CodeError> {
    input.validate_accessibility()?;

    let mut findings = Vec::with_capacity(
        input.ramps.len()
            + input.doors.len()
            + input.corridors.len()
            + input.accessible_toilets.len(),
    );
    let acc = &pack.accessibility;

    evaluate_ramps(input, acc, &mut findings);
    evaluate_doors(input, acc, &mut findings);
    evaluate_corridors(input, acc, &mut findings);
    evaluate_toilets(input, acc, &mut findings);

    Ok(findings)
}

fn evaluate_ramps(
    input: &BuildingComplianceInput,
    acc: &crate::rules::AccessibilityRules,
    findings: &mut Vec<ComplianceFinding>,
) {
    let max_gradient = 1.0 / acc.max_ramp_gradient_denominator;
    for ramp in &input.ramps {
        let id = &ramp.element_id;
        let gradient = ramp.rise_mm / ramp.run_mm;
        let ok = gradient <= max_gradient + EPS;
        let measured = if ramp.rise_mm <= EPS {
            "level (0.00%)".to_owned()
        } else {
            let ratio_den = ramp.run_mm / ramp.rise_mm;
            format!("1:{ratio_den:.2} ({:.2}%)", gradient * 100.0)
        };
        let required = format!(
            "<= 1:{:.0} ({:.2}%)",
            acc.max_ramp_gradient_denominator,
            max_gradient * 100.0
        );
        let message = if ok {
            format!("Ramp {id} gradient {measured} satisfies maximum {required}.")
        } else {
            format!("Ramp {id} gradient {measured} exceeds maximum {required}.")
        };
        findings.push(ComplianceFinding {
            rule_id: "ACCESSIBILITY_RAMP_GRADIENT".to_owned(),
            severity: Severity::from_pass(ok),
            citation: acc.ramp_citation.clone(),
            element_id: Some(ramp.element_id.clone()),
            node_id: ramp.node_id,
            global_id: ramp.global_id.clone(),
            measured,
            required,
            message,
        });
    }
}

fn evaluate_doors(
    input: &BuildingComplianceInput,
    acc: &crate::rules::AccessibilityRules,
    findings: &mut Vec<ComplianceFinding>,
) {
    for door in &input.doors {
        let id = &door.element_id;
        let w = door.clear_width_mm;
        let (min_w, kind) = if door.is_main_entrance {
            (acc.min_main_entrance_door_clear_width_mm, "main entrance")
        } else {
            (acc.min_internal_door_clear_width_mm, "internal")
        };
        let ok = w + EPS >= min_w;
        let message = if ok {
            format!("Accessible {kind} door {id} clear width {w:.1} mm meets {min_w:.1} mm.")
        } else {
            format!("Accessible {kind} door {id} clear width {w:.1} mm is below {min_w:.1} mm.")
        };
        findings.push(ComplianceFinding {
            rule_id: "ACCESSIBILITY_DOOR_CLEAR_WIDTH".to_owned(),
            severity: Severity::from_pass(ok),
            citation: acc.door_citation.clone(),
            element_id: Some(door.element_id.clone()),
            node_id: door.node_id,
            global_id: door.global_id.clone(),
            measured: format!("{w:.1} mm"),
            required: format!(">= {min_w:.1} mm ({kind})"),
            message,
        });
    }
}

fn evaluate_corridors(
    input: &BuildingComplianceInput,
    acc: &crate::rules::AccessibilityRules,
    findings: &mut Vec<ComplianceFinding>,
) {
    let min_corridor = acc.min_corridor_clear_width_mm;
    for corridor in &input.corridors {
        let id = &corridor.element_id;
        let w = corridor.clear_width_mm;
        let ok = w + EPS >= min_corridor;
        let message = if ok {
            format!("Corridor {id} clear width {w:.1} mm meets minimum {min_corridor:.1} mm.")
        } else {
            format!("Corridor {id} clear width {w:.1} mm is below {min_corridor:.1} mm.")
        };
        findings.push(ComplianceFinding {
            rule_id: "ACCESSIBILITY_CORRIDOR_WIDTH".to_owned(),
            severity: Severity::from_pass(ok),
            citation: acc.corridor_citation.clone(),
            element_id: Some(corridor.element_id.clone()),
            node_id: corridor.node_id,
            global_id: corridor.global_id.clone(),
            measured: format!("{w:.1} mm"),
            required: format!(">= {min_corridor:.1} mm"),
            message,
        });
    }
}

fn evaluate_toilets(
    input: &BuildingComplianceInput,
    acc: &crate::rules::AccessibilityRules,
    findings: &mut Vec<ComplianceFinding>,
) {
    let min_turn = acc.min_accessible_toilet_turning_diameter_mm;
    for toilet in &input.accessible_toilets {
        let id = &toilet.element_id;
        let diam = toilet.turning_diameter_mm;
        let ok = diam + EPS >= min_turn;
        let message = if ok {
            format!("Accessible toilet {id} turning circle {diam:.1} mm meets {min_turn:.1} mm.")
        } else {
            format!("Accessible toilet {id} turning circle {diam:.1} mm is below {min_turn:.1} mm.")
        };
        findings.push(ComplianceFinding {
            rule_id: "ACCESSIBILITY_TOILET_TURNING_CIRCLE".to_owned(),
            severity: Severity::from_pass(ok),
            citation: acc.toilet_citation.clone(),
            element_id: Some(toilet.element_id.clone()),
            node_id: toilet.node_id,
            global_id: toilet.global_id.clone(),
            measured: format!("{diam:.1} mm"),
            required: format!(">= {min_turn:.1} mm"),
            message,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::evaluate_accessibility_rules;
    use crate::error::CodeError;
    use crate::jurisdiction::{AuthorityId, JurisdictionId, PurposeGroup};
    use crate::model::{
        AccessibleToiletInput, BuildingComplianceInput, CorridorInput, DoorInput, RampInput,
    };
    use crate::report::Severity;
    use crate::rules::StatutoryRulePack;

    fn empty_building() -> BuildingComplianceInput {
        BuildingComplianceInput {
            project_name: "Accessibility Boundary Suite".to_owned(),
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
            doors: Vec::new(),
            corridors: Vec::new(),
            ramps: Vec::new(),
            accessible_toilets: Vec::new(),
            habitable_rooms: Vec::new(),
        }
    }

    #[test]
    fn baseline_ramp_door_corridor_and_toilet_boundaries() -> Result<(), CodeError> {
        let pack = StatutoryRulePack::builtin("iso-baseline")?;
        let mut input = empty_building();

        input.ramps = vec![
            RampInput {
                element_id: "RMP-1-12".to_owned(),
                node_id: None,
                global_id: None,
                rise_mm: 500.0,
                run_mm: 6000.0,
            },
            RampInput {
                element_id: "RMP-1-11".to_owned(),
                node_id: None,
                global_id: None,
                rise_mm: 500.0,
                run_mm: 5500.0,
            },
        ];

        input.doors = vec![
            DoorInput {
                element_id: "DR-INT-850".to_owned(),
                node_id: None,
                global_id: None,
                clear_width_mm: 850.0,
                is_main_entrance: false,
            },
            DoorInput {
                element_id: "DR-MAIN-900".to_owned(),
                node_id: None,
                global_id: None,
                clear_width_mm: 900.0,
                is_main_entrance: true,
            },
            DoorInput {
                element_id: "DR-INT-800".to_owned(),
                node_id: None,
                global_id: None,
                clear_width_mm: 800.0,
                is_main_entrance: false,
            },
            DoorInput {
                element_id: "DR-MAIN-850".to_owned(),
                node_id: None,
                global_id: None,
                clear_width_mm: 850.0,
                is_main_entrance: true,
            },
        ];

        input.corridors = vec![
            CorridorInput {
                element_id: "COR-1200".to_owned(),
                node_id: None,
                global_id: None,
                clear_width_mm: 1200.0,
            },
            CorridorInput {
                element_id: "COR-1100".to_owned(),
                node_id: None,
                global_id: None,
                clear_width_mm: 1100.0,
            },
        ];

        input.accessible_toilets = vec![
            AccessibleToiletInput {
                element_id: "WC-1500".to_owned(),
                node_id: None,
                global_id: None,
                turning_diameter_mm: 1500.0,
            },
            AccessibleToiletInput {
                element_id: "WC-1400".to_owned(),
                node_id: None,
                global_id: None,
                turning_diameter_mm: 1400.0,
            },
        ];

        let findings = evaluate_accessibility_rules(&input, &pack)?;
        let find_sev = |id: &str| -> Option<Severity> {
            findings
                .iter()
                .find(|f| f.element_id.as_deref() == Some(id))
                .map(|f| f.severity)
        };

        assert_eq!(find_sev("RMP-1-12"), Some(Severity::Pass));
        assert_eq!(find_sev("RMP-1-11"), Some(Severity::Fail));
        assert_eq!(find_sev("DR-INT-850"), Some(Severity::Pass));
        assert_eq!(find_sev("DR-MAIN-900"), Some(Severity::Pass));
        assert_eq!(find_sev("DR-INT-800"), Some(Severity::Fail));
        assert_eq!(find_sev("DR-MAIN-850"), Some(Severity::Fail));
        assert_eq!(find_sev("COR-1200"), Some(Severity::Pass));
        assert_eq!(find_sev("COR-1100"), Some(Severity::Fail));
        assert_eq!(find_sev("WC-1500"), Some(Severity::Pass));
        assert_eq!(find_sev("WC-1400"), Some(Severity::Fail));

        assert!(
            findings
                .iter()
                .all(|f| f.rule_id.starts_with("ACCESSIBILITY_"))
        );
        Ok(())
    }
}
