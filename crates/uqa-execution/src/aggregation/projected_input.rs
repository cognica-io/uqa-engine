//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Compiled aggregate inputs for borrowed positional document rows.

use crate::{RowSchema, ScalarEvalContext, ScalarExpr};
use uqa_sql::expr::RowLookup;
use uqa_sql::SQLError;

use super::{AggregateAccumulator, AggregateAccumulatorTemplate, AggregateOperation};

mod integer;

use integer::{ProjectedIntegerExpression, ProjectedIntegerValue};

pub(super) struct ProjectedAggregatePlans {
    plans: Vec<ProjectedAggregatePlan>,
    all_direct: bool,
}

enum ProjectedAggregatePlan {
    Direct(ProjectedAggregateInput),
    General,
}

enum ProjectedAggregateInput {
    CountOne,
    Slot(usize),
    IntegerExpression(Box<IntegerInput>),
}

/// Keep both representations of an arithmetic input together. Counts and
/// positional loads need neither an instruction sequence nor a scalar tree.
struct IntegerInput {
    expression: ProjectedIntegerExpression,
    fallback: ScalarExpr,
}

impl ProjectedAggregatePlans {
    pub(super) fn compile(
        templates: &[AggregateAccumulatorTemplate],
        aggregate_targets: &[ScalarExpr],
        input_schema: &RowSchema,
    ) -> Self {
        let plans = aggregate_targets
            .iter()
            .zip(templates)
            .map(|(expression, template)| {
                compile_plan(template.operation(), expression, input_schema)
            })
            .collect::<Vec<_>>();
        let all_direct = plans
            .iter()
            .all(|plan| matches!(plan, ProjectedAggregatePlan::Direct(_)));
        Self { plans, all_direct }
    }

    pub(super) fn counts_rows(&self) -> bool {
        !self.plans.is_empty()
            && self.plans.iter().all(|plan| {
                matches!(
                    plan,
                    ProjectedAggregatePlan::Direct(ProjectedAggregateInput::CountOne)
                )
            })
    }

    pub(super) fn all_direct(&self) -> bool {
        self.all_direct
    }

    pub(super) fn observe_direct<Row: RowLookup>(
        &self,
        accumulators: &mut [AggregateAccumulator],
        row: &Row,
        input_schema: &RowSchema,
        params: &[uqa_sql::SQLParam],
        enums: Option<&dyn uqa_sql::expr::enums::EnumLabelCatalog>,
    ) -> Result<(), SQLError> {
        if !self.all_direct || self.plans.len() != accumulators.len() {
            return Err(SQLError::Internal(
                "direct projected aggregate plan lost target alignment".into(),
            ));
        }
        for (accumulator, plan) in accumulators.iter_mut().zip(&self.plans) {
            let ProjectedAggregatePlan::Direct(input) = plan else {
                unreachable!("all_direct excludes general aggregate plans");
            };
            input.observe(accumulator, row, enums, |fallback| {
                let context =
                    ScalarEvalContext::from_row_lookup(row, params).with_row_schema(input_schema);
                crate::eval_scalar(fallback, &context)
            })?;
        }
        Ok(())
    }

    pub(super) fn observe<Row: RowLookup>(
        &self,
        accumulators: &mut [AggregateAccumulator],
        aggregate_targets: &[ScalarExpr],
        row: &Row,
        context: &ScalarEvalContext<'_>,
    ) -> Result<(), SQLError> {
        if self.plans.len() != accumulators.len() || self.plans.len() != aggregate_targets.len() {
            return Err(SQLError::Internal(
                "projected aggregate plan lost target alignment".into(),
            ));
        }
        let enums = context
            .function_hook()
            .and_then(uqa_sql::expr::EngineHook::enum_labels);
        for (index, plan) in self.plans.iter().enumerate() {
            match plan {
                ProjectedAggregatePlan::Direct(input) => {
                    input.observe(&mut accumulators[index], row, enums, |fallback| {
                        crate::eval_scalar(fallback, context)
                    })?;
                }
                ProjectedAggregatePlan::General => super::sort_fallback::observe_target(
                    &mut accumulators[index],
                    &aggregate_targets[index],
                    context,
                )?,
            }
        }
        Ok(())
    }
}

impl ProjectedAggregateInput {
    #[inline]
    fn observe<Row: RowLookup>(
        &self,
        accumulator: &mut AggregateAccumulator,
        row: &Row,
        enums: Option<&dyn uqa_sql::expr::enums::EnumLabelCatalog>,
        evaluate: impl FnOnce(&ScalarExpr) -> Result<uqa_core::Value, SQLError>,
    ) -> Result<(), SQLError> {
        match self {
            Self::CountOne => accumulator.observe_projected(&uqa_core::Value::Int(1), enums),
            Self::Slot(slot) => match row.positional_column(*slot) {
                Some(value) => accumulator.observe_projected(value, enums),
                None => Ok(()),
            },
            Self::IntegerExpression(input) => input.observe(accumulator, row, enums, evaluate),
        }
    }
}

impl IntegerInput {
    fn observe<Row: RowLookup>(
        &self,
        accumulator: &mut AggregateAccumulator,
        row: &Row,
        enums: Option<&dyn uqa_sql::expr::enums::EnumLabelCatalog>,
        evaluate: impl FnOnce(&ScalarExpr) -> Result<uqa_core::Value, SQLError>,
    ) -> Result<(), SQLError> {
        match self.expression.evaluate(row)? {
            ProjectedIntegerValue::Integer(value) => {
                accumulator.observe_projected(&uqa_core::Value::Int(value), enums)
            }
            ProjectedIntegerValue::Null => Ok(()),
            ProjectedIntegerValue::General => {
                accumulator.observe_projected(&evaluate(&self.fallback)?, enums)
            }
        }
    }
}

fn compile_plan(
    operation: Option<AggregateOperation>,
    expression: &ScalarExpr,
    input_schema: &RowSchema,
) -> ProjectedAggregatePlan {
    let ScalarExpr::Func {
        args,
        distinct,
        order_by,
        filter,
        ..
    } = expression
    else {
        return ProjectedAggregatePlan::General;
    };
    let Some(operation) = operation else {
        return ProjectedAggregatePlan::General;
    };
    if filter.is_some()
        || *distinct
        || !order_by.is_empty()
        || operation.is_ordered_set()
        || operation == AggregateOperation::StringAggregate
        || operation.is_json_object()
        || operation.is_json_array()
    {
        return ProjectedAggregatePlan::General;
    }
    if operation == AggregateOperation::Count
        && (args.is_empty() || matches!(args.as_slice(), [ScalarExpr::Star]))
    {
        return ProjectedAggregatePlan::Direct(ProjectedAggregateInput::CountOne);
    }
    let Some(argument) = args.first() else {
        return ProjectedAggregatePlan::General;
    };
    if let Some(slot) = column_slot(argument, input_schema) {
        return ProjectedAggregatePlan::Direct(ProjectedAggregateInput::Slot(slot));
    }
    let Some(integer) = ProjectedIntegerExpression::compile(argument, input_schema) else {
        return ProjectedAggregatePlan::General;
    };
    ProjectedAggregatePlan::Direct(ProjectedAggregateInput::IntegerExpression(Box::new(
        IntegerInput {
            expression: integer,
            fallback: argument.clone(),
        },
    )))
}

pub(super) fn column_slot(expression: &ScalarExpr, input_schema: &RowSchema) -> Option<usize> {
    match expression {
        ScalarExpr::Column(column) => input_schema.unqualified_position(column),
        ScalarExpr::QualifiedColumn { qualifier, column } => {
            input_schema.qualified_position(qualifier, column)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests;
