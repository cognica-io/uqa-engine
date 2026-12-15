//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Live WAL reports. The replication view joins senders by PID to the
//! observer's transaction-scoped activity snapshot, as in `PostgreSQL`.

use super::{can_read_details, statuses, text, CatalogContext, CatalogReadView};
use crate::catalog::{
    activity::{
        wal::{Receiver, WALSenderProgress},
        BackendConnection,
    },
    projection::{cumulative_statistics::server::record_value, row, timestamp},
};
use std::{num::NonZeroU32, time::Duration};
use uqa_core::{memory::ProductionControl, LogSequenceNumber, TemporalValue, Value};
use uqa_sql::{
    catalog::{
        record_function::CatalogRecord as Report,
        wal_activity::{ReceiverField, SenderField, SENDER_ACTIVITY},
        VirtualRelation,
    },
    ResultRow, SQLError,
};

// PostgreSQL returns the bits of a TimeLineID in a signed int4 datum.
fn timeline(id: NonZeroU32) -> Value {
    Value::Int(id.get().cast_signed().into())
}

fn position(value: Option<LogSequenceNumber>) -> Value {
    value.map_or(Value::Null, Value::LogSequenceNumber)
}

fn lag(value: Option<Duration>) -> Value {
    value.map_or(Value::Null, |elapsed| {
        Value::Temporal(TemporalValue::Interval {
            months: 0,
            days: 0,
            micros: i64::try_from(elapsed.as_micros()).unwrap_or(i64::MAX),
        })
    })
}

struct Sender {
    pid: i32,
    streaming: Option<WALSenderProgress>,
    details: bool,
}

impl Sender {
    fn field(&self, field: SenderField) -> Value {
        use SenderField as F;
        let progress = self.streaming.unwrap_or_default();
        match field {
            F::PID => Value::Int(self.pid.into()),
            _ if !self.details => Value::Null,
            F::State => text(
                self.streaming
                    .map_or("backup", |stream| stream.state.name()),
            ),
            F::Sent => position(progress.sent),
            F::Write => position(progress.written),
            F::Flush => position(progress.flushed),
            F::Replay => position(progress.replayed),
            F::WriteLag => lag(progress.write_lag),
            F::FlushLag => lag(progress.flush_lag),
            F::ReplayLag => lag(progress.replay_lag),
            F::Priority => Value::Int(progress.sync.fields().0.into()),
            F::SyncState => text(progress.sync.fields().1),
            F::ReplyTime => progress.reply_time.map_or(Value::Null, timestamp),
        }
    }
}

fn senders(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
) -> Result<Vec<Sender>, SQLError> {
    let details = can_read_details(context, catalog)(None);
    Ok(context
        .locks
        .backend_activity(None)?
        .iter()
        .filter_map(|backend| {
            let streaming = match &backend.activity.status.connection {
                BackendConnection::PhysicalBackup(_) => None,
                BackendConnection::WALSender(sender) => Some(sender.progress),
                _ => return None,
            };
            Some(Sender {
                pid: backend.pid,
                streaming,
                details,
            })
        })
        .collect())
}

impl Receiver {
    fn field(&self, field: ReceiverField, pid: i32, details: bool) -> Value {
        use ReceiverField as F;
        let source = &self.source;
        let progress = self.progress;
        match field {
            F::PID => Value::Int(pid.into()),
            _ if !details => Value::Null,
            F::Status => text(progress.state.name()),
            F::Start => Value::LogSequenceNumber(source.start),
            F::StartTimeline => timeline(source.timeline),
            F::Written => position(progress.written),
            F::Flushed => position(progress.flushed),
            F::Timeline => progress.timeline.map_or(Value::Null, timeline),
            F::LastSent => progress.last_sent.map_or(Value::Null, timestamp),
            F::LastReceived => progress.last_received.map_or(Value::Null, timestamp),
            F::LatestEnd => position(progress.latest_end),
            F::LatestEndTime => progress.latest_end_time.map_or(Value::Null, timestamp),
            F::Slot => source.slot.map_or(Value::Null, |name| text(name.as_str())),
            F::Host => text(&source.host),
            F::Port => Value::Int(source.port.into()),
            F::ConnectionInfo => Value::Str(source.connection_info()),
        }
    }
}

fn receiver(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
) -> Result<Option<Vec<Value>>, SQLError> {
    let details = can_read_details(context, catalog)(None);
    Ok(context
        .locks
        .backend_activity(None)?
        .iter()
        .find_map(|backend| {
            let BackendConnection::WALReceiver(receiver) = &backend.activity.status.connection
            else {
                return None;
            };
            Some(
                ReceiverField::OUTPUT
                    .iter()
                    .map(|&field| receiver.field(field, backend.pid, details))
                    .collect(),
            )
        }))
}

pub(crate) fn record(context: &CatalogContext<'_>) -> Result<Value, SQLError> {
    Ok(record_value(
        Report::WALReceiver,
        receiver(context, &context.catalog_read_view())?,
    ))
}

pub fn stream(
    context: &CatalogContext<'_>,
    report: Report,
    control: &ProductionControl<'_>,
) -> Result<crate::PhysicalProjectRows, SQLError> {
    control.check()?;
    let catalog = context.catalog_read_view();
    if report == Report::WALReceiver {
        let values = receiver(context, &catalog)?
            .unwrap_or_else(|| vec![Value::Null; ReceiverField::OUTPUT.len()]);
        return Ok(crate::SQLRowStream::new(std::iter::once(Ok(
            crate::PhysicalRow::from_values(values),
        ))));
    }
    let live = senders(context, &catalog)?;
    let held = control.reserve(std::mem::size_of_val(live.as_slice()))?;
    let resources = control.capture();
    Ok(crate::SQLRowStream::new(live.into_iter().map(
        move |sender| {
            let _held = &held;
            resources.control().check()?;
            Ok(crate::PhysicalRow::from_values(
                SenderField::OUTPUT
                    .iter()
                    .map(|&field| sender.field(field))
                    .collect(),
            ))
        },
    )))
}

pub(in crate::catalog::projection) fn rows(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
    relation: VirtualRelation,
) -> Result<Option<Vec<ResultRow>>, SQLError> {
    match relation {
        VirtualRelation::PgStatReplication => {
            let snapshot: std::collections::HashMap<_, _> = statuses(context, catalog, None)?
                .into_iter()
                .map(|status| (status.pid, status))
                .collect();
            let live = senders(context, catalog)?;
            Ok(Some(
                live.iter()
                    .filter_map(|sender| {
                        let status = snapshot.get(&sender.pid)?;
                        let pid = SenderField::PID;
                        let fields = std::iter::once((pid.name(), sender.field(pid)))
                            .chain(
                                SENDER_ACTIVITY
                                    .iter()
                                    .map(|&column| (column.name(), status.column(column, catalog))),
                            )
                            .chain(
                                SenderField::OUTPUT
                                    .iter()
                                    .filter(|&&field| field != pid)
                                    .map(|&field| (field.name(), sender.field(field))),
                            );
                        Some(row(fields))
                    })
                    .collect(),
            ))
        }
        VirtualRelation::PgStatWALReceiver => Ok(Some(
            receiver(context, catalog)?
                .into_iter()
                .map(|values| {
                    row(Report::WALReceiver
                        .output_names()
                        .iter()
                        .copied()
                        .zip(values))
                })
                .collect(),
        )),
        _ => Ok(None),
    }
}
