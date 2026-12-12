//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Cumulative and not-yet-reported routine statistics, keyed by the retained `pg_proc` identity.

use super::helpers::{oids::oid_argument, rows::timestamp};
use crate::catalog::context::CatalogContext;
use crate::cumulative::FunctionUsage;
use uqa_core::Value;
use uqa_sql::catalog::builtin_routines::BackendFunction;
use uqa_sql::semantics::runtime_scalars::no_scalar_arguments;
use uqa_sql::SQLError;

impl FunctionUsage {
    fn total_time(self) -> Value {
        Value::Float(self.total.as_secs_f64() * 1000.0)
    }

    fn self_time(self) -> Value {
        Value::Float(self.own.as_secs_f64() * 1000.0)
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
        _ => stats.function(oid),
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

pub(super) fn rows(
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
