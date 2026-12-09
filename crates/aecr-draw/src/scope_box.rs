//! 3D architectural scope boxes, 2D convex viewport clipping, and SVG clip region metadata.

use std::ops::Range;

use cadr::hlr::ViewProjection;
use serde::{Deserialize, Serialize};

use crate::error::DrawError;
use crate::layers::DrawingLayer;
use crate::paper::{DrawingScale, SheetPrimitive, world_2d_to_sheet_mm};

/// Controls how annotations behave relative to a viewport's active [`ScopeBox`] crop boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
pub enum CropAnnotationMode {
    /// Clip both model geometry and viewport annotations (dimensions, grids, tags) to the crop polygon.
    ClipAll,
    /// Clip model geometry to the crop polygon while keeping annotations outside the crop visible.
    #[default]
    KeepAnnotationsOutsideCrop,
}

/// 3D oriented bounding box synchronizing crop regions across Plans, RCPs, Sections, and Elevations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScopeBox {
    /// Stable scope box identifier referenced by [`crate::view_registry::ViewSpec::scope_box_id`].
    pub id: String,
    /// Human-readable scope box name (for example, `"Wing A Core"`).
    pub name: String,
    /// Unrotated minimum corner `[x_min, y_min, z_min]` in world meters.
    pub min_m: [f64; 3],
    /// Unrotated maximum corner `[x_max, y_max, z_max]` in world meters.
    pub max_m: [f64; 3],
    /// Counter-clockwise plan rotation angle around the box XY center in radians.
    pub rotation_rad: f64,
    /// When `true`, draws the projected crop boundary outline on the sheet.
    pub draw_boundary: bool,
}

impl ScopeBox {
    /// Validates that `id` is non-empty, all coordinates and `rotation_rad` are finite,
    /// and `max_m > min_m` along all three axes.
    pub fn validate(&self) -> Result<(), DrawError> {
        if self.id.trim().is_empty() {
            return Err(DrawError::InvalidSheet(
                "scope box id must not be empty".to_owned(),
            ));
        }
        if !self.rotation_rad.is_finite() {
            return Err(DrawError::InvalidSheet(format!(
                "scope box '{}' rotation_rad must be finite",
                self.id
            )));
        }
        for axis in 0..3 {
            let lo = self.min_m[axis];
            let hi = self.max_m[axis];
            if !lo.is_finite() || !hi.is_finite() {
                return Err(DrawError::InvalidSheet(format!(
                    "scope box '{}' coordinates must be finite",
                    self.id
                )));
            }
            if hi <= lo {
                return Err(DrawError::InvalidSheet(format!(
                    "scope box '{}' max_m[{axis}] ({hi}) must be > min_m[{axis}] ({lo})",
                    self.id
                )));
            }
        }
        Ok(())
    }

    /// Returns the 8 world-space 3D corners of this scope box after applying `rotation_rad`
    /// around the box XY center.
    #[must_use]
    pub fn corners_3d(&self) -> [[f64; 3]; 8] {
        let cx = 0.5 * (self.min_m[0] + self.max_m[0]);
        let cy = 0.5 * (self.min_m[1] + self.max_m[1]);
        let hx = 0.5 * (self.max_m[0] - self.min_m[0]);
        let hy = 0.5 * (self.max_m[1] - self.min_m[1]);
        let (sin_r, cos_r) = self.rotation_rad.sin_cos();

        let rot_xy = |lx: f64, ly: f64| -> (f64, f64) {
            (cx + lx * cos_r - ly * sin_r, cy + lx * sin_r + ly * cos_r)
        };

        let local_xy = [(-hx, -hy), (hx, -hy), (hx, hy), (-hx, hy)];
        let z0 = self.min_m[2];
        let z1 = self.max_m[2];

        let mut corners = [[0.0_f64; 3]; 8];
        for (i, &(lx, ly)) in local_xy.iter().enumerate() {
            let (wx, wy) = rot_xy(lx, ly);
            corners[i] = [wx, wy, z0];
            corners[i + 4] = [wx, wy, z1];
        }
        corners
    }

    /// Computes the world-space axis-aligned bounding box `(min_m, max_m)` enclosing all 8 rotated corners.
    #[must_use]
    pub fn world_aabb(&self) -> ([f64; 3], [f64; 3]) {
        let corners = self.corners_3d();
        let mut lo = [f64::INFINITY; 3];
        let mut hi = [f64::NEG_INFINITY; 3];
        for c in corners {
            for axis in 0..3 {
                lo[axis] = lo[axis].min(c[axis]);
                hi[axis] = hi[axis].max(c[axis]);
            }
        }
        (lo, hi)
    }

