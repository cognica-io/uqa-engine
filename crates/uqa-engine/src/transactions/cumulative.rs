//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Keep heap statistics in the transaction scopes that own the corresponding writes.

use crate::{SessionContext, TableState, TransactionFrame};
use std::mem;
use uqa_execution::cumulative::relations::{HeapChange, RelationWrites, TupleCounts};
use uqa_execution::cumulative::{DatabaseStatistics, SessionStatistics};

impl SessionContext {
    pub(crate) fn record_heap_change(
        &self,
        database: &DatabaseStatistics,
        table: &TableState,
        change: HeapChange,
    ) {
        if !matches!(change, HeapChange::Create | HeapChange::Drop) && !self.track_counts() {
            return;
        }
        let oid = table.relation_oids().relation;
        let mut stack = self.transactions.lock();
        if let Some(frame) = stack.last_mut() {
            frame
                .active_relation_writes()
                .record(oid, table.object_id(), change);
        } else {
            let mut writes = RelationWrites::default();
            writes.record(oid, table.object_id(), change);
            writes.commit(&self.cumulative, database);
        }
    }

    pub(crate) fn active_tuples(&self, oid: u32) -> TupleCounts {
        let mut counts = TupleCounts::default();
        for frame in self.transactions.lock().iter() {
            counts += frame.relation_writes.current(oid);
            for savepoint in &frame.savepoints {
                counts += savepoint.relation_writes.current(oid);
            }
        }
        counts
    }
}

impl TransactionFrame {
    pub(super) fn active_relation_writes(&mut self) -> &mut RelationWrites {
        self.savepoints
            .last_mut()
            .map_or(&mut self.relation_writes, |point| {
                &mut point.relation_writes
            })
    }

    /// A truncation in an inner savepoint replaces its parent's counts only on release.
    pub(super) fn release_relation_writes(&mut self, first: usize) {
        for index in (first..self.savepoints.len()).rev() {
            let child = mem::take(&mut self.savepoints[index].relation_writes);
            let parent = self.savepoints[..index]
                .last_mut()
                .map_or(&mut self.relation_writes, |point| {
                    &mut point.relation_writes
                });
            parent.release(child);
        }
    }

    pub(super) fn abort_savepoint_writes(
        &mut self,
        first: usize,
        session: &SessionStatistics,
        database: &DatabaseStatistics,
    ) {
        for point in &mut self.savepoints[first..] {
            mem::take(&mut point.relation_writes).abort(session, database);
        }
    }

    pub(super) fn abort_relation_writes(
        &mut self,
        session: &SessionStatistics,
        database: &DatabaseStatistics,
    ) {
        self.abort_savepoint_writes(0, session, database);
        mem::take(&mut self.relation_writes).abort(session, database);
    }
}
