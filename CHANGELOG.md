# Changelog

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
