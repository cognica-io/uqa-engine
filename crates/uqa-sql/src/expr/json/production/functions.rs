//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Immutable JSON scalar dispatch preserves the ordinary arity, NULL and error order.

use super::{access, inline, input, jsonpath, mutation, parsed, pretty, text_value, typed};
use crate::catalog::operators::ScalarOperator;
use crate::error::{Result, SQLError};
use crate::expr::{
    conversion::value_to_string_with_control, json_strip::strip_json_nulls_text_with_control,
};
use uqa_core::{
    memory::{Produced, ProductionControl},
    Value,
};

pub(in crate::expr) fn evaluate(
    name: &str,
    args: &[Value],
    control: &ProductionControl<'_>,
) -> Option<Result<Produced<Value>>> {
    if let Some(function) = crate::catalog::builtin_routines::JSONFunction::lookup(name)
        .filter(|f| !f.returns_set() && f.record().is_none())
    {
        if let crate::catalog::builtin_routines::JSONOperation::Path(op) = function.operation {
            return Some(jsonpath::positional(op, function.operator, args, control));
        }
        let [value] = args else {
            return Some(Err(SQLError::TypeMismatch(format!(
                "{} takes 1 arg",
                function.entry.name
            ))));
        };
        return Some(super::inspect(function, value, control));
    }
    if let Some(operation) = ScalarOperator::json_existence_function(name) {
        return Some(exists(operation, args, control));
    }
    Some(match name {
        "json_extract_path" | "jsonb_extract_path" => {
            access::extract_path(args, false, name.starts_with("jsonb"), control)
        }
        "json_extract_path_text" | "jsonb_extract_path_text" => {
            access::extract_path(args, true, name.starts_with("jsonb"), control)
        }
        "json_contains" => access::contains(args, false, control),
        "json_contained_by" => access::contains(args, true, control),
        "json_delete_path" => mutation::delete(args, control),
        "jsonpath_exists" => jsonpath::positional(
            crate::catalog::builtin_routines::JSONPathOperation::Exists,
            false,
            args,
            control,
        ),
        "jsonpath_match" => jsonpath::positional(
            crate::catalog::builtin_routines::JSONPathOperation::Match,
            false,
            args,
            control,
        ),
        "jsonb_set" => mutation::set_or_insert(args, false, control),
        "jsonb_insert" => mutation::set_or_insert(args, true, control),
        "jsonb_pretty" => pretty_value(args, control),
        "json_strip_nulls" | "jsonb_strip_nulls" => strip(args, name.starts_with("jsonb"), control),
        _ => return None,
    })
}

pub(in crate::expr) fn exists(
    operation: ScalarOperator,
    args: &[Value],
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let [value, keys] = args else {
        return Err(SQLError::TypeMismatch(format!(
            "{} takes 2 args",
            operation.label()
        )));
    };
    control.check()?;
    if matches!(value, Value::Null) || matches!(keys, Value::Null) {
        return inline(Value::Null, control);
    }
    let node = input(value, control)?;
    let all = match operation {
        ScalarOperator::HasKey => {
            let key = value_to_string_with_control(keys, control)?;
            return inline(Value::Bool(access::has_key(&node, &key, control)?), control);
        }
        ScalarOperator::HasAnyKey => false,
        ScalarOperator::HasAllKeys => true,
        _ => unreachable!("selected JSONB existence operation"),
    };
    let present = access::has_keys(&node, keys, all, control)?;
    inline(Value::Bool(present), control)
}

fn pretty_value(args: &[Value], control: &ProductionControl<'_>) -> Result<Produced<Value>> {
    let [value] = args else {
        return Err(SQLError::TypeMismatch("jsonb_pretty takes 1 arg".into()));
    };
    text_value(
        pretty::format(&input(value, control)?, control)?,
        None,
        control,
    )
}

fn strip(args: &[Value], jsonb: bool, control: &ProductionControl<'_>) -> Result<Produced<Value>> {
    if !(1..=2).contains(&args.len()) {
        return Err(SQLError::TypeMismatch(
            "json_strip_nulls takes 1 or 2 args".into(),
        ));
    }
    control.check()?;
    if args.iter().any(|value| matches!(value, Value::Null)) {
        return inline(Value::Null, control);
    }
    let arrays = match args.get(1) {
        None => false,
        Some(Value::Bool(value)) => *value,
        Some(other) => {
            return Err(SQLError::TypeMismatch(format!(
                "json_strip_nulls: strip_in_arrays must be boolean, got {other:?}"
            )));
        }
    };
    let text = value_to_string_with_control(&args[0], control)?;
    if jsonb {
        let mut node = parsed::parse(&text, control)?;
        mutation::strip(&mut node, arrays, control)?;
        typed(&node, true, control)
    } else {
        text_value(
            strip_json_nulls_text_with_control(&text, arrays, control)?,
            Some(false),
            control,
        )
    }
}
