//! Pure-Rust ASPRS LAS 1.2 and 1.4 binary point cloud importer and streaming chunk reader.
//!
//! Decodes the LAS Public Header Block, Variable Length Records (VLRs), and point data record
//! formats `0..=3` into scaled `f64` `[x, y, z]` world coordinates with optional ground-class
//! (`ASPRS Class 2`), stride, and point-cap filtering for direct ingestion into
//! [`TinSurface::from_points_delaunay`] or [`OutOfCoreOctreeBuilder`](crate::octree::OutOfCoreOctreeBuilder).

use std::io::{BufReader, Read, Seek, SeekFrom};

use serde::{Deserialize, Serialize};

use crate::error::CivilError;
use crate::octree::PointSample;
use crate::tin::TinSurface;

/// ASPRS standard classification code for bare-earth ground points.
pub const LAS_GROUND_CLASS: u8 = 2;

const LAS_12_MIN_HEADER_SIZE: usize = 227;
const LAS_14_MIN_HEADER_SIZE: usize = 375;
const LAS_VLR_HEADER_SIZE: usize = 54;

/// Parsed ASPRS LAS 1.2 or 1.4 public header metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LasHeader {
    /// LAS format major version (always `1`).
    pub version_major: u8,
    /// LAS format minor version (`2` for LAS 1.2, `4` for LAS 1.4).
    pub version_minor: u8,
    /// Public header block size in bytes (`>= 227` for 1.2, `>= 375` for 1.4).
    pub header_size: u16,
    /// Byte offset from start of file to the first point data record.
    pub point_data_offset: u32,
    /// Point data record format identifier (`0..=3`).
    pub point_data_format: u8,
    /// Fixed byte length of each point data record.
    pub point_record_length: u16,
    /// Total number of point records declared in the header.
    pub point_count: u64,
    /// Coordinate scale factors `[sx, sy, sz]`.
    pub scale: [f64; 3],
    /// Coordinate offsets `[ox, oy, oz]`.
    pub offset: [f64; 3],
    /// Declared minimum `[min_x, min_y, min_z]` bounds.
    pub min_bounds: [f64; 3],
    /// Declared maximum `[max_x, max_y, max_z]` bounds.
    pub max_bounds: [f64; 3],
}

/// Filtering and decimation parameters for [`parse_las_points`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LasFilter {
    /// When `true`, retain only ASPRS Class 2 ([`LAS_GROUND_CLASS`]) points.
    pub ground_only: bool,
    /// Keep every `stride`-th point matching the class filter (`>= 1`; `1` keeps all).
    pub stride: usize,
    /// Optional upper bound on the number of retained points.
    pub max_points: Option<usize>,
}

impl Default for LasFilter {
    fn default() -> Self {
        Self {
            ground_only: false,
            stride: 1,
            max_points: None,
        }
    }
}

/// Decoded LAS point cloud with header metadata and world `f64` coordinates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LasPointCloud {
    /// Parsed LAS public header block.
    pub header: LasHeader,
    /// Retained point coordinates `[x, y, z]` in world units (meters).
    pub points: Vec<[f64; 3]>,
    /// ASPRS 5-bit classification code (`0..=31`) for each retained point.
    pub classifications: Vec<u8>,
    /// Number of raw point records scanned before finishing or reaching `max_points`.
    pub total_records_read: u64,
}

impl LasPointCloud {
    /// Builds a Delaunay [`TinSurface`] directly from the retained point coordinates.
    pub fn to_tin_surface(&self) -> Result<TinSurface, CivilError> {
        TinSurface::from_points_delaunay(&self.points)
    }
}

