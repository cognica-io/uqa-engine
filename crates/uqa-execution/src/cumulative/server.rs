//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The server lifetime follows the shared database coordinator. Per-backend
//! counters have a shorter lifetime and their own reset boundary. Neither
//! lifetime follows catalog transactions or backup images.

use super::{blocks::BlockCounts, DatabaseStatistics, SessionStatistics, StatisticsView};
use crate::catalog::activity::BackendType;
use std::collections::HashMap;
use uqa_core::{clock_timestamp_micros, io_usage::WALUsage};
use uqa_storage::checkpoints::{CheckpointCounts, CheckpointStatistics};

/// `PostgreSQL` routes an unregistered SLRU name to the last group.
const SLRU_NAMES: &[&str] = &[
    "commit_timestamp",
    "multixact_member",
    "multixact_offset",
    "notify",
    "serializable",
    "subtransaction",
    "transaction",
    "other",
];

#[derive(Clone, Copy, Default)]
pub(crate) struct SLRU {
    pub zeroed: i64,
    pub hits: i64,
    pub reads: i64,
    pub writes: i64,
    pub exists: i64,
    pub flushes: i64,
    pub truncates: i64,
}

#[derive(Clone)]
pub(crate) struct ArchiveEvent {
    pub file: String,
    pub at: i64,
}

#[derive(Clone, Default)]
pub(crate) struct Archiver {
    pub archived: i64,
    pub last_archive: Option<ArchiveEvent>,
    pub failed: i64,
    pub last_failure: Option<ArchiveEvent>,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct BackgroundWriter {
    pub clean: i64,
    pub max_written: i64,
    pub allocations: i64,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct RecoveryPrefetch {
    pub prefetch: i64,
    pub hits: i64,
    pub skip_init: i64,
    pub skip_new: i64,
    pub skip_fpw: i64,
    pub skip_repeat: i64,
    pub wal_distance: i32,
    pub block_distance: i32,
    pub io_depth: i32,
}

#[derive(Clone, Copy)]
pub(crate) struct Interval<T> {
    pub reset: i64,
    pub counts: T,
}

impl<T: Default> Interval<T> {
    fn start(reset: i64) -> Self {
        Self {
            reset,
            counts: T::default(),
        }
    }
}

/// The process number can be reused after disconnect. The activity registry's
/// session identity distinguishes successive owners of the same number.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct BackendID {
    pub pid: i32,
    pub session: u64,
}

#[derive(Clone, Copy)]
pub(crate) struct BackendCounters {
    owner: BackendID,
    pub kind: BackendType,
    pub reset: Option<i64>,
    pub blocks: BlockCounts,
    pub wal: WALUsage,
}

impl BackendCounters {
    fn new(owner: BackendID, kind: BackendType, reset: Option<i64>) -> Self {
        Self {
            owner,
            kind,
            reset,
            blocks: BlockCounts::default(),
            wal: WALUsage::default(),
        }
    }
}

type SLRUGroups = [Interval<SLRU>; SLRU_NAMES.len()];
type IO = Interval<HashMap<BackendType, BlockCounts>>;

pub(super) struct Server {
    backends: HashMap<i32, BackendCounters>,
    archiver: Interval<Archiver>,
    writer: Interval<BackgroundWriter>,
    prefetch: Interval<RecoveryPrefetch>,
    slru: SLRUGroups,
    io: IO,
    wal: Interval<WALUsage>,
}

impl Default for Server {
    fn default() -> Self {
        let now = clock_timestamp_micros();
        Self {
            backends: HashMap::new(),
            archiver: Interval::start(now),
            writer: Interval::start(now),
            prefetch: Interval::start(now),
            slru: [Interval::start(now); SLRU_NAMES.len()],
            io: Interval::start(now),
            wal: Interval::start(now),
        }
    }
}

impl Server {
    pub(super) fn connect(&mut self, owner: BackendID, kind: BackendType) {
        self.backends
            .insert(owner.pid, BackendCounters::new(owner, kind, None));
    }

    fn disconnect(&mut self, owner: BackendID) {
        if self
            .backends
            .get(&owner.pid)
            .is_some_and(|current| current.owner == owner)
        {
            self.backends.remove(&owner.pid);
        }
    }

    pub(super) fn publish(
        &mut self,
        owner: Option<BackendID>,
        blocks: BlockCounts,
        wal: WALUsage,
        disconnect: bool,
    ) {
        let backend = owner.and_then(|id| {
            self.backends
                .get_mut(&id.pid)
                .filter(|active| active.owner == id)
        });
        if let Some(active) = backend {
            active.blocks += blocks;
            add_wal(&mut active.wal, wal);
            *self.io.counts.entry(active.kind).or_default() += blocks;
        }
        self.writer.counts.allocations += blocks.admissions;
        add_wal(&mut self.wal.counts, wal);
        if let Some(owner) = owner.filter(|_| disconnect) {
            self.disconnect(owner);
        }
    }
}

fn add_wal(total: &mut WALUsage, delta: WALUsage) {
    *total = total.wrapping_add(delta);
}

impl DatabaseStatistics {
    pub fn register_worker_backend(&self, pid: i32, session: u64, kind: BackendType) {
        self.server.lock().connect(BackendID { pid, session }, kind);
    }

