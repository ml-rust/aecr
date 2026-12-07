//! Native and WASM `wgpu` render pipeline binding `numr` GPU tensor buffers zero-copy via
//! programmable vertex pulling.

use std::borrow::Cow;
use std::num::NonZeroU64;

use bytemuck::{Pod, Zeroable};
use numr::dtype::DType;
use numr::runtime::wgpu::{WgpuClient, WgpuRuntime, get_buffer};
use numr::tensor::Tensor;
use serde::{Deserialize, Serialize};

use crate::camera::OrbitCamera;
use crate::error::ViewError;
use crate::lighting::LightingConfig;
use crate::scene::SceneMesh;
use crate::section::SectionBox;

const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const DEFAULT_CLEAR_COLOR: [f64; 4] = [0.95, 0.96, 0.98, 1.0];
const DEFAULT_BASE_COLOR: [f32; 4] = [0.78, 0.77, 0.74, 1.0];
const DEFAULT_WIRE_COLOR: [f32; 4] = [0.14, 0.16, 0.20, 1.0];

/// Viewport shading and overlay mode.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum RenderMode {
    /// Matte architectural clay shading.
    Clay = 0,
    /// Hemisphere, diffuse, Blinn-Phong highlight, and subtle edge crease lines.
    #[default]
    PbrLite = 1,
    /// Screen-space barycentric wireframe edges over surface tint.
    Wireframe = 2,
    /// [`OverlayState`](crate::scene::OverlayState) color coding for diffs, failures, and selection.
    DiffOverlay = 3,
}

/// Configuration for [`WgpuScenePipeline`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RendererConfig {
    /// Active shading or overlay mode.
    pub mode: RenderMode,
    /// Background clear RGBA color.
    pub clear_color: [f64; 4],
    /// Base clay/material RGBA color for unchanged geometry.
    pub base_color: [f32; 4],
    /// Wireframe edge and outline RGBA color.
    pub wire_color: [f32; 4],
    /// Wireframe edge thickness in screen pixels.
    pub wire_width_px: f32,
    /// Directional key light vector in world space.
    pub light_dir: [f32; 3],
    /// Ambient hemisphere lighting contribution in `[0.0, 1.0]`.
    pub ambient: f32,
    /// Architectural hemisphere IBL, directional sun, contact AO, and exposure configuration.
    pub lighting: LightingConfig,
    /// Target color attachment format (`Rgba8Unorm`, `Rgba8UnormSrgb`, `Bgra8Unorm`, etc.).
    pub color_format: wgpu::TextureFormat,
}

impl Default for RendererConfig {
    fn default() -> Self {
        let lighting = LightingConfig::daylight_architectural();
        Self {
            mode: RenderMode::PbrLite,
            clear_color: DEFAULT_CLEAR_COLOR,
            base_color: DEFAULT_BASE_COLOR,
            wire_color: DEFAULT_WIRE_COLOR,
            wire_width_px: 1.25,
            light_dir: lighting.sun_direction,
            ambient: 0.35,
            lighting,
            color_format: wgpu::TextureFormat::Rgba8Unorm,
        }
    }
}

/// Uniform block uploaded once per frame matching `shaders/aecr.wgsl`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct FrameUniforms {
    /// Column-major shifted view-projection matrix (`proj * view_shifted`).
    pub view_proj: [[f32; 4]; 4],
    /// Six section box clipping planes `(nx, ny, nz, d)` in shifted coordinates.
    pub section_planes: [[f32; 4]; 6],
    /// Key light direction (`xyz`) and ambient factor (`w`).
    pub light_dir_ambient: [f32; 4],
    /// Base clay/material RGBA color.
    pub base_color: [f32; 4],
    /// Wireframe edge RGBA color.
    pub wire_color: [f32; 4],
    /// Active [`RenderMode`] discriminant (`0..=3`).
    pub render_mode: u32,
    /// Wireframe edge thickness in pixels.
    pub wire_width_px: f32,
    /// Reserved alignment field.
    pub pad0: u32,
    /// Reserved alignment field.
    pub pad1: u32,
    /// Directional sun vector (`xyz`) and scalar intensity (`w`).
    pub sun_dir_intensity: [f32; 4],
    /// Linear sun RGB color (`xyz`) and analytic contact AO strength (`w`).
    pub sun_color_ao: [f32; 4],
    /// Linear sky hemisphere RGB color (`xyz`) and ACES pre-tonemap exposure (`w`).
    pub sky_color_exposure: [f32; 4],
    /// Linear ground-bounce hemisphere RGB color (`xyz`) and alignment padding (`w`).
    pub ground_color_pad: [f32; 4],
}

