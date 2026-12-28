//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Routine conversion owns type lookup and result construction under one production control.

use super::{RoutineValueContext, RoutineValueDescription, RoutineValueKind};
use crate::expr::composites::AnonymousFieldName;
use crate::{ColumnType, SQLError};
use uqa_core::{
    memory::{Produced, ProductionControl, ProductionVec},
    RecordValue, Value,
};

pub fn coerce_routine_value_from_with_control<'input>(
    context: &dyn RoutineValueContext,
    value: Produced<Value>,
    type_name: &str,
    source: impl Into<crate::assignment::routines::AssignmentSource<'input>>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>, SQLError> {
    match RoutineValueDescription::resolve_with_control(context, type_name, control)? {
        Some(description) => description.coerce_with_control(context, value, source, control),
        None => crate::expr::cast_value_from_with_control(&value, type_name, None, control),
    }
}

impl RoutineValueDescription {
    pub fn resolve_with_control(
        context: &dyn RoutineValueContext,
        name: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<Self>>, SQLError> {
        let canonical =
            crate::type_resolution::canonical_routine_type_name_with_control(name, control)?;
        use crate::ast::ExpressionPseudoType;
        use crate::catalog::type_metadata::{builtin_scalar_type_by_name, RoutinePseudoType};
        let kind = match RoutinePseudoType::resolve(&canonical) {
            Some(RoutinePseudoType::Record) => RoutineValueKind::Record,
            Some(RoutinePseudoType::Expression(ExpressionPseudoType::Trigger)) => {
                RoutineValueKind::Trigger
            }
            Some(RoutinePseudoType::Expression(ExpressionPseudoType::CString)) => {
                RoutineValueKind::CString
            }
            Some(RoutinePseudoType::AnyArray) => RoutineValueKind::AnyArray,
            Some(RoutinePseudoType::Void) => RoutineValueKind::Void,
            None if matches!(
                builtin_scalar_type_by_name(&canonical),
                Some(ColumnType::RefCursor)
            ) =>
            {
                RoutineValueKind::RefCursor
            }
            _ => {
                let Some(ty) = context.catalog_column_type_with_control(name, control)? else {
                    return Ok(None);
                };
                let (ty, memory) = ty.into_parts();
                return Ok(Some(
                    control.finish(Self(RoutineValueKind::Catalog(ty)), memory)?,
                ));
            }
        };
        Ok(Some(
            control.finish(Self(kind), control.empty_reservation())?,
        ))
    }

    pub fn coerce_with_control<'input>(
        &self,
        context: &dyn RoutineValueContext,
        value: Produced<Value>,
        source: impl Into<crate::assignment::routines::AssignmentSource<'input>>,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Value>, SQLError> {
        control.check()?;
        let (value, memory) = value.into_parts();
        let value = control.finish(value, memory)?;
        match &self.0 {
            RoutineValueKind::Record => match &*value {
                Value::Record(_) | Value::Null => Ok(value),
                Value::Datum(datum)
                    if crate::expr::composites::datum_is_composite_with_control(
                        datum, context, control,
                    )? =>
                {
                    Ok(value)
                }
                Value::Row(row) if row.field_types().is_some() => Ok(value),
                Value::Row(row) => record(row.values(), control),
                _ => Err(type_error("cannot cast non-composite value to type record")),
            },
            RoutineValueKind::Trigger => match &*value {
                Value::Record(_) | Value::Row(_) | Value::Null => Ok(value),
                Value::Datum(datum)
                    if crate::expr::composites::datum_is_composite_with_control(
                        datum, context, control,
                    )? =>
                {
                    Ok(value)
                }
                _ => Err(type_error(
                    "cannot return non-composite value from function returning composite type",
                )),
            },
            RoutineValueKind::AnyArray => match &*value {
                Value::Array(_) | Value::LegacyVector(_) | Value::List(_) | Value::Null => {
                    Ok(value)
                }
                _ => Err(type_error("cannot cast non-array value to type anyarray")),
            },
            RoutineValueKind::CString => match &*value {
                Value::Str(_) | Value::Null => Ok(value),
                _ => Err(type_error("cannot cast value to type cstring")),
            },
            RoutineValueKind::RefCursor => match &*value {
                Value::Str(_) | Value::Null => Ok(value),
                _ => Err(type_error("cannot cast value to type refcursor")),
            },
            RoutineValueKind::Void if matches!(*value, Value::Null) => Ok(value),
            RoutineValueKind::Void => Err(type_error("cannot cast non-null value to type void")),
            RoutineValueKind::Catalog(target) => {
                crate::assignment::conversion::coerce_assignment_input(
                    context,
                    value,
                    target,
                    source.into(),
                    control,
                )
            }
        }
    }
}

fn type_error(message: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "42804".into(),
        message: message.into(),
    }
}

fn record(values: &[Value], control: &ProductionControl<'_>) -> Result<Produced<Value>, SQLError> {
    let mut fields = ProductionVec::new(*control);
    fields.reserve(values.len())?;
    for (index, value) in values.iter().enumerate() {
        let name = control.format(format_args!("{}", AnonymousFieldName(index)))?;
        let value = control.copy_value(value)?;
        let (name, name_memory) = name.into_parts();
        let (value, value_memory) = value.into_parts();
        fields.push_produced(
            control.finish((name, value), control.combine(name_memory, value_memory))?,
        )?;
    }
    let (record, memory) = RecordValue::with_control(fields.finish()?, None, control)?.into_parts();
    Ok(control.finish(Value::Record(record), memory)?)
}

#[cfg(test)]
mod tests;
