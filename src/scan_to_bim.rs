//! Scan-to-BIM proposal bridge converting RANSAC point-cloud primitives into deterministic
//! [`aecr_pig::Command`] batches ready for [`aecr_pig::CommandBus`] or Spatial Diff staging.

use aecr_arch::{ArchError, LayerFunction, SlabSpec, WallAssembly, WallLayer, WallSpec};
use aecr_civil::ransac::{ExtractedCylinder, ExtractedPlane, ScanToBimExtraction};
use aecr_cost::WorkSection;
use aecr_pig::{
    Command, ContentHash, DatumAnchor, ElementGuid, NodeId, NodeKind, NodePayload, PigError,
    PigNode,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Errors returned while converting a [`ScanToBimExtraction`] into a PIG proposal batch.
#[derive(Debug, Error)]
pub enum ScanToBimError {
    /// Invalid bridge configuration parameter.
    #[error("invalid scan-to-BIM config: {0}")]
    InvalidConfig(String),
    /// Architectural wall or slab specification validation failed.
    #[error("architectural spec error: {0}")]
    Arch(#[from] ArchError),
    /// Underlying Parametric Intent Graph validation error.
    #[error("PIG graph error: {0}")]
    Pig(#[from] PigError),
}

/// Configuration controlling geometric classification and default element specs for Scan-to-BIM.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScanToBimConfig {
    /// Starting [`NodeId`] allocated sequentially for emitted proposal nodes (`>= 1`).
    pub start_node_id: u64,
    /// Existing storey level node to anchor walls and slabs to, or `None` to emit a new datum level.
    pub host_level_id: Option<NodeId>,
    /// Elevation in meters for the auto-created datum level when `host_level_id` is `None`.
    pub default_level_elevation_m: f64,
    /// Minimum `|normal.z|` required to classify an extracted plane as a horizontal slab.
    pub horizontal_cos_threshold: f64,
    /// Maximum `|normal.z|` allowed to classify an extracted plane as a vertical wall.
    pub vertical_sin_threshold: f64,
    /// Minimum `|axis_dir.z|` required to classify an extracted cylinder as a vertical column.
    pub cylinder_vertical_cos_threshold: f64,
    /// Default total wall assembly thickness in meters.
    pub default_wall_thickness_m: f64,
    /// Minimum slab thickness in meters when an extracted horizontal plane is thinner.
    pub default_slab_thickness_m: f64,
    /// Minimum centerline length in meters for an extracted vertical wall.
    pub min_wall_length_m: f64,
    /// Minimum vertical height in meters for an extracted vertical wall.
    pub min_wall_height_m: f64,
    /// Minimum X and Y span in meters for an extracted horizontal slab.
    pub min_slab_span_m: f64,
    /// Minimum radius in meters for an extracted cylinder primitive.
    pub min_cylinder_radius_m: f64,
    /// Minimum length/height in meters for an extracted cylinder primitive.
    pub min_cylinder_length_m: f64,
    /// Minimum RANSAC inlier count required to accept an extracted primitive.
    pub min_inlier_count: usize,
}

impl Default for ScanToBimConfig {
    fn default() -> Self {
        Self {
            start_node_id: 1,
            host_level_id: None,
            default_level_elevation_m: 0.0,
            horizontal_cos_threshold: 0.90,
            vertical_sin_threshold: 0.25,
            cylinder_vertical_cos_threshold: 0.85,
            default_wall_thickness_m: 0.20,
            default_slab_thickness_m: 0.20,
            min_wall_length_m: 0.20,
            min_wall_height_m: 0.50,
            min_slab_span_m: 0.25,
            min_cylinder_radius_m: 0.01,
            min_cylinder_length_m: 0.10,
            min_inlier_count: 1,
        }
    }
}

impl ScanToBimConfig {
    /// Validates that all numeric thresholds and default dimensions are finite and in range.
    pub fn validate(&self) -> Result<(), ScanToBimError> {
        if self.start_node_id == 0 {
            return Err(ScanToBimError::InvalidConfig(
                "start_node_id must be >= 1".to_owned(),
            ));
        }
        if !self.default_level_elevation_m.is_finite() {
            return Err(ScanToBimError::InvalidConfig(
                "default_level_elevation_m must be finite".to_owned(),
            ));
        }
        for (name, val) in [
            ("horizontal_cos_threshold", self.horizontal_cos_threshold),
            ("vertical_sin_threshold", self.vertical_sin_threshold),
            (
                "cylinder_vertical_cos_threshold",
                self.cylinder_vertical_cos_threshold,
            ),
        ] {
            if !val.is_finite() || !(0.0..=1.0).contains(&val) {
                return Err(ScanToBimError::InvalidConfig(format!(
                    "{name} must be finite in [0.0, 1.0], got {val}"
                )));
            }
        }
        if self.vertical_sin_threshold >= self.horizontal_cos_threshold {
            return Err(ScanToBimError::InvalidConfig(
                "vertical_sin_threshold must be strictly less than horizontal_cos_threshold"
                    .to_owned(),
            ));
        }
        for (name, val) in [
            ("default_wall_thickness_m", self.default_wall_thickness_m),
            ("default_slab_thickness_m", self.default_slab_thickness_m),
            ("min_wall_length_m", self.min_wall_length_m),
            ("min_slab_span_m", self.min_slab_span_m),
            ("min_cylinder_radius_m", self.min_cylinder_radius_m),
            ("min_cylinder_length_m", self.min_cylinder_length_m),
        ] {
            if !val.is_finite() || val <= 0.0 {
                return Err(ScanToBimError::InvalidConfig(format!(
                    "{name} must be finite and > 0, got {val}"
                )));
            }
        }
        Ok(())
    }
}

/// Summary counts produced by [`extraction_to_proposal_batch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ScanToBimSummary {
    /// Number of datum `Level` nodes auto-created (0 or 1).
    pub levels_created: usize,
    /// Number of vertical [`WallSpec`] elements emitted.
    pub walls: usize,
    /// Number of horizontal [`SlabSpec`] elements emitted.
    pub slabs: usize,
    /// Number of vertical column [`NodePayload::CylinderSolid`] elements emitted.
    pub columns: usize,
    /// Number of horizontal or inclined pipe [`NodePayload::CylinderSolid`] elements emitted.
    pub pipes: usize,
    /// Number of extracted planes skipped due to slope, degeneracy, or size thresholds.
    pub skipped_planes: usize,
    /// Number of extracted cylinders skipped due to degeneracy or size thresholds.
    pub skipped_cylinders: usize,
}

/// Deterministic PIG [`Command`] proposal batch and classification summary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScanToBimProposal {
    /// Ordered transactional commands ready for `CommandBus::apply_batch` or Spatial Diff staging.
    pub commands: Vec<Command>,
    /// Element classification and skip counts.
    pub summary: ScanToBimSummary,
}

