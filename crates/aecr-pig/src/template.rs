//! `.aecrt` project template serialization, validation, and model instantiation.

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::bim_context::{
    NodeBimMeta, NodePhase, PhaseDefinition, PhaseId, SharedCoordinates, ViewBimFilter,
    WorksetDefinition, WorksetId, default_phases,
};
use crate::command::{Command, CommandBus};
use crate::error::PigError;
use crate::family::FamilyCatalog;
use crate::graph::{NodeKind, NodePayload, PigGraph, PigNode};
use crate::ids::{ActorId, ContentHash, ElementGuid, NodeId};
use crate::view::{LevelCutPlaneFilter, PigViewKind};

/// Current supported schema version for `.aecrt` JSON project templates.
pub const CURRENT_TEMPLATE_SCHEMA_VERSION: u32 = 1;

/// Datum level entry stored inside a [`ProjectTemplate`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TemplateLevel {
    /// Optional explicit graph [`NodeId`]; allocates a sequential ID during instantiation if `None`.
    #[serde(default)]
    pub node_id: Option<NodeId>,
    /// Human-readable storey level name (for example, `"Level 01"`).
    pub name: String,
    /// Elevation above project datum in meters.
    pub elevation_m: f64,
}

/// Named view template configuration stored inside a [`ProjectTemplate`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TemplateViewFilter {
    /// View template or saved view name (for example, `"L01 Floor Plan"`).
    pub name: String,
    /// View category (`FloorPlan`, `ReflectedCeilingPlan`, `Section`, `Elevation`).
    pub view_kind: PigViewKind,
    /// Phasing, design option, and workset visibility filter.
    pub bim_filter: ViewBimFilter,
    /// Optional level-relative horizontal cut-plane range filter.
    #[serde(default)]
    pub cut_plane: Option<LevelCutPlaneFilter>,
}

/// Portable `.aecrt` project template envelope carrying standards, catalog, datums, and views.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectTemplate {
    /// Template envelope schema version (currently [`CURRENT_TEMPLATE_SCHEMA_VERSION`]).
    pub schema_version: u32,
    /// Human-readable template name.
    pub name: String,
    /// Display length unit slug (for example, `"m"`, `"mm"`, `"ft"`).
    pub display_unit_slug: String,
    /// Ordered construction phases initialized into instantiated models.
    #[serde(default)]
    pub phases: Vec<PhaseDefinition>,
    /// Named collaborative worksets initialized into instantiated models.
    #[serde(default)]
    pub worksets: Vec<WorksetDefinition>,
    /// Shared project-to-survey coordinate system definition.
    #[serde(default)]
    pub shared_coords: SharedCoordinates,
    /// Pre-loaded parametric family catalog (defaults to starter library or custom purged set).
    #[serde(default)]
    pub catalog: FamilyCatalog,
    /// Default storey datum levels seeded on instantiation.
    #[serde(default)]
    pub levels: Vec<TemplateLevel>,
    /// Default view filter presets shipped with the template.
    #[serde(default)]
    pub view_filters: Vec<TemplateViewFilter>,
}

impl Default for ProjectTemplate {
    fn default() -> Self {
        Self::default_metric("Metric Architectural Template")
    }
}

impl ProjectTemplate {
    /// Builds a standard SI metric project template pre-populated with the 54-family starter
    /// catalog, default phases, worksets, two storey levels, and floor plan / RCP view filters.
    pub fn default_metric(name: impl Into<String>) -> Self {
        Self {
            schema_version: CURRENT_TEMPLATE_SCHEMA_VERSION,
            name: name.into(),
            display_unit_slug: "m".to_owned(),
            phases: default_phases(),
            worksets: vec![
                WorksetDefinition {
                    id: WorksetId::DEFAULT,
                    name: "Workset1".to_owned(),
                    open_by_default: true,
                    editable_by: None,
                },
                WorksetDefinition {
                    id: WorksetId::SHARED_LEVELS_AND_GRIDS,
                    name: "Shared Levels and Grids".to_owned(),
                    open_by_default: true,
                    editable_by: None,
                },
            ],
            shared_coords: SharedCoordinates::default(),
            catalog: FamilyCatalog::with_starter_library(),
            levels: vec![
                TemplateLevel {
                    node_id: Some(NodeId::new(1)),
                    name: "Level 01".to_owned(),
                    elevation_m: 0.0,
                },
                TemplateLevel {
                    node_id: Some(NodeId::new(2)),
                    name: "Level 02".to_owned(),
                    elevation_m: 3.2,
                },
            ],
            view_filters: vec![
                TemplateViewFilter {
                    name: "Level 01 Floor Plan".to_owned(),
                    view_kind: PigViewKind::FloorPlan,
                    bim_filter: ViewBimFilter::default(),
                    cut_plane: Some(LevelCutPlaneFilter::for_floor_plan(0.0)),
                },
                TemplateViewFilter {
                    name: "Level 01 Reflected Ceiling Plan".to_owned(),
                    view_kind: PigViewKind::ReflectedCeilingPlan,
                    bim_filter: ViewBimFilter::default(),
                    cut_plane: Some(LevelCutPlaneFilter::for_rcp(0.0)),
                },
            ],
        }
    }

