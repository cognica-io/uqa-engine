//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Connection clones and store handles share one logical transaction context.

use std::num::NonZeroU32;
use uqa_storage::document_store::identifiers::DocumentIdNamespace;
use uqa_storage::mvcc::{
    DatabaseId, MultiXactMembers, MultiXactStore, TupleMarkWrite, TupleRetirementCommand,
    TupleVersionDirectory, TupleVersionMark, TupleVersionMarks, TupleVersionRecord, VersionError,
    VersionedSessionOptions,
};
use uqa_storage::read_control::StorageReadControl;
use uqa_storage::StorageBackendResult;

use super::{
    Arc, Connection, KeyValueStore, ManagedConnection, Result, SQLiteError, SessionState,
    VersionedKeyValueStore,
};

pub(super) struct BoundRecordSession {
    pub(super) store: Arc<VersionedKeyValueStore>,
    /// Stable native data namespace, separate from the store's transaction history identity.
    pub(super) native: Option<DatabaseId>,
}

impl std::ops::Deref for BoundRecordSession {
    type Target = VersionedKeyValueStore;

    fn deref(&self) -> &Self::Target {
        &self.store
    }
}

impl uqa_storage::two_phase::TwoPhaseSession for ManagedConnection {
    fn capture_prepared_records(&self) -> StorageBackendResult<uqa_storage::two_phase::RecordSet> {
        self.with_bound_record_session(|logical| logical.capture_prepared_records())
    }
    fn stage_prepared_records(
        &self,
        records: &uqa_storage::two_phase::RecordSet,
    ) -> StorageBackendResult<()> {
        self.with_bound_record_session(|logical| logical.stage_prepared_records(records))
    }
}

impl MultiXactStore for ManagedConnection {
    fn create_multi_xact(
        &self,
        members: &MultiXactMembers,
        control: &StorageReadControl,
    ) -> StorageBackendResult<NonZeroU32> {
        self.with_tuple_header_store(control, |session| {
            session.create_multi_xact(members, control)
        })
    }

    fn multi_xact_members(
        &self,
        id: NonZeroU32,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<MultiXactMembers>> {
        self.with_tuple_header_store(control, |session| session.multi_xact_members(id, control))
    }
}

impl TupleVersionDirectory for ManagedConnection {
    fn history(&self, control: &StorageReadControl) -> StorageBackendResult<Option<DatabaseId>> {
        self.with_tuple_header_store(control, |store| store.history(control))
    }

    fn install_record(
        &self,
        table: DocumentIdNamespace,
        location: uqa_core::TupleLocation,
        origin: uqa_storage::mvcc::TupleVersionOrigin,
        inherited: Option<uqa_storage::mvcc::TupleXmax>,
        command: Option<&TupleRetirementCommand>,
        control: &StorageReadControl,
    ) -> StorageBackendResult<()> {
        self.with_tuple_header_store(control, |session| {
            session.install_record(table, location, origin, inherited, command, control)
        })
    }

    fn prune_record(
        &self,
        table: DocumentIdNamespace,
        location: uqa_core::TupleLocation,
        expected: TupleVersionRecord,
        action: uqa_storage::mvcc::HeapPrune,
        control: &StorageReadControl,
    ) -> StorageBackendResult<bool> {
        self.with_tuple_header_store(control, |session| {
            session.prune_record(table, location, expected, action, control)
        })
    }

    fn scan_records(
        &self,
        table: DocumentIdNamespace,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Box<dyn uqa_storage::mvcc::TupleVersionScan>> {
        self.with_tuple_header_store(control, |session| session.scan_records(table, control))
    }
}

impl TupleVersionMarks for ManagedConnection {
    fn begin_retirements(&self) -> Option<TupleRetirementCommand> {
        self.session.logical.get()?.begin_retirements()
    }

    fn committed_tuple_metadata(
        &self,
        database: DatabaseId,
    ) -> Option<std::ops::RangeInclusive<uqa_storage::mvcc::CommitSequence>> {
        self.session
            .logical
            .get()?
            .committed_tuple_metadata(database)
    }

