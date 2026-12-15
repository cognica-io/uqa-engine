//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Materialize the grouping columns used by aggregate evaluation.

use crate::{ColumnIdentity, OwnedPhysicalRow, PhysicalRow, RowSchema};
use uqa_core::Value;
use uqa_sql::plan::QueryBlockPlan;
use uqa_sql::ScalarExpr;

pub use uqa_sql::semantics::aggregates::*;

#[derive(Clone)]
pub(super) struct GroupingPlan {
    pub statement: QueryBlockPlan,
    pub relaxed: bool,
    pub targets: Vec<ScalarExpr>,
    pub templates: Vec<super::AggregateAccumulatorTemplate>,
}

#[derive(PartialEq, Eq)]
pub(super) enum GroupingStrategy {
    Adaptive,
    Optimistic,
    Sorted,
}

impl GroupingPlan {
    pub(super) fn compile(
        context: &dyn super::QueryExpressionContext,
        statement: QueryBlockPlan,
        relaxed: bool,
        input_schema: &RowSchema,
        params: &[super::SQLParam],
    ) -> Result<Self, super::SQLError> {
        let targets = aggregate_targets(context, &statement)
            .into_iter()
            .map(|target| {
                crate::bind_type_introspection_with_resolver(
                    target.clone(),
                    input_schema,
                    params,
                    context,
                )
            })
            .collect::<Vec<_>>();
        let templates =
            super::aggregate_accumulator_templates(context, &targets, input_schema, params)?;
        Ok(Self {
            statement,
            relaxed,
            targets,
            templates,
        })
    }

    /// DISTINCT states need input replay on overflow. Only fixed transitions
    /// without ordered inputs can spill independently and merge their states.
    pub(super) fn strategy(&self, hashing: bool) -> GroupingStrategy {
        if !hashing {
            return GroupingStrategy::Sorted;
        }
        let mut strategy = GroupingStrategy::Adaptive;
        if !self.statement.group_by.is_empty() {
            for (target, template) in self.targets.iter().zip(&self.templates) {
                let ScalarExpr::Func {
                    distinct, order_by, ..
                } = target
                else {
                    return GroupingStrategy::Sorted;
                };
                if !order_by.is_empty()
                    || template
                        .state_plan()
                        .is_none_or(super::AggregateStatePlan::retains_values)
                {
                    return GroupingStrategy::Sorted;
                }
                if *distinct {
                    strategy = GroupingStrategy::Optimistic;
                }
            }
        }
        strategy
    }
}

pub(super) fn group_key_types(
    group_by: &[ScalarExpr],
    schema: &RowSchema,
    params: &[uqa_sql::SQLParam],
    context: &dyn super::QueryExpressionContext,
) -> Result<Vec<crate::relational::SortKeyType>, uqa_sql::SQLError> {
    group_by
        .iter()
        .map(|expr| {
            let ty = crate::scalar_type_with_resolver(expr, schema, params, context)?;
            Ok(crate::relational::SortKeyType::bound(ty, expr, schema))
        })
        .collect()
}

pub fn group_context_row(stmt: &QueryBlockPlan, group_values: &[Value]) -> OwnedPhysicalRow {
    group_key_row(&stmt.group_by, group_values)
}

pub(super) fn group_key_row(group_by: &[ScalarExpr], group_values: &[Value]) -> OwnedPhysicalRow {
    let mut columns = Vec::new();
    let mut identities = Vec::new();
    let mut values = Vec::new();
    for (expr, value) in group_by.iter().zip(group_values) {
        match expr {
            ScalarExpr::Column(column) => {
                columns.push(column.to_string());
                identities.push(ColumnIdentity::unqualified(column.clone()));
                values.push(value.clone());
            }
            ScalarExpr::QualifiedColumn { qualifier, column } => {
                columns.push(column.to_string());
                identities.push(ColumnIdentity::qualified(qualifier.clone(), column.clone()));
                values.push(value.clone());
            }
            _ => {}
        }
    }
    let schema = RowSchema::with_identities(columns, identities, vec![None; values.len()]);
    OwnedPhysicalRow::new(schema, PhysicalRow::from_values(values))
}
