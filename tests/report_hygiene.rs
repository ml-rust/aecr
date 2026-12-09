//! Report and template hygiene CI regression gate.
//!
//! Renders sample outputs from every user-facing engineering report and schedule exporter and
//! asserts that zero unresolved `{placeholder}` template tokens leak into the generated text or
//! archival PDF/A-2b artifacts.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use aecr_codes::{
    AuthorityId, ClauseCitation, ComplianceFinding, ComplianceReport, JurisdictionId, Severity,
};
use aecr_cost::{
    BoqDocument, BoqLineItem, Bs8666ShapeCode, CurrencyCode, ElementalSummary, MeasureUnit,
    MeasurementStandard, RebarEntry, RebarGrade, RegionCode, bbs_to_csv, compile_bbs,
    to_csv as boq_to_csv, to_json as boq_to_json,
};
use aecr_draw::dossier::{
    BeamDiagramSeries, CheckAuditRow, DossierHeader, EngineeringDossier, export_dossier_pdf_a2b,
    render_beam_diagram_svg,
};
use aecr_draw::schedule::{ScheduleColumn, ScheduleRow, ScheduleTable, ScheduleValue};
use aecr_pig::physics::{
    FinalCircuitSpec, PhaseAssignment, balance_panel_phases, evaluate_panel_schedule,
};

