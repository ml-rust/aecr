//! Canonical BIM project context: phasing, design options, named worksets, and shared coordinates.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::error::PigError;
use crate::ids::{ActorId, NodeId};
use crate::material::PbrMaterialSpec;

/// Identifier for a construction phase in a project timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PhaseId(
    /// Raw `u32` phase identifier.
    pub u32,
);

impl PhaseId {
    /// Pre-existing building condition phase (`0`).
    pub const EXISTING: Self = Self(0);

    /// Default new construction phase (`1`).
    pub const NEW_CONSTRUCTION: Self = Self(1);

    /// Creates a [`PhaseId`] from a raw `u32` identifier.
    #[inline]
    pub const fn new(id: u32) -> Self {
        Self(id)
    }

    /// Returns the raw `u32` phase identifier.
    #[inline]
    pub const fn get(self) -> u32 {
        self.0
    }
}

impl Default for PhaseId {
    fn default() -> Self {
        Self::NEW_CONSTRUCTION
    }
}

impl fmt::Display for PhaseId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Ordered construction phase definition in a project timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhaseDefinition {
    /// Stable phase identifier.
    pub id: PhaseId,
    /// Human-readable phase name (for example, `"Existing"` or `"New Construction"`).
    pub name: String,
    /// Chronological sequence rank (lower values precede higher values).
    pub sequence: u32,
}

/// Returns the standard two-phase timeline (`Existing` followed by `New Construction`).
pub fn default_phases() -> Vec<PhaseDefinition> {
    vec![
        PhaseDefinition {
            id: PhaseId::EXISTING,
            name: "Existing".to_owned(),
            sequence: 0,
        },
        PhaseDefinition {
            id: PhaseId::NEW_CONSTRUCTION,
            name: "New Construction".to_owned(),
            sequence: 1,
        },
    ]
}

/// View-level filter controlling which phase states display in a view or quantity takeoff.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum PhaseFilter {
    /// Show existing, demolished, new, and temporary elements.
    #[default]
    ShowAll,
    /// Show existing and demolished elements; hide new and temporary elements.
    ShowPreviousAndDemo,
    /// Show existing and new elements; hide demolished and temporary elements.
    ShowPreviousAndNew,
    /// Show only elements created in the active view phase.
    ShowNewOnly,
    /// Show existing and new elements as the completed state; hide demolished and temporary.
    ShowComplete,
}

/// Effective graphic visibility classification of an element in a phased view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PhaseGraphicStatus {
    /// Element created in an earlier phase and still standing in the view phase.
    Existing,
    /// Element created in an earlier phase and demolished during the view phase.
    Demolished,
    /// Element created during the view phase and still standing at its end.
    New,
    /// Element both created and demolished within the view phase.
    Temporary,
    /// Element excluded from the view by phase chronology or the active [`PhaseFilter`].
    Hidden,
}

impl PhaseGraphicStatus {
    /// Returns `true` when the element is visible under this status.
    #[inline]
    pub const fn is_visible(self) -> bool {
        !matches!(self, Self::Hidden)
    }
}

/// Creation and optional demolition phases attached to a PIG node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NodePhase {
    /// Phase in which the element is constructed.
    pub created: PhaseId,
    /// Optional phase in which the element is demolished (`None` if never demolished).
    pub demolished: Option<PhaseId>,
}

/// Alias for [`NodePhase`] representing an element's construction/demolition lifecycle.
pub type ElementPhase = NodePhase;

impl Default for NodePhase {
    fn default() -> Self {
        Self {
            created: PhaseId::NEW_CONSTRUCTION,
            demolished: None,
        }
    }
}

fn phase_sequence(id: PhaseId, phases: &[PhaseDefinition]) -> u32 {
    phases
        .iter()
        .find(|def| def.id == id)
        .map_or(id.0, |def| def.sequence)
}

