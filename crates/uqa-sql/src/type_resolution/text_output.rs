//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Select text output routines with visible user overloads and retain their input type identities.

use super::{
    BuiltinFunctionOverload, FunctionTypeResolver, ResolvedFunctionOverload, RoutineCallDescriptor,
};
use crate::{
    ast::{ExpressionPseudoType, FunctionBinding, FunctionValueBinding},
    catalog::builtin_routines::{bootstrap_routines_named, TextOutputFunction},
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
        binding.builtin && binding.dispatch.is_none() && binding.resolution_error.is_none()
    }) && !(binding.is_none()
        && resolver.is_some_and(|resolver| resolver.has_untyped_function(name)))
        && bootstrap_routines_named(&crate::semantics::builtin_function_dispatch_name(name))
            .iter()
            .any(|entry| TextOutputFunction::by_oid(entry.oid).is_some())
}

pub(crate) fn resolve_call(
    name: &str,
    binding: Option<&FunctionBinding>,
    call: RoutineCallDescriptor<'_>,
    resolver: Option<&dyn FunctionTypeResolver>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ResolvedFunctionOverload>>, SQLError> {
    let local = crate::semantics::builtin_function_dispatch_name_with_control(name, control)?;
    let entries = bootstrap_routines_named(&local);
    if !entries
        .iter()
        .any(|entry| TextOutputFunction::by_oid(entry.oid).is_some())
        || binding.is_none() && resolver.is_some_and(|resolver| resolver.has_untyped_function(name))
    {
        return Ok(None);
    }
    let mut candidates = ProductionVec::new(*control);
    for entry in entries {
        if let Some(candidate) =
            BuiltinFunctionOverload::from_catalog_entry(entry, call.argument_types.len(), control)?
        {
            candidates.push_produced(candidate)?;
        }
    }
    let candidates = candidates.finish()?;
    // Older name-only observations still need overload selection to acquire an invocation contract.
    let binding = binding.filter(|entry| {
        !entry.builtin || entry.dispatch.is_some() || !entry.argument_types.is_empty()
    });
    if let Some(resolver) = resolver {
        if let Some(selected) = resolver.resolve_function_overload_with_builtins_and_control(
            name,
            binding,
            call.argument_names,
            call.argument_types,
            call.explicit_variadic,
            &candidates,
            control,
        )? {
            return Ok(Some(selected));
        }
    }
    super::resolve_local_builtin_call_with_control(name, binding, call, &candidates, control)
        .map(Some)
}

pub(super) fn argument_types(
    actual: &[Option<ColumnType>],
    variadic: bool,
    control: &ProductionControl<'_>,
) -> Result<Produced<Option<Box<FunctionValueBinding>>>, SQLError> {
    let mut types = ProductionVec::new(*control);
    types.reserve(actual.len())?;
    for (i, ty) in actual.iter().enumerate() {
        let ty = if variadic && i + 1 == actual.len() {
            Some(
                ty.as_ref()
                    .and_then(super::common::array_element_type)
                    .ok_or_else(crate::expr::variadic_any::not_an_array)?,
            )
        } else {
            ty.as_ref()
        };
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
