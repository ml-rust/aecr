//! Revision tracking, transmittal matrix generation, and deterministic batch sheet publishing.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use aecr_pig::{PigGraph, Sha256Hasher};
use cadr::brep::{BrepModel, SolidId};
use serde::{Deserialize, Serialize};

use crate::error::DrawError;
use crate::export_pdf::PdfOutlineNode;
use crate::export_pdf_a::{
    PdfA2bArtifact, PdfA2bBinderOptions, PdfA2bOptions, to_pdf_a2b_multipage,
};
use crate::keynote::push_csv_field;
use crate::sheet::{DrawingSheet, EvaluatedSheet, SheetFormat};

/// Single revision entry recorded in a sheet issue history.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RevisionEntry {
    /// Revision code (for example, `"P1"`, `"C1"`, `"A"`).
    pub code: String,
    /// ISO 8601 issue date (`YYYY-MM-DD`).
    pub date_iso: String,
    /// Concise summary of changes in this revision.
    pub description: String,
    /// Recipient organization or permitting authority.
    pub issued_to: String,
}

/// Revision cloud bounding box placed on a drawing sheet to highlight changes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RevisionCloud {
    /// Associated [`RevisionEntry::code`].
    pub revision_code: String,
    /// Target drawing sheet number (for example, `"A-101"`).
    pub sheet_number: String,
    /// Axis-aligned bounding box `[min_x_mm, min_y_mm, max_x_mm, max_y_mm]` in sheet millimeters.
    pub bbox_mm: [f64; 4],
    /// Concise revision delta note.
    pub note: String,
}

/// Complete revision and cloud issue record for one drawing sheet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SheetIssueRecord {
    /// Drawing sheet number (for example, `"A-101"`).
    pub sheet_number: String,
    /// Drawing sheet title (for example, `"GROUND FLOOR PLAN"`).
    pub sheet_title: String,
    /// Chronological revision history issued for this sheet.
    pub revisions: Vec<RevisionEntry>,
    /// Revision clouds placed on this sheet.
    pub clouds: Vec<RevisionCloud>,
}

/// Single sheet row inside a [`TransmittalMatrix`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransmittalRow {
    /// Drawing sheet number.
    pub sheet_number: String,
    /// Drawing sheet title.
    pub sheet_title: String,
    /// Latest revision code issued for this sheet, if any.
    pub latest_revision: Option<String>,
    /// Total number of revision clouds recorded on this sheet.
    pub cloud_count: usize,
    /// Set of revision codes issued for this sheet.
    pub issued_revisions: BTreeSet<String>,
}

/// Document transmittal matrix summarizing sheet issues across revision codes, dates, and recipients.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransmittalMatrix {
    /// Sorted unique revision codes forming the matrix columns.
    pub revision_codes: Vec<String>,
    /// Issue date (`YYYY-MM-DD`) mapped by revision code.
    pub revision_dates: BTreeMap<String, String>,
    /// Issue recipient mapped by revision code.
    pub revision_recipients: BTreeMap<String, String>,
    /// Sheet rows ordered by `sheet_number`.
    pub rows: Vec<TransmittalRow>,
}

impl TransmittalMatrix {
    /// Compiles a deterministic [`TransmittalMatrix`] from sheet issue records.
    #[must_use]
    pub fn from_issues(issues: &[SheetIssueRecord]) -> Self {
        let mut codes = BTreeSet::new();
        let mut revision_dates = BTreeMap::new();
        let mut revision_recipients = BTreeMap::new();
        let mut row_map: BTreeMap<String, TransmittalRow> = BTreeMap::new();

        for issue in issues {
            let mut issued_revisions = BTreeSet::new();
            let mut latest_revision = None;
            for rev in &issue.revisions {
                codes.insert(rev.code.clone());
                revision_dates
                    .entry(rev.code.clone())
                    .or_insert_with(|| rev.date_iso.clone());
                revision_recipients
                    .entry(rev.code.clone())
                    .or_insert_with(|| rev.issued_to.clone());
                issued_revisions.insert(rev.code.clone());
                latest_revision = Some(rev.code.clone());
            }
            row_map.insert(
                issue.sheet_number.clone(),
                TransmittalRow {
                    sheet_number: issue.sheet_number.clone(),
                    sheet_title: issue.sheet_title.clone(),
                    latest_revision,
                    cloud_count: issue.clouds.len(),
                    issued_revisions,
                },
            );
        }

        Self {
            revision_codes: codes.into_iter().collect(),
            revision_dates,
            revision_recipients,
            rows: row_map.into_values().collect(),
        }
    }

