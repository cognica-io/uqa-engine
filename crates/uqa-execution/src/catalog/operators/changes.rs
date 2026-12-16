//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Publish the operator and each reciprocal edit in one catalog transaction.

use super::{persistence, type_support::TypeSupportPublication, OperatorLinks, StoredOperator};
use std::num::NonZeroU32;
use uqa_sql::{catalog::operators::declared::Operators, SQLError};

pub(super) struct OperatorChanges<'a> {
    pub(super) publication: &'a dyn TypeSupportPublication,
    pub(super) next: Operators,
}

impl<'a> OperatorChanges<'a> {
    pub(super) fn new(publication: &'a dyn TypeSupportPublication) -> Self {
        Self {
            publication,
            next: publication.operators(),
        }
    }

    pub(super) fn publish(self) {
        self.publication.publish_operators(self.next);
    }

    pub(super) fn write(&mut self, row: StoredOperator) -> Result<(), SQLError> {
        let oid = row.oid.get();
        row.validate(oid)?;
        self.next.insert(oid, row)?;
        if !row.temporary {
            if let Some(catalog) = self.publication.support_catalog() {
                persistence::write(catalog, oid, Some(row))?;
            }
        }
        Ok(())
    }

    fn unlink(
        &mut self,
        other: Option<NonZeroU32>,
        oid: NonZeroU32,
        link: Link,
    ) -> Result<(), SQLError> {
        let Some(mut peer) = other.and_then(|id| self.next.get(&id.get())).copied() else {
            return Ok(());
        };
        let target = link.value(&mut peer.links);
        if *target == Some(oid) {
            *target = None;
            self.write(peer)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(super) enum Link {
    Commutator,
    Negator,
}

impl Link {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Commutator => "commutator",
            Self::Negator => "negator",
        }
    }
    pub(super) fn value(self, links: &mut OperatorLinks) -> &mut Option<NonZeroU32> {
        match self {
            Self::Commutator => &mut links.commutator,
            Self::Negator => &mut links.negator,
        }
    }
}

pub(crate) fn remove(publication: &dyn TypeSupportPublication, oid: u32) -> Result<(), SQLError> {
    let mut change = OperatorChanges::new(publication);
    let Some(row) = change.next.get(&oid).copied() else {
        return Ok(());
    };
    change.next.remove(&oid)?;
    change.unlink(row.links.commutator, row.oid, Link::Commutator)?;
    change.unlink(row.links.negator, row.oid, Link::Negator)?;
    if !row.temporary {
        if let Some(catalog) = publication.support_catalog() {
            persistence::write(catalog, oid, None)?;
        }
    }
    change.publish();
    Ok(())
}
