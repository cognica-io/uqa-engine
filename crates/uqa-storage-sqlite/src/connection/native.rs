//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Native row operations share one logical session, including the read boundary of each evaluated mutation.

use uqa_storage::mvcc::{StorageMutationOrigin, VersionError, VersionedSessionOptions};
use uqa_storage::read_control::StorageReadControl;
use uqa_storage::KeyValueBatch;

use super::logical::BoundRecordSession;
use super::{Arc, KeyValueStore, ManagedConnection, Result, SQLiteError, VersionedKeyValueStore};
use crate::mvcc::native::NativeSnapshot;

pub(crate) struct NativeWriteSnapshot {
    pub(crate) snapshot: NativeSnapshot,
    pub(crate) committed: Option<uqa_storage::mvcc::CommitSequence>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NativeWriteMode {
    AllowAutocommit,
    RetainSnapshot,
    RequireTransaction,
}

impl ManagedConnection {
    /// Complete explicit and automatic native transactions through one boundary. Callers hold the session's exclusive gate; cache evidence never changes the transaction result.
    pub(super) fn commit_native_transaction(&self, logical: &BoundRecordSession) -> Result<()> {
        let pending = logical.native.and_then(|database| {
            self.pool
                .hnsw_graphs
                .prepare_commit(&self.session.affinity, || {
                    NativeSnapshot::capture(logical, database)
                })
                .ok()
                .flatten()
        });
        logical.commit_transaction()?;
        if let (Some(pending), Some(publication), Some(database)) =
            (pending, logical.completed_publication(), logical.native)
        {
            if let Ok(snapshot) = NativeSnapshot::capture(logical, database) {
                let _ = pending.publish(publication, &snapshot);
            }
        }
        Ok(())
    }

    /// Prune one bounded `DiskANN` journal page in this connection's evaluated transaction. The captured source guards the catalog; the current committed canonical view and selected physical coverage determine deletion. Advance the returned cursor only after committing the caller's transaction.
    pub fn prune_diskann_changes(
        &self,
        source: &crate::vector_index::RetainedSQLiteDiskANNCanonical,
        resolver: &dyn uqa_storage::diskann_index::catalog::DiskANNIndexResolver,
        pruner: &uqa_storage::key_value::KeyValueDiskANNPruner,
        request: uqa_storage::diskann_index::changes::DiskANNPruneRequest,
        control: &StorageReadControl,
    ) -> uqa_storage::StorageBackendResult<uqa_storage::diskann_index::changes::DiskANNPruneResult>
    {
        self.with_native_write(|snapshot, batch| {
            Ok(source.prune_changes(resolver, pruner, (snapshot, batch), request, control)?)
        })?
        .ok_or_else(|| {
            uqa_storage::StorageBackendError::Other(
                "DiskANN pruning requires a bound native session".into(),
            )
        })
    }

    /// Install an actually sealed `DiskANN` generation and its complete coverage in this connection's native transaction. The build's retained source supplies catalog and expected-head evidence. Later private DDL must cancel or supersede this effect through the catalog lifecycle owner.
    pub fn publish_diskann_generation(
        &self,
        coverage: &uqa_storage::diskann_index::build::DiskANNCanonicalCoverage<
            crate::vector_index::RetainedSQLiteDiskANNCanonical,
        >,
        resolver: &dyn uqa_storage::diskann_index::catalog::DiskANNIndexResolver,
        control: &StorageReadControl,
    ) -> uqa_storage::StorageBackendResult<()> {
        let sealed = self
            .diskann_generations(control)?
            .open_source(coverage.fingerprint().generation(), control)?;
        self.publish_sealed_diskann_generation(coverage, resolver, &sealed, control)
    }

    pub(crate) fn publish_sealed_diskann_generation(
        &self,
        coverage: &uqa_storage::diskann_index::build::DiskANNCanonicalCoverage<
            crate::vector_index::RetainedSQLiteDiskANNCanonical,
        >,
        resolver: &dyn uqa_storage::diskann_index::catalog::DiskANNIndexResolver,
        sealed: &uqa_storage::key_value::KeyValueDiskANNSource,
        control: &StorageReadControl,
    ) -> uqa_storage::StorageBackendResult<()> {
        self.with_native_write(|snapshot, batch| {
            crate::vector_index::RetainedSQLiteDiskANNCanonical::publish_generation(
                coverage, resolver, sealed, snapshot, batch, control,
            )?;
            Ok(())
        })?
        .ok_or_else(|| {
            uqa_storage::StorageBackendError::Other(
                "DiskANN publication requires a bound native session".into(),
            )
        })
    }