    /// Serializes the transmittal matrix to deterministic CSV with revision dates, recipients,
    /// and per-sheet `"X"` issue markers.
    #[must_use]
    pub fn to_csv(&self) -> String {
        let mut out = String::from("sheet_number,sheet_title,latest_revision,cloud_count");
        for code in &self.revision_codes {
            out.push(',');
            push_csv_field(&mut out, code);
        }
        out.push('\n');

        // Date metadata row.
        out.push_str("DATE,,,");
        for code in &self.revision_codes {
            out.push(',');
            let date = self
                .revision_dates
                .get(code)
                .map(String::as_str)
                .unwrap_or("");
            push_csv_field(&mut out, date);
        }
        out.push('\n');

        // Recipient metadata row.
        out.push_str("ISSUED_TO,,,");
        for code in &self.revision_codes {
            out.push(',');
            let recipient = self
                .revision_recipients
                .get(code)
                .map(String::as_str)
                .unwrap_or("");
            push_csv_field(&mut out, recipient);
        }
        out.push('\n');

        for row in &self.rows {
            push_csv_field(&mut out, &row.sheet_number);
            out.push(',');
            push_csv_field(&mut out, &row.sheet_title);
            out.push(',');
            push_csv_field(&mut out, row.latest_revision.as_deref().unwrap_or(""));
            out.push(',');
            let _ = write!(out, "{}", row.cloud_count);
            for code in &self.revision_codes {
                out.push(',');
                if row.issued_revisions.contains(code) {
                    out.push('X');
                }
            }
            out.push('\n');
        }
        out
    }
}

/// Content-addressed artifact summary for one exported sheet and format.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchPublishItem {
    /// Drawing sheet number from `TitleBlockSpec::drawing_no`.
    pub sheet_number: String,
    /// Exported vector format.
    pub format: SheetFormat,
    /// Encoded artifact length in bytes.
    pub byte_len: usize,
    /// 64-character lowercase SHA-256 hex digest of the artifact bytes.
    pub sha256_hex: String,
}

/// Summary report emitted by [`publish_sheet_set`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchPublishReport {
    /// Per-sheet, per-format publish manifest items.
    pub items: Vec<BatchPublishItem>,
    /// Serialized CSV transmittal matrix covering `issues`.
    pub transmittal_csv: String,
}

/// Pair of artifact filename and encoded vector bytes emitted by [`publish_sheet_set`].
pub type PublishedArtifact = (String, Vec<u8>);

/// Evaluates every [`DrawingSheet`] once, exports each requested [`SheetFormat`], computes
/// deterministic SHA-256 hashes, and compiles the CSV transmittal matrix.
///
/// Returns `(report, artifacts)` where each artifact entry is `(filename, bytes)`.
pub fn publish_sheet_set(
    sheets: &[DrawingSheet],
    issues: &[SheetIssueRecord],
    formats: &[SheetFormat],
) -> Result<(BatchPublishReport, Vec<PublishedArtifact>), DrawError> {
    let empty_brep = BrepModel::new();
    publish_sheet_set_with_model(sheets, &empty_brep, &[], None, issues, formats)
}

