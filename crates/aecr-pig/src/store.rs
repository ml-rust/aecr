//! Embedded ACID project store backed by `redb` and bytecheck-validated `rkyv 0.8` archives.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use redb::{ReadableDatabase, ReadableTable, TableDefinition};

use crate::bim_context::{
    DesignOption, DesignOptionId, DesignOptionSetId, NodeBimMeta, NodePhase, PhaseDefinition,
    PhaseId, ProjectBimContext, SharedCoordinates, WorksetDefinition, WorksetId,
};
use crate::command::{Command, CommandBus, CommandRecord, ConflictResolution, command_target_id};
use crate::datum::{DatumAnchor, FaceSignatureRef, SurfaceKindRef, TopoTagRef};
use crate::error::{PigError, PigStoreError};
use crate::graph::{
    NodeKind, NodePayload, PigGraph, PigNode, PigSnapshot, compute_node_hash,
    compute_root_hash_with_bim, kahn_topo_sort,
};
use crate::ids::{ActorId, ContentHash, ElementGuid, NodeId, RevisionId};
use crate::material::PbrMaterialSpec;

/// Edge bitmask bit indicating an upstream dataflow dependency (`PigNode::inputs`).
pub const EDGE_INPUT: u8 = 1;
/// Edge bitmask bit indicating a semantic datum or host anchor (`PigNode::anchors`).
pub const EDGE_ANCHOR: u8 = 2;
/// Edge bitmask bit indicating a parent rigid placement (`NodePayload::Placement::parent`).
pub const EDGE_PLACEMENT_PARENT: u8 = 4;

/// Minimum supported persistent store schema version.
pub const MIN_SUPPORTED_SCHEMA_VERSION: u32 = 1;
/// Current persistent store schema version.
pub const CURRENT_SCHEMA_VERSION: u32 = 2;

const META_FORMAT_VERSION: &str = "format_version";
const META_HEAD_REVISION: &str = "head_revision";
const META_HEAD_ROOT_HASH: &str = "head_root_hash";
const META_NEXT_SEQ: &str = "next_seq";
const META_LAST_SNAPSHOT_REV: &str = "last_snapshot_rev";
const META_DIRTY_SET: &str = "dirty_set";
const META_BIM_CONTEXT: &str = "bim_context";
const DRAFT_WAL_ACTIVE_KEY: &str = "active_draft";

const META: TableDefinition<'_, &str, &[u8]> = TableDefinition::new("meta");
const NODES: TableDefinition<'_, u64, &[u8]> = TableDefinition::new("nodes");
const EDGES: TableDefinition<'_, (u64, u64), u8> = TableDefinition::new("edges");
const REV_EDGES: TableDefinition<'_, (u64, u64), u8> = TableDefinition::new("rev_edges");
const REVISIONS: TableDefinition<'_, u64, &[u8]> = TableDefinition::new("revisions");
const SNAPSHOTS: TableDefinition<'_, u64, &[u8]> = TableDefinition::new("snapshots");
const DRAFT_WAL: TableDefinition<'_, &str, &[u8]> = TableDefinition::new("draft_wal");

/// Summary of schema version migration performed while opening a [`PigStore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MigrationReport {
    /// Schema version discovered on disk before migration (or [`CURRENT_SCHEMA_VERSION`] for a new store).
    pub from_version: u32,
    /// Active schema version after opening and any migration.
    pub to_version: u32,
    /// `true` when an existing store was migrated from an older schema version.
    pub migrated: bool,
}

/// Uncommitted draft command batch persisted in `DRAFT_WAL` for crash recovery.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct InFlightDraft {
    /// Committed graph revision this draft was built upon.
    pub base_revision: u64,
    /// Merkle root hash of the committed graph this draft was built upon.
    pub base_root_hash: [u8; 32],
    /// Unix epoch timestamp in milliseconds when the draft was saved.
    pub saved_at_ms: u64,
    /// Serialized JSON payload of the uncommitted draft command batch.
    pub payload_json: String,
}

/// Result of startup integrity verification and crash-recovery inspection.
#[derive(Debug, Clone)]
pub struct StartupRecoveryReport {
    /// Schema migration summary recorded when opening the store.
    pub migration: MigrationReport,
    /// Last committed revision verified on disk.
    pub head_revision: RevisionId,
    /// Merkle root hash of the last committed graph verified on disk.
    pub head_root_hash: ContentHash,
    /// Fully verified and loaded [`CommandBus`] at `head_revision`.
    pub bus: CommandBus,
    /// Uncommitted draft left in `DRAFT_WAL` prior to shutdown or crash, if any.
    pub in_flight_draft: Option<InFlightDraft>,
    /// `true` when `in_flight_draft` is present and matches both `head_revision` and `head_root_hash`.
    pub draft_matches_head: bool,
}

/// Policy controlling automatic periodic snapshots and retention during compaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactionPolicy {
    /// Revisions elapsed since the last snapshot before writing a new snapshot (`0` disables).
    pub snapshot_interval: u64,
    /// Number of newest snapshots retained by [`PigStore::compact_snapshots`].
    pub retain_snapshots: usize,
}

impl Default for CompactionPolicy {
    fn default() -> Self {
        Self {
            snapshot_interval: 128,
            retain_snapshots: 4,
        }
    }
}

/// Embedded ACID project store over `redb` using zero-unsafe `rkyv 0.8` archive validation.
#[derive(Debug)]
pub struct PigStore {
    db: redb::Database,
    policy: CompactionPolicy,
    migration_report: MigrationReport,
}

impl PigStore {
    /// Opens or initializes a [`PigStore`] at `path` using [`CompactionPolicy::default`].
    pub fn open(path: impl AsRef<Path>) -> Result<Self, PigError> {
        Self::open_with_policy(path, CompactionPolicy::default())
    }

    /// Opens or initializes a [`PigStore`] at `path` with the given [`CompactionPolicy`].
    pub fn open_with_policy(
        path: impl AsRef<Path>,
        policy: CompactionPolicy,
    ) -> Result<Self, PigError> {
        let db = redb::Database::create(path.as_ref()).map_err(PigStoreError::from)?;
        let migration_report = ensure_initialized(&db)?;
        Ok(Self {
            db,
            policy,
            migration_report,
        })
    }

    /// Returns the active [`CompactionPolicy`] for this store.
    #[inline]
    pub const fn policy(&self) -> CompactionPolicy {
        self.policy
    }

    /// Returns the [`MigrationReport`] recorded when this store was opened.
    #[inline]
    pub const fn migration_report(&self) -> MigrationReport {
        self.migration_report
    }

    /// Writes the complete state of `bus` atomically in a single ACID write transaction.
    ///
    /// Replaces any previously persisted nodes, edges, revisions, and snapshots with `bus`'s
    /// current graph, full command history, and a baseline snapshot at `bus.graph().revision()`.
    pub fn save_full(&self, bus: &CommandBus) -> Result<(), PigError> {
        self.save_full_inner(bus).map_err(PigError::from)
    }

    /// Applies an incremental [`CommandRecord`] delta atomically in one ACID write transaction.
    ///
    /// Verifies `head_revision` and `pre_root_hash` preconditions against persisted `META`, updates
    /// only affected/removed nodes and their `EDGES`/`REV_EDGES`, appends `REVISIONS[record.seq]`,
    /// updates `META`, and writes a periodic snapshot when due under [`CompactionPolicy`].
    pub fn commit_delta(&self, bus: &CommandBus, record: &CommandRecord) -> Result<(), PigError> {
        self.commit_delta_inner(bus, record).map_err(PigError::from)
    }

    /// Loads the persisted [`PigGraph`] using a single MVCC read transaction.
    pub fn load_graph(&self) -> Result<PigGraph, PigError> {
        self.load_graph_inner().map_err(PigError::from)
    }

    /// Loads both the persisted [`PigGraph`] and command history into a [`CommandBus`] in a
    /// single MVCC read transaction.
    pub fn load_bus(&self) -> Result<CommandBus, PigError> {
        self.load_bus_inner().map_err(PigError::from)
    }

    /// Loads a single [`PigNode`] by `id`, or `None` if absent.
    pub fn get_node(&self, id: NodeId) -> Result<Option<PigNode>, PigError> {
        self.get_node_inner(id).map_err(PigError::from)
    }

    /// Returns all outgoing dependency edges `(dst, bitmask)` where `id` is the upstream/parent
    /// source node.
    pub fn outgoing_edges(&self, id: NodeId) -> Result<Vec<(NodeId, u8)>, PigError> {
        self.scan_edge_table(EDGES, id).map_err(PigError::from)
    }

    /// Returns all incoming dependency edges `(src, bitmask)` targeting `id`.
    pub fn incoming_edges(&self, id: NodeId) -> Result<Vec<(NodeId, u8)>, PigError> {
        self.scan_edge_table(REV_EDGES, id).map_err(PigError::from)
    }

    /// Returns persisted [`CommandRecord`]s for inclusive sequence numbers `from_seq..=to_seq`.
    pub fn history_range(
        &self,
        from_seq: u64,
        to_seq: u64,
    ) -> Result<Vec<CommandRecord>, PigError> {
        self.history_range_inner(from_seq, to_seq)
            .map_err(PigError::from)
    }

    /// Loads the persisted [`PigSnapshot`] at `rev`, or `None` if no snapshot exists for `rev`.
    pub fn load_snapshot(&self, rev: RevisionId) -> Result<Option<PigSnapshot>, PigError> {
        self.load_snapshot_inner(rev).map_err(PigError::from)
    }

    /// Recomputes every node's Merkle `content_hash` and the graph `root_hash` from `NODES`,
    /// rejecting any mismatch against persisted hashes or `META["head_root_hash"]`.
    pub fn verify_integrity(&self) -> Result<(), PigError> {
        self.verify_integrity_inner().map_err(PigError::from)
    }

    /// Removes snapshots older than the newest `policy.retain_snapshots` entries, optionally
    /// pruning `REVISIONS` covered by the oldest retained snapshot.
    ///
    /// Returns the number of deleted snapshots.
    pub fn compact_snapshots(&self, prune_history: bool) -> Result<usize, PigError> {
        self.compact_snapshots_inner(prune_history)
            .map_err(PigError::from)
    }

    /// Compacts the underlying `redb` database file and returns `true` if space was reclaimed.
    pub fn compact_file(&mut self) -> Result<bool, PigError> {
        self.db
            .compact()
            .map_err(|err| PigError::Store(PigStoreError::from(err)))
    }

    /// Persists an uncommitted [`InFlightDraft`] to `DRAFT_WAL` inside an ACID write transaction.
    pub fn write_in_flight_draft(&self, draft: &InFlightDraft) -> Result<(), PigError> {
        self.write_in_flight_draft_inner(draft)
            .map_err(PigError::from)
    }

    /// Reads the active [`InFlightDraft`] from `DRAFT_WAL`, or `None` if no draft is stored.
    pub fn read_in_flight_draft(&self) -> Result<Option<InFlightDraft>, PigError> {
        self.read_in_flight_draft_inner().map_err(PigError::from)
    }

    /// Removes any active [`InFlightDraft`] from `DRAFT_WAL` inside an ACID write transaction.
    pub fn clear_in_flight_draft(&self) -> Result<(), PigError> {
        self.clear_in_flight_draft_inner().map_err(PigError::from)
    }

    /// Verifies store integrity, loads the last committed [`CommandBus`], and inspects `DRAFT_WAL`
    /// for any un-cleared [`InFlightDraft`] left behind by an abrupt shutdown or crash.
    pub fn recover_on_startup(&self) -> Result<StartupRecoveryReport, PigError> {
        self.verify_integrity()?;
        let bus = self.load_bus()?;
        let head_revision = bus.graph().revision();
        let head_root_hash = bus.graph().root_hash();
        let in_flight_draft = self.read_in_flight_draft()?;
        let draft_matches_head = in_flight_draft.as_ref().is_some_and(|draft| {
            draft.base_revision == head_revision.0 && draft.base_root_hash == head_root_hash.0
        });
        Ok(StartupRecoveryReport {
            migration: self.migration_report,
            head_revision,
            head_root_hash,
            bus,
            in_flight_draft,
            draft_matches_head,
        })
    }

    fn write_in_flight_draft_inner(&self, draft: &InFlightDraft) -> Result<(), PigStoreError> {
        let write_txn = self.db.begin_write()?;
        {
            let mut draft_tbl = write_txn.open_table(DRAFT_WAL)?;
            let stored = StoredInFlightDraft::from(draft);
            let bytes = encode_rkyv(&stored)?;
            draft_tbl.insert(DRAFT_WAL_ACTIVE_KEY, bytes.as_slice())?;
        }
        write_txn.commit()?;
        Ok(())
    }

    fn read_in_flight_draft_inner(&self) -> Result<Option<InFlightDraft>, PigStoreError> {
        let read_txn = self.db.begin_read()?;
        let draft_tbl = read_txn.open_table(DRAFT_WAL)?;
        let Some(guard) = draft_tbl.get(DRAFT_WAL_ACTIVE_KEY)? else {
            return Ok(None);
        };
        let stored = decode_rkyv::<StoredInFlightDraft>(guard.value())?;
        Ok(Some(InFlightDraft::from(stored)))
    }

    fn clear_in_flight_draft_inner(&self) -> Result<(), PigStoreError> {
        let write_txn = self.db.begin_write()?;
        {
            let mut draft_tbl = write_txn.open_table(DRAFT_WAL)?;
            let _ = draft_tbl.remove(DRAFT_WAL_ACTIVE_KEY)?;
        }
        write_txn.commit()?;
        Ok(())
    }

