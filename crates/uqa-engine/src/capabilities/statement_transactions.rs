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
        self.run_existing_transaction_operation(operation, std::convert::identity)
    }
    fn prepare_explicit_statement_snapshot(&self, sets_snapshot: bool) -> Result<(), SQLError> {
        Engine::prepare_explicit_statement_snapshot(self, sets_snapshot)
    }
    fn prepare_explicit_transaction_writer(&self) -> Result<bool, SQLError> {
        Engine::prepare_explicit_transaction_writer(self)
    }
    fn read_transaction_lock(
        &self,
    ) -> Result<std::sync::Arc<uqa_execution::row_locks::TransactionLock>, SQLError> {
        self.row_locks.begin_virtual_transaction(self.session_id)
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
    fn mark_transaction_snapshot_set(&self) {
        Engine::mark_transaction_snapshot_set(self);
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
