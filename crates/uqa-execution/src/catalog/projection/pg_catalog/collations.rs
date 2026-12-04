//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Project collation provider declarations into `pg_catalog.pg_collation` rows.

use super::super::helpers::rows::{bool_value, int_value, row, str_value};
use uqa_core::{memory::ProductionControl, Value};
use uqa_sql::{
    catalog::collations::{CollationDefinition, CollationLocale},
    ResultRow,
};

pub(in crate::catalog::projection) fn build_pg_collation(
    catalog: &crate::catalog::CatalogReadView,
) -> Vec<ResultRow> {
    catalog
        .snapshot()
        .definitions
        .collation_definitions
        .collations()
        .map(|entry| {
            collation_row(
                entry.oid,
                entry.name,
                super::super::schema_object_oid(catalog, entry.schema),
                entry.owner.oid,
                &entry.definition,
            )
        })
        .collect()
}

pub(crate) fn actual_version(
    catalog: &crate::catalog::context::CatalogContext<'_>,
    arguments: &[Value],
    control: &ProductionControl<'_>,
) -> Result<Value, uqa_sql::SQLError> {
    let Some(oid) =
        super::super::helpers::oids::oid_argument("pg_collation_actual_version", arguments)?
    else {
        return Ok(Value::Null);
    };
    let view = catalog.catalog.refreshed_catalog_snapshot()?;
    let entry = u32::try_from(oid)
        .ok()
        .and_then(|oid| {
            view.snapshot()
                .definitions
                .collation_definitions
                .collation(oid)
        })
        .ok_or_else(|| uqa_sql::SQLError::Diagnostic {
            sqlstate: "42704".into(),
            message: format!("collation with OID {oid} does not exist"),
            detail: None,
            hint: None,
        })?;
    Ok(entry
        .definition
        .actual_version(control)?
        .map_or(Value::Null, str_value))
}

fn collation_row<S: AsRef<str>>(
    oid: u32,
    name: &str,
    namespace: i64,
    owner: i64,
    definition: &CollationDefinition<S>,
) -> ResultRow {
    let (collate, ctype, locale, rules) = match &definition.locale {
        CollationLocale::DatabaseDefault => (None, None, None, None),
        CollationLocale::Builtin(locale) => (None, None, Some(locale.as_ref()), None),
        CollationLocale::Libc { collate, ctype } => {
            (Some(collate.as_ref()), Some(ctype.as_ref()), None, None)
        }
        CollationLocale::ICU { locale, rules } => (
            None,
            None,
            Some(locale.as_ref()),
            rules.as_ref().map(AsRef::as_ref),
        ),
    };
    let text = |value: Option<&str>| value.map_or(Value::Null, str_value);
    row([
        ("oid", int_value(i64::from(oid))),
        ("collname", str_value(name)),
        ("collnamespace", int_value(namespace)),
        ("collowner", int_value(owner)),
        ("collprovider", str_value(definition.locale.provider_code())),
        ("collisdeterministic", bool_value(definition.deterministic)),
        ("collencoding", int_value(i64::from(definition.encoding))),
        ("collcollate", text(collate)),
        ("collctype", text(ctype)),
        ("colllocale", text(locale)),
        ("collicurules", text(rules)),
        (
            "collversion",
            text(definition.version.as_ref().map(AsRef::as_ref)),
        ),
    ])
}
