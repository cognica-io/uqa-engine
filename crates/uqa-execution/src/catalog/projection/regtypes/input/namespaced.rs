//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Search-path resolution for collations and text search objects.

use super::{object_name, routine, CatalogContext, QualifiedNames};
use crate::catalog::{
    namespaces, security::schema::SchemaACLPrivilege, CatalogReadView, RelationNameResolution,
};
use crate::row_locks::{
    shared_objects::{SharedCatalogLock, SharedObjectLockSession},
    RelationLockMode,
};
use uqa_core::memory::ProductionControl;
use uqa_sql::{catalog::text_search::DEFAULT_PARSER, SQLError};

#[derive(Clone, Copy)]
pub(crate) enum NamespacedObject {
    Collation,
    Statistics,
    Parser,
    Dictionary,
    Configuration,
}

impl From<uqa_sql::ast::TextSearchObjectKind> for NamespacedObject {
    fn from(kind: uqa_sql::ast::TextSearchObjectKind) -> Self {
        match kind {
            uqa_sql::ast::TextSearchObjectKind::Configuration => Self::Configuration,
            uqa_sql::ast::TextSearchObjectKind::Dictionary => Self::Dictionary,
        }
    }
}

impl NamespacedObject {
    fn class_id(self) -> u32 {
        use uqa_sql::catalog::dependencies::{
            COLLATION_CLASS, TEXT_SEARCH_CONFIG_CLASS, TEXT_SEARCH_DICTIONARY_CLASS,
            TEXT_SEARCH_PARSER_CLASS,
        };
        match self {
            Self::Collation => COLLATION_CLASS,
            Self::Statistics => uqa_sql::catalog::dependencies::STATISTIC_EXT_CLASS,
            Self::Parser => TEXT_SEARCH_PARSER_CLASS,
            Self::Configuration => TEXT_SEARCH_CONFIG_CLASS,
            Self::Dictionary => TEXT_SEARCH_DICTIONARY_CLASS,
        }
    }

    pub(crate) fn lock_name(
        self,
        locks: &dyn SharedObjectLockSession,
        qualified: &str,
    ) -> Result<(), SQLError> {
        let guard = locks.acquire_shared_catalog(
            SharedCatalogLock::Name {
                class_id: self.class_id(),
                name: qualified,
            },
            RelationLockMode::AccessExclusive,
        )?;
        locks.refresh_shared_catalog()?;
        guard.retain();
        Ok(())
    }

    pub(crate) fn lock_oid(
        self,
        locks: &dyn SharedObjectLockSession,
        oid: u32,
        mode: RelationLockMode,
    ) -> Result<crate::row_locks::ScopedRelationLock<'_>, SQLError> {
        let guard = locks.acquire_shared_catalog(
            SharedCatalogLock::Object {
                class_id: self.class_id(),
                oid,
            },
            mode,
        )?;
        locks.refresh_shared_catalog()?;
        Ok(guard)
    }

    pub(crate) fn lock(
        self,
        catalog: &CatalogContext<'_>,
        locks: &dyn SharedObjectLockSession,
        name: &[String],
        mode: RelationLockMode,
        control: &ProductionControl<'_>,
    ) -> Result<u32, SQLError> {
        loop {
            let oid = self.require_oid(catalog, name, control)?;
            let guard = self.lock_oid(locks, oid, mode)?;
            if self.require_oid(catalog, name, control)? == oid {
                guard.retain();
                return Ok(oid);
            }
        }
    }

    pub(crate) fn require_oid(
        self,
        catalog: &CatalogContext<'_>,
        name: &[String],
        control: &ProductionControl<'_>,
    ) -> Result<u32, SQLError> {
        let oid = self.require(catalog, name, false, control)?;
        u32::try_from(oid).map_err(|_| SQLError::Internal("invalid namespaced catalog OID".into()))
    }

    pub(crate) fn missing(self, names: &[String], control: &ProductionControl<'_>) -> SQLError {
        let name = QualifiedNames(names);
        let kind = match self {
            Self::Collation => {
                return routine(
                    "42704",
                    format_args!("collation \"{name}\" for encoding \"UTF8\" does not exist"),
                    control,
                )
            }
            Self::Statistics => "statistics object",
            Self::Parser => "text search parser",
            Self::Dictionary => "text search dictionary",
            Self::Configuration => "text search configuration",
        };
        routine(
            "42704",
            format_args!("{kind} \"{name}\" does not exist"),
            control,
        )
    }

    fn in_schema(
        self,
        catalog: &CatalogReadView,
        schema: &str,
        name: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Option<i64>, SQLError> {
        let oid = match self {
            Self::Statistics => catalog
                .snapshot()
                .definitions
                .statistics_objects
                .get(&uqa_core::RelationIdentity::new(schema, name))
                .map(|row| i64::from(row.oid.get())),
            Self::Collation => catalog
                .snapshot()
                .definitions
                .collation_definitions
                .collation_named(schema, name, control)?
                .map(|entry| i64::from(entry.oid)),
            Self::Configuration | Self::Dictionary => {
                let kind = if matches!(self, Self::Configuration) {
                    uqa_sql::ast::TextSearchObjectKind::Configuration
                } else {
                    uqa_sql::ast::TextSearchObjectKind::Dictionary
                };
                catalog
                    .snapshot()
                    .definitions
                    .text_search_definitions
                    .named_oid(kind, schema, name, control)?
                    .map(i64::from)
            }
            Self::Parser => (schema == uqa_sql::catalog::PG_CATALOG_SCHEMA
                && name == DEFAULT_PARSER.name)
                .then_some(i64::from(DEFAULT_PARSER.oid)),
        };
        Ok(oid)
    }

    pub(crate) fn lookup(
        self,
        context: &CatalogContext<'_>,
        names: &[String],
        missing_schema_ok: bool,
        control: &ProductionControl<'_>,
    ) -> Result<Option<i64>, SQLError> {
        let (qualified, local) = split_name(names, control)?;
        let resolution = context
            .session
            .relation_name_resolution_with_control(control)?;
        let catalog = context.catalog.refreshed_catalog_snapshot()?;
        if qualified.is_some() {
            let Some(schema) =
                explicit_schema(&catalog, &resolution, qualified, missing_schema_ok, control)?
            else {
                return Ok(None);
            };
            return self.in_schema(&catalog, schema, local, control);
        }
        first_visible_oid(&catalog, &resolution, control, |schema| {
            self.in_schema(&catalog, schema, local, control)
        })
    }

    pub(crate) fn require(
        self,
        context: &CatalogContext<'_>,
        names: &[String],
        missing_schema_ok: bool,
        control: &ProductionControl<'_>,
    ) -> Result<i64, SQLError> {
        self.lookup(context, names, missing_schema_ok, control)?
            .ok_or_else(|| self.missing(names, control))
    }
}

