//! Compressed chunked BLAKE3 Merkle framing and bounded-RAM frame reassembly.

use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::sync::atomic::{AtomicU64, Ordering};

use bytes::{Buf as _, BufMut as _, Bytes, BytesMut};
use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use serde::{Deserialize, Serialize};

use crate::error::SyncError;

/// Maximum permitted byte size of a single wire delta chunk (4 MiB).
pub const CHUNK_MAX_BYTES: usize = 4 * 1024 * 1024;

/// Default per-frame RAM budget enforced during chunked frame reassembly (256 MiB).
pub const DEFAULT_RAM_BUDGET_BYTES: u64 = 256 * 1024 * 1024;

const CHUNK_WIRE_MAGIC: [u8; 4] = *b"AECK";
const CHUNK_WIRE_HEADER_LEN: usize = 4 + 16 + 4 + 32 + 4;
const PREALLOC_CAP_BYTES: usize = 1024 * 1024;

static FRAME_ID_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Compression codec applied to a delta frame stream before slicing into chunks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompressionCodec {
    /// Uncompressed raw payload bytes.
    None,
    /// Raw Deflate stream encoded via pure-Rust `miniz_oxide`.
    Deflate,
}

/// Framing header initializing a compressed, Merkle-verified chunked delta transfer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeltaFrameHeader {
    /// Unique 128-bit frame identifier shared by all chunks in this transfer.
    pub frame_id: [u8; 16],
    /// BLAKE3 digest over the full uncompressed payload bytes.
    pub full_blake3: [u8; 32],
    /// Binary BLAKE3 Merkle root computed over the ordered per-chunk BLAKE3 digests.
    pub merkle_root: [u8; 32],
    /// Total compressed byte length summed across all chunks.
    pub total_compressed_len: u64,
    /// Total uncompressed byte length of the reconstructed payload.
    pub total_uncompressed_len: u64,
    /// Expected number of ordered chunks (`0..chunk_count`).
    pub chunk_count: u32,
    /// Compression codec applied prior to chunk slicing.
    pub codec: CompressionCodec,
}

/// Sequence-numbered compressed chunk carrying its own BLAKE3 integrity digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeltaChunk {
    /// Parent frame identifier matching [`DeltaFrameHeader::frame_id`].
    pub frame_id: [u8; 16],
    /// Zero-based sequential chunk index (`0..chunk_count`).
    pub seq: u32,
    /// BLAKE3 digest over `payload`.
    pub chunk_blake3: [u8; 32],
    /// Raw or compressed slice bytes (`len <= CHUNK_MAX_BYTES`).
    pub payload: Vec<u8>,
}

impl DeltaChunk {
    /// Serializes this chunk into a compact binary wire frame (`AECK || header || payload`).
    pub fn to_wire_bytes(&self) -> Result<Bytes, SyncError> {
        if self.payload.len() > CHUNK_MAX_BYTES {
            return Err(SyncError::ChunkIntegrity(format!(
                "chunk {} payload size {} exceeds CHUNK_MAX_BYTES ({CHUNK_MAX_BYTES})",
                self.seq,
                self.payload.len()
            )));
        }
        let payload_len = u32::try_from(self.payload.len()).map_err(|_| {
            SyncError::ChunkIntegrity("chunk payload length exceeds u32::MAX".to_owned())
        })?;
        let total_len = CHUNK_WIRE_HEADER_LEN
            .checked_add(self.payload.len())
            .ok_or_else(|| {
                SyncError::ChunkIntegrity("chunk wire frame length overflow".to_owned())
            })?;
        let mut buf = BytesMut::with_capacity(total_len);
        buf.put_slice(&CHUNK_WIRE_MAGIC);
        buf.put_slice(&self.frame_id);
        buf.put_u32(self.seq);
        buf.put_slice(&self.chunk_blake3);
        buf.put_u32(payload_len);
        buf.put_slice(&self.payload);
        Ok(buf.freeze())
    }

