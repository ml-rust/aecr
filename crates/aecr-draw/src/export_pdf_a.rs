//! Pure-Rust ISO 19005-2 (PDF/A-2b) exporter with embedded sRGB ICC profile,
//! pure-Rust Type3 vector font, XMP metadata, and optional PAdES signature placeholder.

use std::fmt::{self, Write as _};

use aecr_pig::{ContentHash, Sha256Hasher};
use serde::{Deserialize, Serialize};

use crate::error::DrawError;
#[cfg(feature = "pdf-unicode")]
use crate::export_pdf::build_content_stream_with_text_encoder;
use crate::export_pdf::{
    PT_PER_MM, PdfAsciiEscaped, PdfOutlineNode, build_content_stream_with_width,
    count_outline_objects, encode_pdf_text_string, validate_outlines, write_outlines_objects,
    write_xref_table,
};
use crate::export_svg::XmlEscaped;
#[cfg(feature = "pdf-unicode")]
use crate::pdf_unicode::{SubsetFontPlan, TYPE0_OBJECT_COUNT};
use crate::sheet::{EvaluatedSheet, Fmt4, validate_evaluated_sheet};

const PDF_A_CREATOR: &str = "aecr-draw";
const BYTE_RANGE_INNER_WIDTH: usize = 46;
const LOWER_HEX: &[u8; 16] = b"0123456789abcdef";

/// Configuration options for ISO 19005-2 PDF/A-2b export and signature placeholder reservation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PdfA2bOptions {
    /// When `true`, embeds an `/AcroForm` signature widget with `/ByteRange` and a zero-padded `/Contents` hex placeholder.
    pub include_signature_placeholder: bool,
    /// Raw byte capacity reserved for the DER-encoded CMS signature inside `/Contents` (`2 * bytes` hex chars).
    pub signature_contents_bytes: usize,
    /// Optional signer display name written to `/Sig` (`/Name`) when `include_signature_placeholder` is `true`.
    pub signer_name: Option<String>,
    /// Optional signing reason written to `/Sig` (`/Reason`) when `include_signature_placeholder` is `true`.
    pub reason: Option<String>,
}

impl Default for PdfA2bOptions {
    fn default() -> Self {
        Self {
            include_signature_placeholder: false,
            signature_contents_bytes: 8192,
            signer_name: None,
            reason: None,
        }
    }
}

/// Configuration options for multi-page ISO 19005-2 PDF/A-2b binder export.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PdfA2bBinderOptions {
    /// Optional document title override written to XMP `<dc:title>` and `/Info` `/Title`.
    pub title: Option<String>,
    /// Optional document author override written to XMP `<dc:creator>` and `/Info` `/Author`.
    pub author: Option<String>,
    /// Hierarchical document bookmarks (`/Outlines`) targeting zero-based page indices.
    pub outlines: Vec<PdfOutlineNode>,
    /// Optional TrueType/OpenType font bytes for Type0 `CIDFontType2` Unicode subset embedding.
    ///
    /// When `None` (or when the `pdf-unicode` feature is disabled), falls back to the built-in
    /// pure-Rust Type3 ASCII stroke font.
    pub font_bytes: Option<Vec<u8>>,
    /// Base PDF/A-2b signature placeholder and signing metadata options (placed on page 1).
    pub pdf_a: PdfA2bOptions,
}

/// Generated ISO 19005-2 PDF/A-2b document artifact with SHA-256 digest and optional signature byte range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfA2bArtifact {
    /// Complete deterministic PDF/A-2b binary payload.
    pub bytes: Vec<u8>,
    /// SHA-256 digest of the `ByteRange` slices (when signed placeholder enabled) or of `bytes`.
    pub content_sha256: ContentHash,
    /// Signature byte range `[offset0, len0, offset1, len1]` excluding `/Contents <...>`, if enabled.
    pub byte_range: Option<[usize; 4]>,
}

