//! Pure-Rust ASTM E57 (E2807) 1024-byte paged binary reader and XML metadata parser.
//!
//! Decodes the 48-byte `ASTM-E57` header, strips 4-byte CRC-32C (Castagnoli) trailers from
//! `page_size` (default 1024-byte) physical pages, parses `<data3D>` XML bounds and point-record
//! prototypes, and streams [`PointSample`] chunks from `CompressedVector` data packets without
//! loading the entire file into memory.

use std::collections::VecDeque;
use std::io::{BufReader, Read, Seek, SeekFrom};

use serde::{Deserialize, Serialize};

use crate::error::CivilError;
use crate::octree::PointSample;
use crate::xml::{XmlNode, local_name, parse_xml_document};

/// Standard ASTM E57 binary file magic header bytes (`"ASTM-E57"`).
pub const E57_FILE_SIGNATURE: &[u8; 8] = b"ASTM-E57";
/// Default ASTM E57 physical page size in bytes (`1020` payload + `4` CRC-32C).
pub const E57_DEFAULT_PAGE_SIZE: u64 = 1024;
/// Fixed size of the ASTM E57 binary file header in bytes.
pub const E57_HEADER_SIZE: usize = 48;

const E57_CRC_SIZE: usize = 4;
const E57_MIN_PAGE_SIZE: u64 = 8;
const E57_MAX_PAGE_SIZE: u64 = 1 << 20;
const E57_COMPRESSED_VECTOR_SECTION_ID: u8 = 1;
const E57_COMPRESSED_VECTOR_HEADER_LEN: usize = 32;
const E57_INDEX_PACKET: u8 = 0;
const E57_DATA_PACKET: u8 = 1;
const E57_EMPTY_PACKET: u8 = 2;

/// Parsed 48-byte ASTM E57 binary file header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct E57Header {
    /// ASTM E57 specification major version (typically `1`).
    pub major_version: u32,
    /// ASTM E57 specification minor version (typically `0`).
    pub minor_version: u32,
    /// Total physical byte length of the E57 file on disk.
    pub file_physical_length: u64,
    /// Physical byte offset of the XML metadata section.
    pub xml_physical_offset: u64,
    /// Logical byte length of the XML metadata section (excluding page CRC trailers).
    pub xml_logical_length: u64,
    /// Physical page size in bytes (conventionally `1024` bytes = `1020` payload + `4` CRC).
    pub page_size: u64,
}

/// Supported ASTM E57 point prototype field numeric encodings.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum E57FieldKind {
    /// IEEE 754 `f64` double-precision floating-point value.
    FloatDouble,
    /// IEEE 754 `f32` single-precision floating-point value.
    FloatSingle,
    /// Signed/offset integer bounded by `[minimum, maximum]`.
    Integer {
        /// Inclusive lower bound (`minimum` attribute).
        minimum: i64,
        /// Inclusive upper bound (`maximum` attribute).
        maximum: i64,
    },
    /// Scaled integer `raw * scale + offset` bounded by `[minimum, maximum]`.
    ScaledInteger {
        /// Inclusive raw lower bound (`minimum` attribute).
        minimum: i64,
        /// Inclusive raw upper bound (`maximum` attribute).
        maximum: i64,
        /// Multiplicative scale factor.
        scale: f64,
        /// Additive offset in world/physical units.
        offset: f64,
    },
}

/// Single field entry within a `<data3D>` `<points><prototype>` structure.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct E57PointField {
    /// Prototype field name (e.g. `cartesianX`, `intensity`, `colorRed`).
    pub name: String,
    /// Value encoding and range parameters.
    pub kind: E57FieldKind,
    /// Whether `bitPackCodec` is declared for this field in `<codecs>`.
    pub bit_packed: bool,
}

/// Parsed metadata for a single `<data3D>` scan block inside an E57 XML directory.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct E57Data3DMetadata {
    /// Optional scan display name from `<name>`.
    pub name: Option<String>,
    /// Optional scan GUID from `<guid>`.
    pub guid: Option<String>,
    /// Optional Cartesian minimum bounds `[x_min, y_min, z_min]` in meters.
    pub bounds_min_m: Option<[f64; 3]>,
    /// Optional Cartesian maximum bounds `[x_max, y_max, z_max]` in meters.
    pub bounds_max_m: Option<[f64; 3]>,
    /// Total number of point records declared in `<points recordCount="...">`.
    pub point_count: u64,
    /// Physical file byte offset of the `CompressedVector` section header.
    pub points_file_offset: u64,
    /// Ordered list of point record prototype fields.
    pub prototype_fields: Vec<E57PointField>,
}

/// Top-level ASTM E57 XML directory metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct E57Metadata {
    /// Optional `<formatName>` declaration string.
    pub format_name: Option<String>,
    /// Optional root file `<guid>` string.
    pub guid: Option<String>,
    /// All `<data3D>` scan descriptors parsed from `<data3D><vectorChild>`.
    pub data3d: Vec<E57Data3DMetadata>,
}

impl E57Metadata {
    /// Returns the sum of `point_count` across all `<data3D>` scans.
    #[must_use]
    pub fn total_point_count(&self) -> u64 {
        self.data3d.iter().map(|s| s.point_count).sum()
    }
}

/// Computes the Castagnoli CRC-32C checksum over `data` (polynomial `0x82F63B78` reflected).
#[must_use]
pub fn compute_e57_crc32c(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0x82F6_3B78 & mask);
        }
    }
    !crc
}

/// Verifies the trailing 4-byte big-endian CRC-32C checksum of one physical E57 page.
pub fn verify_e57_page_crc(page: &[u8]) -> Result<(), CivilError> {
    if page.len() < E57_MIN_PAGE_SIZE as usize {
        return Err(CivilError::InvalidE57(format!(
            "E57 page length {} is smaller than minimum {E57_MIN_PAGE_SIZE}",
            page.len()
        )));
    }
    let payload_len = page.len() - E57_CRC_SIZE;
    let expected = compute_e57_crc32c(&page[..payload_len]);
    let actual = u32::from_be_bytes([
        page[payload_len],
        page[payload_len + 1],
        page[payload_len + 2],
        page[payload_len + 3],
    ]);
    if actual != expected {
        return Err(CivilError::InvalidE57(format!(
            "E57 page CRC-32C mismatch: expected 0x{expected:08X}, got 0x{actual:08X}"
        )));
    }
    Ok(())
}