/// Converts a [`ScanToBimExtraction`] into a deterministic [`ScanToBimProposal`] command batch.
///
/// Vertical planes become parametric [`WallSpec`] nodes, horizontal planes become [`SlabSpec`]
/// nodes, vertical cylinders become column [`NodePayload::CylinderSolid`] nodes, and horizontal
/// or inclined cylinders become pipe [`NodePayload::CylinderSolid`] nodes.
pub fn extraction_to_proposal_batch(
    extraction: &ScanToBimExtraction,
    config: &ScanToBimConfig,
) -> Result<ScanToBimProposal, ScanToBimError> {
    config.validate()?;

    let mut next_id = config.start_node_id;
    let mut commands = Vec::new();
    let mut summary = ScanToBimSummary::default();

    let mut host_level_id = config.host_level_id;
    let mut ensure_level = |commands: &mut Vec<Command>,
                            summary: &mut ScanToBimSummary,
                            next_id: &mut u64|
     -> NodeId {
        if let Some(id) = host_level_id {
            return id;
        }
        let level_id = alloc_node_id(next_id);
        let guid = ElementGuid::from_seed(
            format!("scan-to-bim:level:{:.3}", config.default_level_elevation_m).as_bytes(),
        );
        commands.push(Command::UpsertNode {
            node: PigNode {
                id: level_id,
                guid,
                name: "Scan Datum".to_owned(),
                kind: NodeKind::Datum,
                inputs: Vec::new(),
                anchors: Vec::new(),
                payload: NodePayload::Level {
                    elevation_m: config.default_level_elevation_m,
                    name: "Scan Datum".to_owned(),
                },
                content_hash: ContentHash::ZERO,
            },
        });
        summary.levels_created += 1;
        host_level_id = Some(level_id);
        level_id
    };

    for (idx, plane) in extraction.planes.iter().enumerate() {
        let Some(unit_normal) = validate_plane_and_normal(plane, config.min_inlier_count) else {
            summary.skipped_planes += 1;
            continue;
        };
        let abs_nz = unit_normal[2].abs();

        if abs_nz >= config.horizontal_cos_threshold {
            let dx = plane.aabb_max_m[0] - plane.aabb_min_m[0];
            let dy = plane.aabb_max_m[1] - plane.aabb_min_m[1];
            if dx < config.min_slab_span_m || dy < config.min_slab_span_m {
                summary.skipped_planes += 1;
                continue;
            }
            let level_id = ensure_level(&mut commands, &mut summary, &mut next_id);
            let node_id = alloc_node_id(&mut next_id);
            let slab = build_slab_spec(plane, idx, level_id, config);
            let node = slab.to_pig_node(node_id, vec![level_id])?;
            commands.push(Command::UpsertNode { node });
            summary.slabs += 1;
        } else if abs_nz <= config.vertical_sin_threshold {
            let Some((start, end, base_z, length_m)) =
                vertical_wall_geometry(plane, unit_normal, config)
            else {
                summary.skipped_planes += 1;
                continue;
            };
            let level_id = ensure_level(&mut commands, &mut summary, &mut next_id);
            let node_id = alloc_node_id(&mut next_id);
            let wall = build_wall_spec(start, end, base_z, length_m, idx, level_id, config);
            let node = wall.to_pig_node(node_id, vec![level_id])?;
            commands.push(Command::UpsertNode { node });
            summary.walls += 1;
        } else {
            summary.skipped_planes += 1;
        }
    }

    for (idx, cyl) in extraction.cylinders.iter().enumerate() {
        let Some(unit_dir) = validate_cylinder_and_dir(cyl, config) else {
            summary.skipped_cylinders += 1;
            continue;
        };
        let level_id = ensure_level(&mut commands, &mut summary, &mut next_id);
        let node_id = alloc_node_id(&mut next_id);
        let is_column = unit_dir[2].abs() >= config.cylinder_vertical_cos_threshold;
        let (prefix, tag) = if is_column {
            summary.columns += 1;
            ("SCAN-COL", "column")
        } else {
            summary.pipes += 1;
            ("SCAN-PIPE", "pipe")
        };
        let name = format!("{prefix}-{:04}", idx + 1);
        let guid = ElementGuid::from_seed(
            format!(
                "scan-to-bim:{tag}:{idx}:{:.3}:{:.3}:{:.3}:{:.3}",
                cyl.axis_origin_m[0], cyl.axis_origin_m[1], cyl.axis_origin_m[2], cyl.radius_m
            )
            .as_bytes(),
        );
        let node = PigNode {
            id: node_id,
            guid,
            name,
            kind: NodeKind::SolidFeature,
            inputs: vec![level_id],
            anchors: vec![DatumAnchor::LevelDatum {
                level_id,
                elevation_offset_m: cyl.axis_origin_m[2] - config.default_level_elevation_m,
            }],
            payload: NodePayload::CylinderSolid {
                origin: cyl.axis_origin_m,
                axis: unit_dir,
                radius: cyl.radius_m,
                height: cyl.length_m,
            },
            content_hash: ContentHash::ZERO,
        };
        commands.push(Command::UpsertNode { node });
    }

    Ok(ScanToBimProposal { commands, summary })
}

