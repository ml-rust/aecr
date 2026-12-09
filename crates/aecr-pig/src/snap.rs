//! Precision CAD object snap engine and 3D measurement utilities over [`PigGraph`].

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

use crate::error::PigError;
use crate::graph::{NodePayload, PigGraph};
use crate::ids::NodeId;

const TIE_BREAK_EPS_M: f64 = 1e-9;
const GEOM_EPS: f64 = 1e-12;

/// Geometric object snap target classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum SnapKind {
    /// Segment, wall, box corner, or cylinder axis endpoint.
    Endpoint,
    /// Intersection of two [`NodePayload::GridAxis`] segments.
    GridIntersection,
    /// Plan-view intersection of two non-both-grid segments.
    Intersection,
    /// Midpoint of a segment, box edge, wall centerline, or cylinder axis.
    Midpoint,
    /// Center of a box, cylinder, wall, or level datum origin.
    Center,
    /// Foot of perpendicular from cursor onto a segment or level plane.
    Perpendicular,
    /// Point sampled from a registered point cloud.
    PointCloud,
    /// Nearest clamped point on a segment or level plane.
    Nearest,
}

impl SnapKind {
    /// Returns deterministic tie-break priority (lower rank wins on equal distance).
    #[inline]
    pub const fn priority(self) -> u8 {
        match self {
            Self::Endpoint => 0,
            Self::GridIntersection => 1,
            Self::Intersection => 2,
            Self::Midpoint => 3,
            Self::Center => 4,
            Self::Perpendicular => 5,
            Self::PointCloud => 6,
            Self::Nearest => 7,
        }
    }
}

/// Filter controlling which [`SnapKind`] categories [`SnapEngine`] evaluates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SnapMask {
    /// Enable [`SnapKind::Endpoint`] candidates.
    pub endpoint: bool,
    /// Enable [`SnapKind::Midpoint`] candidates.
    pub midpoint: bool,
    /// Enable [`SnapKind::Center`] candidates.
    pub center: bool,
    /// Enable [`SnapKind::Intersection`] candidates.
    pub intersection: bool,
    /// Enable [`SnapKind::Perpendicular`] candidates.
    pub perpendicular: bool,
    /// Enable [`SnapKind::PointCloud`] candidates.
    pub point_cloud: bool,
    /// Enable [`SnapKind::Nearest`] candidates.
    pub nearest: bool,
    /// Enable [`SnapKind::GridIntersection`] candidates.
    pub grid_intersection: bool,
}

impl SnapMask {
    /// Returns a mask enabling every [`SnapKind`].
    #[inline]
    pub const fn all() -> Self {
        Self {
            endpoint: true,
            midpoint: true,
            center: true,
            intersection: true,
            perpendicular: true,
            point_cloud: true,
            nearest: true,
            grid_intersection: true,
        }
    }

    /// Returns a mask disabling every [`SnapKind`].
    #[inline]
    pub const fn none() -> Self {
        Self {
            endpoint: false,
            midpoint: false,
            center: false,
            intersection: false,
            perpendicular: false,
            point_cloud: false,
            nearest: false,
            grid_intersection: false,
        }
    }

    /// Returns `true` when `kind` is enabled in this mask.
    #[inline]
    pub const fn allows(self, kind: SnapKind) -> bool {
        match kind {
            SnapKind::Endpoint => self.endpoint,
            SnapKind::Midpoint => self.midpoint,
            SnapKind::Center => self.center,
            SnapKind::Intersection => self.intersection,
            SnapKind::Perpendicular => self.perpendicular,
            SnapKind::PointCloud => self.point_cloud,
            SnapKind::Nearest => self.nearest,
            SnapKind::GridIntersection => self.grid_intersection,
        }
    }
}

impl Default for SnapMask {
    fn default() -> Self {
        Self::all()
    }
}

/// Cursor query parameters for [`SnapEngine::find_nearest`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SnapQuery {
    /// Cursor position `[x, y, z]` in world meters.
    pub cursor: [f64; 3],
    /// Maximum Euclidean capture distance in meters.
    pub tolerance_m: f64,
    /// Enabled snap categories.
    pub mask: SnapMask,
}

