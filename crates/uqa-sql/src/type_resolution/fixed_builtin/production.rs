//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Fixed descriptors and selected bindings retain the same allowance as catalog candidates.

use super::{registry, selection, validate_polymorphic_arguments};
use crate::type_resolution::{
    BuiltinFunctionOverload, FunctionTypeResolver, ResolvedFunctionOverload,
};
use crate::{ast::FunctionBinding, ColumnType, SQLError};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};

/// Dedicated SQL value syntax has no supplied arguments and keeps only the selected catalog binding. Descriptor and result-type scratch are retired before publishing that independent binding owner.
pub(crate) fn resolve_syntax_binding_with_control(
    name: &str,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<FunctionBinding>>, SQLError> {
    control.check()?;
    if registry::registered_name(name).is_none() {
        return Ok(None);
    }
    let selected = resolve_overload_with_control(name, None, &[], &[], false, None, control)?;
    Ok(Some(selected.binding.clone_with_control(control)?))
}

pub(crate) fn overloads_with_control(
    name: &str,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<Vec<BuiltinFunctionOverload>>>, SQLError> {
    control.check()?;
    let Some((name, signatures)) = registry::lookup(name) else {
        return Ok(None);
    };
    let mut output = ProductionVec::new(*control);
    output.reserve(signatures.len())?;
    for signature in signatures {
        let mut types = ProductionVec::new(*control);
        types.reserve(signature.argument_types.len())?;
        for ty in signature.argument_types {
            types.push_produced(ty.clone_with_control(control)?)?;
        }
        output.push_produced(BuiltinFunctionOverload::from_catalog_types(
            name,
            signature.oid,
            signature.fixed_dispatch(),
            signature.argument_names,
            types.finish()?,
            signature.return_type.clone_with_control(control)?,
            signature.defaults.len(),
            false,
            control,
        )?)?;
    }
    Ok(Some(output.finish()?))
}

pub(in crate::type_resolution) fn resolve_overload_with_control(
    name: &str,
    binding: Option<&FunctionBinding>,
    argument_names: &[Option<String>],
    argument_types: &[Option<ColumnType>],
    explicit_variadic: bool,
    resolver: Option<&dyn FunctionTypeResolver>,
    control: &ProductionControl<'_>,
) -> Result<Produced<ResolvedFunctionOverload>, SQLError> {
    crate::expr::validate_named_argument_order_with_control(
        argument_names.iter().map(Option::as_deref),
        control,
    )?;
    if let Some(resolver) = resolver {
        let builtins = overloads_with_control(name, control)?.ok_or_else(|| {
            crate::type_resolution::function_resolution_error(
                "42883",
                name,
                argument_names,
                argument_types,
                "does not exist",
            )
        })?;
        if let Some(selected) = resolver.resolve_function_overload_with_builtins_and_control(
            name,
            binding,
            argument_names,
            argument_types,
            explicit_variadic,
            &builtins,
            control,
        )? {
            if let Some(overload) = builtins.iter().find(|overload| {
                selected.binding.builtin
                    && overload.argument_types.contains(&ColumnType::AnyArray)
                    && crate::type_resolution::builtin_binding_matches(overload, &selected.binding)
            }) {
                if let Some(matched) =
                    crate::type_resolution::overload_resolution::match_signature_with_control(
                        overload,
                        argument_names,
                        argument_types,
                        control,
                    )?
                {
                    validate_polymorphic_arguments(
                        &overload.argument_types,
                        argument_types,
                        &matched.argument_positions,
                    )?;
                }
            }
            if selected.binding.builtin && matches!(&selected.return_type, ColumnType::Pseudo(_)) {
                let return_type = super::selected_return_type(
                    &selected.return_type,
                    argument_types,
                    Some(resolver),
                    control,
                )?;
                let (mut selection, memory) = selected.into_parts();
                let (ty, type_memory) = return_type.into_parts();
                selection.return_type = ty;
                return Ok(control.finish(selection, control.combine(memory, type_memory))?);
            }
            return Ok(selected);
        }
    }
    selection::resolve_overload_with_control(
        name,
        binding,
        argument_names,
        argument_types,
        explicit_variadic,
        resolver,
        control,
    )
}
