//! Multi-step deterministic BIM workflows: atomic `$var`/`@alias.id`/`$last` batching,
//! generic `place_family` with host validation, `matlr` lookup, `aecr-civil::sewerage`
//! analysis, BOQ CSV export, and symlink-safe workspace discovery.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use aecr_civil::{
    CivilSewerageSummary, Manhole, ManholeInflow, PumpingStationReport, PumpingStationSpec,
    SewerCodePreset, SewerNetwork, SewerNetworkReport, SewerPipe, SewerPipeMaterial,
    analyze_pumping_station,
};
use aecr_cost::{compute_material_takeoff, format_minor_units};
use aecr_pig::{
    Command, NodeId, NodeKind, NodePayload, PigNode, aec_material_registry, material_pbr_rgba,
    resolve_aec_material,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::engine::{BimSessionEngine, make_node};
use crate::error::AecrAxpError;

/// Maximum number of files returned by `list_workspace_files_in_root`.
pub const MAX_WORKSPACE_FILES: usize = 500;

/// Supported AEC/BIM family categories for [`place_family`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FamilyKind {
    /// Architectural or structural wall solid.
    Wall,
    /// Hosted door opening (requires a valid wall/solid host).
    Door,
    /// Hosted window opening (requires a valid wall/solid host).
    Window,
    /// Vertical structural column.
    Column,
    /// Horizontal structural beam.
    Beam,
    /// Floor or roof slab.
    Slab,
    /// Mechanical, electrical, or plumbing equipment fixture.
    MepEquipment,
}

impl FamilyKind {
    /// Parses a family category string (case-insensitive).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "wall" => Some(Self::Wall),
            "door" => Some(Self::Door),
            "window" => Some(Self::Window),
            "column" => Some(Self::Column),
            "beam" => Some(Self::Beam),
            "slab" | "floor" | "roof" => Some(Self::Slab),
            "mep" | "mep_equipment" | "equipment" | "fixture" => Some(Self::MepEquipment),
            _ => None,
        }
    }

    /// Returns `true` when placing this family requires a valid host solid node.
    #[must_use]
    pub const fn requires_host(self) -> bool {
        matches!(self, Self::Door | Self::Window)
    }

    /// Returns the default `[dx, dy, dz]` dimensions in meters for this family kind.
    #[must_use]
    pub const fn default_size_m(self) -> [f64; 3] {
        match self {
            Self::Wall => [4.0, 0.25, 3.2],
            Self::Door => [0.95, 0.25, 2.1],
            Self::Window => [1.5, 0.25, 1.2],
            Self::Column => [0.4, 0.4, 3.6],
            Self::Beam => [6.0, 0.3, 0.5],
            Self::Slab => [6.0, 6.0, 0.25],
            Self::MepEquipment => [0.9, 0.6, 1.1],
        }
    }

    /// Returns the PIG [`NodeKind`] corresponding to this family.
    #[must_use]
    pub const fn node_kind(self) -> NodeKind {
        match self {
            Self::Door | Self::Window => NodeKind::Opening,
            Self::Wall | Self::Column | Self::Beam | Self::Slab | Self::MepEquipment => {
                NodeKind::SolidFeature
            }
        }
    }
}

/// Request payload for placing a single BIM family element.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaceFamilyRequest {
    /// Family category (`wall`, `door`, `window`, `column`, `beam`, `slab`, `mep_equipment`).
    pub family: FamilyKind,
    /// Human-readable element name.
    pub name: String,
    /// Placement origin `[x, y, z]` in meters.
    pub origin_m: [f64; 3],
    /// Optional explicit dimensions `[dx, dy, dz]` in meters (defaults per family).
    pub size_m: Option<[f64; 3]>,
    /// Required for `door` and `window`: existing host wall/solid node ID.
    pub host_id: Option<u64>,
    /// Optional level datum node ID.
    pub level_id: Option<u64>,
    /// When `true`, validates and previews without mutating live state.
    #[serde(default)]
    pub dry_run: bool,
}

