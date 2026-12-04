//! Deterministic RFC 4180 CSV and pretty JSON exporters for compiled BOQ documents.

use std::fmt::Write as _;

use crate::boq::{BoqDocument, BoqLineItem};
use crate::error::CostError;
use crate::units::{CurrencyCode, MeasurementStandard, format_minor_units, round_qty};

const CSV_HEADER: &str = "item_no,standard,section_label,rate_code,description,unit,gross_qty,\
deducted_qty,net_qty,rate,amount,currency,element_ids,global_ids";

fn push_csv_field(out: &mut String, field: &str) {
    if field.contains([',', '"', '\n', '\r']) {
        out.push('"');
        for ch in field.chars() {
            if ch == '"' {
                out.push('"');
            }
            out.push(ch);
        }
        out.push('"');
    } else {
        out.push_str(field);
    }
}

fn push_formatted_qty(
    out: &mut String,
    scratch: &mut String,
    val: f64,
    label: &str,
) -> Result<(), CostError> {
    if !val.is_finite() {
        return Err(CostError::ExportError {
            reason: format!("non-finite quantity '{val}' in {label}"),
        });
    }
    let clean = round_qty(val, 6);
    scratch.clear();
    let _ = write!(scratch, "{clean:.6}");
    let bytes = scratch.as_bytes();
    let end = match bytes.iter().position(|&b| b == b'.') {
        Some(dot_pos) => {
            let min_len = dot_pos + 4;
            let mut end = bytes.len();
            while end > min_len && bytes.get(end - 1) == Some(&b'0') {
                end -= 1;
            }
            end
        }
        None => bytes.len(),
    };
    if let Some(trimmed) = scratch.get(..end) {
        out.push_str(trimmed);
    }
    Ok(())
}

fn push_sorted_joined<'a>(out: &mut String, scratch: &mut Vec<&'a str>, ids: &'a [String]) {
    if ids.is_empty() {
        return;
    }
    scratch.clear();
    scratch.extend(ids.iter().map(String::as_str));
    scratch.sort_unstable();

    let needs_quote = scratch.iter().any(|id| id.contains([',', '"', '\n', '\r']));
    if needs_quote {
        out.push('"');
        for (idx, id) in scratch.iter().enumerate() {
            if idx > 0 {
                out.push(';');
            }
            for ch in id.chars() {
                if ch == '"' {
                    out.push('"');
                }
                out.push(ch);
            }
        }
        out.push('"');
    } else {
        for (idx, id) in scratch.iter().enumerate() {
            if idx > 0 {
                out.push(';');
            }
            out.push_str(id);
        }
    }
}

fn validate_doc_for_export(doc: &BoqDocument) -> Result<CurrencyCode, CostError> {
    let currency = CurrencyCode::new(&doc.currency.0).map_err(|err| CostError::ExportError {
        reason: err.to_string(),
    })?;
    for line in &doc.lines {
        if !line.gross_qty.is_finite()
            || !line.deducted_qty.is_finite()
            || !line.net_qty.is_finite()
        {
            return Err(CostError::ExportError {
                reason: format!(
                    "non-finite quantity in BOQ item {} ('{}')",
                    line.item_no, line.rate_code
                ),
            });
        }
    }
    Ok(currency)
}

fn line_sort_key(line: &BoqLineItem) -> (&MeasurementStandard, &str, &str, &str, usize) {
    (
        &line.standard,
        &line.section_label,
        &line.rate_code,
        &line.description,
        line.item_no,
    )
}

