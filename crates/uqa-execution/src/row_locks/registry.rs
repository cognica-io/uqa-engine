//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Shared manager registry, relation identity allocation, and transaction IDs.

use super::{
    table_hash, Arc, AtomicU64, Condvar, CrossAttachment, FileLockCoordinator, HashMap,
    LockRelationIdentity, LockTable, ManagerIdentity, Mutex, OnceLock, Ordering, RowLockManager,
    RwLock, SQLError, Weak,
};

use uqa_core::io_usage::active::ActiveIORegistry;
use uqa_storage::catalog::RelationCatalogPositions;

static DATABASE_MANAGERS: OnceLock<Mutex<HashMap<ManagerIdentity, Weak<RowLockManager>>>> =
    OnceLock::new();

impl Default for RowLockManager {
    fn default() -> Self {
        Self::new()
    }
}

impl RowLockManager {
    pub fn new() -> Self {
        Self::with_catalog_oids(crate::catalog::identity::CatalogOidCounter::default())
    }

    /// Construct an independent memory database's concurrency state around its admitted catalog counter. Sessions, transaction history, locks and change tracking all start fresh.
    pub fn with_catalog_oids(catalog_oids: crate::catalog::identity::CatalogOidCounter) -> Self {
        Self::with_catalog_positions(catalog_oids, None)
    }

    /// Restore memory allocation floors into a fresh lock manager.
    pub fn with_catalog_positions(
        oids: crate::catalog::identity::CatalogOidCounter,
        namespace_end: Option<uqa_storage::TupleLocation>,
    ) -> Self {
        Self::with_relation_positions(oids, namespace_end, RelationCatalogPositions::default())
    }

    pub fn with_relation_positions(
        oids: crate::catalog::identity::CatalogOidCounter,
        namespace_end: Option<uqa_storage::TupleLocation>,
        relation_ends: RelationCatalogPositions,
    ) -> Self {
        Self::with_catalog_state(None, Arc::default(), oids, namespace_end, relation_ends)
    }

    pub const fn relation_heaps(
        &self,
    ) -> &crate::catalog::identity::tuple_heap::RelationCatalogHeaps {
        &self.relation_heaps
    }

    pub const fn namespace_heap(&self) -> &crate::catalog::identity::tuple_heap::CatalogTupleHeap {
        &self.namespace_heap
    }

    pub fn active_io(&self) -> &Arc<ActiveIORegistry> {
        &self.active_io
    }

    fn with_catalog_state(
        cross: Option<CrossAttachment>,
        active_io: Arc<ActiveIORegistry>,
        catalog_oids: crate::catalog::identity::CatalogOidCounter,
        namespace_end: Option<uqa_storage::TupleLocation>,
        relation_ends: RelationCatalogPositions,
    ) -> Self {
        Self {
            baseline_owner: Weak::new(),
            heap_snapshots: Arc::new(super::snapshots::HeapSnapshots::new(match &cross {
                Some(CrossAttachment::Active(coordinator)) => Some(Arc::clone(coordinator)),
                _ => None,
            })),
            next_session: AtomicU64::new(1),
            next_transaction_xid: std::sync::atomic::AtomicU32::new(
                super::transaction_locks::FIRST_TRANSACTION_XID,
            ),
            catalog_oids,
            relation_heaps: crate::catalog::identity::tuple_heap::RelationCatalogHeaps::new(
                relation_ends,
            ),
            namespace_heap: crate::catalog::identity::tuple_heap::CatalogTupleHeap::new(
                uqa_sql::catalog::SystemRelation::Projected(
                    uqa_sql::catalog::VirtualRelation::PgNamespace,
                ),
                namespace_end,
            ),
            identities: super::identity_registry::IdentityRegistry::default(),
            comparison_keys: std::sync::OnceLock::new(),
            next_acquisition: AtomicU64::new(1),
            change_gate: RwLock::new(()),
            change_preparation: RwLock::new(()),
            slot_activity: Mutex::default(),
            temporary_roles: Mutex::new(HashMap::new()),
            sequence_positions: Mutex::default(),
            prepared: super::prepared::Directory::default(),
            state: Mutex::new(LockTable {
                backends: HashMap::new(),
                rows: HashMap::new(),
                waiting: HashMap::new(),
                relations: HashMap::new(),
                fast_path: super::fastpath::MemoryFastPath::default(),
                waiting_relations: super::RelationWaitQueues::default(),
                changes: Vec::new(),
                change_epoch: 0,
                active_change_observers: 0,
            }),
            active_io,
            wake: Condvar::new(),
            cross,
        }
    }

