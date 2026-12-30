//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::{
    row_locks::retry_cache::RowLockRetryCache,
    statement::{
        context::{
            StatementEffects, StatementExecutionContext, StatementExecutionInputs, StatementRuntime,
        },
        transactions::StatementTransactions,
    },
};
use context::{
    BatchRowLocks, BatchTransactions, CachedStatement, RowLockStatementGuard, StatementCache,
};
use std::cell::{Cell, RefCell};
use uqa_core::CancellationToken;
use uqa_sql::{
    ast::TransactionStmt,
    plan::{AggregateClassifier, ExecutablePlanOptimizer},
    Statement,
};

#[derive(Default)]
struct Inputs {
    cancellation: CancellationToken,
    notices: crate::query::NoticeQueue,
    events: RefCell<Vec<String>>,
    depth: Cell<usize>,
    guarded: Cell<bool>,
    snapshot: Cell<bool>,
    cached: Option<(Arc<Statement>, uqa_sql::plan::SharedExecutablePlan)>,
    logical_publications: RefCell<Vec<bool>>,
    cancel_after_cache_lookup: bool,
    reject_snapshot: bool,
    transaction_error: Option<SQLError>,
    requires_subscriptions: bool,
    transaction_clock: Cell<Option<i64>>,
    date_order: Cell<Option<uqa_core::TemporalDateOrder>>,
    planning_requests: Cell<usize>,
    planning_budget: Option<uqa_core::memory::MemoryBudget>,
    planning_clocks: RefCell<Vec<Option<i64>>>,
    planning_cancellation: RefCell<Vec<bool>>,
}

impl Inputs {
    fn context(&self) -> BatchExecutionContext<'_, ()> {
        BatchExecutionContext {
            runtime: StatementRuntime {
                cancellation: &self.cancellation,
                notices: &self.notices,
            },
            persistent_backend: true,
            statements: self,
            cache: self,
            aggregates: self,
            effects: self,
            planning: self,
            transactions: self,
            row_locks: self,
            copy: None,
        }
    }
    fn record(&self, event: impl Into<String>) {
        self.events.borrow_mut().push(event.into());
    }
    fn assert_events(&self, events: &[&str]) {
        assert_eq!(&*self.events.borrow(), events);
    }
}

impl StatementExecutionInputs<()> for Inputs {
    fn transaction_timestamp_micros(&self) -> Option<i64> {
        self.transaction_clock.get()
    }

    fn temporal_date_order(&self) -> Option<uqa_core::TemporalDateOrder> {
        self.date_order.get()
    }

    fn notification_subscriptions_required(&self) -> bool {
        self.requires_subscriptions
    }

    fn statement_execution_context(&self) -> StatementExecutionContext<'_, ()> {
        panic!("a rejected batch must not capture execution inputs")
    }

    fn statement_timeout(&self) -> Option<std::time::Duration> {
        None
    }
}

#[test]
fn notification_admission_precedes_all_commands_and_result_callbacks() {
    for sql in [
        "SELECT nextval('counter'); COMMIT; LISTEN events",
        "COMMIT; UNLISTEN *",
        "SELECT missing_column FROM absent; UNLISTEN events",
    ] {
        let inputs = Inputs {
            requires_subscriptions: true,
            ..Inputs::default()
        };
        let error = execute_simple_query(&inputs.context(), sql, &[], false, &mut |_| {
            panic!("admission must precede result delivery")
        })
        .unwrap_err();
        assert!(matches!(error, SQLError::NotificationRequiresSubscription));
        inputs.assert_events(&["cache.lookup"]);
        assert_eq!(inputs.depth.get(), 0);
    }
}

