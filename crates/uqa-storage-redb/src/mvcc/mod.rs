//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Short redb transactions persist versioned records and authoritative commit receipts.

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub(crate) mod backup_import;
mod backup_metadata;
mod codec;
mod heads;
mod identifiers;
mod image_fingerprints;
mod large_values;
mod migration;
mod read;
mod receipts;
mod reclamation;
mod resources;
pub(crate) mod restore;
mod retention;
mod serializable;
#[cfg(test)]
mod tests;
mod tombstones;
mod tuple_publication;

use std::sync::Arc;

use redb::{
    Database, Durability, ReadableDatabase, ReadableTable, ReadableTableMetadata, TableDefinition,
    TableHandle, WriteTransaction,
};
use uqa_storage::mvcc::{
    resolve_prepared_receipt, AutonomousRecordWriter, CommitFailure, CommitReceipt, CommitResult,
    CommitSequence, CommitStatus, CommittedRecordSnapshot, DatabaseId, PreparedRecordCommit,
    ReceiptAcknowledgement, RecordCommitPublication, RetainedTransactionAllocation,
    StorageTransactionId, VersionError, VersionResult, VersionedPersistence,
    DEFAULT_RECEIPT_RETENTION_LIMIT,
};
use uqa_storage::read_control::StorageReadControl;

use crate::error::redb_error;
use codec::{read_u64, receipt_bytes, status};

/// Writers distinguish logical catalog and row changes from autonomous physical tuple metadata.
const RECORD_FORMAT: u64 = 68;

const METADATA: TableDefinition<&str, &[u8]> = TableDefinition::new("uqa_mvcc_metadata");
const HEADS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("uqa_mvcc_image_heads");
const VERSIONS: TableDefinition<(&[u8], u64), &[u8]> = TableDefinition::new("uqa_mvcc_versions");
const TRANSACTIONS: TableDefinition<u64, &[u8]> = TableDefinition::new("uqa_mvcc_transactions");

/// The open database and the persistent identity validated by its record readers, backup readers and writers.
struct DatabaseHistory {
    database: Arc<Database>,
    identity: DatabaseId,
}

type ReadMetadata = redb::ReadOnlyTable<&'static str, &'static [u8]>;

impl DatabaseHistory {
    fn begin_read(&self) -> VersionResult<(redb::ReadTransaction, ReadMetadata)> {
        let transaction = self.database.begin_read().map_err(redb_error)?;
        let metadata = self.read_metadata(&transaction)?;
        Ok((transaction, metadata))
    }

    fn read_metadata(&self, transaction: &redb::ReadTransaction) -> VersionResult<ReadMetadata> {
        let metadata = transaction.open_table(METADATA).map_err(redb_error)?;
        codec::validate_metadata(&metadata, self.identity)?;
        Ok(metadata)
    }
}

/// Physical record persistence over one shared redb file owner. Reads retain logical sequence boundaries, and native writers exist only inside allocation, commit and abort calls.
///
/// Retained logical snapshots protect their predecessor histories; receipt reclamation separately preserves explicit resolution owners and every durable SSI publication. Logical Key/Value sessions use these records; Engine SQL isolation and shared-index publication require additional coordination.
#[derive(Clone)]
pub struct RedbRecordStore {
    history: Arc<DatabaseHistory>,
    snapshots: Arc<uqa_storage::mvcc::SnapshotRegistry>,
    metadata_snapshots: Arc<uqa_storage::mvcc::SnapshotRegistry<uqa_storage::mvcc::MetadataEpoch>>,
    serializable: Arc<uqa_storage::mvcc::LocalSerializableState>,
    receipts: Arc<uqa_storage::mvcc::LocalSerializableState>,
    tuple_publication: Arc<tuple_publication::Publication>,
}

impl RedbRecordStore {
    pub(crate) fn migrate_key_value(&self) -> VersionResult<()> {
        migration::migrate(&self.history.database, self.history.identity)
    }

