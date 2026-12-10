# Changelog

All notable changes to `aecr` are documented in this file.

Format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).
`aecr` uses [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.30.0] - 2026-12-10

### Added

- `aecr-pig`: expose per-member internal force envelopes/stations (`MemberForceRecord`, `MemberStationForce`) and per-node 6-DOF displacements (`NodalDisplacementRecord`) on `StructuralReport` and `Tier2Report`. Populate `member_forces` and `nodal_displacements` if constructing either struct directly.

### Changed

- `aecr-pig`: delegate `evaluate_panel_schedule` phase totals, currents, and imbalance to `electr::protect::summarize_panel_phases`. No action needed.
- `aecr-civil`: delegate point-to-plane ICP, RANSAC plane/cylinder fitting, and CSF ground classification to `solvr::spatial`. No action needed.

### Removed

- `aecr-codes`: remove duplicate `MepSizingTables` IPC and EN 806-3 plumbing demand tables. Use `mepr::plumbing::fixture_units_to_flow_m3_s` or `aecr_pig::physics::fixture_units_to_flow_m3_s`.

## [0.29.0] - 2026-12-10

### Changed

- `civil`: Daylight, grading, cut/fill balance and pipe normal-depth searches use the shared `solvr` 0.6.3 bisection. No action needed.
- `collision`: Clash detection, scan-to-model deviation and viewer picking use the shared `cadr` 0.6.5 collision and spatial-index queries. No action needed.
- `structural`: Member checks and column drift run on `femr` 0.6, whose beam span-moment and chord-drift results replace aecr's own copies. Results are unchanged.
- `electrical`: Panel phase balancing runs on `electr` 0.2.1. Assignments and imbalance are unchanged.
- `sewerage`: Gravity sewer, sanitary and pumping station design run on `hydr` 0.5.1, with the same types and results. Error messages now come from the engine.
- `plumbing`: Pipe-tree sizing runs on `mepr` 0.3.1, and a supply root that carries fixture units is now rejected. Move those fixture units onto a branch node.

### Fixed

- `plumbing`: IPC flush-valve demand now matches IPC Appendix E Table E103.3(3) at 50, 80, 200 and 2000 WSFU, so some branches size differently. Re-run plumbing sizing on flush-valve systems.

## [0.28.0] - 2026-12-09

### Added

- `aecr-pig`: wire `femr 0.5` seismic response-spectrum analysis (Eurocode 8 / ASCE 7, CQC/SRSS), inelastic plastic-hinge pushover + N2 performance point, and shallow footing / pile group foundation design checks (`StructuralResponseSpectrum`, `StructuralPushover`, `StructuralShallowFoundation`, `StructuralPileFoundation` in `physics::schema` and `physics::structural_advanced`).
- `aecr-pig`: wire `mepr 0.3` ISO 52016-1 8760-hour annual energy (EPW / TMY3 / synthetic BESTEST weather), Perez daylight autonomy (`sDA`/`ASE`), and ISO 3382 room acoustics (`MepAnnualThermalConfig`, `MepDaylightZone`, `MepAcousticRoom`, `verify_mep_acoustics`, `CheckKind::MepAcoustics`).

### Changed

- `deps`: upgrade `femr` to `0.5` and `mepr` to `0.3`.
- `aecr-pig`: require `numr::algorithm::iterative::IterativeSolvers<R>` on `verify_structural`, `verify_snapshot_tier2`, and `register_and_run_tier2` to match `femr 0.5`; add `mep_acoustics` and `mep_acoustics_summary` to `Tier2Report`.

## [0.27.0] - 2026-12-09

### Added

- `aecr-view`: add Cook-Torrance GGX `MaterialPbr` presets and shading (`evaluate_pbr_shading`, `evaluate_pbr_shading_with_passes` in `lighting`), plus Catmull-Rom `CameraKeyframe` / `CameraSample` / `CameraPath` spline evaluation (`path`).
- `aecr-pig`: add `PbrMaterialSpec`, `ProjectBimContext::material_overrides`, and `Command::SetMaterialOverride` with exact `root_hash()` undo/redo parity and `rkyv` store persistence (`material`, `bim_context`, `command`, `store`).

## [0.26.0] - 2026-12-09

### Added

