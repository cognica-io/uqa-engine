//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Restore foreign user mappings from their ordered server and role identities.

use super::{continuation, invalid, metadata::Identities, Fields};
use crate::{
    catalog::{
        foreign_server::ForeignServerReference,
        foreign_user_mapping::{UserMapping, UserMappingKey, UserMappings},
    },
    SQLError,
};
use std::io::Read;
use uqa_core::{
    memory::{Budgeted, MemoryBudget},
    CancellationToken,
};

pub(in super::super) fn user_mappings(
    reader: &mut dyn Read,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> Result<UserMappings, SQLError> {
    continuation::read_registry(reader, memory, cancellation)
}

impl UserMappings {
    pub fn image_input(
        memory: &MemoryBudget,
        mutations: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<super::CatalogImageInput<Self>, SQLError> {
        continuation::registry::<Self>(memory, mutations, cancellation)
    }
}

impl continuation::CatalogEntries for UserMappings {
    type Scratch = Identities;
    const MAGIC: [u8; 8] = super::super::USER_MAPPINGS;

    fn create(memory: &MemoryBudget) -> (Self, Self::Scratch) {
        (Self::with_budget(memory), Identities::new(memory))
    }

    async fn read_entry(
        input: &mut Fields<'_>,
        registry: &mut Self,
        identities: &mut Self::Scratch,
    ) -> Result<(), SQLError> {
        let server = ForeignServerReference {
            oid: input.user_oid().await?,
            object_id: input.object_id().await?,
        };
        let role = if input.flag().await? {
            Some(input.identity().await?)
        } else {
            None
        };
        let key = UserMappingKey { server, role };
        if registry
            .last_durable_key()
            .is_some_and(|prior| *prior >= key)
        {
            return Err(invalid("user mapping key order"));
        }
        let oid = input.user_oid().await?;
        identities.oid(oid)?;
        let object_id = input.object_id().await?;
        identities.object(object_id)?;
        let revision = u64::from_le_bytes(input.binary.array().await?);
        if revision == 0 {
            return Err(invalid("user mapping revision"));
        }
        let count = input.binary.count().await?;
        let (options, memory) = input
            .named_options(
                count,
                "foreign user mapping option",
                "duplicate foreign option",
                |value| !value.contains('\0'),
            )
            .await?
            .into_parts();
        let row = UserMapping {
            oid,
            object_id,
            revision,
            options,
        };
        registry.insert_image_entry(
            Budgeted::new(key, input.binary.memory.empty_reservation()),
            Budgeted::new(row, memory),
        )
    }

    fn finish(self, mutations: &MemoryBudget) -> Self {
        self.into_mutation_budget(mutations)
    }
}
