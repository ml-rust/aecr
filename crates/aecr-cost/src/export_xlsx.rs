//! Pure-Rust multi-sheet OOXML (`.xlsx`) exporter for compiled Bill of Quantities documents.
//!
//! Produces a deterministic, Excel- and LibreOffice-compliant `.xlsx` ZIP archive (STORED entries
//! with IEEE 802.3 CRC-32) containing `Summary` and `BOQ` worksheets, currency/quantity number
//! formats, styled headers and totals, and live Excel formulas (`SUM`, `COUNTA`, `E*G`).

use std::fmt::{self, Write as _};

use crate::boq::{BoqDocument, BoqLineItem};
use crate::error::CostError;
use crate::units::{CurrencyCode, MeasurementStandard, format_minor_units, round_qty};

const LOCAL_FILE_HEADER_SIG: u32 = 0x0403_4b50;
const CENTRAL_DIR_HEADER_SIG: u32 = 0x0201_4b50;
const EOCD_SIG: u32 = 0x0605_4b50;
const ZIP_VERSION_20: u16 = 20;
const ZIP_FLAG_UTF8: u16 = 0x0800;
const ZIP_METHOD_STORED: u16 = 0;
const ZIP_DOS_DATE_1980_01_01: u16 = 0x0021;
const CRC32_POLY_REFLECTED: u32 = 0xEDB8_8320;

pub(crate) const ROOT_RELS_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#;

pub(crate) fn build_content_types_xml(sheet_count: usize) -> String {
    let mut xml = String::with_capacity(512 + sheet_count * 128);
    xml.push_str(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\n\
  <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\n\
  <Default Extension=\"xml\" ContentType=\"application/xml\"/>\n\
  <Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>\n\
  <Override PartName=\"/xl/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml\"/>\n",
    );
    for idx in 1..=sheet_count {
        let _ = writeln!(
            xml,
            "  <Override PartName=\"/xl/worksheets/sheet{idx}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>"
        );
    }
    xml.push_str("</Types>");
    xml
}

pub(crate) fn build_workbook_xml(sheet_names: &[&str]) -> String {
    let mut xml = String::with_capacity(256 + sheet_names.len() * 64);
    xml.push_str(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
<workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\">\n\
  <sheets>\n",
    );
    for (idx, name) in sheet_names.iter().enumerate() {
        let sheet_id = idx + 1;
        let _ = writeln!(
            xml,
            "    <sheet name=\"{}\" sheetId=\"{sheet_id}\" r:id=\"rId{sheet_id}\"/>",
            XmlEscaped(name)
        );
    }
    xml.push_str("  </sheets>\n</workbook>");
    xml
}

pub(crate) fn build_workbook_rels_xml(sheet_count: usize) -> String {
    let mut xml = String::with_capacity(256 + sheet_count * 128);
    xml.push_str(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\n",
    );
    for idx in 1..=sheet_count {
        let _ = writeln!(
            xml,
            "  <Relationship Id=\"rId{idx}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet{idx}.xml\"/>"
        );
    }
    let styles_rid = sheet_count + 1;
    let _ = writeln!(
        xml,
        "  <Relationship Id=\"rId{styles_rid}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/>"
    );
    xml.push_str("</Relationships>");
    xml
}

