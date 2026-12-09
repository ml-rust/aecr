//! Atomic CAD modify commands over [`CommandBus`] with pin protection and exact undo/redo.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::bim_context::NodeBimMeta;
use crate::command::{Command, CommandBus, CommandRecord};
use crate::error::PigError;
use crate::graph::{NodePayload, PigNode};
use crate::ids::{ActorId, ContentHash, ElementGuid, NodeId};

const GEOM_EPS: f64 = 1e-12;

/// Bounding-box alignment reference axis for [`align_nodes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AlignAxis {
    /// Align minimum X face (`min_x`).
    MinX,
    /// Align maximum X face (`max_x`).
    MaxX,
    /// Align X center (`0.5 * (min_x + max_x)`).
    CenterX,
    /// Align minimum Y face (`min_y`).
    MinY,
    /// Align maximum Y face (`max_y`).
    MaxY,
    /// Align Y center (`0.5 * (min_y + max_y)`).
    CenterY,
    /// Align minimum Z elevation (`min_z`).
    MinZ,
    /// Align maximum Z elevation (`max_z`).
    MaxZ,
}

/// Recorded alignment relationship emitted by [`align_nodes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AlignmentConstraint {
    /// Reference node whose axis value defines the alignment target.
    pub target_node: NodeId,
    /// Node translated to match `target_node` along `axis`.
    pub source_node: NodeId,
    /// Aligned bounding-box axis.
    pub axis: AlignAxis,
    /// Whether the caller requested a locked parametric alignment constraint.
    pub locked: bool,
}

/// Deterministic registry of pinned nodes protected from in-place modification.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinRegistry {
    pinned: BTreeSet<NodeId>,
}

impl PinRegistry {
    /// Creates an empty [`PinRegistry`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Pins `id`, returning `true` if it was not already pinned.
    pub fn pin(&mut self, id: NodeId) -> bool {
        self.pinned.insert(id)
    }

    /// Unpins `id`, returning `true` if it was previously pinned.
    pub fn unpin(&mut self, id: NodeId) -> bool {
        self.pinned.remove(&id)
    }

    /// Returns `true` when `id` is pinned.
    #[inline]
    pub fn is_pinned(&self, id: NodeId) -> bool {
        self.pinned.contains(&id)
    }

    /// Returns the ordered set of all pinned node identifiers.
    #[inline]
    pub fn pinned_nodes(&self) -> &BTreeSet<NodeId> {
        &self.pinned
    }

    /// Returns `Ok(())` when none of `ids` are pinned, or [`PigError::InvalidParameter`] on the
    /// first pinned node.
    pub fn assert_unlocked(&self, ids: &[NodeId]) -> Result<(), PigError> {
        for &id in ids {
            if self.pinned.contains(&id) {
                return Err(PigError::InvalidParameter(format!(
                    "node {id} is pinned and cannot be modified"
                )));
            }
        }
        Ok(())
    }
}

/// Translates `nodes` in place by `delta = [dx, dy, dz]` atomically through `bus`.
pub fn move_nodes(
    bus: &mut CommandBus,
    pins: &PinRegistry,
    nodes: &[NodeId],
    delta: [f64; 3],
    actor: ActorId,
    ts: u64,
) -> Result<CommandRecord, PigError> {
    check_non_empty(nodes, "move_nodes")?;
    check_finite_vec3(delta, "delta")?;
    pins.assert_unlocked(nodes)?;

    let mut commands = Vec::with_capacity(nodes.len());
    for &id in nodes {
        let node = get_node(bus, id)?;
        let payload = translate_payload(&node.payload, delta)?;
        commands.push(Command::SetPayload { id, payload });
    }

    bus.apply_batch(actor, ts, commands)
}

/// Duplicates `nodes` translated by `delta = [dx, dy, dz]` atomically through `bus`.
///
/// Returns the committed [`CommandRecord`] and the newly allocated [`NodeId`]s.
pub fn copy_nodes(
    bus: &mut CommandBus,
    nodes: &[NodeId],
    delta: [f64; 3],
    actor: ActorId,
    ts: u64,
) -> Result<(CommandRecord, Vec<NodeId>), PigError> {
    check_non_empty(nodes, "copy_nodes")?;
    check_finite_vec3(delta, "delta")?;

    let mut next_id = next_free_node_id(bus);
    let mut commands = Vec::with_capacity(nodes.len());
    let mut created_ids = Vec::with_capacity(nodes.len());

    for (idx, &id) in nodes.iter().enumerate() {
        let src = get_node(bus, id)?;
        let new_id = alloc_id(bus, &mut next_id)?;
        let payload = translate_payload(&src.payload, delta)?;
        let clone = clone_node_with_payload(src, new_id, payload, "copy", idx);
        created_ids.push(new_id);
        commands.push(Command::UpsertNode { node: clone });
    }

    let record = bus.apply_batch(actor, ts, commands)?;
    Ok((record, created_ids))
}

/// Clones `nodes` to `target_level_z_m` in a single atomic, undoable [`CommandBus`] transaction,
/// deterministically updating each cloned element's elevation/Z coordinate and remapping internal
/// dependencies among the cloned set.
pub fn copy_elements_to_level(
    bus: &mut CommandBus,
    nodes: &[NodeId],
    target_level_z_m: f64,
    actor: ActorId,
    ts: u64,
) -> Result<(CommandRecord, Vec<NodeId>), PigError> {
    check_non_empty(nodes, "copy_elements_to_level")?;
    check_finite(target_level_z_m, "target_level_z_m")?;

    let mut next_id = next_free_node_id(bus);
    let mut remap: BTreeMap<NodeId, NodeId> = BTreeMap::new();
    let mut created_ids = Vec::with_capacity(nodes.len());

    for &id in nodes {
        if remap.contains_key(&id) {
            return Err(PigError::InvalidParameter(format!(
                "duplicate node {id} in copy_elements_to_level"
            )));
        }
        let _ = get_node(bus, id)?;
        let new_id = alloc_id(bus, &mut next_id)?;
        remap.insert(id, new_id);
        created_ids.push(new_id);
    }

    let mut commands = Vec::with_capacity(nodes.len());
    for (idx, &src_id) in nodes.iter().enumerate() {
        let src = get_node(bus, src_id)?;
        let Some(&new_id) = remap.get(&src_id) else {
            return Err(PigError::NodeNotFound(src_id));
        };
        let payload = set_payload_elevation(&src.payload, target_level_z_m)?;
        let seed = format!(
            "copy_to_level:{}:{}:{}:{idx}",
            src.guid.as_str(),
            target_level_z_m.to_bits(),
            new_id.get()
        );
        let inputs = src
            .inputs
            .iter()
            .map(|inp| remap.get(inp).copied().unwrap_or(*inp))
            .collect();
        let clone = PigNode {
            id: new_id,
            guid: ElementGuid::from_seed(seed.as_bytes()),
            name: format!("{}_lvl_{}", src.name, new_id.get()),
            kind: src.kind,
            inputs,
            anchors: src.anchors.clone(),
            payload,
            content_hash: ContentHash::ZERO,
        };
        commands.push(Command::UpsertNode { node: clone });
    }

    let record = bus.apply_batch(actor, ts, commands)?;
    Ok((record, created_ids))
}

/// Rotates `nodes` in place around `pivot_xy` by counter-clockwise `angle_rad` atomically.
pub fn rotate_nodes(
    bus: &mut CommandBus,
    pins: &PinRegistry,
    nodes: &[NodeId],
    pivot_xy: [f64; 2],
    angle_rad: f64,
    actor: ActorId,
    ts: u64,
) -> Result<CommandRecord, PigError> {
    check_non_empty(nodes, "rotate_nodes")?;
    check_finite_vec2(pivot_xy, "pivot_xy")?;
    check_finite(angle_rad, "angle_rad")?;
    pins.assert_unlocked(nodes)?;

    let (sin_a, cos_a) = angle_rad.sin_cos();
    let mut commands = Vec::with_capacity(nodes.len());
    for &id in nodes {
        let node = get_node(bus, id)?;
        let payload = rotate_payload(&node.payload, pivot_xy, sin_a, cos_a)?;
        commands.push(Command::SetPayload { id, payload });
    }

    bus.apply_batch(actor, ts, commands)
}

