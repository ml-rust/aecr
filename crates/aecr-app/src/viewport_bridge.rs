//! Bridge connecting reactive [`AppState`] to the `dioxus-native` custom 3D viewport widget.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use aecr_ai::SpatialDiffSession;
use aecr_pig::{CadrGeometryCache, NodeId, PigSnapshot, VerificationPipeline};
use aecr_view::{
    OrbitCamera, RenderMode, RendererConfig, SceneBuilder, SceneMesh, SectionBox, WgpuScenePipeline,
};
use anyrender::{AntiAliasing, Paint, PaintScene, RenderContext, Scene};
use blitz_dom::node::ComputedStyles;
use dioxus_native::Widget;
use kurbo::{Affine, Rect};
use numr::runtime::wgpu::{WgpuClient, WgpuDevice, WgpuRuntime};
use peniko::{Blob, Color, Fill, ImageAlphaType, ImageBrush, ImageData, ImageFormat};

use crate::state::AppState;

const VIEWPORT_CLEAR_RGBA: [f64; 4] = [0.063, 0.078, 0.098, 1.0];

/// Immutable frame snapshot synchronized from [`AppState`] into [`AecrViewportWidget`].
#[derive(Debug, Clone)]
pub struct ViewportSnapshot {
    /// Committed PIG snapshot at the active revision.
    pub snapshot: PigSnapshot,
    /// Evaluated B-Rep solid cache.
    pub cadr_cache: CadrGeometryCache,
    /// Active AI Spatial Diff Staging session.
    pub diff_session: SpatialDiffSession,
    /// Active 3-tier verification pipeline.
    pub verification: VerificationPipeline,
    /// Currently selected PIG node identifiers.
    pub selected: BTreeSet<NodeId>,
    /// Active Z-up orbit camera.
    pub camera: OrbitCamera,
    /// Active viewport shading/overlay mode.
    pub render_mode: RenderMode,
    /// Six-plane axis-aligned section box.
    pub section_box: SectionBox,
    /// Whether `section_box` clipping is enabled.
    pub section_enabled: bool,
    /// Monotonic revision counter driving lazy GPU scene rebuilds.
    pub scene_revision: u64,
}

impl ViewportSnapshot {
    /// Captures a [`ViewportSnapshot`] from `state`.
    pub fn from_state(state: &AppState) -> Self {
        Self {
            snapshot: state.bus.snapshot(),
            cadr_cache: state.cadr_cache.clone(),
            diff_session: state.diff_session.clone(),
            verification: state.verification.clone(),
            selected: state.selected.clone(),
            camera: state.camera,
            render_mode: state.render_mode,
            section_box: state.section_box,
            section_enabled: state.section_enabled,
            scene_revision: state.scene_revision,
        }
    }
}

/// Thread-safe shared state between Dioxus reactive components and [`AecrViewportWidget`].
#[derive(Debug)]
pub struct ViewportBridgeState {
    /// Latest synchronized [`ViewportSnapshot`].
    pub latest: ViewportSnapshot,
    /// Last painted physical pixel dimensions `(width, height)` reported by Blitz layout.
    pub last_size: (u32, u32),
    /// Whether a redraw is pending for the next paint cycle.
    pub dirty: bool,
}

/// Shared handle to [`ViewportBridgeState`].
pub type SharedViewportBridge = Arc<Mutex<ViewportBridgeState>>;

/// Creates a [`SharedViewportBridge`] initialized from `state`.
pub fn new_shared_bridge(state: &AppState) -> SharedViewportBridge {
    Arc::new(Mutex::new(ViewportBridgeState {
        latest: ViewportSnapshot::from_state(state),
        last_size: state.viewport_size,
        dirty: true,
    }))
}

/// Updates `bridge` with the latest [`ViewportSnapshot`] from `state`.
pub fn sync_bridge(bridge: &SharedViewportBridge, state: &AppState) {
    if let Ok(mut guard) = bridge.lock()
        && guard.latest.scene_revision != state.scene_revision
    {
        guard.latest = ViewportSnapshot::from_state(state);
        guard.dirty = true;
    }
}

/// Reads the last painted viewport dimensions from `bridge`.
pub fn bridge_size(bridge: &SharedViewportBridge) -> Option<(u32, u32)> {
    bridge.lock().ok().map(|guard| guard.last_size)
}

struct GpuViewportResources {
    device: WgpuDevice,
    pipeline: WgpuScenePipeline,
    scene: Option<SceneMesh<WgpuRuntime>>,
    uploaded_revision: u64,
}

/// Custom `dioxus-native` [`Widget`] rendering `aecr-view::WgpuScenePipeline` into the workbench.
pub struct AecrViewportWidget {
    bridge: SharedViewportBridge,
    gpu: Option<GpuViewportResources>,
    gpu_init_attempted: bool,
    last_frame_revision: u64,
    last_frame_size: (u32, u32),
    cached_blob: Option<Blob<u8>>,
}