/// Exports `sheet` as a deterministic pure-Rust ISO 19005-2 PDF/A-2b document.
pub fn to_pdf_a2b(
    sheet: &EvaluatedSheet,
    options: &PdfA2bOptions,
) -> Result<PdfA2bArtifact, DrawError> {
    validate_evaluated_sheet(sheet)?;
    if options.include_signature_placeholder && options.signature_contents_bytes == 0 {
        return Err(DrawError::Export(
            "signature_contents_bytes must be > 0 when signature placeholder is enabled".to_owned(),
        ));
    }

    let w_pt = sheet.width_mm * PT_PER_MM;
    let h_pt = sheet.height_mm * PT_PER_MM;
    let stream_text = build_content_stream_with_width(sheet, type3_text_width_pt)?;
    let stream_bytes = stream_text.as_bytes();

    let icc_profile = build_srgb_icc_profile();
    let tounicode_cmap = build_tounicode_cmap();

    let mut content_hasher = Sha256Hasher::new();
    content_hasher.update(b"aecr-pdfa2b-v1");
    content_hasher.update(&sheet.width_mm.to_le_bytes());
    content_hasher.update(&sheet.height_mm.to_le_bytes());
    content_hasher.update(&sheet.revision.get().to_le_bytes());
    content_hasher.update(sheet.title_block.drawing_no.as_bytes());
    content_hasher.update(sheet.title_block.drawing_title.as_bytes());
    content_hasher.update(sheet.title_block.date_iso.as_bytes());
    content_hasher.update(stream_bytes);
    let sheet_content_hash = content_hasher.finalize();

    let mut id_hasher = Sha256Hasher::new();
    id_hasher.update(sheet_content_hash.as_bytes());
    id_hasher.update(&[u8::from(options.include_signature_placeholder)]);
    id_hasher.update(&(options.signature_contents_bytes as u64).to_le_bytes());
    if let Some(name) = &options.signer_name {
        id_hasher.update(name.as_bytes());
    }
    if let Some(reason) = &options.reason {
        id_hasher.update(reason.as_bytes());
    }
    let id_digest = id_hasher.finalize();
    let id_hex = encode_lower_hex(&id_digest.as_bytes()[..16]);

    let (year, month, day) = parse_iso_date(&sheet.title_block.date_iso);
    let pdf_date = format!("D:{year:04}{month:02}{day:02}000000Z");
    let xmp_date = format!("{year:04}-{month:02}-{day:02}T00:00:00Z");
    let doc_title = resolve_doc_title(sheet);
    let doc_author = if sheet.title_block.designer_name.trim().is_empty() {
        None
    } else {
        Some(sheet.title_block.designer_name.trim())
    };
    let xmp_bytes = build_xmp_metadata(
        &doc_title,
        doc_author,
        &xmp_date,
        &sheet_content_hash.to_hex(),
    )?;

    const OBJ_CATALOG: usize = 1;
    const OBJ_PAGES: usize = 2;
    const OBJ_PAGE: usize = 3;
    const OBJ_CONTENTS: usize = 4;
    const OBJ_ICC_STREAM: usize = 5;
    const OBJ_ICC_CS: usize = 6;
    const OBJ_OUTPUT_INTENT: usize = 7;
    const OBJ_FONT_ENCODING: usize = 8;
    const OBJ_TO_UNICODE: usize = 9;
    const OBJ_FONT: usize = 10;
    const OBJ_CHAR_PROCS: usize = 11;
    const OBJ_CHAR_BASE: usize = 12;
    let obj_xmp = OBJ_CHAR_BASE + ASCII_GLYPHS.len();
    let obj_info = obj_xmp + 1;
    let obj_sig_ap = obj_info + 1;
    let obj_sig_val = obj_info + 2;
    let obj_sig_widget = obj_info + 3;
    let obj_acroform = obj_info + 4;
    let total_objs = if options.include_signature_placeholder {
        obj_acroform
    } else {
        obj_info
    };

    let mut out = Vec::with_capacity(stream_bytes.len() + 32_768);
    out.extend_from_slice(b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n");

    let mut offsets = Vec::with_capacity(total_objs);

    // 1: Catalog
    offsets.push(out.len());
    let acroform_entry = if options.include_signature_placeholder {
        format!(" /AcroForm {obj_acroform} 0 R")
    } else {
        String::new()
    };
    push_obj(
        &mut out,
        OBJ_CATALOG,
        format_args!(
            "<< /Type /Catalog /Pages {OBJ_PAGES} 0 R /Metadata {obj_xmp} 0 R /OutputIntents [{OBJ_OUTPUT_INTENT} 0 R]{acroform_entry} >>"
        ),
    )?;

    // 2: Pages
    offsets.push(out.len());
    push_obj(
        &mut out,
        OBJ_PAGES,
        format_args!("<< /Type /Pages /Kids [{OBJ_PAGE} 0 R] /Count 1 >>"),
    )?;

    // 3: Page
    offsets.push(out.len());
    let annots_entry = if options.include_signature_placeholder {
        format!(" /Annots [{obj_sig_widget} 0 R]")
    } else {
        String::new()
    };
    push_obj(
        &mut out,
        OBJ_PAGE,
        format_args!(
            "<< /Type /Page /Parent {OBJ_PAGES} 0 R /MediaBox [0 0 {} {}] /Resources << /Font << /F1 {OBJ_FONT} 0 R >> /ColorSpace << /DefaultRGB {OBJ_ICC_CS} 0 R /CS1 {OBJ_ICC_CS} 0 R >> >> /Contents {OBJ_CONTENTS} 0 R{annots_entry} >>",
            Fmt4(w_pt),
            Fmt4(h_pt)
        ),
    )?;

    // 4: Page graphics content stream
    offsets.push(out.len());
    push_stream_obj(&mut out, OBJ_CONTENTS, "", stream_bytes)?;

    // 5: Embedded sRGB ICC profile stream (/N 3)
    offsets.push(out.len());
    push_stream_obj(&mut out, OBJ_ICC_STREAM, "/N 3 ", &icc_profile)?;

    // 6: ICCBased ColorSpace
    offsets.push(out.len());
    push_obj(
        &mut out,
        OBJ_ICC_CS,
        format_args!("[ /ICCBased {OBJ_ICC_STREAM} 0 R ]"),
    )?;

    // 7: PDF/A OutputIntent
    offsets.push(out.len());
    push_obj(
        &mut out,
        OBJ_OUTPUT_INTENT,
        format_args!(
            "<< /Type /OutputIntent /S /GTS_PDFA1 /OutputConditionIdentifier (sRGB IEC61966-2.1) /RegistryName (http://www.color.org) /Info (sRGB IEC61966-2.1) /DestOutputProfile {OBJ_ICC_STREAM} 0 R >>"
        ),
    )?;

    // 8: Font Encoding with full /Differences [32 .. 126]
    offsets.push(out.len());
    let mut enc_dict = String::from("<< /Type /Encoding /Differences [32");
    for g in &ASCII_GLYPHS {
        enc_dict.push_str(" /");
        enc_dict.push_str(g.name);
    }
    enc_dict.push_str("] >>");
    push_obj(&mut out, OBJ_FONT_ENCODING, &enc_dict)?;

    // 9: ToUnicode CMap stream
    offsets.push(out.len());
    push_stream_obj(&mut out, OBJ_TO_UNICODE, "", tounicode_cmap.as_bytes())?;

    // 10: Type3 Font dictionary
    offsets.push(out.len());
    let mut widths_str = String::with_capacity(ASCII_GLYPHS.len() * 4);
    for (idx, g) in ASCII_GLYPHS.iter().enumerate() {
        if idx > 0 {
            widths_str.push(' ');
        }
        let _ = write!(widths_str, "{}", g.width);
    }
    push_obj(
        &mut out,
        OBJ_FONT,
        format_args!(
            "<< /Type /Font /Subtype /Type3 /Name /F1 /FontBBox [0 -220 700 800] /FontMatrix [0.001 0 0 0.001 0 0] /CharProcs {OBJ_CHAR_PROCS} 0 R /Encoding {OBJ_FONT_ENCODING} 0 R /FirstChar 32 /LastChar 126 /Widths [{widths_str}] /ToUnicode {OBJ_TO_UNICODE} 0 R >>"
        ),
    )?;

    // 11: CharProcs dictionary
    offsets.push(out.len());
    let mut cp_dict = String::from("<<");
    for (idx, g) in ASCII_GLYPHS.iter().enumerate() {
        let _ = write!(cp_dict, " /{} {} 0 R", g.name, OBJ_CHAR_BASE + idx);
    }
    cp_dict.push_str(" >>");
    push_obj(&mut out, OBJ_CHAR_PROCS, &cp_dict)?;

    // 12..106: Individual Type3 glyph streams
    let mut glyph_buf = String::with_capacity(256);
    for (idx, g) in ASCII_GLYPHS.iter().enumerate() {
        offsets.push(out.len());
        glyph_buf.clear();
        if g.path.is_empty() {
            let _ = writeln!(glyph_buf, "{} 0 0 0 {} 760 d1", g.width, g.width);
        } else {
            let _ = writeln!(
                glyph_buf,
                "{} 0 0 -200 {} 760 d1\n65 w\n1 J\n1 j\n{} S",
                g.width, g.width, g.path
            );
        }
        push_stream_obj(&mut out, OBJ_CHAR_BASE + idx, "", glyph_buf.as_bytes())?;
    }

    // 107: Uncompressed UTF-8 XMP Metadata packet
    offsets.push(out.len());
    push_stream_obj(
        &mut out,
        obj_xmp,
        "/Type /Metadata /Subtype /XML ",
        xmp_bytes.as_bytes(),
    )?;

    // 108: Matching Document Info dictionary
    offsets.push(out.len());
    let author_entry = match doc_author {
        Some(a) => format!(" /Author ({})", PdfAsciiEscaped(a)),
        None => String::new(),
    };
    push_obj(
        &mut out,
        obj_info,
        format_args!(
            "<< /Title ({}){} /Creator ({PDF_A_CREATOR}) /Producer ({PDF_A_CREATOR}) /CreationDate ({pdf_date}) /ModDate ({pdf_date}) >>",
            PdfAsciiEscaped(&doc_title),
            author_entry
        ),
    )?;

    let mut sig_patch_info: Option<(usize, usize, usize, usize)> = None;
    if options.include_signature_placeholder {
        // 109: Empty Appearance Stream required by PDF/A-2b on widget annotations
        offsets.push(out.len());
        push_stream_obj(
            &mut out,
            obj_sig_ap,
            "/Type /XObject /Subtype /Form /BBox [0 0 0 0] ",
            b"",
        )?;

        // 110: /Sig value dictionary with fixed-width /ByteRange and zero-padded /Contents <...>
        offsets.push(out.len());
        {
            use std::io::Write as _;

            write!(
                out,
                "{obj_sig_val} 0 obj\n<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter /adbe.pkcs7.detached /ByteRange ["
            )
            .map_err(io_export_err)?;
            let br_inner_start = out.len();
            out.resize(br_inner_start + BYTE_RANGE_INNER_WIDTH, b' ');
            let br_inner_end = out.len();
            out.extend_from_slice(b"] /Contents ");
            let contents_lt = out.len();
            out.push(b'<');
            let hex_len = options.signature_contents_bytes.saturating_mul(2);
            out.resize(out.len() + hex_len, b'0');
            out.push(b'>');
            let contents_gt_end = out.len();

            write!(out, " /M ({pdf_date})").map_err(io_export_err)?;
            if let Some(name) = &options.signer_name {
                write!(out, " /Name ({})", PdfAsciiEscaped(name)).map_err(io_export_err)?;
            }
            if let Some(reason) = &options.reason {
                write!(out, " /Reason ({})", PdfAsciiEscaped(reason)).map_err(io_export_err)?;
            }
            out.extend_from_slice(b" >>\nendobj\n");
            sig_patch_info = Some((br_inner_start, br_inner_end, contents_lt, contents_gt_end));
        }

        // 111: Signature Widget Annotation
        offsets.push(out.len());
        push_obj(
            &mut out,
            obj_sig_widget,
            format_args!(
                "<< /Type /Annot /Subtype /Widget /FT /Sig /T (Signature1) /F 132 /Rect [0 0 0 0] /P {OBJ_PAGE} 0 R /AP << /N {obj_sig_ap} 0 R >> /V {obj_sig_val} 0 R >>"
            ),
        )?;

        // 112: AcroForm
        offsets.push(out.len());
        push_obj(
            &mut out,
            obj_acroform,
            format_args!("<< /Fields [{obj_sig_widget} 0 R] /SigFlags 3 >>"),
        )?;
    }

    if offsets.len() != total_objs {
        return Err(DrawError::Export(format!(
            "PDF/A object count mismatch: expected {total_objs}, got {}",
            offsets.len()
        )));
    }

    // Strict 20-byte xref table
    let size = total_objs + 1;
    let xref_offset = write_xref_table(&mut out, &offsets)?;

    {
        use std::io::Write as _;

        writeln!(
            out,
            "trailer\n<< /Size {size} /Root {OBJ_CATALOG} 0 R /Info {obj_info} 0 R /ID [<{id_hex}> <{id_hex}>] >>\nstartxref\n{xref_offset}\n%%EOF"
        )
        .map_err(io_export_err)?;
    }

    let (byte_range, content_sha256) =
        if let Some((br_start, br_end, lt_pos, gt_end)) = sig_patch_info {
            let br = [0, lt_pos, gt_end, out.len() - gt_end];
            let br_str = format!("{} {} {} {}", br[0], br[1], br[2], br[3]);
            if br_str.len() > br_end - br_start {
                return Err(DrawError::Export(
                    "PDF/A ByteRange exceeded fixed placeholder width".to_owned(),
                ));
            }
            out[br_start..br_start + br_str.len()].copy_from_slice(br_str.as_bytes());
            let hash = compute_pdf_byterange_sha256(&out, br)?;
            (Some(br), hash)
        } else {
            (None, Sha256Hasher::digest(&out))
        };

    Ok(PdfA2bArtifact {
        bytes: out,
        content_sha256,
        byte_range,
    })
}

/// Exports multiple [`EvaluatedSheet`] pages as a deterministic pure-Rust ISO 19005-2
/// PDF/A-2b binder with `/OutputIntents` (sRGB ICC), XMP `pdfaid:part="2"`/`conformance="B"`,
/// optional hierarchical `/Outlines`, Type0 `CIDFontType2` Unicode font subsetting (falling
/// back to embedded Type3 when `font_bytes` is `None`), and optional PAdES signature
/// placeholder on page 1.
pub fn to_pdf_a2b_multipage(
    sheets: &[EvaluatedSheet],
    options: &PdfA2bBinderOptions,
) -> Result<PdfA2bArtifact, DrawError> {
    if sheets.is_empty() {
        return Err(DrawError::EmptyDrawing);
    }
    for sheet in sheets {
        validate_evaluated_sheet(sheet)?;
    }
    if options.pdf_a.include_signature_placeholder && options.pdf_a.signature_contents_bytes == 0 {
        return Err(DrawError::Export(
            "signature_contents_bytes must be > 0 when signature placeholder is enabled".to_owned(),
        ));
    }
    validate_outlines(&options.outlines, sheets.len())?;

    #[cfg(feature = "pdf-unicode")]
    let unicode_plan = match options.font_bytes.as_deref() {
        Some(bytes) => Some(SubsetFontPlan::from_sheets(bytes, sheets)?),
        None => None,
    };

    let mut page_streams: Vec<String> = Vec::with_capacity(sheets.len());
    for sheet in sheets {
        #[cfg(feature = "pdf-unicode")]
        let stream = if let Some(ref plan) = unicode_plan {
            build_content_stream_with_text_encoder(
                sheet,
                |s, h_pt| plan.text_width_pt(s, h_pt),
                |s| plan.encode_cid_hex(s),
            )?
        } else {
            build_content_stream_with_width(sheet, type3_text_width_pt)?
        };
        #[cfg(not(feature = "pdf-unicode"))]
        let stream = build_content_stream_with_width(sheet, type3_text_width_pt)?;
        page_streams.push(stream);
    }

    let icc_profile = build_srgb_icc_profile();

    let mut content_hasher = Sha256Hasher::new();
    content_hasher.update(b"aecr-pdfa2b-binder-v1");
    content_hasher.update(&(sheets.len() as u64).to_le_bytes());
    for (sheet, stream) in sheets.iter().zip(&page_streams) {
        content_hasher.update(&sheet.width_mm.to_le_bytes());
        content_hasher.update(&sheet.height_mm.to_le_bytes());
        content_hasher.update(&sheet.revision.get().to_le_bytes());
        content_hasher.update(sheet.title_block.drawing_no.as_bytes());
        content_hasher.update(sheet.title_block.drawing_title.as_bytes());
        content_hasher.update(sheet.title_block.date_iso.as_bytes());
        content_hasher.update(stream.as_bytes());
    }
    hash_outlines(&mut content_hasher, &options.outlines);
    #[cfg(feature = "pdf-unicode")]
    if let Some(ref plan) = unicode_plan {
        content_hasher.update(b"type0:");
        content_hasher.update(plan.subset_bytes());
    }
    let binder_content_hash = content_hasher.finalize();

    let mut id_hasher = Sha256Hasher::new();
    id_hasher.update(binder_content_hash.as_bytes());
    id_hasher.update(&[u8::from(options.pdf_a.include_signature_placeholder)]);
    id_hasher.update(&(options.pdf_a.signature_contents_bytes as u64).to_le_bytes());
    if let Some(name) = &options.pdf_a.signer_name {
        id_hasher.update(name.as_bytes());
    }
    if let Some(reason) = &options.pdf_a.reason {
        id_hasher.update(reason.as_bytes());
    }
    let id_digest = id_hasher.finalize();
    let id_hex = encode_lower_hex(&id_digest.as_bytes()[..16]);

    let first_sheet = &sheets[0];
    let (year, month, day) = parse_iso_date(&first_sheet.title_block.date_iso);
    let pdf_date = format!("D:{year:04}{month:02}{day:02}000000Z");
    let xmp_date = format!("{year:04}-{month:02}-{day:02}T00:00:00Z");
    let doc_title = options
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| resolve_doc_title(first_sheet));
    let doc_author = options
        .author
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let trimmed = first_sheet.title_block.designer_name.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        });
    let xmp_bytes = build_xmp_metadata(
        &doc_title,
        doc_author,
        &xmp_date,
        &binder_content_hash.to_hex(),
    )?;

    let n = sheets.len();
    const OBJ_CATALOG: usize = 1;
    const OBJ_PAGES: usize = 2;
    let first_page_obj = 3_usize;
    let first_stream_obj = first_page_obj + n;
    let obj_icc_stream = first_stream_obj + n;
    let obj_icc_cs = obj_icc_stream + 1;
    let obj_output_intent = obj_icc_stream + 2;
    let font_base = obj_output_intent + 1;

    #[cfg(feature = "pdf-unicode")]
    let (obj_font, font_obj_count) = if unicode_plan.is_some() {
        (font_base, TYPE0_OBJECT_COUNT)
    } else {
        (font_base + 2, 4 + ASCII_GLYPHS.len())
    };
    #[cfg(not(feature = "pdf-unicode"))]
    let (obj_font, font_obj_count) = (font_base + 2, 4 + ASCII_GLYPHS.len());

    let obj_xmp = font_base + font_obj_count;
    let obj_info = obj_xmp + 1;
    let obj_outlines = obj_info + 1;
    let outline_obj_count = count_outline_objects(&options.outlines);
    let sig_base = obj_outlines + outline_obj_count;
    let obj_sig_ap = sig_base;
    let obj_sig_val = sig_base + 1;
    let obj_sig_widget = sig_base + 2;
    let obj_acroform = sig_base + 3;
    let total_objs = if options.pdf_a.include_signature_placeholder {
        obj_acroform
    } else {
        sig_base - 1
    };

    let page_obj_ids: Vec<usize> = (first_page_obj..first_page_obj + n).collect();

    let mut out = Vec::with_capacity(page_streams.iter().map(String::len).sum::<usize>() + 32_768);
    out.extend_from_slice(b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n");
    let mut offsets = Vec::with_capacity(total_objs);

    // 1: Catalog
    offsets.push(out.len());
    let outlines_entry = if outline_obj_count > 0 {
        format!(" /Outlines {obj_outlines} 0 R /PageMode /UseOutlines")
    } else {
        String::new()
    };
    let acroform_entry = if options.pdf_a.include_signature_placeholder {
        format!(" /AcroForm {obj_acroform} 0 R")
    } else {
        String::new()
    };
    push_obj(
        &mut out,
        OBJ_CATALOG,
        format_args!(
            "<< /Type /Catalog /Pages {OBJ_PAGES} 0 R /Metadata {obj_xmp} 0 R /OutputIntents [{obj_output_intent} 0 R]{outlines_entry}{acroform_entry} >>"
        ),
    )?;

    // 2: Pages
    offsets.push(out.len());
    let mut kids_str = String::with_capacity(n * 8);
    for (idx, &pid) in page_obj_ids.iter().enumerate() {
        if idx > 0 {
            kids_str.push(' ');
        }
        let _ = write!(kids_str, "{pid} 0 R");
    }
    push_obj(
        &mut out,
        OBJ_PAGES,
        format_args!("<< /Type /Pages /Kids [{kids_str}] /Count {n} >>"),
    )?;

    // 3..3+N: Pages (signature widget attached to page 1 when enabled)
    for (idx, sheet) in sheets.iter().enumerate() {
        let page_id = first_page_obj + idx;
        let stream_id = first_stream_obj + idx;
        let w_pt = sheet.width_mm * PT_PER_MM;
        let h_pt = sheet.height_mm * PT_PER_MM;
        let annots_entry = if idx == 0 && options.pdf_a.include_signature_placeholder {
            format!(" /Annots [{obj_sig_widget} 0 R]")
        } else {
            String::new()
        };
        offsets.push(out.len());
        push_obj(
            &mut out,
            page_id,
            format_args!(
                "<< /Type /Page /Parent {OBJ_PAGES} 0 R /MediaBox [0 0 {} {}] /Resources << /Font << /F1 {obj_font} 0 R >> /ColorSpace << /DefaultRGB {obj_icc_cs} 0 R /CS1 {obj_icc_cs} 0 R >> >> /Contents {stream_id} 0 R{annots_entry} >>",
                Fmt4(w_pt),
                Fmt4(h_pt)
            ),
        )?;
    }

    // 3+N..3+2N: Page graphics content streams
    for (idx, stream_text) in page_streams.iter().enumerate() {
        offsets.push(out.len());
        push_stream_obj(&mut out, first_stream_obj + idx, "", stream_text.as_bytes())?;
    }

    // Embedded sRGB ICC profile stream, ICCBased ColorSpace, and PDF/A OutputIntent
    offsets.push(out.len());
    push_stream_obj(&mut out, obj_icc_stream, "/N 3 ", &icc_profile)?;

    offsets.push(out.len());
    push_obj(
        &mut out,
        obj_icc_cs,
        format_args!("[ /ICCBased {obj_icc_stream} 0 R ]"),
    )?;

    offsets.push(out.len());
    push_obj(
        &mut out,
        obj_output_intent,
        format_args!(
            "<< /Type /OutputIntent /S /GTS_PDFA1 /OutputConditionIdentifier (sRGB IEC61966-2.1) /RegistryName (http://www.color.org) /Info (sRGB IEC61966-2.1) /DestOutputProfile {obj_icc_stream} 0 R >>"
        ),
    )?;

    // Font object(s): Type0 CIDFontType2 when font_bytes provided & pdf-unicode enabled, else Type3
    #[cfg(feature = "pdf-unicode")]
    if let Some(ref plan) = unicode_plan {
        let _ = plan.write_type0_font_objects(&mut out, &mut offsets, font_base)?;
    } else {
        write_type3_font_objects(&mut out, &mut offsets, font_base)?;
    }
    #[cfg(not(feature = "pdf-unicode"))]
    {
        write_type3_font_objects(&mut out, &mut offsets, font_base)?;
    }

    // Uncompressed UTF-8 XMP Metadata packet
    offsets.push(out.len());
    push_stream_obj(
        &mut out,
        obj_xmp,
        "/Type /Metadata /Subtype /XML ",
        xmp_bytes.as_bytes(),
    )?;

    // Matching Document Info dictionary (supports Unicode via encode_pdf_text_string)
    offsets.push(out.len());
    let title_encoded = encode_pdf_text_string(&doc_title);
    let author_entry = match doc_author {
        Some(a) => format!(" /Author {}", encode_pdf_text_string(a)),
        None => String::new(),
    };
    push_obj(
        &mut out,
        obj_info,
        format_args!(
            "<< /Title {title_encoded}{author_entry} /Creator ({PDF_A_CREATOR}) /Producer ({PDF_A_CREATOR}) /CreationDate ({pdf_date}) /ModDate ({pdf_date}) >>"
        ),
    )?;

    // Optional Outlines tree
    if outline_obj_count > 0 {
        let _ = write_outlines_objects(
            &mut out,
            &mut offsets,
            obj_outlines,
            &options.outlines,
            &page_obj_ids,
        )?;
    }

    // Optional PAdES Signature placeholder on page 1
    let mut sig_patch_info: Option<(usize, usize, usize, usize)> = None;
    if options.pdf_a.include_signature_placeholder {
        offsets.push(out.len());
        push_stream_obj(
            &mut out,
            obj_sig_ap,
            "/Type /XObject /Subtype /Form /BBox [0 0 0 0] ",
            b"",
        )?;

        offsets.push(out.len());
        {
            use std::io::Write as _;

            write!(
                out,
                "{obj_sig_val} 0 obj\n<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter /adbe.pkcs7.detached /ByteRange ["
            )
            .map_err(io_export_err)?;
            let br_inner_start = out.len();
            out.resize(br_inner_start + BYTE_RANGE_INNER_WIDTH, b' ');
            let br_inner_end = out.len();
            out.extend_from_slice(b"] /Contents ");
            let contents_lt = out.len();
            out.push(b'<');
            let hex_len = options.pdf_a.signature_contents_bytes.saturating_mul(2);
            out.resize(out.len() + hex_len, b'0');
            out.push(b'>');
            let contents_gt_end = out.len();

            write!(out, " /M ({pdf_date})").map_err(io_export_err)?;
            if let Some(name) = &options.pdf_a.signer_name {
                write!(out, " /Name {}", encode_pdf_text_string(name)).map_err(io_export_err)?;
            }
            if let Some(reason) = &options.pdf_a.reason {
                write!(out, " /Reason {}", encode_pdf_text_string(reason))
                    .map_err(io_export_err)?;
            }
            out.extend_from_slice(b" >>\nendobj\n");
            sig_patch_info = Some((br_inner_start, br_inner_end, contents_lt, contents_gt_end));
        }

        offsets.push(out.len());
        push_obj(
            &mut out,
            obj_sig_widget,
            format_args!(
                "<< /Type /Annot /Subtype /Widget /FT /Sig /T (Signature1) /F 132 /Rect [0 0 0 0] /P {first_page_obj} 0 R /AP << /N {obj_sig_ap} 0 R >> /V {obj_sig_val} 0 R >>"
            ),
        )?;

        offsets.push(out.len());
        push_obj(
            &mut out,
            obj_acroform,
            format_args!("<< /Fields [{obj_sig_widget} 0 R] /SigFlags 3 >>"),
        )?;
    }

    if offsets.len() != total_objs {
        return Err(DrawError::Export(format!(
            "PDF/A binder object count mismatch: expected {total_objs}, got {}",
            offsets.len()
        )));
    }

    let size = total_objs + 1;
    let xref_offset = write_xref_table(&mut out, &offsets)?;
    {
        use std::io::Write as _;

        writeln!(
            out,
            "trailer\n<< /Size {size} /Root {OBJ_CATALOG} 0 R /Info {obj_info} 0 R /ID [<{id_hex}> <{id_hex}>] >>\nstartxref\n{xref_offset}\n%%EOF"
        )
        .map_err(io_export_err)?;
    }

    let (byte_range, content_sha256) =
        if let Some((br_start, br_end, lt_pos, gt_end)) = sig_patch_info {
            let br = [0, lt_pos, gt_end, out.len() - gt_end];
            let br_str = format!("{} {} {} {}", br[0], br[1], br[2], br[3]);
            if br_str.len() > br_end - br_start {
                return Err(DrawError::Export(
                    "PDF/A binder ByteRange exceeded fixed placeholder width".to_owned(),
                ));
            }
            out[br_start..br_start + br_str.len()].copy_from_slice(br_str.as_bytes());
            let hash = compute_pdf_byterange_sha256(&out, br)?;
            (Some(br), hash)
        } else {
            (None, Sha256Hasher::digest(&out))
        };

    Ok(PdfA2bArtifact {
        bytes: out,
        content_sha256,
        byte_range,
    })
}