/// Returns `true` when two element lifecycles overlap in construction timeline `phases`.
///
/// Returns `false` when `a` is demolished at or before `b` is created, or when `b` is demolished
/// at or before `a` is created.
pub fn phases_overlap(a: &NodePhase, b: &NodePhase, phases: &[PhaseDefinition]) -> bool {
    let a_created = phase_sequence(a.created, phases);
    let b_created = phase_sequence(b.created, phases);
    if let Some(a_demo) = a.demolished
        && phase_sequence(a_demo, phases) <= b_created
    {
        return false;
    }
    if let Some(b_demo) = b.demolished
        && phase_sequence(b_demo, phases) <= a_created
    {
        return false;
    }
    true
}

/// Evaluates the [`PhaseGraphicStatus`] of an element in `view_phase` under `filter`.
///
/// Phase chronology is resolved via [`PhaseDefinition::sequence`] in `phases`, falling back to
/// the raw [`PhaseId`] value when a phase is not listed in `phases`.
pub fn evaluate_phase_status(
    node_phase: &NodePhase,
    view_phase: PhaseId,
    filter: PhaseFilter,
    phases: &[PhaseDefinition],
) -> PhaseGraphicStatus {
    let created_seq = phase_sequence(node_phase.created, phases);
    let view_seq = phase_sequence(view_phase, phases);
    let demo_seq = node_phase.demolished.map(|id| phase_sequence(id, phases));

    if created_seq > view_seq {
        return PhaseGraphicStatus::Hidden;
    }

    if let Some(ds) = demo_seq
        && (ds < view_seq || ds < created_seq)
    {
        return PhaseGraphicStatus::Hidden;
    }

    let raw_status = if created_seq == view_seq {
        if demo_seq == Some(view_seq) {
            PhaseGraphicStatus::Temporary
        } else {
            PhaseGraphicStatus::New
        }
    } else if demo_seq == Some(view_seq) {
        PhaseGraphicStatus::Demolished
    } else {
        PhaseGraphicStatus::Existing
    };

    match (filter, raw_status) {
        (PhaseFilter::ShowAll, status) => status,
        (
            PhaseFilter::ShowPreviousAndDemo,
            PhaseGraphicStatus::Existing | PhaseGraphicStatus::Demolished,
        ) => raw_status,
        (PhaseFilter::ShowPreviousAndDemo, _) => PhaseGraphicStatus::Hidden,
        (
            PhaseFilter::ShowPreviousAndNew | PhaseFilter::ShowComplete,
            PhaseGraphicStatus::Existing | PhaseGraphicStatus::New,
        ) => raw_status,
        (PhaseFilter::ShowPreviousAndNew | PhaseFilter::ShowComplete, _) => {
            PhaseGraphicStatus::Hidden
        }
        (PhaseFilter::ShowNewOnly, PhaseGraphicStatus::New) => PhaseGraphicStatus::New,
        (PhaseFilter::ShowNewOnly, _) => PhaseGraphicStatus::Hidden,
    }
}

/// Identifier for a mutually exclusive group of design alternatives.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct DesignOptionSetId(
    /// Raw `u32` design option set identifier.
    pub u32,
);

impl DesignOptionSetId {
    /// Creates a [`DesignOptionSetId`] from a raw `u32` identifier.
    #[inline]
    pub const fn new(id: u32) -> Self {
        Self(id)
    }

    /// Returns the raw `u32` identifier.
    #[inline]
    pub const fn get(self) -> u32 {
        self.0
    }
}

impl fmt::Display for DesignOptionSetId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Identifier for a single design alternative belonging to a [`DesignOptionSetId`].
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct DesignOptionId(
    /// Raw `u32` design option identifier.
    pub u32,
);

impl DesignOptionId {
    /// Creates a [`DesignOptionId`] from a raw `u32` identifier.
    #[inline]
    pub const fn new(id: u32) -> Self {
        Self(id)
    }

    /// Returns the raw `u32` identifier.
    #[inline]
    pub const fn get(self) -> u32 {
        self.0
    }
}

