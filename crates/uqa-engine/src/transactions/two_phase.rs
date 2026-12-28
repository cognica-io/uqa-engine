//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Prepare and finish transactions at the same admission boundary as COMMIT.
//! Each prepared image pairs the database lock owner with evaluated effects.

mod image;
use super::{Engine, SQLError, TransactionFrame};
use image::PreparedImage;
use uqa_sql::catalog::databases::CURRENT;
use uqa_storage::two_phase::PreparedTransaction;

impl crate::state::SessionContext {
    pub(crate) fn record_temporary_access(&self) {
        if let Some(frame) = self.transactions.lock().first_mut() {
            frame.temporary_access = true;
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Outcome {
    Commit,
    Rollback,
}

impl Engine {
    pub(crate) fn recover_database_transactions(
        &self,
        creators: impl FnOnce() -> Result<uqa_execution::row_locks::RecoveredTransactionIDs, SQLError>,
    ) -> Result<(), SQLError> {
        self.row_locks.recover_database_transactions(
            creators,
            || PreparedImage::recovery(self),
            || PreparedImage::committed_reader(self),
        )
    }

    fn preparing_owner(&self) -> Result<u32, SQLError> {
        Ok(self.current_role().bind(&self.durable.roles.read())?.oid)
    }

    fn prepare_restrictions(&self, frame: &TransactionFrame) -> Result<(), SQLError> {
        let reason = if self.session.portals.lock().iter().any(|(name, portal)| {
            portal.holdable && !frame.session_snapshot.portal_names.contains(name)
        }) {
            "created a cursor WITH HOLD"
        } else if frame.temporary_access {
            "operated on temporary objects"
        } else if !frame.pending_listen_actions.is_empty()
            || !frame.pending_notifications.is_empty()
        {
            "executed LISTEN, UNLISTEN, or NOTIFY"
        } else {
            return Ok(());
        };
        Err(SQLError::Routine {
            sqlstate: "0A000".into(),
            message: format!("cannot PREPARE a transaction that has {reason}"),
        })
    }

    pub(super) fn detach_transaction(
        &self,
        stack: &mut Vec<TransactionFrame>,
        gid: String,
    ) -> Result<(), SQLError> {
        let prepared = self.capture_transaction(stack, gid);
        let cleanup = if prepared.is_ok() {
            self.unwind_transaction_frame(stack, super::frame_finish::Disposition::Prepared)
        } else {
            self.rollback_transaction_frame(stack)
        };
        match (prepared, cleanup) {
            (Err(original), Err(cleanup)) => Err(super::error::attach(
                original,
                cleanup,
                "rollback after PREPARE failed",
                std::convert::identity,
            )),
            (result, Ok(())) => result,
            (Ok(()), Err(error)) => Err(error),
        }
    }

    fn capture_transaction(
        &self,
        stack: &mut [TransactionFrame],
        gid: String,
    ) -> Result<(), SQLError> {
        let [frame] = &*stack else {
            return Err(SQLError::Routine {
                sqlstate: "25001".into(),
                message: "cannot PREPARE a transaction in a subtransaction".into(),
            });
        };
        self.prepare_restrictions(frame)?;
        self.assign_transaction_xid(stack)?;
        stack[0].release_relation_writes(0);
        let frame = &stack[0];
        let transaction = frame
            .xid_levels
            .first()
            .and_then(Option::as_ref)
            .and_then(crate::row_locks::TransactionLock::assigned_xid)
            .and_then(std::num::NonZeroU32::new)
            .ok_or_else(|| SQLError::Internal("no top-level XID at PREPARE".into()))?;
        let header = PreparedTransaction {
            transaction,
            global_id: gid,
            prepared_at: uqa_sql::expr::clock_timestamp_micros(),
            owner: self.preparing_owner()?,
            database: CURRENT.oid,
        };
        self.row_locks
            .prepare_transaction(self.session_id, header, |participant| {
                PreparedImage::publish(self, participant, frame)
            })
    }

    pub(super) fn resolve_transaction(&self, gid: &str, outcome: Outcome) -> Result<(), SQLError> {
        self.row_locks.finish_prepared_transaction(
            gid,
            self.preparing_owner()?,
            self.current_user_is_superuser(),
            CURRENT.oid,
            |participant| PreparedImage::resolve(self, participant, outcome),
        )
    }
}
