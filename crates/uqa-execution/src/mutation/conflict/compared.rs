//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Keys accepted earlier in one INSERT keep captured typed operands and use their selected comparator.

use crate::{catalog::index::ordered::IndexEquality, mutation::constraints::ConstraintContext};
use std::{collections::BTreeMap, ops::Bound::Included};
use uqa_core::{memory::MemoryBudget, Value};
use uqa_sql::{catalog::index::EnforcedKey, SQLError};
use uqa_storage::{btree_index::retained::ComparisonIndex, read_control::StorageReadControl};

#[derive(Default)]
pub(super) struct ComparedKeys {
    entries: BTreeMap<[u8; 16], ComparisonIndex>,
}

fn identity(key: &EnforcedKey) -> Result<[u8; 16], SQLError> {
    key.index_catalog
        .as_ref()
        .map(|index| index.identity.object_id)
        .ok_or_else(|| SQLError::Internal("missing comparison index identity".into()))
}

fn control(context: ConstraintContext<'_>) -> Result<StorageReadControl, SQLError> {
    Ok(StorageReadControl::new(
        &MemoryBudget::new(context.memory.work_mem_bytes()?),
        context.cancellation,
    ))
}

impl ComparedKeys {
    pub(super) fn contains(
        &self,
        context: ConstraintContext<'_>,
        key: &EnforcedKey,
        values: &[Value],
    ) -> Result<bool, SQLError> {
        let Some(index) = self.entries.get(&identity(key)?) else {
            return Ok(false);
        };
        let control = control(context)?;
        let equality = IndexEquality::for_key(key, context.values, control.production_control())?;
        let probe = Value::Row(values.to_vec().into());
        let rows = equality
            .tree(&control)?
            .scan(index, (Included(&probe), Included(&probe)))?;
        Ok(rows.remaining() != 0)
    }

    pub(super) fn capture(
        &mut self,
        context: ConstraintContext<'_>,
        key: &EnforcedKey,
        values: Vec<Value>,
    ) -> Result<(), SQLError> {
        let control = control(context)?;
        let index = self
            .entries
            .entry(identity(key)?)
            .or_insert_with(|| ComparisonIndex::new(control.memory().limit()));
        let equality = IndexEquality::for_key(key, context.values, control.production_control())?;
        let position =
            u64::try_from(index.len()).map_err(|error| SQLError::Internal(error.to_string()))?;
        equality
            .tree(&control)?
            .insert(index, position, &Value::Row(values.into()))
    }
}
