//! Plan/section cut-plane filtering, room boundary extraction, and view-scoped annotations.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::bim_context::ViewBimFilter;
use crate::datum::DatumAnchor;
use crate::error::PigError;
use crate::graph::{NodeKind, NodePayload, PigGraph, PigNode};
use crate::ids::NodeId;

const GEOM_EPS: f64 = 1e-9;
const VERTEX_SNAP_EPS: f64 = 1e-6;

/// Architectural view classification governing cut-plane direction and annotation visibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PigViewKind {
    /// Horizontal floor plan view looking downward from the cut plane.
    FloorPlan,
    /// Horizontal reflected ceiling plan view looking upward from the cut plane.
    ReflectedCeilingPlan,
    /// Vertical section view cutting through the building model.
    Section,
    /// Orthographic vertical exterior or interior elevation view.
    Elevation,
}

/// Level-relative horizontal view range and cut-plane filter.
///
/// When `look_up` is `false` (floor plan), elements overlapping `[bottom, cut]` are included,
/// preventing raised walls starting above `cut_offset_m` from enclosing lower-level rooms. When
/// `look_up` is `true` (reflected ceiling plan), elements overlapping `[cut, top]` are included.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LevelCutPlaneFilter {
    /// Reference datum elevation of the host building level in meters.
    pub level_elevation_m: f64,
    /// Cut plane offset relative to `level_elevation_m` in meters.
    pub cut_offset_m: f64,
    /// Top clip offset relative to `level_elevation_m` in meters.
    pub top_offset_m: f64,
    /// Bottom clip offset relative to `level_elevation_m` in meters.
    pub bottom_offset_m: f64,
    /// `false` for downward-looking floor plans, `true` for upward-looking reflected ceiling plans.
    pub look_up: bool,
}

impl Default for LevelCutPlaneFilter {
    fn default() -> Self {
        Self::for_floor_plan(0.0)
    }
}

impl LevelCutPlaneFilter {
    /// Creates a standard downward-looking floor plan cut-plane filter at `level_elevation_m`.
    #[must_use]
    pub const fn for_floor_plan(level_elevation_m: f64) -> Self {
        Self {
            level_elevation_m,
            cut_offset_m: 1.2,
            top_offset_m: 2.4,
            bottom_offset_m: 0.0,
            look_up: false,
        }
    }

    /// Creates a standard upward-looking reflected ceiling plan filter at `level_elevation_m`.
    #[must_use]
    pub const fn for_rcp(level_elevation_m: f64) -> Self {
        Self {
            level_elevation_m,
            cut_offset_m: 2.3,
            top_offset_m: 3.2,
            bottom_offset_m: 2.3,
            look_up: true,
        }
    }

    /// Checks that all elevations are finite and satisfy `bottom_offset_m <= cut_offset_m <= top_offset_m`.
    pub fn validate(&self) -> Result<(), PigError> {
        if !self.level_elevation_m.is_finite()
            || !self.cut_offset_m.is_finite()
            || !self.top_offset_m.is_finite()
            || !self.bottom_offset_m.is_finite()
        {
            return Err(PigError::InvalidParameter(
                "LevelCutPlaneFilter elevations and offsets must be finite".to_owned(),
            ));
        }
        if self.bottom_offset_m > self.cut_offset_m {
            return Err(PigError::InvalidParameter(format!(
                "LevelCutPlaneFilter bottom_offset_m ({}) must be <= cut_offset_m ({})",
                self.bottom_offset_m, self.cut_offset_m
            )));
        }
        if self.cut_offset_m > self.top_offset_m {
            return Err(PigError::InvalidParameter(format!(
                "LevelCutPlaneFilter cut_offset_m ({}) must be <= top_offset_m ({})",
                self.cut_offset_m, self.top_offset_m
            )));
        }
        Ok(())
    }

    /// Returns `true` when vertical interval `[z_min, z_max]` intersects this view's active band.
    ///
    /// Floor plans (`look_up == false`) test positive vertical intersection against
    /// `[level_elevation_m + bottom_offset_m, level_elevation_m + cut_offset_m]`. Reflected
    /// ceiling plans (`look_up == true`) test `[level_elevation_m + cut_offset_m, level_elevation_m + top_offset_m]`.
    #[must_use]
    pub fn includes_z_interval(&self, z_min: f64, z_max: f64) -> bool {
        if !z_min.is_finite()
            || !z_max.is_finite()
            || !self.level_elevation_m.is_finite()
            || !self.cut_offset_m.is_finite()
            || !self.top_offset_m.is_finite()
            || !self.bottom_offset_m.is_finite()
        {
            return false;
        }
        let (lo, hi) = if z_min <= z_max {
            (z_min, z_max)
        } else {
            (z_max, z_min)
        };
        let cut_z = self.level_elevation_m + self.cut_offset_m;
        let (band_lo, band_hi) = if self.look_up {
            (cut_z, self.level_elevation_m + self.top_offset_m)
        } else {
            (self.level_elevation_m + self.bottom_offset_m, cut_z)
        };
        if band_lo > band_hi {
            return false;
        }
        if (hi - lo) <= GEOM_EPS {
            return lo >= band_lo - GEOM_EPS && lo <= band_hi + GEOM_EPS;
        }
        if (band_hi - band_lo) <= GEOM_EPS {
            return lo <= band_hi + GEOM_EPS && hi >= band_lo - GEOM_EPS;
        }
        lo < band_hi - GEOM_EPS && hi > band_lo + GEOM_EPS
    }
}

/// Wall reference convention used when measuring enclosed room boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum WallBoundaryMode {
    /// Measure along wall structural centerlines.
    Centerline,
    /// Offset each bounding wall centerline inward by half its wall thickness.
    FinishFace,
}

/// Extracted 2D/3D enclosed boundary loop and validated Shoelace area for a [`NodeKind::Space`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoomBoundary {
    /// Backing [`NodeKind::Space`] identifier.
    pub space_id: NodeId,
    /// Optional host datum level identifier.
    pub level_id: Option<NodeId>,
    /// Wall measurement mode applied during extraction.
    pub boundary_mode: WallBoundaryMode,
    /// Closed 2D polygon boundary loops in world XY meters (outer shell first).
    pub boundary_loops_2d: Vec<Vec<[f64; 2]>>,
    /// Floor elevation of the room in meters.
    pub base_elevation_m: f64,
    /// Clear room height in meters.
    pub height_m: f64,
    /// Sorted identifiers of the walls enclosing this room at the active cut plane.
    pub bounding_wall_ids: Vec<NodeId>,
    /// Validated net planar area in square meters computed via the Shoelace formula.
    pub area_m2: f64,
}