/// Parses and validates an ASPRS LAS 1.2 or 1.4 public header block from `bytes`.
pub fn parse_las_header(bytes: &[u8]) -> Result<LasHeader, CivilError> {
    if bytes.len() < LAS_12_MIN_HEADER_SIZE {
        return Err(CivilError::InvalidLas(format!(
            "LAS buffer too short for public header: got {} bytes, need at least {LAS_12_MIN_HEADER_SIZE}",
            bytes.len()
        )));
    }
    if &bytes[0..4] != b"LASF" {
        return Err(CivilError::InvalidLas(
            "invalid LAS file signature (expected 'LASF')".to_owned(),
        ));
    }

    let version_major = bytes[24];
    let version_minor = bytes[25];
    if version_major != 1 || (version_minor != 2 && version_minor != 4) {
        return Err(CivilError::InvalidLas(format!(
            "unsupported LAS version {version_major}.{version_minor} (supported: 1.2, 1.4)"
        )));
    }

    let header_size = read_u16_le(bytes, 94)?;
    let min_header_size = if version_minor == 4 {
        LAS_14_MIN_HEADER_SIZE
    } else {
        LAS_12_MIN_HEADER_SIZE
    };
    if usize::from(header_size) < min_header_size {
        return Err(CivilError::InvalidLas(format!(
            "LAS 1.{version_minor} header_size ({header_size}) is smaller than minimum {min_header_size}"
        )));
    }
    if bytes.len() < usize::from(header_size) {
        return Err(CivilError::InvalidLas(format!(
            "LAS buffer ({} bytes) is shorter than declared header_size ({header_size})",
            bytes.len()
        )));
    }

    let point_data_offset = read_u32_le(bytes, 96)?;
    if point_data_offset < u32::from(header_size) {
        return Err(CivilError::InvalidLas(format!(
            "point_data_offset ({point_data_offset}) precedes end of header ({header_size})"
        )));
    }

    let point_data_format = bytes[104];
    let min_record_len = min_record_length_for_format(point_data_format)?;
    let point_record_length = read_u16_le(bytes, 105)?;
    if point_record_length < min_record_len {
        return Err(CivilError::InvalidLas(format!(
            "point_record_length ({point_record_length}) is smaller than minimum {min_record_len} for format {point_data_format}"
        )));
    }

    let legacy_count = u64::from(read_u32_le(bytes, 107)?);
    let point_count = if version_minor == 4 {
        let extended_count = read_u64_le(bytes, 247)?;
        if extended_count > 0 {
            extended_count
        } else {
            legacy_count
        }
    } else {
        legacy_count
    };

    let scale = [
        read_f64_le(bytes, 131)?,
        read_f64_le(bytes, 139)?,
        read_f64_le(bytes, 147)?,
    ];
    let offset = [
        read_f64_le(bytes, 155)?,
        read_f64_le(bytes, 163)?,
        read_f64_le(bytes, 171)?,
    ];
    for (axis, (&s, &o)) in ["X", "Y", "Z"].iter().zip(scale.iter().zip(offset.iter())) {
        if !s.is_finite() || s == 0.0 {
            return Err(CivilError::InvalidLas(format!(
                "LAS {axis} scale factor must be finite and non-zero (got {s})"
            )));
        }
        if !o.is_finite() {
            return Err(CivilError::InvalidLas(format!(
                "LAS {axis} offset must be finite (got {o})"
            )));
        }
    }

    let max_x = read_f64_le(bytes, 179)?;
    let min_x = read_f64_le(bytes, 187)?;
    let max_y = read_f64_le(bytes, 195)?;
    let min_y = read_f64_le(bytes, 203)?;
    let max_z = read_f64_le(bytes, 211)?;
    let min_z = read_f64_le(bytes, 219)?;

    Ok(LasHeader {
        version_major,
        version_minor,
        header_size,
        point_data_offset,
        point_data_format,
        point_record_length,
        point_count,
        scale,
        offset,
        min_bounds: [min_x, min_y, min_z],
        max_bounds: [max_x, max_y, max_z],
    })
}

/// Parsed LAS Variable Length Record (VLR) metadata and payload bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LasVlr {
    /// Null-trimmed ASCII user identifier (up to 16 bytes).
    pub user_id: String,
    /// Vendor/specification record identifier.
    pub record_id: u16,
    /// Null-trimmed ASCII record description (up to 32 bytes).
    pub description: String,
    /// Raw payload bytes following the 54-byte VLR header.
    pub data: Vec<u8>,
}

/// Streaming ASPRS LAS 1.2/1.4 reader that decodes fixed-size point chunks from `R: Read + Seek`.
pub struct LasStreamReader<R: Read + Seek> {
    reader: BufReader<R>,
    header: LasHeader,
    vlrs: Vec<LasVlr>,
    filter: LasFilter,
    records_read: u64,
    matched_idx: usize,
    emitted_points: usize,
    scratch_record: Vec<u8>,
}

impl<R: Read + Seek> LasStreamReader<R> {
    /// Opens a LAS 1.2/1.4 stream, validating its public header and reading all VLRs.
    pub fn open(reader: R) -> Result<Self, CivilError> {
        Self::open_with_filter(reader, LasFilter::default())
    }