    /// Returns `true` when `point` lies inside or on the boundary of this oriented scope box.
    #[must_use]
    pub fn contains_point_3d(&self, point: [f64; 3]) -> bool {
        if !point[0].is_finite() || !point[1].is_finite() || !point[2].is_finite() {
            return false;
        }
        let eps = 1e-9;
        if point[2] < self.min_m[2] - eps || point[2] > self.max_m[2] + eps {
            return false;
        }
        let cx = 0.5 * (self.min_m[0] + self.max_m[0]);
        let cy = 0.5 * (self.min_m[1] + self.max_m[1]);
        let hx = 0.5 * (self.max_m[0] - self.min_m[0]);
        let hy = 0.5 * (self.max_m[1] - self.min_m[1]);
        let dx = point[0] - cx;
        let dy = point[1] - cy;
        let (sin_r, cos_r) = self.rotation_rad.sin_cos();
        let lx = dx * cos_r + dy * sin_r;
        let ly = -dx * sin_r + dy * cos_r;
        lx >= -hx - eps && lx <= hx + eps && ly >= -hy - eps && ly <= hy + eps
    }

    /// Returns `true` when this scope box's world AABB overlaps `[bmin, bmax]`.
    #[must_use]
    pub fn intersects_aabb_3d(&self, bmin: [f64; 3], bmax: [f64; 3]) -> bool {
        let (lo, hi) = self.world_aabb();
        let eps = 1e-9;
        for axis in 0..3 {
            if bmin[axis].is_nan()
                || bmax[axis].is_nan()
                || lo[axis].is_nan()
                || hi[axis].is_nan()
                || bmax[axis] < lo[axis] - eps
                || bmin[axis] > hi[axis] + eps
            {
                return false;
            }
        }
        true
    }

    /// Projects all 8 scope box corners through `view` into sheet millimeters and returns their
    /// counter-clockwise 2D convex hull polygon.
    pub fn projected_crop_polygon_mm(
        &self,
        view: &ViewProjection,
        scale: DrawingScale,
        sheet_origin_mm: [f64; 2],
    ) -> Result<Vec<[f64; 2]>, DrawError> {
        self.validate()?;
        let corners = self.corners_3d();
        let mut pts = Vec::with_capacity(8);
        for c in corners {
            let (p2, _) = view.project_point(c)?;
            pts.push(world_2d_to_sheet_mm(p2, scale, sheet_origin_mm));
        }
        let hull = convex_hull_ccw(&pts);
        if hull.len() < 3 {
            return Err(DrawError::InvalidSheet(format!(
                "scope box '{}' projects to a degenerate crop polygon",
                self.id
            )));
        }
        Ok(hull)
    }
}

/// Recorded 2D viewport clipping region attached to an [`crate::sheet::EvaluatedSheet`] for SVG `<clipPath>` export.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewportClipRegion {
    /// Deterministic XML-safe clipPath identifier (for example, `"clip-plan-main"`).
    pub clip_id: String,
    /// Counter-clockwise convex clipping polygon in sheet millimeters.
    pub polygon_mm: Vec<[f64; 2]>,
    /// Index range within [`crate::sheet::EvaluatedSheet::primitives`] governed by this clip region.
    pub primitive_range: Range<usize>,
}

/// Computes the counter-clockwise 2D convex hull of `points` using Andrew's monotone chain algorithm.
#[must_use]
pub fn convex_hull_ccw(points: &[[f64; 2]]) -> Vec<[f64; 2]> {
    let mut pts: Vec<[f64; 2]> = points
        .iter()
        .copied()
        .filter(|p| p[0].is_finite() && p[1].is_finite())
        .collect();
    if pts.len() < 3 {
        return pts;
    }

    pts.sort_by(|a, b| a[0].total_cmp(&b[0]).then_with(|| a[1].total_cmp(&b[1])));
    pts.dedup_by(|a, b| (a[0] - b[0]).abs() <= 1e-9 && (a[1] - b[1]).abs() <= 1e-9);
    if pts.len() < 3 {
        return pts;
    }

    let mut lower: Vec<[f64; 2]> = Vec::with_capacity(pts.len());
    for &p in &pts {
        while lower.len() >= 2 {
            let o = lower[lower.len() - 2];
            let a = lower[lower.len() - 1];
            if cross2(o, a, p) <= 1e-9 {
                lower.pop();
            } else {
                break;
            }
        }
        lower.push(p);
    }

    let mut upper: Vec<[f64; 2]> = Vec::with_capacity(pts.len());
    for &p in pts.iter().rev() {
        while upper.len() >= 2 {
            let o = upper[upper.len() - 2];
            let a = upper[upper.len() - 1];
            if cross2(o, a, p) <= 1e-9 {
                upper.pop();
            } else {
                break;
            }
        }
        upper.push(p);
    }

    lower.pop();
    upper.pop();
    lower.extend(upper);
    lower
}