impl RoomBoundary {
    /// Validates finite room elevation/height, closed non-degenerate loops, and Shoelace area.
    pub fn validate(&self) -> Result<(), PigError> {
        if !self.base_elevation_m.is_finite() {
            return Err(PigError::InvalidParameter(format!(
                "RoomBoundary.base_elevation_m must be finite, got {}",
                self.base_elevation_m
            )));
        }
        if !self.height_m.is_finite() || self.height_m <= 0.0 {
            return Err(PigError::InvalidParameter(format!(
                "RoomBoundary.height_m must be finite and positive, got {}",
                self.height_m
            )));
        }
        if !self.area_m2.is_finite() || self.area_m2 <= GEOM_EPS {
            return Err(PigError::InvalidParameter(format!(
                "RoomBoundary.area_m2 must be finite and positive, got {}",
                self.area_m2
            )));
        }
        let computed = shoelace_polygon_area_m2(&self.boundary_loops_2d)?;
        let tol = 1e-6 * computed.max(1.0);
        if (computed - self.area_m2).abs() > tol {
            return Err(PigError::InvalidParameter(format!(
                "RoomBoundary.area_m2 ({}) disagrees with Shoelace polygon area ({computed})",
                self.area_m2
            )));
        }
        Ok(())
    }
}

/// Computes the signed 2D Shoelace area of a closed polygon loop (`> 0` for CCW, `< 0` for CW).
///
/// Rejects non-finite coordinates, fewer than three distinct vertices, and zero-area degenerate loops.
pub fn shoelace_signed_area_2d(pts: &[[f64; 2]]) -> Result<f64, PigError> {
    if pts.len() < 3 {
        return Err(PigError::InvalidParameter(
            "closed room boundary loop must contain at least 3 vertices".to_owned(),
        ));
    }
    for &[x, y] in pts {
        if !x.is_finite() || !y.is_finite() {
            return Err(PigError::InvalidParameter(
                "room boundary loop contains non-finite coordinate".to_owned(),
            ));
        }
    }
    let mut trimmed = pts;
    if let (Some(first), Some(last)) = (pts.first(), pts.last())
        && (first[0] - last[0]).hypot(first[1] - last[1]) <= GEOM_EPS
    {
        trimmed = &pts[..pts.len() - 1];
    }
    if trimmed.len() < 3 {
        return Err(PigError::InvalidParameter(
            "closed room boundary loop must contain at least 3 distinct vertices".to_owned(),
        ));
    }

    let mut sum2 = 0.0_f64;
    for i in 0..trimmed.len() {
        let a = trimmed[i];
        let b = trimmed[(i + 1) % trimmed.len()];
        sum2 += a[0] * b[1] - b[0] * a[1];
    }
    let area = 0.5 * sum2;
    if !area.is_finite() || area.abs() <= GEOM_EPS {
        return Err(PigError::InvalidParameter(
            "room boundary loop has zero Shoelace area".to_owned(),
        ));
    }
    Ok(area)
}

/// Computes validated net planar area in square meters across one or more closed 2D loops.
pub fn shoelace_polygon_area_m2(loops: &[Vec<[f64; 2]>]) -> Result<f64, PigError> {
    if loops.is_empty() {
        return Err(PigError::InvalidParameter(
            "RoomBoundary must contain at least one closed loop".to_owned(),
        ));
    }
    let mut signed_total = 0.0_f64;
    for loop_pts in loops {
        signed_total += shoelace_signed_area_2d(loop_pts)?;
    }
    let net_area = signed_total.abs();
    if !net_area.is_finite() || net_area <= GEOM_EPS {
        return Err(PigError::InvalidParameter(
            "RoomBoundary loops enclose zero net area".to_owned(),
        ));
    }
    Ok(net_area)
}

/// Extracts the enclosed 2D boundary polygon for `space_id` from walls active at `cut_plane`.
///
/// Walls outside `cut_plane`'s active vertical band (such as raised clerestory walls or upper-storey
/// walls) are excluded before planar face extraction so they cannot enclose lower-level rooms.
pub fn extract_room_boundary(
    graph: &PigGraph,
    space_id: NodeId,
    cut_plane: &LevelCutPlaneFilter,
    boundary_mode: WallBoundaryMode,
) -> Result<RoomBoundary, PigError> {
    extract_room_boundary_filtered(graph, space_id, cut_plane, None, boundary_mode)
}

/// Extracts the enclosed 2D boundary polygon for `space_id`, filtering walls by both `cut_plane`
/// and an optional [`ViewBimFilter`].
pub fn extract_room_boundary_filtered(
    graph: &PigGraph,
    space_id: NodeId,
    cut_plane: &LevelCutPlaneFilter,
    bim_filter: Option<&ViewBimFilter>,
    boundary_mode: WallBoundaryMode,
) -> Result<RoomBoundary, PigError> {
    cut_plane.validate()?;
    let space_node = graph
        .get(space_id)
        .ok_or(PigError::NodeNotFound(space_id))?;
    if space_node.kind != NodeKind::Space {
        return Err(PigError::InvalidParameter(format!(
            "node {space_id} has kind {:?}, expected Space",
            space_node.kind
        )));
    }

    let space_info = parse_space_info(graph, space_node, cut_plane.level_elevation_m)?;
    let visible_nodes: Option<BTreeSet<NodeId>> = bim_filter.map(|filter| {
        graph
            .filter_nodes_for_view(filter)
            .into_iter()
            .map(|(id, _)| id)
            .collect()
    });

    let mut walls = Vec::new();
    for (&node_id, node) in graph.nodes() {
        if let Some(ref allowed_ids) = space_info.explicit_wall_ids
            && !allowed_ids.contains(&node_id)
        {
            continue;
        }
        if let Some(ref vis) = visible_nodes
            && !vis.contains(&node_id)
        {
            continue;
        }
        let is_hinted = space_info.input_wall_hints.contains(&node_id);
        let Some(wall) = extract_wall_segment(node, is_hinted) else {
            continue;
        };
        if !cut_plane
            .includes_z_interval(wall.base_elevation_m, wall.base_elevation_m + wall.height_m)
        {
            continue;
        }
        walls.push(wall);
    }

    let face = extract_enclosed_face(&walls, space_info.seed_xy, &space_info.input_wall_hints)?;

    let simplified = simplify_collinear_face_edges(&face.edges);
    let centerline_pts: Vec<[f64; 2]> = simplified.iter().map(|edge| edge.start).collect();
    let loop_pts = match boundary_mode {
        WallBoundaryMode::Centerline => centerline_pts,
        WallBoundaryMode::FinishFace => offset_face_inward(&simplified)?,
    };

    let area_m2 = shoelace_signed_area_2d(&loop_pts)?.abs();
    let bounding_wall_ids: Vec<NodeId> = simplified
        .iter()
        .map(|edge| edge.wall_id)
        .collect::<BTreeSet<NodeId>>()
        .into_iter()
        .collect();

    let boundary = RoomBoundary {
        space_id,
        level_id: space_info.level_id,
        boundary_mode,
        boundary_loops_2d: vec![loop_pts],
        base_elevation_m: space_info.base_elevation_m,
        height_m: space_info.height_m,
        bounding_wall_ids,
        area_m2,
    };
    boundary.validate()?;
    Ok(boundary)
}