/// Reads and validates the 48-byte ASTM E57 binary header from `reader`.
pub fn read_e57_header<R: Read>(mut reader: R) -> Result<E57Header, CivilError> {
    let mut buf = [0u8; E57_HEADER_SIZE];
    reader.read_exact(&mut buf).map_err(|err| {
        CivilError::InvalidE57(format!("failed reading 48-byte E57 header: {err}"))
    })?;

    if &buf[0..8] != E57_FILE_SIGNATURE {
        return Err(CivilError::InvalidE57(
            "invalid E57 signature (expected 'ASTM-E57')".to_owned(),
        ));
    }

    let major_version = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
    let minor_version = u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]);
    if major_version != 1 {
        return Err(CivilError::InvalidE57(format!(
            "unsupported E57 major version {major_version} (expected 1)"
        )));
    }

    let file_physical_length = u64::from_le_bytes([
        buf[16], buf[17], buf[18], buf[19], buf[20], buf[21], buf[22], buf[23],
    ]);
    let xml_physical_offset = u64::from_le_bytes([
        buf[24], buf[25], buf[26], buf[27], buf[28], buf[29], buf[30], buf[31],
    ]);
    let xml_logical_length = u64::from_le_bytes([
        buf[32], buf[33], buf[34], buf[35], buf[36], buf[37], buf[38], buf[39],
    ]);
    let page_size = u64::from_le_bytes([
        buf[40], buf[41], buf[42], buf[43], buf[44], buf[45], buf[46], buf[47],
    ]);

    if !(E57_MIN_PAGE_SIZE..=E57_MAX_PAGE_SIZE).contains(&page_size) {
        return Err(CivilError::InvalidE57(format!(
            "invalid E57 page_size {page_size} (expected {E57_MIN_PAGE_SIZE}..={E57_MAX_PAGE_SIZE})"
        )));
    }
    if file_physical_length < page_size || !file_physical_length.is_multiple_of(page_size) {
        return Err(CivilError::InvalidE57(format!(
            "E57 file_physical_length ({file_physical_length}) must be a positive multiple of page_size ({page_size})"
        )));
    }
    if xml_physical_offset < E57_HEADER_SIZE as u64 || xml_physical_offset >= file_physical_length {
        return Err(CivilError::InvalidE57(format!(
            "E57 xml_physical_offset ({xml_physical_offset}) is outside valid bounds [{E57_HEADER_SIZE}, {file_physical_length})"
        )));
    }
    if xml_logical_length == 0 || xml_logical_length > file_physical_length {
        return Err(CivilError::InvalidE57(format!(
            "E57 xml_logical_length ({xml_logical_length}) is invalid for file length {file_physical_length}"
        )));
    }

    Ok(E57Header {
        major_version,
        minor_version,
        file_physical_length,
        xml_physical_offset,
        xml_logical_length,
        page_size,
    })
}

/// Strips the 4-byte CRC trailer from each `page_size`-byte physical page in `physical_pages`.
pub fn strip_e57_crc_pages(physical_pages: &[u8], page_size: usize) -> Result<Vec<u8>, CivilError> {
    strip_e57_crc_pages_inner(physical_pages, page_size, false)
}

/// Verifies each page's CRC-32C trailer and strips the 4-byte CRC bytes from `physical_pages`.
pub fn strip_e57_crc_pages_verified(
    physical_pages: &[u8],
    page_size: usize,
) -> Result<Vec<u8>, CivilError> {
    strip_e57_crc_pages_inner(physical_pages, page_size, true)
}

fn strip_e57_crc_pages_inner(
    physical_pages: &[u8],
    page_size: usize,
    verify_crc: bool,
) -> Result<Vec<u8>, CivilError> {
    if page_size < E57_MIN_PAGE_SIZE as usize {
        return Err(CivilError::InvalidE57(format!(
            "E57 page_size ({page_size}) must be >= {E57_MIN_PAGE_SIZE}"
        )));
    }
    if !physical_pages.len().is_multiple_of(page_size) {
        return Err(CivilError::InvalidE57(format!(
            "E57 physical page buffer length ({}) is not a multiple of page_size ({page_size})",
            physical_pages.len()
        )));
    }

    let payload_len = page_size - E57_CRC_SIZE;
    let page_count = physical_pages.len() / page_size;
    let mut logical = Vec::with_capacity(page_count * payload_len);
    for page in physical_pages.chunks_exact(page_size) {
        if verify_crc {
            verify_e57_page_crc(page)?;
        }
        logical.extend_from_slice(&page[..payload_len]);
    }
    Ok(logical)
}

/// Parses ASTM E57 XML directory metadata, extracting root fields and `<data3D>` scan entries.
pub fn parse_e57_xml_metadata(xml: &str) -> Result<E57Metadata, CivilError> {
    let root = parse_xml_document(xml).map_err(CivilError::InvalidE57)?;
    if local_name(&root.name) != "e57Root" {
        return Err(CivilError::InvalidE57(format!(
            "expected root <e57Root> element, found <{}>",
            root.name
        )));
    }

    let format_name = optional_child_text(&root, "formatName");
    let guid = optional_child_text(&root, "guid");

    let mut data3d = Vec::new();
    if let Some(data3d_node) = root.first_child_named("data3D") {
        for (idx, child) in data3d_node.children_named("vectorChild").enumerate() {
            data3d.push(parse_data3d_child(child, idx)?);
        }
    }

    Ok(E57Metadata {
        format_name,
        guid,
        data3d,
    })
}

/// Streaming ASTM E57 reader that decodes header, paged XML metadata, and `CompressedVector` point chunks.
pub struct E57StreamReader<R: Read + Seek> {
    pager: LogicalPageReader<R>,
    header: E57Header,
    metadata: E57Metadata,
    scan_idx: usize,
    scan_open: bool,
    scan_points_read: u64,
    pending_points: VecDeque<PointSample>,
}

impl<R: Read + Seek> E57StreamReader<R> {
    /// Opens an E57 stream, reads its 48-byte header, strips CRC pages to parse XML metadata,
    /// and prepares incremental point packet streaming.
    pub fn open(reader: R) -> Result<Self, CivilError> {
        Self::open_with_crc_check(reader, false)
    }

    /// Opens an E57 stream while enforcing Castagnoli CRC-32C checksum verification on every page read.
    pub fn open_verified(reader: R) -> Result<Self, CivilError> {
        Self::open_with_crc_check(reader, true)
    }