/// Resolved snap target within a query tolerance.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SnapCandidate {
    /// Snap classification of this target.
    pub kind: SnapKind,
    /// Exact snapped point `[x, y, z]` in world meters.
    pub point: [f64; 3],
    /// Euclidean distance from query cursor to `point` in meters.
    pub distance_m: f64,
    /// Primary source node producing this candidate.
    pub source_node: Option<NodeId>,
    /// Secondary source node for pairwise intersections.
    pub secondary_node: Option<NodeId>,
}

/// Result of measuring 3D displacement and plan azimuth between two points.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MeasureResult {
    /// Total 3D Euclidean distance in meters.
    pub distance_m: f64,
    /// Signed X delta (`b[0] - a[0]`) in meters.
    pub dx: f64,
    /// Signed Y delta (`b[1] - a[1]`) in meters.
    pub dy: f64,
    /// Signed Z delta (`b[2] - a[2]`) in meters.
    pub dz: f64,
    /// Horizontal XY distance in meters.
    pub horizontal_m: f64,
    /// Plan-view azimuth `atan2(dy, dx)` in degrees (`-180.0..=180.0`, `0.0` when vertical).
    pub angle_xy_deg: f64,
}

/// Stateless precision object snap engine over [`PigGraph`] geometry.
#[derive(Debug, Clone, Copy, Default)]
pub struct SnapEngine;

#[derive(Debug, Clone, Copy)]
struct Seg2d {
    node_id: NodeId,
    is_grid: bool,
    start: [f64; 2],
    end: [f64; 2],
    z: f64,
}

#[derive(Debug, Clone, Copy)]
struct Seg3d {
    node_id: NodeId,
    start: [f64; 3],
    end: [f64; 3],
}

impl SnapEngine {
    /// Finds the nearest snap candidate in `graph` within `query.tolerance_m`.
    ///
    /// Ties within `1e-9` m break deterministically by [`SnapKind::priority`], then
    /// `source_node`, then `secondary_node`.
    pub fn find_nearest(graph: &PigGraph, query: &SnapQuery) -> Option<SnapCandidate> {
        if !query.tolerance_m.is_finite()
            || query.tolerance_m < 0.0
            || !is_finite_vec3(query.cursor)
        {
            return None;
        }

        let mut best: Option<SnapCandidate> = None;
        let mut segs_2d: Vec<Seg2d> = Vec::new();
        let mut segs_3d: Vec<Seg3d> = Vec::new();

        for (&node_id, node) in graph.nodes() {
            extract_node_geometry(
                node_id,
                &node.payload,
                query,
                &mut best,
                &mut segs_2d,
                &mut segs_3d,
            );
        }

        if query.mask.perpendicular || query.mask.nearest {
            for seg in &segs_3d {
                evaluate_segment_projection(seg, query, &mut best);
            }
        }

        if query.mask.intersection || query.mask.grid_intersection {
            evaluate_2d_intersections(&segs_2d, query, &mut best);
        }

        best
    }
}

/// Measures 3D distance, component deltas, horizontal distance, and XY azimuth from `a` to `b`.
pub fn measure_between(a: [f64; 3], b: [f64; 3]) -> Result<MeasureResult, PigError> {
    if !is_finite_vec3(a) || !is_finite_vec3(b) {
        return Err(PigError::InvalidParameter(
            "measure_between points must contain only finite coordinates".to_owned(),
        ));
    }

    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let dz = b[2] - a[2];
    let horizontal_m = dx.hypot(dy);
    let distance_m = horizontal_m.hypot(dz);
    let angle_xy_deg = if horizontal_m <= GEOM_EPS {
        0.0
    } else {
        dy.atan2(dx).to_degrees()
    };

    Ok(MeasureResult {
        distance_m,
        dx,
        dy,
        dz,
        horizontal_m,
        angle_xy_deg,
    })
}

/// Measures the interior angle `a - vertex - b` in degrees (`0.0..=180.0`).
pub fn measure_angle_deg(a: [f64; 3], vertex: [f64; 3], b: [f64; 3]) -> Result<f64, PigError> {
    if !is_finite_vec3(a) || !is_finite_vec3(vertex) || !is_finite_vec3(b) {
        return Err(PigError::InvalidParameter(
            "measure_angle_deg points must contain only finite coordinates".to_owned(),
        ));
    }

    let va = sub3(a, vertex);
    let vb = sub3(b, vertex);
    let la = norm3(va);
    let lb = norm3(vb);
    if la <= GEOM_EPS || lb <= GEOM_EPS {
        return Err(PigError::InvalidParameter(
            "measure_angle_deg requires non-zero ray lengths from vertex".to_owned(),
        ));
    }

    let cos_theta = (dot3(va, vb) / (la * lb)).clamp(-1.0, 1.0);
    Ok(cos_theta.acos().to_degrees())
}