/// Returns `true` when `point` lies inside or on the boundary of a CCW convex polygon.
#[must_use]
pub fn point_in_convex_polygon(point: [f64; 2], poly_ccw: &[[f64; 2]]) -> bool {
    if poly_ccw.len() < 3 || !point[0].is_finite() || !point[1].is_finite() {
        return false;
    }
    let eps = 1e-9;
    for i in 0..poly_ccw.len() {
        let a = poly_ccw[i];
        let b = poly_ccw[(i + 1) % poly_ccw.len()];
        let c = cross2(a, b, point);
        if c.is_nan() || c < -eps {
            return false;
        }
    }
    true
}

/// Clips 2D line segment `a -> b` against a counter-clockwise convex polygon using the Cyrus-Beck algorithm.
#[must_use]
pub fn clip_segment_to_convex_polygon(
    a: [f64; 2],
    b: [f64; 2],
    poly_ccw: &[[f64; 2]],
) -> Option<([f64; 2], [f64; 2])> {
    if poly_ccw.len() < 3
        || !a[0].is_finite()
        || !a[1].is_finite()
        || !b[0].is_finite()
        || !b[1].is_finite()
    {
        return None;
    }
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let mut t_enter = 0.0_f64;
    let mut t_leave = 1.0_f64;
    let eps = 1e-12;

    for i in 0..poly_ccw.len() {
        let p0 = poly_ccw[i];
        let p1 = poly_ccw[(i + 1) % poly_ccw.len()];
        let ex = p1[0] - p0[0];
        let ey = p1[1] - p0[1];
        // Inward normal for CCW polygon edge is (-ey, ex).
        let nx = -ey;
        let ny = ex;

        let num = (a[0] - p0[0]) * nx + (a[1] - p0[1]) * ny;
        let denom = dx * nx + dy * ny;

        if denom.abs() <= eps {
            if num.is_nan() || num < -1e-9 {
                return None;
            }
        } else {
            let t = -num / denom;
            if t.is_nan() {
                return None;
            }
            if denom > 0.0 {
                // Segment enters half-space.
                t_enter = t_enter.max(t);
            } else {
                // Segment leaves half-space.
                t_leave = t_leave.min(t);
            }
            if t_enter > t_leave + 1e-12 {
                return None;
            }
        }
    }

    let t0 = t_enter.clamp(0.0, 1.0);
    let t1 = t_leave.clamp(0.0, 1.0);
    if t1 < t0 {
        return None;
    }
    let ca = [a[0] + t0 * dx, a[1] + t0 * dy];
    let cb = [a[0] + t1 * dx, a[1] + t1 * dy];
    let dist = (cb[0] - ca[0]).hypot(cb[1] - ca[1]);
    if !dist.is_finite() || dist <= 1e-9 {
        return None;
    }
    Some((ca, cb))
}

