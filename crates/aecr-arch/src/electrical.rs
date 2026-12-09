//! Electrical spatial layout: lumen-method luminaire grid planning, wall-hosted device
//! placement skipping openings, and PIG Command Bus switch-to-luminaire linking.

use std::collections::BTreeSet;
use std::fmt;

use aecr_pig::{
    ActorId, Command, CommandBus, CommandRecord, ContentHash, ElementGuid, NodeId, NodeKind,
    NodePayload, PigNode,
};
use serde::{Deserialize, Serialize};

use crate::error::ArchError;
use crate::geom::polygon_area_and_perimeter_2d;
use crate::wall::WallSpec;

const GEOM_TOL: f64 = 1e-9;

/// Classification of a spatially placed electrical or life-safety device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ElectricalDeviceKind {
    /// Ceiling-mounted or suspended general lighting luminaire.
    Luminaire,
    /// Wall-mounted general power socket outlet.
    SocketOutlet,
    /// Wall-mounted lighting control switch or dimmer.
    LightSwitch,
    /// Ceiling-mounted smoke, heat, or multi-sensor fire detector.
    FireDetector,
    /// Wall-mounted electrical distribution board or consumer unit.
    DistributionBoard,
}

impl ElectricalDeviceKind {
    /// Returns a short canonical prefix code for deterministic device identifiers.
    pub const fn code(self) -> &'static str {
        match self {
            Self::Luminaire => "LUM",
            Self::SocketOutlet => "SKT",
            Self::LightSwitch => "SW",
            Self::FireDetector => "FD",
            Self::DistributionBoard => "DB",
        }
    }
}

impl fmt::Display for ElectricalDeviceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

/// Parametric room lighting specification for lumen-method luminaire grid planning.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoomLightingLayoutSpec {
    /// Stable room or zone identifier (for example, `"RM-OFC-01"`).
    pub room_id: String,
    /// Simple 2D room boundary polygon `[x, y]` in plan meters (`m`).
    pub room_polygon_2d: Vec<[f64; 2]>,
    /// Finished floor level elevation in world meters (`m`).
    pub floor_elevation_m: f64,
    /// Clear ceiling height above `floor_elevation_m` in meters (`m`).
    pub ceiling_height_m: f64,
    /// Horizontal working plane elevation above `floor_elevation_m` in meters (`m`, typically `0.85`).
    pub work_plane_height_m: f64,
    /// Maintained target illuminance `E` on the working plane in lux (`lm/m2`).
    pub target_illuminance_lux: f64,
    /// Initial luminous flux `Phi` per luminaire in lumens (`lm`).
    pub luminaire_flux_lm: f64,
    /// Luminaire maintenance factor `MF` in `(0.0, 1.0]`.
    pub maintenance_factor: f64,
    /// Room utilization factor `UF` in `(0.0, 1.0]`.
    pub utilization_factor: f64,
    /// Maximum permitted luminaire spacing-to-mounting-height ratio (`SHR_max > 0`).
    pub max_spacing_to_height_ratio: f64,
    /// Connected electrical load per luminaire in volt-amperes / watts (`VA`).
    pub rated_load_va: f64,
    /// Lighting final circuit identifier (for example, `"L1-CKT-01"`).
    pub circuit_id: String,
}

