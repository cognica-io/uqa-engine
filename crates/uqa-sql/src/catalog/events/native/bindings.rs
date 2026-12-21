//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Type captured rule conditions in their original row namespace without changing stored plans.

use crate::{
    catalog::{events::StoredRule, scalar_bindings::NativeScalarContext},
    RowSchema, SQLError, ScalarExpr,
};
use uqa_core::memory::ProductionControl;

pub fn validate_condition(
    rule: &StoredRule,
    row: &RowSchema,
    context: &NativeScalarContext<'_, '_>,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    crate::catalog::work::inline(validate_condition_with_work(
        rule,
        row,
        context,
        control,
        &mut (),
    ))
}

/// A stored relation gets its system columns from the catalog. A caller
/// supplying a complete descriptor already owns its virtual attributes.
pub enum ConditionOwner<'a> {
    Relation(&'a RowSchema, super::RelationKind),
    Descriptor(&'a RowSchema),
}

impl<'a> From<&'a RowSchema> for ConditionOwner<'a> {
    fn from(row: &'a RowSchema) -> Self {
        Self::Descriptor(row)
    }
}

impl<'a> ConditionOwner<'a> {
    async fn captured_schema<W: crate::catalog::CatalogWork + Send>(
        self,
        event: crate::ast::RuleEvent,
        plan: &crate::plan::ExpressionPlan,
        binding: &super::super::RuleConditionBinding,
        control: &ProductionControl<'_>,
        work: &mut W,
    ) -> Result<(&'a RowSchema, RowSchema), SQLError> {
        let (row, kind) = match self {
            ConditionOwner::Relation(row, kind) => (row, Some(kind)),
            ConditionOwner::Descriptor(row) => (row, None),
        };
        // Use the captured internal identity during the existing validation walk.
        // Unreferenced attributes need neither virtual slots nor row image fields.
        let schema = {
            let mut fixed = uqa_core::memory::ProductionVec::new(*control);
            binding
                .validate_captured_with_work(event, plan, control, work, &mut |name, attribute| {
                    let declared = || row.has_unqualified_column(name);
                    if let Some(attribute) = attribute {
                        if kind.map_or_else(declared, super::RelationKind::has_system_columns) {
                            let entry = (
                                attribute,
                                super::super::RuleConditionBinding::system_position(attribute),
                            );
                            if !fixed.contains(&entry) {
                                fixed.push_copy(entry)?;
                            }
                            return Ok(());
                        }
                    } else if declared() {
                        return Ok(());
                    }
                    Err(super::invalid("missing captured condition column"))
                })
                .await?;
            binding
                .captured_row_schema_with_work(row, &fixed, control, work)
                .await?
        };
        Ok((row, schema))
    }
}

pub async fn validate_condition_with_work<'a, W: crate::catalog::CatalogWork + Send>(
    rule: &StoredRule,
    owner: impl Into<ConditionOwner<'a>> + Send,
    context: &NativeScalarContext<'_, '_>,
    control: &ProductionControl<'_>,
    work: &mut W,
) -> Result<(), SQLError> {
    control.check()?;
    let Some((plan, binding)) = super::condition_parts(rule)? else {
        return Ok(());
    };
    let (row, schema) = owner
        .into()
        .captured_schema(rule.definition.event, plan, binding, control, work)
        .await?;
    context
        .references
        .scalar_with_work(&plan.scalar, work)
        .await?;
    let mut observer = ScalarTypes {
        context,
        control,
        whole_row: false,
    };
    crate::ir::observation::visit_all(&plan.scalar, control, work, &mut observer).await?;
    for query in &plan.subqueries {
        let query = crate::plan::PlanRef::Query(query);
        work.checkpoint().await?;
        context.references.plan_with_work(query, work).await?;
        crate::plan::visit_scalar_nodes_with_work(query, control, work, &mut observer).await?;
    }
    crate::ir::observation::visit_in(
        &plan.scalar,
        control,
        work,
        crate::ir::children::Scope::Complete,
        &mut |node| {
            control.check()?;
            let invalid = match node {
                ScalarExpr::WindowCall { .. } => true,
                ScalarExpr::Func { name, binding, .. } => {
                    crate::semantics::is_builtin_aggregate_call(name, binding.as_ref())
                        || context
                            .routines
                            .has_registered_aggregate_function_with_control(name, control)?
                }
                _ => false,
            };
            if invalid {
                return Err(super::invalid("aggregate or window in a rule condition"));
            }
            Ok(crate::ir::observation::Decision::Descend)
        },
    )
    .await?;
    if crate::semantics::sets::validation::expression_may_return_set_with_work(
        context.routines,
        context.routines,
        &plan.scalar,
        &schema,
        &[],
        control,
        work,
    )
    .await?
    {
        return Err(super::invalid("set-valued rule condition"));
    }
    let mut whole_rows = [None, None];
    if observer.whole_row {
        for (result, side) in whole_rows.iter_mut().zip(["old", "new"]) {
            *result = crate::catalog::work::nested!(
                W::MAY_SUSPEND,
                control,
                binding.current_whole_row_with_work(
                    side,
                    &rule.definition.table,
                    row,
                    control,
                    work
                )
            )?;
        }
    }
    crate::binding::validate_stored_rule_condition_with_work(
        context.routines,
        plan,
        &schema,
        context.binding.copy_with_control(control)?,
        whole_rows,
        control,
        work,
    )
    .await
}

struct ScalarTypes<'a, 'c, 's> {
    context: &'a NativeScalarContext<'c, 's>,
    control: &'a ProductionControl<'a>,
    whole_row: bool,
}

impl crate::ir::observation::ScalarObserver for ScalarTypes<'_, '_, '_> {
    async fn scalar<W: crate::catalog::CatalogWork + Send>(
        &mut self,
        node: &ScalarExpr,
        work: &mut W,
    ) -> Result<(), SQLError> {
        self.control.check()?;
        self.whole_row |=
            crate::semantics::rules::action_binding::condition_plan_expression_references_whole_row(
                node,
            );
        match node {
            ScalarExpr::Cast { ty, .. } | ScalarExpr::TypedLiteral { ty, .. } => {
                self.context.types.stored_name_with_work(ty, work).await?;
            }
            ScalarExpr::CompositeRow { binding, .. } => {
                self.context
                    .types
                    .stored_name_with_work(&binding.ty, work)
                    .await?;
            }
            ScalarExpr::RetainedLiteral(literal) => {
                if let Some(ty) = &literal.ty {
                    self.context.types.column_type_with_work(ty, work).await?;
                }
            }
            _ => (),
        }
        match node {
            ScalarExpr::Collated { ty, .. }
            | ScalarExpr::TypedLiteral {
                bound_type: Some(ty),
                ..
            }
            | ScalarExpr::CompositeRow {
                bound_type: Some(ty),
                ..
            } => self.context.types.column_type_with_work(ty, work).await,
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests;
