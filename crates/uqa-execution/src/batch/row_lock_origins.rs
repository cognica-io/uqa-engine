//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Row-lock lineage carried on composite physical rows.

use std::sync::Arc;
use uqa_core::{
    memory::{AllocationObserver, ObserveAllocations},
    ValueRetentionError,
};

use super::{PhysicalRow, RowLockName};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RowLockTuple {
    Document(uqa_core::DocId),
    Catalog(crate::row_locks::shared_objects::CatalogTupleKey),
}

/// Base-table identity carried on a composite physical row for `FOR UPDATE`.
///
/// Origins ride beside value fragments. Joins concatenate them; projections and schema remaps keep them. They are not SQL-visible columns and must not be rebuilt from named maps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowLockOrigin {
    /// Visible qualifier of the row source that currently owns the origin. Views, CTEs, and derived tables rebind it to their own alias.
    pub qualifier: RowLockName,
    /// Qualifier of the base scan that produced the origin. Rebinding at a derived-table boundary leaves it untouched, so a tuple recheck can pin each base scan inside a view or subquery to its own tuples.
    pub scan_qualifier: RowLockName,
    pub storage_name: RowLockName,
    pub doc_id: uqa_core::DocId,
}

impl RowLockOrigin {
    #[must_use]
    pub fn new(
        qualifier: impl Into<String>,
        storage_name: impl Into<String>,
        doc_id: uqa_core::DocId,
    ) -> Self {
        Self::from_shared(
            Arc::<str>::from(qualifier.into()),
            Arc::<str>::from(storage_name.into()),
            doc_id,
        )
    }

    /// Build an origin from source names shared by every row in one scan.
    #[must_use]
    pub fn from_shared(
        qualifier: impl Into<RowLockName>,
        storage_name: impl Into<RowLockName>,
        doc_id: uqa_core::DocId,
    ) -> Self {
        let qualifier = qualifier.into();
        let storage_name = storage_name.into();
        Self {
            scan_qualifier: qualifier.clone(),
            qualifier,
            storage_name,
            doc_id,
        }
    }
}

/// Internal lineage for every row-lockable tuple, including catalogs with composite primary keys.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RowLockTupleOrigin {
    pub(crate) qualifier: RowLockName,
    pub(crate) scan_qualifier: RowLockName,
    pub(crate) storage_name: RowLockName,
    pub(crate) tuple: RowLockTuple,
}

impl From<RowLockOrigin> for RowLockTupleOrigin {
    fn from(doc: RowLockOrigin) -> Self {
        Self {
            qualifier: doc.qualifier,
            scan_qualifier: doc.scan_qualifier,
            storage_name: doc.storage_name,
            tuple: RowLockTuple::Document(doc.doc_id),
        }
    }
}

impl RowLockTupleOrigin {
    pub(crate) fn catalog(
        qualifier: RowLockName,
        storage_name: RowLockName,
        key: crate::row_locks::shared_objects::CatalogTupleKey,
    ) -> Self {
        Self {
            scan_qualifier: qualifier.clone(),
            qualifier,
            storage_name,
            tuple: RowLockTuple::Catalog(key),
        }
    }
}

/// The public document view is materialized only when a caller requests it. Physical operators share the ordered tuple lineage directly.
#[derive(Debug)]
pub(super) struct RowLockOrigins {
    tuples: Vec<RowLockTupleOrigin>,
    documents: std::sync::OnceLock<Vec<RowLockOrigin>>,
}

impl ObserveAllocations for RowLockOrigins {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        observer.child(&self.tuples)?;
        if let Some(documents) = self.documents.get() {
            observer.child(documents)?;
        }
        Ok(())
    }
}

impl ObserveAllocations for RowLockOrigin {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        let Self {
            qualifier,
            scan_qualifier,
            storage_name,
            doc_id: _,
        } = self;
        observer.child(qualifier)?;
        observer.child(scan_qualifier)?;
        observer.child(storage_name)
    }
}

impl ObserveAllocations for RowLockTupleOrigin {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        let Self {
            qualifier,
            scan_qualifier,
            storage_name,
            tuple,
        } = self;
        observer.child(qualifier)?;
        observer.child(scan_qualifier)?;
        observer.child(storage_name)?;
        match tuple {
            RowLockTuple::Document(_) => Ok(()),
            RowLockTuple::Catalog(key) => observer.child(key),
        }
    }
}

