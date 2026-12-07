//! Multi-format pure-Rust geometry federation (`.obj`, `.stl`, `.gltf`/`.glb`, `.dxf`) and
//! SHA-256-keyed binary `.aecr-cache` streaming via `zerompk`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use aecr_pig::{ContentHash, ElementGuid, NodeKind, Sha256Hasher, SharedCoordinates};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::error::CoordinationError;
use super::links::{DisciplineTag, LinkedElement, LinkedModel, NarrowGeometry};

/// 8-byte file magic prefix for `.aecr-cache` binary federation caches.
pub const AECR_CACHE_MAGIC: [u8; 8] = *b"AECRCCH1";

/// Binary format version for `.aecr-cache` files.
pub const AECR_CACHE_VERSION: u32 = 1;

const GLB_MAGIC: u32 = 0x4654_6C67; // "glTF"
const GLB_VERSION_2: u32 = 2;
const GLB_CHUNK_JSON: u32 = 0x4E4F_534A; // "JSON"
const GLB_CHUNK_BIN: u32 = 0x004E_4942; // "BIN\0"
const DXF_LINE_RIBBON_HALF_WIDTH_M: f64 = 1e-4;

/// Supported external 3D/2D geometry exchange formats for multi-format federation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FederationFormat {
    /// Wavefront OBJ mesh format (`.obj`).
    Obj,
    /// Stereolithography triangle mesh, ASCII or binary (`.stl`).
    Stl,
    /// Khronos glTF 2.0 JSON scene with embedded or external buffers (`.gltf`).
    Gltf,
    /// Khronos glTF 2.0 binary container (`.glb`).
    Glb,
    /// AutoCAD ASCII Drawing Exchange Format (`.dxf`).
    Dxf,
}

impl FederationFormat {
    /// Resolves a [`FederationFormat`] from a file extension (with or without leading dot).
    #[must_use]
    pub fn from_extension(ext: &str) -> Option<Self> {
        match ext
            .trim()
            .trim_start_matches('.')
            .to_ascii_lowercase()
            .as_str()
        {
            "obj" => Some(Self::Obj),
            "stl" => Some(Self::Stl),
            "gltf" => Some(Self::Gltf),
            "glb" => Some(Self::Glb),
            "dxf" => Some(Self::Dxf),
            _ => None,
        }
    }

    /// Resolves a [`FederationFormat`] from a filesystem path extension.
    pub fn from_path(path: &Path) -> Result<Self, CoordinationError> {
        let ext = path.extension().and_then(|s| s.to_str()).ok_or_else(|| {
            CoordinationError::InvalidModel(format!(
                "cannot infer federation format without file extension: {}",
                path.display()
            ))
        })?;
        Self::from_extension(ext).ok_or_else(|| {
            CoordinationError::InvalidModel(format!(
                "unsupported federation geometry extension '.{ext}'"
            ))
        })
    }
}

/// Configuration for ingesting an external geometry file into a [`LinkedModel`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FederationLoadConfig {
    /// Stable link identifier (for example, `"LINK-OBJ-SITE"`).
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Engineering discipline owning the federated model.
    pub discipline: DisciplineTag,
    /// Monotonic link revision counter.
    pub revision: u32,
    /// Uniform scale factor converting source file units into meters (`1.0` for meters, `0.001` for mm).
    pub unit_scale_to_m: f64,
    /// Shared coordinate frame of the linked model.
    pub shared_coords: SharedCoordinates,
}

impl FederationLoadConfig {
    /// Creates a meter-scale [`FederationLoadConfig`] with default [`SharedCoordinates`].
    #[must_use]
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        discipline: DisciplineTag,
        revision: u32,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            discipline,
            revision,
            unit_scale_to_m: 1.0,
            shared_coords: SharedCoordinates::default(),
        }
    }

    fn validate(&self) -> Result<(), CoordinationError> {
        if self.id.trim().is_empty() {
            return Err(CoordinationError::InvalidModel(
                "federation model id must not be empty".to_owned(),
            ));
        }
        if !self.unit_scale_to_m.is_finite() || self.unit_scale_to_m <= 0.0 {
            return Err(CoordinationError::InvalidModel(format!(
                "unit_scale_to_m must be finite and positive, got {}",
                self.unit_scale_to_m
            )));
        }
        self.shared_coords.validate()?;
        Ok(())
    }
}

/// Result returned by [`load_or_build_federation_cache`].
#[derive(Debug, Clone, PartialEq)]
pub struct FederationCacheResult {
    /// Loaded or freshly built [`LinkedModel`].
    pub model: LinkedModel,
    /// SHA-256 content hash of the raw source geometry bytes.
    pub source_hash: ContentHash,
    /// Path to the `.aecr-cache` file on disk.
    pub cache_path: PathBuf,
    /// `true` when loaded directly from an existing validated `.aecr-cache` file.
    pub cache_hit: bool,
}

/// Loads raw geometry `bytes` in `format` into a [`LinkedModel`].
pub fn load_federation_bytes(
    format: FederationFormat,
    bytes: &[u8],
    config: &FederationLoadConfig,
) -> Result<LinkedModel, CoordinationError> {
    match format {
        FederationFormat::Obj => load_obj_bytes(bytes, config),
        FederationFormat::Stl => load_stl_bytes(bytes, config),
        FederationFormat::Gltf => load_gltf_bytes(bytes, &BTreeMap::new(), config),
        FederationFormat::Glb => load_glb_bytes(bytes, config),
        FederationFormat::Dxf => load_dxf_bytes(bytes, config),
    }
}

/// Loads a Wavefront `.obj` byte stream (`v`, `f`, `o`/`g` groups) into a [`LinkedModel`].
pub fn load_obj_bytes(
    bytes: &[u8],
    config: &FederationLoadConfig,
) -> Result<LinkedModel, CoordinationError> {
    config.validate()?;
    let text = std::str::from_utf8(bytes)
        .map_err(|err| CoordinationError::InvalidModel(format!("OBJ UTF-8 error: {err}")))?;

    let scale = config.unit_scale_to_m;
    let mut vertices: Vec<[f64; 3]> = Vec::new();
    let mut groups: BTreeMap<String, Vec<[[f64; 3]; 3]>> = BTreeMap::new();
    let mut current_group = "default".to_owned();

    for (line_idx, raw_line) in text.lines().enumerate() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(tag) = parts.next() else {
            continue;
        };
        match tag {
            "v" => {
                let x = parse_f64_token(parts.next(), line_idx + 1, "OBJ vertex x")?;
                let y = parse_f64_token(parts.next(), line_idx + 1, "OBJ vertex y")?;
                let z = parse_f64_token(parts.next(), line_idx + 1, "OBJ vertex z")?;
                vertices.push([x * scale, y * scale, z * scale]);
            }
            "o" | "g" => {
                let name = parts.collect::<Vec<_>>().join(" ");
                current_group = if name.is_empty() {
                    "default".to_owned()
                } else {
                    name
                };
            }
            "f" => {
                let mut face_pts: Vec<[f64; 3]> = Vec::new();
                for tok in parts {
                    let v_str = tok.split('/').next().unwrap_or("");
                    let raw_idx: isize = v_str.parse().map_err(|_| {
                        CoordinationError::InvalidModel(format!(
                            "OBJ line {}: invalid face vertex index '{tok}'",
                            line_idx + 1
                        ))
                    })?;
                    let idx = resolve_obj_index(raw_idx, vertices.len(), line_idx + 1)?;
                    face_pts.push(vertices[idx]);
                }
                if face_pts.len() >= 3 {
                    let entry = groups.entry(current_group.clone()).or_default();
                    for i in 1..(face_pts.len() - 1) {
                        entry.push([face_pts[0], face_pts[i], face_pts[i + 1]]);
                    }
                }
            }
            _ => {}
        }
    }

    build_model_from_groups(config, "OBJ", groups)
}

