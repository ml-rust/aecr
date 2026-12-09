//! Out-of-core RTE `f64` point-cloud Morton octree builder and LOD index.
//!
//! Partitions point streams across bounded disk-backed bucket files under a configurable
//! scratch directory, sorts each bucket by 63-bit interleaved 3D Morton code, emits
//! [`OctreeTile`] nodes with double-precision RTE origins (`tile_origin_m`) and dual
//! quantized local payloads (`local_xyz_f32` and `local_xyz_u16`), and tracks visible
//! tiles with a projected-error + LRU cache in [`OctreeLodIndex`].

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::error::CivilError;

const MORTON_AXIS_BITS: u32 = 21;
const MORTON_AXIS_MAX: u32 = (1u32 << MORTON_AXIS_BITS) - 1;
const MAX_OCTREE_DEPTH: u8 = 21;
const SPOOL_RECORD_BYTES: usize = 30;
const BUCKET_RECORD_BYTES: usize = 38;
const SPOOL_READ_CHUNK_POINTS: usize = 4096;
const MAX_OPEN_BUCKETS: usize = 64;

static NEXT_RUN_SEQ: AtomicU64 = AtomicU64::new(0);

/// Single 3D point cloud sample in world `f64` meters.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct PointSample {
    /// World coordinates `[x, y, z]` in meters (`m`).
    pub xyz_m: [f64; 3],
    /// Return intensity (`0..=65535`).
    pub intensity: u16,
    /// ASPRS classification code (`0..=255`).
    pub classification: u8,
    /// 8-bit sRGB color `[r, g, b]`.
    pub rgb: [u8; 3],
}

/// Leaf octree tile storing RTE double-precision origin and quantized local point payloads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OctreeTile {
    /// Unique sequential identifier of this tile within the built octree.
    pub tile_id: u64,
    /// Right-aligned Morton prefix at `depth` (`3 * depth` bits).
    pub morton_prefix: u64,
    /// Octree subdivision depth (`0` = root).
    pub depth: u8,
    /// Double-precision RTE center origin `[x, y, z]` in world meters (`m`).
    pub tile_origin_m: [f64; 3],
    /// Minimum world-space bounding corner `[x, y, z]` in meters (`m`).
    pub aabb_min_m: [f64; 3],
    /// Maximum world-space bounding corner `[x, y, z]` in meters (`m`).
    pub aabb_max_m: [f64; 3],
    /// Coordinates relative to `tile_origin_m` stored as single-precision `f32` meters.
    pub local_xyz_f32: Vec<[f32; 3]>,
    /// Coordinates quantized over `[aabb_min_m, aabb_max_m]` into `u16` `[0, 65535]`.
    pub local_xyz_u16: Vec<[u16; 3]>,
    /// Per-axis `u16` quantization step `(aabb_max_m - aabb_min_m) / 65535.0` in meters.
    pub tile_scale_m: [f64; 3],
    /// Return intensity for each point in the tile.
    pub intensity: Vec<u16>,
    /// ASPRS classification code for each point in the tile.
    pub classification: Vec<u8>,
    /// 8-bit sRGB color `[r, g, b]` for each point in the tile.
    #[serde(default)]
    pub rgb: Vec<[u8; 3]>,
}

impl OctreeTile {
    /// Returns the number of points stored in this tile.
    #[must_use]
    pub fn len(&self) -> usize {
        self.local_xyz_f32.len()
    }

    /// Returns `true` when this tile contains zero points.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.local_xyz_f32.is_empty()
    }

    /// Reconstructs world `f64` `[x, y, z]` coordinates at `idx` from `tile_origin_m + local_xyz_f32`.
    #[must_use]
    pub fn reconstruct_world_m(&self, idx: usize) -> Option<[f64; 3]> {
        let local = *self.local_xyz_f32.get(idx)?;
        Some([
            self.tile_origin_m[0] + f64::from(local[0]),
            self.tile_origin_m[1] + f64::from(local[1]),
            self.tile_origin_m[2] + f64::from(local[2]),
        ])
    }

    /// Reconstructs world `f64` `[x, y, z]` coordinates at `idx` from `aabb_min_m + local_xyz_u16 * tile_scale_m`.
    #[must_use]
    pub fn reconstruct_world_u16_m(&self, idx: usize) -> Option<[f64; 3]> {
        let q = *self.local_xyz_u16.get(idx)?;
        Some([
            self.aabb_min_m[0] + f64::from(q[0]) * self.tile_scale_m[0],
            self.aabb_min_m[1] + f64::from(q[1]) * self.tile_scale_m[1],
            self.aabb_min_m[2] + f64::from(q[2]) * self.tile_scale_m[2],
        ])
    }
}

/// Configuration for [`OutOfCoreOctreeBuilder`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OctreeBuildConfig {
    /// Maximum number of points stored per leaf [`OctreeTile`] (`>= 1`).
    pub max_points_per_tile: usize,
    /// Maximum octree subdivision depth (`0..=21`).
    pub max_depth: u8,
    /// Number of temporary disk-backed Morton bucket files (`>= 1`).
    pub bucket_count: usize,
    /// Scratch directory for temporary spool and bucket files.
    pub scratch_dir: PathBuf,
}

impl Default for OctreeBuildConfig {
    fn default() -> Self {
        Self {
            max_points_per_tile: 65_536,
            max_depth: 16,
            bucket_count: 64,
            scratch_dir: std::env::temp_dir().join("aecr_octree_scratch"),
        }
    }
}

impl OctreeBuildConfig {
    /// Validates builder parameters.
    pub fn validate(&self) -> Result<(), CivilError> {
        if self.max_points_per_tile == 0 {
            return Err(CivilError::InvalidTerrain(
                "octree max_points_per_tile must be >= 1".to_owned(),
            ));
        }
        if self.bucket_count == 0 {
            return Err(CivilError::InvalidTerrain(
                "octree bucket_count must be >= 1".to_owned(),
            ));
        }
        if self.max_depth > MAX_OCTREE_DEPTH {
            return Err(CivilError::InvalidTerrain(format!(
                "octree max_depth ({}) exceeds 21-bit Morton limit ({MAX_OCTREE_DEPTH})",
                self.max_depth
            )));
        }
        Ok(())
    }
}

/// Interleaves the lower 21 bits of `x`, `y`, and `z` into a 63-bit 3D Morton code.
#[must_use]
pub fn morton_encode_3d(x: u32, y: u32, z: u32) -> u64 {
    split_by_2(x) | (split_by_2(y) << 1) | (split_by_2(z) << 2)
}

#[inline]
fn split_by_2(v: u32) -> u64 {
    let mut x = u64::from(v & MORTON_AXIS_MAX);
    x = (x | (x << 32)) & 0x001F_0000_0000_FFFF;
    x = (x | (x << 16)) & 0x001F_0000_FF00_00FF;
    x = (x | (x << 8)) & 0x100F_00F0_0F00_F00F;
    x = (x | (x << 4)) & 0x10C3_0C30_C30C_30C3;
    x = (x | (x << 2)) & 0x1249_2492_4924_9249;
    x
}

/// Two-pass disk-backed chunked-bucket builder for RTE `f64` Morton octree tiles.
pub struct OutOfCoreOctreeBuilder {
    config: OctreeBuildConfig,
    guard: ScratchRunGuard,
    spool_path: PathBuf,
    spool_writer: Option<BufWriter<File>>,
    aabb_min_m: [f64; 3],
    aabb_max_m: [f64; 3],
    point_count: u64,
}

impl OutOfCoreOctreeBuilder {
    /// Creates a new out-of-core builder using `config.scratch_dir` for temporary storage.
    pub fn new(config: OctreeBuildConfig) -> Result<Self, CivilError> {
        config.validate()?;
        let guard = ScratchRunGuard::create(&config.scratch_dir)?;
        let spool_path = guard.run_dir.join("spool.bin");
        let spool_file = File::create(&spool_path).map_err(|err| {
            CivilError::InvalidTerrain(format!(
                "failed to create octree spool file '{}': {err}",
                spool_path.display()
            ))
        })?;
        Ok(Self {
            config,
            guard,
            spool_path,
            spool_writer: Some(BufWriter::new(spool_file)),
            aabb_min_m: [f64::INFINITY; 3],
            aabb_max_m: [f64::NEG_INFINITY; 3],
            point_count: 0,
        })
    }

    /// Streams one chunk of [`PointSample`] records to disk while updating global `f64` bounds.
    ///
    /// Never retains point slices in memory across chunks.
    pub fn push_chunk(&mut self, chunk: &[PointSample]) -> Result<(), CivilError> {
        let writer = self.spool_writer.as_mut().ok_or_else(|| {
            CivilError::InvalidTerrain("octree builder spool writer already closed".to_owned())
        })?;
        let mut buf = [0u8; SPOOL_RECORD_BYTES];
        for sample in chunk {
            validate_finite_xyz(sample.xyz_m)?;
            update_bounds(&mut self.aabb_min_m, &mut self.aabb_max_m, sample.xyz_m);
            encode_spool_record(sample, &mut buf);
            writer.write_all(&buf).map_err(|err| {
                CivilError::InvalidTerrain(format!("failed writing octree spool record: {err}"))
            })?;
            self.point_count += 1;
        }
        Ok(())
    }

    /// Returns the accumulated global `[min, max]` `f64` AABB, or `None` if zero points were pushed.
    #[must_use]
    pub fn global_bounds(&self) -> Option<([f64; 3], [f64; 3])> {
        if self.point_count == 0 {
            None
        } else {
            Some((self.aabb_min_m, self.aabb_max_m))
        }
    }

    /// Returns the total number of points streamed into the builder so far.
    #[must_use]
    pub fn point_count(&self) -> u64 {
        self.point_count
    }

