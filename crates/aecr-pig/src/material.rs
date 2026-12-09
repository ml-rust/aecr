//! Material registry and `matlr` adapter helpers for AEC/BIM elements.

use femr::core::MaterialKind;
use matlr::{ElasticLaw, MaterialRegistry, SolidMaterial};
use serde::{Deserialize, Serialize};

use crate::error::PigError;

const fn default_base_color_rgba() -> [f32; 4] {
    [0.8, 0.8, 0.8, 1.0]
}

const fn default_roughness() -> f32 {
    0.5
}

const fn default_normal_strength() -> f32 {
    1.0
}

/// Physically based rendering (PBR) material override specification for a PIG node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PbrMaterialSpec {
    /// Linear RGBA base color `[r, g, b, a]` with each channel in `[0.0, 1.0]`.
    #[serde(default = "default_base_color_rgba")]
    pub base_color_rgba: [f32; 4],
    /// Microfacet surface roughness in `[0.0, 1.0]`.
    #[serde(default = "default_roughness")]
    pub roughness: f32,
    /// Metallic factor in `[0.0, 1.0]`.
    #[serde(default)]
    pub metallic: f32,
    /// Normal map perturbation strength in `[0.0, 2.0]`.
    #[serde(default = "default_normal_strength")]
    pub normal_strength: f32,
    /// Optional procedural or atlas texture tag identifier.
    #[serde(default)]
    pub texture_atlas_tag: Option<String>,
}

impl Default for PbrMaterialSpec {
    fn default() -> Self {
        Self {
            base_color_rgba: default_base_color_rgba(),
            roughness: default_roughness(),
            metallic: 0.0,
            normal_strength: default_normal_strength(),
            texture_atlas_tag: None,
        }
    }
}

impl PbrMaterialSpec {
    /// Validates that all PBR scalar parameters are finite and within their canonical bounds.
    pub fn validate(&self) -> Result<(), PigError> {
        for (idx, &channel) in self.base_color_rgba.iter().enumerate() {
            if !channel.is_finite() || !(0.0..=1.0).contains(&channel) {
                return Err(PigError::InvalidParameter(format!(
                    "PbrMaterialSpec.base_color_rgba[{idx}] must be finite in [0.0, 1.0], got {channel}"
                )));
            }
        }
        if !self.roughness.is_finite() || !(0.0..=1.0).contains(&self.roughness) {
            return Err(PigError::InvalidParameter(format!(
                "PbrMaterialSpec.roughness must be finite in [0.0, 1.0], got {}",
                self.roughness
            )));
        }
        if !self.metallic.is_finite() || !(0.0..=1.0).contains(&self.metallic) {
            return Err(PigError::InvalidParameter(format!(
                "PbrMaterialSpec.metallic must be finite in [0.0, 1.0], got {}",
                self.metallic
            )));
        }
        if !self.normal_strength.is_finite() || !(0.0..=2.0).contains(&self.normal_strength) {
            return Err(PigError::InvalidParameter(format!(
                "PbrMaterialSpec.normal_strength must be finite in [0.0, 2.0], got {}",
                self.normal_strength
            )));
        }
        Ok(())
    }

    /// Constructs a [`PbrMaterialSpec`] from a [`SolidMaterial`]'s appearance properties.
    #[must_use]
    pub fn from_solid_material(mat: &SolidMaterial) -> Self {
        let [r, g, b] = mat.appearance.base_color_rgb;
        Self {
            base_color_rgba: [r, g, b, 1.0],
            roughness: mat.appearance.roughness,
            metallic: mat.appearance.metallic,
            normal_strength: default_normal_strength(),
            texture_atlas_tag: None,
        }
    }
}

/// Returns a deterministic [`MaterialRegistry`] preloaded with `matlr` built-in engineering presets.
#[must_use]
pub fn aec_material_registry() -> MaterialRegistry {
    MaterialRegistry::with_builtin_presets()
}

