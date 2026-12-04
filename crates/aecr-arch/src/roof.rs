//! Parametric flat, mono-pitch, and gable roofs on exact rational B-Rep solids with quantity takeoff.

use std::f64::consts::FRAC_PI_2;

use aecr_cost::{ElementInput, ElementKind, WallTakeoff, WorkSection};
use aecr_pig::{ElementGuid, NodeId};
use cadr::brep::{BrepModel, SolidId};
use serde::{Deserialize, Serialize};

use crate::error::ArchError;
use crate::geom::{make_planar_polyhedron, make_prism_at};

/// Footprint edge identifying the elevated edge of a [`RoofProfile::MonoPitch`] roof.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RoofEdge {
    /// Minimum-X boundary (`x = min_xy[0] - overhang_m`).
    MinX,
    /// Maximum-X boundary (`x = max_xy[0] + overhang_m`).
    MaxX,
    /// Minimum-Y boundary (`y = min_xy[1] - overhang_m`).
    MinY,
    /// Maximum-Y boundary (`y = max_xy[1] + overhang_m`).
    MaxY,
}

/// Roof geometry profile classification.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum RoofProfile {
    /// Horizontal or low-slope roof slab with drainage slope in radians.
    Flat {
        /// Roof drainage slope in radians (`0.0 <= slope_rad < pi/2`).
        slope_rad: f64,
    },
    /// Single-slope shed roof rising toward `high_edge` at `pitch_deg`.
    MonoPitch {
        /// Roof pitch angle above horizontal in degrees (`0 < pitch_deg < 90`).
        pitch_deg: f64,
        /// Elevated perimeter edge of the mono-pitch slope.
        high_edge: RoofEdge,
    },
    /// Symmetric dual-slope gable roof peaking along a centered ridge.
    Gable {
        /// Roof slope pitch angle above horizontal in degrees (`0 < pitch_deg < 90`).
        pitch_deg: f64,
        /// `true` when the ridge runs parallel to the X-axis; `false` for Y-axis ridge.
        ridge_along_x: bool,
    },
}

/// Parametric specification of a flat, mono-pitch, or gable architectural roof assembly.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoofSpec {
    /// Human-readable roof identifier (for example, `"ROOF-MAIN"`).
    pub id: String,
    /// Persistent 22-character buildingSMART IFC GlobalId.
    pub guid: ElementGuid,
    /// Bottom eave soffit elevation in world meters (`m`).
    pub eave_elevation_m: f64,
    /// Minimum plan footprint corner `[x, y]` before overhang in meters (`m`).
    pub min_xy: [f64; 2],
    /// Maximum plan footprint corner `[x, y]` before overhang in meters (`m`).
    pub max_xy: [f64; 2],
    /// Uniform perimeter eave overhang beyond `[min_xy, max_xy]` in meters (`m`).
    pub overhang_m: f64,
    /// Normal roof deck thickness in meters (`m`).
    pub thickness_m: f64,
    /// Roof profile parameters (`Flat`, `MonoPitch`, or `Gable`).
    pub profile: RoofProfile,
    /// Schedule rate code referencing the active rate book.
    pub rate_code: String,
}

impl RoofSpec {
    /// Validates footprint bounds, overhang, thickness, and roof profile slope angles.
    pub fn validate(&self) -> Result<(), ArchError> {
        if self.id.trim().is_empty() {
            return Err(ArchError::InvalidRoofGeometry(
                "roof id must not be empty".to_owned(),
            ));
        }
        if !self.eave_elevation_m.is_finite()
            || !self.min_xy[0].is_finite()
            || !self.min_xy[1].is_finite()
            || !self.max_xy[0].is_finite()
            || !self.max_xy[1].is_finite()
            || !self.overhang_m.is_finite()
            || self.overhang_m < 0.0
            || !self.thickness_m.is_finite()
            || self.thickness_m <= 0.0
        {
            return Err(ArchError::InvalidRoofGeometry(format!(
                "roof '{}' has non-finite or invalid scalar dimensions",
                self.id
            )));
        }
        if self.min_xy[0] >= self.max_xy[0] || self.min_xy[1] >= self.max_xy[1] {
            return Err(ArchError::InvalidRoofGeometry(format!(
                "roof '{}' min_xy {:?} must be strictly less than max_xy {:?}",
                self.id, self.min_xy, self.max_xy
            )));
        }

        match self.profile {
            RoofProfile::Flat { slope_rad } => {
                if !slope_rad.is_finite() || slope_rad < 0.0 || slope_rad >= FRAC_PI_2 {
                    return Err(ArchError::InvalidRoofGeometry(format!(
                        "roof '{}' flat slope_rad must be in [0, pi/2), got {slope_rad}",
                        self.id
                    )));
                }
            }
            RoofProfile::MonoPitch { pitch_deg, .. } | RoofProfile::Gable { pitch_deg, .. } => {
                if !pitch_deg.is_finite() || pitch_deg <= 0.0 || pitch_deg >= 90.0 {
                    return Err(ArchError::InvalidRoofGeometry(format!(
                        "roof '{}' pitch_deg must be in (0, 90), got {pitch_deg}",
                        self.id
                    )));
                }
            }
        }
        Ok(())
    }