    /// Runs Pass 1 bucket partitioning and Pass 2 Morton sort + tile emission, then removes all scratch files.
    pub fn finish(mut self) -> Result<Vec<OctreeTile>, CivilError> {
        if !self.partition_spool_to_buckets()? {
            self.guard.cleanup()?;
            return Ok(Vec::new());
        }

        let mut tiles = Vec::new();
        process_buckets_with(&self.guard.run_dir, &self.config, &mut |tile| {
            tiles.push(tile);
            Ok(())
        })?;
        self.guard.cleanup()?;
        Ok(tiles)
    }

    /// Runs Pass 1 bucket partitioning and Pass 2 Morton sort, streaming each emitted [`OctreeTile`]
    /// directly to [`DiskTileSource`] (`.aeot` v1) and registering its [`OctreeLodEntry`] in
    /// [`OctreeLodIndex`] without retaining all tile payloads simultaneously in RAM.
    pub fn finish_to_disk(
        mut self,
        dir: &Path,
    ) -> Result<(OctreeLodIndex, DiskTileSource), CivilError> {
        let source = DiskTileSource::new(dir)?;
        let mut index = OctreeLodIndex::new(256);
        if !self.partition_spool_to_buckets()? {
            self.guard.cleanup()?;
            return Ok((index, source));
        }

        process_buckets_with(&self.guard.run_dir, &self.config, &mut |tile| {
            source.write_tile(&tile)?;
            index.insert_tile(&tile);
            Ok(())
        })?;
        self.guard.cleanup()?;
        Ok((index, source))
    }

    fn partition_spool_to_buckets(&mut self) -> Result<bool, CivilError> {
        if let Some(mut writer) = self.spool_writer.take() {
            writer.flush().map_err(|err| {
                CivilError::InvalidTerrain(format!("failed flushing octree spool file: {err}"))
            })?;
        }

        if self.point_count == 0 {
            return Ok(false);
        }

        let spans = compute_spans(self.aabb_min_m, self.aabb_max_m);
        let mut pool = BucketWriterPool::new(&self.guard.run_dir);

        {
            let spool_file = File::open(&self.spool_path).map_err(|err| {
                CivilError::InvalidTerrain(format!(
                    "failed opening octree spool file '{}': {err}",
                    self.spool_path.display()
                ))
            })?;
            let mut reader = BufReader::new(spool_file);
            let mut chunk_buf = vec![0u8; SPOOL_READ_CHUNK_POINTS * SPOOL_RECORD_BYTES];
            let mut remaining = self.point_count;

            while remaining > 0 {
                let batch_points = usize::try_from(remaining.min(SPOOL_READ_CHUNK_POINTS as u64))
                    .unwrap_or(SPOOL_READ_CHUNK_POINTS);
                let byte_len = batch_points * SPOOL_RECORD_BYTES;
                reader
                    .read_exact(&mut chunk_buf[..byte_len])
                    .map_err(|err| {
                        CivilError::InvalidTerrain(format!(
                            "failed reading octree spool chunk: {err}"
                        ))
                    })?;

                for rec in chunk_buf[..byte_len].as_chunks::<SPOOL_RECORD_BYTES>().0 {
                    let sample = decode_spool_record(rec)?;
                    let morton = encode_world_morton(sample.xyz_m, self.aabb_min_m, spans);
                    let bucket_idx = bucket_for_morton(morton, self.config.bucket_count);
                    pool.write_record(bucket_idx, morton, &sample)?;
                }
                remaining -= batch_points as u64;
            }
        }

        pool.flush_all()?;
        fs::remove_file(&self.spool_path).map_err(|err| {
            CivilError::InvalidTerrain(format!(
                "failed removing octree spool file '{}': {err}",
                self.spool_path.display()
            ))
        })?;
        Ok(true)
    }

    /// Executes a true 2-pass build directly from a replayable chunk stream factory.
    ///
    /// Pass 1 scans chunks to compute global `f64` AABB without buffering points; Pass 2a streams
    /// chunks directly into `bucket_count` bucket files under `scratch_dir`; Pass 2b sorts each
    /// bucket independently and emits [`OctreeTile`] values before cleaning up scratch files.
    pub fn build_two_pass<F, C>(
        config: OctreeBuildConfig,
        mut open_pass: F,
    ) -> Result<Vec<OctreeTile>, CivilError>
    where
        F: FnMut() -> Result<C, CivilError>,
        C: FnMut() -> Result<Option<Vec<PointSample>>, CivilError>,
    {
        config.validate()?;
        let mut aabb_min = [f64::INFINITY; 3];
        let mut aabb_max = [f64::NEG_INFINITY; 3];
        let mut total_points = 0u64;

        {
            let mut next_chunk = open_pass()?;
            while let Some(chunk) = next_chunk()? {
                for sample in &chunk {
                    validate_finite_xyz(sample.xyz_m)?;
                    update_bounds(&mut aabb_min, &mut aabb_max, sample.xyz_m);
                    total_points += 1;
                }
            }
        }

        if total_points == 0 {
            return Ok(Vec::new());
        }

        let mut guard = ScratchRunGuard::create(&config.scratch_dir)?;
        let spans = compute_spans(aabb_min, aabb_max);
        let mut pool = BucketWriterPool::new(&guard.run_dir);

        {
            let mut next_chunk = open_pass()?;
            while let Some(chunk) = next_chunk()? {
                for sample in &chunk {
                    validate_finite_xyz(sample.xyz_m)?;
                    let morton = encode_world_morton(sample.xyz_m, aabb_min, spans);
                    let bucket_idx = bucket_for_morton(morton, config.bucket_count);
                    pool.write_record(bucket_idx, morton, sample)?;
                }
            }
        }

        pool.flush_all()?;
        let tiles = process_buckets(&guard.run_dir, &config)?;
        guard.cleanup()?;
        Ok(tiles)
    }
}

/// Compact metadata entry tracked by [`OctreeLodIndex`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct OctreeLodEntry {
    /// Unique tile identifier.
    pub tile_id: u64,
    /// Right-aligned Morton prefix at `depth`.
    pub morton_prefix: u64,
    /// Octree subdivision depth (`0` = root).
    pub depth: u8,
    /// Minimum world-space bounding corner `[x, y, z]` in meters (`m`).
    pub aabb_min_m: [f64; 3],
    /// Maximum world-space bounding corner `[x, y, z]` in meters (`m`).
    pub aabb_max_m: [f64; 3],
    /// Number of points stored in the tile.
    pub point_count: usize,
    /// Bounding box diagonal length in meters (`m`).
    pub diagonal_m: f64,
}

/// Distance/projected-error LOD tile selector with bounded LRU residency tracking.
#[derive(Debug, Clone)]
pub struct OctreeLodIndex {
    entries: Vec<OctreeLodEntry>,
    id_to_entry: HashMap<u64, usize>,
    lru_capacity: usize,
    lru_order: VecDeque<u64>,
    resident_set: HashSet<u64>,
    last_evicted: Vec<u64>,
}

impl OctreeLodIndex {
    /// Creates an empty LOD index tracking up to `lru_capacity` resident tiles.
    #[must_use]
    pub fn new(lru_capacity: usize) -> Self {
        Self {
            entries: Vec::new(),
            id_to_entry: HashMap::new(),
            lru_capacity,
            lru_order: VecDeque::new(),
            resident_set: HashSet::new(),
            last_evicted: Vec::new(),
        }
    }

    /// Builds an LOD index populated from `tiles` with cache capacity `lru_capacity`.
    #[must_use]
    pub fn from_tiles(tiles: &[OctreeTile], lru_capacity: usize) -> Self {
        let mut index = Self::new(lru_capacity);
        for tile in tiles {
            index.insert_tile(tile);
        }
        index
    }

    /// Registers or updates an [`OctreeTile`] bounding entry in the LOD index.
    pub fn insert_tile(&mut self, tile: &OctreeTile) {
        let dx = tile.aabb_max_m[0] - tile.aabb_min_m[0];
        let dy = tile.aabb_max_m[1] - tile.aabb_min_m[1];
        let dz = tile.aabb_max_m[2] - tile.aabb_min_m[2];
        let diagonal_m = (dx * dx + dy * dy + dz * dz).sqrt();
        let entry = OctreeLodEntry {
            tile_id: tile.tile_id,
            morton_prefix: tile.morton_prefix,
            depth: tile.depth,
            aabb_min_m: tile.aabb_min_m,
            aabb_max_m: tile.aabb_max_m,
            point_count: tile.len(),
            diagonal_m,
        };
        if let Some(&slot) = self.id_to_entry.get(&tile.tile_id) {
            if let Some(target) = self.entries.get_mut(slot) {
                *target = entry;
            }
        } else {
            let slot = self.entries.len();
            self.entries.push(entry);
            self.id_to_entry.insert(tile.tile_id, slot);
        }
    }

    /// Returns all indexed [`OctreeLodEntry`] descriptors.
    #[must_use]
    pub fn entries(&self) -> &[OctreeLodEntry] {
        &self.entries
    }

    /// Returns the number of indexed tiles.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when zero tiles are indexed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns the configured LRU residency limit.
    #[must_use]
    pub fn lru_capacity(&self) -> usize {
        self.lru_capacity
    }

    /// Updates the LRU capacity and evicts excess least-recently-used tiles immediately.
    pub fn set_lru_capacity(&mut self, lru_capacity: usize) {
        self.lru_capacity = lru_capacity;
        self.last_evicted.clear();
        self.evict_excess();
    }

    /// Returns currently resident tile IDs ordered from least-recently-used to most-recently-used.
    #[must_use]
    pub fn resident_tiles(&self) -> Vec<u64> {
        self.lru_order.iter().copied().collect()
    }

    /// Returns `true` when `tile_id` is currently resident in the LRU tracker.
    #[must_use]
    pub fn is_resident(&self, tile_id: u64) -> bool {
        self.resident_set.contains(&tile_id)
    }

