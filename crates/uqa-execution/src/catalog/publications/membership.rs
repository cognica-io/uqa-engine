//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve the applicable publication and its declared member in one catalog snapshot.

use super::members::schema_oid;
use crate::catalog::{CatalogReadView, CatalogTableSnapshot};
use uqa_core::RelationIdentity;
use uqa_sql::{
    ast::{ColumnDef, GeneratedColumnKind, RelationPersistence},
    catalog::publications::{PublishedTable, StoredPublication},
    semantics::partition::{partition_lineage, partition_parent},
    SQLError,
};

pub(crate) fn publishable(table: &CatalogTableSnapshot) -> bool {
    table.persistence == RelationPersistence::Permanent
}

#[derive(Clone, Copy)]
pub(crate) struct Membership<'a> {
    pub publication: &'a StoredPublication,
    pub declared: Option<&'a PublishedTable>,
}

impl Membership<'_> {
    pub fn publishes_column(self, column: &ColumnDef, number: i16) -> bool {
        if let Some(selected) = self.declared.filter(|t| !t.columns.is_empty()) {
            return selected.columns.binary_search(&number).is_ok();
        }
        column.generated.as_ref().is_none_or(|g| {
            g.kind == GeneratedColumnKind::Stored && self.publication.stored_generated
        })
    }
}

pub(crate) fn direct<'a>(
    catalog: &CatalogReadView,
    name: &RelationIdentity,
    table: &CatalogTableSnapshot,
    publication: &'a StoredPublication,
) -> Result<Option<Membership<'a>>, SQLError> {
    if !publishable(table) {
        return Ok(None);
    }
    let declared = if publication.all_tables
        || !publication.schemas.is_empty()
            && publication
                .schemas
                .binary_search_by_key(&schema_oid(catalog, &name.schema)?, |s| s.namespace)
                .is_ok()
    {
        None
    } else if let Some(i) = publication.table_index(table.catalog_oids.relation) {
        Some(&publication.tables[i])
    } else {
        return Ok(None);
    };
    Ok(Some(Membership {
        publication,
        declared,
    }))
}

pub(crate) fn ancestors(
    catalog: &CatalogReadView,
    name: &RelationIdentity,
) -> Result<Vec<RelationIdentity>, SQLError> {
    let lineage = partition_lineage(name.qualified_name(), |current| {
        let key = RelationIdentity::from_legacy_name(current).map_err(SQLError::Internal)?;
        let table = catalog
            .snapshot()
            .tables
            .get(&key)
            .ok_or_else(|| SQLError::UnknownTable(current.into()))?;
        partition_parent(&table.hierarchy)
    })?;
    lineage
        .into_iter()
        .skip(1)
        .map(|r| RelationIdentity::from_legacy_name(&r).map_err(SQLError::Internal))
        .collect()
}

pub(crate) fn effective<'a>(
    catalog: &CatalogReadView,
    name: &RelationIdentity,
    table: &CatalogTableSnapshot,
    publication: &'a StoredPublication,
) -> Result<Option<Membership<'a>>, SQLError> {
    if !publishable(table) || table.hierarchy.partition_spec.is_some() && !publication.via_root {
        return Ok(None);
    }
    Ok(
        output(catalog, name, table, publication)?.and_then(|(selected, member)| {
            (selected.catalog_oids.relation == table.catalog_oids.relation).then_some(member)
        }),
    )
}

/// All leaves contribute to a published root. The highest selected ancestor supplies the filter and attributes.
pub(super) fn output<'t, 'p>(
    catalog: &'t CatalogReadView,
    name: &RelationIdentity,
    table: &'t CatalogTableSnapshot,
    publication: &'p StoredPublication,
) -> Result<Option<(&'t CatalogTableSnapshot, Membership<'p>)>, SQLError> {
    let own = direct(catalog, name, table, publication)?;
    if table.hierarchy.is_partition() {
        for parent in ancestors(catalog, name)?.into_iter().rev() {
            let parent_table = catalog
                .snapshot()
                .tables
                .get(&parent)
                .ok_or_else(|| SQLError::UnknownTable(parent.qualified_name()))?;
            if let Some(inherited) = direct(catalog, &parent, parent_table, publication)? {
                return Ok(Some(if publication.via_root {
                    (parent_table, inherited)
                } else {
                    (
                        table,
                        own.unwrap_or(Membership {
                            publication,
                            declared: None,
                        }),
                    )
                }));
            }
        }
    }
    Ok(own.map(|member| (table, member)))
}