impl RoomLightingLayoutSpec {
    /// Validates polygon geometry, mounting heights, lumen-method factors, and spacing ratio.
    pub fn validate(&self) -> Result<f64, ArchError> {
        if self.room_id.trim().is_empty() {
            return Err(ArchError::InvalidDimensions(
                "room_id must not be empty".to_owned(),
            ));
        }
        if self.circuit_id.trim().is_empty() {
            return Err(ArchError::InvalidDimensions(format!(
                "room '{}' circuit_id must not be empty",
                self.room_id
            )));
        }
        let (area_m2, _) = polygon_area_and_perimeter_2d(&self.room_polygon_2d)?;
        if !self.floor_elevation_m.is_finite()
            || !self.ceiling_height_m.is_finite()
            || !self.work_plane_height_m.is_finite()
            || self.work_plane_height_m < 0.0
            || self.ceiling_height_m <= self.work_plane_height_m + GEOM_TOL
        {
            return Err(ArchError::InvalidDimensions(format!(
                "room '{}' ceiling_height_m ({}) must exceed work_plane_height_m ({})",
                self.room_id, self.ceiling_height_m, self.work_plane_height_m
            )));
        }
        if !self.target_illuminance_lux.is_finite()
            || self.target_illuminance_lux <= 0.0
            || !self.luminaire_flux_lm.is_finite()
            || self.luminaire_flux_lm <= 0.0
        {
            return Err(ArchError::InvalidDimensions(format!(
                "room '{}' target_illuminance_lux and luminaire_flux_lm must be finite and > 0",
                self.room_id
            )));
        }
        if !self.maintenance_factor.is_finite()
            || self.maintenance_factor <= 0.0
            || self.maintenance_factor > 1.0
            || !self.utilization_factor.is_finite()
            || self.utilization_factor <= 0.0
            || self.utilization_factor > 1.0
        {
            return Err(ArchError::InvalidDimensions(format!(
                "room '{}' maintenance_factor and utilization_factor must be in (0.0, 1.0]",
                self.room_id
            )));
        }
        if !self.max_spacing_to_height_ratio.is_finite() || self.max_spacing_to_height_ratio <= 0.0
        {
            return Err(ArchError::InvalidDimensions(format!(
                "room '{}' max_spacing_to_height_ratio must be finite and > 0",
                self.room_id
            )));
        }
        if !self.rated_load_va.is_finite() || self.rated_load_va < 0.0 {
            return Err(ArchError::InvalidDimensions(format!(
                "room '{}' rated_load_va must be finite and >= 0",
                self.room_id
            )));
        }
        Ok(area_m2)
    }
}

/// Parametric layout specification for wall-mounted electrical devices skipping hosted openings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WallDeviceLayoutSpec {
    /// Device kind to place along the host wall.
    pub kind: ElectricalDeviceKind,
    /// Mounting centerline height above the host wall base elevation in meters (`m`).
    pub mounting_height_m: f64,
    /// Center-to-center horizontal spacing along the wall in meters (`m`, strictly positive).
    pub spacing_m: f64,
    /// Minimum horizontal inset from both wall ends in meters (`m`, `>= 0.0`).
    pub end_clearance_m: f64,
    /// Minimum horizontal clearance outside every hosted [`OpeningSpec`](crate::OpeningSpec) (`m`).
    pub opening_clearance_m: f64,
    /// Signed offset along the host wall normal (`m`, `0.0` = centerline, `+/- thickness/2` = face).
    pub face_offset_m: f64,
    /// Connected load per device in volt-amperes (`VA`, `>= 0.0`).
    pub rated_load_va: f64,
    /// Final circuit identifier supplying these devices.
    pub circuit_id: String,
}

impl WallDeviceLayoutSpec {
    /// Validates spacing, clearances, mounting height, load, and circuit identifier.
    pub fn validate_for_wall(&self, wall: &WallSpec) -> Result<(), ArchError> {
        if self.circuit_id.trim().is_empty() {
            return Err(ArchError::InvalidDimensions(
                "wall device layout circuit_id must not be empty".to_owned(),
            ));
        }
        if !self.mounting_height_m.is_finite()
            || self.mounting_height_m < 0.0
            || self.mounting_height_m > wall.height_m + GEOM_TOL
        {
            return Err(ArchError::InvalidDimensions(format!(
                "mounting_height_m ({}) must lie within wall '{}' height [0, {}]",
                self.mounting_height_m, wall.id, wall.height_m
            )));
        }
        if !self.spacing_m.is_finite() || self.spacing_m <= 0.0 {
            return Err(ArchError::InvalidDimensions(format!(
                "wall device spacing_m must be finite and > 0 (got {})",
                self.spacing_m
            )));
        }
        if !self.end_clearance_m.is_finite()
            || self.end_clearance_m < 0.0
            || !self.opening_clearance_m.is_finite()
            || self.opening_clearance_m < 0.0
            || !self.face_offset_m.is_finite()
            || !self.rated_load_va.is_finite()
            || self.rated_load_va < 0.0
        {
            return Err(ArchError::InvalidDimensions(
                "wall device clearances, face_offset_m, and rated_load_va must be finite and valid"
                    .to_owned(),
            ));
        }
        Ok(())
    }
}