/// Mirrors `nodes` across the 2D line through `axis_start` and `axis_end` atomically.
///
/// When `keep_original` is `true`, new mirrored nodes are inserted and their [`NodeId`]s are
/// returned. When `false`, `nodes` are modified in place (requiring them to be unlocked in `pins`)
/// and the original [`NodeId`]s are returned.
#[allow(clippy::too_many_arguments)]
pub fn mirror_nodes(
    bus: &mut CommandBus,
    pins: &PinRegistry,
    nodes: &[NodeId],
    axis_start: [f64; 2],
    axis_end: [f64; 2],
    keep_original: bool,
    actor: ActorId,
    ts: u64,
) -> Result<(CommandRecord, Vec<NodeId>), PigError> {
    check_non_empty(nodes, "mirror_nodes")?;
    check_finite_vec2(axis_start, "axis_start")?;
    check_finite_vec2(axis_end, "axis_end")?;
    let dx = axis_end[0] - axis_start[0];
    let dy = axis_end[1] - axis_start[1];
    let axis_len = dx.hypot(dy);
    if !axis_len.is_finite() || axis_len <= GEOM_EPS {
        return Err(PigError::InvalidParameter(
            "mirror axis endpoints must be distinct".to_owned(),
        ));
    }
    let unit_dir = [dx / axis_len, dy / axis_len];

    if !keep_original {
        pins.assert_unlocked(nodes)?;
    }

    let mut next_id = next_free_node_id(bus);
    let mut commands = Vec::with_capacity(nodes.len());
    let mut result_ids = Vec::with_capacity(nodes.len());

    for (idx, &id) in nodes.iter().enumerate() {
        let src = get_node(bus, id)?;
        let payload = mirror_payload(&src.payload, axis_start, unit_dir)?;
        if keep_original {
            let new_id = alloc_id(bus, &mut next_id)?;
            let clone = clone_node_with_payload(src, new_id, payload, "mirror", idx);
            result_ids.push(new_id);
            commands.push(Command::UpsertNode { node: clone });
        } else {
            result_ids.push(id);
            commands.push(Command::SetPayload { id, payload });
        }
    }

    let record = bus.apply_batch(actor, ts, commands)?;
    Ok((record, result_ids))
}

/// Creates `count` translated copies of `nodes` at offsets `1..=count` times `step` atomically.
pub fn linear_array(
    bus: &mut CommandBus,
    nodes: &[NodeId],
    step: [f64; 3],
    count: usize,
    actor: ActorId,
    ts: u64,
) -> Result<(CommandRecord, Vec<NodeId>), PigError> {
    check_non_empty(nodes, "linear_array")?;
    check_finite_vec3(step, "step")?;
    if count == 0 {
        return Err(PigError::InvalidParameter(
            "linear_array count must be at least 1".to_owned(),
        ));
    }

    let mut next_id = next_free_node_id(bus);
    let mut commands = Vec::with_capacity(nodes.len().saturating_mul(count));
    let mut created_ids = Vec::with_capacity(nodes.len().saturating_mul(count));

    for k in 1..=count {
        let scale = k as f64;
        let delta = [step[0] * scale, step[1] * scale, step[2] * scale];
        for (idx, &id) in nodes.iter().enumerate() {
            let src = get_node(bus, id)?;
            let new_id = alloc_id(bus, &mut next_id)?;
            let payload = translate_payload(&src.payload, delta)?;
            let clone = clone_node_with_payload(
                src,
                new_id,
                payload,
                "linear_array",
                k.saturating_mul(nodes.len()).saturating_add(idx),
            );
            created_ids.push(new_id);
            commands.push(Command::UpsertNode { node: clone });
        }
    }

    let record = bus.apply_batch(actor, ts, commands)?;
    Ok((record, created_ids))
}

/// Creates `count` rotated copies of `nodes` around `center_xy` spanning `total_angle_rad`
/// at angles `(k / count) * total_angle_rad` for `k in 1..=count`.
pub fn radial_array(
    bus: &mut CommandBus,
    nodes: &[NodeId],
    center_xy: [f64; 2],
    total_angle_rad: f64,
    count: usize,
    actor: ActorId,
    ts: u64,
) -> Result<(CommandRecord, Vec<NodeId>), PigError> {
    check_non_empty(nodes, "radial_array")?;
    check_finite_vec2(center_xy, "center_xy")?;
    check_finite(total_angle_rad, "total_angle_rad")?;
    if count == 0 {
        return Err(PigError::InvalidParameter(
            "radial_array count must be at least 1".to_owned(),
        ));
    }

    let mut next_id = next_free_node_id(bus);
    let mut commands = Vec::with_capacity(nodes.len().saturating_mul(count));
    let mut created_ids = Vec::with_capacity(nodes.len().saturating_mul(count));

    for k in 1..=count {
        let angle = total_angle_rad * (k as f64) / (count as f64);
        let (sin_a, cos_a) = angle.sin_cos();
        for (idx, &id) in nodes.iter().enumerate() {
            let src = get_node(bus, id)?;
            let new_id = alloc_id(bus, &mut next_id)?;
            let payload = rotate_payload(&src.payload, center_xy, sin_a, cos_a)?;
            let clone = clone_node_with_payload(
                src,
                new_id,
                payload,
                "radial_array",
                k.saturating_mul(nodes.len()).saturating_add(idx),
            );
            created_ids.push(new_id);
            commands.push(Command::UpsertNode { node: clone });
        }
    }

    let record = bus.apply_batch(actor, ts, commands)?;
    Ok((record, created_ids))
}

/// Creates a parallel offset copy of `CustomJson` wall `wall_id` shifted along its left-hand
/// unit normal by `distance_m` meters.
pub fn offset_wall(
    bus: &mut CommandBus,
    pins: &PinRegistry,
    wall_id: NodeId,
    distance_m: f64,
    actor: ActorId,
    ts: u64,
) -> Result<(CommandRecord, NodeId), PigError> {
    check_finite(distance_m, "distance_m")?;
    if distance_m.abs() <= GEOM_EPS {
        return Err(PigError::InvalidParameter(
            "offset_wall distance_m must be non-zero".to_owned(),
        ));
    }
    pins.assert_unlocked(&[wall_id])?;

    let src = get_node(bus, wall_id)?;
    let (wall, mut map) = parse_wall_payload(&src.payload)?;
    let dx = wall.end[0] - wall.start[0];
    let dy = wall.end[1] - wall.start[1];
    let len = dx.hypot(dy);
    if len <= GEOM_EPS {
        return Err(PigError::InvalidParameter(
            "wall centerline has zero length".to_owned(),
        ));
    }
    let nx = -dy / len;
    let ny = dx / len;
    let new_start = [
        wall.start[0] + nx * distance_m,
        wall.start[1] + ny * distance_m,
    ];
    let new_end = [wall.end[0] + nx * distance_m, wall.end[1] + ny * distance_m];
    write_wall_endpoints(&mut map, new_start, new_end)?;

    let mut next_id = next_free_node_id(bus);
    let new_id = alloc_id(bus, &mut next_id)?;
    if map.contains_key("id") {
        map.insert(
            "id".to_owned(),
            Value::String(format!("{}_offset", src.name)),
        );
    }
    let new_node = clone_node_with_payload(
        src,
        new_id,
        NodePayload::CustomJson(Value::Object(map)),
        "offset_wall",
        0,
    );

    let record = bus.apply(actor, ts, Command::UpsertNode { node: new_node })?;
    Ok((record, new_id))
}

