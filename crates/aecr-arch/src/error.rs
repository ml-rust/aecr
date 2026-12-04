//! Error types for parametric architectural primitives, B-Rep builders, and code/cost bridges.

use thiserror::Error;

/// Errors returned by architectural geometry construction, validation, and statutory/cost bridges.
#[derive(Debug, Error)]
pub enum ArchError {
    /// Underlying CAD B-Rep modeling, topology, or Boolean error.
    #[error("CAD B-Rep error: {0}")]
    Brep(#[from] cadr::brep::BrepError),

    /// Exact geometric predicate or rational arithmetic error.
    #[error("exact predicate error: {0}")]
    Predicate(#[from] cadr::predicates::PredicateError),

    /// Parametric Intent Graph (PIG) node, datum, or serialization error.
    #[error("PIG graph error: {0}")]
    Pig(#[from] aecr_pig::PigError),

    /// Statutory code compliance rule pack or evaluation error.
    #[error("statutory code error: {0}")]
    Code(#[from] aecr_codes::CodeError),

    /// Building quantity takeoff or rate book error.
    #[error("cost takeoff error: {0}")]
    Cost(#[from] aecr_cost::CostError),

    /// JSON serialization or deserialization error.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// Invalid or non-finite element dimensions or polygon geometry.
    #[error("invalid dimensions: {0}")]
    InvalidDimensions(String),

    /// Hosted opening extends outside its host wall span or height bounds.
    #[error("opening '{opening_id}' is out of bounds for wall '{wall_id}'")]
    OpeningOutOfWallBounds {
        /// Identifier of the out-of-bounds opening.
        opening_id: String,
        /// Identifier of the host wall.
        wall_id: String,
    },

    /// Two hosted openings overlap within the same host wall elevation.
    #[error("openings '{a}' and '{b}' overlap in host wall")]
    OverlappingOpenings {
        /// First overlapping opening identifier.
        a: String,
        /// Second overlapping opening identifier.
        b: String,
    },

    /// Wall layer assembly is empty or contains invalid layer thickness values.
    #[error("invalid wall layer assembly: {0}")]
    InvalidLayerAssembly(String),

    /// Stair flight or landing geometry parameters are invalid or non-finite.
    #[error("invalid stair geometry: {0}")]
    InvalidStairGeometry(String),

    /// Roof footprint, pitch, or thickness parameters are invalid or non-finite.
    #[error("invalid roof geometry: {0}")]
    InvalidRoofGeometry(String),

    /// Semantic datum anchor cannot be resolved against the active PIG graph.
    #[error("unresolved datum anchor: {0}")]
    UnresolvedDatum(String),
}

#[cfg(test)]
mod tests {
    use cadr::predicates::PredicateError;

    use super::ArchError;

    #[test]
    fn error_variants_convert_and_format() {
        let pred: ArchError = PredicateError::DivisionByZero.into();
        assert!(matches!(
            pred,
            ArchError::Predicate(PredicateError::DivisionByZero)
        ));

        let bounds = ArchError::OpeningOutOfWallBounds {
            opening_id: "W-01".to_owned(),
            wall_id: "WALL-A".to_owned(),
        };
        assert!(bounds.to_string().contains("W-01"));
        assert!(bounds.to_string().contains("WALL-A"));

        let overlap = ArchError::OverlappingOpenings {
            a: "D-01".to_owned(),
            b: "W-02".to_owned(),
        };
        assert!(overlap.to_string().contains("D-01"));
        assert!(overlap.to_string().contains("W-02"));
    }
}
