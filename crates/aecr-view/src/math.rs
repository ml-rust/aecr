//! Shared `f64` 3D vector and column-major 4x4 matrix helpers for camera, scene, and picking.

use aecr_pig::Mat4;

#[inline]
pub(crate) fn is_finite3(v: [f64; 3]) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite()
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