/// Splits `CustomJson` wall `wall_id` at parametric fraction `split_t` in `(0.0, 1.0)`.
///
/// Atomically removes `wall_id` and inserts two contiguous wall segments `[first_id, second_id]`.
pub fn split_wall_at(
    bus: &mut CommandBus,
    pins: &PinRegistry,
    wall_id: NodeId,
    split_t: f64,
    actor: ActorId,
    ts: u64,
) -> Result<(CommandRecord, [NodeId; 2]), PigError> {
    check_finite(split_t, "split_t")?;
    if split_t <= 1e-6 || split_t >= 1.0 - 1e-6 {
        return Err(PigError::InvalidParameter(format!(
            "split_t must lie strictly within (0.0, 1.0), got {split_t}"
        )));
    }
    pins.assert_unlocked(&[wall_id])?;

    let src = get_node(bus, wall_id)?;
    let wall_meta = bus.graph().node_bim_meta(wall_id);
    let (wall, mut map_a) = parse_wall_payload(&src.payload)?;
    let mut map_b = map_a.clone();

    let mid = [
        wall.start[0] + split_t * (wall.end[0] - wall.start[0]),
        wall.start[1] + split_t * (wall.end[1] - wall.start[1]),
    ];

    write_wall_endpoints(&mut map_a, wall.start, mid)?;
    write_wall_endpoints(&mut map_b, mid, wall.end)?;

    let mut next_id = next_free_node_id(bus);
    let id_a = alloc_id(bus, &mut next_id)?;
    let id_b = alloc_id(bus, &mut next_id)?;

    if map_a.contains_key("id") {
        map_a.insert("id".to_owned(), Value::String(format!("{}_a", src.name)));
    }
    if map_b.contains_key("id") {
        map_b.insert("id".to_owned(), Value::String(format!("{}_b", src.name)));
    }

    let node_a = clone_node_with_payload(
        src,
        id_a,
        NodePayload::CustomJson(Value::Object(map_a)),
        "split_a",
        0,
    );
    let node_b = clone_node_with_payload(
        src,
        id_b,
        NodePayload::CustomJson(Value::Object(map_b)),
        "split_b",
        1,
    );

    let commands = vec![
        Command::RemoveNode { id: wall_id },
        Command::UpsertNode { node: node_a },
        Command::UpsertNode { node: node_b },
    ];
    let meta_updates = if wall_meta == NodeBimMeta::default() {
        Vec::new()
    } else {
        vec![(id_a, wall_meta), (id_b, wall_meta)]
    };
    let record = bus.apply_batch_with_meta(actor, ts, commands, meta_updates)?;
    Ok((record, [id_a, id_b]))
}

/// Trims or extends `CustomJson` wall `wall_id` to meet the infinite 2D line through
/// `target_start` and `target_end`.
pub fn trim_extend_wall_to_line(
    bus: &mut CommandBus,
    pins: &PinRegistry,
    wall_id: NodeId,
    target_start: [f64; 2],
    target_end: [f64; 2],
    actor: ActorId,
    ts: u64,
) -> Result<CommandRecord, PigError> {
    check_finite_vec2(target_start, "target_start")?;
    check_finite_vec2(target_end, "target_end")?;
    if (target_end[0] - target_start[0]).hypot(target_end[1] - target_start[1]) <= GEOM_EPS {
        return Err(PigError::InvalidParameter(
            "target line endpoints must be distinct".to_owned(),
        ));
    }
    pins.assert_unlocked(&[wall_id])?;

    let src = get_node(bus, wall_id)?;
    let (wall, mut map) = parse_wall_payload(&src.payload)?;

    let rx = wall.end[0] - wall.start[0];
    let ry = wall.end[1] - wall.start[1];
    let sx = target_end[0] - target_start[0];
    let sy = target_end[1] - target_start[1];

    let denom = rx * sy - ry * sx;
    if !denom.is_finite() || denom.abs() <= GEOM_EPS {
        return Err(PigError::InvalidParameter(
            "wall centerline and target line are parallel".to_owned(),
        ));
    }

    let qpx = target_start[0] - wall.start[0];
    let qpy = target_start[1] - wall.start[1];
    let t = (qpx * sy - qpy * sx) / denom;
    let ix = [wall.start[0] + t * rx, wall.start[1] + t * ry];

    let (new_start, new_end) = if t < 0.5 {
        (ix, wall.end)
    } else {
        (wall.start, ix)
    };

    if (new_end[0] - new_start[0]).hypot(new_end[1] - new_start[1]) <= 1e-9 {
        return Err(PigError::InvalidParameter(
            "trim_extend_wall_to_line would produce a zero-length wall".to_owned(),
        ));
    }

    write_wall_endpoints(&mut map, new_start, new_end)?;
    bus.apply(
        actor,
        ts,
        Command::SetPayload {
            id: wall_id,
            payload: NodePayload::CustomJson(Value::Object(map)),
        },
    )
}

/// Aligns `source_nodes` to `target_node` along `axis` atomically and returns emitted
/// [`AlignmentConstraint`] records.
#[allow(clippy::too_many_arguments)]
pub fn align_nodes(
    bus: &mut CommandBus,
    pins: &PinRegistry,
    target_node: NodeId,
    source_nodes: &[NodeId],
    axis: AlignAxis,
    lock: bool,
    actor: ActorId,
    ts: u64,
) -> Result<(CommandRecord, Vec<AlignmentConstraint>), PigError> {
    check_non_empty(source_nodes, "align_nodes")?;
    pins.assert_unlocked(source_nodes)?;

    let target = get_node(bus, target_node)?;
    let target_aabb = payload_aabb(&target.payload)?;
    let target_val = axis_coord(target_aabb, axis);

    let mut commands = Vec::with_capacity(source_nodes.len());
    let mut constraints = Vec::with_capacity(source_nodes.len());

    for &src_id in source_nodes {
        let src = get_node(bus, src_id)?;
        let src_aabb = payload_aabb(&src.payload)?;
        let shift = target_val - axis_coord(src_aabb, axis);
        let delta = match axis {
            AlignAxis::MinX | AlignAxis::MaxX | AlignAxis::CenterX => [shift, 0.0, 0.0],
            AlignAxis::MinY | AlignAxis::MaxY | AlignAxis::CenterY => [0.0, shift, 0.0],
            AlignAxis::MinZ | AlignAxis::MaxZ => [0.0, 0.0, shift],
        };
        let payload = translate_payload(&src.payload, delta)?;
        commands.push(Command::SetPayload {
            id: src_id,
            payload,
        });
        constraints.push(AlignmentConstraint {
            target_node,
            source_node: src_id,
            axis,
            locked: lock,
        });
    }

    let record = bus.apply_batch(actor, ts, commands)?;
    Ok((record, constraints))
}

/// Copies non-geometric wall properties (`height_m`, `thickness_m`, `base_elevation_m`,
/// `assembly`, `work_section`, `rate_code`, and custom attributes) from `source_wall` to
/// `target_walls` while preserving each target wall's endpoints and identity.
pub fn match_wall_properties(
    bus: &mut CommandBus,
    pins: &PinRegistry,
    source_wall: NodeId,
    target_walls: &[NodeId],
    actor: ActorId,
    ts: u64,
) -> Result<CommandRecord, PigError> {
    check_non_empty(target_walls, "match_wall_properties")?;
    pins.assert_unlocked(target_walls)?;

    let src = get_node(bus, source_wall)?;
    let (_, src_map) = parse_wall_payload(&src.payload)?;

    let preserved_keys = [
        "start",
        "end",
        "id",
        "guid",
        "openings",
        "start_grid",
        "end_grid",
    ];

    let mut commands = Vec::with_capacity(target_walls.len());
    for &target_id in target_walls {
        let tgt = get_node(bus, target_id)?;
        let (_, mut tgt_map) = parse_wall_payload(&tgt.payload)?;
        for (key, value) in &src_map {
            if !preserved_keys.contains(&key.as_str()) {
                tgt_map.insert(key.clone(), value.clone());
            }
        }
        commands.push(Command::SetPayload {
            id: target_id,
            payload: NodePayload::CustomJson(Value::Object(tgt_map)),
        });
    }

    bus.apply_batch(actor, ts, commands)
}