    /// Validates template schema version, unit slug, BIM definitions, catalog, levels, and views.
    pub fn validate(&self) -> Result<(), PigError> {
        if self.schema_version != CURRENT_TEMPLATE_SCHEMA_VERSION {
            return Err(PigError::InvalidParameter(format!(
                "unsupported .aecrt schema_version {}, expected {CURRENT_TEMPLATE_SCHEMA_VERSION}",
                self.schema_version
            )));
        }
        if self.name.trim().is_empty() {
            return Err(PigError::InvalidParameter(
                "ProjectTemplate.name must not be empty".to_owned(),
            ));
        }
        if self.display_unit_slug.trim().is_empty() {
            return Err(PigError::InvalidParameter(
                "ProjectTemplate.display_unit_slug must not be empty".to_owned(),
            ));
        }
        self.shared_coords.validate()?;

        let mut seen_phases = BTreeSet::new();
        for phase in &self.phases {
            if phase.name.trim().is_empty() {
                return Err(PigError::InvalidParameter(
                    "ProjectTemplate phase name must not be empty".to_owned(),
                ));
            }
            if !seen_phases.insert(phase.id) {
                return Err(PigError::InvalidParameter(format!(
                    "duplicate phase id {} in ProjectTemplate",
                    phase.id
                )));
            }
        }

        let mut seen_worksets = BTreeSet::new();
        for ws in &self.worksets {
            if ws.name.trim().is_empty() {
                return Err(PigError::InvalidParameter(
                    "ProjectTemplate workset name must not be empty".to_owned(),
                ));
            }
            if !seen_worksets.insert(ws.id) {
                return Err(PigError::InvalidParameter(format!(
                    "duplicate workset id {} in ProjectTemplate",
                    ws.id
                )));
            }
        }

        for def in self.catalog.families().values() {
            def.validate()?;
        }

        let mut seen_level_ids = BTreeSet::new();
        for level in &self.levels {
            if level.name.trim().is_empty() {
                return Err(PigError::InvalidParameter(
                    "ProjectTemplate level name must not be empty".to_owned(),
                ));
            }
            if !level.elevation_m.is_finite() {
                return Err(PigError::InvalidParameter(format!(
                    "ProjectTemplate level '{}' elevation_m must be finite, got {}",
                    level.name, level.elevation_m
                )));
            }
            if let Some(id) = level.node_id
                && !seen_level_ids.insert(id)
            {
                return Err(PigError::DuplicateNode(id));
            }
        }

        for vf in &self.view_filters {
            if vf.name.trim().is_empty() {
                return Err(PigError::InvalidParameter(
                    "ProjectTemplate view filter name must not be empty".to_owned(),
                ));
            }
            if let Some(cut) = &vf.cut_plane {
                cut.validate()?;
            }
        }

        Ok(())
    }

    /// Serializes this template to a validated `.aecrt` JSON string.
    pub fn to_aecrt_json(&self) -> Result<String, PigError> {
        self.validate()?;
        Ok(serde_json::to_string_pretty(self)?)
    }

    /// Parses and validates a [`ProjectTemplate`] from a `.aecrt` JSON string.
    pub fn from_aecrt_json(json: &str) -> Result<Self, PigError> {
        let template: Self = serde_json::from_str(json)?;
        template.validate()?;
        Ok(template)
    }

    /// Writes this validated template to `path` in `.aecrt` JSON format.
    pub fn save_aecrt(&self, path: impl AsRef<Path>) -> Result<(), PigError> {
        let json = self.to_aecrt_json()?;
        let path_ref = path.as_ref();
        std::fs::write(path_ref, json).map_err(|err| {
            PigError::InvalidParameter(format!(
                "failed to write .aecrt template '{}': {err}",
                path_ref.display()
            ))
        })
    }

