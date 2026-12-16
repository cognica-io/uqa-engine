//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{
    failed_transaction_error, Engine, SQLError, TransactionFrame, TransactionFrameKind,
    TransactionStatus,
};
use uqa_sql::ast::TransactionStmt;

#[cfg(test)]
mod tests;

impl TransactionFrame {
    fn explicit_block(&self) -> bool {
        self.kind == TransactionFrameKind::ExplicitBlock
    }
}

impl Engine {
    pub fn run_transaction_statement(&self, tx: TransactionStmt) -> Result<(), SQLError> {
        let _statement = self.lock_statement_gate();
        // Deferred constraint triggers and WITH HOLD cursor materialization evaluate SQL expressions at COMMIT under the session's statement context.
        let _statement_thread = self.statement_thread_context().enter();
        let tx = if self
            .session
            .transactions
            .lock()
            .last()
            .is_some_and(|frame| frame.kind == TransactionFrameKind::SimpleQuery)
        {
            use uqa_sql::semantics::effects::transaction_blocks::{
                no_active_transaction_error, transaction_requires_explicit_block,
            };
            if transaction_requires_explicit_block(&tx) {
                return Err(
                    self.abort_sql_transaction_after_error(no_active_transaction_error(&tx))
                );
            }
            match tx {
                TransactionStmt::Begin => return self.promote_simple_query_transaction(),
                TransactionStmt::BeginWithCharacteristics(options) => {
                    self.promote_simple_query_transaction()?;
                    TransactionStmt::SetCharacteristics(options)
                }
                other => other,
            }
        } else {
            tx
        };
        let apply_on_commit = self.prepare_transaction_completion(&tx)?;
        let mut guard = self.session.transactions.lock();
        if guard.is_empty() {
            let finish = match &tx {
                TransactionStmt::CommitPrepared(gid) => {
                    Some((gid, super::two_phase::Outcome::Commit))
                }
                TransactionStmt::RollbackPrepared(gid) => {
                    Some((gid, super::two_phase::Outcome::Rollback))
                }
                _ => None,
            };
            if let Some((gid, action)) = finish {
                drop(guard);
                return self.resolve_transaction(gid, action);
            }
        }
        let failed = guard
            .last()
            .is_some_and(|frame| frame.status != TransactionStatus::Active);
        let outcome = self.dispatch_transaction_statement(&mut guard, tx, failed, apply_on_commit);
        match outcome {
            Ok(()) => Ok(()),
            Err(error) => {
                // PostgreSQL aborts the enclosing transaction when a savepoint command or nested BEGIN fails; later statements see 25P02 until ROLLBACK. Frames that this failing command could not open or that no longer exist need no abort.
                let still_open = guard
                    .last()
                    .is_some_and(|frame| frame.status == TransactionStatus::Active);
                drop(guard);
                if still_open {
                    return Err(self.abort_sql_transaction_after_error(error));
                }
                Err(error)
            }
        }
    }

    pub(crate) fn finish_procedural_transaction(
        &self,
        commit: bool,
        chain: bool,
    ) -> Result<(), SQLError> {
        let _statement = self.lock_statement_gate();
        let chained_characteristics = {
            let stack = self.session.transactions.lock();
            let valid = stack.len() == 1
                && stack.last().is_some_and(|frame| {
                    frame.kind.is_implicit()
                        && frame.status == TransactionStatus::Active
                        && frame.savepoints.is_empty()
                });
            if !valid {
                return Err(invalid_transaction_termination());
            }
            stack.last().map(|frame| frame.characteristics)
        };
        self.prepare_pinned_session_portals_for_transaction_control()?;
        self.run_transaction_statement(if commit {
            TransactionStmt::Commit
        } else {
            TransactionStmt::Rollback
        })?;
        if self.transaction_depth() != 0 {
            return Err(SQLError::Internal(
                "procedural transaction boundary did not close its transaction".into(),
            ));
        }
        let characteristics = if chain {
            chained_characteristics.ok_or_else(|| {
                SQLError::Internal(
                    "procedural transaction chain lost its transaction characteristics".into(),
                )
            })?
        } else {
            self.default_transaction_characteristics()
        };
        let mut stack = self.session.transactions.lock();
        self.begin_transaction_frame(
            &mut stack,
            characteristics.read_only,
            true,
            TransactionFrameKind::ImplicitStatement,
            characteristics,
        )
    }

