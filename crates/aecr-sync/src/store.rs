//! Embedded `redb` persistence store for `aecr-sync` project rooms, worksets, and CDE metadata.

use std::collections::BTreeMap;
use std::path::Path;

use aecr_pig::{CommandBus, ContentHash, RevisionId};
use redb::{ReadableDatabase, ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize};

use crate::delta::DeltaEnvelope;
use crate::error::SyncError;
use crate::iso19650::ContainerMetadata;
use crate::room::SyncRoomState;
use crate::workset::WorksetRegistry;

/// Current persistent `aecr-sync` store schema version.
pub const SYNC_STORE_SCHEMA_VERSION: u32 = 1;

const META_FORMAT_VERSION: &str = "format_version";

const META: TableDefinition<'_, &str, &[u8]> = TableDefinition::new("sync_meta");
const ROOMS_BUS: TableDefinition<'_, &str, &[u8]> = TableDefinition::new("rooms_bus");
const ROOMS_WORKSETS: TableDefinition<'_, &str, &[u8]> = TableDefinition::new("rooms_worksets");
const ROOMS_METADATA: TableDefinition<'_, &str, &[u8]> = TableDefinition::new("rooms_metadata");
const OFFLINE_OUTBOX: TableDefinition<'_, u64, &[u8]> = TableDefinition::new("offline_outbox");
const PROJECT_BRANCHES: TableDefinition<'_, &str, &[u8]> = TableDefinition::new("project_branches");

/// Durable offline delta outbox entry awaiting delivery to a remote synchronization server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutboxEntry {
    /// Monotonic sequence identifier ordering queued outbox entries.
    pub seq: u64,
    /// Target project room identifier.
    pub project_id: String,
    /// Pending Merkle-DAG delta envelope to synchronize upon reconnect.
    pub envelope: DeltaEnvelope,
}

/// Persisted named branch tip for offline branching and 3-way Merkle merges.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchTip {
    /// Human-readable branch name (for example, `"main"` or `"option-a"`).
    pub name: String,
    /// Current PIG Merkle root hash at the branch tip.
    pub root_hash: ContentHash,
    /// Current PIG revision counter at the branch tip.
    pub revision: RevisionId,
    /// Common ancestor PIG Merkle root hash from which this branch diverged.
    pub base_root_hash: ContentHash,
}

/// Single server-owned `redb` database persisting project rooms, workset leases/requests, and
/// ISO 19650 container metadata across server restarts.
#[derive(Debug)]
pub struct SyncServerStore {
    db: redb::Database,
}