    /// Reads, parses, and validates a [`ProjectTemplate`] from a `.aecrt` file on disk.
    pub fn load_aecrt(path: impl AsRef<Path>) -> Result<Self, PigError> {
        let path_ref = path.as_ref();
        let raw = std::fs::read_to_string(path_ref).map_err(|err| {
            PigError::InvalidParameter(format!(
                "failed to read .aecrt template '{}': {err}",
                path_ref.display()
            ))
        })?;
        Self::from_aecrt_json(&raw)
    }

    /// Instantiates a fresh [`CommandBus`] and [`FamilyCatalog`] initialized with this template's
    /// phases, worksets, shared coordinates, family catalog, and storey levels.
    pub fn instantiate(&self) -> Result<(CommandBus, FamilyCatalog), PigError> {
        self.validate()?;

        let mut graph = PigGraph::new();
        graph.set_phases(self.phases.clone());
        graph.set_worksets(self.worksets.clone());
        graph.set_shared_coords(self.shared_coords)?;

        let mut catalog = self.catalog.clone();
        let mut reserved: BTreeSet<NodeId> = catalog.instances().keys().copied().collect();
        for level in &self.levels {
            if let Some(id) = level.node_id {
                reserved.insert(id);
            }
        }

        let level_workset = if self
            .worksets
            .iter()
            .any(|ws| ws.id == WorksetId::SHARED_LEVELS_AND_GRIDS && ws.open_by_default)
        {
            WorksetId::SHARED_LEVELS_AND_GRIDS
        } else {
            WorksetId::DEFAULT
        };
        let level_phase = NodePhase {
            created: PhaseId::EXISTING,
            demolished: None,
        };
        let level_meta = NodeBimMeta {
            phase: level_phase,
            design_option: None,
            workset: level_workset,
        };

        let mut next_auto = 1_u64;
        let mut commands = Vec::with_capacity(self.levels.len());
        let mut meta_updates = Vec::with_capacity(self.levels.len());
        let mut created_level_ids = Vec::with_capacity(self.levels.len());

        for (idx, level) in self.levels.iter().enumerate() {
            let id = match level.node_id {
                Some(explicit) => explicit,
                None => allocate_template_node_id(&reserved, &mut next_auto)?,
            };
            reserved.insert(id);
            created_level_ids.push(id);

            let seed = format!("template-level:{}:{}:{idx}:{}", self.name, level.name, id.0);
            let node = PigNode {
                id,
                guid: ElementGuid::from_seed(seed.as_bytes()),
                name: level.name.clone(),
                kind: NodeKind::Datum,
                inputs: Vec::new(),
                anchors: Vec::new(),
                payload: NodePayload::Level {
                    elevation_m: level.elevation_m,
                    name: level.name.clone(),
                },
                content_hash: ContentHash::ZERO,
            };
            commands.push(Command::UpsertNode { node });
            if level_meta != NodeBimMeta::default() {
                meta_updates.push((id, level_meta));
            }
        }

        let mut bus = CommandBus::with_graph(graph);
        if !commands.is_empty() {
            let _ = bus.apply_batch_with_meta(
                ActorId::new("template-instantiate"),
                0,
                commands,
                meta_updates,
            )?;
            for id in created_level_ids {
                catalog.advance_next_node_id(id);
            }
        }

        Ok((bus, catalog))
    }
}