    /// Parses a binary wire frame produced by [`Self::to_wire_bytes`].
    pub fn from_wire_bytes(mut data: Bytes) -> Result<Self, SyncError> {
        if data.remaining() < CHUNK_WIRE_HEADER_LEN {
            return Err(SyncError::ChunkIntegrity(format!(
                "truncated binary chunk frame: expected at least {CHUNK_WIRE_HEADER_LEN} bytes, got {}",
                data.remaining()
            )));
        }
        let mut magic = [0_u8; 4];
        data.copy_to_slice(&mut magic);
        if magic != CHUNK_WIRE_MAGIC {
            return Err(SyncError::ChunkIntegrity(
                "invalid binary chunk magic header".to_owned(),
            ));
        }
        let mut frame_id = [0_u8; 16];
        data.copy_to_slice(&mut frame_id);
        let seq = data.get_u32();
        let mut chunk_blake3 = [0_u8; 32];
        data.copy_to_slice(&mut chunk_blake3);
        let payload_len = data.get_u32() as usize;
        if payload_len > CHUNK_MAX_BYTES {
            return Err(SyncError::ChunkIntegrity(format!(
                "chunk {seq} wire payload size {payload_len} exceeds CHUNK_MAX_BYTES ({CHUNK_MAX_BYTES})"
            )));
        }
        if data.remaining() != payload_len {
            return Err(SyncError::ChunkIntegrity(format!(
                "chunk {seq} payload length mismatch: header declares {payload_len} bytes, got {}",
                data.remaining()
            )));
        }
        let payload = data.to_vec();
        Ok(Self {
            frame_id,
            seq,
            chunk_blake3,
            payload,
        })
    }
}

/// Computes a domain-separated binary BLAKE3 Merkle root over ordered chunk digests.
pub fn compute_merkle_root(chunk_digests: &[[u8; 32]]) -> [u8; 32] {
    if chunk_digests.is_empty() {
        return *blake3::hash(b"aecr-sync:merkle:empty").as_bytes();
    }
    let mut level: Vec<[u8; 32]> = chunk_digests.iter().map(hash_merkle_leaf).collect();
    while level.len() > 1 {
        let mut next = Vec::with_capacity(level.len().div_ceil(2));
        for pair in level.chunks(2) {
            match pair {
                [left, right] => next.push(hash_merkle_node(left, right)),
                [left] => next.push(hash_merkle_node(left, left)),
                _ => {}
            }
        }
        level = next;
    }
    if let Some(root) = level.into_iter().next() {
        root
    } else {
        *blake3::hash(b"aecr-sync:merkle:empty").as_bytes()
    }
}

/// Encoder that compresses payloads and slices them into Merkle-verified [`DeltaChunk`] frames.
#[derive(Debug, Clone, Copy, Default)]
pub struct ChunkedFrameEncoder;

impl ChunkedFrameEncoder {
    /// Compresses `payload` with `codec`, splits it into `<= chunk_size` chunks, and computes
    /// per-chunk BLAKE3 digests, binary Merkle root, and full uncompressed BLAKE3 digest.
    pub fn encode(
        payload: &[u8],
        chunk_size: usize,
        codec: CompressionCodec,
    ) -> Result<(DeltaFrameHeader, Vec<DeltaChunk>), SyncError> {
        let full_blake3 = *blake3::hash(payload).as_bytes();
        let compressed = compress_payload(payload, codec)?;
        let frame_id = next_frame_id(
            &full_blake3,
            payload.len() as u64,
            compressed.len() as u64,
            codec,
        );
        slice_compressed_frame(
            frame_id,
            full_blake3,
            payload.len() as u64,
            &compressed,
            chunk_size,
            codec,
        )
    }

    /// Encodes `payload` using an explicit caller-supplied `frame_id`.
    pub fn encode_with_frame_id(
        frame_id: [u8; 16],
        payload: &[u8],
        chunk_size: usize,
        codec: CompressionCodec,
    ) -> Result<(DeltaFrameHeader, Vec<DeltaChunk>), SyncError> {
        let full_blake3 = *blake3::hash(payload).as_bytes();
        let compressed = compress_payload(payload, codec)?;
        slice_compressed_frame(
            frame_id,
            full_blake3,
            payload.len() as u64,
            &compressed,
            chunk_size,
            codec,
        )
    }
}

