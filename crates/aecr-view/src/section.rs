//! Axis-aligned 6-face BIM section box for GPU clipping, BVH ray filtering, and HLR volumes.

use cadr::hlr::{Aabb3, SectionPlane, SectionVolume};
use serde::{Deserialize, Serialize};

use crate::camera::Ray3;
use crate::error::ViewError;
use crate::math::is_finite3;

/// Face index for the minimum X (`-X`) clipping plane.
pub const FACE_MIN_X: usize = 0;
/// Face index for the maximum X (`+X`) clipping plane.
pub const FACE_MAX_X: usize = 1;
/// Face index for the minimum Y (`-Y`) clipping plane.
pub const FACE_MIN_Y: usize = 2;
/// Face index for the maximum Y (`+Y`) clipping plane.
pub const FACE_MAX_Y: usize = 3;
/// Face index for the minimum Z (`-Z`) clipping plane.
pub const FACE_MIN_Z: usize = 4;
/// Face index for the maximum Z (`+Z`) clipping plane.
pub const FACE_MAX_Z: usize = 5;

/// Six-plane axis-aligned clipping volume in world meters.
///
/// Active faces follow `[min_x, max_x, min_y, max_y, min_z, max_z]`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SectionBox {
    /// Minimum bounds `[x, y, z]` in world meters.
    pub min: [f64; 3],
    /// Maximum bounds `[x, y, z]` in world meters.
    pub max: [f64; 3],
    /// Per-face activation flags ordered `[min_x, max_x, min_y, max_y, min_z, max_z]`.
    pub active: [bool; 6],
}

impl Default for SectionBox {
    fn default() -> Self {
        Self::unbounded()
    }
}

impl SectionBox {
    /// Creates an inactive section box that does not clip any geometry.
    #[inline]
    pub const fn unbounded() -> Self {
        Self {
            min: [0.0; 3],
            max: [0.0; 3],
            active: [false; 6],
        }
    }

    /// Creates a validated [`SectionBox`] from explicit bounds and per-face activation flags.
    pub fn new(min: [f64; 3], max: [f64; 3], active: [bool; 6]) -> Result<Self, ViewError> {
        check_finite3(min, "section min")?;
        check_finite3(max, "section max")?;
        for axis in 0..3 {
            if active[2 * axis] && active[2 * axis + 1] && min[axis] > max[axis] {
                return Err(ViewError::InvalidSection(format!(
                    "axis {axis} has min {} > max {}",
                    min[axis], max[axis]
                )));
            }
        }
        Ok(Self { min, max, active })
    }

    /// Creates a [`SectionBox`] enclosing `aabb` with all 6 faces active.
    pub fn from_aabb(aabb: Aabb3) -> Result<Self, ViewError> {
        if aabb.is_empty() {
            return Err(ViewError::InvalidSection(
                "cannot construct SectionBox from an empty Aabb3".to_owned(),
            ));
        }
        Self::new(aabb.min, aabb.max, [true; 6])
    }

    /// Sets the world-space coordinate of face `face` (`0..6`) in meters.
    pub fn set_face_offset(&mut self, face: usize, offset_m: f64) -> Result<(), ViewError> {
        if face >= 6 {
            return Err(ViewError::InvalidSection(format!(
                "section face index {face} out of range 0..6"
            )));
        }
        if !offset_m.is_finite() {
            return Err(ViewError::InvalidSection(format!(
                "section face offset must be finite, got {offset_m}"
            )));
        }

        let axis = face / 2;
        let is_max = !face.is_multiple_of(2);
        let opposite = if is_max { face - 1 } else { face + 1 };

        if is_max {
            if self.active[opposite] && offset_m < self.min[axis] {
                return Err(ViewError::InvalidSection(format!(
                    "max face {face} offset {offset_m} < min {}",
                    self.min[axis]
                )));
            }
            self.max[axis] = offset_m;
            if !self.active[opposite] {
                self.min[axis] = self.min[axis].min(offset_m);
            }
        } else {
            if self.active[opposite] && offset_m > self.max[axis] {
                return Err(ViewError::InvalidSection(format!(
                    "min face {face} offset {offset_m} > max {}",
                    self.max[axis]
                )));
            }
            self.min[axis] = offset_m;
            if !self.active[opposite] {
                self.max[axis] = self.max[axis].max(offset_m);
            }
        }
        Ok(())
    }

