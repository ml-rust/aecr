//! Architectural lighting presets, hemisphere IBL, GGX-lite specular, analytic contact AO,
//! and ACES filmic tone mapping shared between CPU shading previews and `shaders/aecr.wgsl`.

use std::f32::consts::PI;

use serde::{Deserialize, Serialize};

const DEFAULT_UP: [f32; 3] = [0.0, 0.0, 1.0];
const DEFAULT_SUN_DIR: [f32; 3] = [0.42, 0.56, 0.71];
const ARCH_ROUGHNESS: f32 = 0.45;
const ARCH_F0: f32 = 0.04;
const GROUND_AO_HEIGHT_M: f32 = 1.5;

/// Architectural lighting, hemisphere IBL, analytic contact AO, and exposure configuration.
///
/// Uses `aecr-view`'s Z-up world coordinate convention (`+Z` sky zenith, `-Z` ground nadir,
/// `z = 0` architectural ground plane).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LightingConfig {
    /// Directional key sun vector pointing from the surface toward the sun (world Z-up).
    pub sun_direction: [f32; 3],
    /// Linear RGB color of the directional sun light.
    pub sun_color: [f32; 3],
    /// Scalar intensity multiplier for the directional sun contribution.
    pub sun_intensity: f32,
    /// Linear RGB sky-dome hemisphere color for upward-facing normals (`+Z`).
    pub sky_color: [f32; 3],
    /// Linear RGB ground-bounce hemisphere color for downward-facing normals (`-Z`).
    pub ground_color: [f32; 3],
    /// Analytic ground-plane and crevice contact AO strength in `[0.0, 1.0]`.
    pub ao_strength: f32,
    /// Pre-tonemap exposure multiplier applied before ACES filmic tone mapping.
    pub exposure: f32,
}

impl LightingConfig {
    /// Crisp afternoon architectural daylight with cool sky fill and warm-neutral sun.
    #[must_use]
    pub const fn daylight_architectural() -> Self {
        Self {
            sun_direction: DEFAULT_SUN_DIR,
            sun_color: [1.0, 0.97, 0.92],
            sun_intensity: 1.35,
            sky_color: [0.42, 0.54, 0.72],
            ground_color: [0.22, 0.21, 0.19],
            ao_strength: 0.45,
            exposure: 1.0,
        }
    }

    /// Soft, diffused overcast studio lighting for neutral architectural clay and material review.
    #[must_use]
    pub const fn overcast_studio() -> Self {
        Self {
            sun_direction: [0.25, 0.35, 0.90],
            sun_color: [0.95, 0.97, 1.0],
            sun_intensity: 0.55,
            sky_color: [0.62, 0.65, 0.70],
            ground_color: [0.30, 0.30, 0.31],
            ao_strength: 0.55,
            exposure: 1.05,
        }
    }

    /// Low-angle warm golden-hour sunlight paired with cool twilight sky fill.
    #[must_use]
    pub const fn golden_hour() -> Self {
        Self {
            sun_direction: [0.78, 0.52, 0.35],
            sun_color: [1.0, 0.68, 0.38],
            sun_intensity: 1.55,
            sky_color: [0.28, 0.38, 0.62],
            ground_color: [0.24, 0.18, 0.14],
            ao_strength: 0.50,
            exposure: 1.0,
        }
    }
}

impl Default for LightingConfig {
    fn default() -> Self {
        Self::daylight_architectural()
    }
}

/// Directional shadow-map and 3x3 Percentage-Closer Filtering (PCF) configuration.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ShadowMapConfig {
    /// Enables directional shadow-map visibility attenuation when `true`.
    pub enabled: bool,
    /// Square shadow-map texture resolution in texels (e.g. `1024` or `2048`).
    pub resolution: u32,
    /// Base depth comparison bias in `[0.0, 1.0]` NDC depth units to suppress shadow acne.
    pub bias: f32,
    /// 3x3 PCF filter kernel radius multiplier in shadow-map texels.
    pub pcf_radius: f32,
    /// Column-major orthographic light-space view-projection matrix (`WebGPU [0, 1]` Z range).
    pub light_view_proj: [[f32; 4]; 4],
}

impl Default for ShadowMapConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            resolution: 2048,
            bias: 0.002,
            pcf_radius: 1.0,
            light_view_proj: compute_directional_light_matrix(
                DEFAULT_SUN_DIR,
                [-25.0, -25.0, 0.0],
                [25.0, 25.0, 25.0],
            ),
        }
    }
}

/// Screen-Space Ambient Occlusion (SSAO) hemisphere cavity pass configuration.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SsaoConfig {
    /// Enables SSAO cavity attenuation when `true`.
    pub enabled: bool,
    /// World-space hemisphere sampling radius in meters.
    pub radius_m: f32,
    /// Self-occlusion depth bias in meters.
    pub bias: f32,
    /// Occlusion darkening strength in `[0.0, 1.0]`.
    pub intensity: f32,
    /// Maximum number of hemisphere kernel samples evaluated per fragment.
    pub sample_count: u32,
}

impl Default for SsaoConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            radius_m: 0.75,
            bias: 0.025,
            intensity: 0.65,
            sample_count: 16,
        }
    }
}

/// Pure-data metallic-roughness PBR material description for architectural surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MaterialPbr {
    /// Linear RGBA base color (`[r, g, b, a]`), with alpha in `[0.0, 1.0]`.
    pub base_color_rgba: [f32; 4],
    /// Microfacet roughness in `[0.04, 1.0]` (clamped on evaluation).
    pub roughness: f32,
    /// Metallic factor in `[0.0, 1.0]` (`0.0` dielectric, `1.0` bare metal; clamped on evaluation).
    pub metallic: f32,
    /// Tangent-space normal-map perturbation scale in `[0.0, 2.0]` (clamped on evaluation).
    pub normal_strength: f32,
}

impl MaterialPbr {
    /// Matte architectural cast-in-place concrete.
    #[must_use]
    pub const fn concrete() -> Self {
        Self {
            base_color_rgba: [0.64, 0.63, 0.60, 1.0],
            roughness: 0.85,
            metallic: 0.0,
            normal_strength: 1.1,
        }
    }

