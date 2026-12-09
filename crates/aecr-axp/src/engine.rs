//! Single-authority headless BIM session engine with synchronous `RwLock<BimWorld>`,
//! atomic revision counter, undo/redo history, camera command queue, and 10 live
//! `state://*` URI snapshot builders.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use aecr::coordination::{ClashSession, ClashStatus};
use aecr::timeliner::{ScheduleTask, TaskKind, TimeLinerSchedule};
use aecr_ai::{DiffReviewStatus, SpatialDiffSession};
use aecr_civil::{CivilSewerageSummary, CivilSiteSummary, SewerCodePreset};
use aecr_codes::ComplianceReport;
use aecr_cost::{BoqDocument, CurrencyCode, RateBook, RegionCode};
use aecr_pig::{
    ActorId, Command, CommandBus, CommandRecord, ContentHash, ElementGuid, NodeId, NodeKind,
    NodePayload, PigNode, VerificationPipeline, VerificationState,
};
use axp_core::HostStateStore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::error::AecrAxpError;
use crate::workflows::{MAX_WORKSPACE_FILES, list_workspace_files_in_root};

/// State URI for project summary metadata (title, revision, element count, staged diffs).
pub const STATE_URI_PROJECT_SUMMARY: &str = "state://project/summary";
/// State URI for active viewport/browser selection snapshot.
pub const STATE_URI_SELECTION_ACTIVE: &str = "state://selection/active";
/// State URI for active viewport camera and projection snapshot.
pub const STATE_URI_VIEWPORT_CAMERA: &str = "state://viewport/camera";
/// State URI for document command history and undo/redo depth.
pub const STATE_URI_DOCUMENT_HISTORY: &str = "state://document/history";
/// State URI for multi-discipline coordination and clash summary.
pub const STATE_URI_COORDINATION_SUMMARY: &str = "state://coordination/summary";
/// State URI for deterministic 3-tier verification diagnostics summary.
pub const STATE_URI_VERIFICATION_STATUS: &str = "state://verification/status";
/// State URI for 4D/5D construction TimeLiner status.
pub const STATE_URI_TIMELINER_STATUS: &str = "state://timeliner/status";
/// State URI for civil site terrain, corridor, stormwater, and sanitary sewerage summary.
pub const STATE_URI_CIVIL_SUMMARY: &str = "state://civil/summary";
/// State URI for 2D drawing sheet review readiness summary.
pub const STATE_URI_DRAWING_REVIEW: &str = "state://drawing/review";
/// State URI for bounded symlink-safe workspace file discovery.
pub const STATE_URI_WORKSPACE_FILES: &str = "state://workspace/files";

/// Canonical list of all 10 live `HostStateStore` URIs published by [`BimSessionEngine`].
pub const AEC_STATE_URIS: &[&str] = &[
    STATE_URI_PROJECT_SUMMARY,
    STATE_URI_SELECTION_ACTIVE,
    STATE_URI_VIEWPORT_CAMERA,
    STATE_URI_DOCUMENT_HISTORY,
    STATE_URI_COORDINATION_SUMMARY,
    STATE_URI_VERIFICATION_STATUS,
    STATE_URI_TIMELINER_STATUS,
    STATE_URI_CIVIL_SUMMARY,
    STATE_URI_DRAWING_REVIEW,
    STATE_URI_WORKSPACE_FILES,
];

const ENGINE_EVENT_CHANNEL_CAPACITY: usize = 256;

/// Camera command queued by deterministic tools or AI agents for viewport consumption.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CameraCommand {
    /// Set explicit 3D camera eye, target, and up vectors in meters.
    SetOrbit {
        /// Camera eye position `[x, y, z]` in meters.
        eye_m: [f64; 3],
        /// Camera look-at target `[x, y, z]` in meters.
        target_m: [f64; 3],
        /// World up vector.
        up: [f64; 3],
        /// Human-readable view label (for example `"Isometric"` or `"South-East"`).
        label: String,
    },
    /// Jump to a standard architectural preset (`"iso"`, `"top"`, `"front"`, `"right"`, `"left"`, `"back"`).
    Preset {
        /// Preset slug.
        name: String,
    },
    /// Auto-frame the camera around built solid geometry first (ignoring far datum planes).
    FitBuiltGeometry {
        /// Framing margin multiplier (`>= 1.0`, default `1.25`).
        margin_ratio: f64,
    },
    /// Frame one or more specific PIG nodes by identifier.
    FocusNodes {
        /// Node IDs to frame.
        node_ids: Vec<u64>,
    },
}

/// Active viewport camera, projection, level, and unit snapshot published to `state://viewport/camera`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActiveViewSnapshot {
    /// Active view slug (`"3d"`, `"plan"`, `"section"`, `"civil"`, `"drawing"`).
    pub active_view: String,
    /// Human-readable camera label (`"Isometric"`, `"Top"`, `"Front"`, etc.).
    pub camera_label: String,
    /// Camera eye position `[x, y, z]` in meters.
    pub eye_m: [f64; 3],
    /// Camera target position `[x, y, z]` in meters.
    pub target_m: [f64; 3],
    /// Camera up vector.
    pub up: [f64; 3],
    /// Projection mode (`"Perspective"` or `"Orthographic"`).
    pub projection: String,
    /// Active storey level name for authoring and plan cuts.
    pub active_level: String,
    /// Active display unit system (`"m"`, `"mm"`, `"ft"`).
    pub display_units: String,
}

impl Default for ActiveViewSnapshot {
    fn default() -> Self {
        Self {
            active_view: "3d".to_owned(),
            camera_label: "Isometric".to_owned(),
            eye_m: [26.0, -18.0, 18.0],
            target_m: [9.0, 6.0, 2.0],
            up: [0.0, 0.0, 1.0],
            projection: "Perspective".to_owned(),
            active_level: "Level 01".to_owned(),
            display_units: "m".to_owned(),
        }
    }
}