const STYLES_XML: &str = r###"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <numFmts count="2">
    <numFmt numFmtId="164" formatCode="#,##0.00"/>
    <numFmt numFmtId="165" formatCode="#,##0.000"/>
  </numFmts>
  <fonts count="3">
    <font><sz val="11"/><color rgb="FF1E293B"/><name val="Calibri"/></font>
    <font><b/><sz val="11"/><color rgb="FFFFFFFF"/><name val="Calibri"/></font>
    <font><b/><sz val="11"/><color rgb="FF0F172A"/><name val="Calibri"/></font>
  </fonts>
  <fills count="4">
    <fill><patternFill patternType="none"/></fill>
    <fill><patternFill patternType="gray125"/></fill>
    <fill><patternFill patternType="solid"><fgColor rgb="FF1E3A5F"/><bgColor indexed="64"/></patternFill></fill>
    <fill><patternFill patternType="solid"><fgColor rgb="FFF1F5F9"/><bgColor indexed="64"/></patternFill></fill>
  </fills>
  <borders count="2">
    <border><left/><right/><top/><bottom/><diagonal/></border>
    <border><left/><right/><top style="thin"><color rgb="FF0F172A"/></top><bottom style="double"><color rgb="FF0F172A"/></bottom><diagonal/></border>
  </borders>
  <cellStyleXfs count="1">
    <xf numFmtId="0" fontId="0" fillId="0" borderId="0"/>
  </cellStyleXfs>
  <cellXfs count="8">
    <xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/>
    <xf numFmtId="0" fontId="1" fillId="2" borderId="0" xfId="0" applyFont="1" applyFill="1"/>
    <xf numFmtId="164" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/>
    <xf numFmtId="165" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/>
    <xf numFmtId="0" fontId="2" fillId="0" borderId="0" xfId="0" applyFont="1"/>
    <xf numFmtId="0" fontId="2" fillId="3" borderId="1" xfId="0" applyFont="1" applyFill="1" applyBorder="1"/>
    <xf numFmtId="164" fontId="2" fillId="3" borderId="1" xfId="0" applyNumberFormat="1" applyFont="1" applyFill="1" applyBorder="1"/>
    <xf numFmtId="1" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/>
  </cellXfs>
</styleSheet>"###;

const STYLE_DEFAULT: u8 = 0;
const STYLE_HEADER: u8 = 1;
const STYLE_CURRENCY: u8 = 2;
const STYLE_QTY: u8 = 3;
const STYLE_BOLD_LABEL: u8 = 4;
const STYLE_TOTAL_LABEL: u8 = 5;
const STYLE_TOTAL_CURRENCY: u8 = 6;
const STYLE_INTEGER: u8 = 7;

pub(crate) struct XmlEscaped<'a>(pub(crate) &'a str);

impl fmt::Display for XmlEscaped<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for ch in self.0.chars() {
            match ch {
                '&' => f.write_str("&amp;")?,
                '<' => f.write_str("&lt;")?,
                '>' => f.write_str("&gt;")?,
                '"' => f.write_str("&quot;")?,
                '\'' => f.write_str("&apos;")?,
                c if c.is_control() && c != '\t' && c != '\n' && c != '\r' => {}
                c => f.write_char(c)?,
            }
        }
        Ok(())
    }
}

/// Computes the IEEE 802.3 CRC-32 checksum used by ZIP archives.
fn ieee_crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (CRC32_POLY_REFLECTED & mask);
        }
    }
    !crc
}

struct ZipEntryMeta<'a> {
    name: &'a str,
    name_len: u16,
    crc32: u32,
    size: u32,
    local_offset: u32,
}