    fn save_full_inner(&self, bus: &CommandBus) -> Result<(), PigStoreError> {
        let write_txn = self.db.begin_write()?;
        let _ = write_txn.delete_table(META)?;
        let _ = write_txn.delete_table(NODES)?;
        let _ = write_txn.delete_table(EDGES)?;
        let _ = write_txn.delete_table(REV_EDGES)?;
        let _ = write_txn.delete_table(REVISIONS)?;
        let _ = write_txn.delete_table(SNAPSHOTS)?;

        {
            let mut meta_tbl = write_txn.open_table(META)?;
            let mut nodes_tbl = write_txn.open_table(NODES)?;
            let mut edges_tbl = write_txn.open_table(EDGES)?;
            let mut rev_edges_tbl = write_txn.open_table(REV_EDGES)?;
            let mut revisions_tbl = write_txn.open_table(REVISIONS)?;
            let mut snapshots_tbl = write_txn.open_table(SNAPSHOTS)?;

            let graph = bus.graph();
            for node in graph.nodes().values() {
                write_node_and_edges(node, &mut nodes_tbl, &mut edges_tbl, &mut rev_edges_tbl)?;
            }

            for record in bus.history() {
                let stored_rec = StoredCommandRecord::try_from(record)?;
                let bytes = encode_rkyv(&stored_rec)?;
                revisions_tbl.insert(record.seq, bytes.as_slice())?;
            }

            write_snapshot(graph, &mut snapshots_tbl)?;

            let meta = StoreMeta {
                format_version: CURRENT_SCHEMA_VERSION,
                head_revision: graph.revision().0,
                head_root_hash: graph.root_hash().0,
                next_seq: bus.next_seq(),
                last_snapshot_rev: graph.revision().0,
                dirty_set: graph.dirty_nodes().iter().map(|id| id.0).collect(),
            };
            write_meta(&mut meta_tbl, &meta)?;
            write_bim_context(&mut meta_tbl, graph.bim_context())?;
        }

        write_txn.commit()?;
        Ok(())
    }

    fn commit_delta_inner(
        &self,
        bus: &CommandBus,
        record: &CommandRecord,
    ) -> Result<(), PigStoreError> {
        let write_txn = self.db.begin_write()?;
        {
            let mut meta_tbl = write_txn.open_table(META)?;
            let mut nodes_tbl = write_txn.open_table(NODES)?;
            let mut edges_tbl = write_txn.open_table(EDGES)?;
            let mut rev_edges_tbl = write_txn.open_table(REV_EDGES)?;
            let mut revisions_tbl = write_txn.open_table(REVISIONS)?;
            let mut snapshots_tbl = write_txn.open_table(SNAPSHOTS)?;

            let meta = read_meta(&meta_tbl)?;
            let expected_rev = RevisionId(meta.head_revision).next();
            if record.revision != expected_rev {
                return Err(PigStoreError::CorruptState(format!(
                    "head_revision precondition failed: store at {}, record targets {}",
                    meta.head_revision, record.revision
                )));
            }
            if record.pre_root_hash.0 != meta.head_root_hash {
                return Err(PigStoreError::CorruptState(format!(
                    "pre_root_hash mismatch: store has {}, record expects {}",
                    ContentHash(meta.head_root_hash),
                    record.pre_root_hash
                )));
            }
            if record.seq != meta.next_seq {
                return Err(PigStoreError::CorruptState(format!(
                    "sequence precondition failed: store expects seq {}, got {}",
                    meta.next_seq, record.seq
                )));
            }
            if revisions_tbl.get(record.seq)?.is_some() {
                return Err(PigStoreError::CorruptState(format!(
                    "revision seq {} already exists",
                    record.seq
                )));
            }

            let graph = bus.graph();
            if graph.revision() != record.revision {
                return Err(PigStoreError::CorruptState(format!(
                    "bus revision {} does not match record revision {}",
                    graph.revision(),
                    record.revision
                )));
            }
            if graph.root_hash() != record.post_root_hash {
                return Err(PigStoreError::CorruptState(format!(
                    "bus root_hash {} does not match record post_root_hash {}",
                    graph.root_hash(),
                    record.post_root_hash
                )));
            }
            if bus.next_seq() != record.seq.saturating_add(1) {
                return Err(PigStoreError::CorruptState(format!(
                    "bus next_seq {} does not follow record seq {}",
                    bus.next_seq(),
                    record.seq
                )));
            }

            let mut touched: BTreeSet<NodeId> = record.affected_nodes.iter().copied().collect();
            for cmd in &record.commands {
                if let Some(id) = command_target_id(cmd) {
                    touched.insert(id);
                }
            }

            for id in touched {
                clear_node_incoming_edges(id, &mut edges_tbl, &mut rev_edges_tbl)?;
                if let Some(node) = graph.get(id) {
                    write_node_and_edges(node, &mut nodes_tbl, &mut edges_tbl, &mut rev_edges_tbl)?;
                } else {
                    let _ = nodes_tbl.remove(id.0)?;
                }
            }

            let stored_rec = StoredCommandRecord::try_from(record)?;
            let rec_bytes = encode_rkyv(&stored_rec)?;
            revisions_tbl.insert(record.seq, rec_bytes.as_slice())?;

            let mut last_snapshot_rev = meta.last_snapshot_rev;
            let snapshot_due = self.policy.snapshot_interval > 0
                && record.revision.0.saturating_sub(meta.last_snapshot_rev)
                    >= self.policy.snapshot_interval;
            if snapshot_due {
                write_snapshot(graph, &mut snapshots_tbl)?;
                last_snapshot_rev = record.revision.0;
            }

            let updated_meta = StoreMeta {
                format_version: CURRENT_SCHEMA_VERSION,
                head_revision: record.revision.0,
                head_root_hash: record.post_root_hash.0,
                next_seq: bus.next_seq(),
                last_snapshot_rev,
                dirty_set: graph.dirty_nodes().iter().map(|id| id.0).collect(),
            };
            write_meta(&mut meta_tbl, &updated_meta)?;
            write_bim_context(&mut meta_tbl, graph.bim_context())?;
        }

        write_txn.commit()?;
        Ok(())
    }

    fn load_graph_inner(&self) -> Result<PigGraph, PigStoreError> {
        let read_txn = self.db.begin_read()?;
        let meta_tbl = read_txn.open_table(META)?;
        let meta = read_meta(&meta_tbl)?;
        let bim_context = read_bim_context(&meta_tbl)?;
        let nodes = read_all_nodes(&read_txn)?;
        Ok(graph_from_meta_and_nodes(&meta, nodes, bim_context))
    }

    fn load_bus_inner(&self) -> Result<CommandBus, PigStoreError> {
        let read_txn = self.db.begin_read()?;
        let meta_tbl = read_txn.open_table(META)?;
        let meta = read_meta(&meta_tbl)?;
        let bim_context = read_bim_context(&meta_tbl)?;
        let nodes = read_all_nodes(&read_txn)?;
        let graph = graph_from_meta_and_nodes(&meta, nodes, bim_context);

        let revisions_tbl = read_txn.open_table(REVISIONS)?;
        let mut history = Vec::new();
        for entry in revisions_tbl.iter()? {
            let (key_guard, val_guard) = entry?;
            history.push(decode_revision_entry(key_guard.value(), val_guard.value())?);
        }

        Ok(CommandBus::from_persisted(graph, meta.next_seq, history))
    }

    fn get_node_inner(&self, id: NodeId) -> Result<Option<PigNode>, PigStoreError> {
        let read_txn = self.db.begin_read()?;
        let nodes_tbl = read_txn.open_table(NODES)?;
        let Some(guard) = nodes_tbl.get(id.0)? else {
            return Ok(None);
        };
        let stored = decode_rkyv::<StoredNode>(guard.value())?;
        let node = PigNode::try_from(stored)?;
        if node.id != id {
            return Err(PigStoreError::CorruptState(format!(
                "NODES key {id} does not match node id {}",
                node.id
            )));
        }
        Ok(Some(node))
    }

    fn scan_edge_table(
        &self,
        def: TableDefinition<'_, (u64, u64), u8>,
        first: NodeId,
    ) -> Result<Vec<(NodeId, u8)>, PigStoreError> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(def)?;
        let mut out = Vec::new();
        for entry in table.range((first.0, 0_u64)..=(first.0, u64::MAX))? {
            let (key_guard, val_guard) = entry?;
            let (_k0, k1) = key_guard.value();
            out.push((NodeId(k1), val_guard.value()));
        }
        Ok(out)
    }

    fn history_range_inner(
        &self,
        from_seq: u64,
        to_seq: u64,
    ) -> Result<Vec<CommandRecord>, PigStoreError> {
        if from_seq > to_seq {
            return Ok(Vec::new());
        }
        let read_txn = self.db.begin_read()?;
        let revisions_tbl = read_txn.open_table(REVISIONS)?;
        let mut out = Vec::new();
        for entry in revisions_tbl.range(from_seq..=to_seq)? {
            let (key_guard, val_guard) = entry?;
            out.push(decode_revision_entry(key_guard.value(), val_guard.value())?);
        }
        Ok(out)
    }

    fn load_snapshot_inner(&self, rev: RevisionId) -> Result<Option<PigSnapshot>, PigStoreError> {
        let read_txn = self.db.begin_read()?;
        let snapshots_tbl = read_txn.open_table(SNAPSHOTS)?;
        let Some(guard) = snapshots_tbl.get(rev.0)? else {
            return Ok(None);
        };
        let stored = decode_rkyv::<StoredSnapshot>(guard.value())?;
        let snapshot = PigSnapshot::try_from(stored)?;
        if snapshot.revision != rev {
            return Err(PigStoreError::CorruptState(format!(
                "SNAPSHOTS key {rev} does not match snapshot revision {}",
                snapshot.revision
            )));
        }
        Ok(Some(snapshot))
    }

    fn verify_integrity_inner(&self) -> Result<(), PigStoreError> {
        let read_txn = self.db.begin_read()?;
        let meta_tbl = read_txn.open_table(META)?;
        let meta = read_meta(&meta_tbl)?;
        let bim_context = read_bim_context(&meta_tbl)?;
        let nodes = read_all_nodes(&read_txn)?;

        if nodes.is_empty() && bim_context.is_default() {
            if meta.head_root_hash != ContentHash::ZERO.0 {
                return Err(PigStoreError::CorruptState(format!(
                    "empty NODES table has non-zero head_root_hash {}",
                    ContentHash(meta.head_root_hash)
                )));
            }
            return Ok(());
        }

        if !nodes.is_empty() {
            let topo_order = kahn_topo_sort(&nodes, None).map_err(|err| {
                PigStoreError::CorruptState(format!(
                    "stored graph failed topological validation: {err}"
                ))
            })?;

            for id in topo_order {
                if let Some(node) = nodes.get(&id) {
                    let expected = compute_node_hash(node, &nodes);
                    if expected != node.content_hash {
                        return Err(PigStoreError::CorruptState(format!(
                            "node {id} content_hash mismatch: expected {expected}, stored {}",
                            node.content_hash
                        )));
                    }
                }
            }
        }

        let expected_root = compute_root_hash_with_bim(&nodes, &bim_context);
        if expected_root.0 != meta.head_root_hash {
            return Err(PigStoreError::CorruptState(format!(
                "head_root_hash mismatch: expected {expected_root}, stored {}",
                ContentHash(meta.head_root_hash)
            )));
        }

        Ok(())
    }

    fn compact_snapshots_inner(&self, prune_history: bool) -> Result<usize, PigStoreError> {
        let write_txn = self.db.begin_write()?;
        let removed_count;
        {
            let mut snapshots_tbl = write_txn.open_table(SNAPSHOTS)?;
            let mut revisions_tbl = write_txn.open_table(REVISIONS)?;

            let mut snapshot_revs = Vec::new();
            for entry in snapshots_tbl.iter()? {
                let (key_guard, _) = entry?;
                snapshot_revs.push(key_guard.value());
            }

            let remove_count = snapshot_revs
                .len()
                .saturating_sub(self.policy.retain_snapshots);
            for &rev in snapshot_revs.iter().take(remove_count) {
                let _ = snapshots_tbl.remove(rev)?;
            }
            removed_count = remove_count;

            if prune_history && let Some(&oldest_retained_rev) = snapshot_revs.get(remove_count) {
                let mut seqs_to_prune = Vec::new();
                for entry in revisions_tbl.iter()? {
                    let (seq_guard, val_guard) = entry?;
                    let stored = decode_rkyv::<StoredCommandRecord>(val_guard.value())?;
                    if stored.revision <= oldest_retained_rev {
                        seqs_to_prune.push(seq_guard.value());
                    }
                }
                for seq in seqs_to_prune {
                    let _ = revisions_tbl.remove(seq)?;
                }
            }
        }

        write_txn.commit()?;
        Ok(removed_count)
    }
}

fn graph_from_meta_and_nodes(
    meta: &StoreMeta,
    nodes: BTreeMap<NodeId, PigNode>,
    bim_context: ProjectBimContext,
) -> PigGraph {
    let dirty_set: BTreeSet<NodeId> = meta.dirty_set.iter().copied().map(NodeId).collect();
    PigGraph::from_persisted_parts(
        RevisionId(meta.head_revision),
        ContentHash(meta.head_root_hash),
        nodes,
        dirty_set,
        bim_context,
    )
}

fn read_all_nodes(
    read_txn: &redb::ReadTransaction,
) -> Result<BTreeMap<NodeId, PigNode>, PigStoreError> {
    let nodes_tbl = read_txn.open_table(NODES)?;
    let mut nodes = BTreeMap::new();
    for entry in nodes_tbl.iter()? {
        let (key_guard, val_guard) = entry?;
        let key_id = NodeId(key_guard.value());
        let stored = decode_rkyv::<StoredNode>(val_guard.value())?;
        let node = PigNode::try_from(stored)?;
        if node.id != key_id {
            return Err(PigStoreError::CorruptState(format!(
                "NODES key {key_id} does not match node id {}",
                node.id
            )));
        }
        nodes.insert(key_id, node);
    }
    Ok(nodes)
}