fn alloc_node_id(next_id: &mut u64) -> NodeId {
    let id = NodeId(*next_id);
    *next_id = next_id.saturating_add(1);
    id
}

fn validate_plane_and_normal(plane: &ExtractedPlane, min_inliers: usize) -> Option<[f64; 3]> {
    if plane.inlier_count < min_inliers
        || !plane.offset_m.is_finite()
        || !plane.rms_error_m.is_finite()
    {
        return None;
    }
    if !plane.normal.iter().all(|v| v.is_finite())
        || !plane.aabb_min_m.iter().all(|v| v.is_finite())
        || !plane.aabb_max_m.iter().all(|v| v.is_finite())
    {
        return None;
    }
    for axis in 0..3 {
        if plane.aabb_max_m[axis] < plane.aabb_min_m[axis] {
            return None;
        }
    }
    let len = (plane.normal[0] * plane.normal[0]
        + plane.normal[1] * plane.normal[1]
        + plane.normal[2] * plane.normal[2])
        .sqrt();
    if !len.is_finite() || len <= 1e-12 {
        return None;
    }
    Some([
        plane.normal[0] / len,
        plane.normal[1] / len,
        plane.normal[2] / len,
    ])
}

fn vertical_wall_geometry(
    plane: &ExtractedPlane,
    unit_normal: [f64; 3],
    config: &ScanToBimConfig,
) -> Option<([f64; 2], [f64; 2], f64, f64)> {
    let h_len = unit_normal[0].hypot(unit_normal[1]);
    if !h_len.is_finite() || h_len <= 1e-12 {
        return None;
    }
    let hx = unit_normal[0] / h_len;
    let hy = unit_normal[1] / h_len;
    // Horizontal tangent perpendicular to wall normal.
    let tx = -hy;
    let ty = hx;

    let dx = plane.aabb_max_m[0] - plane.aabb_min_m[0];
    let dy = plane.aabb_max_m[1] - plane.aabb_min_m[1];
    let half_len = 0.5 * (dx * tx.abs() + dy * ty.abs());
    let wall_len = 2.0 * half_len;
    if !wall_len.is_finite() || wall_len < config.min_wall_length_m {
        return None;
    }

    let base_z = plane.aabb_min_m[2];
    let height_m = plane.aabb_max_m[2] - plane.aabb_min_m[2];
    if !height_m.is_finite() || height_m < config.min_wall_height_m {
        return None;
    }

    let cx = 0.5 * (plane.aabb_min_m[0] + plane.aabb_max_m[0]);
    let cy = 0.5 * (plane.aabb_min_m[1] + plane.aabb_max_m[1]);
    let start = [cx - half_len * tx, cy - half_len * ty];
    let end = [cx + half_len * tx, cy + half_len * ty];
    Some((start, end, base_z, height_m))
}