/// Evaluates every [`DrawingSheet`] once against `brep`/`solids`/`pig`, exports each requested
/// [`SheetFormat`], computes deterministic SHA-256 hashes, and compiles the CSV transmittal matrix.
pub fn publish_sheet_set_with_model(
    sheets: &[DrawingSheet],
    brep: &BrepModel,
    solids: &[SolidId],
    pig: Option<&PigGraph>,
    issues: &[SheetIssueRecord],
    formats: &[SheetFormat],
) -> Result<(BatchPublishReport, Vec<PublishedArtifact>), DrawError> {
    if sheets.is_empty() {
        return Err(DrawError::EmptyDrawing);
    }
    if formats.is_empty() {
        return Err(DrawError::Export(
            "batch publish requires at least one SheetFormat".to_owned(),
        ));
    }

    for issue in issues {
        for cloud in &issue.clouds {
            if !cloud.bbox_mm.iter().all(|v| v.is_finite()) {
                return Err(DrawError::InvalidSheet(format!(
                    "revision cloud on sheet '{}' has non-finite bbox_mm",
                    cloud.sheet_number
                )));
            }
        }
    }

    let cap = sheets.len().saturating_mul(formats.len());
    let mut items = Vec::with_capacity(cap);
    let mut artifacts = Vec::with_capacity(cap);

    for (idx, sheet) in sheets.iter().enumerate() {
        let mut sheet_copy = sheet.clone();
        let evaluated = sheet_copy.rebuild(brep, solids, pig)?;
        let trimmed_no = sheet.title_block.drawing_no.trim();
        let sheet_number = if trimmed_no.is_empty() {
            format!("SHEET-{:03}", idx + 1)
        } else {
            trimmed_no.to_owned()
        };

        for &format in formats {
            let bytes = sheet_copy.export(&evaluated, format)?;
            let sha256_hex = Sha256Hasher::digest(&bytes).to_hex();
            let byte_len = bytes.len();
            let filename = format_artifact_filename(&sheet_number, format);

            items.push(BatchPublishItem {
                sheet_number: sheet_number.clone(),
                format,
                byte_len,
                sha256_hex,
            });
            artifacts.push((filename, bytes));
        }
    }

    let transmittal_csv = TransmittalMatrix::from_issues(issues).to_csv();
    Ok((
        BatchPublishReport {
            items,
            transmittal_csv,
        },
        artifacts,
    ))
}

/// Configuration options for publishing a multi-sheet ISO 19005-2 PDF/A-2b drawing binder.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BinderPublishOptions {
    /// Optional binder title override written to XMP `<dc:title>` and PDF `/Info`.
    pub title: Option<String>,
    /// Optional binder author override written to XMP `<dc:creator>` and PDF `/Info`.
    pub author: Option<String>,
    /// Optional TrueType/OpenType font bytes for Type0 `CIDFontType2` Unicode subset embedding.
    pub font_bytes: Option<Vec<u8>>,
    /// Base PDF/A-2b signature placeholder and signing metadata options (placed on page 1).
    pub pdf_a: PdfA2bOptions,
}

/// Evaluates every [`DrawingSheet`] against `brep`/`solids`/`pig`, constructs hierarchical
/// `/Outlines` grouped by discipline prefix (`drawing_no` before `'-'`), and exports a
/// deterministic multi-page ISO 19005-2 PDF/A-2b binder artifact.
pub fn publish_pdf_binder(
    sheets: &[DrawingSheet],
    brep: &BrepModel,
    solids: &[SolidId],
    pig: Option<&PigGraph>,
    options: &BinderPublishOptions,
) -> Result<(Vec<EvaluatedSheet>, PdfA2bArtifact), DrawError> {
    if sheets.is_empty() {
        return Err(DrawError::EmptyDrawing);
    }

    let mut evaluated_sheets = Vec::with_capacity(sheets.len());
    for sheet in sheets {
        let mut sheet_copy = sheet.clone();
        evaluated_sheets.push(sheet_copy.rebuild(brep, solids, pig)?);
    }

    let outlines = build_discipline_outlines(&evaluated_sheets);
    let binder_opts = PdfA2bBinderOptions {
        title: options.title.clone(),
        author: options.author.clone(),
        outlines,
        font_bytes: options.font_bytes.clone(),
        pdf_a: options.pdf_a.clone(),
    };

    let artifact = to_pdf_a2b_multipage(&evaluated_sheets, &binder_opts)?;
    Ok((evaluated_sheets, artifact))
}

