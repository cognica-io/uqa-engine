//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use std::num::NonZeroU32;

use super::{StorageBackendResult, StorageReadControl, VersionError, VersionedKeyValueStore};
use crate::mvcc::{
    multixact::{allocated_id, MULTIXACT_IDENTIFIER_NAMESPACE, RESERVE_ID},
    MultiXactMembers, MultiXactStore,
};

impl MultiXactStore for VersionedKeyValueStore {
    fn create_multi_xact(
        &self,
        members: &MultiXactMembers,
        control: &StorageReadControl,
    ) -> StorageBackendResult<NonZeroU32> {
        control.check()?;
        let _admission = self.admit_autonomous_write()?;
        self.write_cancellation.check()?;
        let reservation =
            self.allocate_admitted_identifiers(MULTIXACT_IDENTIFIER_NAMESPACE, RESERVE_ID)?;
        let id = allocated_id(reservation).map_err(VersionError::into_storage_error)?;
        let layout = self.persistence.multi_xact_record_layout();
        let key = layout
            .key(id, control)
            .map_err(VersionError::into_storage_error)?;
        self.publish_tuple_metadata(&key, control, None, |row| {
            if row.is_some_and(|row| row.value.is_some()) {
                return Err(VersionError::InvalidEncoding(
                    "allocated MultiXact already exists",
                ));
            }
            Ok((
                id,
                Some(super::tuple_marks::TupleMetadataWrite::Put(
                    layout.encode(id, members, control)?,
                )),
            ))
        })
    }

    fn multi_xact_members(
        &self,
        id: NonZeroU32,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<MultiXactMembers>> {
        let layout = self.persistence.multi_xact_record_layout();
        let key = layout
            .key(id, control)
            .map_err(VersionError::into_storage_error)?;
        let mut members = None;
        self.persistence
            .snapshot(control)
            .and_then(|snapshot| {
                snapshot.visit_value(&key, control, &mut |row| {
                    members = row
                        .and_then(|row| row.value)
                        .map(|value| layout.decode(&key, value, control))
                        .transpose()?;
                    Ok(())
                })
            })
            .map_err(VersionError::into_storage_error)?;
        Ok(members)
    }
}
