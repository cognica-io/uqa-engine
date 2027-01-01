//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Observe single-row cardinality and quantified comparisons as each subquery row arrives.

use super::{analysis, ScalarSubqueryCacheEntry, SubqueryContext};
use crate::query::{
    consumer::{QueryConsumerControl, QueryRowConsumer},
    statement::{consumer::QueryOutputMode, execute_query_plan_output},
};
use crate::scalar::plan::PhysicalOuterRow;
use crate::scalar::QuantifiedRowTest;
use crate::{OwnedPhysicalRow, RowSchema};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use uqa_sql::expr::QuantifiedTruth;
use uqa_sql::{plan::QueryPlan, SQLError, SQLParam};

struct SingleRowConsumer<F, T> {
    filter: Option<crate::query::measurement::ScanObservation>,
    observe: F,
    first: RefCell<Option<T>>,
}

impl<T, F: Fn(OwnedPhysicalRow) -> Result<T, SQLError>> QueryRowConsumer
    for SingleRowConsumer<F, T>
{
    fn scan_observation(&self) -> Option<crate::query::measurement::ScanObservation> {
        self.filter.clone()
    }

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

struct QuantifiedConsumer<'a> {
    test: &'a QuantifiedRowTest<'a>,
    truth: Cell<QuantifiedTruth>,
}

impl QueryRowConsumer for QuantifiedConsumer<'_> {
    fn begin(&self, _columns: &[String], _schema: &RowSchema) -> Result<(), SQLError> {
        Ok(())
    }

    fn consume(&self, row: OwnedPhysicalRow) -> Result<QueryConsumerControl, SQLError> {
        let mut truth = self.truth.get();
        let stop = truth.observe((self.test.compare)(&row, None)?).is_break();
        self.truth.set(truth);
        Ok(if stop {
            QueryConsumerControl::Stop
        } else {
            QueryConsumerControl::Continue
        })
    }
}

pub(super) fn scalar_value(row: Option<OwnedPhysicalRow>) -> uqa_core::Value {
    row.and_then(|row| row.view().value_at(0).cloned())
        .unwrap_or(uqa_core::Value::Null)
}

