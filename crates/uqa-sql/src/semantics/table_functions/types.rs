//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Table-result type inference retains its temporary and published descriptors under the invoking allowance.

use super::{
    ColumnType, FunctionParamMode, FunctionReturns, FunctionTypeResolver, RoutineInvocationBinding,
    RoutineResolution, SQLError, SQLParam, SQLUserFunction, TableFunctionAnalysis,
    TableFunctionTypeRequest,
};
use crate::{RowSchema, ScalarExpr};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};

use super::production::FunctionTuple;

type Types<'a> = ProductionVec<'a, Option<ColumnType>>;

/// Type probes preserve their established unknown-type fallback; resource failures of a controlled producer remain failures.
pub(super) fn probe<T>(
    result: Result<T, SQLError>,
    control: &ProductionControl<'_>,
) -> Result<Option<T>, SQLError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error)
            if control.budget().is_some()
                && matches!(error.sqlstate(), Some("53200" | "57014")) =>
        {
            Err(error)
        }
        Err(_) => Ok(None),
    }
}

fn push_type(
    output: &mut Types<'_>,
    value: Option<Produced<ColumnType>>,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    let (value, memory) = match value {
        Some(value) => {
            let (value, memory) = value.into_parts();
            (Some(value), memory)
        }
        None => (None, control.empty_reservation()),
    };
    output.push_produced(control.finish(value, memory)?)?;
    Ok(())
}

fn fixed<'a>(types: &[ColumnType], control: &ProductionControl<'a>) -> Result<Types<'a>, SQLError> {
    let mut output = ProductionVec::new(*control);
    for ty in types {
        push_type(&mut output, Some(ty.clone_with_control(control)?), control)?;
    }
    Ok(output)
}