    #[cfg(test)]
    pub(super) fn for_database_file(path: &std::path::Path) -> Self {
        Self::for_database_file_with_key(path, None)
    }

    fn for_database_file_with_key(
        path: &std::path::Path,
        key: Option<uqa_storage::StorageEncryptionKey>,
    ) -> Self {
        #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
        let coordinator = Some(FileLockCoordinator::open_with_key(path, key));
        #[cfg(not(any(windows, all(unix, not(target_os = "emscripten")))))]
        let coordinator: Option<Result<FileLockCoordinator, String>> = {
            let _ = (path, key);
            None
        };
        let cross = coordinator.map(|opened| match opened {
            Ok(coordinator) => CrossAttachment::Active(Arc::new(coordinator)),
            Err(reason) => CrossAttachment::Unavailable(reason),
        });
        Self::with_catalog_state(
            cross,
            uqa_storage::file_io::registry_for_canonical_path(path),
            crate::catalog::identity::CatalogOidCounter::default(),
            None,
            RelationCatalogPositions::default(),
        )
    }

    pub fn allocate_session(&self) -> u64 {
        self.next_session.fetch_add(1, Ordering::Relaxed)
    }

    pub(super) fn read_next_xid(&self) -> Result<u32, SQLError> {
        if let Some(coordinator) = self.coordinator()? {
            return coordinator.read_next_xid().map_err(SQLError::Internal);
        }
        Ok(self.next_transaction_xid.load(Ordering::Relaxed))
    }

    pub fn allocate_transaction_xid(&self) -> Result<u32, SQLError> {
        match self.cross.as_ref() {
            Some(CrossAttachment::Active(coordinator)) => {
                if let Some(xid) = coordinator
                    .allocate_transaction_xid()
                    .map_err(SQLError::Internal)?
                {
                    return Ok(xid);
                }
            }
            Some(CrossAttachment::Unavailable(reason)) => {
                return Err(SQLError::Internal(format!(
                    "cross-process transaction XID allocation is unavailable: {reason}"
                )));
            }
            None => {}
        }
        Ok(self.allocate_local_transaction_xid())
    }

