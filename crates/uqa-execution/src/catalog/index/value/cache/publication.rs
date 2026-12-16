//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Prepare every field before publishing a row's cached keys.

use super::{ValueIndexCache, ValueIndexes};
use std::collections::BTreeMap;
use uqa_core::{DocId, Value};
use uqa_sql::SQLError;
use uqa_storage::{read_control::StorageReadControl, ValueIndexKey};

pub(super) enum PreparedChange<'a> {
    Resident {
        id: DocId,
        value: Option<&'a Value>,
        bytes: usize,
    },
    Replacement(Box<ValueIndexCache>),
}

impl ValueIndexCache {
    pub(super) fn apply_prepared(
        &mut self,
        change: PreparedChange<'_>,
        order: Option<super::Replacement>,
    ) {
        let comparison = self.comparison.changed(order);
        match change {
            PreparedChange::Resident { id, value, bytes } => {
                self.policy.remove(id, &Value::Null);
                if let Some(value) = value {
                    self.policy.insert(id, value);
                }
                self.resident_bytes = bytes;
            }
            PreparedChange::Replacement(replacement) => *self = *replacement,
        }
        self.comparison = comparison;
    }
}

/// A failed field read, migration or replacement leaves every cache unchanged. Stored old keys remain authoritative even if the defining expression has since changed.
pub fn apply_cached_values(
    indexes: &mut ValueIndexes,
    id: DocId,
    new: Option<&BTreeMap<ValueIndexKey, Value>>,
    control: &StorageReadControl,
) -> Result<(), SQLError> {
    PreparedValueChange::new(id, new).publish(indexes, control)
}

/// The row identity and its evaluated values travel with their prepared paths.
/// A read of an index guard only captures roots. Preparing the paths may invoke
/// user code. Publication never invokes a comparator.
pub struct PreparedValueChange<'a> {
    id: DocId,
    values: Option<&'a BTreeMap<ValueIndexKey, Value>>,
    pub(crate) orders: BTreeMap<ValueIndexKey, super::Replacement>,
}

impl<'a> PreparedValueChange<'a> {
    pub fn new(id: DocId, values: Option<&'a BTreeMap<ValueIndexKey, Value>>) -> Self {
        Self {
            id,
            values,
            orders: BTreeMap::new(),
        }
    }

    pub fn publish(
        mut self,
        indexes: &mut ValueIndexes,
        control: &StorageReadControl,
    ) -> Result<(), SQLError> {
        let id = self.id;
        let new = self.values;
        let prepared = indexes
            .iter()
            .map(|(field, index)| {
                let value = new.map(|values| values.get(field).unwrap_or(&Value::Null));
                Ok((field.clone(), index.prepare_replace(id, value, control)?))
            })
            .collect::<Result<Vec<_>, SQLError>>()?;
        for (field, change) in prepared {
            indexes
                .get_mut(&field)
                .expect("prepared cache remains selected")
                .apply_prepared(change, self.orders.remove(&field));
        }
        Ok(())
    }
}