    /// Returns the tile IDs evicted during the most recent selection or touch operation.
    #[must_use]
    pub fn last_evicted(&self) -> &[u64] {
        &self.last_evicted
    }

    /// Prioritizes up to `max_tiles` visible tiles by projected geometric error from `eye_m`
    /// and updates the LRU residency cache.
    pub fn select_visible_tiles(&mut self, eye_m: [f64; 3], max_tiles: usize) -> Vec<u64> {
        self.last_evicted.clear();
        if max_tiles == 0
            || self.entries.is_empty()
            || !eye_m[0].is_finite()
            || !eye_m[1].is_finite()
            || !eye_m[2].is_finite()
        {
            return Vec::new();
        }

        struct ScoredTile {
            tile_id: u64,
            projected_error: f64,
            dist_m: f64,
            depth: u8,
        }

        let mut scored: Vec<ScoredTile> = self
            .entries
            .iter()
            .map(|entry| {
                let dist_m = aabb_distance_m(eye_m, entry.aabb_min_m, entry.aabb_max_m);
                let geom = entry.diagonal_m.max(1e-3);
                let projected_error = geom / dist_m.max(1e-3);
                ScoredTile {
                    tile_id: entry.tile_id,
                    projected_error,
                    dist_m,
                    depth: entry.depth,
                }
            })
            .collect();

        scored.sort_unstable_by(|a, b| {
            b.projected_error
                .total_cmp(&a.projected_error)
                .then_with(|| a.dist_m.total_cmp(&b.dist_m))
                .then_with(|| b.depth.cmp(&a.depth))
                .then_with(|| a.tile_id.cmp(&b.tile_id))
        });

        let selected: Vec<u64> = scored
            .into_iter()
            .take(max_tiles)
            .map(|s| s.tile_id)
            .collect();
        // Touch from lowest to highest priority so highest-priority tiles become MRU.
        for &tile_id in selected.iter().rev() {
            self.touch_internal(tile_id);
        }
        selected
    }

    fn touch_internal(&mut self, tile_id: u64) {
        if self.lru_capacity == 0 {
            if self.resident_set.remove(&tile_id)
                && let Some(pos) = self.lru_order.iter().position(|&id| id == tile_id)
            {
                self.lru_order.remove(pos);
            }
            return;
        }
        if self.resident_set.contains(&tile_id) {
            if let Some(pos) = self.lru_order.iter().position(|&id| id == tile_id) {
                self.lru_order.remove(pos);
            }
            self.lru_order.push_back(tile_id);
        } else {
            self.lru_order.push_back(tile_id);
            self.resident_set.insert(tile_id);
            self.evict_excess();
        }
    }

    fn evict_excess(&mut self) {
        while self.resident_set.len() > self.lru_capacity {
            if let Some(evicted) = self.lru_order.pop_front() {
                self.resident_set.remove(&evicted);
                self.last_evicted.push(evicted);
            } else {
                break;
            }
        }
    }
}

/// Four-byte magic header for the compact AECR binary octree tile format (`AEOT`).
pub const OCTREE_TILE_BIN_MAGIC: &[u8; 4] = b"AEOT";

/// Current binary schema version for [`write_tile_bin`] and [`read_tile_bin`].
pub const OCTREE_TILE_BIN_VERSION: u32 = 1;

const TILE_BIN_HEADER_BYTES: usize = 128;

/// Serializes an [`OctreeTile`] into the compact `AEOT` v1 binary tile format.
///
/// Layout: 128-byte little-endian header (`magic`, `version`, `tile_id`, `morton_prefix`, `depth`,
/// `point_count`, `tile_origin_m`, `aabb_min_m`, `aabb_max_m`, `tile_scale_m`) followed by
/// contiguous `local_xyz_f32`, `rgb`, `intensity`, and `classification` arrays.
pub fn write_tile_bin<W: Write>(tile: &OctreeTile, writer: &mut W) -> Result<(), CivilError> {
    let n = tile.local_xyz_f32.len();
    if tile.intensity.len() != n || tile.classification.len() != n {
        return Err(CivilError::InvalidTerrain(format!(
            "octree tile {} channel length mismatch: xyz={}, intensity={}, classification={}",
            tile.tile_id,
            n,
            tile.intensity.len(),
            tile.classification.len()
        )));
    }
    if !tile.rgb.is_empty() && tile.rgb.len() != n {
        return Err(CivilError::InvalidTerrain(format!(
            "octree tile {} rgb length ({}) does not match point count ({n})",
            tile.tile_id,
            tile.rgb.len()
        )));
    }
    let count_u32 = u32::try_from(n).map_err(|_| {
        CivilError::InvalidTerrain(format!(
            "octree tile {} point count ({n}) exceeds u32::MAX",
            tile.tile_id
        ))
    })?;
    validate_finite_xyz(tile.tile_origin_m)?;
    validate_finite_xyz(tile.aabb_min_m)?;
    validate_finite_xyz(tile.aabb_max_m)?;
    validate_finite_xyz(tile.tile_scale_m)?;

    let mut hdr = [0u8; TILE_BIN_HEADER_BYTES];
    hdr[0..4].copy_from_slice(OCTREE_TILE_BIN_MAGIC);
    hdr[4..8].copy_from_slice(&OCTREE_TILE_BIN_VERSION.to_le_bytes());
    hdr[8..16].copy_from_slice(&tile.tile_id.to_le_bytes());
    hdr[16..24].copy_from_slice(&tile.morton_prefix.to_le_bytes());
    hdr[24] = tile.depth;
    hdr[28..32].copy_from_slice(&count_u32.to_le_bytes());
    write_f64x3_le(&mut hdr[32..56], tile.tile_origin_m);
    write_f64x3_le(&mut hdr[56..80], tile.aabb_min_m);
    write_f64x3_le(&mut hdr[80..104], tile.aabb_max_m);
    write_f64x3_le(&mut hdr[104..128], tile.tile_scale_m);

    writer.write_all(&hdr).map_err(|err| {
        CivilError::InvalidTerrain(format!("failed writing AEOT tile header: {err}"))
    })?;

    let mut xyz_bytes = Vec::with_capacity(n * 12);
    for p in &tile.local_xyz_f32 {
        xyz_bytes.extend_from_slice(&p[0].to_le_bytes());
        xyz_bytes.extend_from_slice(&p[1].to_le_bytes());
        xyz_bytes.extend_from_slice(&p[2].to_le_bytes());
    }
    writer.write_all(&xyz_bytes).map_err(|err| {
        CivilError::InvalidTerrain(format!("failed writing AEOT tile xyz payload: {err}"))
    })?;

    let mut rgb_bytes = Vec::with_capacity(n * 3);
    if tile.rgb.is_empty() {
        rgb_bytes.resize(n * 3, 0);
    } else {
        for c in &tile.rgb {
            rgb_bytes.extend_from_slice(c);
        }
    }
    writer.write_all(&rgb_bytes).map_err(|err| {
        CivilError::InvalidTerrain(format!("failed writing AEOT tile rgb payload: {err}"))
    })?;

    let mut intensity_bytes = Vec::with_capacity(n * 2);
    for &v in &tile.intensity {
        intensity_bytes.extend_from_slice(&v.to_le_bytes());
    }
    writer.write_all(&intensity_bytes).map_err(|err| {
        CivilError::InvalidTerrain(format!("failed writing AEOT tile intensity payload: {err}"))
    })?;

    writer.write_all(&tile.classification).map_err(|err| {
        CivilError::InvalidTerrain(format!(
            "failed writing AEOT tile classification payload: {err}"
        ))
    })?;

    Ok(())
}

