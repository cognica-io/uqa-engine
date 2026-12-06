//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Ordered-call candidates admit their declaration fields before sharing the ordinary matcher.

use super::Kind;
use crate::catalog::{
    aggregates::by_routine, builtin_routines::bootstrap_routines_named,
    type_metadata::routine_pseudo_type_name,
};
use crate::type_resolution::{
    BuiltinFunctionOverload, ResolvedFunctionOverload, RoutineCallDescriptor,
};
use crate::{ast::FunctionBinding, ColumnType, FunctionTypeResolver, SQLError};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};

pub(in crate::binding) fn resolve_with_control(
    name: &str,
    binding: Option<&FunctionBinding>,
    names: &[Option<String>],
    types: &[Option<ColumnType>],
    variadic: bool,
    resolver: &dyn FunctionTypeResolver,
    control: &ProductionControl<'_>,
) -> Result<Option<(Produced<ResolvedFunctionOverload>, Kind)>, SQLError> {
    let lower = crate::semantics::builtin_function_dispatch_name_with_control(name, control)?;
    let overloads = bootstrap_routines_named(&lower);
    if !overloads
        .iter()
        .any(|entry| matches!(entry.kind, "a" | "w"))
    {
        // Ordinary calls use the scalar binder, which also owns argument observation and coercion.
        return Ok(None);
    }
    let mut declarations = ProductionVec::new(*control);
    let mut kinds = ProductionVec::new(*control);
    for entry in overloads {
        control.check()?;
        let kind = match entry.kind {
            "a" => {
                let signature = by_routine(entry.oid)
                    .ok_or_else(|| SQLError::Internal("missing aggregate catalog entry".into()))?
                    .signature();
                let ordered_type = entry
                    .argument_types
                    .last()
                    .and_then(|oid| routine_pseudo_type_name(*oid));
                Kind::from_aggregate(signature, ordered_type)
            }
            "w" => Kind::Window,
            "f" => Kind::Ordinary,
            _ => continue,
        };
        if let Some(overload) =
            BuiltinFunctionOverload::from_catalog_entry(entry, types.len(), control)?
        {
            declarations.push_produced(overload)?;
            kinds.push_copy(kind)?;
        }
    }
    if declarations.is_empty() {
        return Ok(None);
    }
    let declarations = declarations.finish()?;
    let selected = match resolver.resolve_function_overload_with_builtins_and_control(
        name,
        binding,
        names,
        types,
        variadic,
        &declarations,
        control,
    )? {
        Some(selected) => selected,
        None => crate::type_resolution::resolve_local_builtin_call_with_control(
            name,
            binding,
            RoutineCallDescriptor {
                argument_names: names,
                argument_types: types,
                explicit_variadic: variadic,
            },
            &declarations,
            control,
        )?,
    };
    let kind = if selected.binding.builtin {
        let mut kind = None;
        for (declaration, candidate_kind) in declarations.iter().zip(kinds.iter()) {
            if crate::type_resolution::builtin_binding_matches_with_control(
                declaration,
                &selected.binding,
                control,
            )? {
                kind = Some(*candidate_kind);
                break;
            }
        }
        kind.ok_or_else(|| SQLError::Internal("selected aggregate lost its declaration".into()))?
    } else {
        Kind::Ordinary
    };
    Ok(Some((selected, kind)))
}
