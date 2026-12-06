# Changelog

## 0.9.0

- `aecr-cost`: add 3D parametric rebar cage generation (`rebar_cage::RebarCage3D`) for beams, columns, and pad footings with 135-degree seismic hooks, BS 8666:2020 bend radii, and exact BBS mass reconciliation.
- `aecr`: add open-source C# Revit bridge (`bridges/aecr-revit-bridge/`) and `sonic-rs` exchange contract (`revit_bridge`) with atomic `Command::SetSharedCoordinates`.

## 0.8.0

- `aecr-pig`: expand `FamilyCatalog::with_starter_library()` from 12 to 54 typed parametric families (Roofs, Ceilings, Stairs, Ramps, Railings, Elevators, Doors/Windows, Furniture/Benches, Site/Landscape, Structural, and MEP/Fire) and add `FamilyCatalog::search`.
- `aecr`: add `fluxbench` architectural B-Rep benchmark suite (`benches/arch_brep.rs` covering roofs, stairs, curtain walls, slanted walls, and arc walls).

## 0.7.0

- `aecr-pig`: add binary MessagePack node payload variant (`NodePayload::CustomMsgPack(Vec<u8>)`) powered by `zerompk`, with `encode_msgpack`/`decode_msgpack`, finite-float validation, deterministic Merkle hashing, and `PigStore` persistence.
- `aecr-pig`, `aecr-ai`, `aecr-cli`, `aecr`: adopt `sonic-rs` for SIMD JSON parsing and serialization at external wire boundaries (`apply_json`, MCP JSON-RPC, SAF `.saf.json`, and `mcp-stdio`).

## 0.6.1

- `workspace`: upgrade `cadr` and `ifcr` dependencies to `0.3`, enable `serde_json` `float_roundtrip` for exact Merkle hash parity on reload, and add `fluxbench` 20-storey tower benchmark suite (`benches/tower_scale.rs`).
- `aecr-pig`: defer Merkle root-hash recomputation to the end of `CommandBus::apply_batch` for 15x faster multi-storey type propagation.

## 0.6.0

- `workspace`: extract desktop studio into `ml-rust/aec-studio`; `aecr` is now a pure domain-engine and CLI workspace.
- `aecr-pig`: add precision 2D/3D object snap and measurement engine (`snap`), atomic undoable CAD modify operations with `PinRegistry` (`modify`), and typed parametric `FamilyCatalog`, atomic type propagation, `ElementGroup`, `copy_nodes_to_level`, and 12-family starter library (`family`).
- `aecr-arch`: add curtain wall B-Rep generation and takeoff (`curtain_wall`), wall layer join priorities 1-5 with reveal wrapping, and slanted/arc wall B-Rep generators (`wall_join`).
- `aecr-draw`: add `ViewRegistry` with `ViewRange`, `UnderlaySpec`, rule-based view filters, and `compile_area_plan` (`view_registry`), two-way formula `ScheduleTable` with `apply_schedule_cell_edit` (`schedule`), `KeynoteDatabase` and per-sheet legends (`keynote`), and multi-format `publish_sheet_set` with `TransmittalMatrix` (`publisher`).

## 0.5.0

- `aecr-pig`: add canonical BIM context (`bim_context`: phases, design options, named worksets, shared coordinates), ACID `v1 -> v2` store schema migration, and `DRAFT_WAL` crash-recovery journal (`recover_on_startup`, `write_in_flight_draft`, `clear_in_flight_draft`).
- `aecr-sync`: add workset borrow request queue (`BorrowRequest`, `request_borrow`, `grant_request`, `admin_force_relinquish`).
- `aecr`: add `aecr::coordination` multi-discipline linked models (`LinkedModel`), shared-coordinates reload with ambiguous-ID geometric fallback, stateful 3D hard/clearance clash detection (`ClashSession`), and pure-Rust BCF 3.0 `.bcfzip` export/import.
- `aecr-cli`: add `clash` subcommand with `--clearance-m` and `--bcf-out`.
- `aecr-app`: add `Clash & Links` Studio view, live open-session Studio MCP JSON-RPC 2.0 `axum` server (`live_mcp`), `mcp-tools` command, and startup crash-recovery + autosave draft I/O.

## 0.4.0

- `workspace`: upgrade `femr`, `electr`, and `mepr` dependencies to `0.2`.
- `aecr-pig`: add P-Delta convergence tracking, modal eigenvalue analysis with 6-DOF mass participation (`StructuralEvalConfig`), and supply duct tree sizing (`verify_mep_duct_tree`) to Tier 2 verification.
- `aecr-app`: add sovereign `blazr` / OpenAI-compatible AI client (`ai_client`), live HTTP sync client (`sync_http`) for `aecr-sync` Push/Pull, IEC 60617 SLD SVG export, and MEP HVAC supply duct telemetry in `Code Audit`.

## 0.3.0

- `aecr`: add `aecr::analytical` bidirectional bridges for SAF (Structural Analytical Format), EPANET 2.2 `.inp`, and EPA SWMM 5.x `.inp`.
- `aecr-cost`: add pure-Rust multi-sheet OOXML `.xlsx` BOQ export (`to_xlsx_bytes`) and parametric 3D RC rebar cage generators with BS 8666:2020 Bar Bending Schedule compilation (`rebar`).
- `aecr-draw`: add ISO 19005-2 PDF/A-2b engineering calculation dossier exporter and vector SVG shear/moment diagram renderer (`dossier`).
- `aecr-view`: expose `WgpuScenePipeline::render_to_view` and `create_depth_texture` for external surface embedding.
- `aecr-cli`: add `boq --format xlsx`, `bbs`, `dossier`, and `export --format ifc|saf|epanet|swmm` subcommands.
- `aecr-app`: add pure-Rust `dioxus-native` AECR Studio desktop workbench (dark/light themes, 3D/2D views, 5D BOQ + BBS, AI Spatial Diff, ISO 19650 CDE, `Cmd+K` command palette, and headless screenshot capture).

## 0.2.0

- `aecr-pig`: wire Tier 2 background physics verification to `femr`, `electr`, and `mepr` with `F64`/`F32` parity and CDE promotion gates. Enable `store` feature for `redb` + `rkyv` ACID binary persistence.
- `aecr`: add `aecr::ifc` bidirectional IFC4.3 ADD2 export and import over `ifcr 0.2`, including georeferencing, third-party IFC import, and atomic `CommandBus` undo/redo. Update `cadr` dependency to `0.2`.
- `aecr-sync`: enable `server` feature for live `axum` HTTP/WebSocket delta sync with borrow locks and CRDT merge broadcast.
- `aecr-ai`: expose `mcp_tool_definitions()` for Model Context Protocol clients.
- `aecr-cli`: add `mcp-stdio` JSON-RPC 2.0 server subcommand.
- `aecr-draw`: add `SheetPrimitive::Arc`, symbolic 2D architectural slicing (door swings, window glazing, composite wall hatching), auto-dimensions, and ISO 19005-2 PDF/A-2b export.
- `aecr-view`: add native and WASM `wgpu` 3D/2D viewport with orbit camera, 6-plane section box, SAH BVH ray picking, overlays, and zero-copy `numr` GPU buffer rendering.

## 0.1.0

- `workspace`: initial pure-Rust `aecr` workspace (`aecr-pig`, `aecr-cost`, `aecr-codes`, `aecr-draw`, `aecr-arch`, `aecr-civil`, `aecr-sync`, `aecr-ai`, `aecr-cli`, `aecr`).
