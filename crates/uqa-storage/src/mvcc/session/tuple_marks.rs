//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{StorageBackendResult, StorageReadControl, VersionError, VersionedKeyValueStore};
use crate::{
    document_store::identifiers::DocumentIdNamespace,
    mvcc::{
        BorrowedRecord, TupleMarkRecordLayout, TupleVersionMark, TupleVersionMarks, VersionResult,
    },
    KeyValueStore, StorageBackendError,
};
use uqa_core::TupleLocation;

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
        let writer = self.new_controlled_session(control);
        let result = writer.with_versioned_record_mutation(|_, view, batch| {
            let mut previous = None;
            view.visit_value(&key, control, &mut |record| {
                previous = decode_mark(layout, &key, record, control)?;
                Ok(())
            })
            .map_err(VersionError::into_storage_error)?;
            if previous != expected {
                return Ok(false);
            }
            if previous != Some(replacement) {
                let value = layout
                    .encode(table, location, replacement, control)
                    .map_err(VersionError::into_storage_error)?;
                batch.put(&key, &value)?;
            }
            Ok(true)
        });
        match result {
            Ok(true) if expected != Some(replacement) => {
                self.record_tuple_metadata_commit(&writer);
                Ok(true)
            }
            Err(StorageBackendError::Backend { source, .. })
                if matches!(
                    source.downcast_ref::<VersionError>(),
                    Some(VersionError::WriteConflict { .. })
                ) =>
            {
                writer.rollback_transaction()?;
                Ok(false)
            }
            other => other,
        }
    }
}

impl VersionedKeyValueStore {
    /// The invoking session holds autonomous-write admission. The independent writer's own receipt proves the exact revision even if another session has already committed.
    pub(super) fn record_tuple_metadata_commit(&self, writer: &Self) {
        if let Some(receipt) = writer.completed_commit() {
            let mut commits = self.tuple_metadata_commits.lock();
            let first = commits
                .as_ref()
                .filter(|range| range.end().successor().ok() == Some(receipt.sequence))
                .map_or(receipt.sequence, |range| *range.start());
            *commits = Some(first..=receipt.sequence);
        }
    }
}