    fn installations(&self) -> Option<&dyn TupleVersionDirectory> {
        Some(self)
    }

    fn read_mark(
        &self,
        table: DocumentIdNamespace,
        location: uqa_core::TupleLocation,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<TupleVersionMark>> {
        self.with_tuple_header_store(control, |session| {
            session.read_mark(table, location, control)
        })
    }

    fn compare_exchange_mark(
        &self,
        table: DocumentIdNamespace,
        location: uqa_core::TupleLocation,
        expected: Option<TupleVersionMark>,
        replacement: TupleVersionMark,
        control: &StorageReadControl,
    ) -> StorageBackendResult<bool> {
        self.with_tuple_header_store(control, |session| {
            session.compare_exchange_mark(table, location, expected, replacement, control)
        })
    }

    fn read_record(
        &self,
        table: DocumentIdNamespace,
        location: uqa_core::TupleLocation,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<TupleVersionRecord>> {
        self.with_tuple_header_store(control, |session| {
            session.read_record(table, location, control)
        })
    }

    fn publish_mark(
        &self,
        table: DocumentIdNamespace,
        location: uqa_core::TupleLocation,
        write: TupleMarkWrite,
        command: Option<&TupleRetirementCommand>,
        control: &StorageReadControl,
    ) -> StorageBackendResult<bool> {
        self.with_tuple_header_store(control, |session| {
            session.publish_mark(table, location, write, command, control)
        })
    }
}

impl BoundRecordSession {
    pub(super) fn new_session_with_cancellation(
        &self,
        cancellation: &uqa_core::CancellationToken,
    ) -> Self {
        Self {
            store: Arc::new(self.store.new_session_with_cancellation(cancellation)),
            native: self.native,
        }
    }
}

impl ManagedConnection {
    pub(crate) fn prepare_transaction_commit(&self) -> Result<()> {
        self.surface_cleanup_failure()?;
        let _gate = self.session.gate.write();
        if let Some(logical) = self.session.logical.get() {
            logical.prepare_transaction_commit()?;
        }
        Ok(())
    }

    pub(crate) fn require_sequence_value_durability(&self) -> Result<()> {
        self.surface_cleanup_failure()?;
        let _gate = self.session.gate.read();
        if let Some(logical) = self.session.logical.get() {
            logical.require_sequence_value_durability()?;
        }
        Ok(())
    }

    pub(crate) fn new_sequence_value_session(
        &self,
        cancellation: &uqa_core::CancellationToken,
    ) -> Result<Self> {
        cancellation.check()?;
        let _gate = self.session.gate.read();
        let session = SessionState::with_cancellation(cancellation.clone());
        if let Some(logical) = self.session.logical.get() {
            let _ = session.logical.set(Arc::new(BoundRecordSession {
                store: Arc::new(logical.new_sequence_value_session(cancellation)),
                native: logical.native,
            }));
        }
        Ok(Self {
            pool: Arc::clone(&self.pool),
            session: Arc::new(session),
            record_access: self.record_access,
        })
    }

    pub(crate) fn completed_commit(&self) -> Option<uqa_storage::mvcc::CommitReceipt> {
        self.completed_publication()
            .map(|publication| publication.receipt)
    }

    pub(crate) fn completed_publication(
        &self,
    ) -> Option<uqa_storage::mvcc::RecordCommitPublication> {
        // An optional cache hint must not consume the next operation's cleanup diagnostic.
        if self.session.cleanup_failure.lock().is_some() {
            return None;
        }
        let _gate = self.session.gate.read();
        self.session.logical.get()?.completed_publication()
    }

    pub(crate) fn committed_data_revision(&self) -> Option<uqa_storage::CommittedDataRevision> {
        if self.session.cleanup_failure.lock().is_some() {
            return None;
        }
        let _gate = self.session.gate.read();
        self.session
            .logical
            .get()
            .and_then(|logical| logical.committed_data_revision())
    }

    pub(crate) fn snapshot_registry(
        &self,
        identity: DatabaseId,
    ) -> uqa_storage::mvcc::VersionResult<Arc<uqa_storage::mvcc::SnapshotRegistry>> {
        let mut retained = self.pool.snapshot_registry.lock();
        if let Some((old_identity, registry)) = retained.as_ref() {
            if let Some(registry) = registry.upgrade() {
                if *old_identity != identity {
                    return Err(VersionError::WrongDatabase);
                }
                return Ok(registry);
            }
        }
        let registry = Arc::new(uqa_storage::mvcc::SnapshotRegistry::default());
        *retained = Some((identity, Arc::downgrade(&registry)));
        Ok(registry)
    }

    pub(crate) fn metadata_snapshot_registry(
        &self,
        identity: DatabaseId,
    ) -> uqa_storage::mvcc::VersionResult<
        Arc<uqa_storage::mvcc::SnapshotRegistry<uqa_storage::mvcc::MetadataEpoch>>,
    > {
        let mut retained = self.pool.metadata_snapshot_registry.lock();
        if let Some((old_identity, registry)) = retained.as_ref() {
            if let Some(registry) = registry.upgrade() {
                if *old_identity != identity {
                    return Err(VersionError::WrongDatabase);
                }
                return Ok(registry);
            }
        }
        let registry = Arc::new(uqa_storage::mvcc::SnapshotRegistry::default());
        *retained = Some((identity, Arc::downgrade(&registry)));
        Ok(registry)
    }

    /// Create an independent logical session over the same database pool.
    /// Explicit transactions started on either session are isolated and never
    /// capture operations issued through the other session.
    #[must_use]
    pub fn new_session(&self) -> Self {
        self.new_session_with_cancellation(&uqa_core::CancellationToken::new())
    }

    /// Use a fresh transaction context while sharing the invoking execution's write cancellation. Existing sessions and clones keep their original token.
    #[must_use]
    pub fn new_session_with_cancellation(
        &self,
        cancellation: &uqa_core::CancellationToken,
    ) -> Self {
        let _gate = self.session.gate.read();
        let session = SessionState::with_cancellation(cancellation.clone());
        if let Some(logical) = self.session.logical.get() {
            let _ = session.logical.set(Arc::new(
                logical.new_session_with_cancellation(cancellation),
            ));
        }
        Self {
            pool: Arc::clone(&self.pool),
            session: Arc::new(session),
            record_access: self.record_access,
        }
    }

    /// Admit a versioned maintenance writer to the original operation's allowance without changing any existing session's transaction or cancellation.
    pub(crate) fn new_controlled_session(
        &self,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        control.check()?;
        let _gate = self.session.gate.read();
        let logical = self.session.logical.get().ok_or_else(|| {
            uqa_storage::StorageBackendError::Other(
                "controlled sessions require bound versioned records".into(),
            )
        })?;
        let session = SessionState::with_cancellation(control.cancellation().clone());
        let _ = session.logical.set(Arc::new(BoundRecordSession {
            store: Arc::new(logical.store.new_controlled_session(control)),
            native: logical.native,
        }));
        Ok(Self {
            pool: Arc::clone(&self.pool),
            session: Arc::new(session),
            record_access: self.record_access,
        })
    }

    /// Keep the bound record view and its logical reader attribution in an independent read-only connection. The source session retains ownership of publication and transaction completion.
    pub(crate) fn new_retained_read_session(
        &self,
        cancellation: &uqa_core::CancellationToken,
    ) -> Result<Self> {
        self.new_record_read_session(cancellation, |store| {
            store.new_retained_read_session(cancellation)
        })
    }

    pub(crate) fn capture_committed_read_boundary(
        &self,
    ) -> StorageBackendResult<Arc<uqa_storage::mvcc::CommittedReadBoundary>> {
        self.surface_cleanup_failure()?;
        let _gate = self.session.gate.read();
        let logical = self
            .session
            .logical
            .get()
            .ok_or(SQLiteError::LogicalSessionRequired)?;
        logical.capture_committed_read_boundary()
    }

    pub(crate) fn new_read_session_with_private_changes(
        &self,
        boundary: &uqa_storage::mvcc::CommittedReadBoundary,
        cancellation: &uqa_core::CancellationToken,
    ) -> Result<Self> {
        self.new_record_read_session(cancellation, |store| {
            store.new_read_session_with_private_changes(boundary, cancellation)
        })
    }

    fn new_record_read_session(
        &self,
        cancellation: &uqa_core::CancellationToken,
        retain: impl FnOnce(
            &uqa_storage::mvcc::VersionedKeyValueStore,
        ) -> StorageBackendResult<uqa_storage::mvcc::VersionedKeyValueStore>,
    ) -> Result<Self> {
        self.surface_cleanup_failure()?;
        let _gate = self.session.gate.read();
        let logical = self
            .session
            .logical
            .get()
            .ok_or(SQLiteError::LogicalSessionRequired)?;
        let store = retain(&logical.store)?;
        let session = SessionState::with_cancellation(cancellation.clone());
        let _ = session.logical.set(Arc::new(BoundRecordSession {
            store: Arc::new(store),
            native: logical.native,
        }));
        Ok(Self {
            pool: Arc::clone(&self.pool),
            session: Arc::new(session),
            record_access: self.record_access,
        })
    }

    /// Share the token used for autonomous allocation and record publication. Cleanup reads and rollback remain independent of this flag.
    pub fn write_cancellation(&self) -> uqa_core::CancellationToken {
        self.session.write_cancellation.clone()
    }

    pub(crate) fn reclaim_native_relation_versions(
        &self,
        namespace: DocumentIdNamespace,
        range: uqa_storage::RelationVersionRange<'_>,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<u64>> {
        use crate::mvcc::native::{NativeRecordFamily, NativeRecordIdentity, NativeRecordOwner};
        control.check()?;
        let _gate = self.session.gate.read();
        let Some(records) = self.session.logical.get() else {
            return Ok(Some(0));
        };
        if records.native.is_none() {
            return Err(SQLiteError::SessionMappingMismatch.into());
        }
        let owner = NativeRecordOwner::Object {
            identity: namespace.object,
            generation: namespace.generation,
        };
        let prefix = match range {
            uqa_storage::RelationVersionRange::Documents => {
                NativeRecordIdentity::new(NativeRecordFamily::Documents, owner)
                    .and_then(|identity| identity.encode_prefix(&[], control))
            }
            uqa_storage::RelationVersionRange::BTreeEntries(field) => {
                let field = crate::value_index_key::SQLiteValueIndexKey(field);
                NativeRecordIdentity::new(NativeRecordFamily::BtreeIndexEntries, owner)
                    .and_then(|identity| identity.encode_prefix(&[field.as_value_ref()], control))
            }
        }
        .map_err(VersionError::into_storage_error)?;
        records.reclaim_version_prefix(&prefix, control)
    }

    /// Transaction ownership selected for this connection and inherited by its independent sessions.
    pub fn transaction_model(&self) -> uqa_storage::StorageTransactionModel {
        let _gate = self.session.gate.read();
        self.session.logical.get().map_or(
            uqa_storage::StorageTransactionModel::ProviderSerialized,
            |logical| logical.transaction_model(),
        )
    }

    pub(crate) fn record_connection(&self) -> Self {
        Self {
            pool: Arc::clone(&self.pool),
            session: Arc::new(SessionState::new()),
            record_access: true,
        }
    }

    /// Check out one record connection under the invoking cancellation token. Its validation cache belongs to this physical connection and its committed database state.
    pub(crate) fn with_record_connection<R>(
        &self,
        control: &StorageReadControl,
        operation: impl FnOnce(&Connection, &std::cell::Cell<Option<super::ValidatedRead>>) -> Result<R>,
    ) -> Result<R> {
        self.surface_cleanup_failure()?;
        let _gate = self.session.gate.read();
        if !self.record_access || self.session.transaction.lock().is_some() {
            return Err(SQLiteError::SessionMappingMismatch);
        }
        let connection = self
            .pool
            .checkout_with_cancellation(Some(control.cancellation()))?;
        let physical = connection.physical()?;
        operation(&physical.connection, &physical.validated_read)
    }

    pub(crate) fn bind_records(
        &self,
        options: VersionedSessionOptions,
    ) -> Result<Arc<VersionedKeyValueStore>> {
        self.surface_cleanup_failure()?;
        let _gate = self.session.gate.write();
        if let Some(logical) = self.session.logical.get() {
            if logical.native.is_some() {
                return Err(SQLiteError::SessionMappingMismatch);
            }
            if logical.options().retained_bytes != options.retained_bytes {
                return Err(SQLiteError::SessionOptionsMismatch);
            }
            return Ok(Arc::clone(&logical.store));
        }
        if self.session.transaction.lock().is_some() {
            return Err(SQLiteError::TransactionAlreadyActive);
        }
        let identity = self.storage_identity()?;
        let records = crate::SQLiteRecordStore::for_key_value(
            self,
            &StorageReadControl::with_limit(options.retained_bytes),
        )
        .map_err(VersionError::into_storage_error)?;
        let logical = Arc::new(VersionedKeyValueStore::new_with_cancellation(
            Arc::new(records),
            identity,
            options,
            self.write_cancellation(),
        ));
        self.session
            .logical
            .set(Arc::new(BoundRecordSession {
                store: Arc::clone(&logical),
                native: None,
            }))
            .map_err(|_| SQLiteError::SessionOptionsMismatch)?;
        Ok(logical)
    }

    pub(crate) fn with_records<R>(
        &self,
        operation: impl FnOnce(&VersionedKeyValueStore) -> StorageBackendResult<R>,
    ) -> StorageBackendResult<R> {
        self.with_bound_record_session(|logical| {
            if logical.native.is_some() {
                return Err(SQLiteError::SessionMappingMismatch.into());
            }
            operation(logical)
        })
    }

    fn with_bound_record_session<R>(
        &self,
        operation: impl FnOnce(&BoundRecordSession) -> StorageBackendResult<R>,
    ) -> StorageBackendResult<R> {
        self.surface_cleanup_failure()?;
        let _gate = self.session.gate.read();
        let logical = self
            .session
            .logical
            .get()
            .ok_or(SQLiteError::LogicalSessionRequired)?;
        operation(logical)
    }

    pub(crate) fn retention_control(
        &self,
    ) -> Option<uqa_storage::read_control::StorageReadControl> {
        self.session
            .logical
            .get()
            .map(|logical| logical.retention_control())
    }

    pub(crate) fn begin_record_read(&self) -> Result<()> {
        self.surface_cleanup_failure()?;
        let _gate = self.session.gate.write();
        let logical = self
            .session
            .logical
            .get()
            .ok_or(SQLiteError::LogicalSessionRequired)?;
        if logical.in_transaction() {
            return Err(SQLiteError::TransactionAlreadyActive);
        }
        logical.begin_read_transaction().map_err(Into::into)
    }

    /// Advance a bound native or Key/Value command view through the common session, without opening a physical writer. Legacy physical transactions require their existing transaction boundary instead.
    pub fn refresh_transaction_snapshot(
        &self,
        cancellation: &uqa_core::CancellationToken,
    ) -> Result<()> {
        self.refresh_bound_snapshot(|store| store.refresh_transaction_snapshot(cancellation))
    }

    pub(crate) fn refresh_sql_snapshot(
        &self,
        cancellation: &uqa_core::CancellationToken,
    ) -> Result<()> {
        self.refresh_bound_snapshot(|store| store.refresh_sql_snapshot(cancellation))
    }

    fn refresh_bound_snapshot(
        &self,
        refresh: impl FnOnce(&VersionedKeyValueStore) -> StorageBackendResult<()>,
    ) -> Result<()> {
        self.surface_cleanup_failure()?;
        let _gate = self.session.gate.write();
        let session = self
            .session
            .logical
            .get()
            .ok_or(SQLiteError::LogicalSessionRequired)?;
        refresh(session).map_err(Into::into)
    }

    pub(super) fn check_native_access(&self, connection: &Connection) -> Result<()> {
        if self.record_access {
            return Ok(());
        }
        let versioned: bool = connection.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE (name = '_key_value' AND type = 'view') OR name GLOB '_uqa_mvcc_native_*')",
        )?.query_row([], |row| row.get(0))?;
        if versioned {
            return Err(SQLiteError::LogicalSessionRequired);
        }
        Ok(())
    }

