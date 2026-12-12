//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` 18 backend and asynchronous-notification routine metadata.

use super::BuiltinRoutineCatalogEntry;
use crate::catalog::lock_observation::LockObservation;
use serde::{Deserialize, Serialize};

/// Scalar operations on a database backend and its statistics snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BackendFunction {
    CurrentPID,
    BlockingPIDs,
    ClearStatisticsSnapshot,
    NUMAAvailable,
}

impl BackendFunction {
    const ALL: [Self; 4] = [
        Self::CurrentPID,
        Self::BlockingPIDs,
        Self::ClearStatisticsSnapshot,
        Self::NUMAAvailable,
    ];

    pub const fn entry(self) -> BuiltinRoutineCatalogEntry {
        match self {
            Self::CurrentPID => CURRENT_PID,
            Self::BlockingPIDs => BLOCKING_PIDS,
            Self::ClearStatisticsSnapshot => CLEAR_STATISTICS_SNAPSHOT,
            Self::NUMAAvailable => NUMA_AVAILABLE,
        }
    }

    pub fn by_oid(oid: i64) -> Option<Self> {
        Self::ALL.into_iter().find(|op| op.entry().oid == oid)
    }

    pub fn lookup(name: &str) -> Option<Self> {
        super::lookup_catalog_name(name, |local| {
            Self::ALL.into_iter().find(|op| op.entry().name == local)
        })
    }
}

const CURRENT_PID: BuiltinRoutineCatalogEntry = BuiltinRoutineCatalogEntry {
    oid: 2026,
    name: "pg_backend_pid",
    kind: "f",
    strict: true,
    volatility: "s",
    parallel: "r",
    leakproof: false,
    return_type: 23,
    argument_types: &[],
    argument_names: &[],
    default_arguments: 0,
    argument_defaults: None,
    source: "pg_backend_pid",
};
const BLOCKING_PIDS: BuiltinRoutineCatalogEntry = BuiltinRoutineCatalogEntry {
    oid: 2561,
    name: "pg_blocking_pids",
    kind: "f",
    strict: true,
    volatility: "v",
    parallel: "s",
    leakproof: false,
    return_type: 1007,
    argument_types: &[23],
    argument_names: &[],
    default_arguments: 0,
    argument_defaults: None,
    source: "pg_blocking_pids",
};
const NUMA_AVAILABLE: BuiltinRoutineCatalogEntry = BuiltinRoutineCatalogEntry {
    oid: 4099,
    name: "pg_numa_available",
    kind: "f",
    strict: true,
    volatility: "s",
    parallel: "s",
    leakproof: false,
    return_type: crate::catalog::operators::OperandType::Bool as i64,
    argument_types: &[],
    argument_names: &[],
    default_arguments: 0,
    argument_defaults: None,
    source: "pg_numa_available",
};
const CLEAR_STATISTICS_SNAPSHOT: BuiltinRoutineCatalogEntry = BuiltinRoutineCatalogEntry {
    oid: 2230,
    name: "pg_stat_clear_snapshot",
    kind: "f",
    strict: false,
    volatility: "v",
    parallel: "r",
    leakproof: false,
    return_type: 2278,
    argument_types: &[],
    argument_names: &[],
    default_arguments: 0,
    argument_defaults: None,
    source: "pg_stat_clear_snapshot",
};

catalog_routines! {
    LockObservation::WaitEvents.entry(),
    LockObservation::SharedMemoryAllocations.entry(),
    LockObservation::SharedMemoryAllocationsNUMA.entry(),
    LockObservation::BackendMemoryContexts.entry(),
    LockObservation::ActiveIO.entry(),
    LockObservation::Config.entry(),
    LockObservation::FileSettings.entry(),
    LockObservation::HBAFileRules.entry(),
    LockObservation::IdentFileMappings.entry(),
    LockObservation::Locks.entry(),
    LockObservation::MultiXactMembers.entry(),
    LockObservation::Activity.entry(),
    LockObservation::Progress.entry(),
    CURRENT_PID,
    BLOCKING_PIDS,
    CLEAR_STATISTICS_SNAPSHOT,
    NUMA_AVAILABLE,
    BuiltinRoutineCatalogEntry {
        oid: 3035,
        name: "pg_listening_channels",
        kind: "f",
        strict: true,
        volatility: "s",
        parallel: "r",
        leakproof: false,
        return_type: 25,
        argument_types: &[],
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
        source: "pg_listening_channels",
    },
    @Notify
    BuiltinRoutineCatalogEntry {
        oid: 3036,
        name: "pg_notify",
        kind: "f",
        strict: false,
        volatility: "v",
        parallel: "r",
        leakproof: false,
        return_type: 2278,
        argument_types: &[25, 25],
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
        source: "pg_notify",
    },
    @NotificationQueueUsage
    BuiltinRoutineCatalogEntry {
        oid: 3296,
        name: "pg_notification_queue_usage",
        kind: "f",
        strict: true,
        volatility: "v",
        parallel: "r",
        leakproof: false,
        return_type: 701,
        argument_types: &[],
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
        source: "pg_notification_queue_usage",
    },
}