    fn open_with_crc_check(mut reader: R, verify_crc: bool) -> Result<Self, CivilError> {
        reader.seek(SeekFrom::Start(0)).map_err(|err| {
            CivilError::InvalidE57(format!("failed seeking to E57 header: {err}"))
        })?;
        let header = read_e57_header(&mut reader)?;
        let mut pager = LogicalPageReader::new(
            reader,
            header.page_size,
            header.file_physical_length,
            verify_crc,
        )?;

        let xml_len = usize::try_from(header.xml_logical_length).map_err(|_| {
            CivilError::InvalidE57("E57 xml_logical_length overflows platform usize".to_owned())
        })?;
        pager.seek_physical(header.xml_physical_offset)?;
        let mut xml_bytes = vec![0u8; xml_len];
        pager.read_logical_exact(&mut xml_bytes)?;
        let xml_str = std::str::from_utf8(&xml_bytes).map_err(|err| {
            CivilError::InvalidE57(format!("E57 XML metadata is not valid UTF-8: {err}"))
        })?;
        let metadata = parse_e57_xml_metadata(xml_str)?;

        Ok(Self {
            pager,
            header,
            metadata,
            scan_idx: 0,
            scan_open: false,
            scan_points_read: 0,
            pending_points: VecDeque::new(),
        })
    }

    /// Returns the parsed 48-byte E57 file header.
    #[must_use]
    pub fn header(&self) -> &E57Header {
        &self.header
    }

    /// Returns the parsed E57 XML directory metadata.
    #[must_use]
    pub fn metadata(&self) -> &E57Metadata {
        &self.metadata
    }

    /// Consumes the reader and returns the underlying seekable stream.
    #[must_use]
    pub fn into_inner(self) -> R {
        self.pager.into_inner()
    }

    /// Streams up to `max_points` [`PointSample`] records across `<data3D>` scans without
    /// buffering the entire file into RAM.
    pub fn read_chunk(&mut self, max_points: usize) -> Result<Vec<PointSample>, CivilError> {
        if max_points == 0 {
            return Ok(Vec::new());
        }

        let mut out = Vec::with_capacity(max_points.min(4096));
        while out.len() < max_points {
            while out.len() < max_points {
                if let Some(sample) = self.pending_points.pop_front() {
                    out.push(sample);
                } else {
                    break;
                }
            }
            if out.len() >= max_points {
                break;
            }

            if !self.ensure_active_scan()? {
                break;
            }
            self.decode_next_data_packet()?;
        }
        Ok(out)
    }

    fn ensure_active_scan(&mut self) -> Result<bool, CivilError> {
        loop {
            if self.scan_idx >= self.metadata.data3d.len() {
                return Ok(false);
            }
            let scan = &self.metadata.data3d[self.scan_idx];
            if scan.point_count == 0
                || (self.scan_open && self.scan_points_read >= scan.point_count)
            {
                self.scan_idx += 1;
                self.scan_open = false;
                self.scan_points_read = 0;
                continue;
            }
            if !self.scan_open {
                self.pager.seek_physical(scan.points_file_offset)?;
                let mut cv_hdr = [0u8; E57_COMPRESSED_VECTOR_HEADER_LEN];
                self.pager.read_logical_exact(&mut cv_hdr)?;
                if cv_hdr[0] != E57_COMPRESSED_VECTOR_SECTION_ID {
                    return Err(CivilError::InvalidE57(format!(
                        "scan {} expected CompressedVector sectionId 1, got {}",
                        self.scan_idx, cv_hdr[0]
                    )));
                }
                let data_phys_offset = u64::from_le_bytes([
                    cv_hdr[16], cv_hdr[17], cv_hdr[18], cv_hdr[19], cv_hdr[20], cv_hdr[21],
                    cv_hdr[22], cv_hdr[23],
                ]);
                self.pager.seek_physical(data_phys_offset)?;
                self.scan_open = true;
                self.scan_points_read = 0;
            }
            return Ok(true);
        }
    }

    fn decode_next_data_packet(&mut self) -> Result<(), CivilError> {
        loop {
            let mut pkt_hdr = [0u8; 4];
            self.pager.read_logical_exact(&mut pkt_hdr)?;
            let packet_type = pkt_hdr[0];
            let packet_len = usize::from(u16::from_le_bytes([pkt_hdr[2], pkt_hdr[3]])) + 1;
            if packet_len < 4 {
                return Err(CivilError::InvalidE57(
                    "E57 packet length smaller than 4-byte header".to_owned(),
                ));
            }
            let mut body = vec![0u8; packet_len - 4];
            self.pager.read_logical_exact(&mut body)?;

            match packet_type {
                E57_INDEX_PACKET | E57_EMPTY_PACKET => continue,
                E57_DATA_PACKET => {
                    let scan = self.metadata.data3d.get(self.scan_idx).ok_or_else(|| {
                        CivilError::InvalidE57(format!(
                            "E57 scan index {} out of range",
                            self.scan_idx
                        ))
                    })?;
                    let remaining = scan.point_count.saturating_sub(self.scan_points_read);
                    let decoded =
                        decode_data_packet_points(&body, &scan.prototype_fields, remaining)?;
                    self.scan_points_read += decoded.len() as u64;
                    self.pending_points.extend(decoded);
                    return Ok(());
                }
                other => {
                    return Err(CivilError::InvalidE57(format!(
                        "unsupported E57 packet type {other} in scan {}",
                        self.scan_idx
                    )));
                }
            }
        }
    }
}

struct LogicalPageReader<R: Read + Seek> {
    reader: BufReader<R>,
    page_size: u64,
    payload_len: usize,
    file_physical_length: u64,
    verify_crc: bool,
    page_buf: Vec<u8>,
    current_page: u64,
    cursor: usize,
    page_loaded: bool,
}

impl<R: Read + Seek> LogicalPageReader<R> {
    fn new(
        reader: R,
        page_size: u64,
        file_physical_length: u64,
        verify_crc: bool,
    ) -> Result<Self, CivilError> {
        let page_usize = usize::try_from(page_size).map_err(|_| {
            CivilError::InvalidE57("E57 page_size overflows platform usize".to_owned())
        })?;
        Ok(Self {
            reader: BufReader::new(reader),
            page_size,
            payload_len: page_usize - E57_CRC_SIZE,
            file_physical_length,
            verify_crc,
            page_buf: vec![0u8; page_usize],
            current_page: 0,
            cursor: 0,
            page_loaded: false,
        })
    }