impl fmt::Display for DesignOptionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Definition of a design alternative inside a [`DesignOptionSetId`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesignOption {
    /// Stable design option identifier.
    pub id: DesignOptionId,
    /// Owning option set identifier.
    pub set_id: DesignOptionSetId,
    /// Human-readable option name (for example, `"Option A - Atrium"`).
    pub name: String,
    /// Whether this option is the default primary option for `set_id`.
    pub is_primary: bool,
}

/// View or BOQ filter selecting active [`DesignOptionId`] overrides per [`DesignOptionSetId`].
///
/// Main Model elements (`design_option == None`) are always included. For any option set without
/// an explicit override in `active_options`, the option with `is_primary == true` is active.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesignOptionFilter {
    /// Explicit active option override per design option set.
    #[serde(default)]
    pub active_options: BTreeMap<DesignOptionSetId, DesignOptionId>,
}

impl DesignOptionFilter {
    /// Creates a filter that uses each option set's primary option.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns a copy of this filter with `option_id` selected for `set_id`.
    pub fn with_active(mut self, set_id: DesignOptionSetId, option_id: DesignOptionId) -> Self {
        self.active_options.insert(set_id, option_id);
        self
    }

    /// Sets the active option override for `set_id`.
    pub fn set_active(&mut self, set_id: DesignOptionSetId, option_id: DesignOptionId) {
        self.active_options.insert(set_id, option_id);
    }

    /// Returns `true` if a node with `node_option` is included in this filter.
    pub fn is_node_active(
        &self,
        node_option: Option<DesignOptionId>,
        options: &[DesignOption],
    ) -> bool {
        let Some(opt_id) = node_option else {
            return true;
        };

        if let Some(opt) = options.iter().find(|opt| opt.id == opt_id) {
            match self.active_options.get(&opt.set_id) {
                Some(&selected) => selected == opt_id,
                None => opt.is_primary,
            }
        } else {
            self.active_options
                .values()
                .any(|&selected| selected == opt_id)
        }
    }
}

/// Identifier for a named collaborative workset in a project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct WorksetId(
    /// Raw `u32` workset identifier.
    pub u32,
);

impl WorksetId {
    /// Default model workset (`0`).
    pub const DEFAULT: Self = Self(0);

    /// Shared datum levels and structural grids workset (`1`).
    pub const SHARED_LEVELS_AND_GRIDS: Self = Self(1);

    /// Creates a [`WorksetId`] from a raw `u32` identifier.
    #[inline]
    pub const fn new(id: u32) -> Self {
        Self(id)
    }

    /// Returns the raw `u32` identifier.
    #[inline]
    pub const fn get(self) -> u32 {
        self.0
    }
}

impl Default for WorksetId {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl fmt::Display for WorksetId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Named workset metadata controlling default loading and whole-workset ownership.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorksetDefinition {
    /// Stable workset identifier.
    pub id: WorksetId,
    /// Human-readable workset name (for example, `"Shared Levels and Grids"`).
    pub name: String,
    /// Whether this workset is loaded into RAM by default on project open.
    pub open_by_default: bool,
    /// Optional actor who currently holds exclusive whole-workset editability.
    pub editable_by: Option<ActorId>,
}

/// Selective-load policy determining which [`WorksetId`]s load into RAM on project open.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorksetLoadFilter {
    /// Load every workset regardless of `open_by_default`.
    All,
    /// Load only worksets where [`WorksetDefinition::open_by_default`] is `true`.
    #[default]
    OpenByDefault,
    /// Load only worksets explicitly listed in this set.
    Only(BTreeSet<WorksetId>),
    /// Load every workset except those listed in this set.
    AllExcept(BTreeSet<WorksetId>),
}

impl WorksetLoadFilter {
    /// Returns `true` if `workset_id` must be loaded under this filter.
    pub fn should_load(&self, workset_id: WorksetId, definitions: &[WorksetDefinition]) -> bool {
        match self {
            Self::All => true,
            Self::OpenByDefault => definitions
                .iter()
                .find(|def| def.id == workset_id)
                .is_none_or(|def| def.open_by_default),
            Self::Only(allowed) => allowed.contains(&workset_id),
            Self::AllExcept(excluded) => !excluded.contains(&workset_id),
        }
    }

