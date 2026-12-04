# aecr

Unified pure-Rust open-source AEC/BIM platform built on the `ml-rust` stack (`cadr`, `ifcr`, `hydr`, `numr`, `solvr`, `boostr`, `blazr`, `nexar`, `plotr`).

## Workspace Layout

- `crates/aecr-pig`: Parametric Intent Graph (PIG), semantic datum anchors, Command Bus, and 3-tier async verification states.
- `crates/aecr-cost`: Live 5D quantity takeoff and BoM/BQ compiler (SMM2, MyCESMM2, versioned rate books).
- `crates/aecr-codes`: Deterministic statutory rule evaluator with jurisdiction tracks (Peninsular UBBL, Sarawak SBO, Sabah, BOMBA, MSMA, SPAN, ST).
- `crates/aecr-draw`: Live 2D sheet engine (symbolic slicing, analytic HLR, DXF/DWG/PDF-A/PAdES export).
- `crates/aecr-arch`: Parametric architectural authoring.
- `crates/aecr-civil`: Terrain TIN, earthworks, road alignments, and `hydr` stormwater/drainage integration.
- `crates/aecr-sync`: ISO 19650 Workset CDE over HTTPS/HTTP3 with TCP fallback.
- `crates/aecr-ai`: Bounded spatial MCP tools, GBNF command schemas, and Spatial Diff Staging.
- `crates/aecr-cli`: Headless CLI and MCP server binary.
- `data/malaysia/`: Versioned, cited Malaysian statutory and rate packs.

## Fresh Checkout

```sh
cp .cargo/config.toml.example .cargo/config.toml
cargo nextest run --workspace --all-targets
```

## License

Apache License 2.0. See [LICENSE](LICENSE).
