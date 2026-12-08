//! Error types for terrain TIN, alignments, earthworks, and stormwater detention evaluation.

use thiserror::Error;

/// Errors returned by civil engineering geometry, earthworks, alignment, and stormwater operations.
#[derive(Debug, Error)]
pub enum CivilError {
    /// Survey points, TIN mesh, DEM grid, or grading pad specification is invalid.
    #[error("invalid terrain: {0}")]
    InvalidTerrain(String),

    /// Horizontal or vertical alignment elements are invalid, discontinuous, or out of range.
    #[error("invalid alignment: {0}")]
    InvalidAlignment(String),

    /// IDF curve, catchment, detention pond, or storm duration specification is invalid.
    #[error("invalid stormwater specification: {0}")]
    InvalidStormwater(String),

    /// Corridor assembly, superelevation schedule, or stationing specification is invalid.
    #[error("invalid corridor specification: {0}")]
    InvalidCorridor(String),

    /// Feature line geometry, grading target, or cut-fill balance specification is invalid.
    #[error("invalid grading specification: {0}")]
    InvalidGrading(String),

    /// Gravity pipe network topology, pipe parameters, or hydraulic check rules are invalid.
    #[error("invalid pipe network: {0}")]
    InvalidPipeNetwork(String),

    /// Sanitary sewerage design code, network, inflow, or pumping station specification is invalid.
    #[error("invalid sewerage specification: {0}")]
    InvalidSewerage(String),

    /// Civil data shortcut entry, manifest, or JSON serialization is invalid.
    #[error("invalid data shortcut: {0}")]
    InvalidShortcut(String),

    /// LandXML 1.2 document syntax, surface topology, or alignment geometry is invalid.
    #[error("invalid LandXML: {0}")]
    InvalidLandXml(String),

    /// LAS 1.2/1.4 binary header, point record, or filter specification is invalid.
    #[error("invalid LAS point cloud: {0}")]
    InvalidLas(String),

    /// ASTM E57 binary header, CRC page, XML metadata, or point packet is invalid.
    #[error("invalid E57 point cloud: {0}")]
    InvalidE57(String),

    /// Underlying `hydr` hydrology or hydraulic routing error.
    #[error("hydraulics engine error: {0}")]
    Hydr(String),

    /// Underlying `solvr` spatial or numerical solver error.
    #[error("spatial solver error: {0}")]
    Solvr(String),

    /// Underlying `numr` tensor creation or host transfer error.
    #[error("tensor runtime error: {0}")]
    Numr(#[from] numr::error::Error),

    /// Underlying `aecr-cost` takeoff or measurement rule error.
    #[error("cost takeoff error: {0}")]
    Cost(#[from] aecr_cost::CostError),
}

#[cfg(test)]
mod tests {
    use super::CivilError;
    use aecr_cost::CostError;

    #[test]
    fn error_variants_format_and_convert() {
        let terrain = CivilError::InvalidTerrain("degenerate triangle".to_owned());
        assert!(terrain.to_string().contains("degenerate triangle"));

        let align = CivilError::InvalidAlignment("negative length".to_owned());
        assert!(align.to_string().contains("negative length"));

        let storm = CivilError::InvalidStormwater("non-positive duration".to_owned());
        assert!(storm.to_string().contains("non-positive duration"));

        let hydr = CivilError::Hydr("pool overflow".to_owned());
        assert!(hydr.to_string().contains("pool overflow"));

        let solvr = CivilError::Solvr("collinear points".to_owned());
        assert!(solvr.to_string().contains("collinear points"));

        let cost: CivilError = CostError::UnknownRateCode {
            code: "ISO-CIV-E-CUT".to_owned(),
        }
        .into();
        assert!(matches!(cost, CivilError::Cost(_)));
    }
}
