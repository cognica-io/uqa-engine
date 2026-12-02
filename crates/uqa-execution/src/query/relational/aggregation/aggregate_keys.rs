//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve aggregate sort keys against public targets and admit only the extra aggregate outputs they require.

use crate::query::{
    ordering::{
        identity_order_columns_with_control, one_based_output_position,
        output_target_position_with_control,
    },
    OutputColumnMapping,
};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};
use uqa_sql::{
    ast::InternalColumnRef,
    plan::{OrderPlan, ProjectionPlan, QueryBlockPlan},
    semantics::{aggregates::exprs_match_with_control, projection_labels_with_control},
    SQLError, ScalarExpr,
};

type Columns = Vec<(usize, InternalColumnRef)>;

pub struct AggregateKeyStatement {
    pub statement: QueryBlockPlan,
    pub targets: Columns,
    pub distinct_on: Columns,
    pub order_by: Columns,
}

pub(in crate::query::relational) struct NativeAggregateKeys {
    pub(in crate::query::relational) statement: Produced<QueryBlockPlan>,
    pub(in crate::query::relational) targets: Produced<Columns>,
    pub(in crate::query::relational) distinct_on: Produced<Columns>,
    pub(in crate::query::relational) order_by: Produced<Columns>,
}

struct Selection<'a> {
    additional: Produced<Vec<(InternalColumnRef, &'a ScalarExpr)>>,
    replacements: Produced<Vec<Option<ScalarExpr>>>,
    distinct_on: Produced<Columns>,
    order_by: Produced<Columns>,
}

fn select<'a>(
    statement: &'a QueryBlockPlan,
    output: &'a [OutputColumnMapping],
    control: &ProductionControl<'_>,
) -> Result<Option<Selection<'a>>, SQLError> {
    let mut additional = ProductionVec::new(*control);
    let mut distinct_on = ProductionVec::new(*control);
    let relation = super::visit_distinct_set_projections(
        statement,
        output,
        control,
        |index, column, expression| {
            additional.push_copy((column, expression))?;
            distinct_on.push_copy((index, column))?;
            Ok(())
        },
    )?;
    let mut order_by = ProductionVec::new(*control);
    let mut replacements = ProductionVec::new(*control);
    for (index, term) in statement.order_by.iter().enumerate() {
        control.check()?;
        let target = output_target_position_with_control(statement, &term.expr, output, control)?;
        let replacement = if let Some(target) = target {
            (!target.direct)
                .then(|| one_based_output_position(target.position))
                .transpose()?
        } else {
            // Public targets, aliases and ordinals were resolved above. Only previous hidden targets can supply this key.
            let mut column = None;
            for (existing, selected) in additional.iter() {
                if exprs_match_with_control(selected, &term.expr, control)? {
                    column = Some(*existing);
                    break;
                }
            }
            let column = match column {
                Some(column) => column,
                None => {
                    let column = relation.column(additional.len());
                    additional.push_copy((column, &term.expr))?;
                    column
                }
            };
            order_by.push_copy((index, column))?;
            Some(ScalarExpr::InternalColumn(column))
        };
        replacements.push_produced(control.finish(replacement, control.empty_reservation())?)?;
    }
    if additional.is_empty() && replacements.iter().all(Option::is_none) {
        return Ok(None);
    }
    Ok(Some(Selection {
        additional: additional.finish()?,
        replacements: replacements.finish()?,
        distinct_on: distinct_on.finish()?,
        order_by: order_by.finish()?,
    }))
}

pub(in crate::query::relational) fn native_aggregate_keys(
    statement: &QueryBlockPlan,
    output: &[OutputColumnMapping],
    control: &ProductionControl<'_>,
) -> Result<Option<NativeAggregateKeys>, SQLError> {
    let Some(selection) = select(statement, output, control)? else {
        return Ok(None);
    };
    let mut projections = ProductionVec::new(*control);
    for projection in &statement.projections {
        projections.reserve(1)?;
        projections.push_produced(projection.clone_with_control(control)?)?;
    }
    let mut targets = ProductionVec::new(*control);
    for &(column, expression) in selection.additional.iter() {
        targets.push_copy((projections.len(), column))?;
        projections.reserve(1)?;
        let (expr, memory) = expression.clone_with_control(control)?.into_parts();
        projections.push_produced(control.finish(ProjectionPlan { expr, alias: None }, memory)?)?;
    }
    let mut terms = ProductionVec::new(*control);
    for (order, replacement) in statement.order_by.iter().zip(selection.replacements.iter()) {
        terms.reserve(1)?;
        let (expr, memory) = replacement
            .as_ref()
            .unwrap_or(&order.expr)
            .clone_with_control(control)?
            .into_parts();
        terms.push_produced(control.finish(
            OrderPlan {
                expr,
                descending: order.descending,
                nulls: order.nulls,
            },
            memory,
        )?)?;
    }
    Ok(Some(NativeAggregateKeys {
        statement: statement.copy_computation_with_control(
            Some(projections.finish()?),
            Some(terms.finish()?),
            control,
        )?,
        targets: targets.finish()?,
        distinct_on: selection.distinct_on,
        order_by: selection.order_by,
    }))
}

pub fn prepare_aggregate_key_statement(
    statement: &QueryBlockPlan,
) -> Result<Option<AggregateKeyStatement>, SQLError> {
    let control = ProductionControl::uncontrolled();
    let labels = projection_labels_with_control(&statement.projections, &[], &control)?;
    let output = identity_order_columns_with_control(labels.iter(), &control)?;
    let Some(selection) = select(statement, &output, &control)? else {
        return Ok(None);
    };
    let mut statement = statement.clone();
    let mut targets = Vec::new();
    for &(column, expression) in selection.additional.iter() {
        targets.push((statement.projections.len(), column));
        statement.projections.push(ProjectionPlan {
            expr: expression.clone(),
            alias: None,
        });
    }
    let replacements = selection
        .replacements
        .into_uncontrolled()
        .expect("ordinary aggregate order");
    for (order, replacement) in statement.order_by.iter_mut().zip(replacements) {
        if let Some(expression) = replacement {
            order.expr = expression;
        }
    }
    Ok(Some(AggregateKeyStatement {
        statement,
        targets,
        distinct_on: selection
            .distinct_on
            .into_uncontrolled()
            .expect("ordinary DISTINCT keys"),
        order_by: selection
            .order_by
            .into_uncontrolled()
            .expect("ordinary ordering keys"),
    }))
}