/// Spatially positioned electrical device ready for PIG persistence and circuit assignment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlacedElectricalDevice {
    /// Deterministic human-readable device tag (for example, `"RM-OFC-01-LUM-01"`).
    pub id: String,
    /// Persistent 22-character buildingSMART IFC GlobalId.
    pub guid: ElementGuid,
    /// Electrical device classification.
    pub kind: ElectricalDeviceKind,
    /// World 3D installation position `[x, y, z]` in meters (`m`).
    pub position_m: [f64; 3],
    /// Plan orientation yaw angle in radians (`rad`).
    pub orientation_rad: f64,
    /// Host room or wall identifier.
    pub host_id: String,
    /// Assigned electrical circuit identifier.
    pub circuit_id: String,
    /// Connected load in volt-amperes (`VA`).
    pub rated_load_va: f64,
}

/// Logical control link binding a lighting switch node to one or more luminaire nodes in a PIG.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwitchGroupLink {
    /// Stable switch-group identifier (for example, `"SWG-OFC-01"`).
    pub id: String,
    /// Persistent 22-character buildingSMART IFC GlobalId.
    pub guid: ElementGuid,
    /// PIG [`NodeId`] of the controlling [`ElectricalDeviceKind::LightSwitch`] node.
    pub switch_node_id: NodeId,
    /// PIG [`NodeId`]s of all controlled [`ElectricalDeviceKind::Luminaire`] nodes.
    pub luminaire_node_ids: Vec<NodeId>,
    /// Governing lighting circuit identifier.
    pub circuit_id: String,
    /// `true` when the switch group supports dimming control.
    pub dimmable: bool,
}

/// Plans a uniform ceiling luminaire grid for a room using the lumen method:
/// `N = ceil((E * A) / (Phi * MF * UF))`, factored into `(nx, ny)` respecting
/// `max_spacing_to_height_ratio` and clamped to `spec.room_polygon_2d`.
pub fn plan_luminaire_grid(
    spec: &RoomLightingLayoutSpec,
) -> Result<Vec<PlacedElectricalDevice>, ArchError> {
    let area_m2 = spec.validate()?;

    let denom = spec.luminaire_flux_lm * spec.maintenance_factor * spec.utilization_factor;
    let required_n = ((spec.target_illuminance_lux * area_m2) / denom)
        .ceil()
        .max(1.0) as usize;

    let (min_x, max_x, min_y, max_y) = polygon_bbox_2d(&spec.room_polygon_2d)?;
    let dx = max_x - min_x;
    let dy = max_y - min_y;
    if dx <= GEOM_TOL || dy <= GEOM_TOL {
        return Err(ArchError::InvalidDimensions(format!(
            "room '{}' bounding box has degenerate extent ({dx}, {dy})",
            spec.room_id
        )));
    }

    let mounting_h = spec.ceiling_height_m - spec.work_plane_height_m;
    let max_spacing = mounting_h * spec.max_spacing_to_height_ratio;
    let min_nx = (dx / max_spacing).ceil().max(1.0) as usize;
    let min_ny = (dy / max_spacing).ceil().max(1.0) as usize;

    let (nx, ny) = factor_uniform_grid(required_n, dx, dy, min_nx, min_ny);
    let step_x = dx / (nx as f64);
    let step_y = dy / (ny as f64);
    let z_ceil = spec.floor_elevation_m + spec.ceiling_height_m;

    let mut devices = Vec::with_capacity(nx * ny);
    let mut seq = 0usize;
    for j in 0..ny {
        let y = min_y + (j as f64 + 0.5) * step_y;
        for i in 0..nx {
            let x = min_x + (i as f64 + 0.5) * step_x;
            if point_in_or_on_polygon_2d([x, y], &spec.room_polygon_2d) {
                seq += 1;
                let id = format!(
                    "{}-{}-{:02}",
                    spec.room_id,
                    ElectricalDeviceKind::Luminaire.code(),
                    seq
                );
                let seed = format!("elec-lum:{}:{}:{}", spec.room_id, i, j);
                devices.push(PlacedElectricalDevice {
                    id,
                    guid: ElementGuid::from_seed(seed.as_bytes()),
                    kind: ElectricalDeviceKind::Luminaire,
                    position_m: [x, y, z_ceil],
                    orientation_rad: 0.0,
                    host_id: spec.room_id.clone(),
                    circuit_id: spec.circuit_id.clone(),
                    rated_load_va: spec.rated_load_va,
                });
            }
        }
    }

    Ok(devices)
}