fn build_wall_spec(
    start: [f64; 2],
    end: [f64; 2],
    base_elevation_m: f64,
    height_m: f64,
    idx: usize,
    level_id: NodeId,
    config: &ScanToBimConfig,
) -> WallSpec {
    let guid = ElementGuid::from_seed(
        format!(
            "scan-to-bim:wall:{idx}:{:.3}:{:.3}:{:.3}:{:.3}:{:.3}",
            start[0], start[1], end[0], end[1], base_elevation_m
        )
        .as_bytes(),
    );
    WallSpec {
        id: format!("SCAN-WALL-{:04}", idx + 1),
        guid,
        start,
        end,
        base_anchor: DatumAnchor::LevelDatum {
            level_id,
            elevation_offset_m: base_elevation_m - config.default_level_elevation_m,
        },
        top_anchor: None,
        start_grid: None,
        end_grid: None,
        base_elevation_m,
        height_m,
        assembly: WallAssembly {
            name: "Scan-to-BIM Wall".to_owned(),
            layers: vec![WallLayer::new(
                "Scanned Core",
                LayerFunction::Core,
                config.default_wall_thickness_m,
                "Concrete",
            )],
        },
        openings: Vec::new(),
        work_section: WorkSection::ConcreteWork,
        rate_code: "ISO-CONC-C30".to_owned(),
        phase: None,
    }
}