- `aecr-pig`: add `SketchFormOp` (`Extrude`, `Revolve`, `Sweep`, `Loft`, `VoidCut`) Euler-manifold B-Rep builders (`BuiltFamilyForm`), `Coincident`/`Parallel`/`Angle` constraints with `SketchDofReport` (`sketch_family`), `adaptive_points` placement on `PlaceInstanceSpec`/`FamilyInstance`, and `.aecrf` family packages (`AecrfPackage` in `family`).
- `aecr-arch`: add interactive curtain-wall bay split/merge, mullion overrides, and door panel replacement (`curtain_wall`), plus `OpeningKind::Skylight` and roof/slab hosted `SkylightSpec` Boolean cutouts and takeoff (`opening`, `roof`, `slab`).
- `aecr-civil`: add pure-Rust ASCII DXF 3D contour-to-TIN importer (`dxf_contour`) and `GradingPad::balance_cut_fill` (`tin`).

### Changed

- `aecr-pig`, `aecr-arch`: add `adaptive_points` to `PlaceInstanceSpec`/`FamilyInstance`, `merged_cells`/`mullion_overrides` to `CurtainWallSpec`, and `skylights` to `RoofSpec`/`SlabSpec` (`#[serde(default)]`). Populate defaults on existing struct literals.

## [0.25.0] - 2026-12-09

### Added

- `aecr-sync`: add split-channel `PresenceFrame` broadcast (20 Hz throttle, 0 `redb` writes) and authoritative `SyncEvent::ResyncRequired` on lag (`protocol`, `server`), `redb` offline delta outbox and named branch tips (`store`), referential-integrity-safe 3-way Merkle merge (`ConflictKind::ReferentialIntegrity`, `verify_referential_integrity`, `merge_three_way` in `delta`), `feature = "client"` WebSocket reconnect/backpressure client (`client`), and `feature = "quic"` chunked BLAKE3 delta transport over `nexar 0.2` (`quic`).
- `aecr`: add optional `bcf-rest` feature implementing a hardened pure-Rust BCF 3.0 Foundations/Topics REST client (`coordination::bcf_rest`: `BcfRestClient`, `BcfRestConfig`, `RedactedToken`, SSRF loopback/HTTPS guards, redirect-free, 8 MiB bounded reads).
- `aecr-view`: add `OverlayState::BorrowedBySelf` (`6`) and `OverlayState::BorrowedByPeer` (`7`) 3D borrow ownership tinting in `scene` and `aecr.wgsl`.

## [0.24.0] - 2026-12-09

### Added

- `aecr-civil`: add streaming `OutOfCoreOctreeBuilder::finish_to_disk` (`Send + Sync` `OctreeTileSource`), Karney/Krüger Transverse Mercator + Helmert + LAS GeoTIFF VLR `crs` manager, point-to-plane `icp` registration, Cloth Simulation Filter `csf` ground-to-TIN classification, Cloud-to-Model signed `deviation` + 4D progress comparison, and tile-local normal-guided `ransac` Scan-to-BIM extraction with cross-tile merging.
- `aecr-view`: add exact `f64` branch-and-bound `ClosestSurfaceHit` and `closest_point` queries on `SceneBvh` and `TwoLevelBvh` (`picking`).
- `aecr-pig`: add `SnapKind::PointCloud` and `SnapMask::point_cloud` (`snap`).
- `aecr`: wire `SharedCoordinates` (`crs_epsg`, `survey_point_m`, `true_north_rad`) into `IFCPROJECTEDCRS`/`IFCMAPCONVERSION` export and import (`ifc`), add `scan_to_bim::extraction_to_proposal_batch`, and publish `10M`/`100M`-point octree and `1,800 MiB` streamed IFC4.3 verification benchmarks (`docs/verification/scale-benchmarks.md`, `tests/scale_benchmarks.rs`).

## [0.23.0] - 2026-12-09

### Added

- `aecr-draw`: add Type0 `CIDFontType2` TrueType subset embedding (`ttf-parser` + `subsetter`, `/ToUnicode` CMap, UTF-16BE outlines) for multi-page Unicode PDF and PDF/A-2b binders (`pdf_unicode`, `to_pdf_multipage`, `to_pdf_a2b_multipage`, `publish_pdf_binder`).
- `aecr-draw`: add schedule `SUM`/`AVG`/`MIN`/`MAX`/`ABS`/`ROUND`/`IF` formulas, `ConditionalFormatRule` badge styling, and `GroupedScheduleSpec` / `compile_grouped_schedule` grouped subtotals with CSV export (`schedule`).
- `aecr`: add 4D/5D Earned Value Management (`compute_evm`: PV, EV, AC, SPI, CPI, EAC, VAC) and deterministic SplitMix64 + PERT Beta Monte Carlo schedule simulation (`simulate_monte_carlo`: P50/P80/P90 + Spearman/Pearson tornado sensitivity) in `timeliner`.
- `aecr-cost`: add 10-sheet official COBie 2.4 `.xlsx` handover exporter (`export_cobie`: `Instruction`, `Contact`, `Facility`, `Floor`, `Space`, `Zone`, `Type`, `Component`, `System`, `Attribute`) with official column colors and frozen headers.
- `aecr`: add Speckle v2 NDJSON object stream bridge with `blake3` hashes (`speckle`) and `.aecrb` Deflate ZIP multi-artifact project bundles with per-entry `blake3` verification (`bundle`).
- `aecr-axp`: add read-only `aec.validate_ids` capability executing `ifcr::ids::validate_ids_reader` over workspace-confined `.ids` files in `spawn_blocking`.

