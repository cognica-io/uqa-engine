//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Cumulative activity belongs to the database, pending reports and statistics reads to the backend.
//! Completed calls survive transaction rollback. Only published counters participate in a statistics snapshot.

pub mod access;
pub mod blocks;
pub mod database;
pub mod relations;
pub mod replication_slots;
pub(crate) mod server;
pub mod subscriptions;
use parking_lot::Mutex;
use relations::{RelationDelta, RelationUsage};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use uqa_sql::semantics::parameters::statistics::{FunctionTracking, StatisticsFetch};

/// The reporting interval in `PostgreSQL`'s `pgstat.c` (`PGSTAT_MIN_INTERVAL`).
const REPORT_INTERVAL: Duration = Duration::from_secs(1);

type FunctionID = [u8; 16];

/// SQL accessors use OIDs. Late reports also have to match the object that owned the OID.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
struct ObjectEntry<T> {
    identity: [u8; 16],
    usage: T,
}

impl<T: Default> ObjectEntry<T> {
    fn new(identity: [u8; 16]) -> Self {
        Self {
            identity,
            usage: T::default(),
        }
    }

    fn slot<K: Eq + std::hash::Hash>(
        entries: &mut HashMap<K, Self>,
        oid: K,
        identity: [u8; 16],
    ) -> &mut T {
        let entry = entries.entry(oid).or_insert_with(|| Self::new(identity));
        if entry.identity != identity {
            *entry = Self::new(identity);
        }
        &mut entry.usage
    }
}

type FunctionEntry = ObjectEntry<FunctionUsage>;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct FunctionUsage {
    pub calls: i64,
    pub total: Duration,
    pub own: Duration,
}

#[derive(Default)]
pub struct DatabaseStatistics {
    server: Mutex<server::Server>,
    subscriptions: Mutex<subscriptions::Registry>,
    slots: Mutex<HashMap<uqa_core::LogSequenceNumber, replication_slots::Counts>>,
    checkpoints: uqa_storage::checkpoints::CheckpointStatistics,
    usage: Mutex<database::DatabaseUsage>,
    functions: Mutex<HashMap<i64, FunctionEntry>>,
    relations: Mutex<HashMap<u32, ObjectEntry<RelationUsage>>>,
}

/// Retains only the selected incarnation and the requesting session's publication queue.
#[derive(Clone)]
pub struct RelationObservation {
    pending: std::sync::Arc<Mutex<Pending>>,
    oid: u32,
    identity: [u8; 16],
}

impl SessionStatistics {
    pub fn observe_relation(
        &self,
        database: &DatabaseStatistics,
        owner: uqa_core::catalog_identity::CatalogObjectIdentity,
    ) -> Result<RelationObservation, uqa_sql::SQLError> {
        let oid = access::relation_oid(owner)?;
        ObjectEntry::slot(&mut database.relations.lock(), oid, owner.object_id);
        Ok(RelationObservation {
            pending: self.pending.clone(),
            oid,
            identity: owner.object_id,
        })
    }
}

impl RelationObservation {
    fn report(&self, visit: impl FnOnce(&mut RelationDelta)) {
        visit(ObjectEntry::slot(
            &mut self.pending.lock().relations,
            self.oid,
            self.identity,
        ));
    }
}

#[derive(Default)]
struct Pending {
    backend: Option<server::BackendID>,
    wal: uqa_core::io_usage::WALUsage,
    database: database::PendingDatabase,
    functions: HashMap<i64, FunctionEntry>,
    relations: HashMap<u32, ObjectEntry<RelationDelta>>,
    changed: HashSet<FunctionID>,
    changed_subscriptions: HashSet<u32>,
    charged: Duration,
    // Catalog relation scans and the first lookup of a backend routine
    // contribute activity even though the catalog has no stored heap here.
    backend_routines: HashSet<i64>,
    catalog_activity: bool,
    force_report: bool,
    last_report: Option<Instant>,
    // The latest transaction stop applies to all scans awaiting publication.
    // Starting a new scan opens the interval again until its transaction ends.
    last_stop: Option<i64>,
}

#[derive(Default)]
struct StatisticsReads {
    server: server::ReadCache,
    pending_change: Option<(std::sync::Weak<crate::row_locks::RowLockManager>, u64)>,
    database: Option<database::DatabaseUsage>,
    functions: HashMap<i64, Option<FunctionUsage>>,
    relations: HashMap<u32, RelationUsage>,
    subscriptions: HashMap<u32, subscriptions::Counts>,
    slots: HashMap<uqa_core::LogSequenceNumber, replication_slots::Counts>,
    captured: Option<i64>,
}

#[derive(Default)]
pub struct SessionStatistics {
    pending: std::sync::Arc<Mutex<Pending>>,
    reads: Mutex<StatisticsReads>,
}

#[derive(Clone, Copy)]
pub struct StatisticsView<'a> {
    checkpoints: &'a uqa_storage::checkpoints::CheckpointStatistics,
    database: &'a DatabaseStatistics,
    session: &'a SessionStatistics,
    fetch: StatisticsFetch,
}