/// Packs `(path, bytes)` entries into a valid STORED ZIP archive with IEEE CRC-32 checksums.
pub(crate) fn pack_zip_stored(entries: &[(&str, &[u8])]) -> Result<Vec<u8>, CostError> {
    let entry_count = u16::try_from(entries.len()).map_err(|_| CostError::ExportError {
        reason: "ZIP archive exceeds 65535 entries".to_owned(),
    })?;

    let total_payload: usize = entries
        .iter()
        .map(|(n, d)| n.len() * 2 + d.len() + 76)
        .sum();
    let mut out = Vec::with_capacity(total_payload + 22);
    let mut metas = Vec::with_capacity(entries.len());

    for &(name, data) in entries {
        let local_offset = u32::try_from(out.len()).map_err(|_| CostError::ExportError {
            reason: "ZIP archive offset exceeds u32::MAX".to_owned(),
        })?;
        let name_len = u16::try_from(name.len()).map_err(|_| CostError::ExportError {
            reason: format!("ZIP entry name too long: '{name}'"),
        })?;
        let size = u32::try_from(data.len()).map_err(|_| CostError::ExportError {
            reason: format!("ZIP entry '{name}' exceeds 4 GiB"),
        })?;
        let crc32 = ieee_crc32(data);

        // Local file header (30 bytes + filename).
        out.extend_from_slice(&LOCAL_FILE_HEADER_SIG.to_le_bytes());
        out.extend_from_slice(&ZIP_VERSION_20.to_le_bytes());
        out.extend_from_slice(&ZIP_FLAG_UTF8.to_le_bytes());
        out.extend_from_slice(&ZIP_METHOD_STORED.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes()); // mod time
        out.extend_from_slice(&ZIP_DOS_DATE_1980_01_01.to_le_bytes()); // mod date
        out.extend_from_slice(&crc32.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes()); // extra len
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);

        metas.push(ZipEntryMeta {
            name,
            name_len,
            crc32,
            size,
            local_offset,
        });
    }

    let cd_offset = u32::try_from(out.len()).map_err(|_| CostError::ExportError {
        reason: "ZIP central directory offset exceeds u32::MAX".to_owned(),
    })?;

    for meta in &metas {
        // Central directory header (46 bytes + filename).
        out.extend_from_slice(&CENTRAL_DIR_HEADER_SIG.to_le_bytes());
        out.extend_from_slice(&ZIP_VERSION_20.to_le_bytes());
        out.extend_from_slice(&ZIP_VERSION_20.to_le_bytes());
        out.extend_from_slice(&ZIP_FLAG_UTF8.to_le_bytes());
        out.extend_from_slice(&ZIP_METHOD_STORED.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&ZIP_DOS_DATE_1980_01_01.to_le_bytes());
        out.extend_from_slice(&meta.crc32.to_le_bytes());
        out.extend_from_slice(&meta.size.to_le_bytes());
        out.extend_from_slice(&meta.size.to_le_bytes());
        out.extend_from_slice(&meta.name_len.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes()); // extra len
        out.extend_from_slice(&0_u16.to_le_bytes()); // comment len
        out.extend_from_slice(&0_u16.to_le_bytes()); // disk number start
        out.extend_from_slice(&0_u16.to_le_bytes()); // internal attrs
        out.extend_from_slice(&0_u32.to_le_bytes()); // external attrs
        out.extend_from_slice(&meta.local_offset.to_le_bytes());
        out.extend_from_slice(meta.name.as_bytes());
    }

    let cd_end = u32::try_from(out.len()).map_err(|_| CostError::ExportError {
        reason: "ZIP archive size exceeds u32::MAX".to_owned(),
    })?;
    let cd_size = cd_end.saturating_sub(cd_offset);

    // End of central directory record (22 bytes).
    out.extend_from_slice(&EOCD_SIG.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes()); // disk number
    out.extend_from_slice(&0_u16.to_le_bytes()); // start disk
    out.extend_from_slice(&entry_count.to_le_bytes());
    out.extend_from_slice(&entry_count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes()); // comment len

    Ok(out)
}

fn validate_doc_for_xlsx(doc: &BoqDocument) -> Result<CurrencyCode, CostError> {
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

pub(crate) struct CellRef<'a>(pub(crate) &'a str, pub(crate) usize);

impl fmt::Display for CellRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", self.0, self.1)
    }
}

pub(crate) fn push_inline_str_cell(
    out: &mut String,
    cell_ref: impl fmt::Display,
    style: u8,
    text: &str,
) {
    let _ = write!(
        out,
        "<c r=\"{cell_ref}\" t=\"inlineStr\" s=\"{style}\"><is><t>{}</t></is></c>",
        XmlEscaped(text)
    );
}

pub(crate) fn push_number_cell(
    out: &mut String,
    cell_ref: impl fmt::Display,
    style: u8,
    value: impl fmt::Display,
) {
    let _ = write!(out, "<c r=\"{cell_ref}\" s=\"{style}\"><v>{value}</v></c>");
}

struct FormulaEscaped<'a>(&'a str);

impl fmt::Display for FormulaEscaped<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for ch in self.0.chars() {
            match ch {
                '&' => f.write_str("&amp;")?,
                '<' => f.write_str("&lt;")?,
                '>' => f.write_str("&gt;")?,
                c => f.write_char(c)?,
            }
        }
        Ok(())
    }
}

fn push_formula_cell(
    out: &mut String,
    cell_ref: impl fmt::Display,
    style: u8,
    formula: &str,
    cached: &str,
) {
    let _ = write!(
        out,
        "<c r=\"{cell_ref}\" s=\"{style}\"><f>{}</f><v>{cached}</v></c>",
        FormulaEscaped(formula)
    );
}