## [0.22.0] - 2026-12-09

### Added

- `aecr-civil`: add zero-`unsafe` LAZ 1.2/1.4 streaming reader (`laz::LazStreamReader` backed by `laz 0.14` with uncompressed LAS fallback across formats `0..=3` and `6..=8`), `OctreeTile` RGB retention, `AEOT` v1 binary tile codec (`write_tile_bin`/`read_tile_bin`), `OctreeTileSource` (`MemoryTileSource`, `DiskTileSource`), `TileGpuPayload`, and frustum-culled byte-budget LRU `OctreeTileCache` (`octree`).
- `aecr`: add multi-model IFC4/IFC4.3 corpus stress test (`tests/ifc_corpus_stress.rs`) verifying deterministic `PigGraph::root_hash()` and zero silent drops.

### Changed

- `workspace`: upgrade `ifcr` from `0.5` to `0.6` (IFC2x3 support and 100-model multi-schema corpus).

## [0.21.0] - 2026-12-09

### Added

- `aecr-draw`: add 3D `ScopeBox` crop synchronization across Plans/RCPs/Sections with geometric Cyrus-Beck/Sutherland-Hodgman clipping and SVG `<clipPath>` export (`scope_box`), associative `DimensionSnapTarget` + section/elevation chains + editable `TemporaryDimension` + 3-tier exterior/room auto-dimensioning (`dimension`), parametric Door & Window schedules with live vector elevation/plan/section SVG thumbnails (`opening_schedule`), and Sanitary Sewerage L-Section & Manhole Schedule sheets (`sewerage_sheets` + root `aecr::civil_draw` bridge).
- `aecr-arch`: add rule-driven timber/steel wall, floor, and roof purlin framing generators with opening headers/cripples, B-Rep solids, and stock-bar `FramingCutList` BOQ export (`framing`), plus lumen-method room lighting grid, wall device placement, and `SwitchGroupLink` authoring (`electrical`).
- `aecr-pig`: add port-based MEP equipment families (`MepPortSpec`, `check_port_compatibility`), IPC 2024 / EN 806-3 fixture-unit plumbing pipe tree sizing (`size_plumbing_pipe_tree`), ASHRAE/EN 13779 duct fitting `zeta` losses on equal-friction duct trees, and greedy-LPT electrical phase balancing + cumulative voltage-drop `PanelSchedule` evaluation.
- `aecr-codes`: add schema-validated JSON/TOML layered building code amendments (`Base -> NationalAnnex -> MunicipalOrUtility -> Project` with per-field provenance and `#[serde(deny_unknown_fields)]`), `MepCodeLimits`, and embedded `MepSizingTables::builtin_iso()` (`layered`).
- `docs/verification`: add public `<0.5%` structural verification dossier (`tests/structural_verification_dossier.rs`, `docs/verification/`) covering 2D/3D frames, 16x16 MITC4 Kirchhoff plate, P-Delta, modal eigenvalues, EC2/EC3/ACI 318/BS 8666:2020, plus CI gates for structural sign conventions (`tests/structural_sign_conventions.rs`) and zero leaked `{placeholder}` tokens (`tests/report_hygiene.rs`).

### Changed

- `aecr-draw`: add `scope_box` and `crop_annotation_mode` fields to `SheetViewport`, `scope_box_id` to `ViewSpec`, and `clip_regions` to `EvaluatedSheet`. Populate defaults on existing struct literals.
- `aecr-pig`: add `fittings`, `aspect_ratio`, `max_velocity_m_s`, and `terminal_pressure_drop_pa` (`#[serde(default)]`) to `PigPhysicsSpec::MepDuctSection`.

## [0.20.0] - 2026-12-09

### Added