/// Loads an ASCII or binary `.stl` byte stream into a [`LinkedModel`].
pub fn load_stl_bytes(
    bytes: &[u8],
    config: &FederationLoadConfig,
) -> Result<LinkedModel, CoordinationError> {
    config.validate()?;
    if bytes.is_empty() {
        return Err(CoordinationError::InvalidModel(
            "STL input is empty".to_owned(),
        ));
    }

    if is_binary_stl(bytes) {
        load_binary_stl(bytes, config)
    } else {
        load_ascii_stl(bytes, config)
    }
}

fn is_binary_stl(bytes: &[u8]) -> bool {
    if bytes.len() < 84 {
        return false;
    }
    let tri_count = u32::from_le_bytes([bytes[80], bytes[81], bytes[82], bytes[83]]) as usize;
    let Some(expected_len) = tri_count.checked_mul(50).and_then(|n| n.checked_add(84)) else {
        return false;
    };
    expected_len == bytes.len()
}

fn load_binary_stl(
    bytes: &[u8],
    config: &FederationLoadConfig,
) -> Result<LinkedModel, CoordinationError> {
    let tri_count = u32::from_le_bytes([bytes[80], bytes[81], bytes[82], bytes[83]]) as usize;
    let scale = config.unit_scale_to_m;
    let mut tris = Vec::with_capacity(tri_count);

    for i in 0..tri_count {
        let base = 84 + i * 50;
        // Skip 12-byte normal; read 3 vertices (each 3 x f32 LE).
        let p0 = read_f32x3_le(bytes, base + 12, scale)?;
        let p1 = read_f32x3_le(bytes, base + 24, scale)?;
        let p2 = read_f32x3_le(bytes, base + 36, scale)?;
        tris.push([p0, p1, p2]);
    }

    let mut groups = BTreeMap::new();
    if !tris.is_empty() {
        groups.insert(config.name.clone(), tris);
    }
    build_model_from_groups(config, "STL", groups)
}

fn load_ascii_stl(
    bytes: &[u8],
    config: &FederationLoadConfig,
) -> Result<LinkedModel, CoordinationError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|err| CoordinationError::InvalidModel(format!("STL ASCII UTF-8 error: {err}")))?;
    let scale = config.unit_scale_to_m;
    let mut groups: BTreeMap<String, Vec<[[f64; 3]; 3]>> = BTreeMap::new();
    let mut current_solid = config.name.clone();
    let mut facet_verts: Vec<[f64; 3]> = Vec::with_capacity(3);

    for (line_idx, raw_line) in text.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(kw) = parts.next() else {
            continue;
        };
        if kw.eq_ignore_ascii_case("solid") {
            let name = parts.collect::<Vec<_>>().join(" ");
            current_solid = if name.is_empty() {
                config.name.clone()
            } else {
                name
            };
        } else if kw.eq_ignore_ascii_case("vertex") {
            let x = parse_f64_token(parts.next(), line_idx + 1, "STL vertex x")?;
            let y = parse_f64_token(parts.next(), line_idx + 1, "STL vertex y")?;
            let z = parse_f64_token(parts.next(), line_idx + 1, "STL vertex z")?;
            facet_verts.push([x * scale, y * scale, z * scale]);
            if facet_verts.len() == 3 {
                groups.entry(current_solid.clone()).or_default().push([
                    facet_verts[0],
                    facet_verts[1],
                    facet_verts[2],
                ]);
                facet_verts.clear();
            }
        } else if kw.eq_ignore_ascii_case("endfacet") {
            facet_verts.clear();
        }
    }

    build_model_from_groups(config, "STL", groups)
}

/// Loads a glTF 2.0 binary container (`.glb`) into a [`LinkedModel`].
pub fn load_glb_bytes(
    bytes: &[u8],
    config: &FederationLoadConfig,
) -> Result<LinkedModel, CoordinationError> {
    config.validate()?;
    if bytes.len() < 12 {
        return Err(CoordinationError::InvalidArchive(
            "GLB header truncated (< 12 bytes)".to_owned(),
        ));
    }
    let magic = read_u32_le(bytes, 0)?;
    let version = read_u32_le(bytes, 4)?;
    let total_len = read_u32_le(bytes, 8)? as usize;

    if magic != GLB_MAGIC {
        return Err(CoordinationError::InvalidArchive(format!(
            "invalid GLB magic 0x{magic:08x}, expected 0x{GLB_MAGIC:08x}"
        )));
    }
    if version != GLB_VERSION_2 {
        return Err(CoordinationError::InvalidArchive(format!(
            "unsupported GLB version {version}, expected 2"
        )));
    }
    if total_len > bytes.len() {
        return Err(CoordinationError::InvalidArchive(format!(
            "GLB declared length {total_len} exceeds input size {}",
            bytes.len()
        )));
    }

    let mut offset = 12_usize;
    let mut json_chunk: Option<&[u8]> = None;
    let mut bin_chunk: Option<&[u8]> = None;

    while offset + 8 <= total_len {
        let chunk_len = read_u32_le(bytes, offset)? as usize;
        let chunk_type = read_u32_le(bytes, offset + 4)?;
        let data_start = offset + 8;
        let Some(data_end) = data_start.checked_add(chunk_len) else {
            return Err(CoordinationError::InvalidArchive(
                "GLB chunk length overflow".to_owned(),
            ));
        };
        if data_end > total_len {
            return Err(CoordinationError::InvalidArchive(
                "GLB chunk exceeds container length".to_owned(),
            ));
        }
        let slice = &bytes[data_start..data_end];
        if chunk_type == GLB_CHUNK_JSON && json_chunk.is_none() {
            json_chunk = Some(slice);
        } else if chunk_type == GLB_CHUNK_BIN && bin_chunk.is_none() {
            bin_chunk = Some(slice);
        }
        offset = data_end;
    }

    let json_bytes = json_chunk
        .ok_or_else(|| CoordinationError::InvalidArchive("GLB missing JSON chunk".to_owned()))?;
    let mut external = BTreeMap::new();
    if let Some(bin) = bin_chunk {
        external.insert("__glb_bin__".to_owned(), bin.to_vec());
    }
    load_gltf_bytes(json_bytes, &external, config)
}