fn build_summary_sheet_xml(
    doc: &BoqDocument,
    project_name: &str,
    currency: &CurrencyCode,
    line_count: usize,
) -> String {
    let mut xml = String::with_capacity(2048);
    xml.push_str(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <cols>
    <col min="1" max="1" width="24" customWidth="1"/>
    <col min="2" max="2" width="42" customWidth="1"/>
  </cols>
  <sheetData>
"#,
    );

    // Row 1: Header
    xml.push_str("    <row r=\"1\">");
    push_inline_str_cell(&mut xml, "A1", STYLE_HEADER, "Field");
    push_inline_str_cell(&mut xml, "B1", STYLE_HEADER, "Value");
    xml.push_str("</row>\n");

    let resolved_name = if project_name.trim().is_empty() {
        doc.project_name.as_str()
    } else {
        project_name
    };

    let kv_rows = [
        (2_usize, "Project Name", resolved_name),
        (3_usize, "Rate Book", doc.rate_pack_edition.as_str()),
        (4_usize, "Region", doc.region.as_str()),
        (5_usize, "Currency", currency.as_str()),
    ];

    for (row_idx, label, value) in kv_rows {
        let _ = write!(xml, "    <row r=\"{row_idx}\">");
        push_inline_str_cell(&mut xml, CellRef("A", row_idx), STYLE_BOLD_LABEL, label);
        push_inline_str_cell(&mut xml, CellRef("B", row_idx), STYLE_DEFAULT, value);
        xml.push_str("</row>\n");
    }

    let last_boq_row = line_count.saturating_add(1).max(2);
    let total_cached = format_minor_units(doc.total_minor, currency);
    let total_formula = if line_count == 0 {
        "0".to_owned()
    } else {
        format!("SUM('BOQ'!H2:H{last_boq_row})")
    };

    // Row 6: Total Cost
    xml.push_str("    <row r=\"6\">");
    push_inline_str_cell(&mut xml, "A6", STYLE_TOTAL_LABEL, "Total Cost");
    push_formula_cell(
        &mut xml,
        "B6",
        STYLE_TOTAL_CURRENCY,
        &total_formula,
        &total_cached,
    );
    xml.push_str("</row>\n");

    // Row 7: Line Item Count
    let count_cached = line_count.to_string();
    let count_formula = if line_count == 0 {
        "0".to_owned()
    } else {
        format!("COUNTA('BOQ'!A2:A{last_boq_row})")
    };
    xml.push_str("    <row r=\"7\">");
    push_inline_str_cell(&mut xml, "A7", STYLE_BOLD_LABEL, "Line Item Count");
    push_formula_cell(&mut xml, "B7", STYLE_INTEGER, &count_formula, &count_cached);
    xml.push_str("</row>\n");

    xml.push_str("  </sheetData>\n</worksheet>\n");
    xml
}