#[test]
fn cached_notification_admission_aborts_the_original_open_transaction() {
    for sql in ["LISTEN events", "UNLISTEN *"] {
        let statement = Arc::new(uqa_sql::compile(sql).unwrap().remove(0));
        let plan = Arc::new(UnifiedPlan::lower(statement.as_ref().clone()));
        let inputs = Inputs {
            requires_subscriptions: true,
            cached: Some((statement, plan.into())),
            ..Inputs::default()
        };
        inputs.depth.set(1);
        assert!(matches!(
            execute(&inputs.context(), sql, &[]),
            Err(SQLError::NotificationRequiresSubscription)
        ));
        inputs.assert_events(&["cache.lookup", "abort.false"]);
    }
}
impl StatementEffects for Inputs {
    fn query_effect_context(&self) -> uqa_sql::semantics::effects::QueryEffectContext<'_> {
        panic!("transaction and mutation commands need no query-effect lookup")
    }
}
impl AggregateClassifier for Inputs {
    fn is_registered_aggregate(&self, _: &str) -> bool {
        false
    }
}
impl ExecutablePlanOptimizer for Inputs {
    fn planning_control(&self) -> Result<uqa_core::memory::OwnedProductionControl, SQLError> {
        self.planning_requests.set(self.planning_requests.get() + 1);
        Ok(self.planning_budget.as_ref().map_or_else(
            || uqa_core::memory::ProductionControl::uncontrolled().capture(),
            |budget| {
                uqa_core::memory::ProductionControl::new(
                    budget,
                    &self.cancellation,
                    &self.cancellation,
                )
                .capture()
            },
        ))
    }

    fn plan_for_execution(
        &self,
        plan: UnifiedPlan,
        params: &[SQLParam],
    ) -> Result<uqa_sql::plan::SharedExecutablePlan, SQLError> {
        assert!(
            matches!(plan, UnifiedPlan::Command(command) if matches!(*command, uqa_sql::plan::CommandPlan::Delete(_)))
        );
        assert!(params.is_empty());
        self.planning_clocks
            .borrow_mut()
            .push(uqa_sql::expr::transaction_clock_micros());
        self.planning_cancellation.borrow_mut().push(
            uqa_sql::expr::statement_cancellation()
                .is_some_and(|current| current.shares_signal(&self.cancellation)),
        );
        self.record(format!("optimize.{}", self.snapshot.get()));
        Err(SQLError::Internal("injected planning failure".into()))
    }

