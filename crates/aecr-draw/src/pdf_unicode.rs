//! TrueType/OpenType Unicode font subsetting and PDF Type0 `CIDFontType2` emission.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use aecr_pig::Sha256Hasher;
use subsetter::GlyphRemapper;
use ttf_parser::{Face, GlyphId, name_id};

use crate::error::DrawError;
pub use crate::export_pdf::encode_pdf_text_string;
use crate::paper::SheetPrimitive;
use crate::sheet::EvaluatedSheet;

/// Number of PDF indirect objects emitted by [`SubsetFontPlan::write_type0_font_objects`].
pub const TYPE0_OBJECT_COUNT: usize = 5;

/// Deterministic TrueType/OpenType subset plan for embedding Unicode/CJK text as a PDF Type0
/// `CIDFontType2` font with `/CIDToGIDMap /Identity` and `/ToUnicode` CMap.
#[derive(Debug, Clone, PartialEq)]
pub struct SubsetFontPlan {
    base_font: String,
    subset_bytes: Vec<u8>,
    char_to_cid: BTreeMap<char, u16>,
    cid_to_char: BTreeMap<u16, char>,
    cid_widths: BTreeMap<u16, u16>,
    default_width: u16,
    ascent: i32,
    descent: i32,
    cap_height: i32,
    italic_angle: f32,
    bbox: [i32; 4],
}

impl SubsetFontPlan {
    /// Collects all distinct characters from text primitives across `sheets` and builds a
    /// deterministic subset plan from TrueType/OpenType `font_bytes`.
    pub fn from_sheets(font_bytes: &[u8], sheets: &[EvaluatedSheet]) -> Result<Self, DrawError> {
        let mut chars = BTreeSet::new();
        for sheet in sheets {
            for prim in &sheet.primitives {
                if let SheetPrimitive::Text { content, .. } = prim {
                    chars.extend(content.chars());
                }
            }
        }
        Self::from_chars(font_bytes, chars)
    }

    /// Parses `font_bytes` with `ttf_parser`, remaps and subsets all glyphs needed for `chars`
    /// via `subsetter`, and computes exact 1000-unit PDF glyph advance widths.
    pub fn from_chars(
        font_bytes: &[u8],
        chars: impl IntoIterator<Item = char>,
    ) -> Result<Self, DrawError> {
        let face = Face::parse(font_bytes, 0).map_err(|err| {
            DrawError::Export(format!("failed to parse TrueType/OpenType font: {err}"))
        })?;

        let units_per_em = face.units_per_em();
        if units_per_em == 0 {
            return Err(DrawError::Export(
                "TrueType/OpenType font has invalid units_per_em == 0".to_owned(),
            ));
        }
        let scale = 1000.0 / f64::from(units_per_em);

        let distinct_chars: BTreeSet<char> = chars.into_iter().collect();

        let mut remapper = GlyphRemapper::new();
        let _ = remapper.remap(0);

        let mut orig_gids = BTreeSet::new();
        orig_gids.insert(0_u16);
        for &ch in &distinct_chars {
            let orig_gid = face.glyph_index(ch).map_or(0, |gid| gid.0);
            let _ = remapper.remap(orig_gid);
            orig_gids.insert(orig_gid);
        }

        let subset_bytes = subsetter::subset(font_bytes, 0, &remapper).map_err(|err| {
            DrawError::Export(format!("failed to subset TrueType/OpenType font: {err:?}"))
        })?;

        let mut char_to_cid = BTreeMap::new();
        let mut cid_to_char = BTreeMap::new();
        for &ch in &distinct_chars {
            let orig_gid = face.glyph_index(ch).map_or(0, |gid| gid.0);
            let cid = remapper.get(orig_gid).unwrap_or(0);
            char_to_cid.insert(ch, cid);
            if cid != 0 {
                cid_to_char.entry(cid).or_insert(ch);
            }
        }

        let mut cid_widths = BTreeMap::new();
        for orig_gid in orig_gids {
            let cid = remapper.get(orig_gid).unwrap_or(0);
            let adv = face
                .glyph_hor_advance(GlyphId(orig_gid))
                .unwrap_or(units_per_em / 2);
            let scaled = (f64::from(adv) * scale).round().clamp(0.0, 65_535.0) as u16;
            cid_widths.insert(cid, scaled);
        }

        let default_width = cid_widths.get(&0).copied().unwrap_or(500);
        let ascent = (f64::from(face.ascender()) * scale).round() as i32;
        let descent = (f64::from(face.descender()) * scale).round() as i32;
        let cap_height = face
            .capital_height()
            .map_or(ascent, |v| (f64::from(v) * scale).round() as i32);
        let italic_angle = face.italic_angle();
        let rect = face.global_bounding_box();
        let bbox = [
            (f64::from(rect.x_min) * scale).round() as i32,
            (f64::from(rect.y_min) * scale).round() as i32,
            (f64::from(rect.x_max) * scale).round() as i32,
            (f64::from(rect.y_max) * scale).round() as i32,
        ];

        let base_font = build_subset_base_font(&face, &subset_bytes);

        Ok(Self {
            base_font,
            subset_bytes,
            char_to_cid,
            cid_to_char,
            cid_widths,
            default_width,
            ascent,
            descent,
            cap_height,
            italic_angle,
            bbox,
        })
    }

