//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Incremental build over a private comparison tree. Equal keys retain heap input order.

use super::{Duplicates, IndexColumnOrder, IndexKeyMetadata, SQLError, Value};
use crate::catalog::index::ordered::{IndexOrder, OrderedIndex};
use uqa_core::memory::Budgeted;
use uqa_sql::expr::SQLValueCatalog;
use uqa_storage::{btree_index::retained::ComparisonIndex, read_control::StorageReadControl};

pub(super) struct Tree<'a> {
    name: &'a str,
    order: IndexOrder,
    catalog: Option<&'a dyn SQLValueCatalog>,
    control: StorageReadControl,
    index: ComparisonIndex,
}

impl<'a> Tree<'a> {
    pub(super) fn new<'m>(
        name: &'a str,
        order: &[IndexColumnOrder],
        metadata: impl Iterator<Item = IndexKeyMetadata<'m>>,
        catalog: Option<&'a dyn SQLValueCatalog>,
        control: StorageReadControl,
    ) -> Result<Self, SQLError> {
        Ok(Self {
            name,
            order: IndexOrder::select(order, metadata, catalog, &control.production_control())?,
            catalog,
            index: ComparisonIndex::new(control.memory().limit()),
            control,
        })
    }

    fn driver(&self) -> OrderedIndex<'_> {
        OrderedIndex {
            order: &self.order,
            name: self.name,
            catalog: self.catalog,
            control: &self.control,
        }
    }

    pub(super) fn push(&mut self, position: i64, values: Vec<Value>) -> Result<(), SQLError> {
        let id = u64::try_from(position).map_err(|error| SQLError::Internal(error.to_string()))?;
        OrderedIndex {
            order: &self.order,
            name: self.name,
            catalog: self.catalog,
            control: &self.control,
        }
        .insert(&mut self.index, id, &Value::Row(values.into()))
    }

    pub(super) fn visit(
        &self,
        mut visit: impl FnMut(usize) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        use std::ops::Bound::Unbounded;
        for id in self.driver().scan(&self.index, (Unbounded, Unbounded))? {
            let id = id.map_err(storage)?;
            visit(usize::try_from(id).map_err(|error| SQLError::Internal(error.to_string()))?)?;
        }
        Ok(())
    }

    pub(super) fn first_duplicate(
        &self,
        mut duplicates: Duplicates,
    ) -> Result<Option<Vec<Value>>, SQLError> {
        use std::ops::Bound::Unbounded;
        let mut rows = self.driver().scan(&self.index, (Unbounded, Unbounded))?;
        let mut previous: Option<Budgeted<Value>> = None;
        while let Some(id) = rows.next() {
            let id = id.map_err(storage)?;
            let current = rows
                .value(id)
                .map_err(storage)?
                .ok_or_else(|| SQLError::Internal("missing ordered build key".into()))?;
            if let Some(previous) = &previous {
                let (Value::Row(left), Value::Row(right)) = (&**previous, &*current) else {
                    return Err(SQLError::Internal("invalid ordered build tuple".into()));
                };
                let left = left.values();
                let right = right.values();
                let ordering = self.order.compare_by(
                    self.name,
                    self.catalog,
                    &self.control.production_control(),
                    |i| (&left[i], &right[i]),
                )?;
                let position =
                    i64::try_from(id).map_err(|error| SQLError::Internal(error.to_string()))?;
                duplicates.observe(ordering, position, left, right);
            }
            previous = Some(current);
        }
        Ok(duplicates.finish())
    }
}

fn storage(error: uqa_storage::StorageBackendError) -> SQLError {
    crate::storage_errors::storage_error("scan ordered build keys", &error)
}
