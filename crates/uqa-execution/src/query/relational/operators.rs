//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Relational physical-operator assembly.

use super::aggregation::native_aggregate_keys;
use super::filter::attach_relational_filter;
use super::limit::attach_order_limit;
use super::ordering::{
    append_row_at_time_projection, attach_final_projection_order, order_projection,
    output_selection_positions, validate_distinct_ordering_with_control, FinalProjectionExecution,
};
use super::{build_set_projection, RelationalContext, RelationalResjunk};
use crate::aggregation::PhysicalAggregateExecutor;
use crate::query::projection::{physical_work_mem_bytes, projection_set_batch_size};
use crate::query::row_at_a_time::RowAtATime;
use crate::query::runtime::QueryRuntimeView;
use crate::query::CteScope;
use crate::{ColumnSelection, HashAggregate, PhysicalOperator, Project};
use std::sync::Arc;
use uqa_sql::plan::{ComputePlan, QueryBlockPlan};
use uqa_sql::semantics::sets::rewrite::{
    prepare_aggregate_operator_projection, prepare_group_set_projection,
};
use uqa_sql::semantics::{grouping_sets::prepare_grouping_sets, projection_columns};
use uqa_sql::{SQLError, SQLParam, ScalarExpr};

#[expect(
    clippy::too_many_lines,
    reason = "preserves SELECT schema and row identity"
)]
pub fn build_relational_operator<'a, S: Clone + 'static>(
    context: RelationalContext<'a, S>,
    operator: Box<dyn PhysicalOperator + 'a>,
    predicate: Option<uqa_sql::plan::OwnedScalarExpr>,
    statement: &QueryBlockPlan,
    params: &'a [SQLParam],
    ctes: &CteScope<S>,
    runtime: QueryRuntimeView<'a>,
) -> Result<(Box<dyn PhysicalOperator + 'a>, RelationalResjunk), SQLError> {
    crate::physical::construction::OperatorBuild::run(operator, |operator| {
        let resources = context.expressions.production_resources()?;
        let control = resources.control();
        let type_resolver = context.expression_scope(ctes)?;
        let mut resjunk = RelationalResjunk::default();
        let has_source = statement.from.is_some();
        let has_wildcard = statement.projections.iter().any(|projection| {
            matches!(
                projection.expr,
                ScalarExpr::Star | ScalarExpr::QualifiedStar(_)
            )
        });
        let has_groups = matches!(statement.compute, ComputePlan::Aggregate)
            && !(statement.group_by.is_empty() && statement.grouping_sets.is_empty());
        let computation = if has_wildcard || has_groups {
            let expanded = has_wildcard
                .then(|| {
                    uqa_sql::semantics::expand_bound_projection_stars_with_control(
                        &statement.projections,
                        operator.row_schema(),
                        operator.row_schema(),
                        &control,
                    )
                })
                .transpose()?;
            Some(statement.copy_computation_with_control(expanded, None, &control)?)
        } else {
            None
        };
        let statement = computation.as_deref().unwrap_or(statement);
        if statement.distinct {
            let mut constants = uqa_core::memory::ProductionVec::new(control);
            for (position, projection) in statement.projections.iter().enumerate() {
                control.check()?;
                if uqa_sql::type_resolution::comparison_key_is_constant(&projection.expr) {
                    constants.push_copy(position)?;
                }
            }
            resjunk.constant_distinct_columns = Some(constants.finish()?);
        }
        validate_distinct_ordering_with_control(statement, &control)?;
        if ctes.streams_command_progress() {
            operator.wrap(|operator| Box::new(RowAtATime::new(operator)));
        }
        if ctes.scans_backwards() && has_source {
            operator.wrap(|operator| crate::prepare_backward_scan(operator));
        }
        if let Some(clause) = statement.locking.first() {
            let output = crate::query::ordering::target_layout::build(
                &statement.projections,
                operator.row_schema(),
                false,
                &control,
            )?
            .output;
            let order_returns_set = statement.order_by.iter().try_fold(false, |found, order| {
                if found {
                    return Ok(true);
                }
                let expression = crate::query::ordering::resolve_order_expression_with_control(
                    &order.expr,
                    &output,
                    &control,
                )?;
                uqa_sql::semantics::sets::validation::expression_may_return_set_with_control(
                    context.catalog,
                    type_resolver.as_ref(),
                    expression,
                    operator.row_schema(),
                    params,
                    &control,
                )
            })?;
            if uqa_sql::semantics::sets::validation::expressions_may_return_set_with_control(
                context.catalog,
                type_resolver.as_ref(),
                statement.projections.iter().map(|p| &p.expr),
                operator.row_schema(),
                params,
                &control,
            )? || order_returns_set
            {
                return Err(SQLError::Unsupported(format!(
                    "{} is not allowed with set-returning functions in the target list",
                    clause.strength.sql_name()
                )));
            }
        }
        let evaluator = context.evaluator(params, ctes)?;
        operator.attach(|operator| {
            attach_relational_filter(context, operator, predicate, params, ctes, &evaluator)
        })?;
        let bound_group_statement = if matches!(statement.compute, ComputePlan::Aggregate) {
            prepare_grouping_sets(context.catalog, statement, operator.row_schema(), params)?
        } else {
            None
        };
        let statement = bound_group_statement.as_ref().unwrap_or(statement);
        let aggregate_outer = if matches!(statement.compute, ComputePlan::Aggregate) {
            ctes.row_lock_outer_row()
                .map(|outer| {
                    crate::aggregation::AggregateOuterRow::new(
                        outer,
                        operator.row_schema().physical_width(),
                    )
                })
                .transpose()?
        } else {
            None
        };
        let mut group_statement = None;
        if matches!(statement.compute, ComputePlan::Aggregate) {
            if let Some(plan) = prepare_group_set_projection(
                context.catalog,
                type_resolver.as_ref(),
                statement,
                operator.row_schema(),
                params,
            )? {
                operator.attach(|operator| {
                    build_set_projection(
                        operator,
                        context,
                        params,
                        ctes,
                        Arc::clone(&evaluator),
                        crate::query::set_projection::SetProjectionOutput {
                            projections: plan.projections,
                            pass_through: true,
                            batch_size: crate::DEFAULT_BATCH_SIZE,
                        },
                    )
                })?;
                group_statement = Some(plan.statement);
            }
        }
        let statement = group_statement.as_ref().unwrap_or(statement);

        match statement.compute {
            ComputePlan::Project => {
                if statement.order_by.is_empty() {
                    let labels = uqa_sql::semantics::projection_labels_with_control(
                        &statement.projections,
                        &[],
                        &control,
                    )?;
                    let distinct_output =
                        crate::query::ordering::identity_order_columns_with_control(
                            labels.iter(),
                            &control,
                        )?;
                    let mut distinct_inputs = uqa_core::memory::ProductionVec::new(control);
                    super::aggregation::visit_distinct_set_projections(
                        statement,
                        &distinct_output,
                        &control,
                        |index, column, expression| {
                            distinct_inputs.push_copy((index, column, expression))?;
                            Ok(())
                        },
                    )?;
                    resjunk.distinct_on.extend(
                        distinct_inputs
                            .iter()
                            .map(|(index, column, _)| (*index, *column)),
                    );
                    let owned_projections = || {
                        labels
                            .iter()
                            .zip(&statement.projections)
                            .map(|(label, projection)| {
                                crate::query::projection::owned_physical_projection(
                                    crate::query::projection::owned_projection_column(
                                        label, &control,
                                    )?,
                                    &projection.expr,
                                    &control,
                                )
                            })
                            .chain(distinct_inputs.iter().map(|(_, column, expression)| {
                                crate::query::projection::owned_physical_projection(
                                    control.finish(
                                        crate::ProjectionTarget::Internal(*column),
                                        control.empty_reservation(),
                                    )?,
                                    expression,
                                    &control,
                                )
                            }))
                    };
                    if !statement.locking.is_empty() {
                        let (physical, output) =
                            order_projection(&statement.projections, operator.row_schema())?;
                        let recheck_projections = physical.clone();
                        operator.wrap(|input| {
                            append_row_at_time_projection(input, physical, Arc::clone(&evaluator))
                        });
                        operator.attach(|operator| {
                            attach_order_limit(
                        operator,
                        statement,
                        &[],
                        context,
                        params,
                        ctes,
                        runtime,
                        Arc::clone(&evaluator),
                        Some(
                            crate::query::recheck_source::LockRowsRecheckInput::with_projections(
                                statement,
                                ctes,
                                false,
                                recheck_projections,
                                &control,
                            ),
                        ),
                    )
                        })?;
                        let output = output_selection_positions(operator.row_schema(), output)?;
                        operator.wrap(|operator| {
                            Box::new(ColumnSelection::with_physical_positions(operator, output))
                        });
                    } else if uqa_sql::semantics::sets::validation::expressions_may_return_set_with_control(
                        context.catalog, type_resolver.as_ref(),
                        statement.projections.iter().map(|projection| &projection.expr).chain(distinct_inputs.iter().map(|(_, _, expression)| *expression)),
                        operator.row_schema(), params, &control,
                    )? {
                        let work_mem = physical_work_mem_bytes(runtime)?;
                        // PostgreSQL evaluates set-returning target expressions above LockRows, so a rechecked tuple re-expands its rows from the substituted base tuple. Locks therefore attach below the set projection, and LIMIT is applied to the expanded output above.
                        operator.attach(|operator| {
                            super::attach_lock_rows(
                                context,
                                operator,
                                statement,
                                params,
                                ctes,
                                None,
                                Some(crate::query::recheck_source::LockRowsRecheckInput::new(
                                    statement, ctes, false, &control,
                                )),
                            )
                        })?;
                        operator.attach(|operator| {
                            crate::query::set_projection::build_owned_set_projection(
                                operator, context.catalog, Arc::clone(&type_resolver), params, Arc::clone(&evaluator),
                                (work_mem, &control),
                                crate::query::set_projection::SetProjectionOutput {
                                    projections: owned_projections(),
                                    pass_through: false,
                                    batch_size: projection_set_batch_size(statement, ctes),
                                },
                            )
                        })?;
                        let unlocked_statement = (!statement.locking.is_empty()).then(|| {
                            let mut unlocked = statement.clone();
                            unlocked.locking.clear();
                            unlocked
                        });
                        operator.attach(|operator| {
                            attach_order_limit(
                                operator,
                                unlocked_statement.as_ref().unwrap_or(statement),
                                &[],
                                context,
                                params,
                                ctes,
                                runtime,
                                evaluator,
                                None,
                            )
                        })?;
                    } else {
                        // PostgreSQL evaluates the target list before OFFSET discards rows, while LIMIT must still stop before the next unused target row is evaluated. A one-row pull boundary preserves both requirements.
                        if statement.limit.is_some() || statement.offset.is_some() {
                            operator.wrap(|operator| Box::new(RowAtATime::new(operator)));
                        }
                        let work_mem = runtime.work_mem_bytes()?;
                        operator.attach(|operator| {
                            let projections = owned_projections();
                            let project = Project::with_owned_target_evaluator(operator, projections, Arc::clone(&evaluator), &control)?;
                            project.with_memory_budget(work_mem).into_boxed(&control)
                        })?;
                        operator.attach(|operator| {
                            attach_order_limit(
                                operator,
                                statement,
                                &[],
                                context,
                                params,
                                ctes,
                                runtime,
                                Arc::clone(&evaluator),
                                Some(crate::query::recheck_source::LockRowsRecheckInput::new(
                                    statement, ctes, false, &control,
                                )),
                            )
                        })?;
                    }
                } else {
                    let inputs = super::aggregation::hidden_order::prepare(
                        statement,
                        &statement.projections,
                        &super::aggregation::hidden_order::SetFunctions {
                            catalog: context.catalog,
                            resolver: type_resolver.as_ref(),
                            schema: operator.row_schema(),
                            params,
                        },
                        &mut resjunk,
                        &control,
                    )?;
                    super::ordering::attach_prepared_order(
                        operator,
                        statement,
                        inputs,
                        FinalProjectionExecution {
                            context,
                            params,
                            ctes,
                            runtime,
                            evaluator: Arc::clone(&evaluator),
                        },
                        &control,
                    )?;
                }
            }
            ComputePlan::Aggregate => {
                let labels = uqa_sql::semantics::projection_labels_with_control(
                    &statement.projections,
                    &[],
                    &control,
                )?;
                let output = crate::query::ordering::identity_order_columns_with_control(
                    labels.iter(),
                    &control,
                )?;
                let (key_statement, targets) =
                    if let Some(keys) = native_aggregate_keys(statement, &output, &control)? {
                        resjunk.install_keys(keys.distinct_on, keys.order_by, &control);
                        (Some(keys.statement), Some(keys.targets))
                    } else {
                        (None, None)
                    };
                let internal_targets = targets
                    .as_ref()
                    .map_or(&[][..], |columns| columns.as_slice());
                let statement = key_statement.as_deref().unwrap_or(statement);
                let input_schema = operator.row_schema().clone();
                for expression in statement
                    .group_by
                    .iter()
                    .chain(statement.grouping_sets.iter().flatten())
                {
                    if let Some(ty) = evaluator.expression_type(expression, &input_schema)? {
                        crate::require_equality_operator(&ty)?;
                    }
                }
                let work_mem_bytes = physical_work_mem_bytes(runtime)?;
                let (output_plan, _output_memory) = prepare_aggregate_operator_projection(
                    context.catalog,
                    statement,
                    internal_targets,
                    &control,
                )?
                .into_parts();
                let aggregate_schema = projection_columns(&output_plan.statement.projections);
                let aggregate_types = output_plan
                    .statement
                    .projections
                    .iter()
                    .map(|projection| {
                        evaluator
                            .expression_type(&projection.expr, &input_schema)
                            .ok()
                            .flatten()
                    })
                    .collect::<Vec<_>>();
                let aggregate_row_schema =
                    crate::RowSchema::with_types(aggregate_schema.clone(), aggregate_types.clone());
                let aggregate_executor = PhysicalAggregateExecutor::with_outer_scope(
                    context.expression_scope(ctes)?,
                    &output_plan.statement,
                    params,
                    input_schema,
                    aggregate_row_schema,
                    work_mem_bytes,
                    aggregate_outer,
                )?;
                operator.wrap(|operator| {
                    Box::new(HashAggregate::with_typed_executor(
                        operator,
                        aggregate_schema,
                        aggregate_types,
                        Box::new(aggregate_executor),
                    ))
                });
                operator.attach(|operator| {
                    attach_final_projection_order(
                        operator,
                        (statement, &output),
                        output_plan.projections,
                        FinalProjectionExecution {
                            context,
                            params,
                            ctes,
                            runtime,
                            evaluator,
                        },
                    )
                })?;
            }
            ComputePlan::Window => {
                operator.attach(|operator| {
                    super::window_output::attach_window_output(
                        operator,
                        statement,
                        &mut resjunk,
                        type_resolver.as_ref(),
                        FinalProjectionExecution {
                            context,
                            params,
                            ctes,
                            runtime,
                            evaluator,
                        },
                    )
                })?;
            }
        }

        Ok(resjunk)
    })
}