pub(in crate::catalog::projection) fn first_visible_oid<T>(
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    control: &ProductionControl<'_>,
    mut lookup: impl FnMut(&str) -> Result<Option<T>, SQLError>,
) -> Result<Option<T>, SQLError> {
    let path = namespaces::current_schema_names_with_control(
        catalog,
        resolution,
        &resolution.current_user,
        true,
        control,
    )?;
    for schema in object_search_path(&path, &resolution.temporary_schema) {
        if let Some(oid) = lookup(schema)? {
            return Ok(Some(oid));
        }
    }
    Ok(None)
}

pub(in crate::catalog::projection::regtypes) fn object_search_path<'a>(
    path: &'a [String],
    temporary_schema: &'a str,
) -> impl Iterator<Item = &'a str> {
    path.iter()
        .map(String::as_str)
        .filter(move |schema| *schema != temporary_schema)
}

pub(crate) fn split_name<'a>(
    names: &'a [String],
    control: &ProductionControl<'_>,
) -> Result<(Option<&'a str>, &'a str), SQLError> {
    let names = match names {
        [database, _, _] if database == uqa_sql::catalog::DATABASE_NAME => &names[1..],
        _ => names,
    };
    object_name(names, control)
}

pub(in crate::catalog::projection) fn resolve(
    context: &CatalogContext<'_>,
    object: NamespacedObject,
    input: &str,
    missing_schema_ok: bool,
    control: &ProductionControl<'_>,
) -> Result<i64, SQLError> {
    let names = uqa_sql::parse_regobject_name_with_control(input, control)?
        .ok_or_else(|| routine("42602", format_args!("invalid name syntax"), control))?;
    object.require(context, &names, missing_schema_ok, control)
}

/// A required namespace reports the missing schema before looking up its object.
/// Regclass and other soft namespace lookups report absence to their caller instead.
pub(in crate::catalog::projection) fn explicit_schema<'a>(
    catalog: &CatalogReadView,
    resolution: &'a RelationNameResolution,
    qualified: Option<&'a str>,
    missing_schema_ok: bool,
    control: &ProductionControl<'_>,
) -> Result<Option<&'a str>, SQLError> {
    let Some(requested) = qualified else {
        return Ok(None);
    };
    let temporary = &resolution.temporary_schema;
    let schema = if requested == uqa_sql::catalog::temporary_namespace::TEMPORARY_SCHEMA_ALIAS {
        temporary.as_str()
    } else {
        requested
    };
    let exists = if schema == temporary {
        resolution.temporary_namespace_allocated
    } else {
        catalog.read_namespace_exists(temporary, schema)?
    };
    if exists {
        namespaces::require_schema_privilege_with_control(
            catalog,
            temporary,
            schema,
            &resolution.current_user,
            SchemaACLPrivilege::Usage,
            control,
        )?;
        return Ok(Some(schema));
    }
    if missing_schema_ok {
        return Ok(None);
    }
    Err(routine(
        "3F000",
        format_args!("schema \"{requested}\" does not exist"),
        control,
    ))
}