    fn plan_with_result(
        &self,
        _: UnifiedPlan,
        _: &[SQLParam],
    ) -> Result<
        (
            uqa_sql::plan::SharedExecutablePlan,
            uqa_sql::binding::statements::AnalyzedResult,
        ),
        SQLError,
    > {
        panic!("these statements run without a result check")
    }
}
impl StatementCache for Inputs {
    fn cached_sql_statement(&self, _: &str) -> Option<CachedStatement> {
        self.record("cache.lookup");
        if self.cancel_after_cache_lookup {
            self.cancellation.cancel();
        }
        self.cached
            .as_ref()
            .map(|(statement, logical_plan)| CachedStatement {
                statement: Arc::clone(statement),
                logical_plan: Some(logical_plan.clone()),
                optimized_plan: None,
                parser: uqa_sql::parser::ParserMetadata::default(),
            })
    }
    fn cache_sql_statement(
        &self,
        _: &str,
        statement: Arc<Statement>,
        logical_plan: Option<uqa_sql::plan::SharedExecutablePlan>,
        _: uqa_sql::parser::ParserMetadata,
        _: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        if let Some((cached, _)) = &self.cached {
            assert!(
                Arc::ptr_eq(cached, &statement),
                "snapshot planning recopied the parsed statement"
            );
        }
        self.logical_publications
            .borrow_mut()
            .push(logical_plan.is_some());
        self.record(format!("cache.write.{}", self.snapshot.get()));
        Ok(())
    }
    fn cache_optimized_sql_plan(
        &self,
        _: &str,
        _: uqa_sql::plan::SharedExecutablePlan,
        _: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        panic!("a rejected plan cannot enter the optimized cache")
    }
}
impl StatementTransactions for Inputs {
    fn transaction_depth(&self) -> usize {
        self.depth.get()
    }
    fn current_transaction_is_read_only(&self) -> bool {
        panic!("transaction validation belongs to the later statement executor")
    }
    fn activate_statement_snapshot(
        &self,
    ) -> Result<Option<crate::row_locks::ActiveTransactionSnapshot>, SQLError> {
        panic!("transaction validation belongs to the later statement executor")
    }
    fn abort_after_error(&self, error: SQLError) -> SQLError {
        self.record(format!("abort.{}", self.guarded.get()));
        error
    }
    fn rollback(&self) -> Result<(), SQLError> {
        self.record(format!("rollback.{}", self.guarded.get()));
        assert_ne!(self.depth.replace(0), 0);
        Ok(())
    }
}
impl BatchTransactions for Inputs {
    fn refresh_idle_statement_view(&self) -> Result<(), SQLError> {
        Ok(())
    }
    fn begin_simple_query_transaction(&self) -> Result<(), SQLError> {
        self.record("begin.segment");
        assert_eq!(self.depth.replace(1), 0);
        Ok(())
    }
    fn promote_simple_query_transaction(&self) -> Result<(), SQLError> {
        panic!("a rejected command cannot reach a following BEGIN")
    }
    fn run_transaction_statement(&self, _: TransactionStmt) -> Result<(), SQLError> {
        panic!("a rejected statement cannot commit")
    }
    fn with_active_transaction(
        &self,
        operation: &mut dyn FnMut() -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        self.record("transaction.enter");
        if let Some(error) = &self.transaction_error {
            return Err(error.clone());
        }
        operation().map_err(|error| self.abort_after_error(error))
    }
    fn prepare_explicit_statement_snapshot(
        &self,
        sets_snapshot: bool,
    ) -> Result<Option<crate::row_locks::ActiveTransactionSnapshot>, SQLError> {
        self.record(format!("snapshot.{sets_snapshot}"));
        if self.reject_snapshot {
            return Err(SQLError::Cancelled(uqa_core::QueryCancelled::USER_REQUEST));
        }
        self.snapshot.set(true);
        Ok(None)
    }
    fn prepare_explicit_transaction_writer(&self) -> Result<bool, SQLError> {
        panic!("commands do not take the query writer-promotion path")
    }
    fn with_implicit_read_transaction(
        &self,
        operation: &mut dyn FnMut() -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        self.begin_implicit_statement_transaction(true)?;
        let result = operation();
        self.run_transaction_statement(if result.is_ok() {
            TransactionStmt::Commit
        } else {
            TransactionStmt::Rollback
        })?;
        result
    }
    fn begin_implicit_statement_transaction(&self, read_only: bool) -> Result<(), SQLError> {
        self.record(format!("begin.statement.{read_only}"));
        assert_eq!(self.depth.replace(1), 0);
        self.snapshot.set(true);
        Ok(())
    }
}
struct Guard<'a>(&'a Inputs);
impl RowLockStatementGuard for Guard<'_> {}
impl Drop for Guard<'_> {
    fn drop(&mut self) {
        assert!(self.0.guarded.replace(false));
        self.0.record("guard.drop");
    }
}
impl BatchRowLocks for Inputs {
    fn begin_row_lock_statement(&self) -> Box<dyn RowLockStatementGuard + '_> {
        assert!(!self.guarded.replace(true));
        self.record("guard.enter");
        Box::new(Guard(self))
    }
    fn statement_row_lock_cache(&self) -> Result<Arc<RowLockRetryCache>, SQLError> {
        panic!("a DELETE command creates its row-lock cache during execution")
    }
}

#[test]
fn cancellation_precedes_cache_and_parse_and_aborts_an_open_transaction() {
    let inputs = Inputs::default();
    inputs.depth.set(1);
    inputs.cancellation.cancel();
    let error = execute(&inputs.context(), "invalid syntax", &[]).unwrap_err();
    assert!(error.to_string().contains("canceling statement"));
    inputs.assert_events(&["abort.false"]);
}

#[test]
fn prepared_scheduling_does_not_read_or_publish_sql_cache_entries() {
    let inputs = Inputs {
        reject_snapshot: true,
        ..Inputs::default()
    };
    let statement = Arc::new(uqa_sql::compile("DELETE FROM items").unwrap().remove(0));
    let error = execute_prepared_statement(
        &inputs.context(),
        statement,
        "saved",
        Some("DELETE FROM items"),
        &[],
        false,
    )
    .unwrap_err();
    assert!(matches!(error, SQLError::Cancelled(_)));
    assert!(inputs
        .events
        .borrow()
        .iter()
        .all(|event| !event.starts_with("cache.")));
    assert_eq!(inputs.depth.get(), 0);
    assert!(!inputs.guarded.get());
}

#[test]
fn prepared_cancellation_aborts_before_snapshot_or_cache_access() {
    let inputs = Inputs::default();
    inputs.depth.set(1);
    inputs.cancellation.cancel();
    let statement = Arc::new(uqa_sql::compile("SELECT 1").unwrap().remove(0));
    let error = execute_prepared_statement(
        &inputs.context(),
        statement,
        "saved",
        Some("SELECT 1"),
        &[],
        false,
    )
    .unwrap_err();
    assert!(error.to_string().contains("canceling statement"));
    inputs.assert_events(&["abort.false"]);
}

