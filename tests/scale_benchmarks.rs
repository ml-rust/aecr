#![forbid(unsafe_code)]
//! Production-scale out-of-core octree disk streaming and IFC4.3 STEP indexing benchmarks.
//!
//! Includes a fast default CI smoke test (`scale_smoke_100k_octree_disk_stream_and_ifc_index`)
//! and `#[ignore]` full-scale benchmarks (10M / 100M points and 1,800 MiB IFC4.3) that emit
//! structured Markdown metrics tables for `docs/verification/scale-benchmarks.md`.

use std::fmt;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use aecr::civil::{
    CivilError, OctreeBuildConfig, OctreeTileCache, OutOfCoreOctreeBuilder, PointSample,
};
use ifcr::step::{ScanLimits, StepError, index_reader};

const UTM_ORIGIN_M: [f64; 3] = [500_000.0, 4_500_000.0, 10.0];
const DOMAIN_EXTENT_M: [f64; 3] = [250.0, 250.0, 60.0];

static BENCH_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
enum BenchError {
    Io(std::io::Error),
    Civil(CivilError),
    Step(StepError),
    Check(String),
}

impl fmt::Display for BenchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "I/O error: {err}"),
            Self::Civil(err) => write!(f, "civil octree error: {err}"),
            Self::Step(err) => write!(f, "STEP indexing error: {err}"),
            Self::Check(msg) => write!(f, "benchmark invariant failed: {msg}"),
        }
    }
}

impl std::error::Error for BenchError {}

impl From<std::io::Error> for BenchError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<CivilError> for BenchError {
    fn from(err: CivilError) -> Self {
        Self::Civil(err)
    }
}

impl From<StepError> for BenchError {
    fn from(err: StepError) -> Self {
        Self::Step(err)
    }
}

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn create(tag: &str) -> Result<Self, BenchError> {
        let base = std::env::temp_dir().join("aecr-scale-bench");
        let seq = BENCH_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = base.join(format!("{tag}-{}-{seq}", std::process::id()));
        fs::create_dir_all(&dir)?;
        Ok(Self { path: dir })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Reads Linux peak resident set size (`VmHWM`) in MiB from `/proc/self/status`.
fn read_peak_rss_mib() -> Option<f64> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            let kb = rest.split_whitespace().next()?.parse::<f64>().ok()?;
            return Some(kb / 1024.0);
        }
    }
    None
}

fn format_rss_mib(rss: Option<f64>) -> String {
    match rss {
        Some(mib) => format!("{mib:.2} MiB"),
        None => "n/a".to_owned(),
    }
}

fn percentile_ms(sorted_ms: &[f64], p: f64) -> f64 {
    if sorted_ms.is_empty() {
        return 0.0;
    }
    let idx = ((sorted_ms.len().saturating_sub(1)) as f64 * p).round() as usize;
    sorted_ms
        .get(idx.min(sorted_ms.len().saturating_sub(1)))
        .copied()
        .unwrap_or(0.0)
}

#[inline]
fn next_u64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    *state = x;
    x.wrapping_mul(0x2545_F491_4F6C_DD1D)
}

#[inline]
fn next_unit_f64(state: &mut u64) -> f64 {
    let bits = next_u64(state) >> 11;
    (bits as f64) * (1.0 / ((1u64 << 53) as f64))
}

fn box_frustum_planes(min: [f64; 3], max: [f64; 3]) -> [[f64; 4]; 6] {
    [
        [1.0, 0.0, 0.0, -min[0]],
        [-1.0, 0.0, 0.0, max[0]],
        [0.0, 1.0, 0.0, -min[1]],
        [0.0, -1.0, 0.0, max[1]],
        [0.0, 0.0, 1.0, -min[2]],
        [0.0, 0.0, -1.0, max[2]],
    ]
}

struct OctreeBenchMetrics {
    point_count: u64,
    tile_count: usize,
    build_secs: f64,
    build_mpts_per_sec: f64,
    query_count: usize,
    p50_ms: f64,
    p99_ms: f64,
    cache_max_bytes: usize,
    cache_resident_bytes: usize,
    cache_hits: u64,
    cache_misses: u64,
    cache_evictions: u64,
    peak_rss_mib: Option<f64>,
}

