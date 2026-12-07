//! Embodied carbon and mass takeoff helpers backed by `matlr`.

use aecr_pig::{material_thermal_conductivity_w_mk, resolve_aec_material};
use matlr::MaterialRegistry;
use serde::{Deserialize, Serialize};

use crate::error::CostError;

/// Mass, embodied carbon, and thermal summary for a measured material volume.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MaterialTakeoffSummary {
    /// Canonical `matlr` material identifier.
    pub material_id: String,
    /// Human-readable material display name.
    pub display_name: String,
    /// Measured material volume in cubic meters (`m^3`).
    pub volume_m3: f64,
    /// Material mass density in `kg/m^3`.
    pub density_kg_m3: f64,
    /// Total material mass in kilograms (`volume_m3 * density_kg_m3`).
    pub mass_kg: f64,
    /// Total cradle-to-gate embodied carbon in `kg CO2e`.
    pub embodied_carbon_kg_co2e: f64,
    /// Thermal conductivity in `W/(m*K)` when available.
    pub thermal_conductivity_w_mk: Option<f64>,
}

/// Computes mass and cradle-to-gate embodied carbon for a material grade or preset ID and volume.
pub fn compute_material_takeoff(
    registry: &MaterialRegistry,
    grade_or_id: &str,
    volume_m3: f64,
) -> Result<MaterialTakeoffSummary, CostError> {
    if !volume_m3.is_finite() || volume_m3 < 0.0 {
        return Err(CostError::InvalidGeometry {
            element_id: grade_or_id.to_owned(),
            reason: format!("volume_m3 must be finite and >= 0.0, got {volume_m3}"),
        });
    }

    let mat =
        resolve_aec_material(registry, grade_or_id).ok_or_else(|| CostError::InvalidGeometry {
            element_id: grade_or_id.to_owned(),
            reason: format!("unknown material grade or preset id '{grade_or_id}'"),
        })?;

    let aec = mat.aec.as_ref().ok_or_else(|| CostError::InvalidGeometry {
        element_id: mat.id.as_str().to_owned(),
        reason: format!(
            "material '{}' has no AEC embodied carbon properties",
            mat.id
        ),
    })?;

    let mass_kg = volume_m3 * mat.density_kg_m3;
    let embodied_carbon_kg_co2e = mass_kg * aec.embodied_carbon_kg_co2e_per_kg;

    Ok(MaterialTakeoffSummary {
        material_id: mat.id.as_str().to_owned(),
        display_name: mat.name.clone(),
        volume_m3,
        density_kg_m3: mat.density_kg_m3,
        mass_kg,
        embodied_carbon_kg_co2e,
        thermal_conductivity_w_mk: material_thermal_conductivity_w_mk(mat),
    })
}

#[cfg(test)]
mod tests {
    use aecr_pig::aec_material_registry;

    use super::*;

    #[test]
    fn computes_exact_mass_and_embodied_carbon_for_concrete_and_steel() -> Result<(), String> {
        let reg = aec_material_registry();

        let concrete = compute_material_takeoff(&reg, "C30/37", 12.5).map_err(|e| e.to_string())?;
        assert_eq!(concrete.material_id, "concrete_c30_37");
        assert!((concrete.density_kg_m3 - 2_400.0).abs() < 1e-12);
        assert!((concrete.mass_kg - (12.5 * 2_400.0)).abs() < 1e-9);
        assert!((concrete.embodied_carbon_kg_co2e - (12.5 * 2_400.0 * 0.13)).abs() < 1e-9);
        assert_eq!(concrete.thermal_conductivity_w_mk, Some(1.65));

        let steel = compute_material_takeoff(&reg, "S355", 2.0).map_err(|e| e.to_string())?;
        assert_eq!(steel.material_id, "steel_s355");
        assert!((steel.density_kg_m3 - 7_850.0).abs() < 1e-12);
        assert!((steel.mass_kg - (2.0 * 7_850.0)).abs() < 1e-9);
        assert!((steel.embodied_carbon_kg_co2e - (2.0 * 7_850.0 * 1.55)).abs() < 1e-9);
        assert_eq!(steel.thermal_conductivity_w_mk, Some(45.0));

        Ok(())
    }

    #[test]
    fn rejects_invalid_volume_unknown_material_and_missing_aec_data() {
        let reg = aec_material_registry();

        assert!(matches!(
            compute_material_takeoff(&reg, "C30/37", -1.0),
            Err(CostError::InvalidGeometry { .. })
        ));
        assert!(matches!(
            compute_material_takeoff(&reg, "C30/37", f64::NAN),
            Err(CostError::InvalidGeometry { .. })
        ));
        assert!(matches!(
            compute_material_takeoff(&reg, "nonexistent_material", 1.0),
            Err(CostError::InvalidGeometry { .. })
        ));
        assert!(matches!(
            compute_material_takeoff(&reg, "steel_1045", 1.0),
            Err(CostError::InvalidGeometry { .. })
        ));
    }
}