#[test]
fn rejected_transaction_never_starts_prepared_snapshot_or_execution() {
    for statement in [
        uqa_sql::Statement::Empty,
        uqa_sql::compile("DELETE FROM items").unwrap().remove(0),
    ] {
        let inputs = Inputs {
            transaction_error: Some(SQLError::Routine {
                sqlstate: "25P02".into(),
                message: "current transaction is aborted".into(),
            }),
            ..Inputs::default()
        };
        inputs.depth.set(1);
        let error = execute_prepared_statement(
            &inputs.context(),
            Arc::new(statement),
            "saved",
            None,
            &[],
            false,
        )
        .unwrap_err();
        assert_eq!(error.sqlstate(), Some("25P02"));
        inputs.assert_events(&["transaction.enter"]);
        assert_eq!(inputs.planning_requests.get(), 0);
    }
}

#[test]
fn cancellation_after_cache_lookup_prevents_first_statement_transaction() {
    let inputs = Inputs {
        cancel_after_cache_lookup: true,
        ..Inputs::default()
    };
    let error = execute(
        &inputs.context(),
        "DELETE FROM items; DELETE FROM items",
        &[],
    )
    .unwrap_err();
    assert!(error.to_string().contains("canceling statement"));
    inputs.assert_events(&["cache.lookup"]);
    assert_eq!(inputs.depth.get(), 0);
}

#[test]
fn whole_batch_syntax_failure_precedes_all_commands_and_callbacks() {
    let inputs = Inputs::default();
    let mut delivered = 0;
    assert!(execute_simple_query(
        &inputs.context(),
        "COMMIT; SELECT (",
        &[],
        false,
        &mut |_| {
            delivered += 1;
            Ok(())
        }
    )
    .is_err());
    inputs.assert_events(&["cache.lookup"]);
    assert_eq!(delivered, 0);
    assert!(inputs.notices.is_empty());
    assert_eq!(inputs.depth.get(), 0);
}

#[test]
fn block_only_command_is_rejected_before_opening_an_implicit_segment() {
    let inputs = Inputs::default();
    let error = execute(&inputs.context(), "SAVEPOINT earlier; SELECT 1", &[]).unwrap_err();
    assert!(matches!(error, SQLError::Routine { sqlstate, .. } if sqlstate == "25P01"));
    inputs.assert_events(&["cache.lookup"]);
    assert_eq!(inputs.depth.get(), 0);
}