    /// Returns plan footprint area (`m2`) including `overhang_m`.
    pub fn footprint_area_m2(&self) -> f64 {
        let dx = (self.max_xy[0] - self.min_xy[0] + 2.0 * self.overhang_m).max(0.0);
        let dy = (self.max_xy[1] - self.min_xy[1] + 2.0 * self.overhang_m).max(0.0);
        dx * dy
    }

    /// Returns true sloped roof surface area (`footprint_area / cos(pitch)`) in square meters
    /// (`m2`).
    pub fn sloped_area_m2(&self) -> f64 {
        let pitch_rad = match self.profile {
            RoofProfile::Flat { slope_rad } => slope_rad,
            RoofProfile::MonoPitch { pitch_deg, .. } | RoofProfile::Gable { pitch_deg, .. } => {
                pitch_deg.to_radians()
            }
        };
        let cos_p = pitch_rad.cos();
        if !cos_p.is_finite() || cos_p <= 0.0 {
            return 0.0;
        }
        self.footprint_area_m2() / cos_p
    }

    /// Builds the exact rational watertight roof solid in a [`BrepModel`], verified via
    /// `check_manifold_and_euler`.
    pub fn build_brep(&self) -> Result<(BrepModel, Vec<SolidId>), ArchError> {
        self.validate()?;
        let x0 = self.min_xy[0] - self.overhang_m;
        let x1 = self.max_xy[0] + self.overhang_m;
        let y0 = self.min_xy[1] - self.overhang_m;
        let y1 = self.max_xy[1] + self.overhang_m;

        let mut model = BrepModel::new();
        let solid = match self.profile {
            RoofProfile::Flat { slope_rad } => {
                if slope_rad == 0.0 {
                    let rect = [[x0, y0], [x1, y0], [x1, y1], [x0, y1]];
                    make_prism_at(&mut model, &rect, self.eave_elevation_m, self.thickness_m)?
                } else {
                    build_monopitch_solid(
                        &mut model,
                        [x0, x1],
                        [y0, y1],
                        self.eave_elevation_m,
                        self.thickness_m,
                        slope_rad,
                        RoofEdge::MaxX,
                    )?
                }
            }
            RoofProfile::MonoPitch {
                pitch_deg,
                high_edge,
            } => build_monopitch_solid(
                &mut model,
                [x0, x1],
                [y0, y1],
                self.eave_elevation_m,
                self.thickness_m,
                pitch_deg.to_radians(),
                high_edge,
            )?,
            RoofProfile::Gable {
                pitch_deg,
                ridge_along_x,
            } => build_gable_solid(
                &mut model,
                [x0, x1],
                [y0, y1],
                self.eave_elevation_m,
                self.thickness_m,
                pitch_deg.to_radians(),
                ridge_along_x,
            )?,
        };

        let _ = model.check_manifold_and_euler(solid)?;
        Ok((model, vec![solid]))
    }

    /// Emits a [`WorkSection::Roofing`] [`ElementInput`] measuring `sloped_area_m2` in `m2`.
    pub fn to_cost_input(&self, node_id: Option<NodeId>) -> ElementInput {
        let dx = (self.max_xy[0] - self.min_xy[0] + 2.0 * self.overhang_m).max(0.0);
        let sloped = self.sloped_area_m2();
        let height_m = if dx > 0.0 { sloped / dx } else { 0.0 };

        ElementInput {
            element_id: self.id.clone(),
            node_id,
            global_id: Some(self.guid.clone()),
            rate_code: self.rate_code.clone(),
            description: String::new(),
            kind: ElementKind::Wall(WallTakeoff {
                work_section: WorkSection::Roofing,
                length_m: dx,
                height_m,
                thickness_m: self.thickness_m,
                openings: Vec::new(),
            }),
        }
    }
}

