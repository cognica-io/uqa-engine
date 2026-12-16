//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Publish the unique current name and its physical catalog tuple in the same definition transaction.

use super::tuples;
use crate::row_locks::{
    shared_objects::{SharedCatalogLock, SharedObjectLockSession},
    RelationLockMode,
};
use serde_json::value::RawValue;
use std::{num::NonZeroU32, sync::Arc};
use uqa_core::{
    image_io::{ImageDecodeWindow, ImageDecoder},
    memory::{BudgetedMap, MemoryBudget, Produced, ProductionControl},
    CancellationToken,
};
use uqa_sql::{
    catalog::named_definitions::{DefinitionKey, DefinitionRegistry, StoredDefinition},
    schema::constraint_metadata::CatalogOidClass,
    SQLError,
};
use uqa_storage::{
    catalog::{input::CatalogInputLimits, text_input::CatalogTextStep},
    read_control::StorageReadControl,
    CatalogFacade, PersistentStorageSession, StorageBackendError, StorageBackendResult,
};

mod records;
pub(super) use records::stored_rows;

pub(super) fn merge_private<R: NamedRow<Key = String>>(
    catalog: Option<&dyn CatalogFacade>,
    current: &DefinitionRegistry<String, R>,
    committed: &DefinitionRegistry<String, R>,
) -> StorageBackendResult<DefinitionRegistry<String, R>> {
    super::text_records::merge_private(catalog, current, committed, R::CLASS.label(), |name| {
        key::<R>(name)
    })
}

pub(super) fn allocate(
    catalog: &super::context::CatalogContext<'_>,
    locks: &dyn SharedObjectLockSession,
    class: CatalogOidClass,
) -> Result<NonZeroU32, SQLError> {
    let resolution = catalog.session.relation_name_resolution();
    let oid =
        super::identity::reserve_new_catalog_oid(locks, class.class_id(), class.label(), |oid| {
            super::projection::catalog_oid_in_use(
                &catalog.catalog_read_view(),
                &resolution,
                class,
                oid,
            )
        })?;
    u32::try_from(oid)
        .ok()
        .and_then(NonZeroU32::new)
        .ok_or_else(|| SQLError::Internal(format!("invalid {} OID allocation", class.label())))
}

pub(super) fn duplicate(index: &str, detail: String) -> SQLError {
    SQLError::Diagnostic {
        sqlstate: "23505".into(),
        message: format!("duplicate key value violates unique constraint \"{index}\""),
        detail: Some(detail),
        hint: None,
    }
}

type Registry<R> = DefinitionRegistry<<R as NamedRow>::Key, R>;

/// The storage and physical addresses are common to named tuple catalogs. Each owner supplies its name and row codec.
pub trait NamedTupleStorage {
    fn named_tuple_storage(&self) -> Option<PersistentStorageSession>;
    fn catalog_record_snapshot(&self) -> CatalogRecordSnapshot;
}

/// Transaction visibility for physical records associated with catalog objects.
/// A fixed committed boundary still includes this transaction's private writes.
pub struct CatalogRecordSnapshot {
    pub boundary: Option<Arc<uqa_storage::mvcc::CommittedReadBoundary>>,
    pub cancellation: CancellationToken,
}

impl CatalogRecordSnapshot {
    pub fn retain(
        &self,
        backend: &dyn uqa_storage::PersistentStorageBackend,
    ) -> Result<PersistentStorageSession, SQLError> {
        match self.boundary.as_deref() {
            Some(boundary) => {
                backend.open_read_session_with_private_changes(boundary, &self.cancellation)
            }
            None => backend.open_retained_read_session(&self.cancellation),
        }
        .map_err(|error| {
            crate::storage_errors::storage_error("retain physical catalog rows", &error)
        })
    }
}

pub trait NamedRow:
    StoredDefinition<<Self::Key as DefinitionKey>::View> + Send + Sync + 'static
{
    type Key: DefinitionKey + Clone + Send + Sync + 'static;
    const PREFIX: &'static str;
    const CLASS: CatalogOidClass;
    fn valid_name(name: &str) -> bool;
    fn oid(&self) -> std::num::NonZeroU32;
    fn encode(&self) -> Result<String, SQLError>;
    fn read(
        registry: &mut Registry<Self>,
        name: &str,
        record: &str,
        source: &StorageReadControl,
        invoking: &CancellationToken,
    ) -> Result<std::num::NonZeroU32, SQLError>;
}

pub(super) fn key<R: NamedRow>(name: &str) -> String {
    format!("{}{name}", R::PREFIX)
}