impl SyncServerStore {
    /// Opens or initializes a persistent [`SyncServerStore`] at `path`.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, SyncError> {
        let path_ref = path.as_ref();
        if let Some(parent) = path_ref.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(store_err)?;
        }
        let db = redb::Database::create(path_ref).map_err(store_err)?;
        ensure_initialized(&db)?;
        Ok(Self { db })
    }

    /// Atomically persists an entire [`SyncRoomState`] (Command Bus, worksets, and metadata) under
    /// `project_id`.
    pub fn save_room(&self, project_id: &str, room: &SyncRoomState) -> Result<(), SyncError> {
        let bus_bytes = encode_json(&room.bus)?;
        let workset_bytes = encode_json(&room.worksets)?;
        let metadata_bytes = encode_json(&room.metadata)?;

        let write_txn = self.db.begin_write().map_err(store_err)?;
        {
            let mut bus_tbl = write_txn.open_table(ROOMS_BUS).map_err(store_err)?;
            let mut ws_tbl = write_txn.open_table(ROOMS_WORKSETS).map_err(store_err)?;
            let mut meta_tbl = write_txn.open_table(ROOMS_METADATA).map_err(store_err)?;
            bus_tbl
                .insert(project_id, bus_bytes.as_slice())
                .map_err(store_err)?;
            ws_tbl
                .insert(project_id, workset_bytes.as_slice())
                .map_err(store_err)?;
            meta_tbl
                .insert(project_id, metadata_bytes.as_slice())
                .map_err(store_err)?;
        }
        write_txn.commit().map_err(store_err)?;
        Ok(())
    }

    /// Atomically persists updated [`WorksetRegistry`] borrow leases and pending requests for
    /// `project_id`.
    pub fn save_worksets(
        &self,
        project_id: &str,
        worksets: &WorksetRegistry,
    ) -> Result<(), SyncError> {
        let workset_bytes = encode_json(worksets)?;
        let write_txn = self.db.begin_write().map_err(store_err)?;
        {
            let mut ws_tbl = write_txn.open_table(ROOMS_WORKSETS).map_err(store_err)?;
            ws_tbl
                .insert(project_id, workset_bytes.as_slice())
                .map_err(store_err)?;
        }
        write_txn.commit().map_err(store_err)?;
        Ok(())
    }

    /// Atomically persists updated [`ContainerMetadata`] for `project_id`.
    pub fn save_metadata(
        &self,
        project_id: &str,
        metadata: &ContainerMetadata,
    ) -> Result<(), SyncError> {
        let metadata_bytes = encode_json(metadata)?;
        let write_txn = self.db.begin_write().map_err(store_err)?;
        {
            let mut meta_tbl = write_txn.open_table(ROOMS_METADATA).map_err(store_err)?;
            meta_tbl
                .insert(project_id, metadata_bytes.as_slice())
                .map_err(store_err)?;
        }
        write_txn.commit().map_err(store_err)?;
        Ok(())
    }

    /// Atomically persists updated [`CommandBus`] and [`ContainerMetadata`] together after a delta
    /// push for `project_id`.
    pub fn save_bus_and_metadata(
        &self,
        project_id: &str,
        bus: &CommandBus,
        metadata: &ContainerMetadata,
    ) -> Result<(), SyncError> {
        let bus_bytes = encode_json(bus)?;
        let metadata_bytes = encode_json(metadata)?;
        let write_txn = self.db.begin_write().map_err(store_err)?;
        {
            let mut bus_tbl = write_txn.open_table(ROOMS_BUS).map_err(store_err)?;
            let mut meta_tbl = write_txn.open_table(ROOMS_METADATA).map_err(store_err)?;
            bus_tbl
                .insert(project_id, bus_bytes.as_slice())
                .map_err(store_err)?;
            meta_tbl
                .insert(project_id, metadata_bytes.as_slice())
                .map_err(store_err)?;
        }
        write_txn.commit().map_err(store_err)?;
        Ok(())
    }

    /// Loads a single persisted [`SyncRoomState`] for `project_id`, or `None` if absent.
    pub fn load_room(&self, project_id: &str) -> Result<Option<SyncRoomState>, SyncError> {
        let read_txn = self.db.begin_read().map_err(store_err)?;
        let bus_tbl = read_txn.open_table(ROOMS_BUS).map_err(store_err)?;
        let ws_tbl = read_txn.open_table(ROOMS_WORKSETS).map_err(store_err)?;
        let meta_tbl = read_txn.open_table(ROOMS_METADATA).map_err(store_err)?;

        let Some(meta_guard) = meta_tbl.get(project_id).map_err(store_err)? else {
            return Ok(None);
        };
        let bus_guard = bus_tbl.get(project_id).map_err(store_err)?.ok_or_else(|| {
            SyncError::Storage(format!("missing ROOMS_BUS entry for '{project_id}'"))
        })?;
        let ws_guard = ws_tbl.get(project_id).map_err(store_err)?.ok_or_else(|| {
            SyncError::Storage(format!("missing ROOMS_WORKSETS entry for '{project_id}'"))
        })?;

        let bus: CommandBus = decode_json(bus_guard.value())?;
        let worksets: WorksetRegistry = decode_json(ws_guard.value())?;
        let metadata: ContainerMetadata = decode_json(meta_guard.value())?;
        Ok(Some(SyncRoomState {
            bus,
            worksets,
            metadata,
        }))
    }

    /// Loads all persisted project rooms keyed by `project_id` in one MVCC read transaction.
    pub fn load_all_rooms(&self) -> Result<BTreeMap<String, SyncRoomState>, SyncError> {
        let read_txn = self.db.begin_read().map_err(store_err)?;
        let bus_tbl = read_txn.open_table(ROOMS_BUS).map_err(store_err)?;
        let ws_tbl = read_txn.open_table(ROOMS_WORKSETS).map_err(store_err)?;
        let meta_tbl = read_txn.open_table(ROOMS_METADATA).map_err(store_err)?;

        let mut rooms = BTreeMap::new();
        for entry in meta_tbl.iter().map_err(store_err)? {
            let (id_guard, meta_guard) = entry.map_err(store_err)?;
            let project_id = id_guard.value().to_owned();
            let bus_guard = bus_tbl
                .get(project_id.as_str())
                .map_err(store_err)?
                .ok_or_else(|| {
                    SyncError::Storage(format!("missing ROOMS_BUS entry for '{project_id}'"))
                })?;
            let ws_guard = ws_tbl
                .get(project_id.as_str())
                .map_err(store_err)?
                .ok_or_else(|| {
                    SyncError::Storage(format!("missing ROOMS_WORKSETS entry for '{project_id}'"))
                })?;

            let bus: CommandBus = decode_json(bus_guard.value())?;
            let worksets: WorksetRegistry = decode_json(ws_guard.value())?;
            let metadata: ContainerMetadata = decode_json(meta_guard.value())?;
            rooms.insert(
                project_id,
                SyncRoomState {
                    bus,
                    worksets,
                    metadata,
                },
            );
        }

        Ok(rooms)
    }

    /// Lists all persisted project identifiers in sorted order.
    pub fn list_projects(&self) -> Result<Vec<String>, SyncError> {
        let read_txn = self.db.begin_read().map_err(store_err)?;
        let meta_tbl = read_txn.open_table(ROOMS_METADATA).map_err(store_err)?;
        let mut out = Vec::new();
        for entry in meta_tbl.iter().map_err(store_err)? {
            let (id_guard, _) = entry.map_err(store_err)?;
            out.push(id_guard.value().to_owned());
        }
        Ok(out)
    }

    /// Removes `project_id` from all store tables, returning `true` if the room existed.
    pub fn delete_room(&self, project_id: &str) -> Result<bool, SyncError> {
        let write_txn = self.db.begin_write().map_err(store_err)?;
        let existed;
        {
            let mut bus_tbl = write_txn.open_table(ROOMS_BUS).map_err(store_err)?;
            let mut ws_tbl = write_txn.open_table(ROOMS_WORKSETS).map_err(store_err)?;
            let mut meta_tbl = write_txn.open_table(ROOMS_METADATA).map_err(store_err)?;
            let _ = bus_tbl.remove(project_id).map_err(store_err)?;
            let _ = ws_tbl.remove(project_id).map_err(store_err)?;
            existed = meta_tbl.remove(project_id).map_err(store_err)?.is_some();
        }
        write_txn.commit().map_err(store_err)?;
        Ok(existed)
    }

    /// Appends `envelope` to the durable offline outbox for `project_id`, returning the assigned
    /// monotonic [`OutboxEntry`].
    pub fn enqueue_outbox(
        &self,
        project_id: &str,
        envelope: &DeltaEnvelope,
    ) -> Result<OutboxEntry, SyncError> {
        let write_txn = self.db.begin_write().map_err(store_err)?;
        let entry = {
            let mut tbl = write_txn.open_table(OFFLINE_OUTBOX).map_err(store_err)?;
            let next_seq = match tbl.last().map_err(store_err)? {
                Some((last_key, _)) => last_key.value().saturating_add(1),
                None => 1,
            };
            let entry = OutboxEntry {
                seq: next_seq,
                project_id: project_id.to_owned(),
                envelope: envelope.clone(),
            };
            let bytes = encode_json(&entry)?;
            tbl.insert(next_seq, bytes.as_slice()).map_err(store_err)?;
            entry
        };
        write_txn.commit().map_err(store_err)?;
        Ok(entry)
    }

    /// Lists all pending offline outbox entries in ascending [`OutboxEntry::seq`] order.
    pub fn list_outbox(&self) -> Result<Vec<OutboxEntry>, SyncError> {
        let read_txn = self.db.begin_read().map_err(store_err)?;
        let tbl = match read_txn.open_table(OFFLINE_OUTBOX) {
            Ok(tbl) => tbl,
            Err(redb::TableError::TableDoesNotExist(_)) => return Ok(Vec::new()),
            Err(err) => return Err(store_err(err)),
        };
        let mut out = Vec::new();
        for item in tbl.iter().map_err(store_err)? {
            let (_, val_guard) = item.map_err(store_err)?;
            out.push(decode_json(val_guard.value())?);
        }
        Ok(out)
    }

    /// Acknowledges and removes outbox entry `seq`, returning `true` if the entry existed.
    pub fn ack_outbox(&self, seq: u64) -> Result<bool, SyncError> {
        let write_txn = self.db.begin_write().map_err(store_err)?;
        let existed = {
            let mut tbl = write_txn.open_table(OFFLINE_OUTBOX).map_err(store_err)?;
            tbl.remove(seq).map_err(store_err)?.is_some()
        };
        write_txn.commit().map_err(store_err)?;
        Ok(existed)
    }

    /// Persists or updates a named [`BranchTip`] under `project_id`.
    pub fn save_branch_tip(&self, project_id: &str, tip: &BranchTip) -> Result<(), SyncError> {
        let key = branch_storage_key(project_id, &tip.name);
        let bytes = encode_json(tip)?;
        let write_txn = self.db.begin_write().map_err(store_err)?;
        {
            let mut tbl = write_txn.open_table(PROJECT_BRANCHES).map_err(store_err)?;
            tbl.insert(key.as_str(), bytes.as_slice())
                .map_err(store_err)?;
        }
        write_txn.commit().map_err(store_err)?;
        Ok(())
    }

    /// Lists all persisted [`BranchTip`] entries for `project_id` sorted by branch name.
    pub fn list_branch_tips(&self, project_id: &str) -> Result<Vec<BranchTip>, SyncError> {
        let read_txn = self.db.begin_read().map_err(store_err)?;
        let tbl = match read_txn.open_table(PROJECT_BRANCHES) {
            Ok(tbl) => tbl,
            Err(redb::TableError::TableDoesNotExist(_)) => return Ok(Vec::new()),
            Err(err) => return Err(store_err(err)),
        };
        let prefix = format!("{project_id}\0");
        let mut tips = Vec::new();
        for item in tbl.iter().map_err(store_err)? {
            let (key_guard, val_guard) = item.map_err(store_err)?;
            if key_guard.value().starts_with(&prefix) {
                tips.push(decode_json(val_guard.value())?);
            }
        }
        Ok(tips)
    }
}

