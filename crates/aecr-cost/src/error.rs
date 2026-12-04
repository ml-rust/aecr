//! Error types for quantity takeoff, rate pack, BOQ compilation, and export operations.

use thiserror::Error;

use crate::units::MeasureUnit;

/// Errors returned during quantity takeoff, rate lookup, BOQ compilation, and export.
#[derive(Debug, Error)]
pub enum CostError {
    /// Rate code does not exist in the active rate book.
    #[error("unknown rate code '{code}'")]
    UnknownRateCode {
        /// Unrecognized rate code string.
        code: String,
    },

    /// Takeoff measurement unit conflicts with the rate book entry unit.
    #[error("unit mismatch for rate '{code}': expected {expected}, got {actual}")]
    UnitMismatch {
        /// Rate code being priced.
        code: String,
        /// Unit required by the rate book item.
        expected: MeasureUnit,
        /// Unit produced by element measurement.
        actual: MeasureUnit,
    },

    /// Element geometry, dimensions, configuration, or quantities are invalid or non-finite.
    #[error("invalid geometry for '{element_id}': {reason}")]
    InvalidGeometry {
        /// Identifier of the offending element or parameter.
        element_id: String,
        /// Diagnostic explanation of the geometry or measurement constraint violation.
        reason: String,
    },

    /// Rate pack payload failed schema, citation, currency, or region-factor validation.
    #[error("invalid rate pack: {reason}")]
    InvalidRatePack {
        /// Diagnostic explanation of the rate pack error.
        reason: String,
    },

    /// BOQ export formatting or validation failed.
    #[error("export error: {reason}")]
    ExportError {
        /// Diagnostic explanation of the export error.
        reason: String,
    },

    /// Underlying `serde_json` parsing or serialization error.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

#[cfg(test)]
mod tests {
    use super::CostError;
    use crate::units::MeasureUnit;

    #[test]
    fn error_variants_format_cleanly() {
        let unknown = CostError::UnknownRateCode {
            code: "ISO-MISSING".to_owned(),
        };
        assert!(unknown.to_string().contains("ISO-MISSING"));

        let mismatch = CostError::UnitMismatch {
            code: "ISO-CONC-C25".to_owned(),
            expected: MeasureUnit::M3,
            actual: MeasureUnit::M2,
        };
        assert!(mismatch.to_string().contains("m3"));
        assert!(mismatch.to_string().contains("m2"));

        let geom = CostError::InvalidGeometry {
            element_id: "wall-1".to_owned(),
            reason: "non-positive length".to_owned(),
        };
        assert!(geom.to_string().contains("wall-1"));

        let pack = CostError::InvalidRatePack {
            reason: "missing region factor".to_owned(),
        };
        assert!(pack.to_string().contains("missing region factor"));

        let export = CostError::ExportError {
            reason: "non-finite quantity".to_owned(),
        };
        assert!(export.to_string().contains("non-finite quantity"));
    }
}
