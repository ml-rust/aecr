//! Error types for live 2D drawing sheet generation, hatching, dimensioning, and export.

use thiserror::Error;

/// Errors returned during 2D sheet projection, hatching, dimensioning, and vector export.
#[derive(Debug, Error)]
pub enum DrawError {
    /// Underlying `cadr::hlr` hidden-line removal or section-slicing error.
    #[error("HLR projection error: {0}")]
    Hlr(#[from] cadr::hlr::HlrError),

    /// Underlying `aecr-pig` parametric intent graph error.
    #[error("parametric intent graph error: {0}")]
    Pig(#[from] aecr_pig::PigError),

    /// Underlying `aecr-arch` parametric building element error.
    #[error("architectural element error: {0}")]
    Arch(#[from] aecr_arch::ArchError),

    /// Drawing scale denominator is non-finite or non-positive.
    #[error("invalid drawing scale denominator 1:{0}; expected finite value > 0")]
    InvalidScale(f64),

    /// Sheet dimensions, origin, viewport configuration, or title block metadata is invalid.
    #[error("invalid drawing sheet configuration: {0}")]
    InvalidSheet(String),

    /// Sheet or viewport produced no geometric primitives or viewports to render.
    #[error("drawing sheet contains no geometry to render")]
    EmptyDrawing,

    /// Invalid dimension chain, spacing, or geometric annotation parameter.
    #[error("invalid dimension or hatch parameter: {0}")]
    InvalidDimension(String),

    /// Error encountered while encoding SVG, PDF 1.4, or DXF output.
    #[error("sheet export error: {0}")]
    Export(String),
}

#[cfg(test)]
mod tests {
    use aecr_arch::ArchError;
    use aecr_pig::{NodeId, PigError};
    use cadr::hlr::HlrError;

    use super::DrawError;

    #[test]
    fn error_variants_construct_and_format() {
        let hlr_err: DrawError = HlrError::InvalidCamera("bad target".to_owned()).into();
        assert!(matches!(hlr_err, DrawError::Hlr(_)));
        assert!(hlr_err.to_string().contains("bad target"));

        let pig_err: DrawError = PigError::NodeNotFound(NodeId(7)).into();
        assert!(matches!(pig_err, DrawError::Pig(_)));
        assert!(pig_err.to_string().contains("7"));

        let arch_err: DrawError = ArchError::InvalidDimensions("bad wall".to_owned()).into();
        assert!(matches!(arch_err, DrawError::Arch(_)));
        assert!(arch_err.to_string().contains("bad wall"));

        let scale_err = DrawError::InvalidScale(-50.0);
        assert!(scale_err.to_string().contains("-50"));

        let sheet_err = DrawError::InvalidSheet("zero width".to_owned());
        assert!(sheet_err.to_string().contains("zero width"));

        let empty_err = DrawError::EmptyDrawing;
        assert!(empty_err.to_string().contains("no geometry"));

        let dim_err = DrawError::InvalidDimension("fewer than 2 ticks".to_owned());
        assert!(dim_err.to_string().contains("fewer than 2 ticks"));

        let exp_err = DrawError::Export("non-finite coordinate".to_owned());
        assert!(exp_err.to_string().contains("non-finite coordinate"));
    }
}