/// Deserializes an [`OctreeTile`] from the compact `AEOT` v1 binary tile format.
pub fn read_tile_bin<R: Read>(reader: &mut R) -> Result<OctreeTile, CivilError> {
    let mut hdr = [0u8; TILE_BIN_HEADER_BYTES];
    reader.read_exact(&mut hdr).map_err(|err| {
        CivilError::InvalidTerrain(format!("failed reading AEOT tile header: {err}"))
    })?;
    if &hdr[0..4] != OCTREE_TILE_BIN_MAGIC {
        return Err(CivilError::InvalidTerrain(
            "invalid AEOT tile magic (expected 'AEOT')".to_owned(),
        ));
    }
    let version = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
    if version != OCTREE_TILE_BIN_VERSION {
        return Err(CivilError::InvalidTerrain(format!(
            "unsupported AEOT tile version {version} (expected {OCTREE_TILE_BIN_VERSION})"
        )));
    }
    let tile_id = u64::from_le_bytes([
        hdr[8], hdr[9], hdr[10], hdr[11], hdr[12], hdr[13], hdr[14], hdr[15],
    ]);
    let morton_prefix = u64::from_le_bytes([
        hdr[16], hdr[17], hdr[18], hdr[19], hdr[20], hdr[21], hdr[22], hdr[23],
    ]);
    let depth = hdr[24];
    let n = u32::from_le_bytes([hdr[28], hdr[29], hdr[30], hdr[31]]) as usize;
    let tile_origin_m = read_f64x3_le(&hdr[32..56])?;
    let aabb_min_m = read_f64x3_le(&hdr[56..80])?;
    let aabb_max_m = read_f64x3_le(&hdr[80..104])?;
    let tile_scale_m = read_f64x3_le(&hdr[104..128])?;
    validate_finite_xyz(tile_origin_m)?;
    validate_finite_xyz(aabb_min_m)?;
    validate_finite_xyz(aabb_max_m)?;
    validate_finite_xyz(tile_scale_m)?;

    let xyz_len = n.checked_mul(12).ok_or_else(|| {
        CivilError::InvalidTerrain("AEOT tile xyz byte length overflow".to_owned())
    })?;
    let mut xyz_raw = vec![0u8; xyz_len];
    reader.read_exact(&mut xyz_raw).map_err(|err| {
        CivilError::InvalidTerrain(format!("failed reading AEOT tile xyz payload: {err}"))
    })?;
    let mut local_xyz_f32 = Vec::with_capacity(n);
    let mut local_xyz_u16 = Vec::with_capacity(n);
    for chunk in xyz_raw.as_chunks::<12>().0 {
        let lx = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let ly = f32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        let lz = f32::from_le_bytes([chunk[8], chunk[9], chunk[10], chunk[11]]);
        local_xyz_f32.push([lx, ly, lz]);
        local_xyz_u16.push([
            quantize_u16(
                tile_origin_m[0] + f64::from(lx),
                aabb_min_m[0],
                tile_scale_m[0],
            ),
            quantize_u16(
                tile_origin_m[1] + f64::from(ly),
                aabb_min_m[1],
                tile_scale_m[1],
            ),
            quantize_u16(
                tile_origin_m[2] + f64::from(lz),
                aabb_min_m[2],
                tile_scale_m[2],
            ),
        ]);
    }

    let rgb_len = n.checked_mul(3).ok_or_else(|| {
        CivilError::InvalidTerrain("AEOT tile rgb byte length overflow".to_owned())
    })?;
    let mut rgb_raw = vec![0u8; rgb_len];
    reader.read_exact(&mut rgb_raw).map_err(|err| {
        CivilError::InvalidTerrain(format!("failed reading AEOT tile rgb payload: {err}"))
    })?;
    let mut rgb = Vec::with_capacity(n);
    for chunk in rgb_raw.as_chunks::<3>().0 {
        rgb.push([chunk[0], chunk[1], chunk[2]]);
    }

    let int_len = n.checked_mul(2).ok_or_else(|| {
        CivilError::InvalidTerrain("AEOT tile intensity byte length overflow".to_owned())
    })?;
    let mut int_raw = vec![0u8; int_len];
    reader.read_exact(&mut int_raw).map_err(|err| {
        CivilError::InvalidTerrain(format!("failed reading AEOT tile intensity payload: {err}"))
    })?;
    let mut intensity = Vec::with_capacity(n);
    for chunk in int_raw.as_chunks::<2>().0 {
        intensity.push(u16::from_le_bytes([chunk[0], chunk[1]]));
    }

    let mut classification = vec![0u8; n];
    reader.read_exact(&mut classification).map_err(|err| {
        CivilError::InvalidTerrain(format!(
            "failed reading AEOT tile classification payload: {err}"
        ))
    })?;

    Ok(OctreeTile {
        tile_id,
        morton_prefix,
        depth,
        tile_origin_m,
        aabb_min_m,
        aabb_max_m,
        local_xyz_f32,
        local_xyz_u16,
        tile_scale_m,
        intensity,
        classification,
        rgb,
    })
}

/// Abstract backing store for loading [`OctreeTile`] payloads on demand by `tile_id`.
pub trait OctreeTileSource: Send + Sync {
    /// Loads and returns the [`OctreeTile`] identified by `tile_id`.
    fn load_tile(&self, tile_id: u64) -> Result<OctreeTile, CivilError>;
}

/// In-memory [`OctreeTileSource`] backed by a map from `tile_id` to [`OctreeTile`].
#[derive(Debug, Clone, Default)]
pub struct MemoryTileSource {
    tiles: HashMap<u64, OctreeTile>,
}

impl MemoryTileSource {
    /// Creates an empty in-memory tile source.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds an in-memory tile source from an iterator of [`OctreeTile`] values.
    #[must_use]
    pub fn from_tiles(tiles: impl IntoIterator<Item = OctreeTile>) -> Self {
        let mut source = Self::new();
        for tile in tiles {
            source.insert(tile);
        }
        source
    }

    /// Inserts or replaces an [`OctreeTile`] keyed by `tile.tile_id`.
    pub fn insert(&mut self, tile: OctreeTile) {
        self.tiles.insert(tile.tile_id, tile);
    }

    /// Returns the number of stored tiles.
    #[must_use]
    pub fn len(&self) -> usize {
        self.tiles.len()
    }

    /// Returns `true` when zero tiles are stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tiles.is_empty()
    }

    /// Returns `true` when `tile_id` is present in this source.
    #[must_use]
    pub fn contains(&self, tile_id: u64) -> bool {
        self.tiles.contains_key(&tile_id)
    }
}

impl OctreeTileSource for MemoryTileSource {
    fn load_tile(&self, tile_id: u64) -> Result<OctreeTile, CivilError> {
        self.tiles.get(&tile_id).cloned().ok_or_else(|| {
            CivilError::InvalidTerrain(format!("octree tile {tile_id} not found in memory source"))
        })
    }
}

/// Disk-backed [`OctreeTileSource`] storing each tile as `<dir>/tile_<id:016x>.aeot`.
#[derive(Debug, Clone)]
pub struct DiskTileSource {
    dir: PathBuf,
}

impl DiskTileSource {
    /// Creates or opens a disk tile store at `dir`, creating missing directories.
    pub fn new(dir: impl Into<PathBuf>) -> Result<Self, CivilError> {
        let dir = dir.into();
        fs::create_dir_all(&dir).map_err(|err| {
            CivilError::InvalidTerrain(format!(
                "failed to create octree tile directory '{}': {err}",
                dir.display()
            ))
        })?;
        Ok(Self { dir })
    }

    /// Returns the root directory storing `.aeot` tile files.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Returns the canonical file path for `tile_id`.
    #[must_use]
    pub fn tile_path(&self, tile_id: u64) -> PathBuf {
        self.dir.join(format!("tile_{tile_id:016x}.aeot"))
    }

    /// Serializes `tile` to disk using the compact `AEOT` v1 binary format.
    pub fn write_tile(&self, tile: &OctreeTile) -> Result<PathBuf, CivilError> {
        let path = self.tile_path(tile.tile_id);
        let file = File::create(&path).map_err(|err| {
            CivilError::InvalidTerrain(format!(
                "failed to create octree tile file '{}': {err}",
                path.display()
            ))
        })?;
        let mut writer = BufWriter::new(file);
        write_tile_bin(tile, &mut writer)?;
        writer.flush().map_err(|err| {
            CivilError::InvalidTerrain(format!(
                "failed to flush octree tile file '{}': {err}",
                path.display()
            ))
        })?;
        Ok(path)
    }

    /// Serializes all `tiles` to disk in `self.dir()`.
    pub fn write_tiles(&self, tiles: &[OctreeTile]) -> Result<(), CivilError> {
        for tile in tiles {
            let _ = self.write_tile(tile)?;
        }
        Ok(())
    }
}

impl OctreeTileSource for DiskTileSource {
    fn load_tile(&self, tile_id: u64) -> Result<OctreeTile, CivilError> {
        let path = self.tile_path(tile_id);
        let file = File::open(&path).map_err(|err| {
            CivilError::InvalidTerrain(format!(
                "failed to open octree tile file '{}': {err}",
                path.display()
            ))
        })?;
        let mut reader = BufReader::new(file);
        read_tile_bin(&mut reader)
    }
}

/// GPU-ready RTE point tile payload with `f64` origin and compact `f32` / `rgba8` vertex arrays.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TileGpuPayload {
    /// Unique octree tile identifier.
    pub tile_id: u64,
    /// Double-precision RTE origin `[x, y, z]` in world meters (`m`).
    pub rte_origin_m: [f64; 3],
    /// Point positions relative to `rte_origin_m` in single-precision meters (`f32`).
    pub positions_rel_f32: Vec<[f32; 3]>,
    /// Per-point packed 8-bit RGBA color `[r, g, b, a]`.
    pub colors_rgba8: Vec<[u8; 4]>,
}

impl TileGpuPayload {
    /// Converts an [`OctreeTile`] into a GPU-ready [`TileGpuPayload`].
    #[must_use]
    pub fn from_tile(tile: &OctreeTile) -> Self {
        let n = tile.local_xyz_f32.len();
        let mut colors_rgba8 = Vec::with_capacity(n);
        for idx in 0..n {
            if let Some(&[r, g, b]) = tile.rgb.get(idx) {
                colors_rgba8.push([r, g, b, 255]);
            } else {
                let gray = (tile.intensity.get(idx).copied().unwrap_or(0) >> 8) as u8;
                colors_rgba8.push([gray, gray, gray, 255]);
            }
        }
        Self {
            tile_id: tile.tile_id,
            rte_origin_m: tile.tile_origin_m,
            positions_rel_f32: tile.local_xyz_f32.clone(),
            colors_rgba8,
        }
    }

    /// Returns the GPU vertex buffer footprint in bytes (`positions_rel_f32 + colors_rgba8`).
    #[must_use]
    pub fn byte_size(&self) -> usize {
        self.positions_rel_f32.len() * std::mem::size_of::<[f32; 3]>()
            + self.colors_rgba8.len() * std::mem::size_of::<[u8; 4]>()
    }
}

/// Runtime residency and hit/miss/eviction counters for [`OctreeTileCache`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TileCacheStats {
    /// Configured maximum byte budget for resident GPU tile payloads.
    pub max_bytes: usize,
    /// Total bytes currently resident in the cache (`<= max_bytes`).
    pub resident_bytes: usize,
    /// Number of tiles currently resident in the cache.
    pub resident_tiles: usize,
    /// Cumulative cache hits across frustum requests.
    pub hits: u64,
    /// Cumulative cache misses (loads from [`OctreeTileSource`]) across frustum requests.
    pub misses: u64,
    /// Cumulative LRU evictions triggered to respect `max_bytes`.
    pub evictions: u64,
}

/// Byte-budgeted LRU cache streaming visible [`TileGpuPayload`] tiles via `f64` frustum culling.
#[derive(Debug, Clone)]
pub struct OctreeTileCache {
    max_bytes: usize,
    resident_bytes: usize,
    entries: HashMap<u64, TileGpuPayload>,
    lru_order: VecDeque<u64>,
    hits: u64,
    misses: u64,
    evictions: u64,
}

