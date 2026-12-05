//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Decode parameter privileges and their complete grant paths from an ordered catalog image.

use super::{continuation, invalid, metadata::Identities, Fields};
use crate::{
    catalog::security::parameters::{ParameterGrants, ParameterPermissions, PARAMETER_RIGHTS},
    SQLError,
};
use std::io::Read;
use uqa_core::{
    memory::{Budgeted, BudgetedVec, MemoryBudget, ProductionControl},
    CancellationToken,
};

pub(in super::super) fn parameter_grants(
    reader: &mut dyn Read,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> Result<ParameterGrants, SQLError> {
    continuation::read_registry(reader, memory, cancellation)
}

impl ParameterGrants {
    pub fn image_input(
        memory: &MemoryBudget,
        mutations: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<super::CatalogImageInput<Self>, SQLError> {
        continuation::registry::<Self>(memory, mutations, cancellation)
    }
}

impl continuation::CatalogEntries for ParameterGrants {
    type Scratch = Identities;
    const MAGIC: [u8; 8] = super::super::PARAMETER_GRANTS;
    fn create(memory: &MemoryBudget) -> (Self, Self::Scratch) {
        (Self::with_budget(memory), Identities::new(memory))
    }

    async fn read_entry(
        input: &mut Fields<'_>,
        registry: &mut Self,
        identities: &mut Self::Scratch,
    ) -> Result<(), SQLError> {
        let name = input.ordered_name(registry.last_durable_key()).await?;
        let oid = input.user_oid().await?;
        identities.oid(oid)?;
        let count = input.binary.count().await?;
        let mut entries = BudgetedVec::new(input.binary.memory);
        entries.reserve(count)?;
        for _ in 0..count {
            let entry = input.rights_entry(None).await?;
            if !PARAMETER_RIGHTS.admits_entry(&entry) {
                return Err(invalid("parameter ACL entry"));
            }
            entries.push(entry)?;
        }
        let (acl, reservation) = entries.into_parts();
        let row = ParameterPermissions { oid, acl };
        let control = ProductionControl::new(
            input.binary.memory,
            input.binary.cancellation,
            input.binary.cancellation,
        );
        row.validate_header(&name, &control)?;
        registry.insert_image_entry(name, Budgeted::new(row, reservation))
    }

    fn finish(self, mutations: &MemoryBudget) -> Self {
        self.into_mutation_budget(mutations)
    }
}
