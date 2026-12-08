//! Z-up AEC orbit camera, WebGPU `[0, 1]` clip projections, geodetic shifts, and HLR conversion.

use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI};

use aecr_pig::Mat4;
use cadr::hlr::{Aabb3, SectionPlane, ViewProjection};
use serde::{Deserialize, Serialize};

use crate::error::ViewError;
use crate::math::{dot3, is_finite3, mul_mat4};

const MIN_DISTANCE_M: f64 = 1e-4;
const DEFAULT_NEAR_M: f64 = 0.05;
const DEFAULT_FAR_M: f64 = 5000.0;

/// Projection mode for an [`OrbitCamera`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum ProjectionMode {
    /// Central pinhole perspective projection with vertical field of view in radians `(0, pi)`.
    Perspective {
        /// Vertical field of view angle in radians.
        fov_y_rad: f64,
    },
    /// Parallel orthographic projection parameterized by half the vertical view height in meters.
    Orthographic {
        /// Half of the vertical view span at the target plane in meters.
        half_height: f64,
    },
}

impl Default for ProjectionMode {
    fn default() -> Self {
        Self::Perspective {
            fov_y_rad: FRAC_PI_4,
        }
    }
}

/// World-space 3D ray with origin in meters and unit direction vector.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Ray3 {
    /// Ray origin `[x, y, z]` in world meters.
    pub origin: [f64; 3],
    /// Unit ray direction `[dx, dy, dz]`.
    pub direction: [f64; 3],
}

impl Ray3 {
    /// Creates a [`Ray3`] after checking finite coordinates and normalizing `direction`.
    pub fn new(origin: [f64; 3], direction: [f64; 3]) -> Result<Self, ViewError> {
        check_finite3(origin, "ray origin")?;
        let unit = normalize3(direction, "ray direction")?;
        Ok(Self {
            origin,
            direction: unit,
        })
    }

    /// Evaluates `origin + t * direction` in world meters.
    #[inline]
    pub fn point_at(&self, t: f64) -> [f64; 3] {
        [
            self.origin[0] + self.direction[0] * t,
            self.origin[1] + self.direction[1] * t,
            self.origin[2] + self.direction[2] * t,
        ]
    }
}

/// Z-up (`[0, 0, 1]`) CAD/BIM orbit camera supporting perspective, orthographic, plan, and section views.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct OrbitCamera {
    /// Orbit pivot and look-at target `[x, y, z]` in world meters.
    pub target: [f64; 3],
    /// Azimuth rotation around world `+Z` in radians (`0.0` looks toward `+Y`).
    pub yaw_rad: f64,
    /// Elevation pitch in radians (`[-pi/2, pi/2]`; `+pi/2` looks straight down `-Z`).
    pub pitch_rad: f64,
    /// Distance from `eye` to `target` in meters.
    pub distance: f64,
    /// Near clip plane distance along camera forward axis in meters.
    pub near: f64,
    /// Far clip plane distance along camera forward axis in meters.
    pub far: f64,
    /// Active perspective or orthographic projection parameters.
    pub projection: ProjectionMode,
    #[serde(default, skip_serializing)]
    section_plane_hint: Option<[f64; 9]>,
}

impl OrbitCamera {
    /// Constructs a validated Z-up [`OrbitCamera`].
    pub fn new(
        target: [f64; 3],
        yaw_rad: f64,
        pitch_rad: f64,
        distance: f64,
        projection: ProjectionMode,
    ) -> Result<Self, ViewError> {
        check_finite3(target, "camera target")?;
        if !yaw_rad.is_finite() || !pitch_rad.is_finite() {
            return Err(ViewError::InvalidCamera(
                "yaw_rad and pitch_rad must be finite".to_owned(),
            ));
        }
        if !distance.is_finite() || distance <= 0.0 {
            return Err(ViewError::InvalidCamera(format!(
                "camera distance must be positive and finite, got {distance}"
            )));
        }
        validate_projection(projection)?;
        let near = DEFAULT_NEAR_M;
        let far = (distance * 20.0).max(DEFAULT_FAR_M);
        Ok(Self {
            target,
            yaw_rad,
            pitch_rad: pitch_rad.clamp(-FRAC_PI_2, FRAC_PI_2),
            distance: distance.max(MIN_DISTANCE_M),
            near,
            far,
            projection,
            section_plane_hint: None,
        })
    }

    /// Configures near and far clip distances in meters.
    pub fn with_clip_planes(mut self, near: f64, far: f64) -> Result<Self, ViewError> {
        validate_clip_planes(self.projection, near, far)?;
        self.near = near;
        self.far = far;
        Ok(self)
    }

    /// Replaces the active [`ProjectionMode`] after validating its parameters and clip planes.
    pub fn set_projection(&mut self, projection: ProjectionMode) -> Result<(), ViewError> {
        validate_projection(projection)?;
        validate_clip_planes(projection, self.near, self.far)?;
        self.projection = projection;
        Ok(())
    }

