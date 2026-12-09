//! Coordinate Reference System (CRS), Karney/Krüger 6th-order Transverse Mercator,
//! 7-parameter Helmert datum transforms, LAS GeoTIFF VLR EPSG extraction, and
//! `aecr_pig::SharedCoordinates` project alignment.

use aecr_pig::SharedCoordinates;
use serde::{Deserialize, Serialize};

use crate::error::CivilError;
use crate::las::LasVlr;
use crate::octree::PointSample;

/// WGS84 semi-major axis in meters (`a`).
pub const WGS84_A_M: f64 = 6_378_137.0;

/// WGS84 inverse flattening (`1 / f`).
pub const WGS84_INV_F: f64 = 298.257_223_563;

/// WGS84 flattening (`f`).
pub const WGS84_F: f64 = 1.0 / WGS84_INV_F;

/// Standard UTM central meridian scale factor (`k0`).
pub const UTM_SCALE_FACTOR: f64 = 0.9996;

/// Standard UTM false easting in meters.
pub const UTM_FALSE_EASTING_M: f64 = 500_000.0;

/// Standard UTM southern-hemisphere false northing in meters.
pub const UTM_SOUTH_FALSE_NORTHING_M: f64 = 10_000_000.0;

/// GeoTIFF LAS VLR `record_id` for `GeoKeyDirectoryTag`.
pub const GEOTIFF_KEY_DIRECTORY_RECORD_ID: u16 = 34735;

/// GeoTIFF key ID for `GeographicTypeGeoKey` (e.g., `4326`).
pub const GEOKEY_GEOGRAPHIC_TYPE: u16 = 2048;

/// GeoTIFF key ID for `ProjectedCSTypeGeoKey` (e.g., `32632`).
pub const GEOKEY_PROJECTED_CS_TYPE: u16 = 3072;

const GEOTIFF_USER_DEFINED: u16 = 32767;

/// Projected or geographic Coordinate Reference System definition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrsDefinition {
    /// EPSG registry code (for example, `32632` for WGS 84 / UTM 32N or `4326` for WGS 84).
    pub epsg: u32,
    /// Human-readable CRS name.
    pub name: String,
    /// Geodetic datum name (for example, `"WGS84"`).
    pub datum: String,
    /// Optional UTM zone `(zone 1..=60, northern_hemisphere)`.
    pub utm_zone: Option<(u8, bool)>,
    /// Central meridian longitude in decimal degrees (`lon0`).
    pub central_meridian_deg: f64,
    /// False easting offset in meters (`E0`).
    pub false_easting_m: f64,
    /// False northing offset in meters (`N0`).
    pub false_northing_m: f64,
    /// Central meridian scale factor (`k0`).
    pub scale_factor: f64,
}

impl CrsDefinition {
    /// Returns the geographic WGS84 definition (`EPSG:4326`).
    #[must_use]
    pub fn wgs84_geographic() -> Self {
        Self {
            epsg: 4326,
            name: "WGS 84".to_owned(),
            datum: "WGS84".to_owned(),
            utm_zone: None,
            central_meridian_deg: 0.0,
            false_easting_m: 0.0,
            false_northing_m: 0.0,
            scale_factor: 1.0,
        }
    }

    /// Constructs a WGS84 UTM projected CRS for `zone` (`1..=60`) and hemisphere (`northern`).
    pub fn wgs84_utm(zone: u8, northern: bool) -> Result<Self, CivilError> {
        if !(1..=60).contains(&zone) {
            return Err(CivilError::InvalidTerrain(format!(
                "UTM zone must be in 1..=60, got {zone}"
            )));
        }
        let epsg = if northern {
            32600 + u32::from(zone)
        } else {
            32700 + u32::from(zone)
        };
        let hemi = if northern { 'N' } else { 'S' };
        let central_meridian_deg = f64::from(zone) * 6.0 - 183.0;
        let false_northing_m = if northern {
            0.0
        } else {
            UTM_SOUTH_FALSE_NORTHING_M
        };
        Ok(Self {
            epsg,
            name: format!("WGS 84 / UTM zone {zone}{hemi}"),
            datum: "WGS84".to_owned(),
            utm_zone: Some((zone, northern)),
            central_meridian_deg,
            false_easting_m: UTM_FALSE_EASTING_M,
            false_northing_m,
            scale_factor: UTM_SCALE_FACTOR,
        })
    }

