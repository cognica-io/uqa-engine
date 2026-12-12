//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Keep relation statistics in the scopes that own the corresponding writes.

use crate::{SessionContext, TableState, TransactionFrame};
use std::mem;
use uqa_execution::cumulative::relations::{HeapChange, RelationWrites, TupleCounts};
use uqa_execution::cumulative::{DatabaseStatistics, SessionStatistics};

impl uqa_execution::schema::indexes::registry::statistics::IndexStatisticsPublication
    for crate::Engine
{
    fn publish_index_changes(&self, writes: RelationWrites) {
        self.session
            .with_relation_writes(&self.statistics.cumulative, |active| active.release(writes));
    }
}

impl SessionContext {
    pub(crate) fn record_heap_change(
        &self,
        database: &DatabaseStatistics,
        table: &TableState,
        change: HeapChange,
    ) {
        self.record_relation_change(
            database,
            table.relation_oids().relation,
            table.object_id(),
            change,
        );
    }

    pub(crate) fn record_relation_change(
        &self,
        database: &DatabaseStatistics,
        oid: u32,
        identity: [u8; 16],
        change: HeapChange,
    ) {
        if !matches!(change, HeapChange::Create | HeapChange::Drop) && !self.track_counts() {
            return;
        }
        self.with_relation_writes(database, |writes| {
            writes.record(oid, identity, change);
        });
    }

    fn with_relation_writes(
        &self,
        database: &DatabaseStatistics,
        record: impl FnOnce(&mut RelationWrites),
    ) {
        let mut stack = self.transactions.lock();
        if let Some(frame) = stack.last_mut() {
            record(frame.active_relation_writes());
        } else {
            let mut writes = RelationWrites::default();
            record(&mut writes);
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