    /// Constructs a top-down 2D plan view (`+X` right, `+Y` up, looking along `-Z`).
    pub fn plan_2d(target: [f64; 3], distance: f64, half_height: f64) -> Result<Self, ViewError> {
        let mut cam = Self::new(
            target,
            0.0,
            FRAC_PI_2,
            distance,
            ProjectionMode::Orthographic { half_height },
        )?;
        cam.near = (distance * 1e-3).clamp(1e-4, 0.1);
        cam.far = (distance * 4.0).max(cam.near + 100.0);
        Ok(cam)
    }

    /// Constructs a 2D orthographic section view aligned with a `cadr::hlr::SectionPlane`.
    pub fn section_2d(
        plane: &SectionPlane,
        distance: f64,
        half_height: f64,
    ) -> Result<Self, ViewError> {
        check_finite3(plane.origin, "section plane origin")?;
        let forward = normalize3(plane.normal, "section plane normal")?;
        let u_axis = normalize3(plane.u_axis, "section plane u_axis")?;
        let v_axis = normalize3(plane.v_axis, "section plane v_axis")?;

        let pitch_rad = (-forward[2]).clamp(-1.0, 1.0).asin();
        let yaw_rad = if u_axis[2].abs() <= 1e-6 && (u_axis[0] != 0.0 || u_axis[1] != 0.0) {
            u_axis[1].atan2(u_axis[0])
        } else {
            (-forward[0]).atan2(forward[1])
        };

        let mut cam = Self::new(
            plane.origin,
            yaw_rad,
            pitch_rad,
            distance,
            ProjectionMode::Orthographic { half_height },
        )?;
        cam.near = (distance * 1e-3).clamp(1e-4, 0.1);
        cam.far = (distance * 4.0).max(cam.near + 100.0);
        cam.section_plane_hint = Some([
            forward[0], forward[1], forward[2], u_axis[0], u_axis[1], u_axis[2], v_axis[0],
            v_axis[1], v_axis[2],
        ]);
        Ok(cam)
    }

    /// Rotates the camera around `target` by `delta_yaw_rad` and `delta_pitch_rad`.
    pub fn orbit(&mut self, delta_yaw_rad: f64, delta_pitch_rad: f64) -> Result<(), ViewError> {
        if !delta_yaw_rad.is_finite() || !delta_pitch_rad.is_finite() {
            return Err(ViewError::InvalidCamera(
                "orbit angle deltas must be finite".to_owned(),
            ));
        }
        self.yaw_rad += delta_yaw_rad;
        self.pitch_rad = (self.pitch_rad + delta_pitch_rad).clamp(-FRAC_PI_2, FRAC_PI_2);
        self.section_plane_hint = None;
        Ok(())
    }

    /// Translates `target` (and `eye`) in the camera image plane in meters.
    pub fn pan(&mut self, delta_right_m: f64, delta_up_m: f64) -> Result<(), ViewError> {
        if !delta_right_m.is_finite() || !delta_up_m.is_finite() {
            return Err(ViewError::InvalidCamera(
                "pan deltas must be finite".to_owned(),
            ));
        }
        let r = self.right();
        let u = self.up();
        self.target[0] += r[0] * delta_right_m + u[0] * delta_up_m;
        self.target[1] += r[1] * delta_right_m + u[1] * delta_up_m;
        self.target[2] += r[2] * delta_right_m + u[2] * delta_up_m;
        Ok(())
    }

    /// Zooms by magnification `factor` (`factor > 1.0` zooms in, `0.0 < factor < 1.0` zooms out).
    ///
    /// Perspective mode scales `distance` by `1.0 / factor`; orthographic mode scales
    /// `half_height` by `1.0 / factor` without shifting `eye` into the clipped volume.
    pub fn zoom(&mut self, factor: f64) -> Result<(), ViewError> {
        if !factor.is_finite() || factor <= 0.0 {
            return Err(ViewError::InvalidCamera(format!(
                "zoom factor must be positive and finite, got {factor}"
            )));
        }
        match &mut self.projection {
            ProjectionMode::Perspective { .. } => {
                self.distance = (self.distance / factor).max(MIN_DISTANCE_M);
            }
            ProjectionMode::Orthographic { half_height } => {
                *half_height = (*half_height / factor).max(MIN_DISTANCE_M);
            }
        }
        Ok(())
    }

