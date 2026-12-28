//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! One catalog transaction assigns the missing locations of every predecessor table.

use crate::{Engine, TableState};
use std::{ops::Bound, sync::Arc};
use uqa_core::{
    memory::{Budgeted, MemoryError},
    RelationIdentity,
};
use uqa_storage::{
    document_store::{TupleLocationMigration, TupleMigrationRead},
    read_control::StorageReadControl,
    CatalogFacade, StorageBackendError, StorageBackendResult,
};

mod relation_catalogs;
use relation_catalogs::RelationCatalogUpgrade;

const RELATION_FORMAT: &str = "uqa.catalog.relation_tuple_locations";
const FORMAT_KEY: &str = "uqa.storage.tuple_locations";

pub(crate) struct CatalogTupleLocations {
    read: TupleMigrationRead,
    documents: bool,
    relations: Option<RelationCatalogUpgrade>,
    after: Option<Budgeted<RelationIdentity>>,
    current: Option<(Arc<TableState>, TupleLocationMigration)>,
}

impl CatalogTupleLocations {
    pub(crate) fn for_catalog(catalog: &dyn CatalogFacade) -> StorageBackendResult<Option<Self>> {
        let documents = needs_upgrade(catalog.get_metadata(FORMAT_KEY)?.as_deref())?;
        let relations = needs_upgrade(catalog.get_metadata(RELATION_FORMAT)?.as_deref())?
            .then(RelationCatalogUpgrade::new);
        Ok((documents || relations.is_some()).then_some(Self {
            read: migration_read(Some(catalog)),
            documents,
            relations,
            after: None,
            current: None,
        }))
    }

    #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
    pub(crate) fn validate_backup_format(
        catalog: &dyn CatalogFacade,
        limits: uqa_storage::catalog::input::CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<()> {
        for key in [FORMAT_KEY, RELATION_FORMAT] {
            let format = catalog.get_metadata_with_control(key, limits, control)?;
            if needs_upgrade(format.as_ref().map(|value| value.as_str()))? {
                return Err(StorageBackendError::Other(format!(
                    "missing tuple location format {key}"
                )));
            }
        }
        Ok(())
    }

    pub(crate) fn changed_catalog(&self) -> bool {
        self.relations
            .as_ref()
            .is_some_and(|relations| relations.changed)
    }

    pub(crate) fn advance(
        &mut self,
        engine: &Engine,
        control: &StorageReadControl,
    ) -> StorageBackendResult<bool> {
        control.check()?;
        if !self.documents {
            let Some(relations) = &mut self.relations else {
                return Ok(true);
            };
            if !relations.advance(engine, control)? {
                return Ok(false);
            }
            engine
                .storage
                .catalog
                .as_ref()
                .expect("persistent catalog")
                .set_metadata(RELATION_FORMAT, "1")?;
            return Ok(true);
        }
        if let Some((table, input)) = &mut self.current {
            if input.advance(table.document_store.write().as_mut(), control)? {
                if let (Some(catalog), Some(maximum)) = (
                    engine.serialized_tuple_catalog(table),
                    input.completed_maximum(),
                ) {
                    table
                        .document_id_namespace()
                        .seed_serialized_tuple_end(catalog, maximum)?;
                }
                self.current = None;
            }
            return Ok(false);
        }
        let Some(table) = next_table(engine, &mut self.after, control)? else {
            engine
                .storage
                .catalog
                .as_ref()
                .expect("persistent catalog")
                .set_metadata(FORMAT_KEY, "1")?;
            self.documents = false;
            self.after = None;
            return Ok(self.relations.is_none());
        };
        let migration = TupleLocationMigration::new(table.storage_generation(), self.read, control);
        self.current = Some((table, migration));
        Ok(false)
    }
}

/// Inspect one table identity or one header page per step. The candidate
/// remains private until its allocator and prepared owners are recovered.
#[derive(Default)]
pub(crate) struct TupleCreators {
    after: Option<Budgeted<RelationIdentity>>,
    table: Option<Arc<TableState>>,
    last: Option<uqa_core::DocId>,
    creators: uqa_execution::row_locks::RecoveredTransactionIDs,
}

impl TupleCreators {
    pub(crate) fn advance(
        &mut self,
        engine: &Engine,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<uqa_execution::row_locks::RecoveredTransactionIDs>> {
        control.check()?;
        if let Some(table) = &self.table {
            let read = migration_read(engine.storage.catalog.as_deref());
            self.last = read.visit_creators(
                table.document_store.read().as_ref(),
                self.last,
                control,
                |xid| self.creators.observe(xid),
            )?;
            if self.last.is_none() {
                self.table = None;
            }
            return Ok(None);
        }
        self.table = next_table(engine, &mut self.after, control)?;
        Ok(self.table.is_none().then_some(self.creators))
    }

    pub(super) fn read(
        engine: &Engine,
    ) -> Result<uqa_execution::row_locks::RecoveredTransactionIDs, uqa_sql::SQLError> {
        let mut input = Self::default();
        let control = engine.query_retention_control()?;
        loop {
            if let Some(ids) = input.advance(engine, &control).map_err(|error| {
                uqa_execution::storage_errors::storage_error("read tuple creators", &error)
            })? {
                return Ok(ids);
            }
        }
    }
}

fn migration_read(catalog: Option<&dyn CatalogFacade>) -> TupleMigrationRead {
    if catalog.is_some_and(|catalog| !catalog.transaction_model().is_versioned()) {
        TupleMigrationRead::Serialized
    } else {
        TupleMigrationRead::Controlled
    }
}

fn next_table(
    engine: &Engine,
    after: &mut Option<Budgeted<RelationIdentity>>,
    control: &StorageReadControl,
) -> StorageBackendResult<Option<Arc<TableState>>> {
    let tables = engine.storage.tables.read();
    let bound = after.as_deref().map_or(Bound::Unbounded, Bound::Excluded);
    let Some((name, table)) = tables.first_from(bound) else {
        return Ok(None);
    };
    *after = Some(retain_relation(name, control)?);
    Ok(Some(Arc::clone(table)))
}

fn needs_upgrade(format: Option<&str>) -> StorageBackendResult<bool> {
    match format {
        Some("1") => Ok(false),
        None => Ok(true),
        Some(_) => Err(StorageBackendError::Other(
            "unsupported tuple location format".into(),
        )),
    }
}

fn retain_relation(
    name: &RelationIdentity,
    control: &StorageReadControl,
) -> StorageBackendResult<Budgeted<RelationIdentity>> {
    let bytes = name
        .schema
        .len()
        .checked_add(name.name.len())
        .ok_or(MemoryError::SizeOverflow)?;
    let memory = control.memory().reserve(bytes)?;
    Ok(Budgeted::new(name.clone(), memory))
}
