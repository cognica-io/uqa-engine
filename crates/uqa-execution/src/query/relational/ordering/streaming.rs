//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Place streaming target sets before or after sorting without splitting their evaluation level.

use super::FinalProjectionExecution;
use crate::physical::construction::OperatorBuild;
use crate::query::{
    ordering::{projected_order, OrderDeclarations},
    projection::{copy_physical_projection, projection_set_batch_size},
    relational::{
        build_set_projection,
        limit::{attach_ordered_slice, OrderedSlice},
    },
    set_projection::SetProjectionOutput,
    OutputColumnMapping, PhysicalProjection,
};
use std::sync::Arc;
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};
use uqa_sql::{
    plan::QueryBlockPlan, semantics::sets::validation::expression_may_return_set_with_control,
    SQLError,
};

pub(in crate::query::relational) fn attach_prepared_order<'a, S: Clone + 'static>(
    operator: &mut OperatorBuild<'a>,
    statement: &QueryBlockPlan,
    projected: super::super::aggregation::hidden_order::OrderedProjection,
    execution: FinalProjectionExecution<'a, '_, S>,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    let order = OrderDeclarations {
        terms: &statement.order_by,
        replacements: &projected.replacements,
    };
    if statement.locking.is_empty() {
        operator.attach(|input| {
            attach_order_projection(
                input,
                statement,
                order,
                &projected.output,
                projected.inputs,
                execution,
            )
        })?;
    } else {
        attach_locking_order_projection(
            operator,
            statement,
            (order, &projected.output),
            projected.inputs,
            execution,
            control,
        )?;
    }
    let mut slots = ProductionVec::new(*control);
    for (label, expression) in projected.output.iter() {
        control.check()?;
        slots.push_copy((
            label.as_str(),
            crate::query::ordering::output_slot(operator.row_schema(), label, expression)?,
        ))?;
    }
    operator.attach(|input| {
        Ok(Box::new(crate::ColumnSelection::with_physical_output(
            input,
            slots.iter().copied(),
            control,
        )?))
    })?;
    Ok(())
}

fn attach_order_projection<'a, S: Clone + 'static>(
    operator: Box<dyn crate::PhysicalOperator + 'a>,
    statement: &QueryBlockPlan,
    order: OrderDeclarations<'_>,
    output: &[OutputColumnMapping],
    projections: Produced<Vec<PhysicalProjection>>,
    execution: FinalProjectionExecution<'a, '_, S>,
) -> Result<Box<dyn crate::PhysicalOperator + 'a>, SQLError> {
    let (mut projections, _input_memory) = projections.into_parts();
    OperatorBuild::build(operator, |operator| {
        let resources = execution.context.expressions.production_resources()?;
        let control = resources.control();
        let projected = projected_order(order, output, &projections, &control)?;
        let returns_set =
            projection_setness(&projections, operator.row_schema(), &execution, &control)?;
        let sets_before_sort = projected
            .required
            .iter()
            .zip(returns_set.iter())
            .any(|(key, set)| *key && *set);
        let sets_after_sort = !sets_before_sort && returns_set.contains(&true);
        let (mut required, _required_memory) = projected.required.into_parts();
        if !sets_before_sort && !sets_after_sort {
            super::select_sort_inputs(
                &mut required,
                &projections,
                operator.row_schema(),
                statement,
                &execution,
                &control,
            )?;
        }
        let batch_size = projection_set_batch_size(statement, execution.ctes);
        if sets_before_sort {
            let mut before = required
                .iter()
                .zip(returns_set.iter())
                .map(|(key, set)| *key || *set);
            let selected =
                projections.extract_if(.., |_| before.next().expect("one flag per projection"));
            attach_order_set_targets(operator, selected, &execution, batch_size)?;
        } else {
            attach_scalar_order_targets(
                operator,
                projections
                    .iter()
                    .zip(required.iter())
                    .filter_map(|(projection, key)| key.then_some(projection)),
                &execution,
                true,
                &control,
            )?;
        }
        let mut selection = OrderedSlice {
            order,
            replacements: &projected.replacements,
            ..statement.into()
        };
        // A postponed target set expands the sorted input before OFFSET/LIMIT counts output rows.
        if sets_after_sort {
            selection.count = None;
        }
        operator.attach(|input| {
            super::super::limit::attach_projected_slice(
                input,
                selection,
                output,
                execution.clone(),
                None,
                false,
                |operator| {
                    if sets_after_sort {
                        return Ok(());
                    }
                    let pending =
                        projections
                            .iter()
                            .enumerate()
                            .filter_map(|(index, projection)| {
                                (sets_before_sort || !required[index]).then_some(projection)
                            });
                    attach_scalar_order_targets(operator, pending, &execution, false, &control)
                },
            )
        })?;
        if sets_after_sort {
            let selected = projections
                .into_iter()
                .zip(required.iter())
                .filter_map(|(projection, key)| (!key).then_some(projection));
            attach_order_set_targets(operator, selected, &execution, batch_size)?;
            operator.attach(|input| {
                attach_ordered_slice(
                    input,
                    OrderedSlice {
                        order,
                        ..statement.into()
                    },
                    output,
                    execution,
                    None,
                    true,
                )
            })?;
        }
        Ok(())
    })
}