/// Resolves a canonical `matlr` preset ID or common BIM/EC2/EC3 grade string to a [`SolidMaterial`].
///
/// Lookup order:
/// 1. Exact or lowercase canonical `matlr` preset ID (for example `"concrete_c30_37"`, `"steel_s355"`).
/// 2. Case-insensitive match against registered [`matlr::AecProperties`] concrete grade or timber class.
/// 3. Normalized BIM/EC2/EC3 grade and material alias mapping (for example `"C25/30"`, `"C30/37"`,
///    `"C40/50"`, `"S275"`, `"S355"`, `"B500B"`, `"Al 6061"`, `"Timber"`, `"Glass"`).
#[must_use]
pub fn resolve_aec_material<'a>(
    registry: &'a MaterialRegistry,
    grade_or_id: &str,
) -> Option<&'a SolidMaterial> {
    let trimmed = grade_or_id.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some(mat) = registry.solid_by_str(trimmed) {
        return Some(mat);
    }

    let lower = trimmed.to_ascii_lowercase();
    if let Some(mat) = registry.solid_by_str(&lower) {
        return Some(mat);
    }

    for mat in registry.solids().values() {
        if let Some(ref aec) = mat.aec {
            if let Some(ref grade) = aec.concrete_grade
                && grade.eq_ignore_ascii_case(trimmed)
            {
                return Some(mat);
            }
            if let Some(ref class) = aec.timber_class
                && class.eq_ignore_ascii_case(trimmed)
            {
                return Some(mat);
            }
        }
    }

    let normalized = normalize_grade_key(&lower);
    let canonical_id = match normalized.as_str() {
        "c16/20"
        | "c20/25"
        | "c25/30"
        | "c28/35"
        | "c30/37"
        | "c32/40"
        | "c35/45"
        | "c40/50"
        | "c45/55"
        | "c50/60"
        | "c25"
        | "c30"
        | "c35"
        | "c40"
        | "concrete"
        | "normal weight concrete"
        | "rc" => "concrete_c30_37",
        "s235" | "s275" | "s355" | "s420" | "s460" | "b500a" | "b500b" | "b500c" | "h10"
        | "h12" | "h16" | "h20" | "h25" | "rebar" | "structural steel" | "steel" => "steel_s355",
        "ss304" | "ss 304" | "304" | "aisi 304" | "stainless" | "stainless steel" => "ss_304",
        "al 6061" | "al6061" | "6061" | "6061 t6" | "al 6061 t6" | "aluminum" | "aluminium"
        | "aluminum 6061" | "aluminum 6061 t6" => "al_6061_t6",
        "copper" | "cu" | "c110" | "c11000" => "copper_c110",
        "brass" | "c360" | "c36000" => "brass_c360",
        "titanium" | "ti 6al 4v" | "ti6al4v" => "ti_6al_4v",
        "timber" | "wood" | "softwood" | "c16" | "c20" | "c24" | "gl24h" | "timber c24" => {
            "timber_c24"
        }
        "clt" | "clt spruce" | "cross laminated timber" | "cl24h" => "clt_spruce",
        "glass" | "glazing" | "double glazing" | "low e" | "igu" | "glazing double low e" => {
            "glazing_double_lowe"
        }
        "insulation" | "mineral wool" | "rockwool" | "rock wool" => "mineral_wool",
        _ => return None,
    };

    registry.solid_by_str(canonical_id)
}

/// Converts a [`SolidMaterial`] elastic law and density into a validated `femr` [`MaterialKind`].
pub fn to_femr_material_kind(mat: &SolidMaterial) -> Result<MaterialKind, PigError> {
    let kind = match mat.elastic {
        ElasticLaw::Isotropic { e_pa, nu } => MaterialKind::Isotropic {
            elastic_modulus_pa: e_pa,
            poisson_ratio: nu,
            density_kg_m3: mat.density_kg_m3,
            thermal_coeff_per_k: mat.thermal.thermal_expansion_1_k,
        },
        ElasticLaw::Orthotropic {
            ex_pa,
            ey_pa,
            ez_pa,
            nu_xy,
            nu_yz,
            nu_xz,
            g_xy_pa,
            g_yz_pa,
            g_xz_pa,
        } => MaterialKind::Orthotropic {
            ex_pa,
            ey_pa,
            ez_pa,
            nu_xy,
            nu_yz,
            nu_xz,
            g_xy_pa,
            g_yz_pa,
            g_xz_pa,
            density_kg_m3: mat.density_kg_m3,
        },
    };
    kind.validate()?;
    Ok(kind)
}

