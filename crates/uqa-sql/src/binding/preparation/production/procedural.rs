//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Reached procedural statements retain converted inputs and selected dependencies in their own executable destination.

use crate::binding::preparation::{LiteralInput, SchemaContext};

use super::{
    retain_input_metadata_owned, AnalyzedResult, ColumnType, ControlledBindingContext,
    MutableExecutablePlan, OidAliasInput, ParameterTypes, PlanRef, Preparation,
    PreparedAnalysisDependencies, Produced, ProductionControl, ProductionVec,
    RoutineParameterScope, RoutineResolution, SQLError, SQLParam, SchemaScope,
};
use crate::plan::CommandPlan;
use uqa_core::Value;

pub struct ProceduralOwnedInputs {
    pub plan: MutableExecutablePlan,
    pub result: AnalyzedResult,
    pub reusable: bool,
    pub dependencies: Produced<PreparedAnalysisDependencies>,
}

pub fn parameter_input_types_with_control(
    params: &[SQLParam],
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<Option<ColumnType>>>, SQLError> {
    let schema = crate::RowSchema::empty_with_control(control)?;
    let mut types = ProductionVec::new(*control);
    types.reserve(params.len())?;
    for (index, parameter) in params.iter().enumerate() {
        let selected = match parameter {
            SQLParam::Scalar(Value::Str(_) | Value::Null) => None,
            _ => crate::scalar_type_with_control(
                &crate::ScalarExpr::Param(index + 1),
                &schema,
                params,
                control,
            )?,
        };
        let (selected, memory) = match selected {
            Some(ty) => {
                let (ty, memory) = ty.into_parts();
                (Some(ty), memory)
            }
            None => (None, control.empty_reservation()),
        };
        types.push_produced(control.finish(selected, memory)?)?;
    }
    Ok(types.finish()?)
}

pub fn read_procedural_inputs_owned(
    routines: &dyn RoutineResolution,
    plan: MutableExecutablePlan,
    params: &[SQLParam],
    binding: ControlledBindingContext<'_>,
    aliases: &dyn OidAliasInput,
    control: &ProductionControl<'_>,
) -> Result<ProceduralOwnedInputs, SQLError> {
    let declared = parameter_input_types_with_control(params, control)?;
    read_inputs_owned(
        routines,
        plan,
        DeclaredInputs {
            values: params,
            types: &declared,
        },
        binding,
        aliases,
        true,
        control,
    )
}

pub fn read_executable_inputs_owned(
    routines: &dyn RoutineResolution,
    plan: MutableExecutablePlan,
    params: &[SQLParam],
    binding: ControlledBindingContext<'_>,
    aliases: &dyn OidAliasInput,
    control: &ProductionControl<'_>,
) -> Result<ProceduralOwnedInputs, SQLError> {
    let mut declared = ProductionVec::new(*control);
    declared.reserve(params.len())?;
    for parameter in params {
        let selected =
            crate::params::bind_parameter_type_with_control(parameter, routines, control)?;
        let (selected, memory) = match selected {
            Some(ty) => {
                let (ty, memory) = ty.into_parts();
                (Some(ty), memory)
            }
            None => (None, control.empty_reservation()),
        };
        declared.push_produced(control.finish(selected, memory)?)?;
    }
    read_inputs_owned(
        routines,
        plan,
        DeclaredInputs {
            values: params,
            types: &declared.finish()?,
        },
        binding,
        aliases,
        false,
        control,
    )
}

struct DeclaredInputs<'a> {
    values: &'a [SQLParam],
    types: &'a [Option<ColumnType>],
}