fn run_octree_disk_stream_bench(
    tag: &str,
    total_points: u64,
    chunk_size: usize,
    max_points_per_tile: usize,
    bucket_count: usize,
    cache_budget_bytes: usize,
    query_count: usize,
) -> Result<OctreeBenchMetrics, BenchError> {
    let guard = TempDirGuard::create(tag)?;
    let scratch_dir = guard.path().join("scratch");
    let tile_dir = guard.path().join("tiles");
    fs::create_dir_all(&scratch_dir)?;
    fs::create_dir_all(&tile_dir)?;

    let cfg = OctreeBuildConfig {
        max_points_per_tile,
        max_depth: 16,
        bucket_count,
        scratch_dir,
    };

    let build_start = Instant::now();
    let mut builder = OutOfCoreOctreeBuilder::new(cfg)?;
    let mut rng_state: u64 = 0xA3C0_5CA1_E000_0001 ^ total_points;
    let mut buf = Vec::with_capacity(chunk_size);
    let mut remaining = total_points;

    while remaining > 0 {
        let batch = usize::try_from(remaining.min(chunk_size as u64)).unwrap_or(chunk_size);
        buf.clear();
        for _ in 0..batch {
            let x = UTM_ORIGIN_M[0] + next_unit_f64(&mut rng_state) * DOMAIN_EXTENT_M[0];
            let y = UTM_ORIGIN_M[1] + next_unit_f64(&mut rng_state) * DOMAIN_EXTENT_M[1];
            let z = UTM_ORIGIN_M[2] + next_unit_f64(&mut rng_state) * DOMAIN_EXTENT_M[2];
            let raw = next_u64(&mut rng_state);
            buf.push(PointSample {
                xyz_m: [x, y, z],
                intensity: (raw & 0xFFFF) as u16,
                classification: ((raw >> 16) & 0x1F) as u8,
                rgb: [
                    ((raw >> 24) & 0xFF) as u8,
                    ((raw >> 32) & 0xFF) as u8,
                    ((raw >> 40) & 0xFF) as u8,
                ],
            });
        }
        builder.push_chunk(&buf)?;
        remaining -= batch as u64;
    }

    let (lod_index, disk_source) = builder.finish_to_disk(&tile_dir)?;
    let build_secs = build_start.elapsed().as_secs_f64();

    let indexed_points: u64 = lod_index
        .entries()
        .iter()
        .map(|entry| entry.point_count as u64)
        .sum();
    if indexed_points != total_points {
        return Err(BenchError::Check(format!(
            "octree indexed {indexed_points} points, expected {total_points}"
        )));
    }
    if lod_index.is_empty() {
        return Err(BenchError::Check(
            "octree LOD index is unexpectedly empty".to_owned(),
        ));
    }

    let mut cache = OctreeTileCache::new(cache_budget_bytes);
    let mut latencies_ms = Vec::with_capacity(query_count);

    for step in 0..query_count {
        let frac = (step as f64) / (query_count.max(1) as f64);
        let cx = UTM_ORIGIN_M[0] + frac * (DOMAIN_EXTENT_M[0] - 80.0) + 40.0;
        let cy = UTM_ORIGIN_M[1] + ((step % 5) as f64 * 0.2) * (DOMAIN_EXTENT_M[1] - 80.0) + 40.0;
        let cz = UTM_ORIGIN_M[2] + 30.0;
        let planes = box_frustum_planes(
            [cx - 45.0, cy - 45.0, UTM_ORIGIN_M[2] - 5.0],
            [
                cx + 45.0,
                cy + 45.0,
                UTM_ORIGIN_M[2] + DOMAIN_EXTENT_M[2] + 5.0,
            ],
        );

        let q_start = Instant::now();
        let _payloads =
            cache.request_tiles_for_frustum(&lod_index, &planes, [cx, cy, cz], 16, &disk_source)?;
        latencies_ms.push(q_start.elapsed().as_secs_f64() * 1_000.0);

        let stats = cache.stats();
        if stats.resident_bytes > stats.max_bytes {
            return Err(BenchError::Check(format!(
                "OctreeTileCache exceeded budget: {} > {} bytes",
                stats.resident_bytes, stats.max_bytes
            )));
        }
    }

    latencies_ms.sort_by(f64::total_cmp);
    let stats = cache.stats();
    if stats.hits + stats.misses == 0 {
        return Err(BenchError::Check(
            "expected at least one cache lookup during frustum streaming".to_owned(),
        ));
    }

    let build_mpts_per_sec = if build_secs > 0.0 {
        (total_points as f64 / 1_000_000.0) / build_secs
    } else {
        0.0
    };

    Ok(OctreeBenchMetrics {
        point_count: total_points,
        tile_count: lod_index.len(),
        build_secs,
        build_mpts_per_sec,
        query_count,
        p50_ms: percentile_ms(&latencies_ms, 0.50),
        p99_ms: percentile_ms(&latencies_ms, 0.99),
        cache_max_bytes: stats.max_bytes,
        cache_resident_bytes: stats.resident_bytes,
        cache_hits: stats.hits,
        cache_misses: stats.misses,
        cache_evictions: stats.evictions,
        peak_rss_mib: read_peak_rss_mib(),
    })
}

