//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Upgrade row versions in one pinned store. Each step reads one identity page or visits one row.

use super::{
    DocumentStore, RetainedDocumentFields, RetainedStoredDocument, StoredDocument, TupleLocation,
    TupleLocationCursor,
};
use crate::{read_control::StorageReadControl, StorageBackendError, StorageBackendResult};
use uqa_core::{memory::BudgetedVec, DocId};

const PAGE_SIZE: usize = 64;

enum Pass {
    Inspect {
        maximum: Option<TupleLocation>,
        missing: bool,
    },
    Assign(TupleLocationCursor),
    Complete(Option<TupleLocation>),
}

/// Restore candidates use admitted point and cursor reads. The initial open of an application-supplied serialized store also supports its original owned document interface.
#[derive(Clone, Copy)]
pub enum TupleMigrationRead {
    Controlled,
    Serialized,
}

impl TupleMigrationRead {
    fn row(
        self,
        store: &dyn DocumentStore,
        id: DocId,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<RetainedStoredDocument>> {
        match self {
            Self::Controlled => Ok(store
                .get_stored_many_controlled(&[id], control)?
                .pop()
                .flatten()),
            Self::Serialized => store
                .get_stored(id)?
                .map(|row| {
                    let (fields, metadata) = row.into_parts();
                    Ok(RetainedStoredDocument::with_metadata(
                        RetainedDocumentFields::new(fields.into(), control)?,
                        metadata,
                    ))
                })
                .transpose(),
        }
    }

    /// Visit a bounded page of version headers from the same view as its
    /// ordered identities. An absent page terminates this table.
    pub fn visit_creators(
        self,
        store: &dyn DocumentStore,
        after: Option<DocId>,
        control: &StorageReadControl,
        mut observe: impl FnMut(u32),
    ) -> StorageBackendResult<Option<DocId>> {
        control.check()?;
        let page = self.ids(store, after, control)?;
        for &id in page.iter() {
            if let Some(xmin) = store
                .get_metadata_controlled(id, control)?
                .and_then(super::DocumentMetadata::tuple_xmin)
            {
                observe(xmin);
            }
        }
        Ok(page.last().copied())
    }

    fn ids(
        self,
        store: &dyn DocumentStore,
        after: Option<DocId>,
        control: &StorageReadControl,
    ) -> StorageBackendResult<BudgetedVec<DocId>> {
        match self {
            Self::Controlled => super::read_document_ids(store, after, PAGE_SIZE, control),
            Self::Serialized => {
                let mut page = BudgetedVec::new(control.memory());
                page.extend_from_slice(&store.next_doc_ids(after, PAGE_SIZE)?)?;
                super::controlled_ids::validate_document_ids(page, after, PAGE_SIZE, control)
            }
        }
    }
}

pub struct TupleLocationMigration {
    read: TupleMigrationRead,
    generation: [u8; 16],
    pass: Pass,
    after: Option<DocId>,
    page: BudgetedVec<DocId>,
    index: usize,
}

impl TupleLocationMigration {
    pub fn new(
        generation: [u8; 16],
        read: TupleMigrationRead,
        control: &StorageReadControl,
    ) -> Self {
        Self {
            read,
            generation,
            pass: Pass::Inspect {
                maximum: None,
                missing: false,
            },
            after: None,
            page: BudgetedVec::new(control.memory()),
            index: 0,
        }
    }

    /// The greatest stored position once the pinned table has been upgraded.
    pub fn completed_maximum(&self) -> Option<TupleLocation> {
        match self.pass {
            Pass::Complete(maximum) => maximum,
            _ => None,
        }
    }

    /// Returns true once every missing address is staged. The outer transaction publishes the data and catalog marker together.
    pub fn advance(
        &mut self,
        store: &mut dyn DocumentStore,
        control: &StorageReadControl,
    ) -> StorageBackendResult<bool> {
        control.check()?;
        if matches!(self.pass, Pass::Complete(_)) {
            return Ok(true);
        }
        if let Some(&id) = self.page.get(self.index) {
            let absent = || {
                StorageBackendError::Other(format!(
                    "document {id} disappeared during tuple location migration"
                ))
            };
            let row = self.read.row(store, id, control)?.ok_or_else(absent)?;
            match &mut self.pass {
                Pass::Inspect { maximum, missing } => match row.metadata().tuple_location() {
                    Some(location) => *maximum = (*maximum).max(Some(location)),
                    None => *missing = true,
                },
                Pass::Assign(cursor) => {
                    if row.metadata().tuple_location().is_none() {
                        let (document, _memory) = row.into_budgeted(control)?.into_parts();
                        let (fields, metadata) = document.into_parts();
                        store.put_stored(
                            id,
                            StoredDocument::with_metadata(
                                fields,
                                cursor.restore_metadata(metadata)?,
                            ),
                        )?;
                    }
                }
                Pass::Complete(_) => unreachable!("completed migration does not visit rows"),
            }
            self.index += 1;
            self.after = Some(id);
            return Ok(false);
        }
        self.page = self.read.ids(store, self.after, control)?;
        self.index = 0;
        if self.page.is_empty() {
            self.after = None;
            self.pass = match self.pass {
                Pass::Inspect {
                    maximum,
                    missing: true,
                } => Pass::Assign(TupleLocationCursor::restored(self.generation, maximum)),
                Pass::Inspect {
                    maximum,
                    missing: false,
                }
                | Pass::Complete(maximum) => Pass::Complete(maximum),
                Pass::Assign(cursor) => Pass::Complete(cursor.last()),
            };
        }
        Ok(matches!(self.pass, Pass::Complete(_)))
    }
}
