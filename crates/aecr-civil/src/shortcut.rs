//! Civil data shortcut proxy manifests for lightweight cross-project references.
//!
//! Enables civil projects to reference shared terrains, alignments, corridors, pipe networks,
//! and site gradings by content-addressed SHA-256 hashes without duplicating source geometry.

use std::collections::BTreeMap;
use std::fmt;

use aecr_pig::Sha256Hasher;
use serde::{Deserialize, Serialize};

use crate::error::CivilError;

/// Current schema version for [`DataShortcutManifest`] JSON serialization.
pub const DATA_SHORTCUT_SCHEMA_VERSION: u32 = 1;

/// Category of civil engineering object referenced by a [`DataShortcutEntry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataShortcutKind {
    /// Triangulated irregular network (TIN) or DEM terrain surface.
    Surface,
    /// Horizontal and/or vertical road or rail centerline alignment.
    Alignment,
    /// Parametric 3D swept road or rail corridor.
    Corridor,
    /// Gravity storm or sanitary pipe network.
    PipeNetwork,
    /// Site feature-line grading pad or cut/fill earthworks model.
    Grading,
}

impl DataShortcutKind {
    /// Returns the canonical snake-case label for this shortcut kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Surface => "surface",
            Self::Alignment => "alignment",
            Self::Corridor => "corridor",
            Self::PipeNetwork => "pipe_network",
            Self::Grading => "grading",
        }
    }
}

impl fmt::Display for DataShortcutKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Metadata proxy describing a single externally authored civil object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DataShortcutEntry {
    /// Stable unique shortcut identifier within a [`DataShortcutManifest`].
    pub id: String,
    /// Human-readable display name (for example, `"Existing Ground TIN"`).
    pub name: String,
    /// Civil engineering object category.
    pub kind: DataShortcutKind,
    /// Relative or canonical path to the authoritative source project or payload file.
    pub source_project_path: String,
    /// 64-character lowercase SHA-256 hex digest of the last synced payload.
    pub content_hash_hex: String,
    /// Monotonic shortcut sync revision counter.
    pub revision: u64,
    /// Optional projected coordinate reference system EPSG code (for example, `Some(32647)`).
    pub crs_epsg: Option<u32>,
    /// Deterministic key-value summary metrics (for example, `length_m`, `cut_volume_m3`).
    pub summary_metrics: BTreeMap<String, f64>,
    /// Last synchronization timestamp in Unix seconds (UTC).
    pub last_synced_unix_s: u64,
}

impl DataShortcutEntry {
    /// Validates required fields, SHA-256 hex format, and finite summary metric values.
    pub fn validate(&self) -> Result<(), CivilError> {
        if self.id.trim().is_empty() {
            return Err(CivilError::InvalidShortcut(
                "shortcut entry id must not be empty".to_owned(),
            ));
        }
        if self.name.trim().is_empty() {
            return Err(CivilError::InvalidShortcut(format!(
                "shortcut entry '{}' name must not be empty",
                self.id
            )));
        }
        if self.source_project_path.trim().is_empty() {
            return Err(CivilError::InvalidShortcut(format!(
                "shortcut entry '{}' source_project_path must not be empty",
                self.id
            )));
        }
        validate_sha256_hex(&self.id, &self.content_hash_hex)?;
        for (metric, &val) in &self.summary_metrics {
            if metric.trim().is_empty() {
                return Err(CivilError::InvalidShortcut(format!(
                    "shortcut entry '{}' contains an empty summary_metrics key",
                    self.id
                )));
            }
            if !val.is_finite() {
                return Err(CivilError::InvalidShortcut(format!(
                    "shortcut entry '{}' metric '{metric}' must be finite (got {val})",
                    self.id
                )));
            }
        }
        Ok(())
    }
}

