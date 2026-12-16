//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Native enum and shell reconstruction retains declared identities, label keys and float4 positions.

use super::{invalid, metadata::Identities, Fields};
use crate::{
    catalog::{
        array_type_names::valid_type_name,
        enum_type::{StoredEnum, StoredEnumLabel, MAX_ENUM_LABEL_BYTES},
        shell_type::StoredShellType,
        type_definitions::TypeDefinitions,
    },
    SQLError,
};
use std::io::Read;
use uqa_core::{
    memory::{Budgeted, BudgetedMap, BudgetedVec, MemoryBudget},
    CancellationToken, EnumLabelKey, MAX_ENUM_LABEL_KEY_BYTES,
};

impl Fields<'_> {
    async fn enum_label(
        &mut self,
        identities: &mut Identities,
    ) -> Result<Budgeted<StoredEnumLabel>, SQLError> {
        let oid = self.user_oid().await?;
        identities.oid(oid)?;
        let key = self
            .binary
            .bytes_with_limit(MAX_ENUM_LABEL_KEY_BYTES)
            .await?;
        let mut reservation = self.binary.memory.empty_reservation();
        let source_bytes = key.capacity();
        // Compact key construction can allocate before retiring its original vector.
        reservation.grow(key.len())?;
        let (key, key_memory) = key.into_parts();
        reservation.absorb(key_memory);
        let key = EnumLabelKey::from_bytes(key).map_err(|_| invalid("enum order key"))?;
        drop(reservation.split(source_bytes));
        let (label, label_memory) = self
            .binary
            .bytes_with_limit(MAX_ENUM_LABEL_BYTES)
            .await?
            .into_parts();
        reservation.absorb(label_memory);
        let label = String::from_utf8(label).map_err(|_| invalid("enum label UTF-8"))?;
        let sort_order = f32::from_bits(u32::from_le_bytes(self.binary.array().await?));
        if !sort_order.is_finite() {
            return Err(invalid("enum sort position"));
        }
        Ok(Budgeted::new(
            StoredEnumLabel {
                oid,
                key,
                label,
                sort_order,
            },
            reservation,
        ))
    }

    async fn enum_labels(
        &mut self,
        count: usize,
        identities: &mut Identities,
    ) -> Result<Budgeted<Vec<StoredEnumLabel>>, SQLError> {
        let mut reservation = self.binary.memory.empty_reservation();
        let mut labels = BudgetedVec::<StoredEnumLabel>::new(self.binary.memory);
        labels.reserve(count)?;
        for _ in 0..count {
            self.binary.checkpoint().await?;
            let label = self.enum_label(identities).await?;
            if labels.last().is_some_and(|previous| {
                previous.key >= label.key || previous.sort_order >= label.sort_order
            }) {
                return Err(invalid("enum label order"));
            }
            let (label, label_memory) = label.into_parts();
            reservation.absorb(label_memory);
            labels.push(label)?;
        }
        // Borrow the completed payloads while checking names; no second copy of the label corpus.
        let mut names = BudgetedMap::new(self.binary.memory);
        for label in labels.iter() {
            self.binary.checkpoint().await?;
            if names.insert(label.label.as_str(), ())?.is_some() {
                return Err(invalid("duplicate enum label"));
            }
        }
        drop(names);
        let (labels, label_memory) = labels.into_parts();
        reservation.absorb(label_memory);
        Ok(Budgeted::new(labels, reservation))
    }

    async fn enum_type(
        &mut self,
        key: &str,
        identities: &mut Identities,
    ) -> Result<Budgeted<StoredEnum>, SQLError> {
        let object_id = self.object_id().await?;
        identities.object(object_id)?;
        let oid = self.user_oid().await?;
        let array_oid = self.user_oid().await?;
        identities.oid(oid)?;
        identities.oid(array_oid)?;
        let mut reservation = self.binary.memory.empty_reservation();
        let (array_name, array_memory) = self.binary.text().await?.into_parts();
        reservation.absorb(array_memory);
        if !valid_type_name(&array_name) {
            return Err(invalid("enum array name"));
        }
        let (identity, identity_memory) = self.type_identity(key).await?.into_parts();
        reservation.absorb(identity_memory);
        let owner = self.identity().await?;
        let count = self.binary.count().await?;
        let (usage_acl, acl_memory) = self.optional_object_acl().await?.into_parts();
        reservation.absorb(acl_memory);
        let (labels, labels_memory) = self.enum_labels(count, identities).await?.into_parts();
        reservation.absorb(labels_memory);
        Ok(Budgeted::new(
            StoredEnum {
                object_id,
                oid,
                array_oid,
                array_name,
                identity,
                owner,
                labels,
                usage_acl,
            },
            reservation,
        ))
    }

    pub(super) async fn base_type_metadata(
        &mut self,
    ) -> Result<crate::catalog::base_type::BaseTypeMetadata, SQLError> {
        use crate::catalog::base_type::{BaseTypeMetadata, TypeFields};
        let attributes = self.binary.array().await?;
        let mut oids = [0; 7];
        for value in &mut oids {
            *value = u32::from_le_bytes(self.binary.array().await?);
        }
        let fields = TypeFields {
            attributes,
            oids,
            input: self.binary.array().await?,
            output: self.binary.array().await?,
            receive: self.binary.array().await?,
            send: self.binary.array().await?,
        };
        BaseTypeMetadata::try_from(fields).map_err(invalid)
    }
    async fn shell(
        &mut self,
        key: &str,
        identities: &mut Identities,
    ) -> Result<Budgeted<StoredShellType>, SQLError> {
        let object_id = self.object_id().await?;
        identities.object(object_id)?;
        let oid = self.user_oid().await?;
        identities.oid(oid)?;
        let mut reservation = self.binary.memory.empty_reservation();
        let (identity, identity_memory) = self.type_identity(key).await?.into_parts();
        reservation.absorb(identity_memory);
        let owner = self.identity().await?;
        let definition = if self.flag().await? {
            use crate::catalog::base_type::BaseTypeDefinition;
            let (name, memory) = self.text_without_nul().await?.into_parts();
            reservation.absorb(memory);
            if !valid_type_name(&name) || name == identity.name {
                return Err(invalid("base array name"));
            }
            let (default, memory) = self.optional_text_without_nul().await?.into_parts();
            reservation.absorb(memory);
            let metadata = self.base_type_metadata().await?;
            identities.oid(metadata.array_oid)?;
            Some(super::expressions::boxed(
                BaseTypeDefinition {
                    array_name: name,
                    metadata,
                    default,
                },
                &mut reservation,
            )?)
        } else {
            None
        };
        let (usage_acl, acl_memory) = self.optional_object_acl().await?.into_parts();
        reservation.absorb(acl_memory);
        Ok(Budgeted::new(
            StoredShellType {
                object_id,
                oid,
                identity,
                owner,
                usage_acl,
                definition,
            },
            reservation,
        ))
    }
}

