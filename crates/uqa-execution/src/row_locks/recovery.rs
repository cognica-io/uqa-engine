//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Recover the database allocator from visible tuple creators and detached owners.

use super::{
    transaction_locks::{following_xid, xid_distance, FIRST_TRANSACTION_XID},
    RowLockManager,
};
use std::sync::atomic::{AtomicU32, Ordering};
use uqa_sql::SQLError;

/// The transaction ID interval covering the snapshot, independent of scan order.
#[derive(Default, Clone, Copy)]
pub struct RecoveredTransactionIDs(Interval);

#[derive(Default, Clone, Copy)]
enum Interval {
    #[default]
    Empty,
    Ordered {
        oldest: u32,
        latest: u32,
    },
    Ambiguous,
}

impl RecoveredTransactionIDs {
    /// Signed distances order IDs only within an open half of the XID ring.
    /// Extending either endpoint must preserve that invariant. Once an input
    /// violates it, no later observation can make the set orderable again.
    pub fn observe(&mut self, xid: u32) {
        if xid < FIRST_TRANSACTION_XID {
            return;
        }
        match &mut self.0 {
            Interval::Empty => {
                self.0 = Interval::Ordered {
                    oldest: xid,
                    latest: xid,
                }
            }
            Interval::Ordered { oldest, latest } => {
                if xid_distance(xid, *oldest) < 0 {
                    *oldest = xid;
                } else if xid_distance(xid, *latest) > 0 {
                    *latest = xid;
                }
                if xid_distance(*latest, *oldest) < 0 {
                    self.0 = Interval::Ambiguous;
                }
            }
            Interval::Ambiguous => {}
        }
    }

    /// An absent cursor has no position on the ring. An existing cursor can
    /// only move forward. The resulting first free ID must strictly follow
    /// both endpoints, even when the successor skips reserved IDs at wrap.
    pub(super) fn advance_from(self, cursor: Option<u32>) -> Result<Option<u32>, String> {
        let ambiguous =
            || "cannot order recovered transaction IDs and the next transaction ID".to_owned();
        let (oldest, latest) = match self.0 {
            Interval::Empty => return Ok(None),
            Interval::Ambiguous => return Err(ambiguous()),
            Interval::Ordered { oldest, latest } => (oldest, latest),
        };
        if let Some(current) = cursor {
            match xid_distance(current, latest) {
                i32::MIN => return Err(ambiguous()),
                age if age > 0 => {
                    return (xid_distance(current, oldest) > 0)
                        .then_some(None)
                        .ok_or_else(ambiguous);
                }
                _ => {}
            }
        }
        let next = following_xid(latest);
        if xid_distance(next, oldest) <= 0
            || cursor.is_some_and(|current| xid_distance(next, current) <= 0)
        {
            return Err(ambiguous());
        }
        Ok(Some(next))
    }
}

/// A fresh allocator has no prior reservation. Zero is outside the normal
/// transaction ID range and distinguishes it from a cursor that wrapped.
#[derive(Default)]
pub(super) struct LocalTransactionIDs(AtomicU32);

impl LocalTransactionIDs {
    fn next(raw: u32) -> u32 {
        raw.max(FIRST_TRANSACTION_XID)
    }

    pub(super) fn cursor(&self) -> u32 {
        Self::next(self.0.load(Ordering::Relaxed))
    }

    pub(super) fn allocate(&self) -> u32 {
        let raw = uqa_core::atomic::try_update_u32(
            &self.0,
            Ordering::Relaxed,
            Ordering::Relaxed,
            |value| Some(following_xid(Self::next(value))),
        )
        .expect("a normal transaction ID always has a successor");
        Self::next(raw)
    }

    fn recover(&self, ids: RecoveredTransactionIDs) -> Result<(), String> {
        let mut raw = self.0.load(Ordering::Relaxed);
        while let Some(next) = ids.advance_from((raw != 0).then_some(raw))? {
            match self
                .0
                .compare_exchange_weak(raw, next, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => break,
                Err(changed) => raw = changed,
            }
        }
        Ok(())
    }
}

impl RowLockManager {
    pub(super) fn recover_tuple_creators(
        &self,
        read: impl FnOnce() -> Result<RecoveredTransactionIDs, SQLError>,
    ) -> Result<RecoveredTransactionIDs, SQLError> {
        #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
        if let Some(native) = self.coordinator()? {
            if native
                .tuple_creators_recovered()
                .map_err(SQLError::Internal)?
            {
                return Ok(RecoveredTransactionIDs::default());
            }
        }
        read()
    }

    pub(super) fn reserve_recovered_ids(
        &self,
        ids: RecoveredTransactionIDs,
    ) -> Result<(), SQLError> {
        #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
        if let Some(native) = self.coordinator()? {
            return native
                .reserve_recovered_xid(ids)
                .map_err(SQLError::Internal);
        }
        self.local_transaction_ids
            .recover(ids)
            .map_err(SQLError::Internal)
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
        assert_eq!(ids.advance_from(None).unwrap(), None);
        let after_wrap = following_xid(u32::MAX);
        for id in [u32::MAX, after_wrap, u32::MAX - 1, after_wrap] {
            ids.observe(id);
        }
        assert_eq!(
            ids.advance_from(None).unwrap(),
            Some(following_xid(after_wrap))
        );
    }

    fn recover(locks: &RowLockManager, creators: &[u32]) -> Result<(), SQLError> {
        locks.start_prepared_transactions(None)?;
        let mut snapshot = RecoveredTransactionIDs::default();
        for &xid in creators {
            snapshot.observe(xid);
        }
        locks.recover_database_transactions(|| Ok(snapshot), || Ok(Vec::new()), || unreachable!())
    }

    #[test]
    fn ambiguous_creators_do_not_seed_the_allocator() {
        let first = FIRST_TRANSACTION_XID;
        let opposite = first.wrapping_add(i32::MIN.cast_unsigned());
        let third = u32::MAX / 3;
        for creators in [
            vec![first, opposite],
            vec![opposite, first],
            vec![first, opposite - 1],
            vec![first, third, third * 2],
            vec![third * 2, third, first],
        ] {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("copy");
            for locks in [
                RowLockManager::new(),
                RowLockManager::for_database_file(&path),
            ] {
                let result = recover(&locks, &creators);
                assert!(
                    result.is_err(),
                    "{creators:?} admitted at {:?}",
                    locks.read_next_xid()
                );
                assert_eq!(locks.read_next_xid().unwrap(), first);
                recover(&locks, &[first]).unwrap();
                assert_eq!(
                    locks.allocate_transaction_xid().unwrap(),
                    following_xid(first)
                );
            }
        }
    }

    #[test]
    fn recovered_cursor_follows_high_creators_and_skips_reserved_ids() {
        let first = FIRST_TRANSACTION_XID;
        let high = first.wrapping_add(i32::MIN.cast_unsigned());
        for (creators, latest) in [
            (vec![high], high),
            (vec![high - 2, first], high - 2),
            (vec![u32::MAX], u32::MAX),
            (vec![first, u32::MAX - 1, u32::MAX], first),
            (vec![u32::MAX, first, u32::MAX - 1], first),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("copy");
            for locks in [
                RowLockManager::new(),
                RowLockManager::for_database_file(&path),
            ] {
                recover(&locks, &creators).unwrap();
                assert_eq!(
                    locks.allocate_transaction_xid().unwrap(),
                    following_xid(latest),
                    "{creators:?}"
                );
            }
        }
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
