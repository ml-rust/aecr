//! Headless reactive workbench state over `aecr-pig`, `aecr-view`, `aecr-cost`, and `aecr-ai`.

use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::{FRAC_PI_4, PI};

use aecr::coordination::{
    ClashReconcileReport, ClashRule, ClashSession, ClashStatus, DisciplineTag, LinkedElement,
    LinkedModel,
};
use aecr_ai::{DiffReviewStatus, SpatialDiffSession};
use aecr_arch::{LayerFunction, WallAssembly, WallLayer, WallSpec};
use aecr_cost::{
    BoqCompiler, BoqDocument, ElementInput, ElementKind, RateBook, RebarTakeoff, RegionCode,
    SlabTakeoff, WallTakeoff, WorkSection, from_pig_box_node,
};
use aecr_draw::{DrawingSheet, EvaluatedSheet, extract_walls_from_pig};
use aecr_pig::physics::{Tier2Config, Tier2Report, register_and_run_tier2_cpu};
use aecr_pig::{
    ActorId, CadrGeometryCache, CheckKind, Command, CommandBus, ContentHash, DatumAnchor,
    Diagnostic, DiagnosticSeverity, ElementGuid, NodeId, NodeKind, NodePayload, PigNode,
    RevisionId, SharedCoordinates, VerificationPipeline, VerificationState, VerificationTier,
};
use aecr_sync::CdeState;
use aecr_view::{
    OrbitCamera, OverlayState, ProjectionMode, RenderMode, SceneBuilder, SceneBvh, SectionBox,
};
use cadr::hlr::Aabb3;
use numr::runtime::cpu::{CpuDevice, CpuRuntime};

use crate::ai_bridge::AiLogEntry;
use crate::ai_client::AiEndpointConfig;
use crate::cde::{CdeSession, PromotionDecision};
use crate::error::AppError;
use crate::shortcuts::ShortcutAction;

const DEFAULT_RATE_PACK: &str = "iso/generic";
const DEFAULT_CONCRETE_RATE: &str = "ISO-CONC-C25";
const DEFAULT_FRAME_CONCRETE_RATE: &str = "ISO-CONC-C30";
const DEFAULT_SOFFIT_FORMWORK_RATE: &str = "ISO-FORM-SOFFIT";
const DEFAULT_REBAR_RATE: &str = "ISO-REBAR-HY";
const DEFAULT_WALL_RATE: &str = "ISO-BRK-115";
const DEFAULT_FINISH_RATE: &str = "ISO-PLST-20";
const DEFAULT_VIEWPORT_W: u32 = 960;
const DEFAULT_VIEWPORT_H: u32 = 600;
const ORBIT_SENSITIVITY_RAD_PER_PX: f64 = 0.008;
const PAN_FACTOR: f64 = 0.002;

/// Discipline-focused workbench role adapting default dock focus, palette, and status badge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum WorkspaceRole {
    /// Architectural spatial modeling, walls, levels, and AI design staging.
    #[default]
    Architecture,
    /// Structural framing, load paths, and global FEA verification.
    Structure,
    /// Civil site, grading, corridors, and earthworks.
    Civil,
    /// Mechanical, electrical, and plumbing systems verification.
    Mep,
    /// Quantity surveying and live 5D Bill of Quantities takeoff.
    CostQs,
    /// Regulatory code compliance and deterministic audit review.
    CodeReviewer,
}

impl WorkspaceRole {
    /// All supported workspace roles in canonical toolbar order.
    pub const ALL: [Self; 6] = [
        Self::Architecture,
        Self::Structure,
        Self::Civil,
        Self::Mep,
        Self::CostQs,
        Self::CodeReviewer,
    ];

    /// Human-readable display name for UI tabs and status messages.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Architecture => "Architecture",
            Self::Structure => "Structure",
            Self::Civil => "Civil",
            Self::Mep => "MEP",
            Self::CostQs => "Cost / QS",
            Self::CodeReviewer => "Code Reviewer",
        }
    }

    /// Short uppercase badge code rendered in the status bar.
    #[must_use]
    pub const fn short_code(self) -> &'static str {
        match self {
            Self::Architecture => "ARCH",
            Self::Structure => "STRUCT",
            Self::Civil => "CIVIL",
            Self::Mep => "MEP",
            Self::CostQs => "QS",
            Self::CodeReviewer => "CODES",
        }
    }

    /// Default [`DockTab`] activated when switching into this role.
    #[must_use]
    pub const fn default_dock_tab(self) -> DockTab {
        match self {
            Self::Architecture => DockTab::AiDiff,
            Self::Structure | Self::Civil | Self::Mep | Self::CodeReviewer => DockTab::Diagnostics,
            Self::CostQs => DockTab::CostBoq,
        }
    }

    /// Parses a CLI/command-bar role slug (`arch`, `struct`, `civil`, `mep`, `qs`, `codes`).
    #[must_use]
    pub fn parse_slug(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "arch" | "architecture" => Some(Self::Architecture),
            "struct" | "structure" => Some(Self::Structure),
            "civil" => Some(Self::Civil),
            "mep" => Some(Self::Mep),
            "qs" | "cost" | "costqs" => Some(Self::CostQs),
            "codes" | "code" | "codereviewer" => Some(Self::CodeReviewer),
            _ => None,
        }
    }
}

/// Active studio color theme (`Dark` default, `Light` high-contrast CAD paper mode).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ThemeMode {
    /// Deep slate studio canvas with crisp high-contrast surfaces.
    #[default]
    Dark,
    /// Bright architectural paper theme for daylight review and documentation.
    Light,
}

impl ThemeMode {
    /// Returns the CSS `data-theme` attribute value (`"dark"` or `"light"`).
    #[must_use]
    pub const fn as_attr(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    /// Returns the human-readable display label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Dark => "Dark",
            Self::Light => "Light",
        }
    }

    /// Returns the opposite [`ThemeMode`].
    #[must_use]
    pub const fn toggled(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Dark,
        }
    }
}

/// Active primary workspace view selected in the AECR Studio navigation rail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum StudioView {
    /// Interactive 3D parametric BIM viewport with floating HUD, Project Tree, and Inspector.
    #[default]
    Model3D,
    /// Live 2D architectural plan sheet generated from the active PIG graph via `aecr-draw`.
    PlanSheet2D,
    /// Full-canvas 5D Bill of Quantities takeoff with KPI summary cards and tabular breakdown.
    CostBoq5D,
    /// Full-canvas Tier 1 and Tier 2 deterministic code and physics verification audit.
    CodeAudit,
    /// Split-screen AI Spatial Diff review with live 3D diff overlay and MCP tool runner.
    AiDiff,
    /// ISO 19650 Common Data Environment lifecycle stepper, promotion gate, and workset locks.
    SyncCde,
    /// Multi-discipline linked models, 3D clash matrix, issue decisions, and BCF 3.0 export.
    ClashCoord,
    /// Immutable transactional Command Bus audit trail with revision hashes and undo/redo.
    CommandLog,
}

impl StudioView {
    /// All supported studio views in canonical navigation order.
    pub const ALL: [Self; 8] = [
        Self::Model3D,
        Self::PlanSheet2D,
        Self::CostBoq5D,
        Self::CodeAudit,
        Self::AiDiff,
        Self::SyncCde,
        Self::ClashCoord,
        Self::CommandLog,
    ];

    /// Human-readable navigation label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Model3D => "3D Model",
            Self::PlanSheet2D => "2D Plan Sheet",
            Self::CostBoq5D => "5D Cost BOQ",
            Self::CodeAudit => "Code Audit",
            Self::AiDiff => "AI Spatial Diff",
            Self::SyncCde => "Sync & CDE",
            Self::ClashCoord => "Clash & Links",
            Self::CommandLog => "Command Log",
        }
    }

    /// Stable lowercase slug for CLI presets and screenshot capture.
    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Model3D => "model-3d",
            Self::PlanSheet2D => "plan-2d",
            Self::CostBoq5D => "cost-boq",
            Self::CodeAudit => "code-audit",
            Self::AiDiff => "ai-diff",
            Self::SyncCde => "sync-cde",
            Self::ClashCoord => "clash-coord",
            Self::CommandLog => "command-log",
        }
    }
}

/// Active tab displayed in the workbench bottom dock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DockTab {
    /// Deterministic 3-tier verification diagnostics and check status.
    #[default]
    Diagnostics,
    /// Staged AI Spatial Diff proposals with Accept/Reject/Commit controls.
    AiDiff,
    /// Live 5D Bill of Quantities (BOQ) compiled from PIG solids.
    CostBoq,
    /// ISO 19650 Common Data Environment workset locks and promotion gate.
    CdeSync,
    /// Immutable Command Bus transaction audit log.
    CommandLog,
}