    /// Resolves a built-in [`CrsDefinition`] from an EPSG code.
    ///
    /// Supports `EPSG:4326` (geographic WGS84), `EPSG:32601..=32660` (WGS84 UTM 1N..=60N),
    /// and `EPSG:32701..=32760` (WGS84 UTM 1S..=60S).
    pub fn from_epsg(epsg: u32) -> Result<Self, CivilError> {
        if epsg == 4326 {
            return Ok(Self::wgs84_geographic());
        }
        if (32601..=32660).contains(&epsg) {
            return Self::wgs84_utm((epsg - 32600) as u8, true);
        }
        if (32701..=32760).contains(&epsg) {
            return Self::wgs84_utm((epsg - 32700) as u8, false);
        }
        Err(CivilError::InvalidTerrain(format!(
            "unsupported EPSG code {epsg} (built-in: 4326, 32601..=32660, 32701..=32760)"
        )))
    }

    /// Returns `true` when this CRS is a projected Transverse Mercator coordinate system.
    #[must_use]
    pub fn is_projected(&self) -> bool {
        self.epsg != 4326
    }

    /// Projects WGS84 geodetic coordinates `(lat_deg, lon_deg)` to `[easting_m, northing_m]`
    /// using the exact 6th-order Karney/Krüger Transverse Mercator series.
    pub fn geodetic_to_projected(
        &self,
        lat_deg: f64,
        lon_deg: f64,
    ) -> Result<[f64; 2], CivilError> {
        if !self.is_projected() {
            return Err(CivilError::InvalidTerrain(format!(
                "CRS EPSG:{} is geographic; Transverse Mercator requires a projected CRS",
                self.epsg
            )));
        }
        if !lat_deg.is_finite() || !lon_deg.is_finite() {
            return Err(CivilError::InvalidTerrain(format!(
                "geodetic coordinates must be finite, got lat={lat_deg}, lon={lon_deg}"
            )));
        }
        if !(-90.0..=90.0).contains(&lat_deg) {
            return Err(CivilError::InvalidTerrain(format!(
                "latitude {lat_deg} deg out of range [-90, 90]"
            )));
        }

        let phi = lat_deg.to_radians();
        let dlon_deg = wrap_deg_180(lon_deg - self.central_meridian_deg);
        let dlam = dlon_deg.to_radians();

        let tm = TmParams::wgs84();
        let (sin_dlam, cos_dlam) = dlam.sin_cos();

        let (xi_p, eta_p) = if lat_deg.abs() >= 90.0 - 1e-11 {
            let sign = if lat_deg >= 0.0 { 1.0 } else { -1.0 };
            (sign * std::f64::consts::FRAC_PI_2, 0.0)
        } else {
            let sin_phi = phi.sin();
            let t = (phi.tan().asinh() - tm.e * (tm.e * sin_phi).atanh()).sinh();
            let xi_p = t.atan2(cos_dlam);
            let eta_p = (sin_dlam / t.hypot(cos_dlam)).asinh();
            (xi_p, eta_p)
        };

        let mut xi = xi_p;
        let mut eta = eta_p;
        for (idx, &alpha) in tm.alpha.iter().enumerate() {
            let k = 2.0 * ((idx + 1) as f64);
            let (s_xi, c_xi) = (k * xi_p).sin_cos();
            let sh_eta = (k * eta_p).sinh();
            let ch_eta = (k * eta_p).cosh();
            xi += alpha * s_xi * ch_eta;
            eta += alpha * c_xi * sh_eta;
        }

        let scale_a = self.scale_factor * tm.rectifying_a;
        let easting_m = self.false_easting_m + scale_a * eta;
        let northing_m = self.false_northing_m + scale_a * xi;
        Ok([easting_m, northing_m])
    }