    /// Frames `bounds` inside a viewport of `aspect` (`width / height`), keeping current angles.
    pub fn fit_bounds(&mut self, bounds: Aabb3, aspect: f64) -> Result<(), ViewError> {
        if bounds.is_empty() {
            return Err(ViewError::InvalidCamera(
                "cannot fit camera to an empty Aabb3".to_owned(),
            ));
        }
        check_finite3(bounds.min, "bounds.min")?;
        check_finite3(bounds.max, "bounds.max")?;
        validate_aspect(aspect)?;

        let center = bounds.centroid();
        let hx = 0.5 * (bounds.max[0] - bounds.min[0]);
        let hy = 0.5 * (bounds.max[1] - bounds.min[1]);
        let hz = 0.5 * (bounds.max[2] - bounds.min[2]);
        let radius = (hx * hx + hy * hy + hz * hz).sqrt().max(1e-3);

        self.target = center;
        match self.projection {
            ProjectionMode::Perspective { fov_y_rad } => {
                let half_y = 0.5 * fov_y_rad;
                let half_x = (aspect * half_y.tan()).atan();
                let min_sin = half_y.sin().min(half_x.sin()).max(1e-4);
                self.distance = (1.1 * radius / min_sin).max(MIN_DISTANCE_M);
                self.near = (self.distance - 1.5 * radius)
                    .max(self.distance * 1e-3)
                    .max(1e-4);
                self.far = (self.distance + 2.5 * radius).max(self.near + 10.0);
            }
            ProjectionMode::Orthographic { .. } => {
                let r = self.right();
                let u = self.up();
                let proj_half_w = r[0].abs() * hx + r[1].abs() * hy + r[2].abs() * hz;
                let proj_half_h = u[0].abs() * hx + u[1].abs() * hy + u[2].abs() * hz;
                let half_height = (1.1 * proj_half_h.max(proj_half_w / aspect)).max(1e-3);
                self.projection = ProjectionMode::Orthographic { half_height };
                self.distance = (2.0 * radius).max(1.0);
                self.near = (self.distance - 1.5 * radius).max(1e-4);
                self.far = (self.distance + 2.5 * radius).max(self.near + 10.0);
            }
        }
        Ok(())
    }

    /// Returns the unit camera right vector (`+X` in view space).
    #[inline]
    pub fn right(&self) -> [f64; 3] {
        let (sy, cy) = self.yaw_rad.sin_cos();
        [cy, sy, 0.0]
    }

    /// Returns the unit camera forward viewing vector (`-Z` in view space).
    #[inline]
    pub fn forward(&self) -> [f64; 3] {
        let (sy, cy) = self.yaw_rad.sin_cos();
        let (sp, cp) = self.pitch_rad.sin_cos();
        [-cp * sy, cp * cy, -sp]
    }

    /// Returns the unit camera up vector (`+Y` in view space, always orthonormal to `right` and `forward`).
    #[inline]
    pub fn up(&self) -> [f64; 3] {
        let (sy, cy) = self.yaw_rad.sin_cos();
        let (sp, cp) = self.pitch_rad.sin_cos();
        [-sy * sp, cy * sp, cp]
    }

    /// Returns the camera eye position in world meters.
    #[inline]
    pub fn eye(&self) -> [f64; 3] {
        let fwd = self.forward();
        [
            self.target[0] - fwd[0] * self.distance,
            self.target[1] - fwd[1] * self.distance,
            self.target[2] - fwd[2] * self.distance,
        ]
    }

    /// Returns the column-major `4x4` right-handed view matrix in `f64` world meters.
    pub fn view_matrix_f64(&self) -> Mat4 {
        self.view_matrix_shifted_f64([0.0, 0.0, 0.0])
    }

    fn view_matrix_shifted_f64(&self, origin_shift_m: [f64; 3]) -> Mat4 {
        let r = self.right();
        let u = self.up();
        let f = self.forward();
        let eye_s = [
            (self.target[0] - origin_shift_m[0]) - f[0] * self.distance,
            (self.target[1] - origin_shift_m[1]) - f[1] * self.distance,
            (self.target[2] - origin_shift_m[2]) - f[2] * self.distance,
        ];
        [
            [r[0], u[0], -f[0], 0.0],
            [r[1], u[1], -f[1], 0.0],
            [r[2], u[2], -f[2], 0.0],
            [-dot3(r, eye_s), -dot3(u, eye_s), dot3(f, eye_s), 1.0],
        ]
    }

    /// Returns the column-major `4x4` WebGPU `[0, 1]` depth projection matrix in `f64`.
    pub fn proj_matrix_f64(&self, aspect: f64) -> Result<Mat4, ViewError> {
        validate_aspect(aspect)?;
        validate_clip_planes(self.projection, self.near, self.far)?;
        let depth_span = self.far - self.near;
        match self.projection {
            ProjectionMode::Perspective { fov_y_rad } => {
                let fy = 1.0 / (0.5 * fov_y_rad).tan();
                let fx = fy / aspect;
                Ok([
                    [fx, 0.0, 0.0, 0.0],
                    [0.0, fy, 0.0, 0.0],
                    [0.0, 0.0, -self.far / depth_span, -1.0],
                    [0.0, 0.0, -(self.far * self.near) / depth_span, 0.0],
                ])
            }
            ProjectionMode::Orthographic { half_height } => {
                let half_w = half_height * aspect;
                Ok([
                    [1.0 / half_w, 0.0, 0.0, 0.0],
                    [0.0, 1.0 / half_height, 0.0, 0.0],
                    [0.0, 0.0, -1.0 / depth_span, 0.0],
                    [0.0, 0.0, -self.near / depth_span, 1.0],
                ])
            }
        }
    }