impl FrameUniforms {
    /// Packs uniforms for `camera`, `section`, `aspect`, `origin_shift_m`, and `config`.
    pub fn build(
        camera: &OrbitCamera,
        section: Option<&SectionBox>,
        aspect: f64,
        origin_shift_m: [f64; 3],
        config: &RendererConfig,
    ) -> Result<Self, ViewError> {
        let view_proj = camera.view_proj_f32(aspect, origin_shift_m)?;
        let section_planes = match section {
            Some(sbox) => sbox.to_gpu_planes(origin_shift_m),
            None => [[0.0, 0.0, 0.0, 1.0]; 6],
        };
        let lighting = config.lighting;
        Ok(Self {
            view_proj,
            section_planes,
            light_dir_ambient: [
                config.light_dir[0],
                config.light_dir[1],
                config.light_dir[2],
                config.ambient,
            ],
            base_color: config.base_color,
            wire_color: config.wire_color,
            render_mode: config.mode as u32,
            wire_width_px: config.wire_width_px,
            pad0: 0,
            pad1: 0,
            sun_dir_intensity: [
                lighting.sun_direction[0],
                lighting.sun_direction[1],
                lighting.sun_direction[2],
                lighting.sun_intensity,
            ],
            sun_color_ao: [
                lighting.sun_color[0],
                lighting.sun_color[1],
                lighting.sun_color[2],
                lighting.ao_strength,
            ],
            sky_color_exposure: [
                lighting.sky_color[0],
                lighting.sky_color[1],
                lighting.sky_color[2],
                lighting.exposure,
            ],
            ground_color_pad: [
                lighting.ground_color[0],
                lighting.ground_color[1],
                lighting.ground_color[2],
                0.0,
            ],
        })
    }
}

/// Target color and depth attachments with pixel dimensions for [`WgpuScenePipeline::encode_render_pass`].
#[derive(Debug, Clone, Copy)]
pub struct RenderTarget<'a> {
    /// Color attachment view.
    pub color_view: &'a wgpu::TextureView,
    /// Depth attachment view (`Depth32Float`).
    pub depth_view: &'a wgpu::TextureView,
    /// Target width in pixels.
    pub width: u32,
    /// Target height in pixels.
    pub height: u32,
}

/// WebGPU render pipeline pulling vertex, index, transform, and overlay data directly from `numr` buffers.
#[derive(Debug)]
pub struct WgpuScenePipeline {
    client: WgpuClient,
    config: RendererConfig,
    bind_group_layout: wgpu::BindGroupLayout,
    render_pipeline: wgpu::RenderPipeline,
    uniform_buffer: wgpu::Buffer,
}

