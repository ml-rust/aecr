//! Portable `.aecrb` project bundle container packaging IFC4.3 geometry, `.aecrt` templates,
//! and tiered building code amendment layers in a Deflate ZIP archive with `blake3` verification.

use std::collections::BTreeMap;
use std::path::Path;

use aecr_codes::{CodeAmendmentLayer, CodeError, LayeredCodeStack, ResolvedLayeredPack};
use aecr_pig::{PigError, PigSnapshot, ProjectTemplate};
use ifcr::zip::{ZipCompression, ZipLimits, read_zip_bytes, write_zip_bytes};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::ifc::{AecrIfcError, IfcExportConfig, export_pig_to_ifc};

/// Current supported schema version for `.aecrb` project bundle archives.
pub const CURRENT_AECRB_SCHEMA_VERSION: u32 = 1;

const MANIFEST_ENTRY: &str = "manifest.json";
const MODEL_IFC_ENTRY: &str = "model.ifc";
const TEMPLATE_ENTRY: &str = "template.aecrt";

/// Errors returned when building, packing, reading, verifying, or resolving `.aecrb` bundles.
#[derive(Debug, Error)]
pub enum AecrbError {
    /// Underlying `ifcr` ZIP archive error.
    #[error("ZIP archive error: {0}")]
    Ifc(#[from] ifcr::IfcError),

    /// IFC4.3 model export error.
    #[error("AECR IFC error: {0}")]
    AecrIfc(#[from] AecrIfcError),

    /// Underlying PIG or `.aecrt` project template error.
    #[error("PIG / template error: {0}")]
    Pig(#[from] PigError),

    /// Building code pack or amendment layer validation error.
    #[error("building code error: {0}")]
    Code(#[from] CodeError),

    /// JSON serialization or deserialization error.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// Filesystem I/O error while saving or loading an `.aecrb` archive.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Manifest `schema_version` does not match [`CURRENT_AECRB_SCHEMA_VERSION`].
    #[error("unsupported .aecrb schema_version {found} (expected {expected})")]
    UnsupportedSchemaVersion {
        /// Schema version found in `manifest.json`.
        found: u32,
        /// Schema version supported by this build.
        expected: u32,
    },

    /// Required entry is missing from the `.aecrb` archive.
    #[error("missing required .aecrb entry '{entry}'")]
    MissingEntry {
        /// Relative ZIP entry path missing from the archive.
        entry: String,
    },

    /// Entry `blake3` digest did not match the digest recorded in `manifest.json`.
    #[error("blake3 hash mismatch for .aecrb entry '{entry}': expected {expected}, got {actual}")]
    HashMismatch {
        /// Relative ZIP entry path that failed integrity verification.
        entry: String,
        /// Expected `blake3` hex digest recorded in `manifest.json`.
        expected: String,
        /// Actual `blake3` hex digest computed from archive bytes.
        actual: String,
    },

    /// Structural, UTF-8, or metadata validation error in an `.aecrb` bundle.
    #[error("invalid .aecrb bundle: {0}")]
    InvalidBundle(String),
}

/// Integrity-verified manifest stored at `manifest.json` inside an `.aecrb` ZIP archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AecrbManifest {
    /// Bundle archive schema version (currently [`CURRENT_AECRB_SCHEMA_VERSION`]).
    pub schema_version: u32,
    /// Human-readable project name.
    pub project_name: String,
    /// Built-in base [`StatutoryRulePack`](aecr_codes::StatutoryRulePack) identifier
    /// (for example, `"iso-baseline"`).
    pub base_code_pack_id: String,
    /// Ordered relative archive paths of code amendment layers (`codes/<idx>_<layer_id>.json`).
    #[serde(default)]
    pub code_layer_entries: Vec<String>,
    /// Per-entry `blake3` hex digests keyed by relative archive path (`model.ifc`,
    /// `template.aecrt`, and every `codes/<idx>_<layer_id>.json`).
    pub entry_hashes: BTreeMap<String, String>,
}

/// Self-contained `.aecrb` project bundle packaging IFC4.3 model, `.aecrt` template, and layered
/// building code amendments with per-entry `blake3` integrity verification.
#[derive(Debug, Clone, PartialEq)]
pub struct AecrbBundle {
    /// Integrity-verified manifest (`manifest.json`).
    pub manifest: AecrbManifest,
    /// IFC4.3 ADD2 STEP Part 21 model payload (`model.ifc`).
    pub model_ifc: String,
    /// Validated `.aecrt` project template (`template.aecrt`).
    pub template: ProjectTemplate,
    /// Ordered building code amendment layers (`codes/<idx>_<layer_id>.json`).
    pub code_layers: Vec<CodeAmendmentLayer>,
}

impl AecrbBundle {
    /// Builds a validated [`AecrbBundle`] from a [`PigSnapshot`], [`IfcExportConfig`],
    /// [`ProjectTemplate`], base code pack identifier, and ordered [`CodeAmendmentLayer`]s.
    pub fn from_project(
        snapshot: &PigSnapshot,
        export_cfg: &IfcExportConfig,
        template: ProjectTemplate,
        base_code_pack_id: impl Into<String>,
        code_layers: Vec<CodeAmendmentLayer>,
    ) -> Result<Self, AecrbError> {
        let base_code_pack_id = base_code_pack_id.into();
        if base_code_pack_id.trim().is_empty() {
            return Err(AecrbError::InvalidBundle(
                "base_code_pack_id must not be empty".to_owned(),
            ));
        }
        template.validate()?;
        for layer in &code_layers {
            layer.validate()?;
        }

        let model_ifc = export_pig_to_ifc(snapshot, export_cfg)?;
        let template_json = template.to_aecrt_json()?;

        let mut code_layer_entries = Vec::with_capacity(code_layers.len());
        let mut entry_hashes = BTreeMap::new();
        entry_hashes.insert(MODEL_IFC_ENTRY.to_owned(), blake3_hex(model_ifc.as_bytes()));
        entry_hashes.insert(
            TEMPLATE_ENTRY.to_owned(),
            blake3_hex(template_json.as_bytes()),
        );

        for (idx, layer) in code_layers.iter().enumerate() {
            let entry_path = code_layer_entry_path(idx, &layer.layer_id);
            let layer_json = serde_json::to_string_pretty(layer)?;
            entry_hashes.insert(entry_path.clone(), blake3_hex(layer_json.as_bytes()));
            code_layer_entries.push(entry_path);
        }

        let project_name = if export_cfg.project_name.trim().is_empty() {
            template.name.clone()
        } else {
            export_cfg.project_name.clone()
        };

        let manifest = AecrbManifest {
            schema_version: CURRENT_AECRB_SCHEMA_VERSION,
            project_name,
            base_code_pack_id,
            code_layer_entries,
            entry_hashes,
        };

        Ok(Self {
            manifest,
            model_ifc,
            template,
            code_layers,
        })
    }

    /// Serializes and compresses this bundle into a Deflate `.aecrb` ZIP byte vector with
    /// freshly computed per-entry `blake3` hashes in `manifest.json`.
    pub fn to_aecrb_bytes(&self) -> Result<Vec<u8>, AecrbError> {
        if self.manifest.schema_version != CURRENT_AECRB_SCHEMA_VERSION {
            return Err(AecrbError::UnsupportedSchemaVersion {
                found: self.manifest.schema_version,
                expected: CURRENT_AECRB_SCHEMA_VERSION,
            });
        }
        if self.manifest.base_code_pack_id.trim().is_empty() {
            return Err(AecrbError::InvalidBundle(
                "manifest.base_code_pack_id must not be empty".to_owned(),
            ));
        }
        self.template.validate()?;
        for layer in &self.code_layers {
            layer.validate()?;
        }

        let template_json = self.template.to_aecrt_json()?;
        let mut serialized_layers: Vec<(String, String)> =
            Vec::with_capacity(self.code_layers.len());
        let mut code_layer_entries = Vec::with_capacity(self.code_layers.len());
        let mut entry_hashes = BTreeMap::new();

        entry_hashes.insert(
            MODEL_IFC_ENTRY.to_owned(),
            blake3_hex(self.model_ifc.as_bytes()),
        );
        entry_hashes.insert(
            TEMPLATE_ENTRY.to_owned(),
            blake3_hex(template_json.as_bytes()),
        );

        for (idx, layer) in self.code_layers.iter().enumerate() {
            let entry_path = code_layer_entry_path(idx, &layer.layer_id);
            let layer_json = serde_json::to_string_pretty(layer)?;
            entry_hashes.insert(entry_path.clone(), blake3_hex(layer_json.as_bytes()));
            code_layer_entries.push(entry_path.clone());
            serialized_layers.push((entry_path, layer_json));
        }

        let manifest = AecrbManifest {
            schema_version: CURRENT_AECRB_SCHEMA_VERSION,
            project_name: self.manifest.project_name.clone(),
            base_code_pack_id: self.manifest.base_code_pack_id.clone(),
            code_layer_entries,
            entry_hashes,
        };
        let manifest_json = serde_json::to_string_pretty(&manifest)?;

        let mut zip_entries: Vec<(&str, &[u8])> = Vec::with_capacity(3 + serialized_layers.len());
        zip_entries.push((MANIFEST_ENTRY, manifest_json.as_bytes()));
        zip_entries.push((MODEL_IFC_ENTRY, self.model_ifc.as_bytes()));
        zip_entries.push((TEMPLATE_ENTRY, template_json.as_bytes()));
        for (path, json) in &serialized_layers {
            zip_entries.push((path.as_str(), json.as_bytes()));
        }

        Ok(write_zip_bytes(&zip_entries, ZipCompression::Deflate)?)
    }

    /// Reads, unpacks, and verifies an `.aecrb` Deflate ZIP byte slice.
    ///
    /// Verifies [`CURRENT_AECRB_SCHEMA_VERSION`], every `blake3` digest listed in `manifest.json`,
    /// the `.aecrt` [`ProjectTemplate`], and every [`CodeAmendmentLayer`].
    pub fn from_aecrb_bytes(bytes: &[u8]) -> Result<Self, AecrbError> {
        let mut archive = read_zip_bytes(bytes, &ZipLimits::default())?;

        let manifest_bytes =
            archive
                .get(MANIFEST_ENTRY)
                .ok_or_else(|| AecrbError::MissingEntry {
                    entry: MANIFEST_ENTRY.to_owned(),
                })?;
        let manifest: AecrbManifest = serde_json::from_slice(manifest_bytes)?;

        if manifest.schema_version != CURRENT_AECRB_SCHEMA_VERSION {
            return Err(AecrbError::UnsupportedSchemaVersion {
                found: manifest.schema_version,
                expected: CURRENT_AECRB_SCHEMA_VERSION,
            });
        }
        if manifest.base_code_pack_id.trim().is_empty() {
            return Err(AecrbError::InvalidBundle(
                "manifest.base_code_pack_id must not be empty".to_owned(),
            ));
        }

        // Ensure all required entries are covered by manifest.entry_hashes.
        for required in [MODEL_IFC_ENTRY, TEMPLATE_ENTRY] {
            if !manifest.entry_hashes.contains_key(required) {
                return Err(AecrbError::InvalidBundle(format!(
                    "manifest.entry_hashes missing required entry '{required}'"
                )));
            }
        }
        for layer_path in &manifest.code_layer_entries {
            if !manifest.entry_hashes.contains_key(layer_path) {
                return Err(AecrbError::InvalidBundle(format!(
                    "manifest.entry_hashes missing code layer entry '{layer_path}'"
                )));
            }
        }

        // Verify blake3 hash for every entry recorded in manifest.entry_hashes.
        for (entry_path, expected_hash) in &manifest.entry_hashes {
            let entry_bytes = archive
                .get(entry_path)
                .ok_or_else(|| AecrbError::MissingEntry {
                    entry: entry_path.clone(),
                })?;
            let actual_hash = blake3_hex(entry_bytes);
            if actual_hash != *expected_hash {
                return Err(AecrbError::HashMismatch {
                    entry: entry_path.clone(),
                    expected: expected_hash.clone(),
                    actual: actual_hash,
                });
            }
        }

        let model_bytes =
            archive
                .remove(MODEL_IFC_ENTRY)
                .ok_or_else(|| AecrbError::MissingEntry {
                    entry: MODEL_IFC_ENTRY.to_owned(),
                })?;
        let model_ifc = String::from_utf8(model_bytes).map_err(|err| {
            AecrbError::InvalidBundle(format!("model.ifc is not valid UTF-8: {err}"))
        })?;

        let template_bytes =
            archive
                .get(TEMPLATE_ENTRY)
                .ok_or_else(|| AecrbError::MissingEntry {
                    entry: TEMPLATE_ENTRY.to_owned(),
                })?;
        let template_str = std::str::from_utf8(template_bytes).map_err(|err| {
            AecrbError::InvalidBundle(format!("template.aecrt is not valid UTF-8: {err}"))
        })?;
        let template = ProjectTemplate::from_aecrt_json(template_str)?;

        let mut code_layers = Vec::with_capacity(manifest.code_layer_entries.len());
        for layer_path in &manifest.code_layer_entries {
            let layer_bytes = archive
                .get(layer_path)
                .ok_or_else(|| AecrbError::MissingEntry {
                    entry: layer_path.clone(),
                })?;
            let layer_str = std::str::from_utf8(layer_bytes).map_err(|err| {
                AecrbError::InvalidBundle(format!("'{layer_path}' is not valid UTF-8: {err}"))
            })?;
            let layer = CodeAmendmentLayer::from_json_str(layer_str)?;
            code_layers.push(layer);
        }

        Ok(Self {
            manifest,
            model_ifc,
            template,
            code_layers,
        })
    }

    /// Writes this `.aecrb` bundle to `path` on disk.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), AecrbError> {
        let bytes = self.to_aecrb_bytes()?;
        std::fs::write(path, bytes)?;
        Ok(())
    }

    /// Reads and verifies an `.aecrb` bundle from `path` on disk.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, AecrbError> {
        let bytes = std::fs::read(path)?;
        Self::from_aecrb_bytes(&bytes)
    }

    /// Resolves the bundled base code pack together with all [`Self::code_layers`] in strict
    /// tier precedence order (`Base -> NationalAnnex -> MunicipalOrUtility -> Project`).
    pub fn resolve_code_stack(&self) -> Result<ResolvedLayeredPack, AecrbError> {
        let mut stack = LayeredCodeStack::from_builtin(&self.manifest.base_code_pack_id)?;
        for layer in &self.code_layers {
            stack.add_layer(layer.clone())?;
        }
        Ok(stack.resolve()?)
    }
}

fn blake3_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

fn code_layer_entry_path(idx: usize, layer_id: &str) -> String {
    let safe_id = sanitize_layer_filename(layer_id);
    format!("codes/{idx:03}_{safe_id}.json")
}

fn sanitize_layer_filename(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "layer".to_owned()
    } else {
        trimmed.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use aecr_codes::{CodeAmendmentLayer, CodeLayerTier};
    use aecr_pig::{
        ActorId, Command, CommandBus, ContentHash, ElementGuid, NodeId, NodeKind, NodePayload,
        PigNode, ProjectTemplate,
    };
    use ifcr::zip::{ZipCompression, ZipLimits, read_zip_bytes, write_zip_bytes};

    use super::{AecrbBundle, AecrbError, CURRENT_AECRB_SCHEMA_VERSION, MODEL_IFC_ENTRY};
    use crate::ifc::IfcExportConfig;

    #[test]
    fn aecrb_bundle_roundtrip_disk_and_code_stack_resolution() -> Result<(), AecrbError> {
        let mut bus = CommandBus::new();
        let _ = bus.apply_batch(
            ActorId::new("bundle-test"),
            100,
            vec![
                Command::UpsertNode {
                    node: PigNode {
                        id: NodeId::new(1),
                        guid: ElementGuid::from_seed(b"bundle-lvl-01"),
                        name: "Level 01".to_owned(),
                        kind: NodeKind::Datum,
                        inputs: Vec::new(),
                        anchors: Vec::new(),
                        payload: NodePayload::Level {
                            elevation_m: 0.0,
                            name: "Level 01".to_owned(),
                        },
                        content_hash: ContentHash::ZERO,
                    },
                },
                Command::UpsertNode {
                    node: PigNode {
                        id: NodeId::new(2),
                        guid: ElementGuid::from_seed(b"bundle-wall-01"),
                        name: "Exterior Wall".to_owned(),
                        kind: NodeKind::SolidFeature,
                        inputs: vec![NodeId::new(1)],
                        anchors: Vec::new(),
                        payload: NodePayload::BoxSolid {
                            origin: [0.0, 0.0, 0.0],
                            size: [8.0, 0.25, 3.0],
                        },
                        content_hash: ContentHash::ZERO,
                    },
                },
            ],
        )?;

        let layer_json = r#"{
            "tier": "Project",
            "layer_id": "proj-strict-2026",
            "description": "Project corridor standard",
            "accessibility": {
                "min_corridor_clear_width_mm": 1650.0
            }
        }"#;
        let layer = CodeAmendmentLayer::from_json_str(layer_json)?;

        let export_cfg = IfcExportConfig {
            project_name: "Bundle Tower".to_owned(),
            ..IfcExportConfig::default()
        };
        let template = ProjectTemplate::default_metric("Bundle Tower Template");

        let bundle = AecrbBundle::from_project(
            &bus.graph().snapshot(),
            &export_cfg,
            template,
            "iso-baseline",
            vec![layer],
        )?;
        assert_eq!(bundle.manifest.schema_version, CURRENT_AECRB_SCHEMA_VERSION);
        assert_eq!(bundle.manifest.code_layer_entries.len(), 1);
        assert!(bundle.model_ifc.contains("ISO-10303-21;"));

        let zip_bytes = bundle.to_aecrb_bytes()?;
        let unpacked = AecrbBundle::from_aecrb_bytes(&zip_bytes)?;
        assert_eq!(unpacked, bundle);

        // Disk save/load round-trip.
        let temp_path =
            std::env::temp_dir().join(format!("aecr-bundle-test-{}.aecrb", std::process::id()));
        bundle.save(&temp_path)?;
        let loaded = AecrbBundle::load(&temp_path)?;
        let _ = std::fs::remove_file(&temp_path);
        assert_eq!(loaded, bundle);

        // Resolve layered code stack and verify project override won.
        let resolved = loaded.resolve_code_stack()?;
        assert!((resolved.pack.accessibility.min_corridor_clear_width_mm - 1650.0).abs() < 1e-6);
        assert_eq!(
            resolved.provenance_of("accessibility.min_corridor_clear_width_mm"),
            Some(CodeLayerTier::Project)
        );

        Ok(())
    }