impl SessionStatistics {
    pub fn view<'a>(
        &'a self,
        database: &'a DatabaseStatistics,
        fetch: StatisticsFetch,
    ) -> StatisticsView<'a> {
        StatisticsView {
            checkpoints: &database.checkpoints,
            database,
            session: self,
            fetch,
        }
    }

    /// A change of fetch mode invalidates the two snapshots together at the
    /// next cumulative read. Reading activity alone does not consume it.
    pub fn change_fetch_mode(
        &self,
        locks: &std::sync::Arc<crate::row_locks::RowLockManager>,
        observer: u64,
    ) {
        self.reads.lock().pending_change = Some((std::sync::Arc::downgrade(locks), observer));
    }

    pub fn clear_snapshot(&self) {
        *self.reads.lock() = StatisticsReads::default();
    }

    /// Called by the same catalog publication that invalidates bound routine plans.
    pub fn routine_changed(&self, identity: FunctionID) {
        self.pending.lock().changed.insert(identity);
    }

    /// Compare only identities affected by routine or subscription DDL against the final transaction image.
    /// This handles savepoint undo, rolled-back CREATE and committed DROP with one rule.
    pub fn finish_transaction<
        R: std::ops::Deref<Target = uqa_sql::routines::registry::RoutineRegistry>,
    >(
        &self,
        database: &DatabaseStatistics,
        outcome: database::TransactionOutcome,
        routines: impl FnOnce() -> R,
        subscriptions: impl FnOnce() -> uqa_sql::catalog::subscriptions::Subscriptions,
    ) {
        let (mut changed, changed_subscriptions) = {
            let mut pending = self.pending.lock();
            pending.database.complete(outcome);
            if !pending.relations.is_empty() {
                pending.last_stop = Some(uqa_core::clock_timestamp_micros());
            }
            (
                std::mem::take(&mut pending.changed),
                std::mem::take(&mut pending.changed_subscriptions),
            )
        };
        if !changed_subscriptions.is_empty() {
            // A worker admitted against a newer definition must never be
            // retired by a snapshot taken before that admission.
            let mut registry = database.subscriptions.lock();
            let current = subscriptions();
            for oid in changed_subscriptions {
                registry.reconcile(oid, current.by_oid(oid).map(|(_, row)| row));
            }
        }
        if !changed.is_empty() {
            for routine in routines().values().flatten() {
                if let Some(id) = routine.def.object_id {
                    changed.remove(&id);
                }
            }
            if !changed.is_empty() {
                self.pending
                    .lock()
                    .functions
                    .retain(|_, v| !changed.contains(&v.identity));
                database
                    .functions
                    .lock()
                    .retain(|_, v| !changed.contains(&v.identity));
            }
        }
        self.clear_snapshot();
    }

    /// Publish at the end of a client request outside a transaction. A procedure may
    /// finish several transactions before its outer call has finished charging time.
    pub fn report_idle(&self, database: &DatabaseStatistics) {
        self.report(database, Instant::now(), false);
    }

    pub fn disconnect(&self, database: &DatabaseStatistics) {
        self.report(database, Instant::now(), true);
    }

    fn report(&self, database: &DatabaseStatistics, now: Instant, disconnect: bool) {
        let mut pending = self.pending.lock();
        // Read-only work can end without a physical transaction. Its first idle
        // boundary or disconnect ends the scan interval, even if flushing waits.
        if !pending.relations.is_empty() {
            pending
                .last_stop
                .get_or_insert_with(uqa_core::clock_timestamp_micros);
        }
        let forced = std::mem::take(&mut pending.force_report);
        // A force request is consumed even for an empty report. Transaction
        // outcomes and elapsed time accumulate until there is work to publish.
        if !disconnect
            && pending.functions.is_empty()
            && pending.relations.is_empty()
            && pending.wal == uqa_core::io_usage::WALUsage::default()
            && !pending.catalog_activity
            && !pending.database.has_events()
        {
            return;
        }
        if !forced
            && !disconnect
            && pending
                .last_report
                .is_some_and(|last| now.duration_since(last) < REPORT_INTERVAL)
        {
            return;
        }
        pending.last_report = Some(now);
        pending.catalog_activity = false;
        let mut shared = database.functions.lock();
        if let Some(at) = pending.last_stop.take() {
            let mut relations = database.relations.lock();
            let Pending {
                database: totals,
                relations: reports,
                ..
            } = &mut *pending;
            for (oid, delta) in reports.drain() {
                if let Some(current) = relations
                    .get_mut(&oid)
                    .filter(|v| v.identity == delta.identity)
                {
                    totals.include(&delta.usage);
                    current.usage.publish(delta.usage, at);
                }
            }
        }
        let backend = pending.backend;
        if disconnect {
            pending.backend = None;
        }
        let mut usage = database.usage.lock();
        let blocks = pending.database.publish(&mut usage, now);
        database.server.lock().publish(
            backend,
            blocks,
            std::mem::take(&mut pending.wal),
            disconnect,
        );
        drop(usage);
        for (oid, entry) in pending.functions.drain() {
            // Don't recreate an entry removed by a concurrent DROP.
            if let Some(current) = shared
                .get_mut(&oid)
                .filter(|v| v.identity == entry.identity)
            {
                let total = &mut current.usage;
                let delta = entry.usage;
                total.calls = total.calls.saturating_add(delta.calls);
                total.total += delta.total;
                total.own += delta.own;
            }
        }
    }
}

