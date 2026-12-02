//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{continuation, invalid, Fields};
use crate::{
    catalog::{
        dependencies::ObjectAddress,
        security_labels::{SecurityLabel, SecurityLabelKey, SecurityLabels},
    },
    SQLError,
};
use std::{cmp::Ordering, io::Read};
use uqa_core::{
    memory::{Budgeted, MemoryBudget},
    CancellationToken,
};

pub(in super::super) fn security_labels(
    reader: &mut dyn Read,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> Result<SecurityLabels, SQLError> {
    continuation::read_registry(reader, memory, cancellation)
}

impl SecurityLabels {
    pub fn image_input(
        memory: &MemoryBudget,
        mutations: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<super::CatalogImageInput<Self>, SQLError> {
        continuation::registry::<Self>(memory, mutations, cancellation)
    }
}

impl continuation::CatalogEntries for SecurityLabels {
    type Scratch = ();
    const MAGIC: [u8; 8] = super::super::SECURITY_LABELS;

    fn create(memory: &MemoryBudget) -> (Self, Self::Scratch) {
        (Self::with_budget(memory), ())
    }

    async fn read_entry(
        input: &mut Fields<'_>,
        result: &mut Self,
        (): &mut Self::Scratch,
    ) -> Result<(), SQLError> {
        let object = ObjectAddress {
            class_id: u32::from_le_bytes(input.binary.array().await?),
            object_id: u32::from_le_bytes(input.binary.array().await?),
            sub_id: i32::from_le_bytes(input.binary.array().await?),
        };
        let (provider, key_memory) = input.text_without_nul().await?.into_parts();
        let key = SecurityLabelKey { object, provider };
        if !key.valid_address() {
            return Err(invalid("security label address or provider"));
        }
        if let Some(previous) = result.last_durable_key() {
            let mut order = previous.object.cmp(&key.object);
            if order == Ordering::Equal {
                order = input
                    .compare_text(&previous.provider, &key.provider)
                    .await?;
            }
            if order != Ordering::Less {
                return Err(invalid("security label key order"));
            }
        }
        let (text, memory) = input.text_without_nul().await?.into_parts();
        result.insert_image_entry(
            Budgeted::new(key, key_memory),
            Budgeted::new(
                SecurityLabel {
                    text,
                    temporary: false,
                },
                memory,
            ),
        )
    }

    fn finish(self, mutations: &MemoryBudget) -> Self {
        self.into_mutation_budget(mutations)
    }
}