fn build_monopitch_solid(
    model: &mut BrepModel,
    xs: [f64; 2],
    ys: [f64; 2],
    eave_z: f64,
    thickness_m: f64,
    theta_rad: f64,
    high_edge: RoofEdge,
) -> Result<SolidId, ArchError> {
    let [x0, x1] = xs;
    let [y0, y1] = ys;
    let tan_p = theta_rad.tan();
    let dz = thickness_m / theta_rad.cos();

    let (z00, z10, z11, z01) = match high_edge {
        RoofEdge::MaxX => {
            let z_hi = eave_z + (x1 - x0) * tan_p;
            (eave_z, z_hi, z_hi, eave_z)
        }
        RoofEdge::MinX => {
            let z_hi = eave_z + (x1 - x0) * tan_p;
            (z_hi, eave_z, eave_z, z_hi)
        }
        RoofEdge::MaxY => {
            let z_hi = eave_z + (y1 - y0) * tan_p;
            (eave_z, eave_z, z_hi, z_hi)
        }
        RoofEdge::MinY => {
            let z_hi = eave_z + (y1 - y0) * tan_p;
            (z_hi, z_hi, eave_z, eave_z)
        }
    };

    let vertices = [
        [x0, y0, z00],
        [x1, y0, z10],
        [x1, y1, z11],
        [x0, y1, z01],
        [x0, y0, z00 + dz],
        [x1, y0, z10 + dz],
        [x1, y1, z11 + dz],
        [x0, y1, z01 + dz],
    ];
    let faces = vec![
        vec![0, 3, 2, 1],
        vec![4, 5, 6, 7],
        vec![0, 1, 5, 4],
        vec![1, 2, 6, 5],
        vec![2, 3, 7, 6],
        vec![3, 0, 4, 7],
    ];

    make_planar_polyhedron(model, &vertices, &faces)
}

fn build_gable_solid(
    model: &mut BrepModel,
    xs: [f64; 2],
    ys: [f64; 2],
    eave_z: f64,
    thickness_m: f64,
    theta_rad: f64,
    ridge_along_x: bool,
) -> Result<SolidId, ArchError> {
    let [x0, x1] = xs;
    let [y0, y1] = ys;
    let tan_p = theta_rad.tan();
    let dz = thickness_m / theta_rad.cos();

    if ridge_along_x {
        let y_mid = 0.5 * (y0 + y1);
        let z_ridge = eave_z + 0.5 * (y1 - y0) * tan_p;
        let vertices = [
            [x0, y0, eave_z],
            [x1, y0, eave_z],
            [x1, y_mid, z_ridge],
            [x1, y1, eave_z],
            [x0, y1, eave_z],
            [x0, y_mid, z_ridge],
            [x0, y0, eave_z + dz],
            [x1, y0, eave_z + dz],
            [x1, y_mid, z_ridge + dz],
            [x1, y1, eave_z + dz],
            [x0, y1, eave_z + dz],
            [x0, y_mid, z_ridge + dz],
        ];
        let faces = vec![
            vec![0, 5, 2, 1],
            vec![5, 4, 3, 2],
            vec![6, 7, 8, 11],
            vec![11, 8, 9, 10],
            vec![0, 1, 7, 6],
            vec![3, 4, 10, 9],
            vec![1, 2, 3, 9, 8, 7],
            vec![4, 5, 0, 6, 11, 10],
        ];
        make_planar_polyhedron(model, &vertices, &faces)
    } else {
        let x_mid = 0.5 * (x0 + x1);
        let z_ridge = eave_z + 0.5 * (x1 - x0) * tan_p;
        let vertices = [
            [x0, y0, eave_z],
            [x_mid, y0, z_ridge],
            [x1, y0, eave_z],
            [x1, y1, eave_z],
            [x_mid, y1, z_ridge],
            [x0, y1, eave_z],
            [x0, y0, eave_z + dz],
            [x_mid, y0, z_ridge + dz],
            [x1, y0, eave_z + dz],
            [x1, y1, eave_z + dz],
            [x_mid, y1, z_ridge + dz],
            [x0, y1, eave_z + dz],
        ];
        let faces = vec![
            vec![0, 5, 4, 1],
            vec![1, 4, 3, 2],
            vec![6, 7, 10, 11],
            vec![7, 8, 9, 10],
            vec![5, 0, 6, 11],
            vec![2, 3, 9, 8],
            vec![0, 1, 2, 8, 7, 6],
            vec![3, 4, 5, 11, 10, 9],
        ];
        make_planar_polyhedron(model, &vertices, &faces)
    }
}