    /// Unprojects `[easting_m, northing_m]` to WGS84 geodetic coordinates `[lat_deg, lon_deg]`
    /// using the exact 6th-order Karney/Krüger inverse Transverse Mercator series.
    pub fn projected_to_geodetic(
        &self,
        easting_m: f64,
        northing_m: f64,
    ) -> Result<[f64; 2], CivilError> {
        if !self.is_projected() {
            return Err(CivilError::InvalidTerrain(format!(
                "CRS EPSG:{} is geographic; inverse Transverse Mercator requires a projected CRS",
                self.epsg
            )));
        }
        if !easting_m.is_finite() || !northing_m.is_finite() {
            return Err(CivilError::InvalidTerrain(format!(
                "projected coordinates must be finite, got E={easting_m}, N={northing_m}"
            )));
        }
        if !self.scale_factor.is_finite() || self.scale_factor <= 0.0 {
            return Err(CivilError::InvalidTerrain(format!(
                "CRS scale_factor must be finite and positive, got {}",
                self.scale_factor
            )));
        }

        let tm = TmParams::wgs84();
        let scale_a = self.scale_factor * tm.rectifying_a;
        let xi = (northing_m - self.false_northing_m) / scale_a;
        let eta = (easting_m - self.false_easting_m) / scale_a;

        let mut xi_p = xi;
        let mut eta_p = eta;
        for (idx, &beta) in tm.beta.iter().enumerate() {
            let k = 2.0 * ((idx + 1) as f64);
            let (s_xi, c_xi) = (k * xi).sin_cos();
            let sh_eta = (k * eta).sinh();
            let ch_eta = (k * eta).cosh();
            xi_p -= beta * s_xi * ch_eta;
            eta_p -= beta * c_xi * sh_eta;
        }

        let sh_eta_p = eta_p.sinh();
        let (sin_xi_p, cos_xi_p) = xi_p.sin_cos();
        let dlam = sh_eta_p.atan2(cos_xi_p);
        let tau_p = sin_xi_p / sh_eta_p.hypot(cos_xi_p);

        // Newton iteration solving sinh(asinh(tau) - e * atanh(e * tau / sqrt(1 + tau^2))) = tau_p.
        let one_minus_e2 = 1.0 - tm.e2;
        let mut tau = tau_p;
        for _ in 0..10 {
            let hypot_tau = 1.0_f64.hypot(tau);
            let q = tau / hypot_tau;
            let at = tm.e * (tm.e * q).atanh();
            let g = (tau.asinh() - at).sinh();
            let err = g - tau_p;
            let dg =
                1.0_f64.hypot(g) * (one_minus_e2 * hypot_tau) / (1.0 + one_minus_e2 * tau * tau);
            let step = err / dg;
            tau -= step;
            if step.abs() <= 1e-15 * (1.0 + tau.abs()) {
                break;
            }
        }

        let lat_deg = tau.atan().to_degrees();
        let lon_deg = wrap_deg_180(self.central_meridian_deg + dlam.to_degrees());
        Ok([lat_deg, lon_deg])
    }
}

struct TmParams {
    e: f64,
    e2: f64,
    rectifying_a: f64,
    alpha: [f64; 6],
    beta: [f64; 6],
}