/// Outcome returned by [`place_family`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaceFamilyOutcome {
    /// Whether this invocation was a dry-run preview.
    pub dry_run: bool,
    /// Assigned node identifier.
    pub node_id: u64,
    /// Family category placed.
    pub family: FamilyKind,
    /// Element display name.
    pub name: String,
    /// Host node ID when hosted.
    pub host_id: Option<u64>,
    /// Authoritative engine revision after commit (or current revision on dry-run).
    pub revision: u64,
    /// Canonical revision tag.
    pub revision_tag: String,
}

/// Reference to a node identifier inside a [`BatchMutateRequest`]: either a concrete
/// numeric node ID or an intra-batch variable (`"$wall_1"`, `"@wall_1.id"`, or `"$last"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum NodeRef {
    /// Concrete PIG node ID.
    Id(u64),
    /// Intra-batch variable reference (`"$var"`, `"@alias.id"`, or `"$last"`).
    Ref(String),
}

/// Single operation inside an atomic [`BatchMutateRequest`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum BatchOperation {
    /// Place a family element and optionally bind its resulting node ID to `alias`.
    PlaceFamily {
        /// Optional alias (referenced later as `"$alias"` or `"@alias.id"`).
        #[serde(default)]
        alias: Option<String>,
        /// Family category.
        family: FamilyKind,
        /// Element display name.
        name: String,
        /// Placement origin `[x, y, z]` in meters.
        origin_m: [f64; 3],
        /// Optional dimensions `[dx, dy, dz]` in meters.
        #[serde(default)]
        size_m: Option<[f64; 3]>,
        /// Optional host node reference (required for doors/windows).
        #[serde(default)]
        host_id: Option<NodeRef>,
        /// Optional level datum node reference.
        #[serde(default)]
        level_id: Option<NodeRef>,
    },
    /// Resize an existing or intra-batch `BoxSolid` element.
    ResizeMember {
        /// Target node reference.
        node_id: NodeRef,
        /// New width (`dx`) in meters.
        width_m: f64,
        /// New depth (`dy`) in meters.
        depth_m: f64,
        /// Optional new height (`dz`) in meters.
        #[serde(default)]
        height_m: Option<f64>,
    },
    /// Translate an existing or intra-batch `BoxSolid` element by `[dx, dy, dz]` meters.
    MoveNode {
        /// Target node reference.
        node_id: NodeRef,
        /// Translation offset `[dx, dy, dz]` in meters.
        delta_m: [f64; 3],
    },
    /// Remove an existing or intra-batch node.
    RemoveNode {
        /// Target node reference.
        node_id: NodeRef,
    },
}

/// Atomic multi-step mutation request executed in a single undo frame.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatchMutateRequest {
    /// Human-readable label for the single undo frame.
    pub label: String,
    /// Ordered operations executed atomically.
    pub operations: Vec<BatchOperation>,
    /// Optional optimistic revision check.
    #[serde(default)]
    pub expected_revision: Option<u64>,
    /// When `true`, resolves and validates all operations without mutating live state.
    #[serde(default)]
    pub dry_run: bool,
}

/// Outcome returned by [`batch_mutate`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchMutateOutcome {
    /// Whether this invocation was a dry-run preview.
    pub dry_run: bool,
    /// Human-readable batch label.
    pub label: String,
    /// Number of operations resolved and applied.
    pub operation_count: usize,
    /// Map of user-supplied aliases to resolved PIG node IDs.
    pub aliases: BTreeMap<String, u64>,
    /// Ordered list of node IDs touched by the batch.
    pub affected_nodes: Vec<u64>,
    /// Authoritative revision after commit (or current revision on dry-run).
    pub revision: u64,
    /// Canonical revision tag.
    pub revision_tag: String,
}