/// Places wall-mounted electrical devices along `wall` at `spec.spacing_m` while skipping the
/// horizontal span (plus `spec.opening_clearance_m`) of every hosted [`OpeningSpec`](crate::OpeningSpec).
pub fn place_devices_along_wall(
    wall: &WallSpec,
    spec: &WallDeviceLayoutSpec,
) -> Result<Vec<PlacedElectricalDevice>, ArchError> {
    wall.validate()?;
    spec.validate_for_wall(wall)?;

    let wall_len = wall.length_m();
    let s_start = spec.end_clearance_m;
    let s_end = wall_len - spec.end_clearance_m;
    if s_start > s_end + GEOM_TOL {
        return Ok(Vec::new());
    }

    let dx = wall.end[0] - wall.start[0];
    let dy = wall.end[1] - wall.start[1];
    let ux = dx / wall_len;
    let uy = dy / wall_len;
    let nx = -uy;
    let ny = ux;
    let yaw = uy.atan2(ux);
    let z = wall.base_elevation_m + spec.mounting_height_m;

    let mut devices = Vec::new();
    let mut seq = 0usize;
    let mut s = s_start;
    while s <= s_end + GEOM_TOL {
        let blocked = wall.openings.iter().any(|op| {
            let op_s0 = op.offset_along_m - spec.opening_clearance_m;
            let op_s1 = op.offset_along_m + op.width_m + spec.opening_clearance_m;
            s >= op_s0 - GEOM_TOL && s <= op_s1 + GEOM_TOL
        });
        if !blocked {
            seq += 1;
            let id = format!("{}-{}-{:02}", wall.id, spec.kind.code(), seq);
            let seed = format!("elec-wall:{}:{}:{seq}", wall.id, spec.kind.code());
            devices.push(PlacedElectricalDevice {
                id,
                guid: ElementGuid::from_seed(seed.as_bytes()),
                kind: spec.kind,
                position_m: [
                    wall.start[0] + s * ux + spec.face_offset_m * nx,
                    wall.start[1] + s * uy + spec.face_offset_m * ny,
                    z,
                ],
                orientation_rad: yaw,
                host_id: wall.id.clone(),
                circuit_id: spec.circuit_id.clone(),
                rated_load_va: spec.rated_load_va,
            });
        }
        s += spec.spacing_m;
    }

    Ok(devices)
}

/// Converts placed electrical devices into deterministic [`Command::UpsertNode`] commands carrying
/// `NodePayload::CustomJson` payloads and `host_inputs` dependency edges.
pub fn emit_electrical_device_commands(
    devices: &[PlacedElectricalDevice],
    start_node_id: NodeId,
    host_inputs: &[NodeId],
) -> Result<(Vec<Command>, Vec<NodeId>), ArchError> {
    let mut commands = Vec::with_capacity(devices.len());
    let mut node_ids = Vec::with_capacity(devices.len());

    for (idx, device) in devices.iter().enumerate() {
        let raw_id = start_node_id
            .get()
            .checked_add(idx as u64)
            .ok_or_else(|| ArchError::InvalidDimensions("NodeId overflow".to_owned()))?;
        let node_id = NodeId::new(raw_id);
        let value = serde_json::to_value(device)?;
        let node = PigNode {
            id: node_id,
            guid: device.guid.clone(),
            name: device.id.clone(),
            kind: NodeKind::SolidFeature,
            inputs: host_inputs.to_vec(),
            anchors: Vec::new(),
            payload: NodePayload::CustomJson(value),
            content_hash: ContentHash::ZERO,
        };
        commands.push(Command::UpsertNode { node });
        node_ids.push(node_id);
    }

    Ok((commands, node_ids))
}

