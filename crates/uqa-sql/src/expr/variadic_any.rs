//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Built-ins declared `VARIADIC "any"`: an explicit `VARIADIC array` argument supplies the variadic values element by element, flattening every dimension, as `PostgreSQL`'s `extract_variadic_args` does.

use uqa_core::Value;

use super::{Result, SQLError};

/// A call's evaluated arguments after an explicit `VARIADIC` array has been expanded.
pub enum VariadicAnyArguments {
    Arguments(Vec<(Option<String>, Value)>),
    /// A NULL `VARIADIC` array makes the function return NULL without reading any value.
    NullResult,
}

fn local_name(name: &str) -> std::borrow::Cow<'_, str> {
    let local = match name.split_once('.') {
        Some((schema, local)) if schema.eq_ignore_ascii_case("pg_catalog") => local,
        _ => name,
    };
    crate::semantics::lowercase_function_name(local)
}

/// The number of fixed parameters before the `VARIADIC "any"` parameter, or `None` for any other routine.
fn fixed_parameters(name: &str) -> Option<usize> {
    let local = local_name(name);
    if let Some(entry) = crate::catalog::builtin_routines::bootstrap_routines_named(&local)
        .iter()
        .find(|entry| {
            crate::catalog::builtin_routines::TextOutputFunction::by_oid(entry.oid).is_some()
                && entry.variadic_type() == crate::ast::ExpressionPseudoType::Any as i64
        })
    {
        return entry.argument_types.len().checked_sub(1);
    }
    Some(match local.as_ref() {
        "json_build_object" | "json_build_array" | "jsonb_build_object" | "jsonb_build_array"
        | "num_nulls" | "num_nonnulls" => 0,
        _ => return None,
    })
}

/// Minimum arity across the variadic and nonvariadic overloads. A variadic `"any"` signature requires an argument; JSON builders have zero-argument overloads and `format(text)` omits the variadic tail.
pub(crate) fn minimum_arguments(name: &str) -> Option<usize> {
    let local = local_name(name);
    if crate::catalog::builtin_routines::TextOutputFunction::named(&local).is_some() {
        return crate::catalog::builtin_routines::bootstrap_routines_named(&local)
            .iter()
            .map(|entry| entry.argument_types.len())
            .min();
    }
    let fixed = fixed_parameters(name)?;
    Some(match local.as_ref() {
        "json_build_object" | "json_build_array" | "jsonb_build_object" | "jsonb_build_array" => 0,
        _ => fixed + 1,
    })
}

/// Whether a built-in declares a `VARIADIC "any"` parameter.
#[must_use]
pub fn is_variadic_any(name: &str) -> bool {
    fixed_parameters(name).is_some()
}

pub(crate) fn not_an_array() -> SQLError {
    SQLError::Routine {
        sqlstate: "42804".into(),
        message: "VARIADIC argument must be an array".into(),
    }
}

pub(super) fn visit_elements<'a, E>(
    values: &'a [Value],
    visit: &mut impl FnMut(&'a Value) -> std::result::Result<(), E>,
) -> std::result::Result<(), E> {
    for value in values {
        match value {
            Value::List(values) => visit_elements(values, visit)?,
            value => visit(value)?,
        }
    }
    Ok(())
}

/// Expand the final explicit `VARIADIC` argument of a `VARIADIC "any"` built-in. Other calls keep their arguments.
pub fn expand_variadic_any(
    name: &str,
    mut arguments: Vec<(Option<String>, Value)>,
) -> Result<VariadicAnyArguments> {
    let Some(fixed) = fixed_parameters(name) else {
        return Ok(VariadicAnyArguments::Arguments(arguments));
    };
    if arguments.len() != fixed + 1 {
        return Ok(VariadicAnyArguments::Arguments(arguments));
    }
    let Some((_, variadic)) = arguments.pop() else {
        return Ok(VariadicAnyArguments::Arguments(arguments));
    };
    if let Some(array) = variadic.array_view() {
        let control = uqa_core::memory::ProductionControl::uncontrolled();
        let mut cursor = array.elements_with_control(&control)?;
        while let Some(value) = cursor.next_element()? {
            arguments.push((None, value.clone()));
        }
        return Ok(VariadicAnyArguments::Arguments(arguments));
    }
    match variadic {
        Value::Null
            if crate::catalog::builtin_routines::TextOutputFunction::named(name)
                == Some(crate::catalog::builtin_routines::TextOutputFunction::Format) =>
        {
            Ok(VariadicAnyArguments::Arguments(arguments))
        }
        Value::Null => Ok(VariadicAnyArguments::NullResult),
        Value::List(values) => {
            visit_elements(&values, &mut |value| {
                arguments.push((None, value.clone()));
                Ok::<(), SQLError>(())
            })?;
            Ok(VariadicAnyArguments::Arguments(arguments))
        }
        _ => Err(not_an_array()),
    }
}
