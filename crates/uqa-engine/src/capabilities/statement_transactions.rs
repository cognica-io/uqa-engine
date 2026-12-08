//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind statement validation and failure cleanup to the live transaction stack.

use crate::Engine;
use uqa_execution::statement::transactions::StatementTransactions;
use uqa_sql::{ast::TransactionStmt, SQLError};

impl uqa_execution::statement::batch::context::BatchTransactions for Engine {
    fn has_retained_read_snapshot(&self) -> bool {
        self.query_table_snapshots.is_some()
    }
    fn refresh_idle_statement_view(&self) -> Result<(), SQLError> {
        Engine::refresh_idle_statement_view(self)
    }
    fn begin_simple_query_transaction(&self) -> Result<(), SQLError> {
        Engine::begin_simple_query_transaction(self)
    }
    fn promote_simple_query_transaction(&self) -> Result<(), SQLError> {
        Engine::promote_simple_query_transaction(self)
    }
    fn run_transaction_statement(&self, statement: TransactionStmt) -> Result<(), SQLError> {
        Engine::run_transaction_statement(self, statement)
    }
    fn with_active_transaction(
        &self,
        operation: &mut dyn FnMut() -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        self.run_existing_transaction_operation(
            || {
                self.advance_command_visibility()?;
                operation()
            },
            std::convert::identity,
        )
    }
    fn prepare_explicit_statement_snapshot(
        &self,
        sets_snapshot: bool,
    ) -> Result<Option<uqa_execution::row_locks::ActiveTransactionSnapshot>, SQLError> {
        Engine::prepare_explicit_statement_snapshot(self, sets_snapshot)
    }
    fn prepare_explicit_transaction_writer(&self) -> Result<bool, SQLError> {
        Engine::prepare_explicit_transaction_writer(self)
    }
    fn with_implicit_read_transaction(
        &self,
        operation: &mut dyn FnMut() -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        self.with_implicit_statement_read(operation)
    }
    fn begin_implicit_statement_transaction(&self, read_only: bool) -> Result<(), SQLError> {
        Engine::begin_implicit_statement_transaction(self, read_only)
    }
}

impl StatementTransactions for Engine {
    fn transaction_depth(&self) -> usize {
        Engine::transaction_depth(self)
    }
    fn commit_resolution_pending(&self) -> bool {
        self.pending_transaction_completion().is_some()
    }
    fn current_transaction_is_read_only(&self) -> bool {
        Engine::current_transaction_is_read_only(self)
    }
    fn activate_statement_snapshot(
        &self,
    ) -> Result<Option<uqa_execution::row_locks::ActiveTransactionSnapshot>, SQLError> {
        Engine::activate_statement_snapshot(self).map(Some)
    }
    fn retain_completed_statement_snapshot(&self) {
        self.retain_completed_statement_catalog();
    }
    fn abort_after_error(&self, error: SQLError) -> SQLError {
        self.abort_sql_transaction_after_error(error)
    }
    fn rollback(&self) -> Result<(), SQLError> {
        self.run_transaction_statement(TransactionStmt::Rollback)
    }
}