/// Commits a [`SwitchGroupLink`] into `bus` as a `NodePayload::CustomJson` [`PigNode`] whose
/// `inputs` track both `link.switch_node_id` and every controlled luminaire [`NodeId`].
pub fn link_switch_to_luminaires(
    bus: &mut CommandBus,
    actor: ActorId,
    timestamp_utc_ns: u64,
    link_node_id: NodeId,
    link: &SwitchGroupLink,
) -> Result<CommandRecord, ArchError> {
    if link.id.trim().is_empty() {
        return Err(ArchError::InvalidDimensions(
            "switch group link id must not be empty".to_owned(),
        ));
    }
    if link.circuit_id.trim().is_empty() {
        return Err(ArchError::InvalidDimensions(format!(
            "switch group link '{}' circuit_id must not be empty",
            link.id
        )));
    }
    if link.luminaire_node_ids.is_empty() {
        return Err(ArchError::InvalidDimensions(format!(
            "switch group link '{}' must reference at least one luminaire node",
            link.id
        )));
    }

    if bus.graph().get(link.switch_node_id).is_none() {
        return Err(ArchError::UnresolvedDatum(format!(
            "switch node {} not found in PIG graph",
            link.switch_node_id
        )));
    }

    let mut seen = BTreeSet::new();
    seen.insert(link.switch_node_id);
    let mut inputs = Vec::with_capacity(1 + link.luminaire_node_ids.len());
    inputs.push(link.switch_node_id);

    for &lum_id in &link.luminaire_node_ids {
        if !seen.insert(lum_id) {
            return Err(ArchError::InvalidDimensions(format!(
                "switch group link '{}' contains duplicate or self-referencing node {lum_id}",
                link.id
            )));
        }
        if bus.graph().get(lum_id).is_none() {
            return Err(ArchError::UnresolvedDatum(format!(
                "luminaire node {lum_id} not found in PIG graph"
            )));
        }
        inputs.push(lum_id);
    }

    let value = serde_json::to_value(link)?;
    let node = PigNode {
        id: link_node_id,
        guid: link.guid.clone(),
        name: link.id.clone(),
        kind: NodeKind::Assembly,
        inputs,
        anchors: Vec::new(),
        payload: NodePayload::CustomJson(value),
        content_hash: ContentHash::ZERO,
    };

    let record = bus.apply(actor, timestamp_utc_ns, Command::UpsertNode { node })?;
    Ok(record)
}

fn factor_uniform_grid(
    required_n: usize,
    dx: f64,
    dy: f64,
    min_nx: usize,
    min_ny: usize,
) -> (usize, usize) {
    let aspect = dx / dy;
    let ideal_nx = ((required_n as f64) * aspect).sqrt();
    let base_candidates = [
        min_nx,
        (ideal_nx.floor().max(1.0) as usize).max(min_nx),
        (ideal_nx.round().max(1.0) as usize).max(min_nx),
        (ideal_nx.ceil().max(1.0) as usize).max(min_nx),
    ];

    let mut best = (min_nx, required_n.div_ceil(min_nx).max(min_ny));
    let mut best_excess = best.0.saturating_mul(best.1).saturating_sub(required_n);
    let mut best_ratio_err = spacing_ratio_err(dx, dy, best.0, best.1);

    for nx in base_candidates {
        let ny = required_n.div_ceil(nx).max(min_ny);
        let excess = nx.saturating_mul(ny).saturating_sub(required_n);
        let ratio_err = spacing_ratio_err(dx, dy, nx, ny);
        if excess < best_excess || (excess == best_excess && ratio_err < best_ratio_err - GEOM_TOL)
        {
            best = (nx, ny);
            best_excess = excess;
            best_ratio_err = ratio_err;
        }
    }

    best
}

