//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Ordered reads of a complete `SQLite` index on a single native snapshot.

use super::{native, probe, DocId, Result, SQLiteBTreeIndexStore, SQLiteValueIndexKey, Value};
use crate::mvcc::native::{NativeRecordOwner, NativeSnapshot};
use std::{ops::Bound, sync::Arc};
use uqa_storage::{
    btree_index::{
        retained::{OrderedRows, RetainedValueIndex},
        OrderedIndexCursor,
    },
    StorageBackendResult, ValueIndexKey,
};

struct OrderedRange {
    snapshot: Arc<NativeSnapshot>,
    table: String,
    owner: NativeRecordOwner,
    field: ValueIndexKey,
    low: Bound<Value>,
    high: Bound<Value>,
    descending: bool,
    probe: probe::IndexProbe,
    position: Option<probe::Position>,
    delivered: usize,
    historical: Option<OrderedRows>,
}

impl SQLiteBTreeIndexStore {
    pub(crate) fn ordered_range(
        &self,
        table: &str,
        field: &ValueIndexKey,
        low: Bound<&Value>,
        high: Bound<&Value>,
        descending: bool,
    ) -> Result<Option<Box<dyn OrderedIndexCursor>>> {
        let Some(snapshot) = self.conn.native_snapshot()? else {
            return Ok(None);
        };
        // Private index replacements need the merged snapshot, which the value cache already supplies.
        if snapshot.view.private_revision().is_some() {
            return Ok(None);
        }
        let Some(owner) = native::index_owner(&snapshot, table, field)? else {
            return Ok(None);
        };
        let control = &snapshot.control;
        let Some(probe) = probe::IndexProbe::range(low, high, control)? else {
            return Ok(None);
        };
        let supported =
            snapshot.read_table_projection(table, owner, control, &mut |connection, name| {
                probe::ordered_domain(
                    connection,
                    name,
                    SQLiteValueIndexKey(field).as_value_ref(),
                    control,
                )
                .map(Some)
            })?;
        if supported != Some(true) {
            return Ok(None);
        }
        Ok(Some(Box::new(OrderedRange {
            snapshot,
            table: table.to_owned(),
            owner,
            field: field.clone(),
            low: low.cloned(),
            high: high.cloned(),
            descending,
            probe,
            position: None,
            delivered: 0,
            historical: None,
        })))
    }
}

impl OrderedRange {
    // A concurrent publication can retire the lookup projection between pulls. Resume at the same rank in the original snapshot's evaluated keys, never in a newer revision.
    fn history(&self) -> StorageBackendResult<OrderedRows> {
        let control = &self.snapshot.control;
        let mut index = RetainedValueIndex::new(control.memory().limit());
        let present = native::visit_entries(
            &self.snapshot,
            &self.table,
            &self.field,
            &mut |id, value| {
                index.replace(id, Some(&value), control)?;
                Ok(())
            },
        )?;
        let mut rows = index.ordered_range(
            self.low.as_ref(),
            self.high.as_ref(),
            self.descending,
            control,
        )?;
        if !present || self.delivered > rows.remaining() {
            return Err(uqa_storage::StorageBackendError::Other(
                "ordered index missing from retained snapshot".into(),
            ));
        }
        for id in rows.by_ref().take(self.delivered) {
            id?;
        }
        Ok(rows)
    }
}

impl OrderedIndexCursor for OrderedRange {
    fn next_ids(&mut self, demand: usize) -> StorageBackendResult<Vec<DocId>> {
        if demand == 0 {
            return Ok(Vec::new());
        }
        if let Some(rows) = &mut self.historical {
            return rows.next_ids(demand);
        }
        if self.delivered > 0 && self.position.is_none() {
            return Ok(Vec::new());
        }
        let control = &self.snapshot.control;
        let batch = self.snapshot.read_table_projection(
            &self.table,
            self.owner,
            control,
            &mut |connection, name| {
                self.probe
                    .page(
                        connection,
                        name,
                        SQLiteValueIndexKey(&self.field).as_value_ref(),
                        control,
                        probe::Page {
                            descending: self.descending,
                            position: &mut self.position,
                            demand,
                        },
                    )
                    .map(Some)
            },
        )?;
        if let Some(batch) = batch {
            self.delivered += batch.len();
            return Ok(batch);
        }
        let rows = self.history()?;
        self.historical.insert(rows).next_ids(demand)
    }
}