fn build_boq_sheet_xml(
    doc: &BoqDocument,
    sorted_lines: &[&BoqLineItem],
    currency: &CurrencyCode,
) -> String {
    let mut xml = String::with_capacity(1024 + sorted_lines.len() * 384);
    xml.push_str(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <cols>
    <col min="1" max="1" width="10" customWidth="1"/>
    <col min="2" max="2" width="18" customWidth="1"/>
    <col min="3" max="3" width="26" customWidth="1"/>
    <col min="4" max="4" width="44" customWidth="1"/>
    <col min="5" max="5" width="14" customWidth="1"/>
    <col min="6" max="6" width="10" customWidth="1"/>
    <col min="7" max="7" width="16" customWidth="1"/>
    <col min="8" max="8" width="18" customWidth="1"/>
  </cols>
  <sheetData>
"#,
    );

    // Row 1: Column headers
    let headers = [
        ("A1", "Item #"),
        ("B1", "Rate Code"),
        ("C1", "Work Section"),
        ("D1", "Description"),
        ("E1", "Quantity"),
        ("F1", "Unit"),
        ("G1", "Unit Rate"),
        ("H1", "Line Total"),
    ];
    xml.push_str("    <row r=\"1\">");
    for (cell_ref, title) in headers {
        push_inline_str_cell(&mut xml, cell_ref, STYLE_HEADER, title);
    }
    xml.push_str("</row>\n");

    let mut formula_buf = String::with_capacity(24);
    for (idx, line) in sorted_lines.iter().enumerate() {
        let row = idx + 2;
        let _ = write!(xml, "    <row r=\"{row}\">");

        push_number_cell(&mut xml, CellRef("A", row), STYLE_INTEGER, line.item_no);
        push_inline_str_cell(&mut xml, CellRef("B", row), STYLE_DEFAULT, &line.rate_code);
        push_inline_str_cell(
            &mut xml,
            CellRef("C", row),
            STYLE_DEFAULT,
            &line.section_label,
        );
        push_inline_str_cell(
            &mut xml,
            CellRef("D", row),
            STYLE_DEFAULT,
            &line.description,
        );

        push_number_cell(
            &mut xml,
            CellRef("E", row),
            STYLE_QTY,
            format_args!("{:.3}", round_qty(line.net_qty, 3)),
        );
        push_inline_str_cell(
            &mut xml,
            CellRef("F", row),
            STYLE_DEFAULT,
            line.unit.as_str(),
        );

        let rate_str = format_minor_units(line.rate_minor, currency);
        push_number_cell(&mut xml, CellRef("G", row), STYLE_CURRENCY, &rate_str);

        let amount_str = format_minor_units(line.amount_minor, currency);
        formula_buf.clear();
        let _ = write!(formula_buf, "E{row}*G{row}");
        push_formula_cell(
            &mut xml,
            CellRef("H", row),
            STYLE_CURRENCY,
            &formula_buf,
            &amount_str,
        );

        xml.push_str("</row>\n");
    }

    // Grand TOTAL row
    let total_row = sorted_lines.len() + 2;
    let _ = write!(xml, "    <row r=\"{total_row}\">");
    for col in ["A", "B", "C", "D", "E", "F"] {
        push_inline_str_cell(&mut xml, CellRef(col, total_row), STYLE_TOTAL_LABEL, "");
    }
    push_inline_str_cell(
        &mut xml,
        CellRef("G", total_row),
        STYLE_TOTAL_LABEL,
        "TOTAL",
    );
    let total_cached = format_minor_units(doc.total_minor, currency);
    let sum_formula = if sorted_lines.is_empty() {
        "0".to_owned()
    } else {
        let last_data_row = sorted_lines.len() + 1;
        format!("SUM(H2:H{last_data_row})")
    };
    push_formula_cell(
        &mut xml,
        CellRef("H", total_row),
        STYLE_TOTAL_CURRENCY,
        &sum_formula,
        &total_cached,
    );
    xml.push_str("</row>\n");

    xml.push_str("  </sheetData>\n</worksheet>\n");
    xml
}