impl TmParams {
    fn wgs84() -> Self {
        let f = WGS84_F;
        let e2 = f * (2.0 - f);
        let e = e2.sqrt();
        let n = f / (2.0 - f);
        let n2 = n * n;
        let n3 = n2 * n;
        let n4 = n2 * n2;
        let n5 = n4 * n;
        let n6 = n3 * n3;

        let rectifying_a = (WGS84_A_M / (1.0 + n)) * (1.0 + n2 / 4.0 + n4 / 64.0 + n6 / 256.0);

        let alpha = [
            0.5 * n - (2.0 / 3.0) * n2 + (5.0 / 16.0) * n3 + (41.0 / 180.0) * n4
                - (127.0 / 288.0) * n5
                + (7891.0 / 37800.0) * n6,
            (13.0 / 48.0) * n2 - (3.0 / 5.0) * n3 + (557.0 / 1440.0) * n4 + (281.0 / 630.0) * n5
                - (1_983_433.0 / 1_935_360.0) * n6,
            (61.0 / 240.0) * n3 - (103.0 / 140.0) * n4
                + (15061.0 / 26880.0) * n5
                + (167_603.0 / 181_440.0) * n6,
            (49561.0 / 161_280.0) * n4 - (179.0 / 168.0) * n5 + (6_601_661.0 / 7_257_600.0) * n6,
            (34729.0 / 80640.0) * n5 - (3_418_889.0 / 1_995_840.0) * n6,
            (212_378_941.0 / 319_334_400.0) * n6,
        ];

        let beta = [
            0.5 * n - (2.0 / 3.0) * n2 + (37.0 / 96.0) * n3
                - (1.0 / 360.0) * n4
                - (81.0 / 512.0) * n5
                + (96199.0 / 604_800.0) * n6,
            (1.0 / 48.0) * n2 + (1.0 / 15.0) * n3 - (437.0 / 1440.0) * n4 + (46.0 / 105.0) * n5
                - (1_118_711.0 / 3_870_720.0) * n6,
            (17.0 / 480.0) * n3 - (37.0 / 840.0) * n4 - (209.0 / 4480.0) * n5
                + (5569.0 / 90720.0) * n6,
            (4397.0 / 161_280.0) * n4 - (11.0 / 504.0) * n5 - (830_251.0 / 7_257_600.0) * n6,
            (4583.0 / 161_280.0) * n5 - (108_847.0 / 3_991_680.0) * n6,
            (20_648_693.0 / 638_668_800.0) * n6,
        ];

        Self {
            e,
            e2,
            rectifying_a,
            alpha,
            beta,
        }
    }
}

#[inline]
fn wrap_deg_180(mut deg: f64) -> f64 {
    while deg > 180.0 {
        deg -= 360.0;
    }
    while deg < -180.0 {
        deg += 360.0;
    }
    deg
}

/// 7-parameter Bursa-Wolf / Position Vector Helmert datum transformation in 3D ECEF meters.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct HelmertTransform {
    /// X translation in meters.
    pub dx_m: f64,
    /// Y translation in meters.
    pub dy_m: f64,
    /// Z translation in meters.
    pub dz_m: f64,
    /// X-axis rotation in arcseconds.
    pub rx_arcsec: f64,
    /// Y-axis rotation in arcseconds.
    pub ry_arcsec: f64,
    /// Z-axis rotation in arcseconds.
    pub rz_arcsec: f64,
    /// Scale difference in parts per million (`ppm`).
    pub scale_ppm: f64,
}

impl HelmertTransform {
    /// Returns the identity 7-parameter Helmert transform.
    #[must_use]
    pub const fn identity() -> Self {
        Self {
            dx_m: 0.0,
            dy_m: 0.0,
            dz_m: 0.0,
            rx_arcsec: 0.0,
            ry_arcsec: 0.0,
            rz_arcsec: 0.0,
            scale_ppm: 0.0,
        }
    }

    /// Applies the forward 7-parameter Helmert transform to `xyz_m`.
    #[must_use]
    pub fn apply(&self, xyz_m: [f64; 3]) -> [f64; 3] {
        let arcsec_to_rad = std::f64::consts::PI / (180.0 * 3600.0);
        let rx = self.rx_arcsec * arcsec_to_rad;
        let ry = self.ry_arcsec * arcsec_to_rad;
        let rz = self.rz_arcsec * arcsec_to_rad;
        let s = 1.0 + self.scale_ppm * 1e-6;
        let [x, y, z] = xyz_m;
        [
            self.dx_m + s * (x - rz * y + ry * z),
            self.dy_m + s * (rz * x + y - rx * z),
            self.dz_m + s * (-ry * x + rx * y + z),
        ]
    }

