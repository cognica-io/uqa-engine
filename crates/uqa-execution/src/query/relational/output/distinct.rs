//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve DISTINCT keys once and retain the selected equality or ordering state.

use super::{OperatorBuild, RelationalContext, RelationalResjunk};
use crate::query::ordering::{
    distinct_output_target_position_with_control, identity_order_columns_with_control,
    prior_distinct_key_index_with_control,
};
use crate::query::CTEScope;
use crate::Distinct;
use std::borrow::Cow;
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};
use uqa_sql::{ast::InternalColumnRef, plan::QueryBlockPlan, SQLError, SQLParam, ScalarExpr};

#[derive(Clone, Copy)]
enum Key<'a> {
    Position(usize),
    Internal(InternalColumnRef),
    Expression(&'a ScalarExpr),
}

impl<'a> Key<'a> {
    fn expression(self) -> Cow<'a, ScalarExpr> {
        match self {
            Self::Position(index) => Cow::Owned(ScalarExpr::Position(index)),
            Self::Internal(column) => Cow::Owned(ScalarExpr::InternalColumn(column)),
            Self::Expression(expression) => Cow::Borrowed(expression),
        }
    }
}

fn resolve_keys<'a>(
    statement: &'a QueryBlockPlan,
    columns: &[String],
    resjunk: &RelationalResjunk,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<Key<'a>>>, SQLError> {
    let mut keys = ProductionVec::new(*control);
    if statement.distinct_on.is_empty() {
        for position in 0..columns.len() {
            keys.push_copy(Key::Position(position))?;
        }
    } else {
        let output = identity_order_columns_with_control(columns, control)?;
        for (index, expression) in statement.distinct_on.iter().enumerate() {
            control.check()?;
            let key =
                if let Some((_, column)) = resjunk.distinct_on.iter().find(|(i, _)| *i == index) {
                    Key::Internal(*column)
                } else if let Some(prior) = prior_distinct_key_index_with_control(
                    statement, index, expression, &output, control,
                )? {
                    keys[prior]
                } else if let Some(target) = distinct_output_target_position_with_control(
                    statement, expression, &output, control,
                )? {
                    Key::Position(target.position)
                } else {
                    Key::Expression(expression)
                };
            keys.push_copy(key)?;
        }
    }
    Ok(keys.finish()?)
}

pub(super) fn attach<'a, S: Clone + 'static>(
    operator: &mut OperatorBuild<'a>,
    statement: &QueryBlockPlan,
    output: (&[String], &RelationalResjunk),
    context: RelationalContext<'a, S>,
    params: &'a [SQLParam],
    ctes: &CTEScope<S>,
    work_mem: usize,
) -> Result<(), SQLError> {
    let (columns, resjunk) = output;
    let resolver = context.expression_scope(ctes)?;
    let resources = context.expressions.production_resources()?;
    let control = resources.control();
    let sources = resolve_keys(statement, columns, resjunk, &control)?;
    let whole_row = statement.distinct_on.is_empty();
    let mut keys = ProductionVec::new(control);
    let mut types = ProductionVec::new(control);
    let mut support = uqa_sql::type_resolution::ComparisonKeySupport::default();
    let mut ordered = false;
    for source in sources.iter().copied() {
        control.check()?;
        let expression = source.expression();
        if match expression.as_ref() {
            ScalarExpr::Position(position) => resjunk
                .constant_distinct_columns
                .as_ref()
                .is_some_and(|columns| columns.contains(position)),
            expression => uqa_sql::type_resolution::comparison_key_is_constant(expression),
        } {
            continue;
        }
        let ty = match (whole_row, source) {
            (true, Key::Position(position)) => operator
                .row_schema()
                .column_type(position)
                .map(|ty| ty.clone_with_control(&control))
                .transpose()?,
            _ => uqa_sql::type_resolution::scalar_type_with_control(
                &expression,
                operator.row_schema(),
                params,
                &control,
            )?,
        };
        let ty = if let Some(ty) = ty {
            uqa_sql::type_resolution::require_equality_operator_with_resolver(
                &ty,
                resolver.as_ref(),
                &control,
            )?;
            support.include_with_control(&ty, resolver.as_ref(), &control)?;
            ordered |= uqa_sql::expr::type_comparison_can_fail(&ty);
            let (ty, memory) = ty.into_parts();
            control.finish(Some(ty), memory)?
        } else {
            control.finish(None, control.empty_reservation())?
        };
        let (ty, reservation) = ty.into_parts();
        let bound = crate::relational::SortKeyType::bound(ty, &expression, operator.row_schema());
        types.push_produced(control.finish(bound, reservation)?)?;
        keys.reserve(1)?;
        let key = match expression {
            Cow::Owned(inline) => control.finish(inline, control.empty_reservation())?,
            Cow::Borrowed(expression) => expression.clone_with_control(&control)?,
        };
        keys.push_produced(key)?;
    }
    support.require_implementation("DISTINCT")?;
    let evaluator = context.evaluator(params, ctes)?;
    if statement.distinct_scan_key().is_some()
        && columns.len() == 1
        && keys.len() == 1
        && support.ordering
        && operator
            .output_ordering()
            .first()
            .is_some_and(|key| key.position == 0)
    {
        return crate::distinct::ordered::adjacent_column(
            operator,
            types.finish()?,
            evaluator,
            &control,
        );
    }
    if !support.hashing || (ordered && support.ordering) {
        let keys = keys.finish()?;
        let types = types.finish()?;
        operator.attach(|input| {
            crate::distinct::ordered::with_control(
                input, keys, types, evaluator, work_mem, &control,
            )
        })
    } else if whole_row && keys.len() == columns.len() {
        operator.wrap(|input| {
            Box::new(Distinct::all_with_work_mem(input, work_mem).with_evaluator(evaluator))
        });
        Ok(())
    } else {
        let keys = keys.finish()?;
        operator.attach(|input| {
            Ok(Box::new(Distinct::with_produced_keys(
                input, keys, evaluator, work_mem, &control,
            )?))
        })
    }
}