/// Stateful per-frame reassembler enforcing RAM budgets, chunk hashes, Merkle root, and
/// zip-bomb-bounded decompression.
#[derive(Debug, Clone)]
pub struct ChunkedFrameAssembler {
    header: DeltaFrameHeader,
    max_ram_budget_bytes: u64,
    received_compressed_len: u64,
    chunks: BTreeMap<u32, VerifiedChunk>,
}

#[derive(Debug, Clone)]
struct VerifiedChunk {
    digest: [u8; 32],
    payload: Vec<u8>,
}

impl ChunkedFrameAssembler {
    /// Validates `header` against `max_ram_budget_bytes` BEFORE allocating chunk buffers.
    pub fn new(header: DeltaFrameHeader, max_ram_budget_bytes: u64) -> Result<Self, SyncError> {
        if header.total_uncompressed_len > max_ram_budget_bytes {
            return Err(SyncError::BudgetExceeded {
                requested: header.total_uncompressed_len,
                limit: max_ram_budget_bytes,
            });
        }
        if header.total_compressed_len > max_ram_budget_bytes {
            return Err(SyncError::BudgetExceeded {
                requested: header.total_compressed_len,
                limit: max_ram_budget_bytes,
            });
        }
        if header.codec == CompressionCodec::None
            && header.total_compressed_len != header.total_uncompressed_len
        {
            return Err(SyncError::ChunkIntegrity(format!(
                "uncompressed header length mismatch: compressed {} != uncompressed {}",
                header.total_compressed_len, header.total_uncompressed_len
            )));
        }
        if header.total_compressed_len == 0 && header.chunk_count != 0 {
            return Err(SyncError::ChunkIntegrity(format!(
                "empty compressed stream cannot declare chunk_count={}",
                header.chunk_count
            )));
        }
        if header.total_compressed_len > 0 && header.chunk_count == 0 {
            return Err(SyncError::ChunkIntegrity(
                "non-empty compressed stream must declare chunk_count >= 1".to_owned(),
            ));
        }
        if u64::from(header.chunk_count) > header.total_compressed_len {
            return Err(SyncError::ChunkIntegrity(format!(
                "chunk_count {} exceeds total_compressed_len {}",
                header.chunk_count, header.total_compressed_len
            )));
        }
        let max_possible = u64::from(header.chunk_count).saturating_mul(CHUNK_MAX_BYTES as u64);
        if header.total_compressed_len > max_possible {
            return Err(SyncError::ChunkIntegrity(format!(
                "total_compressed_len {} exceeds chunk_count {} * CHUNK_MAX_BYTES",
                header.total_compressed_len, header.chunk_count
            )));
        }

        Ok(Self {
            header,
            max_ram_budget_bytes,
            received_compressed_len: 0,
            chunks: BTreeMap::new(),
        })
    }

    /// Returns the validated [`DeltaFrameHeader`] for this transfer.
    #[inline]
    pub const fn header(&self) -> &DeltaFrameHeader {
        &self.header
    }

    /// Returns the per-frame RAM budget ceiling enforced by this assembler.
    #[inline]
    pub const fn max_ram_budget_bytes(&self) -> u64 {
        self.max_ram_budget_bytes
    }

    /// Returns the count of verified chunks received so far.
    #[inline]
    pub fn received_chunks(&self) -> u32 {
        u32::try_from(self.chunks.len()).unwrap_or(u32::MAX)
    }

    /// Returns `true` once every chunk `0..chunk_count` has been received and verified.
    #[inline]
    pub fn is_complete(&self) -> bool {
        self.chunks.len() == self.header.chunk_count as usize
            && self.received_compressed_len == self.header.total_compressed_len
    }