    /// Resolves the ordered set of worksets from `definitions` that pass this filter.
    pub fn resolved_worksets(&self, definitions: &[WorksetDefinition]) -> BTreeSet<WorksetId> {
        definitions
            .iter()
            .filter(|def| self.should_load(def.id, definitions))
            .map(|def| def.id)
            .collect()
    }
}

/// Shared project-to-survey coordinate system definition with exact `f64` rigid transform.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SharedCoordinates {
    /// Optional EPSG Coordinate Reference System code (for example, `32632` for WGS 84 / UTM 32N).
    pub crs_epsg: Option<u32>,
    /// Project Base Point `[east, north, elev]` in internal project meters.
    pub project_base_point_m: [f64; 3],
    /// Survey Point `[east, north, elev]` in shared survey meters corresponding to the base point.
    pub survey_point_m: [f64; 3],
    /// Rotation from Project North (`+Y`) to True North in radians (counter-clockwise in XY).
    pub true_north_rad: f64,
}

impl Default for SharedCoordinates {
    fn default() -> Self {
        Self {
            crs_epsg: None,
            project_base_point_m: [0.0; 3],
            survey_point_m: [0.0; 3],
            true_north_rad: 0.0,
        }
    }
}

impl SharedCoordinates {
    /// Validates that all coordinate components and `true_north_rad` are finite `f64` values.
    pub fn validate(&self) -> Result<(), PigError> {
        for &v in &self.project_base_point_m {
            if !v.is_finite() {
                return Err(PigError::InvalidParameter(format!(
                    "SharedCoordinates.project_base_point_m must be finite, got {v}"
                )));
            }
        }
        for &v in &self.survey_point_m {
            if !v.is_finite() {
                return Err(PigError::InvalidParameter(format!(
                    "SharedCoordinates.survey_point_m must be finite, got {v}"
                )));
            }
        }
        if !self.true_north_rad.is_finite() {
            return Err(PigError::InvalidParameter(format!(
                "SharedCoordinates.true_north_rad must be finite, got {}",
                self.true_north_rad
            )));
        }
        Ok(())
    }

    /// Transforms an internal project point `p` (`[x, y, z]` meters) to shared survey coordinates.
    pub fn project_to_survey(&self, p: [f64; 3]) -> [f64; 3] {
        let dx = p[0] - self.project_base_point_m[0];
        let dy = p[1] - self.project_base_point_m[1];
        let dz = p[2] - self.project_base_point_m[2];
        let (sin_t, cos_t) = self.true_north_rad.sin_cos();
        let rx = cos_t * dx - sin_t * dy;
        let ry = sin_t * dx + cos_t * dy;
        [
            self.survey_point_m[0] + rx,
            self.survey_point_m[1] + ry,
            self.survey_point_m[2] + dz,
        ]
    }

    /// Transforms a shared survey point `s` (`[east, north, elev]` meters) back to project meters.
    pub fn survey_to_project(&self, s: [f64; 3]) -> [f64; 3] {
        let sx = s[0] - self.survey_point_m[0];
        let sy = s[1] - self.survey_point_m[1];
        let sz = s[2] - self.survey_point_m[2];
        let (sin_t, cos_t) = self.true_north_rad.sin_cos();
        let dx = cos_t * sx + sin_t * sy;
        let dy = -sin_t * sx + cos_t * sy;
        [
            self.project_base_point_m[0] + dx,
            self.project_base_point_m[1] + dy,
            self.project_base_point_m[2] + sz,
        ]
    }