fn resolve_node_ref(
    node_ref: &NodeRef,
    aliases: &BTreeMap<String, u64>,
    last_id: Option<u64>,
    field: &str,
) -> Result<u64, AecrAxpError> {
    match node_ref {
        NodeRef::Id(id) => Ok(*id),
        NodeRef::Ref(raw) => {
            let trimmed = raw.trim();
            if trimmed == "$last" || trimmed == "@last.id" {
                return last_id.ok_or_else(|| AecrAxpError::StructuredValidation {
                    code: "UNRESOLVED_LAST_REF".to_owned(),
                    guid: None,
                    field: Some(field.to_owned()),
                    hint: "`$last` was referenced before any node was created in this batch"
                        .to_owned(),
                });
            }
            let key = if let Some(rest) = trimmed.strip_prefix('$') {
                rest
            } else if let Some(rest) = trimmed.strip_prefix('@') {
                rest.strip_suffix(".id").unwrap_or(rest)
            } else if let Ok(parsed) = trimmed.parse::<u64>() {
                return Ok(parsed);
            } else {
                trimmed
            };
            aliases
                .get(key)
                .copied()
                .ok_or_else(|| AecrAxpError::StructuredValidation {
                    code: "UNRESOLVED_BATCH_REF".to_owned(),
                    guid: None,
                    field: Some(field.to_owned()),
                    hint: format!(
                        "batch reference `{raw}` did not match any prior alias; declare `alias: \"{key}\"` on an earlier operation"
                    ),
                })
        }
    }
}

fn validate_positive_size(size: [f64; 3], field: &str) -> Result<(), AecrAxpError> {
    if size.iter().any(|v| !v.is_finite() || *v <= 0.0) {
        return Err(AecrAxpError::StructuredValidation {
            code: "INVALID_DIMENSIONS".to_owned(),
            guid: None,
            field: Some(field.to_owned()),
            hint: "all `[dx, dy, dz]` dimensions must be finite positive numbers in meters"
                .to_owned(),
        });
    }
    Ok(())
}

fn validate_finite_vec3(v: [f64; 3], field: &str) -> Result<(), AecrAxpError> {
    if v.iter().any(|c| !c.is_finite()) {
        return Err(AecrAxpError::StructuredValidation {
            code: "NON_FINITE_COORDINATE".to_owned(),
            guid: None,
            field: Some(field.to_owned()),
            hint: "all coordinate components must be finite numbers".to_owned(),
        });
    }
    Ok(())
}

/// Places a single BIM family element with host validation and optional dry-run preview.
pub fn place_family(
    engine: &BimSessionEngine,
    req: &PlaceFamilyRequest,
) -> Result<PlaceFamilyOutcome, AecrAxpError> {
    let batch = BatchMutateRequest {
        label: format!("Place {:?} {}", req.family, req.name),
        operations: vec![BatchOperation::PlaceFamily {
            alias: Some("placed".to_owned()),
            family: req.family,
            name: req.name.clone(),
            origin_m: req.origin_m,
            size_m: req.size_m,
            host_id: req.host_id.map(NodeRef::Id),
            level_id: req.level_id.map(NodeRef::Id),
        }],
        expected_revision: None,
        dry_run: req.dry_run,
    };
    let outcome = batch_mutate(engine, &batch)?;
    let node_id = outcome
        .aliases
        .get("placed")
        .copied()
        .ok_or_else(|| AecrAxpError::InvalidInput("missing placed node ID".to_owned()))?;
    Ok(PlaceFamilyOutcome {
        dry_run: outcome.dry_run,
        node_id,
        family: req.family,
        name: req.name.clone(),
        host_id: req.host_id,
        revision: outcome.revision,
        revision_tag: outcome.revision_tag,
    })
}

