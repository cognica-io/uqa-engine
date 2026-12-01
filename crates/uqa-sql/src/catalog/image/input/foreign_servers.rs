//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Foreign server declarations retain exact option values and their independently stored order.

use super::{invalid, metadata::Identities, Fields};
use crate::{
    catalog::{
        foreign_server::{ForeignServerDefinition, ForeignServerMetadata, ForeignServers},
        foreign_wrapper::ForeignWrapperReference,
    },
    SQLError,
};
use std::{io::Read, ops::Bound};
use uqa_core::{
    memory::{Budgeted, BudgetedMap, BudgetedVec, MemoryBudget, OwnedMap},
    CancellationToken,
};

impl Fields<'_> {
    async fn server_options(
        &mut self,
        count: usize,
    ) -> Result<Budgeted<OwnedMap<String, String>>, SQLError> {
        let mut reservation = self.binary.memory.empty_reservation();
        let mut options = OwnedMap::<String, String>::new();
        for _ in 0..count {
            self.binary.checkpoint().await?;
            let key = self.binary.text().await?;
            if options.first_from(Bound::Included(&*key)).is_some() {
                return Err(invalid("foreign option order"));
            }
            let value = self.binary.text().await?;
            reservation.grow(OwnedMap::<String, String>::entry_bytes())?;
            let (key, key_memory) = key.into_parts();
            let (value, value_memory) = value.into_parts();
            reservation.absorb(key_memory);
            reservation.absorb(value_memory);
            options.insert(key, value);
        }
        Ok(Budgeted::new(options, reservation))
    }

    async fn server_order(
        &mut self,
        count: Option<usize>,
        options: &OwnedMap<String, String>,
    ) -> Result<Budgeted<Option<Vec<String>>>, SQLError> {
        let mut reservation = self.binary.memory.empty_reservation();
        let Some(count) = count else {
            return Ok(Budgeted::new(None, reservation));
        };
        if count != options.len() {
            return Err(invalid("foreign option-order count"));
        }
        let mut order = BudgetedVec::new(self.binary.memory);
        order.reserve(count)?;
        for _ in 0..count {
            let name = self.binary.text().await?;
            if !options.contains_key(&*name) {
                return Err(invalid("unknown foreign option"));
            }
            let (name, name_memory) = name.into_parts();
            reservation.absorb(name_memory);
            order.push(name)?;
        }
        let mut seen = BudgetedMap::new(self.binary.memory);
        for name in order.iter() {
            self.binary.checkpoint().await?;
            if seen.insert(name.as_str(), ())?.is_some() {
                return Err(invalid("duplicate foreign option"));
            }
        }
        drop(seen);
        let (order, order_memory) = order.into_parts();
        reservation.absorb(order_memory);
        Ok(Budgeted::new(Some(order), reservation))
    }

    async fn foreign_server(
        &mut self,
        key: &str,
        identities: &mut Identities,
    ) -> Result<Budgeted<ForeignServerDefinition>, SQLError> {
        let mut reservation = self.binary.memory.empty_reservation();
        let (name, name_memory) = self.binary.text().await?.into_parts();
        reservation.absorb(name_memory);
        if self.compare_text(key, &name).await? != std::cmp::Ordering::Equal {
            return Err(invalid("foreign server name"));
        }
        let (fdw_type, type_memory) = self.binary.text().await?.into_parts();
        reservation.absorb(type_memory);
        if fdw_type.is_empty() {
            return Err(invalid("foreign wrapper name"));
        }
        let oid = self.user_oid().await?;
        identities.oid(oid)?;
        let object_id = self.object_id().await?;
        identities.object(object_id)?;
        let owner = self.identity().await?;
        let (server_type, type_memory) = self.optional_text().await?.into_parts();
        reservation.absorb(type_memory);
        let (version, version_memory) = self.optional_text().await?.into_parts();
        reservation.absorb(version_memory);
        let wrapper_reference = if self.flag().await? {
            Some(ForeignWrapperReference {
                oid: self.catalog_oid().await?,
                object_id: self.object_id().await?,
            })
        } else {
            None
        };
        let count = self.binary.count().await?;
        let tag = self.binary.array::<1>().await?[0];
        let (revision, has_order) = match tag & 0x7f {
            0 => (0, false),
            1 => (0, true),
            2 => {
                let revision = u64::from_le_bytes(self.binary.array().await?);
                if revision == 0 {
                    return Err(invalid("foreign server revision"));
                }
                (revision, self.flag().await?)
            }
            _ => return Err(invalid("foreign server option-order tag")),
        };
        let order_count = if has_order {
            Some(self.binary.count().await?)
        } else {
            None
        };
        let (usage_acl, acl_memory) = self.object_acl_if(tag & 0x80 != 0).await?.into_parts();
        reservation.absorb(acl_memory);
        let (options, options_memory) = self.server_options(count).await?.into_parts();
        reservation.absorb(options_memory);
        let (option_order, order_memory) =
            self.server_order(order_count, &options).await?.into_parts();
        reservation.absorb(order_memory);
        Ok(Budgeted::new(
            ForeignServerDefinition {
                name,
                fdw_type,
                options,
                metadata: ForeignServerMetadata {
                    oid,
                    object_id,
                    revision,
                    owner,
                    usage_acl,
                    server_type,
                    version,
                    option_order,
                    wrapper_reference,
                },
            },
            reservation,
        ))
    }
}

pub(in super::super) fn foreign_servers(
    reader: &mut dyn Read,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> Result<ForeignServers, SQLError> {
    super::continuation::read_registry(reader, memory, cancellation)
}

impl ForeignServers {
    /// Retain native fields and claims across independent entry, byte and poll windows.
    pub fn image_input(
        memory: &MemoryBudget,
        mutations: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<super::CatalogImageInput<Self>, SQLError> {
        super::continuation::registry::<Self>(memory, mutations, cancellation)
    }
}

impl super::continuation::CatalogEntries for ForeignServers {
    type Scratch = Identities;
    const MAGIC: [u8; 8] = super::super::FOREIGN_SERVERS;
    fn create(memory: &MemoryBudget) -> (Self, Self::Scratch) {
        (Self::with_budget(memory), Identities::new(memory))
    }
    async fn read_entry(
        input: &mut Fields<'_>,
        result: &mut Self,
        identities: &mut Self::Scratch,
    ) -> Result<(), SQLError> {
        let key = input.ordered_name(result.last_durable_key()).await?;
        let value = input.foreign_server(&key, identities).await?;
        result.insert_image_entry(key, value)?;

        Ok(())
    }
    fn finish(self, mutations: &MemoryBudget) -> Self {
        self.into_mutation_budget(mutations)
    }
}
