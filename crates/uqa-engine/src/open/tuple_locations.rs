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
        Self::for_format(
            catalog.get_metadata(FORMAT_KEY)?.as_deref(),
            catalog.get_metadata(RELATION_FORMAT)?.as_deref(),
            if catalog.transaction_model().is_versioned() {
                TupleMigrationRead::Controlled
            } else {
                TupleMigrationRead::Serialized
            },
        )
    }

    #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
    pub(crate) fn for_restore(
        catalog: &dyn CatalogFacade,
        limits: uqa_storage::catalog::input::CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<Self>> {
        let format = catalog.get_metadata_with_control(FORMAT_KEY, limits, control)?;
        let relations = catalog.get_metadata_with_control(RELATION_FORMAT, limits, control)?;
        Self::for_format(
            format.as_ref().map(|value| value.as_str()),
            relations.as_ref().map(|value| value.as_str()),
            TupleMigrationRead::Controlled,
        )
    }

    fn for_format(
        format: Option<&str>,
        relations: Option<&str>,
        read: TupleMigrationRead,
    ) -> StorageBackendResult<Option<Self>> {
        let needs_upgrade = |format| match format {
            Some("1") => Ok(false),
            None => Ok(true),
            Some(_) => Err(StorageBackendError::Other(
                "unsupported tuple location format".into(),
            )),
        };
        let documents = needs_upgrade(format)?;
        let relations = needs_upgrade(relations)?.then(RelationCatalogUpgrade::new);
        Ok((documents || relations.is_some()).then_some(Self {
            read,
            documents,
            relations,
            after: None,
            current: None,
        }))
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
        let tables = engine.storage.tables.read();
        let bound = self
            .after
            .as_deref()
            .map_or(Bound::Unbounded, Bound::Excluded);
        let Some((name, table)) = tables.first_from(bound) else {
            drop(tables);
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
        self.after = Some(retain_relation(name, control)?);
        self.current = Some((
            Arc::clone(table),
            TupleLocationMigration::new(table.storage_generation(), self.read, control),
        ));
        Ok(false)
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