fn extract_node_geometry(
    node_id: NodeId,
    payload: &NodePayload,
    query: &SnapQuery,
    best: &mut Option<SnapCandidate>,
    segs_2d: &mut Vec<Seg2d>,
    segs_3d: &mut Vec<Seg3d>,
) {
    let collect_2d = query.mask.intersection || query.mask.grid_intersection;
    let collect_3d = query.mask.perpendicular || query.mask.nearest;

    match payload {
        NodePayload::GridAxis { start, end, .. } => {
            if !is_finite_vec2(*start) || !is_finite_vec2(*end) {
                return;
            }
            let p0 = [start[0], start[1], 0.0];
            let p1 = [end[0], end[1], 0.0];
            let mid = midpoint3(p0, p1);
            consider(best, query, SnapKind::Endpoint, p0, Some(node_id), None);
            consider(best, query, SnapKind::Endpoint, p1, Some(node_id), None);
            consider(best, query, SnapKind::Midpoint, mid, Some(node_id), None);
            if collect_2d {
                segs_2d.push(Seg2d {
                    node_id,
                    is_grid: true,
                    start: *start,
                    end: *end,
                    z: 0.0,
                });
            }
            if collect_3d {
                segs_3d.push(Seg3d {
                    node_id,
                    start: p0,
                    end: p1,
                });
            }
        }
        NodePayload::BoxSolid { origin, size } => {
            if !is_finite_vec3(*origin) || !is_finite_vec3(*size) {
                return;
            }
            let x0 = origin[0];
            let y0 = origin[1];
            let z0 = origin[2];
            let x1 = x0 + size[0];
            let y1 = y0 + size[1];
            let z1 = z0 + size[2];

            let corners = [
                [x0, y0, z0],
                [x1, y0, z0],
                [x1, y1, z0],
                [x0, y1, z0],
                [x0, y0, z1],
                [x1, y0, z1],
                [x1, y1, z1],
                [x0, y1, z1],
            ];
            for c in corners {
                consider(best, query, SnapKind::Endpoint, c, Some(node_id), None);
            }

            let center = [x0 + 0.5 * size[0], y0 + 0.5 * size[1], z0 + 0.5 * size[2]];
            consider(best, query, SnapKind::Center, center, Some(node_id), None);

            let edges: [(usize, usize); 12] = [
                (0, 1),
                (1, 2),
                (2, 3),
                (3, 0),
                (4, 5),
                (5, 6),
                (6, 7),
                (7, 4),
                (0, 4),
                (1, 5),
                (2, 6),
                (3, 7),
            ];
            for (i, j) in edges {
                let a = corners[i];
                let b = corners[j];
                consider(
                    best,
                    query,
                    SnapKind::Midpoint,
                    midpoint3(a, b),
                    Some(node_id),
                    None,
                );
                if collect_3d {
                    segs_3d.push(Seg3d {
                        node_id,
                        start: a,
                        end: b,
                    });
                }
            }

            if collect_2d {
                for (i, j) in [(0, 1), (1, 2), (2, 3), (3, 0)] {
                    segs_2d.push(Seg2d {
                        node_id,
                        is_grid: false,
                        start: [corners[i][0], corners[i][1]],
                        end: [corners[j][0], corners[j][1]],
                        z: z0,
                    });
                }
            }
        }
        NodePayload::CylinderSolid {
            origin,
            axis,
            radius,
            height,
        } => {
            if !is_finite_vec3(*origin)
                || !is_finite_vec3(*axis)
                || !radius.is_finite()
                || !height.is_finite()
            {
                return;
            }
            let axis_len = norm3(*axis);
            if axis_len <= GEOM_EPS {
                return;
            }
            let unit = [axis[0] / axis_len, axis[1] / axis_len, axis[2] / axis_len];
            let base = *origin;
            let top = [
                origin[0] + unit[0] * height,
                origin[1] + unit[1] * height,
                origin[2] + unit[2] * height,
            ];
            let mid = midpoint3(base, top);

            consider(best, query, SnapKind::Center, base, Some(node_id), None);
            consider(best, query, SnapKind::Center, top, Some(node_id), None);
            consider(best, query, SnapKind::Center, mid, Some(node_id), None);
            consider(best, query, SnapKind::Endpoint, base, Some(node_id), None);
            consider(best, query, SnapKind::Endpoint, top, Some(node_id), None);
            consider(best, query, SnapKind::Midpoint, mid, Some(node_id), None);
            if collect_3d {
                segs_3d.push(Seg3d {
                    node_id,
                    start: base,
                    end: top,
                });
            }
        }
        NodePayload::Level { elevation_m, .. } => {
            if !elevation_m.is_finite() {
                return;
            }
            let datum_origin = [0.0, 0.0, *elevation_m];
            let projected = [query.cursor[0], query.cursor[1], *elevation_m];
            consider(
                best,
                query,
                SnapKind::Center,
                datum_origin,
                Some(node_id),
                None,
            );
            consider(
                best,
                query,
                SnapKind::Perpendicular,
                projected,
                Some(node_id),
                None,
            );
            consider(
                best,
                query,
                SnapKind::Nearest,
                projected,
                Some(node_id),
                None,
            );
        }
        NodePayload::CustomJson(val) => {
            if let Some(wall) = extract_wall_json(val) {
                let z0 = wall.base_elevation_m;
                let z1 = z0 + wall.height_m;
                let b0 = [wall.start[0], wall.start[1], z0];
                let b1 = [wall.end[0], wall.end[1], z0];
                let t0 = [wall.start[0], wall.start[1], z1];
                let t1 = [wall.end[0], wall.end[1], z1];
                let mid_b = midpoint3(b0, b1);
                let mid_t = midpoint3(t0, t1);
                let center = midpoint3(mid_b, mid_t);

                consider(best, query, SnapKind::Endpoint, b0, Some(node_id), None);
                consider(best, query, SnapKind::Endpoint, b1, Some(node_id), None);
                consider(best, query, SnapKind::Endpoint, t0, Some(node_id), None);
                consider(best, query, SnapKind::Endpoint, t1, Some(node_id), None);
                consider(best, query, SnapKind::Midpoint, mid_b, Some(node_id), None);
                consider(best, query, SnapKind::Midpoint, mid_t, Some(node_id), None);
                consider(best, query, SnapKind::Center, center, Some(node_id), None);

                if collect_2d {
                    segs_2d.push(Seg2d {
                        node_id,
                        is_grid: false,
                        start: wall.start,
                        end: wall.end,
                        z: z0,
                    });
                }
                if collect_3d {
                    segs_3d.push(Seg3d {
                        node_id,
                        start: b0,
                        end: b1,
                    });
                    segs_3d.push(Seg3d {
                        node_id,
                        start: t0,
                        end: t1,
                    });
                }
            }
        }
        NodePayload::DatumPlane { .. }
        | NodePayload::ScalarParam { .. }
        | NodePayload::Placement { .. }
        | NodePayload::CustomMsgPack(_) => {}
    }
}

