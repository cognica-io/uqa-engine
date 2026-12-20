//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! FROM-call selection owns candidate metadata and preserves catalog callback order.

use super::{
    has_builtin_table_function_overloads, is_builtin_table_function, BuiltinFunctionOverload,
    ColumnType, FunctionBinding, RoutineResolution, SQLError,
};
use crate::type_resolution::RoutineCallDescriptor;
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};

pub(crate) fn resolve_table_function_binding_for_types_with_control(
    routines: &dyn RoutineResolution,
    name: &str,
    binding: Option<&FunctionBinding>,
    call: RoutineCallDescriptor<'_>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<FunctionBinding>>, SQLError> {
    control.check()?;
    if let Some(binding) = binding {
        return Ok(Some(binding.clone_with_control(control)?));
    }
    if let Some(report) =
        crate::catalog::extensions::ModelReport::select(name, call.argument_types.len(), control)?
    {
        return Ok(Some(report));
    }
    let identity = crate::semantics::lowercase_function_name_with_control(name, control)?;
    let builtin =
        crate::semantics::builtin_function_dispatch_name_with_control(&identity, control)?;
    let builtins =
        builtin_table_function_overloads_with_control(&builtin, call.argument_types, control)?;
    if !builtins.is_empty() || has_builtin_table_function_overloads(&builtin) {
        return routines
            .resolve_table_function_overload_with_builtins_and_control(
                name, None, call, &builtins, control,
            )?
            .map(|resolved| {
                select_element_descriptor(&resolved.binding, call.argument_types, control)
            })
            .transpose();
    }
    let builtin_surface = is_builtin_table_function(&builtin)
        || crate::registry::is_operator_join_table_function(&builtin)
        || routines.has_registered_table_function_with_control(&identity, control)?;
    if !builtin_surface {
        if let Some(selected) = super::scalar::select(routines, name, call, control)? {
            return Ok(Some(selected));
        }
    }
    if !routines.has_visible_sql_functions_with_control(name, control)? {
        if crate::semantics::is_builtin_aggregate_call(name, None) {
            crate::semantics::sets::placement::SetPlacement::FromFunction.admit_aggregate()?;
        }
        return Ok(None);
    }
    match routines.resolve_static_sql_function_binding_with_control(
        name,
        None,
        call.argument_names,
        call.argument_types,
        call.explicit_variadic,
        control,
    ) {
        Err(error) if builtin_surface && error.sqlstate() == Some("42883") => Ok(None),
        result => result,
    }
}

pub(super) fn builtin_table_function_overloads_with_control(
    name: &str,
    arguments: &[Option<ColumnType>],
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<BuiltinFunctionOverload>>, SQLError> {
    control.check()?;
    let mut output = ProductionVec::new(*control);
    use crate::catalog::{builtin_routines::with_catalog_name, record_function::CatalogRecord};
    if let Some(function) = crate::catalog::builtin_routines::JSONFunction::table(name, None) {
        if let Some(declaration) =
            BuiltinFunctionOverload::from_catalog_entry(&function.entry, arguments.len(), control)?
        {
            output.push_produced(declaration)?;
        }
        return Ok(output.finish()?);
    }
    if with_catalog_name(name, control, |local| {
        let mut found = false;
        for record in CatalogRecord::ALL {
            if record.identity().name == local {
                found = true;
                if let Some(declaration) = BuiltinFunctionOverload::from_catalog_entry(
                    &record.entry(),
                    arguments.len(),
                    control,
                )? {
                    output.push_produced(declaration)?;
                }
            }
        }
        Ok(found.then_some(()))
    })?
    .is_some()
    {
        return Ok(output.finish()?);
    }
    if matches!(
        name,
        "generate_series" | "regexp_matches" | "regexp_split_to_table" | "ts_token_type" | "unnest"
    ) {
        let declarations =
            crate::type_resolution::fixed_builtin_overloads_with_control(name, control)?
                .expect("set functions have fixed catalog signatures");
        output.reserve(declarations.len())?;
        for declaration in declarations.iter().filter(|declaration| {
            name != "generate_series"
                || matches!(
                    declaration.return_type,
                    ColumnType::Integer | ColumnType::BigInteger
                )
        }) {
            output.push_produced(declaration.clone_with_control(control)?)?;
        }
        return Ok(output.finish()?);
    }
    let acl;
    let (types, result): (&[ColumnType], &ColumnType) = match name {
        "pg_listening_channels" => (&[], &ColumnType::Text),
        "string_to_table" => (&[ColumnType::Text, ColumnType::Text], &ColumnType::Text),
        "pg_get_sequence_data" => (&[ColumnType::Regclass], &ColumnType::Record),
        "pg_sequence_parameters" => (&[ColumnType::Oid], &ColumnType::Record),
        "aclexplode" => {
            acl = ColumnType::array_with_control(
                control.finish(ColumnType::ACLItem, control.empty_reservation())?,
                control,
            )?;
            (std::slice::from_ref(&*acl), &ColumnType::Record)
        }
        _ => return Ok(output.finish()?),
    };
    let name = control.format(format_args!("pg_catalog.{name}"))?;
    let mut names = ProductionVec::new(*control);
    let mut argument_types = ProductionVec::new(*control);
    names.reserve(types.len())?;
    argument_types.reserve(types.len())?;
    for ty in types {
        names.push_produced(control.finish(None, control.empty_reservation())?)?;
        argument_types.push_produced(ty.clone_with_control(control)?)?;
    }
    let result = result.clone_with_control(control)?;
    let names = names.finish()?;
    let types = argument_types.finish()?;
    let (name, name_memory) = name.into_parts();
    let (argument_names, labels_memory) = names.into_parts();
    let (argument_types, types_memory) = types.into_parts();
    let (return_type, result_memory) = result.into_parts();
    output.push_produced(control.finish(
        BuiltinFunctionOverload {
            oid: None,
            dispatch: None,
            variadic: false,
            name,
            argument_names,
            argument_types,
            default_arguments: 0,
            return_type,
        },
        control.combine(
            name_memory,
            control.combine(labels_memory, control.combine(types_memory, result_memory)),
        ),
    )?)?;
    Ok(output.finish()?)
}

fn select_element_descriptor(
    binding: &FunctionBinding,
    arguments: &[Option<ColumnType>],
    control: &ProductionControl<'_>,
) -> Result<Produced<FunctionBinding>, SQLError> {
    use crate::ast::FunctionValueBinding;
    use crate::catalog::builtin_routines::UnnestFunction;

    let selected = binding.clone_with_control(control)?;
    let [Some(argument)] = arguments else {
        return Ok(selected);
    };
    if UnnestFunction::for_call(&binding.name, Some(binding)) != Some(UnnestFunction::Array) {
        return Ok(selected);
    }
    let Some(reference) = crate::type_resolution::array_element_type(argument)
        .and_then(ColumnType::composite_reference)
    else {
        return Ok(selected);
    };
    let oid = std::num::NonZeroU32::new(reference.oid)
        .ok_or_else(|| SQLError::Internal("invalid array composite type OID".into()))?;
    let header = control.reserve(size_of::<FunctionValueBinding>())?;
    let (mut binding, memory) = selected.into_parts();
    binding.value_binding = Some(Box::new(FunctionValueBinding::CompositeElement(oid)));
    Ok(control.finish(binding, control.combine(header, memory))?)
}
