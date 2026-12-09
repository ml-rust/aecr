//! Native and WASM `wgpu` 3D/2D BIM viewport reading `numr` GPU buffers via programmable vertex pulling.

pub mod camera;
pub mod error;
pub mod lighting;
mod math;
pub mod path;
pub mod picking;
#[cfg(feature = "wgpu")]
pub mod renderer;
pub mod scene;
pub mod section;

pub use camera::{OrbitCamera, ProjectionMode, Ray3};
pub use error::ViewError;
pub use lighting::{
    LightingConfig, MaterialPbr, ShadowMapConfig, SsaoConfig, aces_tonemap,
    compute_directional_light_matrix, evaluate_architectural_shading,
    evaluate_architectural_shading_with_passes, evaluate_pbr_shading,
    evaluate_pbr_shading_with_passes, evaluate_pcf3x3_shadow, evaluate_ssao_factor,
};
pub use path::{CameraKeyframe, CameraPath, CameraSample};
pub use picking::{
    Blas, ClosestSurfaceHit, LocalTriangle, MeshProto, MeshProtoId, PickHit, SceneBvh,
    SceneTriangle, Tlas, TlasInstance, TwoLevelBvh,
};
#[cfg(feature = "wgpu")]
pub use renderer::{
    FrameUniforms, RenderMode, RenderTarget, RendererConfig, ViewSurface, WgpuScenePipeline,
    create_depth_texture,
};
pub use scene::{
    INSTANCE_FLAG_HIDDEN, OverlayState, SceneBuilder, SceneBuilderWithMesh, SceneMesh,
    VisibilityMode, is_hidden_flag,
};
pub use section::{
    FACE_MAX_X, FACE_MAX_Y, FACE_MAX_Z, FACE_MIN_X, FACE_MIN_Y, FACE_MIN_Z, SectionBox,
};