    /// Brushed structural steel with metallic Fresnel reflectance.
    #[must_use]
    pub const fn structural_steel() -> Self {
        Self {
            base_color_rgba: [0.56, 0.59, 0.63, 1.0],
            roughness: 0.28,
            metallic: 0.92,
            normal_strength: 0.8,
        }
    }

    /// Warm satin-finished architectural timber.
    #[must_use]
    pub const fn timber() -> Self {
        Self {
            base_color_rgba: [0.58, 0.39, 0.23, 1.0],
            roughness: 0.62,
            metallic: 0.0,
            normal_strength: 1.0,
        }
    }

    /// Smooth low-roughness architectural glazing with translucent alpha.
    #[must_use]
    pub const fn architectural_glass() -> Self {
        Self {
            base_color_rgba: [0.76, 0.86, 0.90, 0.32],
            roughness: 0.06,
            metallic: 0.0,
            normal_strength: 0.5,
        }
    }

    /// Returns a copy of this material with `roughness` clamped to `[0.04, 1.0]`,
    /// `metallic` clamped to `[0.0, 1.0]`, and `normal_strength` clamped to `[0.0, 2.0]`.
    #[inline]
    #[must_use]
    pub fn sanitized(self) -> Self {
        Self {
            base_color_rgba: [
                self.base_color_rgba[0].max(0.0),
                self.base_color_rgba[1].max(0.0),
                self.base_color_rgba[2].max(0.0),
                self.base_color_rgba[3].clamp(0.0, 1.0),
            ],
            roughness: self.roughness.clamp(0.04, 1.0),
            metallic: self.metallic.clamp(0.0, 1.0),
            normal_strength: self.normal_strength.clamp(0.0, 2.0),
        }
    }
}

impl Default for MaterialPbr {
    fn default() -> Self {
        Self {
            base_color_rgba: [0.78, 0.77, 0.74, 1.0],
            roughness: 0.45,
            metallic: 0.0,
            normal_strength: 1.0,
        }
    }
}

/// Computes a tight column-major orthographic directional light view-projection matrix
/// (WebGPU `[0, 1]` depth range) framing the scene AABB `[scene_min, scene_max]` along `sun_dir`.
///
/// `sun_dir` points from the scene toward the sun; surfaces closer to the sun map to smaller
/// light-space depth values near `0.0` and receivers farther away map toward `1.0`.
#[must_use]
pub fn compute_directional_light_matrix(
    sun_dir: [f32; 3],
    scene_min: [f32; 3],
    scene_max: [f32; 3],
) -> [[f32; 4]; 4] {
    let l = safe_normalize(sun_dir, DEFAULT_SUN_DIR);
    let forward = [-l[0], -l[1], -l[2]];
    let up_ref = if l[2].abs() > 0.99 {
        [0.0, 1.0, 0.0]
    } else {
        DEFAULT_UP
    };
    let right = safe_normalize(cross3(forward, up_ref), [1.0, 0.0, 0.0]);
    let up = cross3(right, forward);

    let lo = [
        scene_min[0].min(scene_max[0]),
        scene_min[1].min(scene_max[1]),
        scene_min[2].min(scene_max[2]),
    ];
    let hi = [
        scene_min[0].max(scene_max[0]),
        scene_min[1].max(scene_max[1]),
        scene_min[2].max(scene_max[2]),
    ];
    let center = [
        0.5 * (lo[0] + hi[0]),
        0.5 * (lo[1] + hi[1]),
        0.5 * (lo[2] + hi[2]),
    ];

    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    let mut min_z = f32::INFINITY;
    let mut max_z = f32::NEG_INFINITY;

    for ix in 0..2 {
        for iy in 0..2 {
            for iz in 0..2 {
                let corner = [
                    if ix == 0 { lo[0] } else { hi[0] },
                    if iy == 0 { lo[1] } else { hi[1] },
                    if iz == 0 { lo[2] } else { hi[2] },
                ];
                let rel = [
                    corner[0] - center[0],
                    corner[1] - center[1],
                    corner[2] - center[2],
                ];
                let vx = dot3(rel, right);
                let vy = dot3(rel, up);
                let vz = dot3(rel, forward);
                min_x = min_x.min(vx);
                max_x = max_x.max(vx);
                min_y = min_y.min(vy);
                max_y = max_y.max(vy);
                min_z = min_z.min(vz);
                max_z = max_z.max(vz);
            }
        }
    }

    let max_span = (max_x - min_x)
        .max(max_y - min_y)
        .max(max_z - min_z)
        .max(1.0);
    let pad = max_span * 0.02 + 0.05;
    min_x -= pad;
    max_x += pad;
    min_y -= pad;
    max_y += pad;
    min_z -= pad;
    max_z += pad;

    let inv_x = 1.0 / (max_x - min_x).max(1e-5);
    let inv_y = 1.0 / (max_y - min_y).max(1e-5);
    let inv_z = 1.0 / (max_z - min_z).max(1e-5);

    let sx = 2.0 * inv_x;
    let sy = 2.0 * inv_y;
    let sz = inv_z;

    let tx = -(max_x + min_x) * inv_x - sx * dot3(center, right);
    let ty = -(max_y + min_y) * inv_y - sy * dot3(center, up);
    let tz = -min_z * inv_z - sz * dot3(center, forward);

    [
        [sx * right[0], sy * up[0], sz * forward[0], 0.0],
        [sx * right[1], sy * up[1], sz * forward[1], 0.0],
        [sx * right[2], sy * up[2], sz * forward[2], 0.0],
        [tx, ty, tz, 1.0],
    ]
}

