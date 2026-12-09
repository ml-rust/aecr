//! Catmull-Rom camera flythrough spline paths and orbit-camera sampling.

use std::f64::consts::PI;

use serde::{Deserialize, Serialize};

use crate::camera::{OrbitCamera, ProjectionMode};
use crate::error::ViewError;
use crate::math::{dot3, is_finite3, sub3};

const MIN_DISTANCE_M: f64 = 1e-12;
const MIN_FOV_RAD: f64 = 1e-4;
const MAX_FOV_RAD: f64 = PI - 1e-4;

/// A single timestamped camera keyframe along a [`CameraPath`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CameraKeyframe {
    /// Keyframe timestamp in seconds.
    pub time_sec: f64,
    /// World-space camera eye position `[x, y, z]` in meters.
    pub eye: [f64; 3],
    /// World-space look-at target `[x, y, z]` in meters.
    pub target: [f64; 3],
    /// Vertical field of view angle in radians `(0, pi)`.
    pub fov_y_rad: f64,
}

/// An evaluated camera pose sampled from a [`CameraPath`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CameraSample {
    /// Sample timestamp in seconds.
    pub time_sec: f64,
    /// Interpolated world-space camera eye position `[x, y, z]` in meters.
    pub eye: [f64; 3],
    /// Interpolated world-space look-at target `[x, y, z]` in meters.
    pub target: [f64; 3],
    /// Interpolated vertical field of view angle in radians `(0, pi)`.
    pub fov_y_rad: f64,
}

impl CameraSample {
    /// Converts this sampled camera pose into a Z-up perspective [`OrbitCamera`] with exact
    /// `yaw_rad`, `pitch_rad`, `distance`, and `target`, configured with `[near, far]` clip planes.
    pub fn to_orbit_camera(&self, near: f64, far: f64) -> Result<OrbitCamera, ViewError> {
        if !self.time_sec.is_finite() {
            return Err(ViewError::InvalidCamera(format!(
                "camera sample time_sec must be finite, got {}",
                self.time_sec
            )));
        }
        if !is_finite3(self.eye) || !is_finite3(self.target) {
            return Err(ViewError::InvalidCamera(
                "camera sample eye and target must have finite coordinates".to_owned(),
            ));
        }
        if !self.fov_y_rad.is_finite() || self.fov_y_rad <= 0.0 || self.fov_y_rad >= PI {
            return Err(ViewError::InvalidCamera(format!(
                "camera sample fov_y_rad must be in (0, pi), got {}",
                self.fov_y_rad
            )));
        }

        let diff = sub3(self.target, self.eye);
        let distance = dot3(diff, diff).sqrt();
        if !distance.is_finite() || distance <= MIN_DISTANCE_M {
            return Err(ViewError::InvalidCamera(
                "camera sample eye and target must be distinct".to_owned(),
            ));
        }

        let fwd = [diff[0] / distance, diff[1] / distance, diff[2] / distance];
        let pitch_rad = (-fwd[2]).clamp(-1.0, 1.0).asin();
        let horiz = fwd[0].hypot(fwd[1]);
        let yaw_rad = if horiz > MIN_DISTANCE_M {
            (-fwd[0]).atan2(fwd[1])
        } else {
            0.0
        };

        OrbitCamera::new(
            self.target,
            yaw_rad,
            pitch_rad,
            distance,
            ProjectionMode::Perspective {
                fov_y_rad: self.fov_y_rad,
            },
        )?
        .with_clip_planes(near, far)
    }
}

/// Smooth Catmull-Rom cubic spline camera trajectory over ordered [`CameraKeyframe`]s.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CameraPath {
    /// Ordered keyframes with strictly increasing finite `time_sec`.
    pub keyframes: Vec<CameraKeyframe>,
    /// When `true`, wraps evaluation modulo `duration_sec()` with cyclic endpoint tangents.
    pub closed_loop: bool,
}