impl StatisticsView<'_> {
    /// A timestamp lookup observes the same fetch-mode transition as a counter
    /// read, but must not create a snapshot when none has been acquired.
    fn reads(&self) -> parking_lot::MutexGuard<'_, StatisticsReads> {
        let mut reads = self.session.reads.lock();
        if let Some((registry, observer)) = reads.pending_change.take() {
            *reads = StatisticsReads::default();
            if let Some(locks) = registry.upgrade() {
                locks.clear_activity_snapshot(Some(observer));
            }
        }
        reads
    }

    fn read<T>(
        self,
        published: impl Fn() -> T,
        cache: impl FnOnce(&mut StatisticsReads, &dyn Fn() -> T) -> T,
        snapshot: impl FnOnce(&StatisticsReads) -> T,
    ) -> T {
        let mut reads = self.reads();
        match self.fetch {
            StatisticsFetch::None => return published(),
            StatisticsFetch::Cache => return cache(&mut reads, &published),
            StatisticsFetch::Snapshot => {}
        }
        if reads.captured.is_none() {
            let routines = self.database.functions.lock();
            let relations = self.database.relations.lock();
            let usage = self.database.usage.lock();
            reads.database = Some(*usage);
            reads.slots.clone_from(&self.database.slots.lock());
            reads
                .subscriptions
                .clone_from(&self.database.subscriptions.lock().counters);
            reads
                .server
                .capture(&self.database.server.lock(), self.checkpoints);
            drop(usage);
            reads.captured = Some(uqa_core::clock_timestamp_micros());
            reads.functions.extend(
                routines
                    .iter()
                    .map(|(&oid, entry)| (oid, Some(entry.usage))),
            );
            reads
                .relations
                .extend(relations.iter().map(|(&oid, entry)| (oid, entry.usage)));
        }
        snapshot(&reads)
    }

    pub(crate) fn backend_routine(self, oid: i64) {
        let mut pending = self.session.pending.lock();
        if pending.backend_routines.insert(oid) {
            pending.catalog_activity = true;
        }
    }

    pub(crate) fn catalog_scan(self) {
        self.session.pending.lock().catalog_activity = true;
    }

    pub(crate) fn force_next_flush(self) {
        self.session.pending.lock().force_report = true;
    }

    pub(crate) fn clear_snapshot(self) {
        self.session.clear_snapshot();
    }

    pub(crate) fn snapshot_timestamp(self) -> Option<i64> {
        self.reads().captured
    }

    pub(crate) fn reset_function(self, oid: i64) {
        if let Some(entry) = self.database.functions.lock().get_mut(&oid) {
            entry.usage = FunctionUsage::default();
        }
        self.record_reset();
    }

    pub(crate) fn pending_function(self, oid: i64) -> Option<FunctionUsage> {
        self.session
            .pending
            .lock()
            .functions
            .get(&oid)
            .map(|v| v.usage)
    }

    pub(crate) fn function(self, oid: i64) -> Option<FunctionUsage> {
        self.read(
            || self.database.functions.lock().get(&oid).map(|v| v.usage),
            |reads, current| *reads.functions.entry(oid).or_insert_with(current),
            |reads| reads.functions.get(&oid).copied().flatten(),
        )
    }

    /// The caller has selected a stored routine and checked EXECUTE; a strict null return never enters here.
    pub(crate) fn invoke<T>(
        self,
        tracking: FunctionTracking,
        function: &uqa_sql::routines::SQLUserFunction,
        run: impl FnOnce() -> Result<T, uqa_sql::SQLError>,
    ) -> Result<T, uqa_sql::SQLError> {
        let Some(identity) = function
            .def
            .object_id
            .filter(|_| tracking.tracks(&function.def.language))
        else {
            return run();
        };
        let oid = crate::catalog::projection::user_routine_catalog_oid(function)?;
        let (charged, total) = {
            let mut pending = self.session.pending.lock();
            let charged = pending.charged;
            if pending
                .functions
                .get(&oid)
                .is_none_or(|entry| entry.identity != identity)
            {
                FunctionEntry::slot(&mut self.database.functions.lock(), oid, identity);
            }
            let entry = FunctionEntry::slot(&mut pending.functions, oid, identity);
            (charged, entry.total)
        };
        let start = Instant::now();
        let result = run()?;
        let elapsed = start.elapsed();
        let mut pending = self.session.pending.lock();
        let nested = pending
            .charged
            .checked_sub(charged)
            .expect("the session's charged time only increases");
        let own = elapsed.saturating_sub(nested);
        pending.charged += own;
        let usage = FunctionEntry::slot(&mut pending.functions, oid, identity);
        usage.calls = usage.calls.saturating_add(1);
        // Recursive calls have already incremented the same total. The outer interval includes them.
        usage.total = total + elapsed;
        usage.own += own;
        Ok(result)
    }
}

#[cfg(test)]
mod tests;
