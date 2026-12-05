//! Bridge connecting reactive [`AppState`] to the `dioxus-native` custom 3D viewport widget,
//! with a hardware `wgpu` backend and a depth-buffered pure-Rust CPU BIM rasterizer fallback.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use aecr_ai::SpatialDiffSession;
use aecr_pig::{CadrGeometryCache, NodeId, NodePayload, PigSnapshot, VerificationPipeline};
use aecr_view::{
    OrbitCamera, OverlayState, RenderMode, RendererConfig, SceneBuilder, SceneMesh, SectionBox,
    WgpuScenePipeline,
};
use anyrender::{AntiAliasing, Paint, PaintScene, RenderContext, Scene};
use blitz_dom::node::ComputedStyles;
use dioxus_native::Widget;
use kurbo::{Affine, Rect};
use numr::runtime::cpu::{CpuDevice, CpuRuntime};
use numr::runtime::wgpu::{WgpuClient, WgpuDevice, WgpuRuntime};
use peniko::{Blob, Color, Fill, ImageAlphaType, ImageBrush, ImageData, ImageFormat};

use crate::state::{AppState, ThemeMode};

const DARK_CLEAR_RGBA_U8: [u8; 4] = [13, 17, 23, 255];
const LIGHT_CLEAR_RGBA_U8: [u8; 4] = [241, 245, 249, 255];

const DARK_CLEAR_RGBA_F64: [f64; 4] = [13.0 / 255.0, 17.0 / 255.0, 23.0 / 255.0, 1.0];
const LIGHT_CLEAR_RGBA_F64: [f64; 4] = [241.0 / 255.0, 245.0 / 255.0, 249.0 / 255.0, 1.0];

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
    /// Active UI color theme driving viewport backdrop and grid palette.
    pub theme: ThemeMode,
    /// Monotonic revision counter driving lazy scene rebuilds.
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
            theme: state.theme,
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
        && (guard.latest.scene_revision != state.scene_revision
            || guard.latest.theme != state.theme)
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

/// Custom `dioxus-native` [`Widget`] rendering `aecr-view::WgpuScenePipeline` into the workbench,
/// with an automatic depth-buffered CPU software rasterizer fallback when no GPU adapter exists.
pub struct AecrViewportWidget {
    bridge: SharedViewportBridge,
    gpu: Option<GpuViewportResources>,
    gpu_init_attempted: bool,
    last_frame_revision: u64,
    last_frame_size: (u32, u32),
    last_frame_theme: ThemeMode,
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
            last_frame_theme: ThemeMode::Dark,
            cached_blob: None,
        }
    }

    fn ensure_gpu(&mut self, theme: ThemeMode) {
        if self.gpu_init_attempted {
            return;
        }
        self.gpu_init_attempted = true;

        let device = WgpuDevice::new(0);
        let Ok(client) = WgpuClient::new(device.clone()) else {
            return;
        };
        let pipeline = WgpuScenePipeline::new(
            &client,
            viewport_renderer_config(RenderMode::PbrLite, theme),
        );
        self.gpu = Some(GpuViewportResources {
            device,
            pipeline,
            scene: None,
            uploaded_revision: 0,
        });
    }

    fn is_cache_valid(&self, snap: &ViewportSnapshot, width: u32, height: u32) -> bool {
        self.cached_blob.is_some()
            && self.last_frame_revision == snap.scene_revision
            && self.last_frame_size == (width, height)
            && self.last_frame_theme == snap.theme
    }

    fn store_cached_frame(
        &mut self,
        snap: &ViewportSnapshot,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    ) -> Blob<u8> {
        let blob = Blob::from(rgba);
        self.cached_blob = Some(blob.clone());
        self.last_frame_revision = snap.scene_revision;
        self.last_frame_size = (width, height);
        self.last_frame_theme = snap.theme;
        blob
    }

    fn render_gpu_frame(
        &mut self,
        snap: &ViewportSnapshot,
        width: u32,
        height: u32,
    ) -> Option<Blob<u8>> {
        self.ensure_gpu(snap.theme);
        self.gpu.as_ref()?;
        if self.is_cache_valid(snap, width, height) {
            return self.cached_blob.clone();
        }

        let gpu = self.gpu.as_mut()?;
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

        let desired_cfg = viewport_renderer_config(snap.render_mode, snap.theme);
        if gpu.pipeline.config().mode != desired_cfg.mode
            || gpu.pipeline.config().clear_color != desired_cfg.clear_color
        {
            gpu.pipeline.set_config(desired_cfg).ok()?;
        }

        let scene = gpu.scene.as_ref()?;
        let section = snap.section_enabled.then_some(&snap.section_box);
        let rgba = gpu
            .pipeline
            .render_to_rgba8(scene, &snap.camera, section, width, height)
            .ok()?;

        Some(self.store_cached_frame(snap, width, height, rgba))
    }

    /// Renders `snap` via the pure-Rust depth-buffered CPU BIM rasterizer and caches the result
    /// keyed on `(scene_revision, width, height, theme)`.
    pub fn render_cpu_frame(
        &mut self,
        snap: &ViewportSnapshot,
        width: u32,
        height: u32,
    ) -> Option<Blob<u8>> {
        if width == 0 || height == 0 {
            return None;
        }
        if self.is_cache_valid(snap, width, height) {
            return self.cached_blob.clone();
        }
        let rgba = render_cpu_rgba8(snap, width, height)?;
        Some(self.store_cached_frame(snap, width, height, rgba))
    }
}