impl CameraPath {
    /// Validates that the path contains at least two keyframes with finite coordinates,
    /// valid field of view, distinct eye/target positions, and strictly increasing `time_sec`.
    pub fn validate(&self) -> Result<(), ViewError> {
        if self.keyframes.len() < 2 {
            return Err(ViewError::InvalidCamera(format!(
                "camera path requires at least 2 keyframes, got {}",
                self.keyframes.len()
            )));
        }

        let mut prev_time: Option<f64> = None;
        for (idx, kf) in self.keyframes.iter().enumerate() {
            if !kf.time_sec.is_finite() {
                return Err(ViewError::InvalidCamera(format!(
                    "keyframe {idx} time_sec must be finite, got {}",
                    kf.time_sec
                )));
            }
            if let Some(prev) = prev_time
                && kf.time_sec <= prev
            {
                return Err(ViewError::InvalidCamera(format!(
                    "keyframe {idx} time_sec ({}) must be strictly greater than previous ({prev})",
                    kf.time_sec
                )));
            }
            prev_time = Some(kf.time_sec);

            if !is_finite3(kf.eye) || !is_finite3(kf.target) {
                return Err(ViewError::InvalidCamera(format!(
                    "keyframe {idx} eye and target must have finite coordinates"
                )));
            }
            let diff = sub3(kf.target, kf.eye);
            let dist = dot3(diff, diff).sqrt();
            if !dist.is_finite() || dist <= MIN_DISTANCE_M {
                return Err(ViewError::InvalidCamera(format!(
                    "keyframe {idx} eye and target must be distinct"
                )));
            }
            if !kf.fov_y_rad.is_finite() || kf.fov_y_rad <= 0.0 || kf.fov_y_rad >= PI {
                return Err(ViewError::InvalidCamera(format!(
                    "keyframe {idx} fov_y_rad must be in (0, pi), got {}",
                    kf.fov_y_rad
                )));
            }
        }

        Ok(())
    }

    /// Returns the total path duration in seconds (`last.time_sec - first.time_sec`), or `0.0`
    /// if fewer than two keyframes are present.
    #[must_use]
    pub fn duration_sec(&self) -> f64 {
        let (Some(first), Some(last)) = (self.keyframes.first(), self.keyframes.last()) else {
            return 0.0;
        };
        let dur = last.time_sec - first.time_sec;
        if dur.is_finite() && dur > 0.0 {
            dur
        } else {
            0.0
        }
    }