fn build_slab_spec(
    plane: &ExtractedPlane,
    idx: usize,
    level_id: NodeId,
    config: &ScanToBimConfig,
) -> SlabSpec {
    let min_x = plane.aabb_min_m[0];
    let max_x = plane.aabb_max_m[0];
    let min_y = plane.aabb_min_m[1];
    let max_y = plane.aabb_max_m[1];
    let elevation_m = plane.aabb_max_m[2];
    let thickness_m =
        (plane.aabb_max_m[2] - plane.aabb_min_m[2]).max(config.default_slab_thickness_m);
    let guid = ElementGuid::from_seed(
        format!(
            "scan-to-bim:slab:{idx}:{min_x:.3}:{min_y:.3}:{max_x:.3}:{max_y:.3}:{elevation_m:.3}"
        )
        .as_bytes(),
    );
    SlabSpec {
        id: format!("SCAN-SLAB-{:04}", idx + 1),
        guid,
        level_anchor: DatumAnchor::LevelDatum {
            level_id,
            elevation_offset_m: elevation_m - config.default_level_elevation_m,
        },
        elevation_m,
        thickness_m,
        boundary_2d: vec![
            [min_x, min_y],
            [max_x, min_y],
            [max_x, max_y],
            [min_x, max_y],
        ],
        voids: Vec::new(),
        is_structural: true,
        rate_code: "ISO-CONC-C25".to_owned(),
        formwork_rate_code: None,
        skylights: Vec::new(),
    }
}

fn validate_cylinder_and_dir(
    cyl: &ExtractedCylinder,
    config: &ScanToBimConfig,
) -> Option<[f64; 3]> {
    if cyl.inlier_count < config.min_inlier_count || !cyl.rms_error_m.is_finite() {
        return None;
    }
    if !cyl.axis_origin_m.iter().all(|v| v.is_finite())
        || !cyl.axis_dir.iter().all(|v| v.is_finite())
    {
        return None;
    }
    if !cyl.radius_m.is_finite()
        || cyl.radius_m < config.min_cylinder_radius_m
        || !cyl.length_m.is_finite()
        || cyl.length_m < config.min_cylinder_length_m
    {
        return None;
    }
    let len = (cyl.axis_dir[0] * cyl.axis_dir[0]
        + cyl.axis_dir[1] * cyl.axis_dir[1]
        + cyl.axis_dir[2] * cyl.axis_dir[2])
        .sqrt();
    if !len.is_finite() || len <= 1e-12 {
        return None;
    }
    Some([
        cyl.axis_dir[0] / len,
        cyl.axis_dir[1] / len,
        cyl.axis_dir[2] / len,
    ])
}

#[cfg(test)]
mod tests {
    use aecr_civil::ransac::{ExtractedCylinder, ExtractedPlane, ScanToBimExtraction};
    use aecr_pig::{ActorId, CommandBus, NodePayload};

    use super::{ScanToBimConfig, ScanToBimError, extraction_to_proposal_batch};