fn read_inputs_owned(
    routines: &dyn RoutineResolution,
    mut plan: MutableExecutablePlan,
    inputs: DeclaredInputs<'_>,
    binding: ControlledBindingContext<'_>,
    aliases: &dyn OidAliasInput,
    track_dependencies: bool,
    control: &ProductionControl<'_>,
) -> Result<ProceduralOwnedInputs, SQLError> {
    let DeclaredInputs {
        values: params,
        types: declared,
    } = inputs;
    let metadata = binding.copy_with_control(control)?;
    let mut scope = SchemaScope::for_analysis_with_control(binding, control)?;
    scope.prepared_dependencies = track_dependencies.then(PreparedAnalysisDependencies::default);
    let mut analysis = Preparation {
        bound_condition_queries: None,
        routines,
        schema_expression: crate::binding::preparation::SchemaAnalysis::new(None, &scope.control()),
        scope: &mut scope,
        parameters: ParameterTypes::with_input_constants_with_control(
            declared,
            Some(aliases),
            routines.enum_labels(),
            routines.catalog_input_functions(),
            control,
        )?
        .retain_result_metadata(),
    };
    let (result, finish_parameters) = analysis.executable_result(plan.as_plan_ref())?;
    let constants = analysis.parameters.take_input_constants();
    if finish_parameters {
        analysis.parameters.finish_produced()?;
    }
    let reusable = constants.reusable_across_messages();
    constants.apply_owned(&mut plan, routines, params, control)?;
    let plan = retain_input_metadata_owned(routines, plan, params, metadata, control)?;
    let mut dependencies = scope.prepared_dependencies.take().unwrap_or_default();
    if track_dependencies {
        dependencies.include_plan_with_control(plan.as_plan_ref(), control)?;
    }
    Ok(ProceduralOwnedInputs {
        plan,
        result,
        reusable,
        dependencies: control.finish(dependencies, control.empty_reservation())?,
    })
}

pub(crate) async fn bind_routine_parameter_references_from(
    routines: &dyn RoutineResolution,
    plan: crate::plan::RetainedExecutablePlan,
    params: &[SQLParam],
    binding: ControlledBindingContext<'_>,
    parameters: &RoutineParameterScope,
    control: &ProductionControl<'_>,
    input: &mut uqa_core::image_io::AsyncImageInput<'_>,
) -> Result<crate::plan::RetainedExecutablePlan, SQLError> {
    let scope = SchemaScope::for_analysis_with_control(binding, control)?;
    let references = routine_parameter_references_with_work(
        routines,
        plan.as_plan_ref(),
        params,
        scope,
        parameters,
        control,
        input,
    )
    .await?;
    references
        .apply_references_from(plan, control, input)
        .await?
        .normalize_windows_from(control, input)
        .await
}

pub fn bind_routine_parameter_references_owned(
    routines: &dyn RoutineResolution,
    mut plan: MutableExecutablePlan,
    params: &[SQLParam],
    binding: ControlledBindingContext<'_>,
    parameters: &RoutineParameterScope,
    control: &ProductionControl<'_>,
) -> Result<MutableExecutablePlan, SQLError> {
    let scope = SchemaScope::for_analysis_with_control(binding, control)?;
    let references = routine_parameter_references(
        routines,
        plan.as_plan_ref(),
        params,
        scope,
        parameters,
        control,
    )?;
    references.apply_owned(&mut plan, routines, params, control)?;
    super::normalize_windows(plan, control)
}

pub(crate) fn bind_definition_parameters(
    routines: &dyn RoutineResolution,
    plan: &mut crate::plan::UnifiedPlan,
    params: &[SQLParam],
    binding: &crate::binding::BindingContext<'_>,
    parameters: &RoutineParameterScope,
    statement: Option<&mut crate::ast::Statement>,
) -> Result<bool, SQLError> {
    let control = ProductionControl::uncontrolled();
    let scope = SchemaScope::for_analysis(binding)?;
    let references = routine_parameter_references(
        routines,
        PlanRef::from(&*plan),
        params,
        scope,
        parameters,
        &control,
    )?;
    if let Some(statement) = statement {
        let fields = references.stored_fields(PlanRef::from(&*plan))?;
        if !fields.is_empty() {
            crate::catalog::stored_ast::expand_fields(statement, fields)?;
            return Ok(true);
        }
    }
    references.apply(plan, routines, params)?;
    plan.normalize_window_definitions()?;
    Ok(false)
}