pub fn table_function_column_types_with_control(
    routines: &dyn RoutineResolution,
    request: TableFunctionTypeRequest<'_>,
    input: &RowSchema,
    params: &[SQLParam],
    resolver: &dyn FunctionTypeResolver,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<Option<ColumnType>>>, SQLError> {
    table_function_columns(
        TableFunctionAnalysis {
            routines,
            types: resolver,
        },
        request,
        input,
        params,
        control,
    )
    .map(|result| result.types)
}

pub(crate) struct FunctionColumns {
    pub types: Produced<Vec<Option<ColumnType>>>,
    pub tuple: Option<FunctionTuple>,
}

/// Preserve the selected tuple descriptor together with its result types so a range entry can use its declared attribute collations.
pub(crate) fn table_function_columns(
    analysis: TableFunctionAnalysis<'_>,
    request: TableFunctionTypeRequest<'_>,
    input: &RowSchema,
    params: &[SQLParam],
    control: &ProductionControl<'_>,
) -> Result<FunctionColumns, SQLError> {
    let TableFunctionAnalysis {
        routines,
        types: resolver,
    } = analysis;
    let mut tuple = None;
    control.check()?;
    let width = request
        .columns
        .len()
        .saturating_sub(usize::from(request.ordinality));
    let ordinality = request.ordinality;
    let mut output = if !request.declared_types.is_empty() {
        let mut output = ProductionVec::new(*control);
        for name in request.declared_types {
            push_type(&mut output, resolve_type(routines, name, control)?, control)?;
        }
        output
    } else if let Some(function) = request.user_function {
        let result = user_function_types(routines, function, request.user_invocation, control)?;
        tuple = result.1;
        result.0
    } else if let Some(oid) = request
        .binding
        .and_then(crate::ast::FunctionBinding::composite_element_oid)
    {
        let json_base = request.binding.and_then(|binding| {
            crate::catalog::builtin_routines::JSONFunction::source(request.name, Some(binding))?
                .base_argument(binding)
        });
        let ty = if let Some(index) = json_base {
            let base = request
                .args
                .get(index)
                .ok_or_else(|| SQLError::Internal("missing JSON base argument".into()))?;
            crate::type_resolution::scalar_type_with_resolver_and_control(
                crate::scalar_call_argument(base)?.value,
                input,
                params,
                Some(resolver),
                control,
            )?
        } else {
            let [argument] = request.args else {
                return Err(SQLError::Internal("invalid composite element call".into()));
            };
            element_type(argument, input, params, resolver, control)?
        }
        .filter(|ty| {
            ty.composite_reference()
                .is_some_and(|reference| reference.oid == oid)
        })
        .ok_or_else(|| SQLError::Internal("result and selected tuple descriptor differ".into()))?;
        let selected = super::production::tuple_for_type(routines, ty, control)?;
        let types = tuple_types(&selected, control)?;
        tuple = Some(selected);
        types
    } else {
        builtin_types(routines, request, input, params, resolver, control)?
    };
    if output.len() != width {
        let mut aligned = ProductionVec::new(*control);
        for _ in 0..width {
            let ty = match &*output {
                [Some(ty)] => Some(ty.clone_with_control(control)?),
                _ => None,
            };
            push_type(&mut aligned, ty, control)?;
        }
        output = aligned;
    }
    if ordinality {
        push_type(
            &mut output,
            Some(ColumnType::BigInteger.clone_with_control(control)?),
            control,
        )?;
    }
    Ok(FunctionColumns {
        types: output.finish()?,
        tuple,
    })
}

fn scalar_types<'a>(
    entry: &'static crate::catalog::builtin_routines::BuiltinRoutineCatalogEntry,
    request: TableFunctionTypeRequest<'_>,
    input: &RowSchema,
    params: &[SQLParam],
    resolver: &dyn FunctionTypeResolver,
    control: &ProductionControl<'a>,
) -> Result<Types<'a>, SQLError> {
    let mut output = ProductionVec::new(*control);
    let inputs = || {
        crate::function_call_argument_signature_with_control(
            request.args,
            input,
            params,
            Some(resolver),
            control,
        )
    };
    let ty = if let Some(crate::ast::FunctionBinding {
        dispatch: Some(crate::ast::FunctionDispatch::OperatorProcedure(oid)),
        ..
    }) = request.binding
    {
        let procedure = crate::catalog::operators::procedure(*oid)
            .ok_or_else(|| SQLError::Internal("missing operator procedure".into()))?;
        procedure.result_type(
            request.binding.expect("procedure dispatch"),
            resolver.enum_labels(),
            control,
        )?
    } else if entry.range_operation().is_some() {
        let binding = request
            .binding
            .ok_or_else(|| SQLError::Internal("missing range source binding".into()))?;
        crate::type_resolution::range_source_result(binding, &inputs()?.1, resolver, control)?
    } else if let Some(operation) = crate::ast::EnumFunctionOperation::by_oid(entry.oid) {
        super::scalar::enum_reference(operation, &inputs()?.1, control)?
            .map(|reference| {
                crate::type_resolution::enums::result_type_with_control(
                    operation, reference, control,
                )
            })
            .transpose()?
    } else if let Some(direct) = crate::catalog::builtin_routines::ArrayResult::selected(entry) {
        let argument = request
            .binding
            .and_then(|binding| binding.invocation.as_deref())
            .map_or(Some(0), |call| {
                call.argument_positions.iter().position(|&slot| slot == 0)
            })
            .ok_or_else(|| SQLError::Internal("missing polymorphic array input".into()))?;
        direct.resolve(inputs()?.1.get(argument).and_then(Option::as_ref), control)?
    } else if let Some(family) =
        crate::catalog::builtin_routines::CompatibleArrayCall::selected(entry)
            .filter(|f| f.returns_array())
    {
        crate::type_resolution::compatible_array_result_type(family, &inputs()?.1, control)?
    } else {
        let oid = u32::try_from(entry.return_type)
            .map_err(|_| SQLError::Internal("invalid procedure result OID".into()))?;
        crate::catalog::type_metadata::builtin_routine_type_with_control(oid, control)?
    };
    push_type(&mut output, ty, control)?;
    Ok(output)
}