    #[test]
    fn synthetic_extraction_builds_valid_pig_graph_via_command_bus() -> Result<(), ScanToBimError> {
        let extraction = ScanToBimExtraction {
            tiles_processed: 1,
            planes: vec![
                // Vertical wall along X (normal along +Y)
                ExtractedPlane {
                    normal: [0.0, 1.0, 0.0],
                    offset_m: -3.0,
                    centroid_m: [3.0, 3.0, 1.6],
                    aabb_min_m: [0.0, 2.9, 0.0],
                    aabb_max_m: [6.0, 3.1, 3.2],
                    inlier_count: 640,
                    rms_error_m: 0.004,
                },
                // Horizontal floor slab (normal along +Z)
                ExtractedPlane {
                    normal: [0.0, 0.0, 1.0],
                    offset_m: -3.2,
                    centroid_m: [3.0, 2.5, 3.1],
                    aabb_min_m: [0.0, 0.0, 3.0],
                    aabb_max_m: [6.0, 5.0, 3.2],
                    inlier_count: 920,
                    rms_error_m: 0.003,
                },
                // Sloped roof-like plane (45 deg) should be skipped
                ExtractedPlane {
                    normal: [
                        0.0,
                        std::f64::consts::FRAC_1_SQRT_2,
                        std::f64::consts::FRAC_1_SQRT_2,
                    ],
                    offset_m: -2.0,
                    centroid_m: [3.0, 2.0, 4.1],
                    aabb_min_m: [0.0, 0.0, 3.2],
                    aabb_max_m: [6.0, 4.0, 5.0],
                    inlier_count: 200,
                    rms_error_m: 0.008,
                },
            ],
            cylinders: vec![
                // Vertical structural column
                ExtractedCylinder {
                    axis_origin_m: [1.5, 1.5, 0.0],
                    axis_dir: [0.0, 0.0, 1.0],
                    radius_m: 0.25,
                    length_m: 3.2,
                    inlier_count: 310,
                    rms_error_m: 0.002,
                },
                // Horizontal MEP pipe
                ExtractedCylinder {
                    axis_origin_m: [0.0, 2.2, 2.6],
                    axis_dir: [1.0, 0.0, 0.0],
                    radius_m: 0.075,
                    length_m: 5.5,
                    inlier_count: 280,
                    rms_error_m: 0.002,
                },
            ],
        };

        let cfg = ScanToBimConfig::default();
        let proposal_a = extraction_to_proposal_batch(&extraction, &cfg)?;
        let proposal_b = extraction_to_proposal_batch(&extraction, &cfg)?;
        assert_eq!(proposal_a, proposal_b);

        assert_eq!(proposal_a.summary.levels_created, 1);
        assert_eq!(proposal_a.summary.walls, 1);
        assert_eq!(proposal_a.summary.slabs, 1);
        assert_eq!(proposal_a.summary.columns, 1);
        assert_eq!(proposal_a.summary.pipes, 1);
        assert_eq!(proposal_a.summary.skipped_planes, 1);
        assert_eq!(proposal_a.summary.skipped_cylinders, 0);
        assert_eq!(proposal_a.commands.len(), 5);

        let mut bus = CommandBus::new();
        let _record = bus.apply_batch(
            ActorId::new("scan-to-bim"),
            1_700_000_000,
            proposal_a.commands,
        )?;
        assert_eq!(bus.graph().nodes().len(), 5);

        let mut has_wall = false;
        let mut has_slab = false;
        let mut cylinder_count = 0usize;
        for node in bus.graph().nodes().values() {
            if node.name.starts_with("SCAN-WALL-") {
                has_wall = true;
            } else if node.name.starts_with("SCAN-SLAB-") {
                has_slab = true;
            } else if matches!(node.payload, NodePayload::CylinderSolid { .. }) {
                cylinder_count += 1;
            }
        }
        assert!(has_wall);
        assert!(has_slab);
        assert_eq!(cylinder_count, 2);

        let _undone = bus.undo()?;
        assert!(bus.graph().nodes().is_empty());
        Ok(())
    }
}