fn decode_revision_entry(key_seq: u64, bytes: &[u8]) -> Result<CommandRecord, PigStoreError> {
    let stored = decode_rkyv::<StoredCommandRecord>(bytes)?;
    let record = CommandRecord::try_from(stored)?;
    if record.seq != key_seq {
        return Err(PigStoreError::CorruptState(format!(
            "REVISIONS key {key_seq} does not match record seq {}",
            record.seq
        )));
    }
    Ok(record)
}

fn write_snapshot(
    graph: &PigGraph,
    snapshots_tbl: &mut redb::Table<'_, u64, &'static [u8]>,
) -> Result<(), PigStoreError> {
    let stored_snap = StoredSnapshot::try_from(graph)?;
    let snap_bytes = encode_rkyv(&stored_snap)?;
    snapshots_tbl.insert(graph.revision().0, snap_bytes.as_slice())?;
    Ok(())
}

fn write_node_and_edges(
    node: &PigNode,
    nodes_tbl: &mut redb::Table<'_, u64, &'static [u8]>,
    edges_tbl: &mut redb::Table<'_, (u64, u64), u8>,
    rev_edges_tbl: &mut redb::Table<'_, (u64, u64), u8>,
) -> Result<(), PigStoreError> {
    let stored = StoredNode::try_from(node)?;
    let bytes = encode_rkyv(&stored)?;
    nodes_tbl.insert(node.id.0, bytes.as_slice())?;
    for (src, mask) in node_incoming_edges(node) {
        edges_tbl.insert((src.0, node.id.0), mask)?;
        rev_edges_tbl.insert((node.id.0, src.0), mask)?;
    }
    Ok(())
}

fn clear_node_incoming_edges(
    dst: NodeId,
    edges_tbl: &mut redb::Table<'_, (u64, u64), u8>,
    rev_edges_tbl: &mut redb::Table<'_, (u64, u64), u8>,
) -> Result<(), PigStoreError> {
    let mut old_sources = Vec::new();
    {
        let mut extracted =
            rev_edges_tbl.extract_from_if((dst.0, 0_u64)..=(dst.0, u64::MAX), |_, _| true)?;
        for item in extracted.by_ref() {
            let (key_guard, _) = item?;
            let (_dst, src) = key_guard.value();
            old_sources.push(src);
        }
        extracted.close()?;
    }
    for src in old_sources {
        let _ = edges_tbl.remove((src, dst.0))?;
    }
    Ok(())
}

fn node_incoming_edges(node: &PigNode) -> BTreeMap<NodeId, u8> {
    let mut edges: BTreeMap<NodeId, u8> = BTreeMap::new();
    for &dep in &node.inputs {
        *edges.entry(dep).or_insert(0) |= EDGE_INPUT;
    }
    for anchor in &node.anchors {
        match anchor {
            DatumAnchor::GridLine { grid_id, .. } => {
                *edges.entry(*grid_id).or_insert(0) |= EDGE_ANCHOR;
            }
            DatumAnchor::GridIntersection {
                grid_u,
                grid_v,
                level,
            } => {
                *edges.entry(*grid_u).or_insert(0) |= EDGE_ANCHOR;
                *edges.entry(*grid_v).or_insert(0) |= EDGE_ANCHOR;
                *edges.entry(*level).or_insert(0) |= EDGE_ANCHOR;
            }
            DatumAnchor::LevelDatum { level_id, .. } => {
                *edges.entry(*level_id).or_insert(0) |= EDGE_ANCHOR;
            }
            DatumAnchor::CenterlineParam { host_id, .. }
            | DatumAnchor::FaceAnchor { host_id, .. } => {
                *edges.entry(*host_id).or_insert(0) |= EDGE_ANCHOR;
            }
            DatumAnchor::OpeningAnchor { .. } => {}
        }
    }
    if let NodePayload::Placement {
        parent: Some(parent_id),
        ..
    } = node.payload
    {
        *edges.entry(parent_id).or_insert(0) |= EDGE_PLACEMENT_PARENT;
    }
    edges
}

fn ensure_initialized(db: &redb::Database) -> Result<MigrationReport, PigError> {
    let read_txn = db.begin_read().map_err(PigStoreError::from)?;
    match read_txn.open_table(META) {
        Ok(meta_tbl) => {
            let format_version = u32::from_le_bytes(
                read_meta_fixed(&meta_tbl, META_FORMAT_VERSION).map_err(PigError::from)?,
            );
            if format_version > CURRENT_SCHEMA_VERSION {
                return Err(PigError::InvalidParameter(format!(
                    "unsupported future store schema version {format_version}: maximum supported is {CURRENT_SCHEMA_VERSION}"
                )));
            }
            if format_version < MIN_SUPPORTED_SCHEMA_VERSION {
                return Err(PigError::InvalidParameter(format!(
                    "unsupported legacy store schema version {format_version}: minimum supported is {MIN_SUPPORTED_SCHEMA_VERSION}"
                )));
            }

            let _ = read_meta_for_version(&meta_tbl, format_version).map_err(PigError::from)?;
            drop(meta_tbl);
            let _ = read_txn.open_table(NODES).map_err(PigStoreError::from)?;
            let _ = read_txn.open_table(EDGES).map_err(PigStoreError::from)?;
            let _ = read_txn
                .open_table(REV_EDGES)
                .map_err(PigStoreError::from)?;
            let _ = read_txn
                .open_table(REVISIONS)
                .map_err(PigStoreError::from)?;
            let _ = read_txn
                .open_table(SNAPSHOTS)
                .map_err(PigStoreError::from)?;

            if format_version < CURRENT_SCHEMA_VERSION {
                drop(read_txn);
                let write_txn = db.begin_write().map_err(PigStoreError::from)?;
                {
                    let mut meta_tbl = write_txn.open_table(META).map_err(PigStoreError::from)?;
                    let version_bytes = CURRENT_SCHEMA_VERSION.to_le_bytes();
                    meta_tbl
                        .insert(META_FORMAT_VERSION, version_bytes.as_slice())
                        .map_err(PigStoreError::from)?;
                    let _ = write_txn
                        .open_table(DRAFT_WAL)
                        .map_err(PigStoreError::from)?;
                }
                write_txn.commit().map_err(PigStoreError::from)?;
                Ok(MigrationReport {
                    from_version: format_version,
                    to_version: CURRENT_SCHEMA_VERSION,
                    migrated: true,
                })
            } else {
                let _ = read_txn
                    .open_table(DRAFT_WAL)
                    .map_err(PigStoreError::from)?;
                Ok(MigrationReport {
                    from_version: format_version,
                    to_version: CURRENT_SCHEMA_VERSION,
                    migrated: false,
                })
            }
        }
        Err(redb::TableError::TableDoesNotExist(_)) => {
            drop(read_txn);
            let write_txn = db.begin_write().map_err(PigStoreError::from)?;
            {
                let mut meta_tbl = write_txn.open_table(META).map_err(PigStoreError::from)?;
                let _ = write_txn.open_table(NODES).map_err(PigStoreError::from)?;
                let _ = write_txn.open_table(EDGES).map_err(PigStoreError::from)?;
                let _ = write_txn
                    .open_table(REV_EDGES)
                    .map_err(PigStoreError::from)?;
                let _ = write_txn
                    .open_table(REVISIONS)
                    .map_err(PigStoreError::from)?;
                let _ = write_txn
                    .open_table(SNAPSHOTS)
                    .map_err(PigStoreError::from)?;
                let _ = write_txn
                    .open_table(DRAFT_WAL)
                    .map_err(PigStoreError::from)?;
                write_meta(&mut meta_tbl, &StoreMeta::empty()).map_err(PigError::from)?;
            }
            write_txn.commit().map_err(PigStoreError::from)?;
            Ok(MigrationReport {
                from_version: CURRENT_SCHEMA_VERSION,
                to_version: CURRENT_SCHEMA_VERSION,
                migrated: false,
            })
        }
        Err(err) => Err(PigError::from(PigStoreError::Table(err))),
    }
}

fn read_meta<T: ReadableTable<&'static str, &'static [u8]>>(
    meta_tbl: &T,
) -> Result<StoreMeta, PigStoreError> {
    let format_version = u32::from_le_bytes(read_meta_fixed(meta_tbl, META_FORMAT_VERSION)?);
    if format_version != CURRENT_SCHEMA_VERSION {
        return Err(PigStoreError::CorruptState(format!(
            "unsupported store format_version {format_version}: expected {CURRENT_SCHEMA_VERSION}"
        )));
    }
    read_meta_for_version(meta_tbl, format_version)
}

fn read_meta_for_version<T: ReadableTable<&'static str, &'static [u8]>>(
    meta_tbl: &T,
    format_version: u32,
) -> Result<StoreMeta, PigStoreError> {
    let head_revision = u64::from_le_bytes(read_meta_fixed(meta_tbl, META_HEAD_REVISION)?);
    let head_root_hash = read_meta_fixed::<32, _>(meta_tbl, META_HEAD_ROOT_HASH)?;
    let next_seq = u64::from_le_bytes(read_meta_fixed(meta_tbl, META_NEXT_SEQ)?);
    let last_snapshot_rev = u64::from_le_bytes(read_meta_fixed(meta_tbl, META_LAST_SNAPSHOT_REV)?);
    let dirty_guard = meta_tbl.get(META_DIRTY_SET)?.ok_or_else(|| {
        PigStoreError::CorruptState(format!("missing META key {META_DIRTY_SET:?}"))
    })?;
    let dirty_set = decode_rkyv::<Vec<u64>>(dirty_guard.value())?;

    Ok(StoreMeta {
        format_version,
        head_revision,
        head_root_hash,
        next_seq,
        last_snapshot_rev,
        dirty_set,
    })
}

fn write_meta(
    meta_tbl: &mut redb::Table<'_, &'static str, &'static [u8]>,
    meta: &StoreMeta,
) -> Result<(), PigStoreError> {
    let dirty_bytes = encode_rkyv(&meta.dirty_set)?;
    let format_version = meta.format_version.to_le_bytes();
    let head_revision = meta.head_revision.to_le_bytes();
    let next_seq = meta.next_seq.to_le_bytes();
    let last_snapshot_rev = meta.last_snapshot_rev.to_le_bytes();

    meta_tbl.insert(META_FORMAT_VERSION, format_version.as_slice())?;
    meta_tbl.insert(META_HEAD_REVISION, head_revision.as_slice())?;
    meta_tbl.insert(META_HEAD_ROOT_HASH, meta.head_root_hash.as_slice())?;
    meta_tbl.insert(META_NEXT_SEQ, next_seq.as_slice())?;
    meta_tbl.insert(META_LAST_SNAPSHOT_REV, last_snapshot_rev.as_slice())?;
    meta_tbl.insert(META_DIRTY_SET, dirty_bytes.as_slice())?;
    Ok(())
}

fn read_bim_context<T: ReadableTable<&'static str, &'static [u8]>>(
    meta_tbl: &T,
) -> Result<ProjectBimContext, PigStoreError> {
    let Some(guard) = meta_tbl.get(META_BIM_CONTEXT)? else {
        return Ok(ProjectBimContext::default());
    };
    let stored = decode_rkyv::<StoredBimContext>(guard.value())?;
    Ok(ProjectBimContext::from(stored))
}

fn write_bim_context(
    meta_tbl: &mut redb::Table<'_, &'static str, &'static [u8]>,
    bim: &ProjectBimContext,
) -> Result<(), PigStoreError> {
    let stored = StoredBimContext::from(bim);
    let bytes = encode_rkyv(&stored)?;
    meta_tbl.insert(META_BIM_CONTEXT, bytes.as_slice())?;
    Ok(())
}

fn read_meta_fixed<const N: usize, T: ReadableTable<&'static str, &'static [u8]>>(
    meta_tbl: &T,
    key: &'static str,
) -> Result<[u8; N], PigStoreError> {
    let guard = meta_tbl
        .get(key)?
        .ok_or_else(|| PigStoreError::CorruptState(format!("missing META key {key:?}")))?;
    guard.value().try_into().map_err(|_| {
        PigStoreError::CorruptState(format!(
            "META key {key:?} expected {N} bytes, got {}",
            guard.value().len()
        ))
    })
}

fn align_bytes(bytes: &[u8]) -> rkyv::util::AlignedVec {
    let mut aligned = rkyv::util::AlignedVec::with_capacity(bytes.len());
    aligned.extend_from_slice(bytes);
    aligned
}

fn encode_rkyv<T>(value: &T) -> Result<rkyv::util::AlignedVec, PigStoreError>
where
    T: for<'a> rkyv::Serialize<
            rkyv::api::high::HighSerializer<
                rkyv::util::AlignedVec,
                rkyv::ser::allocator::ArenaHandle<'a>,
                rkyv::rancor::Error,
            >,
        >,
{
    Ok(rkyv::to_bytes::<rkyv::rancor::Error>(value)?)
}

fn decode_rkyv<T>(bytes: &[u8]) -> Result<T, PigStoreError>
where
    T: rkyv::Archive,
    T::Archived: rkyv::Portable
        + for<'a> rkyv::bytecheck::CheckBytes<rkyv::api::high::HighValidator<'a, rkyv::rancor::Error>>
        + rkyv::Deserialize<T, rkyv::api::high::HighDeserializer<rkyv::rancor::Error>>,
{
    let aligned = align_bytes(bytes);
    let archived = rkyv::access::<T::Archived, rkyv::rancor::Error>(aligned.as_slice())?;
    Ok(rkyv::deserialize::<T, rkyv::rancor::Error>(archived)?)
}