    /// Verifies `chunk` framing and BLAKE3 digest before storing it in the in-flight frame.
    pub fn push_chunk(&mut self, chunk: DeltaChunk) -> Result<(), SyncError> {
        if chunk.frame_id != self.header.frame_id {
            return Err(SyncError::ChunkIntegrity(
                "chunk frame_id does not match header".to_owned(),
            ));
        }
        if chunk.seq >= self.header.chunk_count {
            return Err(SyncError::ChunkIntegrity(format!(
                "chunk seq {} out of range 0..{}",
                chunk.seq, self.header.chunk_count
            )));
        }
        if self.chunks.contains_key(&chunk.seq) {
            return Err(SyncError::ChunkIntegrity(format!(
                "duplicate chunk seq {}",
                chunk.seq
            )));
        }
        if chunk.payload.is_empty() {
            return Err(SyncError::ChunkIntegrity(format!(
                "chunk {} payload must not be empty",
                chunk.seq
            )));
        }
        if chunk.payload.len() > CHUNK_MAX_BYTES {
            return Err(SyncError::ChunkIntegrity(format!(
                "chunk {} size {} exceeds CHUNK_MAX_BYTES ({CHUNK_MAX_BYTES})",
                chunk.seq,
                chunk.payload.len()
            )));
        }

        let next_len = self
            .received_compressed_len
            .checked_add(chunk.payload.len() as u64)
            .ok_or_else(|| {
                SyncError::ChunkIntegrity("compressed byte length overflow".to_owned())
            })?;
        if next_len > self.header.total_compressed_len {
            return Err(SyncError::ChunkIntegrity(format!(
                "accumulated chunk bytes {next_len} exceed header total_compressed_len {}",
                self.header.total_compressed_len
            )));
        }

        let actual_digest = *blake3::hash(&chunk.payload).as_bytes();
        if actual_digest != chunk.chunk_blake3 {
            return Err(SyncError::ChunkIntegrity(format!(
                "chunk {} blake3 digest mismatch",
                chunk.seq
            )));
        }

        self.chunks.insert(
            chunk.seq,
            VerifiedChunk {
                digest: actual_digest,
                payload: chunk.payload,
            },
        );
        self.received_compressed_len = next_len;
        Ok(())
    }

    /// Verifies completeness, Merkle root, bounded decompression, and full uncompressed BLAKE3.
    pub fn finish(self) -> Result<Vec<u8>, SyncError> {
        if self.chunks.len() != self.header.chunk_count as usize {
            return Err(SyncError::ChunkIntegrity(format!(
                "incomplete frame: received {} of {} chunks",
                self.chunks.len(),
                self.header.chunk_count
            )));
        }
        if self.received_compressed_len != self.header.total_compressed_len {
            return Err(SyncError::ChunkIntegrity(format!(
                "compressed byte length mismatch: expected {}, got {}",
                self.header.total_compressed_len, self.received_compressed_len
            )));
        }

        let mut digests = Vec::with_capacity(self.chunks.len());
        let mut ordered_payloads = Vec::with_capacity(self.chunks.len());
        for (expected_seq, (seq, verified)) in self.chunks.into_iter().enumerate() {
            if seq as usize != expected_seq {
                return Err(SyncError::ChunkIntegrity(format!(
                    "missing chunk seq {expected_seq}"
                )));
            }
            digests.push(verified.digest);
            ordered_payloads.push(verified.payload);
        }

        let actual_merkle = compute_merkle_root(&digests);
        if actual_merkle != self.header.merkle_root {
            return Err(SyncError::ChunkIntegrity(
                "frame merkle_root mismatch".to_owned(),
            ));
        }

        let uncompressed = decompress_bounded(
            ordered_payloads,
            self.header.codec,
            self.header.total_uncompressed_len,
            self.max_ram_budget_bytes,
        )?;

        let actual_full = *blake3::hash(&uncompressed).as_bytes();
        if actual_full != self.header.full_blake3 {
            return Err(SyncError::ChunkIntegrity(
                "uncompressed full_blake3 digest mismatch".to_owned(),
            ));
        }

        Ok(uncompressed)
    }
}

