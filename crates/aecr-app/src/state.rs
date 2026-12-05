//! Headless reactive workbench state over `aecr-pig`, `aecr-view`, `aecr-cost`, and `aecr-ai`.

use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::FRAC_PI_4;

use aecr_ai::{DiffReviewStatus, SpatialDiffSession};
use aecr_cost::{BoqCompiler, BoqDocument, RateBook, RegionCode, WorkSection, from_pig_box_node};
use aecr_pig::{
    ActorId, CadrGeometryCache, CheckKind, Command, CommandBus, ContentHash, Diagnostic,
    DiagnosticSeverity, ElementGuid, NodeId, NodeKind, NodePayload, PigNode, RevisionId,
    VerificationPipeline, VerificationState, VerificationTier,
};
use aecr_view::{
    OrbitCamera, OverlayState, ProjectionMode, RenderMode, SceneBuilder, SceneBvh, SectionBox,
};
use cadr::hlr::Aabb3;
use numr::runtime::cpu::{CpuDevice, CpuRuntime};

use crate::error::AppError;
use crate::shortcuts::ShortcutAction;

const DEFAULT_RATE_PACK: &str = "iso/generic";
const DEFAULT_CONCRETE_RATE: &str = "ISO-CONC-C25";
const DEFAULT_VIEWPORT_W: u32 = 960;
const DEFAULT_VIEWPORT_H: u32 = 600;
const ORBIT_SENSITIVITY_RAD_PER_PX: f64 = 0.008;
const PAN_FACTOR: f64 = 0.002;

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
    /// Active bottom dock tab.
    pub active_dock_tab: DockTab,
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
                id: NodeId(10),
                guid: ElementGuid::from_seed(b"demo-slab-ground"),
                name: "Ground Slab".to_owned(),
                kind: NodeKind::SolidFeature,
                inputs: vec![NodeId(1)],
                anchors: Vec::new(),
                payload: NodePayload::BoxSolid {
                    origin: [0.0, 0.0, 0.0],
                    size: [10.0, 8.0, 0.25],
                },
                content_hash: ContentHash::ZERO,
            },
            PigNode {
                id: NodeId(11),
                guid: ElementGuid::from_seed(b"demo-wall-south"),
                name: "Wall South".to_owned(),
                kind: NodeKind::SolidFeature,
                inputs: vec![NodeId(1), NodeId(2)],
                anchors: Vec::new(),
                payload: NodePayload::BoxSolid {
                    origin: [0.0, 0.0, 0.25],
                    size: [10.0, 0.3, 3.2],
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
                    origin: [0.0, 7.7, 0.25],
                    size: [10.0, 0.3, 3.2],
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
                    origin: [0.0, 0.3, 0.25],
                    size: [0.3, 7.4, 3.2],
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
                    origin: [5.0, 4.0, 0.25],
                    axis: [0.0, 0.0, 1.0],
                    radius: 0.25,
                    height: 3.2,
                },
                content_hash: ContentHash::ZERO,
            },
            PigNode {
                id: NodeId(15),
                guid: ElementGuid::from_seed(b"demo-slab-roof"),
                name: "Roof Slab".to_owned(),
                kind: NodeKind::SolidFeature,
                inputs: vec![NodeId(2)],
                anchors: Vec::new(),
                payload: NodePayload::BoxSolid {
                    origin: [0.0, 0.0, 3.45],
                    size: [10.0, 8.0, 0.2],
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

        let mut verification = VerificationPipeline::new();
        verification.register_check(CheckKind::BrepRebuild, VerificationTier::Tier1Commit);
        verification.register_check(CheckKind::GeometricTakeoff, VerificationTier::Tier1Commit);
        verification.register_check(CheckKind::AlgebraicCodeCheck, VerificationTier::Tier1Commit);

        let rev = bus.graph().revision();
        record_tier1_pass(&mut verification, rev);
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
                        origin: [9.7, 0.3, 0.25],
                        size: [0.3, 7.4, 3.2],
                    },
                    content_hash: ContentHash::ZERO,
                },
            }],
            &bus,
            Some(&rate_book),
            Some(&region),
        )?;

        let camera = OrbitCamera::new(
            [5.0, 4.0, 1.8],
            FRAC_PI_4,
            0.52,
            18.0,
            ProjectionMode::Perspective {
                fov_y_rad: FRAC_PI_4,
            },
        )?;

        let mut state = Self {
            bus,
            cadr_cache: CadrGeometryCache::new(),
            verification,
            diff_session,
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
            active_dock_tab: DockTab::Diagnostics,
            status_message: "Ready — demo BIM scene loaded".to_owned(),
            viewport_size: (DEFAULT_VIEWPORT_W, DEFAULT_VIEWPORT_H),
            scene_revision: 1,
            next_timestamp_ns: 2,
        };
        state.rebuild_cpu_scene()?;
        if !state.world_bounds.is_empty() {
            state.section_box = SectionBox::from_aabb(state.world_bounds)?;
            state.fit_view()?;
        }
        Ok(state)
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
            ShortcutAction::ClearSelection => self.select_node(None),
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
        record_tier1_pass(&mut self.verification, rev);
        self.rebuild_cpu_scene()
    }

    fn recompile_boq(&mut self) -> Result<(), AppError> {
        let mut elements = Vec::new();
        for node in self.bus.graph().nodes().values() {
            if matches!(node.payload, NodePayload::BoxSolid { .. }) {
                elements.push(from_pig_box_node(
                    node,
                    DEFAULT_CONCRETE_RATE,
                    WorkSection::ConcreteWork,
                )?);
            }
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

fn record_tier1_pass(verification: &mut VerificationPipeline, rev: RevisionId) {
    let _ = verification.record_result(CheckKind::BrepRebuild, rev, rev, Vec::new());
    let _ = verification.record_result(CheckKind::GeometricTakeoff, rev, rev, Vec::new());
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
                size: [12.0, 8.0, 0.3],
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
        Ok(())
    }
}
