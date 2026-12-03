//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Place one predecessor catalog row per step under the private storage upgrade transaction.

use super::retain_relation;
use crate::Engine;
use std::{borrow::Cow, ops::Bound};
use uqa_core::{catalog_acl::RelationTupleKind, memory::Budgeted, RelationIdentity};
use uqa_execution::catalog::identity::tuple_heap::RelationTupleAllocator;
use uqa_sql::{
    ast::ColumnDef,
    catalog::{relation_attributes::DroppedAttribute, security::BoundTableSecurity},
};
use uqa_storage::{
    catalog::relation_acl::StoredRelationTuple, read_control::StorageReadControl,
    StorageBackendError, StorageBackendResult,
};

pub(super) struct RelationCatalogUpgrade {
    source: CatalogSource,
    after: Option<Budgeted<RelationIdentity>>,
    slot: Option<usize>,
    pub(super) changed: bool,
}

#[derive(Clone, Copy)]
enum CatalogSource {
    Tables,
    Views,
    ForeignTables,
    SystemRelations,
}

impl RelationCatalogUpgrade {
    pub(super) fn new() -> Self {
        Self {
            source: CatalogSource::Tables,
            after: None,
            slot: None,
            changed: false,
        }
    }

    pub(super) fn advance(
        &mut self,
        engine: &Engine,
        control: &StorageReadControl,
    ) -> StorageBackendResult<bool> {
        control.check()?;
        if let Some(index) = self.slot {
            let name = self
                .after
                .as_deref()
                .expect("selected predecessor relation");
            let changed = self.source.place(engine, name, index, control)?;
            self.slot = changed.map(|_| index + 1);
            self.changed |= changed.unwrap_or(false);
            return Ok(false);
        }
        let bound = self
            .after
            .as_deref()
            .map_or(Bound::Unbounded, Bound::Excluded);
        let retain = |name: &RelationIdentity| retain_relation(name, control);
        let next = match self.source {
            CatalogSource::Tables => engine
                .storage
                .tables
                .read()
                .first_from(bound)
                .map(|(name, _)| retain(name))
                .transpose()?,
            CatalogSource::Views => engine
                .durable
                .views
                .read()
                .first_durable_key_from(bound)
                .map(retain)
                .transpose()?,
            CatalogSource::ForeignTables => engine
                .durable
                .foreign_catalog
                .read()
                .tables()
                .first_durable_key_from(bound)
                .map(retain)
                .transpose()?,
            CatalogSource::SystemRelations => engine
                .durable
                .system_relation_security
                .read()
                .first_durable_key_from(bound)
                .map(retain)
                .transpose()?,
        };
        self.after = next;
        if self.after.is_some() {
            self.slot = Some(0);
        } else {
            self.source = match self.source {
                CatalogSource::Tables => CatalogSource::Views,
                CatalogSource::Views => CatalogSource::ForeignTables,
                CatalogSource::ForeignTables => CatalogSource::SystemRelations,
                CatalogSource::SystemRelations => return Ok(true),
            };
        }
        Ok(false)
    }
}

impl CatalogSource {
    fn place(
        self,
        engine: &Engine,
        name: &RelationIdentity,
        index: usize,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<bool>> {
        let missing = || {
            StorageBackendError::Other("relation disappeared during private catalog upgrade".into())
        };
        let apply = |security: &BoundTableSecurity, attribute: Option<Cow<'_, str>>| {
            if index != 0 && attribute.is_none() {
                return Ok(None);
            }
            let column = attribute.as_deref();
            let Some(location) =
                missing_location(engine, column, security.tuple_locations.get(column))?
            else {
                return Ok(Some(false));
            };
            let acl = column.map_or_else(
                || security.acl.as_deref(),
                |column| {
                    Some(
                        security
                            .column_acls
                            .get(column)
                            .map_or(&[][..], Vec::as_slice),
                    )
                },
            );
            let entry = StoredRelationTuple::place_existing(
                acl,
                security.acl_revisions.get(column),
                location,
                control,
            )?;
            let catalog = engine
                .storage
                .catalog
                .as_deref()
                .expect("private persistent catalog");
            entry.persist(catalog, name, column)?;
            Ok(Some(true))
        };
        match self {
            Self::SystemRelations => place_system_entry(engine, name, index),
            Self::Tables => {
                let tables = engine.storage.tables.read();
                let table = tables.get(name).ok_or_else(missing)?;
                let columns = table.columns.read();
                let dropped = table.dropped_attributes.read();
                let security = table.security.read();
                apply(&security, attribute_name(index, &columns, &dropped))
            }
            Self::Views => {
                let views = engine.durable.views.read();
                let view = views.get(name).ok_or_else(missing)?;
                let attribute = index
                    .checked_sub(1)
                    .and_then(|i| view.output_columns.as_ref()?.get(i))
                    .map(|name| Cow::Borrowed(name.as_str()));
                apply(&view.security, attribute)
            }
            Self::ForeignTables => {
                let foreign = engine.durable.foreign_catalog.read();
                let table = foreign.tables().get(name).ok_or_else(missing)?;
                let security = foreign.security().get(name).ok_or_else(missing)?;
                apply(
                    security,
                    attribute_name(index, &table.columns, &table.dropped_attributes),
                )
            }
        }
    }
}

fn missing_location(
    engine: &Engine,
    column: Option<&str>,
    existing: Option<uqa_core::TupleLocation>,
) -> StorageBackendResult<Option<uqa_core::TupleLocation>> {
    match existing {
        Some(address) if address.block() == 0 => Err(StorageBackendError::Other(
            "stored declaration in the bootstrap block".into(),
        )),
        Some(_) => Ok(None),
        None => engine
            .allocate_relation_tuple(RelationTupleKind::for_column(column))
            .map(Some),
    }
}

fn place_system_entry(
    engine: &Engine,
    name: &RelationIdentity,
    index: usize,
) -> StorageBackendResult<Option<bool>> {
    use uqa_sql::catalog::{BootstrapRelationTuple, SystemRelation};
    let relation = SystemRelation::at(&name.schema, &name.name).ok_or_else(|| {
        StorageBackendError::Other("unrecognized system relation authority".into())
    })?;
    let column = if index == 0 {
        None
    } else {
        let bootstrap =
            BootstrapRelationTuple::for_oid(relation.oid()).expect("built-in definition");
        let Some(name) = bootstrap.attribute_name(index - 1) else {
            return Ok(None);
        };
        Some(name)
    };
    let registry = engine.durable.system_relation_security.read();
    let Some(entry) = registry
        .get(name)
        .and_then(|security| security.entry(column))
    else {
        return Ok(Some(false));
    };
    let Some(location) = missing_location(engine, column, entry.location)? else {
        return Ok(Some(false));
    };
    let catalog = engine
        .storage
        .catalog
        .as_deref()
        .expect("persistent catalog");
    uqa_execution::catalog::security::system_relations::persist_predecessor_location(
        catalog, relation, column, entry, location,
    )?;
    Ok(Some(true))
}

fn attribute_name<'a>(
    slot: usize,
    columns: &'a [ColumnDef],
    dropped: &[DroppedAttribute],
) -> Option<Cow<'a, str>> {
    let index = slot.checked_sub(1)?;
    if let Some(column) = columns.get(index) {
        Some(Cow::Borrowed(&column.name))
    } else {
        dropped
            .get(index - columns.len())
            .map(|slot| Cow::Owned(slot.name()))
    }
}
