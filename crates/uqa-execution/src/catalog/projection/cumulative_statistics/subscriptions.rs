//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The catalog joins an active worker snapshot to the subscription list.
//! The same field readers project direct OUT records and view rows.

use super::{oid_argument, timestamp};
use crate::catalog::{projection::helpers::rows::row, CatalogReadView};
use crate::cumulative::{
    subscriptions::{Counts, SubscriptionWorkerKind as Kind, Worker},
    StatisticsView,
};
use std::{collections::HashMap, num::NonZeroU32};
use uqa_core::{LogSequenceNumber, Value};
use uqa_sql::{
    catalog::{
        record_function::CatalogRecord,
        subscriptions::{
            reports::{CounterField, WorkerField},
            SubscriptionAttribute,
        },
    },
    ResultRow, SQLError,
};

pub(super) fn subscription_oid(name: &str, values: &[Value]) -> Result<Option<u32>, SQLError> {
    oid_argument(name, values)?
        .map(|oid| {
            u32::try_from(oid)
                .map_err(|_| SQLError::TypeMismatch(format!("{name} requires an oid")))
        })
        .transpose()
}

pub(super) fn counters(
    stats: StatisticsView<'_>,
    report: CatalogRecord,
    argument: &Value,
) -> Result<Option<Vec<Value>>, SQLError> {
    let oid = subscription_oid(report.identity().name, std::slice::from_ref(argument))?;
    Ok(oid.map(|oid| {
        let counts = stats.subscription(oid);
        CounterField::OUTPUT
            .iter()
            .map(|&field| counts.value(oid, field))
            .collect()
    }))
}

pub(super) fn workers(
    stats: StatisticsView<'_>,
    report: CatalogRecord,
    argument: &Value,
) -> Result<impl Iterator<Item = Vec<Value>>, SQLError> {
    let subscription = subscription_oid(report.identity().name, std::slice::from_ref(argument))?
        .and_then(NonZeroU32::new);
    Ok(stats.workers(subscription).into_iter().map(|worker| {
        WorkerField::OUTPUT
            .iter()
            .map(|&field| worker.value(field))
            .collect()
    }))
}

impl Counts {
    fn value(self, oid: u32, field: CounterField) -> Value {
        use CounterField as F;
        Value::Int(match field {
            F::Subscription => i64::from(oid),
            F::ApplyError => self.apply_errors,
            F::SyncError => self.sync_errors,
            F::InsertExists => self.insert_exists,
            F::UpdateOriginDiffers => self.update_origin_differs,
            F::UpdateExists => self.update_exists,
            F::UpdateMissing => self.update_missing,
            F::DeleteOriginDiffers => self.delete_origin_differs,
            F::DeleteMissing => self.delete_missing,
            F::MultipleUniqueConflicts => self.multiple_unique_conflicts,
            F::Reset => return self.reset.map_or(Value::Null, timestamp),
        })
    }
}

impl Worker {
    fn value(self, field: WorkerField) -> Value {
        use WorkerField as F;
        let position = |lsn: Option<LogSequenceNumber>| {
            lsn.filter(|lsn| lsn.0 != 0)
                .map_or(Value::Null, Value::LogSequenceNumber)
        };
        let time = |micros: Option<i64>| {
            micros
                .filter(|&t| t != uqa_core::POSTGRES_EPOCH_MICROS)
                .map_or(Value::Null, timestamp)
        };
        match field {
            F::Subscription => Value::Int(i64::from(self.subscription.get())),
            F::WorkerType => Value::Str(
                match self.kind {
                    Kind::Apply => "apply",
                    Kind::ParallelApply { .. } => "parallel apply",
                    Kind::TableSynchronization { .. } => "table synchronization",
                }
                .into(),
            ),
            F::PID => Value::Int(i64::from(self.pid)),
            F::LeaderPID => match self.kind {
                Kind::ParallelApply { leader_pid } => Value::Int(i64::from(leader_pid)),
                _ => Value::Null,
            },
            F::Relation => match self.kind {
                Kind::TableSynchronization { relation } => Value::Int(i64::from(relation.get())),
                _ => Value::Null,
            },
            F::Received => position(self.progress.received_lsn),
            F::SentAt => time(self.progress.last_msg_send_time),
            F::ReceivedAt => time(self.progress.last_msg_receipt_time),
            F::End => position(self.progress.latest_end_lsn),
            F::EndTime => time(self.progress.latest_end_time),
        }
    }
}

fn identity(oid: u32, name: &str) -> [(&'static str, Value); 2] {
    [
        (WorkerField::Subscription.name(), Value::Int(i64::from(oid))),
        (SubscriptionAttribute::Name.name(), Value::Str(name.into())),
    ]
}

pub(in crate::catalog::projection) fn subscription_stats(
    catalog: &CatalogReadView,
    stats: StatisticsView<'_>,
) -> Vec<ResultRow> {
    catalog
        .snapshot()
        .definitions
        .subscriptions
        .iter()
        .map(|(name, sub)| {
            let oid = sub.oid.get();
            let counts = stats.subscription(oid);
            row(identity(oid, name).into_iter().chain(
                CounterField::VIEW
                    .iter()
                    .map(|&field| (field.name(), counts.value(oid, field))),
            ))
        })
        .collect()
}

pub(in crate::catalog::projection) fn subscription_activity(
    catalog: &CatalogReadView,
    stats: StatisticsView<'_>,
) -> Vec<ResultRow> {
    let mut by_subscription = HashMap::<_, Vec<Worker>>::new();
    for worker in stats.workers(None) {
        by_subscription
            .entry(worker.subscription)
            .or_default()
            .push(worker);
    }
    let mut rows = Vec::new();
    for (name, sub) in catalog.snapshot().definitions.subscriptions.iter() {
        let project = |worker: Option<&Worker>| {
            row(identity(sub.oid.get(), name).into_iter().chain(
                WorkerField::VIEW
                    .iter()
                    .map(|&field| (field.name(), worker.map_or(Value::Null, |w| w.value(field)))),
            ))
        };
        match by_subscription.get(&sub.oid) {
            Some(workers) => rows.extend(workers.iter().map(|worker| project(Some(worker)))),
            None => rows.push(project(None)),
        }
    }
    rows
}