    /// Acquires shared coordinates from a `host` model given this link's placement in host space.
    ///
    /// A point `p_link` in this link's internal project coordinates maps to host project
    /// coordinates via `p_host = link_offset_m + R_z(link_yaw_rad) * p_link`. After acquisition,
    /// `self.project_to_survey(p_link)` equals `host.project_to_survey(p_host)` for all points.
    pub fn acquire_from(
        &mut self,
        host: &SharedCoordinates,
        link_offset_m: [f64; 3],
        link_yaw_rad: f64,
    ) {
        let (sin_y, cos_y) = link_yaw_rad.sin_cos();
        let pbp = self.project_base_point_m;
        let pbp_in_host = [
            link_offset_m[0] + cos_y * pbp[0] - sin_y * pbp[1],
            link_offset_m[1] + sin_y * pbp[0] + cos_y * pbp[1],
            link_offset_m[2] + pbp[2],
        ];
        self.crs_epsg = host.crs_epsg;
        self.true_north_rad = host.true_north_rad + link_yaw_rad;
        self.survey_point_m = host.project_to_survey(pbp_in_host);
    }
}

/// Per-node BIM context metadata (phasing, design option membership, and named workset).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct NodeBimMeta {
    /// Construction phase creation and optional demolition lifecycle.
    #[serde(default)]
    pub phase: NodePhase,
    /// Optional design option membership (`None` denotes Main Model).
    #[serde(default)]
    pub design_option: Option<DesignOptionId>,
    /// Named workset owning this node.
    #[serde(default)]
    pub workset: WorksetId,
}

/// Project-wide BIM context persisted alongside a [`PigGraph`](crate::graph::PigGraph).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ProjectBimContext {
    /// Per-node BIM metadata keyed by [`NodeId`] (absent entries use [`NodeBimMeta::default`]).
    #[serde(default)]
    pub node_meta: BTreeMap<NodeId, NodeBimMeta>,
    /// Ordered construction phase definitions for the project.
    #[serde(default)]
    pub phases: Vec<PhaseDefinition>,
    /// Design option definitions grouped by [`DesignOptionSetId`].
    #[serde(default)]
    pub design_options: Vec<DesignOption>,
    /// Named workset definitions for collaborative partitioning and selective loading.
    #[serde(default)]
    pub worksets: Vec<WorksetDefinition>,
    /// Shared project-to-survey coordinate system definition.
    #[serde(default)]
    pub shared_coords: SharedCoordinates,
    /// Per-node PBR material overrides keyed by [`NodeId`].
    #[serde(default)]
    pub material_overrides: BTreeMap<NodeId, PbrMaterialSpec>,
}

impl ProjectBimContext {
    /// Returns `true` when all project BIM metadata is empty/default.
    pub fn is_default(&self) -> bool {
        self.node_meta.is_empty()
            && self.phases.is_empty()
            && self.design_options.is_empty()
            && self.worksets.is_empty()
            && self.shared_coords == SharedCoordinates::default()
            && self.material_overrides.is_empty()
    }
}

/// Combined view/BOQ filter over phasing, design options, and named worksets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewBimFilter {
    /// Active phase of the view or BOQ.
    pub view_phase: PhaseId,
    /// Phase filter applied to elements in the view.
    #[serde(default)]
    pub phase_filter: PhaseFilter,
    /// Active design option overrides per option set.
    #[serde(default)]
    pub design_options: DesignOptionFilter,
    /// Workset visibility/load filter.
    #[serde(default)]
    pub workset_filter: WorksetLoadFilter,
}

