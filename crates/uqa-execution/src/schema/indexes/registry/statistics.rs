//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Keep only the changes of index incarnation. A rename, a new definition of the
//! same object, or a transition between build states preserves its statistics.

use crate::catalog::index::index_definition;
use crate::cumulative::relations::{HeapChange, RelationWrites};
use std::collections::BTreeSet;
use uqa_core::catalog_identity::CatalogObjectIdentity;
use uqa_storage::{CatalogIndexRow, StorageBackendError, StorageBackendResult};

pub trait IndexStatisticsPublication {
    fn publish_index_changes(&self, writes: RelationWrites);
}

#[derive(Default)]
pub(crate) struct IndexLifetimes {
    before: BTreeSet<(u32, [u8; 16])>,
    after: BTreeSet<(u32, [u8; 16])>,
}

fn address(identity: CatalogObjectIdentity) -> StorageBackendResult<(u32, [u8; 16])> {
    let oid = u32::try_from(identity.oid)
        .map_err(|_| StorageBackendError::Other("index OID outside the catalog range".into()))?;
    Ok((oid, identity.object_id))
}

impl IndexLifetimes {
    pub(crate) fn removed(&mut self, identity: CatalogObjectIdentity) -> StorageBackendResult<()> {
        self.before.insert(address(identity)?);
        Ok(())
    }

    pub(crate) fn previous(&mut self, row: &CatalogIndexRow) -> StorageBackendResult<()> {
        if let Some(owner) = index_definition(row)?.catalog {
            self.removed(owner.identity)?;
        }
        Ok(())
    }

    pub(super) fn selected(&mut self, identity: CatalogObjectIdentity) -> StorageBackendResult<()> {
        self.after.insert(address(identity)?);
        Ok(())
    }

    pub(crate) fn publish(self, target: &dyn IndexStatisticsPublication) {
        if self.before == self.after {
            return;
        }
        let mut writes = RelationWrites::default();
        for &(oid, id) in self.before.difference(&self.after) {
            writes.record(oid, id, HeapChange::Drop);
        }
        for &(oid, id) in self.after.difference(&self.before) {
            writes.record(oid, id, HeapChange::Create);
        }
        target.publish_index_changes(writes);
    }
}
