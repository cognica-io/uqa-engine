//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Normalize input positions once for scalar calls and record-valued FROM calls.

use super::{authorize, error, CatalogContext, OutputPlugin, Snapshot, Source};
use uqa_core::Value;
use uqa_sql::{
    ast::RoutineInvocationBinding, catalog::record_function::CatalogRecord as Op, SQLError,
    ScalarExpr,
};

fn plugin(name: &str) -> Result<OutputPlugin, SQLError> {
    OutputPlugin::resolve(name).ok_or_else(|| {
        error(
            "58P01",
            format!("could not access file \"{name}\": No such file or directory"),
        )
    })
}

fn ordered<'a>(
    op: Op,
    invocation: Option<&RoutineInvocationBinding>,
    inputs: impl Iterator<Item = &'a Value>,
) -> Result<Vec<&'a Value>, SQLError> {
    let entry = op.entry();
    let mut ordered = vec![None; entry.argument_types.len()];
    let invalid = || SQLError::Internal(format!("invalid arguments for {}", entry.name));
    for (index, value) in inputs.enumerate() {
        let position = match invocation {
            None => index,
            Some(binding) => *binding.argument_positions.get(index).ok_or_else(invalid)?,
        };
        if ordered
            .get_mut(position)
            .ok_or_else(invalid)?
            .replace(value)
            .is_some()
        {
            return Err(invalid());
        }
    }
    let defaults = op.default_arguments();
    let first = ordered.len() - defaults.len();
    for (value, expr) in ordered[first..].iter_mut().zip(defaults) {
        let ScalarExpr::Literal(default) = expr else {
            return Err(invalid());
        };
        value.get_or_insert(default);
    }
    ordered
        .into_iter()
        .map(|value| value.ok_or_else(invalid))
        .collect()
}

pub(super) fn execute<'a>(
    context: &CatalogContext<'_>,
    op: Op,
    invocation: Option<&RoutineInvocationBinding>,
    inputs: impl Iterator<Item = &'a Value>,
) -> Result<Option<Vec<Value>>, SQLError> {
    let args = ordered(op, invocation, inputs)?;
    if args.iter().any(|value| matches!(value, Value::Null)) {
        return Ok(None);
    }
    if op == Op::ReplicationSlotStats {
        let [Value::Str(name)] = args.as_slice() else {
            return Err(SQLError::TypeMismatch(
                "replication slot name must be text".into(),
            ));
        };
        return super::projection::counters(context, &Snapshot::read(context)?, name).map(Some);
    }
    authorize(context)?;
    let mut snapshot = Snapshot::read(context)?;
    let bad_input = || SQLError::TypeMismatch(format!("invalid arguments for {}", op.entry().name));
    let (slot, return_position) = match (op, args.as_slice()) {
        (
            Op::CreatePhysicalSlot,
            [Value::Str(name), Value::Bool(reserve), Value::Bool(temporary)],
        ) => (
            snapshot.create(name, *temporary, || {
                Ok(Source::Physical { reserve: *reserve })
            })?,
            true,
        ),
        (
            Op::CreateLogicalSlot,
            [Value::Str(name), Value::Str(output), Value::Bool(temporary), Value::Bool(two_phase), Value::Bool(failover)],
        ) => {
            if *temporary && *failover {
                return Err(error(
                    "0A000",
                    "cannot enable failover for a temporary replication slot",
                ));
            }
            (
                snapshot.create(name, *temporary, || {
                    Ok(Source::Logical {
                        plugin: plugin(output)?,
                        catalog_xmin: context.locks.replication_catalog_xmin()?,
                        two_phase: *two_phase,
                        failover: *failover,
                    })
                })?,
                true,
            )
        }
        (Op::AdvanceSlot, [Value::Str(name), Value::LogSequenceNumber(position)]) => {
            (snapshot.advance(name, *position)?, true)
        }
        (
            Op::CopyPhysicalSlot
            | Op::CopyPhysicalSlotTemporary
            | Op::CopyLogicalSlot
            | Op::CopyLogicalSlotTemporary
            | Op::CopyLogicalSlotPlugin,
            [Value::Str(from), Value::Str(to), options @ ..],
        ) => {
            let source = snapshot.acquire(from)?;
            let logical = !matches!(op, Op::CopyPhysicalSlot | Op::CopyPhysicalSlotTemporary);
            if logical != source.slot.logical.is_some() {
                let (requested, actual) = if logical {
                    ("logical", "physical")
                } else {
                    ("physical", "logical")
                };
                return Err(error("0A000",format!("cannot copy {requested} replication slot \"{from}\" as a {actual} replication slot")));
            }
            let restart = source.slot.restart.ok_or_else(|| {
                error(
                    "55000",
                    "cannot copy a replication slot that doesn't reserve WAL",
                )
            })?;
            let (temporary, output) = match options {
                [] => (source.temporary_owner.is_some(), None),
                [Value::Bool(temporary)] => (*temporary, None),
                [Value::Bool(temporary), Value::Str(name)] => (*temporary, Some(name)),
                _ => return Err(bad_input()),
            };
            let created = snapshot.create(to, temporary, || {
                let mut data = source.slot.logical;
                if let (Some(data), Some(name)) = (&mut data, output) {
                    data.plugin = plugin(name)?;
                }
                Ok(Source::Copy {
                    restart,
                    logical: data,
                })
            })?;
            (created, logical)
        }
        _ => return Err(bad_input()),
    };
    let position = slot.progress().filter(|_| return_position);
    Ok(Some(vec![
        Value::Str(slot.name.as_str().into()),
        position.map_or(Value::Null, Value::LogSequenceNumber),
    ]))
}
