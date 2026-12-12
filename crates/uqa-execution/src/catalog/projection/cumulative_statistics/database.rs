//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The database views and scalar accessors read the same typed report.

use super::{milliseconds, timestamp, CatalogContext};
use crate::catalog::projection::helpers::rows::{catalog_usize, row};
use crate::cumulative::{database::DatabaseUsage, StatisticsView};
use uqa_core::Value;
use uqa_sql::{
    catalog::{
        builtin_routines::BackendFunction as Op, databases::BOOTSTRAP_DATABASES, VirtualRelation,
    },
    ResultRow, SQLError,
};

fn metric(operation: Op, usage: impl FnOnce() -> DatabaseUsage) -> Option<Value> {
    Some(match operation {
        Op::DatabaseTransactionCommit => Value::Int(usage().commits),
        Op::DatabaseTransactionRollback => Value::Int(usage().rollbacks),
        Op::DatabaseBlocksFetched => Value::Int(usage().blocks.fetched()),
        Op::DatabaseBlocksHit => Value::Int(usage().blocks.hits),
        Op::DatabaseTuplesReturned => Value::Int(usage().accesses.returned),
        Op::DatabaseTuplesFetched => Value::Int(usage().accesses.fetched),
        Op::DatabaseTuplesInserted => Value::Int(usage().tuples.inserted),
        Op::DatabaseTuplesUpdated => Value::Int(usage().tuples.updated),
        Op::DatabaseTuplesDeleted => Value::Int(usage().tuples.deleted),
        Op::DatabaseConflictAll => Value::Int(usage().conflicts.total()),
        Op::DatabaseTempFiles => Value::Int(usage().temp_files),
        Op::DatabaseTempBytes => Value::Int(usage().temp_bytes),
        Op::DatabaseDeadlocks => Value::Int(usage().deadlocks),
        Op::DatabaseChecksumFailures => Value::Int(usage().checksum_failures),
        Op::DatabaseChecksumLastFailure => {
            usage().checksum_last_failure.map_or(Value::Null, timestamp)
        }
        Op::DatabaseBlockReadTime => milliseconds(usage().blocks.read_time),
        Op::DatabaseBlockWriteTime => milliseconds(usage().block_write),
        Op::DatabaseSessionTime => milliseconds(usage().session),
        Op::DatabaseActiveTime => milliseconds(usage().active),
        Op::DatabaseIdleInTransactionTime => milliseconds(usage().idle_in_transaction),
        Op::DatabaseSessions => Value::Int(usage().sessions),
        Op::DatabaseSessionsAbandoned => Value::Int(usage().sessions_abandoned),
        Op::DatabaseSessionsFatal => Value::Int(usage().sessions_fatal),
        Op::DatabaseSessionsKilled => Value::Int(usage().sessions_killed),
        Op::DatabaseParallelWorkersToLaunch => Value::Int(usage().workers_requested),
        Op::DatabaseParallelWorkersLaunched => Value::Int(usage().workers_launched),
        Op::DatabaseStatisticsResetTime => usage().reset.map_or(Value::Null, timestamp),
        Op::DatabaseConflictTablespace => Value::Int(usage().conflicts.tablespace),
        Op::DatabaseConflictLock => Value::Int(usage().conflicts.lock),
        Op::DatabaseConflictSnapshot => Value::Int(usage().conflicts.snapshot),
        Op::DatabaseConflictBufferPin => Value::Int(usage().conflicts.buffer_pin),
        Op::DatabaseConflictStartupDeadlock => Value::Int(usage().conflicts.deadlock),
        Op::DatabaseConflictLogicalSlot => Value::Int(usage().conflicts.logical_slot),
        _ => return None,
    })
}

pub(super) fn scalar(
    context: &CatalogContext<'_>,
    stats: StatisticsView<'_>,
    function: Op,
    oid: u32,
) -> Result<Option<Value>, SQLError> {
    if function == Op::DatabaseBackendCount {
        return Ok(Some(Value::Int(catalog_usize(
            context
                .locks
                .database_backends(context.session.backend_session_id())?
                .count(oid),
            function.entry().name,
        )?)));
    }
    Ok(metric(function, || stats.database_usage(oid)))
}