fn write_type3_font_objects(
    out: &mut Vec<u8>,
    offsets: &mut Vec<usize>,
    font_base: usize,
) -> Result<(), DrawError> {
    let obj_font_encoding = font_base;
    let obj_to_unicode = font_base + 1;
    let obj_font = font_base + 2;
    let obj_char_procs = font_base + 3;
    let obj_char_base = font_base + 4;
    let tounicode_cmap = build_tounicode_cmap();

    offsets.push(out.len());
    let mut enc_dict = String::from("<< /Type /Encoding /Differences [32");
    for g in &ASCII_GLYPHS {
        enc_dict.push_str(" /");
        enc_dict.push_str(g.name);
    }
    enc_dict.push_str("] >>");
    push_obj(out, obj_font_encoding, &enc_dict)?;

    offsets.push(out.len());
    push_stream_obj(out, obj_to_unicode, "", tounicode_cmap.as_bytes())?;

    offsets.push(out.len());
    let mut widths_str = String::with_capacity(ASCII_GLYPHS.len() * 4);
    for (idx, g) in ASCII_GLYPHS.iter().enumerate() {
        if idx > 0 {
            widths_str.push(' ');
        }
        let _ = write!(widths_str, "{}", g.width);
    }
    push_obj(
        out,
        obj_font,
        format_args!(
            "<< /Type /Font /Subtype /Type3 /Name /F1 /FontBBox [0 -220 700 800] /FontMatrix [0.001 0 0 0.001 0 0] /CharProcs {obj_char_procs} 0 R /Encoding {obj_font_encoding} 0 R /FirstChar 32 /LastChar 126 /Widths [{widths_str}] /ToUnicode {obj_to_unicode} 0 R >>"
        ),
    )?;

    offsets.push(out.len());
    let mut cp_dict = String::from("<<");
    for (idx, g) in ASCII_GLYPHS.iter().enumerate() {
        let _ = write!(cp_dict, " /{} {} 0 R", g.name, obj_char_base + idx);
    }
    cp_dict.push_str(" >>");
    push_obj(out, obj_char_procs, &cp_dict)?;

    let mut glyph_buf = String::with_capacity(256);
    for (idx, g) in ASCII_GLYPHS.iter().enumerate() {
        offsets.push(out.len());
        glyph_buf.clear();
        if g.path.is_empty() {
            let _ = writeln!(glyph_buf, "{} 0 0 0 {} 760 d1", g.width, g.width);
        } else {
            let _ = writeln!(
                glyph_buf,
                "{} 0 0 -200 {} 760 d1\n65 w\n1 J\n1 j\n{} S",
                g.width, g.width, g.path
            );
        }
        push_stream_obj(out, obj_char_base + idx, "", glyph_buf.as_bytes())?;
    }
    Ok(())
}