    fn into_inner(self) -> R {
        self.reader.into_inner()
    }

    fn seek_physical(&mut self, phys_offset: u64) -> Result<(), CivilError> {
        if phys_offset >= self.file_physical_length {
            return Err(CivilError::InvalidE57(format!(
                "E57 physical offset {phys_offset} exceeds file length {}",
                self.file_physical_length
            )));
        }
        let page_idx = phys_offset / self.page_size;
        let in_page = (phys_offset % self.page_size) as usize;
        if in_page >= self.payload_len {
            self.load_page(page_idx + 1)?;
            self.cursor = 0;
        } else {
            self.load_page(page_idx)?;
            self.cursor = in_page;
        }
        Ok(())
    }

    fn load_page(&mut self, page_idx: u64) -> Result<(), CivilError> {
        if self.page_loaded && self.current_page == page_idx {
            return Ok(());
        }
        let byte_offset = page_idx.checked_mul(self.page_size).ok_or_else(|| {
            CivilError::InvalidE57("E57 page offset arithmetic overflow".to_owned())
        })?;
        if byte_offset + self.page_size > self.file_physical_length {
            return Err(CivilError::InvalidE57(format!(
                "unexpected EOF reading E57 page {page_idx} at offset {byte_offset}"
            )));
        }
        self.reader
            .seek(SeekFrom::Start(byte_offset))
            .map_err(|err| {
                CivilError::InvalidE57(format!("failed seeking E57 page {page_idx}: {err}"))
            })?;
        self.reader.read_exact(&mut self.page_buf).map_err(|err| {
            CivilError::InvalidE57(format!("failed reading E57 page {page_idx}: {err}"))
        })?;
        if self.verify_crc {
            verify_e57_page_crc(&self.page_buf)?;
        }
        self.current_page = page_idx;
        self.page_loaded = true;
        Ok(())
    }

    fn read_logical_exact(&mut self, dst: &mut [u8]) -> Result<(), CivilError> {
        let mut written = 0usize;
        while written < dst.len() {
            if !self.page_loaded {
                self.load_page(self.current_page)?;
                self.cursor = 0;
            }
            if self.cursor >= self.payload_len {
                self.load_page(self.current_page + 1)?;
                self.cursor = 0;
            }
            let avail = self.payload_len - self.cursor;
            let take = avail.min(dst.len() - written);
            dst[written..written + take]
                .copy_from_slice(&self.page_buf[self.cursor..self.cursor + take]);
            self.cursor += take;
            written += take;
        }
        Ok(())
    }
}

fn parse_data3d_child(node: &XmlNode, scan_idx: usize) -> Result<E57Data3DMetadata, CivilError> {
    let name = optional_child_text(node, "name");
    let guid = optional_child_text(node, "guid");

    let (bounds_min_m, bounds_max_m) = match node.first_child_named("cartesianBounds") {
        Some(bounds) => {
            let xmin = parse_child_f64(bounds, "xMinimum", scan_idx)?;
            let xmax = parse_child_f64(bounds, "xMaximum", scan_idx)?;
            let ymin = parse_child_f64(bounds, "yMinimum", scan_idx)?;
            let ymax = parse_child_f64(bounds, "yMaximum", scan_idx)?;
            let zmin = parse_child_f64(bounds, "zMinimum", scan_idx)?;
            let zmax = parse_child_f64(bounds, "zMaximum", scan_idx)?;
            if xmin > xmax || ymin > ymax || zmin > zmax {
                return Err(CivilError::InvalidE57(format!(
                    "E57 scan {scan_idx} cartesianBounds has min > max"
                )));
            }
            (Some([xmin, ymin, zmin]), Some([xmax, ymax, zmax]))
        }
        None => (None, None),
    };

    let points_node = node.first_child_named("points").ok_or_else(|| {
        CivilError::InvalidE57(format!("E57 scan {scan_idx} is missing <points> element"))
    })?;
    if let Some(ty) = points_node.attr("type")
        && ty != "CompressedVector"
    {
        return Err(CivilError::InvalidE57(format!(
            "E57 scan {scan_idx} <points> must have type CompressedVector (got '{ty}')"
        )));
    }

    let points_file_offset = parse_attr_u64(points_node, "fileOffset", scan_idx)?;
    let point_count = parse_attr_u64(points_node, "recordCount", scan_idx)?;

    let bitpacked_names = collect_bitpack_inputs(points_node);
    let proto_node = points_node.first_child_named("prototype").ok_or_else(|| {
        CivilError::InvalidE57(format!(
            "E57 scan {scan_idx} <points> is missing <prototype> element"
        ))
    })?;

    let mut prototype_fields = Vec::with_capacity(proto_node.children.len());
    for field_node in &proto_node.children {
        let field_name = local_name(&field_node.name).to_owned();
        let kind = parse_field_kind(field_node, &field_name, scan_idx)?;
        let bit_packed = bitpacked_names.iter().any(|input| {
            input == &field_name
                || input
                    .strip_suffix(field_name.as_str())
                    .is_some_and(|prefix| prefix.ends_with('/'))
        });
        prototype_fields.push(E57PointField {
            name: field_name,
            kind,
            bit_packed,
        });
    }

    Ok(E57Data3DMetadata {
        name,
        guid,
        bounds_min_m,
        bounds_max_m,
        point_count,
        points_file_offset,
        prototype_fields,
    })
}

fn collect_bitpack_inputs(points_node: &XmlNode) -> Vec<String> {
    let mut out = Vec::new();
    let Some(codecs_node) = points_node.first_child_named("codecs") else {
        return out;
    };
    for codec in codecs_node.children_named("vectorChild") {
        let has_bitpack = codec.first_child_named("bitPackCodec").is_some()
            || codec.first_child_named("BitPackCodec").is_some();
        if !has_bitpack {
            continue;
        }
        if let Some(inputs) = codec.first_child_named("inputs") {
            for item in inputs.children_named("vectorChild") {
                let path = item.text.trim();
                if !path.is_empty() {
                    out.push(path.to_owned());
                }
            }
        }
    }
    out
}