/// Single atomic command-history frame recorded alongside the PIG [`CommandBus`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    /// Human-readable description of the atomic operation or batch.
    pub label: String,
    /// Engine revision prior to applying this frame.
    pub pre_revision: u64,
    /// Engine revision after applying this frame.
    pub post_revision: u64,
    /// Number of PIG commands applied atomically in this frame.
    pub command_count: usize,
    /// Sorted node identifiers touched by this frame.
    pub affected_nodes: Vec<u64>,
}

/// Paired undo/redo metadata stack mirroring [`CommandBus`] atomic undo/redo frames.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandHistory {
    undo_entries: Vec<HistoryEntry>,
    redo_entries: Vec<HistoryEntry>,
}

impl CommandHistory {
    /// Creates an empty [`CommandHistory`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Pushes a newly committed atomic frame onto the undo stack and clears redo.
    pub fn record(&mut self, entry: HistoryEntry) {
        self.undo_entries.push(entry);
        self.redo_entries.clear();
    }

    /// Moves the top undo entry to the redo stack.
    pub fn pop_undo(&mut self) -> Option<HistoryEntry> {
        let entry = self.undo_entries.pop()?;
        self.redo_entries.push(entry.clone());
        Some(entry)
    }

    /// Moves the top redo entry back onto the undo stack.
    pub fn pop_redo(&mut self) -> Option<HistoryEntry> {
        let entry = self.redo_entries.pop()?;
        self.undo_entries.push(entry.clone());
        Some(entry)
    }

    /// Number of undoable frames.
    #[must_use]
    pub fn undo_depth(&self) -> usize {
        self.undo_entries.len()
    }

    /// Number of redoable frames.
    #[must_use]
    pub fn redo_depth(&self) -> usize {
        self.redo_entries.len()
    }

    /// Returns the ordered undo entries (oldest first).
    #[must_use]
    pub fn undo_entries(&self) -> &[HistoryEntry] {
        &self.undo_entries
    }

    /// Returns the ordered redo entries (oldest redo first).
    #[must_use]
    pub fn redo_entries(&self) -> &[HistoryEntry] {
        &self.redo_entries
    }
}

/// Non-mutating dry-run preview of a candidate atomic batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DryRunPreview {
    /// Human-readable operation label.
    pub label: String,
    /// Current engine revision before commit.
    pub current_revision: u64,
    /// Number of PIG commands validated in the preview.
    pub command_count: usize,
    /// Sorted node identifiers added by the batch.
    pub added_nodes: Vec<u64>,
    /// Sorted node identifiers modified by the batch.
    pub modified_nodes: Vec<u64>,
    /// Sorted node identifiers removed by the batch.
    pub removed_nodes: Vec<u64>,
}

/// Result returned after committing an atomic mutation batch to [`BimSessionEngine`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitOutcome {
    /// Human-readable operation label.
    pub label: String,
    /// Authoritative revision before the commit.
    pub pre_revision: u64,
    /// Authoritative revision after the commit.
    pub post_revision: u64,
    /// Canonical revision tag (`"rev-<N>-d<G>"`).
    pub revision_tag: String,
    /// Number of PIG commands applied atomically in one undo frame.
    pub command_count: usize,
    /// Sorted node identifiers touched by the commit.
    pub affected_nodes: Vec<u64>,
}

/// Broadcast event emitted by [`BimSessionEngine`] when authoritative BIM state changes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EngineEvent {
    /// Document revision incremented after a commit, undo, or redo.
    RevisionChanged {
        /// New authoritative engine revision.
        revision: u64,
        /// Concise summary of the change.
        summary: String,
    },
    /// Active selection changed.
    SelectionChanged {
        /// Selected element identifiers (node IDs or GUID strings).
        selected_ids: Vec<String>,
    },
    /// A camera command was queued for the viewport.
    CameraQueued {
        /// Queued camera command.
        command: CameraCommand,
    },
    /// Spatial Diff staging session changed.
    DiffSessionChanged {
        /// Authoritative engine revision.
        revision: u64,
        /// Number of pending review groups.
        pending_groups: usize,
    },
}

/// Authoritative in-memory BIM domain world guarded by [`BimSessionEngine`]'s `RwLock`.
#[derive(Debug, Clone)]
pub struct BimWorld {
    /// Project display title.
    pub project_title: String,
    /// Transactional Parametric Intent Graph Command Bus.
    pub bus: CommandBus,
    /// Spatial Diff review session for staged AI/engineering proposals.
    pub diff_session: SpatialDiffSession,
    /// 3-tier verification pipeline and diagnostic records.
    pub verification: VerificationPipeline,
    /// Latest statutory code compliance report, if evaluated.
    pub code_report: Option<ComplianceReport>,
    /// Multi-discipline coordination clash session.
    pub clash_session: ClashSession,
    /// 4D/5D construction schedule.
    pub timeliner: TimeLinerSchedule,
    /// Active 4D simulation day.
    pub timeliner_day: f64,
    /// Whether 4D playback is active.
    pub timeliner_playing: bool,
    /// 5D cost rate book.
    pub rate_book: RateBook,
    /// Active cost region code.
    pub region: RegionCode,
    /// Latest compiled 5D Bill of Quantities document, if available.
    pub boq: Option<BoqDocument>,
    /// Atomic undo/redo command history metadata.
    pub history: CommandHistory,
    /// Optional civil site KPI summary.
    pub civil_summary: Option<CivilSiteSummary>,
    /// Optional sanitary sewerage KPI summary.
    pub sewerage_summary: Option<CivilSewerageSummary>,
    /// Active sanitary sewerage design code preset.
    pub sewer_code_preset: SewerCodePreset,
    /// Queued camera commands awaiting viewport execution.
    pub camera_queue: VecDeque<CameraCommand>,
    /// Latest active viewport camera and projection snapshot.
    pub active_view: ActiveViewSnapshot,
    /// Active selected element identifiers (stringified node IDs or GUIDs).
    pub selected_ids: Vec<String>,
    /// Optional workspace root for symlink-safe file discovery.
    pub workspace_root: Option<PathBuf>,
    /// Optional raw loaded IFC STEP bytes retained for read-only IDS validation and inspection.
    pub loaded_ifc_bytes: Option<Arc<[u8]>>,
    /// Active placement level name.
    pub placement_level_name: String,
}