    pub(super) fn allocate_local_transaction_xid(&self) -> u32 {
        self.next_transaction_xid
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |xid| {
                Some(super::transaction_locks::following_xid(xid))
            })
            .expect("a normal transaction ID always has a successor")
    }

    /// The database's OID counter for storage without durable identifier reservations; storage with them keeps the counter's position itself.
    pub const fn catalog_oids(&self) -> &crate::catalog::identity::CatalogOidCounter {
        &self.catalog_oids
    }

    pub fn table_key(&self, table: &str) -> u64 {
        self.relation_key(LockRelationIdentity::Table(Arc::from(table)))
    }

    /// The relation's heavyweight lock, also held when its `pg_class` address is first reserved.
    pub fn relation_oid_key(&self, oid: u32) -> u64 {
        self.shared_catalog_key(super::shared_objects::SharedCatalogLock::Object {
            class_id: uqa_sql::catalog::dependencies::RELATION_CLASS,
            oid,
        })
    }

    /// An index keeps its relation lock across renames and receives a new one after same-name recreation.
    pub fn index_key(&self, identity: [u8; 16]) -> u64 {
        self.relation_key(LockRelationIdentity::Index(identity))
    }

    pub fn shared_catalog_key(&self, target: super::shared_objects::SharedCatalogLock<'_>) -> u64 {
        use super::shared_objects::SharedCatalogLock;
        self.relation_key(match target {
            SharedCatalogLock::Object { class_id, oid } => {
                LockRelationIdentity::SharedObject { class_id, oid }
            }
            SharedCatalogLock::Name { class_id, name } => LockRelationIdentity::SharedObjectName {
                class_id,
                name: Arc::from(name),
            },
            SharedCatalogLock::MemberName {
                class_id,
                owner_class_id,
                owner_object_id,
                name,
            } => LockRelationIdentity::SharedMemberName {
                class_id,
                owner_class_id,
                owner_object_id,
                name: Arc::from(name),
            },
            SharedCatalogLock::Tuple { class_id, oid } => {
                LockRelationIdentity::SharedObjectTuple { class_id, oid }
            }
        })
    }

    /// Reserve generated identities independently of tuple locks and SQL constraint keys. One namespace per table keeps registry metadata independent of the number of allocated rows.
    pub fn document_identity_key(&self, table: &str) -> u64 {
        self.relation_key(LockRelationIdentity::DocumentIdentityReservations(
            Arc::from(table),
        ))
    }

    /// Reservations for physical addresses are scoped to the durable relation generation. Their identity survives renames and is independent of document and tuple locks.
    pub fn tuple_location_reservation(
        &self,
        owner: uqa_storage::document_store::identifiers::DocumentIdNamespace,
        location: uqa_storage::TupleLocation,
    ) -> super::RowLockKey {
        super::RowLockKey {
            table: self.relation_key(LockRelationIdentity::TupleLocationReservations(owner)),
            doc_id: (u64::from(location.block()) << u16::BITS) | u64::from(location.offset()),
        }
    }

    pub(super) fn origin_publication_key(&self) -> u64 {
        self.relation_key(LockRelationIdentity::OriginPublication)
    }

    pub fn backend_writer_key(&self) -> u64 {
        self.relation_key(LockRelationIdentity::BackendWriter)
    }

    #[doc(hidden)]
    pub fn waiting_for_backend_writer(&self, session_id: u64) -> bool {
        self.waiting_for_relation(session_id, self.backend_writer_key())
    }

    #[doc(hidden)]
    pub fn waiting_for_relation(&self, session_id: u64, key: u64) -> bool {
        if let Some(CrossAttachment::Active(coordinator)) = self.cross.as_ref() {
            return coordinator.waiting_for_relation(session_id, &self.relation_bytes(key));
        }
        self.state
            .lock()
            .waiting_relations
            .for_session(session_id)
            .is_some_and(|relations| relations.contains_key(&key))
    }

    #[doc(hidden)]
    pub fn waiting_for_row(&self, session_id: u64, key: super::RowLockKey) -> bool {
        self.state
            .lock()
            .waiting
            .get(&session_id)
            .is_some_and(|rows| rows.contains_key(&key))
    }

    /// Retain a permanent numeric key for existing callers. SQL requests use `retain_key_reservation` so completed keys can be reclaimed.
    pub fn key_reservation_key(&self, digest: [u8; 32]) -> u64 {
        self.relation_key(LockRelationIdentity::KeyReservation(digest))
    }

    /// Retain a transient key identity while constructing requests; successful grants retain it until release.
    pub fn retain_key_reservation(&self, digest: [u8; 32]) -> super::KeyReservationIdentity {
        self.identities.key(digest)
    }

    /// Coordinate one named scoring-parameter value without locking unrelated signals or SQL tables.
    pub fn scoring_parameters_key(&self, name: &str) -> u64 {
        self.relation_key(LockRelationIdentity::ScoringParameters(Arc::from(name)))
    }

    fn relation_key(&self, identity: LockRelationIdentity) -> u64 {
        self.identities.permanent(identity)
    }

    pub fn stable_table_hash(table: &str) -> u64 {
        table_hash(table.as_bytes())
    }

    pub fn table_name(&self, table: u64) -> Arc<str> {
        match self.identities.identity(table) {
            Some(LockRelationIdentity::Table(name)) => name,
            Some(_) => panic!("internal lock identity has no SQL table name"),
            None => panic!("unknown relation lock identity"),
        }
    }

    pub(super) fn relation_bytes(&self, table: u64) -> Vec<u8> {
        self.identities
            .identity(table)
            .unwrap_or_else(|| panic!("unknown relation lock identity"))
            .stable_bytes()
    }

    pub(super) fn coordinator(&self) -> Result<Option<&FileLockCoordinator>, SQLError> {
        match self.cross.as_ref() {
            None => Ok(None),
            Some(CrossAttachment::Active(coordinator)) => Ok(Some(coordinator)),
            Some(CrossAttachment::Unavailable(reason)) => Err(SQLError::Internal(format!(
                "cross-process lock coordination is unavailable: {reason}"
            ))),
        }
    }

    /// Whether this manager has durable cross-process coordination. Unlike a peer-liveness check, this remains true after a peer exits, because commits made by that peer can still be newer than a statement snapshot.
    pub fn has_cross_process_coordination(&self) -> bool {
        matches!(self.cross.as_ref(), Some(CrossAttachment::Active(_)))
    }
}