/// Clips `subject` polygon against a counter-clockwise convex `clip_ccw` polygon using Sutherland-Hodgman.
#[must_use]
pub fn clip_polygon_to_convex_polygon(
    subject: &[[f64; 2]],
    clip_ccw: &[[f64; 2]],
) -> Vec<[f64; 2]> {
    if subject.len() < 3 || clip_ccw.len() < 3 {
        return Vec::new();
    }
    let mut output = subject.to_vec();
    let eps = 1e-12;

    for i in 0..clip_ccw.len() {
        let edge_a = clip_ccw[i];
        let edge_b = clip_ccw[(i + 1) % clip_ccw.len()];
        let input = std::mem::take(&mut output);
        if input.is_empty() {
            break;
        }
        let Some(&last) = input.last() else {
            break;
        };
        let mut s = last;
        let mut s_inside = cross2(edge_a, edge_b, s) >= -1e-9;

        for &e in &input {
            let e_inside = cross2(edge_a, edge_b, e) >= -1e-9;
            if e_inside {
                if !s_inside && let Some(inter) = intersect_segment_line(s, e, edge_a, edge_b, eps)
                {
                    output.push(inter);
                }
                output.push(e);
            } else if s_inside
                && let Some(inter) = intersect_segment_line(s, e, edge_a, edge_b, eps)
            {
                output.push(inter);
            }
            s = e;
            s_inside = e_inside;
        }
    }

    output.dedup_by(|a, b| (a[0] - b[0]).abs() <= 1e-9 && (a[1] - b[1]).abs() <= 1e-9);
    if output.len() >= 2
        && let (Some(&first), Some(&last)) = (output.first(), output.last())
        && (first[0] - last[0]).abs() <= 1e-9
        && (first[1] - last[1]).abs() <= 1e-9
    {
        output.pop();
    }
    if output.len() < 3 { Vec::new() } else { output }
}

/// Geometrically clips `primitives` against a CCW convex `poly_ccw` crop polygon according to `mode`.
#[must_use]
pub fn clip_primitives_to_polygon(
    primitives: Vec<SheetPrimitive>,
    poly_ccw: &[[f64; 2]],
    mode: CropAnnotationMode,
) -> Vec<SheetPrimitive> {
    if poly_ccw.len() < 3 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(primitives.len());
    for prim in primitives {
        match prim {
            SheetPrimitive::Line { a, b, layer } => {
                if mode == CropAnnotationMode::KeepAnnotationsOutsideCrop
                    && is_annotation_layer(layer)
                {
                    out.push(SheetPrimitive::Line { a, b, layer });
                } else if let Some((ca, cb)) = clip_segment_to_convex_polygon(a, b, poly_ccw) {
                    out.push(SheetPrimitive::Line {
                        a: ca,
                        b: cb,
                        layer,
                    });
                }
            }
            SheetPrimitive::Polygon { rings, layer, fill } => {
                if mode == CropAnnotationMode::KeepAnnotationsOutsideCrop
                    && is_annotation_layer(layer)
                {
                    out.push(SheetPrimitive::Polygon { rings, layer, fill });
                } else {
                    let clipped_rings: Vec<Vec<[f64; 2]>> = rings
                        .into_iter()
                        .map(|r| clip_polygon_to_convex_polygon(&r, poly_ccw))
                        .filter(|r| r.len() >= 3)
                        .collect();
                    if !clipped_rings.is_empty() {
                        out.push(SheetPrimitive::Polygon {
                            rings: clipped_rings,
                            layer,
                            fill,
                        });
                    }
                }
            }
            SheetPrimitive::Circle {
                center,
                radius,
                layer,
            } => {
                if (mode == CropAnnotationMode::KeepAnnotationsOutsideCrop
                    && is_annotation_layer(layer))
                    || circle_intersects_convex_polygon(center, radius, poly_ccw)
                {
                    out.push(SheetPrimitive::Circle {
                        center,
                        radius,
                        layer,
                    });
                }
            }
            SheetPrimitive::Arc {
                center,
                radius,
                start_angle_rad,
                end_angle_rad,
                layer,
            } => {
                if (mode == CropAnnotationMode::KeepAnnotationsOutsideCrop
                    && is_annotation_layer(layer))
                    || arc_intersects_convex_polygon(
                        center,
                        radius,
                        start_angle_rad,
                        end_angle_rad,
                        poly_ccw,
                    )
                {
                    out.push(SheetPrimitive::Arc {
                        center,
                        radius,
                        start_angle_rad,
                        end_angle_rad,
                        layer,
                    });
                }
            }
            SheetPrimitive::Text {
                pos,
                height_mm,
                content,
                layer,
                align,
            } => {
                if mode == CropAnnotationMode::KeepAnnotationsOutsideCrop
                    || point_in_convex_polygon(pos, poly_ccw)
                {
                    out.push(SheetPrimitive::Text {
                        pos,
                        height_mm,
                        content,
                        layer,
                        align,
                    });
                }
            }
            SheetPrimitive::RevisionCloud {
                polygon,
                arc_radius_mm,
                metadata,
                layer,
            } => {
                if mode == CropAnnotationMode::KeepAnnotationsOutsideCrop
                    || polygon
                        .iter()
                        .any(|&p| point_in_convex_polygon(p, poly_ccw))
                {
                    out.push(SheetPrimitive::RevisionCloud {
                        polygon,
                        arc_radius_mm,
                        metadata,
                        layer,
                    });
                }
            }
        }
    }
    out
}

