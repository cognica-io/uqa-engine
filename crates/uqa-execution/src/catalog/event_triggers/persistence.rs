//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Publish the unique current name and its physical catalog tuple in the same definition transaction.

use super::super::{text_records, tuples};
use serde_json::value::RawValue;
use std::sync::Arc;
use uqa_core::{
    image_io::{ImageDecodeWindow, ImageDecoder},
    memory::{BudgetedMap, MemoryBudget, Produced, ProductionControl},
    CancellationToken,
};
use uqa_sql::{
    catalog::events::{EventTriggers, StoredEventTrigger},
    schema::constraint_metadata::CatalogOidClass,
    SQLError,
};
use uqa_storage::{
    catalog::{input::CatalogInputLimits, text_input::CatalogTextStep},
    read_control::StorageReadControl,
    CatalogFacade, PersistentStorageSession, StorageBackendError, StorageBackendResult,
};

const PREFIX: &str = "uqa.event_trigger.v1:";
pub(in crate::catalog) const CLASS: CatalogOidClass = CatalogOidClass::EventTrigger;

fn key(name: &str) -> String {
    format!("{PREFIX}{name}")
}

pub(super) fn write(
    session: &PersistentStorageSession,
    previous: Option<&str>,
    replacement: Option<(&str, &StoredEventTrigger)>,
) -> Result<(), SQLError> {
    let catalog = session.catalog.as_ref();
    tuples::atomic(session, || {
        let prior = previous
            .map(|name| {
                let link = catalog
                    .get_metadata(&key(name))?
                    .ok_or_else(|| corrupt("missing name index"))?;
                serde_json::from_str::<tuples::PhysicalTuple>(&link)
                    .map_err(|error| corrupt(error.to_string()))
            })
            .transpose()?;
        if let Some(name) = previous.filter(|name| replacement.is_none_or(|(new, _)| new != *name))
        {
            catalog.delete_metadata(&key(name))?;
        }
        if let Some((name, row)) = replacement {
            let definition = RawValue::from_string(
                row.to_catalog_record()
                    .map_err(|e| StorageBackendError::backend("encode event trigger", e))?,
            )?;
            let payload = serde_json::value::to_raw_value(&(name, definition))?;
            let oid = i64::from(row.oid.get());
            let tuple = match prior {
                Some(prior) if prior.identity().oid == oid => {
                    tuples::replace(session, CLASS, prior, &payload)?
                }
                Some(_) => return Err(corrupt("name index refers to a different event trigger")),
                None => {
                    let object_id = crate::catalog::identity::new_nonzero_catalog_identity(
                        "event trigger",
                        "incarnation",
                    )?;
                    tuples::insert(
                        session,
                        CLASS,
                        uqa_core::catalog_identity::CatalogObjectIdentity { object_id, oid },
                        &payload,
                    )?
                }
            };
            catalog.set_metadata(&key(name), &serde_json::to_string(&tuple)?)?;
        } else if let Some(prior) = prior {
            tuples::remove(session, CLASS, prior)?;
        }
        Ok(())
    })
    .map_err(|error| crate::storage_errors::storage_error("persist event trigger", &error))
}

fn corrupt(message: impl std::fmt::Display) -> StorageBackendError {
    StorageBackendError::backend(
        "event trigger",
        SQLError::Routine {
            sqlstate: "XX001".into(),
            message: format!("invalid event trigger catalog: {message}"),
        },
    )
}

pub(in crate::catalog) fn named_record<'a>(
    payload: &'a RawValue,
    control: &ProductionControl<'_>,
) -> StorageBackendResult<(Produced<String>, &'a RawValue)> {
    let (name, record): (&RawValue, &RawValue) =
        serde_json::from_str(payload.get()).map_err(|error| corrupt(error.to_string()))?;
    let name = uqa_core::json::decode_json_string_with_control(name.get(), control)
        .map_err(uqa_core::json::JsonInputError::from)?;
    Ok((name, record))
}

pub(in crate::catalog) fn check_tuple_oid(
    tuple: tuples::PhysicalTuple,
    oid: std::num::NonZeroU32,
) -> StorageBackendResult<()> {
    if i64::from(oid.get()) == tuple.identity().oid {
        Ok(())
    } else {
        Err(corrupt("tuple identity differs from its definition"))
    }
}

pub fn merge_private(
    catalog: Option<&dyn CatalogFacade>,
    current: &EventTriggers,
    committed: &EventTriggers,
) -> StorageBackendResult<EventTriggers> {
    text_records::merge_private(catalog, current, committed, "event trigger", |name| {
        key(name)
    })
}

#[derive(Clone, Copy)]
enum Family {
    Names,
    Heads,
    Rows,
}

impl Family {
    const ALL: [Self; 3] = [Self::Names, Self::Heads, Self::Rows];

    fn prefix(self) -> String {
        match self {
            Self::Names => PREFIX.to_owned(),
            Self::Heads => tuples::head_prefix(CLASS),
            Self::Rows => tuples::row_prefix(CLASS),
        }
    }
}