struct WallGeom {
    start: [f64; 2],
    end: [f64; 2],
    base_elevation_m: f64,
    height_m: f64,
}

fn extract_wall_json(value: &serde_json::Value) -> Option<WallGeom> {
    let map = value.as_object()?;
    let start_arr = map.get("start")?.as_array()?;
    let end_arr = map.get("end")?.as_array()?;
    if start_arr.len() < 2 || end_arr.len() < 2 {
        return None;
    }
    let sx = start_arr.first()?.as_f64()?;
    let sy = start_arr.get(1)?.as_f64()?;
    let ex = end_arr.first()?.as_f64()?;
    let ey = end_arr.get(1)?.as_f64()?;
    let height_m = map.get("height_m")?.as_f64()?;
    let base_elevation_m = map
        .get("base_elevation_m")
        .and_then(serde_json::Value::as_f64)
        .or_else(|| start_arr.get(2).and_then(serde_json::Value::as_f64))
        .unwrap_or(0.0);

    if !sx.is_finite()
        || !sy.is_finite()
        || !ex.is_finite()
        || !ey.is_finite()
        || !height_m.is_finite()
        || !base_elevation_m.is_finite()
    {
        return None;
    }

    Some(WallGeom {
        start: [sx, sy],
        end: [ex, ey],
        base_elevation_m,
        height_m,
    })
}