    /// Applies the exact algebraic inverse of the forward linearized Helmert transform to `xyz_m`.
    pub fn apply_inverse(&self, xyz_m: [f64; 3]) -> Result<[f64; 3], CivilError> {
        let arcsec_to_rad = std::f64::consts::PI / (180.0 * 3600.0);
        let rx = self.rx_arcsec * arcsec_to_rad;
        let ry = self.ry_arcsec * arcsec_to_rad;
        let rz = self.rz_arcsec * arcsec_to_rad;
        let s = 1.0 + self.scale_ppm * 1e-6;
        if s.abs() < 1e-12 {
            return Err(CivilError::InvalidTerrain(
                "singular Helmert scale factor".to_owned(),
            ));
        }

        let b = [
            (xyz_m[0] - self.dx_m) / s,
            (xyz_m[1] - self.dy_m) / s,
            (xyz_m[2] - self.dz_m) / s,
        ];
        // Matrix M = I + [r]_x has exact determinant 1 + rx^2 + ry^2 + rz^2 >= 1.
        let det = 1.0 + rx * rx + ry * ry + rz * rz;
        let inv = [
            [1.0 + rx * rx, rx * ry + rz, rx * rz - ry],
            [rx * ry - rz, 1.0 + ry * ry, ry * rz + rx],
            [rx * rz + ry, ry * rz - rx, 1.0 + rz * rz],
        ];
        Ok([
            (inv[0][0] * b[0] + inv[0][1] * b[1] + inv[0][2] * b[2]) / det,
            (inv[1][0] * b[0] + inv[1][1] * b[1] + inv[1][2] * b[2]) / det,
            (inv[2][0] * b[0] + inv[2][1] * b[1] + inv[2][2] * b[2]) / det,
        ])
    }
}

/// Extracts an EPSG code from LAS Variable Length Records by parsing the GeoTIFF
/// `GeoKeyDirectoryTag` (`record_id = 34735`).
///
/// Prefers `ProjectedCSTypeGeoKey` (`3072`) when present and valid; otherwise falls back to
/// `GeographicTypeGeoKey` (`2048`). Returns `None` if no valid EPSG GeoKey is found.
#[must_use]
pub fn extract_epsg_from_las_vlrs(vlrs: &[LasVlr]) -> Option<u32> {
    let mut geographic_fallback: Option<u32> = None;

    for vlr in vlrs {
        if vlr.record_id != GEOTIFF_KEY_DIRECTORY_RECORD_ID {
            continue;
        }
        if vlr.data.len() < 8 {
            continue;
        }
        let num_keys = usize::from(u16::from_le_bytes([vlr.data[6], vlr.data[7]]));
        let available_keys = (vlr.data.len() - 8) / 8;
        let key_count = num_keys.min(available_keys);

        for i in 0..key_count {
            let off = 8 + i * 8;
            let key_id = u16::from_le_bytes([vlr.data[off], vlr.data[off + 1]]);
            let tiff_tag_loc = u16::from_le_bytes([vlr.data[off + 2], vlr.data[off + 3]]);
            let value_offset = u16::from_le_bytes([vlr.data[off + 6], vlr.data[off + 7]]);

            if tiff_tag_loc != 0 || value_offset == 0 || value_offset == GEOTIFF_USER_DEFINED {
                continue;
            }
            if key_id == GEOKEY_PROJECTED_CS_TYPE {
                return Some(u32::from(value_offset));
            }
            if key_id == GEOKEY_GEOGRAPHIC_TYPE && geographic_fallback.is_none() {
                geographic_fallback = Some(u32::from(value_offset));
            }
        }
    }

    geographic_fallback
}

/// Alignment bridge converting between georeferenced map coordinates and local project coordinates
/// using [`aecr_pig::SharedCoordinates`] (true-north rotation, survey point, project base point).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrsAlignment {
    /// Optional resolved CRS definition matching `shared.crs_epsg`.
    pub crs: Option<CrsDefinition>,
    /// Underlying PIG shared-coordinates rigid transform.
    pub shared: SharedCoordinates,
}

impl CrsAlignment {
    /// Builds a [`CrsAlignment`] from [`SharedCoordinates`], validating finite parameters and
    /// resolving any specified `crs_epsg`.
    pub fn from_shared_coords(coords: &SharedCoordinates) -> Result<Self, CivilError> {
        coords
            .validate()
            .map_err(|err| CivilError::InvalidTerrain(err.to_string()))?;
        let crs = match coords.crs_epsg {
            Some(epsg) => Some(CrsDefinition::from_epsg(epsg)?),
            None => None,
        };
        Ok(Self {
            crs,
            shared: *coords,
        })
    }

    /// Converts a point-cloud map coordinate `[east, north, elev]` (meters) into local project
    /// coordinates `[x, y, z]` (meters).
    #[must_use]
    pub fn map_to_project(&self, map_xyz_m: [f64; 3]) -> [f64; 3] {
        self.shared.survey_to_project(map_xyz_m)
    }

