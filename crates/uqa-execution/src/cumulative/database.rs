//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Per-database reports use the same publication interval as relation and
//! function statistics. Reset clears published state, including those objects,
//! without touching a backend's pending report or an already copied snapshot.

use super::{
    access::AccessCounts, blocks::BlockCounts, relations::TupleCounts, DatabaseStatistics,
    RelationDelta, SessionStatistics, StatisticsView,
};
use crate::catalog::activity::{BackendCommand, BackendState};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug)]
pub enum TransactionOutcome {
    Commit,
    Rollback,
    Unknown,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct DatabaseUsage {
    pub commits: i64,
    pub rollbacks: i64,
    pub blocks: BlockCounts,
    pub accesses: AccessCounts,
    pub tuples: TupleCounts,
    pub session: Duration,
    pub active: Duration,
    pub idle_in_transaction: Duration,
    pub sessions: i64,
    pub sessions_abandoned: i64,
    pub sessions_fatal: i64,
    pub sessions_killed: i64,
    pub deadlocks: i64,
    pub temp_files: i64,
    pub temp_bytes: i64,
    pub checksum_failures: i64,
    pub checksum_last_failure: Option<i64>,
    pub block_write: Duration,
    pub workers_requested: i64,
    pub workers_launched: i64,
    pub conflicts: RecoveryConflicts,
    pub reset: Option<i64>,
}

/// Recovery cancellations are distinct from a deadlock in a running client.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RecoveryConflicts {
    pub tablespace: i64,
    pub lock: i64,
    pub snapshot: i64,
    pub buffer_pin: i64,
    pub deadlock: i64,
    pub logical_slot: i64,
}

impl RecoveryConflicts {
    pub(crate) fn total(self) -> i64 {
        self.tablespace
            + self.lock
            + self.snapshot
            + self.buffer_pin
            + self.deadlock
            + self.logical_slot
    }
}

#[derive(Default)]
pub(super) struct PendingDatabase {
    since: Option<Instant>,
    deadlocks: i64,
    temp_files: i64,
    temp_bytes: i64,
    commits: i64,
    rollbacks: i64,
    active: Duration,
    idle_in_transaction: Duration,
    blocks: BlockCounts,
    accesses: AccessCounts,
    tuples: TupleCounts,
}

impl PendingDatabase {
    pub(super) fn has_events(&self) -> bool {
        self.temp_files > 0 || self.deadlocks > 0
    }

    pub(super) fn complete(&mut self, outcome: TransactionOutcome) {
        match outcome {
            TransactionOutcome::Commit => self.commits += 1,
            TransactionOutcome::Rollback => self.rollbacks += 1,
            TransactionOutcome::Unknown => {}
        }
    }

    pub(super) fn include(&mut self, report: &RelationDelta) {
        self.blocks += report.blocks;
        self.accesses += report.access;
        self.tuples += report.tuples;
    }

    pub(super) fn publish(&mut self, shared: &mut DatabaseUsage, now: Instant) -> BlockCounts {
        let delta = std::mem::take(self);
        if let Some(last) = delta.since {
            shared.session += now.duration_since(last);
            self.since = Some(now);
        }
        shared.deadlocks += delta.deadlocks;
        shared.temp_files += delta.temp_files;
        shared.temp_bytes = shared.temp_bytes.saturating_add(delta.temp_bytes);
        shared.commits += delta.commits;
        shared.rollbacks += delta.rollbacks;
        shared.active += delta.active;
        shared.idle_in_transaction += delta.idle_in_transaction;
        shared.blocks += delta.blocks;
        shared.accesses += delta.accesses;
        shared.tuples += delta.tuples;
        delta.blocks
    }
}

impl SessionStatistics {
    pub fn temporary_file_closed(&self, bytes: u64) {
        let mut report = self.pending.lock();
        report.database.temp_files += 1;
        report.database.temp_bytes = report
            .database
            .temp_bytes
            .saturating_add(i64::try_from(bytes).unwrap_or(i64::MAX));
    }

    pub fn deadlock_victim(&self) {
        self.pending.lock().database.deadlocks += 1;
    }

    pub fn fatal_disconnect(&self, database: &DatabaseStatistics) {
        if self.pending.lock().database.since.is_some() {
            database.usage.lock().sessions_fatal += 1;
        }
        self.disconnect(database);
    }

    /// Only authenticated clients count as database logins. Workers also have a
    /// PID and an independent backend I/O interval.
    pub fn backend_connected(
        &self,
        database: &DatabaseStatistics,
        pid: i32,
        session: u64,
        kind: crate::catalog::activity::BackendType,
    ) {
        let owner = super::server::BackendID { pid, session };
        let mut pending = self.pending.lock();
        if kind == crate::catalog::activity::BackendType::Client {
            pending.database.since = Some(Instant::now());
            database.usage.lock().sessions += 1;
        }
        pending.backend = Some(owner);
        database.server.lock().connect(owner, kind);
    }

    /// Charge the state being left, using the timestamps published by the activity owner.
    pub fn report_activity(&self, command: &BackendCommand, now: i64) {
        let Some(start) = command.state_change else {
            return;
        };
        let elapsed =
            Duration::from_micros(u64::try_from(now.saturating_sub(start)).unwrap_or_default());
        match command.state {
            BackendState::Active => self.pending.lock().database.active += elapsed,
            BackendState::IdleInTransaction | BackendState::IdleInFailedTransaction => {
                self.pending.lock().database.idle_in_transaction += elapsed;
            }
            BackendState::Idle | BackendState::Disabled => {}
        }
    }
}

impl StatisticsView<'_> {
    pub(super) fn record_reset(self) {
        self.database.usage.lock().reset = Some(uqa_core::clock_timestamp_micros());
    }

    pub(crate) fn reset_database(self) {
        // Preserve incarnation identities. Already admitted reports can still be
        // published, except when their object has since been dropped.
        let mut functions = self.database.functions.lock();
        let mut relations = self.database.relations.lock();
        for entry in functions.values_mut() {
            entry.usage = super::FunctionUsage::default();
        }
        for entry in relations.values_mut() {
            entry.usage = super::RelationUsage::default();
        }
        *self.database.usage.lock() = DatabaseUsage {
            reset: Some(uqa_core::clock_timestamp_micros()),
            ..DatabaseUsage::default()
        };
    }

    pub(crate) fn database_usage(self, oid: u32) -> DatabaseUsage {
        // Each embedded database owns its own observations. A template or
        // shared-object lookup still participates in snapshot acquisition.
        let local = oid == uqa_sql::catalog::databases::CURRENT.oid;
        self.read(
            || {
                if local {
                    *self.database.usage.lock()
                } else {
                    DatabaseUsage::default()
                }
            },
            |reads, published| {
                if local {
                    *reads.database.get_or_insert_with(published)
                } else {
                    DatabaseUsage::default()
                }
            },
            |reads| reads.database.filter(|_| local).unwrap_or_default(),
        )
    }
}
