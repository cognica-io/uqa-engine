//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Ordered routine-body input analysis with the routine parameter namespace.

use super::{
    BindingContext, ColumnType, OidAliasInput, ParameterTypes, Preparation, RoutineResolution,
    RowSchema, SQLError, SchemaScope, UnifiedPlan,
};

/// Inspect a captured statement with its original parameter namespace. Analysis may retain scratch metadata but never applies input conversions or rewrites to the stored plan.
pub(crate) async fn analyze_stored_statement_output<W: crate::catalog::work::Work + Send>(
    routines: &dyn RoutineResolution,
    plan: crate::plan::PlanRef<'_>,
    params: &[crate::SQLParam],
    parameters: Option<&crate::binding::RoutineParameterScope>,
    binding: crate::binding::production::ControlledBindingContext<'_>,
    control: &uqa_core::memory::ProductionControl<'_>,
    work: &mut W,
) -> Result<Option<RowSchema>, SQLError> {
    let mut scope = SchemaScope::for_analysis_with_control(binding, control)?;
    scope.scalar_binding = crate::binding::ScalarBindingMode::References;
    scope.preserve_syntax_shape = true;
    scope.routine_parameters = parameters.cloned();
    let mut analysis = Preparation {
        bound_condition_queries: None,
        routines,
        scope: &mut scope,
        parameters: ParameterTypes::fixed_with_control(params, control)?.with_reference_retention(),
        schema_expression: (),
    };
    let result = match plan {
        crate::plan::PlanRef::Query(query) => {
            let outer = parameters.map(crate::binding::RoutineParameterScope::schema);
            Some(analysis.query_with_work(query, outer, work).await?)
        }
        crate::plan::PlanRef::Command(command) => analysis.command(command)?,
    };
    control.check()?;
    Ok(result)
}

/// Analyze a routine statement's inputs without executing it or retaining the
/// constants in its source. Its target list resolves unknown literals to text,
/// just as an ordinary analyzed statement does before SQL return validation.
pub(crate) fn analyze_routine_body_inputs(
    routines: &dyn RoutineResolution,
    plan: &UnifiedPlan,
    params: &[crate::SQLParam],
    binding: &BindingContext<'_>,
    aliases: &dyn OidAliasInput,
    parameters: Option<&crate::binding::RoutineParameterScope>,
) -> Result<crate::binding::statements::AnalyzedResult, SQLError> {
    prepare_routine_body_inputs(
        routines,
        &mut plan.clone(),
        params,
        binding,
        aliases,
        parameters,
    )
}

/// Analyze and retain a SQL body's input constants in a fresh caller-owned plan.
/// This is the same ordered analysis used by creation validation; it does not
/// compile or replace the session's execution-time routine body cache.
pub(crate) fn prepare_routine_body_inputs(
    routines: &dyn RoutineResolution,
    plan: &mut UnifiedPlan,
    params: &[crate::SQLParam],
    binding: &BindingContext<'_>,
    aliases: &dyn OidAliasInput,
    parameters: Option<&crate::binding::RoutineParameterScope>,
) -> Result<crate::binding::statements::AnalyzedResult, SQLError> {
    let declared = params
        .iter()
        .map(|parameter| parameter.declared_scalar_type().cloned())
        .collect::<Vec<_>>();
    let mut analysis = Preparation {
        bound_condition_queries: None,
        routines,
        scope: &mut SchemaScope::for_analysis(binding)?,
        parameters: ParameterTypes::routine_inputs(
            &declared,
            aliases,
            routines,
            &uqa_core::memory::ProductionControl::uncontrolled(),
        )?,
        schema_expression: crate::binding::preparation::SchemaAnalysis::default(),
    };
    analysis.scope.routine_parameters = parameters.cloned();
    let result = match plan {
        UnifiedPlan::Query(query) => Some(analysis.query(
            query,
            parameters.map(crate::binding::RoutineParameterScope::schema),
        )?),
        UnifiedPlan::Command(command) => analysis.command(command)?,
    };
    let constants = analysis.parameters.take_input_constants();
    analysis.parameters.finish()?;
    constants.apply(plan, routines, params)?;
    plan.normalize_window_definitions()?;
    Ok(result.map_or(
        crate::binding::statements::AnalyzedResult::Command,
        |schema| crate::binding::statements::AnalyzedResult::Schema(schema),
    ))
}

/// Analyze an argument at its written position, optionally applying its selected
/// parameter type to an unknown literal. This never evaluates an ordinary cast.
pub(crate) fn analyze_routine_body_argument(
    routines: &dyn RoutineResolution,
    expression: &crate::plan::ExpressionPlan,
    params: &[crate::SQLParam],
    binding: &BindingContext<'_>,
    aliases: &dyn OidAliasInput,
    target: Option<&ColumnType>,
) -> Result<Option<ColumnType>, SQLError> {
    let declared = params
        .iter()
        .map(|parameter| parameter.declared_scalar_type().cloned())
        .collect::<Vec<_>>();
    let mut analysis = Preparation {
        bound_condition_queries: None,
        routines,
        scope: &mut SchemaScope::for_analysis(binding)?,
        parameters: ParameterTypes::with_input_constants(
            &declared,
            Some(aliases),
            routines.enum_labels(),
            routines.catalog_input_functions(),
        ),
        schema_expression: crate::binding::preparation::SchemaAnalysis::default(),
    };
    let mut observed = analysis.expression(
        &expression.scalar,
        &RowSchema::default(),
        &expression.subqueries,
    )?;
    if let Some(target) = target {
        analysis.parameters.coerce_unknown(&mut observed, target)?;
    }
    analysis.parameters.finish()?;
    Ok(observed
        .ty
        .map(super::ownership::AnalysisType::into_ordinary))
}

