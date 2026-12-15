//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Read pending or published statistics through the selected catalog operation and object OID.

pub(super) mod database;
pub(super) mod relations;
pub(crate) mod server;
pub(super) mod subscriptions;

use super::helpers::{oids::oid_argument, rows::timestamp};
use crate::catalog::context::CatalogContext;
use crate::cumulative::{relations::MaintenanceUsage, FunctionUsage};
use uqa_core::Value;
use uqa_sql::catalog::builtin_routines::BackendFunction;
use uqa_sql::semantics::runtime_scalars::no_scalar_arguments;
use uqa_sql::SQLError;

fn milliseconds(duration: std::time::Duration) -> Value {
    Value::Float(duration.as_secs_f64() * 1000.0)
}

impl MaintenanceUsage {
    fn total_time(self) -> Value {
        Value::Float(self.elapsed_ms as f64)
    }
}

impl FunctionUsage {
    fn total_time(self) -> Value {
        milliseconds(self.total)
    }

    fn self_time(self) -> Value {
        milliseconds(self.own)
    }
}

pub(crate) fn scalar(
    context: &CatalogContext<'_>,
    function: BackendFunction,
    arguments: &[Value],
) -> Result<Value, SQLError> {
    use BackendFunction as Op;
    let name = function.entry().name;
    let stats = context
        .session
        .statistics()
        .ok_or_else(|| SQLError::Internal(format!("{name} requires a database session")))?;
    match function {
        Op::ResetSubscriptionCounters => {
            let selected = subscriptions::subscription_oid(name, arguments)?;
            if selected == Some(0) {
                return Err(SQLError::Routine {
                    sqlstate: "22023".into(),
                    message: "invalid subscription OID 0".into(),
                });
            }
            let catalog = context.catalog_read_view();
            stats.reset_subscriptions(
                catalog
                    .snapshot()
                    .definitions
                    .subscriptions
                    .iter()
                    .map(|(_, sub)| sub.oid.get())
                    .filter(|&oid| selected.is_none_or(|selected| oid == selected)),
            );
            return Ok(Value::Void);
        }
        Op::ResetDatabaseCounters => {
            no_scalar_arguments(name, arguments)?;
            stats.reset_database();
            return Ok(Value::Void);
        }
        Op::ForceStatisticsFlush => {
            no_scalar_arguments(name, arguments)?;
            stats.force_next_flush();
            return Ok(Value::Void);
        }
        Op::StatisticsSnapshotTimestamp => {
            no_scalar_arguments(name, arguments)?;
            return Ok(stats.snapshot_timestamp().map_or(Value::Null, timestamp));
        }
        _ => {}
    }
    if let Some(value) = server::scalar(stats, function, arguments)? {
        return Ok(value);
    }
    let Some(oid) = oid_argument(name, arguments)? else {
        return Ok(Value::Null);
    };
    let usage = match function {
        Op::ResetFunctionCounters => {
            stats.reset_function(oid);
            return Ok(Value::Void);
        }
        Op::TransactionFunctionCalls
        | Op::TransactionFunctionTotalTime
        | Op::TransactionFunctionSelfTime => stats.pending_function(oid),
        Op::FunctionCalls | Op::FunctionTotalTime | Op::FunctionSelfTime => stats.function(oid),
        _ => {
            let oid = u32::try_from(oid)
                .map_err(|_| SQLError::TypeMismatch(format!("{name} requires an oid")))?;
            if let Some(value) = database::scalar(context, stats, function, oid)? {
                return Ok(value);
            }
            return relation_value(context, stats, function, oid);
        }
    };
    let Some(usage) = usage else {
        return Ok(Value::Null);
    };
    match function {
        Op::FunctionCalls | Op::TransactionFunctionCalls => Ok(Value::Int(usage.calls)),
        Op::FunctionTotalTime | Op::TransactionFunctionTotalTime => Ok(usage.total_time()),
        Op::FunctionSelfTime | Op::TransactionFunctionSelfTime => Ok(usage.self_time()),
        _ => Err(SQLError::Internal(format!(
            "{name} is not a function counter"
        ))),
    }
}

