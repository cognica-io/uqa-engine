//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Table-owned rows move by their declared native layouts without losing storage classes or index namespaces.

mod merge;

use super::{text, Family, NativeRecordOwner, NativeSnapshot, Result, SQLiteError};
use rusqlite::types::ValueRef;
use uqa_core::memory::BudgetedVec;
use uqa_storage::{mvcc::VersionError, KeyValueBatch};

impl NativeSnapshot {
    pub(in crate::catalog::native) fn check_table_identity(
        &self,
        name: &str,
        identity: [u8; 16],
        generation: [u8; 16],
    ) -> Result<()> {
        let owner = NativeRecordOwner::Object {
            identity,
            generation,
        };
        if self.contains_row(Family::RetiredHeaps, owner, &[])? {
            return Err(SQLiteError::StorageBackend(
                "cannot bind a retired native heap".into(),
            ));
        }
        self.visit_rows(
            Family::TableOwners,
            Some(NativeRecordOwner::Database(self.database)),
            &[],
            |row| {
                if row[0] != text(name) && row[1] == ValueRef::Blob(&identity) {
                    return Err(SQLiteError::StorageBackend(
                        "native table object identity already belongs to another name".into(),
                    ));
                }
                Ok(())
            },
        )
    }

    pub(in crate::catalog::native) fn put_table_binding(
        &self,
        batch: &mut dyn KeyValueBatch,
        name: &str,
        owner: NativeRecordOwner,
        catalog: bool,
    ) -> Result<()> {
        let NativeRecordOwner::Object {
            identity,
            generation,
        } = owner
        else {
            return Err(SQLiteError::StorageBackend(
                "native table requires an object owner".into(),
            ));
        };
        self.put_row(
            batch,
            Family::TableOwners,
            NativeRecordOwner::Database(self.database),
            &[
                text(name),
                ValueRef::Blob(&identity),
                ValueRef::Blob(&generation),
                ValueRef::Integer(i64::from(catalog)),
            ],
        )
    }

    pub(in crate::catalog::native) fn transfer_table_data(
        &self,
        batch: &mut dyn KeyValueBatch,
        from: NativeRecordOwner,
        to: NativeRecordOwner,
        name: &str,
    ) -> Result<()> {
        self.replace_table_data(batch, from, to, name, super::HeapContents::Preserve)
    }

    pub(super) fn replace_table_data(
        &self,
        batch: &mut dyn KeyValueBatch,
        from: NativeRecordOwner,
        to: NativeRecordOwner,
        name: &str,
        contents: super::HeapContents,
    ) -> Result<()> {
        let discard = contents == super::HeapContents::Discard;
        if discard {
            self.retire_heap(batch, from)?;
        }
        self.reset_occurrence_rows(batch, from)?;
        self.fence_vector_definitions(batch, from, None)?;
        if from != to {
            let (
                NativeRecordOwner::Object {
                    identity: from_id,
                    generation: from_generation,
                },
                NativeRecordOwner::Object {
                    identity: to_id,
                    generation: to_generation,
                },
            ) = (from, to)
            else {
                return Err(SQLiteError::StorageBackend(
                    "table data requires object owners".into(),
                ));
            };
            if from_id != to_id {
                uqa_storage::document_store::identifiers::inherit_document_ids(
                    batch,
                    (from_id, from_generation),
                    (to_id, to_generation),
                )?;
            }
            self.reset_occurrence_rows(batch, to)?;
            self.fence_vector_definitions(batch, to, None)?;
        }
        let mut maximum_document = 0;
        for family in Family::all() {
            let Some(column) = family
                .layout()
                .columns
                .iter()
                .position(|name| *name == "table_name")
            else {
                continue;
            };
            if discard && family.heap_payload() {
                continue;
            }
            self.visit_rows(family, Some(from), &[], |row| {
                if family == Family::Documents {
                    let id = row[1].as_i64().map_err(|_| {
                        SQLiteError::StorageBackend("invalid native document identity".into())
                    })?;
                    maximum_document =
                        maximum_document.max(crate::document_store::document_id_from_sqlite(id)?);
                }
                let mut updated = BudgetedVec::new(self.control.memory());
                updated.extend_from_slice(row).map_err(VersionError::from)?;
                updated[column] = text(name);
                self.put_row(batch, family, to, &updated)
            })?;
            // These are declarations, including the occurrence format fenced
            // above. Supersede that fence even when the old format was committed.
            if from != to {
                self.delete_prefix(batch, family, from, &[])?;
            }
        }
        if maximum_document != 0 {
            let NativeRecordOwner::Object {
                identity,
                generation,
            } = to
            else {
                return Err(SQLiteError::StorageBackend(
                    "table data requires an object owner".into(),
                ));
            };
            uqa_storage::document_store::identifiers::observe_document_id(
                batch,
                identity,
                generation,
                maximum_document,
            )?;
        }
        Ok(())
    }

    pub(in crate::catalog::native) fn clear_table_data(
        &self,
        batch: &mut dyn KeyValueBatch,
        owner: NativeRecordOwner,
        analyzers: bool,
    ) -> Result<()> {
        self.reset_occurrence_rows(batch, owner)?;
        self.fence_vector_definitions(batch, owner, None)?;
        for family in Family::all() {
            if family.layout().columns.contains(&"table_name")
                && (analyzers || family != Family::TableFieldAnalyzers)
            {
                self.delete_prefix(batch, family, owner, &[])?;
            }
        }
        Ok(())
    }
}
