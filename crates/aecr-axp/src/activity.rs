//! Real-time activity stream, presence snapshot, semantic UI tree, and studio
//! automation state types for AECR's loopback automation protocol.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::engine::ActiveViewSnapshot;

/// Default capacity of the in-memory [`ActivityEvent`] ring buffer used for SSE replay.
pub const ACTIVITY_RING_CAPACITY: usize = 256;

/// Default inactivity expiry window in milliseconds for `ActorKind::Human` presence.
pub const HUMAN_ACTIVE_TTL_MS: u64 = 2_000;

const BROADCAST_CHANNEL_CAPACITY: usize = 256;

/// Actor emitting a studio activity event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorKind {
    /// Local interactive desktop user typing or manipulating the viewport.
    Human,
    /// Primary in-app AI Assistant orchestrator.
    Assistant,
    /// Delegated BIM modeling specialist worker.
    WorkerModeler,
    /// Delegated analysis, verification, and coordination specialist worker.
    WorkerAnalystAndCoordination,
    /// Delegated 4D schedule and 5D cost specialist worker.
    WorkerCostAndSchedule,
    /// External automation or test controller.
    ExternalController,
}

impl ActorKind {
    /// Returns `true` when this actor is an AI orchestrator or delegated AI worker.
    #[must_use]
    pub const fn is_ai(self) -> bool {
        matches!(
            self,
            Self::Assistant
                | Self::WorkerModeler
                | Self::WorkerAnalystAndCoordination
                | Self::WorkerCostAndSchedule
        )
    }

    /// Returns `true` when this actor is a delegated AI worker.
    #[must_use]
    pub const fn is_worker(self) -> bool {
        matches!(
            self,
            Self::WorkerModeler | Self::WorkerAnalystAndCoordination | Self::WorkerCostAndSchedule
        )
    }
}

/// Structured lifecycle phase carried by an [`ActivityEvent`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ActivityPhase {
    /// Actor is idle with no active work.
    Idle,
    /// Human user is typing into a semantic UI target.
    Typing {
        /// Semantic UI element identifier receiving text input.
        target_id: String,
    },
    /// Human user is dragging or clicking inside the viewport or UI.
    PointerActive {
        /// Short action label (for example `"orbit"`, `"pan"`, `"pick"`).
        action: String,
    },
    /// Assistant or worker is reasoning or awaiting an LLM step.
    Thinking {
        /// Human-readable status label for the current step.
        step: String,
        /// Elapsed wall-clock seconds for the current turn.
        elapsed_s: u64,
    },
    /// Assistant or worker is executing a deterministic BIM/AXP tool.
    ToolRunning {
        /// Internal tool identifier (for example `"aec.batch_mutate"`).
        tool: String,
        /// Friendly human-readable activity label.
        label: String,
    },
    /// Assistant is streaming a reply payload.
    StreamingReply,
    /// Assistant completed a turn and synchronized BIM mutations.
    Responded {
        /// Resulting document revision label (for example `"rev-4-d0"`).
        rev: String,
        /// Number of tool or worker actions executed in the turn.
        actions: usize,
        /// Total turn duration in milliseconds.
        elapsed_ms: u64,
    },
    /// Viewport scene or camera state updated.
    ViewportUpdated {
        /// Active camera orientation label (for example `"Isometric"`).
        view_label: String,
        /// Number of active elements in the scene.
        element_count: usize,
    },
    /// Turn or tool terminated with an error.
    Error {
        /// Human-readable error message.
        message: String,
    },
}

impl ActivityPhase {
    /// Returns `true` when this phase represents ongoing work (not idle or terminal).
    #[must_use]
    pub const fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Typing { .. }
                | Self::PointerActive { .. }
                | Self::Thinking { .. }
                | Self::ToolRunning { .. }
                | Self::StreamingReply
        )
    }

    /// Returns a concise human-readable step description when the phase is active.
    #[must_use]
    pub fn step_label(&self) -> Option<String> {
        match self {
            Self::Thinking { step, .. } => Some(step.clone()),
            Self::ToolRunning { label, .. } => Some(label.clone()),
            Self::StreamingReply => Some("Streaming reply".to_owned()),
            Self::Typing { target_id } => Some(format!("Typing in {target_id}")),
            Self::PointerActive { action } => Some(format!("Pointer {action}")),
            Self::Idle
            | Self::Responded { .. }
            | Self::ViewportUpdated { .. }
            | Self::Error { .. } => None,
        }
    }
}

/// Monotonically sequenced real-time activity event published on [`ActivityBus`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityEvent {
    /// Monotonically increasing event sequence number (starting at `1`).
    pub seq: u64,
    /// Event timestamp in milliseconds since the Unix epoch.
    pub ts_ms: u64,
    /// Actor that produced this event.
    pub actor: ActorKind,
    /// Structured phase transition or status payload.
    pub phase: ActivityPhase,
    /// Optional supplementary context string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Outer desktop window position, physical/logical size, and DPI scale factor.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WindowGeometry {
    /// Window origin X coordinate in physical screen pixels.
    pub x: i32,
    /// Window origin Y coordinate in physical screen pixels.
    pub y: i32,
    /// Window width in physical screen pixels.
    pub w: u32,
    /// Window height in physical screen pixels.
    pub h: u32,
    /// Display DPI scale factor (`1.0` = 100%).
    pub scale: f32,
}

