//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `SQLite` persistence for shared logical records, with short physical transactions and durable receipts.

mod admission;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
mod backup_import;
mod backup_metadata;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
mod backup_target;
mod codec;
mod commit_cache;
mod connection_functions;
mod identifiers;
mod key_value;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub(crate) mod leases;
pub mod native;
mod read;
pub(crate) mod receipts;
mod reclamation;
mod resources;
pub(crate) mod restore;
mod retention;
mod runs;
mod schema;
mod sequence_durability;
mod serializable;
mod synchronization;
#[cfg(test)]
mod tests;
mod tombstones;
mod tuple_publication;
mod version_metadata;
mod write;

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub use backup_import::{
    SQLiteBackupImportOptions, SQLiteBackupImportStep, SQLiteKeyValueBackupImport,
};
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub use backup_target::{SQLiteBackupMapping, SQLiteBackupTarget};
pub(crate) use schema::{RecordBinding, WritePermit};
#[cfg(not(target_os = "emscripten"))]
pub(crate) use serializable::recognizes_encrypted_state;
pub use serializable::SQLiteSerializableAdmission;

use std::sync::Arc;

use rusqlite::Connection;
use uqa_storage::mvcc::{
    AutonomousRecordWriter, CommitFailure, CommitReceipt, CommitResult, CommitSequence,
    CommitStatus, CommittedRecordSnapshot, DatabaseId, PreparedRecordCommit,
    RecordCommitPublication, StorageTransactionId, VersionError, VersionResult,
    VersionedPersistence,
};
use uqa_storage::read_control::StorageReadControl;

