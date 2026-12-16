//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Signature checks for polymorphic array and variadic calls before result inference.

use crate::{ColumnType, SQLError, ScalarExpr};

pub(super) fn validate_variadic_prefix(
    name: &str,
    arguments: &[ScalarExpr],
    types: &[Option<&ColumnType>],
) -> Result<(), SQLError> {
    if crate::expr::variadic_any::minimum_arguments(name)
        .is_some_and(|minimum| arguments.len() < minimum)
    {
        return invalid_call(name, arguments, types);
    }
    Ok(())
}

pub(super) fn validate_array_call(
    name: &str,
    arguments: &[ScalarExpr],
    types: &[Option<&ColumnType>],
) -> Result<(), SQLError> {
    let arity = match name {
        "array_cat" | "array_append" | "array_prepend" | "array_remove" => 2,
        "array_replace" => 3,
        _ => return Ok(()),
    };
    let has_argument_markers = arguments.iter().any(|argument| {
        crate::scalar_call_argument(argument)
            .is_ok_and(|argument| argument.name.is_some() || argument.explicit_variadic)
    });
    if arguments.len() != arity || has_argument_markers {
        return invalid_call(name, arguments, types);
    }
    Ok(())
}

fn invalid_call(
    name: &str,
    arguments: &[ScalarExpr],
    types: &[Option<&ColumnType>],
) -> Result<(), SQLError> {
    let names = arguments
        .iter()
        .map(|argument| {
            crate::scalar_call_argument(argument).map(|argument| argument.name.map(str::to_string))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Err(crate::type_resolution::function_resolution_error(
        "42883",
        name,
        &names,
        &types.iter().map(|ty| ty.cloned()).collect::<Vec<_>>(),
        "does not exist",
    ))
}

pub(super) fn validate_text_output(
    output: crate::catalog::builtin_routines::ValueOutput,
    name: &str,
    arguments: &[ScalarExpr],
    types: &[Option<&ColumnType>],
) -> Result<(), SQLError> {
    use crate::catalog::builtin_routines::{Quoting, ValueOutput};
    use crate::type_resolution::{base_type, concatenation::text_coercible};
    let accepts_text = |ty: Option<&ColumnType>| ty.is_none_or(|ty| text_coercible(base_type(ty)));
    let valid = match (output, types) {
        (ValueOutput::Quote(Quoting::Identifier), [ty]) => accepts_text(*ty),
        (ValueOutput::Quote(_), [_]) => true,
        (ValueOutput::ArrayToString, [array, rest @ ..])
            if matches!(rest.len(), 1 | 2) && rest.iter().copied().all(accepts_text) =>
        {
            let Some(array) = array else {
                return Err(crate::type_resolution::common::polymorphic_unknown());
            };
            crate::type_resolution::array_element_type(base_type(array)).is_some()
        }
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        invalid_call(name, arguments, types)
    }
}

pub(super) fn validate_json_output(
    operation: crate::catalog::builtin_routines::JSONOutput,
    name: &str,
    arguments: &[ScalarExpr],
    types: &[Option<&ColumnType>],
) -> Result<(), SQLError> {
    use crate::catalog::builtin_routines::JSONOutput;
    use crate::type_resolution::base_type;
    if !operation.accepts(arguments.len()) {
        return invalid_call(name, arguments, types);
    }
    if operation.variadic() {
        return Ok(());
    }
    if types
        .get(1)
        .copied()
        .flatten()
        .is_some_and(|ty| !matches!(base_type(ty), ColumnType::Boolean))
    {
        return invalid_call(name, arguments, types);
    }
    let first = types.first().copied().flatten().map(base_type);
    match (operation, first) {
        (JSONOutput::Array, Some(ty))
            if crate::type_resolution::array_element_type(ty).is_some() =>
        {
            Ok(())
        }
        (JSONOutput::Record, None | Some(ColumnType::Record | ColumnType::Composite(_))) => Ok(()),
        (JSONOutput::Array | JSONOutput::Scalar { .. }, None) => {
            Err(crate::type_resolution::common::polymorphic_unknown())
        }
        (JSONOutput::Scalar { .. }, _) => Ok(()),
        _ => invalid_call(name, arguments, types),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn array_signatures_are_checked_before_result_type_inference() {
        for (sql, state) in [
            ("SELECT cardinality(ARRAY[1],1)", "42883"),
            ("SELECT array_remove(ARRAY[1],1,2)", "42883"),
            ("SELECT array_replace(ARRAY[1],1)", "42883"),
            ("SELECT cardinality(1)", "42883"),
            ("SELECT cardinality(NULL)", "42804"),
        ] {
            let crate::Statement::Select(query) = crate::compile(sql).unwrap().remove(0) else {
                panic!("query")
            };
            let scalar =
                crate::plan::ExpressionPlan::lower(query.projections[0].expr.clone()).scalar;
            assert_eq!(
                crate::scalar_type(&scalar, &crate::RowSchema::default(), &[])
                    .unwrap_err()
                    .sqlstate(),
                Some(state),
                "{sql}"
            );
        }
    }
}