impl BimWorld {
    /// Creates an empty [`BimWorld`] with default rate book and empty graph.
    #[must_use]
    pub fn blank(project_title: impl Into<String>) -> Self {
        let rate_book = RateBook::builtin_pack("iso/generic").unwrap_or_else(|_| RateBook {
            pack_id: "iso/generic".to_owned(),
            edition: "2026".to_owned(),
            citation: "ISO Generic SI".to_owned(),
            currency: CurrencyCode("USD".to_owned()),
            region_factors_bps: std::collections::BTreeMap::new(),
            items: std::collections::BTreeMap::new(),
        });
        Self {
            project_title: project_title.into(),
            bus: CommandBus::new(),
            diff_session: SpatialDiffSession::new(),
            verification: VerificationPipeline::new(),
            code_report: None,
            clash_session: ClashSession::new(),
            timeliner: TimeLinerSchedule::default(),
            timeliner_day: 0.0,
            timeliner_playing: false,
            rate_book,
            region: RegionCode::default_region(),
            boq: None,
            history: CommandHistory::new(),
            civil_summary: None,
            sewerage_summary: None,
            sewer_code_preset: SewerCodePreset::default(),
            camera_queue: VecDeque::new(),
            active_view: ActiveViewSnapshot::default(),
            selected_ids: Vec::new(),
            workspace_root: None,
            loaded_ifc_bytes: None,
            placement_level_name: "Level 01".to_owned(),
        }
    }

    /// Creates a seeded reference BIM project (`"Meridian Office"`) containing levels,
    /// structural grids, exterior walls, structural columns, slab, beams, and a baseline
    /// 4D schedule so headless tools, renders, and audits work immediately.
    #[must_use]
    pub fn seeded_demo() -> Self {
        let mut world = Self::blank("Meridian Office");
        let commands = vec![
            Command::UpsertNode {
                node: make_node(
                    1,
                    "Level 01",
                    NodeKind::Datum,
                    Vec::new(),
                    NodePayload::Level {
                        elevation_m: 0.0,
                        name: "Level 01".to_owned(),
                    },
                ),
            },
            Command::UpsertNode {
                node: make_node(
                    2,
                    "Level 02",
                    NodeKind::Datum,
                    Vec::new(),
                    NodePayload::Level {
                        elevation_m: 3.6,
                        name: "Level 02".to_owned(),
                    },
                ),
            },
            Command::UpsertNode {
                node: make_node(
                    3,
                    "Grid A",
                    NodeKind::Datum,
                    Vec::new(),
                    NodePayload::GridAxis {
                        start: [0.0, -1.5],
                        end: [0.0, 13.5],
                        label: "A".to_owned(),
                    },
                ),
            },
            Command::UpsertNode {
                node: make_node(
                    4,
                    "Grid B",
                    NodeKind::Datum,
                    Vec::new(),
                    NodePayload::GridAxis {
                        start: [18.0, -1.5],
                        end: [18.0, 13.5],
                        label: "B".to_owned(),
                    },
                ),
            },
            Command::UpsertNode {
                node: make_node(
                    5,
                    "Grid 1",
                    NodeKind::Datum,
                    Vec::new(),
                    NodePayload::GridAxis {
                        start: [-1.5, 0.0],
                        end: [19.5, 0.0],
                        label: "1".to_owned(),
                    },
                ),
            },
            Command::UpsertNode {
                node: make_node(
                    6,
                    "Grid 2",
                    NodeKind::Datum,
                    Vec::new(),
                    NodePayload::GridAxis {
                        start: [-1.5, 12.0],
                        end: [19.5, 12.0],
                        label: "2".to_owned(),
                    },
                ),
            },
            Command::UpsertNode {
                node: make_node(
                    10,
                    "Ground Floor Slab",
                    NodeKind::SolidFeature,
                    vec![NodeId(1)],
                    NodePayload::BoxSolid {
                        origin: [0.0, 0.0, -0.25],
                        size: [18.0, 12.0, 0.25],
                    },
                ),
            },
            Command::UpsertNode {
                node: make_node(
                    11,
                    "South Exterior Wall",
                    NodeKind::SolidFeature,
                    vec![NodeId(1)],
                    NodePayload::BoxSolid {
                        origin: [0.0, 0.0, 0.0],
                        size: [18.0, 0.25, 3.6],
                    },
                ),
            },
            Command::UpsertNode {
                node: make_node(
                    12,
                    "North Exterior Wall",
                    NodeKind::SolidFeature,
                    vec![NodeId(1)],
                    NodePayload::BoxSolid {
                        origin: [0.0, 11.75, 0.0],
                        size: [18.0, 0.25, 3.6],
                    },
                ),
            },
            Command::UpsertNode {
                node: make_node(
                    13,
                    "West Exterior Wall",
                    NodeKind::SolidFeature,
                    vec![NodeId(1)],
                    NodePayload::BoxSolid {
                        origin: [0.0, 0.25, 0.0],
                        size: [0.25, 11.5, 3.6],
                    },
                ),
            },
            Command::UpsertNode {
                node: make_node(
                    14,
                    "East Exterior Wall",
                    NodeKind::SolidFeature,
                    vec![NodeId(1)],
                    NodePayload::BoxSolid {
                        origin: [17.75, 0.25, 0.0],
                        size: [0.25, 11.5, 3.6],
                    },
                ),
            },
            Command::UpsertNode {
                node: make_node(
                    15,
                    "Column C1",
                    NodeKind::SolidFeature,
                    vec![NodeId(1)],
                    NodePayload::BoxSolid {
                        origin: [5.8, 5.8, 0.0],
                        size: [0.4, 0.4, 3.6],
                    },
                ),
            },
            Command::UpsertNode {
                node: make_node(
                    16,
                    "Column C2",
                    NodeKind::SolidFeature,
                    vec![NodeId(1)],
                    NodePayload::BoxSolid {
                        origin: [11.8, 5.8, 0.0],
                        size: [0.4, 0.4, 3.6],
                    },
                ),
            },
            Command::UpsertNode {
                node: make_node(
                    17,
                    "Primary Beam B1",
                    NodeKind::SolidFeature,
                    vec![NodeId(2)],
                    NodePayload::BoxSolid {
                        origin: [0.25, 5.85, 3.1],
                        size: [17.5, 0.30, 0.50],
                    },
                ),
            },
            Command::UpsertNode {
                node: make_node(
                    18,
                    "Main Entry Door",
                    NodeKind::Opening,
                    vec![NodeId(11)],
                    NodePayload::BoxSolid {
                        origin: [8.4, 0.0, 0.0],
                        size: [1.2, 0.25, 2.2],
                    },
                ),
            },
        ];

        let _ = world
            .bus
            .apply_batch(ActorId::new("seed"), now_unix_ns(), commands);

        world.timeliner.tasks.push(ScheduleTask {
            id: "T-01".to_owned(),
            wbs: "1.1".to_owned(),
            name: "Substructure & Ground Slab".to_owned(),
            duration_days: 14.0,
            planned_start_day: 0.0,
            planned_end_day: 14.0,
            dependencies: Vec::new(),
            task_kind: TaskKind::Construct,
            planned_cost: 42_000.0,
            attached_guids: Vec::new(),
            rule_match: Some("Slab".to_owned()),
        });
        world.timeliner.tasks.push(ScheduleTask {
            id: "T-02".to_owned(),
            wbs: "1.2".to_owned(),
            name: "Level 01 Walls & Columns".to_owned(),
            duration_days: 21.0,
            planned_start_day: 14.0,
            planned_end_day: 35.0,
            dependencies: Vec::new(),
            task_kind: TaskKind::Construct,
            planned_cost: 68_500.0,
            attached_guids: Vec::new(),
            rule_match: Some("Wall".to_owned()),
        });

        world
    }

