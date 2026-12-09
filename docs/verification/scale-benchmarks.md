# Production Scale Verification Benchmarks

Measured `--release` benchmarks on a 32-core x86_64 Linux host (125 GiB RAM, NVMe scratch).

Reproduce locally:

```bash
cargo test --release --test scale_benchmarks -- --ignored --nocapture --test-threads=1
```

## 1. 10M-Point Out-of-Core Octree Disk Stream

- Engine: `aecr_civil::octree::{OutOfCoreOctreeBuilder::finish_to_disk, DiskTileSource, OctreeTileCache}` (`AEOT` v1)
- Budget: `64 MiB` (`67,108,864` bytes) CPU tile cache

| Metric | Measured Value |
| --- | --- |
| Points indexed | `10,000,000` |
| Disk tiles (`.aeot`) | `512` |
| Out-of-core build time | `1.783 s` |
| Build throughput | `5.61 M pts/s` |
| Frustum stream queries | `100` |
| Tile-stream p50 latency | `0.697 ms` |
| Tile-stream p99 latency | `3.921 ms` |
| Cache residency / budget | `66,844,624 / 67,108,864 bytes` (compliant) |
| Cache hits / misses / evictions | `1,330 / 270 / 56` |
| Peak RSS (`VmHWM`) | `155.26 MiB` |

## 2. 100M-Point Out-of-Core Octree Disk Stream

- Engine: `aecr_civil::octree::{OutOfCoreOctreeBuilder::finish_to_disk, DiskTileSource, OctreeTileCache}` (`AEOT` v1)
- Budget: `128 MiB` (`134,217,728` bytes) CPU tile cache

| Metric | Measured Value |
| --- | --- |
| Points indexed | `100,000,000` |
| Disk tiles (`.aeot`) | `4,096` |
| Out-of-core build time | `226.261 s` |
| Build throughput | `0.44 M pts/s` |
| Frustum stream queries | `100` |
| Tile-stream p50 latency | `2.235 ms` |
| Tile-stream p99 latency | `4.743 ms` |
| Cache residency / budget | `134,004,576 / 134,217,728 bytes` (compliant) |
| Cache hits / misses / evictions | `1,028 / 572 / 229` |
| Peak RSS (`VmHWM`) | `155.61 MiB` |

## 3. 1,800 MiB Streamed IFC4.3 STEP Index

- Engine: `ifcr::step::index_reader` (streaming byte-offset indexer, zero silent drops)
- Target budget: `< 4 GiB` peak RSS

| Metric | Measured Value |
| --- | --- |
| IFC4.3 file size | `1,800.00 MiB` (`1,887,436,983` bytes) |
| Entities indexed (zero-drop) | `34,257,660` |
| Synthetic stream write time | `3.690 s` |
| Streaming index time | `4.998 s` |
| Index throughput (bytes) | `360.12 MiB/s` |
| Index throughput (entities) | `6.85 M ent/s` |
| Peak RSS (`VmHWM`) | `1,603.33 MiB` (`1.57 GiB`) |
