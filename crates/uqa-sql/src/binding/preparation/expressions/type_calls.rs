//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A one-argument call can denote a type coercion. `PostgreSQL` checks exact routines first,
//! then a type visible under the written name, then routines that require conversion.

use super::super::function_calls::SelectedFunctionArguments;
use super::{
    AnalysisType, ColumnType, LiteralInput, ObservedFunctionArguments, Preparation, SQLError,
    ScalarExpr, SchemaContext,
};
use crate::type_resolution::{
    base_type, cast_catalog_entry_with_control, is_string_io_type, is_unknown_literal, CastMethod,
};

impl<I: LiteralInput, C: SchemaContext> Preparation<'_, I, C> {
    pub(super) fn type_call_target(
        &mut self,
        expression: &ScalarExpr,
        arguments: &ObservedFunctionArguments,
        selected: &Result<SelectedFunctionArguments, SQLError>,
    ) -> Result<Option<AnalysisType>, SQLError> {
        let ScalarExpr::Func {
            name,
            binding,
            args,
            distinct,
            order_by,
            filter,
            ..
        } = expression
        else {
            unreachable!("function expression")
        };
        // A written star has no value argument. Use the observed signature
        // together with the syntax to select a single positional input.
        let ([argument], [None], [value]) = (
            args.as_slice(),
            arguments.names.as_slice(),
            &*arguments.values,
        ) else {
            return Ok(None);
        };
        if binding.is_some()
            || *distinct
            || !order_by.is_empty()
            || filter.is_some()
            || arguments.variadic
            || match selected {
                Ok(call) => match &call.overload {
                    Some(overload) => overload.is_exact_for_known_arguments(),
                    None => call.runtime_callback,
                },
                Err(error) => !matches!(error.sqlstate(), Some("42883" | "42725")),
            }
        {
            return Ok(None);
        }
        // Resolve the written identifier through the same namespace and
        // search path as a cast, including user-defined scalar types.
        let control = self.scope.control();
        let target = match self.routines.resolve_type_name_with_control(name, &control) {
            Ok(Some(ty)) => AnalysisType::from_produced(ty, &control)?,
            Ok(None) => {
                // A context without a type catalog can only supply built-in names.
                let Some(ty) = crate::catalog::type_metadata::builtin_scalar_type_by_name(name)
                else {
                    return Ok(None);
                };
                AnalysisType::from_produced(ty.clone_with_control(&control)?, &control)?
            }
            Err(err) if err.sqlstate() == Some("42704") => return Ok(None),
            Err(err) => return Err(err),
        };
        if matches!(&*target, ColumnType::Composite(_) | ColumnType::Pseudo(_)) {
            return Ok(None);
        }
        let eligible = if is_unknown_literal(argument) {
            true
        } else if let Some(source) = value.ty.as_deref() {
            let from = base_type(source).without_type_modifiers_with_control(&control)?;
            let to = base_type(&target).without_type_modifiers_with_control(&control)?;
            if *from == *to {
                true
            } else if let Some(entry) = cast_catalog_entry_with_control(&from, &to, &control)? {
                matches!(entry.method, CastMethod::Binary | CastMethod::InputOutput)
            } else {
                is_string_io_type(&from) || is_string_io_type(&to)
            }
        } else {
            false
        };
        Ok(eligible.then_some(target))
    }
}
