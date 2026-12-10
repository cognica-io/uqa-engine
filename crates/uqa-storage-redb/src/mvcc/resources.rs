//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The exclusive physical database owner outlives every resource lease.

use uqa_storage::{
    mvcc::{
        ResourceLease, ResourceLeaseId, ResourceLeaseProvider, ResourceLeaseRequest, VersionError,
        VersionResult,
    },
    read_control::StorageReadControl,
};

use super::RedbRecordStore;

impl ResourceLeaseProvider for RedbRecordStore {
    fn try_acquire_resource(
        &self,
        id: ResourceLeaseId,
        request: ResourceLeaseRequest,
        control: &StorageReadControl,
    ) -> VersionResult<Option<ResourceLease>> {
        control.check()?;
        if id.database() != self.history.identity {
            return Err(VersionError::WrongDatabase);
        }
        let (_read, _metadata) = self.history.begin_read()?;
        self.receipts
            .with_admission(&self.history.database, control, |leases| {
                uqa_storage::mvcc::retain_local_resource(leases, id, request, control)
            })
    }
}