- `aecr-pig`: add iterative Tarjan SCC formula cycle detection (`detect_formula_cycles`, `evaluate_param_formula_set`), `ElementPhase` + `phases_overlap` demolition-aware opening slot checks, `starter_family_ids` + `purge_unused_types`, `view` cut-plane filtering + Shoelace room boundary extraction + per-view annotation isolation, and `.aecrt` `ProjectTemplate` save/load/instantiate (`template`).
- `aecr-arch`: add `GableWallSpec` exact planar-polyhedron builder (`gable_wall`), `WinderStairSpec` (`LTurn90`, `UTurn180`) B-Rep and compliance solver (`stair`), `DormerRoofSpec` (`Gable`, `Shed`) B-Rep and takeoff (`roof`), and phase-filtered `WallSpec::build_brep_for_phase` (`wall`).

### Changed

- `aecr-pig`: preserve `NodeBimMeta` across `split_wall_at` and undo/redo via `apply_batch_with_meta`.
- `aecr-arch`, `aecr-pig`: add optional `phase: Option<NodePhase>` to `WallSpec`, `OpeningSpec`, `FamilyInstance`, and `PlaceInstanceSpec`. Set `phase: None` on existing struct literals.

## [0.19.0] - 2026-12-08

### Added

- `aecr-view`: add O(1) `VisibilityMode::AllowList` / `DenyList` isolate with bit-31 GPU hidden culling (`INSTANCE_FLAG_HIDDEN`), two-level SAH `TwoLevelBvh` (`Tlas` + `Blas`) with exact `f64` Möller-Trumbore ray picking and Gribb-Hartmann frustum culling (`100k` instanced bolts `<2 ms` pick), and `OrbitCamera::view_proj_rte` for geodetic tile origins.
- `aecr-sync`: add pure-Rust Deflate-compressed chunked `blake3` Merkle delta framing (`chunk`), upfront receiver RAM-budget negotiation (`BudgetExceeded` HTTP `413`), WebSocket `FlowControlWindow` backpressure (`protocol`), and `8 MiB` `DefaultBodyLimit` chunked push routes (`/delta/push/{init,chunk,commit}`).
- `aecr-civil`: add out-of-core 2-pass disk-backed Morton octree builder with `f64` RTE tile origins and `OctreeLodIndex` (`octree`), pure-Rust streaming LAS 1.2/1.4 VLR/chunk reader (`las::LasStreamReader`), ASTM E57 paged binary + Castagnoli CRC-32C + XML `<data3D>` stream reader (`e57`), and LandXML duplicate-surface rejection + disconnected-segment/length-mismatch diagnostics (`landxml`).

### Changed

- `workspace`: upgrade `ifcr` from `0.4` to `0.5` (zero-copy `StepByteIndex`, `IfcMappedItem` instancing, `ImportDiagnosticReport`, IFC 4.3 alignments, rebar curves, steel profiles, and open-shell winding normalization).

## [0.18.0] - 2026-12-08

### Added

- `aecr-axp`: add headless AXP 0.1 AI-native runtime crate (`BimSessionEngine`, `AecAxpHost`, 23 BIM capabilities including headless CPU `aec.render_plan_view`/`aec.render_still` SVG/PNG renderers, intra-batch `$var` atomic `batch_mutate`, generic `place_family`, structured review auditors, hardened BYOK `llm` client with SSRF/bounded-body guards, multi-worker `AssistantHarness` with zero-unsafe versioned `rkyv` session persistence, `ActivityBus` SSE replay, and DNS-rebinding-protected loopback AXP/MCP/automation routers).
- `aecr-civil`: add serializable `SewerCodePreset`, `CivilSewerageSummary`, and `CivilSiteSummary` KPI summary types.
- `aecr-cli`: wire `aecr-axp` with global `--root` path confinement, `--allow read,edit,save` permission gating (enforced across CLI, `mcp-stdio`, and `serve`), and `plan-render`, `still-render`, `audit`, and `serve` subcommands.

### Changed

- `aecr`: gate `aecr-view` behind optional `view` feature (enabled in `default`) so headless consumers compiling with `default-features = false` drop `wgpu` and `aecr-view`.

## [0.17.0] - 2026-12-07

### Added

- `aecr-civil`: add generic, code-parameterized sanitary sewerage design engine (`sewerage`: `PeakFlowFormula` (`Harmon`, `Babbitt`, `PowerLaw`, `FixedFactor`), `SewerDesignCode` presets (`en_752`, `ten_states_us`, `msig_vol3`, `custom`), `SewerPipeMaterial`, `SewerNetwork` DAG PE routing / tractive shear `tau = rho*g*R*S` / `d/D` / backdrop / spacing checks / manhole & pipe schedules, and `analyze_pumping_station` wet-well & Hazen-Williams rising-main solver).