const DATABASE: &[(&str, Op)] = &[
    ("xact_commit", Op::DatabaseTransactionCommit),
    ("xact_rollback", Op::DatabaseTransactionRollback),
    ("blks_hit", Op::DatabaseBlocksHit),
    ("tup_returned", Op::DatabaseTuplesReturned),
    ("tup_fetched", Op::DatabaseTuplesFetched),
    ("tup_inserted", Op::DatabaseTuplesInserted),
    ("tup_updated", Op::DatabaseTuplesUpdated),
    ("tup_deleted", Op::DatabaseTuplesDeleted),
    ("conflicts", Op::DatabaseConflictAll),
    ("temp_files", Op::DatabaseTempFiles),
    ("temp_bytes", Op::DatabaseTempBytes),
    ("deadlocks", Op::DatabaseDeadlocks),
    ("checksum_failures", Op::DatabaseChecksumFailures),
    ("checksum_last_failure", Op::DatabaseChecksumLastFailure),
    ("blk_read_time", Op::DatabaseBlockReadTime),
    ("blk_write_time", Op::DatabaseBlockWriteTime),
    ("session_time", Op::DatabaseSessionTime),
    ("active_time", Op::DatabaseActiveTime),
    (
        "idle_in_transaction_time",
        Op::DatabaseIdleInTransactionTime,
    ),
    ("sessions", Op::DatabaseSessions),
    ("sessions_abandoned", Op::DatabaseSessionsAbandoned),
    ("sessions_fatal", Op::DatabaseSessionsFatal),
    ("sessions_killed", Op::DatabaseSessionsKilled),
    (
        "parallel_workers_to_launch",
        Op::DatabaseParallelWorkersToLaunch,
    ),
    (
        "parallel_workers_launched",
        Op::DatabaseParallelWorkersLaunched,
    ),
    ("stats_reset", Op::DatabaseStatisticsResetTime),
];

const CONFLICTS: &[(&str, Op)] = &[
    ("confl_tablespace", Op::DatabaseConflictTablespace),
    ("confl_lock", Op::DatabaseConflictLock),
    ("confl_snapshot", Op::DatabaseConflictSnapshot),
    ("confl_bufferpin", Op::DatabaseConflictBufferPin),
    ("confl_deadlock", Op::DatabaseConflictStartupDeadlock),
    ("confl_active_logicalslot", Op::DatabaseConflictLogicalSlot),
];

pub(in crate::catalog::projection) fn rows(
    context: &CatalogContext<'_>,
    relation: VirtualRelation,
) -> Result<Vec<ResultRow>, SQLError> {
    let Some(stats) = context.session.statistics() else {
        return Ok(Vec::new());
    };
    let include_shared = relation == VirtualRelation::PgStatDatabase;
    let backends = include_shared
        .then(|| {
            context
                .locks
                .database_backends(context.session.backend_session_id())
        })
        .transpose()?;
    let shared = include_shared.then_some((0, None));
    shared
        .into_iter()
        .chain(BOOTSTRAP_DATABASES.iter().map(|d| (d.oid, Some(d.name))))
        .map(|(oid, name)| {
            let mut result = row([
                ("datid", Value::Int(i64::from(oid))),
                (
                    "datname",
                    name.map_or(Value::Null, |name| Value::Str(name.into())),
                ),
            ]);
            let usage = stats.database_usage(oid);
            let columns = if let Some(backends) = &backends {
                // The shared row has no connections, including backends without a database.
                let count = name.map_or(0, |_| backends.count(oid));
                result.insert(
                    "numbackends".into(),
                    Value::Int(catalog_usize(count, "numbackends")?),
                );
                result.insert("blks_read".into(), Value::Int(usage.blocks.reads));
                DATABASE
            } else {
                CONFLICTS
            };
            for &(column, operation) in columns {
                let value = metric(operation, || usage).ok_or_else(|| {
                    SQLError::Internal(format!(
                        "{} is not a database counter",
                        operation.entry().name
                    ))
                })?;
                result.insert(column.into(), value);
            }
            Ok(result)
        })
        .collect()
}