    /// Returns the subsetted TrueType/OpenType font bytes embedded in `/FontFile2`.
    #[must_use]
    pub fn subset_bytes(&self) -> &[u8] {
        &self.subset_bytes
    }

    /// Returns the deterministic 6-letter subset-tagged PostScript font name (`TAG+Name`).
    #[must_use]
    pub fn subset_base_font(&self) -> &str {
        &self.base_font
    }

    /// Returns the remapped CID (equal to subset GID under `/CIDToGIDMap /Identity`) for `ch`.
    #[must_use]
    pub fn cid_for_char(&self, ch: char) -> u16 {
        self.char_to_cid.get(&ch).copied().unwrap_or(0)
    }

    /// Encodes `text` as a PDF CID hexadecimal string operand `<XXXXYYYY...>` for `/Identity-H`.
    #[must_use]
    pub fn encode_cid_hex(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.chars().count() * 4 + 2);
        out.push('<');
        for ch in text.chars() {
            let cid = self.cid_for_char(ch);
            let _ = write!(out, "{cid:04X}");
        }
        out.push('>');
        out
    }

    /// Computes exact horizontal advance width in PDF points for `text` at `font_size_pt`.
    #[must_use]
    pub fn text_width_pt(&self, text: &str, font_size_pt: f64) -> f64 {
        let total_units: u64 = text
            .chars()
            .map(|ch| {
                let cid = self.cid_for_char(ch);
                u64::from(
                    self.cid_widths
                        .get(&cid)
                        .copied()
                        .unwrap_or(self.default_width),
                )
            })
            .sum();
        (total_units as f64) * 0.001 * font_size_pt
    }

    /// Builds the PDF `/W [...]` width array body for the descendant `CIDFontType2` dictionary.
    #[must_use]
    pub fn build_widths_array(&self) -> String {
        let mut out = String::new();
        let mut run_start: Option<u16> = None;
        let mut run_prev: u16 = 0;
        let mut run_widths: Vec<u16> = Vec::new();

        for (&cid, &width) in &self.cid_widths {
            if let Some(start) = run_start {
                if cid == run_prev.saturating_add(1) {
                    run_widths.push(width);
                    run_prev = cid;
                } else {
                    flush_width_run(&mut out, start, &run_widths);
                    run_start = Some(cid);
                    run_prev = cid;
                    run_widths.clear();
                    run_widths.push(width);
                }
            } else {
                run_start = Some(cid);
                run_prev = cid;
                run_widths.push(width);
            }
        }
        if let Some(start) = run_start {
            flush_width_run(&mut out, start, &run_widths);
        }
        out
    }

    /// Builds a PDF `/ToUnicode` CMap stream mapping every subset CID back to UTF-16BE
    /// (including UTF-16 surrogate pairs for non-BMP Unicode scalars).
    pub fn build_tounicode_cmap(&self) -> Result<String, DrawError> {
        let mut cmap = String::with_capacity(512 + self.cid_to_char.len() * 20);
        cmap.push_str(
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
<0000> <FFFF>\n\
endcodespacerange\n",
        );

        let entries: Vec<(u16, char)> = self
            .cid_to_char
            .iter()
            .map(|(&cid, &ch)| (cid, ch))
            .collect();
        for chunk in entries.chunks(100) {
            writeln!(cmap, "{} beginbfchar", chunk.len())
                .map_err(|e| DrawError::Export(e.to_string()))?;
            let mut utf16 = [0_u16; 2];
            for &(cid, ch) in chunk {
                let encoded = ch.encode_utf16(&mut utf16);
                write!(cmap, "<{cid:04X}> <").map_err(|e| DrawError::Export(e.to_string()))?;
                for unit in encoded.iter() {
                    write!(cmap, "{unit:04X}").map_err(|e| DrawError::Export(e.to_string()))?;
                }
                cmap.push_str(">\n");
            }
            cmap.push_str("endbfchar\n");
        }

        cmap.push_str(
            "endcmap\n\
CMapName currentdict /CMap defineresource pop\n\
end\n\
end\n",
        );
        Ok(cmap)
    }

    /// Emits [`TYPE0_OBJECT_COUNT`] consecutive PDF indirect objects starting at `first_obj_id`:
    /// Type0 font, descendant `CIDFontType2` with `/CIDToGIDMap /Identity`, `/FontDescriptor`,
    /// `/FontFile2` subset stream, and `/ToUnicode` CMap stream.
    ///
    /// Returns the Type0 font object ID (`first_obj_id`).
    pub fn write_type0_font_objects(
        &self,
        out: &mut Vec<u8>,
        offsets: &mut Vec<usize>,
        first_obj_id: usize,
    ) -> Result<usize, DrawError> {
        use std::io::Write as _;

        let obj_type0 = first_obj_id;
        let obj_cidfont = first_obj_id + 1;
        let obj_descriptor = first_obj_id + 2;
        let obj_fontfile2 = first_obj_id + 3;
        let obj_tounicode = first_obj_id + 4;

        let widths = self.build_widths_array();
        let tounicode = self.build_tounicode_cmap()?;

        // 1. Type0 composite font dictionary
        offsets.push(out.len());
        writeln!(
            out,
            "{obj_type0} 0 obj\n<< /Type /Font /Subtype /Type0 /BaseFont /{} /Encoding /Identity-H /DescendantFonts [{obj_cidfont} 0 R] /ToUnicode {obj_tounicode} 0 R >>\nendobj",
            self.base_font
        )
        .map_err(io_export_err)?;

        // 2. CIDFontType2 dictionary
        offsets.push(out.len());
        writeln!(
            out,
            "{obj_cidfont} 0 obj\n<< /Type /Font /Subtype /CIDFontType2 /BaseFont /{} /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /FontDescriptor {obj_descriptor} 0 R /DW {} /W [{widths}] /CIDToGIDMap /Identity >>\nendobj",
            self.base_font, self.default_width
        )
        .map_err(io_export_err)?;

        // 3. FontDescriptor dictionary
        offsets.push(out.len());
        let italic_int = self.italic_angle.round() as i32;
        writeln!(
            out,
            "{obj_descriptor} 0 obj\n<< /Type /FontDescriptor /FontName /{} /Flags 32 /FontBBox [{} {} {} {}] /ItalicAngle {italic_int} /Ascent {} /Descent {} /CapHeight {} /StemV 80 /FontFile2 {obj_fontfile2} 0 R >>\nendobj",
            self.base_font,
            self.bbox[0],
            self.bbox[1],
            self.bbox[2],
            self.bbox[3],
            self.ascent,
            self.descent,
            self.cap_height
        )
        .map_err(io_export_err)?;

        // 4. Embedded subset TrueType font stream (/FontFile2)
        offsets.push(out.len());
        writeln!(
            out,
            "{obj_fontfile2} 0 obj\n<< /Length {} /Length1 {} >>\nstream",
            self.subset_bytes.len(),
            self.subset_bytes.len()
        )
        .map_err(io_export_err)?;
        out.extend_from_slice(&self.subset_bytes);
        out.extend_from_slice(b"\nendstream\nendobj\n");

        // 5. ToUnicode CMap stream
        offsets.push(out.len());
        writeln!(
            out,
            "{obj_tounicode} 0 obj\n<< /Length {} >>\nstream",
            tounicode.len()
        )
        .map_err(io_export_err)?;
        out.extend_from_slice(tounicode.as_bytes());
        out.extend_from_slice(b"\nendstream\nendobj\n");

        Ok(obj_type0)
    }
}