## [0.16.0] - 2026-12-07

### Added

- `aecr`, `aecr-pig`, `aecr-cost`: wire standalone leaf `matlr 0.2.0` material library (`aecr::matlr` re-export, `aecr-pig::material` registry/EC2-EC3 grade resolver/`to_femr_material_kind`/`material_pbr_rgba`/`material_thermal_conductivity_w_mk`, and `aecr-cost::material_carbon::compute_material_takeoff` mass + `kgCO2e` embodied carbon).

## [0.15.0] - 2026-12-07

### Added

- `aecr-cost`: add 2D vector/PDF quantity takeoff engine (`pdf_qto`: scale calibration, Shoelace area, polyline length, counts, cost totals, and 3D BOQ variance reconciliation).
- `aecr-draw`: add pure-Rust detached CMS/PKCS#7 PDF/A-2b digital signing and verification (`signing`: `ExternalSigner`, RFC 5652 ASN.1 DER `SignedData`, `/ByteRange` SHA-256 verification with 1-byte tamper rejection).
- `aecr-pig`: add 2D parametric constraint-sketch family modeler (`sketch_family`: `ConstraintSketch2D` solved via `cadr::constraints::ConstraintSystem` -> validated `SolvedFamilyProfile` and `FamilyDefinition`).
- `aecr-view`: add directional shadow-map (`ShadowMapConfig`, `compute_directional_light_matrix`, 3x3 PCF) and SSAO (`SsaoConfig`, `evaluate_ssao_factor`) shading passes across `aecr.wgsl` and CPU `evaluate_architectural_shading_with_passes`.

## [0.14.0] - 2026-12-07

### Added

- `aecr-civil`, `aecr-pig`: wire pure-Rust `CheckKind::Hydraulics2d` stormwater verification (`run_hydraulics_drainage_check`, `HydraulicsCheckReport`, `VerificationResult`, `VerificationPipeline::record_verification_result`) backed by `hydr::drainage::NativePipeNetwork::from_inp_str`.
- `aecr-civil`: add pure-Rust LandXML 1.2 surface/alignment importer (`landxml::parse_landxml`), ASPRS LAS 1.2/1.4 binary point-cloud decoder (`las::parse_las_points` with ground-class and stride filters), and SHA-256 cached reactive `SurfaceDefinition` DAG (`surface_dag`).
- `aecr-pig`: add deterministic `v1/v2 -> v3` `ElementSpec` schema migration with Merkle re-stamp audit (`migration::migrate_graph_schema`) and Tier 1 algebraic code checks (`algebraic::run_tier1_algebraic_code_check` for beam span-to-depth, column slenderness, concrete cover, and wall aspect ratio).
- `aecr::coordination`: add BCF 3.0 PNG viewpoint snapshot embedding/extraction (`snapshot.png`, Deflate method 8 + CRC-32 + PNG magic check) and pure-Rust multi-format federation loaders (`.obj`, ASCII/binary `.stl`, `.gltf`/`.glb`, `.dxf`) with SHA-256 keyed `zerompk` `.aecr-cache` streaming (`federation`).

### Changed

- `workspace`: upgrade `cadr` from `0.3` to `0.5.1` and `hydr` from `0.4` to `0.5` (single `numr 1.1` / `solvr 0.6.1` graph).

### Fixed

- `aecr-draw`: widen Civil Plan-and-Profile data-band label column (`34 mm`), align start/end station labels strictly inside the plot bounds, and format sub-`0.1 m` profile elevation grid ticks to 2 decimals.

## [0.13.0] - 2026-12-07

### Added

- `aecr-view`: add architectural lighting pipeline (`LightingConfig` presets `daylight_architectural`/`overcast_studio`/`golden_hour`, Z-up hemisphere IBL, directional sun + GGX-lite specular, analytic contact AO, and ACES filmic tone mapping) shared between `aecr.wgsl` and CPU `evaluate_architectural_shading`.
- `aecr::script`: add pure-Rust visual programming DAG engine (`ScriptGraph`, `ScriptNode`, `ScriptEngine` with Kahn topological sort, cycle detection, dirty-node incremental evaluation, `Formula` via `evaluate_param_formula`, and atomic undoable `apply_to_command_bus` emission).
- `aecr-civil`: add cross-project `DataShortcutManifest` (`DataShortcutKind`, `DataShortcutEntry`, SHA-256 `compute_payload_hash_hex`, stale detection) in `shortcut`.
- `aecr-draw`: add civil production sheet generators `build_plan_profile_sheet` (upper plan + lower vertically-exaggerated EG/PG profile and 4-row data band) and `build_cross_section_sheet` (multi-station offset/elevation grid with cut/fill area callouts) exporting to SVG, PDF/A-2b, and DXF R2018.

