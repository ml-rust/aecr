<div align="center">

# aecr

<h3>Open-source AEC and BIM platform in pure Rust. Parametric. Deterministic. GPU-native.</h3>

<p>
Parametric Intent Graph, live SMM2/MyCESMM2 quantity takeoff, Malaysian statutory compliance (UBBL, Sarawak SBO, Sabah, BOMBA, MS 1184), associative 2D sheets (SVG, PDF, DXF), architectural &amp; civil authoring, ISO 19650 sync, and bounded AI MCP tooling on <a href="https://github.com/ml-rust/cadr">cadr</a>, <a href="https://github.com/ml-rust/ifcr">ifcr</a>, <a href="https://github.com/ml-rust/hydr">hydr</a>, and <a href="https://github.com/ml-rust/numr">numr</a>.
</p>

<p>
  <a href="#crates"><strong>Crates</strong></a>
  ·
  <a href="#what-works"><strong>What works</strong></a>
  ·
  <a href="#cli-quick-start"><strong>CLI</strong></a>
  ·
  <a href="#backends"><strong>Backends</strong></a>
  ·
  <a href="#building-from-source"><strong>Build</strong></a>
</p>

<p>
  <a href="https://discord.gg/jBhFk9kHPg">
    <img src="https://img.shields.io/discord/1453357769720594543?label=Discord&logo=discord&logoColor=white&color=5865F2" alt="Join the Discord">
  </a>
</p>

<p>
  <a href="https://github.com/ml-rust/aecr/actions/workflows/ci.yml">
    <img src="https://img.shields.io/github/actions/workflow/status/ml-rust/aecr/ci.yml?branch=main&label=ci" alt="CI status">
  </a>
  <a href="LICENSE">
    <img src="https://img.shields.io/github/license/ml-rust/aecr" alt="License">
  </a>
  <a href="https://github.com/ml-rust/aecr/stargazers">
    <img src="https://img.shields.io/github/stars/ml-rust/aecr?style=social" alt="GitHub stars">
  </a>
</p>

</div>

`aecr` is a pure-Rust (`#![forbid(unsafe_code)]`) AEC and BIM platform built from scratch on the `ml-rust` numerical, CAD, openBIM, and hydraulics stack. Every model edit flows through a single transactional Command Bus, updates a SHA-256 content-addressed Parametric Intent Graph, and drives live BOQ takeoff, statutory compliance, and 2D vector sheets deterministically.

```text
CLI / AI MCP (aecr-ai) → CommandBus → Parametric Intent Graph (aecr-pig)
                                          ├── Geometry   : cadr (B-Rep, NURBS, Constraints, HLR)
                                          ├── OpenBIM    : ifcr (IFC4 / IFC4.3, IDS 1.0)
                                          ├── Domains    : aecr-arch · aecr-civil (hydr MSMA + solvr TIN)
                                          ├── Compliance : aecr-codes (UBBL / SBO / Sabah / BOMBA / MS 1184)
                                          ├── Cost (5D)  : aecr-cost (SMM2 / MyCESMM2 / JKR SOR, integer sen)
                                          ├── Drawings   : aecr-draw (SVG, PDF 1.4, DXF R12 & R2000)
                                          └── CDE Sync   : aecr-sync (ISO 19650 gates, worksets, delta sync)
```

## Why `aecr`

- **Single source of truth**: Authoring nodes store semantic datum anchors (`GridLine`, `LevelDatum`, `FaceAnchor` with `TopoTag` + `FaceSignature`), never brittle face index integers.
- **Malaysian statutory & cost data as versioned JSON**: Peninsular UBBL 1984 (2021 Amendment), Sarawak SBO 1994, Sabah Building By-Laws, BOMBA fire rules, MS 1184 accessibility, and 16-state JKR SOR / MyCESMM2 rate packs live under [`data/malaysia/`](data/malaysia) with clause citations.
- **Zero-bypass AI tooling**: `aecr-ai` constrains tool calls with GBNF and JSON Schema, bounds spatial queries to 50 items, dry-runs proposals on a cloned `CommandBus`, and commits only accepted diff groups atomically.
- **Native multi-runtime**: Placement transforms and geometry kernels dispatch over `numr::Runtime` (`CpuRuntime`, `CudaRuntime`, `WgpuRuntime`) with `F64` engineering/geodetic precision and `F32` viewport support.

## Crates

| Crate | What it does |
| --- | --- |
| [`aecr-pig`](crates/aecr-pig) | Content-addressed Parametric Intent Graph (SHA-256), semantic datum anchors, JSON Command Bus with bit-for-bit undo/redo, 3-tier verification pipeline, and `numr`/`ifcr`/`cadr` bridges |
| [`aecr-cost`](crates/aecr-cost) | Live deterministic BOQ compiler for Malaysian SMM2 (`> 0.5 m²` opening deduction audit) and MyCESMM2, integer-sen MYR math, 16-state JKR SOR rate packs, VO diffs, and CSV/JSON export |
| [`aecr-codes`](crates/aecr-codes) | Multi-jurisdiction Malaysian statutory code engine (Peninsular UBBL, Sarawak SBO, Sabah By-Laws, BOMBA fire safety, MS 1184 accessibility) with clause-cited `ComplianceReport`s |
| [`aecr-draw`](crates/aecr-draw) | Associative 2D sheet generation over `cadr::hlr` with Malaysian PBT layers, ISO A1/A3/A4 title blocks, scale bars, hole-skipping hatches, dimension chains, and SVG / PDF 1.4 / DXF R12 & R2000 export |
| [`aecr-arch`](crates/aecr-arch) | Parametric multi-layer walls, doors/windows, slabs with voids, stairs with UBBL/MS 1184 checks, and flat/mono-pitch/gable roofs built on exact-rational `cadr::brep` Booleans |
| [`aecr-civil`](crates/aecr-civil) | Delaunay TIN/DEM grading (`solvr`), 3D alignments with Fresnel clothoids, zero-crossing cut/fill earthworks (`Class E`), and MSMA 2nd Ed. OSD stormwater sizing via `hydr` |
| [`aecr-sync`](crates/aecr-sync) | ISO 19650 CDE container state machine (`WIP` → `Shared` → `Published` → `Archived`), `VerificationPipeline` promotion gates, workset borrow leases, and Merkle-DAG delta sync |
| [`aecr-ai`](crates/aecr-ai) | Bounded spatial MCP router, GBNF & JSON Schema tool definitions, and zero-bypass dry-run `SpatialDiffSession` staging |
| [`aecr-cli`](crates/aecr-cli) | Unified `aecr-cli` binary (`init`, `info`, `validate`, `boq`, `check`, `draw`, `apply`) |