impl Default for ViewBimFilter {
    fn default() -> Self {
        Self {
            view_phase: PhaseId::NEW_CONSTRUCTION,
            phase_filter: PhaseFilter::ShowAll,
            design_options: DesignOptionFilter::default(),
            workset_filter: WorksetLoadFilter::All,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{
        DesignOption, DesignOptionFilter, DesignOptionId, DesignOptionSetId, ElementPhase,
        NodePhase, PhaseDefinition, PhaseFilter, PhaseGraphicStatus, PhaseId, SharedCoordinates,
        WorksetDefinition, WorksetId, WorksetLoadFilter, default_phases, evaluate_phase_status,
        phases_overlap,
    };
    use crate::error::PigError;
    use crate::ids::ActorId;

    #[test]
    fn phasing_matrix_covers_all_states_and_filters() {
        let mut phases = default_phases();
        phases.push(PhaseDefinition {
            id: PhaseId(2),
            name: "Phase 2 Expansion".to_owned(),
            sequence: 2,
        });

        let existing = NodePhase {
            created: PhaseId::EXISTING,
            demolished: None,
        };
        let demolished = NodePhase {
            created: PhaseId::EXISTING,
            demolished: Some(PhaseId::NEW_CONSTRUCTION),
        };
        let new_elem = NodePhase {
            created: PhaseId::NEW_CONSTRUCTION,
            demolished: None,
        };
        let temporary = NodePhase {
            created: PhaseId::NEW_CONSTRUCTION,
            demolished: Some(PhaseId::NEW_CONSTRUCTION),
        };
        let future = NodePhase {
            created: PhaseId(2),
            demolished: None,
        };
        let demolished_before_view = NodePhase {
            created: PhaseId::EXISTING,
            demolished: Some(PhaseId::EXISTING),
        };

        let view = PhaseId::NEW_CONSTRUCTION;

        // ShowAll
        assert_eq!(
            evaluate_phase_status(&existing, view, PhaseFilter::ShowAll, &phases),
            PhaseGraphicStatus::Existing
        );
        assert_eq!(
            evaluate_phase_status(&demolished, view, PhaseFilter::ShowAll, &phases),
            PhaseGraphicStatus::Demolished
        );
        assert_eq!(
            evaluate_phase_status(&new_elem, view, PhaseFilter::ShowAll, &phases),
            PhaseGraphicStatus::New
        );
        assert_eq!(
            evaluate_phase_status(&temporary, view, PhaseFilter::ShowAll, &phases),
            PhaseGraphicStatus::Temporary
        );
        assert_eq!(
            evaluate_phase_status(&future, view, PhaseFilter::ShowAll, &phases),
            PhaseGraphicStatus::Hidden
        );
        assert_eq!(
            evaluate_phase_status(&demolished_before_view, view, PhaseFilter::ShowAll, &phases),
            PhaseGraphicStatus::Hidden
        );

        // ShowPreviousAndDemo
        assert_eq!(
            evaluate_phase_status(&existing, view, PhaseFilter::ShowPreviousAndDemo, &phases),
            PhaseGraphicStatus::Existing
        );
        assert_eq!(
            evaluate_phase_status(&demolished, view, PhaseFilter::ShowPreviousAndDemo, &phases),
            PhaseGraphicStatus::Demolished
        );
        assert_eq!(
            evaluate_phase_status(&new_elem, view, PhaseFilter::ShowPreviousAndDemo, &phases),
            PhaseGraphicStatus::Hidden
        );
        assert_eq!(
            evaluate_phase_status(&temporary, view, PhaseFilter::ShowPreviousAndDemo, &phases),
            PhaseGraphicStatus::Hidden
        );

        // ShowPreviousAndNew
        assert_eq!(
            evaluate_phase_status(&existing, view, PhaseFilter::ShowPreviousAndNew, &phases),
            PhaseGraphicStatus::Existing
        );
        assert_eq!(
            evaluate_phase_status(&demolished, view, PhaseFilter::ShowPreviousAndNew, &phases),
            PhaseGraphicStatus::Hidden
        );
        assert_eq!(
            evaluate_phase_status(&new_elem, view, PhaseFilter::ShowPreviousAndNew, &phases),
            PhaseGraphicStatus::New
        );
        assert_eq!(
            evaluate_phase_status(&temporary, view, PhaseFilter::ShowPreviousAndNew, &phases),
            PhaseGraphicStatus::Hidden
        );

        // ShowNewOnly
        assert_eq!(
            evaluate_phase_status(&existing, view, PhaseFilter::ShowNewOnly, &phases),
            PhaseGraphicStatus::Hidden
        );
        assert_eq!(
            evaluate_phase_status(&demolished, view, PhaseFilter::ShowNewOnly, &phases),
            PhaseGraphicStatus::Hidden
        );
        assert_eq!(
            evaluate_phase_status(&new_elem, view, PhaseFilter::ShowNewOnly, &phases),
            PhaseGraphicStatus::New
        );
        assert_eq!(
            evaluate_phase_status(&temporary, view, PhaseFilter::ShowNewOnly, &phases),
            PhaseGraphicStatus::Hidden
        );

        // ShowComplete
        assert_eq!(
            evaluate_phase_status(&existing, view, PhaseFilter::ShowComplete, &phases),
            PhaseGraphicStatus::Existing
        );
        assert_eq!(
            evaluate_phase_status(&demolished, view, PhaseFilter::ShowComplete, &phases),
            PhaseGraphicStatus::Hidden
        );
        assert_eq!(
            evaluate_phase_status(&new_elem, view, PhaseFilter::ShowComplete, &phases),
            PhaseGraphicStatus::New
        );
        assert_eq!(
            evaluate_phase_status(&temporary, view, PhaseFilter::ShowComplete, &phases),
            PhaseGraphicStatus::Hidden
        );
    }

    #[test]
    fn design_option_filter_includes_main_model_and_selected_option_only() {
        let facade_set = DesignOptionSetId(1);
        let opt_a = DesignOptionId(10);
        let opt_b = DesignOptionId(11);
        let options = vec![
            DesignOption {
                id: opt_a,
                set_id: facade_set,
                name: "Option A - Curtain Wall".to_owned(),
                is_primary: true,
            },
            DesignOption {
                id: opt_b,
                set_id: facade_set,
                name: "Option B - Precast".to_owned(),
                is_primary: false,
            },
        ];

        // Default filter selects primary (Option A) + Main Model.
        let default_filter = DesignOptionFilter::new();
        assert!(default_filter.is_node_active(None, &options));
        assert!(default_filter.is_node_active(Some(opt_a), &options));
        assert!(!default_filter.is_node_active(Some(opt_b), &options));

        // Explicit override to Option B selects Option B + Main Model, excluding Option A.
        let opt_b_filter = DesignOptionFilter::new().with_active(facade_set, opt_b);
        assert!(opt_b_filter.is_node_active(None, &options));
        assert!(!opt_b_filter.is_node_active(Some(opt_a), &options));
        assert!(opt_b_filter.is_node_active(Some(opt_b), &options));
    }

    #[test]
    fn workset_load_filter_selectively_loads_worksets() {
        let worksets = vec![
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
                editable_by: Some(ActorId::new("bim-manager")),
            },
            WorksetDefinition {
                id: WorksetId(2),
                name: "Heavy MEP Fabrication".to_owned(),
                open_by_default: false,
                editable_by: None,
            },
        ];

        assert_eq!(
            WorksetLoadFilter::OpenByDefault.resolved_worksets(&worksets),
            BTreeSet::from([WorksetId::DEFAULT, WorksetId::SHARED_LEVELS_AND_GRIDS])
        );
        assert_eq!(
            WorksetLoadFilter::All.resolved_worksets(&worksets),
            BTreeSet::from([
                WorksetId::DEFAULT,
                WorksetId::SHARED_LEVELS_AND_GRIDS,
                WorksetId(2),
            ])
        );
        assert_eq!(
            WorksetLoadFilter::Only(BTreeSet::from([WorksetId(2)])).resolved_worksets(&worksets),
            BTreeSet::from([WorksetId(2)])
        );
        assert_eq!(
            WorksetLoadFilter::AllExcept(BTreeSet::from([WorksetId(2)]))
                .resolved_worksets(&worksets),
            BTreeSet::from([WorksetId::DEFAULT, WorksetId::SHARED_LEVELS_AND_GRIDS])
        );
    }

    #[test]
    fn shared_coordinates_roundtrip_and_acquire_from_exact() -> Result<(), PigError> {
        let local_site = SharedCoordinates {
            crs_epsg: Some(32632),
            project_base_point_m: [12.5, -7.25, 1.5],
            survey_point_m: [1_234.567, 2_345.678, 42.3],
            true_north_rad: 0.483_721_9,
        };
        local_site.validate()?;

        let sample_points = [
            [0.0, 0.0, 0.0],
            [12.5, -7.25, 1.5],
            [125.75, -88.125, 34.2],
            [-450.0, 912.33, -6.5],
        ];
        for p in sample_points {
            let s = local_site.project_to_survey(p);
            let p_back = local_site.survey_to_project(s);
            for axis in 0..3 {
                let err = (p_back[axis] - p[axis]).abs();
                assert!(
                    err < 1e-12,
                    "local axis {axis} round-trip error {err} exceeded 1e-12 m"
                );
            }
        }

        // Full UTM coordinates (~5.3e6 m): IEEE-754 f64 ULP floor is ~1e-9 m (sub-nanometer).
        let host = SharedCoordinates {
            crs_epsg: Some(32632),
            project_base_point_m: [12.5, -7.25, 1.5],
            survey_point_m: [500_123.456, 5_320_987.654, 42.3],
            true_north_rad: 0.483_721_9,
        };
        host.validate()?;
        for p in sample_points {
            let s = host.project_to_survey(p);
            let p_back = host.survey_to_project(s);
            for axis in 0..3 {
                let err = (p_back[axis] - p[axis]).abs();
                assert!(
                    err < 1e-9,
                    "UTM axis {axis} round-trip error {err} exceeded 1e-9 m"
                );
            }
        }

        // Acquire coordinates into a linked discipline model with non-zero PBP, offset, and yaw.
        let mut link = SharedCoordinates {
            crs_epsg: None,
            project_base_point_m: [3.0, -2.0, 0.5],
            survey_point_m: [0.0, 0.0, 0.0],
            true_north_rad: 0.0,
        };
        let link_offset_m = [45.0, 18.5, 4.0];
        let link_yaw_rad = 0.725;
        link.acquire_from(&host, link_offset_m, link_yaw_rad);
        assert_eq!(link.crs_epsg, Some(32632));

        let (sin_y, cos_y) = link_yaw_rad.sin_cos();
        for p_link in sample_points {
            let p_host = [
                link_offset_m[0] + cos_y * p_link[0] - sin_y * p_link[1],
                link_offset_m[1] + sin_y * p_link[0] + cos_y * p_link[1],
                link_offset_m[2] + p_link[2],
            ];
            let s_via_link = link.project_to_survey(p_link);
            let s_via_host = host.project_to_survey(p_host);
            for axis in 0..3 {
                let err = (s_via_link[axis] - s_via_host[axis]).abs();
                assert!(
                    err < 1e-9,
                    "acquired survey axis {axis} error {err} exceeded tolerance"
                );
            }
        }

        let bad = SharedCoordinates {
            true_north_rad: f64::NAN,
            ..SharedCoordinates::default()
        };
        assert!(matches!(bad.validate(), Err(PigError::InvalidParameter(_))));
        Ok(())
    }

    #[test]
    fn phases_overlap_detects_demolition_void_freeing_and_concurrent_conflicts() {
        let mut phases = default_phases();
        phases.push(PhaseDefinition {
            id: PhaseId(2),
            name: "Renovation".to_owned(),
            sequence: 2,
        });

        let existing_standing = ElementPhase {
            created: PhaseId::EXISTING,
            demolished: None,
        };
        let existing_demo_in_new = ElementPhase {
            created: PhaseId::EXISTING,
            demolished: Some(PhaseId::NEW_CONSTRUCTION),
        };
        let new_elem = ElementPhase {
            created: PhaseId::NEW_CONSTRUCTION,
            demolished: None,
        };
        let future_elem = ElementPhase {
            created: PhaseId(2),
            demolished: None,
        };

        assert!(phases_overlap(&existing_standing, &new_elem, &phases));
        assert!(phases_overlap(&new_elem, &new_elem, &phases));
        assert!(!phases_overlap(&existing_demo_in_new, &new_elem, &phases));
        assert!(!phases_overlap(&new_elem, &existing_demo_in_new, &phases));
        assert!(!phases_overlap(
            &existing_demo_in_new,
            &future_elem,
            &phases
        ));
        assert!(phases_overlap(
            &existing_demo_in_new,
            &existing_standing,
            &phases
        ));
    }
}
