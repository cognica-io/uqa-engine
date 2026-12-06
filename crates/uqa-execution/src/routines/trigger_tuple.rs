//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A trigger may return an input tuple, an independent copy of its header, or a newly formed record.

use super::{Interpreter, PLpgSQLFunction, RoutineContext, Value};
use uqa_core::ExpandedRecordBinding;
use uqa_sql::expr::composites::TupleType;

#[derive(Clone, Copy)]
pub(crate) enum TriggerInput {
    Old,
    New,
}

#[derive(Clone, Copy)]
pub(crate) enum TriggerTuple {
    Original(TriggerInput),
    Copied(TriggerInput),
    Formed(TupleType),
}

impl TriggerTuple {
    /// Resolve a later BEFORE trigger's NEW against the row returned by the preceding trigger.
    pub(crate) fn following(self, new: Self) -> Self {
        match self {
            Self::Original(TriggerInput::New) => new,
            Self::Copied(TriggerInput::New) => match new {
                Self::Original(input) | Self::Copied(input) => Self::Copied(input),
                Self::Formed(_) => new,
            },
            _ => self,
        }
    }
}

pub struct TriggerResult {
    pub value: Value,
    pub(crate) tuple: TriggerTuple,
}

impl TriggerResult {
    /// A provider returning a reconstructed row uses its declared composite type.
    pub fn materialized(value: Value, row_type_oid: u32) -> Self {
        Self {
            value,
            tuple: TriggerTuple::Formed(TupleType::unmodified(row_type_oid)),
        }
    }
}

pub(super) struct TriggerInputs {
    old: Option<ExpandedRecordBinding>,
    new: Option<ExpandedRecordBinding>,
}

impl TriggerInputs {
    pub(super) fn capture(interpreter: &Interpreter<'_>, function: &PLpgSQLFunction) -> Self {
        let record = |datum: Option<usize>| match datum.map(|i| &interpreter.values[i]) {
            Some(Value::Record(record)) => record.expanded_binding().cloned(),
            _ => None,
        };
        Self {
            old: record(function.old_datum),
            new: record(function.new_datum),
        }
    }

    pub(super) fn returned(
        &self,
        value: &Value,
        context: &RoutineContext<'_>,
    ) -> Result<TriggerTuple, uqa_sql::SQLError> {
        let row_type = match value {
            Value::Record(record) => {
                if let Some(binding) = record.expanded_binding() {
                    for (input, source) in [
                        (TriggerInput::New, &self.new),
                        (TriggerInput::Old, &self.old),
                    ] {
                        if let Some(source) = source {
                            if binding.is_same_record(source) {
                                return Ok(TriggerTuple::Original(input));
                            }
                            if binding.shares_tuple_with(source) {
                                return Ok(TriggerTuple::Copied(input));
                            }
                        }
                    }
                }
                record
                    .type_oid()
                    .map_or_else(TupleType::anonymous, TupleType::unmodified)
            }
            Value::Datum(result) => TupleType::unmodified(result.type_oid()),
            Value::Row(row) => TupleType::from_row(
                row,
                context.expressions.composite_types(),
                &context.planning_resources()?.control(),
            )?,
            _ => TupleType::anonymous(),
        };
        Ok(TriggerTuple::Formed(row_type))
    }
}