    /// Connect physical `DiskANN` staging to an already bound native owner. The returned store opens a dedicated session; it cannot complete this connection's transaction or publish a SQL index.
    pub fn diskann_generations(
        &self,
        control: &StorageReadControl,
    ) -> uqa_storage::StorageBackendResult<uqa_storage::key_value::KeyValueDiskANNStore> {
        let records: Arc<dyn KeyValueStore> = Arc::new(self.native_diskann_records()?);
        uqa_storage::key_value::KeyValueDiskANNStore::connect(&records, control)
    }

    pub(crate) fn native_diskann_records(&self) -> Result<crate::diskann::Records> {
        self.surface_cleanup_failure()?;
        let _gate = self.session.gate.read();
        let logical = self
            .session
            .logical
            .get()
            .ok_or(SQLiteError::LogicalSessionRequired)?;
        let namespace = logical.native.ok_or(SQLiteError::SessionMappingMismatch)?;
        crate::diskann::Records::new(
            logical.store.clone(),
            namespace,
            self.auxiliary_encryption_key(),
        )
        .map_err(Into::into)
    }

    pub(crate) fn native_identifier_watermark(&self, namespace: &[u8]) -> Result<Option<u64>> {
        self.surface_cleanup_failure()?;
        let _gate = self.session.gate.read();
        let logical = self
            .session
            .logical
            .get()
            .filter(|session| session.native.is_some())
            .ok_or(SQLiteError::SessionMappingMismatch)?;
        logical.identifier_watermark(namespace).map_err(Into::into)
    }

    pub(crate) fn allocate_native_identifiers(
        &self,
        namespace: &[u8],
        request: uqa_storage::mvcc::IdentifierRequest,
    ) -> Result<uqa_storage::mvcc::IdentifierAllocation> {
        self.surface_cleanup_failure()?;
        let _gate = self.session.gate.read();
        let logical = self
            .session
            .logical
            .get()
            .filter(|session| session.native.is_some())
            .ok_or(SQLiteError::SessionMappingMismatch)?;
        logical
            .allocate_identifiers(namespace, request)
            .map_err(Into::into)
    }

    pub(crate) fn observe_native_identifier(
        &self,
        namespace: &[u8],
        value: u64,
    ) -> Result<uqa_storage::mvcc::ObservedIdentifier> {
        self.surface_cleanup_failure()?;
        let _gate = self.session.gate.read();
        let logical = self
            .session
            .logical
            .get()
            .filter(|session| session.native.is_some())
            .ok_or(SQLiteError::SessionMappingMismatch)?;
        logical
            .observe_identifier(namespace, value)
            .map_err(Into::into)
    }

    pub(crate) fn is_native_record_session(&self) -> bool {
        self.session
            .logical
            .get()
            .is_some_and(|session| session.native.is_some())
    }

    pub(crate) fn capture_native_backup_snapshot(
        &self,
        control: &StorageReadControl,
    ) -> uqa_storage::backup::BackupResult<(
        uqa_storage::mvcc::DatabaseId,
        Arc<dyn uqa_storage::mvcc::CommittedBackupSnapshot>,
    )> {
        control.cancellation().check()?;
        self.surface_cleanup_failure()
            .map_err(uqa_storage::StorageBackendError::from)?;
        let _gate = self.session.gate.read();
        let logical =
            self.session
                .logical
                .get()
                .ok_or(uqa_storage::backup::BackupError::Unsupported(
                    "unbound native SQLite session",
                ))?;
        let namespace = logical
            .native
            .ok_or(uqa_storage::backup::BackupError::Invalid(
                "native SQLite session mapping",
            ))?;
        let snapshot = logical.capture_backup_snapshot(control)?.ok_or(
            uqa_storage::backup::BackupError::Unsupported("native SQLite backup snapshot"),
        )?;
        Ok((namespace, snapshot))
    }

    /// Bind a new or existing native catalog or recognized standalone graph file to shared logical record transactions, initializing/upgrading and converting its physical format atomically if needed. Document/B-tree stores, exact/IVF/HNSW vectors, occurrences and catalog operations share this session. Native provider factories publish a legacy catalog restore and its baseline together before attaching this session; direct callers must bind before opening a catalog on an already converted file. Standalone graph handles retain their scoped records, including handles opened before binding. Direct physical access is rejected.
    pub fn bind_native_records(&self, options: VersionedSessionOptions) -> Result<()> {
        self.surface_cleanup_failure()?;
        let _gate = self.session.gate.write();
        if let Some(logical) = self.session.logical.get() {
            if logical.native.is_none() {
                return Err(SQLiteError::SessionMappingMismatch);
            }
            return if logical.options().retained_bytes == options.retained_bytes {
                Ok(())
            } else {
                Err(SQLiteError::SessionOptionsMismatch)
            };
        }
        if self.session.transaction.lock().is_some() {
            return Err(SQLiteError::TransactionAlreadyActive);
        }
        let identity = self.storage_identity()?;
        let records = crate::SQLiteRecordStore::for_native(
            &self.record_connection(),
            &StorageReadControl::with_limit(options.retained_bytes),
        )
        .map_err(VersionError::into_storage_error)?;
        let namespace = records
            .native_namespace()
            .ok_or(SQLiteError::SessionMappingMismatch)?;
        self.session
            .logical
            .set(Arc::new(BoundRecordSession {
                store: Arc::new(VersionedKeyValueStore::new_with_cancellation(
                    Arc::new(records),
                    identity,
                    options,
                    self.write_cancellation(),
                )),
                native: Some(namespace),
            }))
            .map_err(|_| SQLiteError::SessionMappingMismatch)
    }