/// Deterministic manifest tracking civil data shortcut proxies across projects.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DataShortcutManifest {
    /// Manifest format schema version (defaults to [`DATA_SHORTCUT_SCHEMA_VERSION`]).
    pub schema_version: u32,
    /// Logical workspace or project name owning this shortcut manifest.
    pub workspace_name: String,
    /// Deterministic `id -> DataShortcutEntry` registry ordered by shortcut identifier.
    pub entries: BTreeMap<String, DataShortcutEntry>,
}

impl DataShortcutManifest {
    /// Creates an empty [`DataShortcutManifest`] for `workspace_name`.
    #[must_use]
    pub fn new(workspace_name: impl Into<String>) -> Self {
        Self {
            schema_version: DATA_SHORTCUT_SCHEMA_VERSION,
            workspace_name: workspace_name.into(),
            entries: BTreeMap::new(),
        }
    }

    /// Registers a new [`DataShortcutEntry`], returning an error if `entry.id` already exists.
    pub fn register(&mut self, mut entry: DataShortcutEntry) -> Result<(), CivilError> {
        entry.content_hash_hex = entry.content_hash_hex.to_ascii_lowercase();
        entry.validate()?;
        if self.entries.contains_key(&entry.id) {
            return Err(CivilError::InvalidShortcut(format!(
                "shortcut id '{}' is already registered",
                entry.id
            )));
        }
        self.entries.insert(entry.id.clone(), entry);
        Ok(())
    }

    /// Inserts or replaces a [`DataShortcutEntry`], returning the previous entry if present.
    pub fn upsert(
        &mut self,
        mut entry: DataShortcutEntry,
    ) -> Result<Option<DataShortcutEntry>, CivilError> {
        entry.content_hash_hex = entry.content_hash_hex.to_ascii_lowercase();
        entry.validate()?;
        Ok(self.entries.insert(entry.id.clone(), entry))
    }

    /// Removes and returns the [`DataShortcutEntry`] matching `id`, if registered.
    pub fn remove(&mut self, id: &str) -> Option<DataShortcutEntry> {
        self.entries.remove(id)
    }

    /// Returns a shared reference to the [`DataShortcutEntry`] matching `id`, if registered.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&DataShortcutEntry> {
        self.entries.get(id)
    }

    /// Returns the number of registered shortcut entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when no shortcut entries are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Checks whether the registered shortcut `id` differs from `current_hash_hex`.
    ///
    /// Returns `None` if `id` is not in the manifest, `Some(true)` if the stored digest differs
    /// from `current_hash_hex` (case-insensitive), or `Some(false)` when up-to-date.
    #[must_use]
    pub fn is_stale(&self, id: &str, current_hash_hex: &str) -> Option<bool> {
        let entry = self.entries.get(id)?;
        Some(
            !entry
                .content_hash_hex
                .eq_ignore_ascii_case(current_hash_hex),
        )
    }

    /// Updates a registered shortcut's digest, revision, timestamp, and optional summary metrics.
    pub fn mark_synced(
        &mut self,
        id: &str,
        new_hash_hex: impl Into<String>,
        synced_unix_s: u64,
        summary_metrics: Option<BTreeMap<String, f64>>,
    ) -> Result<&DataShortcutEntry, CivilError> {
        let normalized_hash = new_hash_hex.into().to_ascii_lowercase();
        validate_sha256_hex(id, &normalized_hash)?;
        if let Some(metrics) = &summary_metrics {
            for (k, &v) in metrics {
                if k.trim().is_empty() || !v.is_finite() {
                    return Err(CivilError::InvalidShortcut(format!(
                        "shortcut '{id}' metric '{k}' must have non-empty key and finite value"
                    )));
                }
            }
        }
        let entry = self.entries.get_mut(id).ok_or_else(|| {
            CivilError::InvalidShortcut(format!("shortcut id '{id}' is not registered"))
        })?;
        entry.content_hash_hex = normalized_hash;
        entry.revision = entry.revision.saturating_add(1);
        entry.last_synced_unix_s = synced_unix_s;
        if let Some(metrics) = summary_metrics {
            entry.summary_metrics = metrics;
        }
        Ok(entry)
    }

    /// Serializes this manifest to deterministic compact JSON.
    pub fn to_json(&self) -> Result<String, CivilError> {
        self.validate()?;
        serde_json::to_string(self).map_err(|err| {
            CivilError::InvalidShortcut(format!("failed to serialize shortcut manifest: {err}"))
        })
    }

    /// Serializes this manifest to deterministic pretty-printed JSON.
    pub fn to_json_pretty(&self) -> Result<String, CivilError> {
        self.validate()?;
        serde_json::to_string_pretty(self).map_err(|err| {
            CivilError::InvalidShortcut(format!("failed to serialize shortcut manifest: {err}"))
        })
    }

    /// Deserializes and validates a [`DataShortcutManifest`] from JSON.
    pub fn from_json(json: &str) -> Result<Self, CivilError> {
        let mut manifest: Self = serde_json::from_str(json).map_err(|err| {
            CivilError::InvalidShortcut(format!("failed to parse shortcut manifest JSON: {err}"))
        })?;
        for entry in manifest.entries.values_mut() {
            entry.content_hash_hex = entry.content_hash_hex.to_ascii_lowercase();
        }
        manifest.validate()?;
        Ok(manifest)
    }

    /// Validates schema version and every entry in the manifest.
    pub fn validate(&self) -> Result<(), CivilError> {
        if self.schema_version == 0 {
            return Err(CivilError::InvalidShortcut(
                "manifest schema_version must be >= 1".to_owned(),
            ));
        }
        for (key, entry) in &self.entries {
            if key != &entry.id {
                return Err(CivilError::InvalidShortcut(format!(
                    "manifest key '{key}' does not match entry id '{}'",
                    entry.id
                )));
            }
            entry.validate()?;
        }
        Ok(())
    }
}