/// Complete headless workbench state decoupled from display-server or GPU availability.
#[derive(Debug, Clone)]
pub struct AppState {
    /// Transactional Command Bus owning the Parametric Intent Graph and undo/redo stacks.
    pub bus: CommandBus,
    /// Incremental B-Rep geometry cache synced with `bus.graph()`.
    pub cadr_cache: CadrGeometryCache,
    /// Stateful 3-tier verification tracker.
    pub verification: VerificationPipeline,
    /// Non-mutating AI Spatial Diff Staging session.
    pub diff_session: SpatialDiffSession,
    /// ISO 19650 Common Data Environment session, workset borrow locks, and promotion gate.
    pub cde: CdeSession,
    /// Federated multi-discipline linked models transformed into host project coordinates.
    pub linked_models: Vec<LinkedModel>,
    /// Stateful 3D clash detection and revision-reconciliation session.
    pub clash_session: ClashSession,
    /// Chronological log of Sovereign AI MCP tool invocations and results.
    pub ai_log: Vec<AiLogEntry>,
    /// Active Sovereign AI (`blazr` / OpenAI-compatible) endpoint configuration.
    pub ai_endpoint: AiEndpointConfig,
    /// Active cost rate book used for BOQ compilation and AI diff cost deltas.
    pub rate_book: RateBook,
    /// Active region code for cost scaling.
    pub region: RegionCode,
    /// Latest compiled 5D Bill of Quantities document.
    pub boq: Option<BoqDocument>,
    /// Active Z-up CAD orbit camera.
    pub camera: OrbitCamera,
    /// Active viewport shading/overlay mode.
    pub render_mode: RenderMode,
    /// Six-plane axis-aligned section clipping box.
    pub section_box: SectionBox,
    /// Whether section box clipping is currently applied to rendering and ray picking.
    pub section_enabled: bool,
    /// Currently selected PIG node identifiers.
    pub selected: BTreeSet<NodeId>,
    /// CPU-side 12-bin SAH BVH for exact `f64` Möller-Trumbore ray picking.
    pub bvh: SceneBvh,
    /// Tight world-space bounding box of the active scene in meters.
    pub world_bounds: Aabb3,
    /// Per-node resolved visual [`OverlayState`] matching `aecr-view` priority order.
    pub overlay_states: BTreeMap<NodeId, OverlayState>,
    /// Active discipline workspace role.
    pub workspace_role: WorkspaceRole,
    /// Latest Tier 2 multi-physics verification report, if executed.
    pub last_tier2_report: Option<Tier2Report>,
    /// Active bottom dock tab.
    pub active_dock_tab: DockTab,
    /// Active UI color theme (`Dark` or `Light`).
    pub theme: ThemeMode,
    /// Active full-canvas AECR Studio view selected in the left navigation rail.
    pub studio_view: StudioView,
    /// Whether the `Cmd+K` command palette modal overlay is currently open.
    pub command_palette_open: bool,
    /// Human-readable status message shown in the status bar.
    pub status_message: String,
    /// Last known viewport dimensions `(width, height)` in pixels.
    pub viewport_size: (u32, u32),
    /// Monotonic counter incremented whenever the 3D scene or viewport parameters change.
    pub scene_revision: u64,
    next_timestamp_ns: u64,
}

impl AppState {
    /// Constructs an initialized workbench populated with a deterministic demo BIM scene.
    pub fn with_demo_scene() -> Result<Self, AppError> {
        let mut bus = CommandBus::new();
        let actor = ActorId::new("demo-init");

        let demo_nodes = vec![
            PigNode {
                id: NodeId(1),
                guid: ElementGuid::from_seed(b"demo-level-00"),
                name: "Level 00 — Ground".to_owned(),
                kind: NodeKind::Datum,
                inputs: Vec::new(),
                anchors: Vec::new(),
                payload: NodePayload::Level {
                    elevation_m: 0.0,
                    name: "Level 00".to_owned(),
                },
                content_hash: ContentHash::ZERO,
            },
            PigNode {
                id: NodeId(2),
                guid: ElementGuid::from_seed(b"demo-param-storey-h"),
                name: "Storey Height".to_owned(),
                kind: NodeKind::Parameter,
                inputs: Vec::new(),
                anchors: Vec::new(),
                payload: NodePayload::ScalarParam {
                    value: 3.2,
                    unit: "m".to_owned(),
                },
                content_hash: ContentHash::ZERO,
            },
            PigNode {
                id: NodeId(3),
                guid: ElementGuid::from_seed(b"demo-grid-1"),
                name: "Grid 1".to_owned(),
                kind: NodeKind::Datum,
                inputs: Vec::new(),
                anchors: Vec::new(),
                payload: NodePayload::GridAxis {
                    start: [0.0, -0.8],
                    end: [0.0, 8.8],
                    label: "1".to_owned(),
                },
                content_hash: ContentHash::ZERO,
            },
            PigNode {
                id: NodeId(4),
                guid: ElementGuid::from_seed(b"demo-grid-2"),
                name: "Grid 2".to_owned(),
                kind: NodeKind::Datum,
                inputs: Vec::new(),
                anchors: Vec::new(),
                payload: NodePayload::GridAxis {
                    start: [4.0, -0.8],
                    end: [4.0, 8.8],
                    label: "2".to_owned(),
                },
                content_hash: ContentHash::ZERO,
            },
            PigNode {
                id: NodeId(5),
                guid: ElementGuid::from_seed(b"demo-grid-3"),
                name: "Grid 3".to_owned(),
                kind: NodeKind::Datum,
                inputs: Vec::new(),
                anchors: Vec::new(),
                payload: NodePayload::GridAxis {
                    start: [8.0, -0.8],
                    end: [8.0, 8.8],
                    label: "3".to_owned(),
                },
                content_hash: ContentHash::ZERO,
            },
            PigNode {
                id: NodeId(6),
                guid: ElementGuid::from_seed(b"demo-grid-4"),
                name: "Grid 4".to_owned(),
                kind: NodeKind::Datum,
                inputs: Vec::new(),
                anchors: Vec::new(),
                payload: NodePayload::GridAxis {
                    start: [12.0, -0.8],
                    end: [12.0, 8.8],
                    label: "4".to_owned(),
                },
                content_hash: ContentHash::ZERO,
            },
            PigNode {
                id: NodeId(7),
                guid: ElementGuid::from_seed(b"demo-grid-a"),
                name: "Grid A".to_owned(),
                kind: NodeKind::Datum,
                inputs: Vec::new(),
                anchors: Vec::new(),
                payload: NodePayload::GridAxis {
                    start: [-0.8, 0.0],
                    end: [12.8, 0.0],
                    label: "A".to_owned(),
                },
                content_hash: ContentHash::ZERO,
            },
            PigNode {
                id: NodeId(8),
                guid: ElementGuid::from_seed(b"demo-grid-b"),
                name: "Grid B".to_owned(),
                kind: NodeKind::Datum,
                inputs: Vec::new(),
                anchors: Vec::new(),
                payload: NodePayload::GridAxis {
                    start: [-0.8, 4.0],
                    end: [12.8, 4.0],
                    label: "B".to_owned(),
                },
                content_hash: ContentHash::ZERO,
            },
            PigNode {
                id: NodeId(9),
                guid: ElementGuid::from_seed(b"demo-grid-c"),
                name: "Grid C".to_owned(),
                kind: NodeKind::Datum,
                inputs: Vec::new(),
                anchors: Vec::new(),
                payload: NodePayload::GridAxis {
                    start: [-0.8, 8.0],
                    end: [12.8, 8.0],
                    label: "C".to_owned(),
                },
                content_hash: ContentHash::ZERO,
            },
            PigNode {
                id: NodeId(10),
                guid: ElementGuid::from_seed(b"demo-slab-ground"),
                name: "Ground Slab".to_owned(),
                kind: NodeKind::SolidFeature,
                inputs: vec![NodeId(1)],
                anchors: Vec::new(),
                payload: NodePayload::BoxSolid {
                    origin: [0.0, 0.0, 0.0],
                    size: [12.0, 8.0, 0.30],
                },
                content_hash: ContentHash::ZERO,
            },
            PigNode {
                id: NodeId(11),
                guid: ElementGuid::from_seed(b"demo-wall-south"),
                name: "Wall South Wing".to_owned(),
                kind: NodeKind::SolidFeature,
                inputs: vec![NodeId(1), NodeId(2)],
                anchors: Vec::new(),
                payload: NodePayload::BoxSolid {
                    origin: [0.0, 0.0, 0.30],
                    size: [4.0, 0.30, 3.20],
                },
                content_hash: ContentHash::ZERO,
            },
            PigNode {
                id: NodeId(12),
                guid: ElementGuid::from_seed(b"demo-wall-north"),
                name: "Wall North".to_owned(),
                kind: NodeKind::SolidFeature,
                inputs: vec![NodeId(1), NodeId(2)],
                anchors: Vec::new(),
                payload: NodePayload::BoxSolid {
                    origin: [0.0, 7.70, 0.30],
                    size: [12.0, 0.30, 3.20],
                },
                content_hash: ContentHash::ZERO,
            },
            PigNode {
                id: NodeId(13),
                guid: ElementGuid::from_seed(b"demo-wall-west"),
                name: "Wall West".to_owned(),
                kind: NodeKind::SolidFeature,
                inputs: vec![NodeId(1), NodeId(2)],
                anchors: Vec::new(),
                payload: NodePayload::BoxSolid {
                    origin: [0.0, 0.30, 0.30],
                    size: [0.30, 7.40, 3.20],
                },
                content_hash: ContentHash::ZERO,
            },
            PigNode {
                id: NodeId(14),
                guid: ElementGuid::from_seed(b"demo-col-center"),
                name: "Column C1".to_owned(),
                kind: NodeKind::SolidFeature,
                inputs: vec![NodeId(1), NodeId(2)],
                anchors: Vec::new(),
                payload: NodePayload::CylinderSolid {
                    origin: [8.0, 0.45, 0.30],
                    axis: [0.0, 0.0, 1.0],
                    radius: 0.24,
                    height: 3.20,
                },
                content_hash: ContentHash::ZERO,
            },
            PigNode {
                id: NodeId(15),
                guid: ElementGuid::from_seed(b"demo-slab-roof"),
                name: "Cantilever Roof Slab".to_owned(),
                kind: NodeKind::SolidFeature,
                inputs: vec![NodeId(2)],
                anchors: Vec::new(),
                payload: NodePayload::BoxSolid {
                    origin: [-0.40, -0.60, 3.50],
                    size: [13.20, 9.00, 0.24],
                },
                content_hash: ContentHash::ZERO,
            },
            PigNode {
                id: NodeId(16),
                guid: ElementGuid::from_seed(b"demo-col-west"),
                name: "Column C2".to_owned(),
                kind: NodeKind::SolidFeature,
                inputs: vec![NodeId(1), NodeId(2)],
                anchors: Vec::new(),
                payload: NodePayload::CylinderSolid {
                    origin: [11.55, 0.45, 0.30],
                    axis: [0.0, 0.0, 1.0],
                    radius: 0.24,
                    height: 3.20,
                },
                content_hash: ContentHash::ZERO,
            },
            PigNode {
                id: NodeId(17),
                guid: ElementGuid::from_seed(b"demo-col-east"),
                name: "Column C3".to_owned(),
                kind: NodeKind::SolidFeature,
                inputs: vec![NodeId(1), NodeId(2)],
                anchors: Vec::new(),
                payload: NodePayload::CylinderSolid {
                    origin: [11.55, 4.00, 0.30],
                    axis: [0.0, 0.0, 1.0],
                    radius: 0.24,
                    height: 3.20,
                },
                content_hash: ContentHash::ZERO,
            },
            PigNode {
                id: NodeId(18),
                guid: ElementGuid::from_seed(b"demo-beam-primary"),
                name: "South Colonnade Beam".to_owned(),
                kind: NodeKind::SolidFeature,
                inputs: vec![NodeId(2)],
                anchors: Vec::new(),
                payload: NodePayload::BoxSolid {
                    origin: [4.00, 0.30, 3.18],
                    size: [7.80, 0.30, 0.32],
                },
                content_hash: ContentHash::ZERO,
            },
            PigNode {
                id: NodeId(19),
                guid: ElementGuid::from_seed(b"demo-plinth-east"),
                name: "Entrance Plinth".to_owned(),
                kind: NodeKind::SolidFeature,
                inputs: vec![NodeId(1)],
                anchors: Vec::new(),
                payload: NodePayload::BoxSolid {
                    origin: [12.0, 1.80, 0.0],
                    size: [1.80, 4.40, 0.16],
                },
                content_hash: ContentHash::ZERO,
            },
            PigNode {
                id: NodeId(21),
                guid: ElementGuid::from_seed(b"demo-beam-east"),
                name: "East Perimeter Beam".to_owned(),
                kind: NodeKind::SolidFeature,
                inputs: vec![NodeId(2)],
                anchors: Vec::new(),
                payload: NodePayload::BoxSolid {
                    origin: [11.40, 0.30, 3.18],
                    size: [0.30, 7.40, 0.32],
                },
                content_hash: ContentHash::ZERO,
            },
            PigNode {
                id: NodeId(22),
                guid: ElementGuid::from_seed(b"demo-beam-transverse"),
                name: "Interior Transverse Beam".to_owned(),
                kind: NodeKind::SolidFeature,
                inputs: vec![NodeId(2)],
                anchors: Vec::new(),
                payload: NodePayload::BoxSolid {
                    origin: [7.85, 0.45, 3.18],
                    size: [0.30, 7.25, 0.32],
                },
                content_hash: ContentHash::ZERO,
            },
            PigNode {
                id: NodeId(23),
                guid: ElementGuid::from_seed(b"demo-atrium-dais"),
                name: "Stepped Atrium Plinth".to_owned(),
                kind: NodeKind::SolidFeature,
                inputs: vec![NodeId(1)],
                anchors: Vec::new(),
                payload: NodePayload::BoxSolid {
                    origin: [4.60, 3.40, 0.30],
                    size: [3.60, 2.20, 0.42],
                },
                content_hash: ContentHash::ZERO,
            },
        ];

        let batch: Vec<Command> = demo_nodes
            .into_iter()
            .map(|node| Command::UpsertNode { node })
            .collect();
        let _ = bus.apply_batch(actor, 1, batch)?;

        let rate_book = RateBook::builtin_pack(DEFAULT_RATE_PACK)?;
        let region = RegionCode::default_region();
        let rev = bus.graph().revision();
        let mut verification = init_verification_pipeline(rev);
        let _ = verification.record_result(
            CheckKind::AlgebraicCodeCheck,
            rev,
            rev,
            vec![Diagnostic {
                node: Some(NodeId(11)),
                code: "FIRE-EXIT-01".to_owned(),
                message: "South facade has no egress opening assigned".to_owned(),
                severity: DiagnosticSeverity::Warning,
            }],
        );

        let mut diff_session = SpatialDiffSession::new();
        let _ = diff_session.stage_commands(
            "Add East Partition Wall".to_owned(),
            vec![Command::UpsertNode {
                node: PigNode {
                    id: NodeId(20),
                    guid: ElementGuid::from_seed(b"demo-wall-east-ai"),
                    name: "Wall East (Proposed)".to_owned(),
                    kind: NodeKind::SolidFeature,
                    inputs: vec![NodeId(1), NodeId(2)],
                    anchors: Vec::new(),
                    payload: NodePayload::BoxSolid {
                        origin: [11.70, 0.30, 0.30],
                        size: [0.30, 7.40, 3.20],
                    },
                    content_hash: ContentHash::ZERO,
                },
            }],
            &bus,
            Some(&rate_book),
            Some(&region),
        )?;

        let mut state = Self::build_from_bus(
            bus,
            rate_book,
            region,
            verification,
            diff_session,
            "Ready — AECR Studio pavilion loaded",
        )?;
        state.init_demo_federation()?;
        state.select_node(Some(NodeId(14)));
        state.status_message =
            "Ready — AECR Studio pavilion loaded (Column C1 selected)".to_owned();
        Ok(state)
    }