pub(in super::super) fn enums(
    reader: &mut dyn Read,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> Result<TypeDefinitions<StoredEnum>, SQLError> {
    super::continuation::read_registry(reader, memory, cancellation)
}

impl TypeDefinitions<StoredEnum> {
    /// Retain native entries and identity claims between calls; future mutations use the destination allowance.
    pub fn image_input(
        input: &MemoryBudget,
        mutations: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<super::CatalogImageInput<Self>, SQLError> {
        super::continuation::registry::<Self>(input, mutations, cancellation)
    }
}

pub(in super::super) fn shells(
    reader: &mut dyn Read,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> Result<TypeDefinitions<StoredShellType>, SQLError> {
    super::continuation::read_registry(reader, memory, cancellation)
}

impl TypeDefinitions<StoredShellType> {
    /// Retain native entries and identity claims between calls; future mutations use the destination allowance.
    pub fn image_input(
        input: &MemoryBudget,
        mutations: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<super::CatalogImageInput<Self>, SQLError> {
        super::continuation::registry::<Self>(input, mutations, cancellation)
    }
}

impl super::continuation::CatalogEntries for TypeDefinitions<StoredEnum> {
    type Scratch = Identities;
    const MAGIC: [u8; 8] = super::super::ENUMS;
    fn create(memory: &MemoryBudget) -> (Self, Self::Scratch) {
        (Self::with_budget(memory), Identities::new(memory))
    }
    async fn read_entry(
        input: &mut Fields<'_>,
        result: &mut Self,
        scratch: &mut Self::Scratch,
    ) -> Result<(), SQLError> {
        let identities = scratch;
        let key = input.ordered_name(result.last_durable_key()).await?;
        let value = input.enum_type(&key, identities).await?;
        result.insert_image_entry(key, value)?;
        Ok(())
    }
    fn finish(self, mutations: &MemoryBudget) -> Self {
        self.into_mutation_budget(mutations)
    }
}

impl super::continuation::CatalogEntries for TypeDefinitions<StoredShellType> {
    type Scratch = Identities;
    const MAGIC: [u8; 8] = super::super::SHELLS;
    fn create(memory: &MemoryBudget) -> (Self, Self::Scratch) {
        (Self::with_budget(memory), Identities::new(memory))
    }
    async fn read_entry(
        input: &mut Fields<'_>,
        result: &mut Self,
        scratch: &mut Self::Scratch,
    ) -> Result<(), SQLError> {
        let identities = scratch;
        let key = input.ordered_name(result.last_durable_key()).await?;
        let value = input.shell(&key, identities).await?;
        result.insert_image_entry(key, value)?;
        Ok(())
    }
    fn finish(self, mutations: &MemoryBudget) -> Self {
        self.into_mutation_budget(mutations)
    }
}