fn print_octree_markdown(title: &str, m: &OctreeBenchMetrics) {
    let budget_ok = m.cache_resident_bytes <= m.cache_max_bytes;
    println!("\n### {title}");
    println!("| Metric | Value |");
    println!("| --- | --- |");
    println!("| Points indexed | {} |", m.point_count);
    println!("| Disk tiles (`.aeot`) | {} |", m.tile_count);
    println!("| Out-of-core build time | {:.3} s |", m.build_secs);
    println!("| Build throughput | {:.2} M pts/s |", m.build_mpts_per_sec);
    println!("| Frustum stream queries | {} |", m.query_count);
    println!("| Tile-stream p50 latency | {:.3} ms |", m.p50_ms);
    println!("| Tile-stream p99 latency | {:.3} ms |", m.p99_ms);
    println!(
        "| Cache residency / budget | {} / {} bytes (compliant: {budget_ok}) |",
        m.cache_resident_bytes, m.cache_max_bytes
    );
    println!(
        "| Cache hits / misses / evictions | {} / {} / {} |",
        m.cache_hits, m.cache_misses, m.cache_evictions
    );
    println!(
        "| Peak RSS (`VmHWM`) | {} |",
        format_rss_mib(m.peak_rss_mib)
    );
}

/// Streams a valid IFC4.3 ADD2 STEP Part 21 file of at least `target_bytes` directly to disk.
fn write_synthetic_ifc43_stream(path: &Path, target_bytes: u64) -> Result<(u64, u64), BenchError> {
    let file = File::create(path)?;
    let mut writer = BufWriter::with_capacity(1024 * 1024, file);
    let mut written: u64 = 0;

    let header = concat!(
        "ISO-10303-21;\n",
        "HEADER;\n",
        "FILE_DESCRIPTION(('ViewDefinition [ReferenceView]'),'2;1');\n",
        "FILE_NAME('scale_bench.ifc','2026-01-01T00:00:00',('aecr'),('ml-rust'),'aecr','aecr','');\n",
        "FILE_SCHEMA(('IFC4X3_ADD2'));\n",
        "ENDSEC;\n",
        "DATA;\n",
    );
    writer.write_all(header.as_bytes())?;
    written += header.len() as u64;

    let mut entity_id: u64 = 0;
    let mut line_buf = String::with_capacity(160);

    while written < target_bytes {
        let base_id = entity_id + 1;
        let storey = (base_id / 5) % 80;
        let x = ((base_id % 50) as f64) * 6.0;
        let y = (((base_id / 50) % 50) as f64) * 6.0;
        let z = (storey as f64) * 3.5;

        let p_id = base_id;
        let d_id = base_id + 1;
        let ax_id = base_id + 2;
        let pl_id = base_id + 3;
        let wall_id = base_id + 4;

        line_buf.clear();
        let _ = fmt::write(
            &mut line_buf,
            format_args!(
                "#{p_id}=IFCCARTESIANPOINT(({x:.3},{y:.3},{z:.3}));\n\
                 #{d_id}=IFCDIRECTION((0.,0.,1.));\n\
                 #{ax_id}=IFCAXIS2PLACEMENT3D(#{p_id},#{d_id},$);\n\
                 #{pl_id}=IFCLOCALPLACEMENT($,#{ax_id});\n\
                 #{wall_id}=IFCWALL('0000000000000000000001',$,'WALL-{wall_id}',$,$,#{pl_id},$,$,.STANDARD.);\n"
            ),
        );
        writer.write_all(line_buf.as_bytes())?;
        written += line_buf.len() as u64;
        entity_id += 5;
    }

    let footer = "ENDSEC;\nEND-ISO-10303-21;\n";
    writer.write_all(footer.as_bytes())?;
    written += footer.len() as u64;
    writer.flush()?;

    Ok((entity_id, written))
}

struct IfcIndexBenchMetrics {
    file_bytes: u64,
    entity_count: u64,
    write_secs: f64,
    index_secs: f64,
    mib_per_sec: f64,
    entities_per_sec: f64,
    peak_rss_mib: Option<f64>,
}