impl OctreeTileCache {
    /// Creates an empty tile cache enforcing a strict resident budget of `max_bytes`.
    #[must_use]
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            resident_bytes: 0,
            entries: HashMap::new(),
            lru_order: VecDeque::new(),
            hits: 0,
            misses: 0,
            evictions: 0,
        }
    }

    /// Returns current residency, hit/miss, and eviction statistics.
    #[must_use]
    pub fn stats(&self) -> TileCacheStats {
        TileCacheStats {
            max_bytes: self.max_bytes,
            resident_bytes: self.resident_bytes,
            resident_tiles: self.entries.len(),
            hits: self.hits,
            misses: self.misses,
            evictions: self.evictions,
        }
    }

    /// Evicts all resident tiles and resets resident byte usage to zero.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.lru_order.clear();
        self.resident_bytes = 0;
    }

    /// Culls `index` tiles against 6 `f64` inward-facing frustum planes (`a*x + b*y + c*z + d >= 0`),
    /// prioritizes up to `max_tiles` by projected geometric error from `eye_m`, loads misses from
    /// `source`, and enforces strict `max_bytes` LRU eviction.
    pub fn request_tiles_for_frustum<S: OctreeTileSource + ?Sized>(
        &mut self,
        index: &OctreeLodIndex,
        frustum_planes: &[[f64; 4]; 6],
        eye_m: [f64; 3],
        max_tiles: usize,
        source: &S,
    ) -> Result<Vec<TileGpuPayload>, CivilError> {
        validate_finite_xyz(eye_m)?;
        for plane in frustum_planes {
            if !plane.iter().all(|v| v.is_finite()) {
                return Err(CivilError::InvalidTerrain(
                    "frustum plane coefficients must be finite".to_owned(),
                ));
            }
        }
        if max_tiles == 0 || index.is_empty() {
            return Ok(Vec::new());
        }

        struct Candidate {
            tile_id: u64,
            projected_error: f64,
            dist_m: f64,
            depth: u8,
        }

        let mut candidates = Vec::new();
        for entry in index.entries() {
            if !aabb_intersects_frustum(entry.aabb_min_m, entry.aabb_max_m, frustum_planes) {
                continue;
            }
            let dist_m = aabb_distance_m(eye_m, entry.aabb_min_m, entry.aabb_max_m);
            let geom = entry.diagonal_m.max(1e-3);
            let projected_error = geom / dist_m.max(1e-3);
            candidates.push(Candidate {
                tile_id: entry.tile_id,
                projected_error,
                dist_m,
                depth: entry.depth,
            });
        }

        candidates.sort_unstable_by(|a, b| {
            b.projected_error
                .total_cmp(&a.projected_error)
                .then_with(|| a.dist_m.total_cmp(&b.dist_m))
                .then_with(|| b.depth.cmp(&a.depth))
                .then_with(|| a.tile_id.cmp(&b.tile_id))
        });

        let mut out = Vec::with_capacity(candidates.len().min(max_tiles));
        for cand in candidates.into_iter().take(max_tiles) {
            let tile_id = cand.tile_id;
            if let Some(cached) = self.entries.get(&tile_id).cloned() {
                self.hits += 1;
                self.touch_lru(tile_id);
                out.push(cached);
                continue;
            }

            self.misses += 1;
            let tile = source.load_tile(tile_id)?;
            let payload = TileGpuPayload::from_tile(&tile);
            let size = payload.byte_size();

            if size <= self.max_bytes {
                while self.resident_bytes.saturating_add(size) > self.max_bytes {
                    let Some(evict_id) = self.lru_order.pop_front() else {
                        break;
                    };
                    if let Some(evicted) = self.entries.remove(&evict_id) {
                        self.resident_bytes =
                            self.resident_bytes.saturating_sub(evicted.byte_size());
                        self.evictions += 1;
                    }
                }
                self.entries.insert(tile_id, payload.clone());
                self.lru_order.push_back(tile_id);
                self.resident_bytes = self.resident_bytes.saturating_add(size);
                out.push(payload);
            }
        }
        Ok(out)
    }

    fn touch_lru(&mut self, tile_id: u64) {
        if let Some(pos) = self.lru_order.iter().position(|&id| id == tile_id) {
            self.lru_order.remove(pos);
        }
        self.lru_order.push_back(tile_id);
    }
}

#[inline]
fn aabb_intersects_frustum(min_m: [f64; 3], max_m: [f64; 3], planes: &[[f64; 4]; 6]) -> bool {
    for &[a, b, c, d] in planes {
        let px = if a >= 0.0 { max_m[0] } else { min_m[0] };
        let py = if b >= 0.0 { max_m[1] } else { min_m[1] };
        let pz = if c >= 0.0 { max_m[2] } else { min_m[2] };
        if a * px + b * py + c * pz + d < 0.0 {
            return false;
        }
    }
    true
}

#[inline]
fn write_f64x3_le(dst: &mut [u8], vals: [f64; 3]) {
    dst[0..8].copy_from_slice(&vals[0].to_le_bytes());
    dst[8..16].copy_from_slice(&vals[1].to_le_bytes());
    dst[16..24].copy_from_slice(&vals[2].to_le_bytes());
}

#[inline]
fn read_f64x3_le(src: &[u8]) -> Result<[f64; 3], CivilError> {
    if src.len() < 24 {
        return Err(CivilError::InvalidTerrain(
            "truncated f64x3 field in AEOT header".to_owned(),
        ));
    }
    Ok([
        f64::from_le_bytes([
            src[0], src[1], src[2], src[3], src[4], src[5], src[6], src[7],
        ]),
        f64::from_le_bytes([
            src[8], src[9], src[10], src[11], src[12], src[13], src[14], src[15],
        ]),
        f64::from_le_bytes([
            src[16], src[17], src[18], src[19], src[20], src[21], src[22], src[23],
        ]),
    ])
}

struct ScratchRunGuard {
    run_dir: PathBuf,
    cleaned: bool,
}

impl ScratchRunGuard {
    fn create(base_dir: &Path) -> Result<Self, CivilError> {
        let seq = NEXT_RUN_SEQ.fetch_add(1, Ordering::Relaxed);
        let run_dir = base_dir.join(format!("octree_run_{}_{seq}", std::process::id()));
        fs::create_dir_all(&run_dir).map_err(|err| {
            CivilError::InvalidTerrain(format!(
                "failed to create octree scratch directory '{}': {err}",
                run_dir.display()
            ))
        })?;
        Ok(Self {
            run_dir,
            cleaned: false,
        })
    }

    fn cleanup(&mut self) -> Result<(), CivilError> {
        if !self.cleaned && self.run_dir.exists() {
            fs::remove_dir_all(&self.run_dir).map_err(|err| {
                CivilError::InvalidTerrain(format!(
                    "failed to remove octree scratch directory '{}': {err}",
                    self.run_dir.display()
                ))
            })?;
        }
        self.cleaned = true;
        Ok(())
    }
}

impl Drop for ScratchRunGuard {
    fn drop(&mut self) {
        if !self.cleaned && self.run_dir.exists() {
            let _ = fs::remove_dir_all(&self.run_dir);
            self.cleaned = true;
        }
    }
}

struct BucketWriterPool {
    run_dir: PathBuf,
    writers: HashMap<usize, BufWriter<File>>,
    open_order: VecDeque<usize>,
}

impl BucketWriterPool {
    fn new(run_dir: &Path) -> Self {
        Self {
            run_dir: run_dir.to_path_buf(),
            writers: HashMap::new(),
            open_order: VecDeque::new(),
        }
    }

    fn write_record(
        &mut self,
        bucket_idx: usize,
        morton: u64,
        sample: &PointSample,
    ) -> Result<(), CivilError> {
        if !self.writers.contains_key(&bucket_idx) {
            if self.writers.len() >= MAX_OPEN_BUCKETS
                && let Some(evict_idx) = self.open_order.pop_front()
                && let Some(mut old_writer) = self.writers.remove(&evict_idx)
            {
                old_writer.flush().map_err(|err| {
                    CivilError::InvalidTerrain(format!(
                        "failed flushing octree bucket {evict_idx}: {err}"
                    ))
                })?;
            }
            let path = bucket_path(&self.run_dir, bucket_idx);
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .map_err(|err| {
                    CivilError::InvalidTerrain(format!(
                        "failed opening octree bucket '{}': {err}",
                        path.display()
                    ))
                })?;
            self.writers.insert(bucket_idx, BufWriter::new(file));
            self.open_order.push_back(bucket_idx);
        }

        let writer = self.writers.get_mut(&bucket_idx).ok_or_else(|| {
            CivilError::InvalidTerrain(format!("missing octree bucket writer {bucket_idx}"))
        })?;
        let mut buf = [0u8; BUCKET_RECORD_BYTES];
        buf[0..8].copy_from_slice(&morton.to_le_bytes());
        encode_spool_record(sample, &mut buf[8..]);
        writer.write_all(&buf).map_err(|err| {
            CivilError::InvalidTerrain(format!(
                "failed writing octree bucket {bucket_idx} record: {err}"
            ))
        })
    }