    /// Returns the column-major `4x4` `proj * view` matrix in `f64`.
    pub fn view_proj_f64(&self, aspect: f64) -> Result<Mat4, ViewError> {
        let proj = self.proj_matrix_f64(aspect)?;
        let view = self.view_matrix_f64();
        Ok(mul_mat4(proj, view))
    }

    /// Returns `proj * view_shifted` in `f32` after subtracting `origin_shift_m` in `f64`.
    ///
    /// Subtracting `origin_shift_m` before matrix assembly preserves sub-millimeter precision on
    /// geodetic coordinates.
    pub fn view_proj_f32(
        &self,
        aspect: f64,
        origin_shift_m: [f64; 3],
    ) -> Result<[[f32; 4]; 4], ViewError> {
        self.view_proj_shifted_f32(aspect, origin_shift_m, "origin_shift_m")
    }

    /// Returns a Relative-To-Tile-Origin (`RTE`) `proj * view_shifted` matrix in `f32` after
    /// subtracting `tile_origin_m` in `f64` to preserve sub-millimeter precision at geodetic coordinates.
    pub fn view_proj_rte(
        &self,
        aspect: f64,
        tile_origin_m: [f64; 3],
    ) -> Result<[[f32; 4]; 4], ViewError> {
        self.view_proj_shifted_f32(aspect, tile_origin_m, "tile_origin_m")
    }

    fn view_proj_shifted_f32(
        &self,
        aspect: f64,
        shift_m: [f64; 3],
        label: &str,
    ) -> Result<[[f32; 4]; 4], ViewError> {
        check_finite3(shift_m, label)?;
        let proj = self.proj_matrix_f64(aspect)?;
        let view = self.view_matrix_shifted_f64(shift_m);
        let vp = mul_mat4(proj, view);
        Ok([
            vp[0].map(|v| v as f32),
            vp[1].map(|v| v as f32),
            vp[2].map(|v| v as f32),
            vp[3].map(|v| v as f32),
        ])
    }

    /// Extracts the 6 normalized inward-facing Gribb-Hartmann frustum planes `[nx, ny, nz, d]`
    /// in world `f64` meters for WebGPU `[0, 1]` clip depth (`[Left, Right, Bottom, Top, Near, Far]`).
    ///
    /// Points inside the frustum satisfy `nx * x + ny * y + nz * z + d >= 0.0` for all 6 planes.
    pub fn frustum_planes_f64(&self, aspect: f64) -> Result<[[f64; 4]; 6], ViewError> {
        let vp = self.view_proj_f64(aspect)?;
        let row = |r: usize| [vp[0][r], vp[1][r], vp[2][r], vp[3][r]];
        let r0 = row(0);
        let r1 = row(1);
        let r2 = row(2);
        let r3 = row(3);

        let raw = [
            [r3[0] + r0[0], r3[1] + r0[1], r3[2] + r0[2], r3[3] + r0[3]],
            [r3[0] - r0[0], r3[1] - r0[1], r3[2] - r0[2], r3[3] - r0[3]],
            [r3[0] + r1[0], r3[1] + r1[1], r3[2] + r1[2], r3[3] + r1[3]],
            [r3[0] - r1[0], r3[1] - r1[1], r3[2] - r1[2], r3[3] - r1[3]],
            [r2[0], r2[1], r2[2], r2[3]],
            [r3[0] - r2[0], r3[1] - r2[1], r3[2] - r2[2], r3[3] - r2[3]],
        ];

        Ok(raw.map(normalize_plane4))
    }

    /// Casts a world-space [`Ray3`] through pixel `(screen_x, screen_y)` in a `viewport_w x viewport_h` viewport.
    ///
    /// Pixel `(0, 0)` is top-left (`NDC (-1, +1)`) and `(viewport_w, viewport_h)` is bottom-right (`NDC (+1, -1)`).
    pub fn screen_to_world_ray(
        &self,
        screen_x: f64,
        screen_y: f64,
        viewport_w: f64,
        viewport_h: f64,
    ) -> Result<Ray3, ViewError> {
        if !screen_x.is_finite()
            || !screen_y.is_finite()
            || !viewport_w.is_finite()
            || !viewport_h.is_finite()
            || viewport_w <= 0.0
            || viewport_h <= 0.0
        {
            return Err(ViewError::InvalidCamera(
                "screen coordinates must be finite and viewport dimensions positive".to_owned(),
            ));
        }

        let aspect = viewport_w / viewport_h;
        let ndc_x = (2.0 * screen_x / viewport_w) - 1.0;
        let ndc_y = 1.0 - (2.0 * screen_y / viewport_h);

        let r = self.right();
        let u = self.up();
        let f = self.forward();
        let eye = self.eye();

        match self.projection {
            ProjectionMode::Perspective { fov_y_rad } => {
                let tan_y = (0.5 * fov_y_rad).tan();
                let tan_x = tan_y * aspect;
                let dir = [
                    f[0] + r[0] * (ndc_x * tan_x) + u[0] * (ndc_y * tan_y),
                    f[1] + r[1] * (ndc_x * tan_x) + u[1] * (ndc_y * tan_y),
                    f[2] + r[2] * (ndc_x * tan_x) + u[2] * (ndc_y * tan_y),
                ];
                Ray3::new(eye, dir)
            }
            ProjectionMode::Orthographic { half_height } => {
                let half_w = half_height * aspect;
                let origin = [
                    eye[0] + r[0] * (ndc_x * half_w) + u[0] * (ndc_y * half_height),
                    eye[1] + r[1] * (ndc_x * half_w) + u[1] * (ndc_y * half_height),
                    eye[2] + r[2] * (ndc_x * half_w) + u[2] * (ndc_y * half_height),
                ];
                Ray3::new(origin, f)
            }
        }
    }