/// Loads a glTF 2.0 JSON document (`.gltf`) with optional external binary buffers into a [`LinkedModel`].
pub fn load_gltf_bytes(
    json_bytes: &[u8],
    external_buffers: &BTreeMap<String, Vec<u8>>,
    config: &FederationLoadConfig,
) -> Result<LinkedModel, CoordinationError> {
    config.validate()?;
    let root: Value = serde_json::from_slice(json_bytes)
        .map_err(|err| CoordinationError::InvalidModel(format!("glTF JSON error: {err}")))?;

    let buffers = resolve_gltf_buffers(&root, external_buffers)?;
    let buffer_views = root
        .get("bufferViews")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let accessors = root
        .get("accessors")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let meshes = root
        .get("meshes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut mesh_tris: Vec<(String, Vec<[[f64; 3]; 3]>)> = Vec::with_capacity(meshes.len());
    for (mesh_idx, mesh) in meshes.iter().enumerate() {
        let name = mesh
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("mesh_{mesh_idx}"));
        let mut tris = Vec::new();
        if let Some(primitives) = mesh.get("primitives").and_then(Value::as_array) {
            for prim in primitives {
                let mode = prim.get("mode").and_then(Value::as_u64).unwrap_or(4);
                if mode != 4 {
                    continue;
                }
                let Some(pos_acc_idx) = prim
                    .get("attributes")
                    .and_then(|a| a.get("POSITION"))
                    .and_then(Value::as_u64)
                    .map(|v| v as usize)
                else {
                    continue;
                };
                let positions =
                    read_gltf_vec3_f32(&accessors, &buffer_views, &buffers, pos_acc_idx)?;
                if let Some(idx_acc) = prim
                    .get("indices")
                    .and_then(Value::as_u64)
                    .map(|v| v as usize)
                {
                    let indices = read_gltf_indices(&accessors, &buffer_views, &buffers, idx_acc)?;
                    for &[i0, i1, i2] in indices.as_chunks::<3>().0 {
                        if i0 < positions.len() && i1 < positions.len() && i2 < positions.len() {
                            tris.push([positions[i0], positions[i1], positions[i2]]);
                        }
                    }
                } else {
                    for &[p0, p1, p2] in positions.as_chunks::<3>().0 {
                        tris.push([p0, p1, p2]);
                    }
                }
            }
        }
        mesh_tris.push((name, tris));
    }

    let scale = config.unit_scale_to_m;
    let mut groups: BTreeMap<String, Vec<[[f64; 3]; 3]>> = BTreeMap::new();

    if let Some(nodes) = root.get("nodes").and_then(Value::as_array) {
        let mut any_node_mesh = false;
        for (node_idx, node) in nodes.iter().enumerate() {
            let Some(mesh_idx) = node.get("mesh").and_then(Value::as_u64).map(|v| v as usize)
            else {
                continue;
            };
            let Some((mesh_name, raw_tris)) = mesh_tris.get(mesh_idx) else {
                continue;
            };
            any_node_mesh = true;
            let mat = gltf_node_matrix(node);
            let elem_name = node
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("{mesh_name}_{node_idx}"));
            let transformed: Vec<[[f64; 3]; 3]> = raw_tris
                .iter()
                .map(|tri| {
                    [
                        apply_mat4_scaled(&mat, tri[0], scale),
                        apply_mat4_scaled(&mat, tri[1], scale),
                        apply_mat4_scaled(&mat, tri[2], scale),
                    ]
                })
                .collect();
            groups.entry(elem_name).or_default().extend(transformed);
        }
        if !any_node_mesh {
            for (mesh_name, raw_tris) in mesh_tris {
                let scaled: Vec<[[f64; 3]; 3]> = raw_tris
                    .iter()
                    .map(|tri| {
                        [
                            [tri[0][0] * scale, tri[0][1] * scale, tri[0][2] * scale],
                            [tri[1][0] * scale, tri[1][1] * scale, tri[1][2] * scale],
                            [tri[2][0] * scale, tri[2][1] * scale, tri[2][2] * scale],
                        ]
                    })
                    .collect();
                groups.entry(mesh_name).or_default().extend(scaled);
            }
        }
    } else {
        for (mesh_name, raw_tris) in mesh_tris {
            let scaled: Vec<[[f64; 3]; 3]> = raw_tris
                .iter()
                .map(|tri| {
                    [
                        [tri[0][0] * scale, tri[0][1] * scale, tri[0][2] * scale],
                        [tri[1][0] * scale, tri[1][1] * scale, tri[1][2] * scale],
                        [tri[2][0] * scale, tri[2][1] * scale, tri[2][2] * scale],
                    ]
                })
                .collect();
            groups.entry(mesh_name).or_default().extend(scaled);
        }
    }

    build_model_from_groups(config, "GLTF", groups)
}

/// Loads ASCII DXF `LINE`, `LWPOLYLINE`, and `3DFACE` entities into a [`LinkedModel`].
pub fn load_dxf_bytes(
    bytes: &[u8],
    config: &FederationLoadConfig,
) -> Result<LinkedModel, CoordinationError> {
    config.validate()?;
    let text = std::str::from_utf8(bytes)
        .map_err(|err| CoordinationError::InvalidModel(format!("DXF UTF-8 error: {err}")))?;

    let mut pairs: Vec<(i32, &str)> = Vec::new();
    let mut lines = text.lines();
    while let Some(code_line) = lines.next() {
        let Some(val_line) = lines.next() else {
            break;
        };
        let Ok(code) = code_line.trim().parse::<i32>() else {
            continue;
        };
        pairs.push((code, val_line.trim()));
    }

    let scale = config.unit_scale_to_m;
    let mut groups: BTreeMap<String, Vec<[[f64; 3]; 3]>> = BTreeMap::new();
    let mut idx = 0_usize;

    while idx < pairs.len() {
        let (code, val) = pairs[idx];
        if code != 0 {
            idx += 1;
            continue;
        }
        let entity_kind = val.to_ascii_uppercase();
        idx += 1;
        let start = idx;
        while idx < pairs.len() && pairs[idx].0 != 0 {
            idx += 1;
        }
        let entity_pairs = &pairs[start..idx];

        match entity_kind.as_str() {
            "3DFACE" => parse_dxf_3dface(entity_pairs, scale, &mut groups)?,
            "LINE" => parse_dxf_line(entity_pairs, scale, &mut groups)?,
            "LWPOLYLINE" => parse_dxf_lwpolyline(entity_pairs, scale, &mut groups)?,
            _ => {}
        }
    }

    build_model_from_groups(config, "DXF", groups)
}

/// Encodes `model` and its `source_hash` into `.aecr-cache` binary bytes via `zerompk`.
pub fn encode_federation_cache(
    model: &LinkedModel,
    source_hash: ContentHash,
) -> Result<Vec<u8>, CoordinationError> {
    let envelope = FederationCacheEnvelope::from_model(model, source_hash);
    let payload = zerompk::to_msgpack_vec(&envelope)
        .map_err(|err| CoordinationError::InvalidArchive(format!("zerompk encode error: {err}")))?;
    let mut out = Vec::with_capacity(AECR_CACHE_MAGIC.len() + payload.len());
    out.extend_from_slice(&AECR_CACHE_MAGIC);
    out.extend_from_slice(&payload);
    Ok(out)
}

/// Decodes `.aecr-cache` binary bytes via `zerompk`, verifying magic, version, and `expected_hash`.
pub fn decode_federation_cache(
    bytes: &[u8],
    expected_hash: ContentHash,
) -> Result<LinkedModel, CoordinationError> {
    if bytes.len() < AECR_CACHE_MAGIC.len() || bytes[..AECR_CACHE_MAGIC.len()] != AECR_CACHE_MAGIC {
        return Err(CoordinationError::InvalidArchive(
            "invalid .aecr-cache magic header".to_owned(),
        ));
    }
    let payload = &bytes[AECR_CACHE_MAGIC.len()..];
    let mut reader = zerompk::SliceReader::new(payload);
    let envelope = <FederationCacheEnvelope as zerompk::FromMessagePack<'_>>::read(&mut reader)
        .map_err(|err| CoordinationError::InvalidArchive(format!("zerompk decode error: {err}")))?;
    if envelope.version != AECR_CACHE_VERSION {
        return Err(CoordinationError::InvalidArchive(format!(
            "unsupported .aecr-cache version {}, expected {AECR_CACHE_VERSION}",
            envelope.version
        )));
    }
    if envelope.source_hash_hex != expected_hash.to_hex() {
        return Err(CoordinationError::InvalidArchive(
            "cache source SHA-256 hash mismatch".to_owned(),
        ));
    }
    envelope.into_model()
}

