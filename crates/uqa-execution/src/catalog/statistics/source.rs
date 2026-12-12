//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! CREATE binds the same physical relation and its public attributes that
//! definition display and catalog restoration later read by OID.

use super::StatisticsContext;
use crate::catalog::{projection, view::StoredViewKind, CatalogReadView};
use crate::row_locks::{
    binding::{bind_relation, RelationBinding},
    RelationLockMode,
};
use std::borrow::Cow;
use uqa_core::{memory::ProductionControl, RelationIdentity};
use uqa_sql::{
    ast::{ColumnDef, RelationPersistence},
    catalog::resolution::RelationKind,
    SQLError,
};

impl StatisticsContext<'_> {
    pub(super) fn bind_source(
        &self,
        requested: &str,
        control: &ProductionControl<'_>,
    ) -> Result<(RelationIdentity, RelationKind), SQLError> {
        let catalog = &self.authority.catalog;
        let binding = bind_relation(
            self.locks,
            RelationLockMode::ShareUpdateExclusive,
            false,
            || {
                let (name, kind) = catalog
                    .try_resolve_visible_relation_kind(requested)?
                    .ok_or_else(|| SQLError::UnknownTable(requested.into()))?;
                let identity =
                    RelationIdentity::from_legacy_name(&name).map_err(SQLError::Internal)?;
                let object_id = self
                    .relations
                    .relation_object_id_with_control(&name, control)?;
                Ok(Some(RelationBinding {
                    name,
                    object_id,
                    value: (identity, kind),
                }))
            },
            |binding| {
                let (identity, kind) = &binding.value;
                match kind {
                    RelationKind::Table
                    | RelationKind::MaterializedView
                    | RelationKind::ForeignTable => Ok(()),
                    _ => Err(SQLError::Diagnostic {
                        sqlstate: "42809".into(),
                        message: format!(
                            "cannot define statistics for relation \"{}\"",
                            identity.name
                        ),
                        detail: Some(
                            catalog
                                .bound_relation_catalog_kind(identity, *kind)?
                                .unsupported_detail()
                                .into(),
                        ),
                        hint: None,
                    }),
                }
            },
        )?;
        binding
            .map(|row| row.value)
            .ok_or_else(|| SQLError::UnknownTable(requested.into()))
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Source<'a> {
    Table(&'a crate::catalog::CatalogTableSnapshot),
    Foreign(&'a crate::catalog::foreign::StoredForeignTable),
    Materialized(&'a crate::catalog::view::StoredView),
}

impl<'a> Source<'a> {
    pub(crate) fn at(catalog: &'a CatalogReadView, name: &RelationIdentity) -> Option<Self> {
        let snapshot = catalog.snapshot();
        if let Some(table) = snapshot.tables.get(name) {
            return Some(Self::Table(table));
        }
        if let Some(table) = snapshot.definitions.foreign_tables.get(name) {
            return Some(Self::Foreign(table));
        }
        snapshot
            .definitions
            .views
            .get(name)
            .filter(|view| view.kind == StoredViewKind::Materialized)
            .map(Self::Materialized)
    }

    pub(crate) fn oid(self) -> u32 {
        match self {
            Self::Table(table) => table.catalog_oids.relation,
            Self::Foreign(table) => table.relation_oids().relation,
            Self::Materialized(view) => view.relation_oids().relation,
        }
    }

    pub(crate) fn temporary(self) -> bool {
        let persistence = match self {
            Self::Table(table) => table.persistence,
            Self::Foreign(table) => table.persistence,
            Self::Materialized(view) => view.persistence,
        };
        persistence == RelationPersistence::Temporary
    }

    pub(crate) fn columns(self) -> Result<Cow<'a, [ColumnDef]>, SQLError> {
        Ok(match self {
            Self::Table(table) => Cow::Borrowed(&table.columns),
            Self::Foreign(table) => Cow::Borrowed(&table.columns),
            Self::Materialized(view) => Cow::Owned(projection::view_schema_columns(
                &view.materialized_schema()?,
            )),
        })
    }
}
