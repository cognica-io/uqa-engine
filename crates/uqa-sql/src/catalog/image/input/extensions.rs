//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Read an installed extension as a bounded native catalog entry.

use super::{continuation, expressions::payload, invalid, metadata::Identities, Fields};
use crate::{
    catalog::{
        dependencies::ObjectAddress,
        extensions::{
            ExtensionConfiguration, ExtensionPrivileges, InitialPrivileges, InstalledExtensions,
            StoredExtension,
        },
    },
    SQLError,
};
use std::num::NonZeroU32;
use uqa_core::{
    memory::{Budgeted, BudgetedVec, MemoryBudget},
    CancellationToken,
};

impl InstalledExtensions {
    pub fn image_input(
        memory: &MemoryBudget,
        mutations: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<super::CatalogImageInput<Self>, SQLError> {
        continuation::registry(memory, mutations, cancellation)
    }
}

async fn oid(input: &mut Fields<'_>) -> Result<NonZeroU32, SQLError> {
    NonZeroU32::new(input.catalog_oid().await?).ok_or_else(|| invalid("extension object identity"))
}

impl continuation::CatalogEntries for InstalledExtensions {
    type Scratch = Identities;
    const MAGIC: [u8; 8] = super::super::EXTENSIONS;

    fn create(memory: &MemoryBudget) -> (Self, Self::Scratch) {
        (Self::with_budget(memory), Identities::new(memory))
    }

    async fn read_entry(
        input: &mut Fields<'_>,
        registry: &mut Self,
        claims: &mut Self::Scratch,
    ) -> Result<(), SQLError> {
        let name = input.ordered_name(registry.last_durable_key()).await?;
        if !StoredExtension::valid_name(&name) {
            return Err(invalid("extension name"));
        }
        let identity = oid(input).await?;
        claims.oid(identity.get())?;
        let owner = input.identity().await?;
        let namespace = oid(input).await?;
        let relocatable = input.flag().await?;
        let mut memory = input.binary.memory.empty_reservation();
        let version = payload(input.text_without_nul().await?, &mut memory);
        let package = payload(input.text_without_nul().await?, &mut memory);
        let contract = payload(input.text_without_nul().await?, &mut memory);
        let prerequisite_count = input.binary.count().await?;
        let member_count = input.binary.count().await?;
        let config_count = input.binary.count().await?;
        let mut prerequisites = BudgetedVec::new(input.binary.memory);
        prerequisites.reserve(prerequisite_count)?;
        for _ in 0..prerequisite_count {
            prerequisites.push(oid(input).await?)?;
        }
        let mut members = BudgetedVec::new(input.binary.memory);
        members.reserve(member_count)?;
        for _ in 0..member_count {
            members.push(ObjectAddress::whole(
                oid(input).await?.get(),
                oid(input).await?.get(),
            ))?;
        }
        let mut configuration = BudgetedVec::new(input.binary.memory);
        configuration.reserve(config_count)?;
        for _ in 0..config_count {
            configuration.push(ExtensionConfiguration {
                relation: oid(input).await?,
                condition: payload(input.text_without_nul().await?, &mut memory),
            })?;
        }
        let (prerequisites, allowance) = prerequisites.into_parts();
        memory.absorb(allowance);
        let (members, allowance) = members.into_parts();
        memory.absorb(allowance);
        let (configuration, allowance) = configuration.into_parts();
        memory.absorb(allowance);
        let row = StoredExtension {
            oid: identity,
            owner,
            namespace,
            relocatable,
            version,
            package,
            contract,
            prerequisites,
            members,
            configuration,
        };
        if !row.valid_definition() {
            return Err(invalid("extension record"));
        }
        registry.insert_image_entry(name, Budgeted::new(row, memory))
    }

    fn finish(self, mutations: &MemoryBudget) -> Self {
        self.into_mutation_budget(mutations)
    }
}

impl InitialPrivileges {
    pub fn image_input(
        memory: &MemoryBudget,
        mutations: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<super::CatalogImageInput<Self>, SQLError> {
        continuation::registry(memory, mutations, cancellation)
    }
}

impl continuation::CatalogEntries for InitialPrivileges {
    type Scratch = ();
    const MAGIC: [u8; 8] = super::super::INITIAL_PRIVILEGES;
    fn create(memory: &MemoryBudget) -> (Self, ()) {
        (Self::with_budget(memory), ())
    }
    async fn read_entry(
        input: &mut Fields<'_>,
        registry: &mut Self,
        (): &mut (),
    ) -> Result<(), SQLError> {
        let object = ObjectAddress {
            class_id: oid(input).await?.get(),
            object_id: oid(input).await?.get(),
            sub_id: i32::from_le_bytes(input.binary.array().await?),
        };
        if registry
            .last_durable_key()
            .is_some_and(|prior| *prior >= object)
        {
            return Err(invalid("initial privileges key"));
        }
        let mut entries = BudgetedVec::new(input.binary.memory);
        let count = input.binary.count().await?;
        entries.reserve(count)?;
        for _ in 0..count {
            entries.push(input.rights_entry(None).await?)?;
        }
        let (acl, allowance) = entries.into_parts();
        let row = ExtensionPrivileges { acl };
        if !row.valid(object) {
            return Err(invalid("initial privileges"));
        }
        registry.insert_image_entry(
            Budgeted::new(object, input.binary.memory.empty_reservation()),
            Budgeted::new(row, allowance),
        )
    }
    fn finish(self, mutations: &MemoryBudget) -> Self {
        self.into_mutation_budget(mutations)
    }
}

use crate::catalog::extensions::{ModelGrant, ModelInstances, StoredModelInstance};

impl ModelInstances {
    pub fn image_input(
        memory: &MemoryBudget,
        mutations: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<super::CatalogImageInput<Self>, SQLError> {
        continuation::registry(memory, mutations, cancellation)
    }
}

impl continuation::CatalogEntries for ModelInstances {
    type Scratch = Identities;
    const MAGIC: [u8; 8] = super::super::MODEL_INSTANCES;
    fn create(memory: &MemoryBudget) -> (Self, Self::Scratch) {
        (Self::with_budget(memory), Identities::new(memory))
    }