impl WgpuScenePipeline {
    /// Creates a [`WgpuScenePipeline`] on `client` for `config.color_format`.
    pub fn new(client: &WgpuClient, config: RendererConfig) -> Self {
        let device = client.wgpu_device();
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("aecr-view vertex-pulling shader"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(include_str!("shaders/aecr.wgsl"))),
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("aecr-view bind group layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(
                            std::mem::size_of::<FrameUniforms>() as u64
                        ),
                    },
                    count: None,
                },
                storage_read_entry(1),
                storage_read_entry(2),
                storage_read_entry(3),
                storage_read_entry(4),
                storage_read_entry(5),
                storage_read_entry(6),
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("aecr-view pipeline layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });

        let render_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("aecr-view render pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::LessEqual),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: config.color_format,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });

        let uniform_buffer = client.create_uniform_buffer(
            "aecr-view frame uniforms",
            std::mem::size_of::<FrameUniforms>() as u64,
        );

        Self {
            client: client.clone(),
            config,
            bind_group_layout,
            render_pipeline,
            uniform_buffer,
        }
    }

    /// Returns a reference to the active [`RendererConfig`].
    #[inline]
    pub const fn config(&self) -> &RendererConfig {
        &self.config
    }

    /// Replaces mutable rendering options (`mode`, colors, lighting) without rebuilding the pipeline.
    ///
    /// Returns `Err` if `config.color_format` differs from the compiled pipeline attachment format.
    pub fn set_config(&mut self, config: RendererConfig) -> Result<(), ViewError> {
        if config.color_format != self.config.color_format {
            return Err(ViewError::Wgpu(format!(
                "cannot change color_format from {:?} to {:?} without recreating pipeline",
                self.config.color_format, config.color_format
            )));
        }
        self.config = config;
        Ok(())
    }

    /// Returns a reference to the owning `numr` [`WgpuClient`].
    #[inline]
    pub const fn client(&self) -> &WgpuClient {
        &self.client
    }

    /// Encodes a render pass targeting `target` for one viewport frame.
    pub fn encode_render_pass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: RenderTarget<'_>,
        scene: &SceneMesh<WgpuRuntime>,
        camera: &OrbitCamera,
        section: Option<&SectionBox>,
    ) -> Result<(), ViewError> {
        if target.width == 0 || target.height == 0 {
            return Err(ViewError::InvalidViewport {
                width: target.width,
                height: target.height,
            });
        }

        let aspect = f64::from(target.width) / f64::from(target.height);
        let uniforms =
            FrameUniforms::build(camera, section, aspect, scene.origin_shift_m, &self.config)?;
        self.client.write_buffer(&self.uniform_buffer, &[uniforms]);

        let bind_group = if scene.is_empty() {
            None
        } else {
            Some(self.create_scene_bind_group(scene)?)
        };

        let clear = wgpu::Color {
            r: self.config.clear_color[0],
            g: self.config.clear_color[1],
            b: self.config.clear_color[2],
            a: self.config.clear_color[3],
        };

        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("aecr-view render pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target.color_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(clear),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: target.depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Discard,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });

            if let Some(bg) = bind_group.as_ref() {
                let vert_pulls = scene
                    .triangle_count()
                    .checked_mul(3)
                    .and_then(|v| u32::try_from(v).ok())
                    .ok_or_else(|| {
                        ViewError::InvalidScene(
                            "drawn vertex pull count exceeds u32 capacity".to_owned(),
                        )
                    })?;
                pass.set_pipeline(&self.render_pipeline);
                pass.set_bind_group(0, bg, &[]);
                pass.draw(0..vert_pulls, 0..1);
            }
        }

        Ok(())
    }

    /// Encodes and submits a single render pass targeting `target` on `self.client.wgpu_queue()`.
    pub fn render_to_view(
        &self,
        target: RenderTarget<'_>,
        scene: &SceneMesh<WgpuRuntime>,
        camera: &OrbitCamera,
        section: Option<&SectionBox>,
    ) -> Result<(), ViewError> {
        let mut encoder =
            self.client
                .wgpu_device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("aecr-view external view encoder"),
                });
        self.encode_render_pass(&mut encoder, target, scene, camera, section)?;
        self.client
            .wgpu_queue()
            .submit(std::iter::once(encoder.finish()));
        Ok(())
    }

    /// Renders `scene` offscreen and reads back tightly packed `width * height * 4` RGBA8 bytes.
    ///
    /// Strips WebGPU's 256-byte `COPY_BYTES_PER_ROW_ALIGNMENT` row padding cleanly and works on
    /// both native and `wasm32` targets.
    pub async fn render_to_rgba8_async(
        &self,
        scene: &SceneMesh<WgpuRuntime>,
        camera: &OrbitCamera,
        section: Option<&SectionBox>,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, ViewError> {
        if width == 0 || height == 0 {
            return Err(ViewError::InvalidViewport { width, height });
        }

        let is_bgra = match self.config.color_format {
            wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb => false,
            wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb => true,
            other => {
                return Err(ViewError::Wgpu(format!(
                    "render_to_rgba8 requires an 8-bit RGBA/BGRA color format, got {other:?}"
                )));
            }
        };

        let unpadded_bytes_per_row = width
            .checked_mul(4)
            .ok_or(ViewError::InvalidViewport { width, height })?;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded_bytes_per_row = unpadded_bytes_per_row
            .div_ceil(align)
            .checked_mul(align)
            .ok_or(ViewError::InvalidViewport { width, height })?;
        let readback_bytes = u64::from(padded_bytes_per_row) * u64::from(height);
        let readback_len = usize::try_from(readback_bytes)
            .map_err(|_| ViewError::InvalidViewport { width, height })?;

        let device = self.client.wgpu_device();
        let extent = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };

        let color_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("aecr-view offscreen color"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.config.color_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let color_view = color_tex.create_view(&wgpu::TextureViewDescriptor::default());

        let depth_tex = create_depth_texture(device, width, height);
        let depth_view = depth_tex.create_view(&wgpu::TextureViewDescriptor::default());

        let staging = self
            .client
            .create_staging_buffer("aecr-view offscreen readback", readback_bytes);

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("aecr-view offscreen encoder"),
        });

        self.encode_render_pass(
            &mut encoder,
            RenderTarget {
                color_view: &color_view,
                depth_view: &depth_view,
                width,
                height,
            },
            scene,
            camera,
            section,
        )?;

        encoder.copy_texture_to_buffer(
            color_tex.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bytes_per_row),
                    rows_per_image: Some(height),
                },
            },
            extent,
        );

        self.client
            .wgpu_queue()
            .submit(std::iter::once(encoder.finish()));

        let mut padded = vec![0_u8; readback_len];
        self.client
            .read_buffer_async(&staging, &mut padded)
            .await
            .map_err(|e| ViewError::Wgpu(format!("offscreen readback failed: {e}")))?;

        let row_bytes = unpadded_bytes_per_row as usize;
        let stride = padded_bytes_per_row as usize;
        let pixel_bytes = row_bytes * height as usize;
        if stride != row_bytes {
            for row in 1..height as usize {
                let start = row * stride;
                padded.copy_within(start..start + row_bytes, row * row_bytes);
            }
            padded.truncate(pixel_bytes);
        }

        if is_bgra {
            for px in padded.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
        }

        Ok(padded)
    }

    /// Blocking offscreen render returning tightly packed `width * height * 4` RGBA8 bytes.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn render_to_rgba8(
        &self,
        scene: &SceneMesh<WgpuRuntime>,
        camera: &OrbitCamera,
        section: Option<&SectionBox>,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, ViewError> {
        pollster::block_on(self.render_to_rgba8_async(scene, camera, section, width, height))
    }

    fn create_scene_bind_group(
        &self,
        scene: &SceneMesh<WgpuRuntime>,
    ) -> Result<wgpu::BindGroup, ViewError> {
        let n = scene.vertex_count();
        let m = scene.triangle_count();
        let k = scene.instance_count();
        if scene.positions.shape() != [n, 3] || scene.normals.shape() != [n, 3] {
            return Err(ViewError::InvalidScene(
                "positions and normals must have shape [N, 3]".to_owned(),
            ));
        }
        if scene.indices.shape() != [m, 3] {
            return Err(ViewError::InvalidScene(
                "indices must have shape [M, 3]".to_owned(),
            ));
        }
        if scene.vertex_instance.shape() != [n] {
            return Err(ViewError::InvalidScene(
                "vertex_instance must have shape [N]".to_owned(),
            ));
        }
        if scene.instance_transforms.shape() != [k, 4, 4] || scene.instance_states.shape() != [k] {
            return Err(ViewError::InvalidScene(
                "instance_transforms must be [K, 4, 4] and instance_states must be [K]".to_owned(),
            ));
        }

        let pos_buf = lookup_storage_buffer(&scene.positions, DType::F32, "positions")?;
        let nrm_buf = lookup_storage_buffer(&scene.normals, DType::F32, "normals")?;
        let idx_buf = lookup_storage_buffer(&scene.indices, DType::I32, "indices")?;
        let vi_buf = lookup_storage_buffer(&scene.vertex_instance, DType::I32, "vertex_instance")?;
        let xform_buf = lookup_storage_buffer(
            &scene.instance_transforms,
            DType::F32,
            "instance_transforms",
        )?;
        let state_buf =
            lookup_storage_buffer(&scene.instance_states, DType::I32, "instance_states")?;

        Ok(self
            .client
            .wgpu_device()
            .create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("aecr-view scene bind group"),
                layout: &self.bind_group_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.uniform_buffer.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: pos_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: nrm_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: idx_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: vi_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: xform_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 6,
                        resource: state_buf.as_entire_binding(),
                    },
                ],
            }))
    }
}

