//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Compare the retained heap and the publication snapshot by tuple identity. The same document can have a new row version even when the number of rows is unchanged.

use uqa_core::{memory::BudgetedVec, DocId, TupleLocation, Value};
use uqa_storage::{
    memory_capture::MemoryImageOwner, read_control::StorageReadControl, DocumentStore,
    StorageBackendResult,
};

// Use an immutable row image when the provider exposes one. Raw field writes can preserve
// the tuple header, but cannot reuse that image. Persistent heap versions carry their
// creator and physical address while the build holds the heap against a storage rewrite.
enum Version {
    Image(MemoryImageOwner),
    Heap { location: TupleLocation, xmin: u32 },
    Unknown,
}

impl Version {
    fn read(
        store: &dyn DocumentStore,
        id: DocId,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        if let Some(image) = store.image_document_owner(id, control)? {
            return Ok(Self::Image(image));
        }
        Ok(store
            .get_metadata(id)?
            .and_then(|metadata| {
                Some(Self::Heap {
                    location: metadata.tuple_location()?,
                    xmin: metadata.tuple_xmin()?,
                })
            })
            .unwrap_or(Self::Unknown))
    }

    fn unchanged(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Image(a), Self::Image(b)) => a.shares_image(b),
            (
                Self::Heap { location, xmin },
                Self::Heap {
                    location: current,
                    xmin: creator,
                },
            ) => location == current && xmin == creator,
            _ => false,
        }
    }
}

pub struct Versions(BudgetedVec<(DocId, Version)>);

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
            rows.push((id, Version::read(store, id, control)?))?;
        }
        rows.sort_unstable_by_key(|row| row.0);
        Ok(Self(rows))
    }

    fn same_row(&self, id: DocId, version: &Version) -> bool {
        self.0
            .binary_search_by_key(&id, |row| row.0)
            .is_ok_and(|i| self.0[i].1.unchanged(version))
    }

    /// Discard removed and replaced keys, retaining only rows whose versions are still current.
    pub fn reconcile(
        &self,
        latest: &Self,
        values: &mut [Vec<(DocId, Value)>],
        control: &StorageReadControl,
    ) -> StorageBackendResult<Changes> {
        let mut unchanged = BudgetedVec::new(control.memory());
        let mut changed = BudgetedVec::new(control.memory());
        for (id, version) in latest.0.iter() {
            let id = *id;
            control.check()?;
            if self.same_row(id, version) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use uqa_storage::document_store::{Document, MemoryDocumentStore, StoredDocument};
    use uqa_storage::DocumentMetadata;

    #[test]
    fn replacing_fields_with_the_same_header_invalidates_only_the_changed_projection() {
        let control = StorageReadControl::with_limit(1 << 16);
        let mut store = MemoryDocumentStore::default();
        let fields = |k| Document::from([("k".into(), Value::Int(k))]);
        for offset in 1..=2 {
            let metadata = DocumentMetadata::with_tuple_xmin(7)
                .with_tuple_location(TupleLocation::new(0, offset).unwrap());
            store
                .put_stored(
                    u64::from(offset),
                    StoredDocument::with_metadata(fields(i64::from(offset)), metadata),
                )
                .unwrap();
        }
        let old = Versions::read(&store, &[1, 2], &control).unwrap();
        let before = store.get_metadata(2).unwrap();
        store.put(2, fields(3)).unwrap();
        assert_eq!(store.get_metadata(2).unwrap(), before);
        let new = Versions::read(&store, &[1, 2], &control).unwrap();
        let mut entries = [vec![(1, Value::Int(1)), (2, Value::Int(2))]];
        let changes = old.reconcile(&new, &mut entries, &control).unwrap();
        assert!(changes.modified);
        assert_eq!(&changes.project[..], &[2]);
        assert_eq!(entries[0], [(1, Value::Int(1))]);
    }
}
