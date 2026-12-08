//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Capture role identities without loading unrelated relation or sequence definitions.

use super::persistence::RoleCatalogSnapshot;
use crate::catalog::snapshot_read::with_read_transaction;
use uqa_storage::{CatalogFacade, PersistentStorageSession, StorageBackendResult};

pub fn read_role_snapshot(
    current: RoleCatalogSnapshot,
    bound: Option<&dyn CatalogFacade>,
    independent: Option<&PersistentStorageSession>,
    preserve_private: bool,
) -> StorageBackendResult<RoleCatalogSnapshot> {
    let Some(independent) = independent else {
        return Ok(current);
    };
    with_read_transaction(independent, |catalog| {
        let snapshot = RoleCatalogSnapshot::read(catalog, &current.database)?;
        if preserve_private {
            snapshot.merge_private(bound, &current)
        } else {
            Ok(snapshot)
        }
    })
}
