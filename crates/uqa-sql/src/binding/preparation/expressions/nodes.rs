//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Observe recursive nodes in separate frames so unrelated scalar variants do not accumulate stack storage at every child.

use crate::binding::preparation::{LiteralInput, SchemaContext};
use crate::catalog::collations::derivation::Derivation;
use crate::type_resolution::BinaryOperatorInput;

use super::{
    BinaryOp, ColumnType, ExpressionType, Preparation, QueryPlan, RowSchema, SQLError, ScalarExpr,
};

impl<I: LiteralInput, C: SchemaContext> Preparation<'_, I, C> {
    pub(super) fn scalar_subquery_result(
        &mut self,
        expression: &ScalarExpr,
        schema: &RowSchema,
    ) -> Result<ExpressionType, SQLError> {
        let label = crate::semantics::scalar_subquery_target(schema.columns())?;
        let mut output = self.subquery_output_expression(schema, 0)?;
        if matches!(expression, ScalarExpr::ArraySubquery(_)) {
            output.ty = output
                .ty
                .map(|ty| ty.array(&self.scope.control()))
                .transpose()?;
        } else {
            self.parameters.retain_subquery_label(expression, label)?;
        }
        Ok(output)
    }

    pub(super) fn subquery_output_expression(
        &self,
        schema: &RowSchema,
        position: usize,
    ) -> Result<ExpressionType, SQLError> {
        let control = self.scope.control();
        let mut result = ExpressionType::resolved_produced(
            schema
                .column_type(position)
                .map(|ty| ty.clone_with_control(&control))
                .transpose()?,
            &control,
        )?;
        result.initial_collation =
            u32::try_from(result.derivation.oid()).expect("type collation OID");
        if let Some(oid) = schema.column_collation(position) {
            result.derivation = Derivation::column(oid, result.ty.as_deref());
            result.initial_collation = oid;
        }
        result.record_fields = schema.record_fields(position).cloned();
        Ok(result)
    }

    pub(super) fn collated_expression(
        &mut self,
        expr: &ScalarExpr,
        ty: &ColumnType,
        collation: crate::ir::ResultCollation,
        input: &RowSchema,
        subqueries: &[QueryPlan],
    ) -> Result<ExpressionType, SQLError> {
        // The wrapped node has already been assigned. Analyze its inputs without scheduling another wrapper around that same node.
        let mut value =
            crate::catalog::work::inline(self.expression_inner(expr, input, subqueries, &mut ()))?;
        collation.validate(ty)?;
        // Collation assignment retains type identity, while a simplified arm keeps its own modifier.
        let control = self.scope.control();
        let differs = match value.ty.as_deref() {
            Some(inner) if inner == ty => false,
            Some(inner) => {
                *inner.without_type_modifiers_with_control(&control)?
                    != *ty.without_type_modifiers_with_control(&control)?
            }
            None => true,
        };
        if differs {
            value.replace_type(Some(ty.clone_with_control(&control)?), &control)?;
        }
        value.derivation = value
            .derivation
            .error_only()
            .combine(collation.derivation());
        value.initial_collation = collation.initial_oid();
        Ok(value)
    }

    pub(super) fn binary_expression(
        &mut self,
        expression: &ScalarExpr,
        input: &RowSchema,
        subqueries: &[QueryPlan],
    ) -> Result<ExpressionType, SQLError> {
        let ScalarExpr::Binary { op, lhs, rhs } = expression else {
            unreachable!("binary expression")
        };
        let calls = self.set_calls();
        let mut left = self.expression(lhs, input, subqueries)?;
        let mut right = self.expression(rhs, input, subqueries)?;
        if matches!(
            (lhs.as_ref(), rhs.as_ref()),
            (ScalarExpr::Row(_), ScalarExpr::Row(_))
        ) {
            return self.row_comparison_expression(
                op.uncollated().into(),
                &mut left,
                &mut right,
                calls,
                None,
            );
        }
        if let Some((ty, binding)) =
            self.operator_selection(op.uncollated().into(), &mut [&mut left, &mut right])?
        {
            self.parameters.retain_call(expression, &binding)?;
            return Ok(ExpressionType::combined_owned(Some(ty), &[left, right]));
        }
        let [left_type, _, ty] = self.binary_types(op.uncollated(), &mut left, &mut right)?;
        if op.comparison().is_some() && crate::schema::composites::type_is_collatable(&left_type) {
            let derivation = left.derivation.combine(right.derivation);
            let oid = u32::try_from(derivation.oid()).expect("comparison collation OID");
            let selection = crate::catalog::collations::CollationSelection::from_oid(oid);
            if op.with_input_collation(selection) != op.uncollated()
                || matches!(op, BinaryOp::Compare { .. })
            {
                self.parameters
                    .retain_input_collation(expression, selection)?;
            }
        }
        Ok(ExpressionType::combined_owned(Some(ty), &[left, right]))
    }

    pub(super) async fn subquery_comparison<W: crate::catalog::work::Work + Send>(
        &mut self,
        expression: &ScalarExpr,
        super::SubqueryComparison { op, lhs, index }: super::SubqueryComparison<'_>,
        input: &RowSchema,
        subqueries: &[QueryPlan],
        work: &mut W,
    ) -> Result<ExpressionType, SQLError> {
        let calls = self.set_calls();
        let schema = self
            .scalar_query_schema_with_work(index, input, subqueries, work)
            .await?;
        let mut left = self
            .expression_with_work(lhs, input, subqueries, work)
            .await?;
        let target =
            matches!(expression, ScalarExpr::QuantifiedSubquery { .. }).then_some(expression);
        let Some(width) = left.row_constructor.as_ref().map(|fields| fields.len()) else {
            crate::type_resolution::row_comparison::validate_subquery_width(1, schema.len())?;
            let mut right = self.subquery_output_expression(&schema, 0)?;
            let ([left_type, right_type], binding) =
                self.comparison_selection(op, &mut left, &mut right)?;
            if let Some(binding) = binding {
                self.retain_operator_subquery_test(expression, binding)?;
            } else if let Some(target) = target {
                self.retain_scalar_subquery_test(
                    target,
                    op,
                    [&left_type, &right_type],
                    left.derivation.combine(right.derivation),
                )?;
            }
            self.reject_set_inputs(
                calls,
                crate::semantics::sets::placement::row_comparison_set_error,
            )?;
            return Ok(ExpressionType::combined(
                Some(ColumnType::Boolean),
                &[left, right],
            ));
        };
        crate::type_resolution::row_comparison::validate_subquery_width(width, schema.len())?;
        let owner = self.scope.control().capture();
        let control = owner.control();
        let mut fields = super::super::ownership::AnalysisVec::new(&control);
        fields.reserve(width, &control)?;
        for position in 0..width {
            crate::catalog::work::ReferenceWork {
                control: &control,
                work,
            }
            .checkpoint()
            .await?;
            fields.push(
                self.subquery_output_expression(&schema, position)?,
                &control,
            )?;
        }
        let mut right = ExpressionType::resolved(Some(ColumnType::Record));
        right.row_constructor = Some(fields);
        self.row_comparison_expression(op, &mut left, &mut right, calls, target)
    }

    fn row_comparison_expression(
        &mut self,
        op: BinaryOperatorInput<'_>,
        left: &mut ExpressionType,
        right: &mut ExpressionType,
        calls: usize,
        target: Option<&ScalarExpr>,
    ) -> Result<ExpressionType, SQLError> {
        self.coerce_row_comparison(op, left, right, false, target)?;
        self.reject_set_inputs(
            calls,
            crate::semantics::sets::placement::row_comparison_set_error,
        )?;
        let mut result = ExpressionType::resolved(Some(ColumnType::Boolean));
        result.derivation = ExpressionType::comparison(left, right);
        Ok(result)
    }

    pub(super) fn not_expression(
        &mut self,
        inner: &ScalarExpr,
        input: &RowSchema,
        subqueries: &[QueryPlan],
    ) -> Result<ExpressionType, SQLError> {
        let value = self.boolean_expression(inner, input, subqueries, "NOT")?;
        Ok(ExpressionType::independent(
            Some(ColumnType::Boolean),
            &[value],
        ))
    }

    pub(super) fn boolean_chain_expression_inline<W: crate::catalog::work::Work + Send>(
        &mut self,
        items: &[ScalarExpr],
        context: &str,
        input: &RowSchema,
        subqueries: &[QueryPlan],
        work: &mut W,
    ) -> Result<ExpressionType, SQLError> {
        crate::catalog::work::inline_with(|| {
            self.boolean_chain_expression(items, context, input, subqueries, work)
        })
    }

    pub(super) async fn boolean_chain_expression<W: crate::catalog::work::Work + Send>(
        &mut self,
        items: &[ScalarExpr],
        context: &str,
        input: &RowSchema,
        subqueries: &[QueryPlan],
        work: &mut W,
    ) -> Result<ExpressionType, SQLError> {
        let owner = self.scope.control().capture();
        let control = owner.control();
        let mut selected = Derivation::None;
        for item in items {
            let value = crate::catalog::work::nested!(
                W::MAY_SUSPEND,
                control,
                self.boolean_expression_with_work(item, input, subqueries, context, work)
            )?;
            selected = selected.combine(value.derivation.error_only());
        }
        let mut result = ExpressionType::resolved(Some(ColumnType::Boolean));
        result.derivation = selected;
        Ok(result)
    }

    pub(super) fn null_test_expression_inline<W: crate::catalog::work::Work + Send>(
        &mut self,
        expr: &ScalarExpr,
        input: &RowSchema,
        subqueries: &[QueryPlan],
        work: &mut W,
    ) -> Result<ExpressionType, SQLError> {
        crate::catalog::work::inline_with(|| {
            self.null_test_expression(expr, input, subqueries, work)
        })
    }

    pub(super) async fn null_test_expression<W: crate::catalog::work::Work + Send>(
        &mut self,
        expr: &ScalarExpr,
        input: &RowSchema,
        subqueries: &[QueryPlan],
        work: &mut W,
    ) -> Result<ExpressionType, SQLError> {
        let value = self
            .expression_with_work(expr, input, subqueries, work)
            .await?;
        Ok(ExpressionType::independent(
            Some(ColumnType::Boolean),
            &[value],
        ))
    }

    pub(super) fn unary_minus_expression(
        &mut self,
        expression: &ScalarExpr,
        inner: &ScalarExpr,
        input: &RowSchema,
        subqueries: &[QueryPlan],
    ) -> Result<ExpressionType, SQLError> {
        let mut inner = self.expression(inner, input, subqueries)?;
        if let Some((ty, binding)) =
            self.operator_selection(BinaryOp::Subtract.into(), &mut [&mut inner])?
        {
            self.parameters.retain_call(expression, &binding)?;
            return Ok(ExpressionType::independent_owned(Some(ty), &[inner]));
        }
        if inner.ty.is_none() {
            return Err(crate::type_resolution::ambiguous_prefix_operator(
                "-", "unknown",
            ));
        }
        let ty = self.known_type(expression, input, subqueries)?;
        Ok(ExpressionType::independent_owned(ty, &[inner]))
    }

    /// Keep the array's ordinary future on its selected call frame when another node recursively resolves a function.
    pub(super) fn array_expression_inline<W: crate::catalog::work::Work + Send>(
        &mut self,
        items: &[ScalarExpr],
        input: &RowSchema,
        subqueries: &[QueryPlan],
        work: &mut W,
    ) -> Result<ExpressionType, SQLError> {
        crate::catalog::work::inline_with(|| self.array_expression(items, input, subqueries, work))
    }

    pub(super) async fn array_expression<W: crate::catalog::work::Work + Send>(
        &mut self,
        items: &[ScalarExpr],
        input: &RowSchema,
        subqueries: &[QueryPlan],
        work: &mut W,
    ) -> Result<ExpressionType, SQLError> {
        let owner = self.scope.control().capture();
        let control = owner.control();
        let mut observed = super::super::ownership::AnalysisVec::new(&control);
        observed.reserve(items.len(), &control)?;
        for item in items {
            let value = if matches!(item, ScalarExpr::Array(_)) && W::MAY_SUSPEND {
                crate::construction::retain_with(control, || {
                    self.expression_with_work(item, input, subqueries, work)
                })?
                .await?
            } else {
                crate::catalog::work::ReferenceWork {
                    control: &control,
                    work,
                }
                .checkpoint()
                .await?;
                self.expression(item, input, subqueries)?
            };
            observed.push(value, &control)?;
        }
        let element = self
            .common_with_work(
                crate::type_resolution::CommonTypeContext::Array,
                &mut observed,
                work,
            )
            .await?;
        let mut derivation = Derivation::None;
        for (expression, value) in items.iter().zip(observed) {
            crate::catalog::work::ReferenceWork {
                control: &control,
                work,
            }
            .checkpoint()
            .await?;
            self.retain_common_input(expression, &value, element.as_ref())?;
            derivation = derivation.combine(value.derivation);
        }
        let ty = element.map(|element| element.array(&control)).transpose()?;
        Ok(ExpressionType::with_derivation(ty, derivation))
    }

    pub(super) fn composite_row_expression(
        &mut self,
        items: &[ScalarExpr],
        binding: &crate::ast::CompositeRowBinding,
        input: &RowSchema,
        subqueries: &[QueryPlan],
    ) -> Result<ExpressionType, SQLError> {
        use crate::expr::composites::{physical_row_fields, DROPPED_ROW_FIELD_TYPE};
        let owner = self.scope.control().capture();
        let control = owner.control();
        let mut selected = Derivation::None;
        let mut result = ExpressionType::resolved_owned(Some(self.type_name(&binding.ty)?));
        if let Some(width) = binding.physical_width(items.len()) {
            let mut fields = super::super::ownership::AnalysisVec::new(&control);
            let inputs = physical_row_fields(width, binding.attributes.iter().copied().zip(items));
            fields.reserve(inputs.len(), &control)?;
            for item in inputs {
                let field = if let Some(item) = item {
                    self.expression(item, input, subqueries)?
                } else {
                    ExpressionType::resolved(Some(DROPPED_ROW_FIELD_TYPE))
                };
                selected = selected.combine(field.derivation.error_only());
                fields.push(field, &control)?;
            }
            result.row_constructor = Some(fields);
        } else {
            for item in items {
                selected = selected.combine(
                    self.expression(item, input, subqueries)?
                        .derivation
                        .error_only(),
                );
            }
        }
        result.derivation = selected;
        Ok(result)
    }

    pub(super) fn leaf_expression(
        &mut self,
        expression: &ScalarExpr,
        input: &RowSchema,
        subqueries: &[QueryPlan],
    ) -> Result<ExpressionType, SQLError> {
        let ty = self.known_type(expression, input, subqueries)?;
        let mut result = ExpressionType::leaf_owned(ty);
        let literal_collation = match expression {
            ScalarExpr::TypedLiteral { collation_oid, .. } => Some(*collation_oid),
            ScalarExpr::RetainedLiteral(literal) => Some(literal.collation_oid),
            _ => None,
        };
        if let Some(collation_oid) = literal_collation {
            crate::catalog::collations::expression::validate_literal_collation(
                result.ty.as_deref(),
                collation_oid,
            )?;
        }
        if let Some(oid) = input.input_collation(expression) {
            result.derivation = Derivation::column(oid, result.ty.as_deref());
            result.initial_collation = oid;
        }
        self.expression_record_fields(&mut result, expression, input, subqueries)?;
        Ok(result)
    }
}