    /// Enables or disables clipping face `face` (`0..6`).
    pub fn set_face_active(&mut self, face: usize, enabled: bool) -> Result<(), ViewError> {
        if face >= 6 {
            return Err(ViewError::InvalidSection(format!(
                "section face index {face} out of range 0..6"
            )));
        }
        let axis = face / 2;
        let opposite = if face.is_multiple_of(2) {
            face + 1
        } else {
            face - 1
        };
        if enabled && self.active[opposite] && self.min[axis] > self.max[axis] {
            return Err(ViewError::InvalidSection(format!(
                "cannot activate face {face} while min {} > max {}",
                self.min[axis], self.max[axis]
            )));
        }
        self.active[face] = enabled;
        Ok(())
    }

    /// Returns `true` when `point` lies inside or on all active clipping faces.
    pub fn contains_point(&self, point: [f64; 3]) -> bool {
        if !is_finite3(point) {
            return false;
        }
        for axis in 0..3 {
            if self.active[2 * axis] && point[axis] < self.min[axis] {
                return false;
            }
            if self.active[2 * axis + 1] && point[axis] > self.max[axis] {
                return false;
            }
        }
        true
    }

    /// Returns `true` when `aabb` overlaps the active half-spaces of this section box.
    pub fn intersects_aabb(&self, aabb: Aabb3) -> bool {
        if aabb.is_empty() {
            return false;
        }
        for axis in 0..3 {
            if self.active[2 * axis] && aabb.max[axis] < self.min[axis] {
                return false;
            }
            if self.active[2 * axis + 1] && aabb.min[axis] > self.max[axis] {
                return false;
            }
        }
        true
    }

    /// Clips `ray` over `[t_min, t_max]` against all active planes, returning surviving `[t_lo, t_hi]`.
    pub fn clip_ray(&self, ray: &Ray3, t_min: f64, t_max: f64) -> Option<(f64, f64)> {
        self.clip_ray_raw(ray.origin, ray.direction, t_min, t_max)
    }