/// Presentable native/WASM `wgpu::Surface` wrapper bound to a `numr` [`WgpuClient`].
#[derive(Debug)]
pub struct ViewSurface<'window> {
    surface: wgpu::Surface<'window>,
    config: wgpu::SurfaceConfiguration,
    depth_texture: wgpu::Texture,
    depth_view: wgpu::TextureView,
    client: WgpuClient,
}

impl<'window> ViewSurface<'window> {
    /// Creates a [`ViewSurface`] from a window/canvas `target` and installs its device into `numr`.
    ///
    /// Call before first `WgpuClient::new(WgpuDevice::new(device_index))` so `numr` shares the
    /// surface-compatible adapter and `wgpu::Device`.
    pub async fn from_target_async(
        target: impl Into<wgpu::SurfaceTarget<'window>>,
        width: u32,
        height: u32,
        device_index: usize,
    ) -> Result<Self, ViewError> {
        if width == 0 || height == 0 {
            return Err(ViewError::InvalidViewport { width, height });
        }

        let instance = wgpu::Instance::default();
        let surface = instance
            .create_surface(target)
            .map_err(|e| ViewError::Wgpu(format!("create_surface failed: {e}")))?;

        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: Some(&surface),
                force_fallback_adapter: false,
                apply_limit_buckets: false,
            })
            .await
            .map_err(|e| ViewError::Wgpu(format!("no surface-compatible WebGPU adapter: {e}")))?;

        let features = adapter.features();
        let required_features = if features.contains(wgpu::Features::SUBGROUP) {
            wgpu::Features::SUBGROUP
        } else {
            wgpu::Features::empty()
        };

        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("aecr-view surface device"),
                required_features,
                required_limits: adapter.limits(),
                memory_hints: wgpu::MemoryHints::Performance,
                trace: wgpu::Trace::Off,
                experimental_features: wgpu::ExperimentalFeatures::default(),
            })
            .await
            .map_err(|e| ViewError::Wgpu(format!("request_device failed: {e:?}")))?;

        let client = WgpuClient::install(device_index, &adapter, device, queue)
            .map_err(|e| ViewError::Wgpu(format!("WgpuClient::install failed: {e}")))?;

        Self::from_existing(surface, &adapter, client, width, height)
    }

    /// Blocking wrapper around [`from_target_async`](Self::from_target_async) for native targets.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn from_target(
        target: impl Into<wgpu::SurfaceTarget<'window>>,
        width: u32,
        height: u32,
        device_index: usize,
    ) -> Result<Self, ViewError> {
        pollster::block_on(Self::from_target_async(target, width, height, device_index))
    }

    /// Configures an existing `surface`, `adapter`, and `numr` [`WgpuClient`].
    pub fn from_existing(
        surface: wgpu::Surface<'window>,
        adapter: &wgpu::Adapter,
        client: WgpuClient,
        width: u32,
        height: u32,
    ) -> Result<Self, ViewError> {
        if width == 0 || height == 0 {
            return Err(ViewError::InvalidViewport { width, height });
        }
        let config = surface
            .get_default_config(adapter, width, height)
            .ok_or_else(|| {
                ViewError::Wgpu("surface is not supported by the selected adapter".to_owned())
            })?;
        let device = client.wgpu_device();
        surface.configure(device, &config);
        let depth_texture = create_depth_texture(device, width, height);
        let depth_view = depth_texture.create_view(&wgpu::TextureViewDescriptor::default());

        Ok(Self {
            surface,
            config,
            depth_texture,
            depth_view,
            client,
        })
    }

    /// Returns the configured swapchain [`wgpu::TextureFormat`].
    #[inline]
    pub const fn format(&self) -> wgpu::TextureFormat {
        self.config.format
    }

    /// Returns the current surface `(width, height)` in pixels.
    #[inline]
    pub const fn size(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }

    /// Returns the underlying `numr` [`WgpuClient`].
    #[inline]
    pub const fn client(&self) -> &WgpuClient {
        &self.client
    }

    /// Reconfigures the swapchain and depth attachment to `width x height`.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), ViewError> {
        if width == 0 || height == 0 {
            return Err(ViewError::InvalidViewport { width, height });
        }
        self.config.width = width;
        self.config.height = height;
        let device = self.client.wgpu_device();
        self.surface.configure(device, &self.config);
        self.depth_texture = create_depth_texture(device, width, height);
        self.depth_view = self
            .depth_texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        Ok(())
    }

    /// Acquires the next swapchain frame, renders `scene`, and presents it to the surface.
    pub fn render_frame(
        &mut self,
        pipeline: &WgpuScenePipeline,
        scene: &SceneMesh<WgpuRuntime>,
        camera: &OrbitCamera,
        section: Option<&SectionBox>,
    ) -> Result<(), ViewError> {
        if pipeline.config().color_format != self.config.format {
            return Err(ViewError::Wgpu(format!(
                "pipeline color_format {:?} does not match surface format {:?}",
                pipeline.config().color_format,
                self.config.format
            )));
        }

        let (frame, suboptimal) = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(tex) => (tex, false),
            wgpu::CurrentSurfaceTexture::Suboptimal(tex) => (tex, true),
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface
                    .configure(self.client.wgpu_device(), &self.config);
                return Err(ViewError::Wgpu(
                    "surface texture outdated or lost; swapchain reconfigured".to_owned(),
                ));
            }
            wgpu::CurrentSurfaceTexture::Timeout => {
                return Err(ViewError::Wgpu(
                    "surface texture acquisition timed out".to_owned(),
                ));
            }
            wgpu::CurrentSurfaceTexture::Occluded => {
                return Err(ViewError::Wgpu("surface is occluded".to_owned()));
            }
            wgpu::CurrentSurfaceTexture::Validation => {
                return Err(ViewError::Wgpu(
                    "surface texture validation error during acquisition".to_owned(),
                ));
            }
        };

        let color_view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder =
            self.client
                .wgpu_device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("aecr-view surface frame encoder"),
                });

        pipeline.encode_render_pass(
            &mut encoder,
            RenderTarget {
                color_view: &color_view,
                depth_view: &self.depth_view,
                width: self.config.width,
                height: self.config.height,
            },
            scene,
            camera,
            section,
        )?;

        self.client
            .wgpu_queue()
            .submit(std::iter::once(encoder.finish()));
        self.client.wgpu_queue().present(frame);

        if suboptimal {
            self.surface
                .configure(self.client.wgpu_device(), &self.config);
        }

        Ok(())
    }
}

