//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Table statistics follow the heap operation even if the transaction later aborts.
//! The owning transaction frame retains changes to the population until its outcome is known.

use super::{DatabaseStatistics, ObjectEntry, SessionStatistics, StatisticsFetch, StatisticsView};
use crate::mutation::staging::UpdatePlacement;
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TupleCounts {
    pub inserted: i64,
    pub updated: i64,
    pub deleted: i64,
    pub heap_only: i64,
    pub new_page: i64,
}

impl std::ops::AddAssign for TupleCounts {
    fn add_assign(&mut self, rhs: Self) {
        self.inserted += rhs.inserted;
        self.updated += rhs.updated;
        self.deleted += rhs.deleted;
        self.heap_only += rhs.heap_only;
        self.new_page += rhs.new_page;
    }
}

/// A tuple installed at a new identity in the same heap is still an update.
/// A partition move deletes from the source heap and inserts into the other.
#[derive(Clone, Copy, Debug)]
pub enum HeapChange {
    Create,
    Drop,
    Insert,
    Update(UpdatePlacement),
    Delete,
    Truncate,
}

#[derive(Debug, Default)]
struct TableWrites {
    created: bool,
    dropped: bool,
    current: TupleCounts,
    before_truncate: Option<TupleCounts>,
}

impl TableWrites {
    fn retire_heap(&mut self, dropping: bool) {
        // PostgreSQL retains physical update counts even across TRUNCATE and its rollback.
        // Only transactional row counts belong to the pre-truncation heap.
        let previous = TupleCounts {
            inserted: std::mem::take(&mut self.current.inserted),
            updated: std::mem::take(&mut self.current.updated),
            deleted: std::mem::take(&mut self.current.deleted),
            ..TupleCounts::default()
        };
        if dropping || self.before_truncate.is_none() {
            self.before_truncate = Some(previous);
        }
    }

    fn aborted(self) -> TupleCounts {
        if let Some(previous) = self.before_truncate {
            TupleCounts {
                heap_only: self.current.heap_only,
                new_page: self.current.new_page,
                ..previous
            }
        } else {
            self.current
        }
    }

    fn release(&mut self, child: Self) {
        self.created |= child.created;
        self.dropped |= child.dropped;
        if child.before_truncate.is_some() {
            self.retire_heap(false);
        }
        self.current += child.current;
    }
}

/// Each transaction frame and named savepoint owns one set of writes.
/// An abort reports attempted work but never changes the committed live population.
#[derive(Debug, Default)]
pub struct RelationWrites {
    tables: HashMap<u32, ObjectEntry<TableWrites>>,
}

impl uqa_core::memory::ObserveAllocations for RelationWrites {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut uqa_core::memory::AllocationObserver<'a, '_>,
    ) -> Result<(), uqa_core::ValueRetentionError> {
        observer
            .buffer::<(u32, ObjectEntry<TableWrites>)>(self.tables.len(), self.tables.capacity())
    }
}

impl RelationWrites {
    pub fn record(&mut self, oid: u32, identity: [u8; 16], change: HeapChange) {
        let table = ObjectEntry::slot(&mut self.tables, oid, identity);
        match change {
            HeapChange::Create => table.created = true,
            HeapChange::Drop => {
                table.dropped = true;
                table.retire_heap(true);
            }
            HeapChange::Insert => table.current.inserted += 1,
            HeapChange::Update(placement) => {
                table.current.updated += 1;
                match placement {
                    UpdatePlacement::HeapOnly => table.current.heap_only += 1,
                    UpdatePlacement::NewPage => table.current.new_page += 1,
                    UpdatePlacement::Indexed => {}
                }
            }
            HeapChange::Delete => table.current.deleted += 1,
            HeapChange::Truncate => table.retire_heap(false),
        }
    }

    pub fn current(&self, oid: u32) -> TupleCounts {
        self.tables
            .get(&oid)
            .map(|table| table.usage.current)
            .unwrap_or_default()
    }

