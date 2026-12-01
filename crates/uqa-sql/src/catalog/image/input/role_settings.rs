//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Restore scoped role settings with their original role incarnations and ordered entries.

use super::{continuation, invalid, Fields};
use crate::{
    catalog::roles::settings::{RoleSettingKey, RoleSettingNames, RoleSettingValues, RoleSettings},
    SQLError,
};
use std::io::Read;
use uqa_core::{
    memory::{Budgeted, MemoryBudget},
    CancellationToken,
};

pub(in super::super) fn role_settings(
    reader: &mut dyn Read,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> Result<RoleSettings, SQLError> {
    continuation::read_registry(reader, memory, cancellation)
}

impl RoleSettings {
    pub fn image_input(
        memory: &MemoryBudget,
        mutations: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<super::CatalogImageInput<Self>, SQLError> {
        continuation::registry::<Self>(memory, mutations, cancellation)
    }
}

impl continuation::CatalogEntries for RoleSettings {
    type Scratch = ();
    const MAGIC: [u8; 8] = super::super::ROLE_SETTINGS;
    fn create(memory: &MemoryBudget) -> (Self, Self::Scratch) {
        (Self::with_budget(memory), ())
    }

    async fn read_entry(
        input: &mut Fields<'_>,
        registry: &mut Self,
        _scratch: &mut Self::Scratch,
    ) -> Result<(), SQLError> {
        let database = u32::from_le_bytes(input.binary.array().await?);
        let role = if input.flag().await? {
            Some(input.identity().await?)
        } else {
            None
        };
        let key = RoleSettingKey { database, role };
        key.validate_database()?;
        if registry
            .last_durable_key()
            .is_some_and(|previous| *previous >= key)
        {
            return Err(invalid("role setting key order"));
        }
        let count = input.binary.count().await?;
        if count == 0 {
            return Err(invalid("empty role settings"));
        }
        let values = input.image_values::<(String, String)>(count).await?;
        let mut names = RoleSettingNames::new(input.binary.memory);
        for (name, _) in values.iter() {
            input.binary.checkpoint().await?;
            names.insert(name)?;
        }
        drop(names);
        let (values, memory) = values.into_parts();
        registry.insert_image_entry(
            Budgeted::new(key, input.binary.memory.empty_reservation()),
            Budgeted::new(RoleSettingValues(values), memory),
        )
    }

    fn finish(self, mutations: &MemoryBudget) -> Self {
        self.into_mutation_budget(mutations)
    }
}
