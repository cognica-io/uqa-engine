//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Available packages are host deployments. Installed objects belong to the catalog snapshot.

use uqa_core::{catalog_role::RoleIdentity, RelationIdentity, Value};
use uqa_sql::{
    catalog::{dependencies::EXTENSION_CLASS, relation_oids::RelationCatalogOids, VirtualRelation},
    ResultRow, SQLError,
};

use crate::catalog::CatalogReadView;

use super::super::helpers::{
    oids::namespace_oid,
    rows::{bool_value, catalog_array, catalog_ordinal, int_value, row, str_value},
};
use super::attributes::{attribute_column, pg_attribute_row};
use super::relations::pg_class_catalog_row;

const EXTENSION_ROW_TYPE: u32 = 10_074;
const EXTENSION_ARRAY_TYPE: u32 = 10_073;

pub fn build_pg_extension(catalog: &CatalogReadView) -> Vec<ResultRow> {
    catalog
        .snapshot()
        .definitions
        .packages
        .bootstrap()
        .map(|(installed, definition)| {
            let schema = definition
                .control
                .schema
                .as_deref()
                .expect("bootstrap schema");
            row([
                ("oid", int_value(i64::from(installed.oid))),
                ("extname", str_value(&definition.name)),
                ("extowner", int_value(RoleIdentity::BOOTSTRAP.oid)),
                ("extnamespace", int_value(namespace_oid(catalog, schema))),
                ("extrelocatable", bool_value(definition.control.relocatable)),
                ("extversion", str_value(&definition.default_version)),
                ("extconfig", Value::Null),
                ("extcondition", Value::Null),
            ])
        })
        .collect()
}

pub fn build_pg_available_extensions(catalog: &CatalogReadView) -> Vec<ResultRow> {
    catalog
        .snapshot()
        .definitions
        .packages
        .available()
        .map(|selected| {
            let extension = selected.definition();
            row([
                ("name", str_value(&extension.name)),
                ("default_version", str_value(&extension.default_version)),
                (
                    "installed_version",
                    selected
                        .bootstrap()
                        .map_or(Value::Null, |_| str_value(&extension.default_version)),
                ),
                (
                    "comment",
                    extension
                        .control
                        .comment
                        .as_ref()
                        .map_or(Value::Null, str_value),
                ),
            ])
        })
        .collect()
}

pub fn build_pg_available_extension_versions(
    catalog: &CatalogReadView,
) -> Result<Vec<ResultRow>, SQLError> {
    let mut rows = Vec::new();
    for selected in catalog.snapshot().definitions.packages.available() {
        let extension = selected.definition();
        for release in selected.available_versions() {
            let control = release.control;
            let requires = if control.requires.is_empty() {
                Value::Null
            } else {
                catalog_array(
                    control.requires.iter().map(str_value).collect(),
                    "pg_available_extension_versions.requires",
                )?
            };
            rows.push(row([
                ("name", str_value(&extension.name)),
                ("version", str_value(release.version)),
                (
                    "installed",
                    bool_value(
                        selected.bootstrap().is_some()
                            && extension.default_version == release.version,
                    ),
                ),
                ("superuser", bool_value(control.superuser)),
                ("trusted", bool_value(control.trusted)),
                ("relocatable", bool_value(control.relocatable)),
                (
                    "schema",
                    release
                        .initial
                        .schema
                        .as_ref()
                        .map_or(Value::Null, str_value),
                ),
                ("requires", requires),
                (
                    "comment",
                    release
                        .initial
                        .comment
                        .as_ref()
                        .map_or(Value::Null, str_value),
                ),
            ]));
        }
    }
    Ok(rows)
}

pub(in crate::catalog::projection) fn extension_class_row(catalog: &CatalogReadView) -> ResultRow {
    let relation = VirtualRelation::PgExtension;
    pg_class_catalog_row(
        catalog,
        relation.oid(),
        i64::from(EXTENSION_ROW_TYPE),
        relation.namespace(),
        relation.name(),
        "r",
        8,
        1.0,
        true,
        relation.is_shared_catalog(),
    )
}

pub(super) fn extension_attribute_rows() -> Result<Vec<ResultRow>, SQLError> {
    let relation = VirtualRelation::PgExtension;
    relation
        .schema()
        .into_iter()
        .enumerate()
        .map(|(index, (name, ty))| {
            Ok(pg_attribute_row(
                relation.oid(),
                catalog_ordinal(index, "pg_extension attribute")?,
                &attribute_column(
                    &name,
                    ty,
                    !matches!(name.as_str(), "extconfig" | "extcondition"),
                ),
            ))
        })
        .collect()
}

pub(super) fn type_oids() -> [i64; 2] {
    [
        i64::from(EXTENSION_ROW_TYPE),
        i64::from(EXTENSION_ARRAY_TYPE),
    ]
}

pub(super) fn extension_type_rows(catalog: &CatalogReadView) -> Vec<ResultRow> {
    let relation = VirtualRelation::PgExtension;
    let mut rows = Vec::new();
    super::row_types::append_rows(
        &mut rows,
        catalog,
        &RelationIdentity::new(relation.namespace(), relation.name()),
        RelationCatalogOids {
            relation: EXTENSION_CLASS,
            row_type: Some(EXTENSION_ROW_TYPE),
            array_type: Some(EXTENSION_ARRAY_TYPE),
            rule: None,
        },
        RoleIdentity::BOOTSTRAP,
        Some("_pg_extension"),
    );
    rows
}

#[cfg(test)]
mod tests;