    /// Access physical `SQLite` state for explicit diagnostics or maintenance outside any session transaction. This does not read private logical changes; ordinary stores must use their owning transaction interface. Record-table write guards remain active.
    pub fn with_physical<R>(&self, operation: impl FnOnce(&Connection) -> Result<R>) -> Result<R> {
        self.surface_cleanup_failure()?;
        let _gate = self.session.gate.write();
        if self.session.transaction.lock().is_some()
            || self
                .session
                .logical
                .get()
                .is_some_and(|logical| logical.in_transaction())
        {
            return Err(SQLiteError::TransactionAlreadyActive);
        }
        let connection = self.pool.checkout()?;
        operation(connection.connection()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uqa_storage::mvcc::{CommitErrorOutcome, CommitFailure, DatabaseId, StorageTransactionId};
    use uqa_storage::StorageBackendError;

    #[test]
    fn record_checkout_cancellation_does_not_wait_for_a_retained_pool_connection() {
        use std::{sync::mpsc, thread, time::Duration};

        let connection = ManagedConnection::open_in_memory()
            .unwrap()
            .record_connection();
        let held = connection.pool.checkout().unwrap();
        let control = StorageReadControl::with_limit(1 << 20);
        let cancellation = control.cancellation().clone();
        let (started_tx, started_rx) = mpsc::channel();
        let (finished_tx, finished_rx) = mpsc::channel();
        thread::scope(|scope| {
            let worker = scope.spawn(|| {
                started_tx.send(()).unwrap();
                let result = connection.with_record_connection(&control, |_, _| {
                    panic!("cancelled checkout must not enter the operation")
                });
                finished_tx.send(result).unwrap();
            });
            started_rx.recv_timeout(Duration::from_secs(30)).unwrap();
            cancellation.cancel();
            let result = finished_rx.recv_timeout(Duration::from_secs(30));
            drop(held);
            worker.join().unwrap();
            assert!(matches!(
                result.unwrap(),
                Err::<(), _>(SQLiteError::Cancelled(_))
            ));
        });
    }

    #[test]
    fn storage_error_conversion_preserves_an_indeterminate_commit_identity() {
        let transaction = StorageTransactionId::new(DatabaseId::from_bytes([7; 16]), 3).unwrap();
        let original = StorageBackendError::backend(
            "MVCC",
            CommitFailure::Indeterminate {
                transaction,
                source: StorageBackendError::Other("commit reply lost".into()),
            },
        );
        let converted = StorageBackendError::from(SQLiteError::from(original));
        assert_eq!(
            converted.commit_outcome(),
            Some(CommitErrorOutcome::Indeterminate(transaction))
        );
        let StorageBackendError::Backend { backend, source } = converted else {
            panic!("typed commit outcome was lost");
        };
        assert_eq!(backend, "MVCC");
        assert!(
            matches!(source.downcast_ref::<CommitFailure>(), Some(CommitFailure::Indeterminate { transaction: found, .. }) if *found == transaction)
        );
    }
}