/// View-scoped text or tag annotation pinned to a specific [`PigViewKind`] and `view_id`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewAnnotation {
    /// Unique annotation identifier.
    pub id: String,
    /// Owning view identifier (for example, `"FP-L01"` or `"RCP-L01"`).
    pub view_id: String,
    /// View kind this annotation belongs to, isolating floor plans from RCPs.
    pub view_kind: PigViewKind,
    /// Optional model node tagged by this annotation.
    pub target_node_id: Option<NodeId>,
    /// 3D anchor position `[x, y, z]` in world meters.
    pub anchor_xyz: [f64; 3],
    /// Annotation label or tag text.
    pub text: String,
}

impl ViewAnnotation {
    /// Validates non-empty identifiers and finite anchor coordinates.
    pub fn validate(&self) -> Result<(), PigError> {
        if self.id.trim().is_empty() {
            return Err(PigError::InvalidParameter(
                "ViewAnnotation.id must not be empty".to_owned(),
            ));
        }
        if self.view_id.trim().is_empty() {
            return Err(PigError::InvalidParameter(
                "ViewAnnotation.view_id must not be empty".to_owned(),
            ));
        }
        for v in self.anchor_xyz {
            if !v.is_finite() {
                return Err(PigError::InvalidParameter(format!(
                    "ViewAnnotation.anchor_xyz must be finite, got {v}"
                )));
            }
        }
        Ok(())
    }
}

/// Filters `annotations` strictly by matching both `view_id` and `view_kind`.
///
/// Guarantees annotations tagged for [`PigViewKind::ReflectedCeilingPlan`] never appear on
/// [`PigViewKind::FloorPlan`] (and vice versa), even if identifiers collide across view types.
#[must_use]
pub fn filter_annotations_for_view<'a>(
    annotations: &'a [ViewAnnotation],
    view_id: &str,
    view_kind: PigViewKind,
) -> Vec<&'a ViewAnnotation> {
    annotations
        .iter()
        .filter(|ann| ann.view_id == view_id && ann.view_kind == view_kind)
        .collect()
}

pub(crate) fn node_z_interval(node: &PigNode) -> Option<(f64, f64)> {
    match &node.payload {
        NodePayload::BoxSolid { origin, size } => {
            let z0 = origin[2];
            let z1 = origin[2] + size[2];
            Some((z0.min(z1), z0.max(z1)))
        }
        NodePayload::CylinderSolid {
            origin,
            axis,
            radius,
            height,
        } => {
            let len = (axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2]).sqrt();
            if len > 1e-12 {
                let uz = axis[2] / len;
                let z1 = origin[2] + uz * height;
                let ez = radius.abs() * (1.0 - uz * uz).max(0.0).sqrt();
                Some((origin[2].min(z1) - ez, origin[2].max(z1) + ez))
            } else {
                Some((origin[2], origin[2]))
            }
        }
        NodePayload::Level { elevation_m, .. } => Some((*elevation_m, *elevation_m)),
        NodePayload::DatumPlane { origin, normal } => {
            if normal[2].abs() > 0.99 && normal[0].abs() < 1e-6 && normal[1].abs() < 1e-6 {
                Some((origin[2], origin[2]))
            } else {
                None
            }
        }
        NodePayload::Placement { matrix, .. } => Some((matrix[3][2], matrix[3][2])),
        NodePayload::CustomJson(Value::Object(map)) => extract_json_z_interval(map),
        NodePayload::GridAxis { .. }
        | NodePayload::ScalarParam { .. }
        | NodePayload::CustomJson(_)
        | NodePayload::CustomMsgPack(_) => None,
    }
}

fn extract_json_z_interval(map: &Map<String, Value>) -> Option<(f64, f64)> {
    let has_wall_endpoints = map.contains_key("start") && map.contains_key("end");
    if map.contains_key("base_elevation_m") || has_wall_endpoints {
        let start_z = map
            .get("start")
            .and_then(Value::as_array)
            .and_then(|arr| arr.get(2))
            .and_then(Value::as_f64);
        let base = map
            .get("base_elevation_m")
            .and_then(Value::as_f64)
            .or(start_z)
            .unwrap_or(0.0);
        let h = map.get("height_m").and_then(Value::as_f64).unwrap_or(0.0);
        let top = map
            .get("top_elevation_m")
            .and_then(Value::as_f64)
            .unwrap_or(base + h);
        if base.is_finite() && top.is_finite() {
            return Some((base.min(top), base.max(top)));
        }
        return None;
    }

    if let Some(origin_arr) = map.get("origin").and_then(Value::as_array)
        && let Some(z) = origin_arr.get(2).and_then(Value::as_f64)
    {
        let dz = map
            .get("dimensions_m")
            .and_then(Value::as_array)
            .and_then(|arr| arr.get(2))
            .and_then(Value::as_f64)
            .or_else(|| map.get("height_m").and_then(Value::as_f64))
            .unwrap_or(0.0);
        let z1 = z + dz;
        if z.is_finite() && z1.is_finite() {
            return Some((z.min(z1), z.max(z1)));
        }
        return None;
    }

    if let Some(elev) = map.get("elevation_m").and_then(Value::as_f64) {
        let h = map.get("height_m").and_then(Value::as_f64).unwrap_or(0.0);
        let top = elev + h;
        if elev.is_finite() && top.is_finite() {
            return Some((elev.min(top), elev.max(top)));
        }
    }

    None
}

struct SpaceInfo {
    level_id: Option<NodeId>,
    base_elevation_m: f64,
    height_m: f64,
    seed_xy: Option<[f64; 2]>,
    explicit_wall_ids: Option<BTreeSet<NodeId>>,
    input_wall_hints: BTreeSet<NodeId>,
}

