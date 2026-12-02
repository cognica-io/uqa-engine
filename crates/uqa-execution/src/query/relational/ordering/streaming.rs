//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Place streaming target sets before or after sorting without splitting their evaluation level.

use super::FinalProjectionExecution;
use crate::physical::construction::OperatorBuild;
use crate::query::{
    ordering::projected_order,
    projection::{copy_physical_projection, projection_set_batch_size},
    relational::{
        build_set_projection,
        limit::{attach_ordered_slice, attach_presorted_limit, OrderedSlice},
    },
    set_projection::SetProjectionOutput,
    OutputColumnMapping, PhysicalProjection,
};
use std::sync::Arc;
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};
use uqa_sql::{
    plan::QueryBlockPlan, semantics::sets::validation::expression_may_return_set, SQLError,
};

pub(crate) fn attach_streaming_order_projection<'a, S: Clone + 'static>(
    operator: Box<dyn crate::PhysicalOperator + 'a>,
    statement: &QueryBlockPlan,
    output: &[OutputColumnMapping],
    mut projections: Vec<PhysicalProjection>,
    execution: FinalProjectionExecution<'a, '_, S>,
) -> Result<Box<dyn crate::PhysicalOperator + 'a>, SQLError> {
    OperatorBuild::build(operator, |operator| {
        let resources = execution.context.expressions.production_resources()?;
        let control = resources.control();
        let projected = projected_order(statement, output, &projections, &control)?;
        let returns_set =
            projection_setness(&projections, operator.row_schema(), &execution, &control)?;
        let sets_before_sort = projected
            .required
            .iter()
            .zip(returns_set.iter())
            .any(|(key, set)| *key && *set);
        let sets_after_sort = !sets_before_sort && returns_set.contains(&true);
        let batch_size = projection_set_batch_size(statement, execution.ctes);
        if sets_before_sort {
            let mut before = projected
                .required
                .iter()
                .zip(returns_set.iter())
                .map(|(key, set)| *key || *set);
            let selected =
                projections.extract_if(.., |_| before.next().expect("one flag per projection"));
            operator.attach(|input| {
                build_set_projection(
                    input,
                    execution.context,
                    execution.params,
                    execution.ctes,
                    Arc::clone(&execution.evaluator),
                    SetProjectionOutput {
                        projections: selected,
                        pass_through: true,
                        batch_size,
                    },
                )
            })?;
        } else {
            attach_scalar_order_targets(
                operator,
                projections
                    .iter()
                    .zip(projected.required.iter())
                    .filter_map(|(projection, key)| key.then_some(projection)),
                &execution,
                true,
                &control,
            )?;
        }
        let mut selection = OrderedSlice {
            replacements: &projected.replacements,
            ..statement.into()
        };
        // A postponed target set expands the sorted input before OFFSET/LIMIT counts output rows.
        if sets_after_sort {
            selection.count = None;
        }
        operator.attach(|input| {
            attach_ordered_slice(input, selection, output, execution.clone(), None, false)
        })?;
        if sets_after_sort {
            let selected = projections
                .into_iter()
                .zip(projected.required.iter())
                .filter_map(|(projection, key)| (!key).then_some(projection));
            operator.attach(|input| {
                build_set_projection(
                    input,
                    execution.context,
                    execution.params,
                    execution.ctes,
                    Arc::clone(&execution.evaluator),
                    SetProjectionOutput {
                        projections: selected,
                        pass_through: true,
                        batch_size,
                    },
                )
            })?;
            operator.attach(|input| attach_presorted_limit(input, statement, output, execution))?;
        } else if sets_before_sort {
            attach_scalar_order_targets(operator, projections.iter(), &execution, false, &control)?;
        } else {
            attach_scalar_order_targets(
                operator,
                projections
                    .iter()
                    .zip(projected.required.iter())
                    .filter_map(|(projection, key)| (!key).then_some(projection)),
                &execution,
                false,
                &control,
            )?;
        }
        Ok(())
    })
}

pub(in crate::query::relational) fn attach_locking_order_projection<'a, S: Clone + 'static>(
    operator: &mut OperatorBuild<'a>,
    statement: &QueryBlockPlan,
    ordering: (&QueryBlockPlan, &[OutputColumnMapping]),
    projections: Vec<PhysicalProjection>,
    execution: FinalProjectionExecution<'a, '_, S>,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    let (effective, output) = ordering;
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
                terms: &effective.order_by,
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
    let recheck = crate::query::recheck_source::LockRowsRecheckInput::with_projections(
        statement,
        execution.ctes,
        true,
        projections,
        control,
    );
    operator.attach(|input| {
        attach_ordered_slice(
            input,
            OrderedSlice {
                terms: &effective.order_by,
                replacements: &projected.replacements,
                ..statement.into()
            },
            output,
            execution,
            Some(recheck),
            false,
        )
    })
}

fn attach_scalar_order_targets<'a, 'p, S: Clone + 'static>(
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
    let work_mem = before_sort
        .then(|| execution.runtime.work_mem_bytes())
        .transpose()?;
    operator.attach(|input| {
        let project = crate::Project::appending_selected_targets(
            input,
            projections.map(|p| copy_physical_projection(p, control)),
            Arc::clone(&execution.evaluator),
            control,
        )?;
        Ok(Box::new(match work_mem {
            Some(bytes) => project.with_memory_budget(bytes),
            None => project.with_row_at_a_time_input(),
        }))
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
        setness.push_copy(expression_may_return_set(
            execution.context.catalog,
            resolver.as_ref(),
            expression,
            schema,
            execution.params,
        )?)?;
    }
    Ok(setness.finish()?)
}