    /// Opens a LAS 1.2/1.4 stream with `filter` applied while streaming point chunks.
    pub fn open_with_filter(reader: R, filter: LasFilter) -> Result<Self, CivilError> {
        if filter.stride == 0 {
            return Err(CivilError::InvalidLas(
                "LasFilter stride must be >= 1".to_owned(),
            ));
        }

        let mut buffered = BufReader::new(reader);
        buffered.seek(SeekFrom::Start(0)).map_err(|err| {
            CivilError::InvalidLas(format!("failed seeking to LAS header start: {err}"))
        })?;

        let mut hdr_prefix = [0u8; LAS_12_MIN_HEADER_SIZE];
        buffered.read_exact(&mut hdr_prefix).map_err(|err| {
            CivilError::InvalidLas(format!("failed reading LAS public header prefix: {err}"))
        })?;

        if &hdr_prefix[0..4] != b"LASF" {
            return Err(CivilError::InvalidLas(
                "invalid LAS file signature (expected 'LASF')".to_owned(),
            ));
        }
        let version_major = hdr_prefix[24];
        let version_minor = hdr_prefix[25];
        if version_major != 1 || (version_minor != 2 && version_minor != 4) {
            return Err(CivilError::InvalidLas(format!(
                "unsupported LAS version {version_major}.{version_minor} (supported: 1.2, 1.4)"
            )));
        }
        let min_header_size = if version_minor == 4 {
            LAS_14_MIN_HEADER_SIZE
        } else {
            LAS_12_MIN_HEADER_SIZE
        };
        let header_size = read_u16_le(&hdr_prefix, 94)?;
        if usize::from(header_size) < min_header_size {
            return Err(CivilError::InvalidLas(format!(
                "LAS 1.{version_minor} header_size ({header_size}) is smaller than minimum {min_header_size}"
            )));
        }

        let mut hdr_buf = vec![0u8; usize::from(header_size)];
        hdr_buf[..LAS_12_MIN_HEADER_SIZE].copy_from_slice(&hdr_prefix);
        if usize::from(header_size) > LAS_12_MIN_HEADER_SIZE {
            buffered
                .read_exact(&mut hdr_buf[LAS_12_MIN_HEADER_SIZE..])
                .map_err(|err| {
                    CivilError::InvalidLas(format!(
                        "failed reading extended LAS header bytes: {err}"
                    ))
                })?;
        }

        let header = parse_las_header(&hdr_buf)?;
        let num_vlrs = read_u32_le(&hdr_buf, 100)?;
        let vlrs = read_vlrs(
            &mut buffered,
            u64::from(header.header_size),
            u64::from(header.point_data_offset),
            num_vlrs,
        )?;

        buffered
            .seek(SeekFrom::Start(u64::from(header.point_data_offset)))
            .map_err(|err| {
                CivilError::InvalidLas(format!(
                    "failed seeking to LAS point_data_offset {}: {err}",
                    header.point_data_offset
                ))
            })?;

        let scratch_record = vec![0u8; usize::from(header.point_record_length)];
        Ok(Self {
            reader: buffered,
            header,
            vlrs,
            filter,
            records_read: 0,
            matched_idx: 0,
            emitted_points: 0,
            scratch_record,
        })
    }

    /// Returns the parsed LAS public header block.
    #[must_use]
    pub fn header(&self) -> &LasHeader {
        &self.header
    }

    /// Returns all Variable Length Records parsed between the header and point payload.
    #[must_use]
    pub fn vlrs(&self) -> &[LasVlr] {
        &self.vlrs
    }

    /// Returns the total count of raw point records read from the stream so far.
    #[must_use]
    pub fn total_records_read(&self) -> u64 {
        self.records_read
    }

    /// Consumes the reader and returns the underlying seekable stream.
    #[must_use]
    pub fn into_inner(self) -> R {
        self.reader.into_inner()
    }

    /// Streams up to `max_points` filtered [`PointSample`] values without loading the file into RAM.
    ///
    /// Returns an empty `Vec` once EOF or `filter.max_points` is reached.
    pub fn read_chunk(&mut self, max_points: usize) -> Result<Vec<PointSample>, CivilError> {
        if max_points == 0 || self.records_read >= self.header.point_count {
            return Ok(Vec::new());
        }
        let target = match self.filter.max_points {
            Some(cap) if self.emitted_points >= cap => return Ok(Vec::new()),
            Some(cap) => max_points.min(cap - self.emitted_points),
            None => max_points,
        };

        let mut out = Vec::with_capacity(target.min(4096));
        while out.len() < target && self.records_read < self.header.point_count {
            let rec_idx = self.records_read;
            self.reader
                .read_exact(&mut self.scratch_record)
                .map_err(|err| {
                    CivilError::InvalidLas(format!(
                        "LAS stream truncated at point record {rec_idx}: {err}"
                    ))
                })?;
            self.records_read += 1;

            let class_code = self.scratch_record[15] & 0x1F;
            if self.filter.ground_only && class_code != LAS_GROUND_CLASS {
                continue;
            }
            let keep = self.matched_idx.is_multiple_of(self.filter.stride);
            self.matched_idx += 1;
            if !keep {
                continue;
            }

            let sample = decode_las_record_sample(&self.scratch_record, &self.header, rec_idx)?;
            out.push(sample);
            self.emitted_points += 1;
        }
        Ok(out)
    }
}

