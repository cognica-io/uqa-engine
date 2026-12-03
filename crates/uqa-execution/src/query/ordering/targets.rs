//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Select projected ordering expressions without copying unrelated query clauses.

use super::{
    resolve_order_expression_with_control, OutputColumnMapping, PhysicalProjection,
    ProjectionTarget, QueryBlockPlan, SQLError, ScalarExpr,
};
use uqa_core::memory::{Produced, ProductionControl, ProductionMap, ProductionVec};
use uqa_sql::semantics::aggregates::exprs_match_with_control;

pub(crate) struct ProjectedOrder {
    pub(crate) replacements: Produced<Vec<Option<ScalarExpr>>>,
    pub(crate) required: Produced<Vec<bool>>,
}

/// ORDER BY terms from the query block, with any hidden output references selected for this stage.
#[derive(Clone, Copy)]
pub(crate) struct OrderDeclarations<'a> {
    pub(crate) terms: &'a [uqa_sql::plan::OrderPlan],
    pub(crate) replacements: &'a [Option<ScalarExpr>],
}

impl<'a> From<&'a QueryBlockPlan> for OrderDeclarations<'a> {
    fn from(statement: &'a QueryBlockPlan) -> Self {
        Self {
            terms: &statement.order_by,
            replacements: &[],
        }
    }
}

impl<'a> OrderDeclarations<'a> {
    pub(crate) fn expression(
        self,
        index: usize,
        term: &'a uqa_sql::plan::OrderPlan,
    ) -> &'a ScalarExpr {
        self.replacements
            .get(index)
            .and_then(Option::as_ref)
            .unwrap_or(&term.expr)
    }
}

#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
enum Target<'a> {
    Column(&'a str),
    Internal(uqa_sql::ast::InternalColumnRef),
}

impl<'a> From<&'a ProjectionTarget> for Target<'a> {
    fn from(target: &'a ProjectionTarget) -> Self {
        match target {
            ProjectionTarget::Column(name) => Self::Column(name),
            ProjectionTarget::Internal(column) => Self::Internal(*column),
        }
    }
}

pub(crate) fn target_expression(
    target: &ProjectionTarget,
    control: &ProductionControl<'_>,
) -> Result<Produced<ScalarExpr>, SQLError> {
    Ok(match target {
        ProjectionTarget::Column(name) => {
            let (name, memory) = control.copy_text(name)?.into_parts();
            control.finish(ScalarExpr::Column(name.into()), memory)?
        }
        ProjectionTarget::Internal(column) => control.finish(
            ScalarExpr::InternalColumn(*column),
            control.empty_reservation(),
        )?,
    })
}

pub(crate) fn projected_order(
    declarations: OrderDeclarations<'_>,
    output: &[OutputColumnMapping],
    physical: &[PhysicalProjection],
    control: &ProductionControl<'_>,
) -> Result<ProjectedOrder, SQLError> {
    let mut needed = ProductionMap::new(*control);
    let mut replacements = ProductionVec::new(*control);
    for (index, order) in declarations.terms.iter().enumerate() {
        control.check()?;
        let expression = resolve_order_expression_with_control(
            declarations.expression(index, order),
            output,
            control,
        )?;
        let mut selected = None;
        for (target, _) in physical {
            control.check()?;
            let matches = match (target, expression) {
                (ProjectionTarget::Column(name), ScalarExpr::Column(column)) => {
                    name == column.as_str()
                }
                (ProjectionTarget::Internal(left), ScalarExpr::InternalColumn(right)) => {
                    left == right
                }
                (_, ScalarExpr::RetainedLiteral(_)) => {
                    let declared = target_expression(target, control)?;
                    exprs_match_with_control(&declared, expression, control)?
                }
                _ => false,
            };
            if matches {
                selected = Some(target);
                break;
            }
        }
        if selected.is_none() {
            for (target, projected) in physical {
                if exprs_match_with_control(projected, expression, control)? {
                    selected = Some(target);
                    break;
                }
            }
        }
        let replacement = if let Some(target) = selected {
            needed.insert_copy(Target::from(target), ())?;
            let (expression, memory) = target_expression(target, control)?.into_parts();
            control.finish(Some(expression), memory)?
        } else {
            control.finish(None, control.empty_reservation())?
        };
        replacements.push_produced(replacement)?;
    }
    let mut required = ProductionVec::new(*control);
    for (target, _) in physical {
        required.push_copy(needed.get(&Target::from(target)).is_some())?;
    }
    Ok(ProjectedOrder {
        replacements: replacements.finish()?,
        required: required.finish()?,
    })
}