pub(in crate::binding) fn bind_routine_parameter_references(
    routines: &dyn RoutineResolution,
    plan: &mut crate::plan::UnifiedPlan,
    params: &[SQLParam],
    binding: &crate::binding::BindingContext<'_>,
    parameters: &RoutineParameterScope,
) -> Result<(), SQLError> {
    bind_definition_parameters(routines, plan, params, binding, parameters, None).map(|_| ())
}

fn routine_parameter_references(
    routines: &dyn RoutineResolution,
    plan: PlanRef<'_>,
    params: &[SQLParam],
    scope: SchemaScope,
    parameters: &RoutineParameterScope,
    control: &ProductionControl<'_>,
) -> Result<super::super::parameters::InputConstants, SQLError> {
    crate::catalog::work::inline(routine_parameter_references_with_work(
        routines,
        plan,
        params,
        scope,
        parameters,
        control,
        &mut (),
    ))
}
async fn routine_parameter_references_with_work<W: crate::catalog::work::Work + Send>(
    routines: &dyn RoutineResolution,
    plan: PlanRef<'_>,
    params: &[SQLParam],
    mut scope: SchemaScope,
    parameters: &RoutineParameterScope,
    control: &ProductionControl<'_>,
    work: &mut W,
) -> Result<super::super::parameters::InputConstants, SQLError> {
    scope.routine_parameters = Some(parameters.clone());
    scope.scalar_binding = crate::binding::ScalarBindingMode::RoutineParameters;
    scope.preserve_syntax_shape = true;
    let mut analysis = Preparation {
        bound_condition_queries: None,
        routines,
        scope: &mut scope,
        parameters: ParameterTypes::fixed_with_control(params, control)?.with_reference_retention(),
        schema_expression: (),
    };
    analysis
        .observe_routine_parameter_references_with_work(plan, parameters.schema(), work)
        .await?;
    Ok(analysis.parameters.take_reference_constants())
}

impl<I: LiteralInput, C: SchemaContext> Preparation<'_, I, C> {
    /// Parameter binding follows statement namespaces without selecting the calls that later statement analysis owns.
    #[cfg(test)]
    pub(in crate::binding::preparation) fn observe_routine_parameter_references(
        &mut self,
        plan: PlanRef<'_>,
        outer: &crate::RowSchema,
    ) -> Result<(), SQLError> {
        crate::catalog::work::inline(self.observe_routine_parameter_references_with_work(
            plan,
            outer,
            &mut (),
        ))
    }
    pub(in crate::binding::preparation) async fn observe_routine_parameter_references_with_work<
        W: crate::catalog::work::Work + Send,
    >(
        &mut self,
        plan: PlanRef<'_>,
        outer: &crate::RowSchema,
        work: &mut W,
    ) -> Result<(), SQLError> {
        match plan {
            PlanRef::Query(query) => {
                self.query_with_work(query, Some(outer), work).await?;
            }
            PlanRef::Command(CommandPlan::Explain { body, .. }) => {
                let body = match &**body {
                    crate::plan::UnifiedPlan::Query(query) => PlanRef::Query(query),
                    crate::plan::UnifiedPlan::Command(command) => PlanRef::Command(command),
                };
                let captured = self.scope.control().capture();
                crate::catalog::work::nested!(
                    W::MAY_SUSPEND,
                    captured.control(),
                    self.observe_routine_parameter_references_with_work(body, outer, work)
                )?;
            }
            PlanRef::Command(
                CommandPlan::CreateTableAs { query, .. }
                | CommandPlan::CreateMaterializedView { query, .. }
                | CommandPlan::DeclareCursor { query, .. },
            ) => {
                self.query_with_work(query, Some(outer), work).await?;
            }
            PlanRef::Command(CommandPlan::Call { args, .. }) => {
                for argument in args {
                    for query in &argument.subqueries {
                        self.query_with_work(query, Some(outer), work).await?;
                    }
                    argument.scalar.try_visit(&mut |node| {
                        self.scope.control().check()?;
                        if let Some(index) =
                            self.scope
                                .routine_parameter_reference(node, outer, self.routines)?
                        {
                            self.parameters.named_reference(node, index, self.scope)?;
                        }
                        Ok::<_, SQLError>(true)
                    })?;
                }
            }
            PlanRef::Command(command) if command.mutation_target().is_some() => {
                self.command(command)?;
            }
            // Utility syntax has no routine parameter namespace.
            PlanRef::Command(_) => {}
        }
        Ok(())
    }
}