fn parse_field_kind(
    node: &XmlNode,
    field_name: &str,
    scan_idx: usize,
) -> Result<E57FieldKind, CivilError> {
    let ty = node.attr("type").ok_or_else(|| {
        CivilError::InvalidE57(format!(
            "E57 scan {scan_idx} prototype field '{field_name}' is missing 'type' attribute"
        ))
    })?;
    match ty {
        "Float" => match node.attr("precision").map(str::trim) {
            None | Some("double") => Ok(E57FieldKind::FloatDouble),
            Some("single") => Ok(E57FieldKind::FloatSingle),
            Some(other) => Err(CivilError::InvalidE57(format!(
                "E57 scan {scan_idx} field '{field_name}' has unsupported Float precision '{other}'"
            ))),
        },
        "Integer" | "ScaledInteger" => {
            let minimum = match node.attr("minimum") {
                Some(v) => parse_i64(v, field_name, "minimum", scan_idx)?,
                None => 0,
            };
            let maximum = match node.attr("maximum") {
                Some(v) => parse_i64(v, field_name, "maximum", scan_idx)?,
                None => i64::MAX,
            };
            if minimum > maximum {
                return Err(CivilError::InvalidE57(format!(
                    "E57 scan {scan_idx} {ty} '{field_name}' has minimum ({minimum}) > maximum ({maximum})"
                )));
            }
            if ty == "Integer" {
                Ok(E57FieldKind::Integer { minimum, maximum })
            } else {
                let scale = match node.attr("scale") {
                    Some(v) => parse_finite_f64(v, field_name, scan_idx)?,
                    None => 1.0,
                };
                let offset = match node.attr("offset") {
                    Some(v) => parse_finite_f64(v, field_name, scan_idx)?,
                    None => 0.0,
                };
                Ok(E57FieldKind::ScaledInteger {
                    minimum,
                    maximum,
                    scale,
                    offset,
                })
            }
        }
        other => Err(CivilError::InvalidE57(format!(
            "E57 scan {scan_idx} field '{field_name}' has unsupported type '{other}'"
        ))),
    }
}

fn decode_data_packet_points(
    body: &[u8],
    fields: &[E57PointField],
    remaining_records: u64,
) -> Result<Vec<PointSample>, CivilError> {
    if fields.is_empty() {
        return Err(CivilError::InvalidE57(
            "E57 DataPacket cannot decode with empty prototype".to_owned(),
        ));
    }
    if body.len() < 2 {
        return Err(CivilError::InvalidE57(
            "E57 DataPacket truncated before bytestreamCount".to_owned(),
        ));
    }
    let bytestream_count = usize::from(u16::from_le_bytes([body[0], body[1]]));
    if bytestream_count != fields.len() {
        return Err(CivilError::InvalidE57(format!(
            "E57 DataPacket bytestreamCount ({bytestream_count}) != prototype fields ({})",
            fields.len()
        )));
    }
    let table_end = 2 + bytestream_count * 2;
    if body.len() < table_end {
        return Err(CivilError::InvalidE57(
            "E57 DataPacket truncated inside bytestreamBufferLengths table".to_owned(),
        ));
    }

    let mut stream_slices = Vec::with_capacity(bytestream_count);
    let mut cursor = table_end;
    for idx in 0..bytestream_count {
        let off = 2 + idx * 2;
        let len = usize::from(u16::from_le_bytes([body[off], body[off + 1]]));
        let end = cursor
            .checked_add(len)
            .ok_or_else(|| CivilError::InvalidE57("E57 bytestream length overflow".to_owned()))?;
        if end > body.len() {
            return Err(CivilError::InvalidE57(format!(
                "E57 DataPacket bytestream {idx} extends past packet body ({end} > {})",
                body.len()
            )));
        }
        stream_slices.push(&body[cursor..end]);
        cursor = end;
    }

    let (Some(first_field), Some(&first_slice)) = (fields.first(), stream_slices.first()) else {
        return Err(CivilError::InvalidE57(
            "E57 DataPacket cannot decode with empty prototype".to_owned(),
        ));
    };
    let first_bits = field_bit_width(first_field)?;
    if first_bits == 0 {
        return Err(CivilError::InvalidE57(
            "E57 DataPacket field 0 has zero bit width".to_owned(),
        ));
    }
    let records_by_s0 = (first_slice.len().saturating_mul(8)) / first_bits;
    let record_count = records_by_s0.min(usize::try_from(remaining_records).unwrap_or(usize::MAX));

    let bit_widths: Vec<usize> = fields
        .iter()
        .map(field_bit_width)
        .collect::<Result<Vec<_>, _>>()?;
    for (idx, (&slice, &bits)) in stream_slices.iter().zip(bit_widths.iter()).enumerate() {
        if slice.len() * 8 < record_count.saturating_mul(bits) {
            return Err(CivilError::InvalidE57(format!(
                "E57 DataPacket bytestream {idx} too short for {record_count} records"
            )));
        }
    }

    let mut samples = Vec::with_capacity(record_count);
    for rec in 0..record_count {
        let mut xyz_m = [0.0f64; 3];
        let mut intensity = 0u16;
        let mut classification = 0u8;
        let mut rgb = [0u8; 3];

        for ((field, &slice), &bits) in fields
            .iter()
            .zip(stream_slices.iter())
            .zip(bit_widths.iter())
        {
            let raw = read_bits_u64(slice, rec * bits, bits)?;
            match field.name.as_str() {
                "cartesianX" => xyz_m[0] = decode_field_f64(raw, field.kind)?,
                "cartesianY" => xyz_m[1] = decode_field_f64(raw, field.kind)?,
                "cartesianZ" => xyz_m[2] = decode_field_f64(raw, field.kind)?,
                "intensity" => intensity = decode_intensity(raw, field.kind)?,
                "colorRed" => rgb[0] = decode_color_u8(raw, field.kind)?,
                "colorGreen" => rgb[1] = decode_color_u8(raw, field.kind)?,
                "colorBlue" => rgb[2] = decode_color_u8(raw, field.kind)?,
                "classification" => {
                    let val = decode_field_i128(raw, field.kind)?;
                    classification = val.clamp(0, 255) as u8;
                }
                _ => {}
            }
        }
        if !xyz_m[0].is_finite() || !xyz_m[1].is_finite() || !xyz_m[2].is_finite() {
            return Err(CivilError::InvalidE57(format!(
                "E57 point record {rec} decoded to non-finite coordinates"
            )));
        }
        samples.push(PointSample {
            xyz_m,
            intensity,
            classification,
            rgb,
        });
    }
    Ok(samples)
}