fn relation_value(
    context: &CatalogContext<'_>,
    stats: crate::cumulative::StatisticsView<'_>,
    operation: BackendFunction,
    oid: u32,
) -> Result<Value, SQLError> {
    use BackendFunction as Op;
    let current = || stats.pending_tuples(oid, context.session.active_tuples(oid));
    Ok(Value::Int(match operation {
        Op::ResetTableCounters => {
            stats.reset_relation(oid);
            return Ok(Value::Void);
        }
        Op::BlocksFetched => stats.relation(oid).blocks.fetched(),
        Op::BlocksHit => stats.relation(oid).blocks.hits,
        Op::ScanCount => stats.relation(oid).access.scans,
        Op::LastScan => return Ok(stats.relation(oid).last_scan.map_or(Value::Null, timestamp)),
        Op::TuplesReturned => stats.relation(oid).access.returned,
        Op::TuplesFetched => stats.relation(oid).access.fetched,
        Op::TransactionScanCount => stats.pending_access(oid).scans,
        Op::TransactionTuplesReturned => stats.pending_access(oid).returned,
        Op::TransactionTuplesFetched => stats.pending_access(oid).fetched,
        Op::TransactionTuplesInserted => current().inserted,
        Op::TransactionTuplesUpdated => current().updated,
        Op::TransactionTuplesHOTUpdated => current().heap_only,
        Op::TransactionTuplesNewPageUpdated => current().new_page,
        Op::TransactionTuplesDeleted => current().deleted,
        Op::TuplesInserted => stats.relation(oid).tuples.inserted,
        Op::TuplesUpdated => stats.relation(oid).tuples.updated,
        Op::TuplesHOTUpdated => stats.relation(oid).tuples.heap_only,
        Op::TuplesNewPageUpdated => stats.relation(oid).tuples.new_page,
        Op::TuplesDeleted => stats.relation(oid).tuples.deleted,
        Op::AnalyzeCount => stats.relation(oid).analyze.count,
        Op::LastAnalyzeTime => {
            return Ok(stats
                .relation(oid)
                .analyze
                .last
                .map_or(Value::Null, timestamp))
        }
        Op::TotalAnalyzeTime => return Ok(stats.relation(oid).analyze.total_time()),
        Op::AutoAnalyzeCount => stats.relation(oid).autoanalyze.count,
        Op::LastAutoAnalyzeTime => {
            return Ok(stats
                .relation(oid)
                .autoanalyze
                .last
                .map_or(Value::Null, timestamp))
        }
        Op::TotalAutoAnalyzeTime => return Ok(stats.relation(oid).autoanalyze.total_time()),
        Op::VacuumCount => stats.relation(oid).vacuum.count,
        Op::LastVacuumTime => {
            return Ok(stats
                .relation(oid)
                .vacuum
                .last
                .map_or(Value::Null, timestamp))
        }
        Op::TotalVacuumTime => return Ok(stats.relation(oid).vacuum.total_time()),
        Op::AutoVacuumCount => stats.relation(oid).autovacuum.count,
        Op::LastAutoVacuumTime => {
            return Ok(stats
                .relation(oid)
                .autovacuum
                .last
                .map_or(Value::Null, timestamp))
        }
        Op::TotalAutoVacuumTime => return Ok(stats.relation(oid).autovacuum.total_time()),
        Op::LiveTuples => stats.relation(oid).live,
        Op::DeadTuples => stats.relation(oid).dead,
        Op::ModificationsSinceAnalyze => stats.relation(oid).modified,
        Op::InsertsSinceVacuum => stats.relation(oid).inserted_since_vacuum,
        _ => {
            return Err(SQLError::Internal(format!(
                "{} is not a relation statistic",
                operation.entry().name
            )))
        }
    }))
}

pub(super) fn function_rows(
    catalog: &crate::catalog::CatalogReadView,
    session: &dyn crate::catalog::services::CatalogSession,
    relation: super::VirtualRelation,
) -> Result<Vec<uqa_sql::ResultRow>, SQLError> {
    use super::helpers::{oids::split_schema_name, rows::row};
    use uqa_sql::catalog::languages::RoutineLanguage;
    let Some(statistics) = session.statistics() else {
        return Ok(Vec::new());
    };
    let mut result = Vec::new();
    for routine in catalog
        .snapshot()
        .definitions
        .sql_user_functions
        .values()
        .flatten()
    {
        session.check_interrupt()?;
        if routine.def.language == RoutineLanguage::Internal {
            continue;
        }
        let oid = super::user_routine_catalog_oid(routine)?;
        let usage = if relation == super::VirtualRelation::PgStatXactUserFunctions {
            statistics.pending_function(oid)
        } else {
            statistics.function(oid)
        };
        let Some(usage) = usage else {
            continue;
        };
        let (schema, name) = split_schema_name(&routine.def.name)?;
        result.push(row([
            ("funcid", Value::Int(oid)),
            ("schemaname", Value::Str(schema)),
            ("funcname", Value::Str(name)),
            ("calls", Value::Int(usage.calls)),
            ("total_time", usage.total_time()),
            ("self_time", usage.self_time()),
        ]));
    }
    Ok(result)
}