    async fn read_entry(
        input: &mut Fields<'_>,
        registry: &mut Self,
        claims: &mut Self::Scratch,
    ) -> Result<(), SQLError> {
        let name = input.ordered_name(registry.last_durable_key()).await?;
        if !StoredModelInstance::valid_name(&name) {
            return Err(invalid("model instance key"));
        }
        let identity = oid(input).await?;
        claims.oid(identity.get())?;
        let object_id = input.object_id().await?;
        claims.object(object_id)?;
        let schema_generation = input.object_id().await?;
        let index_generation = input.object_id().await?;
        let storage_generation = input.object_id().await?;
        let owner = input.identity().await?;
        let extension = oid(input).await?;
        let export = oid(input).await?;
        let format = oid(input).await?;
        let mut memory = input.binary.memory.empty_reservation();
        let configuration = payload(input.text_without_nul().await?, &mut memory);
        let count = input.binary.count().await?;
        let mut grants = BudgetedVec::new(input.binary.memory);
        grants.reserve(count)?;
        for _ in 0..count {
            grants.push(ModelGrant {
                operation: oid(input).await?,
                grantee: input.identity().await?,
                grantor: input.identity().await?,
            })?;
        }
        let (grants, allowance) = grants.into_parts();
        memory.absorb(allowance);
        let row = StoredModelInstance {
            oid: identity,
            object_id,
            schema_generation,
            index_generation,
            storage_generation,
            owner,
            extension,
            export,
            format,
            configuration,
            grants,
        };
        if !row.valid_definition() {
            return Err(invalid("model instance record"));
        }
        registry.insert_image_entry(name, Budgeted::new(row, memory))
    }
    fn finish(self, mutations: &MemoryBudget) -> Self {
        self.into_mutation_budget(mutations)
    }
}

use crate::catalog::extensions::{ModelStatistics, SectionStatistics, StoredModelStatistics};

impl ModelStatistics {
    pub fn image_input(
        memory: &MemoryBudget,
        mutations: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<super::CatalogImageInput<Self>, SQLError> {
        continuation::registry(memory, mutations, cancellation)
    }
}

impl continuation::CatalogEntries for ModelStatistics {
    type Scratch = Identities;
    const MAGIC: [u8; 8] = super::super::MODEL_STATISTICS;
    fn create(memory: &MemoryBudget) -> (Self, Self::Scratch) {
        (Self::with_budget(memory), Identities::new(memory))
    }

    async fn read_entry(
        input: &mut Fields<'_>,
        registry: &mut Self,
        claims: &mut Self::Scratch,
    ) -> Result<(), SQLError> {
        let name = input.ordered_name(registry.last_durable_key()).await?;
        if !StoredModelStatistics::valid_name(&name) {
            return Err(invalid("model statistics key"));
        }
        let identity = oid(input).await?;
        claims.oid(identity.get())?;
        let object_id = input.object_id().await?;
        claims.object(object_id)?;

        let index_generation = input.object_id().await?;
        let generation = input.object_id().await?;
        let count = input.binary.count().await?;
        let mut sections = BudgetedVec::new(input.binary.memory);
        sections.reserve(count)?;
        for _ in 0..count {
            sections.push(SectionStatistics {
                section: oid(input).await?,
                records: i64::from_le_bytes(input.binary.array().await?),
                key_bytes: i64::from_le_bytes(input.binary.array().await?),
                value_bytes: i64::from_le_bytes(input.binary.array().await?),
            })?;
        }
        let (sections, memory) = sections.into_parts();
        let row = StoredModelStatistics {
            oid: identity,
            object_id,
            index_generation,
            generation,
            sections,
        };
        if !row.valid_definition() || name.as_str() != identity.to_string() {
            return Err(invalid("model statistics record"));
        }
        registry.insert_image_entry(name, Budgeted::new(row, memory))
    }
    fn finish(self, mutations: &MemoryBudget) -> Self {
        self.into_mutation_budget(mutations)
    }
}
