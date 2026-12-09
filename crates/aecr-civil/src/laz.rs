#![forbid(unsafe_code)]
//! Streaming ASPRS LAZ 1.2/1.4 (LASzip v1/v2/v3) and uncompressed LAS point cloud reader.
//!
//! Decodes compressed LAZ streams (point data record format bit 7 = `0x80` with a LASzip VLR)
//! via [`laz::LasZipDecompressor`] and seamlessly falls back to uncompressed LAS payloads across
//! legacy point formats `0..=3` and LAS 1.4 extended point formats `6..=8`.

use std::io::{BufReader, Read, Seek, SeekFrom};

use laz::{LasZipDecompressor, LazVlr};

use crate::error::CivilError;
use crate::las::{LAS_GROUND_CLASS, LasFilter, LasHeader, LasVlr};
use crate::octree::PointSample;

const LAS_12_MIN_HEADER_SIZE: usize = 227;
const LAS_14_MIN_HEADER_SIZE: usize = 375;
const LAS_VLR_HEADER_SIZE: usize = 54;
const LAZ_COMPRESSION_BIT: u8 = 0x80;
const LASZIP_VLR_USER_ID: &str = "laszip encoded";
const LASZIP_VLR_RECORD_ID: u16 = 22_204;

enum LazPayloadReader<R: Read + Seek + Send + Sync + 'static> {
    Compressed(Box<LasZipDecompressor<'static, BufReader<R>>>),
    Uncompressed(BufReader<R>),
}

/// Streaming ASPRS LAZ 1.2/1.4 and uncompressed LAS chunk reader over `R: Read + Seek`.
///
/// Supports LASzip-compressed point records (point format bit 7 set with a `laszip encoded` VLR
/// record ID `22204`) as well as uncompressed LAS streams across legacy formats `0..=3` and
/// LAS 1.4 extended formats `6..=8`.
pub struct LazStreamReader<R: Read + Seek + Send + Sync + 'static> {
    payload: LazPayloadReader<R>,
    header: LasHeader,
    vlrs: Vec<LasVlr>,
    is_compressed: bool,
    filter: LasFilter,
    records_read: u64,
    matched_idx: usize,
    emitted_points: usize,
    scratch_record: Vec<u8>,
}