fn flush_width_run(out: &mut String, start_cid: u16, widths: &[u16]) {
    if !out.is_empty() {
        out.push(' ');
    }
    let _ = write!(out, "{start_cid} [");
    for (idx, &w) in widths.iter().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        let _ = write!(out, "{w}");
    }
    out.push(']');
}

fn build_subset_base_font(face: &Face<'_>, subset_bytes: &[u8]) -> String {
    let digest = Sha256Hasher::digest(subset_bytes);
    let mut tag = String::with_capacity(6);
    for &b in &digest.as_bytes()[..6] {
        tag.push(char::from(b'A' + (b % 26)));
    }

    let raw_ps = face
        .names()
        .into_iter()
        .find(|n| n.name_id == name_id::POST_SCRIPT_NAME)
        .and_then(|n| n.to_string())
        .unwrap_or_else(|| "AECRUnicode".to_owned());

    let sanitized: String = raw_ps
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '-' || *ch == '_')
        .collect();
    let name = if sanitized.is_empty() {
        "AECRUnicode"
    } else {
        sanitized.as_str()
    };

    format!("{tag}+{name}")
}

fn io_export_err(err: std::io::Error) -> DrawError {
    DrawError::Export(err.to_string())
}

#[cfg(test)]
pub(crate) mod test_font {
    use std::collections::BTreeSet;