#[derive(Debug, Clone, Copy)]
struct Aabb {
    min: [f64; 3],
    max: [f64; 3],
}

#[derive(Debug, Clone, Copy)]
struct WallData {
    start: [f64; 2],
    end: [f64; 2],
    height_m: f64,
    thickness_m: f64,
    base_elevation_m: f64,
}

fn get_node(bus: &CommandBus, id: NodeId) -> Result<&PigNode, PigError> {
    bus.graph().get(id).ok_or(PigError::NodeNotFound(id))
}

fn next_free_node_id(bus: &CommandBus) -> u64 {
    bus.graph()
        .nodes()
        .keys()
        .next_back()
        .map_or(1, |id| id.get().saturating_add(1))
}

fn alloc_id(bus: &CommandBus, counter: &mut u64) -> Result<NodeId, PigError> {
    let start = (*counter).max(1);
    let mut candidate = start;
    loop {
        let id = NodeId::new(candidate);
        if bus.graph().get(id).is_none() {
            *counter = if candidate == u64::MAX {
                1
            } else {
                candidate + 1
            };
            return Ok(id);
        }
        candidate = if candidate == u64::MAX {
            1
        } else {
            candidate + 1
        };
        if candidate == start {
            return Err(PigError::InvalidParameter(
                "exhausted NodeId space while allocating modified node".to_owned(),
            ));
        }
    }
}

fn clone_node_with_payload(
    src: &PigNode,
    new_id: NodeId,
    payload: NodePayload,
    op_tag: &str,
    index: usize,
) -> PigNode {
    let seed = format!("{op_tag}:{}:{}:{index}", src.guid.as_str(), new_id.get());
    PigNode {
        id: new_id,
        guid: ElementGuid::from_seed(seed.as_bytes()),
        name: format!("{}_{op_tag}_{}", src.name, new_id.get()),
        kind: src.kind,
        inputs: src.inputs.clone(),
        anchors: src.anchors.clone(),
        payload,
        content_hash: ContentHash::ZERO,
    }
}

fn set_payload_elevation(payload: &NodePayload, target_z_m: f64) -> Result<NodePayload, PigError> {
    match payload {
        NodePayload::BoxSolid { origin, size } => Ok(NodePayload::BoxSolid {
            origin: [origin[0], origin[1], target_z_m],
            size: *size,
        }),
        NodePayload::CylinderSolid {
            origin,
            axis,
            radius,
            height,
        } => Ok(NodePayload::CylinderSolid {
            origin: [origin[0], origin[1], target_z_m],
            axis: *axis,
            radius: *radius,
            height: *height,
        }),
        NodePayload::DatumPlane { origin, normal } => Ok(NodePayload::DatumPlane {
            origin: [origin[0], origin[1], target_z_m],
            normal: *normal,
        }),
        NodePayload::Level { name, .. } => Ok(NodePayload::Level {
            elevation_m: target_z_m,
            name: name.clone(),
        }),
        NodePayload::Placement { parent, matrix } => {
            let mut updated = *matrix;
            updated[3][2] = target_z_m;
            Ok(NodePayload::Placement {
                parent: *parent,
                matrix: updated,
            })
        }
        NodePayload::GridAxis { start, end, label } => Ok(NodePayload::GridAxis {
            start: *start,
            end: *end,
            label: label.clone(),
        }),
        NodePayload::CustomJson(Value::Object(map)) => {
            let mut updated = map.clone();
            let mut touched = false;
            if let Some(Value::Array(origin_arr)) = updated.get_mut("origin")
                && origin_arr.len() == 3
            {
                origin_arr[2] = Value::from(target_z_m);
                touched = true;
            }
            if updated.contains_key("base_elevation_m") {
                updated.insert("base_elevation_m".to_owned(), Value::from(target_z_m));
                touched = true;
            }
            if updated.contains_key("elevation_m") {
                updated.insert("elevation_m".to_owned(), Value::from(target_z_m));
                touched = true;
            }
            if !touched {
                updated.insert("base_elevation_m".to_owned(), Value::from(target_z_m));
            }
            Ok(NodePayload::CustomJson(Value::Object(updated)))
        }
        _ => Err(PigError::InvalidParameter(
            "payload kind does not support level elevation copy".to_owned(),
        )),
    }
}

fn translate_payload(payload: &NodePayload, delta: [f64; 3]) -> Result<NodePayload, PigError> {
    match payload {
        NodePayload::BoxSolid { origin, size } => Ok(NodePayload::BoxSolid {
            origin: [
                origin[0] + delta[0],
                origin[1] + delta[1],
                origin[2] + delta[2],
            ],
            size: *size,
        }),
        NodePayload::CylinderSolid {
            origin,
            axis,
            radius,
            height,
        } => Ok(NodePayload::CylinderSolid {
            origin: [
                origin[0] + delta[0],
                origin[1] + delta[1],
                origin[2] + delta[2],
            ],
            axis: *axis,
            radius: *radius,
            height: *height,
        }),
        NodePayload::GridAxis { start, end, label } => Ok(NodePayload::GridAxis {
            start: [start[0] + delta[0], start[1] + delta[1]],
            end: [end[0] + delta[0], end[1] + delta[1]],
            label: label.clone(),
        }),
        NodePayload::CustomJson(_) => {
            let (wall, mut map) = parse_wall_payload(payload)?;
            let new_start = [wall.start[0] + delta[0], wall.start[1] + delta[1]];
            let new_end = [wall.end[0] + delta[0], wall.end[1] + delta[1]];
            write_wall_endpoints(&mut map, new_start, new_end)?;
            if delta[2] != 0.0 {
                let new_z = wall.base_elevation_m + delta[2];
                map.insert("base_elevation_m".to_owned(), Value::from(new_z));
            }
            Ok(NodePayload::CustomJson(Value::Object(map)))
        }
        _ => Err(PigError::InvalidParameter(
            "payload kind does not support geometric modification".to_owned(),
        )),
    }
}

fn rotate_payload(
    payload: &NodePayload,
    pivot_xy: [f64; 2],
    sin_a: f64,
    cos_a: f64,
) -> Result<NodePayload, PigError> {
    match payload {
        NodePayload::BoxSolid { origin, size } => {
            let corners = [
                rotate_xy([origin[0], origin[1]], pivot_xy, cos_a, sin_a),
                rotate_xy([origin[0] + size[0], origin[1]], pivot_xy, cos_a, sin_a),
                rotate_xy(
                    [origin[0] + size[0], origin[1] + size[1]],
                    pivot_xy,
                    cos_a,
                    sin_a,
                ),
                rotate_xy([origin[0], origin[1] + size[1]], pivot_xy, cos_a, sin_a),
            ];
            let (min_x, max_x, min_y, max_y) = bounds_xy(&corners);
            Ok(NodePayload::BoxSolid {
                origin: [min_x, min_y, origin[2]],
                size: [max_x - min_x, max_y - min_y, size[2]],
            })
        }
        NodePayload::CylinderSolid {
            origin,
            axis,
            radius,
            height,
        } => {
            let o_xy = rotate_xy([origin[0], origin[1]], pivot_xy, cos_a, sin_a);
            let a_xy = rotate_xy([axis[0], axis[1]], [0.0, 0.0], cos_a, sin_a);
            Ok(NodePayload::CylinderSolid {
                origin: [o_xy[0], o_xy[1], origin[2]],
                axis: [a_xy[0], a_xy[1], axis[2]],
                radius: *radius,
                height: *height,
            })
        }
        NodePayload::GridAxis { start, end, label } => Ok(NodePayload::GridAxis {
            start: rotate_xy(*start, pivot_xy, cos_a, sin_a),
            end: rotate_xy(*end, pivot_xy, cos_a, sin_a),
            label: label.clone(),
        }),
        NodePayload::CustomJson(_) => {
            let (wall, mut map) = parse_wall_payload(payload)?;
            let new_start = rotate_xy(wall.start, pivot_xy, cos_a, sin_a);
            let new_end = rotate_xy(wall.end, pivot_xy, cos_a, sin_a);
            write_wall_endpoints(&mut map, new_start, new_end)?;
            Ok(NodePayload::CustomJson(Value::Object(map)))
        }
        _ => Err(PigError::InvalidParameter(
            "payload kind does not support rotation".to_owned(),
        )),
    }
}

