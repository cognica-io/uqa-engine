//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Local admission and participants retain the exclusively owned physical database together.

use std::sync::Arc;

use parking_lot::Mutex;

use super::{
    super::liveness::LocalLeaseRegistry, SerializableLeases, SerializableParticipant,
    SerializableTransactionId,
};
use crate::{
    mvcc::{LocalSerializableLeases, VersionResult},
    read_control::StorageReadControl,
};

/// One admission gate for every adapter over an exclusively owned database. Live participants retain both this gate and the physical owner, preventing adapter churn from replacing their liveness registry. The provider separately persists the graph and allocation watermark.
#[derive(Default)]
pub struct LocalSerializableState {
    admission: Mutex<()>,
    leases: LocalSerializableLeases,
}

impl LocalLeaseRegistry for LocalSerializableState {
    fn leases(&self) -> &LocalSerializableLeases {
        &self.leases
    }
}

impl LocalSerializableState {
    /// Wait cancellably for shared admission and invoke the operation once. Lease release uses a separate registry lock, so the final participant may be dropped inside this operation without deadlocking. The borrowed owner remains retained throughout admission; native final-close work can run only afterward. The physical owner must enforce exclusive access by other processes.
    pub fn with_admission<O: Send + Sync + 'static, T>(
        self: &Arc<Self>,
        owner: &Arc<O>,
        control: &StorageReadControl,
        operation: impl FnOnce(&dyn SerializableLeases) -> VersionResult<T>,
    ) -> VersionResult<T> {
        let _admission = loop {
            control.cancellation().check()?;
            if let Some(held) = self.admission.try_lock() {
                break held;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        };
        control.cancellation().check()?;
        operation(&RetainedLeases { state: self, owner })
    }
}

struct RetainedLeases<'a, O> {
    state: &'a Arc<LocalSerializableState>,
    owner: &'a Arc<O>,
}

impl<O: Send + Sync + 'static> SerializableLeases for RetainedLeases<'_, O> {
    fn retain_shared(
        &self,
        id: SerializableTransactionId,
        control: &StorageReadControl,
    ) -> VersionResult<SerializableParticipant> {
        control.check()?;
        if let Some(lease) = self.state.leases.shared(id) {
            return Ok(lease);
        }
        self.retain(id, control)
    }

    fn retain(
        &self,
        id: SerializableTransactionId,
        control: &StorageReadControl,
    ) -> VersionResult<SerializableParticipant> {
        LocalSerializableLeases::retain_from(self.state, id, Arc::clone(self.owner), control)
    }

    fn is_alive(
        &self,
        id: SerializableTransactionId,
        control: &StorageReadControl,
    ) -> VersionResult<bool> {
        control.cancellation().check()?;
        Ok(self.state.leases.is_alive(id))
    }

    fn reclaim(&self) {
        self.state.leases.reclaim();
    }
}

#[cfg(test)]
mod tests;
