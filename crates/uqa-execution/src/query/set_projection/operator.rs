//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Physical set-returning projection operator.

use crate::RowProjectionValue;
use uqa_sql::routines::invocation::descriptions::RoutineCallDescriptions;

use super::{
    eval_call_arguments, Arc, Batch, ColumnType, ExecResult, OwnedPhysicalRow, PhysicalOperator,
    PhysicalRow, PlanSubqueryArena, ProjectionTarget, RowSchema, SQLError, SQLParam,
    ScalarEvalContext, ScalarExpr, SetExpansion, SetFunctionCall, SetFunctionRuntime,
    SetFunctionState, SetProjectionPlan, SharedExpressionEvaluator, Value,
};

pub struct SetProjection<'a> {
    child: Box<dyn PhysicalOperator + 'a>,
    runtime: Arc<dyn SetFunctionRuntime + 'a>,
    params: &'a [SQLParam],
    evaluator: SharedExpressionEvaluator<'a>,
    plan: crate::scalar::PreparedExpressions<SetProjectionPlan>,
    routine_descriptions: Vec<RoutineCallDescriptions>,
    schema: RowSchema,
    evaluation_schema: RowSchema,
    pass_through: bool,
    output_batch_size: usize,
    input: std::vec::IntoIter<OwnedPhysicalRow>,
    expansion: Option<SetExpansion>,
    exhausted: bool,
}

fn set_call_output_type(
    resolver: &dyn crate::FunctionTypeResolver,
    call: &SetFunctionCall,
    input_schema: &RowSchema,
    params: &[SQLParam],
) -> Option<ColumnType> {
    let expression = ScalarExpr::Func {
        order_syntax: uqa_sql::ast::FunctionOrderSyntax::Ordinary,
        name: call.name.clone(),
        binding: call.binding.clone(),
        args: call.args.clone(),
        distinct: false,
        order_by: Vec::new(),
        filter: None,
    };
    crate::scalar_type_with_resolver(&expression, input_schema, params, resolver)
        .ok()
        .flatten()
}

fn expansion_target(
    (target, expression): &(ProjectionTarget, ScalarExpr),
) -> Option<uqa_sql::ast::InternalColumnRef> {
    if matches!(expression, ScalarExpr::Star) {
        return None;
    }
    let ProjectionTarget::Internal(column) = target else {
        unreachable!("set-call expansion target must be an internal attribute");
    };
    Some(*column)
}

impl<'a> SetProjection<'a> {
    pub fn from_plan(
        child: Box<dyn PhysicalOperator + 'a>,
        runtime: Arc<dyn SetFunctionRuntime + 'a>,
        params: &'a [SQLParam],
        evaluator: SharedExpressionEvaluator<'a>,
        plan: SetProjectionPlan,
        pass_through: bool,
        output_batch_size: usize,
    ) -> Self {
        Self::from_plan_with_control(
            child,
            runtime,
            params,
            evaluator,
            plan,
            (pass_through, output_batch_size),
            &uqa_core::memory::ProductionControl::uncontrolled(),
        )
        .expect("ordinary set projection schema")
    }

    pub(super) fn from_plan_with_control(
        child: Box<dyn PhysicalOperator + 'a>,
        runtime: Arc<dyn SetFunctionRuntime + 'a>,
        params: &'a [SQLParam],
        evaluator: SharedExpressionEvaluator<'a>,
        mut plan: SetProjectionPlan,
        (pass_through, output_batch_size): (bool, usize),
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        assert!(
            pass_through,
            "set-call expansion always preserves its input"
        );
        let (child, (schema, evaluation_schema)) =
            crate::physical::construction::OperatorBuild::run(child, |input| {
                let input = input.row_schema();
                for call in &mut plan.calls {
                    for argument in &mut call.args {
                        *argument = evaluator.bind_type_introspection(argument.clone(), input);
                    }
                }
                let call_types = plan
                    .calls
                    .iter()
                    .map(|call| set_call_output_type(runtime.as_ref(), call, input, params))
                    .collect::<Vec<_>>();
                let calls = plan.calls.iter().zip(&call_types);
                let evaluation_schema = RowSchema::append_internal_set_results_with_control(
                    input,
                    calls
                        .clone()
                        .map(|(call, ty)| (call.placeholder, call, ty.as_ref())),
                    control,
                )?;
                let targets = plan.projections.iter().map(expansion_target);
                let schema = if targets
                    .clone()
                    .eq(plan.calls.iter().map(|call| Some(call.placeholder)))
                {
                    evaluation_schema.clone()
                } else {
                    RowSchema::append_internal_set_results_with_control(
                        input,
                        targets
                            .zip(calls)
                            .filter_map(|(target, (call, ty))| Some((target?, call, ty.as_ref()))),
                        control,
                    )?
                };
                Ok((schema, evaluation_schema))
            })?;
        let output_batch_size = output_batch_size.max(1);
        let routine_descriptions = (0..plan.calls.len())
            .map(|_| RoutineCallDescriptions::default())
            .collect();
        Ok(Self {
            child,
            runtime,
            params,
            evaluator,
            plan: crate::scalar::PreparedExpressions::new(plan, |plan, visit| {
                for call in &plan.calls {
                    for argument in &call.args {
                        visit(argument)?;
                    }
                }
                for (_, expression) in &plan.projections {
                    visit(expression)?;
                }
                Ok(())
            }),
            routine_descriptions,
            schema,
            evaluation_schema,
            pass_through,
            output_batch_size,
            input: Vec::new().into_iter(),
            expansion: None,
            exhausted: false,
        })
    }