/// Decodes LAS 1.2 or 1.4 binary point records into scaled `f64` `[x, y, z]` points.
///
/// Applies `filter.ground_only` (ASPRS Class 2), `filter.stride` (every `N`-th matching point),
/// and `filter.max_points` cleanly without unsafe memory access.
pub fn parse_las_points(bytes: &[u8], filter: &LasFilter) -> Result<LasPointCloud, CivilError> {
    if filter.stride == 0 {
        return Err(CivilError::InvalidLas(
            "LasFilter stride must be >= 1".to_owned(),
        ));
    }

    let header = parse_las_header(bytes)?;
    let start_offset = usize::try_from(header.point_data_offset).map_err(|_| {
        CivilError::InvalidLas("point_data_offset overflows platform usize".to_owned())
    })?;
    let record_len = usize::from(header.point_record_length);
    let count_usize = usize::try_from(header.point_count)
        .map_err(|_| CivilError::InvalidLas("point_count overflows platform usize".to_owned()))?;
    let payload_bytes = count_usize.checked_mul(record_len).ok_or_else(|| {
        CivilError::InvalidLas("point_count * point_record_length overflows usize".to_owned())
    })?;
    let required_len = start_offset.checked_add(payload_bytes).ok_or_else(|| {
        CivilError::InvalidLas("point_data_offset + payload_bytes overflows usize".to_owned())
    })?;
    if bytes.len() < required_len {
        return Err(CivilError::InvalidLas(format!(
            "LAS buffer truncated: expected at least {required_len} bytes for {} points, got {}",
            header.point_count,
            bytes.len()
        )));
    }

    let cap_hint = match filter.max_points {
        Some(cap) => cap.min(count_usize),
        None => count_usize / filter.stride.max(1),
    };
    let mut points = Vec::with_capacity(cap_hint.min(1_048_576));
    let mut classifications = Vec::with_capacity(cap_hint.min(1_048_576));

    let mut matched_idx = 0usize;
    let mut total_records_read = 0u64;

    if filter.max_points == Some(0) {
        return Ok(LasPointCloud {
            header,
            points,
            classifications,
            total_records_read,
        });
    }

    for rec_idx in 0..count_usize {
        let base = start_offset + rec_idx * record_len;
        total_records_read += 1;

        let rec = &bytes[base..base + record_len];
        // Formats 0..=3 store ASPRS classification in lower 5 bits of byte 15.
        let class_code = rec[15] & 0x1F;
        if filter.ground_only && class_code != LAS_GROUND_CLASS {
            continue;
        }

        let keep = matched_idx.is_multiple_of(filter.stride);
        matched_idx += 1;
        if !keep {
            continue;
        }

        let sample = decode_las_record_sample(rec, &header, rec_idx as u64)?;
        points.push(sample.xyz_m);
        classifications.push(sample.classification);

        if let Some(cap) = filter.max_points
            && points.len() >= cap
        {
            break;
        }
    }

    Ok(LasPointCloud {
        header,
        points,
        classifications,
        total_records_read,
    })
}

fn read_vlrs<R: Read + Seek>(
    reader: &mut BufReader<R>,
    header_size: u64,
    point_data_offset: u64,
    num_vlrs: u32,
) -> Result<Vec<LasVlr>, CivilError> {
    let vlr_region_len = point_data_offset.saturating_sub(header_size);
    if u64::from(num_vlrs).saturating_mul(LAS_VLR_HEADER_SIZE as u64) > vlr_region_len {
        return Err(CivilError::InvalidLas(format!(
            "declared VLR count ({num_vlrs}) exceeds space before point_data_offset ({point_data_offset})"
        )));
    }

    reader.seek(SeekFrom::Start(header_size)).map_err(|err| {
        CivilError::InvalidLas(format!("failed seeking to LAS VLR region: {err}"))
    })?;

    let mut vlrs = Vec::with_capacity(num_vlrs as usize);
    let mut cursor = header_size;
    let mut hdr = [0u8; LAS_VLR_HEADER_SIZE];
    for idx in 0..num_vlrs {
        reader.read_exact(&mut hdr).map_err(|err| {
            CivilError::InvalidLas(format!("failed reading LAS VLR {idx} header: {err}"))
        })?;
        let record_id = read_u16_le(&hdr, 18)?;
        let data_len = read_u16_le(&hdr, 20)?;
        let next_cursor = cursor + LAS_VLR_HEADER_SIZE as u64 + u64::from(data_len);
        if next_cursor > point_data_offset {
            return Err(CivilError::InvalidLas(format!(
                "LAS VLR {idx} payload ({next_cursor}) extends past point_data_offset ({point_data_offset})"
            )));
        }
        let mut data = vec![0u8; usize::from(data_len)];
        if !data.is_empty() {
            reader.read_exact(&mut data).map_err(|err| {
                CivilError::InvalidLas(format!("failed reading LAS VLR {idx} payload: {err}"))
            })?;
        }
        vlrs.push(LasVlr {
            user_id: trim_cstr(&hdr[2..18]),
            record_id,
            description: trim_cstr(&hdr[22..54]),
            data,
        });
        cursor = next_cursor;
    }
    Ok(vlrs)
}

