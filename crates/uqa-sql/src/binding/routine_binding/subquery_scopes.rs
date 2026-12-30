//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A scalar subquery sees the input of the expression that owns its slot.

use super::{QueryPlan, RoutineResolution, RowSchema, SQLError, SQLParam, ScalarExpr, SchemaScope};
use crate::{catalog::work::Work, production::Buffer};
use uqa_core::memory::ProductionControl;

pub(in crate::binding) struct SubqueryScopes(Buffer<Option<RowSchema>>);

impl SubqueryScopes {
    pub(in crate::binding) fn new(
        count: usize,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let mut slots = Buffer::new(control);
        for _ in 0..count {
            slots.push(None, control)?;
        }
        Ok(Self(slots))
    }

    pub(in crate::binding) async fn observe<W: Work + Send>(
        &mut self,
        expression: &ScalarExpr,
        input: &RowSchema,
        control: &ProductionControl<'_>,
        work: &mut W,
    ) -> Result<(), SQLError> {
        if self.0.is_empty() {
            return Ok(());
        }
        crate::ir::observation::visit_in(
            expression,
            control,
            work,
            crate::ir::children::Scope::Complete,
            &mut |node| {
                if let Some(slot) = crate::semantics::subquery_reference(node) {
                    let scope = self.0.get_mut(slot).ok_or_else(|| {
                        SQLError::Internal(format!("missing subquery slot {slot}"))
                    })?;
                    scope.get_or_insert_with(|| input.clone());
                }
                Ok(crate::ir::observation::Decision::Descend)
            },
        )
        .await?;
        Ok(())
    }

    pub(super) fn input<'a>(&'a self, slot: usize, fallback: &'a RowSchema) -> &'a RowSchema {
        self.0[slot].as_ref().unwrap_or(fallback)
    }

    pub(in crate::binding) async fn bind<W: Work + Send>(
        &self,
        binder: &mut SchemaScope,
        routines: &dyn RoutineResolution,
        plans: &mut [QueryPlan],
        fallback: &RowSchema,
        params: &[SQLParam],
        work: &mut W,
    ) -> Result<(), SQLError> {
        for (slot, plan) in plans.iter_mut().enumerate() {
            crate::catalog::work::nested!(
                W::MAY_SUSPEND,
                binder.production.control(),
                binder.bind_query_routines_for_storage_with_work(
                    routines,
                    plan,
                    params,
                    Some(self.input(slot, fallback)),
                    work
                )
            )?;
        }
        Ok(())
    }
}

pub(in crate::binding) struct SourceSubqueries<'a> {
    pub plans: &'a [QueryPlan],
    pub scopes: &'a mut SubqueryScopes,
}

impl SchemaScope {
    pub(super) async fn bind_source_scalar_with_work<W: Work + Send>(
        &mut self,
        routines: &dyn RoutineResolution,
        expression: &mut ScalarExpr,
        input: &RowSchema,
        subqueries: &mut SourceSubqueries<'_>,
        params: &[SQLParam],
        work: &mut W,
    ) -> Result<(), SQLError> {
        subqueries
            .scopes
            .observe(expression, input, &self.control(), work)
            .await?;
        self.bind_scalar_routines_for_storage_with_work(
            routines,
            expression,
            input,
            subqueries.plans,
            params,
            work,
        )
        .await
    }
}
