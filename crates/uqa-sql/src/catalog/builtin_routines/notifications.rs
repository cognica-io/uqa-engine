//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` 18 backend and asynchronous-notification routine metadata.

use super::BuiltinRoutineCatalogEntry;
use crate::catalog::record_function::CatalogRecord;
use serde::{Deserialize, Serialize};

/// The operation and its signature are shared by `pg_proc`, scalar binding, plan copying and stored query input.
macro_rules! backend_routines {
    ($emit:ident) => {
        $emit! {
            CreateReplicationOrigin => backend_entry(6003, "pg_replication_origin_create", true, "v", "u", 26, &[25]),
            DropReplicationOrigin => backend_entry(6004, "pg_replication_origin_drop", true, "v", "u", 2278, &[25]),
            ReplicationOriginOID => backend_entry(6005, "pg_replication_origin_oid", true, "s", "s", 26, &[25]),
            SetupReplicationOriginSession => backend_entry(6006, "pg_replication_origin_session_setup", true, "v", "u", 2278, &[25]),
            ResetReplicationOriginSession => backend_entry(6007, "pg_replication_origin_session_reset", true, "v", "u", 2278, &[]),
            ReplicationOriginSessionIsSetup => backend_entry(6008, "pg_replication_origin_session_is_setup", true, "v", "r", 16, &[]),
            ReplicationOriginSessionProgress => backend_entry(6009, "pg_replication_origin_session_progress", true, "v", "u", 3220, &[16]),
            SetupReplicationOriginTransaction => backend_entry(6010, "pg_replication_origin_xact_setup", true, "v", "r", 2278, &[3220, 1184]),
            ResetReplicationOriginTransaction => backend_entry(6011, "pg_replication_origin_xact_reset", true, "v", "r", 2278, &[]),
            AdvanceReplicationOrigin => backend_entry(6012, "pg_replication_origin_advance", true, "v", "u", 2278, &[25, 3220]),
            ReplicationOriginProgress => backend_entry(6013, "pg_replication_origin_progress", true, "v", "u", 3220, &[25, 16]),
            CurrentPID => CURRENT_PID,
            BlockingPIDs => BLOCKING_PIDS,
            ClearStatisticsSnapshot => CLEAR_STATISTICS_SNAPSHOT,
            ForceStatisticsFlush => backend_entry(2137, "pg_stat_force_next_flush", false, "v", "r", 2278, &[]),
            StatisticsSnapshotTimestamp => backend_entry(3788, "pg_stat_get_snapshot_timestamp", true, "s", "r", 1184, &[]),
            ResetFunctionCounters => backend_entry(3777, "pg_stat_reset_single_function_counters", true, "v", "s", 2278, &[26]),
            FunctionCalls => backend_entry(2978, "pg_stat_get_function_calls", true, "s", "r", 20, &[26]),
            FunctionTotalTime => backend_entry(2979, "pg_stat_get_function_total_time", true, "s", "r", 701, &[26]),
            FunctionSelfTime => backend_entry(2980, "pg_stat_get_function_self_time", true, "s", "r", 701, &[26]),
            TransactionFunctionCalls => backend_entry(3046, "pg_stat_get_xact_function_calls", true, "v", "r", 20, &[26]),
            TransactionFunctionTotalTime => backend_entry(3047, "pg_stat_get_xact_function_total_time", true, "v", "r", 701, &[26]),
            TransactionFunctionSelfTime => backend_entry(3048, "pg_stat_get_xact_function_self_time", true, "v", "r", 701, &[26]),
            NUMAAvailable => NUMA_AVAILABLE,
            ScanCount => backend_entry(1928, "pg_stat_get_numscans", true, "s", "r", 20, &[26]),
            TuplesReturned => backend_entry(1929, "pg_stat_get_tuples_returned", true, "s", "r", 20, &[26]),
            TuplesFetched => backend_entry(1930, "pg_stat_get_tuples_fetched", true, "s", "r", 20, &[26]),
            BlocksFetched => backend_entry(1934, "pg_stat_get_blocks_fetched", true, "s", "r", 20, &[26]),
            BlocksHit => backend_entry(1935, "pg_stat_get_blocks_hit", true, "s", "r", 20, &[26]),
            TransactionScanCount => backend_entry(3037, "pg_stat_get_xact_numscans", true, "v", "r", 20, &[26]),
            TransactionTuplesReturned => backend_entry(3038, "pg_stat_get_xact_tuples_returned", true, "v", "r", 20, &[26]),
            TransactionTuplesFetched => backend_entry(3039, "pg_stat_get_xact_tuples_fetched", true, "v", "r", 20, &[26]),
            LastScan => backend_entry(6310, "pg_stat_get_lastscan", true, "s", "r", 1184, &[26]),
            TuplesInserted => backend_entry(1931, "pg_stat_get_tuples_inserted", true, "s", "r", 20, &[26]),
            TuplesUpdated => backend_entry(1932, "pg_stat_get_tuples_updated", true, "s", "r", 20, &[26]),
            TuplesHOTUpdated => backend_entry(1972, "pg_stat_get_tuples_hot_updated", true, "s", "r", 20, &[26]),
            TuplesNewPageUpdated => backend_entry(6217, "pg_stat_get_tuples_newpage_updated", true, "s", "r", 20, &[26]),
            TuplesDeleted => backend_entry(1933, "pg_stat_get_tuples_deleted", true, "s", "r", 20, &[26]),
            LiveTuples => backend_entry(2878, "pg_stat_get_live_tuples", true, "s", "r", 20, &[26]),
            DeadTuples => backend_entry(2879, "pg_stat_get_dead_tuples", true, "s", "r", 20, &[26]),
            TransactionTuplesInserted => backend_entry(3040, "pg_stat_get_xact_tuples_inserted", true, "v", "r", 20, &[26]),
            TransactionTuplesUpdated => backend_entry(3041, "pg_stat_get_xact_tuples_updated", true, "v", "r", 20, &[26]),
            TransactionTuplesHOTUpdated => backend_entry(3043, "pg_stat_get_xact_tuples_hot_updated", true, "v", "r", 20, &[26]),
            TransactionTuplesNewPageUpdated => backend_entry(6218, "pg_stat_get_xact_tuples_newpage_updated", true, "v", "r", 20, &[26]),
            TransactionTuplesDeleted => backend_entry(3042, "pg_stat_get_xact_tuples_deleted", true, "v", "r", 20, &[26]),
            ModificationsSinceAnalyze => backend_entry(3177, "pg_stat_get_mod_since_analyze", true, "s", "r", 20, &[26]),
            AnalyzeCount => backend_entry(3056, "pg_stat_get_analyze_count", true, "s", "r", 20, &[26]),
            LastAnalyzeTime => backend_entry(2783, "pg_stat_get_last_analyze_time", true, "s", "r", 1184, &[26]),
            TotalAnalyzeTime => backend_entry(6360, "pg_stat_get_total_analyze_time", true, "s", "r", 701, &[26]),
            AutoAnalyzeCount => backend_entry(3057, "pg_stat_get_autoanalyze_count", true, "s", "r", 20, &[26]),
            LastAutoAnalyzeTime => backend_entry(2784, "pg_stat_get_last_autoanalyze_time", true, "s", "r", 1184, &[26]),
            TotalAutoAnalyzeTime => backend_entry(6361, "pg_stat_get_total_autoanalyze_time", true, "s", "r", 701, &[26]),
            VacuumCount => backend_entry(3054, "pg_stat_get_vacuum_count", true, "s", "r", 20, &[26]),
            LastVacuumTime => backend_entry(2781, "pg_stat_get_last_vacuum_time", true, "s", "r", 1184, &[26]),
            TotalVacuumTime => backend_entry(6358, "pg_stat_get_total_vacuum_time", true, "s", "r", 701, &[26]),
            AutoVacuumCount => backend_entry(3055, "pg_stat_get_autovacuum_count", true, "s", "r", 20, &[26]),
            LastAutoVacuumTime => backend_entry(2782, "pg_stat_get_last_autovacuum_time", true, "s", "r", 1184, &[26]),
            TotalAutoVacuumTime => backend_entry(6359, "pg_stat_get_total_autovacuum_time", true, "s", "r", 701, &[26]),
            ResetTableCounters => backend_entry(3776, "pg_stat_reset_single_table_counters", true, "v", "s", 2278, &[26]),
            InsertsSinceVacuum => backend_entry(5053, "pg_stat_get_ins_since_vacuum", true, "s", "r", 20, &[26]),
            DatabaseBackendCount => backend_entry(1941, "pg_stat_get_db_numbackends", true, "s", "r", 23, &[26]),
            DatabaseTransactionCommit => backend_entry(1942, "pg_stat_get_db_xact_commit", true, "s", "r", 20, &[26]),
            DatabaseTransactionRollback => backend_entry(1943, "pg_stat_get_db_xact_rollback", true, "s", "r", 20, &[26]),
            DatabaseBlocksFetched => backend_entry(1944, "pg_stat_get_db_blocks_fetched", true, "s", "r", 20, &[26]),
            DatabaseBlocksHit => backend_entry(1945, "pg_stat_get_db_blocks_hit", true, "s", "r", 20, &[26]),
            DatabaseTuplesReturned => backend_entry(2758, "pg_stat_get_db_tuples_returned", true, "s", "r", 20, &[26]),
            DatabaseTuplesFetched => backend_entry(2759, "pg_stat_get_db_tuples_fetched", true, "s", "r", 20, &[26]),
            DatabaseTuplesInserted => backend_entry(2760, "pg_stat_get_db_tuples_inserted", true, "s", "r", 20, &[26]),
            DatabaseTuplesUpdated => backend_entry(2761, "pg_stat_get_db_tuples_updated", true, "s", "r", 20, &[26]),
            DatabaseTuplesDeleted => backend_entry(2762, "pg_stat_get_db_tuples_deleted", true, "s", "r", 20, &[26]),
            DatabaseBlockReadTime => backend_entry(2844, "pg_stat_get_db_blk_read_time", true, "s", "r", 701, &[26]),
            DatabaseBlockWriteTime => backend_entry(2845, "pg_stat_get_db_blk_write_time", true, "s", "r", 701, &[26]),
            DatabaseConflictTablespace => backend_entry(3065, "pg_stat_get_db_conflict_tablespace", true, "s", "r", 20, &[26]),
            DatabaseConflictLock => backend_entry(3066, "pg_stat_get_db_conflict_lock", true, "s", "r", 20, &[26]),
            DatabaseConflictSnapshot => backend_entry(3067, "pg_stat_get_db_conflict_snapshot", true, "s", "r", 20, &[26]),
            DatabaseConflictBufferPin => backend_entry(3068, "pg_stat_get_db_conflict_bufferpin", true, "s", "r", 20, &[26]),
            DatabaseConflictStartupDeadlock => backend_entry(3069, "pg_stat_get_db_conflict_startup_deadlock", true, "s", "r", 20, &[26]),
            DatabaseConflictAll => backend_entry(3070, "pg_stat_get_db_conflict_all", true, "s", "r", 20, &[26]),
            DatabaseStatisticsResetTime => backend_entry(3074, "pg_stat_get_db_stat_reset_time", true, "s", "r", 1184, &[26]),
            DatabaseTempFiles => backend_entry(3150, "pg_stat_get_db_temp_files", true, "s", "r", 20, &[26]),
            DatabaseTempBytes => backend_entry(3151, "pg_stat_get_db_temp_bytes", true, "s", "r", 20, &[26]),
            DatabaseDeadlocks => backend_entry(3152, "pg_stat_get_db_deadlocks", true, "s", "r", 20, &[26]),
            DatabaseChecksumFailures => backend_entry(3426, "pg_stat_get_db_checksum_failures", true, "s", "r", 20, &[26]),
            DatabaseChecksumLastFailure => backend_entry(3428, "pg_stat_get_db_checksum_last_failure", true, "s", "r", 1184, &[26]),
            DatabaseSessionTime => backend_entry(6185, "pg_stat_get_db_session_time", true, "s", "r", 701, &[26]),
            DatabaseActiveTime => backend_entry(6186, "pg_stat_get_db_active_time", true, "s", "r", 701, &[26]),
            DatabaseIdleInTransactionTime => backend_entry(6187, "pg_stat_get_db_idle_in_transaction_time", true, "s", "r", 701, &[26]),
            DatabaseSessions => backend_entry(6188, "pg_stat_get_db_sessions", true, "s", "r", 20, &[26]),
            DatabaseSessionsAbandoned => backend_entry(6189, "pg_stat_get_db_sessions_abandoned", true, "s", "r", 20, &[26]),
            DatabaseSessionsFatal => backend_entry(6190, "pg_stat_get_db_sessions_fatal", true, "s", "r", 20, &[26]),
            DatabaseSessionsKilled => backend_entry(6191, "pg_stat_get_db_sessions_killed", true, "s", "r", 20, &[26]),
            DatabaseConflictLogicalSlot => backend_entry(6309, "pg_stat_get_db_conflict_logicalslot", true, "s", "r", 20, &[26]),
            DatabaseParallelWorkersToLaunch => backend_entry(6355, "pg_stat_get_db_parallel_workers_to_launch", true, "s", "r", 20, &[26]),
            DatabaseParallelWorkersLaunched => backend_entry(6356, "pg_stat_get_db_parallel_workers_launched", true, "s", "r", 20, &[26]),
            ResetDatabaseCounters => backend_entry(2274, "pg_stat_reset", false, "v", "s", 2278, &[]),
            ResetSLRU => statistics_reset(2307, "pg_stat_reset_slru"),
            CheckpointerCountTimed => backend_entry(2769, "pg_stat_get_checkpointer_num_timed", true, "s", "r", 20, &[]),
            CheckpointerCountRequested => backend_entry(2770, "pg_stat_get_checkpointer_num_requested", true, "s", "r", 20, &[]),
            CheckpointerBuffersWritten => backend_entry(2771, "pg_stat_get_checkpointer_buffers_written", true, "s", "r", 20, &[]),
            BackgroundWriterBufferWrittenClean => backend_entry(2772, "pg_stat_get_bgwriter_buf_written_clean", true, "s", "r", 20, &[]),
            BackgroundWriterMaxWrittenClean => backend_entry(2773, "pg_stat_get_bgwriter_maxwritten_clean", true, "s", "r", 20, &[]),
            BufferAllocations => backend_entry(2859, "pg_stat_get_buf_alloc", true, "s", "r", 20, &[]),
            BackgroundWriterStatisticsResetTime => backend_entry(3075, "pg_stat_get_bgwriter_stat_reset_time", true, "s", "r", 1184, &[]),
            CheckpointerWriteTime => backend_entry(3160, "pg_stat_get_checkpointer_write_time", true, "s", "r", 701, &[]),
            CheckpointerSyncTime => backend_entry(3161, "pg_stat_get_checkpointer_sync_time", true, "s", "r", 701, &[]),
            ResetShared => statistics_reset(3775, "pg_stat_reset_shared"),
            CheckpointerStatisticsResetTime => backend_entry(6314, "pg_stat_get_checkpointer_stat_reset_time", true, "s", "r", 1184, &[]),
            CheckpointerRestartPointsTimed => backend_entry(6327, "pg_stat_get_checkpointer_restartpoints_timed", true, "s", "r", 20, &[]),
            CheckpointerRestartPointsRequested => backend_entry(6328, "pg_stat_get_checkpointer_restartpoints_requested", true, "s", "r", 20, &[]),
            CheckpointerRestartPointsPerformed => backend_entry(6329, "pg_stat_get_checkpointer_restartpoints_performed", true, "s", "r", 20, &[]),
            CheckpointerSLRUWritten => backend_entry(6366, "pg_stat_get_checkpointer_slru_written", true, "s", "r", 20, &[]),
            CheckpointerCountPerformed => backend_entry(6377, "pg_stat_get_checkpointer_num_performed", true, "s", "r", 20, &[]),
            ResetBackendStatistics => backend_entry(6387, "pg_stat_reset_backend_stats", true, "v", "s", 2278, &[23]),
            ResetSubscriptionCounters => backend_entry(6232, "pg_stat_reset_subscription_stats", false, "v", "s", 2278, &[26]),
            DropReplicationSlot => backend_entry(3780, "pg_drop_replication_slot", true, "v", "u", 2278, &[19]),
            SyncReplicationSlots => backend_entry(6344, "pg_sync_replication_slots", true, "v", "u", 2278, &[]),
            ResetReplicationSlot => backend_entry(6170, "pg_stat_reset_replication_slot", false, "v", "s", 2278, &[25]),
        }
    };
}
pub(crate) use backend_routines;