fn field_bit_width(field: &E57PointField) -> Result<usize, CivilError> {
    match field.kind {
        E57FieldKind::FloatDouble => Ok(64),
        E57FieldKind::FloatSingle => Ok(32),
        E57FieldKind::Integer { minimum, maximum }
        | E57FieldKind::ScaledInteger {
            minimum, maximum, ..
        } => {
            let span = (i128::from(maximum) - i128::from(minimum)) as u128;
            let raw_bits = if span == 0 {
                0usize
            } else {
                (128 - span.leading_zeros()) as usize
            };
            if raw_bits > 64 {
                return Err(CivilError::InvalidE57(format!(
                    "E57 field '{}' bit width {raw_bits} exceeds 64 bits",
                    field.name
                )));
            }
            if field.bit_packed {
                Ok(raw_bits)
            } else {
                let bytes = raw_bits.div_ceil(8).max(1).next_power_of_two().min(8);
                Ok(bytes * 8)
            }
        }
    }
}

fn read_bits_u64(bytes: &[u8], bit_offset: usize, bit_count: usize) -> Result<u64, CivilError> {
    if bit_count == 0 {
        return Ok(0);
    }
    if bit_count > 64 {
        return Err(CivilError::InvalidE57(format!(
            "cannot read {bit_count} bits into u64"
        )));
    }
    let end_bit = bit_offset
        .checked_add(bit_count)
        .ok_or_else(|| CivilError::InvalidE57("E57 bit offset overflow".to_owned()))?;
    if end_bit > bytes.len().saturating_mul(8) {
        return Err(CivilError::InvalidE57(
            "unexpected EOF reading E57 packed bits".to_owned(),
        ));
    }
    if (bit_offset & 7) == 0 && bit_count.is_multiple_of(8) {
        let start_byte = bit_offset >> 3;
        let byte_count = bit_count >> 3;
        let mut raw = [0u8; 8];
        raw[..byte_count].copy_from_slice(&bytes[start_byte..start_byte + byte_count]);
        return Ok(u64::from_le_bytes(raw));
    }
    let mut acc = 0u64;
    for i in 0..bit_count {
        let abs_bit = bit_offset + i;
        let bit = u64::from((bytes[abs_bit >> 3] >> (abs_bit & 7)) & 1);
        acc |= bit << i;
    }
    Ok(acc)
}

fn decode_field_f64(raw: u64, kind: E57FieldKind) -> Result<f64, CivilError> {
    match kind {
        E57FieldKind::FloatDouble => Ok(f64::from_bits(raw)),
        E57FieldKind::FloatSingle => Ok(f64::from(f32::from_bits(raw as u32))),
        E57FieldKind::Integer { minimum, .. } => Ok((i128::from(minimum) + i128::from(raw)) as f64),
        E57FieldKind::ScaledInteger {
            minimum,
            scale,
            offset,
            ..
        } => Ok((i128::from(minimum) + i128::from(raw)) as f64 * scale + offset),
    }
}

fn decode_field_i128(raw: u64, kind: E57FieldKind) -> Result<i128, CivilError> {
    match kind {
        E57FieldKind::Integer { minimum, .. } | E57FieldKind::ScaledInteger { minimum, .. } => {
            Ok(i128::from(minimum) + i128::from(raw))
        }
        E57FieldKind::FloatDouble | E57FieldKind::FloatSingle => {
            Ok(decode_field_f64(raw, kind)?.round() as i128)
        }
    }
}

fn decode_intensity(raw: u64, kind: E57FieldKind) -> Result<u16, CivilError> {
    match kind {
        E57FieldKind::Integer { minimum, .. } => {
            Ok((i128::from(minimum) + i128::from(raw)).clamp(0, 65_535) as u16)
        }
        E57FieldKind::FloatDouble
        | E57FieldKind::FloatSingle
        | E57FieldKind::ScaledInteger { .. } => {
            Ok(scale_float_or_scaled_channel(raw, kind, 65_535.0)? as u16)
        }
    }
}

fn decode_color_u8(raw: u64, kind: E57FieldKind) -> Result<u8, CivilError> {
    match kind {
        E57FieldKind::Integer { minimum, maximum } => {
            let v = i128::from(minimum) + i128::from(raw);
            if maximum > 255 {
                let span = (i128::from(maximum) - i128::from(minimum)).max(1);
                let norm = ((v - i128::from(minimum)) * 255) / span;
                Ok(norm.clamp(0, 255) as u8)
            } else {
                Ok(v.clamp(0, 255) as u8)
            }
        }
        E57FieldKind::FloatDouble
        | E57FieldKind::FloatSingle
        | E57FieldKind::ScaledInteger { .. } => {
            Ok(scale_float_or_scaled_channel(raw, kind, 255.0)? as u8)
        }
    }
}

fn scale_float_or_scaled_channel(
    raw: u64,
    kind: E57FieldKind,
    max_target: f64,
) -> Result<f64, CivilError> {
    let scaled = match kind {
        E57FieldKind::FloatDouble | E57FieldKind::FloatSingle => {
            let v = decode_field_f64(raw, kind)?;
            if (0.0..=1.0).contains(&v) {
                v * max_target
            } else {
                v
            }
        }
        E57FieldKind::ScaledInteger {
            minimum,
            maximum,
            scale,
            offset,
        } => {
            let v = (i128::from(minimum) + i128::from(raw)) as f64 * scale + offset;
            let max_v = (i128::from(maximum) as f64) * scale + offset;
            if max_v <= 1.0 && v >= 0.0 {
                v * max_target
            } else {
                v
            }
        }
        E57FieldKind::Integer { .. } => decode_field_f64(raw, kind)?,
    };
    Ok(scaled.clamp(0.0, max_target).round())
}