    /// Constructs the enriched multi-element architectural/structural pavilion demo scene with
    /// slabs, perimeter walls, structural columns, primary roof beam, entrance plinth, and a
    /// staged AI Spatial Diff proposal.
    pub fn with_rich_demo_scene() -> Result<Self, AppError> {
        Self::with_demo_scene()
    }

    /// Reconstructs a live [`AppState`] from an existing [`CommandBus`] (for example after loading
    /// a persisted `.aecr` store), rebuilding CPU BVH, BOQ, and Tier 1 verification state.
    pub fn from_bus(bus: CommandBus, status_message: impl Into<String>) -> Result<Self, AppError> {
        let rate_book = RateBook::builtin_pack(DEFAULT_RATE_PACK)?;
        let region = RegionCode::default_region();
        let rev = bus.graph().revision();
        let mut verification = init_verification_pipeline(rev);
        let _ = verification.record_result(CheckKind::AlgebraicCodeCheck, rev, rev, Vec::new());

        Self::build_from_bus(
            bus,
            rate_book,
            region,
            verification,
            SpatialDiffSession::new(),
            status_message,
        )
    }

    fn build_from_bus(
        bus: CommandBus,
        rate_book: RateBook,
        region: RegionCode,
        verification: VerificationPipeline,
        diff_session: SpatialDiffSession,
        status_message: impl Into<String>,
    ) -> Result<Self, AppError> {
        let next_ts = bus
            .history()
            .last()
            .map_or(1, |rec| rec.timestamp_utc_ns.saturating_add(1));

        let camera = OrbitCamera::new(
            [5.0, 4.0, 1.8],
            FRAC_PI_4,
            0.52,
            18.0,
            ProjectionMode::Perspective {
                fov_y_rad: FRAC_PI_4,
            },
        )?;

        let cde = CdeSession::new_default(bus.graph().revision(), bus.graph().root_hash())?;

        let mut state = Self {
            bus,
            cadr_cache: CadrGeometryCache::new(),
            verification,
            diff_session,
            cde,
            linked_models: Vec::new(),
            clash_session: ClashSession::new(),
            ai_log: Vec::new(),
            ai_endpoint: AiEndpointConfig::default(),
            rate_book,
            region,
            boq: None,
            camera,
            render_mode: RenderMode::PbrLite,
            section_box: SectionBox::unbounded(),
            section_enabled: false,
            selected: BTreeSet::new(),
            bvh: SceneBvh::build(Vec::new()),
            world_bounds: Aabb3::empty(),
            overlay_states: BTreeMap::new(),
            workspace_role: WorkspaceRole::Architecture,
            last_tier2_report: None,
            active_dock_tab: DockTab::Diagnostics,
            theme: ThemeMode::Dark,
            studio_view: StudioView::Model3D,
            command_palette_open: false,
            status_message: status_message.into(),
            viewport_size: (DEFAULT_VIEWPORT_W, DEFAULT_VIEWPORT_H),
            scene_revision: 1,
            next_timestamp_ns: next_ts,
        };
        state.rebuild_cpu_scene()?;
        if !state.world_bounds.is_empty() {
            state.section_box = SectionBox::from_aabb(state.world_bounds)?;
            state.fit_view()?;
        }
        Ok(state)
    }

    /// Switches the active [`WorkspaceRole`], updating default dock focus and status telemetry.
    pub fn set_workspace_role(&mut self, role: WorkspaceRole) {
        self.workspace_role = role;
        self.active_dock_tab = role.default_dock_tab();
        self.status_message = format!("Workspace role: {}", role.label());
        self.bump_scene_revision();
    }

    /// Toggles the active studio color theme between [`ThemeMode::Dark`] and [`ThemeMode::Light`].
    pub fn toggle_theme(&mut self) {
        let next = self.theme.toggled();
        self.set_theme(next);
    }

    /// Sets the active studio color theme and triggers a viewport repaint.
    pub fn set_theme(&mut self, theme: ThemeMode) {
        if self.theme != theme {
            self.theme = theme;
            self.status_message = format!("Theme: {}", theme.label());
            self.bump_scene_revision();
        }
    }

    /// Switches the active full-canvas [`StudioView`] in the AECR Studio shell.
    pub fn set_studio_view(&mut self, view: StudioView) {
        if self.studio_view != view {
            self.studio_view = view;
            if view == StudioView::AiDiff {
                self.render_mode = RenderMode::DiffOverlay;
            }
            self.status_message = format!("View: {}", view.label());
            self.bump_scene_revision();
        }
    }

    /// Toggles the `Cmd+K` command palette modal visibility.
    pub fn toggle_command_palette(&mut self) {
        self.command_palette_open = !self.command_palette_open;
    }

    /// Explicitly opens or closes the `Cmd+K` command palette modal.
    pub fn set_command_palette_open(&mut self, open: bool) {
        self.command_palette_open = open;
    }