impl Default for WindowGeometry {
    fn default() -> Self {
        Self {
            x: 0,
            y: 0,
            w: 1440,
            h: 900,
            scale: 1.0,
        }
    }
}

/// Point-in-time presence and activity summary served by `GET /v1/activity`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActivitySnapshot {
    /// `true` when either a human user or any AI actor is actively working.
    pub any_active: bool,
    /// `true` when `ActorKind::Human` emitted input within the inactivity window.
    pub human_active: bool,
    /// `true` when the Assistant or any delegated AI worker is actively running.
    pub ai_active: bool,
    /// Ordered list of delegated AI workers currently active.
    pub active_workers: Vec<ActorKind>,
    /// Most recent active step label from the Assistant or active worker, if any.
    pub current_step: Option<String>,
    /// Elapsed milliseconds since the most recent published [`ActivityEvent`].
    pub silent_ms: u64,
    /// Sequence number of the most recent published [`ActivityEvent`] (`0` if none).
    pub last_seq: u64,
    /// Latest reported desktop window geometry, when available.
    pub window_geometry: Option<WindowGeometry>,
}

/// Semantic UI element bounds in physical screen coordinates `[x, y, w, h]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiElementRect {
    /// Stable semantic identifier (for example `"assistant.input"` or `"hud.iso"`).
    pub id: String,
    /// Semantic UI role (for example `"button"`, `"textbox"`, `"canvas"`, `"tab"`).
    pub role: String,
    /// Whether the element is currently interactive and enabled.
    pub enabled: bool,
    /// Whether the element is currently visible on screen.
    pub visible: bool,
    /// Physical screen bounding box `[x, y, w, h]`.
    pub rect_physical: [i32; 4],
}

/// Live semantic UI geometry tree served by `GET /v1/ui-tree`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UiTreeSnapshot {
    /// Desktop window geometry used to project logical rects to physical screen space.
    pub window_geometry: WindowGeometry,
    /// Unobstructed physical screen point `[x, y]` inside the 3D viewport safe for orbit/pan drags.
    pub safe_open_center: [i32; 2],
    /// Semantic UI elements with their current visibility, enabled state, and physical bounds.
    pub elements: Vec<UiElementRect>,
}

/// High-level studio automation state snapshot served by `GET /v1/state`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StudioAutomationState {
    /// Active project title.
    pub project_title: String,
    /// Monotonic studio scene revision counter.
    pub revision: u64,
    /// Active BIM element count in the scene.
    pub element_count: usize,
    /// Active viewport camera, projection, and level snapshot.
    pub active_view: ActiveViewSnapshot,
    /// Whether the Assistant panel is open.
    pub assistant_open: bool,
    /// Most recent non-user Assistant reply text, if any.
    pub last_assistant_reply: Option<String>,
    /// Active status toast message, if any.
    pub toast: Option<String>,
}

#[derive(Debug, Clone)]
struct ActorRecord {
    phase: ActivityPhase,
    ts_ms: u64,
}

#[derive(Debug, Default)]
struct ActivityBusState {
    ring: VecDeque<ActivityEvent>,
    actors: BTreeMap<ActorKind, ActorRecord>,
    last_event_ms: u64,
    window_geometry: Option<WindowGeometry>,
    ui_tree: UiTreeSnapshot,
    studio_state: StudioAutomationState,
}

/// Thread-safe in-process activity event bus with bounded 256-event SSE replay ring,
/// presence tracking, semantic UI tree storage, and studio state snapshots.
#[derive(Debug)]
pub struct ActivityBus {
    seq: AtomicU64,
    tx: broadcast::Sender<ActivityEvent>,
    state: Mutex<ActivityBusState>,
    human_ttl_ms: u64,
}

impl Default for ActivityBus {
    fn default() -> Self {
        Self::new()
    }
}

impl ActivityBus {
    fn lock_state(&self) -> std::sync::MutexGuard<'_, ActivityBusState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Creates a new [`ActivityBus`] using [`HUMAN_ACTIVE_TTL_MS`] (`2000 ms`).
    #[must_use]
    pub fn new() -> Self {
        Self::with_human_ttl_ms(HUMAN_ACTIVE_TTL_MS)
    }

    /// Creates a new [`ActivityBus`] with a custom human inactivity expiry window in milliseconds.
    #[must_use]
    pub fn with_human_ttl_ms(human_ttl_ms: u64) -> Self {
        let (tx, _rx) = broadcast::channel(BROADCAST_CHANNEL_CAPACITY);
        Self {
            seq: AtomicU64::new(0),
            tx,
            state: Mutex::new(ActivityBusState::default()),
            human_ttl_ms,
        }
    }

    /// Publishes an [`ActivityEvent`] with the current Unix timestamp in milliseconds.
    pub fn publish(
        &self,
        actor: ActorKind,
        phase: ActivityPhase,
        detail: Option<String>,
    ) -> ActivityEvent {
        self.publish_at(actor, phase, detail, now_unix_ms())
    }