fn hash_outlines(hasher: &mut Sha256Hasher, outlines: &[PdfOutlineNode]) {
    hasher.update(&(outlines.len() as u64).to_le_bytes());
    for node in outlines {
        hasher.update(node.title.as_bytes());
        hasher.update(&(node.page_index as u64).to_le_bytes());
        hash_outlines(hasher, &node.children);
    }
}

/// Computes the SHA-256 [`ContentHash`] over the two byte slices defined by `byte_range`
/// (`[off0, len0, off1, len1]`), excluding the `/Contents <...>` hex signature payload.
pub fn compute_pdf_byterange_sha256(
    pdf: &[u8],
    byte_range: [usize; 4],
) -> Result<ContentHash, DrawError> {
    let (s0, s1) = validate_byte_range_slices(pdf, byte_range)?;
    let mut hasher = Sha256Hasher::new();
    hasher.update(s0);
    hasher.update(s1);
    Ok(hasher.finalize())
}

/// Embeds DER-encoded CMS signature bytes into the zero-padded `/Contents <...>` hex field
/// delimited by `byte_range` without modifying any byte inside the hashed `ByteRange` slices.
pub fn embed_signature_contents(
    pdf: &mut [u8],
    byte_range: [usize; 4],
    der_cms: &[u8],
) -> Result<(), DrawError> {
    let _ = validate_byte_range_slices(pdf, byte_range)?;
    let hex_start = byte_range[0] + byte_range[1] + 1;
    let hex_end = byte_range[2] - 1;
    let cap_hex = hex_end.saturating_sub(hex_start);
    let required_hex = der_cms.len().saturating_mul(2);
    if required_hex > cap_hex {
        return Err(DrawError::Export(format!(
            "DER CMS payload ({} bytes) exceeds reserved /Contents capacity ({} bytes)",
            der_cms.len(),
            cap_hex / 2
        )));
    }
    let Some(slot) = pdf.get_mut(hex_start..hex_end) else {
        return Err(DrawError::Export(
            "invalid /Contents hex slice in PDF/A buffer".to_owned(),
        ));
    };
    slot.fill(b'0');
    for ([hi, lo], &byte) in slot.as_chunks_mut::<2>().0.iter_mut().zip(der_cms) {
        *hi = LOWER_HEX[(byte >> 4) as usize];
        *lo = LOWER_HEX[(byte & 0x0F) as usize];
    }
    Ok(())
}

fn validate_byte_range_slices(
    pdf: &[u8],
    byte_range: [usize; 4],
) -> Result<(&[u8], &[u8]), DrawError> {
    let [off0, len0, off1, len1] = byte_range;
    let Some(end0) = off0.checked_add(len0) else {
        return Err(DrawError::Export(
            "ByteRange first slice overflows".to_owned(),
        ));
    };
    let Some(end1) = off1.checked_add(len1) else {
        return Err(DrawError::Export(
            "ByteRange second slice overflows".to_owned(),
        ));
    };
    if end0 > pdf.len()
        || end1 > pdf.len()
        || end0.checked_add(2).is_none_or(|min_off1| off1 < min_off1)
    {
        return Err(DrawError::Export(format!(
            "invalid PDF ByteRange {byte_range:?} for {} byte PDF",
            pdf.len()
        )));
    }
    if pdf.get(end0) != Some(&b'<') || pdf.get(off1 - 1) != Some(&b'>') {
        return Err(DrawError::Export(
            "PDF ByteRange gap is not delimited by `<...>`".to_owned(),
        ));
    }
    let (Some(s0), Some(s1)) = (pdf.get(off0..end0), pdf.get(off1..end1)) else {
        return Err(DrawError::Export(
            "PDF ByteRange slices out of bounds".to_owned(),
        ));
    };
    Ok((s0, s1))
}

fn push_obj(out: &mut Vec<u8>, id: usize, body: impl fmt::Display) -> Result<(), DrawError> {
    use std::io::Write as _;

    writeln!(out, "{id} 0 obj\n{body}\nendobj").map_err(io_export_err)
}

fn push_stream_obj(
    out: &mut Vec<u8>,
    id: usize,
    extra_dict: &str,
    data: &[u8],
) -> Result<(), DrawError> {
    use std::io::Write as _;

    writeln!(
        out,
        "{id} 0 obj\n<< {extra_dict}/Length {} >>\nstream",
        data.len()
    )
    .map_err(io_export_err)?;
    out.extend_from_slice(data);
    out.extend_from_slice(b"\nendstream\nendobj\n");
    Ok(())
}