    /// Populates the federated 3-discipline demo (`Host Architecture`, `Linked Structure Rev 1`,
    /// `Linked MEP Rev 1`) and runs initial clash reconciliation so realistic hard and clearance
    /// clashes are ready on load.
    fn init_demo_federation(&mut self) -> Result<(), AppError> {
        let host_coords = SharedCoordinates::default();
        let snapshot = self.bus.snapshot();
        let host_arch = LinkedModel::from_pig_snapshot(
            "LINK-ARCH",
            "Host Architecture",
            DisciplineTag::Architecture,
            1,
            &snapshot,
            &host_coords,
        )?;

        let linked_struct = LinkedModel {
            id: "LINK-STRUCT".to_owned(),
            name: "Linked Structure Rev 1".to_owned(),
            discipline: DisciplineTag::Structure,
            revision: 1,
            shared_coords: host_coords,
            elements: vec![
                linked_box_element(
                    b"demo-link-struct-girder-sb1",
                    "Transfer Girder S-B1",
                    [4.20, 4.40, 2.85],
                    [11.10, 4.70, 3.15],
                ),
                linked_box_element(
                    b"demo-link-struct-pier-sc1",
                    "East Structural Pier S-C1",
                    [10.60, 5.20, 0.32],
                    [11.00, 5.60, 3.16],
                ),
                linked_box_element(
                    b"demo-link-struct-tie-sb2",
                    "Roof Bracing Tie S-B2",
                    [4.20, 1.80, 2.90],
                    [7.60, 2.05, 3.12],
                ),
            ],
        };

        let linked_mep = LinkedModel {
            id: "LINK-MEP".to_owned(),
            name: "Linked MEP Rev 1".to_owned(),
            discipline: DisciplineTag::Mechanical,
            revision: 1,
            shared_coords: host_coords,
            elements: vec![
                linked_box_element(
                    b"demo-link-mep-supply-md1",
                    "AHU Main Supply Duct M-D1",
                    [5.40, 4.10, 2.92],
                    [6.20, 5.00, 3.15],
                ),
                linked_box_element(
                    b"demo-link-mep-riser-mp1",
                    "Chilled Water Riser M-P1",
                    [10.37, 5.32, 0.35],
                    [10.53, 5.48, 3.10],
                ),
                linked_box_element(
                    b"demo-link-mep-exhaust-md2",
                    "South Exhaust Duct M-D2",
                    [1.60, -0.05, 2.80],
                    [2.40, 0.45, 3.15],
                ),
            ],
        };

        self.linked_models = vec![host_arch, linked_struct, linked_mep];
        let _ = self.run_clash_detection();
        Ok(())
    }

    /// Refreshes the host architectural link from the active PIG graph and runs 3D clash
    /// detection and reconciliation across all [`Self::linked_models`].
    pub fn run_clash_detection(&mut self) -> ClashReconcileReport {
        let host_coords = SharedCoordinates::default();
        let rev_u32 = u32::try_from(self.bus.graph().revision().get()).unwrap_or(u32::MAX);
        let snapshot = self.bus.snapshot();
        if let Ok(host_arch) = LinkedModel::from_pig_snapshot(
            "LINK-ARCH",
            "Host Architecture",
            DisciplineTag::Architecture,
            rev_u32.max(1),
            &snapshot,
            &host_coords,
        ) {
            if let Some(existing) = self.linked_models.iter_mut().find(|m| m.id == "LINK-ARCH") {
                *existing = host_arch;
            } else {
                self.linked_models.insert(0, host_arch);
            }
        }

        let rules = default_clash_rules();
        let report = self.clash_session.detect_and_reconcile(
            &self.linked_models,
            &rules,
            &BTreeMap::new(),
            rev_u32.max(1),
        );
        self.status_message = format!(
            "Clash check rev {}: {} active ({} new, {} persisting, {} resolved)",
            report.revision,
            self.active_clash_count(),
            report.new_clashes,
            report.persisting_clashes,
            report.resolved_clashes,
        );
        self.bump_scene_revision();
        report
    }

    /// Records a persistent engineering decision (`status`, optional `comment`) on clash `id`.
    pub fn set_clash_decision(
        &mut self,
        id: &str,
        status: ClashStatus,
        comment: Option<String>,
    ) -> Result<(), AppError> {
        let assignee = self
            .clash_session
            .get(id)
            .and_then(|c| c.assignee.clone())
            .or_else(|| Some(self.cde.actor.as_str().to_owned()));
        self.clash_session
            .set_decision(id, status, assignee, comment)?;
        self.status_message = format!("Clash {id} marked {status}");
        self.bump_scene_revision();
        Ok(())
    }

    /// Returns the number of clashes currently in [`ClashStatus::Active`] status.
    #[must_use]
    pub fn active_clash_count(&self) -> usize {
        self.clash_session
            .clashes()
            .iter()
            .filter(|c| c.status == ClashStatus::Active)
            .count()
    }

    /// Builds a configured 2D architectural plan [`DrawingSheet`] from `self.bus.graph()`.
    pub fn compile_plan_sheet(&self) -> Result<DrawingSheet, AppError> {
        crate::io::compile_plan_sheet(self)
    }

    /// Evaluates the 2D architectural plan sheet primitives from `self.bus.graph()` via `aecr-draw`.
    pub fn evaluate_plan_sheet(&self) -> Result<EvaluatedSheet, AppError> {
        crate::io::evaluate_plan_sheet(self)
    }

    /// Generates a live 2D architectural plan SVG string from `self.bus.graph()` via `aecr-draw`.
    #[must_use]
    pub fn render_plan_svg(&self) -> String {
        match crate::io::compile_plan_sheet_bytes(self, crate::io::SheetExportFormat::Svg) {
            Ok(bytes) => String::from_utf8(bytes).unwrap_or_else(|_| fallback_empty_plan_svg()),
            Err(_) => fallback_empty_plan_svg(),
        }
    }

    /// Allocates the next unused monotonically increasing [`NodeId`] in the active graph.
    #[must_use]
    pub fn next_node_id(&self) -> NodeId {
        self.bus
            .graph()
            .nodes()
            .keys()
            .next_back()
            .map_or(NodeId(1), |id| NodeId(id.get().saturating_add(1)))
    }