    pub(crate) fn clip_ray_raw(
        &self,
        origin: [f64; 3],
        dir: [f64; 3],
        t_min: f64,
        t_max: f64,
    ) -> Option<(f64, f64)> {
        if (!t_min.is_finite() && !t_max.is_finite()) || t_min > t_max {
            return None;
        }
        let dir_len = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]).sqrt();
        if !dir_len.is_finite() || dir_len == 0.0 {
            return None;
        }
        let dir_eps = 1e-15 * dir_len;
        let mut lo = t_min;
        let mut hi = t_max;

        for axis in 0..3 {
            let has_min = self.active[2 * axis];
            let has_max = self.active[2 * axis + 1];
            if !has_min && !has_max {
                continue;
            }

            let o = origin[axis];
            let d = dir[axis];
            if d.abs() <= dir_eps {
                if has_min && o < self.min[axis] {
                    return None;
                }
                if has_max && o > self.max[axis] {
                    return None;
                }
                continue;
            }

            let inv_d = 1.0 / d;
            if d > 0.0 {
                if has_min {
                    lo = lo.max((self.min[axis] - o) * inv_d);
                }
                if has_max {
                    hi = hi.min((self.max[axis] - o) * inv_d);
                }
            } else {
                if has_max {
                    lo = lo.max((self.max[axis] - o) * inv_d);
                }
                if has_min {
                    hi = hi.min((self.min[axis] - o) * inv_d);
                }
            }

            if lo > hi {
                return None;
            }
        }

        Some((lo, hi))
    }

    /// Packs the 6 planes as `(nx, ny, nz, d)` in `origin_shift_m`-shifted coordinates for WGSL.
    ///
    /// Fragments with `dot(plane.xyz, p_shifted) + plane.w < 0.0` are discarded. Inactive faces
    /// emit `[0.0, 0.0, 0.0, 1.0]`, which always passes.
    pub fn to_gpu_planes(&self, origin_shift_m: [f64; 3]) -> [[f32; 4]; 6] {
        let s_min = [
            self.min[0] - origin_shift_m[0],
            self.min[1] - origin_shift_m[1],
            self.min[2] - origin_shift_m[2],
        ];
        let s_max = [
            self.max[0] - origin_shift_m[0],
            self.max[1] - origin_shift_m[1],
            self.max[2] - origin_shift_m[2],
        ];

        let inactive = [0.0_f32, 0.0, 0.0, 1.0];
        [
            if self.active[FACE_MIN_X] {
                [1.0, 0.0, 0.0, (-s_min[0]) as f32]
            } else {
                inactive
            },
            if self.active[FACE_MAX_X] {
                [-1.0, 0.0, 0.0, s_max[0] as f32]
            } else {
                inactive
            },
            if self.active[FACE_MIN_Y] {
                [0.0, 1.0, 0.0, (-s_min[1]) as f32]
            } else {
                inactive
            },
            if self.active[FACE_MAX_Y] {
                [0.0, -1.0, 0.0, s_max[1] as f32]
            } else {
                inactive
            },
            if self.active[FACE_MIN_Z] {
                [0.0, 0.0, 1.0, (-s_min[2]) as f32]
            } else {
                inactive
            },
            if self.active[FACE_MAX_Z] {
                [0.0, 0.0, -1.0, s_max[2] as f32]
            } else {
                inactive
            },
        ]
    }

    /// Converts active faces into `cadr::hlr::SectionVolume` slabs/half-spaces for 2D slicing.
    pub fn to_hlr_section_volumes(&self) -> Result<Vec<SectionVolume>, ViewError> {
        let mut out = Vec::new();
        let axes = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

        for (axis, &unit_axis) in axes.iter().enumerate() {
            let has_min = self.active[2 * axis];
            let has_max = self.active[2 * axis + 1];
            match (has_min, has_max) {
                (false, false) => {}
                (true, true) if self.max[axis] > self.min[axis] => {
                    let span = self.max[axis] - self.min[axis];
                    if axis == 2 {
                        let plane = SectionPlane::horizontal(self.max[2])?;
                        out.push(SectionVolume::new(plane, 0.0, Some(span))?);
                    } else {
                        let mut origin = [0.0_f64; 3];
                        origin[axis] = self.min[axis];
                        let plane = SectionPlane::new(origin, unit_axis)?;
                        out.push(SectionVolume::new(plane, 0.0, Some(span))?);
                    }
                }
                _ => {
                    if has_min {
                        let mut origin = [0.0_f64; 3];
                        origin[axis] = self.min[axis];
                        let plane = SectionPlane::new(origin, unit_axis)?;
                        out.push(SectionVolume::half_space(plane));
                    }
                    if has_max {
                        let plane = if axis == 2 {
                            SectionPlane::horizontal(self.max[2])?
                        } else {
                            let mut origin = [0.0_f64; 3];
                            origin[axis] = self.max[axis];
                            let neg_axis = [-unit_axis[0], -unit_axis[1], -unit_axis[2]];
                            SectionPlane::new(origin, neg_axis)?
                        };
                        out.push(SectionVolume::half_space(plane));
                    }
                }
            }
        }

        Ok(out)
    }
}

#[inline]
fn check_finite3(v: [f64; 3], label: &str) -> Result<(), ViewError> {
    if is_finite3(v) {
        Ok(())
    } else {
        Err(ViewError::InvalidSection(format!(
            "{label} must have finite coordinates, got {v:?}"
        )))
    }
}