    /// Converts a local project coordinate `[x, y, z]` (meters) into georeferenced map
    /// coordinates `[east, north, elev]` (meters).
    #[must_use]
    pub fn project_to_map(&self, project_xyz_m: [f64; 3]) -> [f64; 3] {
        self.shared.project_to_survey(project_xyz_m)
    }

    /// Converts WGS84 geodetic `(lat_deg, lon_deg, elev_m)` to local project coordinates `[x, y, z]`.
    pub fn geodetic_to_project(
        &self,
        lat_deg: f64,
        lon_deg: f64,
        elev_m: f64,
    ) -> Result<[f64; 3], CivilError> {
        let crs = self.crs.as_ref().ok_or_else(|| {
            CivilError::InvalidTerrain(
                "CrsAlignment has no projected CRS configured for geodetic conversion".to_owned(),
            )
        })?;
        let [easting_m, northing_m] = crs.geodetic_to_projected(lat_deg, lon_deg)?;
        Ok(self.map_to_project([easting_m, northing_m, elev_m]))
    }

    /// Converts local project coordinates `[x, y, z]` to WGS84 geodetic `[lat_deg, lon_deg, elev_m]`.
    pub fn project_to_geodetic(&self, project_xyz_m: [f64; 3]) -> Result<[f64; 3], CivilError> {
        let crs = self.crs.as_ref().ok_or_else(|| {
            CivilError::InvalidTerrain(
                "CrsAlignment has no projected CRS configured for geodetic conversion".to_owned(),
            )
        })?;
        let [easting_m, northing_m, elev_m] = self.project_to_map(project_xyz_m);
        let [lat_deg, lon_deg] = crs.projected_to_geodetic(easting_m, northing_m)?;
        Ok([lat_deg, lon_deg, elev_m])
    }

    /// Transforms a slice of [`PointSample`] coordinates in place from map coordinates to local
    /// project coordinates.
    pub fn transform_samples_map_to_project(&self, samples: &mut [PointSample]) {
        for sample in samples {
            sample.xyz_m = self.map_to_project(sample.xyz_m);
        }
    }
}

#[cfg(test)]
mod tests {
    use aecr_pig::SharedCoordinates;

    use super::{
        CrsAlignment, CrsDefinition, GEOKEY_GEOGRAPHIC_TYPE, GEOKEY_PROJECTED_CS_TYPE,
        GEOTIFF_KEY_DIRECTORY_RECORD_ID, HelmertTransform, extract_epsg_from_las_vlrs,
    };
    use crate::error::CivilError;
    use crate::las::LasVlr;

    fn build_geokey_vlr(entries: &[(u16, u16, u16, u16)]) -> LasVlr {
        let mut data = Vec::with_capacity(8 + entries.len() * 8);
        data.extend_from_slice(&1u16.to_le_bytes()); // key_directory_version
        data.extend_from_slice(&1u16.to_le_bytes()); // key_revision
        data.extend_from_slice(&0u16.to_le_bytes()); // minor_revision
        data.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        for &(key_id, loc, count, val) in entries {
            data.extend_from_slice(&key_id.to_le_bytes());
            data.extend_from_slice(&loc.to_le_bytes());
            data.extend_from_slice(&count.to_le_bytes());
            data.extend_from_slice(&val.to_le_bytes());
        }
        LasVlr {
            user_id: "LASF_Projection".to_owned(),
            record_id: GEOTIFF_KEY_DIRECTORY_RECORD_ID,
            description: "GeoKeyDirectoryTag".to_owned(),
            data,
        }
    }

