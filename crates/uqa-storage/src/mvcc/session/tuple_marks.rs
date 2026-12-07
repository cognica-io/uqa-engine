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
        PreparedRecordCommit, RecordWrite, TupleMarkRecordLayout, TupleVersionMark,
        TupleVersionMarks, VersionResult,
    },
    KeyValueStore, StorageBackendError,
};
use uqa_core::{memory::BudgetedVec, TupleLocation};

fn decode_mark(
    layout: &dyn TupleMarkRecordLayout,
    key: &[u8],
    record: Option<BorrowedRecord<'_>>,
    control: &StorageReadControl,
) -> VersionResult<Option<TupleVersionMark>> {
    record
        .and_then(|record| record.value)
        .map(|value| layout.decode(key, value, control))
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
    fn committed_tuple_metadata(
        &self,
        database: crate::mvcc::DatabaseId,
    ) -> Option<std::ops::RangeInclusive<crate::mvcc::CommitSequence>> {
        if database != self.persistence.database_id() {
            return None;
        }
        self.tuple_metadata_commits.lock().clone()
    }

    fn read_mark(
        &self,
        table: DocumentIdNamespace,
        location: TupleLocation,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<TupleVersionMark>> {
        let layout = self.persistence.tuple_mark_record_layout();
        let key = layout
            .key(table, location, control)
            .map_err(VersionError::into_storage_error)?;
        let mut mark = None;
        self.persistence
            .snapshot(control)
            .and_then(|snapshot| {
                snapshot.visit_value(&key, control, &mut |record| {
                    mark = decode_mark(layout, &key, record, control)?;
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
        let _admission = self.admit_autonomous_write()?;
        self.write_cancellation.check()?;
        let layout = self.persistence.tuple_mark_record_layout();
        let key = layout
            .key(table, location, control)
            .map_err(VersionError::into_storage_error)?;
        let result = self.publish_tuple_metadata(&key, control, |record| {
            let previous = decode_mark(layout, &key, record, control)?;
            if previous != expected {
                return Ok((false, None));
            }
            let value = (previous != Some(replacement))
                .then(|| layout.encode(table, location, replacement, control))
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