fn optional_child_text(node: &XmlNode, tag: &str) -> Option<String> {
    node.first_child_named(tag)
        .map(|n| n.text.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn parse_child_f64(node: &XmlNode, tag: &str, scan_idx: usize) -> Result<f64, CivilError> {
    let child = node.first_child_named(tag).ok_or_else(|| {
        CivilError::InvalidE57(format!(
            "E57 scan {scan_idx} cartesianBounds missing <{tag}>"
        ))
    })?;
    parse_finite_f64(&child.text, tag, scan_idx)
}

fn parse_finite_f64(raw: &str, label: &str, scan_idx: usize) -> Result<f64, CivilError> {
    let v: f64 = raw.trim().parse().map_err(|_| {
        CivilError::InvalidE57(format!(
            "E57 scan {scan_idx} invalid float '{raw}' for {label}"
        ))
    })?;
    if !v.is_finite() {
        return Err(CivilError::InvalidE57(format!(
            "E57 scan {scan_idx} non-finite float '{raw}' for {label}"
        )));
    }
    Ok(v)
}

fn parse_i64(raw: &str, field: &str, attr: &str, scan_idx: usize) -> Result<i64, CivilError> {
    raw.trim().parse::<i64>().map_err(|_| {
        CivilError::InvalidE57(format!(
            "E57 scan {scan_idx} field '{field}' invalid {attr} integer '{raw}'"
        ))
    })
}

fn parse_attr_u64(node: &XmlNode, attr: &str, scan_idx: usize) -> Result<u64, CivilError> {
    let raw = node.attr(attr).ok_or_else(|| {
        CivilError::InvalidE57(format!(
            "E57 scan {scan_idx} <{}> missing '{attr}' attribute",
            node.name
        ))
    })?;
    raw.trim().parse::<u64>().map_err(|_| {
        CivilError::InvalidE57(format!(
            "E57 scan {scan_idx} invalid u64 '{raw}' for '{attr}'"
        ))
    })
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::{
        E57_COMPRESSED_VECTOR_SECTION_ID, E57_DATA_PACKET, E57_DEFAULT_PAGE_SIZE,
        E57_FILE_SIGNATURE, E57_HEADER_SIZE, E57StreamReader, compute_e57_crc32c,
        parse_e57_xml_metadata, read_e57_header, strip_e57_crc_pages, strip_e57_crc_pages_verified,
    };
    use crate::error::CivilError;
    use crate::octree::PointSample;

    fn pack_logical_into_crc_pages(logical: &[u8], page_size: usize) -> Vec<u8> {
        let payload_len = page_size - 4;
        let page_count = logical.len().div_ceil(payload_len).max(1);
        let mut phys = vec![0u8; page_count * page_size];
        for p in 0..page_count {
            let src_start = p * payload_len;
            let dst_start = p * page_size;
            if src_start < logical.len() {
                let copy_len = (logical.len() - src_start).min(payload_len);
                phys[dst_start..dst_start + copy_len]
                    .copy_from_slice(&logical[src_start..src_start + copy_len]);
            }
            let crc = compute_e57_crc32c(&phys[dst_start..dst_start + payload_len]);
            phys[dst_start + payload_len..dst_start + page_size]
                .copy_from_slice(&crc.to_be_bytes());
        }
        phys
    }

    fn build_synthetic_e57(points: &[PointSample]) -> Vec<u8> {
        let page_size = E57_DEFAULT_PAGE_SIZE as usize;
        let payload_len = page_size - 4;

        // Place CompressedVector section starting at logical offset 1020 (page 1, phys 1024).
        let cv_logical_start = payload_len;
        let cv_phys_offset = page_size as u64;

        // Build DataPacket (split across multiple pages to verify CRC page stripping).
        let n = points.len();
        let mut pkt_body = Vec::new();
        pkt_body.extend_from_slice(&7u16.to_le_bytes()); // bytestreamCount = 7
        let lens = [
            (n * 8) as u16,
            (n * 8) as u16,
            (n * 8) as u16,
            (n * 2) as u16,
            n as u16,
            n as u16,
            n as u16,
        ];
        for len in lens {
            pkt_body.extend_from_slice(&len.to_le_bytes());
        }
        for p in points {
            pkt_body.extend_from_slice(&p.xyz_m[0].to_le_bytes());
        }
        for p in points {
            pkt_body.extend_from_slice(&p.xyz_m[1].to_le_bytes());
        }
        for p in points {
            pkt_body.extend_from_slice(&p.xyz_m[2].to_le_bytes());
        }
        for p in points {
            pkt_body.extend_from_slice(&p.intensity.to_le_bytes());
        }
        for p in points {
            pkt_body.push(p.rgb[0]);
        }
        for p in points {
            pkt_body.push(p.rgb[1]);
        }
        for p in points {
            pkt_body.push(p.rgb[2]);
        }

        let total_pkt_len = 4 + pkt_body.len();
        let mut pkt = Vec::with_capacity(total_pkt_len);
        pkt.push(E57_DATA_PACKET);
        pkt.push(0); // flags
        pkt.extend_from_slice(&((total_pkt_len - 1) as u16).to_le_bytes());
        pkt.extend_from_slice(&pkt_body);

        // CompressedVectorSectionHeader (32 bytes) followed immediately by the DataPacket.
        let data_logical_offset = cv_logical_start + 32;
        let data_phys_offset = ((data_logical_offset / payload_len) * page_size
            + (data_logical_offset % payload_len)) as u64;
        let mut cv_section = vec![0u8; 32 + pkt.len()];
        let cv_section_len = cv_section.len() as u64;
        cv_section[0] = E57_COMPRESSED_VECTOR_SECTION_ID;
        cv_section[8..16].copy_from_slice(&cv_section_len.to_le_bytes());
        cv_section[16..24].copy_from_slice(&data_phys_offset.to_le_bytes());
        cv_section[32..].copy_from_slice(&pkt);

        let xml_logical_start =
            ((cv_logical_start + cv_section.len()).div_ceil(payload_len)) * payload_len;
        let xml_page_idx = xml_logical_start / payload_len;
        let xml_phys_offset = (xml_page_idx * page_size) as u64;

        let mut min_b = [f64::INFINITY; 3];
        let mut max_b = [f64::NEG_INFINITY; 3];
        for p in points {
            for k in 0..3 {
                min_b[k] = min_b[k].min(p.xyz_m[k]);
                max_b[k] = max_b[k].max(p.xyz_m[k]);
            }
        }
        let xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<e57Root type="Structure" xmlns="http://www.astm.org/COMMIT/E57/2010-e57-v1.0">
  <formatName type="String">ASTM E57 3D Imaging Data File</formatName>
  <guid type="String">{{11111111-2222-3333-4444-555555555555}}</guid>
  <data3D type="Vector" allowHeterogeneousChildren="1">
    <vectorChild type="Structure">
      <guid type="String">{{aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee}}</guid>
      <name type="String">HighwayCorridorScan</name>
      <cartesianBounds type="Structure">
        <xMinimum type="Float">{}</xMinimum>
        <xMaximum type="Float">{}</xMaximum>
        <yMinimum type="Float">{}</yMinimum>
        <yMaximum type="Float">{}</yMaximum>
        <zMinimum type="Float">{}</zMinimum>
        <zMaximum type="Float">{}</zMaximum>
      </cartesianBounds>
      <points type="CompressedVector" fileOffset="{cv_phys_offset}" recordCount="{n}">
        <prototype type="Structure">
          <cartesianX type="Float" precision="double"/>
          <cartesianY type="Float" precision="double"/>
          <cartesianZ type="Float" precision="double"/>
          <intensity type="Integer" minimum="0" maximum="65535"/>
          <colorRed type="Integer" minimum="0" maximum="255"/>
          <colorGreen type="Integer" minimum="0" maximum="255"/>
          <colorBlue type="Integer" minimum="0" maximum="255"/>
        </prototype>
        <codecs type="Vector" allowHeterogeneousChildren="1"/>
      </points>
    </vectorChild>
  </data3D>
</e57Root>"#,
            min_b[0], max_b[0], min_b[1], max_b[1], min_b[2], max_b[2]
        );
        let xml_bytes = xml.as_bytes();
        let total_logical_len = xml_logical_start + xml_bytes.len();
        let total_pages = total_logical_len.div_ceil(payload_len);
        let file_phys_len = (total_pages * page_size) as u64;

        let mut logical = vec![0u8; total_logical_len];
        // Write 48-byte header at logical offset 0.
        logical[0..8].copy_from_slice(E57_FILE_SIGNATURE);
        logical[8..12].copy_from_slice(&1u32.to_le_bytes());
        logical[12..16].copy_from_slice(&0u32.to_le_bytes());
        logical[16..24].copy_from_slice(&file_phys_len.to_le_bytes());
        logical[24..32].copy_from_slice(&xml_phys_offset.to_le_bytes());
        logical[32..40].copy_from_slice(&(xml_bytes.len() as u64).to_le_bytes());
        logical[40..48].copy_from_slice(&E57_DEFAULT_PAGE_SIZE.to_le_bytes());

        logical[cv_logical_start..cv_logical_start + cv_section.len()].copy_from_slice(&cv_section);
        logical[xml_logical_start..xml_logical_start + xml_bytes.len()].copy_from_slice(xml_bytes);

        pack_logical_into_crc_pages(&logical, page_size)
    }

    #[test]
    fn castagnoli_crc32c_matches_standard_check_vector() {
        assert_eq!(compute_e57_crc32c(b"123456789"), 0xE306_9283);
    }

    #[test]
    fn e57_header_crc_page_strip_xml_metadata_and_stream_roundtrip() -> Result<(), CivilError> {
        // 60 points -> > 1,700 bytes of CompressedVector packet spanning multiple 1024-byte CRC pages.
        let mut points = Vec::with_capacity(60);
        for i in 0..60usize {
            points.push(PointSample {
                xyz_m: [
                    500_000.0 + (i as f64) * 0.5,
                    5_000_000.0 + (i as f64) * 1.25,
                    45.0 + (i as f64) * 0.05,
                ],
                intensity: 500 + (i as u16) * 20,
                classification: 0,
                rgb: [(i * 4) as u8, (255 - i * 3) as u8, 128],
            });
        }

        let raw_e57 = build_synthetic_e57(&points);
        let hdr = read_e57_header(raw_e57.as_slice())?;
        assert_eq!(hdr.major_version, 1);
        assert_eq!(hdr.minor_version, 0);
        assert_eq!(hdr.page_size, 1024);
        assert_eq!(hdr.file_physical_length as usize, raw_e57.len());

        // Direct CRC-page stripping across the XML pages.
        let xml_start_phys = hdr.xml_physical_offset as usize;
        let stripped_xml_pages = strip_e57_crc_pages_verified(&raw_e57[xml_start_phys..], 1024)?;
        let xml_slice = &stripped_xml_pages[..hdr.xml_logical_length as usize];
        let xml_str = std::str::from_utf8(xml_slice)
            .map_err(|err| CivilError::InvalidE57(format!("utf8: {err}")))?;
        let parsed_meta = parse_e57_xml_metadata(xml_str)?;
        assert_eq!(parsed_meta.total_point_count(), 60);
        assert_eq!(parsed_meta.data3d.len(), 1);
        assert_eq!(
            parsed_meta.data3d[0].name.as_deref(),
            Some("HighwayCorridorScan")
        );
        assert_eq!(
            parsed_meta.data3d[0].bounds_min_m,
            Some([500_000.0, 5_000_000.0, 45.0])
        );

        // Unverified strip helper also strips 4 bytes per 1024-byte page.
        let stripped_all = strip_e57_crc_pages(&raw_e57, 1024)?;
        assert_eq!(stripped_all.len(), (raw_e57.len() / 1024) * 1020);
        assert_eq!(
            &stripped_all[..E57_HEADER_SIZE],
            &raw_e57[..E57_HEADER_SIZE]
        );

        // Stream points in chunks through E57StreamReader::open_verified.
        let mut reader = E57StreamReader::open_verified(Cursor::new(&raw_e57))?;
        assert_eq!(reader.metadata().total_point_count(), 60);

        let mut streamed = Vec::new();
        loop {
            let chunk = reader.read_chunk(11)?;
            if chunk.is_empty() {
                break;
            }
            assert!(chunk.len() <= 11);
            streamed.extend(chunk);
        }
        assert_eq!(streamed, points);

        // Corrupt a CRC byte inside a data page and verify open_verified rejects it.
        let mut corrupted = raw_e57.clone();
        corrupted[1024 + 1020] ^= 0xFF;
        let mut bad_reader = E57StreamReader::open_verified(Cursor::new(&corrupted))?;
        assert!(matches!(
            bad_reader.read_chunk(10),
            Err(CivilError::InvalidE57(_))
        ));

        Ok(())
    }

    #[test]
    fn rejects_invalid_e57_header_and_page_buffer() {
        assert!(matches!(
            read_e57_header(b"NOT-E57!".as_slice()),
            Err(CivilError::InvalidE57(_))
        ));

        let bad_pages = vec![0u8; 1025];
        assert!(matches!(
            strip_e57_crc_pages(&bad_pages, 1024),
            Err(CivilError::InvalidE57(_))
        ));
    }
}