    pub fn release(&mut self, child: Self) {
        for (oid, table) in child.tables {
            match self.tables.entry(oid) {
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(table);
                }
                std::collections::hash_map::Entry::Occupied(mut entry) => {
                    entry.get_mut().usage.release(table.usage);
                }
            }
        }
    }

    pub fn commit(self, session: &SessionStatistics, database: &DatabaseStatistics) {
        self.finish(session, database, true);
    }

    pub fn abort(self, session: &SessionStatistics, database: &DatabaseStatistics) {
        self.finish(session, database, false);
    }

    fn finish(self, session: &SessionStatistics, database: &DatabaseStatistics, committed: bool) {
        if self.tables.is_empty() {
            return;
        }
        let mut pending = session.pending.lock();
        let mut shared = database.relations.lock();
        for (
            oid,
            ObjectEntry {
                identity,
                usage: table,
            },
        ) in self.tables
        {
            let retire = if committed {
                table.dropped
            } else {
                table.created
            };
            if retire {
                pending.relations.remove(&oid);
                if shared
                    .get(&oid)
                    .is_some_and(|entry| entry.identity == identity)
                {
                    shared.remove(&oid);
                }
                continue;
            }
            ObjectEntry::slot(&mut shared, oid, identity);
            let delta = ObjectEntry::slot(&mut pending.relations, oid, identity);
            if committed {
                let rows = table.current;
                delta.tuples += rows;
                delta.truncated = table.before_truncate.is_some();
                if delta.truncated {
                    delta.live = 0;
                    delta.dead = 0;
                }
                delta.live += rows.inserted - rows.deleted;
                delta.dead += rows.updated + rows.deleted;
                delta.modified += rows.inserted + rows.updated + rows.deleted;
            } else {
                let rows = table.aborted();
                delta.tuples += rows;
                delta.dead += rows.inserted + rows.updated;
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct RelationDelta {
    pub(super) access: super::access::AccessCounts,
    pub(super) blocks: super::blocks::BlockCounts,
    tuples: TupleCounts,
    truncated: bool,
    live: i64,
    dead: i64,
    modified: i64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RelationUsage {
    pub access: super::access::AccessCounts,
    pub blocks: super::blocks::BlockCounts,
    pub last_scan: Option<i64>,
    pub tuples: TupleCounts,
    pub live: i64,
    pub dead: i64,
    pub modified: i64,
    pub inserted_since_vacuum: i64,
    pub analyze: MaintenanceUsage,
    pub autoanalyze: MaintenanceUsage,
    pub vacuum: MaintenanceUsage,
    pub autovacuum: MaintenanceUsage,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct MaintenanceUsage {
    pub count: i64,
    pub last: Option<i64>,
    pub elapsed_ms: i64,
}

impl MaintenanceUsage {
    fn record(&mut self, now: i64, elapsed: std::time::Duration) {
        // PostgreSQL's TimestampDifferenceMilliseconds rounds each report at
        // microsecond resolution and caps the interval before accumulation.
        let micros_per_ms = std::time::Duration::from_millis(1).as_micros();
        let rounded = elapsed.as_micros().div_ceil(micros_per_ms);
        self.elapsed_ms += i64::from(i32::try_from(rounded).unwrap_or(i32::MAX));
        self.count += 1;
        self.last = Some(now);
    }
}

#[derive(Clone, Copy, Debug)]
pub enum MaintenanceAction {
    Analyze { all_columns: bool },
    AutomaticAnalyze,
    Vacuum,
    AutomaticVacuum,
}

/// Completed heap maintenance publishes directly to the shared counters.
/// Changes owned by this transaction will reach the same population at commit.
#[derive(Clone, Copy, Debug)]
pub struct MaintenanceReport {
    started: std::time::Instant,
    action: MaintenanceAction,
    live: i64,
    dead: i64,
}

impl MaintenanceReport {
    pub fn new(
        started: std::time::Instant,
        action: MaintenanceAction,
        live: u64,
        dead: u64,
    ) -> uqa_storage::StorageBackendResult<Self> {
        let count = |value| {
            i64::try_from(value).map_err(|error| {
                uqa_storage::StorageBackendError::backend("heap statistics population", error)
            })
        };
        Ok(Self {
            started,
            action,
            live: count(live)?,
            dead: count(dead)?,
        })
    }
}

impl SessionStatistics {
    pub fn report_maintenance(
        &self,
        database: &DatabaseStatistics,
        oid: u32,
        identity: [u8; 16],
        report: MaintenanceReport,
        active: TupleCounts,
    ) {
        let now = uqa_core::clock_timestamp_micros();
        let elapsed = report.started.elapsed();
        let pending_dead = self
            .pending
            .lock()
            .relations
            .get(&oid)
            .filter(|entry| entry.identity == identity)
            .map_or(0, |entry| entry.usage.dead);
        let mut entries = database.relations.lock();
        let counters = ObjectEntry::slot(&mut entries, oid, identity);
        let operation = match report.action {
            MaintenanceAction::Analyze { .. } | MaintenanceAction::AutomaticAnalyze => {
                counters.live = (report.live - (active.inserted - active.deleted)).max(0);
                counters.dead =
                    (report.dead - active.updated - active.deleted - pending_dead).max(0);
                if !matches!(
                    report.action,
                    MaintenanceAction::Analyze { all_columns: false }
                ) {
                    counters.modified = 0;
                }
                if matches!(report.action, MaintenanceAction::AutomaticAnalyze) {
                    &mut counters.autoanalyze
                } else {
                    &mut counters.analyze
                }
            }
            MaintenanceAction::Vacuum | MaintenanceAction::AutomaticVacuum => {
                counters.live = report.live;
                counters.dead = report.dead;
                counters.inserted_since_vacuum = 0;
                if matches!(report.action, MaintenanceAction::AutomaticVacuum) {
                    &mut counters.autovacuum
                } else {
                    &mut counters.vacuum
                }
            }
        };
        operation.record(now, elapsed);
    }
}

impl RelationUsage {
    pub(super) fn publish(&mut self, delta: RelationDelta, at: Option<i64>) {
        self.access += delta.access;
        self.blocks += delta.blocks;
        if delta.access.scans != 0 {
            self.last_scan = self.last_scan.max(at);
        }
        self.tuples += delta.tuples;
        if delta.truncated {
            self.live = 0;
            self.dead = 0;
            self.inserted_since_vacuum = 0;
        }
        self.live = (self.live + delta.live).max(0);
        self.dead = (self.dead + delta.dead).max(0);
        self.modified += delta.modified;
        self.inserted_since_vacuum += delta.tuples.inserted;
    }
}

impl StatisticsView<'_> {
    pub(crate) fn pending_tuples(self, oid: u32, active: TupleCounts) -> TupleCounts {
        let mut result = active;
        if let Some(delta) = self.session.pending.lock().relations.get(&oid) {
            result += delta.usage.tuples;
        }
        result
    }

    pub(crate) fn reset_relation(self, oid: u32) {
        if let Some(entry) = self.database.relations.lock().get_mut(&oid) {
            entry.usage = RelationUsage::default();
        }
    }

    pub(crate) fn relation(self, oid: u32) -> RelationUsage {
        let current = || {
            self.database
                .relations
                .lock()
                .get(&oid)
                .map(|entry| entry.usage)
                .unwrap_or_default()
        };
        match self.fetch {
            StatisticsFetch::None => current(),
            StatisticsFetch::Cache => *self
                .session
                .reads
                .lock()
                .relations
                .entry(oid)
                .or_insert_with(current),
            StatisticsFetch::Snapshot => self
                .snapshot()
                .relations
                .get(&oid)
                .copied()
                .unwrap_or_default(),
        }
    }
}

#[cfg(test)]
mod tests;