/// Exports a compiled [`BoqDocument`] to a multi-sheet OOXML `.xlsx` workbook in memory.
///
/// The resulting archive contains two worksheets:
/// - `Summary`: project metadata, rate book, region, currency, `SUM` total cost, and `COUNTA` item count.
/// - `BOQ`: sorted line-item schedule with `E{r}*G{r}` extended formulas and a `SUM` grand total row.
pub fn to_xlsx_bytes(doc: &BoqDocument, project_name: &str) -> Result<Vec<u8>, CostError> {
    let currency = validate_doc_for_xlsx(doc)?;

    let mut sorted_lines: Vec<&BoqLineItem> = doc.lines.iter().collect();
    sorted_lines.sort_by(|a, b| line_sort_key(a).cmp(&line_sort_key(b)));

    let sheet1_xml = build_summary_sheet_xml(doc, project_name, &currency, sorted_lines.len());
    let sheet2_xml = build_boq_sheet_xml(doc, &sorted_lines, &currency);

    let content_types_xml = build_content_types_xml(2);
    let workbook_xml = build_workbook_xml(&["Summary", "BOQ"]);
    let workbook_rels_xml = build_workbook_rels_xml(2);

    let entries: [(&str, &[u8]); 7] = [
        ("[Content_Types].xml", content_types_xml.as_bytes()),
        ("_rels/.rels", ROOT_RELS_XML.as_bytes()),
        ("xl/workbook.xml", workbook_xml.as_bytes()),
        ("xl/_rels/workbook.xml.rels", workbook_rels_xml.as_bytes()),
        ("xl/styles.xml", STYLES_XML.as_bytes()),
        ("xl/worksheets/sheet1.xml", sheet1_xml.as_bytes()),
        ("xl/worksheets/sheet2.xml", sheet2_xml.as_bytes()),
    ];

    pack_zip_stored(&entries)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{
        CENTRAL_DIR_HEADER_SIG, EOCD_SIG, LOCAL_FILE_HEADER_SIG, ieee_crc32, to_xlsx_bytes,
    };
    use crate::boq::BoqCompiler;
    use crate::building::WorkSection;
    use crate::element::{ElementInput, ElementKind, SlabTakeoff, WallTakeoff};
    use crate::error::CostError;
    use crate::rates::{RateBook, RegionCode};

    fn read_u16_le(bytes: &[u8], offset: usize) -> Result<u16, CostError> {
        let slice = bytes
            .get(offset..offset + 2)
            .ok_or_else(|| CostError::ExportError {
                reason: format!("truncated u16 at offset {offset}"),
            })?;
        Ok(u16::from_le_bytes([slice[0], slice[1]]))
    }

    fn read_u32_le(bytes: &[u8], offset: usize) -> Result<u32, CostError> {
        let slice = bytes
            .get(offset..offset + 4)
            .ok_or_else(|| CostError::ExportError {
                reason: format!("truncated u32 at offset {offset}"),
            })?;
        Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }

    fn parse_stored_zip(bytes: &[u8]) -> Result<BTreeMap<String, Vec<u8>>, CostError> {
        if bytes.len() < 22 {
            return Err(CostError::ExportError {
                reason: "archive shorter than EOCD".to_owned(),
            });
        }
        let eocd_off = bytes.len() - 22;
        assert_eq!(read_u32_le(bytes, eocd_off)?, EOCD_SIG);
        let entry_count = usize::from(read_u16_le(bytes, eocd_off + 10)?);
        let cd_size = read_u32_le(bytes, eocd_off + 12)? as usize;
        let cd_offset = read_u32_le(bytes, eocd_off + 16)? as usize;
        assert_eq!(cd_offset + cd_size, eocd_off);

        let mut files = BTreeMap::new();
        let mut cursor = cd_offset;
        for _ in 0..entry_count {
            assert_eq!(read_u32_le(bytes, cursor)?, CENTRAL_DIR_HEADER_SIG);
            let cd_crc = read_u32_le(bytes, cursor + 16)?;
            let comp_size = read_u32_le(bytes, cursor + 20)? as usize;
            let uncomp_size = read_u32_le(bytes, cursor + 24)? as usize;
            let name_len = usize::from(read_u16_le(bytes, cursor + 28)?);
            let extra_len = usize::from(read_u16_le(bytes, cursor + 30)?);
            let comment_len = usize::from(read_u16_le(bytes, cursor + 32)?);
            let local_off = read_u32_le(bytes, cursor + 42)? as usize;
            assert_eq!(comp_size, uncomp_size);

            let name_bytes = bytes
                .get(cursor + 46..cursor + 46 + name_len)
                .ok_or_else(|| CostError::ExportError {
                    reason: "truncated CD filename".to_owned(),
                })?;
            let name =
                String::from_utf8(name_bytes.to_vec()).map_err(|e| CostError::ExportError {
                    reason: e.to_string(),
                })?;

            // Verify matching local file header and exact CRC-32.
            assert_eq!(read_u32_le(bytes, local_off)?, LOCAL_FILE_HEADER_SIG);
            let local_crc = read_u32_le(bytes, local_off + 14)?;
            let local_name_len = usize::from(read_u16_le(bytes, local_off + 26)?);
            let local_extra_len = usize::from(read_u16_le(bytes, local_off + 28)?);
            let data_start = local_off + 30 + local_name_len + local_extra_len;
            let payload = bytes
                .get(data_start..data_start + uncomp_size)
                .ok_or_else(|| CostError::ExportError {
                    reason: "truncated local file payload".to_owned(),
                })?;
            assert_eq!(local_crc, cd_crc);
            assert_eq!(ieee_crc32(payload), cd_crc);

            files.insert(name, payload.to_vec());
            cursor += 46 + name_len + extra_len + comment_len;
        }
        assert_eq!(cursor, eocd_off);
        Ok(files)
    }

    #[test]
    fn ieee_crc32_matches_standard_check_vector() {
        assert_eq!(ieee_crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn xlsx_archive_has_valid_zip_crc_sheets_formulas_and_xml_escaping() -> Result<(), CostError> {
        let book = RateBook::builtin_pack("iso/generic")?;
        let compiler = BoqCompiler::new(book, RegionCode::default());
        let elements = vec![
            ElementInput {
                element_id: "wall-1".to_owned(),
                node_id: None,
                global_id: None,
                rate_code: "ISO-BRK-115".to_owned(),
                description: "Brick & Block <115mm> \"A\" 'B'".to_owned(),
                kind: ElementKind::Wall(WallTakeoff {
                    work_section: WorkSection::BrickworkAndBlockwork,
                    length_m: 6.0,
                    height_m: 3.0,
                    thickness_m: 0.115,
                    openings: Vec::new(),
                }),
            },
            ElementInput {
                element_id: "slab-1".to_owned(),
                node_id: None,
                global_id: None,
                rate_code: "ISO-CONC-C25".to_owned(),
                description: "Ground Slab C25".to_owned(),
                kind: ElementKind::Slab(SlabTakeoff {
                    work_section: WorkSection::ConcreteWork,
                    area_m2: 40.0,
                    thickness_m: 0.2,
                    perimeter_m: 26.0,
                    measure_formwork: false,
                    voids: Vec::new(),
                }),
            },
        ];

        let doc = compiler.compile("Pavilion", &elements)?;
        let bytes = to_xlsx_bytes(&doc, "AECR <Pavilion> & Studio \"2026\" 'A'")?;

        // PK\x03\x04 local header signature and PK\x05\x06 EOCD signature.
        assert!(bytes.starts_with(b"PK\x03\x04"));
        assert_eq!(&bytes[bytes.len() - 22..bytes.len() - 18], b"PK\x05\x06");

        let files = parse_stored_zip(&bytes)?;
        assert_eq!(files.len(), 7);
        for required in [
            "[Content_Types].xml",
            "_rels/.rels",
            "xl/workbook.xml",
            "xl/_rels/workbook.xml.rels",
            "xl/styles.xml",
            "xl/worksheets/sheet1.xml",
            "xl/worksheets/sheet2.xml",
        ] {
            assert!(files.contains_key(required), "missing entry {required}");
        }

        let workbook =
            String::from_utf8(files.get("xl/workbook.xml").cloned().ok_or_else(|| {
                CostError::ExportError {
                    reason: "missing workbook".to_owned(),
                }
            })?)
            .map_err(|e| CostError::ExportError {
                reason: e.to_string(),
            })?;
        assert!(workbook.contains("name=\"Summary\""));
        assert!(workbook.contains("name=\"BOQ\""));

        let summary_xml = String::from_utf8(
            files
                .get("xl/worksheets/sheet1.xml")
                .cloned()
                .ok_or_else(|| CostError::ExportError {
                    reason: "missing sheet1".to_owned(),
                })?,
        )
        .map_err(|e| CostError::ExportError {
            reason: e.to_string(),
        })?;
        assert!(
            summary_xml
                .contains("AECR &lt;Pavilion&gt; &amp; Studio &quot;2026&quot; &apos;A&apos;")
        );
        assert!(summary_xml.contains("<f>SUM('BOQ'!H2:H3)</f>"));
        assert!(summary_xml.contains("<f>COUNTA('BOQ'!A2:A3)</f>"));

        let boq_xml = String::from_utf8(
            files
                .get("xl/worksheets/sheet2.xml")
                .cloned()
                .ok_or_else(|| CostError::ExportError {
                    reason: "missing sheet2".to_owned(),
                })?,
        )
        .map_err(|e| CostError::ExportError {
            reason: e.to_string(),
        })?;
        assert!(boq_xml.contains("Brick &amp; Block &lt;115mm&gt; &quot;A&quot; &apos;B&apos;"));
        assert!(boq_xml.contains("<f>E2*G2</f>"));
        assert!(boq_xml.contains("<f>E3*G3</f>"));
        assert!(boq_xml.contains("<f>SUM(H2:H3)</f>"));
        assert!(boq_xml.contains("TOTAL"));

        Ok(())
    }

    #[test]
    fn xlsx_handles_empty_boq_cleanly() -> Result<(), CostError> {
        let book = RateBook::builtin_pack("iso/generic")?;
        let compiler = BoqCompiler::new(book, RegionCode::default());
        let doc = compiler.compile("Empty Project", &[])?;
        let bytes = to_xlsx_bytes(&doc, "")?;
        let files = parse_stored_zip(&bytes)?;
        assert_eq!(files.len(), 7);
        Ok(())
    }
}