fn mirror_payload(
    payload: &NodePayload,
    axis_start: [f64; 2],
    unit_dir: [f64; 2],
) -> Result<NodePayload, PigError> {
    let [ux, uy] = unit_dir;

    match payload {
        NodePayload::BoxSolid { origin, size } => {
            let corners = [
                reflect_point_xy([origin[0], origin[1]], axis_start, [ux, uy]),
                reflect_point_xy([origin[0] + size[0], origin[1]], axis_start, [ux, uy]),
                reflect_point_xy(
                    [origin[0] + size[0], origin[1] + size[1]],
                    axis_start,
                    [ux, uy],
                ),
                reflect_point_xy([origin[0], origin[1] + size[1]], axis_start, [ux, uy]),
            ];
            let (min_x, max_x, min_y, max_y) = bounds_xy(&corners);
            Ok(NodePayload::BoxSolid {
                origin: [min_x, min_y, origin[2]],
                size: [max_x - min_x, max_y - min_y, size[2]],
            })
        }
        NodePayload::CylinderSolid {
            origin,
            axis,
            radius,
            height,
        } => {
            let o_xy = reflect_point_xy([origin[0], origin[1]], axis_start, [ux, uy]);
            let a_xy = reflect_vec_xy([axis[0], axis[1]], [ux, uy]);
            Ok(NodePayload::CylinderSolid {
                origin: [o_xy[0], o_xy[1], origin[2]],
                axis: [a_xy[0], a_xy[1], axis[2]],
                radius: *radius,
                height: *height,
            })
        }
        NodePayload::GridAxis { start, end, label } => Ok(NodePayload::GridAxis {
            start: reflect_point_xy(*start, axis_start, [ux, uy]),
            end: reflect_point_xy(*end, axis_start, [ux, uy]),
            label: label.clone(),
        }),
        NodePayload::CustomJson(_) => {
            let (wall, mut map) = parse_wall_payload(payload)?;
            let new_start = reflect_point_xy(wall.start, axis_start, [ux, uy]);
            let new_end = reflect_point_xy(wall.end, axis_start, [ux, uy]);
            write_wall_endpoints(&mut map, new_start, new_end)?;
            Ok(NodePayload::CustomJson(Value::Object(map)))
        }
        _ => Err(PigError::InvalidParameter(
            "payload kind does not support mirroring".to_owned(),
        )),
    }
}

fn payload_aabb(payload: &NodePayload) -> Result<Aabb, PigError> {
    match payload {
        NodePayload::BoxSolid { origin, size } => Ok(Aabb {
            min: [
                origin[0].min(origin[0] + size[0]),
                origin[1].min(origin[1] + size[1]),
                origin[2].min(origin[2] + size[2]),
            ],
            max: [
                origin[0].max(origin[0] + size[0]),
                origin[1].max(origin[1] + size[1]),
                origin[2].max(origin[2] + size[2]),
            ],
        }),
        NodePayload::CylinderSolid {
            origin,
            axis,
            radius,
            height,
        } => {
            let axis_len = axis[0].hypot(axis[1]).hypot(axis[2]);
            if axis_len <= GEOM_EPS {
                return Err(PigError::InvalidParameter(
                    "CylinderSolid axis must be non-zero".to_owned(),
                ));
            }
            let u = [axis[0] / axis_len, axis[1] / axis_len, axis[2] / axis_len];
            let top = [
                origin[0] + u[0] * height,
                origin[1] + u[1] * height,
                origin[2] + u[2] * height,
            ];
            let r = radius.abs();
            let ex = r * (1.0 - u[0] * u[0]).max(0.0).sqrt();
            let ey = r * (1.0 - u[1] * u[1]).max(0.0).sqrt();
            let ez = r * (1.0 - u[2] * u[2]).max(0.0).sqrt();
            Ok(Aabb {
                min: [
                    origin[0].min(top[0]) - ex,
                    origin[1].min(top[1]) - ey,
                    origin[2].min(top[2]) - ez,
                ],
                max: [
                    origin[0].max(top[0]) + ex,
                    origin[1].max(top[1]) + ey,
                    origin[2].max(top[2]) + ez,
                ],
            })
        }
        NodePayload::GridAxis { start, end, .. } => Ok(Aabb {
            min: [start[0].min(end[0]), start[1].min(end[1]), 0.0],
            max: [start[0].max(end[0]), start[1].max(end[1]), 0.0],
        }),
        NodePayload::CustomJson(_) => {
            let (wall, _) = parse_wall_payload(payload)?;
            let dx = wall.end[0] - wall.start[0];
            let dy = wall.end[1] - wall.start[1];
            let len = dx.hypot(dy);
            let half_t = 0.5 * wall.thickness_m.max(0.0);
            let (ox, oy) = if len > GEOM_EPS && half_t > 0.0 {
                ((-dy / len) * half_t, (dx / len) * half_t)
            } else {
                (0.0, 0.0)
            };
            let corners = [
                [wall.start[0] + ox, wall.start[1] + oy],
                [wall.start[0] - ox, wall.start[1] - oy],
                [wall.end[0] + ox, wall.end[1] + oy],
                [wall.end[0] - ox, wall.end[1] - oy],
            ];
            let (min_x, max_x, min_y, max_y) = bounds_xy(&corners);
            let z0 = wall.base_elevation_m;
            let z1 = z0 + wall.height_m;
            Ok(Aabb {
                min: [min_x, min_y, z0.min(z1)],
                max: [max_x, max_y, z0.max(z1)],
            })
        }
        _ => Err(PigError::InvalidParameter(
            "payload kind does not have an alignable bounding box".to_owned(),
        )),
    }
}

fn axis_coord(aabb: Aabb, axis: AlignAxis) -> f64 {
    match axis {
        AlignAxis::MinX => aabb.min[0],
        AlignAxis::MaxX => aabb.max[0],
        AlignAxis::CenterX => 0.5 * (aabb.min[0] + aabb.max[0]),
        AlignAxis::MinY => aabb.min[1],
        AlignAxis::MaxY => aabb.max[1],
        AlignAxis::CenterY => 0.5 * (aabb.min[1] + aabb.max[1]),
        AlignAxis::MinZ => aabb.min[2],
        AlignAxis::MaxZ => aabb.max[2],
    }
}