    fn flush_all(mut self) -> Result<(), CivilError> {
        for (idx, mut writer) in self.writers.drain() {
            writer.flush().map_err(|err| {
                CivilError::InvalidTerrain(format!("failed flushing octree bucket {idx}: {err}"))
            })?;
        }
        self.open_order.clear();
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct MortonEntry {
    morton: u64,
    sample: PointSample,
}

fn process_buckets(
    run_dir: &Path,
    config: &OctreeBuildConfig,
) -> Result<Vec<OctreeTile>, CivilError> {
    let mut tiles = Vec::new();
    process_buckets_with(run_dir, config, &mut |tile| {
        tiles.push(tile);
        Ok(())
    })?;
    Ok(tiles)
}

fn process_buckets_with<F>(
    run_dir: &Path,
    config: &OctreeBuildConfig,
    on_tile: &mut F,
) -> Result<(), CivilError>
where
    F: FnMut(OctreeTile) -> Result<(), CivilError>,
{
    let mut next_tile_id = 0u64;

    for bucket_idx in 0..config.bucket_count {
        let path = bucket_path(run_dir, bucket_idx);
        if !path.exists() {
            continue;
        }
        let mut entries = read_and_delete_bucket(&path)?;
        if entries.is_empty() {
            continue;
        }
        entries.sort_unstable_by_key(|e| e.morton);
        split_bucket_into_tiles_with(&entries, 0, 0, config, &mut next_tile_id, on_tile)?;
    }

    Ok(())
}

fn read_and_delete_bucket(path: &Path) -> Result<Vec<MortonEntry>, CivilError> {
    let meta_len = fs::metadata(path)
        .map_err(|err| {
            CivilError::InvalidTerrain(format!(
                "failed reading metadata for octree bucket '{}': {err}",
                path.display()
            ))
        })?
        .len();
    let total_bytes = usize::try_from(meta_len).map_err(|_| {
        CivilError::InvalidTerrain("octree bucket size overflows platform usize".to_owned())
    })?;
    if !total_bytes.is_multiple_of(BUCKET_RECORD_BYTES) {
        return Err(CivilError::InvalidTerrain(format!(
            "corrupt octree bucket '{}' length {total_bytes} is not a multiple of {BUCKET_RECORD_BYTES}",
            path.display()
        )));
    }
    let count = total_bytes / BUCKET_RECORD_BYTES;
    let mut entries = Vec::with_capacity(count);

    {
        let file = File::open(path).map_err(|err| {
            CivilError::InvalidTerrain(format!(
                "failed opening octree bucket '{}': {err}",
                path.display()
            ))
        })?;
        let mut reader = BufReader::new(file);
        let mut rec = [0u8; BUCKET_RECORD_BYTES];
        for _ in 0..count {
            reader.read_exact(&mut rec).map_err(|err| {
                CivilError::InvalidTerrain(format!(
                    "failed reading octree bucket '{}': {err}",
                    path.display()
                ))
            })?;
            let morton = u64::from_le_bytes([
                rec[0], rec[1], rec[2], rec[3], rec[4], rec[5], rec[6], rec[7],
            ]);
            let sample = decode_spool_record(&rec[8..])?;
            entries.push(MortonEntry { morton, sample });
        }
    }

    fs::remove_file(path).map_err(|err| {
        CivilError::InvalidTerrain(format!(
            "failed removing octree bucket '{}': {err}",
            path.display()
        ))
    })?;
    Ok(entries)
}

fn split_bucket_into_tiles_with<F>(
    entries: &[MortonEntry],
    depth: u8,
    prefix: u64,
    config: &OctreeBuildConfig,
    next_tile_id: &mut u64,
    on_tile: &mut F,
) -> Result<(), CivilError>
where
    F: FnMut(OctreeTile) -> Result<(), CivilError>,
{
    if entries.is_empty() {
        return Ok(());
    }
    if entries.len() <= config.max_points_per_tile
        || depth >= config.max_depth
        || depth >= MAX_OCTREE_DEPTH
    {
        for chunk in entries.chunks(config.max_points_per_tile) {
            let tile_id = *next_tile_id;
            *next_tile_id += 1;
            on_tile(build_tile(tile_id, prefix, depth, chunk))?;
        }
        return Ok(());
    }

    let shift = 63 - 3 * usize::from(depth + 1);
    let mut start = 0usize;
    while start < entries.len() {
        let octant = ((entries[start].morton >> shift) & 0x7) as u8;
        let mut end = start + 1;
        while end < entries.len() && ((entries[end].morton >> shift) & 0x7) as u8 == octant {
            end += 1;
        }
        let child_prefix = (prefix << 3) | u64::from(octant);
        split_bucket_into_tiles_with(
            &entries[start..end],
            depth + 1,
            child_prefix,
            config,
            next_tile_id,
            on_tile,
        )?;
        start = end;
    }
    Ok(())
}

fn build_tile(tile_id: u64, morton_prefix: u64, depth: u8, entries: &[MortonEntry]) -> OctreeTile {
    let mut aabb_min_m = [f64::INFINITY; 3];
    let mut aabb_max_m = [f64::NEG_INFINITY; 3];
    for entry in entries {
        update_bounds(&mut aabb_min_m, &mut aabb_max_m, entry.sample.xyz_m);
    }

    let tile_origin_m = [
        0.5 * (aabb_min_m[0] + aabb_max_m[0]),
        0.5 * (aabb_min_m[1] + aabb_max_m[1]),
        0.5 * (aabb_min_m[2] + aabb_max_m[2]),
    ];
    let tile_scale_m = [
        axis_u16_scale(aabb_min_m[0], aabb_max_m[0]),
        axis_u16_scale(aabb_min_m[1], aabb_max_m[1]),
        axis_u16_scale(aabb_min_m[2], aabb_max_m[2]),
    ];

    let n = entries.len();
    let mut local_xyz_f32 = Vec::with_capacity(n);
    let mut local_xyz_u16 = Vec::with_capacity(n);
    let mut intensity = Vec::with_capacity(n);
    let mut classification = Vec::with_capacity(n);
    let mut rgb = Vec::with_capacity(n);

    for entry in entries {
        let xyz = entry.sample.xyz_m;
        local_xyz_f32.push([
            (xyz[0] - tile_origin_m[0]) as f32,
            (xyz[1] - tile_origin_m[1]) as f32,
            (xyz[2] - tile_origin_m[2]) as f32,
        ]);
        local_xyz_u16.push([
            quantize_u16(xyz[0], aabb_min_m[0], tile_scale_m[0]),
            quantize_u16(xyz[1], aabb_min_m[1], tile_scale_m[1]),
            quantize_u16(xyz[2], aabb_min_m[2], tile_scale_m[2]),
        ]);
        intensity.push(entry.sample.intensity);
        classification.push(entry.sample.classification);
        rgb.push(entry.sample.rgb);
    }

    OctreeTile {
        tile_id,
        morton_prefix,
        depth,
        tile_origin_m,
        aabb_min_m,
        aabb_max_m,
        local_xyz_f32,
        local_xyz_u16,
        tile_scale_m,
        intensity,
        classification,
        rgb,
    }
}

#[inline]
fn axis_u16_scale(min_v: f64, max_v: f64) -> f64 {
    let extent = max_v - min_v;
    if extent > 0.0 && extent.is_finite() {
        extent / 65_535.0
    } else {
        0.0
    }
}

#[inline]
fn quantize_u16(val: f64, min_v: f64, scale: f64) -> u16 {
    if scale <= 0.0 || !scale.is_finite() {
        0
    } else {
        ((val - min_v) / scale).round().clamp(0.0, 65_535.0) as u16
    }
}

#[inline]
fn bucket_path(run_dir: &Path, bucket_idx: usize) -> PathBuf {
    run_dir.join(format!("bucket_{bucket_idx:05}.bin"))
}

#[inline]
fn validate_finite_xyz(xyz: [f64; 3]) -> Result<(), CivilError> {
    if !xyz[0].is_finite() || !xyz[1].is_finite() || !xyz[2].is_finite() {
        return Err(CivilError::InvalidTerrain(format!(
            "octree point coordinate must be finite, got [{}, {}, {}]",
            xyz[0], xyz[1], xyz[2]
        )));
    }
    Ok(())
}

#[inline]
fn update_bounds(min_v: &mut [f64; 3], max_v: &mut [f64; 3], xyz: [f64; 3]) {
    for k in 0..3 {
        min_v[k] = min_v[k].min(xyz[k]);
        max_v[k] = max_v[k].max(xyz[k]);
    }
}

#[inline]
fn compute_spans(min_v: [f64; 3], max_v: [f64; 3]) -> [f64; 3] {
    [
        (max_v[0] - min_v[0]).max(1e-9),
        (max_v[1] - min_v[1]).max(1e-9),
        (max_v[2] - min_v[2]).max(1e-9),
    ]
}

#[inline]
fn encode_world_morton(xyz: [f64; 3], min_v: [f64; 3], spans: [f64; 3]) -> u64 {
    let qx = quantize_axis_21(xyz[0], min_v[0], spans[0]);
    let qy = quantize_axis_21(xyz[1], min_v[1], spans[1]);
    let qz = quantize_axis_21(xyz[2], min_v[2], spans[2]);
    morton_encode_3d(qx, qy, qz)
}

#[inline]
fn quantize_axis_21(val: f64, min_v: f64, span: f64) -> u32 {
    if span <= 0.0 || !span.is_finite() {
        return 0;
    }
    let norm = ((val - min_v) / span).clamp(0.0, 1.0);
    let q = (norm * f64::from(MORTON_AXIS_MAX)).round();
    (q as u32).min(MORTON_AXIS_MAX)
}

#[inline]
fn bucket_for_morton(morton: u64, bucket_count: usize) -> usize {
    let idx = ((u128::from(morton) * bucket_count as u128) >> 63) as usize;
    idx.min(bucket_count - 1)
}

#[inline]
fn encode_spool_record(sample: &PointSample, out: &mut [u8]) {
    out[0..8].copy_from_slice(&sample.xyz_m[0].to_le_bytes());
    out[8..16].copy_from_slice(&sample.xyz_m[1].to_le_bytes());
    out[16..24].copy_from_slice(&sample.xyz_m[2].to_le_bytes());
    out[24..26].copy_from_slice(&sample.intensity.to_le_bytes());
    out[26] = sample.classification;
    out[27..30].copy_from_slice(&sample.rgb);
}

fn decode_spool_record(bytes: &[u8]) -> Result<PointSample, CivilError> {
    if bytes.len() < SPOOL_RECORD_BYTES {
        return Err(CivilError::InvalidTerrain(
            "truncated octree spool record".to_owned(),
        ));
    }
    let x = f64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]);
    let y = f64::from_le_bytes([
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
    ]);
    let z = f64::from_le_bytes([
        bytes[16], bytes[17], bytes[18], bytes[19], bytes[20], bytes[21], bytes[22], bytes[23],
    ]);
    let intensity = u16::from_le_bytes([bytes[24], bytes[25]]);
    let classification = bytes[26];
    let rgb = [bytes[27], bytes[28], bytes[29]];
    Ok(PointSample {
        xyz_m: [x, y, z],
        intensity,
        classification,
        rgb,
    })
}