fn parse_space_info(
    graph: &PigGraph,
    space_node: &PigNode,
    fallback_elevation_m: f64,
) -> Result<SpaceInfo, PigError> {
    let mut level_id = None;
    for anchor in &space_node.anchors {
        if let DatumAnchor::LevelDatum { level_id: lid, .. } = anchor {
            level_id = Some(*lid);
            break;
        }
    }
    if level_id.is_none() {
        for &inp in &space_node.inputs {
            if let Some(inp_node) = graph.get(inp)
                && matches!(inp_node.payload, NodePayload::Level { .. })
            {
                level_id = Some(inp);
                break;
            }
        }
    }

    let mut base_elevation_m = None;
    let mut height_m = None;
    let mut seed_xy = None;
    let mut explicit_wall_ids = None;

    match &space_node.payload {
        NodePayload::CustomJson(Value::Object(map)) => {
            if let Some(lid) = map.get("level_id").and_then(Value::as_u64) {
                level_id = Some(NodeId::new(lid));
            }
            base_elevation_m = map
                .get("base_elevation_m")
                .and_then(Value::as_f64)
                .or_else(|| map.get("elevation_m").and_then(Value::as_f64))
                .or_else(|| {
                    map.get("origin")
                        .and_then(Value::as_array)
                        .and_then(|a| a.get(2))
                        .and_then(Value::as_f64)
                });
            height_m = map.get("height_m").and_then(Value::as_f64);
            seed_xy = read_xy_opt(map, "seed_xy")
                .or_else(|| read_xy_opt(map, "center"))
                .or_else(|| read_xy_opt(map, "point"))
                .or_else(|| read_xy_opt(map, "origin"));

            if let Some(arr) = map.get("bounding_wall_ids").and_then(Value::as_array) {
                let mut set = BTreeSet::new();
                for v in arr {
                    if let Some(raw_id) = v.as_u64() {
                        set.insert(NodeId::new(raw_id));
                    }
                }
                explicit_wall_ids = Some(set);
            }
        }
        NodePayload::BoxSolid { origin, size } => {
            base_elevation_m = Some(origin[2].min(origin[2] + size[2]));
            height_m = Some(size[2].abs());
            seed_xy = Some([origin[0] + 0.5 * size[0], origin[1] + 0.5 * size[1]]);
        }
        _ => {}
    }

    if base_elevation_m.is_none()
        && let Some(lid) = level_id
        && let Some(level_node) = graph.get(lid)
        && let NodePayload::Level { elevation_m, .. } = level_node.payload
    {
        base_elevation_m = Some(elevation_m);
    }

    let base_z = base_elevation_m.unwrap_or(fallback_elevation_m);
    let h = height_m.unwrap_or(3.0);
    if !base_z.is_finite() {
        return Err(PigError::InvalidParameter(
            "space base_elevation_m must be finite".to_owned(),
        ));
    }
    if !h.is_finite() || h <= 0.0 {
        return Err(PigError::InvalidParameter(format!(
            "space height_m must be finite and positive, got {h}"
        )));
    }
    if let Some([sx, sy]) = seed_xy
        && (!sx.is_finite() || !sy.is_finite())
    {
        return Err(PigError::InvalidParameter(
            "space seed_xy coordinates must be finite".to_owned(),
        ));
    }

    let input_wall_hints: BTreeSet<NodeId> = space_node.inputs.iter().copied().collect();
    Ok(SpaceInfo {
        level_id,
        base_elevation_m: base_z,
        height_m: h,
        seed_xy,
        explicit_wall_ids,
        input_wall_hints,
    })
}

fn read_xy_opt(map: &Map<String, Value>, key: &str) -> Option<[f64; 2]> {
    let arr = map.get(key)?.as_array()?;
    let x = arr.first()?.as_f64()?;
    let y = arr.get(1)?.as_f64()?;
    Some([x, y])
}

#[derive(Debug, Clone, Copy)]
struct WallSegment {
    id: NodeId,
    start: [f64; 2],
    end: [f64; 2],
    thickness_m: f64,
    base_elevation_m: f64,
    height_m: f64,
}

fn extract_wall_segment(node: &PigNode, is_hinted: bool) -> Option<WallSegment> {
    if node.kind == NodeKind::Opening
        || node.kind == NodeKind::Space
        || node.kind == NodeKind::Datum
    {
        return None;
    }
    match &node.payload {
        NodePayload::CustomJson(Value::Object(map)) => {
            if map.get("room_bounding").and_then(Value::as_bool) == Some(false) {
                return None;
            }
            if let Some(cat) = map.get("category").and_then(Value::as_str) {
                let trimmed = cat.trim();
                if !trimmed.eq_ignore_ascii_case("wall")
                    && !trimmed.eq_ignore_ascii_case("curtain_wall")
                {
                    return None;
                }
            }
            let start = read_xy_opt(map, "start")?;
            let end = read_xy_opt(map, "end")?;
            let height_m = map.get("height_m").and_then(Value::as_f64)?;
            let base_elevation_m = map
                .get("base_elevation_m")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let thickness_m = map
                .get("thickness_m")
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
                .max(0.0);
            if !start[0].is_finite()
                || !start[1].is_finite()
                || !end[0].is_finite()
                || !end[1].is_finite()
                || !height_m.is_finite()
                || height_m <= 0.0
                || !base_elevation_m.is_finite()
                || !thickness_m.is_finite()
            {
                return None;
            }
            if (end[0] - start[0]).hypot(end[1] - start[1]) <= VERTEX_SNAP_EPS {
                return None;
            }
            Some(WallSegment {
                id: node.id,
                start,
                end,
                thickness_m,
                base_elevation_m,
                height_m,
            })
        }
        NodePayload::BoxSolid { origin, size } => {
            if !is_hinted && !node.name.to_ascii_lowercase().contains("wall") {
                return None;
            }
            let sx = size[0].abs();
            let sy = size[1].abs();
            let h = size[2].abs();
            if sx.max(sy) <= VERTEX_SNAP_EPS || h <= GEOM_EPS {
                return None;
            }
            let z0 = origin[2].min(origin[2] + size[2]);
            let (start, end, thickness_m) = if sx >= sy {
                let y_mid = origin[1] + 0.5 * size[1];
                let x0 = origin[0].min(origin[0] + size[0]);
                let x1 = origin[0].max(origin[0] + size[0]);
                ([x0, y_mid], [x1, y_mid], sy)
            } else {
                let x_mid = origin[0] + 0.5 * size[0];
                let y0 = origin[1].min(origin[1] + size[1]);
                let y1 = origin[1].max(origin[1] + size[1]);
                ([x_mid, y0], [x_mid, y1], sx)
            };
            Some(WallSegment {
                id: node.id,
                start,
                end,
                thickness_m,
                base_elevation_m: z0,
                height_m: h,
            })
        }
        _ => None,
    }
}

