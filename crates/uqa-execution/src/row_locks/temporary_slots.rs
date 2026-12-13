//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A temporary slot belongs to its backend, including across ordinary
//! transaction rollback. A statement error or backend exit retires the set.

use super::{origins::OriginGuard, RowLockManager};
use uqa_sql::SQLError;
use uqa_storage::replication_log::slots::Slot;

impl RowLockManager {
    pub(crate) fn temporary_slots(&self) -> Result<Vec<(i32, Slot)>, SQLError> {
        if let Some(shared) = self.coordinator()? {
            return shared.temporary_slots().map_err(SQLError::Internal);
        }
        Ok(self
            .state
            .lock()
            .backends
            .values()
            .flat_map(|backend| backend.slots.iter().map(|&slot| (backend.pid, slot)))
            .collect())
    }

    fn publish_temporary_slots(&self, session: u64, slots: Vec<Slot>) -> Result<(), SQLError> {
        if let Some(shared) = self.coordinator()? {
            shared
                .set_temporary_slots(session, &slots)
                .map_err(SQLError::Internal)?;
        }
        self.state
            .lock()
            .backends
            .get_mut(&session)
            .ok_or_else(|| {
                SQLError::Internal("temporary slot owner is no longer registered".into())
            })?
            .slots = slots;
        Ok(())
    }

    pub fn retire_error_slots(&self, session: u64) -> Result<(), SQLError> {
        if self
            .state
            .lock()
            .backends
            .get(&session)
            .is_some_and(|backend| !backend.slots.is_empty())
        {
            self.publish_temporary_slots(session, Vec::new())?;
        }
        Ok(())
    }
}

impl OriginGuard<'_> {
    pub(crate) fn temporary_slots(&self) -> Result<Vec<(i32, Slot)>, SQLError> {
        self.manager.temporary_slots()
    }

    pub(crate) fn set_temporary_slots(&self, slots: Vec<Slot>) -> Result<(), SQLError> {
        self.manager.publish_temporary_slots(self.session, slots)
    }

    pub(crate) fn backend_pid(&self) -> Result<i32, SQLError> {
        self.manager
            .state
            .lock()
            .backends
            .get(&self.session)
            .map(|backend| backend.pid)
            .ok_or_else(|| SQLError::Internal("replication backend is no longer registered".into()))
    }
}