/// Executes an ordered list of BIM mutations with intra-batch `$var` / `@alias.id` / `$last`
/// referencing inside a single atomic undo frame (or validates without mutating when `dry_run`).
pub fn batch_mutate(
    engine: &BimSessionEngine,
    req: &BatchMutateRequest,
) -> Result<BatchMutateOutcome, AecrAxpError> {
    if req.operations.is_empty() {
        return Err(AecrAxpError::InvalidInput(
            "batch_mutate requires at least one operation".to_owned(),
        ));
    }
    engine.check_revision(req.expected_revision)?;

    struct ResolvedBatch {
        commands: Vec<Command>,
        aliases: BTreeMap<String, u64>,
        affected_nodes: Vec<u64>,
    }

    let resolved =
        engine.read_world(|w| -> Result<ResolvedBatch, AecrAxpError> {
            let mut virtual_nodes: BTreeMap<u64, PigNode> = w
                .bus
                .graph()
                .nodes()
                .iter()
                .map(|(k, v)| (k.0, v.clone()))
                .collect();
            let mut next_id = w.next_free_node_id().0;
            let mut aliases: BTreeMap<String, u64> = BTreeMap::new();
            let mut last_id: Option<u64> = None;
            let mut commands = Vec::with_capacity(req.operations.len());
            let mut affected = Vec::with_capacity(req.operations.len());

            for op in &req.operations {
                match op {
                    BatchOperation::PlaceFamily {
                        alias,
                        family,
                        name,
                        origin_m,
                        size_m,
                        host_id,
                        level_id,
                    } => {
                        if name.trim().is_empty() {
                            return Err(AecrAxpError::StructuredValidation {
                                code: "EMPTY_NAME".to_owned(),
                                guid: None,
                                field: Some("name".to_owned()),
                                hint: "element `name` must be a non-empty string".to_owned(),
                            });
                        }
                        validate_finite_vec3(*origin_m, "origin_m")?;
                        let dims = size_m.unwrap_or_else(|| family.default_size_m());
                        validate_positive_size(dims, "size_m")?;

                        let mut inputs = Vec::new();
                        if let Some(h_ref) = host_id {
                            let resolved_host =
                                resolve_node_ref(h_ref, &aliases, last_id, "host_id")?;
                            let host_node = virtual_nodes.get(&resolved_host).ok_or_else(|| {
                                AecrAxpError::StructuredValidation {
                                    code: "HOST_NOT_FOUND".to_owned(),
                                    guid: Some(resolved_host.to_string()),
                                    field: Some("host_id".to_owned()),
                                    hint: format!(
                                        "host node {resolved_host} does not exist in graph or earlier batch steps"
                                    ),
                                }
                            })?;
                            if !matches!(host_node.kind, NodeKind::SolidFeature)
                                || !matches!(host_node.payload, NodePayload::BoxSolid { .. })
                            {
                                return Err(AecrAxpError::StructuredValidation {
                                    code: "INVALID_HOST_KIND".to_owned(),
                                    guid: Some(resolved_host.to_string()),
                                    field: Some("host_id".to_owned()),
                                    hint: format!(
                                        "host node {resolved_host} must be a SolidFeature BoxSolid (for example a Wall)"
                                    ),
                                });
                            }
                            inputs.push(NodeId(resolved_host));
                        } else if family.requires_host() {
                            return Err(AecrAxpError::StructuredValidation {
                                code: "MISSING_HOST_ID".to_owned(),
                                guid: None,
                                field: Some("host_id".to_owned()),
                                hint: format!(
                                    "{family:?} requires a valid `host_id` referencing a wall or solid node"
                                ),
                            });
                        }

                        if let Some(l_ref) = level_id {
                            let resolved_level =
                                resolve_node_ref(l_ref, &aliases, last_id, "level_id")?;
                            if !virtual_nodes.contains_key(&resolved_level) {
                                return Err(AecrAxpError::StructuredValidation {
                                    code: "LEVEL_NOT_FOUND".to_owned(),
                                    guid: Some(resolved_level.to_string()),
                                    field: Some("level_id".to_owned()),
                                    hint: format!("level node {resolved_level} does not exist"),
                                });
                            }
                            if !inputs.contains(&NodeId(resolved_level)) {
                                inputs.push(NodeId(resolved_level));
                            }
                        }

                        let assigned_id = next_id;
                        next_id = next_id.saturating_add(1);
                        let node = make_node(
                            assigned_id,
                            name.clone(),
                            family.node_kind(),
                            inputs,
                            NodePayload::BoxSolid {
                                origin: *origin_m,
                                size: dims,
                            },
                        );
                        virtual_nodes.insert(assigned_id, node.clone());
                        commands.push(Command::UpsertNode { node });
                        affected.push(assigned_id);
                        last_id = Some(assigned_id);
                        if let Some(al) = alias {
                            let clean = al.trim().trim_start_matches(['$', '@']).to_owned();
                            if !clean.is_empty() {
                                aliases.insert(clean, assigned_id);
                            }
                        }
                    }
                    BatchOperation::ResizeMember {
                        node_id,
                        width_m,
                        depth_m,
                        height_m,
                    } => {
                        let resolved = resolve_node_ref(node_id, &aliases, last_id, "node_id")?;
                        let existing = virtual_nodes.get(&resolved).cloned().ok_or_else(|| {
                            AecrAxpError::StructuredValidation {
                                code: "NODE_NOT_FOUND".to_owned(),
                                guid: Some(resolved.to_string()),
                                field: Some("node_id".to_owned()),
                                hint: format!("node {resolved} not found"),
                            }
                        })?;
                        let NodePayload::BoxSolid { origin, size } = existing.payload else {
                            return Err(AecrAxpError::StructuredValidation {
                                code: "NOT_RESIZABLE_SOLID".to_owned(),
                                guid: Some(resolved.to_string()),
                                field: Some("node_id".to_owned()),
                                hint: format!("node {resolved} is not a resizable BoxSolid"),
                            });
                        };
                        let new_size = [*width_m, *depth_m, height_m.unwrap_or(size[2])];
                        validate_positive_size(new_size, "size_m")?;
                        let mut updated = existing;
                        updated.payload = NodePayload::BoxSolid {
                            origin,
                            size: new_size,
                        };
                        virtual_nodes.insert(resolved, updated.clone());
                        commands.push(Command::UpsertNode { node: updated });
                        affected.push(resolved);
                        last_id = Some(resolved);
                    }
                    BatchOperation::MoveNode { node_id, delta_m } => {
                        validate_finite_vec3(*delta_m, "delta_m")?;
                        let resolved = resolve_node_ref(node_id, &aliases, last_id, "node_id")?;
                        let existing = virtual_nodes.get(&resolved).cloned().ok_or_else(|| {
                            AecrAxpError::StructuredValidation {
                                code: "NODE_NOT_FOUND".to_owned(),
                                guid: Some(resolved.to_string()),
                                field: Some("node_id".to_owned()),
                                hint: format!("node {resolved} not found"),
                            }
                        })?;
                        let NodePayload::BoxSolid { origin, size } = existing.payload else {
                            return Err(AecrAxpError::StructuredValidation {
                                code: "NOT_MOVABLE_SOLID".to_owned(),
                                guid: Some(resolved.to_string()),
                                field: Some("node_id".to_owned()),
                                hint: format!("node {resolved} is not a movable BoxSolid"),
                            });
                        };
                        let mut updated = existing;
                        updated.payload = NodePayload::BoxSolid {
                            origin: [
                                origin[0] + delta_m[0],
                                origin[1] + delta_m[1],
                                origin[2] + delta_m[2],
                            ],
                            size,
                        };
                        virtual_nodes.insert(resolved, updated.clone());
                        commands.push(Command::UpsertNode { node: updated });
                        affected.push(resolved);
                        last_id = Some(resolved);
                    }
                    BatchOperation::RemoveNode { node_id } => {
                        let resolved = resolve_node_ref(node_id, &aliases, last_id, "node_id")?;
                        if virtual_nodes.remove(&resolved).is_none() {
                            return Err(AecrAxpError::StructuredValidation {
                                code: "NODE_NOT_FOUND".to_owned(),
                                guid: Some(resolved.to_string()),
                                field: Some("node_id".to_owned()),
                                hint: format!("node {resolved} not found for removal"),
                            });
                        }
                        commands.push(Command::RemoveNode {
                            id: NodeId(resolved),
                        });
                        affected.push(resolved);
                    }
                }
            }
            Ok(ResolvedBatch {
                commands,
                aliases,
                affected_nodes: affected,
            })
        })?;
    let ResolvedBatch {
        commands,
        aliases,
        affected_nodes,
    } = resolved;

    if req.dry_run {
        let _preview = engine.preview_batch(&req.label, commands)?;
        return Ok(BatchMutateOutcome {
            dry_run: true,
            label: req.label.clone(),
            operation_count: req.operations.len(),
            aliases,
            affected_nodes,
            revision: engine.revision(),
            revision_tag: engine.revision_tag(),
        });
    }

    let commit =
        engine.apply_atomic_batch("aec-axp", &req.label, commands, req.expected_revision)?;
    Ok(BatchMutateOutcome {
        dry_run: false,
        label: commit.label,
        operation_count: req.operations.len(),
        aliases,
        affected_nodes,
        revision: commit.post_revision,
        revision_tag: commit.revision_tag,
    })
}