fn run_ifc_stream_index_bench(
    tag: &str,
    target_bytes: u64,
) -> Result<IfcIndexBenchMetrics, BenchError> {
    let guard = TempDirGuard::create(tag)?;
    let ifc_path = guard.path().join("synthetic_ifc43.ifc");

    let write_start = Instant::now();
    let (expected_entities, file_bytes) = write_synthetic_ifc43_stream(&ifc_path, target_bytes)?;
    let write_secs = write_start.elapsed().as_secs_f64();

    let limits = ScanLimits {
        max_file_bytes: file_bytes.saturating_add(64 * 1024 * 1024),
        max_entities: usize::try_from(expected_entities.saturating_add(1024)).unwrap_or(50_000_000),
        ..ScanLimits::default()
    };

    let index_start = Instant::now();
    let mut reader = File::open(&ifc_path)?;
    let index = index_reader(&mut reader, &limits)?;
    let index_secs = index_start.elapsed().as_secs_f64();

    let indexed_entities = index.len() as u64;
    if indexed_entities != expected_entities {
        return Err(BenchError::Check(format!(
            "IFC streaming index drop detected: indexed {indexed_entities}, expected {expected_entities}"
        )));
    }

    let file_mib = (file_bytes as f64) / (1024.0 * 1024.0);
    let mib_per_sec = if index_secs > 0.0 {
        file_mib / index_secs
    } else {
        0.0
    };
    let entities_per_sec = if index_secs > 0.0 {
        (indexed_entities as f64) / index_secs
    } else {
        0.0
    };

    Ok(IfcIndexBenchMetrics {
        file_bytes,
        entity_count: indexed_entities,
        write_secs,
        index_secs,
        mib_per_sec,
        entities_per_sec,
        peak_rss_mib: read_peak_rss_mib(),
    })
}

fn print_ifc_markdown(title: &str, m: &IfcIndexBenchMetrics) {
    let mib = (m.file_bytes as f64) / (1024.0 * 1024.0);
    println!("\n### {title}");
    println!("| Metric | Value |");
    println!("| --- | --- |");
    println!(
        "| IFC4.3 file size | {mib:.2} MiB ({} bytes) |",
        m.file_bytes
    );
    println!("| Entities indexed (zero-drop) | {} |", m.entity_count);
    println!("| Synthetic stream write time | {:.3} s |", m.write_secs);
    println!("| Streaming index time | {:.3} s |", m.index_secs);
    println!("| Index throughput (bytes) | {:.2} MiB/s |", m.mib_per_sec);
    println!(
        "| Index throughput (entities) | {:.2} M ent/s |",
        m.entities_per_sec / 1_000_000.0
    );
    println!(
        "| Peak RSS (`VmHWM`) | {} |",
        format_rss_mib(m.peak_rss_mib)
    );
}

#[test]
fn scale_smoke_100k_octree_disk_stream_and_ifc_index() -> Result<(), BenchError> {
    let octree =
        run_octree_disk_stream_bench("smoke-100k", 100_000, 10_000, 4_096, 16, 512 * 1024, 16)?;
    assert_eq!(octree.point_count, 100_000);
    assert!(octree.tile_count > 0);
    assert!(octree.cache_resident_bytes <= octree.cache_max_bytes);
    assert!(octree.cache_hits + octree.cache_misses > 0);

    let ifc = run_ifc_stream_index_bench("smoke-ifc", 4 * 1024 * 1024)?;
    assert!(ifc.file_bytes >= 4 * 1024 * 1024);
    assert!(ifc.entity_count > 0);
    Ok(())
}

#[test]
#[ignore = "full-scale 10M point out-of-core benchmark; run with --release -- --ignored --nocapture"]
fn bench_10m_points_out_of_core_octree_stream() -> Result<(), BenchError> {
    let metrics = run_octree_disk_stream_bench(
        "bench-10m",
        10_000_000,
        100_000,
        65_536,
        64,
        64 * 1024 * 1024,
        100,
    )?;
    print_octree_markdown("10M-Point Out-of-Core Octree Disk Stream", &metrics);
    assert_eq!(metrics.point_count, 10_000_000);
    assert!(metrics.cache_resident_bytes <= metrics.cache_max_bytes);
    Ok(())
}

#[test]
#[ignore = "full-scale 100M point out-of-core benchmark; run with --release -- --ignored --nocapture"]
fn bench_100m_points_out_of_core_octree_stream() -> Result<(), BenchError> {
    let metrics = run_octree_disk_stream_bench(
        "bench-100m",
        100_000_000,
        250_000,
        65_536,
        128,
        128 * 1024 * 1024,
        100,
    )?;
    print_octree_markdown("100M-Point Out-of-Core Octree Disk Stream", &metrics);
    assert_eq!(metrics.point_count, 100_000_000);
    assert!(metrics.cache_resident_bytes <= metrics.cache_max_bytes);
    Ok(())
}

#[test]
#[ignore = "full-scale 1800 MiB IFC4.3 streaming index benchmark; run with --release -- --ignored --nocapture"]
fn bench_1800mb_streamed_ifc43_index() -> Result<(), BenchError> {
    let target_bytes = 1_800_u64 * 1024 * 1024;
    let metrics = run_ifc_stream_index_bench("bench-1800mb-ifc43", target_bytes)?;
    print_ifc_markdown("1,800 MiB Streamed IFC4.3 STEP Index", &metrics);
    assert!(metrics.file_bytes >= target_bytes);
    assert!(metrics.entity_count > 0);
    Ok(())
}