impl<R: Read + Seek + Send + Sync + 'static> LazStreamReader<R> {
    /// Opens a LAZ or uncompressed LAS 1.2/1.4 stream with default (unfiltered) streaming settings.
    pub fn open(reader: R) -> Result<Self, CivilError> {
        Self::open_with_filter(reader, LasFilter::default())
    }

    /// Opens a LAZ or uncompressed LAS 1.2/1.4 stream with `filter` applied during chunk reads.
    pub fn open_with_filter(reader: R, filter: LasFilter) -> Result<Self, CivilError> {
        if filter.stride == 0 {
            return Err(CivilError::InvalidLas(
                "LasFilter stride must be >= 1".to_owned(),
            ));
        }

        let mut buffered = BufReader::new(reader);
        buffered.seek(SeekFrom::Start(0)).map_err(|err| {
            CivilError::InvalidLas(format!("failed seeking to LAZ/LAS header start: {err}"))
        })?;

        let mut hdr_prefix = [0u8; LAS_12_MIN_HEADER_SIZE];
        buffered.read_exact(&mut hdr_prefix).map_err(|err| {
            CivilError::InvalidLas(format!(
                "failed reading LAZ/LAS public header prefix: {err}"
            ))
        })?;

        if &hdr_prefix[0..4] != b"LASF" {
            return Err(CivilError::InvalidLas(
                "invalid LAZ/LAS file signature (expected 'LASF')".to_owned(),
            ));
        }

        let version_major = hdr_prefix[24];
        let version_minor = hdr_prefix[25];
        if version_major != 1 || (version_minor != 2 && version_minor != 4) {
            return Err(CivilError::InvalidLas(format!(
                "unsupported LAZ/LAS version {version_major}.{version_minor} (supported: 1.2, 1.4)"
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
                "LAZ/LAS 1.{version_minor} header_size ({header_size}) is smaller than minimum {min_header_size}"
            )));
        }

        let mut hdr_buf = vec![0u8; usize::from(header_size)];
        hdr_buf[..LAS_12_MIN_HEADER_SIZE].copy_from_slice(&hdr_prefix);
        if usize::from(header_size) > LAS_12_MIN_HEADER_SIZE {
            buffered
                .read_exact(&mut hdr_buf[LAS_12_MIN_HEADER_SIZE..])
                .map_err(|err| {
                    CivilError::InvalidLas(format!(
                        "failed reading extended LAZ/LAS header bytes: {err}"
                    ))
                })?;
        }

        let (header, is_compressed) = parse_laz_or_las_header(&hdr_buf)?;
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
                    "failed seeking to LAZ/LAS point_data_offset {}: {err}",
                    header.point_data_offset
                ))
            })?;

        let payload = if is_compressed {
            let laszip_vlr = vlrs
                .iter()
                .find(|v| {
                    v.record_id == LASZIP_VLR_RECORD_ID
                        && v.user_id.eq_ignore_ascii_case(LASZIP_VLR_USER_ID)
                })
                .ok_or_else(|| {
                    CivilError::InvalidLas(format!(
                        "compressed LAZ stream missing LASzip VLR ('{LASZIP_VLR_USER_ID}', record_id {LASZIP_VLR_RECORD_ID})"
                    ))
                })?;

            let laz_vlr = LazVlr::from_buffer(&laszip_vlr.data).map_err(|err| {
                CivilError::InvalidLas(format!("failed decoding LASzip VLR payload: {err}"))
            })?;
            let expected_item_bytes = laz_vlr.items_size();
            if expected_item_bytes != u64::from(header.point_record_length) {
                return Err(CivilError::InvalidLas(format!(
                    "LASzip VLR item size ({expected_item_bytes}) does not match header point_record_length ({})",
                    header.point_record_length
                )));
            }

            let decompressor = LasZipDecompressor::new(buffered, laz_vlr).map_err(|err| {
                CivilError::InvalidLas(format!("failed initializing LASzip decompressor: {err}"))
            })?;
            LazPayloadReader::Compressed(Box::new(decompressor))
        } else {
            LazPayloadReader::Uncompressed(buffered)
        };

        let scratch_record = vec![0u8; usize::from(header.point_record_length)];
        Ok(Self {
            payload,
            header,
            vlrs,
            is_compressed,
            filter,
            records_read: 0,
            matched_idx: 0,
            emitted_points: 0,
            scratch_record,
        })
    }

    /// Returns the parsed public header block with the base point data format (`0..=3` or `6..=8`).
    #[must_use]
    pub fn header(&self) -> &LasHeader {
        &self.header
    }

    /// Returns all Variable Length Records parsed between the header and point data offset.
    #[must_use]
    pub fn vlrs(&self) -> &[LasVlr] {
        &self.vlrs
    }

    /// Returns `true` when the underlying stream uses LASzip compression (point format bit 7 set).
    #[must_use]
    pub fn is_compressed(&self) -> bool {
        self.is_compressed
    }

    /// Returns the total number of raw point records decoded from the stream so far.
    #[must_use]
    pub fn total_records_read(&self) -> u64 {
        self.records_read
    }

    /// Consumes the reader and returns the underlying seekable stream.
    #[must_use]
    pub fn into_inner(self) -> R {
        match self.payload {
            LazPayloadReader::Compressed(decompressor) => (*decompressor).into_inner().into_inner(),
            LazPayloadReader::Uncompressed(buffered) => buffered.into_inner(),
        }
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
            match &mut self.payload {
                LazPayloadReader::Compressed(decompressor) => {
                    decompressor
                        .decompress_one(&mut self.scratch_record)
                        .map_err(|err| {
                            CivilError::InvalidLas(format!(
                                "LAZ decompression failed at point record {rec_idx}: {err}"
                            ))
                        })?;
                }
                LazPayloadReader::Uncompressed(reader) => {
                    reader.read_exact(&mut self.scratch_record).map_err(|err| {
                        CivilError::InvalidLas(format!(
                            "LAS stream truncated at point record {rec_idx}: {err}"
                        ))
                    })?;
                }
            }
            self.records_read += 1;

            let class_code =
                extract_classification(&self.scratch_record, self.header.point_data_format)?;
            if self.filter.ground_only && class_code != LAS_GROUND_CLASS {
                continue;
            }
            let keep = self.matched_idx.is_multiple_of(self.filter.stride);
            self.matched_idx += 1;
            if !keep {
                continue;
            }

            let sample = decode_record_sample(&self.scratch_record, &self.header, rec_idx)?;
            out.push(sample);
            self.emitted_points += 1;
        }
        Ok(out)
    }
}