fn io_export_err(err: std::io::Error) -> DrawError {
    DrawError::Export(err.to_string())
}

fn resolve_doc_title(sheet: &EvaluatedSheet) -> String {
    let drawing = sheet.title_block.drawing_title.trim();
    if !drawing.is_empty() {
        return drawing.to_owned();
    }
    let project = sheet.title_block.project_title.trim();
    if !project.is_empty() {
        return project.to_owned();
    }
    "AECR Architectural Drawing Sheet".to_owned()
}

fn parse_iso_date(raw: &str) -> (u16, u8, u8) {
    let b = raw.trim().as_bytes();
    if b.len() >= 10 && b[4] == b'-' && b[7] == b'-' {
        let y = std::str::from_utf8(&b[0..4])
            .ok()
            .and_then(|s| s.parse::<u16>().ok());
        let m = std::str::from_utf8(&b[5..7])
            .ok()
            .and_then(|s| s.parse::<u8>().ok());
        let d = std::str::from_utf8(&b[8..10])
            .ok()
            .and_then(|s| s.parse::<u8>().ok());
        if let (Some(yy), Some(mm), Some(dd)) = (y, m, d)
            && (1900..=2999).contains(&yy)
            && (1..=12).contains(&mm)
            && (1..=31).contains(&dd)
        {
            return (yy, mm, dd);
        }
    }
    (2026, 1, 1)
}

fn encode_lower_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(LOWER_HEX[(b >> 4) as usize]));
        out.push(char::from(LOWER_HEX[(b & 0x0F) as usize]));
    }
    out
}

fn build_xmp_metadata(
    title: &str,
    author: Option<&str>,
    iso_timestamp: &str,
    content_sha256_hex: &str,
) -> Result<String, DrawError> {
    let mut xml = String::with_capacity(2048);
    let creator_xml = match author {
        Some(a) => format!(
            "\n      <dc:creator><rdf:Seq><rdf:li>{}</rdf:li></rdf:Seq></dc:creator>",
            XmlEscaped(a)
        ),
        None => String::new(),
    };

    write!(
        xml,
        "<?xpacket begin=\"\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n\
  <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n\
    <rdf:Description rdf:about=\"\"\n\
      xmlns:pdfaid=\"http://www.aiim.org/pdfa/ns/id/\"\n\
      pdfaid:part=\"2\"\n\
      pdfaid:conformance=\"B\">\n\
    </rdf:Description>\n\
    <rdf:Description rdf:about=\"\"\n\
      xmlns:dc=\"http://purl.org/dc/elements/1.1/\"\n\
      xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\"\n\
      xmlns:pdf=\"http://ns.adobe.com/pdf/1.3/\"\n\
      xmlns:pdfaExtension=\"http://www.aiim.org/pdfa/ns/extension/\"\n\
      xmlns:pdfaSchema=\"http://www.aiim.org/pdfa/ns/schema#\"\n\
      xmlns:pdfaProperty=\"http://www.aiim.org/pdfa/ns/property#\"\n\
      xmlns:aecr=\"https://ml-rust.org/ns/aecr/1.0/\">\n\
      <dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">{}</rdf:li></rdf:Alt></dc:title>{creator_xml}\n\
      <xmp:CreatorTool>{PDF_A_CREATOR}</xmp:CreatorTool>\n\
      <xmp:CreateDate>{iso_timestamp}</xmp:CreateDate>\n\
      <xmp:ModifyDate>{iso_timestamp}</xmp:ModifyDate>\n\
      <pdf:Producer>{PDF_A_CREATOR}</pdf:Producer>\n\
      <aecr:ContentSha256>{content_sha256_hex}</aecr:ContentSha256>\n\
      <pdfaExtension:schemas>\n\
        <rdf:Bag>\n\
          <rdf:li rdf:parseType=\"Resource\">\n\
            <pdfaSchema:schema>AECR Archival Extension Schema</pdfaSchema:schema>\n\
            <pdfaSchema:namespaceURI>https://ml-rust.org/ns/aecr/1.0/</pdfaSchema:namespaceURI>\n\
            <pdfaSchema:prefix>aecr</pdfaSchema:prefix>\n\
            <pdfaSchema:property>\n\
              <rdf:Seq>\n\
                <rdf:li rdf:parseType=\"Resource\">\n\
                  <pdfaProperty:name>ContentSha256</pdfaProperty:name>\n\
                  <pdfaProperty:valueType>Text</pdfaProperty:valueType>\n\
                  <pdfaProperty:category>external</pdfaProperty:category>\n\
                  <pdfaProperty:description>Deterministic SHA-256 digest of evaluated sheet geometry</pdfaProperty:description>\n\
                </rdf:li>\n\
              </rdf:Seq>\n\
            </pdfaSchema:property>\n\
          </rdf:li>\n\
        </rdf:Bag>\n\
      </pdfaExtension:schemas>\n\
    </rdf:Description>\n\
  </rdf:RDF>\n\
</x:xmpmeta>\n\
<?xpacket end=\"w\"?>",
        XmlEscaped(title)
    )
    .map_err(|e| DrawError::Export(e.to_string()))?;

    Ok(xml)
}

fn build_tounicode_cmap() -> &'static str {
    "/CIDInit /ProcSet findresource begin\n\
12 dict begin\n\
begincmap\n\
/CIDSystemInfo\n\
<< /Registry (Adobe)\n\
   /Ordering (UCS)\n\
   /Supplement 0\n\
>> def\n\
/CMapName /Adobe-Identity-UCS def\n\
/CMapType 2 def\n\
1 begincodespacerange\n\
<20> <7E>\n\
endcodespacerange\n\
1 beginbfrange\n\
<20> <7E> <0020>\n\
endbfrange\n\
endcmap\n\
CMapName currentdict /CMap defineresource pop\n\
end\n\
end\n"
}

/// Builds a valid pure-Rust ICC v2.1.0 sRGB IEC61966-2.1 RGB display profile.
fn build_srgb_icc_profile() -> Vec<u8> {
    // 1. Construct sorted tag payloads.
    let mut trc = Vec::with_capacity(12 + 256 * 2);
    trc.extend_from_slice(b"curv");
    trc.extend_from_slice(&0_u32.to_be_bytes());
    trc.extend_from_slice(&256_u32.to_be_bytes());
    for i in 0_u32..256 {
        let x = f64::from(i) / 255.0;
        let lin = if x <= 0.04045 {
            x / 12.92
        } else {
            ((x + 0.055) / 1.055).powf(2.4)
        };
        let v = (lin * 65535.0).round().clamp(0.0, 65535.0) as u16;
        trc.extend_from_slice(&v.to_be_bytes());
    }
    pad_icc_4(&mut trc);

    let wtpt = icc_xyz_tag(0x0000_F6D6, 0x0001_0000, 0x0000_D32D); // D50 illuminant
    let bkpt = icc_xyz_tag(0, 0, 0);
    let r_xyz = icc_xyz_tag(0x0000_6FA2, 0x0000_38F5, 0x0000_0390);
    let g_xyz = icc_xyz_tag(0x0000_6299, 0x0000_B785, 0x0000_18DA);
    let b_xyz = icc_xyz_tag(0x0000_24A0, 0x0000_0F84, 0x0000_B6CF);
    let cprt = icc_text_tag(b"Copyright (c) 2026 AECR Pure-Rust sRGB");
    let desc = icc_desc_tag(b"sRGB IEC61966-2.1");

    // Tag table entries sorted strictly ascending by big-endian 4-byte signature.
    // bTRC, bXYZ, bkpt, cprt, desc, gTRC, gXYZ, rTRC, rXYZ, wtpt
    let payloads: [&[u8]; 8] = [&trc, &b_xyz, &bkpt, &cprt, &desc, &g_xyz, &r_xyz, &wtpt];
    let mut offsets = [0_u32; 8];
    let mut cursor = 128_u32 + 4 + 10 * 12;
    for (idx, payload) in payloads.iter().enumerate() {
        offsets[idx] = cursor;
        cursor += payload.len() as u32;
    }

    let entries: [(&[u8; 4], u32, u32); 10] = [
        (b"bTRC", offsets[0], trc.len() as u32),
        (b"bXYZ", offsets[1], b_xyz.len() as u32),
        (b"bkpt", offsets[2], bkpt.len() as u32),
        (b"cprt", offsets[3], cprt.len() as u32),
        (b"desc", offsets[4], desc.len() as u32),
        (b"gTRC", offsets[0], trc.len() as u32),
        (b"gXYZ", offsets[5], g_xyz.len() as u32),
        (b"rTRC", offsets[0], trc.len() as u32),
        (b"rXYZ", offsets[6], r_xyz.len() as u32),
        (b"wtpt", offsets[7], wtpt.len() as u32),
    ];

    let total_size = cursor as usize;
    let mut prof = Vec::with_capacity(total_size);
    prof.resize(128, 0);
    prof[0..4].copy_from_slice(&(total_size as u32).to_be_bytes());
    prof[8..12].copy_from_slice(&[0x02, 0x10, 0x00, 0x00]); // v2.1.0
    prof[12..16].copy_from_slice(b"mntr");
    prof[16..20].copy_from_slice(b"RGB ");
    prof[20..24].copy_from_slice(b"XYZ ");
    prof[24..26].copy_from_slice(&2026_u16.to_be_bytes());
    prof[26..28].copy_from_slice(&1_u16.to_be_bytes());
    prof[28..30].copy_from_slice(&1_u16.to_be_bytes());
    prof[36..40].copy_from_slice(b"acsp");
    prof[68..72].copy_from_slice(&0x0000_F6D6_u32.to_be_bytes()); // D50 X
    prof[72..76].copy_from_slice(&0x0001_0000_u32.to_be_bytes()); // D50 Y
    prof[76..80].copy_from_slice(&0x0000_D32D_u32.to_be_bytes()); // D50 Z
    prof[80..84].copy_from_slice(b"AECR");

    prof.extend_from_slice(&(entries.len() as u32).to_be_bytes());
    for (sig, off, len) in entries {
        prof.extend_from_slice(sig);
        prof.extend_from_slice(&off.to_be_bytes());
        prof.extend_from_slice(&len.to_be_bytes());
    }
    for payload in payloads {
        prof.extend_from_slice(payload);
    }
    prof
}

