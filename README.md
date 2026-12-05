<div align="center">

# aecr

<h3>Open-source AEC and BIM platform in pure Rust. Global, modular, and GPU-ready.</h3>

<p>
Parametric building and civil modeling, quantity takeoff, building code checking, 2D vector drawings, project sync, and AI tooling, built on <a href="https://github.com/ml-rust/cadr">cadr</a>, <a href="https://github.com/ml-rust/ifcr">ifcr</a>, <a href="https://github.com/ml-rust/hydr">hydr</a>, and <a href="https://github.com/ml-rust/numr">numr</a>.
</p>

<p>
  <a href="#studio-screenshots"><strong>Studio</strong></a>
  ·
  <a href="#crates"><strong>Crates</strong></a>
  ·
  <a href="#country-and-regional-packs"><strong>Regional Packs</strong></a>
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

`aecr` is an open-source architecture, engineering, and construction (AEC) platform written in Rust. It brings parametric 3D modeling, cost estimation, code compliance, 2D drawing generation, civil site work, and team collaboration into one modular workspace with no C++ or Python dependencies.

- Every edit runs through a transactional command log with undo/redo, so cost tables, compliance checks, and 2D drawings stay in sync with the 3D model.
- Regional building codes, currencies, and cost rate books are loaded from JSON spec packs — nothing is hardcoded to a single country.
- Built on [cadr](https://github.com/ml-rust/cadr) (3D CAD), [ifcr](https://github.com/ml-rust/ifcr) (IFC4 / IFC4.3 & IDS), [hydr](https://github.com/ml-rust/hydr) (hydraulics), [femr](https://github.com/ml-rust/femr) (FEA), [electr](https://github.com/ml-rust/electr) (power systems), [mepr](https://github.com/ml-rust/mepr) (HVAC/piping/fire), [solvr](https://github.com/ml-rust/solvr), and [numr](https://github.com/ml-rust/numr) (CPU, CUDA, and WebGPU compute).
- Bidirectional analytical exchange bridges for **IFC4.3 ADD2**, **SAF** (Structural Analytical Format), **EPANET 2.2 `.inp`**, and **EPA SWMM 5.x `.inp`**.

Not supported yet:

- Binary `.dwg` export (`aecr-draw` exports SVG, PDF 1.4, ISO 19005-2 PDF/A-2b, and ASCII DXF).

## Studio Screenshots

Captured automatically on every push to `main` from the real `dioxus-native` app (`dark` and `light` themes on the [`screenshots`](https://github.com/ml-rust/aecr/tree/screenshots) branch).

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/ml-rust/aecr/screenshots/dark/studio-3d-model.png">
  <source media="(prefers-color-scheme: light)" srcset="https://raw.githubusercontent.com/ml-rust/aecr/screenshots/light/studio-3d-model.png">
  <img alt="AECR Studio 3D Model" src="https://raw.githubusercontent.com/ml-rust/aecr/screenshots/dark/studio-3d-model.png">
</picture>

| 2D Plan Sheet (ISO A3) | AI Spatial Diff & MCP |
| --- | --- |
| <picture><source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/ml-rust/aecr/screenshots/dark/studio-2d-sheet.png"><source media="(prefers-color-scheme: light)" srcset="https://raw.githubusercontent.com/ml-rust/aecr/screenshots/light/studio-2d-sheet.png"><img alt="AECR Studio 2D Plan Sheet" src="https://raw.githubusercontent.com/ml-rust/aecr/screenshots/dark/studio-2d-sheet.png"></picture> | <picture><source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/ml-rust/aecr/screenshots/dark/studio-ai-diff.png"><source media="(prefers-color-scheme: light)" srcset="https://raw.githubusercontent.com/ml-rust/aecr/screenshots/light/studio-ai-diff.png"><img alt="AECR Studio AI Spatial Diff" src="https://raw.githubusercontent.com/ml-rust/aecr/screenshots/dark/studio-ai-diff.png"></picture> |

| 5D Cost BOQ | Sync & ISO 19650 CDE |
| --- | --- |
| <picture><source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/ml-rust/aecr/screenshots/dark/studio-5d-boq.png"><source media="(prefers-color-scheme: light)" srcset="https://raw.githubusercontent.com/ml-rust/aecr/screenshots/light/studio-5d-boq.png"><img alt="AECR Studio 5D Cost BOQ" src="https://raw.githubusercontent.com/ml-rust/aecr/screenshots/dark/studio-5d-boq.png"></picture> | <picture><source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/ml-rust/aecr/screenshots/dark/studio-sync-cde.png"><source media="(prefers-color-scheme: light)" srcset="https://raw.githubusercontent.com/ml-rust/aecr/screenshots/light/studio-sync-cde.png"><img alt="AECR Studio Sync and CDE" src="https://raw.githubusercontent.com/ml-rust/aecr/screenshots/dark/studio-sync-cde.png"></picture> |

## Crates

| Crate | What it does |
| --- | --- |
| [`aecr-pig`](crates/aecr-pig) | Parametric project graph, datum anchors, command log with undo/redo, Tier 2 physics verification (`femr`/`electr`/`mepr`), and optional `redb` + `rkyv` binary store (`store`) |
| [`aecr-cost`](crates/aecr-cost) | Bill of Quantities (BOQ) takeoff, BS 8666:2020 rebar cages and Bar Bending Schedules, pluggable currency/region rate books, variation diffs, and CSV/JSON/XLSX export |
| [`aecr-codes`](crates/aecr-codes) | Configurable building code checker for fire safety, accessibility, lighting, and ventilation |
| [`aecr-draw`](crates/aecr-draw) | 2D symbolic plans and sections, ISO 19005-2 PDF/A-2b calculation dossiers, shear/moment diagrams, title blocks, and SVG, PDF/A-2b, and DXF export |
| [`aecr-arch`](crates/aecr-arch) | Parametric walls, doors, windows, slabs, stairs, and roofs |
| [`aecr-civil`](crates/aecr-civil) | Terrain surfaces, grading, road alignments, cut/fill earthworks, and stormwater detention sizing |
| [`aecr-sync`](crates/aecr-sync) | ISO 19650 container workflow, review gates, element checkout locks, delta merge engine, and optional live `axum` HTTP/WebSocket sync server (`server`) |
| [`aecr-ai`](crates/aecr-ai) | Structured tool router, MCP tool definitions, and dry-run diff review for local or remote AI assistants |
| [`aecr-view`](crates/aecr-view) | Native and WASM `wgpu` 3D/2D viewport with orbit camera, section box, SAH BVH picking, overlays, and zero-copy `numr` GPU rendering (`wgpu`) |
| [`aecr-app`](crates/aecr-app) | Pure-Rust `dioxus-native` desktop AECR Studio workbench with dark/light themes, 3D/2D views, 5D BOQ, AI Spatial Diff, ISO 19650 CDE, and headless screenshot capture |
| [`aecr-cli`](crates/aecr-cli) | Command-line tool (`init`, `info`, `validate`, `boq`, `check`, `draw`, `apply`, `mcp-stdio`) |

## Country and Regional Packs

`aecr` ships with neutral ISO/SI defaults (`iso/generic` rates in USD and `iso-baseline` building rules) and loads country or city regulations and rate schedules from JSON packs under [`data/packs/`](data/packs).

- Pass `--rate-pack <path-or-id>` and `--rule-pack <path-or-id>` to use any country's schedule of rates or building code without changing Rust code.
- Optional sample regional packs are included under [`data/packs/my/`](data/packs/my) as a reference for authoring your own country packs. See [`data/packs/README.md`](data/packs/README.md).

## CLI Quick Start

```bash
# Create a new project
aecr-cli init project.aecr --name "Office Block" --container PRJ1-ARC-ZZ-01-M3-A-0001

# Preview an AI tool proposal, then commit it
aecr-cli apply project.aecr --ai-tool proposal.json
aecr-cli apply project.aecr --ai-tool proposal.json --commit --actor architect-1

# Inspect a project or an IFC model
aecr-cli info project.aecr --json
aecr-cli info model.ifc --json

# Check an IFC model against an IDS 1.0 file
aecr-cli validate model.ifc --ids requirements.ids

# Generate a Bill of Quantities (CSV or JSON)
aecr-cli boq project.aecr --format csv

# Run building code checks with any rule pack
aecr-cli check building.json --rule-pack iso-baseline

# Export 2D drawings (svg, pdf, dxf-r12, dxf-r2000)
aecr-cli draw project.aecr --format svg --out plan.svg
aecr-cli draw project.aecr --format pdf --out plan.pdf
```

## Backends

| Runtime | Feature | Precision | Notes |
| --- | --- | --- | --- |
| `CpuRuntime` | Default (`rayon`) or `--no-default-features` | `F64`, `F32` | Default backend |
| `CudaRuntime` | `cuda` | `F64`, `F32` | NVIDIA GPUs via `numr/cuda` |
| `WgpuRuntime` | `wgpu` | `F32` | Vulkan, Metal, and DirectX 12 via `numr/wgpu` |

## Building from Source

Requires Rust 1.95 or newer:

```bash
git clone https://github.com/ml-rust/aecr.git
cd aecr
cargo nextest run --workspace
```

## License

Apache License 2.0. See [LICENSE](LICENSE).