fn spacing_ratio_err(dx: f64, dy: f64, nx: usize, ny: usize) -> f64 {
    let sx = dx / (nx as f64);
    let sy = dy / (ny as f64);
    (sx / sy - 1.0).abs()
}

fn polygon_bbox_2d(poly: &[[f64; 2]]) -> Result<(f64, f64, f64, f64), ArchError> {
    let first = poly
        .first()
        .ok_or_else(|| ArchError::InvalidDimensions("room polygon must not be empty".to_owned()))?;
    let (mut min_x, mut max_x) = (first[0], first[0]);
    let (mut min_y, mut max_y) = (first[1], first[1]);
    for pt in poly.iter().skip(1) {
        min_x = min_x.min(pt[0]);
        max_x = max_x.max(pt[0]);
        min_y = min_y.min(pt[1]);
        max_y = max_y.max(pt[1]);
    }
    Ok((min_x, max_x, min_y, max_y))
}

fn point_in_or_on_polygon_2d(pt: [f64; 2], poly: &[[f64; 2]]) -> bool {
    let n = poly.len();
    if n < 3 {
        return false;
    }
    let mut inside = false;
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        if point_on_segment_2d(pt, a, b) {
            return true;
        }
        let cond = (a[1] > pt[1]) != (b[1] > pt[1]);
        if cond {
            let x_int = a[0] + (pt[1] - a[1]) * (b[0] - a[0]) / (b[1] - a[1]);
            if pt[0] < x_int {
                inside = !inside;
            }
        }
    }
    inside
}