    pub(crate) fn new(database: Arc<Database>) -> VersionResult<Self> {
        let transaction = physical_writer(&database)?;
        let present = record_table_presence(&transaction)?;
        let initialize_backup_metadata;
        let identity = {
            let mut metadata = transaction.open_table(METADATA).map_err(redb_error)?;
            let versions = transaction.open_table(VERSIONS).map_err(redb_error)?;
            let receipts = transaction.open_table(TRANSACTIONS).map_err(redb_error)?;
            let mut identifiers = transaction
                .open_table(identifiers::TABLE)
                .map_err(redb_error)?;
            let initialized = metadata
                .get("format")
                .map_err(redb_error)?
                .map(|value| codec::decode_u64(value.value()))
                .transpose()?;
            if let Some(format) = initialized {
                let expected = match format {
                    1..=4 => 15,
                    5..=63 => 31,
                    64 => 127,
                    65 => 255,
                    66 => 509,
                    67..=RECORD_FORMAT => 2045,
                    _ => return Err(VersionError::InvalidEncoding("unknown record format")),
                };
                if present != expected {
                    return Err(VersionError::InvalidEncoding(
                        "record tables disagree with record format",
                    ));
                }
                if format < 66 {
                    heads::migrate_heads(&transaction, format)?;
                }
                let allocated = read_u64(&metadata, "allocated")?;
                image_fingerprints::initialize_boundary(&mut metadata, format)?;
                let identity = codec::database_id(&metadata)?;
                if format < 43 {
                    // Predecessor receipts retain manual resolution ownership. Validate their old encoding before exposing the new acknowledgement tags.
                    for entry in receipts.iter().map_err(redb_error)? {
                        let (allocation, receipt) = entry.map_err(redb_error)?;
                        if allocation.value() == 0
                            || allocation.value() > allocated
                            || codec::receipt_tag(receipt.value())? > 2
                        {
                            return Err(VersionError::InvalidEncoding("invalid legacy receipt"));
                        }
                    }
                    metadata
                        .insert(
                            "receipt_limit",
                            DEFAULT_RECEIPT_RETENTION_LIMIT.to_be_bytes().as_slice(),
                        )
                        .map_err(redb_error)?;
                }
                if format < 53 {
                    identifiers::consolidate_diskann_generations(&mut identifiers)?;
                }
                initialize_backup_metadata = format < 64;
                if format < RECORD_FORMAT {
                    metadata
                        .insert("format", RECORD_FORMAT.to_be_bytes().as_slice())
                        .map_err(redb_error)?;
                }
                codec::receipt_limit(&metadata)?;
                identity
            } else {
                if !metadata.is_empty().map_err(redb_error)?
                    || !versions.is_empty().map_err(redb_error)?
                    || !receipts.is_empty().map_err(redb_error)?
                    || !identifiers.is_empty().map_err(redb_error)?
                {
                    return Err(VersionError::InvalidEncoding(
                        "uninitialized metadata has record data",
                    ));
                }
                heads::initialize_empty_heads(&transaction, present & 2 != 0)?;
                large_values::Writer::open(&transaction)?.require_empty()?;
                initialize_backup_metadata = true;
                initialize_record_metadata(&mut metadata)?
            }
        };
        transaction
            .open_table(image_fingerprints::TABLE)
            .map_err(redb_error)?;
        drop(large_values::Writer::open(&transaction)?);
        backup_metadata::initialize(&transaction, initialize_backup_metadata)?;
        transaction.commit().map_err(redb_error)?;
        let snapshots = retention::registry(&database, identity)?;
        let metadata_snapshots = retention::metadata_registry(&database, identity)?;
        let serializable = serializable::registry(&database, identity, false)?;
        let receipts = serializable::registry(&database, identity, true)?;
        let tuple_publication = retention::tuple_publication(&database, identity)?;
        Ok(Self {
            history: Arc::new(DatabaseHistory { database, identity }),
            snapshots,
            metadata_snapshots,
            serializable,
            receipts,
            tuple_publication,
        })
    }

    fn check_identity(&self, transaction: StorageTransactionId) -> VersionResult<()> {
        if transaction.database() != self.history.identity {
            return Err(VersionError::WrongDatabase);
        }
        Ok(())
    }