fn icc_xyz_tag(x: i32, y: i32, z: i32) -> [u8; 20] {
    let mut out = [0_u8; 20];
    out[0..4].copy_from_slice(b"XYZ ");
    out[8..12].copy_from_slice(&x.to_be_bytes());
    out[12..16].copy_from_slice(&y.to_be_bytes());
    out[16..20].copy_from_slice(&z.to_be_bytes());
    out
}

fn icc_text_tag(ascii: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + ascii.len());
    out.extend_from_slice(b"text");
    out.extend_from_slice(&0_u32.to_be_bytes());
    out.extend_from_slice(ascii);
    out.push(0);
    pad_icc_4(&mut out);
    out
}

fn icc_desc_tag(ascii: &[u8]) -> Vec<u8> {
    let ascii_count = (ascii.len() + 1) as u32;
    let mut out = Vec::with_capacity(96 + ascii.len());
    out.extend_from_slice(b"desc");
    out.extend_from_slice(&0_u32.to_be_bytes());
    out.extend_from_slice(&ascii_count.to_be_bytes());
    out.extend_from_slice(ascii);
    out.push(0);
    out.extend_from_slice(&0_u32.to_be_bytes()); // Unicode language code
    out.extend_from_slice(&0_u32.to_be_bytes()); // Unicode count
    out.extend_from_slice(&0_u16.to_be_bytes()); // ScriptCode
    out.push(0); // Mac count
    out.resize(out.len() + 67, 0);
    pad_icc_4(&mut out);
    out
}

fn pad_icc_4(buf: &mut Vec<u8>) {
    while !buf.len().is_multiple_of(4) {
        buf.push(0);
    }
}

fn type3_text_width_pt(content: &str, h_pt: f64) -> f64 {
    let total_units: u32 = content
        .chars()
        .map(|ch| {
            let code = ch as u32;
            let idx = if (32..=126).contains(&code) {
                (code - 32) as usize
            } else {
                (b'?' - 32) as usize
            };
            u32::from(ASCII_GLYPHS[idx].width)
        })
        .sum();
    f64::from(total_units) * 0.001 * h_pt
}

struct Type3Glyph {
    name: &'static str,
    width: u16,
    path: &'static str,
}

const fn g(name: &'static str, width: u16, path: &'static str) -> Type3Glyph {
    Type3Glyph { name, width, path }
}

/// Complete 95-glyph printable ASCII (0x20..=0x7E) pure-Rust Type3 stroke vector font.
#[rustfmt::skip]
const ASCII_GLYPHS: [Type3Glyph; 95] = [
    g("space", 320, ""),
    g("exclam", 280, "140 700 m 140 200 l 140 60 m 140 0 l"),
    g("quotedbl", 380, "120 700 m 120 520 l 260 700 m 260 520 l"),
    g("numbersign", 560, "180 700 m 120 0 l 420 700 m 360 0 l 60 470 m 500 470 l 40 230 m 480 230 l"),
    g("dollar", 540, "270 740 m 270 -40 l 430 580 m 370 650 l 170 650 l 100 560 l 100 420 l 170 350 l 370 350 l 440 260 l 440 120 l 370 50 l 170 50 l 100 120 l"),
    g("percent", 600, "100 0 m 500 700 l 140 660 m 90 610 l 90 540 l 140 490 l 210 490 l 260 540 l 260 610 l 210 660 l 140 660 l 390 210 m 340 160 l 340 90 l 390 40 l 460 40 l 510 90 l 510 160 l 460 210 l 390 210 l"),
    g("ampersand", 600, "520 0 m 150 480 l 150 610 l 220 700 l 350 700 l 410 620 l 410 530 l 110 260 l 110 100 l 200 0 l 370 0 l 500 190 l"),
    g("quotesingle", 240, "120 700 m 120 520 l"),
    g("parenleft", 320, "240 720 m 120 540 l 90 350 l 120 160 l 240 -20 l"),
    g("parenright", 320, "80 720 m 200 540 l 230 350 l 200 160 l 80 -20 l"),
    g("asterisk", 440, "220 620 m 220 260 l 70 530 m 370 350 l 370 530 m 70 350 l"),
    g("plus", 520, "260 560 m 260 140 l 60 350 m 460 350 l"),
    g("comma", 280, "160 60 m 140 -60 l 90 -110 l"),
    g("hyphen", 400, "80 350 m 320 350 l"),
    g("period", 260, "130 60 m 130 0 l"),
    g("slash", 420, "60 0 m 360 700 l"),
    g("zero", 540, "170 700 m 370 700 l 460 600 l 460 100 l 370 0 l 170 0 l 80 100 l 80 600 l 170 700 l 100 120 m 440 580 l"),
    g("one", 540, "160 560 m 280 700 l 280 0 l 140 0 m 420 0 l"),
    g("two", 540, "90 570 m 180 700 l 370 700 l 450 580 l 450 450 l 80 0 l 460 0 l"),
    g("three", 540, "90 610 m 180 700 l 370 700 l 450 600 l 450 450 l 350 360 l 220 360 l 350 360 m 450 260 l 450 100 l 370 0 l 180 0 l 90 90 l"),
    g("four", 540, "370 0 m 370 700 l 80 230 l 470 230 l"),
    g("five", 540, "440 700 m 110 700 l 100 410 l 360 410 l 450 310 l 450 100 l 360 0 l 170 0 l 90 90 l"),
    g("six", 540, "420 620 m 340 700 l 170 700 l 90 580 l 90 100 l 170 0 l 370 0 l 450 100 l 450 280 l 370 370 l 90 370 l"),
    g("seven", 540, "80 700 m 460 700 l 200 0 l"),
    g("eight", 540, "170 360 m 90 450 l 90 600 l 170 700 l 370 700 l 450 600 l 450 450 l 370 360 l 170 360 l 90 260 l 90 100 l 170 0 l 370 0 l 450 100 l 450 260 l 370 360 l"),
    g("nine", 540, "100 80 m 180 0 l 370 0 l 450 120 l 450 600 l 370 700 l 170 700 l 90 600 l 90 420 l 170 330 l 450 330 l"),
    g("colon", 260, "130 420 m 130 360 l 130 60 m 130 0 l"),
    g("semicolon", 280, "140 420 m 140 360 l 160 60 m 140 -60 l 90 -110 l"),
    g("less", 500, "420 560 m 80 350 l 420 140 l"),
    g("equal", 500, "80 440 m 420 440 l 80 260 m 420 260 l"),
    g("greater", 500, "80 560 m 420 350 l 80 140 l"),
    g("question", 500, "110 570 m 180 700 l 350 700 l 420 580 l 420 460 l 250 320 l 250 190 l 250 60 m 250 0 l"),
    g("at", 620, "440 220 m 390 140 l 270 140 l 210 220 l 210 380 l 270 460 l 400 460 l 440 380 l 440 140 l 510 140 l 540 220 l 540 500 l 440 660 l 220 660 l 90 520 l 90 160 l 200 20 l 440 20 l"),
    g("A", 560, "60 0 m 280 700 l 500 0 l 135 230 m 425 230 l"),
    g("B", 560, "90 0 m 90 700 l 360 700 l 460 610 l 460 440 l 360 360 l 90 360 l 370 360 m 480 270 l 480 90 l 370 0 l 90 0 l"),
    g("C", 560, "470 590 m 370 700 l 190 700 l 90 590 l 90 110 l 190 0 l 370 0 l 470 110 l"),
    g("D", 560, "90 0 m 90 700 l 340 700 l 470 570 l 470 130 l 340 0 l 90 0 l"),
    g("E", 520, "440 700 m 90 700 l 90 0 l 440 0 l 90 360 m 360 360 l"),
    g("F", 500, "420 700 m 90 700 l 90 0 l 90 360 m 340 360 l"),
    g("G", 580, "490 590 m 390 700 l 200 700 l 90 590 l 90 110 l 200 0 l 410 0 l 490 90 l 490 320 l 330 320 l"),
    g("H", 560, "90 0 m 90 700 l 470 0 m 470 700 l 90 360 m 470 360 l"),
    g("I", 320, "160 0 m 160 700 l 80 700 m 240 700 l 80 0 m 240 0 l"),
    g("J", 480, "390 700 m 390 130 l 300 0 l 150 0 l 80 100 l"),
    g("K", 560, "90 0 m 90 700 l 470 700 m 90 310 l 230 450 m 480 0 l"),
    g("L", 500, "90 700 m 90 0 l 430 0 l"),
    g("M", 640, "80 0 m 80 700 l 320 260 l 560 700 l 560 0 l"),
    g("N", 560, "90 0 m 90 700 l 470 0 l 470 700 l"),
    g("O", 580, "190 700 m 390 700 l 490 590 l 490 110 l 390 0 l 190 0 l 90 110 l 90 590 l 190 700 l"),
    g("P", 540, "90 0 m 90 700 l 360 700 l 460 610 l 460 440 l 360 350 l 90 350 l"),
    g("Q", 580, "190 700 m 390 700 l 490 590 l 490 110 l 390 0 l 190 0 l 90 110 l 90 590 l 190 700 l 330 160 m 510 -60 l"),
    g("R", 560, "90 0 m 90 700 l 360 700 l 460 610 l 460 440 l 360 350 l 90 350 l 300 350 m 480 0 l"),
    g("S", 540, "460 600 m 370 700 l 170 700 l 90 600 l 90 460 l 170 370 l 370 340 l 460 250 l 460 100 l 370 0 l 170 0 l 80 100 l"),
    g("T", 540, "60 700 m 480 700 l 270 700 m 270 0 l"),
    g("U", 560, "90 700 m 90 120 l 190 0 l 370 0 l 470 120 l 470 700 l"),
    g("V", 560, "70 700 m 280 0 l 490 700 l"),
    g("W", 660, "60 700 m 190 0 l 330 440 l 470 0 l 600 700 l"),
    g("X", 560, "70 0 m 490 700 l 70 700 m 490 0 l"),
    g("Y", 540, "70 700 m 270 350 l 470 700 l 270 350 m 270 0 l"),
    g("Z", 540, "80 700 m 460 700 l 80 0 l 460 0 l"),
    g("bracketleft", 320, "240 720 m 100 720 l 100 -40 l 240 -40 l"),
    g("backslash", 420, "60 700 m 360 0 l"),
    g("bracketright", 320, "80 720 m 220 720 l 220 -40 l 80 -40 l"),
    g("asciicircum", 460, "90 480 m 230 700 l 370 480 l"),
    g("underscore", 500, "40 -80 m 460 -80 l"),
    g("grave", 300, "100 700 m 200 560 l"),
    g("a", 500, "100 420 m 180 480 l 330 480 l 410 410 l 410 0 l 410 260 m 170 260 l 90 190 l 90 70 l 170 0 l 330 0 l 410 80 l"),
    g("b", 500, "90 700 m 90 0 l 90 380 m 180 480 l 340 480 l 420 380 l 420 100 l 340 0 l 180 0 l 90 100 l"),
    g("c", 480, "410 390 m 330 480 l 170 480 l 90 390 l 90 90 l 170 0 l 330 0 l 410 90 l"),
    g("d", 500, "410 700 m 410 0 l 410 380 m 320 480 l 160 480 l 80 380 l 80 100 l 160 0 l 320 0 l 410 100 l"),
    g("e", 500, "90 250 m 420 250 l 420 390 l 330 480 l 170 480 l 90 390 l 90 90 l 170 0 l 340 0 l 410 70 l"),
    g("f", 360, "310 660 m 240 700 l 170 650 l 170 0 l 80 440 m 280 440 l"),
    g("g", 500, "410 480 m 410 -100 l 330 -180 l 150 -180 l 90 -120 l 410 380 m 320 480 l 160 480 l 80 380 l 80 100 l 160 0 l 320 0 l 410 100 l"),
    g("h", 500, "90 700 m 90 0 l 90 380 m 180 480 l 330 480 l 410 380 l 410 0 l"),
    g("i", 260, "130 480 m 130 0 l 130 660 m 130 600 l"),
    g("j", 300, "180 480 m 180 -100 l 120 -180 l 50 -180 l 180 660 m 180 600 l"),
    g("k", 480, "90 700 m 90 0 l 400 480 m 90 190 l 210 300 m 410 0 l"),
    g("l", 260, "130 700 m 130 40 l 180 0 l"),
    g("m", 640, "80 480 m 80 0 l 80 390 m 150 480 l 250 480 l 320 390 l 320 0 l 320 390 m 390 480 l 490 480 l 560 390 l 560 0 l"),
    g("n", 500, "90 480 m 90 0 l 90 380 m 180 480 l 330 480 l 410 380 l 410 0 l"),
    g("o", 500, "170 480 m 330 480 l 420 380 l 420 100 l 330 0 l 170 0 l 80 100 l 80 380 l 170 480 l"),
    g("p", 500, "90 480 m 90 -180 l 90 380 m 180 480 l 340 480 l 420 380 l 420 100 l 340 0 l 180 0 l 90 100 l"),
    g("q", 500, "410 480 m 410 -180 l 410 380 m 320 480 l 160 480 l 80 380 l 80 100 l 160 0 l 320 0 l 410 100 l"),
    g("r", 380, "90 480 m 90 0 l 90 350 m 180 480 l 310 480 l 340 430 l"),
    g("s", 460, "380 400 m 310 480 l 150 480 l 80 400 l 80 310 l 150 250 l 310 220 l 390 150 l 390 70 l 310 0 l 140 0 l 70 80 l"),
    g("t", 360, "160 660 m 160 60 l 220 0 l 290 0 l 70 460 m 280 460 l"),
    g("u", 500, "90 480 m 90 100 l 170 0 l 320 0 l 410 100 l 410 480 l 410 0 l"),
    g("v", 480, "70 480 m 240 0 l 410 480 l"),
    g("w", 620, "60 480 m 180 0 l 310 320 l 440 0 l 560 480 l"),
    g("x", 480, "70 0 m 410 480 l 70 480 m 410 0 l"),
    g("y", 480, "70 480 m 240 0 l 410 480 m 170 -180 l 90 -180 l"),
    g("z", 460, "80 480 m 380 480 l 80 0 l 380 0 l"),
    g("braceleft", 360, "280 720 m 190 680 l 190 410 l 100 350 l 190 290 l 190 20 l 280 -20 l"),
    g("bar", 260, "130 720 m 130 -60 l"),
    g("braceright", 360, "80 720 m 170 680 l 170 410 l 260 350 l 170 290 l 170 20 l 80 -20 l"),
    g("asciitilde", 500, "70 330 m 160 420 l 340 280 l 430 370 l"),
];