    /// Evaluates the camera pose at `time_sec` using time-parameterized Catmull-Rom cubic spline
    /// interpolation (Barry-Goldman form), preserving `C^1` continuity across interior keyframes.
    ///
    /// Open paths clamp `time_sec` to `[first.time_sec, last.time_sec]`; closed-loop paths wrap
    /// `time_sec` modulo `duration_sec()`.
    pub fn evaluate(&self, time_sec: f64) -> Result<CameraSample, ViewError> {
        self.validate()?;
        if !time_sec.is_finite() {
            return Err(ViewError::InvalidCamera(format!(
                "evaluation time_sec must be finite, got {time_sec}"
            )));
        }

        let n = self.keyframes.len();
        let first = self
            .keyframes
            .first()
            .ok_or_else(|| ViewError::InvalidCamera("camera path is empty".to_owned()))?;
        let last = self
            .keyframes
            .last()
            .ok_or_else(|| ViewError::InvalidCamera("camera path is empty".to_owned()))?;
        let t_start = first.time_sec;
        let t_end = last.time_sec;
        let duration = t_end - t_start;

        let t = if self.closed_loop {
            let wrapped = (time_sec - t_start).rem_euclid(duration);
            if wrapped >= duration {
                t_start
            } else {
                t_start + wrapped
            }
        } else {
            time_sec.clamp(t_start, t_end)
        };

        let next_idx = self.keyframes.partition_point(|kf| kf.time_sec <= t);
        let seg = if next_idx == 0 {
            0
        } else if next_idx >= n {
            n - 2
        } else {
            next_idx - 1
        };

        let k1 = self
            .keyframes
            .get(seg)
            .ok_or_else(|| ViewError::InvalidCamera("segment start out of range".to_owned()))?;
        let k2 = self
            .keyframes
            .get(seg + 1)
            .ok_or_else(|| ViewError::InvalidCamera("segment end out of range".to_owned()))?;

        if t <= k1.time_sec {
            return Ok(CameraSample {
                time_sec: t,
                eye: k1.eye,
                target: k1.target,
                fov_y_rad: k1.fov_y_rad,
            });
        }
        if t >= k2.time_sec {
            return Ok(CameraSample {
                time_sec: t,
                eye: k2.eye,
                target: k2.target,
                fov_y_rad: k2.fov_y_rad,
            });
        }

        let t1 = k1.time_sec;
        let t2 = k2.time_sec;
        let dt = t2 - t1;

        let (t0, eye0, target0, fov0) = if seg > 0 {
            let prev = self
                .keyframes
                .get(seg - 1)
                .ok_or_else(|| ViewError::InvalidCamera("previous knot out of range".to_owned()))?;
            (prev.time_sec, prev.eye, prev.target, prev.fov_y_rad)
        } else if self.closed_loop {
            let prev = self.keyframes.get(n - 2).ok_or_else(|| {
                ViewError::InvalidCamera("loop start knot out of range".to_owned())
            })?;
            let prev_dt = last.time_sec - prev.time_sec;
            (t1 - prev_dt, prev.eye, prev.target, prev.fov_y_rad)
        } else {
            (
                t1 - dt,
                mirror3(k1.eye, k2.eye),
                mirror3(k1.target, k2.target),
                2.0 * k1.fov_y_rad - k2.fov_y_rad,
            )
        };

        let (t3, eye3, target3, fov3) = if seg + 2 < n {
            let next = self
                .keyframes
                .get(seg + 2)
                .ok_or_else(|| ViewError::InvalidCamera("next knot out of range".to_owned()))?;
            (next.time_sec, next.eye, next.target, next.fov_y_rad)
        } else if self.closed_loop {
            let next = self
                .keyframes
                .get(1)
                .ok_or_else(|| ViewError::InvalidCamera("loop end knot out of range".to_owned()))?;
            let next_dt = next.time_sec - first.time_sec;
            (t2 + next_dt, next.eye, next.target, next.fov_y_rad)
        } else {
            (
                t2 + dt,
                mirror3(k2.eye, k1.eye),
                mirror3(k2.target, k1.target),
                2.0 * k2.fov_y_rad - k1.fov_y_rad,
            )
        };

        let knots = [t0, t1, t2, t3];
        let eye = catmull_rom_3(knots, [eye0, k1.eye, k2.eye, eye3], t);
        let target = catmull_rom_3(knots, [target0, k1.target, k2.target, target3], t);
        let fov_y_rad = catmull_rom_1(knots, [fov0, k1.fov_y_rad, k2.fov_y_rad, fov3], t)
            .clamp(MIN_FOV_RAD, MAX_FOV_RAD);

        Ok(CameraSample {
            time_sec: t,
            eye,
            target,
            fov_y_rad,
        })
    }

    /// Samples uniform frames at `fps` frames per second over the path duration.
    ///
    /// For an open path (`closed_loop == false`), returns `(duration_sec * fps).round() + 1`
    /// samples spanning `[first.time_sec, last.time_sec]` inclusively.
    /// For a closed loop (`closed_loop == true`), returns `(duration_sec * fps).round().max(1)`
    /// samples spanning `[first.time_sec, last.time_sec)` without duplicating the seam frame.
    pub fn sample_frames(&self, fps: u32) -> Result<Vec<CameraSample>, ViewError> {
        self.validate()?;
        if fps == 0 {
            return Err(ViewError::InvalidCamera(
                "sample_frames fps must be greater than zero".to_owned(),
            ));
        }

        let first = self
            .keyframes
            .first()
            .ok_or_else(|| ViewError::InvalidCamera("camera path is empty".to_owned()))?;
        let last = self
            .keyframes
            .last()
            .ok_or_else(|| ViewError::InvalidCamera("camera path is empty".to_owned()))?;
        let t_start = first.time_sec;
        let t_end = last.time_sec;
        let duration = t_end - t_start;
        let fps_f = f64::from(fps);
        let steps = (duration * fps_f).round().max(1.0) as usize;

        let count = if self.closed_loop { steps } else { steps + 1 };
        let mut samples = Vec::with_capacity(count);
        for idx in 0..count {
            let t = if !self.closed_loop && idx + 1 == count {
                t_end
            } else {
                t_start + (idx as f64) / fps_f
            };
            samples.push(self.evaluate(t)?);
        }
        Ok(samples)
    }
}