    fn next_input(&mut self, demanded: bool) -> ExecResult<Option<OwnedPhysicalRow>> {
        loop {
            if let Some(row) = self.input.next() {
                return Ok(Some(row));
            }
            let Some(batch) = (if demanded {
                self.child.next_with_demand(crate::physical::demand::ONE)?
            } else {
                self.child.next()?
            }) else {
                return Ok(None);
            };
            self.input = batch.into_owned_rows().into_iter();
        }
    }

    fn call_state(
        &self,
        call: &SetFunctionCall,
        row: &OwnedPhysicalRow,
        descriptions: &uqa_sql::routines::invocation::descriptions::RoutineCallDescriptions,
    ) -> ExecResult<SetFunctionState> {
        let identity = call.name.to_ascii_lowercase();
        if uqa_sql::semantics::builtin_function_dispatch_name(&identity) == "unnest"
            && call.args.len() != 1
            && call.binding.as_ref().is_none_or(|binding| binding.builtin)
        {
            return Err(SQLError::UnknownFunction(
                "unnest with multiple arrays is only valid in FROM".into(),
            )
            .into());
        }
        let runtime = self.runtime.as_ref();
        let binding = call.binding.as_ref();
        let has_sql_function =
            runtime.has_user_function_with_descriptions(&call.name, binding, descriptions)?;
        if !runtime.has_registered_table_function(&identity) && has_sql_function {
            let subqueries = PlanSubqueryArena::new(runtime.subquery_plans(), Some(runtime));
            let context = ScalarEvalContext::from_row_lookup(row, self.params)
                .with_function_hook(runtime)
                .with_function_states(self.plan.calls())
                .with_subquery_runner(&subqueries)
                .with_physical_outer_row(&row.schema, &row.row);
            let arguments = eval_call_arguments(&call.args, &context)?;
            let result = match runtime.invoke_projection_function(
                &call.name,
                binding,
                &arguments,
                descriptions,
            )? {
                crate::routines::invocation::RoutineProjectionResult::Scalar(value) => {
                    return Ok(SetFunctionState::Scalar(value));
                }
                crate::routines::invocation::RoutineProjectionResult::Table(result) => result,
            };
            let output = super::registered_table_function_rows(&call.name, result, None, &[])?;
            return Ok(SetFunctionState::Set {
                columns: output.columns,
                rows: output.rows,
                exhausted: false,
            });
        }
        let table_call = super::TableFunctionCall {
            name: &call.name,
            binding,
            output_name: &call.name,
            relations: None,
            args: &call.args,
            function_states: Some(self.plan.calls()),
            routine_descriptions: Some(descriptions),
            alias: None,
            column_aliases: &[],
            ordinality: false,
            column_types: &[],
        };
        let output = runtime.table_function_rows(table_call, self.params, Some(row))?;
        Ok(SetFunctionState::Set {
            columns: output.columns,
            rows: output.rows,
            exhausted: false,
        })
    }

    fn start_expansion(&self, input: OwnedPhysicalRow) -> ExecResult<SetExpansion> {
        let mut calls = Vec::with_capacity(self.plan.calls.len());
        for (call, descriptions) in self.plan.calls.iter().zip(&self.routine_descriptions) {
            match self.call_state(call, &input, descriptions) {
                Ok(state) => calls.push(state),
                Err(error) => {
                    return crate::physical::with_cleanup(
                        Err(error),
                        super::close_calls(&mut calls),
                        "close earlier set-returning calls after initialization failure",
                    )
                }
            }
        }
        let has_set = calls
            .iter()
            .any(|call| matches!(call, SetFunctionState::Set { .. }));
        Ok(SetExpansion {
            input,
            calls,
            has_set,
            scalar_emitted: false,
        })
    }

