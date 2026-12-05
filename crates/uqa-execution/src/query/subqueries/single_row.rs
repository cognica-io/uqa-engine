//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Single-row consumers observe the first output and reject the second at its delivery boundary.

use super::{analysis, ScalarSubqueryCacheEntry, SubqueryContext};
use crate::query::{
    consumer::{QueryConsumerControl, QueryRowConsumer},
    statement::{consumer::QueryOutputMode, execute_query_plan_output},
};
use crate::scalar::plan::PhysicalOuterRow;
use crate::{OwnedPhysicalRow, RowSchema};
use std::{cell::RefCell, rc::Rc};
use uqa_sql::{plan::QueryPlan, SQLError, SQLParam};

struct SingleRowConsumer<F, T> {
    observe: F,
    first: RefCell<Option<T>>,
}

impl<T, F: Fn(OwnedPhysicalRow) -> Result<T, SQLError>> QueryRowConsumer
    for SingleRowConsumer<F, T>
{
    fn begin(&self, _columns: &[String], _schema: &RowSchema) -> Result<(), SQLError> {
        Ok(())
    }
    fn consume(&self, row: OwnedPhysicalRow) -> Result<QueryConsumerControl, SQLError> {
        let mut first = self.first.borrow_mut();
        if first.is_some() {
            return Err(crate::scalar::single_row_cardinality_error());
        }
        *first = Some((self.observe)(row)?);
        Ok(QueryConsumerControl::Continue)
    }
}

pub(super) fn scalar_value(row: Option<OwnedPhysicalRow>) -> uqa_core::Value {
    row.and_then(|row| row.view().value_at(0).cloned())
        .unwrap_or(uqa_core::Value::Null)
}

impl<S: Clone + Send + Sync + 'static> SubqueryContext<'_, S> {
    pub(super) fn row_is_correlated(
        &self,
        slot: usize,
        plan: &QueryPlan,
    ) -> Result<bool, SQLError> {
        if let Some(entry) = self.ctes.cached_subquery(slot) {
            return Ok(matches!(entry, ScalarSubqueryCacheEntry::Correlated));
        }
        let correlated = analysis::query_depends_on_outer_row(&self.services, self.ctes, plan)?;
        if correlated {
            self.ctes
                .cache_subquery(slot, ScalarSubqueryCacheEntry::Correlated);
        }
        Ok(correlated)
    }

    pub(super) fn uncorrelated_single_row(
        &self,
        slot: usize,
        plan: &QueryPlan,
        params: &[SQLParam],
    ) -> Result<Option<OwnedPhysicalRow>, SQLError> {
        match self.ctes.cached_subquery(slot) {
            Some(ScalarSubqueryCacheEntry::Row(row)) => return Ok(row),
            Some(ScalarSubqueryCacheEntry::Materialized(result)) => {
                return result.result()?.into_single_row()
            }
            Some(_) => {
                return Err(SQLError::Internal(
                    "scalar subquery slot changed result consumer during execution".into(),
                ))
            }
            None => {}
        }
        let row = self.execute_single_row_subquery(plan, PhysicalOuterRow::Absent, params)?;
        self.ctes
            .cache_subquery(slot, ScalarSubqueryCacheEntry::Row(row.clone()));
        Ok(row)
    }

    pub(super) fn execute_correlated_single_row(
        &self,
        plan: &QueryPlan,
        outer: PhysicalOuterRow<'_>,
        params: &[SQLParam],
    ) -> Result<Option<OwnedPhysicalRow>, SQLError> {
        self.map_correlated_row(plan, outer, params, Ok)
    }

    pub(super) fn map_correlated_row<T>(
        &self,
        plan: &QueryPlan,
        outer: PhysicalOuterRow<'_>,
        params: &[SQLParam],
        observe: impl Fn(OwnedPhysicalRow) -> Result<T, SQLError>,
    ) -> Result<Option<T>, SQLError> {
        if !outer.is_some() {
            return Err(SQLError::Internal(
                "correlated subquery reached execution without a positional outer row".into(),
            ));
        }
        self.map_single_row(plan, outer, params, observe)
    }

    pub(super) fn execute_single_row_subquery(
        &self,
        plan: &QueryPlan,
        outer: PhysicalOuterRow<'_>,
        params: &[SQLParam],
    ) -> Result<Option<OwnedPhysicalRow>, SQLError> {
        self.map_single_row(plan, outer, params, Ok)
    }

    fn map_single_row<T>(
        &self,
        plan: &QueryPlan,
        outer: PhysicalOuterRow<'_>,
        params: &[SQLParam],
        observe: impl Fn(OwnedPhysicalRow) -> Result<T, SQLError>,
    ) -> Result<Option<T>, SQLError> {
        let consumer = Rc::new(SingleRowConsumer {
            observe,
            first: RefCell::new(None),
        });
        let mut scope = self
            .ctes
            .copy_with_control(&self.services.production_resources()?.control())?;
        scope.lock_identities.emit = false;
        // Stop after the second output without projecting a vectorized batch ahead of the consumer.
        scope.enable_command_progress_streaming();
        match outer {
            PhysicalOuterRow::Absent => {
                scope.clear_row_lock_outer_row();
                execute_query_plan_output(
                    &self.services.queries.query_context(),
                    plan,
                    params,
                    &mut scope,
                    QueryOutputMode::physical_consumer(consumer.clone()),
                )?;
            }
            PhysicalOuterRow::Physical { schema, row } => {
                let row = OwnedPhysicalRow::new(schema.clone(), row.clone());
                crate::query::sources::lateral_query::execute_lateral_subquery_with_output(
                    &self.services.queries.source_context(),
                    plan,
                    &row,
                    params,
                    &scope,
                    crate::query::consumer::QueryOutputMode::RowConsumer(consumer.clone()),
                )?;
            }
        }
        Ok(consumer.first.take())
    }
}