fn parse_laz_or_las_header(bytes: &[u8]) -> Result<(LasHeader, bool), CivilError> {
    if bytes.len() < LAS_12_MIN_HEADER_SIZE {
        return Err(CivilError::InvalidLas(format!(
            "LAZ/LAS buffer too short for public header: got {} bytes, need at least {LAS_12_MIN_HEADER_SIZE}",
            bytes.len()
        )));
    }
    if &bytes[0..4] != b"LASF" {
        return Err(CivilError::InvalidLas(
            "invalid LAZ/LAS file signature (expected 'LASF')".to_owned(),
        ));
    }

    let version_major = bytes[24];
    let version_minor = bytes[25];
    if version_major != 1 || (version_minor != 2 && version_minor != 4) {
        return Err(CivilError::InvalidLas(format!(
            "unsupported LAZ/LAS version {version_major}.{version_minor} (supported: 1.2, 1.4)"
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
            "LAZ/LAS 1.{version_minor} header_size ({header_size}) is smaller than minimum {min_header_size}"
        )));
    }
    if bytes.len() < usize::from(header_size) {
        return Err(CivilError::InvalidLas(format!(
            "LAZ/LAS buffer ({} bytes) is shorter than declared header_size ({header_size})",
            bytes.len()
        )));
    }

    let point_data_offset = read_u32_le(bytes, 96)?;
    if point_data_offset < u32::from(header_size) {
        return Err(CivilError::InvalidLas(format!(
            "point_data_offset ({point_data_offset}) precedes end of header ({header_size})"
        )));
    }

    let raw_format = bytes[104];
    let is_compressed = (raw_format & LAZ_COMPRESSION_BIT) != 0;
    let point_data_format = raw_format & !LAZ_COMPRESSION_BIT;
    if (6..=8).contains(&point_data_format) && version_minor != 4 {
        return Err(CivilError::InvalidLas(format!(
            "extended point data format {point_data_format} requires LAS/LAZ 1.4 (got 1.{version_minor})"
        )));
    }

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
                "LAZ/LAS {axis} scale factor must be finite and non-zero (got {s})"
            )));
        }
        if !o.is_finite() {
            return Err(CivilError::InvalidLas(format!(
                "LAZ/LAS {axis} offset must be finite (got {o})"
            )));
        }
    }

    let max_x = read_f64_le(bytes, 179)?;
    let min_x = read_f64_le(bytes, 187)?;
    let max_y = read_f64_le(bytes, 195)?;
    let min_y = read_f64_le(bytes, 203)?;
    let max_z = read_f64_le(bytes, 211)?;
    let min_z = read_f64_le(bytes, 219)?;

    Ok((
        LasHeader {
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
        },
        is_compressed,
    ))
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
        CivilError::InvalidLas(format!("failed seeking to LAZ/LAS VLR region: {err}"))
    })?;

    let mut vlrs = Vec::with_capacity(num_vlrs as usize);
    let mut cursor = header_size;
    let mut hdr = [0u8; LAS_VLR_HEADER_SIZE];
    for idx in 0..num_vlrs {
        reader.read_exact(&mut hdr).map_err(|err| {
            CivilError::InvalidLas(format!("failed reading LAZ/LAS VLR {idx} header: {err}"))
        })?;
        let record_id = read_u16_le(&hdr, 18)?;
        let data_len = read_u16_le(&hdr, 20)?;
        let next_cursor = cursor + LAS_VLR_HEADER_SIZE as u64 + u64::from(data_len);
        if next_cursor > point_data_offset {
            return Err(CivilError::InvalidLas(format!(
                "LAZ/LAS VLR {idx} payload ({next_cursor}) extends past point_data_offset ({point_data_offset})"
            )));
        }
        let mut data = vec![0u8; usize::from(data_len)];
        if !data.is_empty() {
            reader.read_exact(&mut data).map_err(|err| {
                CivilError::InvalidLas(format!("failed reading LAZ/LAS VLR {idx} payload: {err}"))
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

fn extract_classification(rec: &[u8], point_data_format: u8) -> Result<u8, CivilError> {
    match point_data_format {
        0..=3 => rec
            .get(15)
            .map(|&b| b & 0x1F)
            .ok_or_else(|| CivilError::InvalidLas("point record truncated at byte 15".to_owned())),
        6..=8 => rec
            .get(16)
            .copied()
            .ok_or_else(|| CivilError::InvalidLas("point record truncated at byte 16".to_owned())),
        other => Err(CivilError::InvalidLas(format!(
            "unsupported LAZ/LAS point data record format {other} (supported: 0..=3, 6..=8)"
        ))),
    }
}

fn decode_record_sample(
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
    let classification = extract_classification(rec, header.point_data_format)?;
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
        7 | 8 => [
            (read_u16_le(rec, 30)? >> 8) as u8,
            (read_u16_le(rec, 32)? >> 8) as u8,
            (read_u16_le(rec, 34)? >> 8) as u8,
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
        6 => Ok(30),
        7 => Ok(36),
        8 => Ok(38),
        other => Err(CivilError::InvalidLas(format!(
            "unsupported LAZ/LAS point data record format {other} (supported: 0..=3, 6..=8)"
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

    use laz::{LasZipCompressor, LazItemRecordBuilder, LazItemType, LazVlrBuilder};

    use super::{LASZIP_VLR_RECORD_ID, LASZIP_VLR_USER_ID, LAZ_COMPRESSION_BIT, LazStreamReader};
    use crate::error::CivilError;
    use crate::las::{LAS_GROUND_CLASS, LasFilter};
    use crate::octree::PointSample;

    fn encode_raw_record(
        point_format: u8,
        scale: [f64; 3],
        offset: [f64; 3],
        sample: &PointSample,
    ) -> Result<Vec<u8>, CivilError> {
        let len = match point_format {
            2 => 26usize,
            7 => 36usize,
            other => {
                return Err(CivilError::InvalidLas(format!(
                    "test helper unsupported format {other}"
                )));
            }
        };
        let mut rec = vec![0u8; len];
        let rx = ((sample.xyz_m[0] - offset[0]) / scale[0]).round() as i32;
        let ry = ((sample.xyz_m[1] - offset[1]) / scale[1]).round() as i32;
        let rz = ((sample.xyz_m[2] - offset[2]) / scale[2]).round() as i32;
        rec[0..4].copy_from_slice(&rx.to_le_bytes());
        rec[4..8].copy_from_slice(&ry.to_le_bytes());
        rec[8..12].copy_from_slice(&rz.to_le_bytes());
        rec[12..14].copy_from_slice(&sample.intensity.to_le_bytes());

        let r16 = u16::from(sample.rgb[0]) << 8;
        let g16 = u16::from(sample.rgb[1]) << 8;
        let b16 = u16::from(sample.rgb[2]) << 8;
        if point_format == 2 {
            rec[15] = sample.classification & 0x1F;
            rec[20..22].copy_from_slice(&r16.to_le_bytes());
            rec[22..24].copy_from_slice(&g16.to_le_bytes());
            rec[24..26].copy_from_slice(&b16.to_le_bytes());
        } else {
            rec[16] = sample.classification;
            rec[30..32].copy_from_slice(&r16.to_le_bytes());
            rec[32..34].copy_from_slice(&g16.to_le_bytes());
            rec[34..36].copy_from_slice(&b16.to_le_bytes());
        }
        Ok(rec)
    }

    fn build_synthetic_las_or_laz(
        version_minor: u8,
        point_format: u8,
        compress: bool,
        scale: [f64; 3],
        offset: [f64; 3],
        samples: &[PointSample],
    ) -> Result<Vec<u8>, CivilError> {
        let header_size: u16 = if version_minor == 4 { 375 } else { 227 };
        let record_len: u16 = match point_format {
            2 => 26,
            7 => 36,
            other => {
                return Err(CivilError::InvalidLas(format!(
                    "test helper unsupported format {other}"
                )));
            }
        };

        let mut raw_records = Vec::with_capacity(samples.len());
        let mut min_p = [f64::INFINITY; 3];
        let mut max_p = [f64::NEG_INFINITY; 3];
        for s in samples {
            for k in 0..3 {
                min_p[k] = min_p[k].min(s.xyz_m[k]);
                max_p[k] = max_p[k].max(s.xyz_m[k]);
            }
            raw_records.push(encode_raw_record(point_format, scale, offset, s)?);
        }

        let (vlr_bytes, laz_vlr_opt, num_vlrs) = if compress {
            let items = if point_format == 2 {
                LazItemRecordBuilder::new()
                    .add_item(LazItemType::Point10)
                    .add_item(LazItemType::RGB12)
                    .build()
            } else {
                LazItemRecordBuilder::new()
                    .add_item(LazItemType::Point14)
                    .add_item(LazItemType::RGB14)
                    .build()
            };
            let laz_vlr = LazVlrBuilder::new(items).build();
            let mut vlr_payload = Vec::new();
            laz_vlr.write_to(&mut vlr_payload).map_err(|err| {
                CivilError::InvalidLas(format!("failed serializing LASzip VLR: {err}"))
            })?;

            let mut vlr_buf = vec![0u8; 54 + vlr_payload.len()];
            let uid = LASZIP_VLR_USER_ID.as_bytes();
            vlr_buf[2..2 + uid.len()].copy_from_slice(uid);
            vlr_buf[18..20].copy_from_slice(&LASZIP_VLR_RECORD_ID.to_le_bytes());
            vlr_buf[20..22].copy_from_slice(&(vlr_payload.len() as u16).to_le_bytes());
            let desc = b"laszip compression";
            vlr_buf[22..22 + desc.len()].copy_from_slice(desc);
            vlr_buf[54..].copy_from_slice(&vlr_payload);

            (vlr_buf, Some(laz_vlr), 1u32)
        } else {
            (Vec::new(), None, 0u32)
        };

        let point_data_offset = u32::from(header_size) + vlr_bytes.len() as u32;
        let mut hdr = vec![0u8; usize::from(header_size)];
        hdr[0..4].copy_from_slice(b"LASF");
        hdr[24] = 1;
        hdr[25] = version_minor;
        hdr[94..96].copy_from_slice(&header_size.to_le_bytes());
        hdr[96..100].copy_from_slice(&point_data_offset.to_le_bytes());
        hdr[100..104].copy_from_slice(&num_vlrs.to_le_bytes());
        hdr[104] = if compress {
            point_format | LAZ_COMPRESSION_BIT
        } else {
            point_format
        };
        hdr[105..107].copy_from_slice(&record_len.to_le_bytes());

        if version_minor == 4 {
            let count_u64 = samples.len() as u64;
            hdr[247..255].copy_from_slice(&count_u64.to_le_bytes());
        } else {
            let count_u32 = samples.len() as u32;
            hdr[107..111].copy_from_slice(&count_u32.to_le_bytes());
        }

        hdr[131..139].copy_from_slice(&scale[0].to_le_bytes());
        hdr[139..147].copy_from_slice(&scale[1].to_le_bytes());
        hdr[147..155].copy_from_slice(&scale[2].to_le_bytes());
        hdr[155..163].copy_from_slice(&offset[0].to_le_bytes());
        hdr[163..171].copy_from_slice(&offset[1].to_le_bytes());
        hdr[171..179].copy_from_slice(&offset[2].to_le_bytes());
        hdr[179..187].copy_from_slice(&max_p[0].to_le_bytes());
        hdr[187..195].copy_from_slice(&min_p[0].to_le_bytes());
        hdr[195..203].copy_from_slice(&max_p[1].to_le_bytes());
        hdr[203..211].copy_from_slice(&min_p[1].to_le_bytes());
        hdr[211..219].copy_from_slice(&max_p[2].to_le_bytes());
        hdr[219..227].copy_from_slice(&min_p[2].to_le_bytes());

        let mut out = Vec::with_capacity(
            hdr.len() + vlr_bytes.len() + samples.len() * usize::from(record_len),
        );
        out.extend_from_slice(&hdr);
        out.extend_from_slice(&vlr_bytes);
        if let Some(laz_vlr) = laz_vlr_opt {
            let mut cursor = Cursor::new(out);
            cursor.set_position(u64::from(point_data_offset));
            {
                let mut compressor =
                    LasZipCompressor::new(&mut cursor, laz_vlr).map_err(|err| {
                        CivilError::InvalidLas(format!("failed creating LasZipCompressor: {err}"))
                    })?;
                for rec in &raw_records {
                    compressor.compress_one(rec).map_err(|err| {
                        CivilError::InvalidLas(format!("failed compressing LAZ point: {err}"))
                    })?;
                }
                compressor.done().map_err(|err| {
                    CivilError::InvalidLas(format!("failed finalizing LAZ stream: {err}"))
                })?;
            }
            Ok(cursor.into_inner())
        } else {
            for rec in &raw_records {
                out.extend_from_slice(rec);
            }
            Ok(out)
        }
    }

    fn drain_chunks<R: std::io::Read + std::io::Seek + Send + Sync + 'static>(
        reader: &mut LazStreamReader<R>,
        chunk_size: usize,
    ) -> Result<Vec<PointSample>, CivilError> {
        let mut all = Vec::new();
        loop {
            let chunk = reader.read_chunk(chunk_size)?;
            if chunk.is_empty() {
                break;
            }
            assert!(chunk.len() <= chunk_size);
            all.extend(chunk);
        }
        Ok(all)
    }

    #[test]
    fn streams_compressed_laz_12_format_2_full_and_filtered() -> Result<(), CivilError> {
        let offset = [500_000.0, 4_000_000.0, 0.0];
        let scale = [0.001, 0.001, 0.001];
        let mut expected = Vec::with_capacity(48);
        for i in 0..48usize {
            expected.push(PointSample {
                xyz_m: [
                    offset[0] + (i as f64) * 1.25,
                    offset[1] + (i as f64) * 2.5,
                    15.0 + (i as f64) * 0.125,
                ],
                intensity: 500 + (i as u16) * 23,
                classification: if i % 3 == 0 { LAS_GROUND_CLASS } else { 5 },
                rgb: [(i * 5) as u8, (255 - i * 4) as u8, (i * 3 + 17) as u8],
            });
        }

        let laz_bytes = build_synthetic_las_or_laz(2, 2, true, scale, offset, &expected)?;
        let mut reader = LazStreamReader::open(Cursor::new(laz_bytes.clone()))?;
        assert!(reader.is_compressed());
        assert_eq!(reader.header().version_major, 1);
        assert_eq!(reader.header().version_minor, 2);
        assert_eq!(reader.header().point_data_format, 2);
        assert_eq!(reader.header().point_count, expected.len() as u64);
        assert_eq!(reader.vlrs().len(), 1);
        assert_eq!(reader.vlrs()[0].record_id, LASZIP_VLR_RECORD_ID);

        let streamed = drain_chunks(&mut reader, 7)?;
        assert_eq!(reader.total_records_read(), expected.len() as u64);
        assert_eq!(streamed.len(), expected.len());
        for (actual, want) in streamed.iter().zip(expected.iter()) {
            for k in 0..3 {
                assert!((actual.xyz_m[k] - want.xyz_m[k]).abs() < 1e-6);
            }
            assert_eq!(actual.intensity, want.intensity);
            assert_eq!(actual.classification, want.classification);
            assert_eq!(actual.rgb, want.rgb);
        }
        let inner = reader.into_inner();
        assert_eq!(inner.into_inner().len(), laz_bytes.len());

        // Filtered read: ground_only + stride 2 + max_points 5.
        let filter = LasFilter {
            ground_only: true,
            stride: 2,
            max_points: Some(5),
        };
        let mut filtered_reader =
            LazStreamReader::open_with_filter(Cursor::new(laz_bytes), filter)?;
        let filtered = drain_chunks(&mut filtered_reader, 2)?;
        assert_eq!(filtered.len(), 5);
        let expected_filtered: Vec<&PointSample> = expected
            .iter()
            .filter(|s| s.classification == LAS_GROUND_CLASS)
            .step_by(2)
            .take(5)
            .collect();
        for (actual, want) in filtered.iter().zip(expected_filtered.iter()) {
            for k in 0..3 {
                assert!((actual.xyz_m[k] - want.xyz_m[k]).abs() < 1e-6);
            }
            assert_eq!(actual.intensity, want.intensity);
            assert_eq!(actual.classification, want.classification);
            assert_eq!(actual.rgb, want.rgb);
        }
        Ok(())
    }

    #[test]
    fn streams_compressed_laz_14_format_7_full_and_filtered() -> Result<(), CivilError> {
        let offset = [600_000.0, 5_000_000.0, 100.0];
        let scale = [0.001, 0.001, 0.001];
        let mut expected = Vec::with_capacity(40);
        for i in 0..40usize {
            let class_code = if i % 2 == 0 {
                LAS_GROUND_CLASS
            } else {
                // LAS 1.4 extended classification code > 31.
                64 + (i % 10) as u8
            };
            expected.push(PointSample {
                xyz_m: [
                    offset[0] + (i as f64) * 0.75,
                    offset[1] + (i as f64) * 1.5,
                    offset[2] + (i as f64) * 0.05,
                ],
                intensity: 1_000 + (i as u16) * 41,
                classification: class_code,
                rgb: [(i * 6) as u8, (100 + i * 3) as u8, (220 - i * 4) as u8],
            });
        }

        let laz_bytes = build_synthetic_las_or_laz(4, 7, true, scale, offset, &expected)?;
        let mut reader = LazStreamReader::open(Cursor::new(laz_bytes.clone()))?;
        assert!(reader.is_compressed());
        assert_eq!(reader.header().version_minor, 4);
        assert_eq!(reader.header().point_data_format, 7);
        assert_eq!(reader.header().point_record_length, 36);
        assert_eq!(reader.header().point_count, expected.len() as u64);

        let streamed = drain_chunks(&mut reader, 9)?;
        assert_eq!(reader.total_records_read(), expected.len() as u64);
        assert_eq!(streamed.len(), expected.len());
        for (actual, want) in streamed.iter().zip(expected.iter()) {
            for k in 0..3 {
                assert!((actual.xyz_m[k] - want.xyz_m[k]).abs() < 1e-6);
            }
            assert_eq!(actual.intensity, want.intensity);
            assert_eq!(actual.classification, want.classification);
            assert_eq!(actual.rgb, want.rgb);
        }

        let filter = LasFilter {
            ground_only: true,
            stride: 3,
            max_points: Some(4),
        };
        let mut filtered_reader =
            LazStreamReader::open_with_filter(Cursor::new(laz_bytes), filter)?;
        let filtered = drain_chunks(&mut filtered_reader, 3)?;
        assert_eq!(filtered.len(), 4);
        let expected_filtered: Vec<&PointSample> = expected
            .iter()
            .filter(|s| s.classification == LAS_GROUND_CLASS)
            .step_by(3)
            .take(4)
            .collect();
        for (actual, want) in filtered.iter().zip(expected_filtered.iter()) {
            for k in 0..3 {
                assert!((actual.xyz_m[k] - want.xyz_m[k]).abs() < 1e-6);
            }
            assert_eq!(actual.intensity, want.intensity);
            assert_eq!(actual.classification, want.classification);
            assert_eq!(actual.rgb, want.rgb);
        }
        Ok(())
    }

    #[test]
    fn falls_back_to_uncompressed_las_12_and_14() -> Result<(), CivilError> {
        let scale = [0.001, 0.001, 0.001];
        let offset = [100.0, 200.0, 10.0];
        let samples = vec![
            PointSample {
                xyz_m: [101.25, 202.5, 11.125],
                intensity: 320,
                classification: LAS_GROUND_CLASS,
                rgb: [12, 34, 56],
            },
            PointSample {
                xyz_m: [103.5, 204.75, 12.25],
                intensity: 640,
                classification: 6,
                rgb: [78, 90, 112],
            },
        ];

        let las_12 = build_synthetic_las_or_laz(2, 2, false, scale, offset, &samples)?;
        let mut r12 = LazStreamReader::open(Cursor::new(las_12))?;
        assert!(!r12.is_compressed());
        assert_eq!(r12.header().point_data_format, 2);
        let out12 = drain_chunks(&mut r12, 8)?;
        assert_eq!(out12.len(), samples.len());
        for (a, b) in out12.iter().zip(samples.iter()) {
            for k in 0..3 {
                assert!((a.xyz_m[k] - b.xyz_m[k]).abs() < 1e-6);
            }
            assert_eq!(a.intensity, b.intensity);
            assert_eq!(a.classification, b.classification);
            assert_eq!(a.rgb, b.rgb);
        }

        let las_14 = build_synthetic_las_or_laz(4, 7, false, scale, offset, &samples)?;
        let mut r14 = LazStreamReader::open(Cursor::new(las_14))?;
        assert!(!r14.is_compressed());
        assert_eq!(r14.header().version_minor, 4);
        assert_eq!(r14.header().point_data_format, 7);
        let out14 = drain_chunks(&mut r14, 1)?;
        assert_eq!(out14.len(), samples.len());
        for (a, b) in out14.iter().zip(samples.iter()) {
            for k in 0..3 {
                assert!((a.xyz_m[k] - b.xyz_m[k]).abs() < 1e-6);
            }
            assert_eq!(a.intensity, b.intensity);
            assert_eq!(a.classification, b.classification);
            assert_eq!(a.rgb, b.rgb);
        }
        Ok(())
    }

    #[test]
    fn rejects_malformed_headers_and_missing_laszip_vlr() {
        // Truncated header.
        assert!(matches!(
            LazStreamReader::open(Cursor::new(b"LASF".to_vec())),
            Err(CivilError::InvalidLas(_))
        ));

        // Invalid signature.
        let mut bad_sig = vec![0u8; 227];
        bad_sig[0..4].copy_from_slice(b"NOPE");
        assert!(matches!(
            LazStreamReader::open(Cursor::new(bad_sig)),
            Err(CivilError::InvalidLas(_))
        ));

        // Zero stride filter.
        let zero_stride = LasFilter {
            ground_only: false,
            stride: 0,
            max_points: None,
        };
        assert!(matches!(
            LazStreamReader::open_with_filter(Cursor::new(vec![0u8; 227]), zero_stride),
            Err(CivilError::InvalidLas(_))
        ));

        // Compressed bit set without LASzip VLR.
        let mut missing_vlr = vec![0u8; 227];
        missing_vlr[0..4].copy_from_slice(b"LASF");
        missing_vlr[24] = 1;
        missing_vlr[25] = 2;
        missing_vlr[94..96].copy_from_slice(&227u16.to_le_bytes());
        missing_vlr[96..100].copy_from_slice(&227u32.to_le_bytes());
        missing_vlr[104] = 2 | LAZ_COMPRESSION_BIT;
        missing_vlr[105..107].copy_from_slice(&26u16.to_le_bytes());
        missing_vlr[131..139].copy_from_slice(&0.001f64.to_le_bytes());
        missing_vlr[139..147].copy_from_slice(&0.001f64.to_le_bytes());
        missing_vlr[147..155].copy_from_slice(&0.001f64.to_le_bytes());
        assert!(matches!(
            LazStreamReader::open(Cursor::new(missing_vlr)),
            Err(CivilError::InvalidLas(_))
        ));

        // Extended format 7 declared in LAS 1.2 header.
        let mut bad_ext_ver = vec![0u8; 227];
        bad_ext_ver[0..4].copy_from_slice(b"LASF");
        bad_ext_ver[24] = 1;
        bad_ext_ver[25] = 2;
        bad_ext_ver[94..96].copy_from_slice(&227u16.to_le_bytes());
        bad_ext_ver[96..100].copy_from_slice(&227u32.to_le_bytes());
        bad_ext_ver[104] = 7;
        bad_ext_ver[105..107].copy_from_slice(&36u16.to_le_bytes());
        bad_ext_ver[131..139].copy_from_slice(&0.001f64.to_le_bytes());
        bad_ext_ver[139..147].copy_from_slice(&0.001f64.to_le_bytes());
        bad_ext_ver[147..155].copy_from_slice(&0.001f64.to_le_bytes());
        assert!(matches!(
            LazStreamReader::open(Cursor::new(bad_ext_ver)),
            Err(CivilError::InvalidLas(_))
        ));
    }
}