    pub fn unregister_worker_backend(&self, pid: i32, session: u64) {
        self.server.lock().disconnect(BackendID { pid, session });
    }
}

impl SessionStatistics {
    pub fn wal(&self, usage: WALUsage) {
        add_wal(&mut self.pending.lock().wal, usage);
    }
}

#[derive(Default)]
pub(super) struct ReadCache {
    backends: HashMap<i32, BackendCounters>,
    checkpoints: Option<CheckpointCounts>,
    archiver: Option<Interval<Archiver>>,
    writer: Option<Interval<BackgroundWriter>>,
    slru: Option<SLRUGroups>,
    io: Option<IO>,
    wal: Option<Interval<WALUsage>>,
}

impl ReadCache {
    pub(super) fn capture(&mut self, server: &Server, checkpoints: &CheckpointStatistics) {
        self.backends.clone_from(&server.backends);
        self.checkpoints = Some(checkpoints.snapshot());
        self.archiver = Some(server.archiver.clone());
        self.writer = Some(server.writer);
        self.slru = Some(server.slru);
        self.io = Some(server.io.clone());
        self.wal = Some(server.wal);
    }
}

macro_rules! group_read {
    ($field:ident, $type:ty) => {
        pub(crate) fn $field(self) -> $type {
            self.read(
                || self.database.server.lock().$field.clone(),
                |reads, get| reads.server.$field.get_or_insert_with(get).clone(),
                |reads| reads.server.$field.clone().expect("captured server group"),
            )
        }
    };
}

impl<'a> StatisticsView<'a> {
    #[must_use]
    pub fn with_checkpoints(mut self, checkpoints: Option<&'a CheckpointStatistics>) -> Self {
        if let Some(source) = checkpoints {
            self.checkpoints = source;
        }
        self
    }

    group_read!(archiver, Interval<Archiver>);
    group_read!(writer, Interval<BackgroundWriter>);
    group_read!(wal, Interval<WALUsage>);
    group_read!(slru, SLRUGroups);
    group_read!(io, IO);

    pub(crate) fn slru_groups(self) -> impl Iterator<Item = (&'static str, Interval<SLRU>)> {
        SLRU_NAMES.iter().copied().zip(self.slru())
    }

    pub(crate) fn checkpoints(self) -> CheckpointCounts {
        self.read(
            || self.checkpoints.snapshot(),
            |reads, get| *reads.server.checkpoints.get_or_insert_with(get),
            |reads| reads.server.checkpoints.expect("captured checkpoint group"),
        )
    }

    /// Recovery prefetch reads live recovery state outside the statistics snapshot.
    pub(crate) fn prefetch(self) -> Interval<RecoveryPrefetch> {
        self.database.server.lock().prefetch
    }

    /// The PID lookup precedes the statistics fetch. A retired backend has no
    /// report even if its counters were copied by an earlier snapshot.
    pub(crate) fn backend(self, pid: i32) -> Option<BackendCounters> {
        let current = self.database.server.lock().backends.get(&pid).copied()?;
        self.read(
            || Some(current),
            |reads, _| {
                let cached = reads.server.backends.entry(pid).or_insert(current);
                if cached.owner != current.owner {
                    *cached = current;
                }
                Some(*cached)
            },
            |reads| {
                reads
                    .server
                    .backends
                    .get(&pid)
                    .filter(|cached| cached.owner == current.owner)
                    .copied()
            },
        )
    }

    pub(crate) fn reset_backend(self, pid: i32) {
        if let Some(active) = self.database.server.lock().backends.get_mut(&pid) {
            *active =
                BackendCounters::new(active.owner, active.kind, Some(clock_timestamp_micros()));
        }
    }

    pub(crate) fn reset_slru(self, name: Option<&str>) {
        let mut server = self.database.server.lock();
        let fresh = Interval::start(clock_timestamp_micros());
        if let Some(name) = name {
            let index = SLRU_NAMES
                .iter()
                .position(|&label| label == name)
                .unwrap_or(SLRU_NAMES.len() - 1);
            server.slru[index] = fresh;
        } else {
            server.slru.fill(fresh);
        }
    }

    pub(crate) fn reset_shared(self, target: Option<ResetTarget>) {
        let mut server = self.database.server.lock();
        let now = clock_timestamp_micros();
        for &(group, _) in ResetTarget::GROUPS {
            if target.is_some_and(|only| only != group) {
                continue;
            }
            match group {
                ResetTarget::Archiver => server.archiver = Interval::start(now),
                ResetTarget::BackgroundWriter => server.writer = Interval::start(now),
                ResetTarget::Checkpointer => self.checkpoints.reset(now),
                ResetTarget::IO => server.io = Interval::start(now),
                ResetTarget::Prefetch => server.prefetch = Interval::start(now),
                ResetTarget::SLRU => server.slru.fill(Interval::start(now)),
                ResetTarget::WAL => server.wal = Interval::start(now),
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResetTarget {
    Archiver,
    BackgroundWriter,
    Checkpointer,
    IO,
    Prefetch,
    SLRU,
    WAL,
}

impl ResetTarget {
    pub(crate) const GROUPS: &'static [(Self, &'static str)] = &[
        (Self::Archiver, "archiver"),
        (Self::BackgroundWriter, "bgwriter"),
        (Self::Checkpointer, "checkpointer"),
        (Self::IO, "io"),
        (Self::Prefetch, "recovery_prefetch"),
        (Self::SLRU, "slru"),
        (Self::WAL, "wal"),
    ];
}
