//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{StorageBackendResult, StorageReadControl, VersionError, VersionedKeyValueStore};
use crate::{
    document_store::identifiers::DocumentIdNamespace,
    mvcc::{
        receipts::with_receipt_capacity, BorrowedRecord, CommitSequence, CommittedRecordSnapshot,
        PreparedRecordCommit, PreparedTupleRetirement, RecordWrite, TupleMarkRecordLayout,
        TupleMarkWrite, TupleRetirementCommand, TupleVersionMark, TupleVersionMarks,
        TupleVersionRecord, VersionResult,
    },
    KeyValueStore, StorageBackendError,
};
use uqa_core::{memory::BudgetedVec, TupleLocation};

fn decode_record(
    layout: &dyn TupleMarkRecordLayout,
    key: &[u8],
    record: Option<BorrowedRecord<'_>>,
    control: &StorageReadControl,
) -> VersionResult<Option<TupleVersionRecord>> {
    record
        .and_then(|record| record.value)
        .map(|value| layout.decode_record(key, value, control))
        .transpose()
}

fn write_conflict(error: &StorageBackendError) -> bool {
    let StorageBackendError::Backend { source, .. } = error else {
        return false;
    };
    matches!(
        source.downcast_ref::<VersionError>(),
        Some(VersionError::WriteConflict { .. })
    )
}

impl TupleVersionMarks for VersionedKeyValueStore {
    fn begin_retirements(&self) -> Option<TupleRetirementCommand> {
        Some(TupleRetirementCommand {
            persistence: std::sync::Arc::clone(&self.persistence),
            publication: self
                .persistence
                .autonomous_record_writer()?
                .begin_retirements()?,
        })
    }

    fn committed_tuple_metadata(
        &self,
        database: crate::mvcc::DatabaseId,
    ) -> Option<std::ops::RangeInclusive<crate::mvcc::CommitSequence>> {
        if database != self.persistence.database_id() {
            return None;
        }
        let own = self.tuple_metadata_commits.lock().clone();
        let grouped = self
            .persistence
            .autonomous_record_writer()
            .and_then(super::super::AutonomousRecordWriter::committed_retirements);
        own.into_iter()
            .chain(grouped)
            .max_by_key(|range| *range.end())
    }