fn builtin_types<'a>(
    routines: &dyn RoutineResolution,
    request: TableFunctionTypeRequest<'_>,
    input: &RowSchema,
    params: &[SQLParam],
    resolver: &dyn FunctionTypeResolver,
    control: &ProductionControl<'a>,
) -> Result<Types<'a>, SQLError> {
    if let Some(entry) = request
        .binding
        .and_then(crate::ast::FunctionBinding::scalar_source_entry)
    {
        return scalar_types(entry, request, input, params, resolver, control);
    }
    let name =
        crate::semantics::builtin_function_dispatch_name_with_control(request.name, control)?;
    if let Some(bound) = request
        .binding
        .and_then(crate::ast::FunctionBinding::model_scan)
    {
        let model = routines.model_signature(
            crate::catalog::extensions::ScanRequest::Bound(bound),
            control,
        )?;
        return fixed(&model.types, control);
    }
    if let Some(function) =
        crate::catalog::builtin_routines::JSONFunction::table(name.as_str(), request.binding)
    {
        return fixed(function.columns(), control);
    }
    if let Some(outputs) = super::FixedRecordOutput::for_call(name.as_str(), request.binding) {
        return fixed(outputs.types, control);
    }
    match name.as_str() {
        _ if crate::catalog::builtin_routines::SeriesFunction::recognizes(
            request.name,
            request.binding,
        ) =>
        {
            series_types(routines, request, input, params, resolver, control)
        }
        _ if crate::catalog::builtin_routines::UnnestFunction::for_call(
            request.name,
            request.binding,
        )
        .is_some() =>
        {
            let mut output = ProductionVec::new(*control);
            for argument in request.args {
                push_type(
                    &mut output,
                    element_type(argument, input, params, resolver, control)?,
                    control,
                )?;
            }
            Ok(output)
        }
        "regexp_matches" => {
            let element = ColumnType::Text.clone_with_control(control)?;
            let ty = ColumnType::array_with_control(element, control)?;
            let mut output = ProductionVec::new(*control);
            push_type(&mut output, Some(ty), control)?;
            Ok(output)
        }
        "pg_listening_channels" | "regexp_split_to_table" | "string_to_table" => {
            fixed(&[ColumnType::Text], control)
        }
        "analyze_text" => fixed(&[ColumnType::JSONB], control),
        "pagerank" | "graph_pagerank" | "hits" | "graph_hits" | "betweenness"
        | "graph_betweenness" => fixed(
            &[ColumnType::BigInteger, ColumnType::DoublePrecision],
            control,
        ),
        "rpq" => fixed(&[ColumnType::BigInteger], control),
        "text_similarity_join"
        | "vector_similarity_join"
        | "graph_join"
        | "hybrid_join"
        | "cross_paradigm_join" => fixed(
            &[
                ColumnType::BigInteger,
                ColumnType::BigInteger,
                ColumnType::DoublePrecision,
            ],
            control,
        ),
        _ => user_call_types(
            routines,
            request.name,
            request.args,
            input,
            params,
            resolver,
            control,
        ),
    }
}

pub(super) fn element_type(
    argument: &ScalarExpr,
    input: &RowSchema,
    params: &[SQLParam],
    resolver: &dyn FunctionTypeResolver,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    let ty = probe(
        crate::type_resolution::scalar_type_with_resolver_and_control(
            argument,
            input,
            params,
            Some(resolver),
            control,
        ),
        control,
    )?
    .flatten();
    match ty.as_deref() {
        Some(ty) => crate::type_resolution::unnest_result_type(ty, Some(resolver), control),
        None => Ok(None),
    }
}