fn compress_payload(payload: &[u8], codec: CompressionCodec) -> Result<Vec<u8>, SyncError> {
    match codec {
        CompressionCodec::None => Ok(payload.to_vec()),
        CompressionCodec::Deflate => {
            let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
            encoder
                .write_all(payload)
                .map_err(|err| SyncError::ChunkIntegrity(format!("deflate encode error: {err}")))?;
            encoder
                .finish()
                .map_err(|err| SyncError::ChunkIntegrity(format!("deflate finish error: {err}")))
        }
    }
}

fn slice_compressed_frame(
    frame_id: [u8; 16],
    full_blake3: [u8; 32],
    total_uncompressed_len: u64,
    compressed: &[u8],
    chunk_size: usize,
    codec: CompressionCodec,
) -> Result<(DeltaFrameHeader, Vec<DeltaChunk>), SyncError> {
    if chunk_size == 0 || chunk_size > CHUNK_MAX_BYTES {
        return Err(SyncError::ChunkIntegrity(format!(
            "chunk_size {chunk_size} must be in 1..={CHUNK_MAX_BYTES}"
        )));
    }
    let chunk_count_usize = compressed.chunks(chunk_size).len();
    let chunk_count = u32::try_from(chunk_count_usize)
        .map_err(|_| SyncError::ChunkIntegrity("chunk_count exceeds u32::MAX".to_owned()))?;
    let mut digests = Vec::with_capacity(chunk_count_usize);
    let mut chunks = Vec::with_capacity(chunk_count_usize);
    for (idx, slice) in compressed.chunks(chunk_size).enumerate() {
        let seq = u32::try_from(idx)
            .map_err(|_| SyncError::ChunkIntegrity("chunk seq exceeds u32::MAX".to_owned()))?;
        let chunk_blake3 = *blake3::hash(slice).as_bytes();
        digests.push(chunk_blake3);
        chunks.push(DeltaChunk {
            frame_id,
            seq,
            chunk_blake3,
            payload: slice.to_vec(),
        });
    }
    let merkle_root = compute_merkle_root(&digests);
    let header = DeltaFrameHeader {
        frame_id,
        full_blake3,
        merkle_root,
        total_compressed_len: compressed.len() as u64,
        total_uncompressed_len,
        chunk_count,
        codec,
    };
    Ok((header, chunks))
}

fn decompress_bounded(
    ordered_payloads: Vec<Vec<u8>>,
    codec: CompressionCodec,
    total_uncompressed_len: u64,
    max_ram_budget_bytes: u64,
) -> Result<Vec<u8>, SyncError> {
    let cap = usize::try_from(total_uncompressed_len).map_err(|_| SyncError::BudgetExceeded {
        requested: total_uncompressed_len,
        limit: max_ram_budget_bytes,
    })?;
    match codec {
        CompressionCodec::None => {
            let mut out = Vec::with_capacity(cap.min(PREALLOC_CAP_BYTES));
            for chunk in ordered_payloads {
                out.extend_from_slice(&chunk);
            }
            if out.len() as u64 != total_uncompressed_len {
                return Err(SyncError::ChunkIntegrity(format!(
                    "uncompressed length mismatch: expected {total_uncompressed_len}, got {}",
                    out.len()
                )));
            }
            Ok(out)
        }
        CompressionCodec::Deflate => {
            let max_read =
                total_uncompressed_len
                    .checked_add(1)
                    .ok_or(SyncError::BudgetExceeded {
                        requested: u64::MAX,
                        limit: max_ram_budget_bytes,
                    })?;
            let reader = ChunkSliceReader::new(ordered_payloads);
            let mut decoder = DeflateDecoder::new(reader);
            let mut out = Vec::with_capacity(cap.min(PREALLOC_CAP_BYTES));
            decoder
                .by_ref()
                .take(max_read)
                .read_to_end(&mut out)
                .map_err(|err| SyncError::ChunkIntegrity(format!("deflate decode error: {err}")))?;
            if out.len() as u64 > total_uncompressed_len {
                return Err(SyncError::BudgetExceeded {
                    requested: out.len() as u64,
                    limit: total_uncompressed_len,
                });
            }
            if out.len() as u64 != total_uncompressed_len {
                return Err(SyncError::ChunkIntegrity(format!(
                    "decompressed length mismatch: expected {total_uncompressed_len}, got {}",
                    out.len()
                )));
            }
            Ok(out)
        }
    }
}