/// Evaluates directional shadow visibility in `[0.0, 1.0]` using a 3x3 Percentage-Closer Filtering
/// (PCF) kernel over a row-major `resolution x resolution` depth buffer `shadow_map`.
///
/// Returns `1.0` when fully lit (or outside the shadow frustum / disabled) and `0.0` in full shadow.
#[must_use]
pub fn evaluate_pcf3x3_shadow(
    world_pos: [f32; 3],
    normal: [f32; 3],
    sun_dir: [f32; 3],
    shadow_map: &[f32],
    cfg: &ShadowMapConfig,
) -> f32 {
    if !cfg.enabled || cfg.resolution == 0 {
        return 1.0;
    }
    let res = cfg.resolution as usize;
    let Some(expected_len) = res.checked_mul(res) else {
        return 1.0;
    };
    if shadow_map.len() < expected_len {
        return 1.0;
    }

    let clip = mul_mat4_vec4(
        cfg.light_view_proj,
        [world_pos[0], world_pos[1], world_pos[2], 1.0],
    );
    if !clip[3].is_finite() || clip[3].abs() < 1e-6 {
        return 1.0;
    }
    let inv_w = 1.0 / clip[3];
    let ndc_x = clip[0] * inv_w;
    let ndc_y = clip[1] * inv_w;
    let receiver_depth = clip[2] * inv_w;

    let u = 0.5 * ndc_x + 0.5;
    let v = 0.5 - 0.5 * ndc_y;
    if !(0.0..=1.0).contains(&u)
        || !(0.0..=1.0).contains(&v)
        || !(0.0..=1.0).contains(&receiver_depth)
    {
        return 1.0;
    }

    let n = safe_normalize(normal, DEFAULT_UP);
    let l = safe_normalize(sun_dir, DEFAULT_SUN_DIR);
    let ndotl = dot3(n, l).clamp(0.0, 1.0);
    let slope_bias = cfg.bias.max(0.0) * (1.0 - ndotl).max(0.15);
    let radius = cfg.pcf_radius.max(0.0);
    let texel = 1.0 / (cfg.resolution as f32);

    let mut lit_taps = 0.0_f32;
    for dy in -1_i32..=1 {
        for dx in -1_i32..=1 {
            let su = (u + (dx as f32) * radius * texel).clamp(0.0, 1.0);
            let sv = (v + (dy as f32) * radius * texel).clamp(0.0, 1.0);
            let ix = ((su * ((res - 1) as f32)).round() as usize).min(res - 1);
            let iy = ((sv * ((res - 1) as f32)).round() as usize).min(res - 1);
            let sampled_depth = shadow_map[iy * res + ix];
            if receiver_depth - slope_bias <= sampled_depth {
                lit_taps += 1.0;
            }
        }
    }

    lit_taps / 9.0
}

/// Evaluates an SSAO cavity attenuation factor in `[0.0, 1.0]` from signed neighborhood depth
/// deltas (positive when a neighbor occluder is closer/higher than `world_pos` along the local
/// hemisphere) matching `evaluate_ssao_cavity` in `shaders/aecr.wgsl`.
#[must_use]
pub fn evaluate_ssao_factor(
    world_pos: [f32; 3],
    normal: [f32; 3],
    neighbor_depths: &[f32],
    cfg: &SsaoConfig,
) -> f32 {
    if !cfg.enabled || cfg.intensity <= 0.0 || cfg.sample_count == 0 {
        return 1.0;
    }
    let radius = cfg.radius_m.max(1e-4);
    let bias = cfg.bias.max(0.0);
    let intensity = cfg.intensity.clamp(0.0, 1.0);
    let n = safe_normalize(normal, DEFAULT_UP);
    let hemi_t = (0.5 * n[2] + 0.5).clamp(0.0, 1.0);

    // Fallback to analytic ground-cavity factor when no neighborhood depth samples are provided.
    if neighbor_depths.is_empty() {
        let ground_contact = smoothstep(0.0, radius, world_pos[2].max(0.0));
        let cavity = (1.0 - ground_contact) * (1.0 - 0.35 * hemi_t);
        return (1.0 - cavity * intensity).clamp(0.0, 1.0);
    }

    let count = neighbor_depths.len().min(cfg.sample_count as usize);
    let mut occlusion = 0.0_f32;
    for &delta in neighbor_depths.iter().take(count) {
        if delta.is_finite() && delta > bias {
            let range_check = smoothstep(0.0, 1.0, radius / (delta.abs() + 1e-4));
            let depth_weight = ((delta - bias) / radius).clamp(0.0, 1.0);
            occlusion += range_check * depth_weight;
        }
    }
    let avg_occ = (occlusion / (count as f32)).clamp(0.0, 1.0);
    (1.0 - avg_occ * intensity).clamp(0.0, 1.0)
}

/// Evaluates the architectural PBR-lite shading model modulated by directional `shadow_factor`
/// (`[0, 1]`) and `ssao_factor` (`[0, 1]`).
#[must_use]
pub fn evaluate_architectural_shading_with_passes(
    normal: [f32; 3],
    world_pos: [f32; 3],
    base_color: [f32; 3],
    lighting: &LightingConfig,
    shadow_factor: f32,
    ssao_factor: f32,
) -> [f32; 3] {
    let n = safe_normalize(normal, DEFAULT_UP);
    let l = safe_normalize(lighting.sun_direction, DEFAULT_SUN_DIR);
    let v = DEFAULT_UP;
    let h = safe_normalize([l[0] + v[0], l[1] + v[1], l[2] + v[2]], DEFAULT_UP);

    let hemi_t = (0.5 * n[2] + 0.5).clamp(0.0, 1.0);
    let hemi_ibl = mix3(lighting.ground_color, lighting.sky_color, hemi_t);

    let ao = analytic_contact_ao(world_pos[2], hemi_t, lighting.ao_strength)
        * ssao_factor.clamp(0.0, 1.0);
    let vis = shadow_factor.clamp(0.0, 1.0);

    let ndotl = dot3(n, l).max(0.0);
    let ndoth = dot3(n, h).max(0.0);
    let vdoth = dot3(v, h).max(0.0);

    let sun_intensity = lighting.sun_intensity.max(0.0);
    let sun_rad = [
        lighting.sun_color[0].max(0.0) * sun_intensity,
        lighting.sun_color[1].max(0.0) * sun_intensity,
        lighting.sun_color[2].max(0.0) * sun_intensity,
    ];

    let alpha = ARCH_ROUGHNESS * ARCH_ROUGHNESS;
    let alpha2 = alpha * alpha;
    let denom = ndoth * ndoth * (alpha2 - 1.0) + 1.0;
    let d_ggx = alpha2 / (PI * denom * denom).max(1e-6);
    let f_schlick = ARCH_F0 + (1.0 - ARCH_F0) * (1.0 - vdoth).clamp(0.0, 1.0).powi(5);
    let spec_weight = d_ggx * f_schlick * 0.25 * ndotl * vis;

    let exposure = lighting.exposure.max(0.0);
    let hdr = [
        (base_color[0].max(0.0) * (hemi_ibl[0].max(0.0) * ao + sun_rad[0] * ndotl * vis)
            + sun_rad[0] * spec_weight)
            * exposure,
        (base_color[1].max(0.0) * (hemi_ibl[1].max(0.0) * ao + sun_rad[1] * ndotl * vis)
            + sun_rad[1] * spec_weight)
            * exposure,
        (base_color[2].max(0.0) * (hemi_ibl[2].max(0.0) * ao + sun_rad[2] * ndotl * vis)
            + sun_rad[2] * spec_weight)
            * exposure,
    ];

    aces_tonemap(hdr)
}