    /// Computes the next unused [`NodeId`] across both the live graph and pending Spatial Diffs.
    #[must_use]
    pub fn next_free_node_id(&self) -> NodeId {
        let graph_max = self
            .bus
            .graph()
            .nodes()
            .keys()
            .map(|id| id.0)
            .max()
            .unwrap_or(100);
        let diff_max = self
            .diff_session
            .groups()
            .iter()
            .flat_map(|g| g.added_nodes.iter())
            .map(|id| id.0)
            .max()
            .unwrap_or(100);
        NodeId(graph_max.max(diff_max).saturating_add(1))
    }

    /// Computes the world-space AABB `([min_x, min_y, min_z], [max_x, max_y, max_z])` of
    /// built solid geometry first (`SolidFeature`, `Opening`, `Space`), falling back to
    /// datum grid axes only when no solid geometry exists.
    #[must_use]
    pub fn built_geometry_bounds(&self) -> Option<([f64; 3], [f64; 3])> {
        let mut min = [f64::INFINITY; 3];
        let mut max = [f64::NEG_INFINITY; 3];
        let mut found_solid = false;

        for node in self.bus.graph().nodes().values() {
            if !matches!(
                node.kind,
                NodeKind::SolidFeature | NodeKind::Opening | NodeKind::Space
            ) {
                continue;
            }
            match &node.payload {
                NodePayload::BoxSolid { origin, size } => {
                    found_solid = true;
                    for i in 0..3 {
                        let a = origin[i];
                        let b = origin[i] + size[i];
                        min[i] = min[i].min(a.min(b));
                        max[i] = max[i].max(a.max(b));
                    }
                }
                NodePayload::CylinderSolid {
                    origin,
                    radius,
                    height,
                    ..
                } => {
                    found_solid = true;
                    min[0] = min[0].min(origin[0] - radius.abs());
                    max[0] = max[0].max(origin[0] + radius.abs());
                    min[1] = min[1].min(origin[1] - radius.abs());
                    max[1] = max[1].max(origin[1] + radius.abs());
                    min[2] = min[2].min(origin[2].min(origin[2] + height));
                    max[2] = max[2].max(origin[2].max(origin[2] + height));
                }
                _ => {}
            }
        }

        if found_solid {
            return Some((min, max));
        }

        // Fallback to grid axes if no built solids exist yet.
        let mut found_grid = false;
        for node in self.bus.graph().nodes().values() {
            if let NodePayload::GridAxis { start, end, .. } = &node.payload {
                found_grid = true;
                min[0] = min[0].min(start[0].min(end[0]));
                max[0] = max[0].max(start[0].max(end[0]));
                min[1] = min[1].min(start[1].min(end[1]));
                max[1] = max[1].max(start[1].max(end[1]));
                min[2] = min[2].min(0.0);
                max[2] = max[2].max(3.6);
            }
        }
        if found_grid { Some((min, max)) } else { None }
    }
}

/// Authoritative thread-safe BIM session engine shared across AXP providers, workflows,
/// CLI commands, and desktop UI clients.
pub struct BimSessionEngine {
    world: Arc<RwLock<BimWorld>>,
    revision: AtomicU64,
    events_tx: broadcast::Sender<EngineEvent>,
}

impl std::fmt::Debug for BimSessionEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BimSessionEngine")
            .field("revision", &self.revision.load(Ordering::Acquire))
            .finish_non_exhaustive()
    }
}

impl BimSessionEngine {
    /// Creates a new [`BimSessionEngine`] from an explicit [`BimWorld`].
    #[must_use]
    pub fn from_world(world: BimWorld) -> Self {
        let initial_rev = world.bus.graph().revision().0;
        let (events_tx, _rx) = broadcast::channel(ENGINE_EVENT_CHANNEL_CAPACITY);
        Self {
            world: Arc::new(RwLock::new(world)),
            revision: AtomicU64::new(initial_rev),
            events_tx,
        }
    }

    /// Creates a blank [`BimSessionEngine`] with the given project title.
    #[must_use]
    pub fn new_blank(project_title: impl Into<String>) -> Self {
        Self::from_world(BimWorld::blank(project_title))
    }

    /// Creates a seeded reference [`BimSessionEngine`] (`"Meridian Office"`).
    #[must_use]
    pub fn new_seeded_demo() -> Self {
        Self::from_world(BimWorld::seeded_demo())
    }

