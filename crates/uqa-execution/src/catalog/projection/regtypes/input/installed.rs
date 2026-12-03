//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Namespace lookup for objects installed in `pg_catalog`.

use super::{formatted, routine, CatalogContext, QualifiedNames};
use crate::catalog::{namespaces, security::schema::SchemaAclPrivilege};
use uqa_core::memory::ProductionControl;
use uqa_sql::{
    catalog::{collations::builtin_collation_oid, text_search::DEFAULT_PARSER_OID},
    SQLError,
};

#[derive(Clone, Copy)]
pub(in crate::catalog::projection) enum InstalledObject {
    Collation,
    TextSearchParser,
}

pub(in crate::catalog::projection) fn resolve(
    context: &CatalogContext<'_>,
    object: InstalledObject,
    input: &str,
    missing_schema_ok: bool,
    control: &ProductionControl<'_>,
) -> Result<i64, SQLError> {
    let names = uqa_sql::parse_regobject_name_with_control(input, control)?
        .ok_or_else(|| routine("42602", format_args!("invalid name syntax"), control))?;
    let (schema, local) = match names.as_slice() {
        [local] => (None, local),
        [schema, local] => (Some(schema.as_str()), local),
        [database, schema, local] if database == "uqa" => (Some(schema.as_str()), local),
        [_, _, _] => {
            return Err(formatted(
                format_args!(
                    "cross-database references are not implemented: {}",
                    QualifiedNames(&names)
                ),
                control,
                SQLError::Unsupported,
            ));
        }
        _ => {
            return Err(routine(
                "42601",
                format_args!(
                    "improper qualified name (too many dotted names): {}",
                    QualifiedNames(&names)
                ),
                control,
            ));
        }
    };
    let visible = match schema {
        Some(schema) => visible_in_schema(context, schema, missing_schema_ok, control)?,
        None => {
            let catalog = context.catalog.refreshed_catalog_snapshot()?;
            let resolution = context
                .session
                .relation_name_resolution_with_control(control)?;
            namespaces::current_schema_names_with_control(
                &catalog,
                &resolution,
                &resolution.current_user,
                true,
                control,
            )?
            .iter()
            .any(|schema| schema == "pg_catalog")
        }
    };
    if visible {
        let oid = match object {
            InstalledObject::Collation => builtin_collation_oid(local),
            InstalledObject::TextSearchParser => (local == "default").then_some(DEFAULT_PARSER_OID),
        };
        if let Some(oid) = oid {
            return Ok(oid);
        }
    }
    let name = QualifiedNames(&names);
    Err(match object {
        InstalledObject::Collation => routine(
            "42704",
            format_args!("collation \"{name}\" for encoding \"UTF8\" does not exist"),
            control,
        ),
        InstalledObject::TextSearchParser => routine(
            "42704",
            format_args!("text search parser \"{name}\" does not exist"),
            control,
        ),
    })
}

fn visible_in_schema(
    context: &CatalogContext<'_>,
    schema: &str,
    missing_ok: bool,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    let resolution = context
        .session
        .relation_name_resolution_with_control(control)?;
    if schema == "pg_temp" && resolution.temporary_namespace_allocated {
        return Ok(false);
    }
    let allocated =
        schema != resolution.temporary_schema || resolution.temporary_namespace_allocated;
    let catalog = context.catalog_read_view();
    if allocated
        && namespaces::namespace_schema_exists(&catalog, &resolution.temporary_schema, schema)
    {
        namespaces::require_schema_privilege_with_control(
            &catalog,
            &resolution.temporary_schema,
            schema,
            &resolution.current_user,
            SchemaAclPrivilege::Usage,
            control,
        )?;
    } else if !missing_ok {
        return Err(routine(
            "3F000",
            format_args!("schema \"{schema}\" does not exist"),
            control,
        ));
    }
    Ok(schema == "pg_catalog")
}