/// Applies the Narkowicz ACES filmic tone-mapping curve to a linear HDR RGB color.
///
/// Negative channels are clamped to `0.0`; output channels are bounded in `[0.0, 1.0]`.
#[inline]
#[must_use]
pub fn aces_tonemap(hdr_rgb: [f32; 3]) -> [f32; 3] {
    [
        aces_channel(hdr_rgb[0]),
        aces_channel(hdr_rgb[1]),
        aces_channel(hdr_rgb[2]),
    ]
}

/// Evaluates the architectural PBR-lite shading model on CPU matching `shaders/aecr.wgsl`.
///
/// Combines Z-up hemisphere IBL (`mix(ground_color, sky_color, 0.5 * n.z + 0.5)`),
/// directional sun Lambertian diffuse, GGX-lite architectural specular highlight,
/// analytic ground-plane and crevice contact AO, and ACES filmic tone mapping.
#[must_use]
pub fn evaluate_architectural_shading(
    normal: [f32; 3],
    world_pos: [f32; 3],
    base_color: [f32; 3],
    lighting: &LightingConfig,
) -> [f32; 3] {
    let n = safe_normalize(normal, DEFAULT_UP);
    let l = safe_normalize(lighting.sun_direction, DEFAULT_SUN_DIR);
    let v = DEFAULT_UP;
    let h = safe_normalize([l[0] + v[0], l[1] + v[1], l[2] + v[2]], DEFAULT_UP);

    let hemi_t = (0.5 * n[2] + 0.5).clamp(0.0, 1.0);
    let hemi_ibl = mix3(lighting.ground_color, lighting.sky_color, hemi_t);

    let ao = analytic_contact_ao(world_pos[2], hemi_t, lighting.ao_strength);

    let ndotl = dot3(n, l).max(0.0);
    let ndoth = dot3(n, h).max(0.0);
    let vdoth = dot3(v, h).max(0.0);

    let sun_intensity = lighting.sun_intensity.max(0.0);
    let sun_rad = [
        lighting.sun_color[0].max(0.0) * sun_intensity,
        lighting.sun_color[1].max(0.0) * sun_intensity,
        lighting.sun_color[2].max(0.0) * sun_intensity,
    ];

    let alpha = ARCH_ROUGHNESS * ARCH_ROUGHNESS;
    let alpha2 = alpha * alpha;
    let denom = ndoth * ndoth * (alpha2 - 1.0) + 1.0;
    let d_ggx = alpha2 / (PI * denom * denom).max(1e-6);
    let f_schlick = ARCH_F0 + (1.0 - ARCH_F0) * (1.0 - vdoth).clamp(0.0, 1.0).powi(5);
    let spec_weight = d_ggx * f_schlick * 0.25 * ndotl;

    let exposure = lighting.exposure.max(0.0);
    let hdr = [
        (base_color[0].max(0.0) * (hemi_ibl[0].max(0.0) * ao + sun_rad[0] * ndotl)
            + sun_rad[0] * spec_weight)
            * exposure,
        (base_color[1].max(0.0) * (hemi_ibl[1].max(0.0) * ao + sun_rad[1] * ndotl)
            + sun_rad[1] * spec_weight)
            * exposure,
        (base_color[2].max(0.0) * (hemi_ibl[2].max(0.0) * ao + sun_rad[2] * ndotl)
            + sun_rad[2] * spec_weight)
            * exposure,
    ];

    aces_tonemap(hdr)
}

/// Evaluates Cook-Torrance GGX physically based shading for a [`MaterialPbr`] surface under
/// [`LightingConfig`] with full directional visibility (`shadow_factor = 1.0`) and unoccluded
/// screen-space ambient occlusion (`ssao_factor = 1.0`).
#[must_use]
pub fn evaluate_pbr_shading(
    world_pos: [f32; 3],
    normal: [f32; 3],
    view_dir: [f32; 3],
    material: &MaterialPbr,
    lighting: &LightingConfig,
) -> [f32; 3] {
    evaluate_pbr_shading_with_passes(world_pos, normal, view_dir, material, lighting, 1.0, 1.0)
}

