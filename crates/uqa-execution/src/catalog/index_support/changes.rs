//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stage the family, class and members against a single retained catalog generation.

use super::{persistence, IndexSupport, StoredIndexSupport, SupportObject, TypeSupportContext};
use crate::catalog::type_support::TypeSupportPublication;
use std::num::NonZeroU32;
use uqa_sql::{catalog::access_methods::AccessMethodOID, SQLError};

pub(super) struct Changes<'a> {
    publication: &'a dyn TypeSupportPublication,
    pub(super) next: IndexSupport,
}

impl<'a> Changes<'a> {
    pub(super) fn new(publication: &'a dyn TypeSupportPublication) -> Self {
        Self {
            publication,
            next: publication.index_support(),
        }
    }

    pub(super) fn publish(self) {
        self.publication.publish_index_support(self.next);
    }

    pub(super) fn write(&mut self, row: StoredIndexSupport) -> Result<(), SQLError> {
        let oid = row.oid.get();
        self.next.insert(oid, row)?;
        if !row.temporary {
            if let Some(catalog) = self.publication.support_catalog() {
                persistence::write(catalog, oid, Some(row))?;
            }
        }
        Ok(())
    }

    pub(super) fn create(
        &mut self,
        context: &TypeSupportContext<'_>,
        method: AccessMethodOID,
        object: SupportObject,
        temporary: bool,
    ) -> Result<NonZeroU32, SQLError> {
        let (class, label) = match object {
            SupportObject::Member(member) => {
                (member.kind().catalog_class(), "operator family member")
            }
            _ => (
                object
                    .declaration()
                    .expect("named object")
                    .0
                    .catalog_class(),
                "index support declaration",
            ),
        };
        let id = crate::catalog::identity::reserve_new_catalog_oid(
            context.types.identities.locks,
            class,
            label,
            |candidate| Ok(self.next.get(&super::oid(candidate)?.get()).is_some()),
        )?;
        let oid = super::oid(id)?;
        self.write(StoredIndexSupport {
            oid,
            method,
            object,
            temporary,
        })?;
        Ok(oid)
    }

    pub(super) fn remove(&mut self, oid: u32) -> Result<(), SQLError> {
        let Some(row) = self.next.get(&oid).copied() else {
            return Ok(());
        };
        self.next.remove(&oid)?;
        if !row.temporary {
            if let Some(catalog) = self.publication.support_catalog() {
                persistence::write(catalog, oid, None)?;
            }
        }
        Ok(())
    }
}

pub(crate) fn remove(publication: &dyn TypeSupportPublication, oid: u32) -> Result<(), SQLError> {
    let mut edits = Changes::new(publication);
    edits.remove(oid)?;
    edits.publish();
    Ok(())
}
