//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! JSON and `JSONPath` built-ins.

use super::{json, Result, SQLError, Value};
use uqa_core::memory::{Produced, ProductionControl};

use crate::catalog::builtin_routines::{JSONOutput, ValueOutput};

pub(super) fn eval_session_json(
    name: &str,
    args: &[Value],
    catalog: Option<&dyn super::SQLValueCatalog>,
) -> Option<Result<Value>> {
    if let Some(operation) = ValueOutput::json(name) {
        return Some(output(operation, args, catalog));
    }
    let function = crate::catalog::builtin_routines::JSONFunction::lookup(name)?;
    (function.operation == crate::catalog::builtin_routines::JSONOperation::Keys)
        .then(|| object_keys(function, args))
}

pub(super) fn output(
    operation: JSONOutput,
    args: &[Value],
    catalog: Option<&dyn super::SQLValueCatalog>,
) -> Result<Value> {
    if !operation.accepts(args.len()) {
        return Err(SQLError::TypeMismatch(
            "invalid number of JSON arguments".into(),
        ));
    }
    match operation {
        JSONOutput::BuildObject { binary } => {
            return json::json_build_object_value(args, binary, catalog)
        }
        JSONOutput::BuildArray { binary } => {
            return json::json_build_array_value(args, binary, catalog)
        }
        _ if args.iter().any(|v| matches!(v, Value::Null)) => return Ok(Value::Null),
        _ => {}
    }
    if operation == JSONOutput::Record && matches!(args[0], Value::Str(_)) {
        return super::cast_value(&args[0], "record");
    }
    let pretty = match args.get(1) {
        None => false,
        Some(Value::Bool(pretty)) => *pretty,
        Some(Value::Str(text)) => {
            super::parse_boolean_input(text).ok_or_else(|| super::invalid_boolean_input(text))?
        }
        _ => {
            return Err(SQLError::TypeMismatch(
                "JSON line breaks require a boolean".into(),
            ))
        }
    };
    let text = json::container_text(&args[0], catalog, pretty)?;
    if operation.binary() {
        json::typed_json_value(&json::parse_json(&text)?, true)
    } else {
        Ok(Value::Json(text))
    }
}

pub(super) fn eval_json_functions_with_control(
    name: &str,
    args: &[Value],
    control: &ProductionControl<'_>,
) -> Option<Result<Produced<Value>>> {
    json::evaluate(name, args, control)
}

fn object_keys(
    function: crate::catalog::builtin_routines::JSONFunction,
    args: &[Value],
) -> Result<Value> {
    let [value] = args else {
        return Err(SQLError::TypeMismatch(format!(
            "{} takes 1 arg",
            function.entry.name
        )));
    };
    Ok(Value::List(
        json::json_member_rows(function, value, &ProductionControl::uncontrolled())?
            .flat_map(|row| row.into_uncontrolled().expect("ordinary object key"))
            .collect(),
    ))
}

#[cfg(test)]
mod tests;