    /// Converts this camera to a `cadr::hlr::ViewProjection` for analytic 2D drawing generation.
    pub fn to_hlr_projection(&self) -> Result<ViewProjection, ViewError> {
        if let Some(hint) = self.section_plane_hint {
            let plane = SectionPlane {
                origin: self.target,
                normal: [hint[0], hint[1], hint[2]],
                u_axis: [hint[3], hint[4], hint[5]],
                v_axis: [hint[6], hint[7], hint[8]],
            };
            return Ok(ViewProjection::section(&plane, self.distance)?);
        }

        match self.projection {
            ProjectionMode::Perspective { fov_y_rad } => Ok(ViewProjection::perspective(
                self.eye(),
                self.target,
                self.up(),
                fov_y_rad,
            )?),
            ProjectionMode::Orthographic { .. } => {
                if (self.pitch_rad - FRAC_PI_2).abs() < 1e-6 && self.yaw_rad.abs() < 1e-6 {
                    Ok(ViewProjection::plan(self.target, self.distance)?)
                } else if self.pitch_rad.abs() < 1e-6 {
                    Ok(ViewProjection::elevation(
                        self.target,
                        self.forward(),
                        self.distance,
                    )?)
                } else {
                    Ok(ViewProjection::orthographic(
                        self.eye(),
                        self.target,
                        self.up(),
                    )?)
                }
            }
        }
    }
}

fn validate_projection(projection: ProjectionMode) -> Result<(), ViewError> {
    match projection {
        ProjectionMode::Perspective { fov_y_rad } => {
            if !fov_y_rad.is_finite() || fov_y_rad <= 0.0 || fov_y_rad >= PI {
                return Err(ViewError::InvalidCamera(format!(
                    "perspective fov_y_rad must be in (0, pi), got {fov_y_rad}"
                )));
            }
        }
        ProjectionMode::Orthographic { half_height } => {
            if !half_height.is_finite() || half_height <= 0.0 {
                return Err(ViewError::InvalidCamera(format!(
                    "orthographic half_height must be positive and finite, got {half_height}"
                )));
            }
        }
    }
    Ok(())
}

fn validate_clip_planes(projection: ProjectionMode, near: f64, far: f64) -> Result<(), ViewError> {
    if !near.is_finite() || !far.is_finite() || far <= near {
        return Err(ViewError::InvalidCamera(format!(
            "clip planes must be finite with far > near, got near={near}, far={far}"
        )));
    }
    if matches!(projection, ProjectionMode::Perspective { .. }) && near <= 0.0 {
        return Err(ViewError::InvalidCamera(format!(
            "perspective near clip plane must be positive, got {near}"
        )));
    }
    Ok(())
}

fn validate_aspect(aspect: f64) -> Result<(), ViewError> {
    if !aspect.is_finite() || aspect <= 0.0 {
        return Err(ViewError::InvalidCamera(format!(
            "viewport aspect ratio must be positive and finite, got {aspect}"
        )));
    }
    Ok(())
}

#[inline]
fn check_finite3(v: [f64; 3], label: &str) -> Result<(), ViewError> {
    if is_finite3(v) {
        Ok(())
    } else {
        Err(ViewError::InvalidCamera(format!(
            "{label} must have finite coordinates, got {v:?}"
        )))
    }
}

fn normalize3(v: [f64; 3], label: &str) -> Result<[f64; 3], ViewError> {
    check_finite3(v, label)?;
    let len = dot3(v, v).sqrt();
    if !len.is_finite() || len <= 1e-12 {
        return Err(ViewError::InvalidCamera(format!(
            "{label} must have non-zero length"
        )));
    }
    Ok([v[0] / len, v[1] / len, v[2] / len])
}

