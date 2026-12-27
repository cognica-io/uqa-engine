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
    pub(super) keys: &'a mut IndexBuildKeys<'c>,
    nulls_not_distinct: Option<bool>,
}

impl IndexBuildKeys<'_> {
    pub(super) fn sort_keys(
        &mut self,
        nulls_not_distinct: Option<bool>,
    ) -> Result<Option<Vec<Value>>, SQLError> {
        let len = self.pushed.cast_unsigned();
        let mut sort = Comparison {
            keys: self,
            nulls_not_distinct,
        };
        match sort.order(0, len) {
            Ok(()) => Ok(None),
            Err(Stop::Duplicate(values)) => Ok(Some(values)),
            Err(Stop::Failure(error)) => Err(error),
        }
    }
}

impl Comparison<'_, '_> {
    pub(super) fn compare(&mut self, a: u64, b: u64) -> Result<Ordering, Stop> {
        debug_assert_ne!(a, b);
        let keys = &mut *self.keys;
        let control = keys.control.production_control();
        control.check().map_err(SQLError::from)?;
        keys.rows
            .with_pair(a, b, |(left_slot, left), (right_slot, right)| {
                let order = keys
                    .order
                    .compare_by(keys.name, keys.catalog, &control, |i| (&left[i], &right[i]))?;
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