    #[test]
    fn utm_zones_forward_inverse_sub_micrometer_roundtrip() -> Result<(), CivilError> {
        // Test zones 18N, 32N, 47N, 48N, 55S with realistic survey points.
        let cases: &[(u32, f64, f64)] = &[
            (32618, 40.7128, -74.0060),  // 18N New York
            (32632, 48.1351, 11.5820),   // 32N Munich
            (32647, 3.1390, 101.6869),   // 47N Kuala Lumpur
            (32648, 1.3521, 103.8198),   // 48N Singapore
            (32755, -37.8136, 144.9631), // 55S Melbourne
        ];

        for &(epsg, lat_deg, lon_deg) in cases {
            let crs = CrsDefinition::from_epsg(epsg)?;
            let [e, n] = crs.geodetic_to_projected(lat_deg, lon_deg)?;
            let [lat_rt, lon_rt] = crs.projected_to_geodetic(e, n)?;
            let [e_rt, n_rt] = crs.geodetic_to_projected(lat_rt, lon_rt)?;

            let d_e = (e_rt - e).abs();
            let d_n = (n_rt - n).abs();
            let dist_m = d_e.hypot(d_n);
            assert!(
                dist_m < 1e-6,
                "EPSG:{epsg} roundtrip error {dist_m} m exceeds 1e-6 m"
            );
            assert!(
                (lat_rt - lat_deg).abs() < 1e-11,
                "EPSG:{epsg} lat roundtrip error {}",
                (lat_rt - lat_deg).abs()
            );
            assert!(
                (lon_rt - lon_deg).abs() < 1e-11,
                "EPSG:{epsg} lon roundtrip error {}",
                (lon_rt - lon_deg).abs()
            );
        }

        // Verify EPSG:4326 geographic definition exists and rejects TM projection.
        let wgs = CrsDefinition::from_epsg(4326)?;
        assert!(!wgs.is_projected());
        assert!(wgs.geodetic_to_projected(0.0, 0.0).is_err());

        Ok(())
    }

    #[test]
    fn helmert_transform_roundtrip() -> Result<(), CivilError> {
        let h = HelmertTransform {
            dx_m: 12.5,
            dy_m: -4.25,
            dz_m: 8.75,
            rx_arcsec: 0.35,
            ry_arcsec: -0.22,
            rz_arcsec: 0.48,
            scale_ppm: 1.8,
        };
        let p = [3_920_000.0, 1_120_000.0, 4_850_000.0];
        let q = h.apply(p);
        let rt = h.apply_inverse(q)?;
        for k in 0..3 {
            assert!((rt[k] - p[k]).abs() < 1e-9);
        }
        Ok(())
    }

    #[test]
    fn geotiff_vlr_epsg_extraction() {
        let vlr_proj = build_geokey_vlr(&[
            (GEOKEY_GEOGRAPHIC_TYPE, 0, 1, 4326),
            (GEOKEY_PROJECTED_CS_TYPE, 0, 1, 32648),
        ]);
        assert_eq!(extract_epsg_from_las_vlrs(&[vlr_proj]), Some(32648));

        let vlr_geo = build_geokey_vlr(&[(GEOKEY_GEOGRAPHIC_TYPE, 0, 1, 4326)]);
        assert_eq!(extract_epsg_from_las_vlrs(&[vlr_geo]), Some(4326));

        let vlr_other = LasVlr {
            user_id: "OTHER".to_owned(),
            record_id: 1234,
            description: "unrelated".to_owned(),
            data: vec![0, 1, 2, 3],
        };
        assert_eq!(extract_epsg_from_las_vlrs(&[vlr_other]), None);
    }

    #[test]
    fn shared_coordinates_alignment_roundtrip() -> Result<(), CivilError> {
        let shared = SharedCoordinates {
            crs_epsg: Some(32648),
            project_base_point_m: [10.0, 20.0, 5.0],
            survey_point_m: [368_500.0, 149_500.0, 22.5],
            true_north_rad: 0.35,
        };
        let align = CrsAlignment::from_shared_coords(&shared)?;
        assert_eq!(align.crs.as_ref().map(|c| c.epsg), Some(32648));

        let local = [42.5, -18.25, 11.75];
        let map = align.project_to_map(local);
        let local_rt = align.map_to_project(map);
        for k in 0..3 {
            assert!(
                (local_rt[k] - local[k]).abs() < 1e-9,
                "axis {k} roundtrip error {}",
                (local_rt[k] - local[k]).abs()
            );
        }

        let geo = align.project_to_geodetic(local)?;
        let local_geo_rt = align.geodetic_to_project(geo[0], geo[1], geo[2])?;
        for k in 0..3 {
            assert!(
                (local_geo_rt[k] - local[k]).abs() < 1e-6,
                "geodetic axis {k} roundtrip error {}",
                (local_geo_rt[k] - local[k]).abs()
            );
        }
        Ok(())
    }
}