fn attach_locking_order_projection<'a, S: Clone + 'static>(
    operator: &mut OperatorBuild<'a>,
    statement: &QueryBlockPlan,
    ordering: (OrderDeclarations<'_>, &[OutputColumnMapping]),
    projections: Produced<Vec<PhysicalProjection>>,
    execution: FinalProjectionExecution<'a, '_, S>,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    let (effective, output) = ordering;
    let ordered = !effective.terms.is_empty();
    let replacements = if ordered {
        let projected = projected_order(effective, output, &projections, control)?;
        let selected = |before| {
            projections
                .iter()
                .zip(projected.required.iter())
                .filter_map(move |(projection, key)| (*key == before).then_some(projection))
        };
        attach_scalar_order_targets(operator, selected(true), &execution, true, control)?;
        operator.attach(|input| {
            attach_ordered_slice(
                input,
                OrderedSlice {
                    order: effective,
                    replacements: &projected.replacements,
                    count: None,
                    locks: None,
                },
                output,
                execution.clone(),
                None,
                false,
            )
        })?;
        attach_scalar_order_targets(operator, selected(false), &execution, false, control)?;
        Some(projected.replacements)
    } else {
        attach_scalar_order_targets(operator, projections.iter(), &execution, false, control)?;
        None
    };
    let recheck = crate::query::recheck_source::LockRowsRecheckInput::with_owned_projections(
        statement,
        execution.ctes,
        ordered,
        projections,
        control,
    );
    operator.attach(|input| {
        attach_ordered_slice(
            input,
            OrderedSlice {
                order: effective,
                replacements: replacements.as_deref().map_or(&[], Vec::as_slice),
                ..statement.into()
            },
            output,
            execution,
            Some(recheck),
            false,
        )
    })
}

fn attach_order_set_targets<'a, S: Clone + 'static>(
    operator: &mut OperatorBuild<'a>,
    projections: impl IntoIterator<Item = PhysicalProjection>,
    execution: &FinalProjectionExecution<'a, '_, S>,
    batch_size: usize,
) -> Result<(), SQLError> {
    operator.attach(|input| {
        build_set_projection(
            input,
            execution.context,
            execution.params,
            execution.ctes,
            Arc::clone(&execution.evaluator),
            SetProjectionOutput {
                projections,
                pass_through: true,
                batch_size,
            },
        )
    })
}

pub(super) fn attach_scalar_order_targets<'a, 'p, S: Clone + 'static>(
    operator: &mut OperatorBuild<'a>,
    projections: impl Iterator<Item = &'p PhysicalProjection>,
    execution: &FinalProjectionExecution<'a, '_, S>,
    before_sort: bool,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    let mut projections = projections.peekable();
    if projections.peek().is_none() {
        return Ok(());
    }
    let work_mem = (before_sort || !execution.ctes.streams_command_progress())
        .then(|| execution.runtime.work_mem_bytes())
        .transpose()?;
    operator.attach(|input| {
        let project = crate::Project::appending_selected_targets(
            input,
            projections.map(|p| copy_physical_projection(p, control)),
            Arc::clone(&execution.evaluator),
            control,
        )?;
        let project = match work_mem {
            Some(bytes) => project.with_memory_budget(bytes),
            None => project.with_row_at_a_time_input(control)?,
        };
        project.into_boxed(control)
    })
}

fn projection_setness<S: Clone + 'static>(
    projections: &[PhysicalProjection],
    schema: &crate::RowSchema,
    execution: &FinalProjectionExecution<'_, '_, S>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<bool>>, SQLError> {
    let resolver = execution.context.expression_scope(execution.ctes)?;
    let mut setness = ProductionVec::new(*control);
    for (_, expression) in projections {
        setness.reserve(1)?;
        setness.push_copy(expression_may_return_set_with_control(
            execution.context.catalog,
            resolver.as_ref(),
            expression,
            schema,
            execution.params,
            control,
        )?)?;
    }
    Ok(setness.finish()?)
}