#[inline]
fn aabb_distance_m(eye_m: [f64; 3], min_m: [f64; 3], max_m: [f64; 3]) -> f64 {
    let mut sq = 0.0;
    for k in 0..3 {
        let lo = min_m[k].min(max_m[k]);
        let hi = min_m[k].max(max_m[k]);
        let clamped = eye_m[k].clamp(lo, hi);
        let d = eye_m[k] - clamped;
        sq += d * d;
    }
    sq.sqrt()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{
        DiskTileSource, MemoryTileSource, OctreeBuildConfig, OctreeLodIndex, OctreeTileCache,
        OctreeTileSource, OutOfCoreOctreeBuilder, PointSample, TileGpuPayload, morton_encode_3d,
    };
    use crate::error::CivilError;

    static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_scratch_dir(tag: &str) -> PathBuf {
        let id = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "aecr_civil_octree_{tag}_{}_{id}",
            std::process::id()
        ))
    }

    fn naive_morton_3d(x: u32, y: u32, z: u32) -> u64 {
        let mut out = 0u64;
        for bit in 0..21u32 {
            out |= u64::from((x >> bit) & 1) << (3 * bit);
            out |= u64::from((y >> bit) & 1) << (3 * bit + 1);
            out |= u64::from((z >> bit) & 1) << (3 * bit + 2);
        }
        out
    }

    #[test]
    fn morton_encode_3d_matches_21bit_reference() {
        let cases = [
            (0, 0, 0),
            (1, 0, 0),
            (0, 1, 0),
            (0, 0, 1),
            (12_345, 678_901, 2_097_151),
            (2_097_151, 2_097_151, 2_097_151),
            (0x15_5555, 0x0A_AAAA, 0x1F_00FF),
        ];
        for (x, y, z) in cases {
            assert_eq!(morton_encode_3d(x, y, z), naive_morton_3d(x, y, z));
        }
    }

    #[test]
    fn out_of_core_utm_octree_rte_submillimeter_cleanup_and_lod() -> Result<(), CivilError> {
        let scratch_dir = temp_scratch_dir("utm");
        let config = OctreeBuildConfig {
            max_points_per_tile: 64,
            max_depth: 8,
            bucket_count: 8,
            scratch_dir: scratch_dir.clone(),
        };

        // Synthetic UTM coordinates around 5,000,000 m across distinct spatial clusters.
        let mut expected_points = Vec::new();
        for cluster in 0..4usize {
            let base_e = 500_000.0 + (cluster as f64) * 400.0;
            let base_n = 5_000_000.0 + (cluster as f64) * 400.0;
            for i in 0..100usize {
                let x = base_e + (i % 10) as f64 * 4.321;
                let y = base_n + (i / 10) as f64 * 3.456;
                let z = 120.0 + 0.015 * (i as f64);
                expected_points.push(PointSample {
                    xyz_m: [x, y, z],
                    intensity: 100 + i as u16,
                    classification: if i % 2 == 0 { 2 } else { 5 },
                    rgb: [10, 20, 30],
                });
            }
        }

        let mut builder = OutOfCoreOctreeBuilder::new(config)?;
        for chunk in expected_points.chunks(37) {
            builder.push_chunk(chunk)?;
        }
        assert_eq!(builder.point_count(), 400);
        let tiles = builder.finish()?;

        // Scratch directory must have zero leftover temporary bucket/spool directories or files.
        let leftovers = fs::read_dir(&scratch_dir)
            .map_err(|err| CivilError::InvalidTerrain(format!("read_dir failed: {err}")))?
            .count();
        assert_eq!(leftovers, 0);
        let _ = fs::remove_dir_all(&scratch_dir);

        assert!(tiles.len() >= 4);
        let mut total_tile_points = 0usize;
        for tile in &tiles {
            assert!(!tile.is_empty());
            assert!(tile.len() <= 64);
            assert_eq!(tile.local_xyz_f32.len(), tile.len());
            assert_eq!(tile.local_xyz_u16.len(), tile.len());
            assert_eq!(tile.intensity.len(), tile.len());
            assert_eq!(tile.classification.len(), tile.len());

            for idx in 0..tile.len() {
                let world = tile
                    .reconstruct_world_m(idx)
                    .ok_or_else(|| CivilError::InvalidTerrain("missing point index".to_owned()))?;
                // Verify < 1 mm (0.001 m) accuracy against the exact original UTM coordinates.
                let nearest_err = expected_points
                    .iter()
                    .map(|p| {
                        let dx = p.xyz_m[0] - world[0];
                        let dy = p.xyz_m[1] - world[1];
                        let dz = p.xyz_m[2] - world[2];
                        (dx * dx + dy * dy + dz * dz).sqrt()
                    })
                    .fold(f64::INFINITY, f64::min);
                assert!(
                    nearest_err < 1e-3,
                    "RTE reconstruction error {nearest_err} m exceeds 1 mm at UTM 5,000,000 m"
                );
            }
            total_tile_points += tile.len();
        }
        assert_eq!(total_tile_points, expected_points.len());

        // Check OctreeLodIndex distance/projected-error selection and LRU eviction.
        let mut lod = OctreeLodIndex::from_tiles(&tiles, 2);
        let near_first = lod.select_visible_tiles([500_010.0, 5_000_010.0, 120.0], 2);
        assert_eq!(near_first.len(), 2);
        assert!(lod.last_evicted().is_empty());

        let near_tile = tiles
            .iter()
            .find(|t| t.tile_id == near_first[0])
            .ok_or_else(|| CivilError::InvalidTerrain("selected tile missing".to_owned()))?;
        assert!(near_tile.aabb_min_m[0] < 500_200.0);

        let far_next = lod.select_visible_tiles([501_210.0, 5_001_210.0, 120.0], 2);
        assert_eq!(far_next.len(), 2);
        assert_ne!(far_next[0], near_first[0]);
        assert!(!lod.last_evicted().is_empty());
        assert!(lod.resident_tiles().len() <= 2);

        Ok(())
    }

    #[test]
    fn two_pass_builder_partitions_sorts_and_reconstructs_u16() -> Result<(), CivilError> {
        let scratch_dir = temp_scratch_dir("twopass");
        let config = OctreeBuildConfig {
            max_points_per_tile: 32,
            max_depth: 6,
            bucket_count: 4,
            scratch_dir: scratch_dir.clone(),
        };
        let mut points = Vec::with_capacity(120);
        for i in 0..120usize {
            points.push(PointSample {
                xyz_m: [
                    600_000.0 + (i % 12) as f64 * 2.5,
                    5_000_000.0 + (i / 12) as f64 * 3.0,
                    10.0 + (i as f64) * 0.02,
                ],
                intensity: 200 + i as u16,
                classification: 2,
                rgb: [0, 0, 0],
            });
        }

        let tiles = OutOfCoreOctreeBuilder::build_two_pass(config, || {
            let mut idx = 0usize;
            let chunks: Vec<Vec<PointSample>> = points.chunks(29).map(|c| c.to_vec()).collect();
            Ok(move || {
                if idx < chunks.len() {
                    let next = chunks[idx].clone();
                    idx += 1;
                    Ok(Some(next))
                } else {
                    Ok(None)
                }
            })
        })?;

        let leftovers = fs::read_dir(&scratch_dir)
            .map_err(|err| CivilError::InvalidTerrain(format!("read_dir failed: {err}")))?
            .count();
        assert_eq!(leftovers, 0);
        let _ = fs::remove_dir_all(&scratch_dir);

        let total: usize = tiles.iter().map(super::OctreeTile::len).sum();
        assert_eq!(total, points.len());
        for tile in &tiles {
            assert!(tile.len() <= 32);
            let w_u16 = tile
                .reconstruct_world_u16_m(0)
                .ok_or_else(|| CivilError::InvalidTerrain("missing u16 point".to_owned()))?;
            let w_f32 = tile
                .reconstruct_world_m(0)
                .ok_or_else(|| CivilError::InvalidTerrain("missing f32 point".to_owned()))?;
            let err = (w_u16[0] - w_f32[0])
                .hypot(w_u16[1] - w_f32[1])
                .hypot(w_u16[2] - w_f32[2]);
            assert!(err < 1e-3, "u16/f32 divergence {err} m exceeds 1 mm");
        }
        Ok(())
    }

    fn box_frustum(min_m: [f64; 3], max_m: [f64; 3]) -> [[f64; 4]; 6] {
        [
            [1.0, 0.0, 0.0, -min_m[0]], // x >= min_x
            [-1.0, 0.0, 0.0, max_m[0]], // x <= max_x
            [0.0, 1.0, 0.0, -min_m[1]], // y >= min_y
            [0.0, -1.0, 0.0, max_m[1]], // y <= max_y
            [0.0, 0.0, 1.0, -min_m[2]], // z >= min_z
            [0.0, 0.0, -1.0, max_m[2]], // z <= max_z
        ]
    }

    #[test]
    fn disk_tile_source_roundtrip_preserves_rgb_and_rte_precision() -> Result<(), CivilError> {
        let scratch_dir = temp_scratch_dir("disk_rt_build");
        let tile_dir = temp_scratch_dir("disk_rt_store");
        let config = OctreeBuildConfig {
            max_points_per_tile: 32,
            max_depth: 8,
            bucket_count: 4,
            scratch_dir: scratch_dir.clone(),
        };

        let mut samples = Vec::with_capacity(64);
        for i in 0..64usize {
            samples.push(PointSample {
                xyz_m: [
                    500_000.0 + (i as f64) * 1.25,
                    5_000_000.0 + (i as f64) * 2.5,
                    42.0 + (i as f64) * 0.03,
                ],
                intensity: 300 + (i as u16) * 7,
                classification: if i % 2 == 0 { 2 } else { 6 },
                rgb: [(i * 3) as u8, (255 - i * 2) as u8, (40 + i) as u8],
            });
        }

        let mut builder = OutOfCoreOctreeBuilder::new(config)?;
        builder.push_chunk(&samples)?;
        let tiles = builder.finish()?;
        let _ = fs::remove_dir_all(&scratch_dir);

        let disk = DiskTileSource::new(&tile_dir)?;
        disk.write_tiles(&tiles)?;

        for tile in &tiles {
            let loaded = disk.load_tile(tile.tile_id)?;
            assert_eq!(loaded.tile_id, tile.tile_id);
            assert_eq!(loaded.morton_prefix, tile.morton_prefix);
            assert_eq!(loaded.depth, tile.depth);
            assert_eq!(loaded.tile_origin_m, tile.tile_origin_m);
            assert_eq!(loaded.aabb_min_m, tile.aabb_min_m);
            assert_eq!(loaded.aabb_max_m, tile.aabb_max_m);
            assert_eq!(loaded.local_xyz_f32, tile.local_xyz_f32);
            assert_eq!(loaded.rgb, tile.rgb);
            assert_eq!(loaded.intensity, tile.intensity);
            assert_eq!(loaded.classification, tile.classification);
            assert_eq!(loaded.local_xyz_u16.len(), tile.len());

            // Verify UTM 5,000 km sub-millimeter RTE precision after disk roundtrip.
            let payload = TileGpuPayload::from_tile(&loaded);
            assert_eq!(payload.positions_rel_f32.len(), loaded.len());
            assert_eq!(payload.colors_rgba8.len(), loaded.len());
            assert_eq!(payload.byte_size(), loaded.len() * 16);
            for idx in 0..loaded.len() {
                let rel = payload.positions_rel_f32[idx];
                let world = [
                    payload.rte_origin_m[0] + f64::from(rel[0]),
                    payload.rte_origin_m[1] + f64::from(rel[1]),
                    payload.rte_origin_m[2] + f64::from(rel[2]),
                ];
                let min_err = samples
                    .iter()
                    .map(|p| {
                        let dx = p.xyz_m[0] - world[0];
                        let dy = p.xyz_m[1] - world[1];
                        let dz = p.xyz_m[2] - world[2];
                        (dx * dx + dy * dy + dz * dz).sqrt()
                    })
                    .fold(f64::INFINITY, f64::min);
                assert!(
                    min_err < 1e-3,
                    "disk roundtrip RTE error {min_err} m exceeds 1 mm at UTM 5,000 km"
                );
                assert_eq!(
                    payload.colors_rgba8[idx],
                    [
                        loaded.rgb[idx][0],
                        loaded.rgb[idx][1],
                        loaded.rgb[idx][2],
                        255
                    ]
                );
            }
        }

        let _ = fs::remove_dir_all(&tile_dir);
        Ok(())
    }

    #[test]
    fn tile_cache_frustum_culling_and_lru_byte_budget_eviction() -> Result<(), CivilError> {
        let scratch_dir = temp_scratch_dir("cache_lru");
        let config = OctreeBuildConfig {
            max_points_per_tile: 16,
            max_depth: 8,
            bucket_count: 4,
            scratch_dir: scratch_dir.clone(),
        };

        // Four spatially separated UTM clusters (each 16 points -> 256 bytes GPU payload per tile).
        let cluster_origins = [
            [500_000.0, 5_000_000.0, 10.0],
            [501_000.0, 5_000_000.0, 10.0],
            [502_000.0, 5_000_000.0, 10.0],
            [503_000.0, 5_000_000.0, 10.0],
        ];
        let mut points = Vec::new();
        for (c_idx, base) in cluster_origins.iter().enumerate() {
            for i in 0..16usize {
                points.push(PointSample {
                    xyz_m: [
                        base[0] + (i % 4) as f64 * 1.0,
                        base[1] + (i / 4) as f64 * 1.0,
                        base[2] + (i as f64) * 0.1,
                    ],
                    intensity: 100 + c_idx as u16 * 50,
                    classification: 2,
                    rgb: [(c_idx * 60) as u8, 128, 255],
                });
            }
        }

        let mut builder = OutOfCoreOctreeBuilder::new(config)?;
        builder.push_chunk(&points)?;
        let tiles = builder.finish()?;
        let _ = fs::remove_dir_all(&scratch_dir);
        assert_eq!(tiles.len(), 4);

        let index = OctreeLodIndex::from_tiles(&tiles, 4);
        let source = MemoryTileSource::from_tiles(tiles);

        // Tight budget: exactly 2 tiles (2 * 16 * 16 = 512 bytes).
        let mut cache = OctreeTileCache::new(512);

        // Frustum covering only cluster 0 and cluster 1.
        let frustum_01 = box_frustum(
            [499_990.0, 4_999_990.0, 0.0],
            [501_020.0, 5_000_020.0, 50.0],
        );
        let res1 = cache.request_tiles_for_frustum(
            &index,
            &frustum_01,
            [500_002.0, 5_000_002.0, 15.0],
            4,
            &source,
        )?;
        assert_eq!(res1.len(), 2);
        assert_eq!(cache.stats().misses, 2);
        assert_eq!(cache.stats().hits, 0);
        assert_eq!(cache.stats().evictions, 0);
        assert!(cache.stats().resident_bytes <= 512);

        // Repeat exact same frustum -> 2 hits, 0 new misses.
        let res2 = cache.request_tiles_for_frustum(
            &index,
            &frustum_01,
            [500_002.0, 5_000_002.0, 15.0],
            4,
            &source,
        )?;
        assert_eq!(res2.len(), 2);
        assert_eq!(cache.stats().hits, 2);
        assert_eq!(cache.stats().misses, 2);
        assert_eq!(cache.stats().evictions, 0);

        // Pan frustum to cluster 2 and cluster 3 -> forces 2 misses and 2 LRU evictions.
        let frustum_23 = box_frustum(
            [501_990.0, 4_999_990.0, 0.0],
            [503_020.0, 5_000_020.0, 50.0],
        );
        let res3 = cache.request_tiles_for_frustum(
            &index,
            &frustum_23,
            [502_002.0, 5_000_002.0, 15.0],
            4,
            &source,
        )?;
        assert_eq!(res3.len(), 2);
        assert_eq!(cache.stats().misses, 4);
        assert_eq!(cache.stats().evictions, 2);
        assert!(cache.stats().resident_bytes <= 512);
        assert_eq!(cache.stats().resident_tiles, 2);

        // Frustum outside all clusters -> 0 tiles returned.
        let frustum_empty = box_frustum(
            [600_000.0, 6_000_000.0, 0.0],
            [600_100.0, 6_000_100.0, 50.0],
        );
        let res_empty = cache.request_tiles_for_frustum(
            &index,
            &frustum_empty,
            [600_050.0, 6_000_050.0, 15.0],
            4,
            &source,
        )?;
        assert!(res_empty.is_empty());

        cache.clear();
        assert_eq!(cache.stats().resident_bytes, 0);
        assert_eq!(cache.stats().resident_tiles, 0);
        Ok(())
    }

    #[test]
    fn finish_to_disk_streams_tiles_to_aeot_and_builds_lod_index() -> Result<(), CivilError> {
        let scratch_dir = temp_scratch_dir("finish_disk_scratch");
        let tile_dir = temp_scratch_dir("finish_disk_tiles");
        let config = OctreeBuildConfig {
            max_points_per_tile: 24,
            max_depth: 8,
            bucket_count: 4,
            scratch_dir: scratch_dir.clone(),
        };

        let mut samples = Vec::with_capacity(96);
        for i in 0..96usize {
            samples.push(PointSample {
                xyz_m: [
                    500_000.0 + (i % 12) as f64 * 2.0,
                    5_000_000.0 + (i / 12) as f64 * 2.0,
                    15.0 + (i as f64) * 0.05,
                ],
                intensity: 100 + i as u16,
                classification: 2,
                rgb: [50, 100, 150],
            });
        }

        let mut builder = OutOfCoreOctreeBuilder::new(config)?;
        builder.push_chunk(&samples)?;
        let (index, disk) = builder.finish_to_disk(&tile_dir)?;

        let leftovers = fs::read_dir(&scratch_dir)
            .map_err(|err| CivilError::InvalidTerrain(format!("read_dir failed: {err}")))?
            .count();
        assert_eq!(leftovers, 0);
        let _ = fs::remove_dir_all(&scratch_dir);

        assert!(index.len() >= 4);
        let mut total_points = 0usize;
        for entry in index.entries() {
            let loaded = disk.load_tile(entry.tile_id)?;
            assert_eq!(loaded.len(), entry.point_count);
            assert_eq!(loaded.aabb_min_m, entry.aabb_min_m);
            assert_eq!(loaded.aabb_max_m, entry.aabb_max_m);
            total_points += loaded.len();
        }
        assert_eq!(total_points, samples.len());

        // Verify OctreeTileSource is Send + Sync.
        fn assert_send_sync<T: OctreeTileSource>() {}
        assert_send_sync::<DiskTileSource>();
        assert_send_sync::<MemoryTileSource>();

        let _ = fs::remove_dir_all(&tile_dir);
        Ok(())
    }
}
