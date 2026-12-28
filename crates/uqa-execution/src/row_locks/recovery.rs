//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Recover the database allocator from visible tuple creators and detached owners.

use super::{
    transaction_locks::{following_xid, older_xid, FIRST_TRANSACTION_XID},
    RowLockManager,
};
use std::sync::atomic::Ordering;
use uqa_sql::SQLError;

/// The newest normal transaction in a database snapshot, in transaction order.
#[derive(Default, Clone, Copy)]
pub struct RecoveredTransactionIDs(Option<u32>);

impl RecoveredTransactionIDs {
    pub fn observe(&mut self, xid: u32) {
        if xid >= FIRST_TRANSACTION_XID
            && self
                .0
                .is_none_or(|current| older_xid(current, xid) == current)
        {
            self.0 = Some(xid);
        }
    }
}

impl RowLockManager {
    pub(super) fn recover_tuple_creators(
        &self,
        read: impl FnOnce() -> Result<RecoveredTransactionIDs, SQLError>,
    ) -> Result<(), SQLError> {
        #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
        if let Some(native) = self.coordinator()? {
            if native
                .tuple_creators_recovered()
                .map_err(SQLError::Internal)?
            {
                return Ok(());
            }
        }
        self.reserve_recovered_ids(read()?)
    }

    pub(super) fn reserve_recovered_ids(
        &self,
        ids: RecoveredTransactionIDs,
    ) -> Result<(), SQLError> {
        #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
        if let Some(native) = self.coordinator()? {
            native
                .reserve_recovered_xid(ids.0)
                .map_err(SQLError::Internal)?;
        }
        if let Some(latest) = ids.0 {
            let _ = self.next_transaction_xid.fetch_update(
                Ordering::Relaxed,
                Ordering::Relaxed,
                |next| (older_xid(latest, next) == next).then(|| following_xid(latest)),
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creator_order_skips_reserved_ids_and_follows_transaction_wraparound() {
        let mut ids = RecoveredTransactionIDs::default();
        for id in 0..FIRST_TRANSACTION_XID {
            ids.observe(id);
        }
        assert_eq!(ids.0, None);
        let after_wrap = following_xid(u32::MAX);
        for id in [u32::MAX, after_wrap, u32::MAX - 1, after_wrap] {
            ids.observe(id);
        }
        assert_eq!(ids.0, Some(after_wrap));
    }

    #[test]
    fn incomplete_creator_recovery_does_not_admit_a_database_or_hide_the_next_read() {
        let locks = RowLockManager::new();
        locks.start_prepared_transactions(None).unwrap();
        let failed = locks.recover_database_transactions(
            || Err(SQLError::Internal("unreadable tuple header".into())),
            || unreachable!(),
            || unreachable!(),
        );
        assert!(matches!(failed, Err(SQLError::Internal(_))));
        let mut snapshot = RecoveredTransactionIDs::default();
        let prior = following_xid(FIRST_TRANSACTION_XID);
        snapshot.observe(prior);
        locks
            .recover_database_transactions(|| Ok(snapshot), || Ok(Vec::new()), || unreachable!())
            .unwrap();
        locks
            .recover_database_transactions(|| unreachable!(), || unreachable!(), || unreachable!())
            .unwrap();
        assert_eq!(
            locks.allocate_transaction_xid().unwrap(),
            following_xid(prior)
        );
    }
}