#[inline]
fn mirror3(pivot: [f64; 3], other: [f64; 3]) -> [f64; 3] {
    [
        2.0 * pivot[0] - other[0],
        2.0 * pivot[1] - other[1],
        2.0 * pivot[2] - other[2],
    ]
}

#[inline]
fn lerp_knot(ta: f64, tb: f64, pa: f64, pb: f64, t: f64) -> f64 {
    let span = tb - ta;
    if span.abs() <= 1e-15 {
        return pa;
    }
    ((tb - t) * pa + (t - ta) * pb) / span
}

#[inline]
fn catmull_rom_1(knots: [f64; 4], values: [f64; 4], t: f64) -> f64 {
    let [t0, t1, t2, t3] = knots;
    let [p0, p1, p2, p3] = values;

    let a1 = lerp_knot(t0, t1, p0, p1, t);
    let a2 = lerp_knot(t1, t2, p1, p2, t);
    let a3 = lerp_knot(t2, t3, p2, p3, t);

    let b1 = lerp_knot(t0, t2, a1, a2, t);
    let b2 = lerp_knot(t1, t3, a2, a3, t);

    lerp_knot(t1, t2, b1, b2, t)
}

#[inline]
fn catmull_rom_3(knots: [f64; 4], points: [[f64; 3]; 4], t: f64) -> [f64; 3] {
    [
        catmull_rom_1(
            knots,
            [points[0][0], points[1][0], points[2][0], points[3][0]],
            t,
        ),
        catmull_rom_1(
            knots,
            [points[0][1], points[1][1], points[2][1], points[3][1]],
            t,
        ),
        catmull_rom_1(
            knots,
            [points[0][2], points[1][2], points[2][2], points[3][2]],
            t,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use std::f64::consts::{FRAC_PI_3, FRAC_PI_4};

    use super::{CameraKeyframe, CameraPath};
    use crate::camera::ProjectionMode;
    use crate::error::ViewError;
    use crate::math::{dot3, sub3};

    fn dist3(a: [f64; 3], b: [f64; 3]) -> f64 {
        let d = sub3(a, b);
        dot3(d, d).sqrt()
    }

    fn sample_four_keyframe_path(closed_loop: bool) -> CameraPath {
        CameraPath {
            keyframes: vec![
                CameraKeyframe {
                    time_sec: 0.0,
                    eye: [20.0, -15.0, 8.0],
                    target: [0.0, 0.0, 2.0],
                    fov_y_rad: FRAC_PI_4,
                },
                CameraKeyframe {
                    time_sec: 1.0,
                    eye: [12.0, 14.0, 11.0],
                    target: [1.5, 1.0, 3.0],
                    fov_y_rad: 0.90,
                },
                CameraKeyframe {
                    time_sec: 2.5,
                    eye: [-16.0, 12.0, 9.5],
                    target: [0.5, 2.0, 2.5],
                    fov_y_rad: FRAC_PI_3,
                },
                CameraKeyframe {
                    time_sec: 4.0,
                    eye: [-18.0, -14.0, 7.0],
                    target: [0.0, 0.0, 2.0],
                    fov_y_rad: FRAC_PI_4,
                },
            ],
            closed_loop,
        }
    }

    #[test]
    fn catmull_rom_interpolates_every_keyframe_and_preserves_c1_continuity() -> Result<(), ViewError>
    {
        let path = sample_four_keyframe_path(false);
        path.validate()?;
        assert!((path.duration_sec() - 4.0).abs() < 1e-12);

        // Exact interpolation at every keyframe (< 1e-9 m).
        for kf in &path.keyframes {
            let sample = path.evaluate(kf.time_sec)?;
            assert!(dist3(sample.eye, kf.eye) < 1e-9);
            assert!(dist3(sample.target, kf.target) < 1e-9);
            assert!((sample.fov_y_rad - kf.fov_y_rad).abs() < 1e-9);
        }

        // Open path clamps outside [0.0, 4.0].
        let before = path.evaluate(-2.0)?;
        assert!(dist3(before.eye, path.keyframes[0].eye) < 1e-9);
        let after = path.evaluate(10.0)?;
        assert!(dist3(after.eye, path.keyframes[3].eye) < 1e-9);

        // Smooth C1 derivative continuity across interior keyframes and midpoints.
        let eps = 1e-6;
        for &probe_t in &[0.5, 1.0, 1.75, 2.5, 3.25] {
            let s_minus = path.evaluate(probe_t - eps)?;
            let s_mid = path.evaluate(probe_t)?;
            let s_plus = path.evaluate(probe_t + eps)?;

            for axis in 0..3 {
                let d_left = (s_mid.eye[axis] - s_minus.eye[axis]) / eps;
                let d_right = (s_plus.eye[axis] - s_mid.eye[axis]) / eps;
                assert!(
                    (d_left - d_right).abs() < 1e-3,
                    "C1 discontinuity at t={probe_t}, axis={axis}: left={d_left}, right={d_right}"
                );
            }
        }

        Ok(())
    }

    #[test]
    fn sample_to_orbit_camera_roundtrips_eye_within_one_micron() -> Result<(), ViewError> {
        let path = sample_four_keyframe_path(false);
        for step in 0..=16 {
            let t = (step as f64) * 0.25;
            let sample = path.evaluate(t)?;
            let cam = sample.to_orbit_camera(0.1, 1000.0)?;
            assert!(dist3(cam.eye(), sample.eye) < 1e-6);
            assert!(dist3(cam.target, sample.target) < 1e-12);
            assert_eq!(
                cam.projection,
                ProjectionMode::Perspective {
                    fov_y_rad: sample.fov_y_rad,
                }
            );
            assert!((cam.near - 0.1).abs() < 1e-12);
            assert!((cam.far - 1000.0).abs() < 1e-12);
        }
        Ok(())
    }

    #[test]
    fn sample_frames_at_30_fps_yields_exact_frame_counts() -> Result<(), ViewError> {
        let open_path = sample_four_keyframe_path(false);
        let open_frames = open_path.sample_frames(30)?;
        // 4.0 s * 30 fps + 1 inclusive end frame = 121 frames.
        assert_eq!(open_frames.len(), 121);
        let first_open = open_frames
            .first()
            .ok_or_else(|| ViewError::InvalidCamera("missing first frame".to_owned()))?;
        let last_open = open_frames
            .last()
            .ok_or_else(|| ViewError::InvalidCamera("missing last frame".to_owned()))?;
        assert!(dist3(first_open.eye, open_path.keyframes[0].eye) < 1e-9);
        assert!(dist3(last_open.eye, open_path.keyframes[3].eye) < 1e-9);

        let loop_path = sample_four_keyframe_path(true);
        let loop_frames = loop_path.sample_frames(30)?;
        // 4.0 s * 30 fps = 120 cyclic frames without duplicating the seam frame.
        assert_eq!(loop_frames.len(), 120);

        // Closed-loop wrap maps t = 4.0 and t = 8.0 back to t = 0.0.
        let wrapped = loop_path.evaluate(8.0)?;
        assert!(dist3(wrapped.eye, loop_path.keyframes[0].eye) < 1e-9);

        // Invalid inputs return errors rather than panicking.
        assert!(open_path.sample_frames(0).is_err());
        let too_short = CameraPath {
            keyframes: vec![open_path.keyframes[0]],
            closed_loop: false,
        };
        assert!(too_short.validate().is_err());

        Ok(())
    }
}
