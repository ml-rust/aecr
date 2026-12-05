//! Configuration and summary report types for IFC4.3 ADD2 export and import.

use aecr_pig::ActorId;
use ifcr::schema::IfcLengthUnit;

use super::error::AecrIfcError;

/// Configuration options for exporting a [`aecr_pig::PigSnapshot`] to IFC4.3 ADD2 STEP Part 21.
#[derive(Debug, Clone, PartialEq)]
pub struct IfcExportConfig {
    /// Name of the root `IfcProject` entity.
    pub project_name: String,
    /// Name of the root `IfcSite` spatial container.
    pub site_name: String,
    /// Name of the primary `IfcBuilding` spatial container.
    pub building_name: String,
    /// Author string written into STEP `FILE_NAME`.
    pub author: String,
    /// Organization string written into STEP `FILE_NAME`.
    pub organization: String,
    /// Target SI length unit for coordinates and geometric dimensions.
    pub length_unit: IfcLengthUnit,
    /// Optional world-space origin shift `[dx, dy, dz]` in meters subtracted on export.
    pub origin_shift_m: Option<[f64; 3]>,
    /// Whether to attach `Pset_AecrPig` property sets preserving lossless PIG metadata.
    pub embed_pig_pset: bool,
}

impl Default for IfcExportConfig {
    fn default() -> Self {
        Self {
            project_name: "AECR Project".to_owned(),
            site_name: "Default Site".to_owned(),
            building_name: "Default Building".to_owned(),
            author: "aecr".to_owned(),
            organization: "ml-rust".to_owned(),
            length_unit: IfcLengthUnit::Metre,
            origin_shift_m: None,
            embed_pig_pset: true,
        }
    }
}

impl IfcExportConfig {
    /// Validates export config values and returns `(origin_shift_m, meters_to_unit_scale)`.
    pub(crate) fn validated_transform(&self) -> Result<([f64; 3], f64), AecrIfcError> {
        let shift = self.origin_shift_m.unwrap_or([0.0; 3]);
        if !shift.iter().all(|v| v.is_finite()) {
            return Err(AecrIfcError::InvalidModel(
                "origin_shift_m components must be finite".to_owned(),
            ));
        }
        let scale = meters_to_unit_scale(self.length_unit);
        Ok((shift, scale))
    }
}

/// Configuration options for importing an IFC4 / IFC4.3 ADD2 STEP file into PIG.
#[derive(Debug, Clone, PartialEq)]
pub struct IfcImportConfig {
    /// Actor recorded on the atomic [`aecr_pig::CommandBus`] import transaction.
    pub actor: ActorId,
    /// Elevation matching tolerance in meters when associating elements with storey levels.
    pub elevation_tolerance_m: f64,
}

impl Default for IfcImportConfig {
    fn default() -> Self {
        Self {
            actor: ActorId::new("ifc-import"),
            elevation_tolerance_m: 1e-3,
        }
    }
}

impl IfcImportConfig {
    /// Validates that import tolerances are finite and non-negative.
    pub(crate) fn validate(&self) -> Result<(), AecrIfcError> {
        if !self.elevation_tolerance_m.is_finite() || self.elevation_tolerance_m < 0.0 {
            return Err(AecrIfcError::InvalidModel(format!(
                "elevation_tolerance_m must be finite and non-negative, got {}",
                self.elevation_tolerance_m
            )));
        }
        Ok(())
    }
}

/// Summary counts and non-fatal diagnostics produced by an IFC import pass.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IfcImportReport {
    /// Number of imported `IfcBuildingStorey` levels (`NodePayload::Level`).
    pub storeys: usize,
    /// Number of imported `IfcSpace` room volumes (`NodeKind::Space`).
    pub spaces: usize,
    /// Number of imported `IfcWall` / `IfcWallStandardCase` elements.
    pub walls: usize,
    /// Number of imported `IfcOpeningElement` voids.
    pub openings: usize,
    /// Number of imported `IfcDoor` elements.
    pub doors: usize,
    /// Number of imported `IfcWindow` elements.
    pub windows: usize,
    /// Number of imported `IfcSlab` elements.
    pub slabs: usize,
    /// Number of imported `IfcStair` elements.
    pub stairs: usize,
    /// Number of imported `IfcRoof` elements.
    pub roofs: usize,
    /// Number of imported `IfcBeam` elements.
    pub beams: usize,
    /// Number of imported `IfcColumn` elements.
    pub columns: usize,
    /// Number of imported `IfcAlignment` civil corridors.
    pub alignments: usize,
    /// Number of imported `IfcGeographicElement` terrain TIN surfaces.
    pub terrains: usize,
    /// Number of imported generic `BoxSolid` / `CylinderSolid` proxy elements.
    pub generic_solids: usize,
    /// Non-fatal warnings encountered during import.
    pub warnings: Vec<String>,
}

/// Returns the multiplicative factor converting meters into `unit`.
pub(crate) const fn meters_to_unit_scale(unit: IfcLengthUnit) -> f64 {
    match unit {
        IfcLengthUnit::Metre => 1.0,
        IfcLengthUnit::Millimetre => 1000.0,
        IfcLengthUnit::Centimetre => 100.0,
        IfcLengthUnit::Decimetre => 10.0,
        IfcLengthUnit::Kilometre => 0.001,
    }
}