/// Scans `text` for leaked template placeholders of the form `{identifier}` where `identifier`
/// matches `[A-Za-z_][A-Za-z0-9_.-]*`.
///
/// Ignores JSON objects (`{"key": ...}`), CSS blocks, and numeric ranges containing spaces or
/// punctuation outside identifier characters.
fn find_leaked_placeholders(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut i = 0_usize;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            let start = i + 1;
            let mut j = start;
            while j < bytes.len() && bytes[j] != b'}' && bytes[j] != b'{' {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'}' && j > start {
                let inner = &text[start..j];
                let mut chars = inner.chars();
                let first_ok = chars
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
                let rest_ok =
                    chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
                if first_ok && rest_ok {
                    found.push(format!("{{{inner}}}"));
                }
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    found
}

#[test]
fn placeholder_detector_catches_leaked_tokens_and_ignores_json() {
    let bad = "Project {project_name} failed check {bar_baz} with {foo.id}";
    assert_eq!(
        find_leaked_placeholders(bad),
        vec![
            "{project_name}".to_owned(),
            "{bar_baz}".to_owned(),
            "{foo.id}".to_owned()
        ]
    );
    let clean_json = r#"{"project_name":"Civic Tower","status":"PASS","nested":{"a":1}}"#;
    assert!(find_leaked_placeholders(clean_json).is_empty());
}

#[test]
fn compliance_report_has_zero_leaked_placeholders() -> Result<(), Box<dyn std::error::Error>> {
    let report = ComplianceReport::new(
        "Harborview Mixed-Use Tower",
        JurisdictionId::iso_baseline(),
        AuthorityId::default_authority(),
        vec![
            ComplianceFinding {
                rule_id: "FIRE_TRAVEL_DISTANCE".to_owned(),
                severity: Severity::Pass,
                citation: ClauseCitation::new("ISO 23932", "Clause 7.4", "2018"),
                element_id: Some("COR-L01-01".to_owned()),
                node_id: None,
                global_id: None,
                measured: "28.5 m".to_owned(),
                required: "<= 45.0 m".to_owned(),
                message: "Escape corridor travel distance satisfies statutory limit.".to_owned(),
            },
            ComplianceFinding {
                rule_id: "ACCESS_DOOR_CLEAR_WIDTH".to_owned(),
                severity: Severity::Pass,
                citation: ClauseCitation::new("ISO 21542", "Clause 18.2", "2021"),
                element_id: Some("D-101".to_owned()),
                node_id: None,
                global_id: None,
                measured: "900 mm".to_owned(),
                required: ">= 850 mm".to_owned(),
                message: "Clear door opening width meets accessibility threshold.".to_owned(),
            },
        ],
    );

    let json = report.to_json()?;
    assert!(!json.is_empty());
    let leaked = find_leaked_placeholders(&json);
    assert!(
        leaked.is_empty(),
        "ComplianceReport JSON leaked placeholders: {leaked:?}"
    );
    Ok(())
}

#[test]
fn schedule_table_csv_has_zero_leaked_placeholders() {
    let table = ScheduleTable {
        title: "DOOR SCHEDULE".to_owned(),
        columns: vec![
            ScheduleColumn {
                header: "Mark".to_owned(),
                field_key: "mark".to_owned(),
                formula: None,
                format_decimals: 0,
                show_total: false,
            },
            ScheduleColumn {
                header: "Width (m)".to_owned(),
                field_key: "width_m".to_owned(),
                formula: None,
                format_decimals: 2,
                show_total: false,
            },
            ScheduleColumn {
                header: "Count".to_owned(),
                field_key: "count".to_owned(),
                formula: None,
                format_decimals: 0,
                show_total: true,
            },
        ],
        rows: vec![
            ScheduleRow {
                node_id: None,
                cells: BTreeMap::from([
                    ("mark".to_owned(), ScheduleValue::Text("D-01".to_owned())),
                    ("width_m".to_owned(), ScheduleValue::Number(0.95)),
                    ("count".to_owned(), ScheduleValue::Integer(4)),
                ]),
            },
            ScheduleRow {
                node_id: None,
                cells: BTreeMap::from([
                    ("mark".to_owned(), ScheduleValue::Text("D-02".to_owned())),
                    ("width_m".to_owned(), ScheduleValue::Number(1.80)),
                    ("count".to_owned(), ScheduleValue::Integer(2)),
                ]),
            },
        ],
        totals: BTreeMap::from([("count".to_owned(), 6.0)]),
    };

    let csv = table.to_csv();
    assert!(csv.contains("D-01"));
    assert!(csv.contains("TOTAL"));
    let leaked = find_leaked_placeholders(&csv);
    assert!(
        leaked.is_empty(),
        "ScheduleTable CSV leaked placeholders: {leaked:?}"
    );
}

#[test]
fn boq_document_exports_have_zero_leaked_placeholders() -> Result<(), Box<dyn std::error::Error>> {
    let boq = BoqDocument {
        project_name: "Harborview Mixed-Use Tower".to_owned(),
        region: RegionCode::new("DEFAULT")?,
        currency: CurrencyCode::new("USD")?,
        rate_pack_edition: "2026-Q1".to_owned(),
        lines: vec![BoqLineItem {
            item_no: 1,
            standard: MeasurementStandard::Building,
            section_label: "Concrete Works".to_owned(),
            rate_code: "CONC-C30-SLAB".to_owned(),
            description: "Grade C30 reinforced concrete suspended slab".to_owned(),
            unit: MeasureUnit::M3,
            gross_qty: 120.0,
            deducted_qty: 4.5,
            net_qty: 115.5,
            rate_minor: 18_500,
            amount_minor: 2_136_750,
            deductions: Vec::new(),
            element_ids: vec!["SLAB-L01".to_owned()],
            global_ids: Vec::new(),
        }],
        elemental_summary: vec![ElementalSummary {
            standard: MeasurementStandard::Building,
            section_label: "Concrete Works".to_owned(),
            line_count: 1,
            total_minor: 2_136_750,
        }],
        total_minor: 2_136_750,
    };

    let csv = boq_to_csv(&boq)?;
    let json = boq_to_json(&boq)?;
    assert!(!csv.is_empty());
    assert!(!json.is_empty());

    let leaked_csv = find_leaked_placeholders(&csv);
    assert!(
        leaked_csv.is_empty(),
        "BoqDocument CSV leaked placeholders: {leaked_csv:?}"
    );
    let leaked_json = find_leaked_placeholders(&json);
    assert!(
        leaked_json.is_empty(),
        "BoqDocument JSON leaked placeholders: {leaked_json:?}"
    );
    Ok(())
}

#[test]
fn engineering_dossier_svg_and_pdf_a2b_have_zero_leaked_placeholders()
-> Result<(), Box<dyn std::error::Error>> {
    let diagram = BeamDiagramSeries::simply_supported_udl(
        "Beam B101 (6.0 m span, 24 kN/m UDL)",
        6.0,
        24.0,
        0.68,
        41,
    );
    let svg = render_beam_diagram_svg(&diagram, 720.0, 420.0);
    assert!(svg.contains("<svg"));
    let leaked_svg = find_leaked_placeholders(&svg);
    assert!(
        leaked_svg.is_empty(),
        "EngineeringDossier beam SVG leaked placeholders: {leaked_svg:?}"
    );

    let dossier = EngineeringDossier {
        header: DossierHeader {
            project_name: "Harborview Mixed-Use Tower".to_owned(),
            container_id: "HVT-STR-CAL-0001".to_owned(),
            revision: "P01.01".to_owned(),
            date_iso: "2026-04-01".to_owned(),
            engineer: "A. Lindqvist, CEng".to_owned(),
            authority_ref: "EN 1992-1-1 / EN 1993-1-1".to_owned(),
        },
        checks: vec![CheckAuditRow {
            discipline: "Structural".to_owned(),
            check_name: "Beam B101 Flexure & Shear".to_owned(),
            clause_ref: "EN 1992-1-1 Cl. 6.1".to_owned(),
            status: "PASS".to_owned(),
            summary: "Utilization 0.68 <= 1.00; equilibrium residual 1.2e-11.".to_owned(),
        }],
        diagrams: vec![diagram],
        boq_total_label: Some("USD 21,367.50".to_owned()),
    };

    let pdf_bytes = export_dossier_pdf_a2b(&dossier)?;
    assert!(pdf_bytes.starts_with(b"%PDF-1.7"));
    let pdf_text = String::from_utf8_lossy(&pdf_bytes);
    let leaked_pdf = find_leaked_placeholders(&pdf_text);
    assert!(
        leaked_pdf.is_empty(),
        "EngineeringDossier PDF/A-2b leaked placeholders: {leaked_pdf:?}"
    );
    Ok(())
}

#[test]
fn bar_bending_schedule_csv_has_zero_leaked_placeholders() -> Result<(), Box<dyn std::error::Error>>
{
    let bbs = compile_bbs(
        "Harborview Podium Beams",
        &[
            RebarEntry {
                member_ref: "B101".to_owned(),
                bar_mark: "01".to_owned(),
                grade: RebarGrade::B500B,
                diameter_mm: 20,
                shape: Bs8666ShapeCode::Shape00 { a_mm: 5800.0 },
                num_members: 4,
                bars_per_member: 3,
            },
            RebarEntry {
                member_ref: "B101".to_owned(),
                bar_mark: "02".to_owned(),
                grade: RebarGrade::B500B,
                diameter_mm: 10,
                shape: Bs8666ShapeCode::Shape51 {
                    a_mm: 240.0,
                    b_mm: 440.0,
                },
                num_members: 4,
                bars_per_member: 24,
            },
        ],
    )?;

    let csv = bbs_to_csv(&bbs);
    assert!(csv.contains("B101"));
    let leaked = find_leaked_placeholders(&csv);
    assert!(
        leaked.is_empty(),
        "BarBendingSchedule CSV leaked placeholders: {leaked:?}"
    );
    Ok(())
}

#[test]
fn panel_schedule_csv_has_zero_leaked_placeholders() -> Result<(), Box<dyn std::error::Error>> {
    let mut circuits = vec![
        FinalCircuitSpec {
            circuit_id: "C1".to_owned(),
            description: "Level 1 Lighting East".to_owned(),
            phase: PhaseAssignment::L1,
            load_va: 1800.0,
            power_factor: 0.95,
            demand_factor: 1.0,
            length_m: 25.0,
            cable_spec: None,
            cable_code: Some("CU-XLPE-2.5".to_owned()),
            n_parallel: 1,
            installation: Default::default(),
            k_temp: 1.0,
            k_group: 1.0,
            max_v_drop_pct: 3.0,
            breaker_rating_a: Some(16.0),
            i_sc_a: None,
            t_clear_s: None,
        },
        FinalCircuitSpec {
            circuit_id: "C2".to_owned(),
            description: "Level 1 Lighting West".to_owned(),
            phase: PhaseAssignment::L1,
            load_va: 1650.0,
            power_factor: 0.95,
            demand_factor: 1.0,
            length_m: 28.0,
            cable_spec: None,
            cable_code: Some("CU-XLPE-2.5".to_owned()),
            n_parallel: 1,
            installation: Default::default(),
            k_temp: 1.0,
            k_group: 1.0,
            max_v_drop_pct: 3.0,
            breaker_rating_a: Some(16.0),
            i_sc_a: None,
            t_clear_s: None,
        },
        FinalCircuitSpec {
            circuit_id: "C3".to_owned(),
            description: "Level 1 Small Power Sockets".to_owned(),
            phase: PhaseAssignment::L1,
            load_va: 2100.0,
            power_factor: 0.90,
            demand_factor: 0.85,
            length_m: 22.0,
            cable_spec: None,
            cable_code: Some("CU-XLPE-4".to_owned()),
            n_parallel: 1,
            installation: Default::default(),
            k_temp: 1.0,
            k_group: 1.0,
            max_v_drop_pct: 3.0,
            breaker_rating_a: Some(20.0),
            i_sc_a: None,
            t_clear_s: None,
        },
    ];

    let balance = balance_panel_phases(&mut circuits);
    assert!(balance.imbalance_pct < 20.0);

    let schedule = evaluate_panel_schedule("DB-L01", 400.0, 1.2, 4.0, &circuits)?;
    assert!(schedule.passed);
    let csv = schedule.to_csv();
    assert!(csv.contains("DB-L01"));
    assert!(csv.contains("CU-XLPE-2.5"));
    let leaked = find_leaked_placeholders(&csv);
    assert!(
        leaked.is_empty(),
        "PanelSchedule CSV leaked placeholders: {leaked:?}"
    );
    Ok(())
}