    /// Sets the workspace root directory for symlink-safe file discovery.
    pub fn set_workspace_root(&self, root: impl Into<PathBuf>) {
        let root_path = root.into();
        self.write_world(|w| {
            w.workspace_root = Some(root_path);
        });
    }

    /// Returns the configured workspace root, if any.
    #[must_use]
    pub fn workspace_root(&self) -> Option<PathBuf> {
        self.read_world(|w| w.workspace_root.clone())
    }

    /// Stores raw loaded IFC STEP bytes for read-only validation and inspection.
    pub fn set_loaded_ifc_bytes(&self, bytes: Option<Arc<[u8]>>) {
        self.write_world(|w| {
            w.loaded_ifc_bytes = bytes;
        });
    }

    /// Returns the currently loaded IFC STEP bytes, if any.
    #[must_use]
    pub fn loaded_ifc_bytes(&self) -> Option<Arc<[u8]>> {
        self.read_world(|w| w.loaded_ifc_bytes.clone())
    }

    /// Returns the current authoritative monotonic revision number.
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    /// Computes the canonical AXP optimistic-concurrency revision tag (`"rev-<N>-d<G>"`).
    #[must_use]
    pub fn revision_tag(&self) -> String {
        let rev = self.revision();
        let diff_groups = self.read_world(|w| w.diff_session.groups().len());
        format!("rev-{rev}-d{diff_groups}")
    }