    fn prepare_commit(
        transaction: &WriteTransaction,
        id: StorageTransactionId,
        prepared: &PreparedRecordCommit,
        control: &StorageReadControl,
        encoding: Option<&mut Vec<u8>>,
    ) -> VersionResult<(RecordCommitPublication, bool)> {
        let mut metadata = transaction.open_table(METADATA).map_err(redb_error)?;
        codec::validate_metadata(&metadata, id.database())?;
        let mut receipts = transaction.open_table(TRANSACTIONS).map_err(redb_error)?;
        if let Some(receipt) =
            resolve_prepared_receipt(status(&receipts, id)?, id, prepared.fingerprint())?
        {
            return Ok((receipt.into(), false));
        }
        let mut heads = transaction.open_table(HEADS).map_err(redb_error)?;
        let current = CommitSequence::from_u64(read_u64(&metadata, "sequence")?);
        Self::validate_replacements(
            &transaction
                .open_table(identifiers::TABLE)
                .map_err(redb_error)?,
            &heads,
            current,
            prepared,
            control,
        )?;
        let sequence = if prepared.is_empty() {
            current
        } else {
            current.successor()?
        };
        heads::write_batch(
            transaction,
            &mut heads,
            sequence,
            prepared,
            control,
            encoding,
        )?;
        let receipt = CommitReceipt {
            transaction: id,
            sequence,
            fingerprint: prepared.fingerprint(),
        };
        let mut encoded_receipt = receipt_bytes(receipt);
        encoded_receipt[0] |= codec::receipt_owner(&receipts, id)?;
        receipts
            .insert(id.allocation(), encoded_receipt.as_slice())
            .map_err(redb_error)?;
        let previous_catalog = if sequence != current && !prepared.is_tuple_metadata() {
            Some(codec::catalog_sequence(&metadata, current)?)
        } else {
            None
        };
        if sequence != current {
            if prepared.is_tuple_metadata() {
                if metadata
                    .get(codec::CATALOG_SEQUENCE)
                    .map_err(redb_error)?
                    .is_none()
                {
                    metadata
                        .insert(
                            codec::CATALOG_SEQUENCE,
                            current.as_u64().to_be_bytes().as_slice(),
                        )
                        .map_err(redb_error)?;
                }
            } else {
                metadata
                    .remove(codec::CATALOG_SEQUENCE)
                    .map_err(redb_error)?;
            }
        }
        metadata
            .insert("sequence", sequence.as_u64().to_be_bytes().as_slice())
            .map_err(redb_error)?;
        control.cancellation().check()?;
        Ok((
            RecordCommitPublication {
                receipt,
                previous_catalog,
            },
            true,
        ))
    }

    fn validate_replacements(
        identifiers: &impl ReadableTable<&'static [u8], &'static [u8]>,
        heads: &impl ReadableTable<&'static [u8], &'static [u8]>,
        current: CommitSequence,
        prepared: &PreparedRecordCommit,
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        prepared.validate_snapshot(current)?;
        tombstones::validate(identifiers, prepared, control)?;
        prepared.validate(control, |key| {
            heads
                .get(key)
                .map_err(redb_error)?
                .map(|version| {
                    Ok(CommitSequence::from_u64(
                        heads::RecordHead::decode(version.value())?.revision,
                    ))
                })
                .transpose()
        })
    }

    fn writer(&self) -> VersionResult<WriteTransaction> {
        self.tuple_publication.writer(&self.history.database)
    }
}

impl AutonomousRecordWriter for RedbRecordStore {
    fn begin_retirements(&self) -> Option<Arc<dyn uqa_storage::mvcc::TupleRetirementPublication>> {
        Some(tuple_publication::Command::open(self))
    }

    fn before_tuple_read(&self, key: &[u8]) -> VersionResult<()> {
        self.tuple_publication
            .observe_matching(|candidate| candidate == key)
    }

    fn before_tuple_scan(&self, prefix: &[u8]) -> VersionResult<()> {
        self.tuple_publication
            .observe_matching(|key| key.starts_with(prefix))
    }

    fn committed_retirements(&self) -> Option<std::ops::RangeInclusive<CommitSequence>> {
        self.tuple_publication.committed()
    }

    fn publish(
        &self,
        prepared: &PreparedRecordCommit,
        control: &StorageReadControl,
    ) -> VersionResult<CommitSequence> {
        control.check()?;
        let transaction = self.writer()?;
        // No identity or lease leaves this native writer. Recovery can reclaim the terminal managed receipt as soon as the complete publication becomes visible.
        let id = receipts::stage_allocation(self.history.identity, &transaction, true, |_| Ok(()))?;
        let (publication, _) = Self::prepare_commit(&transaction, id, prepared, control, None)?;
        transaction
            .commit()
            .map_err(|error| VersionError::AutonomousCommitIndeterminate(redb_error(error)))?;
        Ok(publication.receipt.sequence)
    }
}

