//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Scoped ownership of callback transaction completion and failure cleanup.

use super::{Engine, SQLError, TransactionFrameKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TransactionScopeState {
    Active,
    Finished,
    AwaitingResolution,
}

pub(super) struct TransactionScope<'engine> {
    engine: &'engine Engine,
    depth_before: usize,
    state: TransactionScopeState,
}

impl<'engine> TransactionScope<'engine> {
    /// Finalization owns a fresh read-write transaction independently of the closing session's default characteristics.
    pub(super) fn begin_cleanup(engine: &'engine Engine) -> Result<Self, SQLError> {
        let mut stack = engine.session.transactions.lock();
        if !stack.is_empty() {
            return Err(SQLError::Internal(
                "session cleanup started before existing transaction completion".into(),
            ));
        }
        engine.begin_transaction_frame(
            &mut stack,
            false,
            true,
            TransactionFrameKind::ImplicitOperation,
            super::TransactionCharacteristicsState::default(),
        )?;
        Ok(Self {
            engine,
            depth_before: 0,
            state: TransactionScopeState::Active,
        })
    }

    pub(super) fn begin_implicit_statement(
        engine: &'engine Engine,
        read_only: bool,
    ) -> Result<Self, SQLError> {
        let depth_before = engine.transaction_depth();
        // A writable host callback may change state outside SQL writer admission.
        if read_only {
            engine.begin_implicit_statement_transaction(true)?;
        } else {
            engine.begin_implicit_frame(false, TransactionFrameKind::ImplicitOperation)?;
        }
        Ok(Self {
            engine,
            depth_before,
            state: TransactionScopeState::Active,
        })
    }

    pub(super) fn begin(engine: &'engine Engine) -> Result<Self, SQLError> {
        Self::begin_scoped(engine, TransactionFrameKind::ExplicitBlock)
    }

    pub(super) fn begin_scoped(
        engine: &'engine Engine,
        kind: TransactionFrameKind,
    ) -> Result<Self, SQLError> {
        let depth_before = engine.transaction_depth();
        engine.begin_scoped_frame(kind)?;
        Ok(Self {
            engine,
            depth_before,
            state: TransactionScopeState::Active,
        })
    }

    pub(super) fn commit(&mut self) -> Result<(), SQLError> {
        let expected_depth = self.depth_before.saturating_add(1);
        let current_depth = self.engine.transaction_depth();
        if current_depth != expected_depth {
            let depth_error = SQLError::Internal(format!(
                "transaction callback changed scoped frame depth from {expected_depth} to {current_depth}"
            ));
            return Err(super::error::after_rollback(
                depth_error,
                self.rollback(),
                "rollback after an unbalanced transaction callback",
            ));
        }
        match self.engine.commit() {
            Ok(()) => {
                self.finish_if_closed();
                if self.state == TransactionScopeState::Finished {
                    Ok(())
                } else {
                    let depth_error = SQLError::Internal(
                        "transaction commit did not close its scoped frame".into(),
                    );
                    Err(super::error::after_rollback(
                        depth_error,
                        self.rollback(),
                        "rollback after an incomplete commit",
                    ))
                }
            }
            Err(commit_error) => {
                self.finish_if_closed();
                if self.state == TransactionScopeState::Finished {
                    return Err(commit_error);
                }
                if self.engine.pending_transaction_completion().is_some() {
                    self.state = TransactionScopeState::AwaitingResolution;
                    return Err(commit_error);
                }
                Err(super::error::after_rollback(
                    commit_error,
                    self.rollback(),
                    "rollback after commit failure",
                ))
            }
        }
    }

    pub(super) fn rollback(&mut self) -> Result<(), SQLError> {
        let mut first_error = None;
        while self.engine.transaction_depth() > self.depth_before {
            let depth_before_rollback = self.engine.transaction_depth();
            if let Err(error) = self.engine.rollback() {
                first_error = Some(match first_error {
                    Some(first) => super::error::attach(
                        first,
                        error,
                        "rollback of enclosing transaction",
                        std::convert::identity,
                    ),
                    None => error,
                });
            }
            if self.engine.transaction_depth() >= depth_before_rollback {
                break;
            }
        }
        self.finish_if_closed();
        if self.engine.pending_transaction_completion().is_some() {
            self.state = TransactionScopeState::AwaitingResolution;
        }
        if self.state == TransactionScopeState::Active && first_error.is_none() {
            first_error = Some(SQLError::Internal(
                "transaction rollback did not close its scoped frame".into(),
            ));
        }
        first_error.map_or(Ok(()), Err)
    }

    fn finish_if_closed(&mut self) {
        if self.engine.transaction_depth() <= self.depth_before {
            self.state = TransactionScopeState::Finished;
        }
    }
}

impl Drop for TransactionScope<'_> {
    fn drop(&mut self) {
        if self.state == TransactionScopeState::Active {
            let _ = self.rollback();
        }
    }
}
