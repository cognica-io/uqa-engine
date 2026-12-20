//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Preserve prepared composite attribute identities using the same scopes as ordinary SQL binding.

use super::{BindingContext, SchemaScope};
use crate::{
    plan::UnifiedPlan, routines::RoutineResolution, RowSchema, SQLError, SQLParam, ScalarExpr,
};

mod comparisons;
pub(in crate::binding) mod owned;

pub(crate) fn retain_composite_inputs(
    routines: &dyn RoutineResolution,
    plan: &mut UnifiedPlan,
    params: &[SQLParam],
    context: &BindingContext<'_>,
) -> Result<(), SQLError> {
    let mut has_composite_input = false;
    plan.visit_scalar_expressions(&mut |expression| expression.visit(&mut |node| {
        has_composite_input |= matches!(node, ScalarExpr::Func { binding: Some(binding), .. } if binding.dispatch == Some(crate::ast::FunctionDispatch::FieldSelect));
        has_composite_input |= matches!(node, ScalarExpr::Cast { expr, .. } if matches!(expr.as_ref(), ScalarExpr::Row(_)));
        has_composite_input |= matches!(node, ScalarExpr::CompositeRow { .. });
        has_composite_input |= matches!(node, ScalarExpr::Func { binding: Some(binding), .. } if matches!(binding.dispatch, Some(crate::ast::FunctionDispatch::IsDistinct | crate::ast::FunctionDispatch::ValueNullTest { .. })));
    }));
    if !has_composite_input {
        return Ok(());
    }
    let mut scope = SchemaScope::for_analysis(context)?;
    scope.scalar_binding = super::ScalarBindingMode::CompositeInputs;
    scope.preserve_syntax_shape = true;
    scope.bind_statement_parameters(routines, plan, params, None)
}

impl SchemaScope {
    pub(super) fn retain_composite_inputs_in_scope(
        &mut self,
        routines: &dyn RoutineResolution,
        expression: &mut ScalarExpr,
        schema: &RowSchema,
        subqueries: &[crate::plan::QueryPlan],
        params: &[SQLParam],
    ) -> Result<(), SQLError> {
        super::stored_types::bind_scalar_type_identities(expression, &mut |name| {
            routines.resolve_type_name(name)
        })?;
        let resolver = self.query_function_type_resolver_for_subqueries(
            routines,
            std::slice::from_ref(expression),
            schema,
            subqueries,
            params,
        )?;
        let mut failure = None;
        crate::plan::rewrite_scalar_expression(expression, &mut |node| {
            if failure.is_none() {
                if let Err(error) = crate::type_resolution::composite_rows::bind_stored_row(
                    node, schema, params, &resolver,
                ) {
                    failure = Some(error);
                } else if let Err(error) = retain_field(node, schema, params, &resolver) {
                    failure = Some(error);
                } else if let Err(error) =
                    comparisons::retain_comparison_inputs(node, schema, params, &resolver)
                {
                    failure = Some(error);
                }
            }
        });
        failure.map_or(Ok(()), Err)
    }
}

fn retain_field(
    expression: &mut ScalarExpr,
    schema: &RowSchema,
    params: &[SQLParam],
    types: &dyn crate::type_resolution::FunctionTypeResolver,
) -> Result<(), SQLError> {
    let control = uqa_core::memory::ProductionControl::uncontrolled();
    if let Some(selected) = relation_field(expression, schema, &control)? {
        *expression = selected
            .finish(&control)?
            .into_uncontrolled()
            .expect("ordinary field");
        return Ok(());
    }
    let ScalarExpr::Func {
        binding: Some(binding),
        args,
        ..
    } = expression
    else {
        return Ok(());
    };
    if binding.dispatch != Some(crate::ast::FunctionDispatch::FieldSelect)
        || binding.composite_field().is_some()
    {
        return Ok(());
    }
    let [base, ScalarExpr::Literal(uqa_core::Value::Str(name))] = args.as_slice() else {
        return Ok(());
    };
    let Some(ty) = crate::type_resolution::scalar_type_with_resolver(base, schema, params, types)?
    else {
        return Ok(());
    };
    let Some(reference) = ty.composite_reference() else {
        return Ok(());
    };
    let descriptor = crate::expr::composites::descriptor(types.composite_types(), reference.oid)?;
    if let Some((_, attribute)) = descriptor.attribute(name) {
        binding.set_composite_field(crate::ast::CompositeFieldBinding {
            collation_oid: Some(attribute.collation_oid()),
            type_oid: reference.oid,
            number: attribute.number,
            result_type: attribute.ty.clone(),
            dropped: false,
            changed_type: None,
        });
    }
    Ok(())
}

/// A parenthesized reference to a range entry uses its visible columns.
/// Resolving the name against the constructed tuple instead would lose
/// aliases and could select a different attribute when aliases swap names.
fn relation_field(
    expression: &ScalarExpr,
    schema: &RowSchema,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Option<crate::plan::OwnedScalarExpr>, SQLError> {
    let Some(column) = crate::type_resolution::relation_field_column_ref(expression, schema) else {
        return Ok(None);
    };
    Ok(Some(crate::plan::OwnedScalarExpr::column(
        control.copy_text(column.column())?,
        column
            .qualifier()
            .map(|name| control.copy_text(name))
            .transpose()?,
        control,
    )?))
}