fn point_on_segment_2d(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> bool {
    let cross = (p[0] - a[0]) * (b[1] - a[1]) - (p[1] - a[1]) * (b[0] - a[0]);
    if cross.abs() > GEOM_TOL {
        return false;
    }
    let min_x = a[0].min(b[0]) - GEOM_TOL;
    let max_x = a[0].max(b[0]) + GEOM_TOL;
    let min_y = a[1].min(b[1]) - GEOM_TOL;
    let max_y = a[1].max(b[1]) + GEOM_TOL;
    p[0] >= min_x && p[0] <= max_x && p[1] >= min_y && p[1] <= max_y
}

#[cfg(test)]
mod tests {
    use aecr_cost::WorkSection;
    use aecr_pig::{ActorId, CommandBus, DatumAnchor, ElementGuid, NodeId, NodePayload};

    use super::{
        ElectricalDeviceKind, RoomLightingLayoutSpec, SwitchGroupLink, WallDeviceLayoutSpec,
        emit_electrical_device_commands, link_switch_to_luminaires, place_devices_along_wall,
        plan_luminaire_grid,
    };
    use crate::error::ArchError;
    use crate::opening::{DoorSwing, OpeningKind, OpeningSpec};
    use crate::wall::{LayerFunction, WallAssembly, WallLayer, WallSpec};

    fn sample_wall_with_openings() -> WallSpec {
        WallSpec {
            id: "W-ELEC-01".to_owned(),
            guid: ElementGuid::from_seed(b"w-elec-01"),
            start: [0.0, 0.0],
            end: [8.0, 0.0],
            base_anchor: DatumAnchor::LevelDatum {
                level_id: NodeId(1),
                elevation_offset_m: 0.0,
            },
            top_anchor: None,
            start_grid: None,
            end_grid: None,
            base_elevation_m: 0.0,
            height_m: 3.0,
            assembly: WallAssembly {
                name: "150mm Partition".to_owned(),
                layers: vec![WallLayer::new("Core", LayerFunction::Core, 0.15, "Drywall")],
            },
            openings: vec![
                OpeningSpec {
                    id: "DR-01".to_owned(),
                    guid: ElementGuid::from_seed(b"elec-dr-01"),
                    host_wall_id: "W-ELEC-01".to_owned(),
                    kind: OpeningKind::Door {
                        swing: DoorSwing::LeftIn,
                        is_main_entrance: false,
                        leaf_clear_width_mm: 900.0,
                    },
                    offset_along_m: 1.5,
                    width_m: 1.0,
                    sill_m: 0.0,
                    head_m: 2.1,
                    frame_depth_m: 0.15,
                    rate_code: "ISO-DOOR-TIMBER".to_owned(),
                    phase: None,
                },
                OpeningSpec {
                    id: "WIN-01".to_owned(),
                    guid: ElementGuid::from_seed(b"elec-win-01"),
                    host_wall_id: "W-ELEC-01".to_owned(),
                    kind: OpeningKind::Window {
                        glazing_ratio: 0.85,
                        openable_vent_ratio: 0.5,
                    },
                    offset_along_m: 4.5,
                    width_m: 1.5,
                    sill_m: 0.9,
                    head_m: 2.1,
                    frame_depth_m: 0.15,
                    rate_code: "ISO-WIN-ALUM".to_owned(),
                    phase: None,
                },
            ],
            work_section: WorkSection::BrickworkAndBlockwork,
            rate_code: "ISO-BRK-115".to_owned(),
            phase: None,
        }
    }

    #[test]
    fn lumen_method_plans_uniform_grid_and_clamps_to_l_shaped_room() -> Result<(), ArchError> {
        // Rectangular 8m x 6m office: A = 48 m2, E = 500 lux, Phi = 3600 lm, MF = 0.8, UF = 0.65.
        // N = ceil((500 * 48) / (3600 * 0.8 * 0.65)) = ceil(12.82) = 13 -> factored grid >= 13.
        let rect_spec = RoomLightingLayoutSpec {
            room_id: "RM-OFC-01".to_owned(),
            room_polygon_2d: vec![[0.0, 0.0], [8.0, 0.0], [8.0, 6.0], [0.0, 6.0]],
            floor_elevation_m: 0.0,
            ceiling_height_m: 2.85,
            work_plane_height_m: 0.85,
            target_illuminance_lux: 500.0,
            luminaire_flux_lm: 3600.0,
            maintenance_factor: 0.8,
            utilization_factor: 0.65,
            max_spacing_to_height_ratio: 1.5,
            rated_load_va: 32.0,
            circuit_id: "L1-LTG-01".to_owned(),
        };

        let luminaires = plan_luminaire_grid(&rect_spec)?;
        assert!(luminaires.len() >= 13);
        for lum in &luminaires {
            assert_eq!(lum.kind, ElectricalDeviceKind::Luminaire);
            assert!((lum.position_m[2] - 2.85).abs() < 1e-12);
            assert!(lum.position_m[0] > 0.0 && lum.position_m[0] < 8.0);
            assert!(lum.position_m[1] > 0.0 && lum.position_m[1] < 6.0);
        }

        // L-shaped room missing the [4..8, 3..6] quadrant: no luminaire may fall in the cutout.
        let mut l_spec = rect_spec;
        l_spec.room_id = "RM-LSHAPE".to_owned();
        l_spec.room_polygon_2d = vec![
            [0.0, 0.0],
            [8.0, 0.0],
            [8.0, 3.0],
            [4.0, 3.0],
            [4.0, 6.0],
            [0.0, 6.0],
        ];
        let l_lums = plan_luminaire_grid(&l_spec)?;
        assert!(!l_lums.is_empty());
        for lum in &l_lums {
            let in_cutout = lum.position_m[0] > 4.0 + 1e-6 && lum.position_m[1] > 3.0 + 1e-6;
            assert!(!in_cutout);
        }
        Ok(())
    }

    #[test]
    fn places_wall_devices_skipping_hosted_openings() -> Result<(), ArchError> {
        let wall = sample_wall_with_openings();
        let spec = WallDeviceLayoutSpec {
            kind: ElectricalDeviceKind::SocketOutlet,
            mounting_height_m: 0.30,
            spacing_m: 1.0,
            end_clearance_m: 0.5,
            opening_clearance_m: 0.2,
            face_offset_m: 0.075,
            rated_load_va: 250.0,
            circuit_id: "L1-PWR-01".to_owned(),
        };

        let sockets = place_devices_along_wall(&wall, &spec)?;
        assert!(!sockets.is_empty());
        for sock in &sockets {
            let x = sock.position_m[0];
            assert!((sock.position_m[1] - 0.075).abs() < 1e-12);
            assert!((sock.position_m[2] - 0.30).abs() < 1e-12);
            // Must skip door [1.3, 2.7] and window [4.3, 6.2].
            assert!(x < 1.3 || x > 2.7);
            assert!(x < 4.3 || x > 6.2);
        }
        Ok(())
    }

    #[test]
    fn emits_pig_commands_and_links_switch_to_luminaires_with_dependencies() -> Result<(), ArchError>
    {
        let room_spec = RoomLightingLayoutSpec {
            room_id: "RM-01".to_owned(),
            room_polygon_2d: vec![[0.0, 0.0], [4.0, 0.0], [4.0, 4.0], [0.0, 4.0]],
            floor_elevation_m: 0.0,
            ceiling_height_m: 2.85,
            work_plane_height_m: 0.85,
            target_illuminance_lux: 300.0,
            luminaire_flux_lm: 2400.0,
            maintenance_factor: 0.8,
            utilization_factor: 0.65,
            max_spacing_to_height_ratio: 1.5,
            rated_load_va: 24.0,
            circuit_id: "L1-LTG-01".to_owned(),
        };
        let luminaires = plan_luminaire_grid(&room_spec)?;

        let wall = sample_wall_with_openings();
        let switch_spec = WallDeviceLayoutSpec {
            kind: ElectricalDeviceKind::LightSwitch,
            mounting_height_m: 1.20,
            spacing_m: 6.0,
            end_clearance_m: 0.5,
            opening_clearance_m: 0.15,
            face_offset_m: 0.075,
            rated_load_va: 0.0,
            circuit_id: "L1-LTG-01".to_owned(),
        };
        let switches = place_devices_along_wall(&wall, &switch_spec)?;
        let first_switch = switches.first().cloned().ok_or_else(|| {
            ArchError::InvalidDimensions("expected at least one switch".to_owned())
        })?;

        let mut bus = CommandBus::new();
        let actor = ActorId::new("elec-layout-test");

        let (lum_cmds, lum_ids) =
            emit_electrical_device_commands(&luminaires, NodeId::new(100), &[])?;
        bus.apply_batch(actor.clone(), 1, lum_cmds)?;

        let (sw_cmds, sw_ids) = emit_electrical_device_commands(
            std::slice::from_ref(&first_switch),
            NodeId::new(200),
            &[],
        )?;
        bus.apply_batch(actor.clone(), 2, sw_cmds)?;
        let switch_node_id = sw_ids[0];

        let link = SwitchGroupLink {
            id: "SWG-RM01".to_owned(),
            guid: ElementGuid::from_seed(b"swg-rm01"),
            switch_node_id,
            luminaire_node_ids: lum_ids.clone(),
            circuit_id: "L1-LTG-01".to_owned(),
            dimmable: true,
        };
        let link_node_id = NodeId::new(300);
        let record = link_switch_to_luminaires(&mut bus, actor.clone(), 3, link_node_id, &link)?;
        assert!(record.affected_nodes.contains(&link_node_id));

        let mut updated_switch = first_switch;
        updated_switch.rated_load_va = 5.0;
        let update_rec = bus.apply(
            actor,
            4,
            aecr_pig::Command::SetPayload {
                id: switch_node_id,
                payload: NodePayload::CustomJson(serde_json::to_value(&updated_switch)?),
            },
        )?;
        assert!(update_rec.affected_nodes.contains(&link_node_id));

        let stored = bus
            .graph()
            .get(link_node_id)
            .ok_or_else(|| ArchError::UnresolvedDatum("missing link node".to_owned()))?;
        assert_eq!(stored.inputs.len(), 1 + lum_ids.len());
        assert_eq!(stored.inputs[0], switch_node_id);
        let NodePayload::CustomJson(ref val) = stored.payload else {
            return Err(ArchError::InvalidDimensions(
                "expected CustomJson payload on switch group link node".to_owned(),
            ));
        };
        let decoded: SwitchGroupLink = serde_json::from_value(val.clone())?;
        assert_eq!(decoded, link);
        Ok(())
    }
}