struct ChunkSliceReader {
    chunks: Vec<Vec<u8>>,
    chunk_idx: usize,
    offset: usize,
}

impl ChunkSliceReader {
    const fn new(chunks: Vec<Vec<u8>>) -> Self {
        Self {
            chunks,
            chunk_idx: 0,
            offset: 0,
        }
    }
}

impl std::io::Read for ChunkSliceReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        while self.chunk_idx < self.chunks.len() {
            let Some(chunk) = self.chunks.get(self.chunk_idx) else {
                break;
            };
            if self.offset < chunk.len() {
                let avail = &chunk[self.offset..];
                let n = avail.len().min(buf.len());
                buf[..n].copy_from_slice(&avail[..n]);
                self.offset += n;
                return Ok(n);
            }
            if let Some(slot) = self.chunks.get_mut(self.chunk_idx) {
                *slot = Vec::new();
            }
            self.chunk_idx += 1;
            self.offset = 0;
        }
        Ok(0)
    }
}

fn next_frame_id(
    full_blake3: &[u8; 32],
    uncompressed_len: u64,
    compressed_len: u64,
    codec: CompressionCodec,
) -> [u8; 16] {
    let seq = FRAME_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"aecr-sync:frame-id");
    hasher.update(&seq.to_le_bytes());
    hasher.update(full_blake3);
    hasher.update(&uncompressed_len.to_le_bytes());
    hasher.update(&compressed_len.to_le_bytes());
    hasher.update(&[match codec {
        CompressionCodec::None => 0_u8,
        CompressionCodec::Deflate => 1_u8,
    }]);
    let digest = hasher.finalize();
    let mut out = [0_u8; 16];
    out.copy_from_slice(&digest.as_bytes()[..16]);
    out
}

fn hash_merkle_leaf(digest: &[u8; 32]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&[0x00]);
    hasher.update(digest);
    *hasher.finalize().as_bytes()
}