fn build_discipline_outlines(sheets: &[EvaluatedSheet]) -> Vec<PdfOutlineNode> {
    let mut group_order: Vec<String> = Vec::new();
    let mut group_children: BTreeMap<String, Vec<PdfOutlineNode>> = BTreeMap::new();

    for (page_index, sheet) in sheets.iter().enumerate() {
        let drawing_no = sheet.title_block.drawing_no.trim();
        let drawing_title = sheet.title_block.drawing_title.trim();
        let discipline = discipline_prefix(drawing_no);

        let child_title = match (drawing_no.is_empty(), drawing_title.is_empty()) {
            (false, false) => format!("{drawing_no} - {drawing_title}"),
            (false, true) => drawing_no.to_owned(),
            (true, false) => drawing_title.to_owned(),
            (true, true) => format!("Sheet {}", page_index + 1),
        };

        if !group_children.contains_key(&discipline) {
            group_order.push(discipline.clone());
        }
        group_children
            .entry(discipline)
            .or_default()
            .push(PdfOutlineNode {
                title: child_title,
                page_index,
                children: Vec::new(),
            });
    }

    let mut outlines = Vec::with_capacity(group_order.len());
    for discipline in group_order {
        if let Some(children) = group_children.remove(&discipline) {
            let first_page = children.first().map_or(0, |c| c.page_index);
            outlines.push(PdfOutlineNode {
                title: discipline,
                page_index: first_page,
                children,
            });
        }
    }
    outlines
}

fn discipline_prefix(drawing_no: &str) -> String {
    if let Some((prefix, _)) = drawing_no.split_once('-') {
        let trimmed = prefix.trim();
        if !trimmed.is_empty() {
            return trimmed.to_ascii_uppercase();
        }
    }
    "GENERAL".to_owned()
}

