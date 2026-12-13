//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Observations made by the physical checkpoint owner. Every session using a
//! pool reads and resets the same interval. Restoring a database opens a new pool.

use parking_lot::Mutex;

/// Providers contribute only work they can attribute to one checkpoint.
/// A passive `SQLite` result describes the log's total backfill, so it cannot
/// supply the number of buffers written or separate write and sync times.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CheckpointCounts {
    pub timed: i64,
    pub restartpoints_requested: i64,
    pub restartpoints_timed: i64,
    pub restartpoints_performed: i64,
    pub buffers_written: i64,
    pub slru_written: i64,
    pub write_time: std::time::Duration,
    pub sync_time: std::time::Duration,
    pub requested: i64,
    pub performed: i64,
    pub reset: i64,
}

impl CheckpointCounts {
    fn begin(at: i64) -> Self {
        Self {
            reset: at,
            ..Self::default()
        }
    }
}

pub struct CheckpointStatistics(Mutex<CheckpointCounts>);

impl Default for CheckpointStatistics {
    fn default() -> Self {
        Self(Mutex::new(CheckpointCounts::begin(
            uqa_core::clock_timestamp_micros(),
        )))
    }
}

impl CheckpointStatistics {
    pub fn requested(&self) {
        let mut counts = self.0.lock();
        counts.requested = counts.requested.saturating_add(1);
    }

    pub fn performed(&self) {
        let mut counts = self.0.lock();
        counts.performed = counts.performed.saturating_add(1);
    }

    pub fn snapshot(&self) -> CheckpointCounts {
        *self.0.lock()
    }

    pub fn reset(&self, at: i64) {
        *self.0.lock() = CheckpointCounts::begin(at);
    }
}