/// Loads a federated geometry file from `source_path`, using or building a SHA-256-keyed
/// `.aecr-cache` binary file under `cache_dir` for sub-second warm reload.
pub fn load_or_build_federation_cache(
    source_path: &Path,
    cache_dir: &Path,
    config: &FederationLoadConfig,
) -> Result<FederationCacheResult, CoordinationError> {
    config.validate()?;
    let format = FederationFormat::from_path(source_path)?;
    let bytes = fs::read(source_path).map_err(|err| {
        CoordinationError::InvalidModel(format!(
            "failed to read federation source '{}': {err}",
            source_path.display()
        ))
    })?;
    let source_hash = Sha256Hasher::digest(&bytes);
    let cache_path = cache_dir.join(format!("{}.aecr-cache", source_hash.to_hex()));

    if let Ok(cached_bytes) = fs::read(&cache_path)
        && let Ok(model) = decode_federation_cache(&cached_bytes, source_hash)
        && model.id == config.id
        && model.revision == config.revision
    {
        return Ok(FederationCacheResult {
            model,
            source_hash,
            cache_path,
            cache_hit: true,
        });
    }

    let model = match format {
        FederationFormat::Gltf => {
            let ext_bufs = load_sibling_gltf_buffers(source_path, &bytes);
            load_gltf_bytes(&bytes, &ext_bufs, config)?
        }
        other => load_federation_bytes(other, &bytes, config)?,
    };

    fs::create_dir_all(cache_dir).map_err(|err| {
        CoordinationError::InvalidArchive(format!(
            "failed to create cache directory '{}': {err}",
            cache_dir.display()
        ))
    })?;
    let encoded = encode_federation_cache(&model, source_hash)?;
    fs::write(&cache_path, encoded).map_err(|err| {
        CoordinationError::InvalidArchive(format!(
            "failed to write cache file '{}': {err}",
            cache_path.display()
        ))
    })?;

    Ok(FederationCacheResult {
        model,
        source_hash,
        cache_path,
        cache_hit: false,
    })
}

fn load_sibling_gltf_buffers(source_path: &Path, json_bytes: &[u8]) -> BTreeMap<String, Vec<u8>> {
    let mut map = BTreeMap::new();
    let Some(parent) = source_path.parent() else {
        return map;
    };
    let Ok(root) = serde_json::from_slice::<Value>(json_bytes) else {
        return map;
    };
    let Some(buffers) = root.get("buffers").and_then(Value::as_array) else {
        return map;
    };
    for buf in buffers {
        if let Some(uri) = buf.get("uri").and_then(Value::as_str)
            && !uri.starts_with("data:")
            && let Ok(bin) = fs::read(parent.join(uri))
        {
            map.insert(uri.to_owned(), bin);
        }
    }
    map
}

fn build_model_from_groups(
    config: &FederationLoadConfig,
    format_tag: &str,
    groups: BTreeMap<String, Vec<[[f64; 3]; 3]>>,
) -> Result<LinkedModel, CoordinationError> {
    let mut elements = Vec::with_capacity(groups.len());
    for (group_name, tris) in groups {
        if tris.is_empty() {
            continue;
        }
        let seed = format!("{}:{format_tag}:{group_name}", config.id);
        let guid = ElementGuid::from_seed(seed.as_bytes());
        let volume_m3 = signed_mesh_volume(&tris);
        let elem = LinkedElement::from_narrow_geometry(
            guid,
            group_name.clone(),
            NodeKind::SolidFeature,
            Some(format!("{format_tag}:{group_name}")),
            None,
            volume_m3,
            NarrowGeometry::Triangles(tris),
        );
        elements.push(elem);
    }

    Ok(LinkedModel {
        id: config.id.clone(),
        name: config.name.clone(),
        discipline: config.discipline.clone(),
        revision: config.revision,
        shared_coords: config.shared_coords,
        elements,
    })
}

fn signed_mesh_volume(tris: &[[[f64; 3]; 3]]) -> f64 {
    let mut sum = 0.0_f64;
    for [a, b, c] in tris {
        let cx = b[1] * c[2] - b[2] * c[1];
        let cy = b[2] * c[0] - b[0] * c[2];
        let cz = b[0] * c[1] - b[1] * c[0];
        sum += a[0] * cx + a[1] * cy + a[2] * cz;
    }
    (sum / 6.0).abs()
}

fn resolve_obj_index(raw: isize, len: usize, line_no: usize) -> Result<usize, CoordinationError> {
    let resolved = if raw > 0 {
        (raw - 1) as usize
    } else if raw < 0 {
        let abs = raw.unsigned_abs();
        len.checked_sub(abs).ok_or_else(|| {
            CoordinationError::InvalidModel(format!(
                "OBJ line {line_no}: relative vertex index {raw} out of bounds (len {len})"
            ))
        })?
    } else {
        return Err(CoordinationError::InvalidModel(format!(
            "OBJ line {line_no}: vertex index 0 is invalid"
        )));
    };
    if resolved >= len {
        return Err(CoordinationError::InvalidModel(format!(
            "OBJ line {line_no}: vertex index {raw} out of bounds (len {len})"
        )));
    }
    Ok(resolved)
}

fn parse_f64_token(
    tok: Option<&str>,
    line_no: usize,
    label: &str,
) -> Result<f64, CoordinationError> {
    let raw = tok.ok_or_else(|| {
        CoordinationError::InvalidModel(format!("line {line_no}: missing {label}"))
    })?;
    let val: f64 = raw.parse().map_err(|_| {
        CoordinationError::InvalidModel(format!("line {line_no}: invalid {label} '{raw}'"))
    })?;
    if !val.is_finite() {
        return Err(CoordinationError::InvalidModel(format!(
            "line {line_no}: non-finite {label}"
        )));
    }
    Ok(val)
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Result<u32, CoordinationError> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| CoordinationError::InvalidArchive("u32 offset overflow".to_owned()))?;
    let slice = bytes.get(offset..end).ok_or_else(|| {
        CoordinationError::InvalidArchive("unexpected EOF reading u32".to_owned())
    })?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_f32_le(bytes: &[u8], offset: usize) -> Result<f64, CoordinationError> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| CoordinationError::InvalidArchive("f32 offset overflow".to_owned()))?;
    let slice = bytes.get(offset..end).ok_or_else(|| {
        CoordinationError::InvalidArchive("unexpected EOF reading f32".to_owned())
    })?;
    let v = f64::from(f32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]));
    if !v.is_finite() {
        return Err(CoordinationError::InvalidModel(
            "non-finite f32 coordinate in binary mesh".to_owned(),
        ));
    }
    Ok(v)
}

fn read_f32x3_le(bytes: &[u8], offset: usize, scale: f64) -> Result<[f64; 3], CoordinationError> {
    Ok([
        read_f32_le(bytes, offset)? * scale,
        read_f32_le(bytes, offset + 4)? * scale,
        read_f32_le(bytes, offset + 8)? * scale,
    ])
}

