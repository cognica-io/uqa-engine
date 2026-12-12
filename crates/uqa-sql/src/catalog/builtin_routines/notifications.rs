//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` 18 backend and asynchronous-notification routine metadata.

use super::BuiltinRoutineCatalogEntry;
use crate::catalog::record_function::CatalogRecord;
use serde::{Deserialize, Serialize};

/// Scalar operations on a database backend and its statistics snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BackendFunction {
    CurrentPID,
    BlockingPIDs,
    ClearStatisticsSnapshot,
    ForceStatisticsFlush,
    StatisticsSnapshotTimestamp,
    ResetFunctionCounters,
    FunctionCalls,
    FunctionTotalTime,
    FunctionSelfTime,
    TransactionFunctionCalls,
    TransactionFunctionTotalTime,
    TransactionFunctionSelfTime,
    NUMAAvailable,
}

impl BackendFunction {
    const ALL: [Self; 13] = [
        Self::CurrentPID,
        Self::BlockingPIDs,
        Self::ClearStatisticsSnapshot,
        Self::ForceStatisticsFlush,
        Self::StatisticsSnapshotTimestamp,
        Self::ResetFunctionCounters,
        Self::FunctionCalls,
        Self::FunctionTotalTime,
        Self::FunctionSelfTime,
        Self::TransactionFunctionCalls,
        Self::TransactionFunctionTotalTime,
        Self::TransactionFunctionSelfTime,
        Self::NUMAAvailable,
    ];

    pub const fn entry(self) -> BuiltinRoutineCatalogEntry {
        match self {
            Self::CurrentPID => CURRENT_PID,
            Self::BlockingPIDs => BLOCKING_PIDS,
            Self::ClearStatisticsSnapshot => CLEAR_STATISTICS_SNAPSHOT,
            Self::ForceStatisticsFlush => {
                statistics_entry(2137, "pg_stat_force_next_flush", false, "v", "r", 2278, &[])
            }
            Self::StatisticsSnapshotTimestamp => statistics_entry(
                3788,
                "pg_stat_get_snapshot_timestamp",
                true,
                "s",
                "r",
                1184,
                &[],
            ),
            Self::ResetFunctionCounters => statistics_entry(
                3777,
                "pg_stat_reset_single_function_counters",
                true,
                "v",
                "s",
                2278,
                &[26],
            ),
            Self::FunctionCalls => statistics_entry(
                2978,
                "pg_stat_get_function_calls",
                true,
                "s",
                "r",
                20,
                &[26],
            ),
            Self::FunctionTotalTime => statistics_entry(
                2979,
                "pg_stat_get_function_total_time",
                true,
                "s",
                "r",
                701,
                &[26],
            ),
            Self::FunctionSelfTime => statistics_entry(
                2980,
                "pg_stat_get_function_self_time",
                true,
                "s",
                "r",
                701,
                &[26],
            ),
            Self::TransactionFunctionCalls => statistics_entry(
                3046,
                "pg_stat_get_xact_function_calls",
                true,
                "v",
                "r",
                20,
                &[26],
            ),
            Self::TransactionFunctionTotalTime => statistics_entry(
                3047,
                "pg_stat_get_xact_function_total_time",
                true,
                "v",
                "r",
                701,
                &[26],
            ),
            Self::TransactionFunctionSelfTime => statistics_entry(
                3048,
                "pg_stat_get_xact_function_self_time",
                true,
                "v",
                "r",
                701,
                &[26],
            ),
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
const CLEAR_STATISTICS_SNAPSHOT: BuiltinRoutineCatalogEntry =
    statistics_entry(2230, "pg_stat_clear_snapshot", false, "v", "r", 2278, &[]);

const fn statistics_entry(
    oid: i64,
    name: &'static str,
    strict: bool,
    volatility: &'static str,
    parallel: &'static str,
    return_type: i64,
    argument_types: &'static [i64],
) -> BuiltinRoutineCatalogEntry {
    BuiltinRoutineCatalogEntry {
        oid,
        name,
        kind: "f",
        strict,
        volatility,
        parallel,
        leakproof: false,
        return_type,
        argument_types,
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
        source: name,
    }
}

catalog_routines! {
    CatalogRecord::WaitEvents.entry(),
    CatalogRecord::SharedMemoryAllocations.entry(),
    CatalogRecord::SharedMemoryAllocationsNUMA.entry(),
    CatalogRecord::BackendMemoryContexts.entry(),
    CatalogRecord::ActiveIO.entry(),
    CatalogRecord::Config.entry(),
    CatalogRecord::FileSettings.entry(),
    CatalogRecord::HBAFileRules.entry(),
    CatalogRecord::IdentFileMappings.entry(),
    CatalogRecord::Locks.entry(),
    CatalogRecord::MultiXactMembers.entry(),
    CatalogRecord::Activity.entry(),
    CatalogRecord::Progress.entry(),
    CURRENT_PID,
    BLOCKING_PIDS,
    CLEAR_STATISTICS_SNAPSHOT,
    BackendFunction::ForceStatisticsFlush.entry(),
    BackendFunction::StatisticsSnapshotTimestamp.entry(),
    BackendFunction::ResetFunctionCounters.entry(),
    BackendFunction::FunctionCalls.entry(),
    BackendFunction::FunctionTotalTime.entry(),
    BackendFunction::FunctionSelfTime.entry(),
    BackendFunction::TransactionFunctionCalls.entry(),
    BackendFunction::TransactionFunctionTotalTime.entry(),
    BackendFunction::TransactionFunctionSelfTime.entry(),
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
