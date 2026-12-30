//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Order evaluated inputs by their bound, fixed-arity catalog signature.

use uqa_core::Value;
use uqa_sql::{
    ast::RoutineInvocationBinding, catalog::builtin_routines::BuiltinRoutineCatalogEntry, SQLError,
    ScalarExpr,
};

pub(crate) fn ordered<'a>(
    entry: BuiltinRoutineCatalogEntry,
    defaults: &'a [ScalarExpr],
    invocation: Option<&RoutineInvocationBinding>,
    inputs: impl Iterator<Item = &'a Value>,
) -> Result<Vec<&'a Value>, SQLError> {
    let invalid = || SQLError::Internal(format!("invalid arguments for {}", entry.name));
    if defaults.len() != entry.default_arguments || defaults.len() > entry.argument_types.len() {
        return Err(invalid());
    }
    let mut ordered = vec![None; entry.argument_types.len()];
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