/// Emits boundary outline primitives for a projected scope box polygon on [`DrawingLayer::Grid`].
#[must_use]
pub fn scope_box_boundary_primitives(poly_ccw: &[[f64; 2]]) -> Vec<SheetPrimitive> {
    if poly_ccw.len() < 3 {
        return Vec::new();
    }
    vec![SheetPrimitive::Polygon {
        rings: vec![poly_ccw.to_vec()],
        layer: DrawingLayer::Grid,
        fill: false,
    }]
}

/// Sanitizes an arbitrary viewport ID into a deterministic XML-safe SVG `clipPath` identifier.
#[must_use]
pub(crate) fn sanitize_clip_id(viewport_id: &str) -> String {
    let mut id = String::with_capacity(viewport_id.len() + 6);
    id.push_str("clip-");
    for ch in viewport_id.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            id.push(ch);
        } else {
            id.push('_');
        }
    }
    id
}

#[inline]
fn is_annotation_layer(layer: DrawingLayer) -> bool {
    matches!(
        layer,
        DrawingLayer::Dim | DrawingLayer::Grid | DrawingLayer::AnnoText
    )
}

#[inline]
fn cross2(o: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
}

fn intersect_segment_line(
    s: [f64; 2],
    e: [f64; 2],
    line_a: [f64; 2],
    line_b: [f64; 2],
    eps: f64,
) -> Option<[f64; 2]> {
    let ds = cross2(line_a, line_b, s);
    let de = cross2(line_a, line_b, e);
    let denom = ds - de;
    if denom.abs() <= eps {
        return None;
    }
    let t = (ds / denom).clamp(0.0, 1.0);
    Some([s[0] + t * (e[0] - s[0]), s[1] + t * (e[1] - s[1])])
}

fn circle_intersects_convex_polygon(center: [f64; 2], radius: f64, poly_ccw: &[[f64; 2]]) -> bool {
    if !center[0].is_finite() || !center[1].is_finite() || !radius.is_finite() || radius < 0.0 {
        return false;
    }
    if point_in_convex_polygon(center, poly_ccw) {
        return true;
    }
    let r2 = radius * radius + 1e-9;
    for i in 0..poly_ccw.len() {
        let a = poly_ccw[i];
        let b = poly_ccw[(i + 1) % poly_ccw.len()];
        if point_to_segment_dist_sq(center, a, b) <= r2 {
            return true;
        }
    }
    false
}

fn arc_intersects_convex_polygon(
    center: [f64; 2],
    radius: f64,
    start_angle_rad: f64,
    end_angle_rad: f64,
    poly_ccw: &[[f64; 2]],
) -> bool {
    if !center[0].is_finite()
        || !center[1].is_finite()
        || !radius.is_finite()
        || radius < 0.0
        || !start_angle_rad.is_finite()
        || !end_angle_rad.is_finite()
    {
        return false;
    }
    let sweep = crate::paper::ccw_arc_sweep(start_angle_rad, end_angle_rad);
    if sweep <= 1e-9 {
        return false;
    }
    let steps = 16_usize;
    let mut prev = [
        center[0] + radius * start_angle_rad.cos(),
        center[1] + radius * start_angle_rad.sin(),
    ];
    if point_in_convex_polygon(prev, poly_ccw) {
        return true;
    }
    for k in 1..=steps {
        let ang = start_angle_rad + sweep * (k as f64 / steps as f64);
        let curr = [
            center[0] + radius * ang.cos(),
            center[1] + radius * ang.sin(),
        ];
        if point_in_convex_polygon(curr, poly_ccw)
            || clip_segment_to_convex_polygon(prev, curr, poly_ccw).is_some()
        {
            return true;
        }
        prev = curr;
    }
    false
}

fn point_to_segment_dist_sq(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let vx = b[0] - a[0];
    let vy = b[1] - a[1];
    let len2 = vx * vx + vy * vy;
    if len2 <= 1e-18 {
        return (p[0] - a[0]).powi(2) + (p[1] - a[1]).powi(2);
    }
    let t = (((p[0] - a[0]) * vx + (p[1] - a[1]) * vy) / len2).clamp(0.0, 1.0);
    let qx = a[0] + t * vx;
    let qy = a[1] + t * vy;
    (p[0] - qx).powi(2) + (p[1] - qy).powi(2)
}