struct Decoder {
    rows: EventTriggers,
    oids: BudgetedMap<u32, ()>,
    names: BudgetedMap<[u8; 16], (tuples::PhysicalTuple, Produced<String>)>,
    heads: usize,
}

impl Decoder {
    fn new(memory: &MemoryBudget) -> Self {
        Self {
            rows: EventTriggers::with_budget(memory),
            oids: BudgetedMap::new(memory),
            names: BudgetedMap::new(memory),
            heads: 0,
        }
    }

    fn entry(
        &mut self,
        family: Family,
        key: &str,
        value: &str,
        control: &ProductionControl<'_>,
    ) -> StorageBackendResult<()> {
        control.check()?;
        match family {
            Family::Names => {
                let name = key
                    .strip_prefix(PREFIX)
                    .filter(|name| StoredEventTrigger::valid_name(name))
                    .ok_or_else(|| corrupt("invalid name index key"))?;
                let tuple: tuples::PhysicalTuple = serde_json::from_str(value).map_err(corrupt)?;
                tuple.validate(CLASS)?;
                let link = (tuple, control.copy_text(name)?);
                if self
                    .names
                    .insert(tuple.identity().object_id, link)?
                    .is_some()
                {
                    return Err(corrupt("multiple names refer to one event trigger"));
                }
            }
            Family::Heads => {
                let head = tuples::read_head(key, value, CLASS)?;
                if !self
                    .names
                    .get(&head.identity().object_id)
                    .is_some_and(|(tuple, _)| *tuple == head)
                {
                    return Err(corrupt("current tuple differs from the name index"));
                }
                self.heads += 1;
            }
            Family::Rows => {
                let (tuple, payload) = tuples::read_row(key, value, CLASS)?;
                self.read(tuple, payload, control)?;
            }
        }
        Ok(())
    }

    fn read(
        &mut self,
        tuple: tuples::PhysicalTuple,
        payload: &RawValue,
        control: &ProductionControl<'_>,
    ) -> StorageBackendResult<()> {
        let (name, value) = named_record(payload, control)?;
        let link = self.names.get(&tuple.identity().object_id);
        if !link.is_some_and(|(current, indexed_name)| *current == tuple && **indexed_name == *name)
        {
            return Err(corrupt("physical tuple differs from the name index"));
        }
        let oid = self
            .rows
            .read_catalog_record(&name, value.get(), control)
            .map_err(|err| crate::storage_errors::catalog_read_error("event trigger", err))?;
        check_tuple_oid(tuple, oid)?;
        if self.oids.insert(oid.get(), ())?.is_some() {
            return Err(corrupt("duplicate event trigger OID"));
        }
        Ok(())
    }

    fn finish(self) -> StorageBackendResult<EventTriggers> {
        if self.heads != self.names.len() || self.rows.len() != self.names.len() {
            return Err(corrupt("name index has no matching head or physical tuple"));
        }
        Ok(self.rows)
    }
}

pub fn restore(
    catalog: &dyn CatalogFacade,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> StorageBackendResult<EventTriggers> {
    let control = ProductionControl::new(memory, cancellation, cancellation);
    let mut decoder = Decoder::new(memory);
    for family in Family::ALL {
        catalog.visit_metadata_with_prefix(&family.prefix(), &mut |key, value| {
            decoder.entry(family, key, value, &control)
        })?;
    }
    decoder.finish()
}

pub struct EventTriggerCatalogInput(ImageDecoder<EventTriggers, StorageBackendError>);

impl EventTriggerCatalogInput {
    pub fn new(
        catalog: Arc<dyn CatalogFacade>,
        limits: CatalogInputLimits,
        mutations: &MemoryBudget,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        control.check()?;
        limits.validate()?;
        let mutations = mutations.clone();
        let retained = control.clone();
        Ok(Self(ImageDecoder::new(
            control.memory(),
            control.cancellation(),
            |mut reader| async move {
                let mut work = reader.input();
                let production = ProductionControl::new(
                    retained.memory(),
                    retained.cancellation(),
                    work.cancellation,
                );
                let mut decoder = Decoder::new(retained.memory());
                for family in Family::ALL {
                    work.checkpoint().await?;
                    let mut input =
                        catalog.begin_metadata_input(&family.prefix(), limits, &retained)?;
                    loop {
                        work.checkpoint().await?;
                        match input.advance()? {
                            CatalogTextStep::Pending => (),
                            CatalogTextStep::Complete => break,
                            CatalogTextStep::Row(row) => {
                                decoder.entry(family, &row.name, &row.value, &production)?;
                            }
                        }
                    }
                }
                Ok(decoder.finish()?.into_mutation_budget(&mutations))
            },
        )?))
    }

    pub fn advance(&mut self, steps: usize) -> StorageBackendResult<Option<EventTriggers>> {
        self.0
            .advance(&mut std::io::empty(), ImageDecodeWindow { bytes: 1, steps })
    }
}

#[cfg(test)]
mod tests;
