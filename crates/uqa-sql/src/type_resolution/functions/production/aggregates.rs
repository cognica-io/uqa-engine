//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Aggregate result projections retain dynamic enum and array metadata.

use super::{ColumnType, Produced, ProductionControl, SQLError};
use crate::catalog::{aggregates::overloads, type_metadata};
use crate::type_resolution::{
    overload_resolution::select_local_builtin_with_control, BuiltinFunctionOverload,
};
use uqa_core::memory::ProductionVec;

/// Read the selected extrema aggregate's result from its declaration. A polymorphic result preserves the concrete input identity and each result drops declaration modifiers.
pub(super) fn min_max_result_type(
    name: &str,
    binding: Option<&crate::ast::FunctionBinding>,
    argument: Option<&ColumnType>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    let declarations = overloads(name, binding, control)?;
    if let Some(ty) = argument
        .map(super::base_type)
        .filter(|ty| !matches!(ty, ColumnType::Named(_)))
    {
        let oid = type_metadata::pg_type_oid(ty);
        if let Some((entry, _)) = declarations
            .clone()
            .find(|(entry, _)| entry.argument_types == [oid])
        {
            let result = u32::try_from(entry.return_type)
                .map_err(|_| SQLError::Internal("invalid aggregate result OID".into()))?;
            return type_metadata::builtin_routine_type_with_control(result, control);
        }
        if let Some(polymorphic) = type_metadata::polymorphic_operator_input(ty) {
            let oid = type_metadata::pg_type_oid(&polymorphic);
            if declarations
                .clone()
                .any(|(entry, _)| entry.argument_types == [oid] && entry.return_type == oid)
            {
                return Ok(Some(ty.without_type_modifiers_with_control(control)?));
            }
        }
    }

    let mut candidates = ProductionVec::new(*control);
    for (entry, _) in declarations {
        if let Some(candidate) = BuiltinFunctionOverload::from_catalog_entry(entry, 1, control)? {
            candidates.push_produced(candidate)?;
        }
    }
    let actual = argument
        .map(|ty| ty.clone_with_control(control))
        .transpose()?;
    let (actual, _argument_memory) = actual.map_or((None, None), |ty| {
        let (ty, memory) = ty.into_parts();
        (Some(ty), memory)
    });
    let candidates = candidates.finish()?;
    let selected =
        select_local_builtin_with_control(name, binding, &[None], &[actual], &candidates, control)?;
    Ok(Some(
        selected.builtin.return_type.clone_with_control(control)?,
    ))
}
