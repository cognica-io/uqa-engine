//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Schema and database authority preserve optional ACLs, grantor paths and tuple incarnations.

use super::{invalid, Fields};
use crate::{
    catalog::security::{
        database::{BoundDatabaseSecurity, DatabaseAuthority, DatabasePrivileges},
        schema_registry::SchemaRegistry,
        BoundSchemaSecurity,
    },
    SQLError,
};
use std::io::Read;
use uqa_core::{
    catalog_schema::{SchemaPrivileges, SchemaTupleIdentity},
    image_io::{decode_image, ImageDecoder},
    memory::{Budgeted, BudgetedMap, MemoryBudget},
    CancellationToken,
};

pub(in super::super) fn schemas(
    reader: &mut dyn Read,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> Result<SchemaRegistry, SQLError> {
    super::continuation::read_registry(reader, memory, cancellation)
}

impl SchemaRegistry {
    /// Retain native entries and identity claims between calls; future mutations use the destination allowance.
    pub fn image_input(
        input: &MemoryBudget,
        mutations: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<super::CatalogImageInput<Self>, SQLError> {
        super::continuation::registry::<Self>(input, mutations, cancellation)
    }
}

type PlaceTuple = dyn Fn(&str, Option<SchemaTupleIdentity>) -> Result<SchemaTupleIdentity, SQLError>
    + Send
    + Sync;

pub(super) struct SchemaIdentities {
    oids: BudgetedMap<i64, ()>,
    objects: BudgetedMap<[u8; 16], ()>,
    locations: BudgetedMap<uqa_core::TupleLocation, ()>,
    place: Option<Budgeted<Box<PlaceTuple>>>,
}

impl SchemaRegistry {
    /// Place predecessor tuple versions as each native entry is decoded. Both image inputs use the same field, duplicate and admission checks.
    pub fn image_input_with_tuple_locations<F>(
        input: &MemoryBudget,
        mutations: &MemoryBudget,
        cancellation: &CancellationToken,
        place: F,
    ) -> Result<super::CatalogImageInput<Self>, SQLError>
    where
        F: Fn(&str, Option<SchemaTupleIdentity>) -> Result<SchemaTupleIdentity, SQLError>
            + Send
            + Sync
            + 'static,
    {
        cancellation.check()?;
        let memory = input.reserve(size_of::<F>())?;
        let place: Box<PlaceTuple> = Box::new(place);
        let place = Budgeted::new(place, memory);
        super::continuation::registry_with::<Self>(input, mutations, cancellation, move |scratch| {
            scratch.place = Some(place);
        })
    }
}

pub(in super::super) fn database(
    reader: &mut dyn Read,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> Result<DatabaseAuthority, SQLError> {
    decode_image(reader, memory, cancellation, async |binary| {
        Fields {
            binary,
            retained_children: &mut 0,
        }
        .database()
        .await
    })
}

impl DatabaseAuthority {
    /// Retain the single native authority tuple and its incomplete ACL across byte/poll windows.
    pub fn image_input(
        memory: &MemoryBudget,
        mutations: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<super::CatalogImageInput<Self>, SQLError> {
        let mutations = mutations.clone();
        let decoder = ImageDecoder::new(memory, cancellation, |mut reader| async move {
            let mut input = Fields {
                binary: reader.input(),
                retained_children: &mut 0,
            };
            Ok(input.database().await?.into_mutation_budget(&mutations))
        })?;
        super::CatalogImageInput::single(decoder, memory)
    }
}

impl Fields<'_> {
    async fn database(&mut self) -> Result<DatabaseAuthority, SQLError> {
        let format = self.binary.array::<8>().await?;
        if !matches!(
            format,
            super::super::DATABASE | super::super::DATABASE_WITH_LOGIN_FLAG
        ) {
            return Err(invalid("version header"));
        }
        if self.binary.count().await? != 1 {
            return Err(invalid("database authority count"));
        }
        let login_event_flag = if format == super::super::DATABASE_WITH_LOGIN_FLAG {
            Some(self.flag().await?)
        } else {
            None
        };
        let role_owner = self.identity().await?;
        let (acl, reservation) = self.acl::<DatabasePrivileges>().await?.into_parts();
        let value = Budgeted::new(BoundDatabaseSecurity { role_owner, acl }, reservation);
        self.binary.end().await?;
        Ok(
            DatabaseAuthority::from_image_value(value, self.binary.cancellation)?
                .with_login_event_flag(login_event_flag),
        )
    }
}

impl super::continuation::CatalogEntries for SchemaRegistry {
    type Scratch = SchemaIdentities;
    const MAGIC: [u8; 8] = super::super::SCHEMAS;
    fn create(memory: &MemoryBudget) -> (Self, Self::Scratch) {
        (
            Self::with_budget(memory),
            SchemaIdentities {
                oids: BudgetedMap::new(memory),
                objects: BudgetedMap::new(memory),
                locations: BudgetedMap::new(memory),
                place: None,
            },
        )
    }
    async fn read_entry(
        input: &mut Fields<'_>,
        result: &mut Self,
        scratch: &mut Self::Scratch,
    ) -> Result<(), SQLError> {
        let name = input.ordered_name(result.last_durable_key()).await?;
        if crate::catalog::temporary_namespace::is_temporary_schema_name(&name) {
            return Err(invalid("temporary schema"));
        }
        let tag = input.binary.array::<1>().await?[0];
        let tuple = if tag == 0 {
            None
        } else {
            if tag > 2 {
                return Err(invalid("schema tuple tag"));
            }
            let tuple = SchemaTupleIdentity {
                oid: input.oid().await?,
                object_id: input.binary.array().await?,
                revision: input.binary.array().await?,
                location: if tag == 2 {
                    Some(
                        uqa_core::TupleLocation::from_le_bytes(input.binary.array().await?)
                            .ok_or_else(|| invalid("schema tuple location"))?,
                    )
                } else {
                    None
                },
            };
            Some(tuple)
        };
        let tuple = match &scratch.place {
            Some(place) => Some(place(&name, tuple)?),
            None => tuple,
        };
        if let Some(tuple) = tuple {
            if !tuple.is_valid() {
                return Err(invalid("schema tuple"));
            }
            if scratch.oids.insert(tuple.oid, ())?.is_some()
                || scratch.objects.insert(tuple.object_id, ())?.is_some()
            {
                return Err(invalid("duplicate schema identity"));
            }
            if let Some(location) = tuple.location {
                if scratch.locations.insert(location, ())?.is_some() {
                    return Err(invalid("duplicate schema tuple location"));
                }
            }
        }
        let role_owner = input.identity().await?;
        let (acl, reservation) = input.acl::<SchemaPrivileges>().await?.into_parts();
        result.insert_image_entry(
            name,
            Budgeted::new(
                BoundSchemaSecurity {
                    tuple,
                    role_owner,
                    acl,
                },
                reservation,
            ),
        )?;
        Ok(())
    }
    fn finish(self, mutations: &MemoryBudget) -> Self {
        self.into_mutation_budget(mutations)
    }
}