#[cfg(test)]
mod tests {
    use std::f64::consts::FRAC_PI_2;

    use aecr_pig::RevisionId;

    use super::{
        ASCII_GLYPHS, PdfA2bOptions, compute_pdf_byterange_sha256, embed_signature_contents,
        to_pdf_a2b,
    };
    use crate::error::DrawError;
    use crate::layers::DrawingLayer;
    use crate::paper::{PaperOrientation, PaperSize, SheetPrimitive, TextAlign, TitleBlockSpec};
    use crate::sheet::EvaluatedSheet;

    fn sample_evaluated_sheet() -> EvaluatedSheet {
        EvaluatedSheet {
            paper: PaperSize::IsoA3,
            orientation: PaperOrientation::Landscape,
            width_mm: 420.0,
            height_mm: 297.0,
            title_block: TitleBlockSpec {
                project_title: "CIVIC LIBRARY".to_owned(),
                drawing_title: "GROUND FLOOR PLAN".to_owned(),
                drawing_no: "A-101".to_owned(),
                revision: "P1".to_owned(),
                authority: "CITY PLANNING".to_owned(),
                designer_name: "J. SMITH, AIA".to_owned(),
                designer_reg_no: "AIA-1234".to_owned(),
                date_iso: "2026-12-05".to_owned(),
                client_name: "CIVIC TRUST".to_owned(),
                sheet_index: "1 OF 2".to_owned(),
            },
            primitives: vec![
                SheetPrimitive::Line {
                    a: [20.0, 20.0],
                    b: [120.0, 20.0],
                    layer: DrawingLayer::WallCut,
                },
                SheetPrimitive::Arc {
                    center: [50.0, 50.0],
                    radius: 9.0,
                    start_angle_rad: 0.0,
                    end_angle_rad: FRAC_PI_2,
                    layer: DrawingLayer::DoorWind,
                },
                SheetPrimitive::Text {
                    pos: [80.0, 80.0],
                    height_mm: 3.5,
                    content: "GROUND FLOOR PLAN (1:100)".to_owned(),
                    layer: DrawingLayer::AnnoText,
                    align: TextAlign::Center,
                },
            ],
            revision: RevisionId::new(4),
            clip_regions: Vec::new(),
        }
    }