## [0.12.0] - 2026-12-07

### Added

- `aecr-pig`: add deterministic parametric expression evaluator (`evaluate_param_formula`), `FamilyCatalog::clone_type`, `FamilyCatalog::evaluate_type_formulas`, and atomic `copy_elements_to_level` multi-element cloning.
- `aecr-draw`: add `SheetPrimitive::RevisionCloud` scalloped arcs across SVG/PDF/DXF, `SmartTag` / `Keynote` / `KeynoteLegend` annotations, and `DxfVersion::R2010` (`AC1024`) / `DxfVersion::R2018` (`AC1032`) `LWPOLYLINE` bulge export.
- `aecr-civil`: add CSR-backed `TinSpatialIndex` with `O(1)` average elevation queries and `rayon` parallel `to_dem_grid` / `compute_cut_fill_tin`, parametric `Corridor`/`Assembly` sweep with superelevation and daylighting (`corridor`), 3D `FeatureLine3D` site grading and cut/fill balance solver (`grading`), and gravity `PipeNetwork` Manning/HGL/EGL hydraulic solver (`pipe_network`).
- `aecr::coordination`: add exact narrow-phase OBB-OBB SAT, GJK/EPA cylinder-OBB/cylinder-cylinder, triangle-OBB SAT, and triangle-triangle clash tests (`narrow_phase`), `rayon` parallel clash execution, category include/exclude/self-clash rules, and proximity clash clustering (`ClashCluster`, `cluster_clashes_by_proximity`).
- `aecr::timeliner`: add 4D/5D TimeLiner schedule engine (`TimeLinerSchedule`, Kahn CPM solver with FS/SS/FF/SF links, CSV / MS Project XML / Primavera P6 XER importers, rule-based BIM auto-attach, day-slice element status evaluator, and reconciled 5D S-curve cost series).

### Changed

- `aecr::xml`: extract shared pure-Rust XML parser reused by `coordination::bcf` and `timeliner`.

## [0.11.0] - 2026-12-06

### Added

- `aecr-sync`: add durable `redb`-backed `SyncServer::open(path)` persisting rooms, `CommandBus` history, `WorksetRegistry` borrow leases/requests, and `ContainerMetadata` across restarts, plus HTTP routes for borrow request/grant, admin force-relinquish, and remote CDE container promotion.
- `aecr::coordination`: add pure-Rust `flate2` Deflate (`method 8`) `.bcfzip` export and streaming `Stored (0)` / `Deflate (8)` import with CRC-32 verification.

### Changed

- `aecr-pig`: replace full-graph undo cloning with `UndoDeltaFrame` per-node diffs and incremental `PigGraph::recompute_dirty_hashes` maintaining bit-exact Merkle `root_hash` parity.
- `workspace`: upgrade `ifcr` to `0.4`, `numr` to `1.1`, and `solvr` to `0.6.1`.

## [0.10.0] - 2026-12-06

### Added

- `aecr-cost`: add automatic BS 8666:2020 stock-length lap splice splitting (`RebarSpec::with_stock_length_m`, `STANDARD_BS8666_STOCK_LENGTH_M = 12.0`, `l_0 = 40d` staggered overlaps with `1.1d` lateral offset) to `RebarCage3D`.
- `aecr::ifc`: export 3D `RebarCage3D` assemblies as IFC4.3 ADD2 `IFCREINFORCINGBAR` entities with swept disk solids (`IFCSWEPTDISKSOLID`), `Pset_ReinforcingBarPitchOfSteel`, and `Qto_ReinforcingElementBaseQuantities` via `export_rebar_cage_ifc43`, `export_rebar_cage_ifc43_with_config`, and `append_rebar_cage_to_ifc`.

## [0.9.0] - 2026-12-06

### Added

- `aecr-cost`: add 3D parametric rebar cage generation (`rebar_cage::RebarCage3D`) for beams, columns, and pad footings with 135-degree seismic hooks, BS 8666:2020 bend radii, and exact BBS mass reconciliation.
- `aecr`: add open-source C# Revit bridge (`bridges/aecr-revit-bridge/`) and `sonic-rs` exchange contract (`revit_bridge`) with atomic `Command::SetSharedCoordinates`.