#[test]
fn out_of_block_completions_and_notices_keep_statement_order() {
    let inputs = Inputs::default();
    let mut tags = Vec::new();
    execute_simple_query(
        &inputs.context(),
        "COMMIT; ROLLBACK",
        &[],
        false,
        &mut |result| {
            tags.push(result.command_tag.clone().unwrap());
            assert_eq!(inputs.notices.len(), tags.len());
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(tags, ["COMMIT", "ROLLBACK"]);
    assert_eq!(
        &inputs.notices.snapshot(),
        &vec![
            uqa_sql::SQLNotice::warning("there is no transaction in progress")
                .with_sqlstate("25P01");
            2
        ]
    );
    inputs.assert_events(&["cache.lookup"]);
}

#[test]
fn consumer_failure_stops_later_transaction_completions() {
    let inputs = Inputs::default();
    let mut tags = Vec::new();
    let error = execute_simple_query(
        &inputs.context(),
        "COMMIT; ROLLBACK",
        &[],
        false,
        &mut |result| {
            tags.push(result.command_tag.clone().unwrap());
            Err(SQLError::Internal("consumer disconnected".into()))
        },
    )
    .unwrap_err();
    assert!(error.to_string().contains("consumer disconnected"));
    assert_eq!(tags, ["COMMIT"]);
    assert_eq!(inputs.notices.len(), 1);
    inputs.assert_events(&["cache.lookup"]);
}

#[test]
fn statements_refresh_transaction_clocks_and_restore_nested_and_failed_scopes() {
    use uqa_sql::expr::{transaction_clock_micros, TransactionClockScope};

    let _caller_clock = TransactionClockScope::enter(1);
    let _caller_order =
        uqa_sql::expr::DateOrderScope::enter(uqa_core::TemporalDateOrder::MonthDayYear);
    let inputs = Inputs::default();
    inputs
        .date_order
        .set(Some(uqa_core::TemporalDateOrder::DayMonthYear));
    inputs.transaction_clock.set(Some(10));
    let error = execute_simple_query(
        &inputs.context(),
        "COMMIT; DELETE FROM items",
        &[],
        false,
        &mut |result| {
            assert_eq!(result.command_tag.as_deref(), Some("COMMIT"));
            assert_eq!(transaction_clock_micros(), Some(10));
            assert_eq!(
                uqa_sql::expr::temporal_date_order(),
                uqa_core::TemporalDateOrder::DayMonthYear
            );
            inputs.transaction_clock.set(Some(20));
            inputs
                .date_order
                .set(Some(uqa_core::TemporalDateOrder::YearMonthDay));
            execute_nested(&inputs.context(), "ROLLBACK", &[])?;
            assert_eq!(
                uqa_sql::expr::temporal_date_order(),
                uqa_core::TemporalDateOrder::DayMonthYear
            );
            assert_eq!(transaction_clock_micros(), Some(10));
            Ok(())
        },
    )
    .unwrap_err();
    assert!(error.to_string().contains("injected planning failure"));
    assert_eq!(&*inputs.planning_clocks.borrow(), &[Some(20)]);
    assert_eq!(inputs.depth.get(), 0);
    assert_eq!(transaction_clock_micros(), Some(1));
    assert_eq!(
        uqa_sql::expr::temporal_date_order(),
        uqa_core::TemporalDateOrder::MonthDayYear
    );
}

#[test]
fn final_result_consumers_refresh_the_clock_and_restore_it_after_errors() {
    use uqa_sql::expr::{transaction_clock_micros, TransactionClockScope};

    let _caller_clock = TransactionClockScope::enter(1);
    for reject_final_result in [false, true] {
        let inputs = Inputs::default();
        inputs.transaction_clock.set(Some(10));
        let mut delivered = 0;
        let result = execute_simple_query(
            &inputs.context(),
            "COMMIT; ROLLBACK",
            &[],
            false,
            &mut |_| {
                delivered += 1;
                assert_eq!(transaction_clock_micros(), Some(delivered * 10));
                inputs.transaction_clock.set(Some(20));
                if reject_final_result && delivered == 2 {
                    return Err(SQLError::Internal("consumer rejected final result".into()));
                }
                Ok(())
            },
        );
        assert_eq!(delivered, 2);
        if reject_final_result {
            assert!(
                matches!(result, Err(SQLError::Internal(message)) if message == "consumer rejected final result")
            );
        } else {
            result.unwrap();
        }
        assert_eq!(transaction_clock_micros(), Some(1));
    }
}

#[test]
fn absent_transaction_clock_keeps_the_callers_clock_through_planning() {
    use uqa_sql::expr::{transaction_clock_micros, TransactionClockScope};

    let _caller_clock = TransactionClockScope::enter(7);
    let inputs = Inputs::default();
    let error = execute(&inputs.context(), "DELETE FROM items", &[]).unwrap_err();
    assert!(error.to_string().contains("injected planning failure"));
    assert_eq!(&*inputs.planning_clocks.borrow(), &[Some(7)]);
    assert_eq!(transaction_clock_micros(), Some(7));
}

#[test]
fn planning_and_result_consumers_observe_the_batch_cancellation_and_restore_the_callers() {
    use uqa_sql::expr::{statement_cancellation, StatementCancellationScope};

    let caller = CancellationToken::new();
    let _caller = StatementCancellationScope::enter(caller.clone());
    let inputs = Inputs::default();
    let mut delivered = 0;
    let error = execute_simple_query(
        &inputs.context(),
        "COMMIT; DELETE FROM items",
        &[],
        false,
        &mut |_| {
            delivered += 1;
            assert!(statement_cancellation()
                .is_some_and(|current| current.shares_signal(&inputs.cancellation)));
            Ok(())
        },
    )
    .unwrap_err();
    assert!(error.to_string().contains("injected planning failure"));
    assert_eq!(delivered, 1);
    assert_eq!(&*inputs.planning_cancellation.borrow(), &[true]);
    assert!(statement_cancellation().is_some_and(|current| current.shares_signal(&caller)));
}

#[test]
fn cached_statement_relowers_under_the_snapshot_and_retains_guard_through_abort() {
    let statement = Arc::new(uqa_sql::compile("DELETE FROM items").unwrap().remove(0));
    let plan = Arc::new(UnifiedPlan::lower(statement.as_ref().clone()));
    let inputs = Inputs {
        cached: Some((statement, plan.into())),
        ..Inputs::default()
    };
    inputs.depth.set(1);
    let error = execute(&inputs.context(), "DELETE FROM items", &[]).unwrap_err();
    assert!(error.to_string().contains("injected planning failure"));
    inputs.assert_events(&[
        "cache.lookup",
        "transaction.enter",
        "guard.enter",
        "snapshot.true",
        "cache.write.true",
        "optimize.true",
        "abort.true",
        "guard.drop",
    ]);
    assert_eq!(inputs.depth.get(), 1);
    assert!(!inputs.guarded.get());
}

#[test]
fn autocommit_failure_rolls_back_before_releasing_the_statement_guard() {
    let inputs = Inputs::default();
    let error = execute(&inputs.context(), "DELETE FROM items", &[]).unwrap_err();
    assert!(error.to_string().contains("injected planning failure"));
    inputs.assert_events(&[
        "cache.lookup",
        "guard.enter",
        "cache.write.false",
        "begin.statement.false",
        "snapshot.true",
        "cache.write.true",
        "optimize.true",
        "rollback.true",
        "guard.drop",
    ]);
    assert_eq!(inputs.depth.get(), 0);
    assert!(!inputs.guarded.get());
    assert_eq!(&*inputs.logical_publications.borrow(), &[false, true]);
}

#[test]
fn cancelled_snapshot_admission_rolls_back_before_binding_or_executing_autocommit() {
    let inputs = Inputs {
        reject_snapshot: true,
        ..Inputs::default()
    };
    let error = execute(&inputs.context(), "DELETE FROM items", &[]).unwrap_err();
    assert_eq!(error.sqlstate(), Some("57014"));
    inputs.assert_events(&[
        "cache.lookup",
        "guard.enter",
        "cache.write.false",
        "begin.statement.false",
        "snapshot.true",
        "rollback.true",
        "guard.drop",
    ]);
    assert_eq!(inputs.depth.get(), 0);
    assert!(!inputs.guarded.get());
    assert_eq!(&*inputs.logical_publications.borrow(), &[false]);
}

#[test]
fn implicit_batch_failure_aborts_then_releases_guard_before_segment_rollback() {
    let inputs = Inputs::default();
    let error = execute(
        &inputs.context(),
        "DELETE FROM items; DELETE FROM items",
        &[],
    )
    .unwrap_err();
    assert!(error.to_string().contains("injected planning failure"));
    inputs.assert_events(&[
        "cache.lookup",
        "begin.segment",
        "transaction.enter",
        "guard.enter",
        "snapshot.true",
        "optimize.true",
        "abort.true",
        "guard.drop",
        "rollback.false",
    ]);
    assert_eq!(inputs.depth.get(), 0);
    assert!(!inputs.guarded.get());
}

#[test]
fn rejected_transaction_precedes_planning_admission_on_all_batch_entry_points() {
    for entry in 0..4 {
        let statement = Arc::new(uqa_sql::compile("DELETE FROM items").unwrap().remove(0));
        let cached = (entry == 1).then(|| {
            (
                statement.clone(),
                UnifiedPlan::lower(statement.as_ref().clone()).into(),
            )
        });
        let inputs = Inputs {
            transaction_error: Some(SQLError::Routine {
                sqlstate: "25P02".into(),
                message: "current transaction is aborted".into(),
            }),
            planning_budget: Some(uqa_core::memory::MemoryBudget::new(0)),
            cached,
            ..Inputs::default()
        };
        inputs.depth.set(1);
        let error = match entry {
            0 | 1 => execute(&inputs.context(), "DELETE FROM items", &[]).map(drop),
            2 => execute_simple_query(
                &inputs.context(),
                "DELETE FROM items; SELECT 1",
                &[],
                false,
                &mut |_| panic!("rejected operation"),
            ),
            _ => {
                execute_prepared_statement(&inputs.context(), statement, "saved", None, &[], false)
                    .map(drop)
            }
        }
        .unwrap_err();
        assert_eq!(error.sqlstate(), Some("25P02"));
        assert_eq!(inputs.planning_requests.get(), 0);
        assert!(!inputs.guarded.get());
        assert!(!inputs.snapshot.get());
    }
}