/// Evaluates Cook-Torrance GGX physically based shading for a [`MaterialPbr`] surface modulated
/// by directional `shadow_factor` (`[0, 1]`) and `ssao_factor` (`[0, 1]`).
///
/// Uses Trowbridge-Reitz GGX normal distribution, Smith-Schlick-GGX geometry attenuation,
/// Schlick Fresnel with `F0 = mix(0.04, albedo, metallic)`, energy-conserving diffuse weight
/// `kD = (1.0 - metallic) * (1.0 - F)`, Z-up hemisphere IBL, analytic contact AO, and ACES
/// filmic tone mapping.
#[must_use]
pub fn evaluate_pbr_shading_with_passes(
    world_pos: [f32; 3],
    normal: [f32; 3],
    view_dir: [f32; 3],
    material: &MaterialPbr,
    lighting: &LightingConfig,
    shadow_factor: f32,
    ssao_factor: f32,
) -> [f32; 3] {
    let mat = material.sanitized();
    let n = safe_normalize(normal, DEFAULT_UP);
    let l = safe_normalize(lighting.sun_direction, DEFAULT_SUN_DIR);
    let v = safe_normalize(view_dir, DEFAULT_UP);
    let h = safe_normalize([l[0] + v[0], l[1] + v[1], l[2] + v[2]], n);

    let albedo = [
        mat.base_color_rgba[0],
        mat.base_color_rgba[1],
        mat.base_color_rgba[2],
    ];
    let roughness = mat.roughness;
    let metallic = mat.metallic;
    let f0 = [
        mix1(ARCH_F0, albedo[0], metallic),
        mix1(ARCH_F0, albedo[1], metallic),
        mix1(ARCH_F0, albedo[2], metallic),
    ];

    let ndotl = dot3(n, l).max(0.0);
    let ndotv = dot3(n, v).max(1e-4);
    let ndoth = dot3(n, h).max(0.0);
    let vdoth = dot3(v, h).clamp(0.0, 1.0);

    // Trowbridge-Reitz GGX normal distribution.
    let alpha = roughness * roughness;
    let alpha2 = alpha * alpha;
    let denom_d = ndoth * ndoth * (alpha2 - 1.0) + 1.0;
    let d_ggx = alpha2 / (PI * denom_d * denom_d).max(1e-6);

    // Smith-Schlick-GGX geometry term for direct lighting.
    let k_direct = (roughness + 1.0) * (roughness + 1.0) * 0.125;
    let g_v = ndotv / (ndotv * (1.0 - k_direct) + k_direct).max(1e-6);
    let g_l = ndotl / (ndotl * (1.0 - k_direct) + k_direct).max(1e-6);
    let g_smith = g_v * g_l;

    // Schlick Fresnel.
    let fresnel_pow = (1.0 - vdoth).powi(5);
    let fresnel = [
        f0[0] + (1.0 - f0[0]) * fresnel_pow,
        f0[1] + (1.0 - f0[1]) * fresnel_pow,
        f0[2] + (1.0 - f0[2]) * fresnel_pow,
    ];

    let spec_denom = (4.0 * ndotv * ndotl).max(1e-4);
    let spec_coeff = (d_ggx * g_smith) / spec_denom;

    let sun_intensity = lighting.sun_intensity.max(0.0);
    let sun_rad = [
        lighting.sun_color[0].max(0.0) * sun_intensity,
        lighting.sun_color[1].max(0.0) * sun_intensity,
        lighting.sun_color[2].max(0.0) * sun_intensity,
    ];
    let vis = shadow_factor.clamp(0.0, 1.0);

    // Z-up hemisphere diffuse and roughness-attenuated specular IBL.
    let hemi_t = (0.5 * n[2] + 0.5).clamp(0.0, 1.0);
    let hemi_ibl = mix3(lighting.ground_color, lighting.sky_color, hemi_t);
    let ndotv_raw = dot3(n, v);
    let refl = safe_normalize(
        [
            2.0 * ndotv_raw * n[0] - v[0],
            2.0 * ndotv_raw * n[1] - v[1],
            2.0 * ndotv_raw * n[2] - v[2],
        ],
        DEFAULT_UP,
    );
    let refl_t = (0.5 * refl[2] + 0.5).clamp(0.0, 1.0);
    let refl_ibl = mix3(lighting.ground_color, lighting.sky_color, refl_t);

    let ibl_fresnel_pow = (1.0 - ndotv).clamp(0.0, 1.0).powi(5);
    let one_minus_r = 1.0 - roughness;
    let f_ibl = [
        f0[0] + (one_minus_r.max(f0[0]) - f0[0]) * ibl_fresnel_pow,
        f0[1] + (one_minus_r.max(f0[1]) - f0[1]) * ibl_fresnel_pow,
        f0[2] + (one_minus_r.max(f0[2]) - f0[2]) * ibl_fresnel_pow,
    ];
    let spec_ibl_scale = 1.0 - 0.5 * roughness;
    let ao = analytic_contact_ao(world_pos[2], hemi_t, lighting.ao_strength)
        * ssao_factor.clamp(0.0, 1.0);
    let exposure = lighting.exposure.max(0.0);

    let mut hdr = [0.0_f32; 3];
    for c in 0..3 {
        let kd = (1.0 - metallic) * (1.0 - fresnel[c]);
        let diffuse = kd * albedo[c] / PI;
        let specular = spec_coeff * fresnel[c];
        let direct = (diffuse + specular) * sun_rad[c] * ndotl * vis;

        let kd_ibl = (1.0 - metallic) * (1.0 - f_ibl[c]);
        let ambient = (kd_ibl * albedo[c] * hemi_ibl[c].max(0.0)
            + f_ibl[c] * refl_ibl[c].max(0.0) * spec_ibl_scale)
            * ao;

        hdr[c] = (ambient + direct) * exposure;
    }

    aces_tonemap(hdr)
}

#[inline]
fn analytic_contact_ao(world_z: f32, hemi_t: f32, ao_strength: f32) -> f32 {
    let strength = ao_strength.clamp(0.0, 1.0);
    let ground_contact = smoothstep(0.0, GROUND_AO_HEIGHT_M, world_z.max(0.0));
    let sky_openness = (0.35 + 0.65 * hemi_t).clamp(0.0, 1.0);
    let contact_factor = mix1(0.45, 1.0, ground_contact) * mix1(0.65, 1.0, sky_openness);
    mix1(1.0, contact_factor, strength)
}

#[inline]
fn aces_channel(x: f32) -> f32 {
    let v = x.max(0.0);
    let num = v * (2.51 * v + 0.03);
    let den = v * (2.43 * v + 0.59) + 0.14;
    (num / den).clamp(0.0, 1.0)
}

#[inline]
fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn mul_mat4_vec4(m: [[f32; 4]; 4], v: [f32; 4]) -> [f32; 4] {
    [
        m[0][0] * v[0] + m[1][0] * v[1] + m[2][0] * v[2] + m[3][0] * v[3],
        m[0][1] * v[0] + m[1][1] * v[1] + m[2][1] * v[2] + m[3][1] * v[3],
        m[0][2] * v[0] + m[1][2] * v[1] + m[2][2] * v[2] + m[3][2] * v[3],
        m[0][3] * v[0] + m[1][3] * v[1] + m[2][3] * v[2] + m[3][3] * v[3],
    ]
}

