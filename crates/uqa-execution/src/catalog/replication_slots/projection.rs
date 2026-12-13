//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Views and direct procedure calls share the slot and statistics field readers.

use super::{arguments, authorize, error, CatalogContext, Observed, Snapshot};
use crate::catalog::projection::{cumulative_statistics::server::required, row, timestamp};
use crate::cumulative::replication_slots::Counts;
use uqa_core::{memory::ProductionControl, Value};
use uqa_sql::{
    ast::RoutineInvocationBinding,
    catalog::{
        builtin_routines::BackendFunction,
        databases::CURRENT,
        record_function::CatalogRecord,
        replication_slots::reports::{CounterField, SlotField, DATABASE_NAME_COLUMN},
        VirtualRelation,
    },
    ResultRow, SQLError,
};

impl Observed {
    fn value(self, field: SlotField) -> Value {
        use SlotField as F;
        let slot = self.slot;
        let logical = slot.logical;
        let name = |s: &str| Value::Str(s.into());
        let position = |lsn: Option<_>| lsn.map_or(Value::Null, Value::LogSequenceNumber);
        match field {
            F::Name => name(slot.name.as_str()),
            F::Plugin => logical.map_or(Value::Null, |data| name(data.plugin.name())),
            F::Kind => name(if logical.is_some() {
                "logical"
            } else {
                "physical"
            }),
            F::Database => logical.map_or(Value::Null, |_| Value::Int(CURRENT.oid.into())),
            F::Temporary => Value::Bool(self.temporary_owner.is_some()),
            F::Active => Value::Bool(self.sender.or(self.temporary_owner).is_some()),
            F::PID => self
                .sender
                .or(self.temporary_owner)
                .map_or(Value::Null, |pid| Value::Int(pid.into())),
            F::CatalogXmin => logical.map_or(Value::Null, |data| {
                Value::Int(data.catalog_xmin.get().into())
            }),
            F::Restart => position(slot.restart),
            F::Confirmed => position(logical.map(|data| data.confirmed)),
            // The local journal retains every reserved position with no size limit.
            F::WALStatus => slot.restart.map_or(Value::Null, |_| name("reserved")),
            F::TwoPhase => Value::Bool(logical.is_some_and(|data| data.two_phase_at.is_some())),
            F::TwoPhaseAt => position(logical.and_then(|data| data.two_phase_at)),
            F::InactiveSince if self.sender.is_some() => Value::Null,
            F::InactiveSince => timestamp(slot.inactive_since),
            F::Failover => Value::Bool(logical.is_some_and(|data| data.failover)),
            // A local slot has no standby sync, recovery conflict, or feedback horizon.
            F::Xmin | F::SafeWALSize | F::InvalidationReason => Value::Null,
            F::Conflicting => logical.map_or(Value::Null, |_| Value::Bool(false)),
            F::Synced => Value::Bool(false),
        }
    }

    fn row(self) -> ResultRow {
        row(SlotField::OUTPUT.iter().flat_map(|&field| {
            let database = (field == SlotField::Database).then(|| {
                (
                    DATABASE_NAME_COLUMN,
                    self.slot
                        .logical
                        .map_or(Value::Null, |_| Value::Str(CURRENT.name.into())),
                )
            });
            std::iter::once((field.name(), self.value(field))).chain(database)
        }))
    }
}

impl Counts {
    fn field(self, name: &str, field: CounterField) -> Value {
        use CounterField as F;
        let count = match field {
            F::Name => return Value::Str(name.into()),
            F::Reset => return self.reset.map_or(Value::Null, timestamp),
            F::SpilledTransactions => self.spilled_transactions,
            F::Spills => self.spills,
            F::SpilledBytes => self.spilled_bytes,
            F::StreamedTransactions => self.streamed_transactions,
            F::Streams => self.streams,
            F::StreamedBytes => self.streamed_bytes,
            F::TotalTransactions => self.transactions,
            F::TotalBytes => self.bytes,
        };
        Value::Int(i64::try_from(count).unwrap_or(i64::MAX))
    }
}

pub(super) fn counters(
    context: &CatalogContext<'_>,
    snapshot: &Snapshot<'_>,
    name: &str,
) -> Result<Vec<Value>, SQLError> {
    let stats = required(context.session.statistics())?;
    let counts = snapshot
        .lookup(name)
        .filter(|found| found.slot.logical.is_some())
        .map(|found| stats.slot_counts(found.slot.creation))
        .unwrap_or_default();
    Ok(CounterField::OUTPUT
        .iter()
        .map(|&field| counts.field(name, field))
        .collect())
}