    /// Creates a new `Level` datum node at `elevation_m` via [`CommandBus`].
    pub fn create_level(&mut self, name: &str, elevation_m: f64) -> Result<NodeId, AppError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(AppError::InvalidInput(
                "level name must not be empty".to_owned(),
            ));
        }
        if !elevation_m.is_finite() {
            return Err(AppError::InvalidInput(format!(
                "level elevation must be finite (got {elevation_m})"
            )));
        }
        let id = self.next_node_id();
        let guid_seed = format!("level:{}:{trimmed}:{elevation_m:.6}", id.get());
        let node = PigNode {
            id,
            guid: ElementGuid::from_seed(guid_seed.as_bytes()),
            name: trimmed.to_owned(),
            kind: NodeKind::Datum,
            inputs: Vec::new(),
            anchors: Vec::new(),
            payload: NodePayload::Level {
                elevation_m,
                name: trimmed.to_owned(),
            },
            content_hash: ContentHash::ZERO,
        };
        self.apply_command("author", Command::UpsertNode { node })?;
        self.select_node(Some(id));
        self.status_message = format!(
            "Created level '{trimmed}' at {elevation_m:.2} m (#{})",
            id.get()
        );
        Ok(id)
    }

    /// Creates a new `BoxSolid` node via [`CommandBus`].
    pub fn create_box_solid(
        &mut self,
        name: &str,
        origin: [f64; 3],
        size: [f64; 3],
    ) -> Result<NodeId, AppError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(AppError::InvalidInput(
                "box solid name must not be empty".to_owned(),
            ));
        }
        if !origin.iter().all(|v| v.is_finite()) || !size.iter().all(|v| v.is_finite() && *v > 0.0)
        {
            return Err(AppError::InvalidInput(
                "box origin must be finite and size dimensions must be finite and > 0".to_owned(),
            ));
        }
        let id = self.next_node_id();
        let guid_seed = format!("box:{}:{trimmed}", id.get());
        let node = PigNode {
            id,
            guid: ElementGuid::from_seed(guid_seed.as_bytes()),
            name: trimmed.to_owned(),
            kind: NodeKind::SolidFeature,
            inputs: Vec::new(),
            anchors: Vec::new(),
            payload: NodePayload::BoxSolid { origin, size },
            content_hash: ContentHash::ZERO,
        };
        self.apply_command("author", Command::UpsertNode { node })?;
        self.select_node(Some(id));
        self.status_message = format!("Created box '{trimmed}' (#{})", id.get());
        Ok(id)
    }

    /// Creates a new vertical `CylinderSolid` node via [`CommandBus`].
    pub fn create_cylinder_solid(
        &mut self,
        name: &str,
        origin: [f64; 3],
        radius: f64,
        height: f64,
    ) -> Result<NodeId, AppError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(AppError::InvalidInput(
                "cylinder solid name must not be empty".to_owned(),
            ));
        }
        if !origin.iter().all(|v| v.is_finite())
            || !radius.is_finite()
            || radius <= 0.0
            || !height.is_finite()
            || height <= 0.0
        {
            return Err(AppError::InvalidInput(
                "cylinder origin must be finite and radius/height must be finite and > 0"
                    .to_owned(),
            ));
        }
        let id = self.next_node_id();
        let guid_seed = format!("cyl:{}:{trimmed}", id.get());
        let node = PigNode {
            id,
            guid: ElementGuid::from_seed(guid_seed.as_bytes()),
            name: trimmed.to_owned(),
            kind: NodeKind::SolidFeature,
            inputs: Vec::new(),
            anchors: Vec::new(),
            payload: NodePayload::CylinderSolid {
                origin,
                axis: [0.0, 0.0, 1.0],
                radius,
                height,
            },
            content_hash: ContentHash::ZERO,
        };
        self.apply_command("author", Command::UpsertNode { node })?;
        self.select_node(Some(id));
        self.status_message = format!("Created cylinder '{trimmed}' (#{})", id.get());
        Ok(id)
    }

    /// Creates a parametric [`WallSpec`] node anchored to the lowest existing `Level` datum (or
    /// creates a default `Level 01` at `0.0 m` atomically in the same transaction when none exists).
    pub fn create_wall(
        &mut self,
        name: &str,
        start: [f64; 2],
        end: [f64; 2],
        height_m: f64,
        thickness_m: f64,
    ) -> Result<NodeId, AppError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(AppError::InvalidInput(
                "wall name must not be empty".to_owned(),
            ));
        }
        if !start.iter().all(|v| v.is_finite())
            || !end.iter().all(|v| v.is_finite())
            || !height_m.is_finite()
            || height_m <= 0.0
            || !thickness_m.is_finite()
            || thickness_m <= 0.0
        {
            return Err(AppError::InvalidInput(
                "wall coordinates must be finite and height/thickness must be > 0".to_owned(),
            ));
        }

        let mut commands = Vec::new();
        let mut next_id = self.next_node_id();
        let (level_id, base_elevation_m) = match self.lowest_level_datum() {
            Some(found) => found,
            None => {
                let lvl_id = next_id;
                next_id = NodeId(next_id.get().saturating_add(1));
                commands.push(Command::UpsertNode {
                    node: PigNode {
                        id: lvl_id,
                        guid: ElementGuid::from_seed(
                            format!("default-level-01:{}", lvl_id.get()).as_bytes(),
                        ),
                        name: "Level 01".to_owned(),
                        kind: NodeKind::Datum,
                        inputs: Vec::new(),
                        anchors: Vec::new(),
                        payload: NodePayload::Level {
                            elevation_m: 0.0,
                            name: "Level 01".to_owned(),
                        },
                        content_hash: ContentHash::ZERO,
                    },
                });
                (lvl_id, 0.0)
            }
        };

        let wall_id = next_id;
        let guid_seed = format!("wall:{}:{trimmed}", wall_id.get());
        let spec = WallSpec {
            id: trimmed.to_owned(),
            guid: ElementGuid::from_seed(guid_seed.as_bytes()),
            start,
            end,
            base_anchor: DatumAnchor::LevelDatum {
                level_id,
                elevation_offset_m: 0.0,
            },
            top_anchor: None,
            start_grid: None,
            end_grid: None,
            base_elevation_m,
            height_m,
            assembly: WallAssembly {
                name: format!("Wall {thickness_m:.2}m"),
                layers: vec![WallLayer::new(
                    "Core",
                    LayerFunction::Core,
                    thickness_m,
                    "Masonry",
                )],
            },
            openings: Vec::new(),
            work_section: WorkSection::BrickworkAndBlockwork,
            rate_code: DEFAULT_WALL_RATE.to_owned(),
        };
        let wall_node = spec.to_pig_node(wall_id, vec![level_id])?;
        commands.push(Command::UpsertNode { node: wall_node });

        let ts = self.next_timestamp();
        let record = self.bus.apply_batch(ActorId::new("author"), ts, commands)?;
        self.after_graph_mutation(&record.affected_nodes)?;
        self.select_node(Some(wall_id));
        self.status_message = format!("Created wall '{trimmed}' (#{})", wall_id.get());
        Ok(wall_id)
    }

    /// Removes all currently selected PIG nodes atomically via `Command::RemoveNode`, clearing
    /// selection and updating verification checks, scene BVH, and 5D BOQ.
    pub fn delete_selected(&mut self) -> Result<usize, AppError> {
        if self.selected.is_empty() {
            return Err(AppError::NoSelection);
        }
        // Remove in reverse topological order (highest id / dependents first) when multiple nodes
        // are selected simultaneously.
        let mut to_remove: Vec<NodeId> = self.selected.iter().copied().collect();
        to_remove.reverse();
        let count = to_remove.len();
        let commands: Vec<Command> = to_remove
            .into_iter()
            .map(|id| Command::RemoveNode { id })
            .collect();

        let ts = self.next_timestamp();
        let record = self.bus.apply_batch(ActorId::new("author"), ts, commands)?;
        self.selected.clear();
        self.after_graph_mutation(&record.affected_nodes)?;
        self.status_message = format!("Deleted {count} element(s)");
        Ok(count)
    }

    /// Runs live Tier 2 multi-physics verification (`femr`, `electr`, `mepr`) on the current graph
    /// snapshot and records discipline results into [`VerificationPipeline`].
    pub fn run_tier2_verification(&mut self) -> Result<Tier2Report, AppError> {
        let snapshot = self.bus.snapshot();
        let current_rev = self.bus.graph().revision();
        let report = register_and_run_tier2_cpu(
            &snapshot,
            current_rev,
            &mut self.verification,
            &Tier2Config::default(),
        )?;
        let active_count = report.disciplines().iter().filter(|d| d.active).count();
        let diag_count = report.all_diagnostics().len();
        let verdict = if report.is_passed() { "PASS" } else { "FAIL" };
        self.last_tier2_report = Some(report.clone());
        self.recompute_overlay_states();
        self.bump_scene_revision();
        self.status_message = format!(
            "Tier 2 physics ({verdict}): {active_count} active discipline(s), {diag_count} diagnostic(s)"
        );
        Ok(report)
    }

    /// Acquires exclusive ISO 19650 workset borrow leases on all currently selected PIG nodes.
    pub fn borrow_selected(&mut self) -> Result<usize, AppError> {
        let nodes: Vec<NodeId> = self.selected.iter().copied().collect();
        let ts = self.next_timestamp();
        let count = self.cde.borrow_nodes(&nodes, ts)?;
        self.status_message = self.cde.last_sync_summary.clone();
        Ok(count)
    }

    /// Releases ISO 19650 workset borrow leases on selected nodes (or all leases held by the
    /// active actor when nothing is selected).
    pub fn release_selected(&mut self) -> Result<usize, AppError> {
        let nodes: Vec<NodeId> = self.selected.iter().copied().collect();
        let count = self.cde.release_nodes(&nodes)?;
        self.status_message = self.cde.last_sync_summary.clone();
        Ok(count)
    }

    /// Evaluates the ISO 19650 CDE promotion gate for transitioning to `target`.
    #[must_use]
    pub fn check_cde_promotion(&self, target: CdeState) -> PromotionDecision {
        self.cde
            .check_promotion(&self.verification, self.bus.graph().revision(), 0, target)
    }

    /// Promotes the active ISO 19650 container to `target`, applying an optional waiver for
    /// `WIP -> Shared` when explicitly provided.
    pub fn promote_cde(
        &mut self,
        target: CdeState,
        waiver: Option<String>,
    ) -> Result<CdeState, AppError> {
        let rev = self.bus.graph().revision();
        let root_hash = self.bus.graph().root_hash();
        let ts = self.next_timestamp();
        let next = self.cde.promote(
            &mut self.verification,
            rev,
            0,
            root_hash,
            target,
            waiver,
            ts,
        )?;
        self.status_message = self.cde.last_sync_summary.clone();
        Ok(next)
    }

    fn lowest_level_datum(&self) -> Option<(NodeId, f64)> {
        let mut best: Option<(NodeId, f64)> = None;
        for node in self.bus.graph().nodes().values() {
            if let NodePayload::Level { elevation_m, .. } = node.payload
                && best.is_none_or(|(best_id, best_elev)| {
                    elevation_m < best_elev
                        || ((elevation_m - best_elev).abs() <= 1e-12 && node.id < best_id)
                })
            {
                best = Some((node.id, elevation_m));
            }
        }
        best
    }

    pub(crate) fn alloc_timestamp(&mut self) -> u64 {
        self.next_timestamp()
    }

    pub(crate) fn finish_external_mutation(
        &mut self,
        affected_nodes: &[NodeId],
        message: String,
    ) -> Result<(), AppError> {
        self.after_graph_mutation(affected_nodes)?;
        self.status_message = message;
        Ok(())
    }

    /// Re-evaluates dirty B-Rep solids, rebuilds the CPU [`SceneBvh`], updates overlay badges, and
    /// recompiles the 5D BOQ.
    pub fn rebuild_cpu_scene(&mut self) -> Result<(), AppError> {
        let _ = self.cadr_cache.eval_dirty(self.bus.graph())?;
        let snapshot = self.bus.snapshot();
        let cpu_dev = CpuDevice::new();
        let (mesh, bvh) = SceneBuilder::new(&snapshot, &self.cadr_cache)
            .with_diff_session(&self.diff_session)
            .with_verification(&self.verification)
            .with_selected(&self.selected)
            .build_with_bvh::<CpuRuntime>(&cpu_dev)?;

        self.world_bounds = mesh.world_bounds;
        self.bvh = bvh;
        self.recompute_overlay_states();
        self.recompile_boq()?;
        self.bump_scene_revision();
        Ok(())
    }

    /// Applies one [`Command`] through [`CommandBus`], invalidates watched verification checks, and
    /// rebuilds the scene.
    pub fn apply_command(&mut self, actor: &str, command: Command) -> Result<(), AppError> {
        let ts = self.next_timestamp();
        let record = self.bus.apply(ActorId::new(actor), ts, command)?;
        self.after_graph_mutation(&record.affected_nodes)?;
        self.status_message = format!(
            "Committed rev {} ({} node(s) affected)",
            record.revision.get(),
            record.affected_nodes.len()
        );
        Ok(())
    }

    /// Replaces the [`NodePayload`] of `id` via `Command::SetPayload`.
    pub fn set_payload(&mut self, id: NodeId, payload: NodePayload) -> Result<(), AppError> {
        self.apply_command("inspector", Command::SetPayload { id, payload })
    }

    /// Undoes the latest committed transaction on [`CommandBus`].
    pub fn undo(&mut self) -> Result<(), AppError> {
        let record = self.bus.undo()?;
        self.after_graph_mutation(&record.affected_nodes)?;
        self.status_message = format!("Undo -> rev {}", self.bus.graph().revision().get());
        Ok(())
    }

    /// Redoes the most recently undone transaction on [`CommandBus`].
    pub fn redo(&mut self) -> Result<(), AppError> {
        let record = self.bus.redo()?;
        self.after_graph_mutation(&record.affected_nodes)?;
        self.status_message = format!("Redo -> rev {}", self.bus.graph().revision().get());
        Ok(())
    }

    /// Replaces the active selection with `id` (or clears selection when `None`).
    pub fn select_node(&mut self, id: Option<NodeId>) {
        self.selected.clear();
        if let Some(node_id) = id {
            self.selected.insert(node_id);
            if let Some(node) = self.bus.graph().get(node_id) {
                self.status_message = format!("Selected {} (#{})", node.name, node_id.get());
            } else {
                self.status_message = format!("Selected node #{}", node_id.get());
            }
        } else {
            self.status_message = "Selection cleared".to_owned();
        }
        self.recompute_overlay_states();
        self.bump_scene_revision();
    }

    /// Toggles membership of `id` in the active selection set.
    pub fn toggle_select_node(&mut self, id: NodeId) {
        if !self.selected.remove(&id) {
            self.selected.insert(id);
        }
        self.recompute_overlay_states();
        self.bump_scene_revision();
    }

    /// Returns the primary selected [`NodeId`], if any.
    #[inline]
    pub fn primary_selected(&self) -> Option<NodeId> {
        self.selected.iter().next().copied()
    }

    /// Casts a world-space picking ray from viewport pixel `(x_px, y_px)` against [`SceneBvh`].
    pub fn pick_at(&mut self, x_px: f64, y_px: f64) -> Result<Option<NodeId>, AppError> {
        let (w, h) = self.viewport_size;
        let active_section = self.section_enabled.then_some(&self.section_box);
        let hit = self.bvh.pick_from_screen(
            &self.camera,
            x_px,
            y_px,
            f64::from(w.max(1)),
            f64::from(h.max(1)),
            active_section,
        )?;
        let picked = hit.map(|h| h.node_id);
        self.select_node(picked);
        Ok(picked)
    }

    /// Orbits the camera by pointer drag `(dx_px, dy_px)`.
    pub fn orbit_by(&mut self, dx_px: f64, dy_px: f64) -> Result<(), AppError> {
        self.camera.orbit(
            -dx_px * ORBIT_SENSITIVITY_RAD_PER_PX,
            dy_px * ORBIT_SENSITIVITY_RAD_PER_PX,
        )?;
        self.bump_scene_revision();
        Ok(())
    }

    /// Pans the camera target in screen-aligned coordinates by `(dx_px, dy_px)`.
    pub fn pan_by(&mut self, dx_px: f64, dy_px: f64) -> Result<(), AppError> {
        let scale = self.camera.distance * PAN_FACTOR;
        self.camera.pan(-dx_px * scale, dy_px * scale)?;
        self.bump_scene_revision();
        Ok(())
    }

    /// Zooms the camera by wheel delta `delta_y` (positive zooms out, negative zooms in).
    pub fn zoom_by(&mut self, delta_y: f64) -> Result<(), AppError> {
        let factor = if delta_y >= 0.0 { 1.12 } else { 1.0 / 1.12 };
        self.camera.zoom(factor)?;
        self.bump_scene_revision();
        Ok(())
    }

    /// Fits the camera to the active scene `world_bounds`.
    pub fn fit_view(&mut self) -> Result<(), AppError> {
        if self.world_bounds.is_empty() {
            return Ok(());
        }
        let (w, h) = self.viewport_size;
        let aspect = f64::from(w.max(1)) / f64::from(h.max(1));
        self.camera.fit_bounds(self.world_bounds, aspect)?;
        self.bump_scene_revision();
        self.status_message = "Camera fitted to scene bounds".to_owned();
        Ok(())
    }

    /// Sets the active viewport [`RenderMode`].
    pub fn set_render_mode(&mut self, mode: RenderMode) {
        self.render_mode = mode;
        self.bump_scene_revision();
        self.status_message = format!("Render mode: {mode:?}");
    }

    /// Toggles the camera between Perspective and Orthographic projections.
    pub fn toggle_projection(&mut self) -> Result<(), AppError> {
        let next = match self.camera.projection {
            ProjectionMode::Perspective { .. } => ProjectionMode::Orthographic {
                half_height: (self.camera.distance * 0.4).max(0.5),
            },
            ProjectionMode::Orthographic { .. } => ProjectionMode::Perspective {
                fov_y_rad: FRAC_PI_4,
            },
        };
        self.camera.set_projection(next)?;
        self.bump_scene_revision();
        self.status_message = match next {
            ProjectionMode::Perspective { .. } => "Projection: Perspective".to_owned(),
            ProjectionMode::Orthographic { .. } => "Projection: Orthographic".to_owned(),
        };
        Ok(())
    }

    /// Toggles the 6-face [`SectionBox`] clipping volume on or off.
    pub fn toggle_section_box(&mut self) {
        self.section_enabled = !self.section_enabled;
        self.bump_scene_revision();
        self.status_message = if self.section_enabled {
            "Section box enabled".to_owned()
        } else {
            "Section box disabled".to_owned()
        };
    }

    /// Updates the coordinate of section box face `face` (`0..6`) in meters.
    pub fn set_section_face_offset(&mut self, face: usize, offset_m: f64) -> Result<(), AppError> {
        self.section_box.set_face_offset(face, offset_m)?;
        self.bump_scene_revision();
        Ok(())
    }

    /// Enables or disables clipping plane `face` (`0..6`) on the section box.
    pub fn set_section_face_active(&mut self, face: usize, enabled: bool) -> Result<(), AppError> {
        self.section_box.set_face_active(face, enabled)?;
        self.bump_scene_revision();
        Ok(())
    }

    /// Marks staged AI diff group `id` as accepted.
    pub fn accept_diff_group(&mut self, id: u64) -> Result<(), AppError> {
        self.diff_session.accept_group(id)?;
        self.rebuild_cpu_scene()?;
        self.status_message = format!("Accepted AI diff group #{id}");
        Ok(())
    }

    /// Marks staged AI diff group `id` as rejected.
    pub fn reject_diff_group(&mut self, id: u64) -> Result<(), AppError> {
        self.diff_session.reject_group(id)?;
        self.rebuild_cpu_scene()?;
        self.status_message = format!("Rejected AI diff group #{id}");
        Ok(())
    }

    /// Commits all accepted AI diff groups atomically onto [`CommandBus`].
    pub fn commit_accepted_diffs(&mut self) -> Result<(), AppError> {
        let ts = self.next_timestamp();
        let committed =
            self.diff_session
                .commit_accepted(&mut self.bus, ActorId::new("ai-approved"), ts)?;
        if let Some(record) = committed {
            self.after_graph_mutation(&record.affected_nodes)?;
            self.status_message = format!(
                "Committed AI diff at rev {} ({} node(s))",
                record.revision.get(),
                record.affected_nodes.len()
            );
        } else {
            self.status_message = "No accepted AI diff groups to commit".to_owned();
        }
        Ok(())
    }

    /// Dispatches a matched [`ShortcutAction`] against the workbench state.
    pub fn execute_shortcut(&mut self, action: ShortcutAction) -> Result<(), AppError> {
        match action {
            ShortcutAction::Undo => {
                if self.bus.can_undo() {
                    self.undo()?;
                }
            }
            ShortcutAction::Redo => {
                if self.bus.can_redo() {
                    self.redo()?;
                }
            }
            ShortcutAction::FitView => self.fit_view()?,
            ShortcutAction::ToggleSectionBox => self.toggle_section_box(),
            ShortcutAction::ToggleProjection => self.toggle_projection()?,
            ShortcutAction::SetRenderMode(mode) => self.set_render_mode(mode),
            ShortcutAction::ToggleCommandPalette => self.toggle_command_palette(),
            ShortcutAction::ClearSelection => {
                if self.command_palette_open {
                    self.set_command_palette_open(false);
                } else {
                    self.select_node(None);
                }
            }
            ShortcutAction::DeleteSelected => {
                if !self.selected.is_empty() {
                    let _ = self.delete_selected()?;
                }
            }
        }
        Ok(())
    }

    /// Updates the tracked viewport pixel dimensions.
    pub fn set_viewport_size(&mut self, width: u32, height: u32) {
        let next = (width.max(1), height.max(1));
        if self.viewport_size != next {
            self.viewport_size = next;
            self.bump_scene_revision();
        }
    }

    /// Returns the first 12 hexadecimal characters of the active graph root hash.
    pub fn short_root_hash(&self) -> String {
        let full = self.bus.graph().root_hash().to_hex();
        full.chars().take(12).collect()
    }

    /// Returns the resolved [`OverlayState`] for `id`.
    #[inline]
    pub fn overlay_state_for(&self, id: NodeId) -> OverlayState {
        self.overlay_states
            .get(&id)
            .copied()
            .unwrap_or(OverlayState::Unchanged)
    }

    /// Returns all committed PIG nodes grouped deterministically by [`NodeKind`].
    pub fn nodes_grouped_by_kind(&self) -> BTreeMap<NodeKind, Vec<PigNode>> {
        let mut grouped: BTreeMap<NodeKind, Vec<PigNode>> = BTreeMap::new();
        for node in self.bus.graph().nodes().values() {
            grouped.entry(node.kind).or_default().push(node.clone());
        }
        grouped
    }

    /// Returns `(fresh_pass, fresh_fail, stale_or_unchecked)` verification counts.
    pub fn verification_summary(&self) -> (usize, usize, usize) {
        let mut pass = 0_usize;
        let mut fail = 0_usize;
        let mut pending = 0_usize;
        for rec in self.verification.records().values() {
            match rec.state {
                VerificationState::FreshPass => pass += 1,
                VerificationState::FreshFail => fail += 1,
                VerificationState::Stale | VerificationState::Unchecked => pending += 1,
            }
        }
        (pass, fail, pending)
    }

    fn next_timestamp(&mut self) -> u64 {
        let ts = self.next_timestamp_ns;
        self.next_timestamp_ns = self.next_timestamp_ns.saturating_add(1);
        ts
    }

    fn bump_scene_revision(&mut self) {
        self.scene_revision = self.scene_revision.saturating_add(1);
    }

    fn after_graph_mutation(&mut self, affected_nodes: &[NodeId]) -> Result<(), AppError> {
        self.verification.mark_stale_for_nodes(affected_nodes);
        let rev = self.bus.graph().revision();
        let root_hash = self.bus.graph().root_hash();
        self.cde.sync_graph_head(rev, root_hash);
        record_tier1_pass(&mut self.verification, rev);
        self.rebuild_cpu_scene()
    }

    fn recompile_boq(&mut self) -> Result<(), AppError> {
        let mut elements = Vec::new();
        for node in self.bus.graph().nodes().values() {
            let lower_name = node.name.to_ascii_lowercase();
            match &node.payload {
                NodePayload::BoxSolid { size, .. } => {
                    if lower_name.contains("wall") {
                        let length_m = size[0].max(size[1]);
                        let thickness_m = size[0].min(size[1]);
                        let height_m = size[2];
                        elements.push(ElementInput {
                            element_id: format!("wall-masonry-{}", node.id.get()),
                            node_id: Some(node.id),
                            global_id: Some(node.guid.clone()),
                            rate_code: DEFAULT_WALL_RATE.to_owned(),
                            description: "Masonry Perimeter Walling (115mm clay brickwork)"
                                .to_owned(),
                            kind: ElementKind::Wall(WallTakeoff {
                                work_section: WorkSection::BrickworkAndBlockwork,
                                length_m,
                                height_m,
                                thickness_m,
                                openings: Vec::new(),
                            }),
                        });
                        elements.push(ElementInput {
                            element_id: format!("wall-finish-{}", node.id.get()),
                            node_id: Some(node.id),
                            global_id: Some(node.guid.clone()),
                            rate_code: DEFAULT_FINISH_RATE.to_owned(),
                            description: "Architectural Internal Wall Plastering & Finishes"
                                .to_owned(),
                            kind: ElementKind::Wall(WallTakeoff {
                                work_section: WorkSection::PlasteringAndFinishes,
                                length_m,
                                height_m,
                                thickness_m,
                                openings: Vec::new(),
                            }),
                        });
                    } else if lower_name.contains("beam") {
                        elements.push(ElementInput {
                            element_id: format!("beam-frame-{}", node.id.get()),
                            node_id: Some(node.id),
                            global_id: Some(node.guid.clone()),
                            rate_code: DEFAULT_FRAME_CONCRETE_RATE.to_owned(),
                            description: "Structural Frame Concrete (Columns & Roof Beams, C30/37)"
                                .to_owned(),
                            kind: ElementKind::Slab(SlabTakeoff {
                                work_section: WorkSection::ConcreteWork,
                                area_m2: size[0] * size[1],
                                thickness_m: size[2],
                                perimeter_m: 2.0 * (size[0] + size[1]),
                                measure_formwork: false,
                                voids: Vec::new(),
                            }),
                        });
                    } else {
                        elements.push(from_pig_box_node(
                            node,
                            DEFAULT_CONCRETE_RATE,
                            WorkSection::ConcreteWork,
                        )?);
                        if lower_name.contains("roof") {
                            elements.push(ElementInput {
                                element_id: format!("roof-soffit-{}", node.id.get()),
                                node_id: Some(node.id),
                                global_id: Some(node.guid.clone()),
                                rate_code: DEFAULT_SOFFIT_FORMWORK_RATE.to_owned(),
                                description: "Suspended Roof Slab Soffit & Edge Formwork"
                                    .to_owned(),
                                kind: ElementKind::Slab(SlabTakeoff {
                                    work_section: WorkSection::Formwork,
                                    area_m2: size[0] * size[1],
                                    thickness_m: size[2],
                                    perimeter_m: 2.0 * (size[0] + size[1]),
                                    measure_formwork: true,
                                    voids: Vec::new(),
                                }),
                            });
                        }
                    }
                }
                NodePayload::CylinderSolid { radius, height, .. } => {
                    let area_m2 = PI * radius * radius;
                    let perimeter_m = 2.0 * PI * radius;
                    elements.push(ElementInput {
                        element_id: format!("col-concrete-{}", node.id.get()),
                        node_id: Some(node.id),
                        global_id: Some(node.guid.clone()),
                        rate_code: DEFAULT_FRAME_CONCRETE_RATE.to_owned(),
                        description: "Structural Frame Concrete (Columns & Roof Beams, C30/37)"
                            .to_owned(),
                        kind: ElementKind::Slab(SlabTakeoff {
                            work_section: WorkSection::ConcreteWork,
                            area_m2,
                            thickness_m: *height,
                            perimeter_m,
                            measure_formwork: false,
                            voids: Vec::new(),
                        }),
                    });
                    elements.push(ElementInput {
                        element_id: format!("col-rebar-{}", node.id.get()),
                        node_id: Some(node.id),
                        global_id: Some(node.guid.clone()),
                        rate_code: DEFAULT_REBAR_RATE.to_owned(),
                        description: "Structural Steel Column Reinforcement (Grade B500B)"
                            .to_owned(),
                        kind: ElementKind::Rebar(RebarTakeoff {
                            bar_diameter_mm: 20,
                            bar_length_m: *height,
                            bar_count: 8,
                            lap_factor: 1.10,
                        }),
                    });
                }
                _ => {}
            }
        }
        for wall in extract_walls_from_pig(self.bus.graph()) {
            elements.extend(wall.to_cost_inputs(None));
        }
        let compiler = BoqCompiler::new(self.rate_book.clone(), self.region.clone());
        self.boq = Some(compiler.compile("aecr Demo Building", &elements)?);
        Ok(())
    }

    fn recompute_overlay_states(&mut self) {
        let mut states: BTreeMap<NodeId, OverlayState> = BTreeMap::new();
        for &id in self.bus.graph().nodes().keys() {
            states.insert(id, OverlayState::Unchanged);
        }

        for group in self.diff_session.groups() {
            if group.status == DiffReviewStatus::Rejected {
                continue;
            }
            for &id in &group.modified_nodes {
                apply_overlay(&mut states, id, OverlayState::Modified);
            }
            for &id in &group.added_nodes {
                apply_overlay(&mut states, id, OverlayState::Added);
            }
            for &id in &group.removed_nodes {
                apply_overlay(&mut states, id, OverlayState::Deleted);
            }
        }

        for rec in self.verification.records().values() {
            if rec.state != VerificationState::FreshFail {
                continue;
            }
            for diag in &rec.diagnostics {
                if diag.severity == DiagnosticSeverity::Error
                    && let Some(node_id) = diag.node
                {
                    apply_overlay(&mut states, node_id, OverlayState::FailingCheck);
                }
            }
        }

        for &id in &self.selected {
            apply_overlay(&mut states, id, OverlayState::Selected);
        }

        self.overlay_states = states;
    }
}

