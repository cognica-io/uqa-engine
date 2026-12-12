//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Compare the retained heap and the publication snapshot by tuple identity. The same document can have a new row version even when the number of rows is unchanged.

use uqa_core::{memory::BudgetedVec, DocId, TupleLocation, Value};
use uqa_storage::{read_control::StorageReadControl, DocumentStore, StorageBackendResult};

pub struct Versions(BudgetedVec<(DocId, Option<TupleLocation>)>);

impl Versions {
    pub fn read(
        store: &dyn DocumentStore,
        ids: &[DocId],
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        let mut rows = BudgetedVec::new(control.memory());
        rows.reserve(ids.len())?;
        for &id in ids {
            control.check()?;
            let tuple = store
                .get_metadata(id)?
                .and_then(uqa_storage::DocumentMetadata::tuple_location);
            rows.push((id, tuple))?;
        }
        rows.sort_unstable_by_key(|row| row.0);
        Ok(Self(rows))
    }

    fn same_row(&self, id: DocId, location: Option<TupleLocation>) -> bool {
        location.is_some()
            && self
                .0
                .binary_search_by_key(&id, |row| row.0)
                .is_ok_and(|i| self.0[i].1 == location)
    }

    /// Discard removed and replaced keys, retaining only rows that are still current. A provider without row locations cannot prove reuse.
    pub fn reconcile(
        &self,
        latest: &Self,
        values: &mut [Vec<(DocId, Value)>],
        control: &StorageReadControl,
    ) -> StorageBackendResult<Changes> {
        let mut unchanged = BudgetedVec::new(control.memory());
        let mut changed = BudgetedVec::new(control.memory());
        for &(id, location) in latest.0.iter() {
            control.check()?;
            if self.same_row(id, location) {
                unchanged.push(id)?;
            } else {
                changed.push(id)?;
            }
        }
        for field in values {
            field.retain(|(id, _)| unchanged.binary_search(id).is_ok());
        }
        Ok(Changes {
            modified: unchanged.len() != self.0.len() || !changed.is_empty(),
            project: changed,
        })
    }
}

pub struct Changes {
    pub modified: bool,
    pub project: BudgetedVec<DocId>,
}