fn evaluate_segment_projection(seg: &Seg3d, query: &SnapQuery, best: &mut Option<SnapCandidate>) {
    let ab = sub3(seg.end, seg.start);
    let len_sq = dot3(ab, ab);
    if !len_sq.is_finite() || len_sq <= GEOM_EPS * GEOM_EPS {
        return;
    }
    let ac = sub3(query.cursor, seg.start);
    let t = dot3(ac, ab) / len_sq;

    if query.mask.perpendicular && (0.0..=1.0).contains(&t) {
        let foot = [
            seg.start[0] + t * ab[0],
            seg.start[1] + t * ab[1],
            seg.start[2] + t * ab[2],
        ];
        consider(
            best,
            query,
            SnapKind::Perpendicular,
            foot,
            Some(seg.node_id),
            None,
        );
    }

    if query.mask.nearest {
        let tc = t.clamp(0.0, 1.0);
        let nearest = [
            seg.start[0] + tc * ab[0],
            seg.start[1] + tc * ab[1],
            seg.start[2] + tc * ab[2],
        ];
        consider(
            best,
            query,
            SnapKind::Nearest,
            nearest,
            Some(seg.node_id),
            None,
        );
    }
}

fn evaluate_2d_intersections(segs: &[Seg2d], query: &SnapQuery, best: &mut Option<SnapCandidate>) {
    for (i, a) in segs.iter().enumerate() {
        for b in segs.iter().skip(i + 1) {
            if a.node_id == b.node_id {
                continue;
            }
            let kind = if a.is_grid && b.is_grid {
                SnapKind::GridIntersection
            } else {
                SnapKind::Intersection
            };
            if !query.mask.allows(kind) {
                continue;
            }
            if let Some(pt_xy) = intersect_segments_2d(a.start, a.end, b.start, b.end) {
                let (src, sec) = if a.node_id <= b.node_id {
                    (a.node_id, b.node_id)
                } else {
                    (b.node_id, a.node_id)
                };
                let z = 0.5 * (a.z + b.z);
                consider(
                    best,
                    query,
                    kind,
                    [pt_xy[0], pt_xy[1], z],
                    Some(src),
                    Some(sec),
                );
            }
        }
    }
}

fn intersect_segments_2d(
    p0: [f64; 2],
    p1: [f64; 2],
    q0: [f64; 2],
    q1: [f64; 2],
) -> Option<[f64; 2]> {
    let rx = p1[0] - p0[0];
    let ry = p1[1] - p0[1];
    let sx = q1[0] - q0[0];
    let sy = q1[1] - q0[1];

    let denom = rx * sy - ry * sx;
    if !denom.is_finite() || denom.abs() <= GEOM_EPS {
        return None;
    }

    let qpx = q0[0] - p0[0];
    let qpy = q0[1] - p0[1];
    let t = (qpx * sy - qpy * sx) / denom;
    let u = (qpx * ry - qpy * rx) / denom;

    if (-1e-9..=1.0 + 1e-9).contains(&t) && (-1e-9..=1.0 + 1e-9).contains(&u) {
        let tc = t.clamp(0.0, 1.0);
        Some([p0[0] + tc * rx, p0[1] + tc * ry])
    } else {
        None
    }
}

fn consider(
    best: &mut Option<SnapCandidate>,
    query: &SnapQuery,
    kind: SnapKind,
    point: [f64; 3],
    source_node: Option<NodeId>,
    secondary_node: Option<NodeId>,
) {
    if !query.mask.allows(kind) || !is_finite_vec3(point) {
        return;
    }
    let distance_m = norm3(sub3(point, query.cursor));
    if !distance_m.is_finite() || distance_m > query.tolerance_m {
        return;
    }

    let candidate = SnapCandidate {
        kind,
        point,
        distance_m,
        source_node,
        secondary_node,
    };

    match best {
        None => *best = Some(candidate),
        Some(current) => {
            if compare_candidates(&candidate, current) == Ordering::Less {
                *best = Some(candidate);
            }
        }
    }
}

fn compare_candidates(a: &SnapCandidate, b: &SnapCandidate) -> Ordering {
    let dist_diff = (a.distance_m - b.distance_m).abs();
    if dist_diff > TIE_BREAK_EPS_M {
        return a.distance_m.total_cmp(&b.distance_m);
    }
    a.kind
        .priority()
        .cmp(&b.kind.priority())
        .then_with(|| a.source_node.cmp(&b.source_node))
        .then_with(|| a.secondary_node.cmp(&b.secondary_node))
}

