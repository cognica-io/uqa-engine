//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{ProductionControl, Purpose, UnifiedPlan};
use crate::{ast::Statement, catalog::work::Work, plan::PlanRef, SQLError};
use std::future::Future;

/// A catalog predicate inspects the original native statement under its own scope and diagnostic order.
pub trait StoredStatementObserver {
    fn plan<W: Work + Send>(
        &mut self,
        plan: PlanRef<'_>,
        control: &ProductionControl<'_>,
        work: &mut W,
    ) -> impl Future<Output = Result<(), SQLError>> + Send;
}

impl UnifiedPlan {
    /// Lower a stored statement, visit its native fields, and retire its temporary tree and field leases on the caller's work schedule.
    pub async fn visit_stored_statement_with_work<W: Work + Send>(
        statement: &Statement,
        control: &ProductionControl<'_>,
        work: &mut W,
        observer: &mut (impl StoredStatementObserver + Send),
    ) -> Result<(), SQLError> {
        Self::inspect_stored_statement(statement, control, work, async |plan, work| {
            observer.plan(plan, control, work).await
        })
        .await
    }

    /// Keep the temporary plan and its retirement cursor alive only while inspecting
    /// this statement. Sibling predicates can then reuse the same catalog budget.
    pub(crate) async fn inspect_stored_statement<W: Work + Send, T>(
        statement: &Statement,
        control: &ProductionControl<'_>,
        work: &mut W,
        inspect: impl AsyncFnOnce(PlanRef<'_>, &mut W) -> Result<T, SQLError>,
    ) -> Result<T, SQLError> {
        crate::catalog::work::nested!(W::MAY_SUSPEND, control, async {
            if !W::MAY_SUSPEND || control.budget().is_none() {
                let plan = Self::lower_borrowed_for_rewrite(statement, &|_: &str| false, control)?;
                return inspect(plan.as_plan_ref(), work).await;
            }
            let plan = Self::lower_retained_statement(
                statement,
                &|_: &str| false,
                control,
                None,
                Purpose::StoredReferences,
                work,
            )
            .await?;
            let result = inspect(plan.as_plan_ref(), work).await?;
            let context = plan.0.context().clone();
            plan.0
                .take()
                .into_retirement(context)
                .retire_from(control, work)
                .await?;
            Ok(result)
        })
    }
}
