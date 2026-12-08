//! Shared `f64` 3D vector and column-major 4x4 matrix helpers for camera, scene, and picking.

use aecr_pig::Mat4;
use cadr::hlr::Aabb3;

#[inline]
pub(crate) fn is_finite3(v: [f64; 3]) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite()
}

#[inline]
pub(crate) fn is_finite_mat4(m: Mat4) -> bool {
    m.iter()
        .all(|col| col.iter().all(|entry| entry.is_finite()))
}

#[inline]
pub(crate) fn sub3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
pub(crate) fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
pub(crate) fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
pub(crate) fn transform_point3_f64(m: Mat4, p: [f64; 3]) -> [f64; 3] {
    [
        m[0][0] * p[0] + m[1][0] * p[1] + m[2][0] * p[2] + m[3][0],
        m[0][1] * p[0] + m[1][1] * p[1] + m[2][1] * p[2] + m[3][1],
        m[0][2] * p[0] + m[1][2] * p[1] + m[2][2] * p[2] + m[3][2],
    ]
}

#[inline]
pub(crate) fn transform_vector3_f64(m: Mat4, v: [f64; 3]) -> [f64; 3] {
    [
        m[0][0] * v[0] + m[1][0] * v[1] + m[2][0] * v[2],
        m[0][1] * v[0] + m[1][1] * v[1] + m[2][1] * v[2],
        m[0][2] * v[0] + m[1][2] * v[1] + m[2][2] * v[2],
    ]
}

pub(crate) fn transform_aabb_f64(m: Mat4, aabb: Aabb3) -> Aabb3 {
    if aabb.is_empty() {
        return Aabb3::EMPTY;
    }
    let mut out = Aabb3::EMPTY;
    for ix in [aabb.min[0], aabb.max[0]] {
        for iy in [aabb.min[1], aabb.max[1]] {
            for iz in [aabb.min[2], aabb.max[2]] {
                out.expand_point(transform_point3_f64(m, [ix, iy, iz]));
            }
        }
    }
    out
}

pub(crate) fn invert_mat4_f64(m: Mat4) -> Option<Mat4> {
    if !is_finite_mat4(m) {
        return None;
    }

    let s0 = m[0][0] * m[1][1] - m[1][0] * m[0][1];
    let s1 = m[0][0] * m[1][2] - m[1][0] * m[0][2];
    let s2 = m[0][0] * m[1][3] - m[1][0] * m[0][3];
    let s3 = m[0][1] * m[1][2] - m[1][1] * m[0][2];
    let s4 = m[0][1] * m[1][3] - m[1][1] * m[0][3];
    let s5 = m[0][2] * m[1][3] - m[1][2] * m[0][3];

    let c5 = m[2][2] * m[3][3] - m[3][2] * m[2][3];
    let c4 = m[2][1] * m[3][3] - m[3][1] * m[2][3];
    let c3 = m[2][1] * m[3][2] - m[3][1] * m[2][2];
    let c2 = m[2][0] * m[3][3] - m[3][0] * m[2][3];
    let c1 = m[2][0] * m[3][2] - m[3][0] * m[2][2];
    let c0 = m[2][0] * m[3][1] - m[3][0] * m[2][1];

    let det = s0 * c5 - s1 * c4 + s2 * c3 + s3 * c2 - s4 * c1 + s5 * c0;
    if !det.is_finite() || det.abs() <= 1e-18 {
        return None;
    }
    let inv_det = 1.0 / det;

    let inv = [
        [
            (m[1][1] * c5 - m[1][2] * c4 + m[1][3] * c3) * inv_det,
            -(m[0][1] * c5 - m[0][2] * c4 + m[0][3] * c3) * inv_det,
            (m[3][1] * s5 - m[3][2] * s4 + m[3][3] * s3) * inv_det,
            -(m[2][1] * s5 - m[2][2] * s4 + m[2][3] * s3) * inv_det,
        ],
        [
            -(m[1][0] * c5 - m[1][2] * c2 + m[1][3] * c1) * inv_det,
            (m[0][0] * c5 - m[0][2] * c2 + m[0][3] * c1) * inv_det,
            -(m[3][0] * s5 - m[3][2] * s2 + m[3][3] * s1) * inv_det,
            (m[2][0] * s5 - m[2][2] * s2 + m[2][3] * s1) * inv_det,
        ],
        [
            (m[1][0] * c4 - m[1][1] * c2 + m[1][3] * c0) * inv_det,
            -(m[0][0] * c4 - m[0][1] * c2 + m[0][3] * c0) * inv_det,
            (m[3][0] * s4 - m[3][1] * s2 + m[3][3] * s0) * inv_det,
            -(m[2][0] * s4 - m[2][1] * s2 + m[2][3] * s0) * inv_det,
        ],
        [
            -(m[1][0] * c3 - m[1][1] * c1 + m[1][2] * c0) * inv_det,
            (m[0][0] * c3 - m[0][1] * c1 + m[0][2] * c0) * inv_det,
            -(m[3][0] * s3 - m[3][1] * s1 + m[3][2] * s0) * inv_det,
            (m[2][0] * s3 - m[2][1] * s1 + m[2][2] * s0) * inv_det,
        ],
    ];
    is_finite_mat4(inv).then_some(inv)
}

pub(crate) fn mul_mat4(a: Mat4, b: Mat4) -> Mat4 {
    let mut out = [[0.0_f64; 4]; 4];
    for (col, out_col) in out.iter_mut().enumerate() {
        let b_col = b[col];
        for (row, cell) in out_col.iter_mut().enumerate() {
            *cell = a[0][row] * b_col[0]
                + a[1][row] * b_col[1]
                + a[2][row] * b_col[2]
                + a[3][row] * b_col[3];
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{invert_mat4_f64, mul_mat4};
    use crate::error::ViewError;

    #[test]
    fn invert_mat4_recovers_identity() -> Result<(), ViewError> {
        let theta = 0.73_f64;
        let (s, c) = theta.sin_cos();
        let m = [
            [2.0 * c, 2.0 * s, 0.0, 0.0],
            [-3.0 * s, 3.0 * c, 0.0, 0.0],
            [0.0, 0.5, 0.5, 0.0],
            [12.5, -4.25, 9.75, 1.0],
        ];
        let inv = invert_mat4_f64(m)
            .ok_or_else(|| ViewError::InvalidScene("expected invertible 4x4 matrix".to_owned()))?;
        let prod = mul_mat4(m, inv);
        for (col_i, col) in prod.iter().enumerate() {
            for (row_i, &val) in col.iter().enumerate() {
                let expected = if col_i == row_i { 1.0 } else { 0.0 };
                assert!((val - expected).abs() < 1e-12);
            }
        }
        Ok(())
    }
}