impl<S: Clone + Send + Sync + 'static> SubqueryContext<'_, S> {
    /// Follow a scalar return in tail position without retaining a parent row.
    pub(super) fn scalar_input<'p>(&self, plan: &'p QueryPlan) -> Result<&'p QueryPlan, SQLError> {
        let Some(input) = plan.forwarded_scalar_input() else {
            return Ok(plan);
        };
        let resources = self.services.production_resources()?;
        let control = resources.control();
        control.check()?;
        input.scalar_result_query(&control)
    }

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
        self.map_single_row(plan, outer, params, None, observe)
    }

    /// The cache invokes an independent input on first demand. Observe the physical row before scalar conversion so a NULL value and an empty input remain distinguishable.
    pub(super) fn execute_scalar_input(
        &self,
        slot: usize,
        plan: &QueryPlan,
        params: &[SQLParam],
    ) -> Result<Option<OwnedPhysicalRow>, SQLError> {
        let Some(owner) = self.ctes.scalar_measurements() else {
            return self.execute_single_row_subquery(plan, PhysicalOuterRow::Absent, params);
        };
        let mut measurement =
            crate::query::measurement::QueryMeasurement::new(owner.timing, &owner.memory);
        let filter = owner
            .filters
            .get(slot)
            .ok_or_else(|| SQLError::Internal("missing EXPLAIN scalar input".into()))?;
        measurement.filter.clone_from(filter);
        let result = measurement.run(|| {
            self.map_single_row(
                plan,
                PhysicalOuterRow::Absent,
                params,
                measurement.filter.clone(),
                |row| measurement.output(1, || Ok(row)),
            )
        })?;
        owner.slots.record(
            uqa_sql::result::explain::InitPlan(slot),
            measurement.metrics(),
        )?;
        Ok(result)
    }

    pub(super) fn execute_single_row_subquery(
        &self,
        plan: &QueryPlan,
        outer: PhysicalOuterRow<'_>,
        params: &[SQLParam],
    ) -> Result<Option<OwnedPhysicalRow>, SQLError> {
        self.map_single_row(plan, outer, params, None, Ok)
    }

    fn map_single_row<T>(
        &self,
        plan: &QueryPlan,
        outer: PhysicalOuterRow<'_>,
        params: &[SQLParam],
        filter: Option<crate::query::measurement::ScanObservation>,
        observe: impl Fn(OwnedPhysicalRow) -> Result<T, SQLError>,
    ) -> Result<Option<T>, SQLError> {
        let consumer = Rc::new(SingleRowConsumer {
            filter,
            observe,
            first: RefCell::new(None),
        });
        self.visit_subquery_rows(plan, outer, params, consumer.clone())?;
        Ok(consumer.first.take())
    }

    pub(super) fn compare_quantified_rows(
        &self,
        plan: &QueryPlan,
        outer: PhysicalOuterRow<'_>,
        params: &[SQLParam],
        test: &QuantifiedRowTest<'_>,
    ) -> Result<Option<bool>, SQLError> {
        Self::observe_quantified(test, |consumer| {
            self.visit_subquery_rows(plan, outer, params, consumer)
        })
    }

    pub(super) fn compare_uncorrelated_rows(
        &self,
        slot: usize,
        plan: &QueryPlan,
        params: &[SQLParam],
        test: &QuantifiedRowTest<'_>,
    ) -> Result<Option<bool>, SQLError> {
        let source = self.services.queries.source_context();
        let resources = source.ctes.production_resources()?;
        let control = resources.control();
        let rows = match self.ctes.cached_subquery(slot) {
            Some(ScalarSubqueryCacheEntry::Materialized(result)) => {
                return result.result()?.compare_quantified(test, true);
            }
            Some(ScalarSubqueryCacheEntry::QuantifiedRows(rows)) => rows,
            Some(_) => {
                return Err(SQLError::Internal(
                    "scalar subquery slot changed result consumer during execution".into(),
                ))
            }
            None => {
                let mut scope = self.ctes.copy_with_control(&control)?;
                scope.lock_identities.emit = false;
                scope.clear_row_lock_outer_row();
                let schema = match &plan.analyzed_output {
                    Some(output) => output.clone(),
                    None => crate::query::binding::bind_query_plan_schema(
                        source.ctes.routines,
                        plan,
                        params,
                        &scope,
                        None,
                    )?,
                };
                if (test.can_hash)(&schema)? {
                    let result = self.execute_uncorrelated_subquery(plan, params)?;
                    self.ctes.cache_subquery(
                        slot,
                        ScalarSubqueryCacheEntry::Materialized(result.clone()),
                    );
                    return result.result()?.compare_quantified(test, true);
                }
                let budget = self.memory.work_mem_bytes()?;
                let input = match source.ctes.queries.retained_query(plan, params, &scope)? {
                    Some(input) => input,
                    None => self
                        .services
                        .queries
                        .query_context()
                        .directional
                        .query_operator(plan, params, &scope, schema)?,
                };
                let (rows, ()) =
                    self.ctes
                        .retain_query_producer(input, budget, &control, |_| Ok(()))?;
                self.ctes
                    .cache_subquery(slot, ScalarSubqueryCacheEntry::QuantifiedRows(rows.clone()));
                rows
            }
        };
        let operator = rows.into_operator_with_control(&control)?;
        let columns = operator.schema().to_vec();
        Self::observe_quantified(test, |consumer| {
            crate::query::collection::collect_query_operator(
                source.ctes.runtime,
                columns,
                operator,
                crate::query::consumer::QueryOutputMode::RowConsumer(consumer),
            )?;
            Ok(())
        })
    }

    fn observe_quantified<'a>(
        test: &'a QuantifiedRowTest<'a>,
        visit: impl FnOnce(Rc<dyn QueryRowConsumer + 'a>) -> Result<(), SQLError>,
    ) -> Result<Option<bool>, SQLError> {
        let consumer = Rc::new(QuantifiedConsumer {
            test,
            truth: Cell::new(QuantifiedTruth::new(test.quantifier)),
        });
        visit(consumer.clone())?;
        Ok(consumer.truth.get().value())
    }

    pub(super) fn visit_subquery_rows(
        &self,
        plan: &QueryPlan,
        outer: PhysicalOuterRow<'_>,
        params: &[SQLParam],
        consumer: Rc<dyn QueryRowConsumer + '_>,
    ) -> Result<(), SQLError> {
        let mut scope = self
            .ctes
            .copy_with_control(&self.services.production_resources()?.control())?;
        scope.lock_identities.emit = false;
        // Keep the next projection behind the current consumer's stop and error boundary.
        scope.enable_command_progress_streaming();
        match outer {
            PhysicalOuterRow::Absent => {
                scope.clear_row_lock_outer_row();
                execute_query_plan_output(
                    &self.services.queries.query_context(),
                    plan,
                    params,
                    &mut scope,
                    QueryOutputMode::physical_consumer(consumer),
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
                    crate::query::consumer::QueryOutputMode::RowConsumer(consumer),
                )?;
            }
        }
        Ok(())
    }
}