impl RowLockOrigins {
    fn new(tuples: Vec<RowLockTupleOrigin>) -> Self {
        Self {
            tuples,
            documents: std::sync::OnceLock::new(),
        }
    }

    fn documents(&self) -> &[RowLockOrigin] {
        self.documents.get_or_init(|| {
            self.tuples
                .iter()
                .filter_map(|origin| {
                    let RowLockTuple::Document(doc_id) = origin.tuple else {
                        return None;
                    };
                    Some(RowLockOrigin {
                        qualifier: origin.qualifier.clone(),
                        scan_qualifier: origin.scan_qualifier.clone(),
                        storage_name: origin.storage_name.clone(),
                        doc_id,
                    })
                })
                .collect()
        })
    }
}

impl Clone for RowLockOrigins {
    fn clone(&self) -> Self {
        Self::new(self.tuples.clone())
    }
}

impl PartialEq for RowLockOrigins {
    fn eq(&self, other: &Self) -> bool {
        self.tuples == other.tuples
    }
}

pub(super) fn concat_lock_origins(
    left: Option<&Arc<RowLockOrigins>>,
    right: Option<&Arc<RowLockOrigins>>,
) -> Option<Arc<RowLockOrigins>> {
    match (left, right) {
        (None, None) => None,
        (Some(origins), None) | (None, Some(origins)) => Some(Arc::clone(origins)),
        (Some(left), Some(right)) => {
            let mut combined = Vec::with_capacity(left.tuples.len() + right.tuples.len());
            combined.extend_from_slice(&left.tuples);
            combined.extend_from_slice(&right.tuples);
            Some(Arc::new(RowLockOrigins::new(combined)))
        }
    }
}

impl PhysicalRow {
    pub(crate) fn has_catalog_lock_origin(&self) -> bool {
        self.tuple_origins()
            .iter()
            .any(|origin| matches!(origin.tuple, RowLockTuple::Catalog(_)))
    }

    #[must_use]
    pub fn with_lock_origin(self, origin: RowLockOrigin) -> Self {
        self.with_tuple_origins(std::iter::once(origin.into()))
    }

    #[must_use]
    pub fn with_lock_origins(self, origins: impl IntoIterator<Item = RowLockOrigin>) -> Self {
        self.with_tuple_origins(origins.into_iter().map(Into::into))
    }

    pub(crate) fn with_tuple_origins(
        mut self,
        origins: impl IntoIterator<Item = RowLockTupleOrigin>,
    ) -> Self {
        let tuples: Vec<_> = origins.into_iter().collect();
        if tuples.is_empty() {
            return self;
        }
        let added = Arc::new(RowLockOrigins::new(tuples));
        self.lock_origins = concat_lock_origins(self.lock_origins.as_ref(), Some(&added));
        self
    }

    pub(crate) fn tuple_origins(&self) -> &[RowLockTupleOrigin] {
        self.lock_origins
            .as_deref()
            .map_or(&[], |origins| &origins.tuples)
    }

    #[must_use]
    pub fn lock_origins(&self) -> &[RowLockOrigin] {
        self.lock_origins
            .as_deref()
            .map_or(&[], RowLockOrigins::documents)
    }

    /// Drop row-lock lineage at an execution boundary that cannot expose a lockable base-row identity, such as a set operation.
    #[must_use]
    pub fn without_lock_origins(mut self) -> Self {
        self.lock_origins = None;
        self
    }

    /// Remove all row-lock identities without reallocating the row payload.
    pub fn discard_lock_origins_mut(&mut self) {
        self.lock_origins = None;
    }

    /// Point every lock origin at the visible source qualifier. Views, CTEs, and subqueries keep inner storage names so `FOR UPDATE OF` that alias locks only those origins after a join.
    #[must_use]
    pub fn rebind_lock_origin_qualifiers(mut self, qualifier: impl Into<RowLockName>) -> Self {
        self.rebind_lock_origin_qualifiers_mut(qualifier);
        self
    }

    pub fn rebind_lock_origin_qualifiers_mut(&mut self, qualifier: impl Into<RowLockName>) {
        let qualifier = qualifier.into();
        let Some(origins) = self.lock_origins.as_mut() else {
            return;
        };
        let origins = Arc::make_mut(origins);
        origins.documents.take();
        for origin in &mut origins.tuples {
            origin.qualifier = qualifier.clone();
        }
    }
}