/// Pair analyzed parameter references with original column occurrences in
/// syntax order. A column chosen by the query remains untouched even if its
/// spelling also names an argument in a different scope.
pub(crate) fn record_definition_parameters(
    routines: &dyn RoutineResolution,
    plan: &crate::plan::UnifiedPlan,
    params: &[SQLParam],
    binding: &crate::binding::BindingContext<'_>,
    parameters: &RoutineParameterScope,
    statement: &mut crate::ast::Statement,
) -> Result<bool, SQLError> {
    use crate::{ast::Expr, binding::preparation::ownership::AnalysisIdentity, ScalarExpr};
    use std::cell::Cell;
    let control = ProductionControl::uncontrolled();
    let plan = PlanRef::from(plan);
    let references = routine_parameter_references(
        routines,
        plan,
        params,
        SchemaScope::for_analysis(binding)?,
        parameters,
        &control,
    )?;
    let sites = references.parameter_references();
    if sites.is_empty() {
        return Ok(false);
    }
    let mut names = Vec::new();
    crate::binding::syntax_sites::visit_definition(plan, &mut |expression| {
        let (qualifier, column) = match expression {
            ScalarExpr::Column(column) => (None, column),
            ScalarExpr::QualifiedStar(name) => (name.namespace()?, name),
            ScalarExpr::QualifiedColumn { qualifier, column } => (Some(qualifier.as_str()), column),
            _ => return Ok(()),
        };
        if parameters.candidate(qualifier, column) {
            names.push((
                qualifier.map(str::to_owned),
                column.to_string(),
                sites.get(&AnalysisIdentity::from(expression)).copied(),
            ));
        }
        Ok(())
    })?;
    let index = Cell::new(0);
    let selection = |expr: &Expr| -> Result<Option<_>, SQLError> {
        let Some((qualifier, column)) = parameters.definition_candidate(expr)? else {
            return Ok(None);
        };
        let Some((owner, name, selected)) = names.get(index.get()) else {
            return Err(SQLError::Internal("missing parameter selection".into()));
        };
        if owner.as_deref() != qualifier || name != column {
            return Err(SQLError::Internal(
                "parameter selection out of order".into(),
            ));
        }
        Ok(Some((name, *selected)))
    };
    crate::catalog::stored_ast::visit_stored_statement_projections(
        statement,
        &mut |projection| {
            if projection.alias.is_none() && !matches!(projection.expr, Expr::QualifiedStar(_)) {
                if let Some((name, Some(_))) = selection(&projection.expr)? {
                    projection.alias = Some(name.clone());
                }
            }
            Ok(())
        },
        &mut |expression| {
            if let Some((name, selected)) = selection(expression)? {
                index.set(index.get() + 1);
                if let Some(selected) = selected {
                    *expression = selected.syntax(name);
                }
            }
            Ok(())
        },
    )?;
    if index.get() != names.len() {
        return Err(SQLError::Internal("unmatched parameter selection".into()));
    }
    Ok(true)
}