impl Widget for AecrViewportWidget {
    fn destroy_surfaces(&mut self) {
        self.cached_blob = None;
    }

    fn requires_redraw(&self) -> bool {
        self.bridge.lock().ok().is_some_and(|guard| {
            guard.dirty
                || guard.latest.scene_revision != self.last_frame_revision
                || guard.latest.theme != self.last_frame_theme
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
        let frame_blob = self
            .render_cpu_frame(&snap, width, height)
            .or_else(|| self.render_gpu_frame(&snap, width, height));

        if let Some(data) = frame_blob {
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
            let bg = match snap.theme {
                ThemeMode::Dark => DARK_CLEAR_RGBA_U8,
                ThemeMode::Light => LIGHT_CLEAR_RGBA_U8,
            };
            out.fill(
                Fill::NonZero,
                Affine::IDENTITY,
                Paint::Solid(Color::from_rgba8(bg[0], bg[1], bg[2], bg[3])),
                None,
                &bounds,
                AntiAliasing::Disabled,
            );
        }
        out
    }
}

fn viewport_renderer_config(mode: RenderMode, theme: ThemeMode) -> RendererConfig {
    let clear_color = match theme {
        ThemeMode::Dark => DARK_CLEAR_RGBA_F64,
        ThemeMode::Light => LIGHT_CLEAR_RGBA_F64,
    };
    RendererConfig {
        mode,
        clear_color,
        color_format: wgpu::TextureFormat::Rgba8Unorm,
        ..RendererConfig::default()
    }
}

/// Renders `snap` into an `RGBA8` pixel buffer of dimensions `width x height` using a pure-Rust
/// depth-buffered 3D software rasterizer matching the `aecr.wgsl` lighting and overlay model.
pub fn render_cpu_rgba8(snap: &ViewportSnapshot, width: u32, height: u32) -> Option<Vec<u8>> {
    if width == 0 || height == 0 {
        return None;
    }

    let w_usize = usize::try_from(width).ok()?;
    let h_usize = usize::try_from(height).ok()?;
    let pixel_count = w_usize.checked_mul(h_usize)?;
    let byte_count = pixel_count.checked_mul(4)?;

    let clear = match snap.theme {
        ThemeMode::Dark => DARK_CLEAR_RGBA_U8,
        ThemeMode::Light => LIGHT_CLEAR_RGBA_U8,
    };
    let mut color_buf = vec![0_u8; byte_count];
    for px in color_buf.as_chunks_mut::<4>().0 {
        *px = clear;
    }
    let mut depth_buf = vec![1.0_f32; pixel_count];

    let aspect = f64::from(width) / f64::from(height);
    let vp_f64 = snap.camera.view_proj_f64(aspect).ok()?;
    let vp: [[f32; 4]; 4] = [
        vp_f64[0].map(|v| v as f32),
        vp_f64[1].map(|v| v as f32),
        vp_f64[2].map(|v| v as f32),
        vp_f64[3].map(|v| v as f32),
    ];

    let mut builder = SceneBuilder::new(&snap.snapshot, &snap.cadr_cache)
        .with_verification(&snap.verification)
        .with_selected(&snap.selected);
    if snap.render_mode == RenderMode::DiffOverlay {
        builder = builder.with_diff_session(&snap.diff_session);
    }
    let mesh = builder.build::<CpuRuntime>(&CpuDevice::new()).ok()?;

    if mesh.is_empty() {
        draw_floor_grid(
            &mut color_buf,
            &mut depth_buf,
            w_usize,
            h_usize,
            &vp,
            snap.theme,
        );
        return Some(color_buf);
    }

    let positions: Vec<f32> = mesh.positions.try_to_vec().ok()?;
    let normals: Vec<f32> = mesh.normals.try_to_vec().ok()?;
    let indices: Vec<i32> = mesh.indices.try_to_vec().ok()?;
    let vertex_instance: Vec<i32> = mesh.vertex_instance.try_to_vec().ok()?;
    let instance_transforms: Vec<f32> = mesh.instance_transforms.try_to_vec().ok()?;
    let instance_states: Vec<i32> = mesh.instance_states.try_to_vec().ok()?;
    let instance_colors: Vec<[f32; 3]> = mesh
        .instance_nodes
        .iter()
        .enumerate()
        .map(|(idx, node_id)| {
            architectural_material_color(&snap.snapshot, *node_id, idx, snap.theme)
        })
        .collect();

    let section_planes = snap.section_box.to_gpu_planes([0.0; 3]);
    let eye = snap.camera.eye().map(|v| v as f32);
    let light_dir = normalize3_f32([0.42, -0.52, 0.74]);
    let fill_dir = normalize3_f32([-0.55, 0.45, 0.35]);

    let ctx = RasterContext {
        width: w_usize,
        height: h_usize,
        vp,
        eye,
        light_dir,
        fill_dir,
        section_planes,
        section_enabled: snap.section_enabled,
        render_mode: snap.render_mode,
        theme: snap.theme,
        instance_colors: &instance_colors,
    };

    for tri in indices.as_chunks::<3>().0 {
        let (Ok(i0), Ok(i1), Ok(i2)) = (
            usize::try_from(tri[0]),
            usize::try_from(tri[1]),
            usize::try_from(tri[2]),
        ) else {
            continue;
        };

        let Some(v0) = load_vertex(
            i0,
            &positions,
            &normals,
            &vertex_instance,
            &instance_transforms,
            &instance_states,
            &ctx.vp,
        ) else {
            continue;
        };
        let Some(v1) = load_vertex(
            i1,
            &positions,
            &normals,
            &vertex_instance,
            &instance_transforms,
            &instance_states,
            &ctx.vp,
        ) else {
            continue;
        };
        let Some(v2) = load_vertex(
            i2,
            &positions,
            &normals,
            &vertex_instance,
            &instance_transforms,
            &instance_states,
            &ctx.vp,
        ) else {
            continue;
        };

        let mut clipped_verts = [v0, v1, v2, v0];
        let count = clip_triangle_near(&mut clipped_verts);
        if count < 3 {
            continue;
        }
        rasterize_triangle(
            &ctx,
            clipped_verts[0],
            clipped_verts[1],
            clipped_verts[2],
            &mut color_buf,
            &mut depth_buf,
        );
        if count == 4 {
            rasterize_triangle(
                &ctx,
                clipped_verts[0],
                clipped_verts[2],
                clipped_verts[3],
                &mut color_buf,
                &mut depth_buf,
            );
        }
    }

    draw_floor_grid(
        &mut color_buf,
        &mut depth_buf,
        w_usize,
        h_usize,
        &vp,
        snap.theme,
    );

    Some(color_buf)
}

#[derive(Clone, Copy)]
struct RasterContext<'a> {
    width: usize,
    height: usize,
    vp: [[f32; 4]; 4],
    eye: [f32; 3],
    light_dir: [f32; 3],
    fill_dir: [f32; 3],
    section_planes: [[f32; 4]; 6],
    section_enabled: bool,
    render_mode: RenderMode,
    theme: ThemeMode,
    instance_colors: &'a [[f32; 3]],
}

#[derive(Clone, Copy)]
struct ClipVertex {
    clip: [f32; 4],
    world_pos: [f32; 3],
    world_nrm: [f32; 3],
    state: u32,
    inst_idx: usize,
}

fn load_vertex(
    vert_idx: usize,
    positions: &[f32],
    normals: &[f32],
    vertex_instance: &[i32],
    instance_transforms: &[f32],
    instance_states: &[i32],
    vp: &[[f32; 4]; 4],
) -> Option<ClipVertex> {
    let p_off = vert_idx.checked_mul(3)?;
    let local_pos = [
        *positions.get(p_off)?,
        *positions.get(p_off + 1)?,
        *positions.get(p_off + 2)?,
    ];
    let local_nrm = [
        *normals.get(p_off)?,
        *normals.get(p_off + 1)?,
        *normals.get(p_off + 2)?,
    ];

    let inst_i32 = *vertex_instance.get(vert_idx)?;
    let inst_idx = usize::try_from(inst_i32).ok()?;
    let mat_off = inst_idx.checked_mul(16)?;
    let m = instance_transforms.get(mat_off..mat_off + 16)?;

    // Column-major 4x4 model matrix transform.
    let wx = m[0] * local_pos[0] + m[4] * local_pos[1] + m[8] * local_pos[2] + m[12];
    let wy = m[1] * local_pos[0] + m[5] * local_pos[1] + m[9] * local_pos[2] + m[13];
    let wz = m[2] * local_pos[0] + m[6] * local_pos[1] + m[10] * local_pos[2] + m[14];
    let ww = m[3] * local_pos[0] + m[7] * local_pos[1] + m[11] * local_pos[2] + m[15];
    let inv_w = if ww.abs() > 1e-6 { 1.0 / ww } else { 1.0 };
    let world_pos = [wx * inv_w, wy * inv_w, wz * inv_w];

    // Cofactor normal transform matching aecr.wgsl.
    let c0 = [m[0], m[1], m[2]];
    let c1 = [m[4], m[5], m[6]];
    let c2 = [m[8], m[9], m[10]];
    let cof0 = cross3_f32(c1, c2);
    let cof1 = cross3_f32(c2, c0);
    let cof2 = cross3_f32(c0, c1);
    let det_sign = if dot3_f32(c0, cof0) >= 0.0 {
        1.0_f32
    } else {
        -1.0_f32
    };
    let n_raw = [
        (cof0[0] * local_nrm[0] + cof1[0] * local_nrm[1] + cof2[0] * local_nrm[2]) * det_sign,
        (cof0[1] * local_nrm[0] + cof1[1] * local_nrm[1] + cof2[1] * local_nrm[2]) * det_sign,
        (cof0[2] * local_nrm[0] + cof1[2] * local_nrm[1] + cof2[2] * local_nrm[2]) * det_sign,
    ];
    let world_nrm = normalize3_f32(n_raw);

    let clip = mul_mat4_vec4(vp, [world_pos[0], world_pos[1], world_pos[2], 1.0]);
    let state = u32::try_from(*instance_states.get(inst_idx)?).unwrap_or(0);

    Some(ClipVertex {
        clip,
        world_pos,
        world_nrm,
        state,
        inst_idx,
    })
}

/// Clips a triangle against the WebGPU near plane `z >= 0` (and `w >= 1e-5`).
/// Returns the number of output vertices (`0`, `3`, or `4`) written into `verts`.
fn clip_triangle_near(verts: &mut [ClipVertex; 4]) -> usize {
    let input = [verts[0], verts[1], verts[2]];
    let mut out = [verts[0]; 4];
    let mut count = 0_usize;

    for i in 0..3 {
        let cur = input[i];
        let next = input[(i + 1) % 3];
        let d_cur = cur.clip[2];
        let d_next = next.clip[2];
        let cur_in = d_cur >= 0.0 && cur.clip[3] > 1e-5;
        let next_in = d_next >= 0.0 && next.clip[3] > 1e-5;

        if cur_in && count < 4 {
            out[count] = cur;
            count += 1;
        }
        if cur_in != next_in && count < 4 {
            let denom = d_cur - d_next;
            let t = if denom.abs() > 1e-7 {
                (d_cur / denom).clamp(0.0, 1.0)
            } else {
                0.5
            };
            out[count] = lerp_clip_vertex(cur, next, t);
            count += 1;
        }
    }

    *verts = out;
    count
}

fn lerp_clip_vertex(a: ClipVertex, b: ClipVertex, t: f32) -> ClipVertex {
    let s = 1.0 - t;
    ClipVertex {
        clip: [
            a.clip[0] * s + b.clip[0] * t,
            a.clip[1] * s + b.clip[1] * t,
            a.clip[2] * s + b.clip[2] * t,
            a.clip[3] * s + b.clip[3] * t,
        ],
        world_pos: [
            a.world_pos[0] * s + b.world_pos[0] * t,
            a.world_pos[1] * s + b.world_pos[1] * t,
            a.world_pos[2] * s + b.world_pos[2] * t,
        ],
        world_nrm: normalize3_f32([
            a.world_nrm[0] * s + b.world_nrm[0] * t,
            a.world_nrm[1] * s + b.world_nrm[1] * t,
            a.world_nrm[2] * s + b.world_nrm[2] * t,
        ]),
        state: a.state,
        inst_idx: a.inst_idx,
    }
}

fn rasterize_triangle(
    ctx: &RasterContext<'_>,
    v0: ClipVertex,
    v1: ClipVertex,
    v2: ClipVertex,
    color_buf: &mut [u8],
    depth_buf: &mut [f32],
) {
    if v0.clip[3] <= 1e-5 || v1.clip[3] <= 1e-5 || v2.clip[3] <= 1e-5 {
        return;
    }

    let wf = ctx.width as f32;
    let hf = ctx.height as f32;

    let inv_w0 = 1.0 / v0.clip[3];
    let inv_w1 = 1.0 / v1.clip[3];
    let inv_w2 = 1.0 / v2.clip[3];

    let s0 = [
        (v0.clip[0] * inv_w0 * 0.5 + 0.5) * wf,
        (0.5 - v0.clip[1] * inv_w0 * 0.5) * hf,
        v0.clip[2] * inv_w0,
    ];
    let s1 = [
        (v1.clip[0] * inv_w1 * 0.5 + 0.5) * wf,
        (0.5 - v1.clip[1] * inv_w1 * 0.5) * hf,
        v1.clip[2] * inv_w1,
    ];
    let s2 = [
        (v2.clip[0] * inv_w2 * 0.5 + 0.5) * wf,
        (0.5 - v2.clip[1] * inv_w2 * 0.5) * hf,
        v2.clip[2] * inv_w2,
    ];

    let area2 = edge_fn(s0, s1, s2[0], s2[1]);
    if !area2.is_finite() || area2.abs() < 1e-3 {
        return;
    }
    let is_front = area2 > 0.0; // Screen Y points down, so CCW screen winding has positive edge_fn area.
    let inv_area2 = 1.0 / area2;

    let min_x = s0[0].min(s1[0]).min(s2[0]).floor().max(0.0) as usize;
    let max_x =
        (s0[0].max(s1[0]).max(s2[0]).ceil().min(wf - 1.0).max(0.0) as usize).min(ctx.width - 1);
    let min_y = s0[1].min(s1[1]).min(s2[1]).floor().max(0.0) as usize;
    let max_y =
        (s0[1].max(s1[1]).max(s2[1]).ceil().min(hf - 1.0).max(0.0) as usize).min(ctx.height - 1);

    if min_x > max_x || min_y > max_y {
        return;
    }

    let len01 = (s1[0] - s0[0]).hypot(s1[1] - s0[1]).max(1e-4);
    let len12 = (s2[0] - s1[0]).hypot(s2[1] - s1[1]).max(1e-4);
    let len20 = (s0[0] - s2[0]).hypot(s0[1] - s2[1]).max(1e-4);

    let base_rgb = ctx
        .instance_colors
        .get(v0.inst_idx)
        .copied()
        .unwrap_or([0.604, 0.643, 0.698]);
    let state_rgb = overlay_state_color(v0.state, base_rgb);

    for py in min_y..=max_y {
        let fy = py as f32 + 0.5;
        let row_off = py * ctx.width;
        for px in min_x..=max_x {
            let fx = px as f32 + 0.5;
            let e12 = edge_fn(s1, s2, fx, fy);
            let e20 = edge_fn(s2, s0, fx, fy);
            let e01 = edge_fn(s0, s1, fx, fy);

            let b0 = e12 * inv_area2;
            let b1 = e20 * inv_area2;
            let b2 = e01 * inv_area2;
            if b0 < -1e-5 || b1 < -1e-5 || b2 < -1e-5 {
                continue;
            }

            let w_interp = b0 * inv_w0 + b1 * inv_w1 + b2 * inv_w2;
            if w_interp <= 1e-7 {
                continue;
            }
            let z = (b0 * s0[2] * inv_w0 + b1 * s1[2] * inv_w1 + b2 * s2[2] * inv_w2) / w_interp;
            if !(0.0..=1.0).contains(&z) {
                continue;
            }

            let idx = row_off + px;
            if z >= depth_buf[idx] {
                continue;
            }

            let pw0 = b0 * inv_w0 / w_interp;
            let pw1 = b1 * inv_w1 / w_interp;
            let pw2 = b2 * inv_w2 / w_interp;

            let world_pos = [
                v0.world_pos[0] * pw0 + v1.world_pos[0] * pw1 + v2.world_pos[0] * pw2,
                v0.world_pos[1] * pw0 + v1.world_pos[1] * pw1 + v2.world_pos[1] * pw2,
                v0.world_pos[2] * pw0 + v1.world_pos[2] * pw1 + v2.world_pos[2] * pw2,
            ];

            if ctx.section_enabled {
                let mut clipped = false;
                for plane in &ctx.section_planes {
                    let signed = plane[0] * world_pos[0]
                        + plane[1] * world_pos[1]
                        + plane[2] * world_pos[2]
                        + plane[3];
                    if signed < 0.0 {
                        clipped = true;
                        break;
                    }
                }
                if clipped {
                    continue;
                }
            }

            depth_buf[idx] = z;

            let mut nrm = normalize3_f32([
                v0.world_nrm[0] * pw0 + v1.world_nrm[0] * pw1 + v2.world_nrm[0] * pw2,
                v0.world_nrm[1] * pw0 + v1.world_nrm[1] * pw1 + v2.world_nrm[1] * pw2,
                v0.world_nrm[2] * pw0 + v1.world_nrm[2] * pw1 + v2.world_nrm[2] * pw2,
            ]);
            if !is_front {
                nrm = [-nrm[0], -nrm[1], -nrm[2]];
            }

            let ndotl = dot3_f32(nrm, ctx.light_dir).max(0.0);
            let fill_ndotl = dot3_f32(nrm, ctx.fill_dir).max(0.0);
            let hemi = 0.5 + 0.5 * nrm[2];
            let ambient = 0.42_f32;
            let diffuse_term =
                (ambient * (0.65 + 0.35 * hemi) + 0.54 * ndotl + 0.22 * fill_ndotl).min(1.12);

            let rgb = match ctx.render_mode {
                RenderMode::Wireframe => {
                    let d_edge = (e12.abs() / len12)
                        .min(e20.abs() / len20)
                        .min(e01.abs() / len01);
                    let edge_factor = (1.0 - (d_edge / 1.35_f32).clamp(0.0, 1.0)).powf(1.4);
                    let fill = match ctx.theme {
                        ThemeMode::Dark => [0.16, 0.21, 0.28],
                        ThemeMode::Light => [0.89, 0.92, 0.96],
                    };
                    let tinted = [
                        fill[0] * (0.8 + 0.2 * hemi),
                        fill[1] * (0.8 + 0.2 * hemi),
                        fill[2] * (0.8 + 0.2 * hemi),
                    ];
                    let line_col = if v0.state != OverlayState::Unchanged as u32 {
                        state_rgb
                    } else {
                        match ctx.theme {
                            ThemeMode::Dark => [0.48, 0.68, 0.94],
                            ThemeMode::Light => [0.15, 0.28, 0.48],
                        }
                    };
                    mix3(tinted, line_col, edge_factor)
                }
                RenderMode::DiffOverlay => scale3(state_rgb, diffuse_term),
                RenderMode::Clay => {
                    let clay = match ctx.theme {
                        ThemeMode::Dark => [0.80, 0.78, 0.74],
                        ThemeMode::Light => [0.76, 0.74, 0.70],
                    };
                    let col = if v0.state == OverlayState::Selected as u32 {
                        state_rgb
                    } else {
                        clay
                    };
                    scale3(col, diffuse_term)
                }
                RenderMode::PbrLite => {
                    let view_dir = normalize3_f32([
                        ctx.eye[0] - world_pos[0],
                        ctx.eye[1] - world_pos[1],
                        ctx.eye[2] - world_pos[2],
                    ]);
                    let half_vec = normalize3_f32([
                        ctx.light_dir[0] + view_dir[0],
                        ctx.light_dir[1] + view_dir[1],
                        ctx.light_dir[2] + view_dir[2],
                    ]);
                    let spec = dot3_f32(nrm, half_vec).max(0.0).powf(28.0) * 0.16;
                    [
                        state_rgb[0] * diffuse_term + spec,
                        state_rgb[1] * diffuse_term + spec,
                        state_rgb[2] * diffuse_term + spec,
                    ]
                }
            };

            let out_off = idx * 4;
            color_buf[out_off] = to_u8_channel(rgb[0]);
            color_buf[out_off + 1] = to_u8_channel(rgb[1]);
            color_buf[out_off + 2] = to_u8_channel(rgb[2]);
            color_buf[out_off + 3] = 255;
        }
    }
}

fn architectural_material_color(
    snapshot: &PigSnapshot,
    node_id: NodeId,
    inst_idx: usize,
    theme: ThemeMode,
) -> [f32; 3] {
    let base = if let Some(node) = snapshot.nodes.get(&node_id) {
        let lower = node.name.to_ascii_lowercase();
        if matches!(node.payload, NodePayload::CylinderSolid { .. }) || lower.contains("column") {
            [0.357, 0.420, 0.486] // architectural steel #5b6b7c
        } else if lower.contains("beam") {
            [0.278, 0.333, 0.412] // dark steel #475569
        } else if lower.contains("wall") {
            [0.784, 0.761, 0.722] // warm limestone #c8c2b8
        } else if lower.contains("plinth") || lower.contains("atrium") {
            [0.545, 0.588, 0.647] // architectural stone plinth
        } else if lower.contains("slab") || lower.contains("roof") {
            [0.604, 0.643, 0.698] // cool concrete #9aa4b2
        } else {
            [0.660, 0.680, 0.710]
        }
    } else {
        match inst_idx % 3 {
            0 => [0.604, 0.643, 0.698],
            1 => [0.784, 0.761, 0.722],
            _ => [0.357, 0.420, 0.486],
        }
    };
    match theme {
        ThemeMode::Dark => base,
        ThemeMode::Light => [
            (base[0] * 0.96).min(1.0),
            (base[1] * 0.96).min(1.0),
            (base[2] * 0.96).min(1.0),
        ],
    }
}

fn overlay_state_color(state: u32, base_rgb: [f32; 3]) -> [f32; 3] {
    match state {
        1 => [0.063, 0.725, 0.506], // OverlayState::Added (#10b981)
        2 => [0.961, 0.620, 0.043], // OverlayState::Modified (#f59e0b)
        3 => [0.937, 0.267, 0.267], // OverlayState::Deleted (#ef4444)
        4 => [0.231, 0.510, 0.965], // OverlayState::Selected (#3b82f6)
        5 => [0.925, 0.282, 0.600], // OverlayState::FailingCheck (#ec4899)
        _ => base_rgb,
    }
}

fn draw_floor_grid(
    color_buf: &mut [u8],
    depth_buf: &mut [f32],
    width: usize,
    height: usize,
    vp: &[[f32; 4]; 4],
    theme: ThemeMode,
) {
    let (minor_col, major_col, x_axis_col, y_axis_col) = match theme {
        ThemeMode::Dark => (
            [30_u8, 41, 59, 235],   // #1e293b minor
            [51_u8, 65, 85, 255],   // #334155 major
            [220_u8, 82, 86, 235],  // subtle red X axis
            [52_u8, 190, 136, 235], // subtle green Y axis
        ),
        ThemeMode::Light => (
            [203_u8, 213, 225, 235], // #cbd5e1 minor
            [148_u8, 163, 184, 255], // #94a3b8 major
            [210_u8, 72, 76, 235],   // subtle red X axis
            [32_u8, 158, 108, 235],  // subtle green Y axis
        ),
    };

    let min_coord = -10_i32;
    let max_coord = 20_i32;

    for i in min_coord..=max_coord {
        let f = i as f32;
        let is_major = i % 5 == 0;
        let col_x = if i == 0 {
            y_axis_col
        } else if is_major {
            major_col
        } else {
            minor_col
        };
        let col_y = if i == 0 {
            x_axis_col
        } else if is_major {
            major_col
        } else {
            minor_col
        };

        draw_line_3d(
            color_buf,
            depth_buf,
            width,
            height,
            vp,
            [f, min_coord as f32, 0.0],
            [f, max_coord as f32, 0.0],
            col_x,
        );
        draw_line_3d(
            color_buf,
            depth_buf,
            width,
            height,
            vp,
            [min_coord as f32, f, 0.0],
            [max_coord as f32, f, 0.0],
            col_y,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_line_3d(
    color_buf: &mut [u8],
    depth_buf: &mut [f32],
    width: usize,
    height: usize,
    vp: &[[f32; 4]; 4],
    a: [f32; 3],
    b: [f32; 3],
    rgba: [u8; 4],
) {
    let mut c0 = mul_mat4_vec4(vp, [a[0], a[1], a[2], 1.0]);
    let mut c1 = mul_mat4_vec4(vp, [b[0], b[1], b[2], 1.0]);

    // Near-plane clip (`z >= 0` and `w > 1e-4`).
    let in0 = c0[2] >= 0.0 && c0[3] > 1e-4;
    let in1 = c1[2] >= 0.0 && c1[3] > 1e-4;
    if !in0 && !in1 {
        return;
    }
    if in0 != in1 {
        let denom = c0[2] - c1[2];
        let t = if denom.abs() > 1e-6 {
            (c0[2] / denom).clamp(0.0, 1.0)
        } else {
            0.5
        };
        let clipped = [
            c0[0] + (c1[0] - c0[0]) * t,
            c0[1] + (c1[1] - c0[1]) * t,
            c0[2] + (c1[2] - c0[2]) * t,
            c0[3] + (c1[3] - c0[3]) * t,
        ];
        if !in0 {
            c0 = clipped;
        } else {
            c1 = clipped;
        }
    }
    if c0[3] <= 1e-4 || c1[3] <= 1e-4 {
        return;
    }

    let wf = width as f32;
    let hf = height as f32;
    let x0 = (c0[0] / c0[3] * 0.5 + 0.5) * wf;
    let y0 = (0.5 - c0[1] / c0[3] * 0.5) * hf;
    let z0 = c0[2] / c0[3];

    let x1 = (c1[0] / c1[3] * 0.5 + 0.5) * wf;
    let y1 = (0.5 - c1[1] / c1[3] * 0.5) * hf;
    let z1 = c1[2] / c1[3];

    let dx = x1 - x0;
    let dy = y1 - y0;
    let steps = dx.abs().max(dy.abs()).ceil();
    if !steps.is_finite() || steps < 1.0 || steps > 16_384.0 {
        return;
    }
    let step_count = steps as usize;
    let inv_steps = 1.0 / steps;
    let alpha = f32::from(rgba[3]) / 255.0;
    let inv_alpha = 1.0 - alpha;

    for s in 0..=step_count {
        let t = s as f32 * inv_steps;
        let x = x0 + dx * t;
        let y = y0 + dy * t;
        if x < 0.0 || y < 0.0 || x >= wf || y >= hf {
            continue;
        }
        let z = z0 + (z1 - z0) * t;
        if !(0.0..=1.0).contains(&z) {
            continue;
        }
        let px = x as usize;
        let py = y as usize;
        if px >= width || py >= height {
            continue;
        }
        let idx = py * width + px;
        if z < depth_buf[idx] {
            let out_off = idx * 4;
            color_buf[out_off] =
                (f32::from(rgba[0]) * alpha + f32::from(color_buf[out_off]) * inv_alpha) as u8;
            color_buf[out_off + 1] =
                (f32::from(rgba[1]) * alpha + f32::from(color_buf[out_off + 1]) * inv_alpha) as u8;
            color_buf[out_off + 2] =
                (f32::from(rgba[2]) * alpha + f32::from(color_buf[out_off + 2]) * inv_alpha) as u8;
            color_buf[out_off + 3] = 255;
        }
    }
}

#[inline]
fn edge_fn(a: [f32; 3], b: [f32; 3], px: f32, py: f32) -> f32 {
    (px - a[0]) * (b[1] - a[1]) - (py - a[1]) * (b[0] - a[0])
}

#[inline]
fn mul_mat4_vec4(m: &[[f32; 4]; 4], v: [f32; 4]) -> [f32; 4] {
    [
        m[0][0] * v[0] + m[1][0] * v[1] + m[2][0] * v[2] + m[3][0] * v[3],
        m[0][1] * v[0] + m[1][1] * v[1] + m[2][1] * v[2] + m[3][1] * v[3],
        m[0][2] * v[0] + m[1][2] * v[1] + m[2][2] * v[2] + m[3][2] * v[3],
        m[0][3] * v[0] + m[1][3] * v[1] + m[2][3] * v[2] + m[3][3] * v[3],
    ]
}

#[inline]
fn dot3_f32(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn cross3_f32(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn normalize3_f32(v: [f32; 3]) -> [f32; 3] {
    let len = dot3_f32(v, v).sqrt();
    if len > 1e-6 && len.is_finite() {
        [v[0] / len, v[1] / len, v[2] / len]
    } else {
        [0.0, 0.0, 1.0]
    }
}

#[inline]
fn scale3(v: [f32; 3], s: f32) -> [f32; 3] {
    [v[0] * s, v[1] * s, v[2] * s]
}

#[inline]
fn mix3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let s = 1.0 - t;
    [
        a[0] * s + b[0] * t,
        a[1] * s + b[1] * t,
        a[2] * s + b[2] * t,
    ]
}

#[inline]
fn to_u8_channel(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{AecrViewportWidget, ViewportSnapshot, new_shared_bridge, render_cpu_rgba8};
    use crate::error::AppError;
    use crate::state::{AppState, ThemeMode};

    #[test]
    fn cpu_rasterizer_renders_shaded_non_uniform_bim_frame_in_dark_and_light()
    -> Result<(), AppError> {
        let mut state = AppState::with_demo_scene()?;
        let snap_dark = ViewportSnapshot::from_state(&state);
        let dark_bytes = render_cpu_rgba8(&snap_dark, 320, 200)
            .ok_or_else(|| AppError::InvalidInput("cpu render returned None".to_owned()))?;
        assert_eq!(dark_bytes.len(), 320 * 200 * 4);

        let dark_colors: HashSet<[u8; 4]> = dark_bytes.as_chunks::<4>().0.iter().copied().collect();
        assert!(
            dark_colors.len() > 25,
            "expected rich shaded BIM pixels, got only {} distinct colors",
            dark_colors.len()
        );

        state.set_theme(ThemeMode::Light);
        let snap_light = ViewportSnapshot::from_state(&state);
        let light_bytes = render_cpu_rgba8(&snap_light, 320, 200)
            .ok_or_else(|| AppError::InvalidInput("light cpu render returned None".to_owned()))?;
        assert_ne!(dark_bytes, light_bytes);

        let bridge = new_shared_bridge(&state);
        let mut widget = AecrViewportWidget::new(bridge);
        let blob1 = widget.render_cpu_frame(&snap_light, 160, 100);
        let blob2 = widget.render_cpu_frame(&snap_light, 160, 100);
        assert!(blob1.is_some());
        assert!(blob2.is_some());
        Ok(())
    }
}