fn resolve_gltf_buffers(
    root: &Value,
    external_buffers: &BTreeMap<String, Vec<u8>>,
) -> Result<Vec<Vec<u8>>, CoordinationError> {
    let Some(buffers) = root.get("buffers").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut resolved = Vec::with_capacity(buffers.len());
    for (idx, buf) in buffers.iter().enumerate() {
        if let Some(uri) = buf.get("uri").and_then(Value::as_str) {
            if let Some(b64) = uri.split_once(";base64,").map(|(_, d)| d) {
                resolved.push(decode_base64(b64)?);
            } else if let Some(ext) = external_buffers.get(uri) {
                resolved.push(ext.clone());
            } else {
                return Err(CoordinationError::InvalidModel(format!(
                    "glTF buffer[{idx}] external URI '{uri}' not provided"
                )));
            }
        } else if let Some(bin) = external_buffers.get("__glb_bin__") {
            resolved.push(bin.clone());
        } else {
            return Err(CoordinationError::InvalidModel(format!(
                "glTF buffer[{idx}] missing URI and GLB BIN chunk"
            )));
        }
    }
    Ok(resolved)
}

fn read_gltf_vec3_f32(
    accessors: &[Value],
    buffer_views: &[Value],
    buffers: &[Vec<u8>],
    acc_idx: usize,
) -> Result<Vec<[f64; 3]>, CoordinationError> {
    let acc = accessors.get(acc_idx).ok_or_else(|| {
        CoordinationError::InvalidModel(format!("glTF accessor {acc_idx} out of bounds"))
    })?;
    let comp_type = acc
        .get("componentType")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if comp_type != 5126 {
        return Err(CoordinationError::InvalidModel(format!(
            "glTF POSITION accessor {acc_idx} componentType {comp_type} unsupported (expected 5126 f32)"
        )));
    }
    let count = acc.get("count").and_then(Value::as_u64).unwrap_or(0) as usize;
    let bv_idx = acc
        .get("bufferView")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            CoordinationError::InvalidModel(format!("glTF accessor {acc_idx} missing bufferView"))
        })? as usize;
    let bv = buffer_views.get(bv_idx).ok_or_else(|| {
        CoordinationError::InvalidModel(format!("glTF bufferView {bv_idx} out of bounds"))
    })?;
    let buf_idx = bv.get("buffer").and_then(Value::as_u64).unwrap_or(0) as usize;
    let buf = buffers.get(buf_idx).ok_or_else(|| {
        CoordinationError::InvalidModel(format!("glTF buffer {buf_idx} out of bounds"))
    })?;
    let bv_offset = bv.get("byteOffset").and_then(Value::as_u64).unwrap_or(0) as usize;
    let acc_offset = acc.get("byteOffset").and_then(Value::as_u64).unwrap_or(0) as usize;
    let stride = bv
        .get("byteStride")
        .and_then(Value::as_u64)
        .map(|s| s as usize)
        .unwrap_or(12);
    let base = bv_offset + acc_offset;

    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let off = base + i * stride;
        out.push(read_f32x3_le(buf, off, 1.0)?);
    }
    Ok(out)
}

fn read_gltf_indices(
    accessors: &[Value],
    buffer_views: &[Value],
    buffers: &[Vec<u8>],
    acc_idx: usize,
) -> Result<Vec<usize>, CoordinationError> {
    let acc = accessors.get(acc_idx).ok_or_else(|| {
        CoordinationError::InvalidModel(format!("glTF index accessor {acc_idx} out of bounds"))
    })?;
    let comp_type = acc
        .get("componentType")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let count = acc.get("count").and_then(Value::as_u64).unwrap_or(0) as usize;
    let bv_idx = acc
        .get("bufferView")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            CoordinationError::InvalidModel(format!(
                "glTF index accessor {acc_idx} missing bufferView"
            ))
        })? as usize;
    let bv = buffer_views.get(bv_idx).ok_or_else(|| {
        CoordinationError::InvalidModel(format!("glTF bufferView {bv_idx} out of bounds"))
    })?;
    let buf_idx = bv.get("buffer").and_then(Value::as_u64).unwrap_or(0) as usize;
    let buf = buffers.get(buf_idx).ok_or_else(|| {
        CoordinationError::InvalidModel(format!("glTF buffer {buf_idx} out of bounds"))
    })?;
    let base = bv.get("byteOffset").and_then(Value::as_u64).unwrap_or(0) as usize
        + acc.get("byteOffset").and_then(Value::as_u64).unwrap_or(0) as usize;

    let mut out = Vec::with_capacity(count);
    match comp_type {
        5121 => {
            for i in 0..count {
                let b = *buf.get(base + i).ok_or_else(|| {
                    CoordinationError::InvalidArchive("glTF u8 index EOF".to_owned())
                })?;
                out.push(usize::from(b));
            }
        }
        5123 => {
            for i in 0..count {
                let off = base + i * 2;
                let s = buf.get(off..off + 2).ok_or_else(|| {
                    CoordinationError::InvalidArchive("glTF u16 index EOF".to_owned())
                })?;
                out.push(usize::from(u16::from_le_bytes([s[0], s[1]])));
            }
        }
        5125 => {
            for i in 0..count {
                out.push(read_u32_le(buf, base + i * 4)? as usize);
            }
        }
        other => {
            return Err(CoordinationError::InvalidModel(format!(
                "glTF index componentType {other} unsupported"
            )));
        }
    }
    Ok(out)
}

fn gltf_node_matrix(node: &Value) -> [f64; 16] {
    if let Some(arr) = node.get("matrix").and_then(Value::as_array)
        && arr.len() == 16
    {
        let mut m = [0.0; 16];
        for (dst, src) in m.iter_mut().zip(arr.iter()) {
            *dst = src.as_f64().unwrap_or(0.0);
        }
        return m;
    }

    let t = json_vec3(node.get("translation"), [0.0, 0.0, 0.0]);
    let s = json_vec3(node.get("scale"), [1.0, 1.0, 1.0]);
    let q = json_vec4(node.get("rotation"), [0.0, 0.0, 0.0, 1.0]);
    let [qx, qy, qz, qw] = q;
    let r00 = 1.0 - 2.0 * (qy * qy + qz * qz);
    let r01 = 2.0 * (qx * qy - qz * qw);
    let r02 = 2.0 * (qx * qz + qy * qw);
    let r10 = 2.0 * (qx * qy + qz * qw);
    let r11 = 1.0 - 2.0 * (qx * qx + qz * qz);
    let r12 = 2.0 * (qy * qz - qx * qw);
    let r20 = 2.0 * (qx * qz - qy * qw);
    let r21 = 2.0 * (qy * qz + qx * qw);
    let r22 = 1.0 - 2.0 * (qx * qx + qy * qy);

    [
        r00 * s[0],
        r10 * s[0],
        r20 * s[0],
        0.0,
        r01 * s[1],
        r11 * s[1],
        r21 * s[1],
        0.0,
        r02 * s[2],
        r12 * s[2],
        r22 * s[2],
        0.0,
        t[0],
        t[1],
        t[2],
        1.0,
    ]
}

fn apply_mat4_scaled(m: &[f64; 16], p: [f64; 3], scale: f64) -> [f64; 3] {
    let x = m[0] * p[0] + m[4] * p[1] + m[8] * p[2] + m[12];
    let y = m[1] * p[0] + m[5] * p[1] + m[9] * p[2] + m[13];
    let z = m[2] * p[0] + m[6] * p[1] + m[10] * p[2] + m[14];
    [x * scale, y * scale, z * scale]
}

fn json_vec3(v: Option<&Value>, default: [f64; 3]) -> [f64; 3] {
    let Some(arr) = v.and_then(Value::as_array) else {
        return default;
    };
    if arr.len() != 3 {
        return default;
    }
    [
        arr[0].as_f64().unwrap_or(default[0]),
        arr[1].as_f64().unwrap_or(default[1]),
        arr[2].as_f64().unwrap_or(default[2]),
    ]
}