#[inline]
fn is_finite_vec2(v: [f64; 2]) -> bool {
    v[0].is_finite() && v[1].is_finite()
}

#[inline]
fn is_finite_vec3(v: [f64; 3]) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite()
}

#[inline]
fn sub3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn norm3(v: [f64; 3]) -> f64 {
    v[0].hypot(v[1]).hypot(v[2])
}

#[inline]
fn midpoint3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        0.5 * (a[0] + b[0]),
        0.5 * (a[1] + b[1]),
        0.5 * (a[2] + b[2]),
    ]
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{SnapEngine, SnapKind, SnapMask, SnapQuery, measure_angle_deg, measure_between};
    use crate::error::PigError;
    use crate::graph::{NodeKind, NodePayload, PigGraph, PigNode};
    use crate::ids::{ContentHash, ElementGuid, NodeId};

    fn make_node(id: u64, kind: NodeKind, payload: NodePayload) -> PigNode {
        PigNode {
            id: NodeId(id),
            guid: ElementGuid::from_seed(&id.to_le_bytes()),
            name: format!("node_{id}"),
            kind,
            inputs: Vec::new(),
            anchors: Vec::new(),
            payload,
            content_hash: ContentHash::ZERO,
        }
    }

    fn approx_eq(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn snaps_all_seven_kinds_and_level_datum() -> Result<(), PigError> {
        let mut graph = PigGraph::new();
        graph.insert_node(make_node(
            1,
            NodeKind::Datum,
            NodePayload::GridAxis {
                start: [0.0, 0.0],
                end: [10.0, 0.0],
                label: "A".to_owned(),
            },
        ))?;
        graph.insert_node(make_node(
            2,
            NodeKind::Datum,
            NodePayload::GridAxis {
                start: [4.0, -5.0],
                end: [4.0, 5.0],
                label: "1".to_owned(),
            },
        ))?;
        graph.insert_node(make_node(
            3,
            NodeKind::SolidFeature,
            NodePayload::BoxSolid {
                origin: [20.0, 20.0, 0.0],
                size: [4.0, 2.0, 3.0],
            },
        ))?;
        graph.insert_node(make_node(
            4,
            NodeKind::SolidFeature,
            NodePayload::CylinderSolid {
                origin: [30.0, 30.0, 0.0],
                axis: [0.0, 0.0, 1.0],
                radius: 0.5,
                height: 4.0,
            },
        ))?;
        graph.insert_node(make_node(
            5,
            NodeKind::SolidFeature,
            NodePayload::CustomJson(json!({
                "start": [0.0, 10.0],
                "end": [8.0, 10.0],
                "height_m": 3.0,
                "thickness_m": 0.2
            })),
        ))?;
        graph.insert_node(make_node(
            6,
            NodeKind::SolidFeature,
            NodePayload::CustomJson(json!({
                "start": [6.0, 8.0],
                "end": [6.0, 14.0],
                "height_m": 3.0,
                "thickness_m": 0.2
            })),
        ))?;
        graph.insert_node(make_node(
            7,
            NodeKind::Datum,
            NodePayload::Level {
                elevation_m: 3.5,
                name: "Level 02".to_owned(),
            },
        ))?;

        // 1. Endpoint on GridAxis (cursor just past start so Endpoint beats Nearest by priority)
        let ep = SnapEngine::find_nearest(
            &graph,
            &SnapQuery {
                cursor: [-0.05, 0.05, 0.0],
                tolerance_m: 0.2,
                mask: SnapMask::all(),
            },
        )
        .ok_or_else(|| PigError::InvalidParameter("expected endpoint snap".to_owned()))?;
        assert_eq!(ep.kind, SnapKind::Endpoint);
        assert_eq!(ep.source_node, Some(NodeId(1)));
        assert!(approx_eq(ep.point[0], 0.0) && approx_eq(ep.point[1], 0.0));

        // 2. GridIntersection between GridAxis 1 and 2 at (4, 0, 0)
        let gi = SnapEngine::find_nearest(
            &graph,
            &SnapQuery {
                cursor: [4.0, 0.0, 0.0],
                tolerance_m: 0.2,
                mask: SnapMask::all(),
            },
        )
        .ok_or_else(|| PigError::InvalidParameter("expected grid intersection".to_owned()))?;
        assert_eq!(gi.kind, SnapKind::GridIntersection);
        assert_eq!(gi.source_node, Some(NodeId(1)));
        assert_eq!(gi.secondary_node, Some(NodeId(2)));
        assert!(approx_eq(gi.point[0], 4.0) && approx_eq(gi.point[1], 0.0));

        // 3. Wall-wall Intersection at (6, 10, 0)
        let ix = SnapEngine::find_nearest(
            &graph,
            &SnapQuery {
                cursor: [6.0, 10.0, 0.0],
                tolerance_m: 0.2,
                mask: SnapMask::all(),
            },
        )
        .ok_or_else(|| PigError::InvalidParameter("expected wall intersection".to_owned()))?;
        assert_eq!(ix.kind, SnapKind::Intersection);
        assert_eq!(ix.source_node, Some(NodeId(5)));
        assert_eq!(ix.secondary_node, Some(NodeId(6)));
        assert!(approx_eq(ix.point[0], 6.0) && approx_eq(ix.point[1], 10.0));

        // 4. Midpoint on wall 5 at (4, 10, 0)
        let mp = SnapEngine::find_nearest(
            &graph,
            &SnapQuery {
                cursor: [4.0, 10.0, 0.0],
                tolerance_m: 0.2,
                mask: SnapMask::all(),
            },
        )
        .ok_or_else(|| PigError::InvalidParameter("expected wall midpoint".to_owned()))?;
        assert_eq!(mp.kind, SnapKind::Midpoint);
        assert_eq!(mp.source_node, Some(NodeId(5)));
        assert!(approx_eq(mp.point[0], 4.0) && approx_eq(mp.point[1], 10.0));

        // 5. Center on BoxSolid 3 at (22, 21, 1.5)
        let center_box = SnapEngine::find_nearest(
            &graph,
            &SnapQuery {
                cursor: [22.01, 21.0, 1.5],
                tolerance_m: 0.2,
                mask: SnapMask::all(),
            },
        )
        .ok_or_else(|| PigError::InvalidParameter("expected box center".to_owned()))?;
        assert_eq!(center_box.kind, SnapKind::Center);
        assert_eq!(center_box.source_node, Some(NodeId(3)));

        // 6. Center on CylinderSolid 4 at (30, 30, 2.0) when only Center is enabled
        let mut center_only = SnapMask::none();
        center_only.center = true;
        let center_cyl = SnapEngine::find_nearest(
            &graph,
            &SnapQuery {
                cursor: [30.05, 30.0, 2.0],
                tolerance_m: 0.2,
                mask: center_only,
            },
        )
        .ok_or_else(|| PigError::InvalidParameter("expected cylinder center".to_owned()))?;
        assert_eq!(center_cyl.kind, SnapKind::Center);
        assert_eq!(center_cyl.source_node, Some(NodeId(4)));

        // 7. Perpendicular foot on GridAxis 1 at (2.5, 0, 0)
        let perp = SnapEngine::find_nearest(
            &graph,
            &SnapQuery {
                cursor: [2.5, 0.1, 0.0],
                tolerance_m: 0.2,
                mask: SnapMask::all(),
            },
        )
        .ok_or_else(|| PigError::InvalidParameter("expected perpendicular snap".to_owned()))?;
        assert_eq!(perp.kind, SnapKind::Perpendicular);
        assert_eq!(perp.source_node, Some(NodeId(1)));
        assert!(approx_eq(perp.point[0], 2.5) && approx_eq(perp.point[1], 0.0));

        // 8. Nearest snap when perpendicular/endpoint are masked off
        let mut nearest_only = SnapMask::none();
        nearest_only.nearest = true;
        let nearest = SnapEngine::find_nearest(
            &graph,
            &SnapQuery {
                cursor: [10.1, 0.0, 0.0],
                tolerance_m: 0.2,
                mask: nearest_only,
            },
        )
        .ok_or_else(|| PigError::InvalidParameter("expected nearest snap".to_owned()))?;
        assert_eq!(nearest.kind, SnapKind::Nearest);
        assert!(approx_eq(nearest.point[0], 10.0));

        // 9. Level datum plane snap at z = 3.5
        let lvl = SnapEngine::find_nearest(
            &graph,
            &SnapQuery {
                cursor: [100.0, 100.0, 3.55],
                tolerance_m: 0.2,
                mask: SnapMask::all(),
            },
        )
        .ok_or_else(|| PigError::InvalidParameter("expected level datum snap".to_owned()))?;
        assert_eq!(lvl.kind, SnapKind::Perpendicular);
        assert_eq!(lvl.source_node, Some(NodeId(7)));
        assert!(approx_eq(lvl.point[2], 3.5));

        Ok(())
    }

    #[test]
    fn tie_breaks_by_kind_priority_then_node_id() -> Result<(), PigError> {
        let mut graph = PigGraph::new();
        // Both nodes share exact endpoint (0, 0, 0).
        graph.insert_node(make_node(
            10,
            NodeKind::Datum,
            NodePayload::GridAxis {
                start: [0.0, 0.0],
                end: [5.0, 0.0],
                label: "A".to_owned(),
            },
        ))?;
        graph.insert_node(make_node(
            5,
            NodeKind::Datum,
            NodePayload::GridAxis {
                start: [0.0, 0.0],
                end: [0.0, 5.0],
                label: "1".to_owned(),
            },
        ))?;

        // At exact (0, 0, 0): Endpoint beats GridIntersection, and NodeId(5) beats NodeId(10).
        let snap = SnapEngine::find_nearest(
            &graph,
            &SnapQuery {
                cursor: [0.0, 0.0, 0.0],
                tolerance_m: 0.1,
                mask: SnapMask::all(),
            },
        )
        .ok_or_else(|| PigError::InvalidParameter("expected snap".to_owned()))?;
        assert_eq!(snap.kind, SnapKind::Endpoint);
        assert_eq!(snap.source_node, Some(NodeId(5)));
        Ok(())
    }

    #[test]
    fn measure_between_and_angle_compute_exact_values() -> Result<(), PigError> {
        let m = measure_between([1.0, 2.0, 3.0], [4.0, 6.0, 3.0])?;
        assert!(approx_eq(m.dx, 3.0));
        assert!(approx_eq(m.dy, 4.0));
        assert!(approx_eq(m.dz, 0.0));
        assert!(approx_eq(m.horizontal_m, 5.0));
        assert!(approx_eq(m.distance_m, 5.0));
        assert!(approx_eq(m.angle_xy_deg, 4.0_f64.atan2(3.0).to_degrees()));

        let vertical = measure_between([0.0, 0.0, 0.0], [0.0, 0.0, 12.0])?;
        assert!(approx_eq(vertical.horizontal_m, 0.0));
        assert!(approx_eq(vertical.distance_m, 12.0));
        assert!(approx_eq(vertical.angle_xy_deg, 0.0));

        let right_angle = measure_angle_deg([1.0, 0.0, 0.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0])?;
        assert!(approx_eq(right_angle, 90.0));

        let straight = measure_angle_deg([-2.0, 0.0, 0.0], [0.0, 0.0, 0.0], [3.0, 0.0, 0.0])?;
        assert!(approx_eq(straight, 180.0));

        assert!(measure_between([f64::NAN, 0.0, 0.0], [1.0, 0.0, 0.0]).is_err());
        assert!(measure_angle_deg([0.0, 0.0, 0.0], [0.0, 0.0, 0.0], [1.0, 0.0, 0.0]).is_err());
        Ok(())
    }

    #[test]
    fn point_cloud_snap_kind_priority_and_mask_toggle() {
        assert!(SnapKind::Endpoint.priority() < SnapKind::PointCloud.priority());
        assert!(SnapKind::Perpendicular.priority() < SnapKind::PointCloud.priority());
        assert!(SnapKind::PointCloud.priority() < SnapKind::Nearest.priority());

        let default_mask = SnapMask::default();
        assert!(default_mask.point_cloud);
        assert!(default_mask.allows(SnapKind::PointCloud));

        let mut mask = SnapMask::all();
        assert!(mask.allows(SnapKind::PointCloud));
        mask.point_cloud = false;
        assert!(!mask.allows(SnapKind::PointCloud));

        let mut none_mask = SnapMask::none();
        assert!(!none_mask.allows(SnapKind::PointCloud));
        none_mask.point_cloud = true;
        assert!(none_mask.allows(SnapKind::PointCloud));
    }
}