    /// Subscribes to live [`EngineEvent`] broadcasts.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<EngineEvent> {
        self.events_tx.subscribe()
    }

    /// Executes a synchronous read closure against [`BimWorld`], dropping the lock immediately.
    pub fn read_world<R>(&self, f: impl FnOnce(&BimWorld) -> R) -> R {
        let guard = self
            .world
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&guard)
    }

    /// Executes a synchronous write closure against [`BimWorld`], dropping the lock immediately.
    pub fn write_world<R>(&self, f: impl FnOnce(&mut BimWorld) -> R) -> R {
        let mut guard = self
            .world
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&mut guard)
    }

    /// Validates an optional caller-supplied `expected_revision` against the live revision.
    pub fn check_revision(&self, expected: Option<u64>) -> Result<(), AecrAxpError> {
        if let Some(exp) = expected {
            let actual = self.revision();
            if exp != actual {
                return Err(AecrAxpError::RevisionConflict {
                    expected: exp,
                    actual,
                });
            }
        }
        Ok(())
    }

    /// Previews a batch of PIG commands on a cloned bus without mutating live state.
    pub fn preview_batch(
        &self,
        label: impl Into<String>,
        commands: Vec<Command>,
    ) -> Result<DryRunPreview, AecrAxpError> {
        let label_str = label.into();
        let current_revision = self.revision();
        let command_count = commands.len();
        self.read_world(|w| {
            let mut preview_bus = w.bus.clone();
            let _ = preview_bus.apply_batch(ActorId::new("dry-run"), 0, commands)?;
            let pre = w.bus.graph().nodes();
            let post = preview_bus.graph().nodes();
            let mut added = Vec::new();
            let mut modified = Vec::new();
            let mut removed = Vec::new();
            for (id, node) in post {
                match pre.get(id) {
                    None => added.push(id.0),
                    Some(old) if old.content_hash != node.content_hash => modified.push(id.0),
                    Some(_) => {}
                }
            }
            for id in pre.keys() {
                if !post.contains_key(id) {
                    removed.push(id.0);
                }
            }
            added.sort_unstable();
            modified.sort_unstable();
            removed.sort_unstable();
            Ok(DryRunPreview {
                label: label_str,
                current_revision,
                command_count,
                added_nodes: added,
                modified_nodes: modified,
                removed_nodes: removed,
            })
        })
    }

    fn record_committed_batch(
        &self,
        world: &mut BimWorld,
        pre_revision: u64,
        label: String,
        record: CommandRecord,
    ) -> CommitOutcome {
        let post_revision = pre_revision.saturating_add(1);
        self.revision.store(post_revision, Ordering::Release);
        let command_count = record.commands.len();
        let affected_nodes: Vec<u64> = record.affected_nodes.iter().map(|n| n.0).collect();
        world.history.record(HistoryEntry {
            label: label.clone(),
            pre_revision,
            post_revision,
            command_count,
            affected_nodes: affected_nodes.clone(),
        });
        let revision_tag = format!("rev-{post_revision}-d{}", world.diff_session.groups().len());
        CommitOutcome {
            label,
            pre_revision,
            post_revision,
            revision_tag,
            command_count,
            affected_nodes,
        }
    }

    /// Builds and commits an atomic batch of PIG [`Command`]s inside a single write lock,
    /// preventing concurrent callers from colliding on node IDs or revision checks.
    pub fn apply_atomic_batch_with<T>(
        &self,
        actor: &str,
        label: impl Into<String>,
        expected_revision: Option<u64>,
        build: impl FnOnce(&BimWorld) -> Result<(Vec<Command>, T), AecrAxpError>,
    ) -> Result<(CommitOutcome, T), AecrAxpError> {
        let label_str = label.into();
        let (outcome, extra) =
            self.write_world(|w| -> Result<(CommitOutcome, T), AecrAxpError> {
                let pre_revision = self.revision.load(Ordering::Acquire);
                if let Some(exp) = expected_revision
                    && exp != pre_revision
                {
                    return Err(AecrAxpError::RevisionConflict {
                        expected: exp,
                        actual: pre_revision,
                    });
                }
                let (commands, extra) = build(w)?;
                if commands.is_empty() {
                    return Err(AecrAxpError::InvalidInput(
                        "atomic batch must contain at least one command".to_owned(),
                    ));
                }
                let record = w
                    .bus
                    .apply_batch(ActorId::new(actor), now_unix_ns(), commands)?;
                let outcome = self.record_committed_batch(w, pre_revision, label_str, record);
                Ok((outcome, extra))
            })?;
        let _ = self.events_tx.send(EngineEvent::RevisionChanged {
            revision: outcome.post_revision,
            summary: outcome.label.clone(),
        });
        Ok((outcome, extra))
    }

    /// Applies an ordered list of PIG [`Command`]s atomically in a single undo frame.
    pub fn apply_atomic_batch(
        &self,
        actor: &str,
        label: impl Into<String>,
        commands: Vec<Command>,
        expected_revision: Option<u64>,
    ) -> Result<CommitOutcome, AecrAxpError> {
        if commands.is_empty() {
            return Err(AecrAxpError::InvalidInput(
                "atomic batch must contain at least one command".to_owned(),
            ));
        }
        let (outcome, ()) =
            self.apply_atomic_batch_with(actor, label, expected_revision, |_| Ok((commands, ())))?;
        Ok(outcome)
    }

    /// Atomically commits all accepted Spatial Diff groups onto the live PIG [`CommandBus`],
    /// increments the authoritative revision, records a [`HistoryEntry`], and broadcasts
    /// [`EngineEvent::RevisionChanged`]. Returns `Ok(None)` when no groups are accepted.
    pub fn commit_accepted_spatial_diffs(
        &self,
        author: &str,
        message: impl Into<String>,
    ) -> Result<Option<CommitOutcome>, AecrAxpError> {
        let label_str = message.into();
        let outcome = self.write_world(|w| -> Result<Option<CommitOutcome>, AecrAxpError> {
            let pre_revision = self.revision.load(Ordering::Acquire);
            let Some(record) =
                w.diff_session
                    .commit_accepted(&mut w.bus, ActorId::new(author), now_unix_ns())?
            else {
                return Ok(None);
            };
            let commit = self.record_committed_batch(w, pre_revision, label_str, record);
            Ok(Some(commit))
        })?;
        if let Some(ref commit) = outcome {
            let _ = self.events_tx.send(EngineEvent::RevisionChanged {
                revision: commit.post_revision,
                summary: commit.label.clone(),
            });
        }
        Ok(outcome)
    }

    fn step_history(&self, is_undo: bool) -> Result<CommitOutcome, AecrAxpError> {
        let outcome = self.write_world(|w| -> Result<CommitOutcome, AecrAxpError> {
            let can_step = if is_undo {
                w.bus.can_undo()
            } else {
                w.bus.can_redo()
            };
            if !can_step {
                let msg = if is_undo {
                    "no committed transactions to undo"
                } else {
                    "no undone transactions to redo"
                };
                return Err(AecrAxpError::HistoryEmpty(msg.to_owned()));
            }
            let pre_revision = self.revision.load(Ordering::Acquire);
            let record = if is_undo {
                w.bus.undo()?
            } else {
                w.bus.redo()?
            };
            let entry = if is_undo {
                w.history.pop_undo()
            } else {
                w.history.pop_redo()
            };
            let post_revision = pre_revision.saturating_add(1);
            self.revision.store(post_revision, Ordering::Release);
            let verb = if is_undo { "Undo" } else { "Redo" };
            let label = entry
                .as_ref()
                .map_or_else(|| verb.to_owned(), |e| format!("{verb}: {}", e.label));
            let affected_nodes: Vec<u64> = record.affected_nodes.iter().map(|n| n.0).collect();
            let revision_tag = format!("rev-{post_revision}-d{}", w.diff_session.groups().len());
            Ok(CommitOutcome {
                label,
                pre_revision,
                post_revision,
                revision_tag,
                command_count: record.commands.len(),
                affected_nodes,
            })
        })?;
        let _ = self.events_tx.send(EngineEvent::RevisionChanged {
            revision: outcome.post_revision,
            summary: outcome.label.clone(),
        });
        Ok(outcome)
    }

    /// Undoes the most recent atomic transaction on the PIG [`CommandBus`].
    pub fn undo(&self) -> Result<CommitOutcome, AecrAxpError> {
        self.step_history(true)
    }

    /// Redoes the most recently undone atomic transaction on the PIG [`CommandBus`].
    pub fn redo(&self) -> Result<CommitOutcome, AecrAxpError> {
        self.step_history(false)
    }

    /// Updates active selection and broadcasts [`EngineEvent::SelectionChanged`].
    pub fn set_selection(&self, selected_ids: Vec<String>) {
        self.write_world(|w| {
            w.selected_ids = selected_ids.clone();
        });
        let _ = self
            .events_tx
            .send(EngineEvent::SelectionChanged { selected_ids });
    }

    /// Queues a [`CameraCommand`] and updates [`ActiveViewSnapshot`] immediately for headless parity.
    pub fn queue_camera_command(&self, command: CameraCommand) -> ActiveViewSnapshot {
        let snapshot = self.write_world(|w| {
            match &command {
                CameraCommand::SetOrbit {
                    eye_m,
                    target_m,
                    up,
                    label,
                } => {
                    w.active_view.eye_m = *eye_m;
                    w.active_view.target_m = *target_m;
                    w.active_view.up = *up;
                    w.active_view.camera_label = label.clone();
                }
                CameraCommand::Preset { name } => {
                    let (min, max) = w
                        .built_geometry_bounds()
                        .unwrap_or(([0.0, 0.0, 0.0], [18.0, 12.0, 3.6]));
                    let (center, diag) = bounds_center_and_diag(min, max, 6.0);
                    let dist = diag * 1.15;
                    let (eye, up, label, proj) = match name.to_ascii_lowercase().as_str() {
                        "top" | "plan" => (
                            [center[0], center[1], center[2] + dist],
                            [0.0, 1.0, 0.0],
                            "Top".to_owned(),
                            "Orthographic".to_owned(),
                        ),
                        "front" | "south" => (
                            [center[0], center[1] - dist, center[2]],
                            [0.0, 0.0, 1.0],
                            "Front".to_owned(),
                            "Orthographic".to_owned(),
                        ),
                        "back" | "north" => (
                            [center[0], center[1] + dist, center[2]],
                            [0.0, 0.0, 1.0],
                            "Back".to_owned(),
                            "Orthographic".to_owned(),
                        ),
                        "right" | "east" => (
                            [center[0] + dist, center[1], center[2]],
                            [0.0, 0.0, 1.0],
                            "Right".to_owned(),
                            "Orthographic".to_owned(),
                        ),
                        "left" | "west" => (
                            [center[0] - dist, center[1], center[2]],
                            [0.0, 0.0, 1.0],
                            "Left".to_owned(),
                            "Orthographic".to_owned(),
                        ),
                        _ => (
                            [
                                center[0] + dist * 0.65,
                                center[1] - dist * 0.65,
                                center[2] + dist * 0.50,
                            ],
                            [0.0, 0.0, 1.0],
                            "Isometric".to_owned(),
                            "Perspective".to_owned(),
                        ),
                    };
                    w.active_view.eye_m = eye;
                    w.active_view.target_m = center;
                    w.active_view.up = up;
                    w.active_view.camera_label = label;
                    w.active_view.projection = proj;
                }
                CameraCommand::FitBuiltGeometry { margin_ratio } => {
                    let ratio = margin_ratio.clamp(1.0, 4.0);
                    let (min, max) = w
                        .built_geometry_bounds()
                        .unwrap_or(([0.0, 0.0, 0.0], [18.0, 12.0, 3.6]));
                    let (center, diag) = bounds_center_and_diag(min, max, 4.0);
                    let dist = diag * ratio;
                    w.active_view.eye_m = [
                        center[0] + dist * 0.62,
                        center[1] - dist * 0.62,
                        center[2] + dist * 0.48,
                    ];
                    w.active_view.target_m = center;
                    w.active_view.up = [0.0, 0.0, 1.0];
                    w.active_view.camera_label = "Fit Built Geometry".to_owned();
                }
                CameraCommand::FocusNodes { node_ids } => {
                    let mut min = [f64::INFINITY; 3];
                    let mut max = [f64::NEG_INFINITY; 3];
                    let mut matched = false;
                    for raw in node_ids {
                        if let Some(node) = w.bus.graph().get(NodeId(*raw))
                            && let NodePayload::BoxSolid { origin, size } = node.payload
                        {
                            matched = true;
                            for i in 0..3 {
                                let a = origin[i];
                                let b = origin[i] + size[i];
                                min[i] = min[i].min(a.min(b));
                                max[i] = max[i].max(a.max(b));
                            }
                        }
                    }
                    if matched {
                        let (center, diag) = bounds_center_and_diag(min, max, 3.0);
                        w.active_view.eye_m = [
                            center[0] + diag * 0.9,
                            center[1] - diag * 0.9,
                            center[2] + diag * 0.7,
                        ];
                        w.active_view.target_m = center;
                        w.active_view.camera_label = "Focus Selection".to_owned();
                    }
                }
            }
            w.camera_queue.push_back(command.clone());
            w.active_view.clone()
        });
        let _ = self.events_tx.send(EngineEvent::CameraQueued { command });
        snapshot
    }

    /// Drains all pending [`CameraCommand`]s for viewport application.
    #[must_use]
    pub fn drain_camera_commands(&self) -> Vec<CameraCommand> {
        self.write_world(|w| w.camera_queue.drain(..).collect())
    }

    /// Builds the `state://project/summary` JSON payload.
    #[must_use]
    pub fn state_project_summary(&self) -> Value {
        let rev = self.revision();
        self.read_world(|w| {
            let pending_diffs = w
                .diff_session
                .groups()
                .iter()
                .filter(|g| g.status == DiffReviewStatus::Pending)
                .count();
            json!({
                "project_title": w.project_title,
                "revision": rev,
                "revision_tag": format!("rev-{rev}-d{}", w.diff_session.groups().len()),
                "element_count": w.bus.graph().nodes().len(),
                "pending_diff_groups": pending_diffs,
                "active_view": w.active_view.active_view,
                "display_units": w.active_view.display_units,
                "currency": w.rate_book.currency.0,
            })
        })
    }

    /// Builds the `state://selection/active` JSON payload.
    #[must_use]
    pub fn state_selection_active(&self) -> Value {
        self.read_world(|w| {
            let primary = w
                .selected_ids
                .first()
                .and_then(|s| s.parse::<u64>().ok())
                .and_then(|id| w.bus.graph().get(NodeId(id)));
            match primary {
                Some(node) => json!({
                    "selected_count": w.selected_ids.len(),
                    "selected_ids": w.selected_ids,
                    "primary_node_id": node.id.0,
                    "primary_name": node.name,
                    "primary_kind": format!("{:?}", node.kind),
                    "placement_level": w.placement_level_name,
                }),
                None => json!({
                    "selected_count": w.selected_ids.len(),
                    "selected_ids": w.selected_ids,
                    "primary_node_id": Value::Null,
                    "primary_name": Value::Null,
                    "primary_kind": Value::Null,
                    "placement_level": w.placement_level_name,
                }),
            }
        })
    }

    /// Builds the `state://viewport/camera` JSON payload.
    #[must_use]
    pub fn state_viewport_camera(&self) -> Value {
        self.read_world(|w| {
            json!({
                "active_view": w.active_view,
                "pending_camera_commands": w.camera_queue.len(),
            })
        })
    }

    /// Builds the `state://document/history` JSON payload.
    #[must_use]
    pub fn state_document_history(&self) -> Value {
        let rev = self.revision();
        self.read_world(|w| {
            let recent: Vec<&HistoryEntry> =
                w.history.undo_entries().iter().rev().take(15).collect();
            json!({
                "revision": rev,
                "can_undo": w.bus.can_undo(),
                "can_redo": w.bus.can_redo(),
                "undo_depth": w.history.undo_depth(),
                "redo_depth": w.history.redo_depth(),
                "bus_history_len": w.bus.history().len(),
                "recent_entries": recent,
            })
        })
    }

    /// Builds the `state://coordination/summary` JSON payload.
    #[must_use]
    pub fn state_coordination_summary(&self) -> Value {
        self.read_world(|w| {
            let open_clashes = w
                .clash_session
                .clashes()
                .iter()
                .filter(|c| matches!(c.status, ClashStatus::Active))
                .count();
            json!({
                "total_clashes": w.clash_session.clashes().len(),
                "open_clashes": open_clashes,
            })
        })
    }

    /// Builds the `state://verification/status` JSON payload.
    #[must_use]
    pub fn state_verification_status(&self) -> Value {
        self.read_world(|w| {
            let failed_checks = w
                .verification
                .records()
                .values()
                .filter(|e| matches!(e.state, VerificationState::FreshFail))
                .count();
            let total_diagnostics: usize = w
                .verification
                .records()
                .values()
                .map(|e| e.diagnostics.len())
                .sum();
            let code_findings = w.code_report.as_ref().map_or(0, |r| r.findings.len());
            json!({
                "check_count": w.verification.records().len(),
                "failed_check_count": failed_checks,
                "diagnostic_count": total_diagnostics,
                "code_finding_count": code_findings,
            })
        })
    }

    /// Builds the `state://timeliner/status` JSON payload.
    #[must_use]
    pub fn state_timeliner_status(&self) -> Value {
        self.read_world(|w| {
            let total_duration = w
                .timeliner
                .tasks
                .iter()
                .map(|t| t.planned_end_day)
                .fold(0.0_f64, f64::max);
            json!({
                "current_day": w.timeliner_day,
                "playing": w.timeliner_playing,
                "task_count": w.timeliner.tasks.len(),
                "project_duration_days": total_duration,
            })
        })
    }

    /// Builds the `state://civil/summary` JSON payload.
    #[must_use]
    pub fn state_civil_summary(&self) -> Value {
        self.read_world(|w| {
            json!({
                "sewer_code_preset": w.sewer_code_preset.slug(),
                "site": w.civil_summary,
                "sewerage": w.sewerage_summary,
            })
        })
    }

    /// Builds the `state://drawing/review` JSON payload.
    #[must_use]
    pub fn state_drawing_review(&self) -> Value {
        self.read_world(|w| {
            let levels = w
                .bus
                .graph()
                .nodes()
                .values()
                .filter(|n| matches!(n.payload, NodePayload::Level { .. }))
                .count();
            let grids = w
                .bus
                .graph()
                .nodes()
                .values()
                .filter(|n| matches!(n.payload, NodePayload::GridAxis { .. }))
                .count();
            let solids = w
                .bus
                .graph()
                .nodes()
                .values()
                .filter(|n| matches!(n.kind, NodeKind::SolidFeature | NodeKind::Opening))
                .count();
            json!({
                "level_count": levels,
                "grid_axis_count": grids,
                "drawable_element_count": solids,
                "ready_for_plan_render": solids > 0,
            })
        })
    }

    /// Builds the `state://workspace/files` JSON payload.
    #[must_use]
    pub fn state_workspace_files(&self) -> Value {
        match self.workspace_root() {
            Some(path) => match list_workspace_files_in_root(&path, None, MAX_WORKSPACE_FILES) {
                Ok(listing) => json!({
                    "workspace_root": path.display().to_string(),
                    "file_count": listing.files.len(),
                    "truncated": listing.truncated,
                    "files": listing.files,
                }),
                Err(err) => json!({
                    "workspace_root": path.display().to_string(),
                    "file_count": 0,
                    "truncated": false,
                    "files": [],
                    "error": err.to_string(),
                }),
            },
            None => json!({
                "workspace_root": Value::Null,
                "file_count": 0,
                "truncated": false,
                "files": [],
            }),
        }
    }

    /// Publishes all 10 live JSON state snapshots into `store`.
    pub fn sync_state_store(&self, store: &HostStateStore) {
        store.set(
            STATE_URI_PROJECT_SUMMARY,
            "application/json",
            self.state_project_summary(),
        );
        store.set(
            STATE_URI_SELECTION_ACTIVE,
            "application/json",
            self.state_selection_active(),
        );
        store.set(
            STATE_URI_VIEWPORT_CAMERA,
            "application/json",
            self.state_viewport_camera(),
        );
        store.set(
            STATE_URI_DOCUMENT_HISTORY,
            "application/json",
            self.state_document_history(),
        );
        store.set(
            STATE_URI_COORDINATION_SUMMARY,
            "application/json",
            self.state_coordination_summary(),
        );
        store.set(
            STATE_URI_VERIFICATION_STATUS,
            "application/json",
            self.state_verification_status(),
        );
        store.set(
            STATE_URI_TIMELINER_STATUS,
            "application/json",
            self.state_timeliner_status(),
        );
        store.set(
            STATE_URI_CIVIL_SUMMARY,
            "application/json",
            self.state_civil_summary(),
        );
        store.set(
            STATE_URI_DRAWING_REVIEW,
            "application/json",
            self.state_drawing_review(),
        );
        store.set(
            STATE_URI_WORKSPACE_FILES,
            "application/json",
            self.state_workspace_files(),
        );
    }

    /// Convenience helper to configure workspace root from a borrowed path.
    pub fn with_workspace_root(self, root: impl AsRef<Path>) -> Self {
        self.set_workspace_root(root.as_ref().to_path_buf());
        self
    }
}