pub fn shared_provider_manager(
    identity: Option<uqa_storage::PersistentStorageIdentity>,
    provider: &Arc<dyn uqa_storage::PersistentStorageProvider>,
) -> Arc<RowLockManager> {
    shared_manager(
        identity,
        ManagerIdentity::Provider(Arc::as_ptr(provider).cast::<()>() as usize),
        provider.auxiliary_encryption_key(),
    )
}

pub fn shared_backend_manager(
    identity: Option<uqa_storage::PersistentStorageIdentity>,
    backend: &Arc<dyn uqa_storage::PersistentStorageBackend>,
) -> Arc<RowLockManager> {
    shared_manager(
        identity,
        ManagerIdentity::Provider(Arc::as_ptr(backend).cast::<()>() as usize),
        backend.auxiliary_encryption_key(),
    )
}

fn shared_manager(
    identity: Option<uqa_storage::PersistentStorageIdentity>,
    fallback: ManagerIdentity,
    key: Option<uqa_storage::StorageEncryptionKey>,
) -> Arc<RowLockManager> {
    let identity = identity.map_or(fallback, ManagerIdentity::Durable);
    let registry = DATABASE_MANAGERS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut registry = registry.lock();
    registry.retain(|_, manager| manager.strong_count() != 0);
    if let Some(manager) = registry.get(&identity).and_then(Weak::upgrade) {
        return manager;
    }
    let manager = Arc::new_cyclic(|owner| {
        let mut manager = match &identity {
            ManagerIdentity::Durable(uqa_storage::PersistentStorageIdentity::File(path)) => {
                RowLockManager::for_database_file_with_key(path, key)
            }
            _ => RowLockManager::new(),
        };
        manager.baseline_owner = owner.clone();
        manager
    });
    registry.insert(identity, Arc::downgrade(&manager));
    manager
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_retained_baseline_preserves_the_single_registered_coordinator() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("retained.db");
        let open = || {
            shared_manager(
                Some(uqa_storage::PersistentStorageIdentity::File(path.clone())),
                ManagerIdentity::Provider(0),
                None,
            )
        };
        let manager = open();
        let identity = Arc::downgrade(&manager);
        let baseline = manager
            .begin_change_snapshot(&uqa_core::CancellationToken::new())
            .unwrap()
            .baseline()
            .unwrap();
        drop(manager);
        let reopened = open();
        assert!(Arc::ptr_eq(&identity.upgrade().unwrap(), &reopened));
        drop(reopened);
        assert!(identity.upgrade().is_some());
        drop(baseline);
        assert!(identity.upgrade().is_none());
    }
}
