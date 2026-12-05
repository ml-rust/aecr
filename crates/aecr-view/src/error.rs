//! Error types for 3D/2D viewport camera, sectioning, scene extraction, picking, and rendering.

use thiserror::Error;

/// Errors returned by `aecr-view` viewport, scene building, picking, and rendering operations.
#[derive(Debug, Error)]
pub enum ViewError {
    /// Camera parameters, angles, clip planes, or projection values are invalid.
    #[error("invalid camera: {0}")]
    InvalidCamera(String),

    /// Section box bounds, face index, or plane offsets are invalid.
    #[error("invalid section box: {0}")]
    InvalidSection(String),

    /// Scene tensor shapes, dtypes, layout contiguity, or element indices are invalid.
    #[error("invalid scene mesh: {0}")]
    InvalidScene(String),

    /// Viewport pixel dimensions are zero or overflow buffer stride limits.
    #[error("invalid viewport dimensions {width}x{height}")]
    InvalidViewport {
        /// Viewport width in pixels.
        width: u32,
        /// Viewport height in pixels.
        height: u32,
    },

    /// WebGPU adapter, device, surface, pipeline, or readback error.
    #[error("wgpu error: {0}")]
    Wgpu(String),

    /// Underlying Parametric Intent Graph or placement error.
    #[error("PIG error: {0}")]
    Pig(#[from] aecr_pig::PigError),

    /// Underlying AI staging or spatial diff error.
    #[error("AI diff error: {0}")]
    Ai(#[from] aecr_ai::AiError),

    /// Underlying CAD hidden-line removal, projection, or tessellation error.
    #[error("CAD HLR error: {0}")]
    CadrHlr(#[from] cadr::hlr::HlrError),

    /// Underlying CAD B-Rep modeling error.
    #[error("CAD B-Rep error: {0}")]
    CadrBrep(#[from] cadr::brep::BrepError),

    /// Underlying IFC geometry or mesh buffer error.
    #[error("IFC geometry error: {0}")]
    IfcrGeom(#[from] ifcr::geom::GeomError),

    /// Underlying `numr` tensor runtime or transfer error.
    #[error("tensor runtime error: {0}")]
    Numr(#[from] numr::error::Error),
}

#[cfg(test)]
mod tests {
    use super::ViewError;

    #[test]
    fn error_variants_format_cleanly() {
        let cam = ViewError::InvalidCamera("bad fov".to_owned());
        assert!(cam.to_string().contains("bad fov"));

        let sec = ViewError::InvalidSection("min > max".to_owned());
        assert!(sec.to_string().contains("min > max"));

        let scene = ViewError::InvalidScene("non-contiguous tensor".to_owned());
        assert!(scene.to_string().contains("non-contiguous tensor"));

        let vp = ViewError::InvalidViewport {
            width: 0,
            height: 480,
        };
        assert!(vp.to_string().contains("0x480"));

        let gpu = ViewError::Wgpu("no adapter".to_owned());
        assert!(gpu.to_string().contains("no adapter"));
    }
}
