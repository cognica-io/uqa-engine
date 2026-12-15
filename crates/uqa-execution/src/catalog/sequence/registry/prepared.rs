//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Two-phase sequence edits retain the definition, bound privileges and
//! object identity together. Autonomous allocations have their own lifetime.

use super::{BoundSequenceSecurity, RelationIdentity, SQLError, SequenceCatalog, SequenceRecord};
use serde::{Deserialize, Serialize};
use uqa_core::catalog_sequence::BoundSequenceSecurity as Authority;
use uqa_sql::ast::RelationPersistence;

#[derive(Default, Serialize, Deserialize)]
pub struct PreparedSequences {
    removed: Vec<(RelationIdentity, [u8; 16])>,
    inserted: Vec<(RelationIdentity, SequenceRecord, Authority)>,
}

impl PreparedSequences {
    pub fn capture(before: &SequenceCatalog, after: &SequenceCatalog) -> Result<Self, SQLError> {
        let mut changes = Self::default();
        if before.shares_generation(after) {
            return Ok(changes);
        }
        for (key, record) in before.iter() {
            if record.persistence != RelationPersistence::Temporary
                && after.object_id(key) != Some(&record.object_id)
            {
                changes.removed.push((key.clone(), record.object_id));
            }
        }
        for (key, record) in after.iter() {
            if record.persistence == RelationPersistence::Temporary {
                continue;
            }
            let security = after
                .security
                .get(key)
                .ok_or_else(|| SQLError::Internal("sequence has no authority".into()))?;
            let mut replacement = *record;
            if let Some(previous) = before.get(key) {
                if Self::same_definition(previous, record) {
                    Self::copy_position(previous, &mut replacement);
                    if previous == &replacement && before.security.get(key) == Some(security) {
                        continue;
                    }
                }
            }
            changes
                .inserted
                .push((key.clone(), replacement, security.row()));
        }
        Ok(changes)
    }

    fn same_definition(a: &SequenceRecord, b: &SequenceRecord) -> bool {
        a.object_id == b.object_id && a.state.definition_generation == b.state.definition_generation
    }

    fn copy_position(from: &SequenceRecord, to: &mut SequenceRecord) {
        to.state.current = from.state.current;
        to.state.called = from.state.called;
        to.state.log_count = from.state.log_count;
    }

    pub fn is_empty(&self) -> bool {
        self.removed.is_empty() && self.inserted.is_empty()
    }

    pub fn apply(self, catalog: &mut SequenceCatalog) -> Result<(), SQLError> {
        let mut next = catalog.clone();
        for (name, id) in self.removed {
            if next.object_id(&name) != Some(&id) {
                return Err(crate::mutation::locking::concurrent_update_serialization_failure());
            }
            next.remove(&name)?;
        }
        for (name, mut record, security) in self.inserted {
            if let Some(live) = next.get(&name) {
                if live.object_id != record.object_id {
                    return Err(
                        crate::mutation::locking::concurrent_update_serialization_failure(),
                    );
                }
                if Self::same_definition(live, &record) {
                    Self::copy_position(live, &mut record);
                }
            }
            next.insert(name, record, BoundSequenceSecurity::from_row(security))?;
        }
        *catalog = next;
        Ok(())
    }
}