## [0.8.0] - 2026-12-06

### Added

- `aecr-pig`: expand `FamilyCatalog::with_starter_library()` from 12 to 54 typed parametric families (Roofs, Ceilings, Stairs, Ramps, Railings, Elevators, Doors/Windows, Furniture/Benches, Site/Landscape, Structural, and MEP/Fire) and add `FamilyCatalog::search`.
- `aecr`: add `fluxbench` architectural B-Rep benchmark suite (`benches/arch_brep.rs` covering roofs, stairs, curtain walls, slanted walls, and arc walls).

## [0.7.0] - 2026-12-06

### Added

- `aecr-pig`: add binary MessagePack node payload variant (`NodePayload::CustomMsgPack(Vec<u8>)`) powered by `zerompk`, with `encode_msgpack`/`decode_msgpack`, finite-float validation, deterministic Merkle hashing, and `PigStore` persistence.

### Changed

- `aecr-pig`, `aecr-ai`, `aecr-cli`, `aecr`: adopt `sonic-rs` for SIMD JSON parsing and serialization at external wire boundaries (`apply_json`, MCP JSON-RPC, SAF `.saf.json`, and `mcp-stdio`).

## [0.6.1] - 2026-12-06

### Added

- `workspace`: add `fluxbench` 20-storey tower benchmark suite (`benches/tower_scale.rs`).

### Changed

- `workspace`: upgrade `cadr` and `ifcr` dependencies to `0.3` and enable `serde_json` `float_roundtrip` for exact Merkle hash parity on reload.
- `aecr-pig`: defer Merkle root-hash recomputation to the end of `CommandBus::apply_batch` for 15x faster multi-storey type propagation.

## [0.6.0] - 2026-12-06

### Added

- `aecr-pig`: add precision 2D/3D object snap and measurement engine (`snap`), atomic undoable CAD modify operations with `PinRegistry` (`modify`), and typed parametric `FamilyCatalog`, atomic type propagation, `ElementGroup`, `copy_nodes_to_level`, and 12-family starter library (`family`).
- `aecr-arch`: add curtain wall B-Rep generation and takeoff (`curtain_wall`), wall layer join priorities 1-5 with reveal wrapping, and slanted/arc wall B-Rep generators (`wall_join`).
- `aecr-draw`: add `ViewRegistry` with `ViewRange`, `UnderlaySpec`, rule-based view filters, and `compile_area_plan` (`view_registry`), two-way formula `ScheduleTable` with `apply_schedule_cell_edit` (`schedule`), `KeynoteDatabase` and per-sheet legends (`keynote`), and multi-format `publish_sheet_set` with `TransmittalMatrix` (`publisher`).

### Changed

- `workspace`: extract desktop studio into `ml-rust/aec-studio`; `aecr` is now a pure domain-engine and CLI workspace.

## [0.5.0] - 2026-12-05

### Added

- `aecr-pig`: add canonical BIM context (`bim_context`: phases, design options, named worksets, shared coordinates), ACID `v1 -> v2` store schema migration, and `DRAFT_WAL` crash-recovery journal (`recover_on_startup`, `write_in_flight_draft`, `clear_in_flight_draft`).
- `aecr-sync`: add workset borrow request queue (`BorrowRequest`, `request_borrow`, `grant_request`, `admin_force_relinquish`).
- `aecr`: add `aecr::coordination` multi-discipline linked models (`LinkedModel`), shared-coordinates reload with ambiguous-ID geometric fallback, stateful 3D hard/clearance clash detection (`ClashSession`), and pure-Rust BCF 3.0 `.bcfzip` export/import.
- `aecr-cli`: add `clash` subcommand with `--clearance-m` and `--bcf-out`.
- `aecr-app`: add `Clash & Links` Studio view, live open-session Studio MCP JSON-RPC 2.0 `axum` server (`live_mcp`), `mcp-tools` command, and startup crash-recovery + autosave draft I/O.

## [0.4.0] - 2026-12-05

### Added

- `aecr-pig`: add P-Delta convergence tracking, modal eigenvalue analysis with 6-DOF mass participation (`StructuralEvalConfig`), and supply duct tree sizing (`verify_mep_duct_tree`) to Tier 2 verification.
- `aecr-app`: add sovereign `blazr` / OpenAI-compatible AI client (`ai_client`), live HTTP sync client (`sync_http`) for `aecr-sync` Push/Pull, IEC 60617 SLD SVG export, and MEP HVAC supply duct telemetry in `Code Audit`.

### Changed

- `workspace`: upgrade `femr`, `electr`, and `mepr` dependencies to `0.2`.