/// Exports a [`BoqDocument`] to RFC 4180 CSV with currency-neutral columns
/// (`rate,amount,currency`).
pub fn to_csv(doc: &BoqDocument) -> Result<String, CostError> {
    let currency = validate_doc_for_export(doc)?;

    let mut sorted_lines: Vec<&BoqLineItem> = doc.lines.iter().collect();
    sorted_lines.sort_by(|a, b| line_sort_key(a).cmp(&line_sort_key(b)));

    let mut out = String::with_capacity(CSV_HEADER.len() + 1 + sorted_lines.len() * 96);
    out.push_str(CSV_HEADER);
    out.push('\n');

    let mut qty_scratch = String::with_capacity(32);
    let mut id_scratch: Vec<&str> = Vec::new();

    for line in sorted_lines {
        let _ = write!(out, "{}", line.item_no);
        out.push(',');
        push_csv_field(&mut out, line.standard.as_str());
        out.push(',');
        push_csv_field(&mut out, &line.section_label);
        out.push(',');
        push_csv_field(&mut out, &line.rate_code);
        out.push(',');
        push_csv_field(&mut out, &line.description);
        out.push(',');
        push_csv_field(&mut out, line.unit.as_str());
        out.push(',');
        push_formatted_qty(&mut out, &mut qty_scratch, line.gross_qty, &line.rate_code)?;
        out.push(',');
        push_formatted_qty(
            &mut out,
            &mut qty_scratch,
            line.deducted_qty,
            &line.rate_code,
        )?;
        out.push(',');
        push_formatted_qty(&mut out, &mut qty_scratch, line.net_qty, &line.rate_code)?;
        out.push(',');
        push_csv_field(&mut out, &format_minor_units(line.rate_minor, &currency));
        out.push(',');
        push_csv_field(&mut out, &format_minor_units(line.amount_minor, &currency));
        out.push(',');
        push_csv_field(&mut out, currency.as_str());
        out.push(',');
        push_sorted_joined(&mut out, &mut id_scratch, &line.element_ids);
        out.push(',');
        push_sorted_joined(&mut out, &mut id_scratch, &line.global_ids);
        out.push('\n');
    }

    Ok(out)
}

/// Exports a [`BoqDocument`] to deterministic pretty-printed JSON.
pub fn to_json(doc: &BoqDocument) -> Result<String, CostError> {
    let _ = validate_doc_for_export(doc)?;
    serde_json::to_string_pretty(doc).map_err(CostError::from)
}

#[cfg(test)]
mod tests {
    use aecr_pig::ElementGuid;

    use super::{to_csv, to_json};
    use crate::boq::BoqCompiler;
    use crate::building::WorkSection;
    use crate::civil::CivilClass;
    use crate::element::{
        EarthworkTakeoff, ElementInput, ElementKind, FittingTakeoff, OpeningCutout,
        PipeTrenchTakeoff, RebarTakeoff, SlabTakeoff, WallTakeoff,
    };
    use crate::error::CostError;
    use crate::rates::{RateBook, RegionCode};

    fn build_iso_elements() -> Vec<ElementInput> {
        vec![
            ElementInput {
                element_id: "wall-a".to_owned(),
                node_id: None,
                global_id: Some(ElementGuid::from_seed(b"wall-a")),
                rate_code: "ISO-BRK-115".to_owned(),
                description: "Brick wall, 115mm \"standard\" finish".to_owned(),
                kind: ElementKind::Wall(WallTakeoff {
                    work_section: WorkSection::BrickworkAndBlockwork,
                    length_m: 5.0,
                    height_m: 3.0,
                    thickness_m: 0.115,
                    openings: vec![OpeningCutout {
                        opening_id: "d1".to_owned(),
                        width_m: 0.9,
                        height_m: 2.1,
                    }],
                }),
            },
            ElementInput {
                element_id: "wall-b".to_owned(),
                node_id: None,
                global_id: Some(ElementGuid::from_seed(b"wall-b")),
                rate_code: "ISO-BRK-115".to_owned(),
                description: "Brick wall, 115mm \"standard\" finish".to_owned(),
                kind: ElementKind::Wall(WallTakeoff {
                    work_section: WorkSection::BrickworkAndBlockwork,
                    length_m: 3.3,
                    height_m: 3.0,
                    thickness_m: 0.115,
                    openings: Vec::new(),
                }),
            },
            ElementInput {
                element_id: "slab-1".to_owned(),
                node_id: None,
                global_id: Some(ElementGuid::from_seed(b"slab-1")),
                rate_code: "ISO-CONC-C25".to_owned(),
                description: String::new(),
                kind: ElementKind::Slab(SlabTakeoff {
                    work_section: WorkSection::ConcreteWork,
                    area_m2: 24.0,
                    thickness_m: 0.175,
                    perimeter_m: 20.0,
                    measure_formwork: false,
                    voids: Vec::new(),
                }),
            },
            ElementInput {
                element_id: "rebar-1".to_owned(),
                node_id: None,
                global_id: None,
                rate_code: "ISO-REBAR-HY".to_owned(),
                description: String::new(),
                kind: ElementKind::Rebar(RebarTakeoff {
                    bar_diameter_mm: 16,
                    bar_length_m: 6.0,
                    bar_count: 20,
                    lap_factor: 1.0,
                }),
            },
            ElementInput {
                element_id: "door-1".to_owned(),
                node_id: None,
                global_id: None,
                rate_code: "ISO-DOOR-TIMBER".to_owned(),
                description: String::new(),
                kind: ElementKind::Fitting(FittingTakeoff {
                    work_section: WorkSection::CarpentryAndJoinery,
                    count: 1,
                }),
            },
            ElementInput {
                element_id: "pipe-1".to_owned(),
                node_id: None,
                global_id: None,
                rate_code: "ISO-CIV-I-DN150-D2".to_owned(),
                description: String::new(),
                kind: ElementKind::PipeTrench(PipeTrenchTakeoff {
                    civil_class: CivilClass::ClassI,
                    dn_mm: 150,
                    invert_depth_m: 2.2,
                    length_m: 40.0,
                }),
            },
            ElementInput {
                element_id: "ew-cut-1".to_owned(),
                node_id: None,
                global_id: None,
                rate_code: "ISO-CIV-E-CUT".to_owned(),
                description: String::new(),
                kind: ElementKind::Earthwork(EarthworkTakeoff {
                    is_cut: true,
                    volume_m3: 80.0,
                }),
            },
        ]
    }