/// Resolves an EC2/EC3 BIM material grade or preset ID via `matlr` and computes takeoff metrics.
pub fn lookup_material(grade_or_id: &str, volume_m3: f64) -> Result<Value, AecrAxpError> {
    if grade_or_id.trim().is_empty() {
        return Err(AecrAxpError::InvalidInput(
            "grade_or_id must be a non-empty string".to_owned(),
        ));
    }
    if !volume_m3.is_finite() || volume_m3 <= 0.0 {
        return Err(AecrAxpError::InvalidInput(
            "volume_m3 must be a positive finite number".to_owned(),
        ));
    }
    let registry = aec_material_registry();
    let solid = resolve_aec_material(&registry, grade_or_id).ok_or_else(|| {
        AecrAxpError::InvalidInput(format!("unknown BIM material or grade '{grade_or_id}'"))
    })?;
    let takeoff = compute_material_takeoff(&registry, grade_or_id, volume_m3)?;
    let rgba = material_pbr_rgba(solid);
    Ok(json!({
        "material_id": takeoff.material_id,
        "display_name": takeoff.display_name,
        "volume_m3": takeoff.volume_m3,
        "density_kg_m3": takeoff.density_kg_m3,
        "mass_kg": takeoff.mass_kg,
        "embodied_carbon_kg_co2e": takeoff.embodied_carbon_kg_co2e,
        "thermal_conductivity_w_mk": takeoff.thermal_conductivity_w_mk,
        "pbr_rgba": rgba,
    }))
}