#[derive(Debug, Clone, PartialEq, Eq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
struct StoreMeta {
    format_version: u32,
    head_revision: u64,
    head_root_hash: [u8; 32],
    next_seq: u64,
    last_snapshot_rev: u64,
    dirty_set: Vec<u64>,
}

impl StoreMeta {
    const fn empty() -> Self {
        Self {
            format_version: CURRENT_SCHEMA_VERSION,
            head_revision: 0,
            head_root_hash: ContentHash::ZERO.0,
            next_seq: 0,
            last_snapshot_rev: 0,
            dirty_set: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
struct StoredInFlightDraft {
    base_revision: u64,
    base_root_hash: [u8; 32],
    saved_at_ms: u64,
    payload_json: String,
}

impl From<&InFlightDraft> for StoredInFlightDraft {
    fn from(draft: &InFlightDraft) -> Self {
        Self {
            base_revision: draft.base_revision,
            base_root_hash: draft.base_root_hash,
            saved_at_ms: draft.saved_at_ms,
            payload_json: draft.payload_json.clone(),
        }
    }
}

impl From<StoredInFlightDraft> for InFlightDraft {
    fn from(stored: StoredInFlightDraft) -> Self {
        Self {
            base_revision: stored.base_revision,
            base_root_hash: stored.base_root_hash,
            saved_at_ms: stored.saved_at_ms,
            payload_json: stored.payload_json,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
enum StoredNodeKind {
    Datum,
    Parameter,
    SketchConstraint,
    SolidFeature,
    Assembly,
    Opening,
    Space,
}

impl From<NodeKind> for StoredNodeKind {
    fn from(kind: NodeKind) -> Self {
        match kind {
            NodeKind::Datum => Self::Datum,
            NodeKind::Parameter => Self::Parameter,
            NodeKind::SketchConstraint => Self::SketchConstraint,
            NodeKind::SolidFeature => Self::SolidFeature,
            NodeKind::Assembly => Self::Assembly,
            NodeKind::Opening => Self::Opening,
            NodeKind::Space => Self::Space,
        }
    }
}

impl From<StoredNodeKind> for NodeKind {
    fn from(kind: StoredNodeKind) -> Self {
        match kind {
            StoredNodeKind::Datum => Self::Datum,
            StoredNodeKind::Parameter => Self::Parameter,
            StoredNodeKind::SketchConstraint => Self::SketchConstraint,
            StoredNodeKind::SolidFeature => Self::SolidFeature,
            StoredNodeKind::Assembly => Self::Assembly,
            StoredNodeKind::Opening => Self::Opening,
            StoredNodeKind::Space => Self::Space,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
enum StoredSurfaceKind {
    Plane,
    Cylinder,
    Cone,
    Sphere,
    Torus,
    Nurbs,
}

impl From<SurfaceKindRef> for StoredSurfaceKind {
    fn from(kind: SurfaceKindRef) -> Self {
        match kind {
            SurfaceKindRef::Plane => Self::Plane,
            SurfaceKindRef::Cylinder => Self::Cylinder,
            SurfaceKindRef::Cone => Self::Cone,
            SurfaceKindRef::Sphere => Self::Sphere,
            SurfaceKindRef::Torus => Self::Torus,
            SurfaceKindRef::Nurbs => Self::Nurbs,
        }
    }
}

impl From<StoredSurfaceKind> for SurfaceKindRef {
    fn from(kind: StoredSurfaceKind) -> Self {
        match kind {
            StoredSurfaceKind::Plane => Self::Plane,
            StoredSurfaceKind::Cylinder => Self::Cylinder,
            StoredSurfaceKind::Cone => Self::Cone,
            StoredSurfaceKind::Sphere => Self::Sphere,
            StoredSurfaceKind::Torus => Self::Torus,
            StoredSurfaceKind::Nurbs => Self::Nurbs,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
struct StoredTopoTag {
    source: u32,
    index: u32,
    generation: u32,
}

impl From<TopoTagRef> for StoredTopoTag {
    fn from(tag: TopoTagRef) -> Self {
        Self {
            source: tag.source,
            index: tag.index,
            generation: tag.generation,
        }
    }
}

impl From<StoredTopoTag> for TopoTagRef {
    fn from(tag: StoredTopoTag) -> Self {
        Self {
            source: tag.source,
            index: tag.index,
            generation: tag.generation,
        }
    }
}

#[derive(Debug, Clone, PartialEq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
struct StoredFaceSignature {
    kind: StoredSurfaceKind,
    normal: [f64; 3],
    centroid: [f64; 3],
    area: f64,
}

impl From<&FaceSignatureRef> for StoredFaceSignature {
    fn from(sig: &FaceSignatureRef) -> Self {
        Self {
            kind: sig.kind.into(),
            normal: sig.normal,
            centroid: sig.centroid,
            area: sig.area,
        }
    }
}

impl From<StoredFaceSignature> for FaceSignatureRef {
    fn from(sig: StoredFaceSignature) -> Self {
        Self {
            kind: sig.kind.into(),
            normal: sig.normal,
            centroid: sig.centroid,
            area: sig.area,
        }
    }
}

#[derive(Debug, Clone, PartialEq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
enum StoredAnchor {
    GridLine {
        grid_id: u64,
        offset_m: f64,
    },
    GridIntersection {
        grid_u: u64,
        grid_v: u64,
        level: u64,
    },
    LevelDatum {
        level_id: u64,
        elevation_offset_m: f64,
    },
    CenterlineParam {
        host_id: u64,
        t: f64,
        lateral_offset_m: f64,
    },
    OpeningAnchor {
        opening_guid: String,
    },
    FaceAnchor {
        host_id: u64,
        topo_tag: StoredTopoTag,
        fallback_signature: StoredFaceSignature,
    },
}

impl From<&DatumAnchor> for StoredAnchor {
    fn from(anchor: &DatumAnchor) -> Self {
        match anchor {
            DatumAnchor::GridLine { grid_id, offset_m } => Self::GridLine {
                grid_id: grid_id.0,
                offset_m: *offset_m,
            },
            DatumAnchor::GridIntersection {
                grid_u,
                grid_v,
                level,
            } => Self::GridIntersection {
                grid_u: grid_u.0,
                grid_v: grid_v.0,
                level: level.0,
            },
            DatumAnchor::LevelDatum {
                level_id,
                elevation_offset_m,
            } => Self::LevelDatum {
                level_id: level_id.0,
                elevation_offset_m: *elevation_offset_m,
            },
            DatumAnchor::CenterlineParam {
                host_id,
                t,
                lateral_offset_m,
            } => Self::CenterlineParam {
                host_id: host_id.0,
                t: *t,
                lateral_offset_m: *lateral_offset_m,
            },
            DatumAnchor::OpeningAnchor { opening_guid } => Self::OpeningAnchor {
                opening_guid: opening_guid.0.clone(),
            },
            DatumAnchor::FaceAnchor {
                host_id,
                topo_tag,
                fallback_signature,
            } => Self::FaceAnchor {
                host_id: host_id.0,
                topo_tag: (*topo_tag).into(),
                fallback_signature: fallback_signature.into(),
            },
        }
    }
}

impl From<StoredAnchor> for DatumAnchor {
    fn from(anchor: StoredAnchor) -> Self {
        match anchor {
            StoredAnchor::GridLine { grid_id, offset_m } => Self::GridLine {
                grid_id: NodeId(grid_id),
                offset_m,
            },
            StoredAnchor::GridIntersection {
                grid_u,
                grid_v,
                level,
            } => Self::GridIntersection {
                grid_u: NodeId(grid_u),
                grid_v: NodeId(grid_v),
                level: NodeId(level),
            },
            StoredAnchor::LevelDatum {
                level_id,
                elevation_offset_m,
            } => Self::LevelDatum {
                level_id: NodeId(level_id),
                elevation_offset_m,
            },
            StoredAnchor::CenterlineParam {
                host_id,
                t,
                lateral_offset_m,
            } => Self::CenterlineParam {
                host_id: NodeId(host_id),
                t,
                lateral_offset_m,
            },
            StoredAnchor::OpeningAnchor { opening_guid } => Self::OpeningAnchor {
                opening_guid: ElementGuid(opening_guid),
            },
            StoredAnchor::FaceAnchor {
                host_id,
                topo_tag,
                fallback_signature,
            } => Self::FaceAnchor {
                host_id: NodeId(host_id),
                topo_tag: topo_tag.into(),
                fallback_signature: fallback_signature.into(),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
enum StoredPayload {
    DatumPlane {
        origin: [f64; 3],
        normal: [f64; 3],
    },
    GridAxis {
        start: [f64; 2],
        end: [f64; 2],
        label: String,
    },
    Level {
        elevation_m: f64,
        name: String,
    },
    ScalarParam {
        value: f64,
        unit: String,
    },
    BoxSolid {
        origin: [f64; 3],
        size: [f64; 3],
    },
    CylinderSolid {
        origin: [f64; 3],
        axis: [f64; 3],
        radius: f64,
        height: f64,
    },
    Placement {
        parent: Option<u64>,
        matrix: [[f64; 4]; 4],
    },
    CustomJsonBytes(Vec<u8>),
    CustomMsgPack(Vec<u8>),
}

impl TryFrom<&NodePayload> for StoredPayload {
    type Error = PigStoreError;

    fn try_from(payload: &NodePayload) -> Result<Self, Self::Error> {
        Ok(match payload {
            NodePayload::DatumPlane { origin, normal } => Self::DatumPlane {
                origin: *origin,
                normal: *normal,
            },
            NodePayload::GridAxis { start, end, label } => Self::GridAxis {
                start: *start,
                end: *end,
                label: label.clone(),
            },
            NodePayload::Level { elevation_m, name } => Self::Level {
                elevation_m: *elevation_m,
                name: name.clone(),
            },
            NodePayload::ScalarParam { value, unit } => Self::ScalarParam {
                value: *value,
                unit: unit.clone(),
            },
            NodePayload::BoxSolid { origin, size } => Self::BoxSolid {
                origin: *origin,
                size: *size,
            },
            NodePayload::CylinderSolid {
                origin,
                axis,
                radius,
                height,
            } => Self::CylinderSolid {
                origin: *origin,
                axis: *axis,
                radius: *radius,
                height: *height,
            },
            NodePayload::Placement { parent, matrix } => Self::Placement {
                parent: parent.map(|id| id.0),
                matrix: *matrix,
            },
            NodePayload::CustomJson(val) => {
                let bytes = serde_json::to_vec(val)
                    .map_err(|err| PigStoreError::Archive(err.to_string()))?;
                Self::CustomJsonBytes(bytes)
            }
            NodePayload::CustomMsgPack(bytes) => Self::CustomMsgPack(bytes.clone()),
        })
    }
}

impl TryFrom<StoredPayload> for NodePayload {
    type Error = PigStoreError;

    fn try_from(payload: StoredPayload) -> Result<Self, Self::Error> {
        Ok(match payload {
            StoredPayload::DatumPlane { origin, normal } => Self::DatumPlane { origin, normal },
            StoredPayload::GridAxis { start, end, label } => Self::GridAxis { start, end, label },
            StoredPayload::Level { elevation_m, name } => Self::Level { elevation_m, name },
            StoredPayload::ScalarParam { value, unit } => Self::ScalarParam { value, unit },
            StoredPayload::BoxSolid { origin, size } => Self::BoxSolid { origin, size },
            StoredPayload::CylinderSolid {
                origin,
                axis,
                radius,
                height,
            } => Self::CylinderSolid {
                origin,
                axis,
                radius,
                height,
            },
            StoredPayload::Placement { parent, matrix } => Self::Placement {
                parent: parent.map(NodeId),
                matrix,
            },
            StoredPayload::CustomJsonBytes(bytes) => {
                let val = serde_json::from_slice(&bytes)
                    .map_err(|err| PigStoreError::Archive(err.to_string()))?;
                Self::CustomJson(val)
            }
            StoredPayload::CustomMsgPack(bytes) => Self::CustomMsgPack(bytes),
        })
    }
}

#[derive(Debug, Clone, PartialEq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
struct StoredNode {
    id: u64,
    guid: String,
    name: String,
    kind: StoredNodeKind,
    inputs: Vec<u64>,
    anchors: Vec<StoredAnchor>,
    payload: StoredPayload,
    content_hash: [u8; 32],
}

impl TryFrom<&PigNode> for StoredNode {
    type Error = PigStoreError;

    fn try_from(node: &PigNode) -> Result<Self, Self::Error> {
        Ok(Self {
            id: node.id.0,
            guid: node.guid.0.clone(),
            name: node.name.clone(),
            kind: node.kind.into(),
            inputs: node.inputs.iter().map(|id| id.0).collect(),
            anchors: node.anchors.iter().map(StoredAnchor::from).collect(),
            payload: StoredPayload::try_from(&node.payload)?,
            content_hash: node.content_hash.0,
        })
    }
}

impl TryFrom<StoredNode> for PigNode {
    type Error = PigStoreError;

    fn try_from(node: StoredNode) -> Result<Self, Self::Error> {
        Ok(Self {
            id: NodeId(node.id),
            guid: ElementGuid(node.guid),
            name: node.name,
            kind: node.kind.into(),
            inputs: node.inputs.into_iter().map(NodeId).collect(),
            anchors: node.anchors.into_iter().map(DatumAnchor::from).collect(),
            payload: NodePayload::try_from(node.payload)?,
            content_hash: ContentHash(node.content_hash),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
enum StoredConflictResolution {
    RelaxConstraint,
    BreakAssociativity,
    Revert,
}

impl From<ConflictResolution> for StoredConflictResolution {
    fn from(res: ConflictResolution) -> Self {
        match res {
            ConflictResolution::RelaxConstraint => Self::RelaxConstraint,
            ConflictResolution::BreakAssociativity => Self::BreakAssociativity,
            ConflictResolution::Revert => Self::Revert,
        }
    }
}

impl From<StoredConflictResolution> for ConflictResolution {
    fn from(res: StoredConflictResolution) -> Self {
        match res {
            StoredConflictResolution::RelaxConstraint => Self::RelaxConstraint,
            StoredConflictResolution::BreakAssociativity => Self::BreakAssociativity,
            StoredConflictResolution::Revert => Self::Revert,
        }
    }
}

#[derive(Debug, Clone, PartialEq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
enum StoredCommand {
    UpsertNode {
        node: StoredNode,
    },
    RemoveNode {
        id: u64,
    },
    SetPayload {
        id: u64,
        payload: StoredPayload,
    },
    AttachAnchor {
        id: u64,
        anchor: StoredAnchor,
    },
    RehostOrphan {
        id: u64,
        anchor_index: u64,
        new_anchor: StoredAnchor,
    },
    ResolveConstraintConflict {
        id: u64,
        resolution: StoredConflictResolution,
    },
    SetSharedCoordinates {
        coords: StoredSharedCoordinates,
    },
    SetMaterialOverride {
        id: u64,
        spec: Option<StoredPbrMaterialSpec>,
    },
}

impl TryFrom<&Command> for StoredCommand {
    type Error = PigStoreError;

    fn try_from(cmd: &Command) -> Result<Self, Self::Error> {
        Ok(match cmd {
            Command::UpsertNode { node } => Self::UpsertNode {
                node: StoredNode::try_from(node)?,
            },
            Command::RemoveNode { id } => Self::RemoveNode { id: id.0 },
            Command::SetPayload { id, payload } => Self::SetPayload {
                id: id.0,
                payload: StoredPayload::try_from(payload)?,
            },
            Command::AttachAnchor { id, anchor } => Self::AttachAnchor {
                id: id.0,
                anchor: StoredAnchor::from(anchor),
            },
            Command::RehostOrphan {
                id,
                anchor_index,
                new_anchor,
            } => Self::RehostOrphan {
                id: id.0,
                anchor_index: u64::try_from(*anchor_index)
                    .map_err(|_| PigStoreError::Archive("anchor_index exceeds u64".to_owned()))?,
                new_anchor: StoredAnchor::from(new_anchor),
            },
            Command::ResolveConstraintConflict { id, resolution } => {
                Self::ResolveConstraintConflict {
                    id: id.0,
                    resolution: (*resolution).into(),
                }
            }
            Command::SetSharedCoordinates { coords } => Self::SetSharedCoordinates {
                coords: StoredSharedCoordinates {
                    crs_epsg: coords.crs_epsg,
                    project_base_point_m: coords.project_base_point_m,
                    survey_point_m: coords.survey_point_m,
                    true_north_rad: coords.true_north_rad,
                },
            },
            Command::SetMaterialOverride { id, spec } => Self::SetMaterialOverride {
                id: id.0,
                spec: spec.as_ref().map(StoredPbrMaterialSpec::from),
            },
        })
    }
}

impl TryFrom<StoredCommand> for Command {
    type Error = PigStoreError;

    fn try_from(cmd: StoredCommand) -> Result<Self, Self::Error> {
        Ok(match cmd {
            StoredCommand::UpsertNode { node } => Self::UpsertNode {
                node: PigNode::try_from(node)?,
            },
            StoredCommand::RemoveNode { id } => Self::RemoveNode { id: NodeId(id) },
            StoredCommand::SetPayload { id, payload } => Self::SetPayload {
                id: NodeId(id),
                payload: NodePayload::try_from(payload)?,
            },
            StoredCommand::AttachAnchor { id, anchor } => Self::AttachAnchor {
                id: NodeId(id),
                anchor: DatumAnchor::from(anchor),
            },
            StoredCommand::RehostOrphan {
                id,
                anchor_index,
                new_anchor,
            } => Self::RehostOrphan {
                id: NodeId(id),
                anchor_index: usize::try_from(anchor_index).map_err(|_| {
                    PigStoreError::CorruptState(format!(
                        "anchor_index {anchor_index} exceeds usize"
                    ))
                })?,
                new_anchor: DatumAnchor::from(new_anchor),
            },
            StoredCommand::ResolveConstraintConflict { id, resolution } => {
                Self::ResolveConstraintConflict {
                    id: NodeId(id),
                    resolution: resolution.into(),
                }
            }
            StoredCommand::SetSharedCoordinates { coords } => Self::SetSharedCoordinates {
                coords: SharedCoordinates {
                    crs_epsg: coords.crs_epsg,
                    project_base_point_m: coords.project_base_point_m,
                    survey_point_m: coords.survey_point_m,
                    true_north_rad: coords.true_north_rad,
                },
            },
            StoredCommand::SetMaterialOverride { id, spec } => Self::SetMaterialOverride {
                id: NodeId(id),
                spec: spec.map(PbrMaterialSpec::from),
            },
        })
    }
}

#[derive(Debug, Clone, PartialEq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
struct StoredCommandRecord {
    seq: u64,
    revision: u64,
    actor: String,
    timestamp_utc_ns: u64,
    commands: Vec<StoredCommand>,
    pre_root_hash: [u8; 32],
    post_root_hash: [u8; 32],
    affected_nodes: Vec<u64>,
}

impl TryFrom<&CommandRecord> for StoredCommandRecord {
    type Error = PigStoreError;

    fn try_from(record: &CommandRecord) -> Result<Self, Self::Error> {
        let mut commands = Vec::with_capacity(record.commands.len());
        for cmd in &record.commands {
            commands.push(StoredCommand::try_from(cmd)?);
        }
        Ok(Self {
            seq: record.seq,
            revision: record.revision.0,
            actor: record.actor.0.clone(),
            timestamp_utc_ns: record.timestamp_utc_ns,
            commands,
            pre_root_hash: record.pre_root_hash.0,
            post_root_hash: record.post_root_hash.0,
            affected_nodes: record.affected_nodes.iter().map(|id| id.0).collect(),
        })
    }
}

impl TryFrom<StoredCommandRecord> for CommandRecord {
    type Error = PigStoreError;

    fn try_from(record: StoredCommandRecord) -> Result<Self, Self::Error> {
        let mut commands = Vec::with_capacity(record.commands.len());
        for cmd in record.commands {
            commands.push(Command::try_from(cmd)?);
        }
        Ok(Self {
            seq: record.seq,
            revision: RevisionId(record.revision),
            actor: ActorId(record.actor),
            timestamp_utc_ns: record.timestamp_utc_ns,
            commands,
            pre_root_hash: ContentHash(record.pre_root_hash),
            post_root_hash: ContentHash(record.post_root_hash),
            affected_nodes: record.affected_nodes.into_iter().map(NodeId).collect(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
struct StoredNodeBimMeta {
    node_id: u64,
    created_phase: u32,
    demolished_phase: Option<u32>,
    design_option: Option<u32>,
    workset: u32,
}

#[derive(Debug, Clone, PartialEq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
struct StoredPhaseDefinition {
    id: u32,
    name: String,
    sequence: u32,
}

#[derive(Debug, Clone, PartialEq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
struct StoredDesignOption {
    id: u32,
    set_id: u32,
    name: String,
    is_primary: bool,
}

#[derive(Debug, Clone, PartialEq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
struct StoredWorksetDefinition {
    id: u32,
    name: String,
    open_by_default: bool,
    editable_by: Option<String>,
}

#[derive(Debug, Clone, PartialEq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
struct StoredSharedCoordinates {
    crs_epsg: Option<u32>,
    project_base_point_m: [f64; 3],
    survey_point_m: [f64; 3],
    true_north_rad: f64,
}

impl Default for StoredSharedCoordinates {
    fn default() -> Self {
        Self {
            crs_epsg: None,
            project_base_point_m: [0.0; 3],
            survey_point_m: [0.0; 3],
            true_north_rad: 0.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
struct StoredPbrMaterialSpec {
    base_color_rgba: [f32; 4],
    roughness: f32,
    metallic: f32,
    normal_strength: f32,
    texture_atlas_tag: Option<String>,
}

impl From<&PbrMaterialSpec> for StoredPbrMaterialSpec {
    fn from(spec: &PbrMaterialSpec) -> Self {
        Self {
            base_color_rgba: spec.base_color_rgba,
            roughness: spec.roughness,
            metallic: spec.metallic,
            normal_strength: spec.normal_strength,
            texture_atlas_tag: spec.texture_atlas_tag.clone(),
        }
    }
}

impl From<StoredPbrMaterialSpec> for PbrMaterialSpec {
    fn from(stored: StoredPbrMaterialSpec) -> Self {
        Self {
            base_color_rgba: stored.base_color_rgba,
            roughness: stored.roughness,
            metallic: stored.metallic,
            normal_strength: stored.normal_strength,
            texture_atlas_tag: stored.texture_atlas_tag,
        }
    }
}

#[derive(Debug, Clone, PartialEq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
struct StoredNodeMaterialOverride {
    node_id: u64,
    spec: StoredPbrMaterialSpec,
}

#[derive(Debug, Clone, PartialEq, Default, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
struct StoredBimContext {
    node_meta: Vec<StoredNodeBimMeta>,
    phases: Vec<StoredPhaseDefinition>,
    design_options: Vec<StoredDesignOption>,
    worksets: Vec<StoredWorksetDefinition>,
    shared_coords: StoredSharedCoordinates,
    material_overrides: Vec<StoredNodeMaterialOverride>,
}

impl From<&ProjectBimContext> for StoredBimContext {
    fn from(bim: &ProjectBimContext) -> Self {
        Self {
            node_meta: bim
                .node_meta
                .iter()
                .map(|(&id, meta)| StoredNodeBimMeta {
                    node_id: id.0,
                    created_phase: meta.phase.created.0,
                    demolished_phase: meta.phase.demolished.map(|p| p.0),
                    design_option: meta.design_option.map(|o| o.0),
                    workset: meta.workset.0,
                })
                .collect(),
            phases: bim
                .phases
                .iter()
                .map(|p| StoredPhaseDefinition {
                    id: p.id.0,
                    name: p.name.clone(),
                    sequence: p.sequence,
                })
                .collect(),
            design_options: bim
                .design_options
                .iter()
                .map(|o| StoredDesignOption {
                    id: o.id.0,
                    set_id: o.set_id.0,
                    name: o.name.clone(),
                    is_primary: o.is_primary,
                })
                .collect(),
            worksets: bim
                .worksets
                .iter()
                .map(|w| StoredWorksetDefinition {
                    id: w.id.0,
                    name: w.name.clone(),
                    open_by_default: w.open_by_default,
                    editable_by: w.editable_by.as_ref().map(|a| a.0.clone()),
                })
                .collect(),
            shared_coords: StoredSharedCoordinates {
                crs_epsg: bim.shared_coords.crs_epsg,
                project_base_point_m: bim.shared_coords.project_base_point_m,
                survey_point_m: bim.shared_coords.survey_point_m,
                true_north_rad: bim.shared_coords.true_north_rad,
            },
            material_overrides: bim
                .material_overrides
                .iter()
                .map(|(&id, spec)| StoredNodeMaterialOverride {
                    node_id: id.0,
                    spec: StoredPbrMaterialSpec::from(spec),
                })
                .collect(),
        }
    }
}

impl From<StoredBimContext> for ProjectBimContext {
    fn from(stored: StoredBimContext) -> Self {
        let mut node_meta = BTreeMap::new();
        for entry in stored.node_meta {
            node_meta.insert(
                NodeId(entry.node_id),
                NodeBimMeta {
                    phase: NodePhase {
                        created: PhaseId(entry.created_phase),
                        demolished: entry.demolished_phase.map(PhaseId),
                    },
                    design_option: entry.design_option.map(DesignOptionId),
                    workset: WorksetId(entry.workset),
                },
            );
        }
        let mut material_overrides = BTreeMap::new();
        for entry in stored.material_overrides {
            material_overrides.insert(NodeId(entry.node_id), PbrMaterialSpec::from(entry.spec));
        }
        Self {
            node_meta,
            phases: stored
                .phases
                .into_iter()
                .map(|p| PhaseDefinition {
                    id: PhaseId(p.id),
                    name: p.name,
                    sequence: p.sequence,
                })
                .collect(),
            design_options: stored
                .design_options
                .into_iter()
                .map(|o| DesignOption {
                    id: DesignOptionId(o.id),
                    set_id: DesignOptionSetId(o.set_id),
                    name: o.name,
                    is_primary: o.is_primary,
                })
                .collect(),
            worksets: stored
                .worksets
                .into_iter()
                .map(|w| WorksetDefinition {
                    id: WorksetId(w.id),
                    name: w.name,
                    open_by_default: w.open_by_default,
                    editable_by: w.editable_by.map(ActorId),
                })
                .collect(),
            shared_coords: SharedCoordinates {
                crs_epsg: stored.shared_coords.crs_epsg,
                project_base_point_m: stored.shared_coords.project_base_point_m,
                survey_point_m: stored.shared_coords.survey_point_m,
                true_north_rad: stored.shared_coords.true_north_rad,
            },
            material_overrides,
        }
    }
}

#[derive(Debug, Clone, PartialEq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[rkyv(derive(Debug))]
struct StoredSnapshot {
    revision: u64,
    root_hash: [u8; 32],
    nodes: Vec<StoredNode>,
    bim_context: StoredBimContext,
}

impl TryFrom<&PigGraph> for StoredSnapshot {
    type Error = PigStoreError;

    fn try_from(graph: &PigGraph) -> Result<Self, Self::Error> {
        let mut nodes = Vec::with_capacity(graph.nodes().len());
        for node in graph.nodes().values() {
            nodes.push(StoredNode::try_from(node)?);
        }
        Ok(Self {
            revision: graph.revision().0,
            root_hash: graph.root_hash().0,
            nodes,
            bim_context: StoredBimContext::from(graph.bim_context()),
        })
    }
}

impl TryFrom<StoredSnapshot> for PigSnapshot {
    type Error = PigStoreError;

    fn try_from(snapshot: StoredSnapshot) -> Result<Self, Self::Error> {
        let mut nodes = BTreeMap::new();
        for stored_node in snapshot.nodes {
            let node = PigNode::try_from(stored_node)?;
            let id = node.id;
            if nodes.insert(id, node).is_some() {
                return Err(PigStoreError::CorruptState(format!(
                    "duplicate node {id} in stored snapshot {}",
                    snapshot.revision
                )));
            }
        }
        Ok(Self {
            revision: RevisionId(snapshot.revision),
            root_hash: ContentHash(snapshot.root_hash),
            nodes,
            bim_context: ProjectBimContext::from(snapshot.bim_context),
        })
    }
}

#[cfg(all(test, feature = "store"))]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use redb::ReadableTable;

    use super::{
        CURRENT_SCHEMA_VERSION, CompactionPolicy, DRAFT_WAL, EDGE_ANCHOR, EDGE_INPUT,
        EDGE_PLACEMENT_PARENT, InFlightDraft, META, META_DIRTY_SET, META_FORMAT_VERSION,
        META_HEAD_REVISION, META_HEAD_ROOT_HASH, MIN_SUPPORTED_SCHEMA_VERSION, MigrationReport,
        NODES, PigStore, REVISIONS, SNAPSHOTS, StoreMeta, decode_rkyv, encode_rkyv,
    };
    use crate::command::{Command, CommandBus, ConflictResolution};
    use crate::datum::{DatumAnchor, FaceSignatureRef, SurfaceKindRef, TopoTagRef};
    use crate::error::{PigError, PigStoreError};
    use crate::graph::{NodeKind, NodePayload, PigNode};
    use crate::ids::{ActorId, ContentHash, ElementGuid, NodeId, RevisionId};

    static NEXT_TEST_ID: AtomicU64 = AtomicU64::new(1);

    struct TempStoreDir {
        dir: PathBuf,
    }

    impl TempStoreDir {
        fn create(label: &str) -> Result<Self, std::io::Error> {
            let seq = NEXT_TEST_ID.fetch_add(1, Ordering::Relaxed);
            let ns = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let dir = std::env::temp_dir().join(format!(
                "aecr_pig_store_{label}_{}_{ns}_{seq}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir)?;
            Ok(Self { dir })
        }

        fn db_path(&self, name: &str) -> PathBuf {
            self.dir.join(name)
        }
    }

    impl Drop for TempStoreDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn make_node(
        id: u64,
        kind: NodeKind,
        inputs: Vec<NodeId>,
        anchors: Vec<DatumAnchor>,
        payload: NodePayload,
    ) -> PigNode {
        PigNode {
            id: NodeId(id),
            guid: ElementGuid::from_seed(&id.to_le_bytes()),
            name: format!("node_{id}"),
            kind,
            inputs,
            anchors,
            payload,
            content_hash: ContentHash::ZERO,
        }
    }

    fn face_anchor(host_id: u64) -> DatumAnchor {
        DatumAnchor::FaceAnchor {
            host_id: NodeId(host_id),
            topo_tag: TopoTagRef::new(0, 3, 2),
            fallback_signature: FaceSignatureRef {
                kind: SurfaceKindRef::Cylinder,
                normal: [0.0, 1.0, 0.0],
                centroid: [1.5, 0.5, 2.0],
                area: 12.25,
            },
        }
    }

    fn identity_matrix_shifted(dx: f64, dy: f64, dz: f64) -> [[f64; 4]; 4] {
        [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [dx, dy, dz, 1.0],
        ]
    }

    fn open_and_seed_all_variants(path: &Path) -> Result<(PigStore, CommandBus), PigError> {
        let store = PigStore::open(path)?;
        let mut bus = CommandBus::new();
        let actor = ActorId::new("architect-a3");

        let nodes = vec![
            make_node(
                1,
                NodeKind::Datum,
                vec![],
                vec![],
                NodePayload::DatumPlane {
                    origin: [0.0, 0.0, 0.0],
                    normal: [0.0, 0.0, 1.0],
                },
            ),
            make_node(
                2,
                NodeKind::Datum,
                vec![NodeId(1)],
                vec![],
                NodePayload::GridAxis {
                    start: [0.0, 0.0],
                    end: [20.0, 0.0],
                    label: "A".to_owned(),
                },
            ),
            make_node(
                3,
                NodeKind::Datum,
                vec![NodeId(1)],
                vec![],
                NodePayload::Level {
                    elevation_m: 3.6,
                    name: "Level 02".to_owned(),
                },
            ),
            make_node(
                4,
                NodeKind::Parameter,
                vec![],
                vec![],
                NodePayload::ScalarParam {
                    value: 0.35,
                    unit: "m".to_owned(),
                },
            ),
            make_node(
                5,
                NodeKind::Assembly,
                vec![NodeId(3)],
                vec![DatumAnchor::LevelDatum {
                    level_id: NodeId(3),
                    elevation_offset_m: 0.0,
                }],
                NodePayload::Placement {
                    parent: None,
                    matrix: identity_matrix_shifted(10.0, 20.0, 3.6),
                },
            ),
            make_node(
                6,
                NodeKind::SolidFeature,
                vec![NodeId(2), NodeId(4)],
                vec![
                    DatumAnchor::GridLine {
                        grid_id: NodeId(2),
                        offset_m: 0.15,
                    },
                    DatumAnchor::GridIntersection {
                        grid_u: NodeId(2),
                        grid_v: NodeId(2),
                        level: NodeId(3),
                    },
                ],
                NodePayload::BoxSolid {
                    origin: [0.0, -0.15, 0.0],
                    size: [6.0, 0.35, 3.6],
                },
            ),
            make_node(
                7,
                NodeKind::SolidFeature,
                vec![NodeId(5)],
                vec![DatumAnchor::CenterlineParam {
                    host_id: NodeId(6),
                    t: 0.5,
                    lateral_offset_m: 0.0,
                }],
                NodePayload::CylinderSolid {
                    origin: [3.0, 0.0, 0.0],
                    axis: [0.0, 0.0, 1.0],
                    radius: 0.25,
                    height: 3.6,
                },
            ),
            make_node(
                8,
                NodeKind::Opening,
                vec![NodeId(6)],
                vec![
                    DatumAnchor::OpeningAnchor {
                        opening_guid: ElementGuid::from_seed(b"door-8"),
                    },
                    face_anchor(6),
                ],
                NodePayload::Placement {
                    parent: Some(NodeId(5)),
                    matrix: identity_matrix_shifted(2.0, 0.0, 0.0),
                },
            ),
            make_node(
                9,
                NodeKind::SketchConstraint,
                vec![NodeId(6)],
                vec![],
                NodePayload::CustomJson(serde_json::json!({
                    "kind": "parallel",
                    "relaxed": false,
                    "tolerance_mm": 0.25,
                    "tags": ["structural", null, 42]
                })),
            ),
            make_node(
                10,
                NodeKind::Space,
                vec![NodeId(3), NodeId(6)],
                vec![],
                NodePayload::CustomJson(serde_json::json!({
                    "room": "Lobby",
                    "area_m2": 48.5,
                    "fire_compartment": true
                })),
            ),
        ];

        let batch = nodes
            .into_iter()
            .map(|node| Command::UpsertNode { node })
            .collect();
        let _ = bus.apply_batch(actor.clone(), 1_000, batch)?;
        let _ = bus.apply(
            actor.clone(),
            2_000,
            Command::ResolveConstraintConflict {
                id: NodeId(9),
                resolution: ConflictResolution::RelaxConstraint,
            },
        )?;
        let _ = bus.apply(
            actor,
            3_000,
            Command::AttachAnchor {
                id: NodeId(10),
                anchor: DatumAnchor::LevelDatum {
                    level_id: NodeId(3),
                    elevation_offset_m: 0.0,
                },
            },
        )?;

        store.save_full(&bus)?;
        Ok((store, bus))
    }

    #[test]
    fn full_roundtrip_all_variants_and_reopen_parity() -> Result<(), Box<dyn std::error::Error>> {
        let tmp = TempStoreDir::create("roundtrip")?;
        let db_path = tmp.db_path("project.redb");
        let (store, bus) = open_and_seed_all_variants(&db_path)?;
        store.verify_integrity()?;
        drop(store);

        let reopened = PigStore::open(&db_path)?;
        reopened.verify_integrity()?;
        let loaded_graph = reopened.load_graph()?;
        let loaded_bus = reopened.load_bus()?;

        assert_eq!(loaded_graph.revision(), bus.graph().revision());
        assert_eq!(loaded_graph.root_hash(), bus.graph().root_hash());
        assert_eq!(loaded_graph.dirty_nodes(), bus.graph().dirty_nodes());
        assert_eq!(loaded_graph.nodes(), bus.graph().nodes());

        assert_eq!(loaded_bus.graph().revision(), bus.graph().revision());
        assert_eq!(loaded_bus.graph().root_hash(), bus.graph().root_hash());
        assert_eq!(loaded_bus.graph().nodes(), bus.graph().nodes());
        assert_eq!(loaded_bus.history(), bus.history());

        let node8 = reopened
            .get_node(NodeId(8))?
            .ok_or(PigError::NodeNotFound(NodeId(8)))?;
        assert_eq!(Some(&node8), bus.graph().get(NodeId(8)));

        let node9 = reopened
            .get_node(NodeId(9))?
            .ok_or(PigError::NodeNotFound(NodeId(9)))?;
        assert_eq!(Some(&node9), bus.graph().get(NodeId(9)));

        let history_slice = reopened.history_range(1, 2)?;
        assert_eq!(history_slice.as_slice(), &bus.history()[1..=2]);
        assert!(reopened.history_range(5, 2)?.is_empty());

        let snap = reopened
            .load_snapshot(bus.graph().revision())?
            .ok_or_else(|| {
                PigError::Store(PigStoreError::CorruptState(
                    "missing initial snapshot".into(),
                ))
            })?;
        assert_eq!(snap, bus.snapshot());
        assert!(reopened.load_snapshot(RevisionId(999))?.is_none());

        // Meta DTO itself cleanly round-trips through rkyv.
        let sample_meta = StoreMeta {
            format_version: 1,
            head_revision: 3,
            head_root_hash: bus.graph().root_hash().0,
            next_seq: 3,
            last_snapshot_rev: 3,
            dirty_set: vec![1, 8, 9],
        };
        let encoded_meta = encode_rkyv(&sample_meta)?;
        let decoded_meta: StoreMeta = decode_rkyv(encoded_meta.as_slice())?;
        assert_eq!(decoded_meta, sample_meta);

        Ok(())
    }

    #[test]
    fn edges_and_rev_edges_adjacency_parity_across_upserts_and_removals()
    -> Result<(), Box<dyn std::error::Error>> {
        let tmp = TempStoreDir::create("edges")?;
        let db_path = tmp.db_path("edges.redb");
        let ref_path = tmp.db_path("reference.redb");

        let store = PigStore::open(&db_path)?;
        let mut bus = CommandBus::new();
        let actor = ActorId::new("edges-tester");

        let rec0 = bus.apply(
            actor.clone(),
            10,
            Command::UpsertNode {
                node: make_node(
                    1,
                    NodeKind::Datum,
                    vec![],
                    vec![],
                    NodePayload::Placement {
                        parent: None,
                        matrix: identity_matrix_shifted(0.0, 0.0, 0.0),
                    },
                ),
            },
        )?;
        store.commit_delta(&bus, &rec0)?;

        let rec1 = bus.apply(
            actor.clone(),
            20,
            Command::UpsertNode {
                node: make_node(
                    2,
                    NodeKind::Assembly,
                    vec![NodeId(1)],
                    vec![DatumAnchor::GridLine {
                        grid_id: NodeId(1),
                        offset_m: 0.5,
                    }],
                    NodePayload::Placement {
                        parent: Some(NodeId(1)),
                        matrix: identity_matrix_shifted(1.0, 0.0, 0.0),
                    },
                ),
            },
        )?;
        store.commit_delta(&bus, &rec1)?;

        let combined_mask = EDGE_INPUT | EDGE_ANCHOR | EDGE_PLACEMENT_PARENT;
        assert_eq!(
            store.outgoing_edges(NodeId(1))?,
            vec![(NodeId(2), combined_mask)]
        );
        assert_eq!(
            store.incoming_edges(NodeId(2))?,
            vec![(NodeId(1), combined_mask)]
        );

        // Add node 3 referencing node 2, then upsert node 2 dropping anchor & parent on 1.
        let rec2 = bus.apply(
            actor.clone(),
            30,
            Command::UpsertNode {
                node: make_node(
                    3,
                    NodeKind::SolidFeature,
                    vec![NodeId(2)],
                    vec![face_anchor(2)],
                    NodePayload::BoxSolid {
                        origin: [0.0, 0.0, 0.0],
                        size: [1.0, 1.0, 1.0],
                    },
                ),
            },
        )?;
        store.commit_delta(&bus, &rec2)?;

        let rec3 = bus.apply(
            actor.clone(),
            40,
            Command::UpsertNode {
                node: make_node(
                    2,
                    NodeKind::Assembly,
                    vec![NodeId(1)],
                    vec![],
                    NodePayload::Placement {
                        parent: None,
                        matrix: identity_matrix_shifted(2.0, 0.0, 0.0),
                    },
                ),
            },
        )?;
        store.commit_delta(&bus, &rec3)?;

        assert_eq!(
            store.outgoing_edges(NodeId(1))?,
            vec![(NodeId(2), EDGE_INPUT)]
        );
        assert_eq!(
            store.incoming_edges(NodeId(2))?,
            vec![(NodeId(1), EDGE_INPUT)]
        );
        assert_eq!(
            store.outgoing_edges(NodeId(2))?,
            vec![(NodeId(3), EDGE_INPUT | EDGE_ANCHOR)]
        );
        assert_eq!(
            store.incoming_edges(NodeId(3))?,
            vec![(NodeId(2), EDGE_INPUT | EDGE_ANCHOR)]
        );

        // Rehost orphan on node 3 to point to node 1 instead of node 2, and remove node 3 later.
        let rec4 = bus.apply(
            actor.clone(),
            50,
            Command::RehostOrphan {
                id: NodeId(3),
                anchor_index: 0,
                new_anchor: face_anchor(1),
            },
        )?;
        store.commit_delta(&bus, &rec4)?;
        assert_eq!(
            store.incoming_edges(NodeId(3))?,
            vec![(NodeId(1), EDGE_ANCHOR), (NodeId(2), EDGE_INPUT)]
        );
        assert_eq!(
            store.outgoing_edges(NodeId(1))?,
            vec![(NodeId(2), EDGE_INPUT), (NodeId(3), EDGE_ANCHOR)]
        );
        assert_eq!(
            store.outgoing_edges(NodeId(2))?,
            vec![(NodeId(3), EDGE_INPUT)]
        );

        let rec5 = bus.apply(actor, 60, Command::RemoveNode { id: NodeId(3) })?;
        store.commit_delta(&bus, &rec5)?;
        assert_eq!(
            store.outgoing_edges(NodeId(1))?,
            vec![(NodeId(2), EDGE_INPUT)]
        );
        assert!(store.outgoing_edges(NodeId(2))?.is_empty());
        assert!(store.incoming_edges(NodeId(3))?.is_empty());

        // Compare incremental store against full snapshot store for exact adjacency parity.
        let ref_store = PigStore::open(&ref_path)?;
        ref_store.save_full(&bus)?;
        for id in [NodeId(1), NodeId(2), NodeId(3)] {
            assert_eq!(store.outgoing_edges(id)?, ref_store.outgoing_edges(id)?);
            assert_eq!(store.incoming_edges(id)?, ref_store.incoming_edges(id)?);
        }
        store.verify_integrity()?;
        Ok(())
    }

    #[test]
    fn aborted_write_transaction_preserves_previous_revision_and_root_hash()
    -> Result<(), Box<dyn std::error::Error>> {
        let tmp = TempStoreDir::create("abort")?;
        let db_path = tmp.db_path("abort.redb");

        let store = PigStore::open(&db_path)?;
        let mut bus = CommandBus::new();
        let actor = ActorId::new("crash-tester");

        let rec0 = bus.apply(
            actor.clone(),
            100,
            Command::UpsertNode {
                node: make_node(
                    1,
                    NodeKind::Parameter,
                    vec![],
                    vec![],
                    NodePayload::ScalarParam {
                        value: 4.5,
                        unit: "m".to_owned(),
                    },
                ),
            },
        )?;
        store.commit_delta(&bus, &rec0)?;

        let expected_rev = bus.graph().revision();
        let expected_hash = bus.graph().root_hash();

        // Simulate mid-transaction crash via explicit abort.
        let write_txn = store.db.begin_write()?;
        {
            let mut meta_tbl = write_txn.open_table(META)?;
            let mut nodes_tbl = write_txn.open_table(NODES)?;
            let bogus_rev = 999_u64.to_le_bytes();
            let bogus_hash = [0xAA_u8; 32];
            meta_tbl.insert(META_HEAD_REVISION, bogus_rev.as_slice())?;
            meta_tbl.insert(META_HEAD_ROOT_HASH, bogus_hash.as_slice())?;
            let _ = nodes_tbl.remove(1)?;
        }
        write_txn.abort()?;

        // Simulate uncommitted transaction dropped on panic/early return.
        {
            let dropped_txn = store.db.begin_write()?;
            let mut meta_tbl = dropped_txn.open_table(META)?;
            let bogus_rev = 777_u64.to_le_bytes();
            meta_tbl.insert(META_HEAD_REVISION, bogus_rev.as_slice())?;
        }

        // Precondition mismatch in commit_delta must also reject cleanly without mutating state.
        let mut stale_bus = CommandBus::new();
        let stale_rec = stale_bus.apply(
            actor,
            200,
            Command::UpsertNode {
                node: make_node(
                    2,
                    NodeKind::Parameter,
                    vec![],
                    vec![],
                    NodePayload::ScalarParam {
                        value: 1.0,
                        unit: "m".to_owned(),
                    },
                ),
            },
        )?;
        let err = store.commit_delta(&stale_bus, &stale_rec);
        assert!(matches!(
            err,
            Err(PigError::Store(PigStoreError::CorruptState(_)))
        ));

        drop(store);
        let reopened = PigStore::open(&db_path)?;
        reopened.verify_integrity()?;
        let reloaded = reopened.load_graph()?;
        assert_eq!(reloaded.revision(), expected_rev);
        assert_eq!(reloaded.root_hash(), expected_hash);
        assert!(reloaded.get(NodeId(1)).is_some());
        assert!(reloaded.get(NodeId(2)).is_none());
        Ok(())
    }

    #[test]
    fn corrupt_rkyv_archive_bytes_rejected_cleanly_via_bytecheck()
    -> Result<(), Box<dyn std::error::Error>> {
        let tmp = TempStoreDir::create("corrupt")?;
        let db_path = tmp.db_path("corrupt.redb");
        let (store, bus) = open_and_seed_all_variants(&db_path)?;
        let snap_rev = bus.graph().revision();

        // Corrupt NODES[1], REVISIONS[0], SNAPSHOTS[snap_rev] with invalid archive payloads.
        let write_txn = store.db.begin_write()?;
        {
            let mut nodes_tbl = write_txn.open_table(NODES)?;
            let mut revisions_tbl = write_txn.open_table(REVISIONS)?;
            let mut snapshots_tbl = write_txn.open_table(SNAPSHOTS)?;

            let bad_bytes = [0xFF_u8; 16];
            let empty_bytes: &[u8] = &[];
            nodes_tbl.insert(1, bad_bytes.as_slice())?;
            revisions_tbl.insert(0, &bad_bytes[..4])?;
            snapshots_tbl.insert(snap_rev.0, empty_bytes)?;
        }
        write_txn.commit()?;

        assert!(matches!(
            store.get_node(NodeId(1)),
            Err(PigError::Store(PigStoreError::Archive(_)))
        ));
        assert!(matches!(
            store.load_graph(),
            Err(PigError::Store(PigStoreError::Archive(_)))
        ));
        assert!(matches!(
            store.load_bus(),
            Err(PigError::Store(PigStoreError::Archive(_)))
        ));
        assert!(matches!(
            store.history_range(0, 0),
            Err(PigError::Store(PigStoreError::Archive(_)))
        ));
        assert!(matches!(
            store.load_snapshot(snap_rev),
            Err(PigError::Store(PigStoreError::Archive(_)))
        ));

        // Corrupt META["dirty_set"] and check reopen rejects via bytecheck cleanly.
        let write_txn = store.db.begin_write()?;
        {
            let mut meta_tbl = write_txn.open_table(META)?;
            let bad_dirty = [0xFE_u8; 12];
            meta_tbl.insert(META_DIRTY_SET, bad_dirty.as_slice())?;
        }
        write_txn.commit()?;
        drop(store);

        assert!(matches!(
            PigStore::open(&db_path),
            Err(PigError::Store(PigStoreError::Archive(_)))
        ));
        Ok(())
    }

    #[test]
    fn root_hash_tamper_detected_by_verify_integrity() -> Result<(), Box<dyn std::error::Error>> {
        let tmp = TempStoreDir::create("tamper")?;
        let db_path = tmp.db_path("tamper.redb");
        let (store, bus) = open_and_seed_all_variants(&db_path)?;
        store.verify_integrity()?;

        // Case 1: Tamper with META["head_root_hash"] directly.
        let write_txn = store.db.begin_write()?;
        {
            let mut meta_tbl = write_txn.open_table(META)?;
            let tampered = [0x55_u8; 32];
            meta_tbl.insert(META_HEAD_ROOT_HASH, tampered.as_slice())?;
        }
        write_txn.commit()?;
        assert!(matches!(
            store.verify_integrity(),
            Err(PigError::Store(PigStoreError::CorruptState(_)))
        ));

        // Case 2: Restore META["head_root_hash"], but tamper with a node payload inside NODES.
        let write_txn = store.db.begin_write()?;
        {
            let mut meta_tbl = write_txn.open_table(META)?;
            meta_tbl.insert(META_HEAD_ROOT_HASH, bus.graph().root_hash().0.as_slice())?;

            let mut nodes_tbl = write_txn.open_table(NODES)?;
            let original_bytes = nodes_tbl
                .get(4)?
                .ok_or(PigError::NodeNotFound(NodeId(4)))?
                .value()
                .to_vec();
            let mut tampered_node = decode_rkyv::<super::StoredNode>(original_bytes.as_slice())?;
            tampered_node.payload = super::StoredPayload::ScalarParam {
                value: 999.0,
                unit: "m".to_owned(),
            };
            let encoded = encode_rkyv(&tampered_node)?;
            nodes_tbl.insert(4, encoded.as_slice())?;
        }
        write_txn.commit()?;

        assert!(matches!(
            store.verify_integrity(),
            Err(PigError::Store(PigStoreError::CorruptState(_)))
        ));
        Ok(())
    }

    #[test]
    fn periodic_snapshots_compaction_and_reload_parity() -> Result<(), Box<dyn std::error::Error>> {
        let tmp = TempStoreDir::create("compact")?;
        let db_path = tmp.db_path("compact.redb");

        let default_policy = CompactionPolicy::default();
        assert_eq!(default_policy.snapshot_interval, 128);
        assert_eq!(default_policy.retain_snapshots, 4);

        let policy = CompactionPolicy {
            snapshot_interval: 2,
            retain_snapshots: 2,
        };
        let mut store = PigStore::open_with_policy(&db_path, policy)?;
        let mut bus = CommandBus::new();
        let actor = ActorId::new("compactor");

        store.save_full(&bus)?;

        for step in 1_u64..=6 {
            let rec = bus.apply(
                actor.clone(),
                step * 100,
                Command::UpsertNode {
                    node: make_node(
                        step,
                        NodeKind::Parameter,
                        vec![],
                        vec![],
                        NodePayload::ScalarParam {
                            value: step as f64,
                            unit: "m".to_owned(),
                        },
                    ),
                },
            )?;
            store.commit_delta(&bus, &rec)?;
        }

        // Snapshots at 0 (from save_full), 2, 4, 6; none at 1, 3, 5.
        for rev in [0, 2, 4, 6] {
            assert!(store.load_snapshot(RevisionId(rev))?.is_some());
        }
        for rev in [1, 3, 5] {
            assert!(store.load_snapshot(RevisionId(rev))?.is_none());
        }

        // Retaining 2 newest snapshots removes rev 0 and rev 2 (count = 2) and prunes history <= 4.
        let removed = store.compact_snapshots(true)?;
        assert_eq!(removed, 2);
        assert!(store.load_snapshot(RevisionId(0))?.is_none());
        assert!(store.load_snapshot(RevisionId(2))?.is_none());
        assert!(store.load_snapshot(RevisionId(4))?.is_some());
        assert!(store.load_snapshot(RevisionId(6))?.is_some());

        let remaining_history = store.history_range(0, 100)?;
        assert_eq!(remaining_history.len(), 2);
        assert_eq!(remaining_history[0].revision, RevisionId(5));
        assert_eq!(remaining_history[1].revision, RevisionId(6));

        let _ = store.compact_file()?;
        drop(store);

        let reopened = PigStore::open_with_policy(&db_path, policy)?;
        reopened.verify_integrity()?;
        let mut reloaded_bus = reopened.load_bus()?;
        assert_eq!(reloaded_bus.graph().nodes(), bus.graph().nodes());
        assert_eq!(reloaded_bus.graph().root_hash(), bus.graph().root_hash());
        assert_eq!(reloaded_bus.graph().revision(), RevisionId(6));
        assert_eq!(reloaded_bus.history(), remaining_history.as_slice());

        // Subsequent commit_delta after reload + compaction remains monotonic.
        let rec7 = reloaded_bus.apply(
            actor,
            700,
            Command::SetPayload {
                id: NodeId(1),
                payload: NodePayload::ScalarParam {
                    value: 10.0,
                    unit: "m".to_owned(),
                },
            },
        )?;
        assert_eq!(rec7.seq, 6);
        assert_eq!(rec7.revision, RevisionId(7));
        reopened.commit_delta(&reloaded_bus, &rec7)?;
        reopened.verify_integrity()?;
        assert_eq!(reopened.load_graph()?.revision(), RevisionId(7));

        Ok(())
    }

    #[test]
    fn bim_context_persists_across_store_reopen_and_snapshot_reload()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::bim_context::{
            DesignOption, DesignOptionId, DesignOptionSetId, NodeBimMeta, NodePhase,
            PhaseDefinition, PhaseId, SharedCoordinates, WorksetDefinition, WorksetId,
            default_phases,
        };
        use crate::graph::PigGraph;

        let tmp = TempStoreDir::create("bim_context")?;
        let db_path = tmp.db_path("bim_context.redb");

        let mut graph = PigGraph::new();
        let mut phases = default_phases();
        phases.push(PhaseDefinition {
            id: PhaseId(2),
            name: "Future Fitout".to_owned(),
            sequence: 2,
        });
        graph.set_phases(phases.clone());

        let options = vec![
            DesignOption {
                id: DesignOptionId(10),
                set_id: DesignOptionSetId(1),
                name: "Option A - Steel".to_owned(),
                is_primary: true,
            },
            DesignOption {
                id: DesignOptionId(11),
                set_id: DesignOptionSetId(1),
                name: "Option B - Mass Timber".to_owned(),
                is_primary: false,
            },
        ];
        graph.set_design_options(options.clone());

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
                editable_by: Some(ActorId::new("coord-lead")),
            },
            WorksetDefinition {
                id: WorksetId(2),
                name: "MEP Plant".to_owned(),
                open_by_default: false,
                editable_by: None,
            },
        ];
        graph.set_worksets(worksets.clone());

        let coords = SharedCoordinates {
            crs_epsg: Some(32632),
            project_base_point_m: [15.25, -4.5, 2.0],
            survey_point_m: [512_345.678, 5_432_109.876, 88.5],
            true_north_rad: 0.314_159_265,
        };
        graph.set_shared_coords(coords)?;

        graph.upsert_node(make_node(
            1,
            NodeKind::SolidFeature,
            vec![],
            vec![],
            NodePayload::BoxSolid {
                origin: [0.0, 0.0, 0.0],
                size: [4.0, 0.3, 3.0],
            },
        ))?;
        let expected_meta = NodeBimMeta {
            phase: NodePhase {
                created: PhaseId::EXISTING,
                demolished: Some(PhaseId::NEW_CONSTRUCTION),
            },
            design_option: Some(DesignOptionId(11)),
            workset: WorksetId(2),
        };
        graph.set_node_bim_meta(NodeId(1), expected_meta)?;

        let expected_rev = graph.revision();
        let expected_root = graph.root_hash();
        let bus = CommandBus::with_graph(graph);

        let store = PigStore::open(&db_path)?;
        store.save_full(&bus)?;
        drop(store);

        let reopened = PigStore::open(&db_path)?;
        reopened.verify_integrity()?;
        let loaded = reopened.load_graph()?;
        assert_eq!(loaded.revision(), expected_rev);
        assert_eq!(loaded.root_hash(), expected_root);
        assert_eq!(loaded.phases(), phases.as_slice());
        assert_eq!(loaded.design_options(), options.as_slice());
        assert_eq!(loaded.worksets(), worksets.as_slice());
        assert_eq!(*loaded.shared_coords(), coords);
        assert_eq!(loaded.node_bim_meta(NodeId(1)), expected_meta);

        let snap = reopened
            .load_snapshot(expected_rev)?
            .ok_or_else(|| PigStoreError::CorruptState("missing snapshot".to_owned()))?;
        assert_eq!(snap.bim_context, *bus.graph().bim_context());
        Ok(())
    }

    #[test]
    fn opens_and_migrates_v1_store_to_v2_preserving_exact_root_hash()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::bim_context::{SharedCoordinates, WorksetDefinition, WorksetId};

        let tmp = TempStoreDir::create("migrate_v1_v2")?;
        let db_path = tmp.db_path("v1.redb");

        let (store, bus) = open_and_seed_all_variants(&db_path)?;
        let coords = SharedCoordinates {
            crs_epsg: Some(3857),
            project_base_point_m: [1.5, -2.5, 0.25],
            survey_point_m: [100.0, 200.0, 12.0],
            true_north_rad: 0.25,
        };
        let worksets = vec![
            WorksetDefinition {
                id: WorksetId::DEFAULT,
                name: "Workset1".to_owned(),
                open_by_default: true,
                editable_by: None,
            },
            WorksetDefinition {
                id: WorksetId(5),
                name: "Structural Core".to_owned(),
                open_by_default: true,
                editable_by: Some(ActorId::new("struct-lead")),
            },
        ];
        let mut graph = bus.graph().clone();
        graph.set_shared_coords(coords)?;
        graph.set_worksets(worksets.clone());
        let bus = CommandBus::from_persisted(graph, bus.next_seq(), bus.history().to_vec());
        store.save_full(&bus)?;

        let expected_rev = bus.graph().revision();
        let expected_hash = bus.graph().root_hash();
        let expected_nodes = bus.graph().nodes().clone();
        let expected_bim = bus.graph().bim_context().clone();
        let expected_history = store.history_range(0, u64::MAX)?;
        let expected_out_1 = store.outgoing_edges(NodeId(1))?;
        let expected_in_4 = store.incoming_edges(NodeId(4))?;

        // Convert persisted store into an authentic v1 database (format_version = 1, no DRAFT_WAL).
        let write_txn = store.db.begin_write()?;
        {
            let mut meta_tbl = write_txn.open_table(META)?;
            let v1_bytes = MIN_SUPPORTED_SCHEMA_VERSION.to_le_bytes();
            meta_tbl.insert(META_FORMAT_VERSION, v1_bytes.as_slice())?;
        }
        let _ = write_txn.delete_table(DRAFT_WAL)?;
        write_txn.commit()?;
        drop(store);

        // Reopen triggers automatic ACID v1 -> v2 migration.
        let migrated = PigStore::open(&db_path)?;
        assert_eq!(
            migrated.migration_report(),
            MigrationReport {
                from_version: MIN_SUPPORTED_SCHEMA_VERSION,
                to_version: CURRENT_SCHEMA_VERSION,
                migrated: true,
            }
        );
        migrated.verify_integrity()?;

        let loaded_bus = migrated.load_bus()?;
        assert_eq!(loaded_bus.graph().revision(), expected_rev);
        assert_eq!(loaded_bus.graph().root_hash(), expected_hash);
        assert_eq!(loaded_bus.graph().nodes(), &expected_nodes);
        assert_eq!(loaded_bus.graph().bim_context(), &expected_bim);
        assert_eq!(loaded_bus.graph().worksets(), worksets.as_slice());
        assert_eq!(loaded_bus.history(), expected_history.as_slice());
        assert_eq!(migrated.outgoing_edges(NodeId(1))?, expected_out_1);
        assert_eq!(migrated.incoming_edges(NodeId(4))?, expected_in_4);
        assert!(migrated.load_snapshot(expected_rev)?.is_some());
        assert_eq!(migrated.read_in_flight_draft()?, None);
        drop(migrated);

        // Subsequent open sees v2 directly with migrated = false.
        let reopened = PigStore::open(&db_path)?;
        assert_eq!(
            reopened.migration_report(),
            MigrationReport {
                from_version: CURRENT_SCHEMA_VERSION,
                to_version: CURRENT_SCHEMA_VERSION,
                migrated: false,
            }
        );
        reopened.verify_integrity()?;
        Ok(())
    }

    #[test]
    fn rejects_unsupported_future_schema_version() -> Result<(), Box<dyn std::error::Error>> {
        let tmp = TempStoreDir::create("future_schema")?;
        let db_path = tmp.db_path("future.redb");

        let store = PigStore::open(&db_path)?;
        let write_txn = store.db.begin_write()?;
        {
            let mut meta_tbl = write_txn.open_table(META)?;
            let future_version = (CURRENT_SCHEMA_VERSION + 1).to_le_bytes();
            meta_tbl.insert(META_FORMAT_VERSION, future_version.as_slice())?;
        }
        write_txn.commit()?;
        drop(store);

        let err = PigStore::open(&db_path);
        assert!(matches!(err, Err(PigError::InvalidParameter(_))));
        Ok(())
    }

    #[test]
    fn crash_recovery_preserves_acknowledged_commits_and_reports_in_flight_draft()
    -> Result<(), Box<dyn std::error::Error>> {
        let tmp = TempStoreDir::create("crash_recovery")?;
        let db_path = tmp.db_path("recovery.redb");

        let store = PigStore::open(&db_path)?;
        let mut bus = CommandBus::new();
        let actor = ActorId::new("recovery-tester");

        let rec1 = bus.apply(
            actor.clone(),
            100,
            Command::UpsertNode {
                node: make_node(
                    1,
                    NodeKind::Parameter,
                    vec![],
                    vec![],
                    NodePayload::ScalarParam {
                        value: 3.0,
                        unit: "m".to_owned(),
                    },
                ),
            },
        )?;
        store.commit_delta(&bus, &rec1)?;
        let rev1_hash = bus.graph().root_hash();

        let rec2 = bus.apply(
            actor,
            200,
            Command::UpsertNode {
                node: make_node(
                    2,
                    NodeKind::Parameter,
                    vec![NodeId(1)],
                    vec![],
                    NodePayload::ScalarParam {
                        value: 6.0,
                        unit: "m".to_owned(),
                    },
                ),
            },
        )?;
        store.commit_delta(&bus, &rec2)?;
        let rev2_rev = bus.graph().revision();
        let rev2_hash = bus.graph().root_hash();
        assert_eq!(rev2_rev, RevisionId(2));

        // Write an in-flight draft built on Rev 2, then drop store without clearing to simulate crash.
        let draft = InFlightDraft {
            base_revision: rev2_rev.0,
            base_root_hash: rev2_hash.0,
            saved_at_ms: 1_733_435_254_000,
            payload_json: r#"{"commands":[{"SetPayload":{"id":2,"value":7.5}}]}"#.to_owned(),
        };
        store.write_in_flight_draft(&draft)?;
        drop(store);

        // Reopen and run startup crash recovery.
        let reopened = PigStore::open(&db_path)?;
        let report = reopened.recover_on_startup()?;
        assert_eq!(report.head_revision, RevisionId(2));
        assert_eq!(report.head_root_hash, rev2_hash);
        assert_eq!(report.bus.graph().nodes(), bus.graph().nodes());
        assert_eq!(report.bus.history().len(), 2);
        assert_eq!(report.in_flight_draft, Some(draft));
        assert!(report.draft_matches_head);

        // Clearing the draft restores a clean startup recovery state while preserving Rev 2.
        reopened.clear_in_flight_draft()?;
        assert_eq!(reopened.read_in_flight_draft()?, None);
        let clean_report = reopened.recover_on_startup()?;
        assert_eq!(clean_report.head_revision, RevisionId(2));
        assert_eq!(clean_report.head_root_hash, rev2_hash);
        assert_eq!(clean_report.in_flight_draft, None);
        assert!(!clean_report.draft_matches_head);

        // A stale draft anchored to Rev 1 is reported with draft_matches_head == false.
        let stale_draft = InFlightDraft {
            base_revision: 1,
            base_root_hash: rev1_hash.0,
            saved_at_ms: 1_733_435_254_500,
            payload_json: r#"{"commands":[]}"#.to_owned(),
        };
        reopened.write_in_flight_draft(&stale_draft)?;
        let stale_report = reopened.recover_on_startup()?;
        assert_eq!(stale_report.in_flight_draft, Some(stale_draft));
        assert!(!stale_report.draft_matches_head);
        reopened.clear_in_flight_draft()?;
        Ok(())
    }

    #[test]
    fn custom_msgpack_store_roundtrip_and_integrity() -> Result<(), Box<dyn std::error::Error>> {
        #[derive(Debug, Clone, PartialEq, zerompk::ToMessagePack, zerompk::FromMessagePack)]
        struct SensorMeta {
            channel: String,
            sample_hz: f64,
            active: bool,
        }

        let meta = SensorMeta {
            channel: "strain-gauge-01".to_owned(),
            sample_hz: 100.0,
            active: true,
        };
        let encoded = crate::graph::encode_msgpack(&meta)?;

        let mut bus = CommandBus::new();
        let actor = ActorId::new("sensor-sync");
        bus.apply(
            actor,
            1_000,
            Command::UpsertNode {
                node: PigNode {
                    id: NodeId(91),
                    guid: ElementGuid::from_seed(b"gauge-01-91"),
                    name: "Gauge-01".to_owned(),
                    kind: NodeKind::Parameter,
                    inputs: Vec::new(),
                    anchors: Vec::new(),
                    payload: NodePayload::CustomMsgPack(encoded.clone()),
                    content_hash: ContentHash::ZERO,
                },
            },
        )?;
        let expected_root = bus.graph().root_hash();
        let expected_node_hash = bus
            .graph()
            .get(NodeId(91))
            .ok_or(PigError::NodeNotFound(NodeId(91)))?
            .content_hash;

        let dir = TempStoreDir::create("msgpack_roundtrip")?;
        let db_path = dir.dir.join("project.aecr.redb");
        let store = PigStore::open(&db_path)?;
        store.save_full(&bus)?;
        store.verify_integrity()?;

        let reloaded_bus = store.load_bus()?;
        assert_eq!(reloaded_bus.graph().root_hash(), expected_root);
        let reloaded_node = store
            .get_node(NodeId(91))?
            .ok_or(PigError::NodeNotFound(NodeId(91)))?;
        assert_eq!(reloaded_node.content_hash, expected_node_hash);
        match &reloaded_node.payload {
            NodePayload::CustomMsgPack(bytes) => {
                assert_eq!(bytes, &encoded);
                let decoded: SensorMeta = crate::graph::decode_msgpack(bytes)?;
                assert_eq!(decoded, meta);
            }
            other => {
                return Err(Box::new(PigError::InvalidParameter(format!(
                    "expected CustomMsgPack payload, got {other:?}"
                ))));
            }
        }
        Ok(())
    }
}