/// Prepare CALL's chosen inputs before publishing a procedural source site.
/// Selection uses the same procedure resolver as ordinary execution.
pub(crate) fn prepare_procedure_call(
    context: &crate::binding::statements::StatementAnalysisContext<'_>,
    overloads: &crate::routines::resolution::RoutineOverloadContext<'_>,
    types: &dyn crate::routines::declaration::RoutineTypeCatalog,
    plan: &mut UnifiedPlan,
    params: &[crate::SQLParam],
    binding: &BindingContext<'_>,
) -> Result<
    (
        crate::binding::statements::AnalyzedResult,
        crate::prepared::dependencies::PreparedAnalysisDependencies,
    ),
    SQLError,
> {
    let declared = super::super::statements::parameter_input_types(params)?;
    let (schema, input) =
        read_procedure_inputs(context, overloads, types, plan, &declared, binding)?;
    Ok((
        schema.map_or(
            crate::binding::statements::AnalyzedResult::Command,
            crate::binding::statements::AnalyzedResult::Schema,
        ),
        input.dependencies,
    ))
}

/// Infer host parameters and retain CALL constants through the same ordered analysis as procedural calls.
pub(crate) fn read_procedure_inputs(
    context: &crate::binding::statements::StatementAnalysisContext<'_>,
    overloads: &crate::routines::resolution::RoutineOverloadContext<'_>,
    types: &dyn crate::routines::declaration::RoutineTypeCatalog,
    plan: &mut UnifiedPlan,
    declared: &[Option<ColumnType>],
    binding: &BindingContext<'_>,
) -> Result<(Option<RowSchema>, super::PreparedInputAnalysis), SQLError> {
    use crate::{
        plan::CommandPlan,
        routines::{call::ProcedureCallAnalysis, invocation::call_output_schema},
    };
    let UnifiedPlan::Command(command) = &*plan else {
        unreachable!("CALL plan")
    };
    let CommandPlan::Call { name, args, model } = command.as_ref() else {
        unreachable!("CALL command")
    };
    let mut scope = SchemaScope::for_analysis(binding)?;
    scope.prepared_dependencies =
        Some(crate::prepared::dependencies::PreparedAnalysisDependencies::default());
    let mut analysis = Preparation {
        bound_condition_queries: None,
        routines: context.routines,
        schema_expression: crate::binding::preparation::SchemaAnalysis::new(None, &scope.control()),
        scope: &mut scope,
        parameters: ParameterTypes::with_input_constants(
            declared,
            Some(context.aliases),
            context.routines.enum_labels(),
            context.routines.catalog_input_functions(),
        ),
    };
    analysis.scope.set_placement = crate::semantics::sets::placement::SetPlacement::CallArgument;
    let call = ProcedureCallAnalysis::new(args)?;
    let decoded = call.decoded();
    let mut expressions = decoded
        .iter()
        .map(|argument| analysis.expression(argument.value, &RowSchema::default(), &[]))
        .collect::<Result<Vec<_>, _>>()?;
    let argument_types = expressions
        .iter()
        .map(|expression| {
            expression
                .ty
                .clone()
                .map(super::ownership::AnalysisType::into_ordinary)
        })
        .collect::<Vec<_>>();
    let (schema, routine_id) = if let Some(procedure) = model {
        let targets = procedure.parameters(decoded, &argument_types)?;
        for (expression, target) in expressions.iter_mut().zip(targets) {
            analysis.parameters.coerce_unknown(expression, target)?;
        }
        (None, None)
    } else {
        let resolved = call.resolve_types(name, overloads, &argument_types)?;
        for (expression, target) in expressions
            .iter_mut()
            .zip(&resolved.invocation.argument_targets)
        {
            let target = types.resolve_catalog_column_type_name(target)?;
            analysis.parameters.coerce_unknown(expression, &target)?;
        }
        let schema = call_output_schema(
            types,
            &resolved.function.def,
            &resolved.invocation.parameter_types,
        )?;
        (schema, resolved.function.def.object_id)
    };
    let constants = analysis.parameters.take_input_constants();
    let parameter_types = analysis.parameters.finish()?;
    let params = crate::prepared::analysis_parameters(&parameter_types);
    constants.apply(plan, context.routines, &params)?;
    let mut dependencies = analysis
        .scope
        .prepared_dependencies
        .take()
        .unwrap_or_default();
    if let Some(identity) = routine_id {
        dependencies.routines.insert(identity);
    }
    plan.visit_scalar_expressions(&mut |expression| dependencies.include_expression(expression));
    Ok((
        schema,
        super::PreparedInputAnalysis {
            parameter_types,
            dependencies,
        },
    ))
}