    /// Builds a minimal spec-compliant in-memory TrueType (SFNT) font covering `.notdef`
    /// plus every character in `chars` (ASCII, Latin, CJK, and supplementary Unicode planes).
    pub(crate) fn build_test_ttf(chars: &[char]) -> Vec<u8> {
        let sorted: Vec<char> = chars
            .iter()
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let num_glyphs = 1 + sorted.len();

        // Build glyf, loca (format 1: 32-bit offsets), and hmtx.
        let mut glyf = Vec::new();
        let mut loca = Vec::with_capacity((num_glyphs + 1) * 4);
        let mut hmtx = Vec::with_capacity(num_glyphs * 4);

        // GID 0: .notdef rectangle
        loca.extend_from_slice(&(glyf.len() as u32).to_be_bytes());
        push_simple_rect_glyph(&mut glyf);
        hmtx.extend_from_slice(&600_u16.to_be_bytes());
        hmtx.extend_from_slice(&50_i16.to_be_bytes());

        // GID 1..=N: one glyph per requested Unicode scalar
        for &ch in &sorted {
            loca.extend_from_slice(&(glyf.len() as u32).to_be_bytes());
            if ch != ' ' {
                push_simple_rect_glyph(&mut glyf);
            }
            let adv = if ch == ' ' {
                300_u16
            } else {
                500_u16 + (((ch as u32) % 5) as u16) * 50
            };
            let lsb: i16 = if ch == ' ' { 0 } else { 50 };
            hmtx.extend_from_slice(&adv.to_be_bytes());
            hmtx.extend_from_slice(&lsb.to_be_bytes());
        }
        loca.extend_from_slice(&(glyf.len() as u32).to_be_bytes());

        // cmap table: Windows Unicode full repertoire (platform 3, encoding 10, format 12)
        let mut cmap = Vec::with_capacity(12 + 16 + sorted.len() * 12);
        cmap.extend_from_slice(&0_u16.to_be_bytes()); // version
        cmap.extend_from_slice(&1_u16.to_be_bytes()); // numTables
        cmap.extend_from_slice(&3_u16.to_be_bytes()); // platformID = Windows
        cmap.extend_from_slice(&10_u16.to_be_bytes()); // encodingID = Unicode full
        cmap.extend_from_slice(&12_u32.to_be_bytes()); // subtable offset
        // Format 12 subtable
        let fmt12_len = (16 + sorted.len() * 12) as u32;
        cmap.extend_from_slice(&12_u16.to_be_bytes()); // format
        cmap.extend_from_slice(&0_u16.to_be_bytes()); // reserved
        cmap.extend_from_slice(&fmt12_len.to_be_bytes());
        cmap.extend_from_slice(&0_u32.to_be_bytes()); // language
        cmap.extend_from_slice(&(sorted.len() as u32).to_be_bytes()); // numGroups
        for (idx, &ch) in sorted.iter().enumerate() {
            let cp = ch as u32;
            let gid = (idx + 1) as u32;
            cmap.extend_from_slice(&cp.to_be_bytes()); // startCharCode
            cmap.extend_from_slice(&cp.to_be_bytes()); // endCharCode
            cmap.extend_from_slice(&gid.to_be_bytes()); // startGlyphID
        }

        // head table (54 bytes)
        let mut head = Vec::with_capacity(54);
        head.extend_from_slice(&1_u16.to_be_bytes()); // majorVersion
        head.extend_from_slice(&0_u16.to_be_bytes()); // minorVersion
        head.extend_from_slice(&0x0001_0000_u32.to_be_bytes()); // fontRevision
        head.extend_from_slice(&0_u32.to_be_bytes()); // checkSumAdjustment (patched later)
        head.extend_from_slice(&0x5F0F_3CF5_u32.to_be_bytes()); // magicNumber
        head.extend_from_slice(&0x000B_u16.to_be_bytes()); // flags
        head.extend_from_slice(&1000_u16.to_be_bytes()); // unitsPerEm
        head.extend_from_slice(&0_i64.to_be_bytes()); // created
        head.extend_from_slice(&0_i64.to_be_bytes()); // modified
        head.extend_from_slice(&0_i16.to_be_bytes()); // xMin
        head.extend_from_slice(&(-200_i16).to_be_bytes()); // yMin
        head.extend_from_slice(&700_i16.to_be_bytes()); // xMax
        head.extend_from_slice(&800_i16.to_be_bytes()); // yMax
        head.extend_from_slice(&0_u16.to_be_bytes()); // macStyle
        head.extend_from_slice(&8_u16.to_be_bytes()); // lowestRecPPEM
        head.extend_from_slice(&2_i16.to_be_bytes()); // fontDirectionHint
        head.extend_from_slice(&1_i16.to_be_bytes()); // indexToLocFormat = 1 (32-bit)
        head.extend_from_slice(&0_i16.to_be_bytes()); // glyphDataFormat

        // hhea table (36 bytes)
        let mut hhea = Vec::with_capacity(36);
        hhea.extend_from_slice(&1_u16.to_be_bytes()); // majorVersion
        hhea.extend_from_slice(&0_u16.to_be_bytes()); // minorVersion
        hhea.extend_from_slice(&800_i16.to_be_bytes()); // ascender
        hhea.extend_from_slice(&(-200_i16).to_be_bytes()); // descender
        hhea.extend_from_slice(&0_i16.to_be_bytes()); // lineGap
        hhea.extend_from_slice(&700_u16.to_be_bytes()); // advanceWidthMax
        hhea.extend_from_slice(&0_i16.to_be_bytes()); // minLeftSideBearing
        hhea.extend_from_slice(&0_i16.to_be_bytes()); // minRightSideBearing
        hhea.extend_from_slice(&600_i16.to_be_bytes()); // xMaxExtent
        hhea.extend_from_slice(&1_i16.to_be_bytes()); // caretSlopeRise
        hhea.extend_from_slice(&0_i16.to_be_bytes()); // caretSlopeRun
        hhea.extend_from_slice(&0_i16.to_be_bytes()); // caretOffset
        hhea.extend_from_slice(&[0_u8; 8]); // reserved
        hhea.extend_from_slice(&0_i16.to_be_bytes()); // metricDataFormat
        hhea.extend_from_slice(&(num_glyphs as u16).to_be_bytes()); // numberOfHMetrics

        // maxp table (32 bytes, version 1.0)
        let mut maxp = Vec::with_capacity(32);
        maxp.extend_from_slice(&0x0001_0000_u32.to_be_bytes()); // version 1.0
        maxp.extend_from_slice(&(num_glyphs as u16).to_be_bytes()); // numGlyphs
        maxp.extend_from_slice(&4_u16.to_be_bytes()); // maxPoints
        maxp.extend_from_slice(&1_u16.to_be_bytes()); // maxContours
        maxp.extend_from_slice(&0_u16.to_be_bytes()); // maxCompositePoints
        maxp.extend_from_slice(&0_u16.to_be_bytes()); // maxCompositeContours
        maxp.extend_from_slice(&2_u16.to_be_bytes()); // maxZones
        maxp.extend_from_slice(&0_u16.to_be_bytes()); // maxTwilightPoints
        maxp.extend_from_slice(&0_u16.to_be_bytes()); // maxStorage
        maxp.extend_from_slice(&0_u16.to_be_bytes()); // maxFunctionDefs
        maxp.extend_from_slice(&0_u16.to_be_bytes()); // maxInstructionDefs
        maxp.extend_from_slice(&0_u16.to_be_bytes()); // maxStackElements
        maxp.extend_from_slice(&0_u16.to_be_bytes()); // maxSizeOfInstructions
        maxp.extend_from_slice(&0_u16.to_be_bytes()); // maxComponentElements
        maxp.extend_from_slice(&0_u16.to_be_bytes()); // maxComponentDepth

        // name table with PostScript name (nameID 6)
        let ps_name_utf16: Vec<u8> = "AECRTestSans"
            .encode_utf16()
            .flat_map(u16::to_be_bytes)
            .collect();
        let mut name = Vec::with_capacity(18 + ps_name_utf16.len());
        name.extend_from_slice(&0_u16.to_be_bytes()); // format
        name.extend_from_slice(&1_u16.to_be_bytes()); // count
        name.extend_from_slice(&18_u16.to_be_bytes()); // stringOffset
        name.extend_from_slice(&3_u16.to_be_bytes()); // platformID = Windows
        name.extend_from_slice(&1_u16.to_be_bytes()); // encodingID = Unicode BMP
        name.extend_from_slice(&0x0409_u16.to_be_bytes()); // languageID = en-US
        name.extend_from_slice(&6_u16.to_be_bytes()); // nameID = PostScript name
        name.extend_from_slice(&(ps_name_utf16.len() as u16).to_be_bytes());
        name.extend_from_slice(&0_u16.to_be_bytes()); // offset
        name.extend_from_slice(&ps_name_utf16);

        // post table (32 bytes, format 3.0)
        let mut post = Vec::with_capacity(32);
        post.extend_from_slice(&0x0003_0000_u32.to_be_bytes()); // format 3.0
        post.extend_from_slice(&0_i32.to_be_bytes()); // italicAngle
        post.extend_from_slice(&(-100_i16).to_be_bytes()); // underlinePosition
        post.extend_from_slice(&50_i16.to_be_bytes()); // underlineThickness
        post.extend_from_slice(&0_u32.to_be_bytes()); // isFixedPitch
        post.extend_from_slice(&[0_u8; 16]); // memory usage fields

        // Assemble SFNT tables sorted ascending by 4-byte tag.
        let tables: [([u8; 4], Vec<u8>); 9] = [
            (*b"cmap", cmap),
            (*b"glyf", glyf),
            (*b"head", head),
            (*b"hhea", hhea),
            (*b"hmtx", hmtx),
            (*b"loca", loca),
            (*b"maxp", maxp),
            (*b"name", name),
            (*b"post", post),
        ];

        let num_tables = tables.len() as u16;
        let max_pow2 = 1_u16 << (15 - num_tables.leading_zeros());
        let search_range = max_pow2 * 16;
        let entry_selector = max_pow2.trailing_zeros() as u16;
        let range_shift = num_tables * 16 - search_range;

        let mut font = Vec::new();
        font.extend_from_slice(&0x0001_0000_u32.to_be_bytes()); // TrueType sfntVersion
        font.extend_from_slice(&num_tables.to_be_bytes());
        font.extend_from_slice(&search_range.to_be_bytes());
        font.extend_from_slice(&entry_selector.to_be_bytes());
        font.extend_from_slice(&range_shift.to_be_bytes());

        let mut data_offset = 12 + tables.len() * 16;
        let mut head_offset = 0_usize;
        for (tag, data) in &tables {
            if tag == b"head" {
                head_offset = data_offset;
            }
            let checksum = sfnt_checksum(data);
            font.extend_from_slice(tag);
            font.extend_from_slice(&checksum.to_be_bytes());
            font.extend_from_slice(&(data_offset as u32).to_be_bytes());
            font.extend_from_slice(&(data.len() as u32).to_be_bytes());
            data_offset += (data.len() + 3) & !3;
        }

        for (_, data) in &tables {
            font.extend_from_slice(data);
            while !font.len().is_multiple_of(4) {
                font.push(0);
            }
        }

        let whole_checksum = sfnt_checksum(&font);
        let adjustment = 0xB1B0_AFBA_u32.wrapping_sub(whole_checksum);
        if let Some(slot) = font.get_mut(head_offset + 8..head_offset + 12) {
            slot.copy_from_slice(&adjustment.to_be_bytes());
        }
        font
    }