## What works

| Workflow | Crates | Status |
| --- | --- | --- |
| `.aecr` project lifecycle, undo/redo, SHA-256 graph & `numr` transforms | `aecr-pig`, `aecr-cli` | Works |
| IFC4 / IFC4.3 inspection and IDS 1.0 XML validation | `ifcr`, `aecr-cli` | Works |
| SMM2 + MyCESMM2 BOQ takeoff, 16-state JKR rates, VO diff, CSV/JSON | `aecr-cost`, `aecr-cli` | Works |
| Peninsular UBBL / Sarawak SBO / Sabah / BOMBA / MS 1184 compliance | `aecr-codes`, `aecr-cli` | Works |
| Associative 2D sheets to SVG, PDF 1.4, and ASCII DXF (R12 & R2000) | `aecr-draw`, `cadr`, `aecr-cli` | Works |
| Parametric walls, openings, slabs, stairs, roofs with exact Booleans | `aecr-arch`, `cadr` | Works |
| Delaunay TIN, clothoid alignments, cut/fill earthworks, `hydr` OSD | `aecr-civil`, `hydr`, `solvr` | Works |
| ISO 19650 promotion gates, borrow leases, and Merkle-DAG delta sync | `aecr-sync`, `aecr-pig` | Works |
| GBNF/JSON-Schema MCP routing and dry-run spatial diff staging | `aecr-ai`, `aecr-pig` | Works |

### Not supported yet

- Interactive desktop/web 3D viewport GUI (libraries and headless CLI are ready; viewport integration is separate).
- Binary `.dwg` export and PDF/A-2b PAdES digital signature embedding (`aecr-draw` exports SVG, PDF 1.4, and ASCII DXF R12/R2000).
- Live network transport (HTTP/3 / QUIC server) for `aecr-sync` (`aecr-sync` provides the deterministic state machine, promotion gates, and `DeltaEnvelope` sync protocol).

## CLI Quick Start

Initialize a project, stage and commit a node via the AI MCP router, inspect the project, compile a Malaysian BOQ, and export 2D drawings:

```bash
# 1. Initialize an ISO 19650 project container
aecr-cli init project.aecr --name "KL Tower" --container PRJ1-ARC-ZZ-01-M3-A-0001 --state selangor

# 2. Dry-run an AI tool proposal, then commit it atomically
aecr-cli apply project.aecr --ai-tool proposal.json
aecr-cli apply project.aecr --ai-tool proposal.json --commit --actor architect-1

# 3. Inspect project metadata or any .ifc model
aecr-cli info project.aecr --json
aecr-cli info model.ifc --json

# 4. Validate an IFC file against buildingSMART IDS 1.0 XML
aecr-cli validate model.ifc --ids requirements.ids

# 5. Compile a deterministic MYR Bill of Quantities (CSV or JSON)
aecr-cli boq project.aecr --state selangor --format csv

# 6. Evaluate Malaysian statutory compliance and test ISO 19650 Shared promotion
aecr-cli check building_compliance.json --jurisdiction peninsular_ubbl --promote-shared

# 7. Export associative 2D vector drawings (svg, pdf, dxf-r12, dxf-r2000)
aecr-cli draw project.aecr --format svg --out plan.svg
aecr-cli draw project.aecr --format pdf --out plan.pdf
```

## Backends

| Runtime | Feature | `F64` | `F32` | Notes |
| --- | --- | --- | --- | --- |
| `CpuRuntime` | `default` (`rayon`) or `--no-default-features` | Yes | Yes | Reference backend across all crates |
| `CudaRuntime` | `cuda` | Yes | Yes | Forwards to `numr/cuda`, `cadr/cuda`, `ifcr/cuda` |
| `WgpuRuntime` | `wgpu` | Rejected cleanly | Yes | Forwards to `numr/wgpu`, `cadr/wgpu`, `ifcr/wgpu` |

## Building from Source

Requires Rust 1.95 or newer. Until `ifcr`, `cadr`, and `hydr 0.3.1` are published to crates.io, clone sibling repositories into the same parent directory and copy the example Cargo config:

```bash
git clone https://github.com/ml-rust/ifcr.git
git clone https://github.com/ml-rust/cadr.git
git clone https://github.com/ml-rust/hydr.git
git clone https://github.com/ml-rust/aecr.git
cd aecr
cp .cargo/config.toml.example .cargo/config.toml
cargo nextest run --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

## License

Apache License 2.0. See [LICENSE](LICENSE).
