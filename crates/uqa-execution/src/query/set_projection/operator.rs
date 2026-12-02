//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Physical set-returning projection operator.

use crate::RowProjectionValue;
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};
use uqa_sql::plan::OwnedScalarExpr;
use uqa_sql::routines::invocation::descriptions::RoutineCallDescriptions;
use uqa_sql::semantics::sets::rewrite::OwnedSetCall;

use super::{
    eval_call_arguments, Arc, Batch, ExecResult, OwnedPhysicalRow, PhysicalOperator, PhysicalRow,
    PlanSubqueryArena, ProjectionTarget, RowSchema, SQLError, SQLParam, ScalarEvalContext,
    ScalarExpr, SetExpansion, SetFunctionCall, SetFunctionRuntime, SetFunctionState,
    SetProjectionPlan, SharedExpressionEvaluator, Value,
};

pub struct SetProjection<'a> {
    child: Box<dyn PhysicalOperator + 'a>,
    runtime: Arc<dyn SetFunctionRuntime + 'a>,
    params: &'a [SQLParam],
    evaluator: SharedExpressionEvaluator<'a>,
    plan: crate::scalar::PreparedExpressions<Produced<SetProjectionPlan>>,
    routine_descriptions: Produced<Vec<RoutineCallDescriptions>>,
    schema: RowSchema,
    evaluation_schema: RowSchema,
    output_batch_size: usize,
    input: std::vec::IntoIter<OwnedPhysicalRow>,
    expansion: Option<SetExpansion>,
    exhausted: bool,
}

struct PreparedSetCall {
    call: Produced<SetFunctionCall>,
    ty: Option<Produced<uqa_sql::ColumnType>>,
}

fn prepare_set_call(
    mut call: OwnedSetCall,
    evaluator: &dyn crate::ExpressionEvaluator,
    resolver: &dyn crate::FunctionTypeResolver,
    schema: &RowSchema,
    params: &[SQLParam],
    control: &ProductionControl<'_>,
) -> Result<PreparedSetCall, SQLError> {
    let ScalarExpr::Func { args, .. } = &*call.expression else {
        unreachable!("set function")
    };
    let argument_count = args.len();
    call.expression = call.expression.map_children(control, |index, expression| {
        if index >= argument_count {
            return Ok(expression);
        }
        if control.budget().is_none() {
            let (expression, _) = expression.finish(control)?.into_parts();
            return Ok(OwnedScalarExpr::uncontrolled(
                evaluator.bind_type_introspection(expression, schema),
            ));
        }
        evaluator.bind_type_introspection_owned(expression, schema, control)
    })?;
    let ty = match uqa_sql::scalar_type_with_resolver_and_control(
        &call.expression,
        schema,
        params,
        Some(resolver),
        control,
    ) {
        Ok(ty) => ty,
        Err(error) if matches!(error.sqlstate(), Some("53200" | "57014")) => return Err(error),
        Err(_) => None,
    };
    Ok(PreparedSetCall {
        call: call.finish(control)?,
        ty,
    })
}