impl AecrViewportWidget {
    /// Creates an [`AecrViewportWidget`] bound to `bridge`.
    pub fn new(bridge: SharedViewportBridge) -> Self {
        Self {
            bridge,
            gpu: None,
            gpu_init_attempted: false,
            last_frame_revision: 0,
            last_frame_size: (0, 0),
            cached_blob: None,
        }
    }

    fn ensure_gpu(&mut self) {
        if self.gpu_init_attempted {
            return;
        }
        self.gpu_init_attempted = true;

        let device = WgpuDevice::new(0);
        let Ok(client) = WgpuClient::new(device.clone()) else {
            return;
        };
        let pipeline =
            WgpuScenePipeline::new(&client, viewport_renderer_config(RenderMode::PbrLite));
        self.gpu = Some(GpuViewportResources {
            device,
            pipeline,
            scene: None,
            uploaded_revision: 0,
        });
    }

    fn render_gpu_frame(
        &mut self,
        snap: &ViewportSnapshot,
        width: u32,
        height: u32,
    ) -> Option<Blob<u8>> {
        self.ensure_gpu();
        let gpu = self.gpu.as_mut()?;

        let needs_redraw = self.cached_blob.is_none()
            || self.last_frame_revision != snap.scene_revision
            || self.last_frame_size != (width, height);

        if !needs_redraw {
            return self.cached_blob.clone();
        }

        if gpu.uploaded_revision != snap.scene_revision || gpu.scene.is_none() {
            let built = SceneBuilder::new(&snap.snapshot, &snap.cadr_cache)
                .with_diff_session(&snap.diff_session)
                .with_verification(&snap.verification)
                .with_selected(&snap.selected)
                .build::<WgpuRuntime>(&gpu.device);
            match built {
                Ok(mesh) => {
                    gpu.scene = Some(mesh);
                    gpu.uploaded_revision = snap.scene_revision;
                }
                Err(_) => return None,
            }
        }

        if gpu.pipeline.config().mode != snap.render_mode {
            gpu.pipeline
                .set_config(viewport_renderer_config(snap.render_mode))
                .ok()?;
        }

        let scene = gpu.scene.as_ref()?;
        let section = snap.section_enabled.then_some(&snap.section_box);
        let rgba = gpu
            .pipeline
            .render_to_rgba8(scene, &snap.camera, section, width, height)
            .ok()?;

        let blob = Blob::from(rgba);
        self.cached_blob = Some(blob.clone());
        self.last_frame_revision = snap.scene_revision;
        self.last_frame_size = (width, height);
        Some(blob)
    }
}

impl Widget for AecrViewportWidget {
    fn destroy_surfaces(&mut self) {
        self.cached_blob = None;
    }

    fn requires_redraw(&self) -> bool {
        self.bridge.lock().ok().is_some_and(|guard| {
            guard.dirty || guard.latest.scene_revision != self.last_frame_revision
        })
    }

    fn paint(
        &mut self,
        _render_ctx: &mut dyn RenderContext,
        _styles: &ComputedStyles,
        width: u32,
        height: u32,
        _scale: f64,
    ) -> Scene {
        let mut out = Scene::new();
        if width == 0 || height == 0 {
            return out;
        }

        let snap = match self.bridge.lock() {
            Ok(mut guard) => {
                guard.last_size = (width, height);
                guard.dirty = false;
                guard.latest.clone()
            }
            Err(_) => return out,
        };

        let bounds = Rect::new(0.0, 0.0, f64::from(width), f64::from(height));
        if let Some(data) = self.render_gpu_frame(&snap, width, height) {
            let image = ImageData {
                data,
                format: ImageFormat::Rgba8,
                alpha_type: ImageAlphaType::Alpha,
                width,
                height,
            };
            let brush = ImageBrush::new(image);
            out.fill(
                Fill::NonZero,
                Affine::IDENTITY,
                Paint::Image(brush.as_ref()),
                None,
                &bounds,
                AntiAliasing::Disabled,
            );
        } else {
            let fallback_bg = Color::from_rgba8(16, 20, 25, 255);
            out.fill(
                Fill::NonZero,
                Affine::IDENTITY,
                Paint::Solid(fallback_bg),
                None,
                &bounds,
                AntiAliasing::Disabled,
            );
        }
        out
    }
}

fn viewport_renderer_config(mode: RenderMode) -> RendererConfig {
    RendererConfig {
        mode,
        clear_color: VIEWPORT_CLEAR_RGBA,
        color_format: wgpu::TextureFormat::Rgba8Unorm,
        ..RendererConfig::default()
    }
}