    pub(crate) fn native_snapshot(&self) -> Result<Option<Arc<NativeSnapshot>>> {
        self.surface_cleanup_failure()?;
        let _gate = self.session.gate.read();
        self.session
            .logical
            .get()
            .map(|logical| {
                NativeSnapshot::capture(
                    logical,
                    logical.native.ok_or(SQLiteError::SessionMappingMismatch)?,
                )
                .map(Arc::new)
            })
            .transpose()
    }

    pub(crate) fn with_native_write<R>(
        &self,
        operation: impl FnOnce(&NativeSnapshot, &mut dyn KeyValueBatch) -> Result<R>,
    ) -> Result<Option<R>> {
        self.native_write_result(operation, NativeWriteMode::AllowAutocommit)
            .map(|result| result.map(|(value, _)| value))
    }

    /// Stage only while the caller owns an active transaction under this session gate.
    pub(crate) fn try_with_native_transaction_write<R>(
        &self,
        operation: impl FnOnce(&NativeSnapshot, &mut dyn KeyValueBatch) -> Result<R>,
    ) -> Result<Option<R>> {
        self.native_write_result(operation, NativeWriteMode::RequireTransaction)
            .map(|result| result.map(|(value, _)| value))
    }

    /// Retain the successfully staged boundary while the session gate is still held, before autocommit can rebase onto a peer's data. A later read cannot certify the evaluated candidate.
    pub(crate) fn with_native_write_snapshot<R>(
        &self,
        operation: impl FnOnce(&NativeSnapshot, &mut dyn KeyValueBatch) -> Result<R>,
    ) -> Result<Option<(R, Option<NativeWriteSnapshot>)>> {
        self.native_write_result(operation, NativeWriteMode::RetainSnapshot)
    }

    fn native_write_result<R>(
        &self,
        operation: impl FnOnce(&NativeSnapshot, &mut dyn KeyValueBatch) -> Result<R>,
        mode: NativeWriteMode,
    ) -> Result<Option<(R, Option<NativeWriteSnapshot>)>> {
        self.surface_cleanup_failure()?;
        // This gate covers read/evaluate/stage, not just each individual byte-store call.
        let _gate = self.session.gate.write();
        let Some(logical) = self.session.logical.get() else {
            return Ok(None);
        };
        let database = logical.native.ok_or(SQLiteError::SessionMappingMismatch)?;
        let own_transaction = !logical.in_transaction();
        if own_transaction {
            if mode == NativeWriteMode::RequireTransaction {
                return Ok(None);
            }
            logical.begin_transaction()?;
        }
        let mut scope = WriteScope {
            connection: self,
            logical,
            rollback: own_transaction,
        };
        let snapshot = NativeSnapshot::capture(logical, database)?;
        let mut batch = logical.batch();
        let result = operation(&snapshot, &mut *batch)?;
        batch.commit()?;
        // This capture is advisory cache evidence; failure must not turn an already staged mutation into an error.
        let staged = (mode == NativeWriteMode::RetainSnapshot)
            .then(|| NativeSnapshot::capture(logical, database).ok())
            .flatten();
        // A failed publication keeps its evaluated attempt for explicit receipt resolution.
        scope.rollback = false;
        if own_transaction {
            self.commit_native_transaction(logical)?;
        }
        let staged = staged.map(|snapshot| {
            // The exclusive session gate still protects this exact evaluated candidate.
            let committed = own_transaction
                .then(|| logical.completed_publication())
                .flatten()
                .filter(|publication| {
                    publication.follows_logical_snapshot(snapshot.history, snapshot.view.sequence())
                })
                .map(|publication| publication.receipt.sequence);
            NativeWriteSnapshot {
                snapshot,
                committed,
            }
        });
        Ok(Some((result, staged)))
    }

