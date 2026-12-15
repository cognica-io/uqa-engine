//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Slot ownership and the time at which a sender last released it belong
//! to the live database. They never advance a consumer's position or enter a backup.

use super::{origins::OriginGuard, RowLockManager};
use crate::catalog::activity::{BackendActivitySource, BackendConnection};
use std::sync::Arc;
use uqa_core::{clock_timestamp_micros, LogSequenceNumber};
use uqa_sql::SQLError;
use uqa_storage::replication_log::{slots::Slot, ReplicationLog};

#[derive(Clone, Copy)]
pub(crate) struct Release {
    pub(super) creation: LogSequenceNumber,
    pub(super) baseline: i64,
    pub(crate) at: i64,
}

impl Release {
    pub(crate) fn matches(self, slot: Slot) -> bool {
        self.creation == slot.creation && self.baseline == slot.inactive_since
    }
}

struct Retirement {
    session: u64,
    release: Option<Release>,
    // Preserve both the local row and its cross-process claim if the
    // coordinator cannot commit the retirement during handle destruction.
    _owner: Arc<dyn BackendActivitySource>,
}

#[derive(Default)]
pub(super) struct SlotActivity {
    released: Vec<Release>,
    pending: Vec<Retirement>,
}

impl SlotActivity {
    fn finish(
        &mut self,
        manager: &RowLockManager,
        retired: &mut Retirement,
    ) -> Result<(), SQLError> {
        // Readers consult the owner first. Install the release time while its
        // claim still hides it, then free the claim before the backend number
        // can be reused. A retry of a failed delete must never replay this
        // timestamp over a later sender's retirement.
        if let Some(release) = retired.release {
            if let Some(shared) = manager.coordinator()? {
                shared
                    .record_slot_release(release)
                    .map_err(SQLError::Internal)?;
            } else {
                self.released.retain(|old| old.creation != release.creation);
                self.released.push(release);
            }
            retired.release = None;
        }
        manager.unregister_backend_session(retired.session)
    }
}

impl RowLockManager {
    /// A detached worker owns its registration until its last status and
    /// slot claim have been retired together.
    pub fn retire_worker(&self, session: u64, owner: Arc<dyn BackendActivitySource>) {
        let release = owner.activity(None, None).and_then(|row| {
            let BackendConnection::WALSender(sender) = row.status.connection else {
                return None;
            };
            sender.slot.map(|slot| Release {
                creation: slot.creation,
                baseline: slot.inactive_since,
                at: clock_timestamp_micros(),
            })
        });
        let mut retired = Retirement {
            session,
            release,
            _owner: owner,
        };
        let mut activity = self.slot_activity.lock();
        if activity.finish(self, &mut retired).is_err() {
            activity.pending.push(retired);
        }
    }

    pub(super) fn finish_retirements(&self) -> Result<(), SQLError> {
        let mut activity = self.slot_activity.lock();
        while let Some(mut retired) = activity.pending.pop() {
            if let Err(error) = activity.finish(self, &mut retired) {
                activity.pending.push(retired);
                return Err(error);
            }
        }
        Ok(())
    }
}

impl OriginGuard<'_> {
    /// Read after sampling owners. Acquisitions, slot DDL and advances are
    /// excluded by this guard. A concurrent release can only retire an owner
    /// already in the sample or supply the time for an unowned slot.
    pub(crate) fn slot_releases(&self, log: &ReplicationLog) -> Result<Vec<Release>, SQLError> {
        let current = |entry: &Release| log.output_slots().any(|slot| entry.matches(slot));
        if let Some(shared) = self.manager.coordinator()? {
            let mut releases = shared.slot_releases().map_err(SQLError::Internal)?;
            for stale in releases.iter().filter(|entry| !current(entry)) {
                shared
                    .forget_slot_release(*stale)
                    .map_err(SQLError::Internal)?;
            }
            releases.retain(current);
            Ok(releases)
        } else {
            let mut activity = self.manager.slot_activity.lock();
            activity.released.retain(current);
            Ok(activity.released.clone())
        }
    }
}