    fn next_projected(&mut self) -> ExecResult<Option<PhysicalRow>> {
        let Some(expansion) = self.expansion.as_mut() else {
            return Ok(None);
        };
        let Some(values) = expansion.next_values()? else {
            return Ok(None);
        };
        let evaluation_row = expansion.input.row.clone().append_values(values);
        if self.pass_through {
            let mut output = (0..expansion.input.schema.physical_width())
                .map(RowProjectionValue::InputSlot)
                .collect::<Vec<_>>();
            for (_, expression) in self
                .plan
                .projections
                .iter()
                .filter(|(_, expression)| !matches!(expression, ScalarExpr::Star))
            {
                if let Some(position) =
                    crate::order_expression_position(&self.evaluation_schema, expression)
                {
                    output.push(self.evaluation_schema.physical_slot(position).map_or(
                        RowProjectionValue::Owned(Value::Null),
                        RowProjectionValue::InputSlot,
                    ));
                } else {
                    output.push(RowProjectionValue::Owned(
                        self.evaluator.evaluate_physical_with_function_states(
                            expression,
                            &self.evaluation_schema,
                            &evaluation_row,
                            self.plan.calls(),
                        )?,
                    ));
                }
            }
            return Ok(Some(evaluation_row.project_with_values(output)));
        }

        let mut output = Vec::with_capacity(self.schema.len());
        for (_, expression) in &self.plan.projections {
            if matches!(expression, ScalarExpr::Star) {
                for position in 0..expansion.input.schema.len() {
                    if self
                        .evaluator
                        .star_position_visible(&expansion.input.schema, position)
                    {
                        output.push(expansion.input.schema.physical_slot(position).map_or(
                            RowProjectionValue::Owned(Value::Null),
                            RowProjectionValue::InputSlot,
                        ));
                    }
                }
            } else if let Some(position) =
                crate::order_expression_position(&self.evaluation_schema, expression)
            {
                output.push(self.evaluation_schema.physical_slot(position).map_or(
                    RowProjectionValue::Owned(Value::Null),
                    RowProjectionValue::InputSlot,
                ));
            } else {
                output.push(RowProjectionValue::Owned(
                    self.evaluator.evaluate_physical_with_function_states(
                        expression,
                        &self.evaluation_schema,
                        &evaluation_row,
                        self.plan.calls(),
                    )?,
                ));
            }
        }
        Ok(Some(
            evaluation_row
                .project_with_values(output)
                .without_lock_origins(),
        ))
    }
}

impl SetProjection<'_> {
    fn close_expansion(&mut self) -> ExecResult<()> {
        self.expansion
            .take()
            .map_or(Ok(()), |mut expansion| expansion.close())
    }

    fn pull(&mut self, demand: Option<std::num::NonZeroUsize>) -> ExecResult<Option<Batch>> {
        let batch_size = demand.map_or(self.output_batch_size, |rows| {
            rows.get().min(self.output_batch_size)
        });
        if self.exhausted && self.expansion.is_none() {
            return Ok(None);
        }
        let mut output = Vec::with_capacity(batch_size);
        while output.len() < batch_size {
            if let Some(row) = self.next_projected()? {
                output.push(row);
                continue;
            }
            self.close_expansion()?;
            if let Some(input) = self.next_input(demand.is_some())? {
                self.expansion = Some(self.start_expansion(input)?);
            } else {
                self.exhausted = true;
                break;
            }
        }
        if output.is_empty() {
            return Ok(None);
        }
        Ok(Some(Batch::from_physical_rows(self.schema.clone(), output)))
    }
}

impl PhysicalOperator for SetProjection<'_> {
    fn row_schema(&self) -> &RowSchema {
        &self.schema
    }

    fn open(&mut self) -> ExecResult<()> {
        self.input = Vec::new().into_iter();
        self.close_expansion()?;
        self.exhausted = false;
        self.child.open()
    }

    fn next(&mut self) -> ExecResult<Option<Batch>> {
        self.pull(None)
    }

    fn next_with_demand(&mut self, rows: std::num::NonZeroUsize) -> ExecResult<Option<Batch>> {
        self.pull(Some(rows))
    }

    fn close(&mut self) -> ExecResult<()> {
        self.input = Vec::new().into_iter();
        let expansion = self.close_expansion();
        self.exhausted = true;
        crate::physical::with_cleanup(expansion, self.child.close(), "close set projection input")
    }
}