#[cfg(test)]
mod tests {
    use cadr::hlr::Aabb3;

    use super::{FACE_MAX_X, FACE_MAX_Z, FACE_MIN_X, SectionBox};
    use crate::camera::Ray3;
    use crate::error::ViewError;

    #[test]
    fn contains_point_intersects_aabb_and_face_offsets() -> Result<(), ViewError> {
        let mut sbox = SectionBox::from_aabb(Aabb3 {
            min: [0.0, 0.0, 0.0],
            max: [10.0, 8.0, 6.0],
        })?;

        assert!(sbox.contains_point([5.0, 4.0, 3.0]));
        assert!(sbox.contains_point([0.0, 0.0, 6.0]));
        assert!(!sbox.contains_point([10.1, 4.0, 3.0]));
        assert!(!sbox.contains_point([f64::NAN, 4.0, 3.0]));

        assert!(sbox.intersects_aabb(Aabb3 {
            min: [9.5, 7.5, 5.5],
            max: [12.0, 10.0, 8.0],
        }));
        assert!(!sbox.intersects_aabb(Aabb3 {
            min: [10.5, 0.0, 0.0],
            max: [12.0, 2.0, 2.0],
        }));

        sbox.set_face_offset(FACE_MAX_Z, 2.5)?;
        assert!(!sbox.contains_point([5.0, 4.0, 3.0]));
        assert!(sbox.contains_point([5.0, 4.0, 2.5]));

        assert!(matches!(
            sbox.set_face_offset(FACE_MIN_X, 11.0),
            Err(ViewError::InvalidSection(_))
        ));

        sbox.set_face_active(FACE_MAX_X, false)?;
        assert!(sbox.contains_point([100.0, 4.0, 2.0]));
        Ok(())
    }

    #[test]
    fn clip_ray_exact_intervals_and_gpu_planes() -> Result<(), ViewError> {
        let sbox = SectionBox::from_aabb(Aabb3 {
            min: [2.0, 1.0, 0.0],
            max: [6.0, 5.0, 4.0],
        })?;

        let ray_x = Ray3::new([-2.0, 3.0, 2.0], [1.0, 0.0, 0.0])?;
        let (t_lo, t_hi) = sbox
            .clip_ray(&ray_x, 0.0, 100.0)
            .ok_or_else(|| ViewError::InvalidSection("expected ray hit".to_owned()))?;
        assert!((t_lo - 4.0).abs() < 1e-12);
        assert!((t_hi - 8.0).abs() < 1e-12);

        let ray_down = Ray3::new([3.0, 3.0, 10.0], [0.0, 0.0, -1.0])?;
        let (t0, t1) = sbox
            .clip_ray(&ray_down, 0.0, 100.0)
            .ok_or_else(|| ViewError::InvalidSection("expected vertical hit".to_owned()))?;
        assert!((t0 - 6.0).abs() < 1e-12);
        assert!((t1 - 10.0).abs() < 1e-12);

        let ray_miss = Ray3::new([7.0, 3.0, 2.0], [0.0, 0.0, -1.0])?;
        assert!(sbox.clip_ray(&ray_miss, 0.0, 100.0).is_none());

        let shift = [2.0, 1.0, 0.0];
        let planes = sbox.to_gpu_planes(shift);
        let inside = [1.0_f32, 2.0, 2.0];
        for p in &planes {
            let signed = p[0] * inside[0] + p[1] * inside[1] + p[2] * inside[2] + p[3];
            assert!(signed >= 0.0);
        }
        let outside = [4.5_f32, 2.0, 2.0];
        let max_x_plane = planes[FACE_MAX_X];
        let signed_out = max_x_plane[0] * outside[0]
            + max_x_plane[1] * outside[1]
            + max_x_plane[2] * outside[2]
            + max_x_plane[3];
        assert!(signed_out < 0.0);

        let volumes = sbox.to_hlr_section_volumes()?;
        assert_eq!(volumes.len(), 3);
        Ok(())
    }
}