fn storage_read_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::VERTEX,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: true },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

/// Creates a `Depth32Float` render-attachment texture sized `width x height` for [`WgpuScenePipeline`].
pub fn create_depth_texture(device: &wgpu::Device, width: u32, height: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("aecr-view depth"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: DEPTH_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    })
}

fn lookup_storage_buffer(
    tensor: &Tensor<WgpuRuntime>,
    expected_dtype: DType,
    label: &str,
) -> Result<std::sync::Arc<wgpu::Buffer>, ViewError> {
    if tensor.dtype() != expected_dtype {
        return Err(ViewError::InvalidScene(format!(
            "tensor '{label}' dtype mismatch: expected {expected_dtype}, got {}",
            tensor.dtype()
        )));
    }
    if !tensor.is_contiguous() || tensor.offset() != 0 {
        return Err(ViewError::InvalidScene(format!(
            "tensor '{label}' must be contiguous with offset 0 for zero-copy wgpu binding"
        )));
    }
    get_buffer(tensor.ptr()).ok_or_else(|| {
        ViewError::Wgpu(format!(
            "missing wgpu storage buffer for tensor '{label}' (ptr={})",
            tensor.ptr()
        ))
    })
}

#[cfg(test)]
mod tests {
    use std::f64::consts::FRAC_PI_4;