#[derive(Debug, Clone, Copy)]
struct FaceEdge {
    wall_id: NodeId,
    start: [f64; 2],
    end: [f64; 2],
    thickness_m: f64,
}

struct ExtractedFace {
    edges: Vec<FaceEdge>,
    signed_area: f64,
    wall_ids: BTreeSet<NodeId>,
}

fn extract_enclosed_face(
    walls: &[WallSegment],
    seed_xy: Option<[f64; 2]>,
    hinted_walls: &BTreeSet<NodeId>,
) -> Result<ExtractedFace, PigError> {
    if walls.len() < 3 {
        return Err(PigError::InvalidParameter(
            "no closed wall boundary encloses space at active cut plane".to_owned(),
        ));
    }

    // 1. Collect split parameters along each wall segment at intersections and T-junctions.
    let mut split_params: Vec<Vec<f64>> = vec![vec![0.0, 1.0]; walls.len()];
    for i in 0..walls.len() {
        for j in (i + 1)..walls.len() {
            let (left, right) = split_params.split_at_mut(j);
            collect_segment_splits(walls[i], walls[j], &mut left[i], &mut right[0]);
        }
    }

    let mut vertices: Vec<[f64; 2]> = Vec::new();
    let mut edge_map: BTreeMap<(usize, usize), (NodeId, f64)> = BTreeMap::new();

    for (idx, wall) in walls.iter().enumerate() {
        let params = &mut split_params[idx];
        params.sort_by(f64::total_cmp);
        params.dedup_by(|a, b| (*a - *b).abs() <= 1e-7);

        let dx = wall.end[0] - wall.start[0];
        let dy = wall.end[1] - wall.start[1];
        for pair in params.windows(2) {
            let t0 = pair[0];
            let t1 = pair[1];
            if t1 - t0 <= 1e-7 {
                continue;
            }
            let p0 = [wall.start[0] + t0 * dx, wall.start[1] + t0 * dy];
            let p1 = [wall.start[0] + t1 * dx, wall.start[1] + t1 * dy];
            let u = intern_vertex(&mut vertices, p0);
            let v = intern_vertex(&mut vertices, p1);
            if u == v {
                continue;
            }
            let key = if u < v { (u, v) } else { (v, u) };
            edge_map.entry(key).or_insert((wall.id, wall.thickness_m));
        }
    }

    // 2. Iteratively prune degree-1 dangling spur edges.
    let mut adj: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); vertices.len()];
    for &(u, v) in edge_map.keys() {
        adj[u].insert(v);
        adj[v].insert(u);
    }
    let mut degree_one_queue: Vec<usize> = adj
        .iter()
        .enumerate()
        .filter_map(|(v, nbrs)| if nbrs.len() == 1 { Some(v) } else { None })
        .collect();
    while let Some(v) = degree_one_queue.pop() {
        let Some(nbr) = adj[v].iter().next().copied() else {
            continue;
        };
        adj[v].remove(&nbr);
        adj[nbr].remove(&v);
        let key = if v < nbr { (v, nbr) } else { (nbr, v) };
        edge_map.remove(&key);
        if adj[nbr].len() == 1 {
            degree_one_queue.push(nbr);
        }
    }

    if edge_map.len() < 3 {
        return Err(PigError::InvalidParameter(
            "no closed wall boundary encloses space at active cut plane".to_owned(),
        ));
    }

    // 3. Build directed half-edges and sort outgoing half-edges CCW around every vertex.
    struct HalfEdge {
        origin: usize,
        dest: usize,
        twin: usize,
        angle: f64,
        wall_id: NodeId,
        thickness_m: f64,
    }

    let mut half_edges: Vec<HalfEdge> = Vec::with_capacity(edge_map.len() * 2);
    let mut outgoing: Vec<Vec<usize>> = vec![Vec::new(); vertices.len()];
    for (&(u, v), &(wall_id, thickness_m)) in &edge_map {
        let fwd_idx = half_edges.len();
        let rev_idx = fwd_idx + 1;
        let pu = vertices[u];
        let pv = vertices[v];
        half_edges.push(HalfEdge {
            origin: u,
            dest: v,
            twin: rev_idx,
            angle: (pv[1] - pu[1]).atan2(pv[0] - pu[0]),
            wall_id,
            thickness_m,
        });
        half_edges.push(HalfEdge {
            origin: v,
            dest: u,
            twin: fwd_idx,
            angle: (pu[1] - pv[1]).atan2(pu[0] - pv[0]),
            wall_id,
            thickness_m,
        });
        outgoing[u].push(fwd_idx);
        outgoing[v].push(rev_idx);
    }

    for out in &mut outgoing {
        out.sort_by(|&a, &b| half_edges[a].angle.total_cmp(&half_edges[b].angle));
    }

    let mut next_edge: Vec<usize> = vec![0; half_edges.len()];
    for (idx, he) in half_edges.iter().enumerate() {
        let out_dest = &outgoing[he.dest];
        let Some(pos) = out_dest.iter().position(|&candidate| candidate == he.twin) else {
            return Err(PigError::InvalidParameter(
                "invalid planar half-edge topology while extracting room boundary".to_owned(),
            ));
        };
        let next_pos = if pos == 0 {
            out_dest.len() - 1
        } else {
            pos - 1
        };
        next_edge[idx] = out_dest[next_pos];
    }

    // 4. Walk minimal CCW bounded faces (positive signed Shoelace area).
    let mut visited = vec![false; half_edges.len()];
    let mut faces: Vec<ExtractedFace> = Vec::new();
    for start in 0..half_edges.len() {
        if visited[start] {
            continue;
        }
        let mut cur = start;
        let mut edges = Vec::new();
        let mut poly = Vec::new();
        let mut wall_ids = BTreeSet::new();
        let mut valid_cycle = false;

        for _ in 0..=half_edges.len() {
            if visited[cur] {
                valid_cycle = cur == start;
                break;
            }
            visited[cur] = true;
            let he = &half_edges[cur];
            edges.push(FaceEdge {
                wall_id: he.wall_id,
                start: vertices[he.origin],
                end: vertices[he.dest],
                thickness_m: he.thickness_m,
            });
            poly.push(vertices[he.origin]);
            wall_ids.insert(he.wall_id);
            cur = next_edge[cur];
        }

        if !valid_cycle || edges.len() < 3 {
            continue;
        }
        if let Ok(signed_area) = shoelace_signed_area_2d(&poly)
            && signed_area > GEOM_EPS
        {
            faces.push(ExtractedFace {
                edges,
                signed_area,
                wall_ids,
            });
        }
    }

    if faces.is_empty() {
        return Err(PigError::InvalidParameter(
            "no closed wall boundary encloses space at active cut plane".to_owned(),
        ));
    }

    if let Some(seed) = seed_xy {
        let mut best_idx = None;
        let mut best_area = f64::INFINITY;
        let mut poly = Vec::new();
        for (idx, face) in faces.iter().enumerate() {
            poly.clear();
            poly.extend(face.edges.iter().map(|e| e.start));
            if point_in_polygon(seed, &poly) && face.signed_area < best_area {
                best_area = face.signed_area;
                best_idx = Some(idx);
            }
        }
        let Some(chosen) = best_idx else {
            return Err(PigError::InvalidParameter(format!(
                "no closed room boundary encloses seed point [{:.3}, {:.3}]",
                seed[0], seed[1]
            )));
        };
        return Ok(faces.swap_remove(chosen));
    }

    let mut best_idx = 0_usize;
    if !hinted_walls.is_empty() {
        let mut best_overlap = 0_usize;
        let mut best_area = f64::INFINITY;
        for (idx, face) in faces.iter().enumerate() {
            let overlap = face.wall_ids.intersection(hinted_walls).count();
            if overlap > best_overlap || (overlap == best_overlap && face.signed_area < best_area) {
                best_overlap = overlap;
                best_area = face.signed_area;
                best_idx = idx;
            }
        }
    } else {
        let mut best_area = f64::INFINITY;
        for (idx, face) in faces.iter().enumerate() {
            if face.signed_area < best_area {
                best_area = face.signed_area;
                best_idx = idx;
            }
        }
    }
    Ok(faces.swap_remove(best_idx))
}