fn trim_cstr(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

fn decode_las_record_sample(
    rec: &[u8],
    header: &LasHeader,
    rec_idx: u64,
) -> Result<PointSample, CivilError> {
    let raw_x = read_i32_le(rec, 0)?;
    let raw_y = read_i32_le(rec, 4)?;
    let raw_z = read_i32_le(rec, 8)?;
    let x = f64::from(raw_x) * header.scale[0] + header.offset[0];
    let y = f64::from(raw_y) * header.scale[1] + header.offset[1];
    let z = f64::from(raw_z) * header.scale[2] + header.offset[2];
    if !x.is_finite() || !y.is_finite() || !z.is_finite() {
        return Err(CivilError::InvalidLas(format!(
            "point record {rec_idx} decoded to non-finite coordinate [{x}, {y}, {z}]"
        )));
    }
    let intensity = read_u16_le(rec, 12)?;
    let classification = rec[15] & 0x1F;
    let rgb = match header.point_data_format {
        2 => [
            (read_u16_le(rec, 20)? >> 8) as u8,
            (read_u16_le(rec, 22)? >> 8) as u8,
            (read_u16_le(rec, 24)? >> 8) as u8,
        ],
        3 => [
            (read_u16_le(rec, 28)? >> 8) as u8,
            (read_u16_le(rec, 30)? >> 8) as u8,
            (read_u16_le(rec, 32)? >> 8) as u8,
        ],
        _ => [0, 0, 0],
    };
    Ok(PointSample {
        xyz_m: [x, y, z],
        intensity,
        classification,
        rgb,
    })
}

fn min_record_length_for_format(format: u8) -> Result<u16, CivilError> {
    match format {
        0 => Ok(20),
        1 => Ok(28),
        2 => Ok(26),
        3 => Ok(34),
        other => Err(CivilError::InvalidLas(format!(
            "unsupported LAS point data record format {other} (supported: 0..=3)"
        ))),
    }
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Result<u16, CivilError> {
    let slice = bytes.get(offset..offset + 2).ok_or_else(|| {
        CivilError::InvalidLas(format!("unexpected EOF reading u16 at offset {offset}"))
    })?;
    let arr: [u8; 2] = slice
        .try_into()
        .map_err(|_| CivilError::InvalidLas(format!("failed to decode u16 at offset {offset}")))?;
    Ok(u16::from_le_bytes(arr))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Result<u32, CivilError> {
    let slice = bytes.get(offset..offset + 4).ok_or_else(|| {
        CivilError::InvalidLas(format!("unexpected EOF reading u32 at offset {offset}"))
    })?;
    let arr: [u8; 4] = slice
        .try_into()
        .map_err(|_| CivilError::InvalidLas(format!("failed to decode u32 at offset {offset}")))?;
    Ok(u32::from_le_bytes(arr))
}

fn read_u64_le(bytes: &[u8], offset: usize) -> Result<u64, CivilError> {
    let slice = bytes.get(offset..offset + 8).ok_or_else(|| {
        CivilError::InvalidLas(format!("unexpected EOF reading u64 at offset {offset}"))
    })?;
    let arr: [u8; 8] = slice
        .try_into()
        .map_err(|_| CivilError::InvalidLas(format!("failed to decode u64 at offset {offset}")))?;
    Ok(u64::from_le_bytes(arr))
}

fn read_i32_le(bytes: &[u8], offset: usize) -> Result<i32, CivilError> {
    let slice = bytes.get(offset..offset + 4).ok_or_else(|| {
        CivilError::InvalidLas(format!("unexpected EOF reading i32 at offset {offset}"))
    })?;
    let arr: [u8; 4] = slice
        .try_into()
        .map_err(|_| CivilError::InvalidLas(format!("failed to decode i32 at offset {offset}")))?;
    Ok(i32::from_le_bytes(arr))
}

fn read_f64_le(bytes: &[u8], offset: usize) -> Result<f64, CivilError> {
    let slice = bytes.get(offset..offset + 8).ok_or_else(|| {
        CivilError::InvalidLas(format!("unexpected EOF reading f64 at offset {offset}"))
    })?;
    let arr: [u8; 8] = slice
        .try_into()
        .map_err(|_| CivilError::InvalidLas(format!("failed to decode f64 at offset {offset}")))?;
    Ok(f64::from_le_bytes(arr))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::{LAS_GROUND_CLASS, LasFilter, LasStreamReader, parse_las_header, parse_las_points};
    use crate::error::CivilError;
    use crate::tin::TinSurface;

    /// Builds a valid binary LAS 1.2 or 1.4 buffer for testing.
    fn build_synthetic_las(
        version_minor: u8,
        point_format: u8,
        scale: [f64; 3],
        offset: [f64; 3],
        records: &[([f64; 3], u8)],
    ) -> Vec<u8> {
        let header_size: u16 = if version_minor == 4 { 375 } else { 227 };
        let record_len: u16 = match point_format {
            0 => 20,
            1 => 28,
            2 => 26,
            _ => 34,
        };
        let point_offset = u32::from(header_size);
        let mut buf = vec![0u8; usize::from(header_size) + records.len() * usize::from(record_len)];

        buf[0..4].copy_from_slice(b"LASF");
        buf[24] = 1;
        buf[25] = version_minor;
        buf[94..96].copy_from_slice(&header_size.to_le_bytes());
        buf[96..100].copy_from_slice(&point_offset.to_le_bytes());
        buf[104] = point_format;
        buf[105..107].copy_from_slice(&record_len.to_le_bytes());

        let count_u32 = records.len() as u32;
        if version_minor == 4 {
            let count_u64 = records.len() as u64;
            buf[247..255].copy_from_slice(&count_u64.to_le_bytes());
        } else {
            buf[107..111].copy_from_slice(&count_u32.to_le_bytes());
        }

        buf[131..139].copy_from_slice(&scale[0].to_le_bytes());
        buf[139..147].copy_from_slice(&scale[1].to_le_bytes());
        buf[147..155].copy_from_slice(&scale[2].to_le_bytes());
        buf[155..163].copy_from_slice(&offset[0].to_le_bytes());
        buf[163..171].copy_from_slice(&offset[1].to_le_bytes());
        buf[171..179].copy_from_slice(&offset[2].to_le_bytes());

        let mut min_p = [f64::INFINITY; 3];
        let mut max_p = [f64::NEG_INFINITY; 3];
        for (idx, &(pt, class_code)) in records.iter().enumerate() {
            for k in 0..3 {
                min_p[k] = min_p[k].min(pt[k]);
                max_p[k] = max_p[k].max(pt[k]);
            }
            let base = usize::from(header_size) + idx * usize::from(record_len);
            let rx = ((pt[0] - offset[0]) / scale[0]).round() as i32;
            let ry = ((pt[1] - offset[1]) / scale[1]).round() as i32;
            let rz = ((pt[2] - offset[2]) / scale[2]).round() as i32;
            buf[base..base + 4].copy_from_slice(&rx.to_le_bytes());
            buf[base + 4..base + 8].copy_from_slice(&ry.to_le_bytes());
            buf[base + 8..base + 12].copy_from_slice(&rz.to_le_bytes());
            buf[base + 15] = class_code;
        }

        buf[179..187].copy_from_slice(&max_p[0].to_le_bytes());
        buf[187..195].copy_from_slice(&min_p[0].to_le_bytes());
        buf[195..203].copy_from_slice(&max_p[1].to_le_bytes());
        buf[203..211].copy_from_slice(&min_p[1].to_le_bytes());
        buf[211..219].copy_from_slice(&max_p[2].to_le_bytes());
        buf[219..227].copy_from_slice(&min_p[2].to_le_bytes());

        buf
    }

    #[test]
    fn parses_las_12_ground_points_and_builds_delaunay_tin() -> Result<(), CivilError> {
        // Plane z = 20.0 + 0.05*(x - 500000) + 0.02*(y - 4000000)
        let x0 = 500_000.0;
        let y0 = 4_000_000.0;
        let plane = |dx: f64, dy: f64| [x0 + dx, y0 + dy, 20.0 + 0.05 * dx + 0.02 * dy];
        let records = vec![
            (plane(0.0, 0.0), LAS_GROUND_CLASS),
            ([x0 + 10.0, y0 + 10.0, 45.0], 5), // High vegetation (filtered out)
            (plane(100.0, 0.0), LAS_GROUND_CLASS),
            ([x0 + 50.0, y0 + 50.0, 62.0], 6), // Building roof (filtered out)
            (plane(100.0, 100.0), LAS_GROUND_CLASS),
            (plane(0.0, 100.0), LAS_GROUND_CLASS),
            (plane(40.0, 60.0), LAS_GROUND_CLASS),
        ];

        let bytes = build_synthetic_las(2, 3, [0.001, 0.001, 0.001], [x0, y0, 0.0], &records);
        let filter = LasFilter {
            ground_only: true,
            stride: 1,
            max_points: None,
        };
        let cloud = parse_las_points(&bytes, &filter)?;
        assert_eq!(cloud.header.version_major, 1);
        assert_eq!(cloud.header.version_minor, 2);
        assert_eq!(cloud.header.point_data_format, 3);
        assert_eq!(cloud.points.len(), 5);
        assert!(cloud.classifications.iter().all(|&c| c == LAS_GROUND_CLASS));

        let tin = TinSurface::from_points_delaunay(&cloud.points)?;
        let z_mid = tin
            .sample_elevation(x0 + 50.0, y0 + 50.0)
            .ok_or_else(|| CivilError::InvalidTerrain("TIN midpoint missed".to_owned()))?;
        let expected = 20.0 + 0.05 * 50.0 + 0.02 * 50.0;
        assert!((z_mid - expected).abs() < 1e-6);
        Ok(())
    }

    #[test]
    fn parses_las_14_with_stride_and_max_points() -> Result<(), CivilError> {
        let mut records = Vec::new();
        for i in 0..20usize {
            let x = (i % 5) as f64 * 10.0;
            let y = (i / 5) as f64 * 10.0;
            let z = 100.0 + 0.1 * x + 0.2 * y;
            let class_code = if i % 2 == 0 { LAS_GROUND_CLASS } else { 3 };
            records.push(([x, y, z], class_code));
        }

        let bytes = build_synthetic_las(4, 1, [0.01, 0.01, 0.01], [0.0, 0.0, 0.0], &records);
        let hdr = parse_las_header(&bytes)?;
        assert_eq!(hdr.version_minor, 4);
        assert_eq!(hdr.header_size, 375);
        assert_eq!(hdr.point_count, 20);

        // 10 ground points total; stride 2 -> 5 points; max_points 3 -> 3 points.
        let filter = LasFilter {
            ground_only: true,
            stride: 2,
            max_points: Some(3),
        };
        let cloud = parse_las_points(&bytes, &filter)?;
        assert_eq!(cloud.points.len(), 3);
        assert_eq!(cloud.classifications, vec![2, 2, 2]);
        Ok(())
    }

    #[test]
    fn rejects_invalid_las_headers_and_filters() {
        assert!(matches!(
            parse_las_header(b"SHORT"),
            Err(CivilError::InvalidLas(_))
        ));

        let mut bad_sig = vec![0u8; 227];
        bad_sig[0..4].copy_from_slice(b"NOPE");
        assert!(matches!(
            parse_las_header(&bad_sig),
            Err(CivilError::InvalidLas(_))
        ));

        let valid = build_synthetic_las(
            2,
            0,
            [0.01, 0.01, 0.01],
            [0.0, 0.0, 0.0],
            &[([0.0, 0.0, 1.0], 2)],
        );
        // Zero stride must fail.
        let zero_stride = LasFilter {
            ground_only: false,
            stride: 0,
            max_points: None,
        };
        assert!(matches!(
            parse_las_points(&valid, &zero_stride),
            Err(CivilError::InvalidLas(_))
        ));

        // Truncated payload must fail.
        assert!(matches!(
            parse_las_points(&valid[..valid.len() - 5], &LasFilter::default()),
            Err(CivilError::InvalidLas(_))
        ));

        // Unsupported format (e.g. LAZ bit 7 set = 128) must fail.
        let mut laz = valid.clone();
        laz[104] = 128;
        assert!(matches!(
            parse_las_header(&laz),
            Err(CivilError::InvalidLas(_))
        ));
    }

    #[test]
    fn stream_reader_matches_parse_las_points_and_reads_vlrs() -> Result<(), CivilError> {
        let mut records = Vec::new();
        for i in 0..25usize {
            let x = 500_000.0 + (i as f64) * 1.25;
            let y = 5_000_000.0 + (i as f64) * 2.5;
            let z = 30.0 + (i as f64) * 0.1;
            let class_code = if i % 3 == 0 { LAS_GROUND_CLASS } else { 5 };
            records.push(([x, y, z], class_code));
        }

        let mut las = build_synthetic_las(
            4,
            3,
            [0.001, 0.001, 0.001],
            [500_000.0, 5_000_000.0, 0.0],
            &records,
        );
        let base_header = parse_las_header(&las)?;
        let hdr_len = usize::from(base_header.header_size);
        let payload = las.split_off(hdr_len);

        // Inject 1 VLR + 4 bytes padding before point records, plus intensity & RGB per record.
        let vlr_payload = b"EPSG:32631";
        let vlr_len = 54 + vlr_payload.len();
        let padding = 4usize;
        let new_point_offset = (hdr_len + vlr_len + padding) as u32;
        las[100..104].copy_from_slice(&1u32.to_le_bytes());
        las[96..100].copy_from_slice(&new_point_offset.to_le_bytes());

        let mut vlr_buf = vec![0u8; vlr_len];
        vlr_buf[2..2 + 12].copy_from_slice(b"LASF_Project");
        vlr_buf[18..20].copy_from_slice(&34_735u16.to_le_bytes());
        vlr_buf[20..22].copy_from_slice(&(vlr_payload.len() as u16).to_le_bytes());
        vlr_buf[22..22 + 8].copy_from_slice(b"GeoKeys!");
        vlr_buf[54..].copy_from_slice(vlr_payload);
        las.extend_from_slice(&vlr_buf);
        las.extend_from_slice(&vec![0u8; padding]);

        let mut mod_payload = payload;
        for i in 0..records.len() {
            let rec_base = i * usize::from(base_header.point_record_length);
            let intensity = (1000 + i as u16 * 17).to_le_bytes();
            mod_payload[rec_base + 12..rec_base + 14].copy_from_slice(&intensity);
            mod_payload[rec_base + 28..rec_base + 30]
                .copy_from_slice(&(((i * 10) as u16) << 8).to_le_bytes());
            mod_payload[rec_base + 30..rec_base + 32]
                .copy_from_slice(&(((i * 5) as u16) << 8).to_le_bytes());
            mod_payload[rec_base + 32..rec_base + 34]
                .copy_from_slice(&((255u16) << 8).to_le_bytes());
        }
        las.extend_from_slice(&mod_payload);

        // Full unfiltered chunk parity check.
        let mut stream = LasStreamReader::open(Cursor::new(&las))?;
        assert_eq!(stream.vlrs().len(), 1);
        assert_eq!(stream.vlrs()[0].user_id, "LASF_Project");
        assert_eq!(stream.vlrs()[0].record_id, 34_735);
        assert_eq!(stream.vlrs()[0].description, "GeoKeys!");
        assert_eq!(stream.vlrs()[0].data, vlr_payload);

        let mut streamed_points = Vec::new();
        loop {
            let chunk = stream.read_chunk(4)?;
            if chunk.is_empty() {
                break;
            }
            assert!(chunk.len() <= 4);
            streamed_points.extend(chunk);
        }
        let batch = parse_las_points(&las, &LasFilter::default())?;
        assert_eq!(streamed_points.len(), batch.points.len());
        for (i, sample) in streamed_points.iter().enumerate() {
            assert_eq!(sample.xyz_m, batch.points[i]);
            assert_eq!(sample.classification, batch.classifications[i]);
            assert_eq!(sample.intensity, 1000 + i as u16 * 17);
            assert_eq!(sample.rgb, [(i * 10) as u8, (i * 5) as u8, 255]);
        }

        // Filtered chunk parity check (ground_only + stride + max_points).
        let filter = LasFilter {
            ground_only: true,
            stride: 2,
            max_points: Some(3),
        };
        let mut filtered_stream = LasStreamReader::open_with_filter(Cursor::new(&las), filter)?;
        let mut filtered_samples = Vec::new();
        loop {
            let chunk = filtered_stream.read_chunk(2)?;
            if chunk.is_empty() {
                break;
            }
            filtered_samples.extend(chunk);
        }
        let filtered_batch = parse_las_points(&las, &filter)?;
        assert_eq!(filtered_samples.len(), filtered_batch.points.len());
        for (i, sample) in filtered_samples.iter().enumerate() {
            assert_eq!(sample.xyz_m, filtered_batch.points[i]);
            assert_eq!(sample.classification, filtered_batch.classifications[i]);
        }
        assert_eq!(
            filtered_stream.total_records_read(),
            filtered_batch.total_records_read
        );
        Ok(())
    }
}