fn format_artifact_filename(sheet_number: &str, format: SheetFormat) -> String {
    let suffix = match format {
        SheetFormat::Svg => ".svg",
        SheetFormat::Pdf14 => "_pdf14.pdf",
        SheetFormat::PdfA2b => ".pdf",
        SheetFormat::DxfR12 => "_r12.dxf",
        SheetFormat::DxfR2000 => ".dxf",
        SheetFormat::DxfR2010 => "_r2010.dxf",
        SheetFormat::DxfR2018 => "_r2018.dxf",
    };
    format!("{sheet_number}{suffix}")
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use aecr_arch::{LayerFunction, WallAssembly, WallLayer, WallSpec};
    use aecr_cost::WorkSection;
    use aecr_pig::{DatumAnchor, ElementGuid, NodeId};
    use cadr::hlr::{HlrConfig, SectionPlane, SectionVolume, ViewProjection};

    use super::{
        RevisionCloud, RevisionEntry, SheetIssueRecord, TransmittalMatrix, publish_sheet_set,
    };
    use crate::error::DrawError;
    use crate::hatch::HatchPattern;
    use crate::paper::{DrawingScale, PaperOrientation, PaperSize, TitleBlockSpec};
    use crate::sheet::{DrawingSheet, SheetFormat, SheetViewport};

    fn sample_wall_sheet(drawing_no: &str, title: &str) -> Result<DrawingSheet, DrawError> {
        let mut sheet = DrawingSheet::new(
            PaperSize::IsoA3,
            PaperOrientation::Landscape,
            DrawingScale::scale_1_100(),
            TitleBlockSpec {
                project_title: "CIVIC PAVILION".to_owned(),
                drawing_title: title.to_owned(),
                drawing_no: drawing_no.to_owned(),
                revision: "P2".to_owned(),
                authority: "CITY PLANNING".to_owned(),
                designer_name: "A. ARCHITECT".to_owned(),
                designer_reg_no: "AR-1001".to_owned(),
                date_iso: "2026-12-05".to_owned(),
                client_name: "MUNICIPALITY".to_owned(),
                sheet_index: "1 OF 2".to_owned(),
            },
        );
        let wall = WallSpec {
            id: "W-01".to_owned(),
            guid: ElementGuid::from_seed(drawing_no.as_bytes()),
            start: [0.0, 0.0],
            end: [6.0, 0.0],
            base_anchor: DatumAnchor::LevelDatum {
                level_id: NodeId(1),
                elevation_offset_m: 0.0,
            },
            top_anchor: None,
            start_grid: None,
            end_grid: None,
            base_elevation_m: 0.0,
            height_m: 3.0,
            assembly: WallAssembly {
                name: "Concrete Wall".to_owned(),
                layers: vec![WallLayer::new(
                    "Concrete",
                    LayerFunction::FinishExterior,
                    0.20,
                    "Concrete",
                )],
            },
            openings: vec![],
            work_section: WorkSection::ConcreteWork,
            rate_code: "ISO-CONC".to_owned(),
            phase: None,
        };
        sheet.add_viewport(
            SheetViewport {
                id: "plan".to_owned(),
                title: title.to_owned(),
                view: ViewProjection::plan([0.0, 0.0, 0.0], 20.0)?,
                section: Some(SectionVolume::half_space(SectionPlane::horizontal(1.2)?)),
                hlr_config: HlrConfig::default(),
                scale: DrawingScale::scale_1_100(),
                sheet_origin_mm: [80.0, 120.0],
                default_hatch: HatchPattern::Diagonal45 { spacing_mm: 3.0 },
                hatch_by_solid: BTreeMap::new(),
                layer_by_solid: BTreeMap::new(),
                walls: vec![],
                scope_box: None,
                crop_annotation_mode: crate::scope_box::CropAnnotationMode::default(),
            }
            .with_walls(vec![wall]),
        );
        Ok(sheet)
    }

    #[test]
    fn transmittal_matrix_csv_and_batch_publish_determinism() -> Result<(), DrawError> {
        let sheets = vec![
            sample_wall_sheet("A-101", "GROUND FLOOR PLAN")?,
            sample_wall_sheet("A-102", "LEVEL 01 FLOOR PLAN")?,
        ];
        let issues = vec![
            SheetIssueRecord {
                sheet_number: "A-101".to_owned(),
                sheet_title: "GROUND FLOOR PLAN".to_owned(),
                revisions: vec![
                    RevisionEntry {
                        code: "P1".to_owned(),
                        date_iso: "2026-11-01".to_owned(),
                        description: "Schematic issue".to_owned(),
                        issued_to: "Client".to_owned(),
                    },
                    RevisionEntry {
                        code: "P2".to_owned(),
                        date_iso: "2026-12-05".to_owned(),
                        description: "Permit submission".to_owned(),
                        issued_to: "City Planning".to_owned(),
                    },
                ],
                clouds: vec![RevisionCloud {
                    revision_code: "P2".to_owned(),
                    sheet_number: "A-101".to_owned(),
                    bbox_mm: [50.0, 60.0, 120.0, 110.0],
                    note: "Updated core wall".to_owned(),
                }],
            },
            SheetIssueRecord {
                sheet_number: "A-102".to_owned(),
                sheet_title: "LEVEL 01 FLOOR PLAN".to_owned(),
                revisions: vec![RevisionEntry {
                    code: "P2".to_owned(),
                    date_iso: "2026-12-05".to_owned(),
                    description: "Permit submission".to_owned(),
                    issued_to: "City Planning".to_owned(),
                }],
                clouds: vec![],
            },
        ];

        let matrix = TransmittalMatrix::from_issues(&issues);
        let csv = matrix.to_csv();
        assert!(csv.contains("sheet_number,sheet_title,latest_revision,cloud_count,P1,P2"));
        assert!(csv.contains("DATE,,,,2026-11-01,2026-12-05"));
        assert!(csv.contains("ISSUED_TO,,,,Client,City Planning"));
        assert!(csv.contains("A-101,GROUND FLOOR PLAN,P2,1,X,X"));
        assert!(csv.contains("A-102,LEVEL 01 FLOOR PLAN,P2,0,,X"));

        let formats = [SheetFormat::Svg, SheetFormat::PdfA2b, SheetFormat::DxfR2000];
        let (report1, files1) = publish_sheet_set(&sheets, &issues, &formats)?;
        let (report2, files2) = publish_sheet_set(&sheets, &issues, &formats)?;

        assert_eq!(report1, report2);
        assert_eq!(files1.len(), 6);
        assert_eq!(files1, files2);
        assert_eq!(report1.items.len(), 6);
        assert_eq!(files1[0].0, "A-101.svg");
        assert_eq!(files1[1].0, "A-101.pdf");
        assert_eq!(files1[2].0, "A-101.dxf");
        for item in &report1.items {
            assert!(item.byte_len > 0);
            assert_eq!(item.sha256_hex.len(), 64);
        }

        // Empty sheets or empty formats return an error.
        assert!(publish_sheet_set(&[], &issues, &formats).is_err());
        assert!(publish_sheet_set(&sheets, &issues, &[]).is_err());
        Ok(())
    }

    #[test]
    fn publish_pdf_binder_groups_outlines_by_discipline_prefix() -> Result<(), DrawError> {
        use cadr::brep::BrepModel;

        use super::{BinderPublishOptions, publish_pdf_binder};

        let sheets = vec![
            sample_wall_sheet("A-101", "GROUND FLOOR PLAN")?,
            sample_wall_sheet("A-102", "LEVEL 01 FLOOR PLAN")?,
            sample_wall_sheet("S-201", "FOUNDATION PLAN")?,
            sample_wall_sheet("COVER", "PROJECT COVER")?,
        ];
        let brep = BrepModel::new();
        let opts = BinderPublishOptions {
            title: Some("CIVIC PAVILION BINDER".to_owned()),
            author: Some("A. ARCHITECT".to_owned()),
            font_bytes: None,
            pdf_a: crate::export_pdf_a::PdfA2bOptions::default(),
        };

        let (evaluated_1, artifact_1) = publish_pdf_binder(&sheets, &brep, &[], None, &opts)?;
        let (evaluated_2, artifact_2) = publish_pdf_binder(&sheets, &brep, &[], None, &opts)?;

        assert_eq!(evaluated_1.len(), 4);
        assert_eq!(evaluated_2.len(), 4);
        assert_eq!(artifact_1.bytes, artifact_2.bytes);
        assert_eq!(artifact_1.content_sha256, artifact_2.content_sha256);

        let text = String::from_utf8_lossy(&artifact_1.bytes);
        assert!(text.contains("/Count 4"));
        assert!(text.contains("/Type /Outlines"));
        assert!(text.contains("/Title (A)"));
        assert!(text.contains("/Title (A-101 - GROUND FLOOR PLAN)"));
        assert!(text.contains("/Title (A-102 - LEVEL 01 FLOOR PLAN)"));
        assert!(text.contains("/Title (S)"));
        assert!(text.contains("/Title (S-201 - FOUNDATION PLAN)"));
        assert!(text.contains("/Title (GENERAL)"));
        assert!(text.contains("/Title (COVER - PROJECT COVER)"));

        // Empty sheet list returns EmptyDrawing.
        assert!(matches!(
            publish_pdf_binder(&[], &brep, &[], None, &opts),
            Err(DrawError::EmptyDrawing)
        ));
        Ok(())
    }
}
