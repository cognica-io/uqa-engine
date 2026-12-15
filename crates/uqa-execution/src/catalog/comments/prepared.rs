//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Preserve description changes by catalog address across two-phase commit.

use super::{CommentAddress, CommentRegistry, RelationPersistence, SQLError};
use serde::{Deserialize, Serialize};

#[derive(Default, Serialize, Deserialize)]
pub struct PreparedComments(Vec<DescriptionChange>);

#[derive(Serialize, Deserialize)]
struct DescriptionChange {
    address: CommentAddress,
    previous: Option<String>,
    value: Option<String>,
}

impl PreparedComments {
    pub fn capture(before: &CommentRegistry, after: &CommentRegistry) -> Self {
        let mut edits = Vec::new();
        for (&address, original) in before.durable_iter() {
            let next = after.durable_get(&address);
            if next != Some(original) {
                edits.push(DescriptionChange {
                    address,
                    previous: Some(original.clone()),
                    value: next.cloned(),
                });
            }
        }
        for (&address, description) in after.durable_iter() {
            if before.durable_get(&address).is_none() {
                edits.push(DescriptionChange {
                    address,
                    previous: None,
                    value: Some(description.clone()),
                });
            }
        }
        Self(edits)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn apply(self, catalog: &mut CommentRegistry) -> Result<(), SQLError> {
        let mut next = catalog.clone();
        for edit in self.0 {
            if !edit.address.is_valid() || next.durable_get(&edit.address) != edit.previous.as_ref()
            {
                return Err(crate::mutation::locking::concurrent_update_serialization_failure());
            }
            next.apply_durable(edit.address, edit.value.as_deref())?;
        }
        *catalog = next;
        Ok(())
    }
}

impl CommentRegistry {
    pub(super) fn apply_durable(
        &mut self,
        address: CommentAddress,
        description: Option<&str>,
    ) -> Result<(), SQLError> {
        if let Some(value) = description {
            self.insert(address, value, RelationPersistence::Permanent)?;
        } else {
            self.remove(&address)?;
        }
        Ok(())
    }
}