#[inline]
fn normalize_plane4(p: [f64; 4]) -> [f64; 4] {
    let n_len = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
    if n_len.is_finite() && n_len > 1e-18 {
        [p[0] / n_len, p[1] / n_len, p[2] / n_len, p[3] / n_len]
    } else {
        p
    }
}

#[cfg(test)]
mod tests {
    use std::f64::consts::{FRAC_PI_2, FRAC_PI_3, FRAC_PI_4};

    use cadr::hlr::{Aabb3, SectionPlane, ViewKind};

    use super::{OrbitCamera, ProjectionMode};
    use crate::error::ViewError;
    use crate::math::{dot3, invert_mat4_f64};

    fn project_ndc(vp: [[f64; 4]; 4], p: [f64; 3]) -> [f64; 3] {
        let x = vp[0][0] * p[0] + vp[1][0] * p[1] + vp[2][0] * p[2] + vp[3][0];
        let y = vp[0][1] * p[0] + vp[1][1] * p[1] + vp[2][1] * p[2] + vp[3][1];
        let z = vp[0][2] * p[0] + vp[1][2] * p[1] + vp[2][2] * p[2] + vp[3][2];
        let w = vp[0][3] * p[0] + vp[1][3] * p[1] + vp[2][3] * p[2] + vp[3][3];
        [x / w, y / w, z / w]
    }

    fn project_ndc_f32(vp: [[f32; 4]; 4], p: [f32; 3]) -> [f64; 3] {
        let x = vp[0][0] * p[0] + vp[1][0] * p[1] + vp[2][0] * p[2] + vp[3][0];
        let y = vp[0][1] * p[0] + vp[1][1] * p[1] + vp[2][1] * p[2] + vp[3][1];
        let z = vp[0][2] * p[0] + vp[1][2] * p[1] + vp[2][2] * p[2] + vp[3][2];
        let w = vp[0][3] * p[0] + vp[1][3] * p[1] + vp[2][3] * p[2] + vp[3][3];
        [f64::from(x / w), f64::from(y / w), f64::from(z / w)]
    }

    fn unproject_ndc_f64(inv_vp: [[f64; 4]; 4], ndc: [f64; 3]) -> [f64; 3] {
        let x =
            inv_vp[0][0] * ndc[0] + inv_vp[1][0] * ndc[1] + inv_vp[2][0] * ndc[2] + inv_vp[3][0];
        let y =
            inv_vp[0][1] * ndc[0] + inv_vp[1][1] * ndc[1] + inv_vp[2][1] * ndc[2] + inv_vp[3][1];
        let z =
            inv_vp[0][2] * ndc[0] + inv_vp[1][2] * ndc[1] + inv_vp[2][2] * ndc[2] + inv_vp[3][2];
        let w =
            inv_vp[0][3] * ndc[0] + inv_vp[1][3] * ndc[1] + inv_vp[2][3] * ndc[2] + inv_vp[3][3];
        [x / w, y / w, z / w]
    }

    #[test]
    fn view_and_proj_matrices_map_center_and_webgpu_depth() -> Result<(), ViewError> {
        let cam = OrbitCamera::new(
            [2.0, 3.0, 1.0],
            FRAC_PI_4,
            0.35,
            15.0,
            ProjectionMode::Perspective {
                fov_y_rad: FRAC_PI_3,
            },
        )?
        .with_clip_planes(1.0, 100.0)?;

        let r = cam.right();
        let u = cam.up();
        let f = cam.forward();
        assert!(dot3(r, u).abs() < 1e-12);
        assert!(dot3(r, f).abs() < 1e-12);
        assert!(dot3(u, f).abs() < 1e-12);

        let vp = cam.view_proj_f64(16.0 / 9.0)?;
        let target_ndc = project_ndc(vp, cam.target);
        assert!(target_ndc[0].abs() < 1e-12);
        assert!(target_ndc[1].abs() < 1e-12);
        assert!(target_ndc[2] > 0.0 && target_ndc[2] < 1.0);

        let eye = cam.eye();
        let near_pt = [
            eye[0] + f[0] * cam.near,
            eye[1] + f[1] * cam.near,
            eye[2] + f[2] * cam.near,
        ];
        let far_pt = [
            eye[0] + f[0] * cam.far,
            eye[1] + f[1] * cam.far,
            eye[2] + f[2] * cam.far,
        ];
        assert!(project_ndc(vp, near_pt)[2].abs() < 1e-12);
        assert!((project_ndc(vp, far_pt)[2] - 1.0).abs() < 1e-12);

        // Geodetic origin shift preserves sub-millimeter f32 projection.
        let geo_cam = OrbitCamera::new(
            [380_005.0, 5_600_002.0, 121.0],
            0.0,
            0.2,
            20.0,
            ProjectionMode::Perspective {
                fov_y_rad: FRAC_PI_3,
            },
        )?;
        let vp_f32 = geo_cam.view_proj_f32(1.0, [380_000.0, 5_600_000.0, 120.0])?;
        let p = [5.0_f32, 2.0_f32, 1.0_f32];
        let cx = vp_f32[0][0] * p[0] + vp_f32[1][0] * p[1] + vp_f32[2][0] * p[2] + vp_f32[3][0];
        let cy = vp_f32[0][1] * p[0] + vp_f32[1][1] * p[1] + vp_f32[2][1] * p[2] + vp_f32[3][1];
        let cw = vp_f32[0][3] * p[0] + vp_f32[1][3] * p[1] + vp_f32[2][3] * p[2] + vp_f32[3][3];
        assert!((cx / cw).abs() < 1e-5);
        assert!((cy / cw).abs() < 1e-5);
        Ok(())
    }