macro_rules! declare_backend {
    ($($operation:ident => $signature:expr,)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
        pub enum BackendFunction {
            $($operation,)*
        }

        impl BackendFunction {
            pub(super) const ALL: &[Self] = &[$(Self::$operation,)*];

            pub const fn entry(self) -> BuiltinRoutineCatalogEntry {
                match self {
                    $(Self::$operation => $signature,)*
                }
            }
        }
    };
}
backend_routines!(declare_backend);

impl BackendFunction {
    pub(crate) fn default_arguments(self) -> &'static [crate::ScalarExpr] {
        match self {
            Self::ResetSLRU | Self::ResetShared => &RESET_TARGET,
            _ => &[],
        }
    }

    pub fn for_call(name: &str, binding: Option<&crate::ast::FunctionBinding>) -> Option<Self> {
        match binding {
            Some(binding) => match binding.dispatch {
                Some(crate::ast::FunctionDispatch::Backend(operation)) => Some(operation),
                _ => None,
            },
            None => Self::lookup(name),
        }
    }

    pub const fn modifies_origin_catalog(self) -> bool {
        matches!(
            self,
            Self::CreateReplicationOrigin | Self::DropReplicationOrigin
        )
    }

    pub fn by_oid(oid: i64) -> Option<Self> {
        Self::ALL.iter().copied().find(|op| op.entry().oid == oid)
    }

    pub fn lookup(name: &str) -> Option<Self> {
        super::lookup_catalog_name(name, |local| {
            Self::ALL
                .iter()
                .copied()
                .find(|op| op.entry().name == local)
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
    backend_entry(2230, "pg_stat_clear_snapshot", false, "v", "r", 2278, &[]);

// Both PostgreSQL statistics resets default to a typed NULL text target.
static RESET_TARGET: [crate::ScalarExpr; 1] = [crate::ScalarExpr::Literal(uqa_core::Value::Null)];

const fn statistics_reset(oid: i64, name: &'static str) -> BuiltinRoutineCatalogEntry {
    BuiltinRoutineCatalogEntry {
        argument_names: &["target"],
        default_arguments: RESET_TARGET.len(),
        argument_defaults: Some(concat!(
            "({CONST :consttype 25 :consttypmod -1 :constcollid 100 :constlen -1 ",
            ":constbyval false :constisnull true :location -1 :constvalue <>})"
        )),
        ..backend_entry(oid, name, false, "v", "s", 2278, &[25])
    }
}

const fn backend_entry(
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
    CatalogRecord::SLRU.entry(),
    CatalogRecord::RecoveryPrefetch.entry(),
    CatalogRecord::Archiver.entry(),
    CatalogRecord::IO.entry(),
    CatalogRecord::WAL.entry(),
    CatalogRecord::BackendIO.entry(),
    CatalogRecord::BackendWAL.entry(),
    CatalogRecord::SubscriptionWorkers.entry(),
    CatalogRecord::SubscriptionStats.entry(),
    CatalogRecord::WALSenders.entry(),
    CatalogRecord::WALReceiver.entry(),
    CatalogRecord::ReplicationSlots.entry(),
    CatalogRecord::ReplicationSlotStats.entry(),
    CatalogRecord::CreatePhysicalSlot.entry(),
    CatalogRecord::CreateLogicalSlot.entry(),
    CatalogRecord::AdvanceSlot.entry(),
    CatalogRecord::CopyPhysicalSlot.entry(),
    CatalogRecord::CopyPhysicalSlotTemporary.entry(),
    CatalogRecord::CopyLogicalSlot.entry(),
    CatalogRecord::CopyLogicalSlotTemporary.entry(),
    CatalogRecord::CopyLogicalSlotPlugin.entry(),
    CatalogRecord::Config.entry(),
    CatalogRecord::FileSettings.entry(),
    CatalogRecord::HBAFileRules.entry(),
    CatalogRecord::IdentFileMappings.entry(),
    CatalogRecord::Locks.entry(),
    CatalogRecord::PreparedTransactions.entry(),
    CatalogRecord::IdentifyObject.entry(),
    CatalogRecord::IdentifyObjectAsAddress.entry(),
    CatalogRecord::GetObjectAddress.entry(),
    CatalogRecord::MultiXactMembers.entry(),
    CatalogRecord::Activity.entry(),
    CatalogRecord::Progress.entry(),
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