    fn verify_strict_xref(pdf: &[u8], expected_obj_count: usize) -> Result<(), DrawError> {
        let needle = b"startxref\n";
        let startxref_pos = pdf
            .windows(needle.len())
            .rposition(|w| w == needle)
            .ok_or_else(|| DrawError::Export("missing startxref".to_owned()))?;
        let after = pdf
            .get(startxref_pos + needle.len()..)
            .and_then(|b| std::str::from_utf8(b).ok())
            .ok_or_else(|| DrawError::Export("invalid startxref slice".to_owned()))?;
        let xref_off: usize = after
            .lines()
            .next()
            .ok_or_else(|| DrawError::Export("missing xref offset".to_owned()))?
            .trim()
            .parse()
            .map_err(|_| DrawError::Export("invalid xref offset".to_owned()))?;

        let xref_slice = pdf
            .get(xref_off..startxref_pos)
            .ok_or_else(|| DrawError::Export("bad xref bounds".to_owned()))?;
        let trailer_pos = xref_slice
            .windows(b"trailer\n".len())
            .position(|w| w == b"trailer\n")
            .ok_or_else(|| DrawError::Export("missing trailer".to_owned()))?;
        let xref_text = std::str::from_utf8(&xref_slice[..trailer_pos])
            .map_err(|e| DrawError::Export(e.to_string()))?;

        let mut lines = xref_text.lines();
        assert_eq!(lines.next(), Some("xref"));
        assert_eq!(
            lines.next(),
            Some(format!("0 {}", expected_obj_count + 1).as_str())
        );
        assert_eq!(lines.next(), Some("0000000000 65535 f "));

        for obj_num in 1..=expected_obj_count {
            let line = lines
                .next()
                .ok_or_else(|| DrawError::Export(format!("missing xref entry {obj_num}")))?;
            assert_eq!(line.len(), 19, "xref line length excluding LF must be 19");
            let off: usize = line
                .get(0..10)
                .ok_or_else(|| DrawError::Export("short xref line".to_owned()))?
                .parse()
                .map_err(|_| DrawError::Export("non-numeric xref offset".to_owned()))?;
            let prefix = format!("{obj_num} 0 obj\n");
            assert!(
                pdf.get(off..)
                    .is_some_and(|b| b.starts_with(prefix.as_bytes())),
                "xref entry {obj_num} at {off} did not resolve to {prefix:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn pdf_a2b_structure_icc_type3_xmp_and_determinism() -> Result<(), DrawError> {
        assert_eq!(ASCII_GLYPHS.len(), 95);
        let sheet = sample_evaluated_sheet();

        let a1 = to_pdf_a2b(&sheet, &PdfA2bOptions::default())?;
        let a2 = to_pdf_a2b(&sheet, &PdfA2bOptions::default())?;
        assert_eq!(a1.bytes, a2.bytes);
        assert_eq!(a1.content_sha256, a2.content_sha256);
        assert!(a1.byte_range.is_none());

        assert!(a1.bytes.starts_with(b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n"));
        assert!(a1.bytes.ends_with(b"%%EOF\n"));

        let text = String::from_utf8_lossy(&a1.bytes);
        // Must have Type3 embedded font + CharProcs + Widths + Encoding + ToUnicode, and zero Type1 Standard-14.
        assert!(text.contains("/Subtype /Type3"));
        assert!(text.contains("/CharProcs "));
        assert!(text.contains("/Widths ["));
        assert!(text.contains("/Encoding "));
        assert!(text.contains("/ToUnicode "));
        assert!(text.contains("begincmap"));
        assert!(!text.contains("/BaseFont /Helvetica"));
        assert!(!text.contains("/Subtype /Type1"));

        // Must have valid embedded sRGB ICC OutputIntent and ICCBased ColorSpace.
        assert!(text.contains("/Type /OutputIntent"));
        assert!(text.contains("/S /GTS_PDFA1"));
        assert!(text.contains("/N 3"));
        assert!(text.contains("/ICCBased "));
        assert!(a1.bytes.windows(4).any(|w| w == b"acsp"));

        // Uncompressed UTF-8 XMP Metadata and matching /Info + deterministic /ID.
        assert!(text.contains("pdfaid:part=\"2\""));
        assert!(text.contains("pdfaid:conformance=\"B\""));
        assert!(text.contains("<dc:title>"));
        assert!(text.contains("<xmp:CreatorTool>aecr-draw</xmp:CreatorTool>"));
        assert!(text.contains("<aecr:ContentSha256>"));
        assert!(text.contains("/Title (GROUND FLOOR PLAN)"));
        assert!(text.contains("/Author (J. SMITH, AIA)"));
        assert!(text.contains("/CreationDate (D:20261205000000Z)"));
        assert!(text.contains("/ID [<"));

        // Objects 1..108 without signature placeholder.
        verify_strict_xref(&a1.bytes, 108)?;
        Ok(())
    }

    #[test]
    fn pdf_a2b_signature_placeholder_preserves_byterange_sha256_after_embedding()
    -> Result<(), DrawError> {
        let sheet = sample_evaluated_sheet();
        let opts = PdfA2bOptions {
            include_signature_placeholder: true,
            signature_contents_bytes: 256,
            signer_name: Some("E. CHEN, PE".to_owned()),
            reason: Some("Permit Submission".to_owned()),
        };

        let mut artifact = to_pdf_a2b(&sheet, &opts)?;
        let br = artifact
            .byte_range
            .ok_or_else(|| DrawError::Export("expected Some(byte_range)".to_owned()))?;
        assert_eq!(br[0], 0);
        assert_eq!(br[2] + br[3], artifact.bytes.len());
        assert_eq!(br[2] - br[1], 2 + 256 * 2);

        let text = String::from_utf8_lossy(&artifact.bytes);
        assert!(text.contains("/AcroForm "));
        assert!(text.contains("/FT /Sig"));
        assert!(text.contains("/SigFlags 3"));
        assert!(text.contains("/Name (E. CHEN, PE)"));
        assert!(text.contains("/Reason (Permit Submission)"));

        // Objects 1..112 with signature placeholder.
        verify_strict_xref(&artifact.bytes, 112)?;

        let pre_hash = compute_pdf_byterange_sha256(&artifact.bytes, br)?;
        assert_eq!(pre_hash, artifact.content_sha256);

        // Embed deterministic mock DER CMS signature bytes and confirm ByteRange SHA-256 is unchanged.
        let mock_der = vec![0x30_u8, 0x82, 0x01, 0x0A, 0xAB, 0xCD, 0xEF];
        embed_signature_contents(&mut artifact.bytes, br, &mock_der)?;
        let post_hash = compute_pdf_byterange_sha256(&artifact.bytes, br)?;
        assert_eq!(post_hash, pre_hash);

        let hex_slot = std::str::from_utf8(&artifact.bytes[br[1] + 1..br[2] - 1])
            .map_err(|e| DrawError::Export(e.to_string()))?;
        assert!(hex_slot.starts_with("3082010aabcdef"));
        assert!(hex_slot[14..].bytes().all(|b| b == b'0'));

        // Oversized DER CMS payload must fail cleanly without panicking.
        let oversized = vec![0xAA_u8; 257];
        assert!(matches!(
            embed_signature_contents(&mut artifact.bytes, br, &oversized),
            Err(DrawError::Export(_))
        ));
        Ok(())
    }

    #[test]
    fn pdf_a2b_multipage_type3_fallback_with_outlines_and_signature() -> Result<(), DrawError> {
        use super::{PdfA2bBinderOptions, to_pdf_a2b_multipage};
        use crate::export_pdf::PdfOutlineNode;

        let sheet1 = sample_evaluated_sheet();
        let mut sheet2 = sample_evaluated_sheet();
        sheet2.title_block.drawing_no = "S-201".to_owned();
        sheet2.title_block.drawing_title = "STRUCTURAL FRAMING".to_owned();

        let opts = PdfA2bBinderOptions {
            title: Some("CIVIC LIBRARY PERMIT BINDER".to_owned()),
            author: Some("J. SMITH, AIA".to_owned()),
            outlines: vec![
                PdfOutlineNode {
                    title: "A - Architecture".to_owned(),
                    page_index: 0,
                    children: vec![PdfOutlineNode {
                        title: "A-101 GROUND FLOOR PLAN".to_owned(),
                        page_index: 0,
                        children: vec![],
                    }],
                },
                PdfOutlineNode {
                    title: "S - Structure".to_owned(),
                    page_index: 1,
                    children: vec![],
                },
            ],
            font_bytes: None,
            pdf_a: PdfA2bOptions {
                include_signature_placeholder: true,
                signature_contents_bytes: 128,
                signer_name: Some("E. CHEN, PE".to_owned()),
                reason: Some("Binder Seal".to_owned()),
            },
        };

        let mut artifact = to_pdf_a2b_multipage(&[sheet1, sheet2], &opts)?;
        let br = artifact
            .byte_range
            .ok_or_else(|| DrawError::Export("expected binder byte_range".to_owned()))?;
        let text = String::from_utf8_lossy(&artifact.bytes);
        assert!(text.contains("/Count 2"));
        assert!(text.contains("/Subtype /Type3"));
        assert!(text.contains("/Type /OutputIntent"));
        assert!(text.contains("pdfaid:part=\"2\""));
        assert!(text.contains("pdfaid:conformance=\"B\""));
        assert!(text.contains("/Type /Outlines"));
        assert!(text.contains("/AcroForm "));
        assert!(text.contains("/P 3 0 R"));

        // 1 Catalog + 1 Pages + 2 Page + 2 Stream + 3 ICC/Intent + 99 Type3 + 2 XMP/Info + 4 Outlines + 4 Sig = 118
        verify_strict_xref(&artifact.bytes, 118)?;

        let pre = compute_pdf_byterange_sha256(&artifact.bytes, br)?;
        assert_eq!(pre, artifact.content_sha256);
        embed_signature_contents(&mut artifact.bytes, br, &[0x30, 0x06, 0x02, 0x01, 0x01])?;
        assert_eq!(compute_pdf_byterange_sha256(&artifact.bytes, br)?, pre);
        Ok(())
    }

    #[cfg(feature = "pdf-unicode")]
    #[test]
    fn pdf_a2b_multipage_embeds_unicode_type0_font_and_valid_xref() -> Result<(), DrawError> {
        use super::{PdfA2bBinderOptions, to_pdf_a2b_multipage};
        use crate::export_pdf::PdfOutlineNode;
        use crate::pdf_unicode::test_font::build_test_ttf;

        let mut sheet1 = sample_evaluated_sheet();
        sheet1.primitives.push(SheetPrimitive::Text {
            pos: [50.0, 120.0],
            height_mm: 3.5,
            content: "意匠図 1階平面図".to_owned(),
            layer: DrawingLayer::AnnoText,
            align: TextAlign::Left,
        });
        let mut sheet2 = sample_evaluated_sheet();
        sheet2.title_block.drawing_no = "S-101".to_owned();
        sheet2.primitives.push(SheetPrimitive::Text {
            pos: [50.0, 120.0],
            height_mm: 3.5,
            content: "構造図 基礎伏図".to_owned(),
            layer: DrawingLayer::AnnoText,
            align: TextAlign::Left,
        });

        let mut all_chars = Vec::new();
        for s in [&sheet1, &sheet2] {
            for p in &s.primitives {
                if let SheetPrimitive::Text { content, .. } = p {
                    all_chars.extend(content.chars());
                }
            }
        }
        let font = build_test_ttf(&all_chars);

        let opts = PdfA2bBinderOptions {
            title: Some("設計図書バインダー".to_owned()),
            author: Some("設計者".to_owned()),
            outlines: vec![PdfOutlineNode {
                title: "意匠図".to_owned(),
                page_index: 0,
                children: vec![],
            }],
            font_bytes: Some(font),
            pdf_a: PdfA2bOptions::default(),
        };

        let a1 = to_pdf_a2b_multipage(&[sheet1.clone(), sheet2.clone()], &opts)?;
        let a2 = to_pdf_a2b_multipage(&[sheet1, sheet2], &opts)?;
        assert_eq!(a1.bytes, a2.bytes);
        assert_eq!(a1.content_sha256, a2.content_sha256);

        let text = String::from_utf8_lossy(&a1.bytes);
        assert!(text.contains("/Subtype /Type0"));
        assert!(text.contains("/Subtype /CIDFontType2"));
        assert!(text.contains("/CIDToGIDMap /Identity"));
        assert!(!text.contains("/Subtype /Type3"));
        assert!(text.contains("/Type /OutputIntent"));
        assert!(text.contains("pdfaid:part=\"2\""));
        assert!(text.contains("/Title <FEFF"));

        // 1 Catalog + 1 Pages + 2 Page + 2 Stream + 3 ICC/Intent + 5 Type0 + 2 XMP/Info + 2 Outlines = 18
        verify_strict_xref(&a1.bytes, 18)?;
        Ok(())
    }
}
