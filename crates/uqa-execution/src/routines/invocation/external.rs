//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Use the same deployment, transaction, security and caller resources as
//! the invoking SQL statement. A symbol is selected once during registration.

use super::context::RoutineInvocationContext;
use crate::catalog::extensions::runtime::{ExtensionRegistry, TypeError, TypeRequest};
use uqa_core::Value;
use uqa_sql::{
    ast::{CreateFunction, ExternalFunction},
    catalog::extensions::TypeFunction,
    ColumnType, SQLError,
};

pub(super) fn call(
    context: &RoutineInvocationContext<'_>,
    definition: &CreateFunction,
    external: &ExternalFunction,
    args: &[Value],
) -> Result<Value, SQLError> {
    let resources = context.runtime.planning_resources()?;
    let control = resources.control();
    control.check()?;
    let (_, operation) = ExtensionRegistry::external_operation(external)?;
    let declared = operation.declared_type(definition, &control)?;
    let ty = context
        .types
        .resolve_catalog_column_type_with_control(declared, &control)?;
    let object_id = match ty.as_deref() {
        Some(ColumnType::Shell(reference)) => reference.object_id,
        Some(ColumnType::Base(reference)) => reference.object_id,
        _ => {
            return Err(SQLError::Routine {
                sqlstate: "42P13".into(),
                message: format!("function {} requires an extension type", definition.name),
            })
        }
    };
    let runtime = context.packages.bound_type_runtime(
        external,
        context.session.database_identity()?,
        object_id,
        operation,
    )?;
    let memory = control
        .budget()
        .ok_or_else(|| SQLError::Internal("type I/O requires a statement memory budget".into()))?;
    let typmod = match args.get(2) {
        None | Some(Value::Null) => None,
        Some(Value::Int(modifier)) => Some(
            i32::try_from(*modifier)
                .map_err(|_| TypeError::NumericOutOfRange.into_sql(operation))?,
        ),
        Some(_) => return Err(argument_mismatch()),
    };
    let request = TypeRequest {
        memory,
        cancellation: context.runtime.runtime.cancellation,
        typmod,
    };
    let decoded;
    let argument = match args.first() {
        Some(Value::Datum(datum)) => {
            decoded = uqa_sql::expr::datums::read_with_catalog_and_control(
                datum,
                Some(context.runtime.expressions),
                &control,
            )?;
            Some(&*decoded)
        }
        other => other,
    };
    let value = match (operation, argument) {
        (_, Some(Value::Null)) => return Ok(Value::Null),
        (TypeFunction::Input, Some(Value::Str(text))) => {
            runtime.input(request, text).map(Value::Extension)
        }
        (TypeFunction::Receive, Some(Value::Bytes(bytes))) => {
            runtime.receive(request, bytes).map(Value::Extension)
        }
        (TypeFunction::Output, Some(Value::Extension(value))) => runtime
            .output(request, value)
            .map(|text| Value::Str(text.into_parts().0)),
        (TypeFunction::Send, Some(Value::Extension(value))) => runtime
            .send(request, value)
            .map(|bytes| Value::Bytes(bytes.into_parts().0)),
        _ => return Err(argument_mismatch()),
    }
    .map_err(|error| error.into_sql(operation))?;
    control.check()?;
    if let (Value::Extension(typed), Some(ColumnType::Base(reference))) = (&value, ty.as_deref()) {
        return Ok(
            uqa_sql::expr::datums::store_extension(reference, typed, &control)?
                .into_parts()
                .0,
        );
    }
    Ok(value)
}

fn argument_mismatch() -> SQLError {
    SQLError::Routine {
        sqlstate: "42804".into(),
        message: "argument does not match the type I/O function".into(),
    }
}