    fn read_mark(
        &self,
        table: DocumentIdNamespace,
        location: TupleLocation,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<TupleVersionMark>> {
        Ok(self
            .read_record(table, location, control)?
            .and_then(TupleVersionRecord::mark))
    }

    fn read_record(
        &self,
        table: DocumentIdNamespace,
        location: TupleLocation,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<TupleVersionRecord>> {
        let layout = self.persistence.tuple_mark_record_layout();
        let key = layout
            .key(table, location, control)
            .map_err(VersionError::into_storage_error)?;
        self.before_tuple_read(&key)?;
        let mut mark = None;
        self.persistence
            .snapshot(control)
            .and_then(|snapshot| {
                snapshot.visit_value(&key, control, &mut |record| {
                    mark = decode_record(layout, &key, record, control)?;
                    Ok(())
                })
            })
            .map_err(VersionError::into_storage_error)?;
        Ok(mark)
    }

    fn compare_exchange_mark(
        &self,
        table: DocumentIdNamespace,
        location: TupleLocation,
        expected: Option<TupleVersionMark>,
        replacement: TupleVersionMark,
        control: &StorageReadControl,
    ) -> StorageBackendResult<bool> {
        self.publish_mark(
            table,
            location,
            TupleMarkWrite::unbound(expected, replacement),
            None,
            control,
        )
    }

    fn prepare_retirement(
        &self,
        command: &TupleRetirementCommand,
        table: DocumentIdNamespace,
        location: TupleLocation,
        expected: Option<TupleVersionMark>,
        replacement: TupleVersionMark,
        control: &StorageReadControl,
    ) -> StorageBackendResult<bool> {
        self.publish_mark(
            table,
            location,
            TupleMarkWrite::unbound(expected, replacement),
            Some(command),
            control,
        )
    }

    fn publish_mark(
        &self,
        table: DocumentIdNamespace,
        location: TupleLocation,
        write: TupleMarkWrite,
        command: Option<&TupleRetirementCommand>,
        control: &StorageReadControl,
    ) -> StorageBackendResult<bool> {
        let publish = || self.compare_tuple_mark(command, table, location, write, control);
        match command {
            Some(command) => command.prepare_header(&self.persistence, publish),
            None => publish(),
        }
    }
}

impl VersionedKeyValueStore {
    fn before_tuple_read(&self, key: &[u8]) -> StorageBackendResult<()> {
        if let Some(writer) = self.persistence.autonomous_record_writer() {
            writer
                .before_tuple_read(key)
                .map_err(VersionError::into_storage_error)?;
        }
        Ok(())
    }

    fn compare_tuple_mark(
        &self,
        command: Option<&TupleRetirementCommand>,
        table: DocumentIdNamespace,
        location: TupleLocation,
        write: TupleMarkWrite,
        control: &StorageReadControl,
    ) -> StorageBackendResult<bool> {
        let _admission = self.admit_autonomous_write()?;
        self.write_cancellation.check()?;
        let layout = self.persistence.tuple_mark_record_layout();
        let key = layout
            .key(table, location, control)
            .map_err(VersionError::into_storage_error)?;
        self.before_tuple_read(&key)?;
        let result = self.publish_tuple_metadata(&key, control, command, |record| {
            let previous = decode_record(layout, &key, record, control)?;
            let Some(replacement) = write.apply(previous)? else {
                return Ok((false, None));
            };
            let value = (previous != Some(replacement))
                .then(|| layout.encode_record(table, location, replacement, control))
                .transpose()?;
            Ok((true, value))
        });
        match result {
            Err(error) if write_conflict(&error) => Ok(false),
            other => other,
        }
    }
}

impl VersionedKeyValueStore {
    /// The invoking session holds autonomous-write admission. Evaluate against committed rows only, including a tombstone's revision, and certify the sequence returned by this publication.
    pub(super) fn publish_tuple_metadata<T>(
        &self,
        key: &[u8],
        control: &StorageReadControl,
        command: Option<&TupleRetirementCommand>,
        evaluate: impl Fn(Option<BorrowedRecord<'_>>) -> VersionResult<(T, Option<BudgetedVec<u8>>)>,
    ) -> StorageBackendResult<T> {
        let observe = |snapshot: &dyn CommittedRecordSnapshot| {
            let mut observed = None;
            snapshot.visit_value(key, control, &mut |record| {
                let (result, value) = evaluate(record)?;
                observed = Some((result, value, record.and_then(|row| row.revision)));
                Ok(())
            })?;
            observed.ok_or(VersionError::InvalidEncoding("missing record observation"))
        };
        let (result, sequence) = if let Some(writer) = self.persistence.autonomous_record_writer() {
            let snapshot = self
                .persistence
                .snapshot(control)
                .map_err(VersionError::into_storage_error)?;
            let (result, value, expected) =
                observe(&*snapshot).map_err(VersionError::into_storage_error)?;
            let Some(value) = value else {
                return Ok(result);
            };
            let write = RecordWrite {
                key,
                expected,
                value: Some(&value),
            };
            let prepared = PreparedRecordCommit::new_at_snapshot(&[write], &*snapshot, control)
                .map_err(VersionError::into_storage_error)?;
            if let Some(command) = command {
                let retirement = PreparedTupleRetirement {
                    database: self.persistence.database_id(),
                    commit: std::sync::Arc::new(prepared),
                };
                with_receipt_capacity(&*self.persistence, control, || {
                    command.publication.prepare(&retirement, control)
                })
                .map_err(VersionError::into_storage_error)?;
                return Ok(result);
            }
            let sequence = with_receipt_capacity(&*self.persistence, control, || {
                writer.publish(&prepared, control)
            })
            .map_err(VersionError::into_storage_error)?;
            (result, Some(sequence))
        } else {
            let writer = self.new_controlled_session(control);
            match writer.write_with_receipt(|transaction| {
                let (result, value, _) = observe(&*transaction.committed_snapshot())?;
                if let Some(value) = value {
                    transaction.replace(key, Some(&value), control)?;
                }
                Ok(result)
            }) {
                Ok((result, receipt)) => (result, receipt.map(|receipt| receipt.sequence)),
                Err(error) => {
                    if write_conflict(&error) {
                        writer.rollback_transaction()?;
                    }
                    return Err(error);
                }
            }
        };
        if let Some(sequence) = sequence {
            self.record_tuple_metadata_sequence(sequence);
        }
        Ok(result)
    }

    fn record_tuple_metadata_sequence(&self, sequence: CommitSequence) {
        let mut commits = self.tuple_metadata_commits.lock();
        let first = commits
            .as_ref()
            .filter(|range| range.end().successor().ok() == Some(sequence))
            .map_or(sequence, |range| *range.start());
        *commits = Some(first..=sequence);
    }
}