fn bounds_center_and_diag(min: [f64; 3], max: [f64; 3], min_diag: f64) -> ([f64; 3], f64) {
    let center = [
        0.5 * (min[0] + max[0]),
        0.5 * (min[1] + max[1]),
        0.5 * (min[2] + max[2]),
    ];
    let diag = ((max[0] - min[0]).powi(2) + (max[1] - min[1]).powi(2) + (max[2] - min[2]).powi(2))
        .sqrt()
        .max(min_diag);
    (center, diag)
}

/// Helper constructing a deterministic [`PigNode`] with seeded [`ElementGuid`].
#[must_use]
pub fn make_node(
    id: u64,
    name: impl Into<String>,
    kind: NodeKind,
    inputs: Vec<NodeId>,
    payload: NodePayload,
) -> PigNode {
    let name_str = name.into();
    let seed = format!("aecr-node-{id}-{name_str}");
    PigNode {
        id: NodeId(id),
        guid: ElementGuid::from_seed(seed.as_bytes()),
        name: name_str,
        kind,
        inputs,
        anchors: Vec::new(),
        payload,
        content_hash: ContentHash::ZERO,
    }
}

/// Returns current wall-clock UTC time in nanoseconds since the Unix epoch.
#[must_use]
pub fn now_unix_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
}