fn collect_segment_splits(
    a: WallSegment,
    b: WallSegment,
    splits_a: &mut Vec<f64>,
    splits_b: &mut Vec<f64>,
) {
    let rx = a.end[0] - a.start[0];
    let ry = a.end[1] - a.start[1];
    let sx = b.end[0] - b.start[0];
    let sy = b.end[1] - b.start[1];
    let r_len_sq = rx * rx + ry * ry;
    let s_len_sq = sx * sx + sy * sy;
    if r_len_sq <= GEOM_EPS || s_len_sq <= GEOM_EPS {
        return;
    }

    let denom = rx * sy - ry * sx;
    let qpx = b.start[0] - a.start[0];
    let qpy = b.start[1] - a.start[1];

    if denom.abs() > 1e-10 * (r_len_sq * s_len_sq).sqrt() {
        let t = (qpx * sy - qpy * sx) / denom;
        let u = (qpx * ry - qpy * rx) / denom;
        let tol = 1e-6;
        if (-tol..=1.0 + tol).contains(&t) && (-tol..=1.0 + tol).contains(&u) {
            let t_clamped = t.clamp(0.0, 1.0);
            let u_clamped = u.clamp(0.0, 1.0);
            if t_clamped > 1e-6 && t_clamped < 1.0 - 1e-6 {
                splits_a.push(t_clamped);
            }
            if u_clamped > 1e-6 && u_clamped < 1.0 - 1e-6 {
                splits_b.push(u_clamped);
            }
        }
        return;
    }

    // Collinear segments: split at endpoints that project onto the interior of the sibling segment.
    let cross_q = (qpx * ry - qpy * rx).abs();
    if cross_q > 1e-6 * r_len_sq.sqrt() {
        return;
    }
    for pt in [b.start, b.end] {
        let t = ((pt[0] - a.start[0]) * rx + (pt[1] - a.start[1]) * ry) / r_len_sq;
        if t > 1e-6 && t < 1.0 - 1e-6 {
            splits_a.push(t);
        }
    }
    for pt in [a.start, a.end] {
        let u = ((pt[0] - b.start[0]) * sx + (pt[1] - b.start[1]) * sy) / s_len_sq;
        if u > 1e-6 && u < 1.0 - 1e-6 {
            splits_b.push(u);
        }
    }
}

fn intern_vertex(vertices: &mut Vec<[f64; 2]>, pt: [f64; 2]) -> usize {
    for (idx, existing) in vertices.iter().enumerate() {
        if (existing[0] - pt[0]).hypot(existing[1] - pt[1]) <= VERTEX_SNAP_EPS {
            return idx;
        }
    }
    let idx = vertices.len();
    vertices.push(pt);
    idx
}

fn point_in_polygon(pt: [f64; 2], poly: &[[f64; 2]]) -> bool {
    let mut inside = false;
    let n = poly.len();
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        if point_on_segment(pt, a, b) {
            return true;
        }
        let cond = (a[1] > pt[1]) != (b[1] > pt[1]);
        if cond {
            let x_intersect = a[0] + (pt[1] - a[1]) * (b[0] - a[0]) / (b[1] - a[1]);
            if pt[0] < x_intersect {
                inside = !inside;
            }
        }
    }
    inside
}

fn point_on_segment(pt: [f64; 2], a: [f64; 2], b: [f64; 2]) -> bool {
    let abx = b[0] - a[0];
    let aby = b[1] - a[1];
    let apx = pt[0] - a[0];
    let apy = pt[1] - a[1];
    let len = abx.hypot(aby);
    if len <= GEOM_EPS {
        return apx.hypot(apy) <= VERTEX_SNAP_EPS;
    }
    let cross = (abx * apy - aby * apx).abs();
    if cross > VERTEX_SNAP_EPS * len {
        return false;
    }
    let dot = abx * apx + aby * apy;
    dot >= -VERTEX_SNAP_EPS * len && dot <= len * len + VERTEX_SNAP_EPS * len
}

fn simplify_collinear_face_edges(edges: &[FaceEdge]) -> Vec<FaceEdge> {
    if edges.len() <= 3 {
        return edges.to_vec();
    }
    let mut merged: Vec<FaceEdge> = Vec::with_capacity(edges.len());
    for &edge in edges {
        if let Some(last) = merged.last_mut()
            && edges_collinear_same_offset(*last, edge)
        {
            last.end = edge.end;
        } else {
            merged.push(edge);
        }
    }
    if merged.len() >= 2
        && let (Some(first), Some(last)) = (merged.first().copied(), merged.last().copied())
        && edges_collinear_same_offset(last, first)
    {
        if let Some(first_mut) = merged.first_mut() {
            first_mut.start = last.start;
        }
        let _ = merged.pop();
    }
    merged
}