    fn prepare_transaction_completion(&self, tx: &TransactionStmt) -> Result<bool, SQLError> {
        let apply_on_commit = if matches!(
            tx,
            TransactionStmt::Commit | TransactionStmt::CommitAndChain | TransactionStmt::Prepare(_)
        ) {
            let stack = self.session.transactions.lock();
            stack.len() == 1
                && stack
                    .last()
                    .is_some_and(|frame| frame.status == TransactionStatus::Active)
        } else {
            false
        };
        if apply_on_commit {
            if self.versioned_backend_transactions() {
                if let Err(error) = self.refresh_explicit_statement_snapshot() {
                    return Err(self.rollback_transaction_completion_failure(
                        error,
                        "commit snapshot refresh",
                    ));
                }
            }
            // PostgreSQL alternates deferred-trigger processing with WITH HOLD portal conversion until neither phase can enqueue more work. A cursor query may invoke a mutating routine while it is being materialized, so validating only before portal conversion can otherwise commit a newly queued deferred FK violation.
            loop {
                self.validate_deferred_constraints_before_outer_commit()?;
                if matches!(tx, TransactionStmt::Prepare(_)) {
                    break;
                }
                let materialized = match self.materialize_holdable_session_portals() {
                    Ok(materialized) => materialized,
                    Err(error) => {
                        return Err(self.rollback_transaction_completion_failure(
                            error,
                            "holdable cursor materialization",
                        ));
                    }
                };
                if !materialized {
                    break;
                }
            }
            if matches!(tx, TransactionStmt::Prepare(_)) {
                return Ok(true);
            }
            if let Err(error) = self.apply_temporary_on_commit_actions() {
                return Err(self
                    .rollback_transaction_completion_failure(error, "temporary ON COMMIT action"));
            }
        }
        Ok(apply_on_commit)
    }

    fn rollback_transaction_completion_failure(&self, error: SQLError, context: &str) -> SQLError {
        let mut stack = self.session.transactions.lock();
        match self.rollback_transaction_frame(&mut stack) {
            Ok(()) => error,
            Err(rollback_error) => Self::rollback_cleanup_error(
                &rollback_error,
                format!("{error}; {context} rollback also failed: {rollback_error}"),
            ),
        }
    }

