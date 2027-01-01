//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Document operations over one committed/private native record boundary.

mod decoded;
pub(super) mod maximum;
mod read;
mod write;

use uqa_storage::{read_control::StorageReadControl, KeyValueBatch};

use super::{SQLiteDocumentStore, SQLiteError, SQLiteResult};
use crate::mvcc::native::{NativeRecordOwner, NativeSnapshot};

pub(super) struct NativeDocumentRead<'a> {
    snapshot: &'a NativeSnapshot,
    table: &'a str,
    owner: Option<NativeRecordOwner>,
    control: &'a StorageReadControl,
    /// The database's decoded columns, for scans that may serve or record them.
    columns: Option<&'a super::decoded_columns::DecodedColumns>,
}

impl<'a> NativeDocumentRead<'a> {
    fn new(snapshot: &'a NativeSnapshot, table: &'a str) -> SQLiteResult<Self> {
        Self::with_control(snapshot, table, &snapshot.control, None)
    }

    fn with_control(
        snapshot: &'a NativeSnapshot,
        table: &'a str,
        control: &'a StorageReadControl,
        columns: Option<&'a super::decoded_columns::DecodedColumns>,
    ) -> SQLiteResult<Self> {
        Ok(Self {
            snapshot,
            table,
            owner: snapshot.table_owner_controlled(table, control)?,
            control,
            columns,
        })
    }
}

/// Establish heap order only for this snapshot's full scan. Neither
/// uncommitted rows nor partial header walks can certify a generation.
pub(super) fn scan_ids_follow_tuple_order(read: &NativeDocumentRead<'_>) -> SQLiteResult<bool> {
    let Some(owner) = read.owner else {
        return Ok(true);
    };
    let Some(cache) = read.columns else {
        return Ok(false);
    };
    let ordered =
        read.snapshot
            .read_latest_documents(read.table, owner, read.control, &mut |latest| {
                if latest.has_private_documents() {
                    return Ok(false);
                }
                let generation = latest.generation();
                if cache.ordered(read.table, owner, generation) {
                    return Ok(true);
                }
                let mut order = uqa_storage::document_store::TupleOrder::default();
                let mut build = super::decoded_columns::ColumnBuilder::start(
                    cache,
                    read.table,
                    owner,
                    generation,
                    &[],
                );
                let complete = latest.visit_stored_headers(&mut |key, id, header| {
                    read.snapshot.control.check()?;
                    order.observe(id, header);
                    if let Some(builder) = build.as_mut() {
                        if !builder.push_ordered_id(cache, key) {
                            build = None;
                        }
                    }
                    Ok(order.is_ordered())
                })?;
                if complete {
                    if let Some(build) = build {
                        cache.finish(build);
                    }
                }
                Ok(complete)
            })?;
    Ok(ordered.unwrap_or(false))
}

impl SQLiteDocumentStore {
    pub(super) fn native_document_snapshot(
        &self,
    ) -> SQLiteResult<Option<std::sync::Arc<NativeSnapshot>>> {
        match &self.retained {
            Some(snapshot) => Ok(Some(std::sync::Arc::clone(snapshot))),
            None => self.conn.native_snapshot(),
        }
    }

    pub(super) fn read_native<R>(
        &self,
        operation: impl FnOnce(&NativeDocumentRead<'_>) -> SQLiteResult<R>,
    ) -> SQLiteResult<Option<R>> {
        self.read_native_with_control(None, operation)
    }

    pub(super) fn read_native_with_control<R>(
        &self,
        control: Option<&StorageReadControl>,
        operation: impl FnOnce(&NativeDocumentRead<'_>) -> SQLiteResult<R>,
    ) -> SQLiteResult<Option<R>> {
        self.native_document_snapshot()?
            .map(|snapshot| {
                operation(&NativeDocumentRead::with_control(
                    &snapshot,
                    &self.table,
                    control.unwrap_or(&snapshot.control),
                    Some(self.conn.decoded_columns()),
                )?)
            })
            .transpose()
    }

    pub(super) fn write_native<R>(
        &self,
        operation: impl FnOnce(&NativeDocumentRead<'_>, &mut dyn KeyValueBatch) -> SQLiteResult<R>,
    ) -> SQLiteResult<Option<R>> {
        if self.retained.is_some() {
            return Err(SQLiteError::StorageBackend(
                "a retained document snapshot is read-only".into(),
            ));
        }
        self.conn.with_native_write(|snapshot, batch| {
            operation(&NativeDocumentRead::new(snapshot, &self.table)?, batch)
        })
    }
}
