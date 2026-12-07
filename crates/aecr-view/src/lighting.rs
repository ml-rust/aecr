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
    use super::{LightingConfig, aces_tonemap, evaluate_architectural_shading};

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
        assert!(wgsl.contains("sun_dir_intensity"));
        assert!(wgsl.contains("sun_color_ao"));
        assert!(wgsl.contains("sky_color_exposure"));
        assert!(wgsl.contains("ground_color_pad"));
        for binding in 0..=6 {
            assert!(wgsl.contains(&format!("@binding({binding})")));
        }
    }
}