fn edges_collinear_same_offset(a: FaceEdge, b: FaceEdge) -> bool {
    if (a.thickness_m - b.thickness_m).abs() > VERTEX_SNAP_EPS {
        return false;
    }
    let ax = a.end[0] - a.start[0];
    let ay = a.end[1] - a.start[1];
    let bx = b.end[0] - b.start[0];
    let by = b.end[1] - b.start[1];
    let alen = ax.hypot(ay);
    let blen = bx.hypot(by);
    if alen <= GEOM_EPS || blen <= GEOM_EPS {
        return false;
    }
    let dot = (ax * bx + ay * by) / (alen * blen);
    let cross = (ax * by - ay * bx).abs() / (alen * blen);
    dot > 0.0 && cross <= 1e-7
}

fn offset_face_inward(edges: &[FaceEdge]) -> Result<Vec<[f64; 2]>, PigError> {
    let n = edges.len();
    if n < 3 {
        return Err(PigError::InvalidParameter(
            "finish-face offset requires at least 3 boundary edges".to_owned(),
        ));
    }

    struct OffsetLine {
        origin: [f64; 2],
        dir: [f64; 2],
        normal: [f64; 2],
        dist: f64,
        raw_start: [f64; 2],
    }

    let mut lines = Vec::with_capacity(n);
    for edge in edges {
        let dx = edge.end[0] - edge.start[0];
        let dy = edge.end[1] - edge.start[1];
        let len = dx.hypot(dy);
        if len <= GEOM_EPS {
            return Err(PigError::InvalidParameter(
                "zero-length wall edge in finish-face room boundary".to_owned(),
            ));
        }
        let dir = [dx / len, dy / len];
        let normal = [-dir[1], dir[0]];
        let dist = 0.5 * edge.thickness_m;
        lines.push(OffsetLine {
            origin: [
                edge.start[0] + dist * normal[0],
                edge.start[1] + dist * normal[1],
            ],
            dir,
            normal,
            dist,
            raw_start: edge.start,
        });
    }

    let mut pts = Vec::with_capacity(n);
    for i in 0..n {
        let prev = &lines[(i + n - 1) % n];
        let curr = &lines[i];
        let denom = prev.dir[0] * curr.dir[1] - prev.dir[1] * curr.dir[0];
        if denom.abs() > 1e-8 {
            let rx = curr.origin[0] - prev.origin[0];
            let ry = curr.origin[1] - prev.origin[1];
            let s = (rx * curr.dir[1] - ry * curr.dir[0]) / denom;
            pts.push([
                prev.origin[0] + s * prev.dir[0],
                prev.origin[1] + s * prev.dir[1],
            ]);
        } else {
            pts.push([
                curr.raw_start[0] + 0.5 * (prev.dist * prev.normal[0] + curr.dist * curr.normal[0]),
                curr.raw_start[1] + 0.5 * (prev.dist * prev.normal[1] + curr.dist * curr.normal[1]),
            ]);
        }
    }

    let area = shoelace_signed_area_2d(&pts)?;
    if area <= GEOM_EPS {
        return Err(PigError::InvalidParameter(
            "finish-face wall offsets collapsed room boundary to non-positive area".to_owned(),
        ));
    }
    Ok(pts)
}

#[cfg(test)]
mod tests {
    use super::{
        LevelCutPlaneFilter, PigViewKind, RoomBoundary, ViewAnnotation, WallBoundaryMode,
        extract_room_boundary, filter_annotations_for_view, shoelace_polygon_area_m2,
    };
    use crate::error::PigError;
    use crate::graph::{NodeKind, NodePayload, PigGraph, PigNode};
    use crate::ids::{ContentHash, ElementGuid, NodeId};

    fn make_wall_node(
        id: u64,
        start: [f64; 2],
        end: [f64; 2],
        base_elevation_m: f64,
        height_m: f64,
        thickness_m: f64,
    ) -> PigNode {
        PigNode {
            id: NodeId(id),
            guid: ElementGuid::from_seed(format!("view-wall-{id}").as_bytes()),
            name: format!("Wall-{id}"),
            kind: NodeKind::SolidFeature,
            inputs: Vec::new(),
            anchors: Vec::new(),
            payload: NodePayload::CustomJson(serde_json::json!({
                "category": "wall",
                "start": start,
                "end": end,
                "base_elevation_m": base_elevation_m,
                "height_m": height_m,
                "thickness_m": thickness_m,
            })),
            content_hash: ContentHash::ZERO,
        }
    }

    fn make_space_node(
        id: u64,
        level_id: NodeId,
        seed_xy: [f64; 2],
        base_elevation_m: f64,
        height_m: f64,
    ) -> PigNode {
        PigNode {
            id: NodeId(id),
            guid: ElementGuid::from_seed(format!("view-space-{id}").as_bytes()),
            name: format!("Room-{id}"),
            kind: NodeKind::Space,
            inputs: vec![level_id],
            anchors: Vec::new(),
            payload: NodePayload::CustomJson(serde_json::json!({
                "room": format!("Room-{id}"),
                "level_id": level_id.get(),
                "seed_xy": seed_xy,
                "base_elevation_m": base_elevation_m,
                "height_m": height_m,
            })),
            content_hash: ContentHash::ZERO,
        }
    }