fn allocate_template_node_id(
    reserved: &BTreeSet<NodeId>,
    counter: &mut u64,
) -> Result<NodeId, PigError> {
    let start = (*counter).max(1);
    let mut candidate = start;
    loop {
        let id = NodeId::new(candidate);
        if !reserved.contains(&id) {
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
                "exhausted NodeId space while instantiating ProjectTemplate".to_owned(),
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{CURRENT_TEMPLATE_SCHEMA_VERSION, ProjectTemplate, TemplateLevel};
    use crate::bim_context::{PhaseId, SharedCoordinates, WorksetId};
    use crate::error::PigError;
    use crate::family::{
        FamilyCategory, FamilyDefinition, FamilyParamKind, FamilyParamSpec, FamilyParamValue,
        FamilyType, PlaceInstanceSpec, starter_family_ids,
    };
    use crate::graph::NodePayload;
    use crate::ids::{ActorId, NodeId};

    #[test]
    fn aecrt_json_disk_roundtrip_and_instantiation_succeed() -> Result<(), PigError> {
        let mut tpl = ProjectTemplate::default_metric("Hospital Core Standard");
        tpl.display_unit_slug = "mm".to_owned();
        tpl.shared_coords = SharedCoordinates {
            crs_epsg: Some(32632),
            project_base_point_m: [10.0, 20.0, 0.0],
            survey_point_m: [500_000.0, 5_320_000.0, 42.0],
            true_north_rad: 0.15,
        };
        tpl.levels.push(TemplateLevel {
            node_id: None,
            name: "Roof".to_owned(),
            elevation_m: 6.4,
        });

        let custom_family = FamilyDefinition {
            family_id: "custom-nurse-station".to_owned(),
            name: "Custom Nurse Station".to_owned(),
            category: FamilyCategory::Furniture,
            hosted: false,
            parameter_specs: vec![FamilyParamSpec {
                name: "width_m".to_owned(),
                kind: FamilyParamKind::LengthM,
                is_type_parameter: true,
                default_value: FamilyParamValue::LengthM(3.0),
                formula: None,
            }],
            types: std::collections::BTreeMap::from([(
                "unused-draft".to_owned(),
                FamilyType {
                    type_id: "unused-draft".to_owned(),
                    name: "Draft Type".to_owned(),
                    parameters: std::collections::BTreeMap::new(),
                },
            )]),
        };
        tpl.catalog.register_family(custom_family)?;
        let purge = tpl.catalog.purge_unused_types(true, &BTreeSet::new());
        assert_eq!(
            purge.removed_families,
            vec!["custom-nurse-station".to_owned()]
        );
        for starter in starter_family_ids() {
            assert!(tpl.catalog.family(&starter).is_some());
        }

        let json = tpl.to_aecrt_json()?;
        let parsed = ProjectTemplate::from_aecrt_json(&json)?;
        assert_eq!(parsed, tpl);

        let temp_path = std::env::temp_dir().join(format!(
            "aecr-pig-template-test-{}.aecrt",
            std::process::id()
        ));
        tpl.save_aecrt(&temp_path)?;
        let loaded = ProjectTemplate::load_aecrt(&temp_path)?;
        let _ = std::fs::remove_file(&temp_path);
        assert_eq!(loaded, tpl);

        let (mut bus, mut catalog) = loaded.instantiate()?;
        assert_eq!(bus.graph().phases().len(), 2);
        assert_eq!(bus.graph().worksets().len(), 2);
        assert_eq!(bus.graph().shared_coords().crs_epsg, Some(32632));
        assert_eq!(catalog.families().len(), 54);

        // Verify all 3 levels exist (2 explicit + 1 auto-allocated NodeId(3)).
        let level_names: Vec<String> = bus
            .graph()
            .nodes()
            .values()
            .filter_map(|n| match &n.payload {
                NodePayload::Level { name, .. } => Some(name.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            level_names,
            vec![
                "Level 01".to_owned(),
                "Level 02".to_owned(),
                "Roof".to_owned(),
            ]
        );
        let l1_meta = bus.graph().node_bim_meta(NodeId::new(1));
        assert_eq!(l1_meta.phase.created, PhaseId::EXISTING);
        assert_eq!(l1_meta.workset, WorksetId::SHARED_LEVELS_AND_GRIDS);

        // Fresh instances placed into the instantiated catalog do not collide with level NodeIds.
        let (_, wall) = catalog.place_instance(
            &mut bus,
            PlaceInstanceSpec {
                family_id: "wall-ext-rc".to_owned(),
                type_id: "200mm".to_owned(),
                level_id: Some(NodeId::new(1)),
                origin: [0.0, 0.0, 0.0],
                ..PlaceInstanceSpec::default()
            },
            ActorId::new("architect"),
            1,
        )?;
        assert!(wall.node_id.get() > 3);
        Ok(())
    }

    #[test]
    fn template_rejects_bad_schema_version_empty_slug_and_duplicate_level_ids() {
        let bad_ver = ProjectTemplate {
            schema_version: CURRENT_TEMPLATE_SCHEMA_VERSION + 99,
            ..Default::default()
        };
        assert!(bad_ver.to_aecrt_json().is_err());

        let bad_slug = ProjectTemplate {
            display_unit_slug: "   ".to_owned(),
            ..Default::default()
        };
        assert!(bad_slug.validate().is_err());

        let mut dup_levels = ProjectTemplate::default();
        dup_levels.levels.push(TemplateLevel {
            node_id: Some(NodeId::new(1)),
            name: "Duplicate".to_owned(),
            elevation_m: 1.0,
        });
        assert!(dup_levels.validate().is_err());
    }
}