fn json_vec4(v: Option<&Value>, default: [f64; 4]) -> [f64; 4] {
    let Some(arr) = v.and_then(Value::as_array) else {
        return default;
    };
    if arr.len() != 4 {
        return default;
    }
    [
        arr[0].as_f64().unwrap_or(default[0]),
        arr[1].as_f64().unwrap_or(default[1]),
        arr[2].as_f64().unwrap_or(default[2]),
        arr[3].as_f64().unwrap_or(default[3]),
    ]
}

fn decode_base64(input: &str) -> Result<Vec<u8>, CoordinationError> {
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !clean.len().is_multiple_of(4) {
        return Err(CoordinationError::InvalidArchive(
            "invalid base64 length in glTF data URI".to_owned(),
        ));
    }
    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for chunk in clean.as_chunks::<4>().0 {
        let a = b64_val(chunk[0])?;
        let b = b64_val(chunk[1])?;
        let c = if chunk[2] == b'=' {
            0
        } else {
            b64_val(chunk[2])?
        };
        let d = if chunk[3] == b'=' {
            0
        } else {
            b64_val(chunk[3])?
        };
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            out.push((b << 4) | (c >> 2));
        }
        if chunk[3] != b'=' {
            out.push((c << 6) | d);
        }
    }
    Ok(out)
}