## [0.3.0] - 2026-12-05

### Added

- `aecr`: add `aecr::analytical` bidirectional bridges for SAF (Structural Analytical Format), EPANET 2.2 `.inp`, and EPA SWMM 5.x `.inp`.
- `aecr-cost`: add pure-Rust multi-sheet OOXML `.xlsx` BOQ export (`to_xlsx_bytes`) and parametric 3D RC rebar cage generators with BS 8666:2020 Bar Bending Schedule compilation (`rebar`).
- `aecr-draw`: add ISO 19005-2 PDF/A-2b engineering calculation dossier exporter and vector SVG shear/moment diagram renderer (`dossier`).
- `aecr-view`: expose `WgpuScenePipeline::render_to_view` and `create_depth_texture` for external surface embedding.
- `aecr-cli`: add `boq --format xlsx`, `bbs`, `dossier`, and `export --format ifc|saf|epanet|swmm` subcommands.
- `aecr-app`: add pure-Rust `dioxus-native` AECR Studio desktop workbench (dark/light themes, 3D/2D views, 5D BOQ + BBS, AI Spatial Diff, ISO 19650 CDE, `Cmd+K` command palette, and headless screenshot capture).

## [0.2.0] - 2026-12-05

### Added

- `aecr-pig`: wire Tier 2 background physics verification to `femr`, `electr`, and `mepr` with `F64`/`F32` parity and CDE promotion gates. Enable `store` feature for `redb` + `rkyv` ACID binary persistence.
- `aecr`: add `aecr::ifc` bidirectional IFC4.3 ADD2 export and import over `ifcr 0.2`, including georeferencing, third-party IFC import, and atomic `CommandBus` undo/redo.
- `aecr-sync`: enable `server` feature for live `axum` HTTP/WebSocket delta sync with borrow locks and CRDT merge broadcast.
- `aecr-ai`: expose `mcp_tool_definitions()` for Model Context Protocol clients.
- `aecr-cli`: add `mcp-stdio` JSON-RPC 2.0 server subcommand.
- `aecr-draw`: add `SheetPrimitive::Arc`, symbolic 2D architectural slicing (door swings, window glazing, composite wall hatching), auto-dimensions, and ISO 19005-2 PDF/A-2b export.
- `aecr-view`: add native and WASM `wgpu` 3D/2D viewport with orbit camera, 6-plane section box, SAH BVH ray picking, overlays, and zero-copy `numr` GPU buffer rendering.

### Changed

- `aecr`: update `cadr` dependency to `0.2`.

## [0.1.0] - 2026-12-04

### Added

- `workspace`: initial pure-Rust `aecr` workspace (`aecr-pig`, `aecr-cost`, `aecr-codes`, `aecr-draw`, `aecr-arch`, `aecr-civil`, `aecr-sync`, `aecr-ai`, `aecr-cli`, `aecr`).

[Unreleased]: https://github.com/ml-rust/aecr/compare/v0.30.0...HEAD
[0.30.0]: https://github.com/ml-rust/aecr/compare/v0.29.0...v0.30.0
[0.17.0]: https://github.com/ml-rust/aecr/compare/v0.16.0...v0.17.0
[0.16.0]: https://github.com/ml-rust/aecr/compare/v0.15.0...v0.16.0
[0.15.0]: https://github.com/ml-rust/aecr/compare/v0.14.0...v0.15.0
[0.14.0]: https://github.com/ml-rust/aecr/compare/v0.13.0...v0.14.0
[0.13.0]: https://github.com/ml-rust/aecr/compare/v0.12.0...v0.13.0
[0.12.0]: https://github.com/ml-rust/aecr/compare/v0.11.0...v0.12.0
[0.11.0]: https://github.com/ml-rust/aecr/compare/v0.10.0...v0.11.0
[0.10.0]: https://github.com/ml-rust/aecr/compare/v0.9.0...v0.10.0
[0.9.0]: https://github.com/ml-rust/aecr/compare/v0.8.0...v0.9.0
[0.8.0]: https://github.com/ml-rust/aecr/compare/v0.7.0...v0.8.0
[0.7.0]: https://github.com/ml-rust/aecr/compare/v0.6.1...v0.7.0
[0.6.1]: https://github.com/ml-rust/aecr/compare/v0.6.0...v0.6.1
[0.6.0]: https://github.com/ml-rust/aecr/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/ml-rust/aecr/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/ml-rust/aecr/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/ml-rust/aecr/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/ml-rust/aecr/releases/tag/v0.2.0