impl VersionedPersistence for RedbRecordStore {
    fn autonomous_record_writer(&self) -> Option<&dyn AutonomousRecordWriter> {
        Some(self)
    }

    fn diskann_population_record_layout(
        &self,
    ) -> Option<&dyn uqa_storage::mvcc::DiskANNPopulationRecordLayout> {
        Some(&uqa_storage::key_value::KeyValueDiskANNPopulationRecords)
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
        identifiers::read(self, namespace, control)
    }

    fn allocate_identifiers(
        &self,
        namespace: &[u8],
        request: uqa_storage::mvcc::IdentifierRequest,
        control: &StorageReadControl,
    ) -> VersionResult<uqa_storage::mvcc::IdentifierAllocation> {
        identifiers::allocate(self, namespace, request, control)
    }

    fn database_id(&self) -> DatabaseId {
        self.history.identity
    }

    fn graph_record_layout(&self) -> Option<&dyn uqa_storage::mvcc::GraphRecordLayout> {
        Some(&uqa_storage::key_value::KeyValueGraphRecords)
    }

    fn allocate_transaction(
        &self,
        control: &StorageReadControl,
    ) -> VersionResult<StorageTransactionId> {
        receipts::allocate(self, false, control, |_| Ok(()))
    }

    fn allocate_managed_transaction(
        &self,
        control: &StorageReadControl,
    ) -> VersionResult<RetainedTransactionAllocation> {
        receipts::allocate_managed(self, control)
    }

    fn acknowledge_transaction(
        &self,
        acknowledgement: ReceiptAcknowledgement,
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        receipts::acknowledge(self, None, acknowledgement, control)
    }

    fn acknowledge_retained_transaction(
        &self,
        owner: &RetainedTransactionAllocation,
        acknowledgement: ReceiptAcknowledgement,
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        receipts::acknowledge(self, Some(owner), acknowledgement, control)
    }

    fn reclaim_transaction_receipts(&self, control: &StorageReadControl) -> VersionResult<u64> {
        receipts::reclaim(self, control)
    }

    fn snapshot(
        &self,
        control: &StorageReadControl,
    ) -> VersionResult<Arc<dyn CommittedRecordSnapshot>> {
        control.cancellation().check()?;
        let mut reclamation_epoch = 0;
        let mut catalog_sequence = CommitSequence::INITIAL;
        let lease = self.snapshots.capture(control, || {
            let (transaction, metadata) = self.history.begin_read()?;
            reclamation_epoch = tombstones::epoch(
                &transaction
                    .open_table(identifiers::TABLE)
                    .map_err(redb_error)?,
            )?;
            let raw = CommitSequence::from_u64(read_u64(&metadata, "sequence")?);
            catalog_sequence = codec::catalog_sequence(&metadata, raw)?;
            Ok(raw)
        })?;
        uqa_storage::mvcc::retain_record_snapshot(
            read::Snapshot {
                history: Arc::clone(&self.history),
                reclamation_epoch,
                catalog_sequence,
                lease,
            },
            control,
        )
    }

    fn reclaim_versions(&self, control: &StorageReadControl) -> VersionResult<u64> {
        self.snapshots.reclaim(control, |oldest| {
            self.metadata_snapshots.reclaim(control, |oldest_metadata| {
                reclamation::reclaim(
                    self,
                    oldest,
                    uqa_storage::mvcc::VersionReclamation::Database { oldest_metadata },
                    control,
                )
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
                reclamation::reclaim(
                    self,
                    oldest,
                    uqa_storage::mvcc::VersionReclamation::RecordPrefix(prefix),
                    control,
                )
            })
            .map(Some)
    }

    fn capture_backup_snapshot(
        &self,
        control: &StorageReadControl,
    ) -> VersionResult<Option<Arc<dyn uqa_storage::mvcc::CommittedBackupSnapshot>>> {
        backup_metadata::capture(self, control).map(Some)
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
            tombstones::reclaim(self, request, control)
        })
    }

    fn commit(
        &self,
        id: StorageTransactionId,
        prepared: &PreparedRecordCommit,
        control: &StorageReadControl,
    ) -> CommitResult {
        self.commit_with_catalog_revision(id, prepared, control)
            .map(|publication| publication.receipt)
    }

