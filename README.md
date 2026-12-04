<div align="center">

# aecr

<h3>Open-source AEC and BIM platform in pure Rust. Global, modular, and GPU-ready.</h3>

<p>
Parametric building and civil modeling, quantity takeoff, building code checking, 2D vector drawings, project sync, and AI tooling, built on <a href="https://github.com/ml-rust/cadr">cadr</a>, <a href="https://github.com/ml-rust/ifcr">ifcr</a>, <a href="https://github.com/ml-rust/hydr">hydr</a>, and <a href="https://github.com/ml-rust/numr">numr</a>.
</p>

<p>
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
- Built on [cadr](https://github.com/ml-rust/cadr) (3D CAD), [ifcr](https://github.com/ml-rust/ifcr) (IFC4 / IFC4.3 & IDS), [hydr](https://github.com/ml-rust/hydr) (hydraulics), [solvr](https://github.com/ml-rust/solvr), and [numr](https://github.com/ml-rust/numr) (CPU, CUDA, and WebGPU compute).

Not supported yet:

- Interactive 3D desktop or web viewport UI (libraries and headless CLI work today).
- Binary `.dwg` export and digitally signed PDF/A-2b (`aecr-draw` exports SVG, PDF 1.4, and ASCII DXF).
- Live network sync server (`aecr-sync` provides the ISO 19650 workflow, workset locks, and delta merge engine).

## Crates

| Crate | What it does |
| --- | --- |
| [`aecr-pig`](crates/aecr-pig) | Parametric project graph, datum anchors, command log with undo/redo, and verification tracking |
| [`aecr-cost`](crates/aecr-cost) | Bill of Quantities (BOQ) takeoff, pluggable currency/region rate books, variation diffs, and CSV/JSON export |
| [`aecr-codes`](crates/aecr-codes) | Configurable building code checker for fire safety, accessibility, lighting, and ventilation |
| [`aecr-draw`](crates/aecr-draw) | 2D plans and sections with layers, hatches, dimensions, title blocks, and SVG, PDF, and DXF export |
| [`aecr-arch`](crates/aecr-arch) | Parametric walls, doors, windows, slabs, stairs, and roofs |
| [`aecr-civil`](crates/aecr-civil) | Terrain surfaces, grading, road alignments, cut/fill earthworks, and stormwater detention sizing |
| [`aecr-sync`](crates/aecr-sync) | ISO 19650 container workflow, review gates, element checkout locks, and branch merging |
| [`aecr-ai`](crates/aecr-ai) | Structured tool router and dry-run diff review for local or remote AI assistants |
| [`aecr-cli`](crates/aecr-cli) | Command-line tool (`init`, `info`, `validate`, `boq`, `check`, `draw`, `apply`) |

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

Requires Rust 1.95 or newer. Clone the sibling repositories into the same parent folder and copy the example Cargo config:

```bash
git clone https://github.com/ml-rust/ifcr.git
git clone https://github.com/ml-rust/cadr.git
git clone https://github.com/ml-rust/hydr.git
git clone https://github.com/ml-rust/aecr.git
cd aecr
cp .cargo/config.toml.example .cargo/config.toml
cargo nextest run --workspace
```

## License

Apache License 2.0. See [LICENSE](LICENSE).
