//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Cumulative statistics views, table functions and direct OUT records read
//! the same captured intervals and share their field order with the catalog.

mod io;

use super::{timestamp, CatalogContext};
use crate::catalog::{activity::BackendType, projection::helpers::rows::row};
use crate::cumulative::{blocks::BlockCounts, server::ResetTarget, StatisticsView};
use uqa_core::{io_usage::WALUsage, DecimalValue, RecordValue, Value};
use uqa_sql::catalog::{
    builtin_routines::BackendFunction as Op, record_function::CatalogRecord as Report,
    VirtualRelation,
};
use uqa_sql::{ResultRow, SQLError};

fn target(name: &str) -> Result<ResetTarget, SQLError> {
    let groups = ResetTarget::GROUPS;
    if let Some(&(group, _)) = groups.iter().find(|(_, label)| *label == name) {
        return Ok(group);
    }
    let ((_, last), others) = groups.split_last().expect("reset groups");
    let options = others
        .iter()
        .map(|(_, label)| format!("\"{label}\""))
        .collect::<Vec<_>>()
        .join(", ");
    Err(SQLError::Diagnostic {
        sqlstate: "22023".into(),
        message: format!("unrecognized reset target: \"{name}\""),
        detail: None,
        hint: Some(format!("Target must be {options}, or \"{last}\".")),
    })
}

fn pid(value: &Value) -> Result<Option<i32>, SQLError> {
    match value {
        Value::Null => Ok(None),
        &Value::Int(id) => i32::try_from(id)
            .map(Some)
            .map_err(|_| SQLError::Internal("invalid integer PID".into())),
        _ => Err(SQLError::Internal(
            "backend PID did not resolve to integer".into(),
        )),
    }
}

pub(super) fn scalar(
    stats: StatisticsView<'_>,
    op: Op,
    arguments: &[Value],
) -> Result<Option<Value>, SQLError> {
    match (op, arguments) {
        (Op::ResetBackendStatistics, [value]) => {
            let Some(pid) = pid(value)? else {
                return Ok(Some(Value::Null));
            };
            stats.reset_backend(pid);
        }
        (Op::ResetSLRU | Op::ResetShared, [value]) => {
            let name = match value {
                Value::Null => None,
                Value::Str(text) => Some(text.as_str()),
                _ => {
                    return Err(SQLError::Internal(
                        "statistics reset group did not resolve to text".into(),
                    ))
                }
            };
            if op == Op::ResetSLRU {
                stats.reset_slru(name);
            } else {
                stats.reset_shared(name.map(target).transpose()?);
            }
        }
        (_, []) => return Ok(counter(stats, op)),
        _ => return Ok(None),
    }
    Ok(Some(Value::Void))
}

fn counter(stats: StatisticsView<'_>, op: Op) -> Option<Value> {
    Some(match op {
        Op::BackgroundWriterBufferWrittenClean => Value::Int(stats.writer().counts.clean),
        Op::BackgroundWriterMaxWrittenClean => Value::Int(stats.writer().counts.max_written),
        Op::BufferAllocations => Value::Int(stats.writer().counts.allocations),
        Op::BackgroundWriterStatisticsResetTime => timestamp(stats.writer().reset),
        Op::CheckpointerCountRequested => Value::Int(stats.checkpoints().requested),
        Op::CheckpointerCountPerformed => Value::Int(stats.checkpoints().performed),
        Op::CheckpointerStatisticsResetTime => timestamp(stats.checkpoints().reset),
        Op::CheckpointerCountTimed => Value::Int(stats.checkpoints().timed),
        Op::CheckpointerRestartPointsRequested => {
            Value::Int(stats.checkpoints().restartpoints_requested)
        }
        Op::CheckpointerRestartPointsTimed => Value::Int(stats.checkpoints().restartpoints_timed),
        Op::CheckpointerRestartPointsPerformed => {
            Value::Int(stats.checkpoints().restartpoints_performed)
        }
        Op::CheckpointerBuffersWritten => Value::Int(stats.checkpoints().buffers_written),
        Op::CheckpointerSLRUWritten => Value::Int(stats.checkpoints().slru_written),
        Op::CheckpointerWriteTime => super::milliseconds(stats.checkpoints().write_time),
        Op::CheckpointerSyncTime => super::milliseconds(stats.checkpoints().sync_time),
        _ => return None,
    })
}

fn number(bytes: i128) -> Value {
    Value::Decimal(DecimalValue::from_i128(bytes).expect("unsigned byte count fits NUMERIC"))
}

fn wal(usage: WALUsage, reset: Option<i64>) -> Vec<Value> {
    vec![
        Value::Int(usage.records.cast_signed()),
        Value::Int(usage.full_page_images.cast_signed()),
        number(i128::from(usage.bytes)),
        Value::Int(usage.buffers_full.cast_signed()),
        reset.map_or(Value::Null, timestamp),
    ]
}

fn archive(event: Option<crate::cumulative::server::ArchiveEvent>) -> [Value; 2] {
    event.map_or([Value::Null, Value::Null], |e| {
        [Value::Str(e.file), timestamp(e.at)]
    })
}