/// Extracts linear RGBA base color from [`SolidMaterial::appearance`].
#[must_use]
pub fn material_pbr_rgba(mat: &SolidMaterial) -> [f32; 4] {
    let [r, g, b] = mat.appearance.base_color_rgb;
    [r, g, b, 1.0]
}

/// Extracts thermal conductivity in `W/(m*K)` from [`SolidMaterial::thermal`] when finite and positive.
#[must_use]
pub fn material_thermal_conductivity_w_mk(mat: &SolidMaterial) -> Option<f64> {
    let k = mat.thermal.conductivity_w_mk;
    if k.is_finite() && k > 0.0 {
        Some(k)
    } else {
        None
    }
}

fn normalize_grade_key(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = false;
    for ch in input.chars() {
        let mapped = match ch {
            '_' | '-' => ' ',
            other => other,
        };
        if mapped.is_ascii_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(mapped);
            prev_space = false;
        }
    }
    while out.ends_with(' ') {
        let _ = out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_canonical_presets_and_bim_grades() -> Result<(), String> {
        let reg = aec_material_registry();

        let cases = [
            ("concrete_c30_37", "concrete_c30_37"),
            ("C25/30", "concrete_c30_37"),
            ("C30/37", "concrete_c30_37"),
            ("C40/50", "concrete_c30_37"),
            ("steel_s355", "steel_s355"),
            ("S275", "steel_s355"),
            ("S355", "steel_s355"),
            ("B500B", "steel_s355"),
            ("Al 6061", "al_6061_t6"),
            ("al_6061_t6", "al_6061_t6"),
            ("Timber", "timber_c24"),
            ("C24", "timber_c24"),
            ("CLT", "clt_spruce"),
            ("Glass", "glazing_double_lowe"),
            ("Mineral Wool", "mineral_wool"),
        ];

        for (query, expected_id) in cases {
            let mat = resolve_aec_material(&reg, query)
                .ok_or_else(|| format!("expected `{query}` to resolve to `{expected_id}`"))?;
            assert_eq!(mat.id.as_str(), expected_id, "query `{query}`");
        }

        assert!(resolve_aec_material(&reg, "").is_none());
        assert!(resolve_aec_material(&reg, "unknown_grade_xyz").is_none());
        Ok(())
    }

    #[test]
    fn converts_isotropic_and_orthotropic_materials_to_femr() -> Result<(), String> {
        let reg = aec_material_registry();

        let steel =
            resolve_aec_material(&reg, "S355").ok_or_else(|| "missing S355 preset".to_owned())?;
        let steel_kind = to_femr_material_kind(steel).map_err(|e| e.to_string())?;
        match steel_kind {
            MaterialKind::Isotropic {
                elastic_modulus_pa,
                poisson_ratio,
                density_kg_m3,
                thermal_coeff_per_k,
            } => {
                assert!(elastic_modulus_pa > 0.0);
                assert!((elastic_modulus_pa - 210.0e9).abs() < 1.0);
                assert!((poisson_ratio - 0.30).abs() < 1e-12);
                assert!((density_kg_m3 - steel.density_kg_m3).abs() < 1e-12);
                assert!((thermal_coeff_per_k - steel.thermal.thermal_expansion_1_k).abs() < 1e-15);
            }
            MaterialKind::Orthotropic { .. } => {
                return Err("expected isotropic MaterialKind for S355".to_owned());
            }
        }

        let timber = resolve_aec_material(&reg, "Timber")
            .ok_or_else(|| "missing Timber preset".to_owned())?;
        let timber_kind = to_femr_material_kind(timber).map_err(|e| e.to_string())?;
        match timber_kind {
            MaterialKind::Orthotropic {
                ex_pa,
                ey_pa,
                ez_pa,
                density_kg_m3,
                ..
            } => {
                assert!(ex_pa > 0.0 && ey_pa > 0.0 && ez_pa > 0.0);
                assert!((ex_pa - 11.0e9).abs() < 1.0);
                assert!((density_kg_m3 - timber.density_kg_m3).abs() < 1e-12);
            }
            MaterialKind::Isotropic { .. } => {
                return Err("expected orthotropic MaterialKind for Timber".to_owned());
            }
        }

        Ok(())
    }

    #[test]
    fn extracts_pbr_rgba_and_thermal_conductivity() -> Result<(), String> {
        let reg = aec_material_registry();
        let concrete = resolve_aec_material(&reg, "C30/37")
            .ok_or_else(|| "missing C30/37 preset".to_owned())?;

        let rgba = material_pbr_rgba(concrete);
        assert_eq!(rgba[0], concrete.appearance.base_color_rgb[0]);
        assert_eq!(rgba[1], concrete.appearance.base_color_rgb[1]);
        assert_eq!(rgba[2], concrete.appearance.base_color_rgb[2]);
        assert_eq!(rgba[3], 1.0);

        let k = material_thermal_conductivity_w_mk(concrete)
            .ok_or_else(|| "missing thermal conductivity".to_owned())?;
        assert!((k - concrete.thermal.conductivity_w_mk).abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn pbr_material_spec_defaults_validation_and_solid_conversion() -> Result<(), String> {
        let default_spec = PbrMaterialSpec::default();
        default_spec.validate().map_err(|e| e.to_string())?;
        assert_eq!(default_spec.base_color_rgba, [0.8, 0.8, 0.8, 1.0]);
        assert_eq!(default_spec.roughness, 0.5);
        assert_eq!(default_spec.metallic, 0.0);
        assert_eq!(default_spec.normal_strength, 1.0);
        assert!(default_spec.texture_atlas_tag.is_none());

        let parsed: PbrMaterialSpec = serde_json::from_str("{}").map_err(|e| e.to_string())?;
        assert_eq!(parsed, default_spec);

        let reg = aec_material_registry();
        let steel =
            resolve_aec_material(&reg, "S355").ok_or_else(|| "missing S355 preset".to_owned())?;
        let from_steel = PbrMaterialSpec::from_solid_material(steel);
        from_steel.validate().map_err(|e| e.to_string())?;
        assert_eq!(
            from_steel.base_color_rgba,
            [
                steel.appearance.base_color_rgb[0],
                steel.appearance.base_color_rgb[1],
                steel.appearance.base_color_rgb[2],
                1.0,
            ]
        );
        assert_eq!(from_steel.roughness, steel.appearance.roughness);
        assert_eq!(from_steel.metallic, steel.appearance.metallic);

        let bad_cases = [
            PbrMaterialSpec {
                base_color_rgba: [-0.1, 0.5, 0.5, 1.0],
                ..PbrMaterialSpec::default()
            },
            PbrMaterialSpec {
                base_color_rgba: [0.5, f32::NAN, 0.5, 1.0],
                ..PbrMaterialSpec::default()
            },
            PbrMaterialSpec {
                roughness: 1.5,
                ..PbrMaterialSpec::default()
            },
            PbrMaterialSpec {
                metallic: -0.01,
                ..PbrMaterialSpec::default()
            },
            PbrMaterialSpec {
                normal_strength: 2.5,
                ..PbrMaterialSpec::default()
            },
            PbrMaterialSpec {
                normal_strength: f32::INFINITY,
                ..PbrMaterialSpec::default()
            },
        ];
        for bad in bad_cases {
            assert!(bad.validate().is_err());
        }
        Ok(())
    }
}