/// A database-local DDL writer holds the spelling across lookup and the tuple identity across replacement.
pub(super) fn lock_name<R: NamedRow<Key = String>>(
    locks: &dyn SharedObjectLockSession,
    name: &str,
) -> Result<(), SQLError> {
    let lock = locks.acquire_shared_catalog(
        SharedCatalogLock::Name {
            class_id: R::CLASS.class_id(),
            name,
        },
        RelationLockMode::AccessExclusive,
    )?;
    locks.refresh_shared_catalog()?;
    lock.retain();
    Ok(())
}

pub(super) fn with_locked<R: NamedRow<Key = String>, T>(
    locks: &dyn SharedObjectLockSession,
    name: &str,
    registry: impl Fn() -> DefinitionRegistry<String, R>,
    missing: impl FnOnce(&str) -> SQLError,
    read: impl FnOnce(&R) -> Result<T, SQLError>,
) -> Result<Option<T>, SQLError> {
    lock_name::<R>(locks, name)?;
    let Some(oid) = registry().get(name).map(NamedRow::oid) else {
        return Ok(None);
    };
    let guard = locks.acquire_shared_catalog(
        SharedCatalogLock::Object {
            class_id: R::CLASS.class_id(),
            oid: oid.get(),
        },
        RelationLockMode::AccessExclusive,
    )?;
    locks.refresh_shared_catalog()?;
    let current = registry();
    let row = current
        .get(name)
        .filter(|row| row.oid() == oid)
        .ok_or_else(|| missing(name))?;
    guard.retain();
    read(row).map(Some)
}

pub(super) fn changed<R: NamedRow<Key = String>>(
    mut next: DefinitionRegistry<String, R>,
    storage: Option<PersistentStorageSession>,
    previous: Option<&str>,
    replacement: Option<(&str, R)>,
) -> Result<DefinitionRegistry<String, R>, SQLError> {
    let name = replacement.as_ref().map(|(name, _)| *name);
    if let Some(previous) = previous.filter(|previous| Some(*previous) != name) {
        next.remove(previous)?;
    }
    if let Some((name, row)) = replacement {
        next.insert(name.to_owned(), row)?;
    }
    if let Some(session) = storage {
        let replacement =
            name.map(|name| (name, next.get(name).expect("inserted catalog definition")));
        write(&session, previous, replacement)?;
    }

    Ok(next)
}

pub(super) fn write<R: NamedRow>(
    session: &PersistentStorageSession,
    previous: Option<&str>,
    replacement: Option<(&str, &R)>,
) -> Result<(), SQLError> {
    let catalog = session.catalog.as_ref();
    tuples::atomic(session, || {
        let prior = previous
            .map(|name| {
                let link = catalog
                    .get_metadata(&key::<R>(name))?
                    .ok_or_else(|| corrupt("missing name index"))?;
                serde_json::from_str::<tuples::PhysicalTuple>(&link)
                    .map_err(|error| corrupt(error.to_string()))
            })
            .transpose()?;
        if let Some(name) = previous.filter(|name| replacement.is_none_or(|(new, _)| new != *name))
        {
            catalog.delete_metadata(&key::<R>(name))?;
        }
        if let Some((name, row)) = replacement {
            let definition = RawValue::from_string(
                row.encode()
                    .map_err(|e| StorageBackendError::backend(R::CLASS.label(), e))?,
            )?;
            let payload = serde_json::value::to_raw_value(&(name, definition))?;
            let oid = i64::from(row.oid().get());
            let tuple = match prior {
                Some(prior) if prior.identity().oid == oid => {
                    tuples::replace(session, R::CLASS, prior, &payload)?
                }
                Some(_) => return Err(corrupt("name index refers to a different object")),
                None => {
                    let object_id = crate::catalog::identity::new_nonzero_catalog_identity(
                        R::CLASS.label(),
                        "incarnation",
                    )?;
                    tuples::insert(
                        session,
                        R::CLASS,
                        uqa_core::catalog_identity::CatalogObjectIdentity { object_id, oid },
                        &payload,
                    )?
                }
            };
            catalog.set_metadata(&key::<R>(name), &serde_json::to_string(&tuple)?)?;
        } else if let Some(prior) = prior {
            tuples::remove(session, R::CLASS, prior)?;
        }
        Ok(())
    })
    .map_err(|error| crate::storage_errors::storage_error(R::CLASS.label(), &error))
}

