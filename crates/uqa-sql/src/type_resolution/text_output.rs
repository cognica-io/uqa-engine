//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Retain concrete input types for catalog output procedures.

use super::FunctionTypeResolver;
use crate::{
    ast::{ExpressionPseudoType, FunctionBinding, FunctionValueBinding},
    catalog::builtin_routines::ValueOutput,
    ColumnType, SQLError,
};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};

/// Identify legacy calls whose stored expression predates retention of the concrete input types.
pub(crate) fn requires_binding(
    name: &str,
    binding: Option<&FunctionBinding>,
    resolver: Option<&dyn FunctionTypeResolver>,
) -> bool {
    binding.is_none_or(|binding| {
        binding.builtin
            && binding.builtin_oid.is_none()
            && binding.dispatch.is_none()
            && binding.resolution_error.is_none()
    }) && !(binding.is_none()
        && resolver.is_some_and(|resolver| resolver.has_untyped_function(name)))
        && matches!(ValueOutput::for_call(name, binding), Some(operation) if operation != ValueOutput::Concatenate)
}

pub(super) fn argument_types(
    actual: &[Option<ColumnType>],
    variadic: bool,
    control: &ProductionControl<'_>,
) -> Result<Produced<Option<Box<FunctionValueBinding>>>, SQLError> {
    let mut elements = actual.iter().map(Option::as_ref);
    if variadic && !actual.is_empty() {
        let last = elements
            .next_back()
            .flatten()
            .and_then(super::common::array_element_type)
            .ok_or_else(crate::expr::variadic_any::not_an_array)?;
        return input_types(elements.chain([Some(last)]), control);
    }
    input_types(elements, control)
}

pub(super) fn input_types<'a>(
    actual: impl Iterator<Item = Option<&'a ColumnType>>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Option<Box<FunctionValueBinding>>>, SQLError> {
    let mut types = ProductionVec::new(*control);
    types.reserve(actual.size_hint().0)?;
    for ty in actual {
        let oid = match ty {
            None => ExpressionPseudoType::Unknown as u32,
            Some(ty) => u32::try_from(crate::catalog::type_metadata::pg_type_oid(ty))
                .map_err(|_| SQLError::Internal("invalid output type OID".into()))?,
        };
        types.push_copy(oid)?;
    }
    let header = control.reserve(size_of::<FunctionValueBinding>())?;
    let (types, memory) = types.finish()?.into_parts();
    Ok(control.finish(
        Some(Box::new(FunctionValueBinding::OutputTypes(types))),
        control.combine(header, memory),
    )?)
}
