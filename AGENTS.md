# AGENTS.md

Workspace rules for `aecr` — unified pure-Rust open-source AEC/BIM platform on `ml-rust`.

## Architectural Invariants

- **Zero C++ CAD/solver dependencies**: All geometry (`cadr`), IFC (`ifcr`), hydraulics (`hydr`), math (`numr`, `solvr`), and AI (`boostr`, `blazr`) run in pure Rust.
- **Multi-runtime & multi-DType (`numr`)**: Every data-parallel geometry, tessellation, spatial/BVH, physics, and inference pipeline must stay generic over `R: numr::Runtime` (CPU, CUDA, WGPU, WASM) and multi-`DType` (`F64` for engineering/geodesy, `F32` for WGPU/WASM rendering and fast preview) so nothing is built twice.
- **PIG is the sole canonical store**: `aecr-pig` holds the Parametric Intent Graph, semantic datum anchors, and transactional Command Bus. IFC4.3 (`ifcr`) is the lossless import, export, and federation boundary.
- **Three-tier async verification**:
  - Tier 0 (`<16 ms` sync): drag preview, coarse AABB, approximate BQ delta.
  - Tier 1 (`<250 ms` async on mouse-up): dirty-node geometry rebuild, narrow clash, exact geometric takeoff, algebraic code checks.
  - Tier 2 (background snapshot worker): global FEA, 2D shallow-water hydraulics, thermal/MEP loops, navmesh rebuild. Edits commit immediately with `VerificationState::Stale`.
- **Zero-hallucination AI**: Agents emit only schema-validated Command Bus RPCs staged in Spatial Diff Mode. LLMs never compute loads, rebar, hydraulics, or BQ totals.
- **Separate statutory data**: All regulatory tables, jurisdiction packs (Peninsular UBBL, Sarawak SBO, Sabah), and rate books live under `data/` with official clause citations, never hardcoded in Rust logic.
- **Zero proprietary reverse-engineering**: Never add `.rvt` binary reverse-engineering or GPL/LGPL/non-commercial dependencies.
- **Small modules**: Keep source files focused (~200–500 LOC). Never create monolithic god-files.

## Public Repo Hygiene

- Never put internal plans, research notes, strategic direction, or dev logs in `README.md`, `docs/`, code comments, or commits. Keep them in gitignored `research/`, `plans/`, or `devlog/`.
- Commit `Cargo.lock` only when resolved against published crates.io versions. Never commit a `Cargo.lock` generated with local `.cargo/config.toml` `[patch.crates-io]` overrides, `.cargo/config.toml`, machine-local paths, or downstream deployment details.

## Build & Test

- Copy `.cargo/config.toml.example` to `.cargo/config.toml` for local sibling crate paths.
- Check before committing:
  - `cargo fmt --all --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo doc --workspace --no-deps` (with `RUSTDOCFLAGS="-D warnings"`)
  - `cargo nextest run --workspace --all-targets`
  - `cargo test --workspace --doc`