pub(crate) fn rows(
    context: &CatalogContext<'_>,
    relation: VirtualRelation,
) -> Result<Option<Vec<ResultRow>>, SQLError> {
    let rows = match relation {
        VirtualRelation::PgReplicationSlots => Snapshot::read(context)?
            .slots()
            .map(Observed::row)
            .collect(),
        VirtualRelation::PgStatReplicationSlots => {
            let stats = required(context.session.statistics())?;
            Snapshot::read(context)?
                .slots()
                .filter(|s| s.slot.logical.is_some())
                .map(|s| {
                    let counts = stats.slot_counts(s.slot.creation);
                    row(CounterField::OUTPUT
                        .iter()
                        .map(|&field| (field.name(), counts.field(s.slot.name.as_str(), field))))
                })
                .collect()
        }
        _ => return Ok(None),
    };
    Ok(Some(rows))
}

pub(crate) fn record(
    context: &CatalogContext<'_>,
    op: CatalogRecord,
    invocation: Option<&RoutineInvocationBinding>,
    values: &[Value],
) -> Result<Value, SQLError> {
    let result = arguments::execute(context, op, invocation, values.iter())?;
    Ok(crate::catalog::projection::cumulative_statistics::server::record_value(op, result))
}

pub fn stream(
    context: &CatalogContext<'_>,
    op: CatalogRecord,
    invocation: Option<&RoutineInvocationBinding>,
    inputs: &[(Option<String>, Value)],
    control: &ProductionControl<'_>,
) -> Result<crate::PhysicalProjectRows, SQLError> {
    control.check()?;
    if op == CatalogRecord::ReplicationSlots {
        let snapshot = Snapshot::read(context)?;
        let held = control.reserve(std::mem::size_of::<Observed>() * snapshot.slots().count())?;
        let slots: Vec<_> = snapshot.slots().collect();
        let resources = control.capture();
        return Ok(crate::SQLRowStream::new(slots.into_iter().map(
            move |slot| {
                let _held = &held;
                resources.control().check()?;
                let values = SlotField::OUTPUT
                    .iter()
                    .map(|&field| slot.value(field))
                    .collect();
                Ok(crate::PhysicalRow::from_values(values))
            },
        )));
    }
    let values = arguments::execute(context, op, invocation, inputs.iter().map(|(_, v)| v))?
        .unwrap_or_else(|| vec![Value::Null; op.output_names().len()]);
    Ok(crate::SQLRowStream::new(std::iter::once(Ok(
        crate::PhysicalRow::from_values(values),
    ))))
}

pub(crate) fn scalar(
    context: &CatalogContext<'_>,
    op: BackendFunction,
    args: &[Value],
) -> Result<Value, SQLError> {
    use BackendFunction as F;
    if op.entry().strict && args.contains(&Value::Null) {
        return Ok(Value::Null);
    }
    match (op, args) {
        (F::DropReplicationSlot, [Value::Str(name)]) => {
            authorize(context)?;
            let mut snapshot = Snapshot::read(context)?;
            let removed = snapshot.remove(name)?;
            if let Some(stats) = context.session.statistics() {
                stats.retain_slots(|creation| creation != removed.creation);
            }
        }
        (F::SyncReplicationSlots, []) => {
            authorize(context)?;
            return Err(error(
                "55000",
                "replication slots can only be synchronized to a standby server",
            ));
        }
        (F::ResetReplicationSlot, [target]) => {
            let name = match target {
                Value::Null => None,
                Value::Str(name) => Some(name.as_str()),
                _ => {
                    return Err(SQLError::TypeMismatch(
                        "replication slot name must be text".into(),
                    ))
                }
            };
            let snapshot = Snapshot::read(context)?;
            if let Some(name) = name {
                if snapshot.lookup(name).is_none() {
                    return Err(error(
                        "22023",
                        format!("replication slot \"{name}\" does not exist"),
                    ));
                }
            }
            required(context.session.statistics())?.reset_slots(
                snapshot
                    .slots()
                    .filter(|s| {
                        s.slot.logical.is_some() && name.is_none_or(|n| s.slot.name.as_str() == n)
                    })
                    .map(|s| s.slot.creation),
            );
        }
        _ => {
            return Err(SQLError::TypeMismatch(format!(
                "invalid arguments for {}",
                op.entry().name
            )))
        }
    }
    Ok(Value::Void)
}