    #[test]
    fn aecrb_bundle_rejects_tampered_entry_and_bad_schema_version() -> Result<(), AecrbError> {
        let bus = CommandBus::new();
        let bundle = AecrbBundle::from_project(
            &bus.graph().snapshot(),
            &IfcExportConfig::default(),
            ProjectTemplate::default_metric("Tamper Check"),
            "iso-baseline",
            Vec::new(),
        )?;
        let zip_bytes = bundle.to_aecrb_bytes()?;

        // Tamper model.ifc inside the ZIP without updating manifest.json -> HashMismatch.
        let mut entries = read_zip_bytes(&zip_bytes, &ZipLimits::default())?;
        if let Some(ifc_bytes) = entries.get_mut(MODEL_IFC_ENTRY) {
            ifc_bytes.extend_from_slice(b"\n/* tampered */");
        }
        let borrowed: Vec<(&str, &[u8])> = entries
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_slice()))
            .collect();
        let tampered_zip = write_zip_bytes(&borrowed, ZipCompression::Deflate)?;
        let err = AecrbBundle::from_aecrb_bytes(&tampered_zip);
        assert!(matches!(err, Err(AecrbError::HashMismatch { .. })));

        // Unsupported schema_version -> UnsupportedSchemaVersion.
        let mut bad_ver = bundle;
        bad_ver.manifest.schema_version = CURRENT_AECRB_SCHEMA_VERSION + 99;
        let ver_err = bad_ver.to_aecrb_bytes();
        assert!(matches!(
            ver_err,
            Err(AecrbError::UnsupportedSchemaVersion { .. })
        ));

        Ok(())
    }
}