/// Evaluates the reference 4-manhole, 3-pipe sanitary sewer network and terminal SPS under
/// `preset` via `aecr-civil::sewerage`.
pub fn analyze_sewerage(
    preset: SewerCodePreset,
) -> Result<
    (
        SewerNetworkReport,
        PumpingStationReport,
        CivilSewerageSummary,
    ),
    AecrAxpError,
> {
    let manholes = vec![
        Manhole {
            id: "SAN-MH1".to_owned(),
            x: 0.0,
            y: 2.0,
            rim_elevation_m: 0.00,
            invert_elevation_m: -1.65,
            diameter_m: 1.20,
        },
        Manhole {
            id: "SAN-MH2".to_owned(),
            x: 10.0,
            y: 2.0,
            rim_elevation_m: 0.00,
            invert_elevation_m: -1.95,
            diameter_m: 1.20,
        },
        Manhole {
            id: "SAN-MH3".to_owned(),
            x: 20.0,
            y: 2.0,
            rim_elevation_m: 0.00,
            invert_elevation_m: -2.23,
            diameter_m: 1.20,
        },
        Manhole {
            id: "SAN-SPS".to_owned(),
            x: 28.0,
            y: -2.0,
            rim_elevation_m: 0.00,
            invert_elevation_m: -2.45,
            diameter_m: 1.50,
        },
    ];
    let pipes = vec![
        SewerPipe {
            id: "SAN-P1".to_owned(),
            from_manhole: "SAN-MH1".to_owned(),
            to_manhole: "SAN-MH2".to_owned(),
            diameter_m: 0.225,
            material: SewerPipeMaterial::Upvc,
            upstream_invert_m: -1.65,
            downstream_invert_m: -1.95,
        },
        SewerPipe {
            id: "SAN-P2".to_owned(),
            from_manhole: "SAN-MH2".to_owned(),
            to_manhole: "SAN-MH3".to_owned(),
            diameter_m: 0.225,
            material: SewerPipeMaterial::Upvc,
            upstream_invert_m: -1.95,
            downstream_invert_m: -2.23,
        },
        SewerPipe {
            id: "SAN-P3".to_owned(),
            from_manhole: "SAN-MH3".to_owned(),
            to_manhole: "SAN-SPS".to_owned(),
            diameter_m: 0.225,
            material: SewerPipeMaterial::Upvc,
            upstream_invert_m: -2.23,
            downstream_invert_m: -2.45,
        },
    ];
    let inflows = vec![
        ManholeInflow {
            manhole_id: "SAN-MH1".to_owned(),
            population_equivalent: 120.0,
            point_flow_l_s: 0.0,
        },
        ManholeInflow {
            manhole_id: "SAN-MH2".to_owned(),
            population_equivalent: 40.0,
            point_flow_l_s: 0.0,
        },
        ManholeInflow {
            manhole_id: "SAN-MH3".to_owned(),
            population_equivalent: 20.0,
            point_flow_l_s: 0.0,
        },
    ];

    let network = SewerNetwork::new(manholes, pipes, inflows)?;
    let code = preset.to_code();
    let net_report = network.analyze(&code, Some(-2.45))?;

    let sps_spec = PumpingStationSpec {
        pump_flow_m3s: net_report.outfall_pwwf_m3s.max(0.001),
        max_starts_per_hour: 6.0,
        static_lift_m: 10.5,
        rising_main_length_m: 120.0,
        rising_main_diameter_m: 0.050,
        rising_main_material: SewerPipeMaterial::Hdpe,
        minor_loss_k_total: 4.5,
        pump_efficiency: 0.65,
        motor_efficiency: 0.88,
        duty_pumps: 1,
        standby_pumps: 1,
        min_velocity_ms: 0.80,
        max_velocity_ms: 2.50,
    };
    let sps_report = analyze_pumping_station(&sps_spec)?;
    let summary = CivilSewerageSummary::from_reports(preset, &net_report, &sps_report);
    Ok((net_report, sps_report, summary))
}