/// Computes the deterministic 64-character lowercase SHA-256 hex digest of `bytes`.
///
/// Uses [`aecr_pig::Sha256Hasher`] for zero-dependency RFC 6234 compatibility across the workspace.
#[must_use]
pub fn compute_payload_hash_hex(bytes: &[u8]) -> String {
    Sha256Hasher::digest(bytes).to_hex()
}

fn validate_sha256_hex(id: &str, hex: &str) -> Result<(), CivilError> {
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(CivilError::InvalidShortcut(format!(
            "shortcut entry '{id}' content_hash_hex must be a 64-character hexadecimal SHA-256 digest"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{
        DATA_SHORTCUT_SCHEMA_VERSION, DataShortcutEntry, DataShortcutKind, DataShortcutManifest,
        compute_payload_hash_hex,
    };
    use crate::error::CivilError;

    fn sample_entry(id: &str, kind: DataShortcutKind, payload: &[u8]) -> DataShortcutEntry {
        let mut metrics = BTreeMap::new();
        metrics.insert("length_m".to_owned(), 450.0);
        metrics.insert("cut_volume_m3".to_owned(), 1280.5);
        DataShortcutEntry {
            id: id.to_owned(),
            name: format!("Civil {id}"),
            kind,
            source_project_path: format!("projects/highway/{id}.json"),
            content_hash_hex: compute_payload_hash_hex(payload),
            revision: 1,
            crs_epsg: Some(32647),
            summary_metrics: metrics,
            last_synced_unix_s: 1_765_000_000,
        }
    }

    #[test]
    fn compute_payload_hash_hex_matches_rfc6234_sha256() {
        assert_eq!(
            compute_payload_hash_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            compute_payload_hash_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn manifest_register_upsert_remove_and_staleness_work() -> Result<(), CivilError> {
        let mut manifest = DataShortcutManifest::new("Highway-Phase-1");
        assert!(manifest.is_empty());
        assert_eq!(manifest.schema_version, DATA_SHORTCUT_SCHEMA_VERSION);

        let e_surf = sample_entry("eg-tin", DataShortcutKind::Surface, b"tin-v1");
        let e_align = sample_entry("cl-main", DataShortcutKind::Alignment, b"align-v1");
        manifest.register(e_surf.clone())?;
        manifest.register(e_align)?;
        assert_eq!(manifest.len(), 2);

        // Duplicate register must fail.
        assert!(matches!(
            manifest.register(e_surf.clone()),
            Err(CivilError::InvalidShortcut(_))
        ));

        // Staleness check against same vs modified hash.
        let h_v1 = compute_payload_hash_hex(b"tin-v1");
        let h_v2 = compute_payload_hash_hex(b"tin-v2");
        assert_eq!(manifest.is_stale("eg-tin", &h_v1), Some(false));
        assert_eq!(
            manifest.is_stale("eg-tin", &h_v1.to_ascii_uppercase()),
            Some(false)
        );
        assert_eq!(manifest.is_stale("eg-tin", &h_v2), Some(true));
        assert_eq!(manifest.is_stale("unknown-id", &h_v1), None);

        // Upsert replaces existing entry.
        let mut e_surf_v2 = e_surf;
        e_surf_v2.content_hash_hex = h_v2.clone();
        e_surf_v2.revision = 2;
        let prev = manifest.upsert(e_surf_v2)?;
        assert!(prev.is_some());
        assert_eq!(manifest.is_stale("eg-tin", &h_v2), Some(false));

        // mark_synced advances revision and updates hash.
        let h_v3 = compute_payload_hash_hex(b"tin-v3");
        let synced = manifest.mark_synced("eg-tin", &h_v3, 1_765_001_000, None)?;
        assert_eq!(synced.revision, 3);
        assert_eq!(synced.content_hash_hex, h_v3);

        // Remove returns the entry and clears it.
        let removed = manifest.remove("cl-main");
        assert!(removed.is_some());
        assert_eq!(manifest.len(), 1);
        assert!(manifest.get("cl-main").is_none());
        Ok(())
    }

    #[test]
    fn manifest_json_serialization_is_deterministic_and_roundtrips() -> Result<(), CivilError> {
        let mut m1 = DataShortcutManifest::new("Corridor-A");
        m1.register(sample_entry(
            "z-grading",
            DataShortcutKind::Grading,
            b"grading",
        ))?;
        m1.register(sample_entry(
            "a-corridor",
            DataShortcutKind::Corridor,
            b"corridor",
        ))?;
        m1.register(sample_entry(
            "m-pipes",
            DataShortcutKind::PipeNetwork,
            b"pipes",
        ))?;

        let mut m2 = DataShortcutManifest::new("Corridor-A");
        m2.register(sample_entry(
            "m-pipes",
            DataShortcutKind::PipeNetwork,
            b"pipes",
        ))?;
        m2.register(sample_entry(
            "a-corridor",
            DataShortcutKind::Corridor,
            b"corridor",
        ))?;
        m2.register(sample_entry(
            "z-grading",
            DataShortcutKind::Grading,
            b"grading",
        ))?;

        let json1 = m1.to_json_pretty()?;
        let json2 = m2.to_json_pretty()?;
        assert_eq!(json1, json2);

        let parsed = DataShortcutManifest::from_json(&json1)?;
        assert_eq!(parsed, m1);
        Ok(())
    }

    #[test]
    fn manifest_rejects_invalid_hashes_and_non_finite_metrics() {
        let mut manifest = DataShortcutManifest::new("Validation");
        let mut bad_hash = sample_entry("s1", DataShortcutKind::Surface, b"x");
        bad_hash.content_hash_hex = "not-a-sha256".to_owned();
        assert!(matches!(
            manifest.register(bad_hash),
            Err(CivilError::InvalidShortcut(_))
        ));

        let mut bad_metric = sample_entry("s2", DataShortcutKind::Surface, b"x");
        bad_metric
            .summary_metrics
            .insert("area".to_owned(), f64::NAN);
        assert!(matches!(
            manifest.register(bad_metric),
            Err(CivilError::InvalidShortcut(_))
        ));
    }
}