    #[test]
    fn screen_to_world_ray_roundtrips_perspective_and_orthographic() -> Result<(), ViewError> {
        let w = 1280.0;
        let h = 720.0;
        let aspect = w / h;
        let samples = [(160.0, 90.0), (640.0, 360.0), (1120.0, 610.0)];

        let persp = OrbitCamera::new(
            [3.0, -2.0, 1.5],
            0.6,
            0.45,
            18.0,
            ProjectionMode::Perspective {
                fov_y_rad: FRAC_PI_3,
            },
        )?;
        let vp_p = persp.view_proj_f64(aspect)?;
        for (sx, sy) in samples {
            let ray = persp.screen_to_world_ray(sx, sy, w, h)?;
            let pt = ray.point_at(18.0);
            let ndc = project_ndc(vp_p, pt);
            let exp_x = (2.0 * sx / w) - 1.0;
            let exp_y = 1.0 - (2.0 * sy / h);
            assert!((ndc[0] - exp_x).abs() < 1e-11);
            assert!((ndc[1] - exp_y).abs() < 1e-11);
        }

        let ortho = OrbitCamera::new(
            [1.0, 4.0, 2.0],
            -0.5,
            0.8,
            25.0,
            ProjectionMode::Orthographic { half_height: 8.0 },
        )?;
        let vp_o = ortho.view_proj_f64(aspect)?;
        for (sx, sy) in samples {
            let ray = ortho.screen_to_world_ray(sx, sy, w, h)?;
            let pt = ray.point_at(25.0);
            let ndc = project_ndc(vp_o, pt);
            let exp_x = (2.0 * sx / w) - 1.0;
            let exp_y = 1.0 - (2.0 * sy / h);
            assert!((ndc[0] - exp_x).abs() < 1e-11);
            assert!((ndc[1] - exp_y).abs() < 1e-11);
        }
        Ok(())
    }

    #[test]
    fn orbit_pan_zoom_fit_bounds_and_hlr_conversions() -> Result<(), ViewError> {
        let mut cam = OrbitCamera::new(
            [0.0, 0.0, 0.0],
            0.0,
            0.0,
            10.0,
            ProjectionMode::Perspective {
                fov_y_rad: FRAC_PI_4,
            },
        )?;
        cam.orbit(0.5, 2.0)?;
        assert!((cam.yaw_rad - 0.5).abs() < 1e-12);
        assert!((cam.pitch_rad - FRAC_PI_2).abs() < 1e-12);

        cam.pan(2.0, -1.0)?;
        let r = cam.right();
        let u = cam.up();
        let expected_target = [2.0 * r[0] - u[0], 2.0 * r[1] - u[1], 2.0 * r[2] - u[2]];
        for (actual, expected) in cam.target.iter().zip(expected_target.iter()) {
            assert!((actual - expected).abs() < 1e-12);
        }

        let dist_before = cam.distance;
        cam.zoom(2.0)?;
        assert!((cam.distance - 0.5 * dist_before).abs() < 1e-12);

        let bounds = Aabb3::from_points(&[[-4.0, -2.0, 0.0], [8.0, 6.0, 5.0]]);
        cam.fit_bounds(bounds, 1.5)?;
        let vp = cam.view_proj_f64(1.5)?;
        for ix in [bounds.min[0], bounds.max[0]] {
            for iy in [bounds.min[1], bounds.max[1]] {
                for iz in [bounds.min[2], bounds.max[2]] {
                    let ndc = project_ndc(vp, [ix, iy, iz]);
                    assert!(ndc[0].abs() <= 1.0 && ndc[1].abs() <= 1.0);
                    assert!(ndc[2] >= 0.0 && ndc[2] <= 1.0);
                }
            }
        }

        let plan = OrbitCamera::plan_2d([1.0, 2.0, 0.0], 20.0, 10.0)?;
        assert_eq!(plan.to_hlr_projection()?.kind(), ViewKind::Plan);

        let sec_plane = SectionPlane::vertical([0.0, 2.0, 1.5], [0.0, 1.0, 0.0])?;
        let mut sec = OrbitCamera::section_2d(&sec_plane, 15.0, 6.0)?;
        assert_eq!(sec.to_hlr_projection()?.kind(), ViewKind::Section);
        sec.zoom(2.0)?;
        assert_eq!(
            sec.projection,
            ProjectionMode::Orthographic { half_height: 3.0 }
        );
        Ok(())
    }