/// Generates a detailed 5D takeoff CSV string and row count from `engine`.
#[must_use]
pub fn export_boq_csv(engine: &BimSessionEngine) -> (String, usize) {
    engine.read_world(|w| {
        let mut csv = String::with_capacity(8192);
        csv.push_str(
            "Section,ItemCode,ElementId,ElementName,Category,Length_m,Width_m,Height_m,Volume_m3,Area_m2,RateCode,Currency,AmountFormatted,Remarks\n",
        );
        let currency = w
            .boq
            .as_ref()
            .map_or(w.rate_book.currency.0.as_str(), |doc| doc.currency.0.as_str());
        let mut rows = 0usize;

        if let Some(doc) = &w.boq {
            for line in &doc.lines {
                let amount = format_minor_units(line.amount_minor, &doc.currency);
                let desc = line.description.replace(',', ";");
                let _ = writeln!(
                    csv,
                    "BOQ_SUMMARY,{},0,\"{}\",{:?},0.000,0.000,0.000,{:.3},0.000,{},{},{},\"Compiled 5D takeoff line item\"",
                    line.item_no, desc, line.unit, line.net_qty, line.rate_code, currency, amount
                );
                rows += 1;
            }
        }

        for node in w.bus.graph().nodes().values() {
            let (dx, dy, dz, vol, area, rate_code) = match &node.payload {
                NodePayload::BoxSolid { size, .. } => {
                    let v = (size[0] * size[1] * size[2]).abs();
                    let a = (size[0] * size[1]).abs();
                    let rc = if node.name.contains("Slab") {
                        "ISO-CONC-C25"
                    } else if node.name.contains("Wall") {
                        "ISO-BRK-115"
                    } else {
                        "ISO-CONC-C30"
                    };
                    (size[0], size[1], size[2], v, a, rc)
                }
                _ => (0.0, 0.0, 0.0, 0.0, 0.0, "DATUM-REF"),
            };
            let clean_name = node.name.replace(',', ";");
            let _ = writeln!(
                csv,
                "ELEMENT_TAKEOFF,ELM-{:04},{},\"{}\",{:?},{:.3},{:.3},{:.3},{:.3},{:.3},{},{},0.00,\"Parametric Intent Graph live schedule takeoff record\"",
                node.id.0, node.id.0, clean_name, node.kind, dx, dy, dz, vol, area, rate_code, currency
            );
            rows += 1;
        }

        (csv, rows)
    })
}