fn user_call_types<'a>(
    routines: &dyn RoutineResolution,
    name: &str,
    args: &[ScalarExpr],
    input: &RowSchema,
    params: &[SQLParam],
    resolver: &dyn FunctionTypeResolver,
    control: &ProductionControl<'a>,
) -> Result<Types<'a>, SQLError> {
    let Some(signature) = probe(
        crate::function_call_argument_signature_with_control(
            args,
            input,
            params,
            Some(resolver),
            control,
        ),
        control,
    )?
    else {
        return Ok(ProductionVec::new(*control));
    };
    let (names, types, variadic) = &*signature;
    let matched = probe(
        routines.resolve_static_sql_function_match_with_control(
            name,
            None,
            crate::type_resolution::RoutineCallDescriptor {
                argument_names: names,
                argument_types: types,
                explicit_variadic: *variadic,
            },
            control,
        ),
        control,
    )?
    .flatten();
    match matched {
        Some(matched) => user_function_types(
            routines,
            &matched.function,
            Some(&matched.invocation),
            control,
        )
        .map(|(types, _)| types),
        None => Ok(ProductionVec::new(*control)),
    }
}

fn user_function_types<'a>(
    routines: &dyn RoutineResolution,
    function: &SQLUserFunction,
    invocation: Option<&RoutineInvocationBinding>,
    control: &ProductionControl<'a>,
) -> Result<(Types<'a>, Option<FunctionTuple>), SQLError> {
    let mut output = ProductionVec::new(*control);
    if let Some(tuple) = probe(
        super::production::function_tuple(routines, function, invocation, control),
        control,
    )?
    .flatten()
    {
        return Ok((tuple_types(&tuple, control)?, Some(tuple)));
    }
    let outputs = function
        .def
        .params
        .iter()
        .enumerate()
        .filter(|(_, parameter)| {
            matches!(
                parameter.mode,
                FunctionParamMode::Out | FunctionParamMode::InOut | FunctionParamMode::Table
            )
        });
    if outputs.clone().next().is_some() {
        for (index, parameter) in outputs {
            let name = invocation
                .and_then(|binding| binding.parameter_types.get(index))
                .unwrap_or(&parameter.type_name);
            push_type(&mut output, resolve_type(routines, name, control)?, control)?;
        }
        return Ok((output, None));
    }
    if let FunctionReturns::Scalar { type_name } | FunctionReturns::SetOf { type_name } =
        &function.def.returns
    {
        let name = invocation
            .and_then(|binding| binding.return_type.as_ref())
            .unwrap_or(type_name);
        push_type(&mut output, resolve_type(routines, name, control)?, control)?;
    }
    Ok((output, None))
}

fn resolve_type(
    routines: &dyn RoutineResolution,
    name: &str,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    match probe(
        routines.resolve_type_name_with_control(name, control),
        control,
    )?
    .flatten()
    {
        Some(ty) => Ok(Some(ty)),
        None => probe(
            ColumnType::from_sql_name_with_control(name, control),
            control,
        ),
    }
}

fn series_types<'a>(
    routines: &dyn RoutineResolution,
    request: TableFunctionTypeRequest<'_>,
    input: &RowSchema,
    params: &[SQLParam],
    resolver: &dyn FunctionTypeResolver,
    control: &ProductionControl<'a>,
) -> Result<Types<'a>, SQLError> {
    let binding = probe(
        super::resolve_table_function_binding_with_control(
            TableFunctionAnalysis {
                routines,
                types: resolver,
            },
            request.name,
            request.binding,
            request.args,
            input,
            params,
            control,
        ),
        control,
    )?
    .flatten();
    let ty = binding
        .as_ref()
        .map(|binding| {
            crate::type_resolution::fixed_builtin_return_type_with_control(binding, control)
        })
        .transpose()?
        .flatten();
    let mut output = ProductionVec::new(*control);
    push_type(&mut output, ty, control)?;
    Ok(output)
}

fn tuple_types<'a>(
    tuple: &FunctionTuple,
    control: &ProductionControl<'a>,
) -> Result<Types<'a>, SQLError> {
    let mut output = ProductionVec::new(*control);
    output.reserve(tuple.descriptor.attributes.len())?;
    for attribute in &tuple.descriptor.attributes {
        push_type(
            &mut output,
            Some(attribute.ty.clone_with_control(control)?),
            control,
        )?;
    }
    Ok(output)
}