    use aecr_pig::{
        ActorId, CadrGeometryCache, Command, CommandBus, ContentHash, ElementGuid, NodeId,
        NodeKind, NodePayload, PigNode,
    };
    use numr::runtime::wgpu::{WgpuClient, WgpuDevice, WgpuRuntime};

    use super::{FrameUniforms, RenderMode, RendererConfig, WgpuScenePipeline};
    use crate::camera::{OrbitCamera, ProjectionMode};
    use crate::error::ViewError;
    use crate::scene::SceneBuilder;
    use crate::section::{FACE_MAX_Z, SectionBox};

    #[test]
    fn wgsl_shader_and_uniform_layout_are_valid() {
        let wgsl = include_str!("shaders/aecr.wgsl");
        assert!(wgsl.contains("fn vs_main(@builtin(vertex_index) vidx: u32)"));
        assert!(wgsl.contains("fn fs_main("));
        for binding in 0..=6 {
            assert!(wgsl.contains(&format!("@binding({binding})")));
        }
        assert_eq!(std::mem::size_of::<FrameUniforms>(), 288);
    }

    #[test]
    fn offscreen_wgpu_pipeline_renders_when_adapter_present() -> Result<(), ViewError> {
        let device = WgpuDevice::new(0);
        let Ok(client) = WgpuClient::new(device.clone()) else {
            // CPU-only CI/VM host with no WebGPU adapter: shader & layout validated above.
            return Ok(());
        };

        let mut bus = CommandBus::new();
        let _ = bus.apply(
            ActorId::new("view-test"),
            1,
            Command::UpsertNode {
                node: PigNode {
                    id: NodeId(1),
                    guid: ElementGuid::from_seed(b"wgpu-box-1"),
                    name: "slab".to_owned(),
                    kind: NodeKind::SolidFeature,
                    inputs: Vec::new(),
                    anchors: Vec::new(),
                    payload: NodePayload::BoxSolid {
                        origin: [-1.0, -1.0, 0.0],
                        size: [2.0, 2.0, 2.0],
                    },
                    content_hash: ContentHash::ZERO,
                },
            },
        )?;

        let snapshot = bus.snapshot();
        let mut cache = CadrGeometryCache::new();
        let _ = cache.eval_dirty(bus.graph())?;

        let scene = SceneBuilder::new(&snapshot, &cache).build::<WgpuRuntime>(&device)?;
        let mut cam = OrbitCamera::new(
            [0.0, 0.0, 1.0],
            FRAC_PI_4,
            0.45,
            8.0,
            ProjectionMode::Perspective {
                fov_y_rad: FRAC_PI_4,
            },
        )?;
        cam.fit_bounds(scene.world_bounds, 1.0)?;

        let mut sbox = SectionBox::from_aabb(scene.world_bounds)?;
        sbox.set_face_offset(FACE_MAX_Z, 1.5)?;

        let mut pipeline = WgpuScenePipeline::new(
            &client,
            RendererConfig {
                mode: RenderMode::DiffOverlay,
                ..RendererConfig::default()
            },
        );
        // Non-256-aligned width (37 px) verifies 256-byte padded row stride stripping.
        let rgba = pipeline.render_to_rgba8(&scene, &cam, Some(&sbox), 37, 29)?;
        assert_eq!(rgba.len(), 37 * 29 * 4);

        pipeline.set_config(RendererConfig {
            mode: RenderMode::Wireframe,
            ..RendererConfig::default()
        })?;
        let wire_rgba = pipeline.render_to_rgba8(&scene, &cam, None, 37, 29)?;
        assert_eq!(wire_rgba.len(), 37 * 29 * 4);
        assert_ne!(rgba, wire_rgba);
        Ok(())
    }
}