#[cfg(test)]
mod tests {
    use aecr_cost::{MeasureUnit, MeasurementConfig, WorkSection, measure_building};
    use aecr_pig::{ElementGuid, NodeId};

    use super::{RoofEdge, RoofProfile, RoofSpec};
    use crate::error::ArchError;

    fn make_roof(id: &str, profile: RoofProfile) -> RoofSpec {
        RoofSpec {
            id: id.to_owned(),
            guid: ElementGuid::from_seed(id.as_bytes()),
            eave_elevation_m: 6.0,
            min_xy: [0.0, 0.0],
            max_xy: [10.0, 8.0],
            overhang_m: 0.5,
            thickness_m: 0.15,
            profile,
            rate_code: "ISO-ROOF-METAL".to_owned(),
        }
    }

    #[test]
    fn flat_monopitch_and_gable_roofs_satisfy_euler_and_sloped_area() -> Result<(), ArchError> {
        let flat = make_roof("ROOF-FLAT", RoofProfile::Flat { slope_rad: 0.0 });
        let (m_flat, s_flat) = flat.build_brep()?;
        let r_flat = m_flat.check_manifold_and_euler(s_flat[0])?;
        assert_eq!(r_flat.genus, 0);
        // Footprint with 0.5 m overhang: 11.0 * 9.0 = 99.0 m2.
        assert!((flat.footprint_area_m2() - 99.0).abs() < 1e-12);
        assert!((flat.sloped_area_m2() - 99.0).abs() < 1e-12);
        assert!((r_flat.volume - 99.0 * 0.15).abs() < 1e-9);

        let sloped_flat = make_roof("ROOF-FLAT-SLOPE", RoofProfile::Flat { slope_rad: 0.05 });
        let (m_sf, s_sf) = sloped_flat.build_brep()?;
        let r_sf = m_sf.check_manifold_and_euler(s_sf[0])?;
        assert_eq!(r_sf.genus, 0);
        assert!((sloped_flat.sloped_area_m2() - 99.0 / 0.05_f64.cos()).abs() < 1e-12);

        for edge in [
            RoofEdge::MinX,
            RoofEdge::MaxX,
            RoofEdge::MinY,
            RoofEdge::MaxY,
        ] {
            let mono = make_roof(
                "ROOF-MONO",
                RoofProfile::MonoPitch {
                    pitch_deg: 20.0,
                    high_edge: edge,
                },
            );
            let (m_mono, s_mono) = mono.build_brep()?;
            let r_mono = m_mono.check_manifold_and_euler(s_mono[0])?;
            assert_eq!(r_mono.genus, 0);
            let expected_area = 99.0 / 20.0_f64.to_radians().cos();
            assert!((mono.sloped_area_m2() - expected_area).abs() < 1e-12);
            assert!((r_mono.volume - expected_area * 0.15).abs() < 1e-9);
        }

        for ridge_along_x in [true, false] {
            let gable = make_roof(
                "ROOF-GABLE",
                RoofProfile::Gable {
                    pitch_deg: 30.0,
                    ridge_along_x,
                },
            );
            let (m_gable, s_gable) = gable.build_brep()?;
            let r_gable = m_gable.check_manifold_and_euler(s_gable[0])?;
            assert_eq!(r_gable.genus, 0);
            assert_eq!(r_gable.vertices, 12);
            assert_eq!(r_gable.edges, 18);
            assert_eq!(r_gable.faces, 8);
            let expected_area = 99.0 / 30.0_f64.to_radians().cos();
            assert!((gable.sloped_area_m2() - expected_area).abs() < 1e-12);
            assert!((r_gable.volume - expected_area * 0.15).abs() < 1e-9);

            let qty = measure_building(
                &gable.to_cost_input(Some(NodeId(50))),
                &MeasurementConfig::default(),
            )?;
            assert_eq!(qty.work_section, WorkSection::Roofing);
            assert_eq!(qty.unit, MeasureUnit::M2);
            assert!((qty.net_qty - expected_area).abs() < 1e-5);
        }
        Ok(())
    }
}