    #[test]
    fn csv_and_json_stay_byte_identical_for_shuffled_iso_inputs() -> Result<(), CostError> {
        let book = RateBook::builtin_pack("iso/generic")?;
        let compiler = BoqCompiler::new(book, RegionCode::default());
        let elements = build_iso_elements();

        let mut reversed = elements.clone();
        reversed.reverse();

        let mut rotated = elements.clone();
        rotated.rotate_left(3);

        let doc_a = compiler.compile("ISO Determinism Test", &elements)?;
        let doc_b = compiler.compile("ISO Determinism Test", &reversed)?;
        let doc_c = compiler.compile("ISO Determinism Test", &rotated)?;

        let csv_a = to_csv(&doc_a)?;
        let csv_b = to_csv(&doc_b)?;
        let csv_c = to_csv(&doc_c)?;
        assert_eq!(csv_a, csv_b);
        assert_eq!(csv_a, csv_c);

        assert!(csv_a.starts_with(
            "item_no,standard,section_label,rate_code,description,unit,gross_qty,\
             deducted_qty,net_qty,rate,amount,currency,element_ids,global_ids\n"
        ));
        // RFC 4180 quoting check for comma and embedded double quotes in description.
        assert!(csv_a.contains("\"Brick wall, 115mm \"\"standard\"\" finish\""));
        assert!(csv_a.contains(",145.00,"));
        assert!(csv_a.contains(",USD,"));

        let json_a = to_json(&doc_a)?;
        let json_b = to_json(&doc_b)?;
        let json_c = to_json(&doc_c)?;
        assert_eq!(json_a, json_b);
        assert_eq!(json_a, json_c);
        assert!(json_a.contains("\"currency\": \"USD\""));
        Ok(())
    }

    #[test]
    fn csv_exports_optional_malaysia_pack_with_myr_and_regional_rates() -> Result<(), CostError> {
        let mut book = RateBook::builtin_pack("my/jkr-building")?;
        let civil = RateBook::builtin_pack("my/mycesmm2-civil")?;
        book.merge(&civil)?;

        let elements = vec![ElementInput {
            element_id: "slab-1".to_owned(),
            node_id: None,
            global_id: None,
            rate_code: "JKR-CONC-G25".to_owned(),
            description: String::new(),
            kind: ElementKind::Slab(SlabTakeoff {
                work_section: WorkSection::ConcreteWork,
                area_m2: 10.0,
                thickness_m: 0.2,
                perimeter_m: 14.0,
                measure_formwork: false,
                voids: Vec::new(),
            }),
        }];

        let my10 = BoqCompiler::new(book.clone(), RegionCode::new("MY-10")?)
            .compile("MY-10 Export", &elements)?;
        let my13 =
            BoqCompiler::new(book, RegionCode::new("MY-13")?).compile("MY-13 Export", &elements)?;

        let csv_my10 = to_csv(&my10)?;
        let csv_my13 = to_csv(&my13)?;
        assert!(csv_my10.contains(",345.00,690.00,MYR,"));
        assert!(csv_my13.contains(",414.00,828.00,MYR,"));
        Ok(())
    }
}