    fn commit_with_catalog_revision(
        &self,
        id: StorageTransactionId,
        prepared: &PreparedRecordCommit,
        control: &StorageReadControl,
    ) -> Result<RecordCommitPublication, CommitFailure> {
        control.cancellation().check().map_err(VersionError::from)?;
        self.check_identity(id)?;
        let transaction = self.writer()?;
        let (publication, changed) =
            Self::prepare_commit(&transaction, id, prepared, control, None)?;
        if !changed {
            return Ok(publication);
        }
        if let Err(error) = transaction.commit() {
            return Err(CommitFailure::Indeterminate {
                transaction: id,
                source: redb_error(error),
            });
        }
        Ok(publication)
    }

    fn commit_status(
        &self,
        id: StorageTransactionId,
        control: &StorageReadControl,
    ) -> VersionResult<CommitStatus> {
        control.cancellation().check()?;
        self.check_identity(id)?;
        let (transaction, _) = self.history.begin_read()?;
        status(
            &transaction.open_table(TRANSACTIONS).map_err(redb_error)?,
            id,
        )
    }

    fn abort(
        &self,
        id: StorageTransactionId,
        control: &StorageReadControl,
    ) -> VersionResult<CommitStatus> {
        control.cancellation().check()?;
        self.check_identity(id)?;
        let transaction = self.writer()?;
        codec::validate_metadata(
            &transaction.open_table(METADATA).map_err(redb_error)?,
            self.history.identity,
        )?;
        let outcome = {
            let mut receipts = transaction.open_table(TRANSACTIONS).map_err(redb_error)?;
            match status(&receipts, id)? {
                CommitStatus::Pending => {
                    let owner = codec::receipt_owner(&receipts, id)?;
                    receipts
                        .insert(id.allocation(), [1 | owner].as_slice())
                        .map_err(redb_error)?;
                    CommitStatus::Aborted
                }
                outcome => return Ok(outcome),
            }
        };
        control.cancellation().check()?;
        transaction.commit().map_err(redb_error)?;
        Ok(outcome)
    }
}

fn physical_writer(database: &Database) -> VersionResult<WriteTransaction> {
    let mut transaction = database.begin_write().map_err(redb_error)?;
    transaction
        .set_durability(Durability::Immediate)
        .map_err(redb_error)?;
    Ok(transaction)
}

fn initialize_record_metadata(
    metadata: &mut redb::Table<'_, &'static str, &'static [u8]>,
) -> VersionResult<DatabaseId> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes)
        .map_err(|error| redb_error(std::io::Error::other(error.to_string())))?;
    metadata
        .insert("database", bytes.as_slice())
        .map_err(redb_error)?;
    metadata
        .insert("format", RECORD_FORMAT.to_be_bytes().as_slice())
        .map_err(redb_error)?;
    metadata
        .insert(
            image_fingerprints::LEGACY_THROUGH,
            0_u64.to_be_bytes().as_slice(),
        )
        .map_err(redb_error)?;
    metadata
        .insert("allocated", 0_u64.to_be_bytes().as_slice())
        .map_err(redb_error)?;
    metadata
        .insert("sequence", 0_u64.to_be_bytes().as_slice())
        .map_err(redb_error)?;
    metadata
        .insert(
            "receipt_limit",
            DEFAULT_RECEIPT_RETENTION_LIMIT.to_be_bytes().as_slice(),
        )
        .map_err(redb_error)?;
    Ok(DatabaseId::from_bytes(bytes))
}

fn record_table_presence(transaction: &WriteTransaction) -> VersionResult<u16> {
    let names = [
        METADATA.name(),
        heads::LEGACY_HEADS.name(),
        VERSIONS.name(),
        TRANSACTIONS.name(),
        identifiers::TABLE.name(),
        backup_metadata::BIRTHS.name(),
        backup_metadata::HISTORY.name(),
        image_fingerprints::TABLE.name(),
        HEADS.name(),
        large_values::BODIES.name(),
        large_values::OWNERS.name(),
    ];
    let mut present = 0_u16;
    for table in transaction.list_tables().map_err(redb_error)? {
        if let Some(position) = names.iter().position(|name| *name == table.name()) {
            present |= 1 << position;
        }
    }
    if !matches!(present, 0 | 15 | 31 | 127 | 255 | 509 | 2045) {
        return Err(VersionError::InvalidEncoding("incomplete record table set"));
    }
    Ok(present)
}