    fn push_simple_rect_glyph(glyf: &mut Vec<u8>) {
        glyf.extend_from_slice(&1_i16.to_be_bytes()); // numberOfContours
        glyf.extend_from_slice(&50_i16.to_be_bytes()); // xMin
        glyf.extend_from_slice(&0_i16.to_be_bytes()); // yMin
        glyf.extend_from_slice(&450_i16.to_be_bytes()); // xMax
        glyf.extend_from_slice(&700_i16.to_be_bytes()); // yMax
        glyf.extend_from_slice(&3_u16.to_be_bytes()); // endPtsOfContours[0]
        glyf.extend_from_slice(&0_u16.to_be_bytes()); // instructionLength
        glyf.extend_from_slice(&[0x01, 0x01, 0x01, 0x01]); // 4 on-curve 16-bit delta points
        // x deltas: 50, +400, 0, -400
        for dx in [50_i16, 400, 0, -400] {
            glyf.extend_from_slice(&dx.to_be_bytes());
        }
        // y deltas: 0, 0, +700, 0
        for dy in [0_i16, 0, 700, 0] {
            glyf.extend_from_slice(&dy.to_be_bytes());
        }
        while !glyf.len().is_multiple_of(4) {
            glyf.push(0);
        }
    }

    fn sfnt_checksum(data: &[u8]) -> u32 {
        let mut sum = 0_u32;
        for chunk in data.chunks(4) {
            let mut buf = [0_u8; 4];
            buf[..chunk.len()].copy_from_slice(chunk);
            sum = sum.wrapping_add(u32::from_be_bytes(buf));
        }
        sum
    }
}