    #[test]
    fn cut_plane_filter_excludes_raised_walls_from_lower_level_room_boundary()
    -> Result<(), PigError> {
        let mut graph = PigGraph::new();
        let l01 = NodeId(1);
        graph.upsert_node(PigNode {
            id: l01,
            guid: ElementGuid::from_seed(b"level-01"),
            name: "Level 01".to_owned(),
            kind: NodeKind::Datum,
            inputs: Vec::new(),
            anchors: Vec::new(),
            payload: NodePayload::Level {
                elevation_m: 0.0,
                name: "Level 01".to_owned(),
            },
            content_hash: ContentHash::ZERO,
        })?;

        // Ground-level 6m x 4m enclosure (z = [0.0, 3.0], thickness = 0.2m).
        graph.upsert_node(make_wall_node(10, [0.0, 0.0], [6.0, 0.0], 0.0, 3.0, 0.2))?;
        graph.upsert_node(make_wall_node(11, [6.0, 0.0], [6.0, 4.0], 0.0, 3.0, 0.2))?;
        graph.upsert_node(make_wall_node(12, [6.0, 4.0], [0.0, 4.0], 0.0, 3.0, 0.2))?;
        graph.upsert_node(make_wall_node(13, [0.0, 4.0], [0.0, 0.0], 0.0, 3.0, 0.2))?;

        // Raised bulkhead/clerestory wall across x = 3.0 starting at z = 2.0 (above 1.2m cut plane).
        graph.upsert_node(make_wall_node(14, [3.0, 0.0], [3.0, 4.0], 2.0, 1.0, 0.2))?;
        // Upper-storey wall at z = [3.2, 6.2] across y = 2.0.
        graph.upsert_node(make_wall_node(15, [0.0, 2.0], [6.0, 2.0], 3.2, 3.0, 0.2))?;

        let space_id = NodeId(50);
        graph.upsert_node(make_space_node(space_id.get(), l01, [1.5, 2.0], 0.0, 3.0))?;

        let fp_cut = LevelCutPlaneFilter::for_floor_plan(0.0);
        assert!(fp_cut.includes_z_interval(0.0, 3.0));
        assert!(!fp_cut.includes_z_interval(2.0, 3.0));
        assert!(!fp_cut.includes_z_interval(3.2, 6.2));

        // Raised middle wall and upper-level wall must NOT split or bound the lower-level room.
        let centerline =
            extract_room_boundary(&graph, space_id, &fp_cut, WallBoundaryMode::Centerline)?;
        assert!((centerline.area_m2 - 24.0).abs() < 1e-9);
        assert_eq!(
            centerline.bounding_wall_ids,
            vec![NodeId(10), NodeId(11), NodeId(12), NodeId(13)]
        );
        assert!(!centerline.bounding_wall_ids.contains(&NodeId(14)));
        assert!(!centerline.bounding_wall_ids.contains(&NodeId(15)));

        // FinishFace offsets inward by 0.1m on each side -> 5.8m x 3.8m = 22.04 m^2.
        let finish =
            extract_room_boundary(&graph, space_id, &fp_cut, WallBoundaryMode::FinishFace)?;
        assert!((finish.area_m2 - (5.8 * 3.8)).abs() < 1e-9);

        // If wall 11 itself were raised above the cut plane, the lower room is unenclosed.
        let mut unenclosed_graph = PigGraph::new();
        unenclosed_graph.upsert_node(PigNode {
            id: l01,
            guid: ElementGuid::from_seed(b"level-01-open"),
            name: "Level 01".to_owned(),
            kind: NodeKind::Datum,
            inputs: Vec::new(),
            anchors: Vec::new(),
            payload: NodePayload::Level {
                elevation_m: 0.0,
                name: "Level 01".to_owned(),
            },
            content_hash: ContentHash::ZERO,
        })?;
        unenclosed_graph.upsert_node(make_wall_node(10, [0.0, 0.0], [6.0, 0.0], 0.0, 3.0, 0.2))?;
        unenclosed_graph.upsert_node(make_wall_node(11, [6.0, 0.0], [6.0, 4.0], 2.0, 1.0, 0.2))?;
        unenclosed_graph.upsert_node(make_wall_node(12, [6.0, 4.0], [0.0, 4.0], 0.0, 3.0, 0.2))?;
        unenclosed_graph.upsert_node(make_wall_node(13, [0.0, 4.0], [0.0, 0.0], 0.0, 3.0, 0.2))?;
        unenclosed_graph.upsert_node(make_space_node(space_id.get(), l01, [3.0, 2.0], 0.0, 3.0))?;
        assert!(
            extract_room_boundary(
                &unenclosed_graph,
                space_id,
                &fp_cut,
                WallBoundaryMode::Centerline
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn room_boundary_shoelace_validation_and_rcp_annotation_isolation() -> Result<(), PigError> {
        let area =
            shoelace_polygon_area_m2(&[vec![[0.0, 0.0], [4.0, 0.0], [4.0, 3.0], [0.0, 3.0]]])?;
        assert!((area - 12.0).abs() < 1e-12);

        // Degenerate collinear loop must be rejected.
        assert!(shoelace_polygon_area_m2(&[vec![[0.0, 0.0], [2.0, 0.0], [4.0, 0.0]]]).is_err());

        let bad_area = RoomBoundary {
            space_id: NodeId(1),
            level_id: None,
            boundary_mode: WallBoundaryMode::Centerline,
            boundary_loops_2d: vec![vec![[0.0, 0.0], [4.0, 0.0], [4.0, 3.0], [0.0, 3.0]]],
            base_elevation_m: 0.0,
            height_m: 3.0,
            bounding_wall_ids: vec![],
            area_m2: 99.0,
        };
        assert!(bad_area.validate().is_err());

        // RCP tags must never leak onto FloorPlan even when sharing target_node_id or view_id.
        let annotations = vec![
            ViewAnnotation {
                id: "tag-door-101".to_owned(),
                view_id: "L01-PLAN".to_owned(),
                view_kind: PigViewKind::FloorPlan,
                target_node_id: Some(NodeId(20)),
                anchor_xyz: [2.0, 0.0, 1.0],
                text: "D-101".to_owned(),
            },
            ViewAnnotation {
                id: "tag-rcp-light-1".to_owned(),
                view_id: "L01-PLAN".to_owned(),
                view_kind: PigViewKind::ReflectedCeilingPlan,
                target_node_id: Some(NodeId(20)),
                anchor_xyz: [2.0, 2.0, 2.7],
                text: "LED-2x2".to_owned(),
            },
            ViewAnnotation {
                id: "tag-rcp-diffuser-1".to_owned(),
                view_id: "L01-RCP".to_owned(),
                view_kind: PigViewKind::ReflectedCeilingPlan,
                target_node_id: Some(NodeId(30)),
                anchor_xyz: [4.0, 2.0, 2.7],
                text: "SD-01".to_owned(),
            },
        ];
        for ann in &annotations {
            ann.validate()?;
        }

        let fp_tags = filter_annotations_for_view(&annotations, "L01-PLAN", PigViewKind::FloorPlan);
        assert_eq!(fp_tags.len(), 1);
        assert_eq!(fp_tags[0].id, "tag-door-101");

        let rcp_tags =
            filter_annotations_for_view(&annotations, "L01-RCP", PigViewKind::ReflectedCeilingPlan);
        assert_eq!(rcp_tags.len(), 1);
        assert_eq!(rcp_tags[0].id, "tag-rcp-diffuser-1");

        let cross_leak =
            filter_annotations_for_view(&annotations, "L01-RCP", PigViewKind::FloorPlan);
        assert!(cross_leak.is_empty());
        Ok(())
    }
}