fn single(
    stats: StatisticsView<'_>,
    report: Report,
    argument: Option<&Value>,
) -> Result<Option<Vec<Value>>, SQLError> {
    match (report, argument) {
        (Report::SubscriptionStats, Some(value)) => {
            super::subscriptions::counters(stats, report, value)
        }
        (Report::Archiver, None) => {
            let group = stats.archiver();
            let a = group.counts;
            let [last_file, last_time] = archive(a.last_archive);
            let [failed_file, failed_time] = archive(a.last_failure);
            Ok(Some(vec![
                Value::Int(a.archived),
                last_file,
                last_time,
                Value::Int(a.failed),
                failed_file,
                failed_time,
                timestamp(group.reset),
            ]))
        }
        (Report::WAL, None) => {
            let group = stats.wal();
            Ok(Some(wal(group.counts, Some(group.reset))))
        }
        (Report::BackendWAL, Some(value)) => Ok(pid(value)?
            .and_then(|pid| stats.backend(pid))
            .map(|active| wal(active.wal, active.reset))),
        _ => Err(SQLError::Internal(
            "unexpected scalar statistics signature".into(),
        )),
    }
}

pub(in crate::catalog) fn required(
    stats: Option<StatisticsView<'_>>,
) -> Result<StatisticsView<'_>, SQLError> {
    stats.ok_or_else(|| SQLError::Internal("statistics report requires a database session".into()))
}

pub(crate) fn record(
    stats: Option<StatisticsView<'_>>,
    report: Report,
    arguments: &[Value],
) -> Result<Value, SQLError> {
    Ok(record_value(
        report,
        single(required(stats)?, report, arguments.first())?,
    ))
}

pub(crate) fn record_value(report: Report, values: Option<Vec<Value>>) -> Value {
    let Some(values) = values else {
        return Value::Null;
    };
    Value::Record(RecordValue::new(
        report
            .output_names()
            .iter()
            .map(|name| (*name).to_owned())
            .zip(values)
            .collect(),
    ))
}

type Rows = Box<dyn Iterator<Item = Vec<Value>> + Send>;

fn records(
    stats: StatisticsView<'_>,
    report: Report,
    argument: Option<&Value>,
) -> Result<Rows, SQLError> {
    Ok(match (report, argument) {
        (Report::SubscriptionWorkers, Some(value)) => {
            Box::new(super::subscriptions::workers(stats, report, value)?)
        }
        (Report::SLRU, None) => Box::new(stats.slru_groups().map(|(name, interval)| {
            let c = interval.counts;
            vec![
                Value::Str(name.into()),
                Value::Int(c.zeroed),
                Value::Int(c.hits),
                Value::Int(c.reads),
                Value::Int(c.writes),
                Value::Int(c.exists),
                Value::Int(c.flushes),
                Value::Int(c.truncates),
                timestamp(interval.reset),
            ]
        })),
        (Report::RecoveryPrefetch, None) => {
            let interval = stats.prefetch();
            let c = interval.counts;
            Box::new(std::iter::once(vec![
                timestamp(interval.reset),
                Value::Int(c.prefetch),
                Value::Int(c.hits),
                Value::Int(c.skip_init),
                Value::Int(c.skip_new),
                Value::Int(c.skip_fpw),
                Value::Int(c.skip_repeat),
                Value::Int(i64::from(c.wal_distance)),
                Value::Int(i64::from(c.block_distance)),
                Value::Int(i64::from(c.io_depth)),
            ]))
        }
        (Report::IO, None) => {
            let group = stats.io();
            Box::new(BackendType::ALL.iter().flat_map(move |&kind| {
                io::rows(
                    kind,
                    group.counts.get(&kind).copied().unwrap_or_default(),
                    Some(group.reset),
                )
            }))
        }
        (Report::BackendIO, Some(value)) => {
            let backend = pid(value)?.and_then(|pid| stats.backend(pid));
            Box::new(
                backend
                    .into_iter()
                    .flat_map(|active| io::rows(active.kind, active.blocks, active.reset)),
            )
        }
        _ => {
            let values = single(stats, report, argument)?
                .unwrap_or_else(|| vec![Value::Null; report.output_names().len()]);
            Box::new(std::iter::once(values))
        }
    })
}

pub(crate) fn stream(
    stats: Option<StatisticsView<'_>>,
    report: Report,
    arguments: &[(Option<String>, Value)],
) -> Result<crate::PhysicalProjectRows, SQLError> {
    let records = records(
        required(stats)?,
        report,
        arguments.first().map(|(_, value)| value),
    )?;
    Ok(crate::SQLRowStream::new(
        records.map(|values| Ok(crate::PhysicalRow::from_values(values))),
    ))
}

pub(in crate::catalog::projection) fn rows(
    context: &CatalogContext<'_>,
    relation: VirtualRelation,
) -> Result<Option<Vec<ResultRow>>, SQLError> {
    if let Some(report) = relation.statistics_record() {
        let records = records(required(context.session.statistics())?, report, None)?;
        return Ok(Some(
            records
                .map(|values| row(report.output_names().iter().copied().zip(values)))
                .collect(),
        ));
    }
    let operations = relation.server_counters();
    if operations.is_empty() {
        return Ok(None);
    }
    let stats = required(context.session.statistics())?;
    let values = operations.iter().map(|&(label, op)| {
        (
            label,
            counter(stats, op).expect("registered scalar statistic"),
        )
    });
    Ok(Some(vec![row(values)]))
}