fn parse_wall_payload(payload: &NodePayload) -> Result<(WallData, Map<String, Value>), PigError> {
    let NodePayload::CustomJson(Value::Object(map)) = payload else {
        return Err(PigError::InvalidParameter(
            "expected CustomJson object wall payload".to_owned(),
        ));
    };
    let start = read_json_xy(map, "start")?;
    let end = read_json_xy(map, "end")?;
    let height_m = map.get("height_m").and_then(Value::as_f64).ok_or_else(|| {
        PigError::InvalidParameter("wall payload missing numeric height_m".to_owned())
    })?;
    check_finite(height_m, "wall.height_m")?;

    let thickness_m = map
        .get("thickness_m")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    check_finite(thickness_m, "wall.thickness_m")?;

    let base_elevation_m = map
        .get("base_elevation_m")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    check_finite(base_elevation_m, "wall.base_elevation_m")?;

    Ok((
        WallData {
            start,
            end,
            height_m,
            thickness_m,
            base_elevation_m,
        },
        map.clone(),
    ))
}

fn read_json_xy(map: &Map<String, Value>, key: &str) -> Result<[f64; 2], PigError> {
    let arr = map
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| PigError::InvalidParameter(format!("wall payload missing array '{key}'")))?;
    if arr.len() < 2 {
        return Err(PigError::InvalidParameter(format!(
            "wall payload '{key}' must have at least 2 numbers"
        )));
    }
    let x = arr
        .first()
        .and_then(Value::as_f64)
        .ok_or_else(|| PigError::InvalidParameter(format!("wall '{key}[0]' must be finite")))?;
    let y = arr
        .get(1)
        .and_then(Value::as_f64)
        .ok_or_else(|| PigError::InvalidParameter(format!("wall '{key}[1]' must be finite")))?;
    check_finite_vec2([x, y], key)?;
    Ok([x, y])
}

fn write_wall_endpoints(
    map: &mut Map<String, Value>,
    start: [f64; 2],
    end: [f64; 2],
) -> Result<(), PigError> {
    check_finite_vec2(start, "wall.start")?;
    check_finite_vec2(end, "wall.end")?;
    map.insert(
        "start".to_owned(),
        Value::Array(vec![Value::from(start[0]), Value::from(start[1])]),
    );
    map.insert(
        "end".to_owned(),
        Value::Array(vec![Value::from(end[0]), Value::from(end[1])]),
    );
    Ok(())
}

#[inline]
fn rotate_xy(pt: [f64; 2], pivot: [f64; 2], cos_a: f64, sin_a: f64) -> [f64; 2] {
    let dx = pt[0] - pivot[0];
    let dy = pt[1] - pivot[1];
    [
        pivot[0] + dx * cos_a - dy * sin_a,
        pivot[1] + dx * sin_a + dy * cos_a,
    ]
}

#[inline]
fn reflect_point_xy(pt: [f64; 2], origin: [f64; 2], unit_dir: [f64; 2]) -> [f64; 2] {
    let vx = pt[0] - origin[0];
    let vy = pt[1] - origin[1];
    let dot = vx * unit_dir[0] + vy * unit_dir[1];
    [
        origin[0] + 2.0 * dot * unit_dir[0] - vx,
        origin[1] + 2.0 * dot * unit_dir[1] - vy,
    ]
}

#[inline]
fn reflect_vec_xy(v: [f64; 2], unit_dir: [f64; 2]) -> [f64; 2] {
    let dot = v[0] * unit_dir[0] + v[1] * unit_dir[1];
    [
        2.0 * dot * unit_dir[0] - v[0],
        2.0 * dot * unit_dir[1] - v[1],
    ]
}