    fn dispatch_transaction_statement(
        &self,
        guard: &mut Vec<TransactionFrame>,
        tx: TransactionStmt,
        failed: bool,
        apply_on_commit: bool,
    ) -> Result<(), SQLError> {
        if let Some(
            status @ (TransactionStatus::CommitPending(transaction)
            | TransactionStatus::RollbackPending(transaction)),
        ) = guard.last().map(|frame| frame.status)
        {
            let rollback = matches!(status, TransactionStatus::RollbackPending(_));
            return match tx {
                TransactionStmt::Commit if rollback => self.rollback_transaction_frame(guard),
                TransactionStmt::Commit => self.commit_transaction_frame(guard, false),
                TransactionStmt::CommitAndChain => {
                    self.finish_transaction_and_chain(guard, "COMMIT", !rollback, false)
                }
                TransactionStmt::Rollback => self.rollback_transaction_frame(guard),
                TransactionStmt::RollbackAndChain => {
                    self.finish_transaction_and_chain(guard, "ROLLBACK", false, false)
                }
                _ => Err(Self::pending_completion_error(
                    transaction,
                    "only COMMIT or ROLLBACK can resolve this transaction",
                )),
            };
        }
        match tx {
            TransactionStmt::Rollback => self.rollback_transaction_frame(guard),
            TransactionStmt::Commit | TransactionStmt::Prepare(_) if failed => {
                self.rollback_transaction_frame(guard)
            }
            TransactionStmt::CommitAndChain if failed => {
                self.finish_transaction_and_chain(guard, "COMMIT", false, false)
            }
            TransactionStmt::CommitAndChain => {
                self.finish_transaction_and_chain(guard, "COMMIT", true, apply_on_commit)
            }
            TransactionStmt::RollbackAndChain => {
                self.finish_transaction_and_chain(guard, "ROLLBACK", false, false)
            }
            TransactionStmt::RollbackToSavepoint(name) => {
                self.rollback_to_transaction_savepoint(guard, &name)
            }
            _ if failed => Err(failed_transaction_error()),
            TransactionStmt::Begin | TransactionStmt::BeginWithCharacteristics(_)
                if guard.iter().any(TransactionFrame::explicit_block) =>
            {
                // PostgreSQL's BeginTransactionBlock warns about a BEGIN inside a transaction block, or inside one of its subtransactions, and changes nothing; the first COMMIT still commits the block.
                self.push_sql_notice(
                    uqa_sql::semantics::effects::transaction_blocks::transaction_in_progress_warning(),
                );
                Ok(())
            }
            TransactionStmt::Begin => {
                let characteristics = self.transaction_characteristics_for_begin(
                    guard,
                    uqa_sql::ast::TransactionCharacteristics::default(),
                );
                let outer = guard.is_empty();
                self.begin_transaction_frame(
                    guard,
                    characteristics.read_only,
                    outer,
                    TransactionFrameKind::ExplicitBlock,
                    characteristics,
                )
            }
            TransactionStmt::BeginWithCharacteristics(options) => {
                let characteristics = self.transaction_characteristics_for_begin(guard, options);
                let outer = guard.is_empty();
                self.begin_transaction_frame(
                    guard,
                    characteristics.read_only,
                    outer,
                    TransactionFrameKind::ExplicitBlock,
                    characteristics,
                )
            }
            TransactionStmt::Prepare(gid) => self.detach_transaction(guard, gid),
            TransactionStmt::CommitPrepared(_) | TransactionStmt::RollbackPrepared(_) => {
                Err(SQLError::Routine {
                    sqlstate: "25001".into(),
                    message: format!(
                        "{} cannot run inside a transaction block",
                        uqa_sql::result::completion::transaction_completion(&tx, false)
                    ),
                })
            }
            TransactionStmt::Commit => self.commit_transaction_frame(guard, apply_on_commit),
            TransactionStmt::SetCharacteristics(options) => {
                Self::apply_transaction_characteristics(guard, options)
            }
            TransactionStmt::SetSessionCharacteristics(options) => {
                self.set_session_transaction_characteristics(options);
                Ok(())
            }
            TransactionStmt::SetSnapshot(snapshot) => {
                Self::set_transaction_snapshot(guard, &snapshot)
            }
            TransactionStmt::Savepoint(name) => self.save_transaction_savepoint(guard, name),
            TransactionStmt::ReleaseSavepoint(name) => {
                self.release_transaction_savepoint(guard, &name)
            }
        }
    }

    fn finish_transaction_and_chain(
        &self,
        stack: &mut Vec<TransactionFrame>,
        command: &str,
        commit: bool,
        deferred_constraints_validated: bool,
    ) -> Result<(), SQLError> {
        let characteristics = stack
            .last()
            .ok_or_else(|| SQLError::Routine {
                sqlstate: "25P01".into(),
                message: format!("{command} AND CHAIN can only be used in transaction blocks"),
            })?
            .characteristics;
        if commit {
            self.commit_transaction_frame(stack, deferred_constraints_validated)?;
        } else {
            self.rollback_transaction_frame(stack)?;
        }
        self.begin_transaction_frame(
            stack,
            characteristics.read_only,
            true,
            TransactionFrameKind::ExplicitBlock,
            characteristics,
        )
    }

    fn apply_temporary_on_commit_actions(&self) -> Result<(), SQLError> {
        let actions = self
            .storage
            .tables
            .read()
            .iter()
            .filter(|(_, table)| {
                table.persistence == uqa_sql::ast::RelationPersistence::Temporary
                    && table.on_commit != uqa_sql::ast::OnCommitAction::PreserveRows
            })
            .map(|(relation, table)| (relation.qualified_name(), table.on_commit))
            .collect::<Vec<_>>();
        for (name, action) in actions {
            match action {
                uqa_sql::ast::OnCommitAction::PreserveRows => {}
                uqa_sql::ast::OnCommitAction::DeleteRows => {
                    self.truncate_locked_table(&name, false)?;
                }
                uqa_sql::ast::OnCommitAction::Drop => {
                    self.drop_temporary_table_on_commit_inner(&name)
                        .map_err(|error| {
                            SQLError::Internal(format!(
                                "drop temporary table `{name}` at commit: {error}"
                            ))
                        })?;
                }
            }
        }
        Ok(())
    }
}

fn invalid_transaction_termination() -> SQLError {
    SQLError::Routine {
        sqlstate: "2D000".into(),
        message: "invalid transaction termination".into(),
    }
}