/// Metadata for a single file discovered inside a workspace root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceFileEntry {
    /// Relative path from workspace root using forward slashes.
    pub relative_path: String,
    /// File size in bytes.
    pub byte_len: u64,
    /// Lowercase file extension without leading dot, if any.
    pub extension: Option<String>,
}

/// Bounded result of symlink-safe workspace file discovery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceListing {
    /// Discovered relative file entries sorted lexicographically.
    pub files: Vec<WorkspaceFileEntry>,
    /// `true` when discovery hit `max_files` and truncated remaining entries.
    pub truncated: bool,
}

/// Discovers files inside `root` (or optional relative `subdir`) with strict symlink-escape
/// protection (`canonicalize` + `starts_with`) and a hard cap of `max_files` (`<= MAX_WORKSPACE_FILES`).
pub fn list_workspace_files_in_root(
    root: &Path,
    subdir: Option<&str>,
    max_files: usize,
) -> Result<WorkspaceListing, AecrAxpError> {
    let cap = max_files.clamp(1, MAX_WORKSPACE_FILES);
    let canon_root = std::fs::canonicalize(root).map_err(|err| {
        AecrAxpError::Filesystem(format!(
            "cannot canonicalize workspace root `{}`: {err}",
            root.display()
        ))
    })?;

    let start_dir = match subdir {
        Some(rel) if !rel.trim().is_empty() => {
            let candidate = canon_root.join(rel);
            let canon_sub = std::fs::canonicalize(&candidate).map_err(|err| {
                AecrAxpError::Filesystem(format!(
                    "cannot access subdirectory `{rel}` inside workspace: {err}"
                ))
            })?;
            if !canon_sub.starts_with(&canon_root) {
                return Err(AecrAxpError::Filesystem(format!(
                    "path `{rel}` escapes workspace root via traversal or symlink"
                )));
            }
            canon_sub
        }
        _ => canon_root.clone(),
    };

    let mut files = Vec::new();
    let mut truncated = false;
    let mut stack: Vec<PathBuf> = vec![start_dir];

    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir).map_err(|err| {
            AecrAxpError::Filesystem(format!("cannot read directory `{}`: {err}", dir.display()))
        })?;
        let mut children: Vec<PathBuf> = Vec::new();
        for entry_res in entries {
            let entry = match entry_res {
                Ok(e) => e,
                Err(_) => continue,
            };
            children.push(entry.path());
        }
        children.sort();

        for path in children {
            let canon = match std::fs::canonicalize(&path) {
                Ok(c) => c,
                Err(_) => continue,
            };
            // Strictly reject any symlink whose target escapes the canonical workspace root.
            if !canon.starts_with(&canon_root) {
                continue;
            }
            let meta = match std::fs::metadata(&canon) {
                Ok(m) => m,
                Err(_) => continue,
            };
            if meta.is_dir() {
                if let Some(name) = canon.file_name().and_then(|s| s.to_str())
                    && (name == ".git" || name == "target" || name == "node_modules")
                {
                    continue;
                }
                stack.push(canon);
            } else if meta.is_file() {
                if files.len() >= cap {
                    truncated = true;
                    break;
                }
                let rel = match canon.strip_prefix(&canon_root) {
                    Ok(r) => r.to_string_lossy().replace('\\', "/"),
                    Err(_) => continue,
                };
                let extension = canon
                    .extension()
                    .and_then(|s| s.to_str())
                    .map(str::to_ascii_lowercase);
                files.push(WorkspaceFileEntry {
                    relative_path: rel,
                    byte_len: meta.len(),
                    extension,
                });
            }
        }
        if truncated {
            break;
        }
    }

    files.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    Ok(WorkspaceListing { files, truncated })
}