fn expansion_target(
    (target, expression): &super::PhysicalProjection,
) -> Option<uqa_sql::ast::InternalColumnRef> {
    if matches!(expression, ScalarExpr::Star) {
        return None;
    }
    let ProjectionTarget::Internal(column) = target else {
        unreachable!("set-call expansion target must be an internal attribute")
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
        assert!(
            pass_through,
            "set-call expansion always preserves its input"
        );
        let control = ProductionControl::uncontrolled();
        let calls = plan.calls.into_iter().map(|call| OwnedSetCall {
            placeholder: call.placeholder,
            level: call.level,
            expression: OwnedScalarExpr::uncontrolled(ScalarExpr::Func {
                order_syntax: uqa_sql::ast::FunctionOrderSyntax::Ordinary,
                name: call.name,
                binding: call.binding,
                args: call.args,
                distinct: false,
                order_by: Vec::new(),
                filter: None,
            }),
        });
        let projections = control
            .finish(plan.projections, None)
            .expect("ordinary set projections");
        Self::from_level(
            child,
            runtime,
            params,
            evaluator,
            calls,
            (Some(projections), output_batch_size),
            &control,
        )
        .expect("ordinary set projection")
    }

    pub(super) fn from_level(
        child: Box<dyn PhysicalOperator + 'a>,
        runtime: Arc<dyn SetFunctionRuntime + 'a>,
        params: &'a [SQLParam],
        evaluator: SharedExpressionEvaluator<'a>,
        selected: impl IntoIterator<Item = OwnedSetCall>,
        (targets, output_batch_size): (Option<Produced<Vec<super::PhysicalProjection>>>, usize),
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let (child, (plan, schema, evaluation_schema, routine_descriptions)) =
            crate::physical::construction::OperatorBuild::run(child, |input| {
                let input = input.row_schema();
                let mut calls = ProductionVec::new(*control);
                let mut types = ProductionVec::new(*control);
                let mut descriptions = ProductionVec::new(*control);
                let mut generated = ProductionVec::new(*control);
                for call in selected {
                    calls.reserve(1)?;
                    let PreparedSetCall { call, ty } = prepare_set_call(
                        call,
                        evaluator.as_ref(),
                        runtime.as_ref(),
                        input,
                        params,
                        control,
                    )?;
                    types.push_produced(control.finish(ty, control.empty_reservation())?)?;
                    if targets.is_none() {
                        generated.push_produced(control.finish(
                            (
                                ProjectionTarget::Internal(call.placeholder),
                                ScalarExpr::InternalColumn(call.placeholder),
                            ),
                            control.empty_reservation(),
                        )?)?;
                    }
                    descriptions.push_produced(control.finish(
                        RoutineCallDescriptions::default(),
                        control.empty_reservation(),
                    )?)?;
                    calls.push_produced(call)?;
                }
                let projections = match targets {
                    Some(targets) => targets,
                    None => generated.finish()?,
                };
                let calls = calls.finish()?;
                let columns = calls.iter().zip(types.iter());
                let evaluation_schema = RowSchema::append_internal_typed_with_control(
                    input,
                    columns
                        .clone()
                        .map(|(call, ty)| (call.placeholder, ty.as_deref())),
                    control,
                )?;
                let slots = projections.iter().map(expansion_target);
                let schema = if slots
                    .clone()
                    .eq(calls.iter().map(|call| Some(call.placeholder)))
                {
                    evaluation_schema.clone()
                } else {
                    RowSchema::append_internal_typed_with_control(
                        input,
                        slots
                            .zip(columns)
                            .filter_map(|(slot, (_, ty))| Some((slot?, ty.as_deref()))),
                        control,
                    )?
                };
                let (projections, projection_memory) = projections.into_parts();
                let (calls, call_memory) = calls.into_parts();
                let memory = control.combine(
                    control.combine(call_memory, projection_memory),
                    control.reserve(size_of::<Self>())?,
                );
                let plan = control.finish(SetProjectionPlan { projections, calls }, memory)?;
                let plan = crate::scalar::PreparedExpressions::new_with_control(
                    plan,
                    |plan, visit| {
                        for call in &plan.calls {
                            for argument in &call.args {
                                visit(argument)?;
                            }
                        }
                        for (_, expression) in &plan.projections {
                            visit(expression)?;
                        }
                        Ok(())
                    },
                    control,
                )?;
                Ok((plan, schema, evaluation_schema, descriptions.finish()?))
            })?;
        Ok(Self {
            child,
            runtime,
            params,
            evaluator,
            plan,
            routine_descriptions,
            schema,
            evaluation_schema,
            output_batch_size: output_batch_size.max(1),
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
        for (call, descriptions) in self.plan.calls.iter().zip(self.routine_descriptions.iter()) {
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
        Ok(Some(evaluation_row.project_with_values(output)))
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
