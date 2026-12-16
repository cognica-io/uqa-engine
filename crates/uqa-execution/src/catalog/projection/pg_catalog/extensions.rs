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

fn installed_version<'a>(
    catalog: &'a CatalogReadView,
    selected: &'a uqa_sql::catalog::extensions::RegisteredExtension,
) -> Option<&'a str> {
    let extension = selected.definition();
    if selected.bootstrap().is_some() {
        return Some(&extension.default_version);
    }
    catalog
        .snapshot()
        .definitions
        .installed_extensions
        .get(extension.name.as_str())
        .map(|record| record.version.as_str())
}

pub fn build_pg_extension(catalog: &CatalogReadView) -> Result<Vec<ResultRow>, SQLError> {
    let definitions = &catalog.snapshot().definitions;
    let mut rows = Vec::new();
    for (installed, definition) in definitions.packages.bootstrap() {
        let schema = definition
            .control
            .schema
            .as_deref()
            .expect("bootstrap schema");
        rows.push(row([
            ("oid", int_value(i64::from(installed.oid))),
            ("extname", str_value(&definition.name)),
            ("extowner", int_value(RoleIdentity::BOOTSTRAP.oid)),
            ("extnamespace", int_value(namespace_oid(catalog, schema))),
            ("extrelocatable", bool_value(definition.control.relocatable)),
            ("extversion", str_value(&definition.default_version)),
            ("extconfig", Value::Null),
            ("extcondition", Value::Null),
        ]));
    }
    for (name, record) in definitions.installed_extensions.iter() {
        let (configuration, conditions) = if record.configuration.is_empty() {
            (Value::Null, Value::Null)
        } else {
            (
                catalog_array(
                    record
                        .configuration
                        .iter()
                        .map(|entry| int_value(i64::from(entry.relation.get())))
                        .collect(),
                    "pg_extension.extconfig",
                )?,
                catalog_array(
                    record
                        .configuration
                        .iter()
                        .map(|entry| str_value(&entry.condition))
                        .collect(),
                    "pg_extension.extcondition",
                )?,
            )
        };
        rows.push(row([
            ("oid", int_value(i64::from(record.oid.get()))),
            ("extname", str_value(name)),
            ("extowner", int_value(record.owner.oid)),
            ("extnamespace", int_value(i64::from(record.namespace.get()))),
            ("extrelocatable", bool_value(record.relocatable)),
            ("extversion", str_value(&record.version)),
            ("extconfig", configuration),
            ("extcondition", conditions),
        ]));
    }
    Ok(rows)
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
                    installed_version(catalog, selected).map_or(Value::Null, str_value),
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
                    bool_value(installed_version(catalog, selected) == Some(release.version)),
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

pub(crate) fn extension_rows(
    catalog: &CatalogReadView,
    operation: uqa_sql::catalog::record_function::CatalogRecord,
    arguments: &[(Option<String>, Value)],
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<crate::PhysicalProjectRows, SQLError> {
    use uqa_sql::catalog::record_function::CatalogRecord;
    control.check()?;
    let rows = match (operation, arguments) {
        (CatalogRecord::AvailableExtensions, []) => build_pg_available_extensions(catalog),
        (CatalogRecord::AvailableExtensionVersions, []) => {
            build_pg_available_extension_versions(catalog)?
        }
        (CatalogRecord::ExtensionUpdatePaths, [(_, Value::Str(name))]) => {
            let paths = catalog
                .snapshot()
                .definitions
                .packages
                .update_paths(name)
                .ok_or_else(|| crate::catalog::extensions::unavailable(name))?;
            let resources = control.capture();
            return Ok(crate::SQLRowStream::new(paths.map(
                move |(source, target, path)| {
                    resources.control().check()?;
                    Ok(crate::PhysicalRow::from_values(vec![
                        Value::Str(source),
                        Value::Str(target),
                        path.map_or(Value::Null, Value::Str),
                    ]))
                },
            )));
        }
        _ => {
            return Err(SQLError::TypeMismatch(format!(
                "invalid arguments for {}",
                operation.identity().name
            )))
        }
    };
    let names = operation.output_names();
    let resources = control.capture();
    Ok(crate::SQLRowStream::new(rows.into_iter().map(
        move |mut row| {
            resources.control().check()?;
            let values = names
                .iter()
                .map(|&name| {
                    row.remove(name).ok_or_else(|| {
                        SQLError::Internal(format!("missing extension output field {name}"))
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok(crate::PhysicalRow::from_values(values))
        },
    )))
}