    #[test]
    fn view_proj_rte_maintains_sub_decimillimeter_precision_at_5000km() -> Result<(), ViewError> {
        let tile_origin = [5_000_000.0_f64, 5_000_000.0, 100.0];
        let target = [
            tile_origin[0] + 12.37,
            tile_origin[1] + 8.64,
            tile_origin[2] + 4.15,
        ];
        let p_world = [
            tile_origin[0] + 14.125,
            tile_origin[1] + 9.875,
            tile_origin[2] + 5.625,
        ];
        let p_rel = [
            (p_world[0] - tile_origin[0]) as f32,
            (p_world[1] - tile_origin[1]) as f32,
            (p_world[2] - tile_origin[2]) as f32,
        ];
        let aspect = 16.0 / 9.0;

        let persp = OrbitCamera::new(
            target,
            0.45,
            0.35,
            10.0,
            ProjectionMode::Perspective {
                fov_y_rad: FRAC_PI_3,
            },
        )?
        .with_clip_planes(1.0, 200.0)?;
        let vp_ref = persp.view_proj_f64(aspect)?;
        let inv_vp_ref = invert_mat4_f64(vp_ref)
            .ok_or_else(|| ViewError::InvalidCamera("singular view_proj_f64".to_owned()))?;
        let vp_rte = persp.view_proj_rte(aspect, tile_origin)?;
        let ndc_rte = project_ndc_f32(vp_rte, p_rel);
        let p_unproj = unproject_ndc_f64(inv_vp_ref, ndc_rte);
        let err_m = ((p_unproj[0] - p_world[0]).powi(2)
            + (p_unproj[1] - p_world[1]).powi(2)
            + (p_unproj[2] - p_world[2]).powi(2))
        .sqrt();
        assert!(
            err_m < 1e-4,
            "perspective RTE error at 5,000 km was {err_m:.6} m (limit 1e-4 m)"
        );

        let ortho = OrbitCamera::new(
            target,
            -0.3,
            0.5,
            20.0,
            ProjectionMode::Orthographic { half_height: 15.0 },
        )?
        .with_clip_planes(0.5, 200.0)?;
        let vp_ortho_ref = ortho.view_proj_f64(aspect)?;
        let inv_ortho_ref = invert_mat4_f64(vp_ortho_ref)
            .ok_or_else(|| ViewError::InvalidCamera("singular ortho view_proj_f64".to_owned()))?;
        let vp_ortho_rte = ortho.view_proj_rte(aspect, tile_origin)?;
        let ndc_ortho_rte = project_ndc_f32(vp_ortho_rte, p_rel);
        let p_ortho_unproj = unproject_ndc_f64(inv_ortho_ref, ndc_ortho_rte);
        let err_ortho_m = ((p_ortho_unproj[0] - p_world[0]).powi(2)
            + (p_ortho_unproj[1] - p_world[1]).powi(2)
            + (p_ortho_unproj[2] - p_world[2]).powi(2))
        .sqrt();
        assert!(
            err_ortho_m < 1e-4,
            "orthographic RTE error at 5,000 km was {err_ortho_m:.6} m (limit 1e-4 m)"
        );
        Ok(())
    }

    #[test]
    fn frustum_planes_f64_classify_inside_and_behind_points() -> Result<(), ViewError> {
        let cam = OrbitCamera::new(
            [10.0, 20.0, 5.0],
            0.25,
            0.3,
            15.0,
            ProjectionMode::Perspective {
                fov_y_rad: FRAC_PI_4,
            },
        )?
        .with_clip_planes(1.0, 100.0)?;
        let planes = cam.frustum_planes_f64(16.0 / 9.0)?;
        let signed_dist =
            |p: [f64; 4], pt: [f64; 3]| p[0] * pt[0] + p[1] * pt[1] + p[2] * pt[2] + p[3];

        // Target is strictly inside all 6 frustum planes.
        for plane in &planes {
            let norm = (plane[0] * plane[0] + plane[1] * plane[1] + plane[2] * plane[2]).sqrt();
            assert!((norm - 1.0).abs() < 1e-12);
            assert!(signed_dist(*plane, cam.target) > 0.0);
        }

        // Point behind the camera fails the near plane (index 4).
        let eye = cam.eye();
        let fwd = cam.forward();
        let behind = [
            eye[0] - fwd[0] * 5.0,
            eye[1] - fwd[1] * 5.0,
            eye[2] - fwd[2] * 5.0,
        ];
        assert!(signed_dist(planes[4], behind) < 0.0);

        // Point beyond far plane fails the far plane (index 5).
        let beyond = [
            eye[0] + fwd[0] * 120.0,
            eye[1] + fwd[1] * 120.0,
            eye[2] + fwd[2] * 120.0,
        ];
        assert!(signed_dist(planes[5], beyond) < 0.0);
        Ok(())
    }
}