fn corrupt(message: impl std::fmt::Display) -> StorageBackendError {
    StorageBackendError::backend(
        "named catalog tuple",
        SQLError::Routine {
            sqlstate: "XX001".into(),
            message: format!("invalid named catalog tuple: {message}"),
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

#[derive(Clone, Copy)]
pub(super) enum Family {
    Names,
    Heads,
    Rows,
}

impl Family {
    pub(super) const ALL: [Self; 3] = [Self::Names, Self::Heads, Self::Rows];

    pub(super) fn prefix<R: NamedRow>(self) -> String {
        match self {
            Self::Names => R::PREFIX.to_owned(),
            Self::Heads => tuples::head_prefix(R::CLASS),
            Self::Rows => tuples::row_prefix(R::CLASS),
        }
    }
}

struct Decoder<R: NamedRow> {
    rows: Registry<R>,
    oids: BudgetedMap<u32, ()>,
    names: BudgetedMap<[u8; 16], (tuples::PhysicalTuple, Produced<String>)>,
    heads: usize,
}

impl<R: NamedRow> Decoder<R> {
    fn new(memory: &MemoryBudget) -> Self {
        Self {
            rows: Registry::<R>::with_budget(memory),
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
        source: &StorageReadControl,
        invoking: &CancellationToken,
    ) -> StorageBackendResult<()> {
        let control = ProductionControl::new(source.memory(), source.cancellation(), invoking);
        control.check()?;
        match family {
            Family::Names => {
                let name = key
                    .strip_prefix(R::PREFIX)
                    .filter(|name| R::valid_name(name))
                    .ok_or_else(|| corrupt("invalid name index key"))?;
                let tuple: tuples::PhysicalTuple = serde_json::from_str(value).map_err(corrupt)?;
                tuple.validate(R::CLASS)?;
                let link = (tuple, control.copy_text(name)?);
                if self
                    .names
                    .insert(tuple.identity().object_id, link)?
                    .is_some()
                {
                    return Err(corrupt("multiple names refer to one object"));
                }
            }
            Family::Heads => {
                let head = tuples::read_head(key, value, R::CLASS)?;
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
                let (tuple, payload) = tuples::read_row(key, value, R::CLASS)?;
                self.read(tuple, payload, source, invoking)?;
            }
        }
        Ok(())
    }

    fn read(
        &mut self,
        tuple: tuples::PhysicalTuple,
        payload: &RawValue,
        source: &StorageReadControl,
        invoking: &CancellationToken,
    ) -> StorageBackendResult<()> {
        let control = ProductionControl::new(source.memory(), source.cancellation(), invoking);
        let (name, value) = named_record(payload, &control)?;
        let link = self.names.get(&tuple.identity().object_id);
        if !link.is_some_and(|(current, indexed_name)| *current == tuple && **indexed_name == *name)
        {
            return Err(corrupt("physical tuple differs from the name index"));
        }
        let oid = R::read(&mut self.rows, &name, value.get(), source, invoking)
            .map_err(|err| crate::storage_errors::catalog_read_error(R::CLASS.label(), err))?;
        check_tuple_oid(tuple, oid)?;
        if self.oids.insert(oid.get(), ())?.is_some() {
            return Err(corrupt("duplicate catalog OID"));
        }
        Ok(())
    }

    fn finish(self) -> StorageBackendResult<Registry<R>> {
        if self.heads != self.names.len() || self.rows.len() != self.names.len() {
            return Err(corrupt("name index has no matching head or physical tuple"));
        }
        Ok(self.rows)
    }
}

pub(super) fn restore<R: NamedRow>(
    catalog: &dyn CatalogFacade,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> StorageBackendResult<Registry<R>> {
    let control = StorageReadControl::new(memory, cancellation);
    let mut decoder = Decoder::<R>::new(memory);
    for family in Family::ALL {
        catalog.visit_metadata_with_prefix(&family.prefix::<R>(), &mut |key, value| {
            decoder.entry(family, key, value, &control, cancellation)
        })?;
    }
    decoder.finish()
}

pub struct NamedCatalogInput<R: NamedRow>(ImageDecoder<Registry<R>, StorageBackendError>);

impl<R: NamedRow> NamedCatalogInput<R> {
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
                let mut decoder = Decoder::<R>::new(retained.memory());
                for family in Family::ALL {
                    work.checkpoint().await?;
                    let mut input =
                        catalog.begin_metadata_input(&family.prefix::<R>(), limits, &retained)?;
                    loop {
                        work.checkpoint().await?;
                        match input.advance()? {
                            CatalogTextStep::Pending => (),
                            CatalogTextStep::Complete => break,
                            CatalogTextStep::Row(row) => {
                                decoder.entry(
                                    family,
                                    &row.name,
                                    &row.value,
                                    &retained,
                                    work.cancellation,
                                )?;
                            }
                        }
                    }
                }
                Ok(decoder.finish()?.into_mutation_budget(&mutations))
            },
        )?))
    }

    pub fn advance(&mut self, steps: usize) -> StorageBackendResult<Option<Registry<R>>> {
        self.0
            .advance(&mut std::io::empty(), ImageDecodeWindow { bytes: 1, steps })
    }
}