use crate::{ManagedConnection, SQLiteError};

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error(transparent)]
    SQLite(#[from] rusqlite::Error),
    #[error(transparent)]
    Version(#[from] VersionError),
}

impl Error {
    fn into_version(self) -> VersionError {
        match self {
            Self::SQLite(error) => sqlite_error(error),
            Self::Version(error) => error,
        }
    }
}

impl From<SQLiteError> for Error {
    fn from(error: SQLiteError) -> Self {
        match error {
            SQLiteError::Memory(error) => Self::Version(VersionError::Memory(error)),
            SQLiteError::Cancelled(error) => Self::Version(VersionError::Cancelled(error)),
            SQLiteError::SQLite(error) => Self::SQLite(error),
            error => Self::Version(VersionError::Storage(error.into())),
        }
    }
}

type PhysicalResult<T> = std::result::Result<T, Error>;

fn sqlite_error(error: rusqlite::Error) -> VersionError {
    VersionError::Storage(SQLiteError::SQLite(error).into())
}

/// Record persistence over a managed `SQLite` pool, including `SQLCipher` and compressed connections. Snapshots retain logical sequences; this adapter does not retain physical transactions between operations.
///
/// Logical snapshot leases protect predecessor histories across bounded reads and native processes; reclamation preserves head tombstones and all commit receipts. The Key/Value provider uses these records directly. `Self::for_native` converts a native catalog and atomically maintains its current rows with their history; `ManagedConnection::bind_native_records` binds catalog and data handles to the same logical session.
#[derive(Clone)]
pub struct SQLiteRecordStore {
    connection: ManagedConnection,
    identity: DatabaseId,
    native: Option<native::NativeRecordNamespace>,
    sequence_publication: Option<uqa_storage::mvcc::SequencePublicationLease>,
    snapshots: Arc<uqa_storage::mvcc::SnapshotRegistry>,
    metadata_snapshots: Arc<uqa_storage::mvcc::SnapshotRegistry<uqa_storage::mvcc::MetadataEpoch>>,
    managed_allocations: receipts::ManagedAllocations,
    /// Evidence from a successful physical commit, bounded independently of receipt retention.
    data_commit: Arc<parking_lot::Mutex<Option<CommitReceipt>>>,
    #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
    receipt_leases: receipts::ReceiptLeaseFile,
}

#[cfg(test)]
thread_local! {
    /// How many reads of this thread ran the full validation.
    static READ_VALIDATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How many record reads this thread ran, each in its own physical transaction.
    static RECORD_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl SQLiteRecordStore {
    pub(crate) fn has_native_mapping(connection: &Connection) -> VersionResult<bool> {
        native::present(connection).map_err(Error::into_version)
    }

    /// Prepare a native baseline on the initial restore's physical transaction. Its owner publishes both the restored catalog and this baseline with one COMMIT.
    pub(crate) fn initialize_native_in(
        connection: &ManagedConnection,
        transaction: &Connection,
        control: &StorageReadControl,
    ) -> VersionResult<Self> {
        let native::NativeMapping {
            identity,
            namespace,
        } = native::initialize_from_catalog(transaction, Some(connection), control)
            .map_err(Error::into_version)?;
        Ok(Self {
            managed_allocations: receipts::ManagedAllocations::default(),
            data_commit: Arc::default(),
            sequence_publication: None,
            snapshots: retention::registry(connection, identity)?,
            metadata_snapshots: retention::metadata_registry(connection, identity)?,
            #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
            receipt_leases: receipts::ReceiptLeaseFile::default(),
            connection: connection.record_connection(),
            identity,
            native: Some(namespace),
        })
    }

    pub fn new(connection: &ManagedConnection) -> VersionResult<Self> {
        let control = StorageReadControl::with_limit(
            uqa_storage::mvcc::VersionedSessionOptions::default().retained_bytes,
        );
        Self::open_unmapped(connection, None, &control)
    }

    pub(crate) fn open_unmapped(
        connection: &ManagedConnection,
        binding: Option<RecordBinding>,
        control: &StorageReadControl,
    ) -> VersionResult<Self> {
        if connection.in_transaction() {
            return Err(VersionError::Storage(
                SQLiteError::TransactionAlreadyActive.into(),
            ));
        }
        let _admission = connection
            .admit_record_initialization(control)
            .map_err(|error| VersionError::Storage(error.into()))?;
        let connection = connection.record_connection();
        let identity = connection
            .with_record_connection(control, |sqlite, _| {
                Ok(schema::initialize_bound(sqlite, binding, control))
            })
            .map_err(|error| VersionError::Storage(error.into()))?
            .map_err(Error::into_version)?;
        Ok(Self {
            managed_allocations: receipts::ManagedAllocations::default(),
            data_commit: Arc::default(),
            sequence_publication: None,
            snapshots: retention::registry(&connection, identity)?,
            metadata_snapshots: retention::metadata_registry(&connection, identity)?,
            #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
            receipt_leases: receipts::ReceiptLeaseFile::default(),
            connection,
            identity,
            native: None,
        })
    }

    /// Atomically initialize or upgrade a native catalog and import its baseline, or reopen its versioned materialization. Unbound native store handles are disabled after conversion; callers must bind a routed native session or prepare native records through the shared transaction contract.
    pub fn for_native(
        connection: &ManagedConnection,
        control: &StorageReadControl,
    ) -> VersionResult<Self> {
        if connection.in_transaction() {
            return Err(VersionError::Storage(
                SQLiteError::TransactionAlreadyActive.into(),
            ));
        }
        let _admission = connection
            .admit_record_initialization(control)
            .map_err(|error| VersionError::Storage(error.into()))?;
        let connection = connection.record_connection();
        let native::NativeMapping {
            identity,
            namespace,
        } = connection
            .with(|sqlite| Ok(native::initialize(&connection, sqlite, control)))
            .map_err(|error| VersionError::Storage(error.into()))?
            .map_err(Error::into_version)?;
        connection.native_tuple_directory_committed();
        Ok(Self {
            managed_allocations: receipts::ManagedAllocations::default(),
            data_commit: Arc::default(),
            sequence_publication: None,
            snapshots: retention::registry(&connection, identity)?,
            metadata_snapshots: retention::metadata_registry(&connection, identity)?,
            #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
            receipt_leases: receipts::ReceiptLeaseFile::default(),
            connection,
            identity,
            native: Some(namespace),
        })
    }

    pub(crate) fn for_key_value(
        connection: &ManagedConnection,
        control: &StorageReadControl,
    ) -> VersionResult<Self> {
        let _admission = connection
            .admit_record_initialization(control)
            .map_err(|error| VersionError::Storage(error.into()))?;
        let connection = connection.record_connection();
        let identity = connection
            .with(|connection| Ok(key_value::initialize(connection, control)))
            .map_err(|error| VersionError::Storage(error.into()))?
            .map_err(Error::into_version)?;
        Ok(Self {
            managed_allocations: receipts::ManagedAllocations::default(),
            data_commit: Arc::default(),
            sequence_publication: None,
            snapshots: retention::registry(&connection, identity)?,
            metadata_snapshots: retention::metadata_registry(&connection, identity)?,
            #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
            receipt_leases: receipts::ReceiptLeaseFile::default(),
            connection,
            identity,
            native: None,
        })
    }

    /// Immutable namespace for database-owned native record keys. Use it with `NativeRecordOwner::Database`; `VersionedPersistence::database_id` identifies the transaction history and may differ after restoration. Key/Value and raw record stores return `None`.
    #[must_use]
    pub fn native_namespace(&self) -> Option<DatabaseId> {
        self.native.map(|namespace| namespace.0)
    }

    fn with<T>(
        &self,
        operation: impl FnOnce(&Connection) -> PhysicalResult<T>,
    ) -> VersionResult<T> {
        self.connection
            .with(|connection| Ok(operation(connection)))
            .map_err(|error| VersionError::Storage(error.into()))?
            .map_err(Error::into_version)
    }

    /// Run a read in one physical transaction of a database that still is this store's. Its native format, history identity and restoration state are checked, unless the connection found them valid at the committed state it now reads: every read begins this way, and the checks cost more than a point read.
    fn read<T>(
        &self,
        control: &StorageReadControl,
        operation: impl FnOnce(&Connection) -> PhysicalResult<T>,
    ) -> VersionResult<T> {
        #[cfg(test)]
        RECORD_READS.with(|count| count.set(count.get() + 1));
        self.with_record_connection(control, |connection, validated| {
            admission::read(
                connection,
                control,
                |transaction| {
                    Ok(transaction
                        .prepare_cached("PRAGMA data_version")?
                        .query_row([], |row| row.get(0))?)
                },
                |transaction, data_version| {
                    let state = crate::connection::ValidatedRead {
                        store: (
                            self.identity.as_bytes(),
                            self.native.map(|namespace| namespace.0.as_bytes()),
                        ),
                        data_version,
                        changes: connection.total_changes(),
                    };
                    if validated.get() != Some(state) {
                        native::check_mapping(transaction, self.native)?;
                        codec::header(transaction, self.identity)?;
                        validated.set(Some(state));
                        #[cfg(test)]
                        READ_VALIDATIONS.with(|count| count.set(count.get() + 1));
                    }
                    operation(transaction)
                },
            )
        })
    }

    fn with_admission<T>(
        &self,
        control: &StorageReadControl,
        operation: impl FnOnce(&Connection) -> PhysicalResult<T>,
    ) -> VersionResult<T> {
        self.with_record_connection(control, |connection, _| operation(connection))
    }

    fn with_record_connection<T>(
        &self,
        control: &StorageReadControl,
        operation: impl FnOnce(
            &Connection,
            &std::cell::Cell<Option<crate::connection::ValidatedRead>>,
        ) -> PhysicalResult<T>,
    ) -> VersionResult<T> {
        let mut operation = Some(operation);
        loop {
            control.cancellation().check()?;
            let result =
                self.connection
                    .with_record_connection(control, |connection, validated| {
                        let _timeout = admission::BusyTimeout::new(connection)?;
                        control.cancellation().check()?;
                        Ok(operation.take().expect("record operation runs once")(
                            connection, validated,
                        ))
                    });
            match result {
                Err(SQLiteError::SQLite(error))
                    if operation.is_some() && admission::is_busy(&error) =>
                {
                    // Checkout/configuration failed before the operation was invoked.
                    admission::wait(control).map_err(Error::into_version)?;
                }
                result => {
                    return result
                        .map_err(|error| Error::from(error).into_version())?
                        .map_err(Error::into_version);
                }
            }
        }
    }

    fn check_transaction(&self, transaction: StorageTransactionId) -> VersionResult<()> {
        if transaction.database() != self.identity {
            return Err(VersionError::WrongDatabase);
        }
        Ok(())
    }

    fn publish_prepared(
        &self,
        owner: write::CommitOwner,
        prepared: &PreparedRecordCommit,
        durability: write::Durability,
        control: &StorageReadControl,
    ) -> Result<RecordCommitPublication, CommitFailure> {
        control.cancellation().check().map_err(VersionError::from)?;
        let _bindings = write::reserve_bindings(prepared, control)?;
        self.with_admission(control, |connection| {
            let _cache = commit_cache::CommitCache::grow(connection, prepared, control)?;
            Ok(write::commit(
                connection,
                owner,
                prepared,
                self.native,
                durability,
                control,
                |receipt| *self.data_commit.lock() = Some(receipt),
            ))
        })?
    }
    fn publish_autonomous(
        &self,
        prepared: &PreparedRecordCommit,
        durability: write::Durability,
        control: &StorageReadControl,
    ) -> VersionResult<CommitSequence> {
        self.publish_prepared(
            write::CommitOwner::Autonomous(self.identity),
            prepared,
            durability,
            control,
        )
        .map(|publication| publication.receipt.sequence)
        .map_err(|error| match error {
            CommitFailure::Rejected(error) => error,
            CommitFailure::Indeterminate { source, .. } => {
                VersionError::AutonomousCommitIndeterminate(source)
            }
        })
    }
    fn synchronize_through(
        &self,
        through: Option<CommitSequence>,
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        self.with_admission(control, |connection| {
            sequence_durability::synchronize(
                connection,
                self.identity,
                self.native,
                through,
                control,
            )
        })
    }
}

impl AutonomousRecordWriter for SQLiteRecordStore {
    fn begin_retirements(&self) -> Option<Arc<dyn uqa_storage::mvcc::TupleRetirementPublication>> {
        Some(Arc::new(tuple_publication::Command::new(self.clone())))
    }

    fn publish(
        &self,
        prepared: &PreparedRecordCommit,
        control: &StorageReadControl,
    ) -> VersionResult<CommitSequence> {
        self.publish_autonomous(prepared, write::Durability::Synchronous, control)
    }
}

impl VersionedPersistence for SQLiteRecordStore {
    fn autonomous_record_writer(&self) -> Option<&dyn AutonomousRecordWriter> {
        Some(self)
    }

    fn sequence_value_persistence(
        &self,
        owner: uqa_storage::mvcc::SequencePublicationLease,
    ) -> Option<Arc<dyn VersionedPersistence>> {
        self.native?;
        let mut records = self.clone();
        records.sequence_publication = Some(owner);
        Some(Arc::new(records))
    }

    fn synchronize_sequence_values(&self, control: &StorageReadControl) -> VersionResult<()> {
        self.synchronize_through(None, control)
    }

    fn commit_preserves_catalog_definitions(&self, receipt: CommitReceipt) -> bool {
        *self.data_commit.lock() == Some(receipt)
    }

    fn diskann_population_record_layout(
        &self,
    ) -> Option<&dyn uqa_storage::mvcc::DiskANNPopulationRecordLayout> {
        Some(match &self.native {
            Some(namespace) => namespace,
            None => &uqa_storage::key_value::KeyValueDiskANNPopulationRecords,
        })
    }

    fn checkpoint_statistics(&self) -> Option<&uqa_storage::checkpoints::CheckpointStatistics> {
        self.connection.checkpoint_statistics()
    }

    fn resource_leases(&self) -> Option<&dyn uqa_storage::mvcc::ResourceLeaseProvider> {
        Some(self)
    }

    fn serializable_coordinator(&self) -> Option<&dyn uqa_storage::mvcc::SerializableCoordinator> {
        Some(self)
    }

    fn identifier_watermark(
        &self,
        namespace: &[u8],
        control: &StorageReadControl,
    ) -> VersionResult<Option<u64>> {
        control.cancellation().check()?;
        self.with_admission(control, |connection| {
            identifiers::read(connection, self.identity, self.native, namespace, control)
        })
    }

    fn allocate_identifiers(
        &self,
        namespace: &[u8],
        request: uqa_storage::mvcc::IdentifierRequest,
        control: &StorageReadControl,
    ) -> VersionResult<uqa_storage::mvcc::IdentifierAllocation> {
        control.cancellation().check()?;
        self.with_admission(control, |connection| {
            identifiers::allocate(
                connection,
                self.identity,
                self.native,
                namespace,
                request,
                control,
            )
        })
    }

    fn database_id(&self) -> DatabaseId {
        self.identity
    }
    fn private_record_index_layout(
        &self,
    ) -> Option<&'static dyn uqa_storage::mvcc::PrivateRecordIndexLayout> {
        self.native.as_ref().map(|_| {
            &native::private_btree::Layout as &dyn uqa_storage::mvcc::PrivateRecordIndexLayout
        })
    }

    fn private_revision_scope(&self) -> Option<uqa_storage::mvcc::PrivateRevisionScope> {
        self.native
            .is_some()
            .then_some(|key| Ok(native::NativeRecordIdentity::revision_scope(key)))
    }
    fn graph_record_layout(&self) -> Option<&dyn uqa_storage::mvcc::GraphRecordLayout> {
        match self.native.as_ref() {
            Some(namespace) => Some(namespace),
            None => Some(&uqa_storage::key_value::KeyValueGraphRecords),
        }
    }
    fn occurrence_record_layout(&self) -> &dyn uqa_storage::mvcc::OccurrenceRecordLayout {
        if self.native.is_some() {
            &crate::inverted_index::NativeOccurrenceRecords
        } else {
            &uqa_storage::key_value::KeyValueOccurrenceRecords
        }
    }
    fn notification_record_layout(&self) -> &dyn uqa_storage::mvcc::NotificationRecordLayout {
        match self.native.as_ref() {
            Some(namespace) => namespace,
            None => &uqa_storage::key_value::KeyValueNotificationRecords,
        }
    }

    fn multi_xact_record_layout(&self) -> &dyn uqa_storage::mvcc::MultiXactRecordLayout {
        match self.native.as_ref() {
            Some(namespace) => namespace,
            None => &uqa_storage::key_value::KeyValueMultiXactRecords,
        }
    }

    fn tuple_mark_record_layout(&self) -> &dyn uqa_storage::mvcc::TupleMarkRecordLayout {
        if self.native.is_some() {
            &native::NativeTupleMarkRecords
        } else {
            &uqa_storage::key_value::KeyValueTupleMarkRecords
        }
    }

    fn vector_sum_layout(
        &self,
    ) -> &dyn uqa_storage::mvcc::RecordDeltaLayout<uqa_storage::vector_index::SharedUnitSum> {
        if self.native.is_some() {
            &native::NativeVectorSums
        } else {
            &uqa_storage::key_value::VectorSums
        }
    }
    fn model_counter_layout(&self) -> &dyn uqa_storage::mvcc::RecordDeltaLayout<i64> {
        if self.native.is_some() {
            &native::NativeModelCounters
        } else {
            &uqa_storage::model_records::ModelRecordKey
        }
    }
    fn maintenance_record_layout(&self) -> &dyn uqa_storage::mvcc::MaintenanceRecordLayout {
        if self.native.is_some() {
            &native::NativeMaintenanceRecords
        } else {
            &uqa_storage::key_value::KeyValueMaintenanceRecords
        }
    }
    fn ivf_record_layout(&self) -> &dyn uqa_storage::mvcc::IVFRecordLayout {
        if self.native.is_some() {
            &crate::vector_index::NativeIVFRecords
        } else {
            &uqa_storage::key_value::KeyValueIVFRecords
        }
    }
    fn hnsw_record_layout(&self) -> Option<&dyn uqa_storage::mvcc::HNSWRecordLayout> {
        if self.native.is_some() {
            Some(&crate::vector_index::NativeHNSWRecords)
        } else {
            Some(&uqa_storage::key_value::KeyValueHNSWRecords)
        }
    }
    fn allocate_transaction(
        &self,
        control: &StorageReadControl,
    ) -> VersionResult<StorageTransactionId> {
        control.cancellation().check()?;
        self.with_admission(control, |connection| {
            write::allocate(connection, self.identity, self.native, control)
        })
    }

    fn allocate_managed_transaction(
        &self,
        control: &StorageReadControl,
    ) -> VersionResult<uqa_storage::mvcc::RetainedTransactionAllocation> {
        self.allocate_receipt_owner(control)
    }
    fn snapshot(
        &self,
        control: &StorageReadControl,
    ) -> VersionResult<Arc<dyn CommittedRecordSnapshot>> {
        control.cancellation().check()?;
        // Read before the capture: a commit that lands in between changes the monitor and is in the snapshot, which then only looks older than it is.
        let monitor = self.commit_monitor_version()?;
        let mut catalog_sequence = CommitSequence::INITIAL;
        let mut durable = CommitSequence::INITIAL;
        let mut reclamation_epoch = 0;
        let lease = self.snapshots.capture(control, || {
            self.with_admission(control, |connection| {
                admission::read_header(
                    connection,
                    self.identity,
                    self.native,
                    control,
                    |read, header| {
                        catalog_sequence = header.catalog_sequence;
                        durable = header.sequence_durable;
                        reclamation_epoch = tombstones::epoch(read)?;
                        Ok(header.sequence)
                    },
                )
            })
        })?;
        uqa_storage::mvcc::retain_record_snapshot(
            read::Snapshot {
                store: self.clone(),
                sequence: lease.sequence(),
                durable,
                catalog_sequence,
                reclamation_epoch,
                monitor: monitor.map(std::sync::atomic::AtomicU64::new),
                table_owners: read::table_owners::TableOwners::default(),
                row_presence: read::row_presence::RowPresence::default(),
                _lease: lease,
            },
            control,
        )
    }
    fn capture_backup_snapshot(
        &self,
        control: &StorageReadControl,
    ) -> VersionResult<Option<Arc<dyn uqa_storage::mvcc::CommittedBackupSnapshot>>> {
        backup_metadata::capture(self, control).map(Some)
    }
    fn commit_monitor_version(&self) -> VersionResult<Option<u64>> {
        self.connection
            .commit_monitor_version()
            .map_err(|error| VersionError::Storage(error.into()))
    }
    fn reclaim_versions(&self, control: &StorageReadControl) -> VersionResult<u64> {
        self.snapshots.reclaim(control, |oldest| {
            self.metadata_snapshots.reclaim(control, |metadata_oldest| {
                self.with_admission(control, |connection| {
                    reclamation::reclaim(
                        connection,
                        self.identity,
                        self.native,
                        oldest,
                        uqa_storage::mvcc::VersionReclamation::Database {
                            oldest_metadata: metadata_oldest,
                        },
                        control,
                    )
                })
            })
        })
    }

    fn reclaim_version_prefix(
        &self,
        prefix: &[u8],
        control: &StorageReadControl,
    ) -> VersionResult<Option<u64>> {
        self.snapshots
            .reclaim(control, |oldest| {
                self.with_admission(control, |connection| {
                    reclamation::reclaim(
                        connection,
                        self.identity,
                        self.native,
                        oldest,
                        uqa_storage::mvcc::VersionReclamation::RecordPrefix(prefix),
                        control,
                    )
                })
            })
            .map(Some)
    }

    fn reclaim_tombstones(
        &self,
        request: &uqa_storage::mvcc::TombstoneReclamationRequest<'_>,
        control: &StorageReadControl,
    ) -> VersionResult<uqa_storage::mvcc::TombstoneReclamationStep> {
        request.validate(control)?;
        self.snapshots.reclaim(control, |oldest| {
            if oldest.is_some() {
                return Ok(uqa_storage::mvcc::TombstoneReclamationStep::Retained);
            }
            self.with_admission(control, |connection| {
                tombstones::reclaim(connection, self.identity, self.native, request, control)
            })
        })
    }

    fn visit_index_cleanup_prefixes(
        &self,
        control: &StorageReadControl,
        visit: &mut dyn FnMut(&[u8]) -> VersionResult<()>,
    ) -> VersionResult<()> {
        if self.native.is_none() {
            return uqa_storage::mvcc::visit_key_value_index_cleanup_prefixes(control, visit);
        }
        for family in [
            native::NativeRecordFamily::DiskANNRecords,
            native::NativeRecordFamily::VectorOrigins,
            native::NativeRecordFamily::VectorChanges,
            native::NativeRecordFamily::VectorPopulations,
            native::NativeRecordFamily::VectorPopulationWitnesses,
            native::NativeRecordFamily::VectorSums,
        ] {
            let prefix = native::NativeRecordIdentity::family_prefix(family, control)?;
            visit(&prefix)?;
        }
        let prefix = self.vector_field_guard_layout().prefix(control)?;
        visit(&prefix)
    }

    fn vector_field_guard_layout(&self) -> &dyn uqa_storage::mvcc::VectorFieldGuardLayout {
        self
    }

    fn commit(
        &self,
        transaction: StorageTransactionId,
        prepared: &PreparedRecordCommit,
        control: &StorageReadControl,
    ) -> CommitResult {
        self.commit_with_catalog_revision(transaction, prepared, control)
            .map(|publication| publication.receipt)
    }

    fn commit_with_catalog_revision(
        &self,
        transaction: StorageTransactionId,
        prepared: &PreparedRecordCommit,
        control: &StorageReadControl,
    ) -> Result<RecordCommitPublication, CommitFailure> {
        self.check_transaction(transaction)?;
        let publish = |deferred| {
            self.publish_prepared(
                write::CommitOwner::Issued(transaction),
                prepared,
                if deferred {
                    write::Durability::Sequence
                } else {
                    write::Durability::Synchronous
                },
                control,
            )
        };
        match &self.sequence_publication {
            Some(owner) => owner.with_publication(publish),
            None => publish(false),
        }
    }
    fn commit_status(
        &self,
        transaction: StorageTransactionId,
        control: &StorageReadControl,
    ) -> VersionResult<CommitStatus> {
        self.check_transaction(transaction)?;
        control.cancellation().check()?;
        self.with_admission(control, |connection| {
            admission::read_header(
                connection,
                self.identity,
                self.native,
                control,
                |read, _| {
                    let status = codec::status(read, transaction)?;
                    control.check().map_err(VersionError::from)?;
                    Ok(status)
                },
            )
        })
    }

    fn acknowledge_transaction(
        &self,
        acknowledgement: uqa_storage::mvcc::ReceiptAcknowledgement,
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        self.check_transaction(acknowledgement.transaction())?;
        self.with_admission(control, |connection| {
            receipts::acknowledge(connection, self.native, acknowledgement, control)
        })
    }

    fn reclaim_transaction_receipts(&self, control: &StorageReadControl) -> VersionResult<u64> {
        self.reclaim_receipts(control)
    }

    fn acknowledge_retained_transaction(
        &self,
        owner: &uqa_storage::mvcc::RetainedTransactionAllocation,
        acknowledgement: uqa_storage::mvcc::ReceiptAcknowledgement,
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        self.check_transaction(acknowledgement.transaction())?;
        owner.validate_acknowledgement(acknowledgement)?;
        self.with_admission(control, |connection| {
            if owner.has_resolution_lease()
                && receipts::validate_retained(connection, self.native, acknowledgement, control)?
            {
                return Ok(());
            }
            receipts::acknowledge(connection, self.native, acknowledgement, control)
        })
    }
    fn abort(
        &self,
        transaction: StorageTransactionId,
        control: &StorageReadControl,
    ) -> VersionResult<CommitStatus> {
        self.check_transaction(transaction)?;
        control.cancellation().check()?;
        self.with(|connection| write::abort(connection, transaction, self.native, control))
    }
}