#[cfg(test)]
mod tests {
    use std::f64::consts::FRAC_PI_4;

    use cadr::hlr::ViewProjection;

    use super::{
        CropAnnotationMode, ScopeBox, clip_polygon_to_convex_polygon, clip_primitives_to_polygon,
        clip_segment_to_convex_polygon, point_in_convex_polygon,
    };
    use crate::error::DrawError;
    use crate::layers::DrawingLayer;
    use crate::paper::{DrawingScale, SheetPrimitive, TextAlign};

    #[test]
    fn scope_box_validation_corners_and_world_aabb() -> Result<(), DrawError> {
        let sb = ScopeBox {
            id: "SB-WING-A".to_owned(),
            name: "Wing A".to_owned(),
            min_m: [0.0, 0.0, 0.0],
            max_m: [10.0, 6.0, 4.0],
            rotation_rad: FRAC_PI_4,
            draw_boundary: true,
        };
        sb.validate()?;
        let corners = sb.corners_3d();
        assert_eq!(corners.len(), 8);
        assert!(sb.contains_point_3d([5.0, 3.0, 2.0]));
        assert!(!sb.contains_point_3d([20.0, 3.0, 2.0]));

        let (lo, hi) = sb.world_aabb();
        assert!((lo[2] - 0.0).abs() < 1e-9);
        assert!((hi[2] - 4.0).abs() < 1e-9);
        assert!(lo[0] < 0.0);
        assert!(hi[0] > 10.0);

        let bad = ScopeBox {
            min_m: [5.0, 0.0, 0.0],
            max_m: [5.0, 6.0, 4.0],
            ..sb
        };
        assert!(bad.validate().is_err());
        Ok(())
    }

    #[test]
    fn cyrus_beck_and_sutherland_hodgman_clip_accurately() -> Result<(), DrawError> {
        let clip_rect = vec![[10.0, 10.0], [50.0, 10.0], [50.0, 40.0], [10.0, 40.0]];

        let seg = clip_segment_to_convex_polygon([0.0, 25.0], [60.0, 25.0], &clip_rect)
            .ok_or_else(|| DrawError::InvalidSheet("expected clipped segment".to_owned()))?;
        assert!((seg.0[0] - 10.0).abs() < 1e-9);
        assert!((seg.1[0] - 50.0).abs() < 1e-9);
        assert!(clip_segment_to_convex_polygon([0.0, 5.0], [60.0, 5.0], &clip_rect).is_none());

        let subject = vec![[0.0, 0.0], [30.0, 0.0], [30.0, 30.0], [0.0, 30.0]];
        let clipped = clip_polygon_to_convex_polygon(&subject, &clip_rect);
        assert_eq!(clipped.len(), 4);
        for pt in &clipped {
            assert!(point_in_convex_polygon(*pt, &clip_rect));
        }

        let sb = ScopeBox {
            id: "SB-1".to_owned(),
            name: "Main".to_owned(),
            min_m: [1.0, 1.0, 0.0],
            max_m: [5.0, 4.0, 3.0],
            rotation_rad: 0.0,
            draw_boundary: true,
        };
        let plan = ViewProjection::plan([0.0, 0.0, 0.0], 20.0)?;
        let poly = sb.projected_crop_polygon_mm(&plan, DrawingScale::scale_1_100(), [0.0, 0.0])?;
        assert_eq!(poly.len(), 4);

        let prims = vec![
            SheetPrimitive::Line {
                a: [0.0, 20.0],
                b: [60.0, 20.0],
                layer: DrawingLayer::WallCut,
            },
            SheetPrimitive::Text {
                pos: [5.0, 20.0],
                height_mm: 2.5,
                content: "OUTSIDE NOTE".to_owned(),
                layer: DrawingLayer::AnnoText,
                align: TextAlign::Left,
            },
        ];
        let keep_annos = clip_primitives_to_polygon(
            prims.clone(),
            &poly,
            CropAnnotationMode::KeepAnnotationsOutsideCrop,
        );
        assert_eq!(keep_annos.len(), 2);

        let clip_all = clip_primitives_to_polygon(prims, &poly, CropAnnotationMode::ClipAll);
        assert_eq!(clip_all.len(), 1);
        Ok(())
    }
}
