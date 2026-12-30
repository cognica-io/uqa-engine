//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The scan computes each target. A parent may refer to its result with a different collation.

use super::{SQLError, ScalarExpr, ScanExpressions, SchemaExpression};
use uqa_core::memory::{Produced, ProductionControl};
use uqa_sql::{
    catalog::collations::expression::scalar_clause,
    plan::{OrderPlan, QueryBlockPlan},
};

impl ScanExpressions<'_> {
    /// Render the expression evaluated at the scan and the slot read by its parent.
    pub(crate) fn scan_value(
        &self,
        block: &QueryBlockPlan,
        expression: &ScalarExpr,
        control: &ProductionControl<'_>,
    ) -> Result<(String, Option<Produced<String>>), SQLError> {
        let expr = self.target_expression(expression);
        if let (Some(clause), Some(schema)) = (scalar_clause(expr)?, self.deparser.scan_schema) {
            let arg = self.target_expression(clause.argument);
            let input = self.target(block, arg)?;
            if clause
                .oid
                .is_some_and(|id| Some(id) == schema.input_collation(arg))
            {
                return Ok((input, None));
            }
            if arg.is_literal() {
                return Ok((
                    format!("{input} COLLATE {}", self.deparser.collation_name(&clause)?),
                    None,
                ));
            }
            if let Some(ty) = uqa_sql::scalar_type_with_control(expression, schema, &[], control)? {
                let ty = self.deparser.alias_output()?.type_name(&ty)?;
                let parent = control.format(format_args!("(({input})::{ty})"))?;
                return Ok((input, Some(parent)));
            }
        }
        let value = self.target(block, expr)?;
        let parent = Self::computed_target(expr)
            .then(|| control.format(format_args!("({value})")))
            .transpose()?;
        Ok((value, parent))
    }

    pub(crate) fn sort_key(
        &self,
        block: &QueryBlockPlan,
        term: &OrderPlan,
        expression: &ScalarExpr,
        control: &ProductionControl<'_>,
    ) -> Result<String, SQLError> {
        let (input, slot) = self.scan_value(block, expression, control)?;
        let mut key = slot.as_deref().unwrap_or(&input).clone();
        if let (Some(clause), Some(schema)) = (
            scalar_clause(self.target_expression(expression))?,
            self.deparser.scan_schema,
        ) {
            let arg = self.target_expression(clause.argument);
            if clause.oid.is_none() || clause.oid != schema.input_collation(arg) {
                // An exported variable slot already identifies the column. Only a
                // separate sort expression needs the relabel in the parent's key.
                if let Some(position) = crate::order_expression_position(schema, arg) {
                    if block.projections.iter().any(|item| {
                        crate::order_expression_position(schema, self.target_expression(&item.expr))
                            == Some(position)
                    }) {
                        key = input;
                    }
                }
                key.push_str(" COLLATE ");
                key.push_str(&self.deparser.collation_name(&clause)?);
            }
        }
        Ok(super::Deparser::ordered(key, term.descending, term.nulls))
    }

    /// A parent node references the child slot. Deparsing that reference
    /// groups the computation, while a variable or constant prints directly.
    fn computed_target(expr: &ScalarExpr) -> bool {
        let mut expr = expr.uncollated();
        if matches!(
            expr,
            ScalarExpr::Column(_)
                | ScalarExpr::QualifiedColumn { .. }
                | ScalarExpr::Position(_)
                | ScalarExpr::Param(_)
                | ScalarExpr::Star
                | ScalarExpr::QualifiedStar(_)
        ) {
            return false;
        }
        while let ScalarExpr::Cast { expr: inner, .. } = expr {
            expr = inner.uncollated();
        }
        !expr.is_literal()
    }
}