#[inline]
fn safe_normalize(v: [f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    let len = dot3(v, v).sqrt();
    if len.is_finite() && len > 1e-6 {
        [v[0] / len, v[1] / len, v[2] / len]
    } else {
        fallback
    }
}

#[inline]
fn mix1(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
fn mix3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        mix1(a[0], b[0], t),
        mix1(a[1], b[1], t),
        mix1(a[2], b[2], t),
    ]
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tests {
    use super::{
        LightingConfig, MaterialPbr, ShadowMapConfig, SsaoConfig, aces_tonemap,
        compute_directional_light_matrix, evaluate_architectural_shading,
        evaluate_architectural_shading_with_passes, evaluate_pbr_shading,
        evaluate_pbr_shading_with_passes, evaluate_pcf3x3_shadow, evaluate_ssao_factor,
    };

    fn luminance(rgb: [f32; 3]) -> f32 {
        0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]
    }

    #[test]
    fn lighting_presets_have_valid_finite_parameters() {
        let presets = [
            LightingConfig::daylight_architectural(),
            LightingConfig::overcast_studio(),
            LightingConfig::golden_hour(),
        ];
        assert_eq!(LightingConfig::default(), presets[0]);

        for cfg in presets {
            let dir_len = (cfg.sun_direction[0] * cfg.sun_direction[0]
                + cfg.sun_direction[1] * cfg.sun_direction[1]
                + cfg.sun_direction[2] * cfg.sun_direction[2])
                .sqrt();
            assert!(dir_len.is_finite() && dir_len > 0.1);
            assert!(cfg.sun_intensity > 0.0 && cfg.sun_intensity.is_finite());
            assert!((0.0..=1.0).contains(&cfg.ao_strength));
            assert!(cfg.exposure > 0.0 && cfg.exposure.is_finite());
            for ch in cfg
                .sun_color
                .into_iter()
                .chain(cfg.sky_color)
                .chain(cfg.ground_color)
            {
                assert!(ch.is_finite() && ch >= 0.0);
            }
        }

        // Golden hour sun is warmer (higher R/B ratio) than overcast studio.
        let golden = LightingConfig::golden_hour();
        let overcast = LightingConfig::overcast_studio();
        assert!(
            golden.sun_color[0] / golden.sun_color[2]
                > overcast.sun_color[0] / overcast.sun_color[2]
        );
        // Daylight sun is higher than golden hour sun.
        let daylight = LightingConfig::daylight_architectural();
        assert!(daylight.sun_direction[2] > golden.sun_direction[2]);
    }

    #[test]
    fn aces_tonemap_is_monotonic_and_bounded_in_unit_interval() {
        let samples = [-1.0_f32, 0.0, 0.05, 0.25, 0.5, 1.0, 2.5, 8.0, 50.0, 500.0];
        let mut prev = -1.0_f32;
        for s in samples {
            let mapped = aces_tonemap([s, s * 0.5, s * 2.0]);
            for ch in mapped {
                assert!((0.0..=1.0).contains(&ch));
                assert!(ch.is_finite());
            }
            assert!(mapped[0] >= prev);
            prev = mapped[0];
        }
        assert_eq!(aces_tonemap([0.0, 0.0, 0.0]), [0.0, 0.0, 0.0]);
        assert_eq!(aces_tonemap([-2.0, -0.5, 0.0]), [0.0, 0.0, 0.0]);
        // Moderate HDR white stays below 1.0 (does not wash out light architectural surfaces).
        let mid_bright = aces_tonemap([1.2, 1.2, 1.2]);
        assert!(mid_bright[0] > 0.75 && mid_bright[0] < 0.92);
    }

    #[test]
    fn hemisphere_ibl_distinguishes_sky_and_ground_normals() {
        let ibl_only = LightingConfig {
            sun_intensity: 0.0,
            sky_color: [0.20, 0.45, 0.90],
            ground_color: [0.60, 0.35, 0.15],
            ao_strength: 0.0,
            exposure: 1.0,
            ..LightingConfig::daylight_architectural()
        };
        let white = [1.0, 1.0, 1.0];
        let sky_facing =
            evaluate_architectural_shading([0.0, 0.0, 1.0], [0.0, 0.0, 5.0], white, &ibl_only);
        let ground_facing =
            evaluate_architectural_shading([0.0, 0.0, -1.0], [0.0, 0.0, 5.0], white, &ibl_only);

        // Upward normal picks up cool blue sky; downward normal picks up warm brown ground.
        assert!(sky_facing[2] > sky_facing[0]);
        assert!(ground_facing[0] > ground_facing[2]);
        assert!(sky_facing[2] > ground_facing[2]);
        assert!(ground_facing[0] > sky_facing[0]);
    }

    #[test]
    fn contact_ao_darkens_surfaces_near_ground_plane() {
        let cfg = LightingConfig {
            sun_intensity: 0.0,
            ao_strength: 0.8,
            ..LightingConfig::daylight_architectural()
        };
        let base = [0.78, 0.77, 0.74];
        let normal = [1.0, 0.0, 0.0];

        let at_ground = evaluate_architectural_shading(normal, [0.0, 0.0, 0.0], base, &cfg);
        let mid_height = evaluate_architectural_shading(normal, [0.0, 0.0, 0.75], base, &cfg);
        let elevated = evaluate_architectural_shading(normal, [0.0, 0.0, 5.0], base, &cfg);

        assert!(luminance(at_ground) < luminance(mid_height));
        assert!(luminance(mid_height) < luminance(elevated));

        // Disabling AO removes height-dependent darkening.
        let no_ao = LightingConfig {
            ao_strength: 0.0,
            ..cfg
        };
        let at_ground_no_ao = evaluate_architectural_shading(normal, [0.0, 0.0, 0.0], base, &no_ao);
        let elevated_no_ao = evaluate_architectural_shading(normal, [0.0, 0.0, 5.0], base, &no_ao);
        for (a, b) in at_ground_no_ao.into_iter().zip(elevated_no_ao) {
            assert!((a - b).abs() < 1e-6);
        }
    }

    #[test]
    fn directional_sun_and_specular_brighten_sunlit_surfaces() {
        let cfg = LightingConfig::daylight_architectural();
        let base = [0.78, 0.77, 0.74];
        let pos = [0.0, 0.0, 5.0];

        let sunlit = evaluate_architectural_shading(cfg.sun_direction, pos, base, &cfg);
        let backlit = evaluate_architectural_shading(
            [
                -cfg.sun_direction[0],
                -cfg.sun_direction[1],
                cfg.sun_direction[2],
            ],
            pos,
            base,
            &cfg,
        );
        assert!(luminance(sunlit) > luminance(backlit));
        for ch in sunlit.into_iter().chain(backlit) {
            assert!((0.0..=1.0).contains(&ch));
        }

        // Specular highlight lifts a dark surface when aligned with the sun/view half-vector.
        let no_ibl = LightingConfig {
            sky_color: [0.0, 0.0, 0.0],
            ground_color: [0.0, 0.0, 0.0],
            ao_strength: 0.0,
            ..cfg
        };
        let black = [0.0, 0.0, 0.0];
        let half_dir = [
            cfg.sun_direction[0],
            cfg.sun_direction[1],
            cfg.sun_direction[2] + 1.0,
        ];
        let spec_peak = evaluate_architectural_shading(half_dir, pos, black, &no_ibl);
        assert!(luminance(spec_peak) > 0.01);
    }

    #[test]
    fn wgsl_shader_source_contains_architectural_lighting_stages() {
        let wgsl = include_str!("shaders/aecr.wgsl");
        assert!(wgsl.contains("fn vs_main(@builtin(vertex_index) vidx: u32)"));
        assert!(wgsl.contains("fn fs_main("));
        assert!(wgsl.contains("fn aces_tonemap("));
        assert!(wgsl.contains("fn evaluate_architectural_shading("));
        assert!(wgsl.contains("fn sample_pcf3x3_shadow("));
        assert!(wgsl.contains("fn evaluate_ssao_cavity("));
        assert!(wgsl.contains("sun_dir_intensity"));
        assert!(wgsl.contains("sun_color_ao"));
        assert!(wgsl.contains("sky_color_exposure"));
        assert!(wgsl.contains("ground_color_pad"));
        for binding in 0..=6 {
            assert!(wgsl.contains(&format!("@binding({binding})")));
        }
    }

    #[test]
    fn directional_light_matrix_frames_scene_aabb_in_webgpu_ndc() {
        let sun = [0.42, 0.56, 0.71];
        let smin = [-10.0, -8.0, 0.0];
        let smax = [10.0, 8.0, 12.0];
        let mat = compute_directional_light_matrix(sun, smin, smax);

        for ix in 0..2 {
            for iy in 0..2 {
                for iz in 0..2 {
                    let p = [
                        if ix == 0 { smin[0] } else { smax[0] },
                        if iy == 0 { smin[1] } else { smax[1] },
                        if iz == 0 { smin[2] } else { smax[2] },
                    ];
                    let clip = super::mul_mat4_vec4(mat, [p[0], p[1], p[2], 1.0]);
                    assert!((-1.0..=1.0).contains(&clip[0]));
                    assert!((-1.0..=1.0).contains(&clip[1]));
                    assert!((0.0..=1.0).contains(&clip[2]));
                    assert!((clip[3] - 1.0).abs() < 1e-6);
                }
            }
        }

        // Higher point along +sun_dir must have strictly smaller depth (closer to sun).
        let low_clip = super::mul_mat4_vec4(mat, [0.0, 0.0, 0.0, 1.0]);
        let high_clip = super::mul_mat4_vec4(mat, [0.0, 0.0, 10.0, 1.0]);
        assert!(high_clip[2] < low_clip[2]);
    }

    #[test]
    fn pcf3x3_shadow_and_ssao_modulate_shading() {
        let sun = [0.0, 0.0, 1.0];
        let mat = compute_directional_light_matrix(sun, [-10.0, -10.0, 0.0], [10.0, 10.0, 10.0]);
        let cfg = ShadowMapConfig {
            enabled: true,
            resolution: 16,
            bias: 0.002,
            pcf_radius: 1.0,
            light_view_proj: mat,
        };

        // Fully open shadow map (depth = 1.0 everywhere) -> fully lit (1.0).
        let open_map = vec![1.0_f32; 16 * 16];
        let lit_vis =
            evaluate_pcf3x3_shadow([0.0, 0.0, 2.0], [0.0, 0.0, 1.0], sun, &open_map, &cfg);
        assert!((lit_vis - 1.0).abs() < 1e-6);

        // Occluding roof at depth = 0.05 everywhere -> fully shadowed (0.0).
        let shadowed_map = vec![0.05_f32; 16 * 16];
        let dark_vis =
            evaluate_pcf3x3_shadow([0.0, 0.0, 2.0], [0.0, 0.0, 1.0], sun, &shadowed_map, &cfg);
        assert!(dark_vis < 1e-6);

        // SSAO darkens cavities with closer occluder neighbors.
        let ssao_cfg = SsaoConfig::default();
        let open_ssao = evaluate_ssao_factor(
            [0.0, 0.0, 5.0],
            [0.0, 0.0, 1.0],
            &[-0.2, 0.0, 0.01, -0.5],
            &ssao_cfg,
        );
        let corner_ssao = evaluate_ssao_factor(
            [0.0, 0.0, 5.0],
            [0.0, 0.0, 1.0],
            &[0.35, 0.40, 0.50, 0.45],
            &ssao_cfg,
        );
        assert!((open_ssao - 1.0).abs() < 1e-6);
        assert!(corner_ssao < open_ssao && corner_ssao > 0.2);

        let lighting = LightingConfig::daylight_architectural();
        let base = [0.78, 0.77, 0.74];
        let full_lit = evaluate_architectural_shading_with_passes(
            [0.0, 0.0, 1.0],
            [0.0, 0.0, 5.0],
            base,
            &lighting,
            lit_vis,
            open_ssao,
        );
        let occluded = evaluate_architectural_shading_with_passes(
            [0.0, 0.0, 1.0],
            [0.0, 0.0, 5.0],
            base,
            &lighting,
            dark_vis,
            corner_ssao,
        );
        assert!(luminance(occluded) < luminance(full_lit));
    }

    #[test]
    fn pbr_presets_produce_distinct_responses_and_monotonic_pass_modulation() {
        let default_mat = MaterialPbr::default();
        assert_eq!(default_mat.base_color_rgba, [0.78, 0.77, 0.74, 1.0]);
        assert!((default_mat.roughness - 0.45).abs() < 1e-6);
        assert!((default_mat.metallic - 0.0).abs() < 1e-6);
        assert!((default_mat.normal_strength - 1.0).abs() < 1e-6);

        let concrete = MaterialPbr::concrete();
        let steel = MaterialPbr::structural_steel();
        let timber = MaterialPbr::timber();
        let glass = MaterialPbr::architectural_glass();
        let presets = [concrete, steel, timber, glass];

        let lighting = LightingConfig::daylight_architectural();
        let pos = [0.0, 0.0, 5.0];
        let view_dir = [0.0, 0.0, 1.0];
        let sun = super::safe_normalize(lighting.sun_direction, super::DEFAULT_SUN_DIR);
        let half_normal = super::safe_normalize(
            [
                sun[0] + view_dir[0],
                sun[1] + view_dir[1],
                sun[2] + view_dir[2],
            ],
            super::DEFAULT_UP,
        );
        let off_spec_view = [-0.8, -0.4, 0.45];

        let mut peak_lums = [0.0_f32; 4];
        let mut off_lums = [0.0_f32; 4];
        for (idx, mat) in presets.iter().enumerate() {
            let peak_rgb = evaluate_pbr_shading(pos, half_normal, view_dir, mat, &lighting);
            let peak_with_passes = evaluate_pbr_shading_with_passes(
                pos,
                half_normal,
                view_dir,
                mat,
                &lighting,
                1.0,
                1.0,
            );
            assert_eq!(peak_rgb, peak_with_passes);
            for ch in peak_rgb {
                assert!(ch.is_finite() && (0.0..=1.0).contains(&ch));
            }

            let off_rgb = evaluate_pbr_shading(pos, [0.0, 0.0, 1.0], off_spec_view, mat, &lighting);
            for ch in off_rgb {
                assert!(ch.is_finite() && (0.0..=1.0).contains(&ch));
            }
            peak_lums[idx] = luminance(peak_rgb);
            off_lums[idx] = luminance(off_rgb);
        }

        // All four presets produce distinct specular-aligned luminance responses.
        for i in 0..presets.len() {
            for j in (i + 1)..presets.len() {
                assert!(
                    (peak_lums[i] - peak_lums[j]).abs() > 1e-3,
                    "presets {i} and {j} had indistinguishable specular luminance: {} vs {}",
                    peak_lums[i],
                    peak_lums[j]
                );
            }
        }

        // Smooth glass and metallic steel show stronger specular lift than matte concrete.
        let concrete_lift = peak_lums[0] - off_lums[0];
        let steel_lift = peak_lums[1] - off_lums[1];
        let glass_lift = peak_lums[3] - off_lums[3];
        assert!(glass_lift > concrete_lift);
        assert!(steel_lift > concrete_lift);

        // Timber is warmer (higher R/B ratio) than concrete off-specular.
        let concrete_off =
            evaluate_pbr_shading(pos, [0.0, 0.0, 1.0], off_spec_view, &concrete, &lighting);
        let timber_off =
            evaluate_pbr_shading(pos, [0.0, 0.0, 1.0], off_spec_view, &timber, &lighting);
        assert!(timber_off[0] / timber_off[2] > concrete_off[0] / concrete_off[2]);

        // Clamping protects against out-of-range material parameters.
        let out_of_range = MaterialPbr {
            base_color_rgba: [0.5, 0.5, 0.5, 2.0],
            roughness: -1.0,
            metallic: 3.0,
            normal_strength: 5.0,
        };
        let clamped = MaterialPbr {
            base_color_rgba: [0.5, 0.5, 0.5, 1.0],
            roughness: 0.04,
            metallic: 1.0,
            normal_strength: 2.0,
        };
        assert_eq!(out_of_range.sanitized(), clamped);
        assert_eq!(
            evaluate_pbr_shading(pos, half_normal, view_dir, &out_of_range, &lighting),
            evaluate_pbr_shading(pos, half_normal, view_dir, &clamped, &lighting),
        );

        // Shadow and SSAO factors modulate luminance monotonically for every preset.
        let steps = [0.0_f32, 0.25, 0.5, 0.75, 1.0];
        for mat in presets {
            let mut prev_shadow_lum = -1.0_f32;
            for s in steps {
                let lum = luminance(evaluate_pbr_shading_with_passes(
                    pos,
                    [0.0, 0.0, 1.0],
                    off_spec_view,
                    &mat,
                    &lighting,
                    s,
                    1.0,
                ));
                assert!(lum >= prev_shadow_lum - 1e-6);
                prev_shadow_lum = lum;
            }
            let lum_shadow0 = luminance(evaluate_pbr_shading_with_passes(
                pos,
                [0.0, 0.0, 1.0],
                off_spec_view,
                &mat,
                &lighting,
                0.0,
                1.0,
            ));
            let lum_shadow1 = luminance(evaluate_pbr_shading_with_passes(
                pos,
                [0.0, 0.0, 1.0],
                off_spec_view,
                &mat,
                &lighting,
                1.0,
                1.0,
            ));
            assert!(lum_shadow1 > lum_shadow0);

            let mut prev_ssao_lum = -1.0_f32;
            for ao in steps {
                let lum = luminance(evaluate_pbr_shading_with_passes(
                    pos,
                    [0.0, 0.0, 1.0],
                    off_spec_view,
                    &mat,
                    &lighting,
                    0.5,
                    ao,
                ));
                assert!(lum >= prev_ssao_lum - 1e-6);
                prev_ssao_lum = lum;
            }
            let lum_ao0 = luminance(evaluate_pbr_shading_with_passes(
                pos,
                [0.0, 0.0, 1.0],
                off_spec_view,
                &mat,
                &lighting,
                0.5,
                0.0,
            ));
            let lum_ao1 = luminance(evaluate_pbr_shading_with_passes(
                pos,
                [0.0, 0.0, 1.0],
                off_spec_view,
                &mat,
                &lighting,
                0.5,
                1.0,
            ));
            assert!(lum_ao1 > lum_ao0);
        }
    }
}