fn branch_storage_key(project_id: &str, branch_name: &str) -> String {
    format!("{project_id}\0{branch_name}")
}

fn ensure_initialized(db: &redb::Database) -> Result<(), SyncError> {
    let read_txn = db.begin_read().map_err(store_err)?;
    match read_txn.open_table(META) {
        Ok(meta_tbl) => {
            let ver_guard = meta_tbl
                .get(META_FORMAT_VERSION)
                .map_err(store_err)?
                .ok_or_else(|| {
                    SyncError::Storage("missing sync store format_version".to_owned())
                })?;
            let ver_bytes: [u8; 4] = ver_guard.value().try_into().map_err(|_| {
                SyncError::Storage("invalid sync store format_version length".to_owned())
            })?;
            let version = u32::from_le_bytes(ver_bytes);
            if version != SYNC_STORE_SCHEMA_VERSION {
                return Err(SyncError::Storage(format!(
                    "unsupported sync store schema version {version}: expected {SYNC_STORE_SCHEMA_VERSION}"
                )));
            }
            drop(meta_tbl);
            let _ = read_txn.open_table(ROOMS_BUS).map_err(store_err)?;
            let _ = read_txn.open_table(ROOMS_WORKSETS).map_err(store_err)?;
            let _ = read_txn.open_table(ROOMS_METADATA).map_err(store_err)?;
            Ok(())
        }
        Err(redb::TableError::TableDoesNotExist(_)) => {
            drop(read_txn);
            let write_txn = db.begin_write().map_err(store_err)?;
            {
                let mut meta_tbl = write_txn.open_table(META).map_err(store_err)?;
                let _ = write_txn.open_table(ROOMS_BUS).map_err(store_err)?;
                let _ = write_txn.open_table(ROOMS_WORKSETS).map_err(store_err)?;
                let _ = write_txn.open_table(ROOMS_METADATA).map_err(store_err)?;
                let _ = write_txn.open_table(OFFLINE_OUTBOX).map_err(store_err)?;
                let _ = write_txn.open_table(PROJECT_BRANCHES).map_err(store_err)?;
                let ver_bytes = SYNC_STORE_SCHEMA_VERSION.to_le_bytes();
                meta_tbl
                    .insert(META_FORMAT_VERSION, ver_bytes.as_slice())
                    .map_err(store_err)?;
            }
            write_txn.commit().map_err(store_err)?;
            Ok(())
        }
        Err(err) => Err(store_err(err)),
    }
}