fn bounds_xy(points: &[[f64; 2]; 4]) -> (f64, f64, f64, f64) {
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for &[x, y] in points {
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    (min_x, max_x, min_y, max_y)
}

fn check_non_empty(nodes: &[NodeId], op: &str) -> Result<(), PigError> {
    if nodes.is_empty() {
        return Err(PigError::InvalidParameter(format!(
            "{op} requires at least one node"
        )));
    }
    Ok(())
}

fn check_finite(v: f64, label: &str) -> Result<(), PigError> {
    if v.is_finite() {
        Ok(())
    } else {
        Err(PigError::InvalidParameter(format!(
            "{label} must be finite, got {v}"
        )))
    }
}

fn check_finite_vec2(v: [f64; 2], label: &str) -> Result<(), PigError> {
    check_finite(v[0], label)?;
    check_finite(v[1], label)
}

fn check_finite_vec3(v: [f64; 3], label: &str) -> Result<(), PigError> {
    check_finite(v[0], label)?;
    check_finite(v[1], label)?;
    check_finite(v[2], label)
}

#[cfg(test)]
mod tests {
    use std::f64::consts::FRAC_PI_2;

    use serde_json::json;

    use super::{
        AlignAxis, PinRegistry, align_nodes, copy_nodes, linear_array, match_wall_properties,
        mirror_nodes, move_nodes, offset_wall, radial_array, rotate_nodes, split_wall_at,
        trim_extend_wall_to_line,
    };
    use crate::command::{Command, CommandBus};
    use crate::error::PigError;
    use crate::graph::{NodeKind, NodePayload, PigNode};
    use crate::ids::{ActorId, ContentHash, ElementGuid, NodeId};

    fn actor() -> ActorId {
        ActorId::new("cad-user")
    }

    fn approx(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    fn make_node(id: u64, name: &str, kind: NodeKind, payload: NodePayload) -> PigNode {
        PigNode {
            id: NodeId(id),
            guid: ElementGuid::from_seed(&id.to_le_bytes()),
            name: name.to_owned(),
            kind,
            inputs: Vec::new(),
            anchors: Vec::new(),
            payload,
            content_hash: ContentHash::ZERO,
        }
    }

    fn wall_node(
        id: u64,
        start: [f64; 2],
        end: [f64; 2],
        height_m: f64,
        thickness_m: f64,
    ) -> PigNode {
        make_node(
            id,
            &format!("wall_{id}"),
            NodeKind::SolidFeature,
            NodePayload::CustomJson(json!({
                "id": format!("W-{id}"),
                "start": start,
                "end": end,
                "height_m": height_m,
                "thickness_m": thickness_m,
                "base_elevation_m": 0.0,
                "material": "brick"
            })),
        )
    }

    fn setup_bus() -> Result<CommandBus, PigError> {
        let mut bus = CommandBus::new();
        let _ = bus.apply_batch(
            actor(),
            100,
            vec![
                Command::UpsertNode {
                    node: make_node(
                        1,
                        "box_1",
                        NodeKind::SolidFeature,
                        NodePayload::BoxSolid {
                            origin: [0.0, 0.0, 0.0],
                            size: [4.0, 1.0, 3.0],
                        },
                    ),
                },
                Command::UpsertNode {
                    node: make_node(
                        2,
                        "cyl_1",
                        NodeKind::SolidFeature,
                        NodePayload::CylinderSolid {
                            origin: [2.0, 0.0, 0.0],
                            axis: [0.0, 0.0, 1.0],
                            radius: 0.5,
                            height: 3.0,
                        },
                    ),
                },
                Command::UpsertNode {
                    node: make_node(
                        3,
                        "grid_a",
                        NodeKind::Datum,
                        NodePayload::GridAxis {
                            start: [0.0, 0.0],
                            end: [10.0, 0.0],
                            label: "A".to_owned(),
                        },
                    ),
                },
                Command::UpsertNode {
                    node: wall_node(4, [0.0, 0.0], [6.0, 0.0], 3.0, 0.2),
                },
                Command::UpsertNode {
                    node: wall_node(5, [0.0, 5.0], [4.0, 5.0], 2.4, 0.12),
                },
            ],
        )?;
        Ok(bus)
    }

    #[test]
    fn move_copy_rotate_mirror_and_pin_protection_undo_exact() -> Result<(), PigError> {
        let mut bus = setup_bus()?;
        let mut pins = PinRegistry::new();

        // Pin protection blocks in-place move.
        assert!(pins.pin(NodeId(1)));
        assert!(pins.is_pinned(NodeId(1)));
        assert_eq!(pins.pinned_nodes().len(), 1);
        let pinned_err = move_nodes(&mut bus, &pins, &[NodeId(1)], [1.0, 0.0, 0.0], actor(), 200);
        assert!(matches!(pinned_err, Err(PigError::InvalidParameter(_))));
        assert!(pins.unpin(NodeId(1)));

        // 1. Move
        let root_before = bus.graph().root_hash();
        let rec_move = move_nodes(
            &mut bus,
            &pins,
            &[NodeId(1), NodeId(2), NodeId(3), NodeId(4)],
            [1.0, 2.0, 0.5],
            actor(),
            201,
        )?;
        assert_eq!(rec_move.pre_root_hash, root_before);
        let box1 = bus
            .graph()
            .get(NodeId(1))
            .ok_or(PigError::NodeNotFound(NodeId(1)))?;
        assert_eq!(
            box1.payload,
            NodePayload::BoxSolid {
                origin: [1.0, 2.0, 0.5],
                size: [4.0, 1.0, 3.0],
            }
        );
        let _ = bus.undo()?;
        assert_eq!(bus.graph().root_hash(), root_before);

        // 2. Copy
        let (rec_copy, copied) = copy_nodes(
            &mut bus,
            &[NodeId(1), NodeId(4)],
            [5.0, 0.0, 0.0],
            actor(),
            202,
        )?;
        assert_eq!(copied.len(), 2);
        assert_eq!(rec_copy.pre_root_hash, root_before);
        let _ = bus.undo()?;
        assert_eq!(bus.graph().root_hash(), root_before);

        // 3. Rotate 90 deg CCW around origin
        let _ = rotate_nodes(
            &mut bus,
            &pins,
            &[NodeId(1), NodeId(3)],
            [0.0, 0.0],
            FRAC_PI_2,
            actor(),
            203,
        )?;
        let rotated_box = bus
            .graph()
            .get(NodeId(1))
            .ok_or(PigError::NodeNotFound(NodeId(1)))?;
        if let NodePayload::BoxSolid { origin, size } = rotated_box.payload {
            assert!(approx(origin[0], -1.0) && approx(origin[1], 0.0));
            assert!(approx(size[0], 1.0) && approx(size[1], 4.0));
        } else {
            return Err(PigError::InvalidParameter("expected BoxSolid".to_owned()));
        }
        let _ = bus.undo()?;
        assert_eq!(bus.graph().root_hash(), root_before);

        // 4. Mirror across Y axis (keep_original = true and false)
        let (_, mirrored_copy) = mirror_nodes(
            &mut bus,
            &pins,
            &[NodeId(1)],
            [0.0, 0.0],
            [0.0, 10.0],
            true,
            actor(),
            204,
        )?;
        assert_eq!(mirrored_copy.len(), 1);
        let mirrored_node = bus
            .graph()
            .get(mirrored_copy[0])
            .ok_or(PigError::NodeNotFound(mirrored_copy[0]))?;
        if let NodePayload::BoxSolid { origin, size } = mirrored_node.payload {
            assert!(approx(origin[0], -4.0) && approx(origin[1], 0.0));
            assert!(approx(size[0], 4.0) && approx(size[1], 1.0));
        } else {
            return Err(PigError::InvalidParameter("expected BoxSolid".to_owned()));
        }
        let _ = bus.undo()?;
        assert_eq!(bus.graph().root_hash(), root_before);

        let (_, in_place) = mirror_nodes(
            &mut bus,
            &pins,
            &[NodeId(1)],
            [0.0, 0.0],
            [0.0, 10.0],
            false,
            actor(),
            205,
        )?;
        assert_eq!(in_place, vec![NodeId(1)]);
        let _ = bus.undo()?;
        assert_eq!(bus.graph().root_hash(), root_before);
        Ok(())
    }

    #[test]
    fn arrays_and_wall_operations_undo_exact() -> Result<(), PigError> {
        let mut bus = setup_bus()?;
        let pins = PinRegistry::new();
        let root_0 = bus.graph().root_hash();

        // 5. Linear array
        let (_, lin_ids) = linear_array(&mut bus, &[NodeId(2)], [3.0, 0.0, 0.0], 3, actor(), 300)?;
        assert_eq!(lin_ids.len(), 3);
        let last_cyl = bus
            .graph()
            .get(lin_ids[2])
            .ok_or(PigError::NodeNotFound(lin_ids[2]))?;
        if let NodePayload::CylinderSolid { origin, .. } = last_cyl.payload {
            assert!(approx(origin[0], 11.0));
        } else {
            return Err(PigError::InvalidParameter(
                "expected CylinderSolid".to_owned(),
            ));
        }
        let _ = bus.undo()?;
        assert_eq!(bus.graph().root_hash(), root_0);

        // 6. Radial array
        let (_, rad_ids) = radial_array(
            &mut bus,
            &[NodeId(2)],
            [0.0, 0.0],
            FRAC_PI_2,
            2,
            actor(),
            301,
        )?;
        assert_eq!(rad_ids.len(), 2);
        let last_rad = bus
            .graph()
            .get(rad_ids[1])
            .ok_or(PigError::NodeNotFound(rad_ids[1]))?;
        if let NodePayload::CylinderSolid { origin, .. } = last_rad.payload {
            assert!(approx(origin[0], 0.0) && approx(origin[1], 2.0));
        } else {
            return Err(PigError::InvalidParameter(
                "expected CylinderSolid".to_owned(),
            ));
        }
        let _ = bus.undo()?;
        assert_eq!(bus.graph().root_hash(), root_0);

        // 7. Offset wall
        let (_, off_id) = offset_wall(&mut bus, &pins, NodeId(4), 1.5, actor(), 302)?;
        let off_node = bus
            .graph()
            .get(off_id)
            .ok_or(PigError::NodeNotFound(off_id))?;
        if let NodePayload::CustomJson(val) = &off_node.payload {
            let sy = val
                .pointer("/start/1")
                .and_then(serde_json::Value::as_f64)
                .ok_or_else(|| PigError::InvalidParameter("missing start[1]".to_owned()))?;
            let ey = val
                .pointer("/end/1")
                .and_then(serde_json::Value::as_f64)
                .ok_or_else(|| PigError::InvalidParameter("missing end[1]".to_owned()))?;
            assert!(approx(sy, 1.5) && approx(ey, 1.5));
        } else {
            return Err(PigError::InvalidParameter("expected CustomJson".to_owned()));
        }
        let _ = bus.undo()?;
        assert_eq!(bus.graph().root_hash(), root_0);

        // 8. Split wall
        let (_, [w_a, w_b]) = split_wall_at(&mut bus, &pins, NodeId(4), 0.25, actor(), 303)?;
        assert!(bus.graph().get(NodeId(4)).is_none());
        let node_a = bus.graph().get(w_a).ok_or(PigError::NodeNotFound(w_a))?;
        let node_b = bus.graph().get(w_b).ok_or(PigError::NodeNotFound(w_b))?;
        if let (NodePayload::CustomJson(va), NodePayload::CustomJson(vb)) =
            (&node_a.payload, &node_b.payload)
        {
            let a_end_x = va
                .pointer("/end/0")
                .and_then(serde_json::Value::as_f64)
                .ok_or_else(|| PigError::InvalidParameter("missing end[0]".to_owned()))?;
            let b_start_x = vb
                .pointer("/start/0")
                .and_then(serde_json::Value::as_f64)
                .ok_or_else(|| PigError::InvalidParameter("missing start[0]".to_owned()))?;
            assert!(approx(a_end_x, 1.5) && approx(b_start_x, 1.5));
        } else {
            return Err(PigError::InvalidParameter("expected CustomJson".to_owned()));
        }
        let _ = bus.undo()?;
        assert_eq!(bus.graph().root_hash(), root_0);

        // 9. Trim / extend wall to line (extend end from x=6 to x=9)
        let _ = trim_extend_wall_to_line(
            &mut bus,
            &pins,
            NodeId(4),
            [9.0, -2.0],
            [9.0, 2.0],
            actor(),
            304,
        )?;
        let ext_wall = bus
            .graph()
            .get(NodeId(4))
            .ok_or(PigError::NodeNotFound(NodeId(4)))?;
        if let NodePayload::CustomJson(v) = &ext_wall.payload {
            let ex = v
                .pointer("/end/0")
                .and_then(serde_json::Value::as_f64)
                .ok_or_else(|| PigError::InvalidParameter("missing end[0]".to_owned()))?;
            assert!(approx(ex, 9.0));
        } else {
            return Err(PigError::InvalidParameter("expected CustomJson".to_owned()));
        }
        let _ = bus.undo()?;
        assert_eq!(bus.graph().root_hash(), root_0);

        // 10. Align nodes (align box_1 MinX to wall_4 MaxX = 6.0)
        let (_, constraints) = align_nodes(
            &mut bus,
            &pins,
            NodeId(4),
            &[NodeId(1)],
            AlignAxis::MaxX,
            true,
            actor(),
            305,
        )?;
        assert_eq!(constraints.len(), 1);
        assert!(constraints[0].locked);
        let aligned_box = bus
            .graph()
            .get(NodeId(1))
            .ok_or(PigError::NodeNotFound(NodeId(1)))?;
        if let NodePayload::BoxSolid { origin, size } = aligned_box.payload {
            assert!(approx(origin[0] + size[0], 6.0));
        } else {
            return Err(PigError::InvalidParameter("expected BoxSolid".to_owned()));
        }
        let _ = bus.undo()?;
        assert_eq!(bus.graph().root_hash(), root_0);

        // 11. Match wall properties (copy wall_4 properties to wall_5, keeping wall_5 endpoints)
        let _ = match_wall_properties(&mut bus, &pins, NodeId(4), &[NodeId(5)], actor(), 306)?;
        let w5 = bus
            .graph()
            .get(NodeId(5))
            .ok_or(PigError::NodeNotFound(NodeId(5)))?;
        if let NodePayload::CustomJson(v) = &w5.payload {
            let h = v
                .get("height_m")
                .and_then(serde_json::Value::as_f64)
                .ok_or_else(|| PigError::InvalidParameter("missing height_m".to_owned()))?;
            let t = v
                .get("thickness_m")
                .and_then(serde_json::Value::as_f64)
                .ok_or_else(|| PigError::InvalidParameter("missing thickness_m".to_owned()))?;
            let sy = v
                .pointer("/start/1")
                .and_then(serde_json::Value::as_f64)
                .ok_or_else(|| PigError::InvalidParameter("missing start[1]".to_owned()))?;
            assert!(approx(h, 3.0));
            assert!(approx(t, 0.2));
            assert!(approx(sy, 5.0));
        } else {
            return Err(PigError::InvalidParameter("expected CustomJson".to_owned()));
        }
        let _ = bus.undo()?;
        assert_eq!(bus.graph().root_hash(), root_0);

        Ok(())
    }

    #[test]
    fn copy_elements_to_level_clones_atomically_updates_z_and_undoes_bit_exact()
    -> Result<(), PigError> {
        let mut bus = setup_bus()?;
        let root_before = bus.graph().root_hash();

        let (rec, cloned_ids) = super::copy_elements_to_level(
            &mut bus,
            &[NodeId(1), NodeId(2), NodeId(4)],
            7.2,
            actor(),
            400,
        )?;
        assert_eq!(cloned_ids.len(), 3);
        assert_eq!(rec.commands.len(), 3);

        // Verify cloned BoxSolid Z == 7.2.
        let c_box = bus
            .graph()
            .get(cloned_ids[0])
            .ok_or(PigError::NodeNotFound(cloned_ids[0]))?;
        if let NodePayload::BoxSolid { origin, .. } = c_box.payload {
            assert!(approx(origin[2], 7.2));
        } else {
            return Err(PigError::InvalidParameter("expected BoxSolid".to_owned()));
        }

        // Verify cloned CylinderSolid Z == 7.2.
        let c_cyl = bus
            .graph()
            .get(cloned_ids[1])
            .ok_or(PigError::NodeNotFound(cloned_ids[1]))?;
        if let NodePayload::CylinderSolid { origin, .. } = c_cyl.payload {
            assert!(approx(origin[2], 7.2));
        } else {
            return Err(PigError::InvalidParameter(
                "expected CylinderSolid".to_owned(),
            ));
        }

        // Verify cloned CustomJson wall base_elevation_m == 7.2.
        let c_wall = bus
            .graph()
            .get(cloned_ids[2])
            .ok_or(PigError::NodeNotFound(cloned_ids[2]))?;
        if let NodePayload::CustomJson(val) = &c_wall.payload {
            let z = val
                .get("base_elevation_m")
                .and_then(serde_json::Value::as_f64)
                .ok_or_else(|| PigError::InvalidParameter("missing base_elevation_m".to_owned()))?;
            assert!(approx(z, 7.2));
        } else {
            return Err(PigError::InvalidParameter("expected CustomJson".to_owned()));
        }

        // Duplicate IDs or non-finite target Z must fail without mutating the graph.
        assert!(
            super::copy_elements_to_level(&mut bus, &[NodeId(1), NodeId(1)], 3.5, actor(), 401)
                .is_err()
        );
        assert!(
            super::copy_elements_to_level(&mut bus, &[NodeId(1)], f64::NAN, actor(), 402).is_err()
        );

        // Single undo reverts all three cloned nodes bit-for-bit.
        let _ = bus.undo()?;
        assert_eq!(bus.graph().root_hash(), root_before);
        for id in &cloned_ids {
            assert!(bus.graph().get(*id).is_none());
        }
        Ok(())
    }

    #[test]
    fn split_wall_at_preserves_node_bim_meta_across_split_and_undo_redo() -> Result<(), PigError> {
        use crate::bim_context::{DesignOptionId, NodeBimMeta, NodePhase, PhaseId, WorksetId};
        use crate::graph::PigGraph;

        let mut graph = PigGraph::new();
        graph.upsert_node(wall_node(10, [0.0, 0.0], [10.0, 0.0], 3.0, 0.2))?;
        let meta = NodeBimMeta {
            phase: NodePhase {
                created: PhaseId::EXISTING,
                demolished: Some(PhaseId::NEW_CONSTRUCTION),
            },
            design_option: Some(DesignOptionId(7)),
            workset: WorksetId(3),
        };
        graph.set_node_bim_meta(NodeId(10), meta)?;

        let mut bus = CommandBus::with_graph(graph);
        let root_before = bus.graph().root_hash();
        let pins = PinRegistry::new();

        let (rec, [seg_a, seg_b]) = split_wall_at(&mut bus, &pins, NodeId(10), 0.4, actor(), 500)?;
        assert_eq!(bus.graph().root_hash(), rec.post_root_hash);
        assert_eq!(bus.graph().node_bim_meta(seg_a), meta);
        assert_eq!(bus.graph().node_bim_meta(seg_b), meta);
        assert_eq!(
            bus.graph().node_bim_meta(NodeId(10)),
            NodeBimMeta::default()
        );

        let _ = bus.undo()?;
        assert_eq!(bus.graph().root_hash(), root_before);
        assert_eq!(bus.graph().node_bim_meta(NodeId(10)), meta);
        assert!(bus.graph().get(seg_a).is_none());
        assert!(bus.graph().get(seg_b).is_none());

        let _ = bus.redo()?;
        assert_eq!(bus.graph().root_hash(), rec.post_root_hash);
        assert_eq!(bus.graph().node_bim_meta(seg_a), meta);
        assert_eq!(bus.graph().node_bim_meta(seg_b), meta);
        Ok(())
    }
}
