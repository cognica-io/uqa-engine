//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The index comparison selects uniqueness errors before breaking ties by heap order.

use super::{IndexBuildKeys, SQLError, Value};
use std::cmp::Ordering;

pub(super) enum Stop {
    Failure(SQLError),
    Duplicate(Vec<Value>),
}

impl From<SQLError> for Stop {
    fn from(error: SQLError) -> Self {
        Self::Failure(error)
    }
}

pub(super) struct Comparison<'a, 'c> {
    pub(super) rows: super::rows::SortRows<'a>,
    name: &'c str,
    order: &'a super::IndexOrder,
    catalog: Option<&'c dyn super::SQLValueCatalog>,
    control: &'a super::StorageReadControl,
    nulls_not_distinct: Option<bool>,
}

impl IndexBuildKeys<'_> {
    pub(super) fn sort_keys(
        &mut self,
        nulls_not_distinct: Option<bool>,
        mut visit: Option<&mut dyn FnMut(usize) -> Result<(), SQLError>>,
    ) -> Result<Option<Vec<Value>>, SQLError> {
        let len = self.pushed.cast_unsigned();
        let mut sort = Comparison {
            rows: self.rows.sort_rows(
                &self.control,
                self.catalog.is_none() || self.order.uses_only_builtin_comparisons(),
            )?,
            name: self.name,
            order: &self.order,
            catalog: self.catalog,
            control: &self.control,
            nulls_not_distinct,
        };
        match sort.order(0, len) {
            Ok(()) => {
                if let Some(visit) = visit.as_mut() {
                    for index in 0..len {
                        self.control.cancellation().check()?;
                        visit(sort.rows.ordinal(index)?)?;
                    }
                }
                Ok(None)
            }
            Err(Stop::Duplicate(values)) => Ok(Some(values)),
            Err(Stop::Failure(error)) => Err(error),
        }
    }
}

impl Comparison<'_, '_> {
    pub(super) fn compare(&mut self, a: u64, b: u64) -> Result<Ordering, Stop> {
        debug_assert_ne!(a, b);
        // Only a pure comparison may own a cache. Releasing it is a one-way
        // transition that preserves the partition and both operand ordinals.
        match self.compare_pair(a, b) {
            Err(Stop::Failure(SQLError::Memory(uqa_core::memory::MemoryError::Limit {
                ..
            }))) if self.rows.release_cache(self.control)? => self.compare_pair(a, b),
            result => result,
        }
    }

    fn compare_pair(&mut self, a: u64, b: u64) -> Result<Ordering, Stop> {
        let control = self.control.production_control();
        control.check().map_err(SQLError::from)?;
        self.rows
            .with_pair(a, b, |(left_slot, left), (right_slot, right)| {
                let order = self
                    .order
                    .compare_by(self.name, self.catalog, &control, |i| (&left[i], &right[i]))?;
                if order.is_eq() {
                    if let Some(not_distinct) = self.nulls_not_distinct {
                        if not_distinct || !left.iter().any(|v| matches!(v, Value::Null)) {
                            return Err(Stop::Duplicate(left.to_vec()));
                        }
                    }
                    return Ok(left_slot.cmp(&right_slot));
                }
                Ok(order)
            })?
    }
}