fn b64_val(byte: u8) -> Result<u8, CoordinationError> {
    match byte {
        b'A'..=b'Z' => Ok(byte - b'A'),
        b'a'..=b'z' => Ok(byte - b'a' + 26),
        b'0'..=b'9' => Ok(byte - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => Err(CoordinationError::InvalidArchive(format!(
            "invalid base64 byte 0x{byte:02x}"
        ))),
    }
}

fn parse_dxf_3dface(
    pairs: &[(i32, &str)],
    scale: f64,
    groups: &mut BTreeMap<String, Vec<[[f64; 3]; 3]>>,
) -> Result<(), CoordinationError> {
    let mut layer = "0".to_owned();
    let mut p = [[0.0_f64; 3]; 4];
    let mut has_p3 = false;
    for &(code, val) in pairs {
        match code {
            8 => layer = val.to_owned(),
            10 => p[0][0] = parse_dxf_f64(val)? * scale,
            20 => p[0][1] = parse_dxf_f64(val)? * scale,
            30 => p[0][2] = parse_dxf_f64(val)? * scale,
            11 => p[1][0] = parse_dxf_f64(val)? * scale,
            21 => p[1][1] = parse_dxf_f64(val)? * scale,
            31 => p[1][2] = parse_dxf_f64(val)? * scale,
            12 => p[2][0] = parse_dxf_f64(val)? * scale,
            22 => p[2][1] = parse_dxf_f64(val)? * scale,
            32 => p[2][2] = parse_dxf_f64(val)? * scale,
            13 => {
                p[3][0] = parse_dxf_f64(val)? * scale;
                has_p3 = true;
            }
            23 => {
                p[3][1] = parse_dxf_f64(val)? * scale;
                has_p3 = true;
            }
            33 => {
                p[3][2] = parse_dxf_f64(val)? * scale;
                has_p3 = true;
            }
            _ => {}
        }
    }
    let entry = groups.entry(layer).or_default();
    entry.push([p[0], p[1], p[2]]);
    if has_p3 && p[3] != p[2] && p[3] != p[0] {
        entry.push([p[0], p[2], p[3]]);
    }
    Ok(())
}

fn parse_dxf_line(
    pairs: &[(i32, &str)],
    scale: f64,
    groups: &mut BTreeMap<String, Vec<[[f64; 3]; 3]>>,
) -> Result<(), CoordinationError> {
    let mut layer = "0".to_owned();
    let mut p0 = [0.0_f64; 3];
    let mut p1 = [0.0_f64; 3];
    for &(code, val) in pairs {
        match code {
            8 => layer = val.to_owned(),
            10 => p0[0] = parse_dxf_f64(val)? * scale,
            20 => p0[1] = parse_dxf_f64(val)? * scale,
            30 => p0[2] = parse_dxf_f64(val)? * scale,
            11 => p1[0] = parse_dxf_f64(val)? * scale,
            21 => p1[1] = parse_dxf_f64(val)? * scale,
            31 => p1[2] = parse_dxf_f64(val)? * scale,
            _ => {}
        }
    }
    push_segment_ribbon(groups.entry(layer).or_default(), p0, p1);
    Ok(())
}

fn parse_dxf_lwpolyline(
    pairs: &[(i32, &str)],
    scale: f64,
    groups: &mut BTreeMap<String, Vec<[[f64; 3]; 3]>>,
) -> Result<(), CoordinationError> {
    let mut layer = "0".to_owned();
    let mut elevation = 0.0_f64;
    let mut flags = 0_i32;
    let mut verts: Vec<[f64; 2]> = Vec::new();
    let mut pending_x: Option<f64> = None;

    for &(code, val) in pairs {
        match code {
            8 => layer = val.to_owned(),
            38 => elevation = parse_dxf_f64(val)? * scale,
            70 => flags = val.parse::<i32>().unwrap_or(0),
            10 => {
                if let Some(x) = pending_x.take() {
                    verts.push([x, 0.0]);
                }
                pending_x = Some(parse_dxf_f64(val)? * scale);
            }
            20 => {
                let y = parse_dxf_f64(val)? * scale;
                let x = pending_x.take().unwrap_or(0.0);
                verts.push([x, y]);
            }
            _ => {}
        }
    }
    if let Some(x) = pending_x {
        verts.push([x, 0.0]);
    }

    if verts.len() < 2 {
        return Ok(());
    }
    let pts: Vec<[f64; 3]> = verts.iter().map(|&[x, y]| [x, y, elevation]).collect();
    let entry = groups.entry(layer).or_default();
    let closed = (flags & 1) != 0;
    if closed && pts.len() >= 3 {
        for i in 1..(pts.len() - 1) {
            entry.push([pts[0], pts[i], pts[i + 1]]);
        }
    } else {
        for seg in pts.windows(2) {
            push_segment_ribbon(entry, seg[0], seg[1]);
        }
    }
    Ok(())
}

fn push_segment_ribbon(out: &mut Vec<[[f64; 3]; 3]>, p0: [f64; 3], p1: [f64; 3]) {
    let d = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
    let len = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
    if !len.is_finite() || len <= 1e-12 {
        return;
    }
    let ref_up = if d[2].abs() / len < 0.9 {
        [0.0, 0.0, 1.0]
    } else {
        [1.0, 0.0, 0.0]
    };
    let perp = [
        d[1] * ref_up[2] - d[2] * ref_up[1],
        d[2] * ref_up[0] - d[0] * ref_up[2],
        d[0] * ref_up[1] - d[1] * ref_up[0],
    ];
    let plen = (perp[0] * perp[0] + perp[1] * perp[1] + perp[2] * perp[2]).sqrt();
    let w = DXF_LINE_RIBBON_HALF_WIDTH_M;
    let off = if plen > 1e-12 {
        [perp[0] / plen * w, perp[1] / plen * w, perp[2] / plen * w]
    } else {
        [w, 0.0, 0.0]
    };
    let a = [p0[0] - off[0], p0[1] - off[1], p0[2] - off[2]];
    let b = [p0[0] + off[0], p0[1] + off[1], p0[2] + off[2]];
    let c = [p1[0] + off[0], p1[1] + off[1], p1[2] + off[2]];
    let e = [p1[0] - off[0], p1[1] - off[1], p1[2] - off[2]];
    out.push([a, b, c]);
    out.push([a, c, e]);
}

fn parse_dxf_f64(val: &str) -> Result<f64, CoordinationError> {
    let parsed: f64 = val.parse().map_err(|_| {
        CoordinationError::InvalidModel(format!("invalid DXF numeric value '{val}'"))
    })?;
    if !parsed.is_finite() {
        return Err(CoordinationError::InvalidModel(format!(
            "non-finite DXF numeric value '{val}'"
        )));
    }
    Ok(parsed)
}

#[derive(Debug, Clone, zerompk::ToMessagePack, zerompk::FromMessagePack)]
struct CachedElement {
    guid: String,
    name: String,
    category: Option<String>,
    level: Option<String>,
    volume_m3: f64,
    triangles_flat: Vec<f64>,
}

#[derive(Debug, Clone, zerompk::ToMessagePack, zerompk::FromMessagePack)]
struct FederationCacheEnvelope {
    version: u32,
    source_hash_hex: String,
    id: String,
    name: String,
    discipline: String,
    revision: u32,
    crs_epsg: Option<u32>,
    project_base_point_m: Vec<f64>,
    survey_point_m: Vec<f64>,
    true_north_rad: f64,
    elements: Vec<CachedElement>,
}

impl FederationCacheEnvelope {
    fn from_model(model: &LinkedModel, source_hash: ContentHash) -> Self {
        let elements = model
            .elements
            .iter()
            .map(|e| {
                let mut flat = Vec::new();
                if let Some(NarrowGeometry::Triangles(tris)) = &e.narrow_geometry {
                    flat.reserve(tris.len() * 9);
                    for [a, b, c] in tris {
                        flat.extend_from_slice(a);
                        flat.extend_from_slice(b);
                        flat.extend_from_slice(c);
                    }
                }
                CachedElement {
                    guid: e.guid.as_str().to_owned(),
                    name: e.name.clone(),
                    category: e.category.clone(),
                    level: e.level.clone(),
                    volume_m3: e.volume_m3,
                    triangles_flat: flat,
                }
            })
            .collect();

        Self {
            version: AECR_CACHE_VERSION,
            source_hash_hex: source_hash.to_hex(),
            id: model.id.clone(),
            name: model.name.clone(),
            discipline: model.discipline.to_string(),
            revision: model.revision,
            crs_epsg: model.shared_coords.crs_epsg,
            project_base_point_m: model.shared_coords.project_base_point_m.to_vec(),
            survey_point_m: model.shared_coords.survey_point_m.to_vec(),
            true_north_rad: model.shared_coords.true_north_rad,
            elements,
        }
    }

    fn into_model(self) -> Result<LinkedModel, CoordinationError> {
        let pbp = vec_to_arr3(&self.project_base_point_m, "project_base_point_m")?;
        let sp = vec_to_arr3(&self.survey_point_m, "survey_point_m")?;
        let shared_coords = SharedCoordinates {
            crs_epsg: self.crs_epsg,
            project_base_point_m: pbp,
            survey_point_m: sp,
            true_north_rad: self.true_north_rad,
        };
        shared_coords.validate()?;

        let mut elements = Vec::with_capacity(self.elements.len());
        for ce in self.elements {
            let guid = ElementGuid::parse(&ce.guid)?;
            if !ce.triangles_flat.len().is_multiple_of(9) {
                return Err(CoordinationError::InvalidArchive(
                    "corrupt .aecr-cache triangle buffer length".to_owned(),
                ));
            }
            let mut tris = Vec::with_capacity(ce.triangles_flat.len() / 9);
            for chunk in ce.triangles_flat.as_chunks::<9>().0 {
                tris.push([
                    [chunk[0], chunk[1], chunk[2]],
                    [chunk[3], chunk[4], chunk[5]],
                    [chunk[6], chunk[7], chunk[8]],
                ]);
            }
            elements.push(LinkedElement::from_narrow_geometry(
                guid,
                ce.name,
                NodeKind::SolidFeature,
                ce.category,
                ce.level,
                ce.volume_m3,
                NarrowGeometry::Triangles(tris),
            ));
        }

        Ok(LinkedModel {
            id: self.id,
            name: self.name,
            discipline: parse_discipline(&self.discipline),
            revision: self.revision,
            shared_coords,
            elements,
        })
    }
}

fn vec_to_arr3(v: &[f64], label: &str) -> Result<[f64; 3], CoordinationError> {
    if v.len() != 3 {
        return Err(CoordinationError::InvalidArchive(format!(
            "corrupt .aecr-cache {label}: expected 3 floats, got {}",
            v.len()
        )));
    }
    Ok([v[0], v[1], v[2]])
}

fn parse_discipline(raw: &str) -> DisciplineTag {
    match raw {
        "Architecture" => DisciplineTag::Architecture,
        "Structure" => DisciplineTag::Structure,
        "Mechanical" => DisciplineTag::Mechanical,
        "Electrical" => DisciplineTag::Electrical,
        "Plumbing" => DisciplineTag::Plumbing,
        "Fire" => DisciplineTag::Fire,
        "Civil" => DisciplineTag::Civil,
        other => DisciplineTag::Other(other.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    use aecr_pig::Sha256Hasher;

    use super::{
        FederationFormat, FederationLoadConfig, decode_federation_cache, encode_federation_cache,
        load_dxf_bytes, load_glb_bytes, load_gltf_bytes, load_obj_bytes,
        load_or_build_federation_cache, load_stl_bytes,
    };
    use crate::coordination::error::CoordinationError;
    use crate::coordination::links::{DisciplineTag, NarrowGeometry};

    fn test_config(id: &str) -> FederationLoadConfig {
        FederationLoadConfig::new(id, "Test Model", DisciplineTag::Architecture, 1)
    }

    #[test]
    fn loads_obj_groups_and_quads_into_linked_elements() -> Result<(), CoordinationError> {
        let obj = b"\
# Simple two-group OBJ
o WallA
v 0 0 0
v 2 0 0
v 2 0 3
v 0 0 3
f 1/1/1 2/2/1 3/3/1 4/4/1
g SlabB
v 0 0 0
v 2 0 0
v 2 2 0
f -3 -2 -1
";
        let model = load_obj_bytes(obj, &test_config("LINK-OBJ"))?;
        assert_eq!(model.elements.len(), 2);
        let slab = model
            .elements
            .iter()
            .find(|e| e.name == "SlabB")
            .ok_or_else(|| CoordinationError::InvalidModel("missing SlabB".to_owned()))?;
        let wall = model
            .elements
            .iter()
            .find(|e| e.name == "WallA")
            .ok_or_else(|| CoordinationError::InvalidModel("missing WallA".to_owned()))?;

        assert!(matches!(
            &wall.narrow_geometry,
            Some(NarrowGeometry::Triangles(t)) if t.len() == 2
        ));
        assert!(matches!(
            &slab.narrow_geometry,
            Some(NarrowGeometry::Triangles(t)) if t.len() == 1
        ));
        assert_eq!(wall.aabb_min, [0.0, 0.0, 0.0]);
        assert_eq!(wall.aabb_max, [2.0, 0.0, 3.0]);
        Ok(())
    }

    #[test]
    fn loads_ascii_and_binary_stl_models() -> Result<(), CoordinationError> {
        let ascii_stl = b"\
solid unit_tri
  facet normal 0 0 1
    outer loop
      vertex 0 0 0
      vertex 1 0 0
      vertex 0 1 0
    endloop
  endfacet
endsolid unit_tri
";
        let ascii_model = load_stl_bytes(ascii_stl, &test_config("LINK-STL-A"))?;
        assert_eq!(ascii_model.elements.len(), 1);
        assert!(matches!(
            &ascii_model.elements[0].narrow_geometry,
            Some(NarrowGeometry::Triangles(t)) if t.len() == 1
        ));

        // Build binary STL with 1 triangle.
        let mut bin = vec![0_u8; 80];
        bin.extend_from_slice(&1_u32.to_le_bytes());
        bin.extend_from_slice(&[0_u8; 12]); // normal
        for v in [0.0_f32, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 3.0, 0.0] {
            bin.extend_from_slice(&v.to_le_bytes());
        }
        bin.extend_from_slice(&0_u16.to_le_bytes()); // attr

        let bin_model = load_stl_bytes(&bin, &test_config("LINK-STL-B"))?;
        assert_eq!(bin_model.elements.len(), 1);
        assert_eq!(bin_model.elements[0].aabb_max, [2.0, 3.0, 0.0]);
        Ok(())
    }

    #[test]
    fn loads_gltf_and_glb_meshes_with_indices() -> Result<(), CoordinationError> {
        // 3 vertices (36 bytes) + 3 u16 indices (6 bytes) + 2 bytes pad = 44 bytes.
        let mut bin = Vec::new();
        for v in [0.0_f32, 0.0, 0.0, 4.0, 0.0, 0.0, 0.0, 5.0, 0.0] {
            bin.extend_from_slice(&v.to_le_bytes());
        }
        for idx in [0_u16, 1, 2] {
            bin.extend_from_slice(&idx.to_le_bytes());
        }
        bin.extend_from_slice(&[0_u8; 2]);

        let gltf_json = serde_json::json!({
            "asset": { "version": "2.0" },
            "buffers": [{ "byteLength": bin.len() }],
            "bufferViews": [
                { "buffer": 0, "byteOffset": 0, "byteLength": 36 },
                { "buffer": 0, "byteOffset": 36, "byteLength": 6 }
            ],
            "accessors": [
                { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" },
                { "bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR" }
            ],
            "meshes": [{
                "name": "DeckPanel",
                "primitives": [{ "attributes": { "POSITION": 0 }, "indices": 1, "mode": 4 }]
            }],
            "nodes": [{
                "name": "Panel01",
                "mesh": 0,
                "translation": [1.0, 2.0, 3.0]
            }]
        });
        let mut json_bytes = serde_json::to_vec(&gltf_json)
            .map_err(|e| CoordinationError::InvalidModel(e.to_string()))?;
        while !json_bytes.len().is_multiple_of(4) {
            json_bytes.push(b' ');
        }

        // Pack into GLB 2.0 binary container.
        let total_len = 12 + 8 + json_bytes.len() + 8 + bin.len();
        let mut glb = Vec::with_capacity(total_len);
        glb.extend_from_slice(&0x4654_6C67_u32.to_le_bytes());
        glb.extend_from_slice(&2_u32.to_le_bytes());
        glb.extend_from_slice(&(total_len as u32).to_le_bytes());
        glb.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x4E4F_534A_u32.to_le_bytes());
        glb.extend_from_slice(&json_bytes);
        glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x004E_4942_u32.to_le_bytes());
        glb.extend_from_slice(&bin);

        let model = load_glb_bytes(&glb, &test_config("LINK-GLB"))?;
        assert_eq!(model.elements.len(), 1);
        assert_eq!(model.elements[0].name, "Panel01");
        assert_eq!(model.elements[0].aabb_min, [1.0, 2.0, 3.0]);
        assert_eq!(model.elements[0].aabb_max, [5.0, 7.0, 3.0]);

        // Also test external-buffer .gltf loading.
        let mut ext_json = gltf_json;
        ext_json["buffers"][0]["uri"] = serde_json::json!("deck.bin");
        let ext_bytes = serde_json::to_vec(&ext_json)
            .map_err(|e| CoordinationError::InvalidModel(e.to_string()))?;
        let mut ext_map = std::collections::BTreeMap::new();
        ext_map.insert("deck.bin".to_owned(), bin);
        let gltf_model = load_gltf_bytes(&ext_bytes, &ext_map, &test_config("LINK-GLTF"))?;
        assert_eq!(gltf_model.elements.len(), 1);
        assert_eq!(gltf_model.elements[0].aabb_max, [5.0, 7.0, 3.0]);
        Ok(())
    }

    #[test]
    fn loads_dxf_3dface_line_and_lwpolyline() -> Result<(), CoordinationError> {
        let dxf = b"\
0\nSECTION\n2\nENTITIES\n\
0\n3DFACE\n8\nROOF\n10\n0\n20\n0\n30\n3\n11\n4\n21\n0\n31\n3\n12\n4\n22\n4\n32\n3\n13\n0\n23\n4\n33\n3\n\
0\nLINE\n8\nGRID\n10\n0\n20\n0\n30\n0\n11\n10\n21\n0\n31\n0\n\
0\nLWPOLYLINE\n8\nSLAB\n38\n0.5\n70\n1\n10\n0\n20\n0\n10\n3\n20\n0\n10\n3\n20\n2\n10\n0\n20\n2\n\
0\nENDSEC\n0\nEOF\n";
        let model = load_dxf_bytes(dxf, &test_config("LINK-DXF"))?;
        assert_eq!(model.elements.len(), 3);
        let roof = model
            .elements
            .iter()
            .find(|e| e.name == "ROOF")
            .ok_or_else(|| CoordinationError::InvalidModel("missing ROOF".to_owned()))?;
        assert!(matches!(
            &roof.narrow_geometry,
            Some(NarrowGeometry::Triangles(t)) if t.len() == 2
        ));
        Ok(())
    }

    #[test]
    fn binary_aecr_cache_roundtrip_and_warm_reload() -> Result<(), CoordinationError> {
        let obj = b"o Col1\nv 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n";
        let cfg = test_config("LINK-CACHE");
        let model = load_obj_bytes(obj, &cfg)?;
        let hash = Sha256Hasher::digest(obj);

        let encoded = encode_federation_cache(&model, hash)?;
        let decoded = decode_federation_cache(&encoded, hash)?;
        assert_eq!(decoded, model);

        let wrong_hash = Sha256Hasher::digest(b"different-source");
        assert!(decode_federation_cache(&encoded, wrong_hash).is_err());

        // Disk warm-reload test in /tmp unique subdir.
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let base_dir = std::env::temp_dir().join(format!("aecr_fed_cache_{nonce}"));
        let src_path = base_dir.join("site.obj");
        let cache_dir = base_dir.join("cache");
        fs::create_dir_all(&base_dir)
            .map_err(|e| CoordinationError::InvalidArchive(e.to_string()))?;
        fs::write(&src_path, obj).map_err(|e| CoordinationError::InvalidArchive(e.to_string()))?;

        let cold = load_or_build_federation_cache(&src_path, &cache_dir, &cfg)?;
        assert!(!cold.cache_hit);
        assert!(cold.cache_path.exists());
        assert_eq!(cold.source_hash, hash);

        let warm = load_or_build_federation_cache(&src_path, &cache_dir, &cfg)?;
        assert!(warm.cache_hit);
        assert_eq!(warm.model, cold.model);
        assert_eq!(
            FederationFormat::from_extension("GLB"),
            Some(FederationFormat::Glb)
        );

        let _ = fs::remove_dir_all(&base_dir);
        Ok(())
    }
}