fn encode_json<T: serde::Serialize>(val: &T) -> Result<Vec<u8>, SyncError> {
    serde_json::to_vec(val).map_err(store_err)
}

fn decode_json<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, SyncError> {
    serde_json::from_slice(bytes).map_err(store_err)
}

fn store_err(err: impl std::fmt::Display) -> SyncError {
    SyncError::Storage(err.to_string())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use aecr_pig::{
        ActorId, Command, CommandBus, ContentHash, ElementGuid, NodeId, NodeKind, NodePayload,
        PigNode, RevisionId,
    };

    use super::{BranchTip, SyncServerStore};
    use crate::delta::export_delta;
    use crate::error::SyncError;
    use crate::iso19650::{ContainerId, ContainerMetadata};
    use crate::room::SyncRoomState;

    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDbGuard(PathBuf);

    impl TempDbGuard {
        fn new(label: &str) -> Self {
            let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "aecr_sync_store_{label}_{}_{seq}.redb",
                std::process::id()
            ));
            Self(path)
        }
    }

    impl Drop for TempDbGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    fn redb_store_persists_room_leases_requests_and_metadata_across_reopen() -> Result<(), SyncError>
    {
        let db_file = TempDbGuard::new("roundtrip");
        let alice = ActorId::new("alice");
        let bob = ActorId::new("bob");

        let mut bus = CommandBus::new();
        let _ = bus.apply(
            alice.clone(),
            1_000,
            Command::UpsertNode {
                node: PigNode {
                    id: NodeId(10),
                    guid: ElementGuid::from_seed(b"store-node-10"),
                    name: "Column-10".to_owned(),
                    kind: NodeKind::SolidFeature,
                    inputs: Vec::new(),
                    anchors: Vec::new(),
                    payload: NodePayload::BoxSolid {
                        origin: [0.0, 0.0, 0.0],
                        size: [0.5, 0.5, 3.2],
                    },
                    content_hash: ContentHash::ZERO,
                },
            },
        )?;
        let expected_root = bus.graph().root_hash();
        let container_id = ContainerId::parse("PRJ1-ARC-ZZ-01-M3-A-0001")?;
        let meta = ContainerMetadata::new_wip(
            container_id,
            "P01.01",
            bus.graph().revision(),
            expected_root,
        );
        let mut room = SyncRoomState::new(bus, meta);
        room.worksets.acquire(NodeId(10), alice.clone(), 2_000)?;
        let _ = room
            .worksets
            .request_borrow(bob.clone(), NodeId(10), 3_000, "resize footing")?;

        {
            let store = SyncServerStore::open(&db_file.0)?;
            store.save_room("prj-1", &room)?;
        }

        let reopened = SyncServerStore::open(&db_file.0)?;
        assert_eq!(reopened.list_projects()?, vec!["prj-1".to_owned()]);
        let loaded = reopened
            .load_room("prj-1")?
            .ok_or_else(|| SyncError::RoomNotFound("prj-1".to_owned()))?;
        assert_eq!(loaded.bus.graph().root_hash(), expected_root);
        assert_eq!(loaded.bus.history().len(), 1);
        assert_eq!(loaded.worksets.owner_of(NodeId(10)), Some(&alice));
        assert_eq!(loaded.worksets.pending_requests().len(), 1);
        assert_eq!(
            loaded
                .worksets
                .pending_requests()
                .first()
                .map(|r| &r.requester),
            Some(&bob)
        );
        assert_eq!(
            loaded.metadata.id.canonical_code(),
            "PRJ1-ARC-ZZ-01-M3-A-0001"
        );

        assert!(reopened.delete_room("prj-1")?);
        assert!(reopened.load_room("prj-1")?.is_none());
        Ok(())
    }

    #[test]
    fn offline_outbox_and_branch_tips_persist_across_redb_reopen() -> Result<(), SyncError> {
        let db_file = TempDbGuard::new("outbox_branches");
        let alice = ActorId::new("alice");

        let mut bus = CommandBus::new();
        let base_root = bus.graph().root_hash();
        let _ = bus.apply(
            alice,
            1_500,
            Command::UpsertNode {
                node: PigNode {
                    id: NodeId(42),
                    guid: ElementGuid::from_seed(b"outbox-node-42"),
                    name: "Beam-42".to_owned(),
                    kind: NodeKind::SolidFeature,
                    inputs: Vec::new(),
                    anchors: Vec::new(),
                    payload: NodePayload::BoxSolid {
                        origin: [0.0, 0.0, 3.0],
                        size: [5.0, 0.3, 0.5],
                    },
                    content_hash: ContentHash::ZERO,
                },
            },
        )?;
        let tip_root = bus.graph().root_hash();
        let tip_rev = bus.graph().revision();
        let envelope = export_delta(&bus, base_root)?;

        let first_seq;
        {
            let store = SyncServerStore::open(&db_file.0)?;
            assert!(store.list_outbox()?.is_empty());
            assert!(store.list_branch_tips("prj-outbox")?.is_empty());

            let e1 = store.enqueue_outbox("prj-outbox", &envelope)?;
            let e2 = store.enqueue_outbox("prj-outbox", &envelope)?;
            assert_eq!(e1.seq, 1);
            assert_eq!(e2.seq, 2);
            first_seq = e1.seq;

            store.save_branch_tip(
                "prj-outbox",
                &BranchTip {
                    name: "main".to_owned(),
                    root_hash: tip_root,
                    revision: tip_rev,
                    base_root_hash: base_root,
                },
            )?;
            store.save_branch_tip(
                "prj-outbox",
                &BranchTip {
                    name: "design-alt".to_owned(),
                    root_hash: tip_root,
                    revision: RevisionId(tip_rev.0 + 1),
                    base_root_hash: base_root,
                },
            )?;
        }

        let reopened = SyncServerStore::open(&db_file.0)?;
        let queued = reopened.list_outbox()?;
        assert_eq!(queued.len(), 2);
        assert_eq!(queued.first().map(|e| e.seq), Some(first_seq));
        assert_eq!(
            queued.first().map(|e| e.project_id.as_str()),
            Some("prj-outbox")
        );
        assert_eq!(
            queued.first().map(|e| e.envelope.target_root_hash),
            Some(tip_root)
        );

        assert!(reopened.ack_outbox(first_seq)?);
        assert!(!reopened.ack_outbox(first_seq)?);
        let remaining = reopened.list_outbox()?;
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining.first().map(|e| e.seq), Some(2));

        let branches = reopened.list_branch_tips("prj-outbox")?;
        assert_eq!(branches.len(), 2);
        assert_eq!(
            branches.first().map(|b| b.name.as_str()),
            Some("design-alt")
        );
        assert_eq!(branches.get(1).map(|b| b.name.as_str()), Some("main"));
        assert!(reopened.list_branch_tips("other-prj")?.is_empty());
        Ok(())
    }
}