    /// Publishes an [`ActivityEvent`] at an explicit Unix millisecond timestamp `ts_ms`.
    pub fn publish_at(
        &self,
        actor: ActorKind,
        phase: ActivityPhase,
        detail: Option<String>,
        ts_ms: u64,
    ) -> ActivityEvent {
        let mut guard = self.lock_state();
        let seq = self.seq.fetch_add(1, Ordering::AcqRel) + 1;
        let event = ActivityEvent {
            seq,
            ts_ms,
            actor,
            phase: phase.clone(),
            detail,
        };

        if guard.ring.len() >= ACTIVITY_RING_CAPACITY {
            let _ = guard.ring.pop_front();
        }
        guard.ring.push_back(event.clone());
        guard.last_event_ms = guard.last_event_ms.max(ts_ms);

        let preserve_active = matches!(phase, ActivityPhase::ViewportUpdated { .. })
            && guard
                .actors
                .get(&actor)
                .is_some_and(|rec| rec.phase.is_active());
        if !preserve_active {
            guard.actors.insert(actor, ActorRecord { phase, ts_ms });
        }

        let _ = self.tx.send(event.clone());
        drop(guard);
        event
    }

    /// Subscribes to live [`ActivityEvent`] broadcasts.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<ActivityEvent> {
        self.tx.subscribe()
    }

    /// Returns all buffered events with `event.seq > last_seq` in ascending sequence order.
    #[must_use]
    pub fn replay_since(&self, last_seq: u64) -> Vec<ActivityEvent> {
        let guard = self.lock_state();
        guard
            .ring
            .iter()
            .filter(|ev| ev.seq > last_seq)
            .cloned()
            .collect()
    }

    /// Computes a live [`ActivitySnapshot`] evaluated at the current wall-clock time.
    #[must_use]
    pub fn snapshot(&self) -> ActivitySnapshot {
        self.snapshot_at(now_unix_ms())
    }

    /// Computes an [`ActivitySnapshot`] evaluated at an explicit Unix millisecond timestamp `now_ms`.
    #[must_use]
    pub fn snapshot_at(&self, now_ms: u64) -> ActivitySnapshot {
        let guard = self.lock_state();
        let last_seq = self.seq.load(Ordering::Acquire);

        let human_active = guard.actors.get(&ActorKind::Human).is_some_and(|rec| {
            rec.phase.is_active() && now_ms.saturating_sub(rec.ts_ms) < self.human_ttl_ms
        });

        let mut ai_active = false;
        let mut active_workers = Vec::new();
        let mut latest_ai_step: Option<(u64, String)> = None;

        for (&actor, rec) in &guard.actors {
            if actor.is_ai() && rec.phase.is_active() {
                ai_active = true;
                if actor.is_worker() {
                    active_workers.push(actor);
                }
                if let Some(label) = rec.phase.step_label() {
                    let replace = latest_ai_step
                        .as_ref()
                        .is_none_or(|(prev_ts, _)| rec.ts_ms >= *prev_ts);
                    if replace {
                        latest_ai_step = Some((rec.ts_ms, label));
                    }
                }
            }
        }

        let current_step = latest_ai_step.map(|(_, label)| label).or_else(|| {
            if human_active {
                guard
                    .actors
                    .get(&ActorKind::Human)
                    .and_then(|rec| rec.phase.step_label())
            } else {
                None
            }
        });

        let silent_ms = if guard.last_event_ms == 0 {
            0
        } else {
            now_ms.saturating_sub(guard.last_event_ms)
        };

        ActivitySnapshot {
            any_active: human_active || ai_active,
            human_active,
            ai_active,
            active_workers,
            current_step,
            silent_ms,
            last_seq,
            window_geometry: guard.window_geometry,
        }
    }

    /// Updates the stored desktop [`WindowGeometry`].
    pub fn set_window_geometry(&self, geom: WindowGeometry) {
        let mut guard = self.lock_state();
        guard.window_geometry = Some(geom);
        guard.ui_tree.window_geometry = geom;
    }

    /// Replaces the stored semantic [`UiTreeSnapshot`] and synchronizes `window_geometry`.
    pub fn set_ui_tree(&self, tree: UiTreeSnapshot) {
        let mut guard = self.lock_state();
        guard.window_geometry = Some(tree.window_geometry);
        guard.ui_tree = tree;
    }

    /// Returns the latest semantic [`UiTreeSnapshot`].
    #[must_use]
    pub fn ui_tree(&self) -> UiTreeSnapshot {
        self.lock_state().ui_tree.clone()
    }

    /// Replaces the stored [`StudioAutomationState`].
    pub fn set_studio_state(&self, studio_state: StudioAutomationState) {
        let mut guard = self.lock_state();
        guard.studio_state = studio_state;
    }

    /// Returns the latest [`StudioAutomationState`].
    #[must_use]
    pub fn studio_state(&self) -> StudioAutomationState {
        self.lock_state().studio_state.clone()
    }
}

/// Returns the current wall-clock time in milliseconds since the Unix epoch.
#[must_use]
pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}