    /// Evaluate native records through the common origin scope. Its supplied snapshot avoids reentering the session and preserves common autocommit, abort-only cleanup and exact receipt retry.
    pub(crate) fn with_native_versioned_write<R>(
        &self,
        operation: impl FnOnce(
            StorageMutationOrigin,
            &NativeSnapshot,
            &mut dyn KeyValueBatch,
        ) -> Result<R>,
    ) -> Result<R> {
        self.surface_cleanup_failure()?;
        let _gate = self.session.gate.write();
        let logical = self
            .session
            .logical
            .get()
            .ok_or(SQLiteError::LogicalSessionRequired)?;
        let database = logical.native.ok_or(SQLiteError::SessionMappingMismatch)?;
        let control = logical.retention_control();
        Ok(
            logical.with_versioned_record_mutation(|origin, view, batch| {
                operation(
                    origin,
                    &NativeSnapshot {
                        view,
                        control,
                        database,
                        history: origin.transaction().database(),
                    },
                    batch,
                )
                .map_err(Into::into)
            })?,
        )
    }
}

struct WriteScope<'a> {
    connection: &'a ManagedConnection,
    logical: &'a BoundRecordSession,
    rollback: bool,
}

impl Drop for WriteScope<'_> {
    fn drop(&mut self) {
        if self.rollback {
            if let Err(error) = self.logical.rollback_transaction() {
                *self.connection.session.cleanup_failure.lock() = Some(error.to_string());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_evaluation_unwind_rolls_back_only_its_own_transaction() {
        let connection = ManagedConnection::open_in_memory().unwrap();
        crate::Catalog::open(connection.clone()).unwrap();
        connection
            .bind_native_records(VersionedSessionOptions::default())
            .unwrap();
        for explicit in [false, true] {
            if explicit {
                connection.begin_transaction().unwrap();
            }
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _: Result<Option<()>> = connection.with_native_write(|snapshot, batch| {
                    snapshot.ensure_table_owner("never-published", batch)?;
                    panic!("injected evaluation unwind");
                });
            }));
            assert!(result.is_err());
            assert_eq!(connection.in_transaction(), explicit);
            assert!(connection
                .native_snapshot()
                .unwrap()
                .unwrap()
                .table_owner("never-published")
                .unwrap()
                .is_none());
            if explicit {
                connection.rollback_transaction().unwrap();
            }
        }
    }

    #[test]
    fn native_document_writes_respect_a_read_only_logical_transaction() {
        use uqa_storage::DocumentStore;
        let connection = ManagedConnection::open_in_memory().unwrap();
        crate::Catalog::open(connection.clone()).unwrap();
        connection
            .bind_native_records(VersionedSessionOptions::default())
            .unwrap();
        connection.begin_record_read().unwrap();
        let mut documents = crate::SQLiteDocumentStore::new(connection.clone(), "docs");
        assert!(documents.put(1, std::collections::BTreeMap::new()).is_err());
        assert!(!connection.transaction_has_written().unwrap());
        connection.commit_transaction().unwrap();
        assert!(!documents.contains_doc_id(1).unwrap());
        connection
            .with_physical(|sqlite| {
                assert_eq!(
                    sqlite.query_row("SELECT count(*) FROM _uqa_mvcc_identifiers", [], |row| {
                        row.get::<_, i64>(0)
                    })?,
                    0
                );
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn native_autocommit_pins_preconditions_before_evaluating_mutation() {
        use crate::mvcc::native::{NativeRecord, NativeRecordFamily};
        use uqa_storage::DocumentStore;
        let connection = ManagedConnection::open_in_memory().unwrap();
        crate::Catalog::open(connection.clone()).unwrap();
        connection
            .bind_native_records(VersionedSessionOptions::default())
            .unwrap();
        let mut a = crate::SQLiteDocumentStore::new(connection.clone(), "docs");
        let fields = |n| std::collections::BTreeMap::from([("n".into(), uqa_core::Value::Int(n))]);
        a.put(1, fields(1)).unwrap();
        let mut b = crate::SQLiteDocumentStore::new(connection.new_session(), "docs");
        let result = connection.with_native_write(|snapshot, batch| {
            let owner = snapshot.table_owner("docs")?.unwrap();
            let old = snapshot
                .read_row(
                    NativeRecordFamily::Documents,
                    owner,
                    &[rusqlite::types::ValueRef::Integer(1)],
                    |row| {
                        Ok(NativeRecord::encode(
                            NativeRecordFamily::Documents,
                            owner,
                            row,
                            &snapshot.control,
                        )?)
                    },
                )?
                .unwrap();
            // B publishes after A's evaluation read but before A stages its result.
            b.put(1, fields(2))?;
            batch.put(old.key(), old.row())?;
            Ok(())
        });
        assert!(result.is_err());
        connection.rollback_transaction().unwrap();
        assert_eq!(a.get(1).unwrap(), Some(fields(2)));
    }
}