#[cfg(test)]
mod tests {
    use super::test_font::build_test_ttf;
    use super::{SubsetFontPlan, TYPE0_OBJECT_COUNT, encode_pdf_text_string};
    use crate::error::DrawError;

    #[test]
    fn subset_font_plan_handles_latin_cjk_and_surrogates() -> Result<(), DrawError> {
        let sample = "Plan 建築図面 \u{1F3D7}";
        let font_bytes = build_test_ttf(&sample.chars().collect::<Vec<_>>());
        let plan = SubsetFontPlan::from_chars(&font_bytes, sample.chars())?;

        assert!(!plan.subset_bytes().is_empty());
        assert!(plan.subset_base_font().ends_with("+AECRTestSans"));
        assert_eq!(plan.subset_base_font().len(), 6 + 1 + "AECRTestSans".len());

        let hex = plan.encode_cid_hex("建\u{1F3D7}");
        assert!(hex.starts_with('<') && hex.ends_with('>'));
        assert_eq!(hex.len(), 2 + 8);

        let width_pt = plan.text_width_pt("Plan", 10.0);
        assert!(width_pt > 15.0 && width_pt < 35.0);

        let cmap = plan.build_tounicode_cmap()?;
        assert!(cmap.contains("begincodespacerange\n<0000> <FFFF>\nendcodespacerange"));
        // CJK U+5EFA ('建') and UTF-16BE surrogate pair for U+1F3D7 ('🏗' -> D83C DFD7)
        assert!(cmap.contains("<5EFA>"));
        assert!(cmap.contains("<D83CDFD7>"));

        let mut out = Vec::new();
        let mut offsets = Vec::new();
        let font_id = plan.write_type0_font_objects(&mut out, &mut offsets, 10)?;
        assert_eq!(font_id, 10);
        assert_eq!(offsets.len(), TYPE0_OBJECT_COUNT);
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("/Subtype /Type0"));
        assert!(text.contains("/Subtype /CIDFontType2"));
        assert!(text.contains("/CIDToGIDMap /Identity"));
        assert!(text.contains("/FontFile2 13 0 R"));
        assert!(text.contains("/ToUnicode 14 0 R"));
        Ok(())
    }

    #[test]
    fn encode_pdf_text_string_switches_between_ascii_and_utf16be_bom() {
        assert_eq!(encode_pdf_text_string("A-101 (Plan)"), "(A-101 \\(Plan\\))");
        let cjk = encode_pdf_text_string("建築");
        assert_eq!(cjk, "<FEFF5EFA7BC9>");
        let emoji = encode_pdf_text_string("\u{1F3D7}");
        assert_eq!(emoji, "<FEFFD83CDFD7>");
    }
}
