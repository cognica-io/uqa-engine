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
use uqa_execution::catalog::identity::tuple_heap::restoration::restore_address;
use uqa_sql::{
    ast::ColumnDef,
    catalog::{relation_attributes::DroppedAttribute, security::BoundTableSecurity},
};
use uqa_storage::{
    catalog::relation_acl::RelationAclTuple, read_control::StorageReadControl, StorageBackendError,
    StorageBackendResult,
};

pub(super) struct RelationCatalogUpgrade {
    source: Relations,
    after: Option<Budgeted<RelationIdentity>>,
    slot: Option<usize>,
    pub(super) changed: bool,
}

#[derive(Clone, Copy)]
enum Relations {
    Tables,
    Views,
    ForeignTables,
}

impl RelationCatalogUpgrade {
    pub(super) fn new() -> Self {
        Self {
            source: Relations::Tables,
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
            Relations::Tables => engine
                .storage
                .tables
                .read()
                .first_from(bound)
                .map(|(name, _)| retain(name))
                .transpose()?,
            Relations::Views => engine
                .durable
                .views
                .read()
                .first_durable_key_from(bound)
                .map(retain)
                .transpose()?,
            Relations::ForeignTables => engine
                .durable
                .foreign_catalog
                .read()
                .tables()
                .first_durable_key_from(bound)
                .map(retain)
                .transpose()?,
        };
        self.after = next;
        if self.after.is_some() {
            self.slot = Some(0);
        } else {
            self.source = match self.source {
                Relations::Tables => Relations::Views,
                Relations::Views => Relations::ForeignTables,
                Relations::ForeignTables => return Ok(true),
            };
        }
        Ok(false)
    }
}

impl Relations {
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
            let kind = if column.is_some() {
                RelationTupleKind::Attribute
            } else {
                RelationTupleKind::Relation
            };
            let existing = security.tuple_locations.get(column);
            let location = restore_address(kind, existing, engine, None)?;
            if existing.is_some() {
                return Ok(Some(false));
            }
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
            let entry = RelationAclTuple::place_existing(
                acl,
                security.acl_revisions.get(column),
                location,
                control,
            )?;
            engine
                .storage
                .catalog
                .as_ref()
                .expect("private persistent catalog")
                .save_relation_acl(name, column, &entry)?;
            Ok(Some(true))
        };
        match self {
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