fn apply_overlay(map: &mut BTreeMap<NodeId, OverlayState>, id: NodeId, next: OverlayState) {
    map.entry(id)
        .and_modify(|cur| *cur = cur.max_priority(next))
        .or_insert(next);
}

fn init_verification_pipeline(rev: RevisionId) -> VerificationPipeline {
    let mut verification = VerificationPipeline::new();
    verification.register_check(CheckKind::BrepRebuild, VerificationTier::Tier1Commit);
    verification.register_check(CheckKind::GeometricTakeoff, VerificationTier::Tier1Commit);
    verification.register_check(CheckKind::AlgebraicCodeCheck, VerificationTier::Tier1Commit);
    record_tier1_pass(&mut verification, rev);
    verification
}

fn record_tier1_pass(verification: &mut VerificationPipeline, rev: RevisionId) {
    let _ = verification.record_result(CheckKind::BrepRebuild, rev, rev, Vec::new());
    let _ = verification.record_result(CheckKind::GeometricTakeoff, rev, rev, Vec::new());
}

fn default_clash_rules() -> Vec<ClashRule> {
    vec![
        ClashRule {
            name: "Struct vs MEP (Hard + 150mm Clearance)".to_owned(),
            discipline_a: DisciplineTag::Structure,
            discipline_b: DisciplineTag::Mechanical,
            clearance_m: 0.15,
            tolerance_m: 0.005,
        },
        ClashRule {
            name: "Arch vs MEP (Hard)".to_owned(),
            discipline_a: DisciplineTag::Architecture,
            discipline_b: DisciplineTag::Mechanical,
            clearance_m: 0.0,
            tolerance_m: 0.005,
        },
        ClashRule {
            name: "Arch vs Struct (Hard)".to_owned(),
            discipline_a: DisciplineTag::Architecture,
            discipline_b: DisciplineTag::Structure,
            clearance_m: 0.0,
            tolerance_m: 0.005,
        },
    ]
}