fn hash_merkle_node(left: &[u8; 32], right: &[u8; 32]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&[0x01]);
    hasher.update(left);
    hasher.update(right);
    *hasher.finalize().as_bytes()
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use aecr_pig::{
        ActorId, Command, CommandBus, ContentHash, ElementGuid, NodeId, NodeKind, NodePayload,
        PigNode,
    };
    use flate2::Compression;
    use flate2::write::DeflateEncoder;

    use super::{
        CHUNK_MAX_BYTES, ChunkedFrameAssembler, ChunkedFrameEncoder, CompressionCodec,
        DEFAULT_RAM_BUDGET_BYTES, DeltaChunk, DeltaFrameHeader, compute_merkle_root,
    };
    use crate::delta::{DeltaEnvelope, export_delta};
    use crate::error::SyncError;

    fn pseudo_random_ascii(seed: &[u8], len: usize) -> String {
        let mut raw = vec![0_u8; len];
        let mut hasher = blake3::Hasher::new();
        hasher.update(seed);
        hasher.finalize_xof().fill(&mut raw);
        const ALPHABET: &[u8; 64] =
            b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz_-";
        let mut out = String::with_capacity(len);
        for b in raw {
            let idx = (b & 0x3f) as usize;
            if let Some(&ch) = ALPHABET.get(idx) {
                out.push(ch as char);
            }
        }
        out
    }

    fn large_synthetic_delta_envelope(min_bytes: usize) -> Result<DeltaEnvelope, SyncError> {
        let mut bus = CommandBus::new();
        let alice = ActorId::new("alice");
        let per_node_chars = 950_000_usize;
        let mut cmds = Vec::new();
        for idx in 1_u64..=7_u64 {
            let text = pseudo_random_ascii(&idx.to_le_bytes(), per_node_chars);
            cmds.push(Command::UpsertNode {
                node: PigNode {
                    id: NodeId(idx),
                    guid: ElementGuid::from_seed(&idx.to_le_bytes()),
                    name: format!("elem_{idx}"),
                    kind: NodeKind::SolidFeature,
                    inputs: Vec::new(),
                    anchors: Vec::new(),
                    payload: NodePayload::CustomJson(serde_json::Value::String(text)),
                    content_hash: ContentHash::ZERO,
                },
            });
        }
        let _ = bus.apply_batch(alice, 1_000, cmds)?;
        let envelope = export_delta(&bus, ContentHash::ZERO)?;
        let encoded_len = envelope.to_json()?.len();
        assert!(encoded_len > min_bytes);
        Ok(envelope)
    }

    #[test]
    fn large_delta_envelope_multi_chunk_round_trip_and_wire_codec() -> Result<(), SyncError> {
        let envelope = large_synthetic_delta_envelope(5 * 1024 * 1024)?;
        let json = envelope.to_json()?;
        let raw_bytes = json.as_bytes();
        assert!(raw_bytes.len() > 5 * 1024 * 1024);

        // Deflate multi-chunk round-trip (1 MiB chunk size yields >= 4 chunks on high-entropy JSON).
        let (header, chunks) =
            ChunkedFrameEncoder::encode(raw_bytes, 1024 * 1024, CompressionCodec::Deflate)?;
        assert!(chunks.len() > 1);
        assert_eq!(header.chunk_count as usize, chunks.len());
        assert_eq!(header.total_uncompressed_len as usize, raw_bytes.len());

        let mut assembler = ChunkedFrameAssembler::new(header, DEFAULT_RAM_BUDGET_BYTES)?;
        // Feed chunks in reverse order to exercise out-of-order reassembly + wire binary round-trip.
        for chunk in chunks.into_iter().rev() {
            let wire = chunk.to_wire_bytes()?;
            let decoded_chunk = DeltaChunk::from_wire_bytes(wire)?;
            assembler.push_chunk(decoded_chunk)?;
        }
        assert!(assembler.is_complete());
        let restored_bytes = assembler.finish()?;
        assert_eq!(restored_bytes, raw_bytes);

        let restored_str = std::str::from_utf8(&restored_bytes)
            .map_err(|err| SyncError::ChunkIntegrity(err.to_string()))?;
        let restored_envelope = DeltaEnvelope::from_json(restored_str)?;
        assert_eq!(restored_envelope, envelope);

        // Uncompressed multi-chunk round-trip at max 4 MiB chunk boundary.
        let (raw_header, raw_chunks) =
            ChunkedFrameEncoder::encode(raw_bytes, CHUNK_MAX_BYTES, CompressionCodec::None)?;
        assert!(raw_chunks.len() >= 2);
        let mut raw_assembler = ChunkedFrameAssembler::new(raw_header, DEFAULT_RAM_BUDGET_BYTES)?;
        for chunk in raw_chunks {
            raw_assembler.push_chunk(chunk)?;
        }
        assert_eq!(raw_assembler.finish()?, raw_bytes);
        Ok(())
    }

    #[test]
    fn rejects_per_chunk_tamper_and_merkle_root_mismatch() -> Result<(), SyncError> {
        let payload = vec![b'A'; 300_000];
        let (header, chunks) =
            ChunkedFrameEncoder::encode(&payload, 64 * 1024, CompressionCodec::None)?;
        assert!(chunks.len() >= 4);

        // 1. Corrupting one payload byte without updating chunk_blake3 fails immediately on push_chunk.
        let mut asm_bad_chunk =
            ChunkedFrameAssembler::new(header.clone(), DEFAULT_RAM_BUDGET_BYTES)?;
        let mut tampered_chunk = chunks
            .first()
            .cloned()
            .ok_or_else(|| SyncError::ChunkIntegrity("missing chunk 0".to_owned()))?;
        if let Some(first_byte) = tampered_chunk.payload.first_mut() {
            *first_byte ^= 0x01;
        }
        assert!(matches!(
            asm_bad_chunk.push_chunk(tampered_chunk),
            Err(SyncError::ChunkIntegrity(msg)) if msg.contains("blake3 digest mismatch")
        ));

        // 2. Updating chunk_blake3 on tampered chunk fails Merkle root verification on finish().
        let mut asm_bad_merkle = ChunkedFrameAssembler::new(header, DEFAULT_RAM_BUDGET_BYTES)?;
        for (idx, mut chunk) in chunks.into_iter().enumerate() {
            if idx == 1 {
                if let Some(b) = chunk.payload.first_mut() {
                    *b ^= 0x01;
                }
                chunk.chunk_blake3 = *blake3::hash(&chunk.payload).as_bytes();
            }
            asm_bad_merkle.push_chunk(chunk)?;
        }
        assert!(matches!(
            asm_bad_merkle.finish(),
            Err(SyncError::ChunkIntegrity(msg)) if msg.contains("merkle_root mismatch")
        ));
        Ok(())
    }

    #[test]
    fn rejects_upfront_ram_budget_exceeded_and_zip_bomb_decompression() -> Result<(), SyncError> {
        let payload = vec![b'Z'; 4096];
        let (header, _chunks) =
            ChunkedFrameEncoder::encode(&payload, 1024, CompressionCodec::None)?;

        // Upfront uncompressed budget check rejects BEFORE allocating.
        assert!(matches!(
            ChunkedFrameAssembler::new(header.clone(), 2048),
            Err(SyncError::BudgetExceeded {
                requested: 4096,
                limit: 2048,
            })
        ));

        // Upfront compressed budget check rejects BEFORE allocating.
        let mut compressed_over_budget = header;
        compressed_over_budget.total_uncompressed_len = 1024;
        compressed_over_budget.total_compressed_len = 2048;
        compressed_over_budget.codec = CompressionCodec::Deflate;
        assert!(matches!(
            ChunkedFrameAssembler::new(compressed_over_budget, 1500),
            Err(SyncError::BudgetExceeded {
                requested: 2048,
                limit: 1500,
            })
        ));

        // Zip bomb: valid chunk digest + valid Merkle root claiming total_uncompressed_len=64,
        // while the Deflate stream expands to 512 KiB. Must stop at 65 bytes with BudgetExceeded.
        let bomb_raw = vec![0_u8; 512 * 1024];
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::best());
        enc.write_all(&bomb_raw)
            .map_err(|err| SyncError::ChunkIntegrity(err.to_string()))?;
        let bomb_compressed = enc
            .finish()
            .map_err(|err| SyncError::ChunkIntegrity(err.to_string()))?;
        let chunk_digest = *blake3::hash(&bomb_compressed).as_bytes();
        let merkle_root = compute_merkle_root(&[chunk_digest]);
        let frame_id = [9_u8; 16];
        let bomb_header = DeltaFrameHeader {
            frame_id,
            full_blake3: *blake3::hash(&bomb_raw).as_bytes(),
            merkle_root,
            total_compressed_len: bomb_compressed.len() as u64,
            total_uncompressed_len: 64,
            chunk_count: 1,
            codec: CompressionCodec::Deflate,
        };
        let mut bomb_asm = ChunkedFrameAssembler::new(bomb_header, DEFAULT_RAM_BUDGET_BYTES)?;
        bomb_asm.push_chunk(DeltaChunk {
            frame_id,
            seq: 0,
            chunk_blake3: chunk_digest,
            payload: bomb_compressed,
        })?;
        assert!(matches!(
            bomb_asm.finish(),
            Err(SyncError::BudgetExceeded {
                requested: 65,
                limit: 64,
            })
        ));
        Ok(())
    }
}