fn linked_box_element(
    seed: &[u8],
    name: &str,
    aabb_min: [f64; 3],
    aabb_max: [f64; 3],
) -> LinkedElement {
    let dx = (aabb_max[0] - aabb_min[0]).max(0.0);
    let dy = (aabb_max[1] - aabb_min[1]).max(0.0);
    let dz = (aabb_max[2] - aabb_min[2]).max(0.0);
    LinkedElement {
        guid: ElementGuid::from_seed(seed),
        name: name.to_owned(),
        kind: NodeKind::SolidFeature,
        aabb_min,
        aabb_max,
        volume_m3: dx * dy * dz,
        centroid: [
            0.5 * (aabb_min[0] + aabb_max[0]),
            0.5 * (aabb_min[1] + aabb_max[1]),
            0.5 * (aabb_min[2] + aabb_max[2]),
        ],
    }
}

fn fallback_empty_plan_svg() -> String {
    r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 420 297"><rect width="420" height="297" fill="#ffffff" stroke="#cbd5e1" stroke-width="1"/><text x="210" y="148" text-anchor="middle" font-family="monospace" font-size="10" fill="#64748b">No 2D plan geometry available</text></svg>"##.to_owned()
}

#[cfg(test)]
mod tests {
    use aecr_pig::{NodeId, NodePayload};
    use aecr_view::{FACE_MAX_Z, FACE_MIN_Z, OverlayState, ProjectionMode, RenderMode};

    use super::AppState;
    use crate::error::AppError;
    use crate::shortcuts::ShortcutAction;

    #[test]
    fn demo_scene_builds_cpu_bvh_and_picks_solid() -> Result<(), AppError> {
        let mut state = AppState::with_demo_scene()?;
        assert!(state.bvh.triangle_count() > 0);
        assert!(!state.world_bounds.is_empty());
        assert!(state.boq.is_some());

        // Center of viewport should hit the demo building geometry.
        let (w, h) = state.viewport_size;
        let picked = state.pick_at(f64::from(w) * 0.5, f64::from(h) * 0.5)?;
        assert!(picked.is_some());
        if let Some(id) = picked {
            assert_eq!(state.overlay_state_for(id), OverlayState::Selected);
        }
        Ok(())
    }

    #[test]
    fn command_bus_undo_redo_preserves_bit_exact_root_hash() -> Result<(), AppError> {
        let mut state = AppState::with_demo_scene()?;
        let initial_hash = state.bus.graph().root_hash();

        state.set_payload(
            NodeId(10),
            NodePayload::BoxSolid {
                origin: [0.0, 0.0, 0.0],
                size: [14.0, 9.0, 0.35],
            },
        )?;
        let edited_hash = state.bus.graph().root_hash();
        assert_ne!(initial_hash, edited_hash);

        state.undo()?;
        assert_eq!(state.bus.graph().root_hash(), initial_hash);

        state.redo()?;
        assert_eq!(state.bus.graph().root_hash(), edited_hash);
        Ok(())
    }

    #[test]
    fn section_box_clamps_and_rejects_inverted_planes() -> Result<(), AppError> {
        let mut state = AppState::with_demo_scene()?;
        state.toggle_section_box();
        assert!(state.section_enabled);

        state.set_section_face_offset(FACE_MIN_Z, 0.5)?;
        state.set_section_face_offset(FACE_MAX_Z, 2.5)?;
        assert!((state.section_box.min[2] - 0.5).abs() < 1e-9);
        assert!((state.section_box.max[2] - 2.5).abs() < 1e-9);

        let err = state.set_section_face_offset(FACE_MAX_Z, 0.2);
        assert!(err.is_err());
        Ok(())
    }

    #[test]
    fn spatial_diff_accept_reject_and_commit_updates_graph_and_boq() -> Result<(), AppError> {
        let mut state = AppState::with_demo_scene()?;
        let initial_count = state.bus.graph().nodes().len();
        assert_eq!(state.diff_session.groups().len(), 1);
        let group_id = state.diff_session.groups()[0].id;
        assert_eq!(state.overlay_state_for(NodeId(20)), OverlayState::Added);

        state.reject_diff_group(group_id)?;
        assert_eq!(state.bus.graph().nodes().len(), initial_count);

        // Fresh state to test accept + commit flow.
        let mut state2 = AppState::with_demo_scene()?;
        let initial_total = state2.boq.as_ref().map_or(0, |b| b.total_minor);
        assert_eq!(state2.diff_session.groups().len(), 1);
        let group_id2 = state2.diff_session.groups()[0].id;
        state2.accept_diff_group(group_id2)?;
        state2.commit_accepted_diffs()?;
        assert_eq!(state2.bus.graph().nodes().len(), initial_count + 1);
        let updated_total = state2.boq.as_ref().map_or(0, |b| b.total_minor);
        assert!(updated_total > initial_total);
        Ok(())
    }

    #[test]
    fn shortcuts_dispatch_projection_render_mode_and_selection() -> Result<(), AppError> {
        let mut state = AppState::with_demo_scene()?;
        state.select_node(Some(NodeId(10)));
        assert_eq!(state.primary_selected(), Some(NodeId(10)));

        state.execute_shortcut(ShortcutAction::ClearSelection)?;
        assert_eq!(state.primary_selected(), None);

        state.execute_shortcut(ShortcutAction::SetRenderMode(RenderMode::Wireframe))?;
        assert_eq!(state.render_mode, RenderMode::Wireframe);

        state.execute_shortcut(ShortcutAction::ToggleProjection)?;
        assert!(matches!(
            state.camera.projection,
            ProjectionMode::Orthographic { .. }
        ));

        state.execute_shortcut(ShortcutAction::ToggleSectionBox)?;
        assert!(state.section_enabled);

        assert!(!state.command_palette_open);
        state.execute_shortcut(ShortcutAction::ToggleCommandPalette)?;
        assert!(state.command_palette_open);

        // Escape closes the open command palette without clearing active selection.
        state.select_node(Some(NodeId(10)));
        state.execute_shortcut(ShortcutAction::ClearSelection)?;
        assert!(!state.command_palette_open);
        assert_eq!(state.primary_selected(), Some(NodeId(10)));
        Ok(())
    }

    #[test]
    fn authoring_level_box_cylinder_wall_and_delete_preserve_undo_redo() -> Result<(), AppError> {
        let mut state = AppState::with_demo_scene()?;
        let base_hash = state.bus.graph().root_hash();
        let base_count = state.bus.graph().nodes().len();

        let lvl_id = state.create_level("Level 02", 3.6)?;
        let box_id = state.create_box_solid("Plinth", [1.0, 1.0, 0.0], [2.0, 2.0, 0.5])?;
        let cyl_id = state.create_cylinder_solid("Pier", [3.0, 3.0, 0.0], 0.3, 2.8)?;
        let wall_id = state.create_wall("Partition W1", [0.0, 4.0], [6.0, 4.0], 3.0, 0.2)?;
        assert_eq!(state.bus.graph().nodes().len(), base_count + 4);
        assert!(state.bus.graph().get(lvl_id).is_some());
        assert!(state.bus.graph().get(box_id).is_some());
        assert!(state.bus.graph().get(cyl_id).is_some());
        assert!(state.bus.graph().get(wall_id).is_some());

        // Delete the newly created wall via shortcut.
        state.select_node(Some(wall_id));
        let prev_rev = state.scene_revision;
        state.execute_shortcut(ShortcutAction::DeleteSelected)?;
        assert!(state.bus.graph().get(wall_id).is_none());
        assert!(state.selected.is_empty());
        assert!(state.scene_revision > prev_rev);

        // Undo delete restores wall; undo 4 creations returns bit-exact root hash.
        state.undo()?;
        assert!(state.bus.graph().get(wall_id).is_some());
        for _ in 0..4 {
            state.undo()?;
        }
        assert_eq!(state.bus.graph().root_hash(), base_hash);
        Ok(())
    }

    #[test]
    fn create_wall_on_empty_graph_creates_default_level_01() -> Result<(), AppError> {
        let mut state = AppState::from_bus(aecr_pig::CommandBus::new(), "empty")?;
        let wall_id = state.create_wall("First Wall", [0.0, 0.0], [5.0, 0.0], 3.0, 0.25)?;
        assert_eq!(state.bus.graph().nodes().len(), 2);
        assert!(state.bus.graph().get(wall_id).is_some());

        // Undo removes both wall and auto-created Level 01 atomically.
        state.undo()?;
        assert!(state.bus.graph().nodes().is_empty());
        Ok(())
    }

    #[test]
    fn workspace_role_switching_updates_default_dock_tab_and_slug() -> Result<(), AppError> {
        use super::{DockTab, WorkspaceRole};

        let mut state = AppState::with_demo_scene()?;
        assert_eq!(state.workspace_role, WorkspaceRole::Architecture);

        state.set_workspace_role(WorkspaceRole::CostQs);
        assert_eq!(state.workspace_role, WorkspaceRole::CostQs);
        assert_eq!(state.active_dock_tab, DockTab::CostBoq);
        assert_eq!(WorkspaceRole::parse_slug("qs"), Some(WorkspaceRole::CostQs));
        assert_eq!(
            WorkspaceRole::parse_slug("codes"),
            Some(WorkspaceRole::CodeReviewer)
        );

        state.set_workspace_role(WorkspaceRole::Structure);
        assert_eq!(state.active_dock_tab, DockTab::Diagnostics);
        Ok(())
    }

    #[test]
    fn run_tier2_verification_records_report() -> Result<(), AppError> {
        let mut state = AppState::with_demo_scene()?;
        let report = state.run_tier2_verification()?;
        assert!(report.is_passed());
        assert!(state.last_tier2_report.is_some());
        Ok(())
    }

    #[test]
    fn demo_federation_populates_three_discipline_links_and_clashes() -> Result<(), AppError> {
        use aecr::coordination::{ClashKind, ClashStatus};

        let mut state = AppState::with_demo_scene()?;
        assert_eq!(state.linked_models.len(), 3);
        assert_eq!(state.active_clash_count(), 3);

        let hard_count = state
            .clash_session
            .clashes()
            .iter()
            .filter(|c| matches!(c.kind, ClashKind::Hard { .. }))
            .count();
        let clearance_count = state
            .clash_session
            .clashes()
            .iter()
            .filter(|c| matches!(c.kind, ClashKind::Clearance { .. }))
            .count();
        assert_eq!(hard_count, 2);
        assert_eq!(clearance_count, 1);

        let first_id = state.clash_session.clashes()[0].id.clone();
        state.set_clash_decision(
            &first_id,
            ClashStatus::Reviewed,
            Some("Route duct below girder".to_owned()),
        )?;
        assert_eq!(state.active_clash_count(), 2);
        assert_eq!(
            state.clash_session.get(&first_id).map(|c| c.status),
            Some(ClashStatus::Reviewed)
        );
        Ok(())
    }
}
