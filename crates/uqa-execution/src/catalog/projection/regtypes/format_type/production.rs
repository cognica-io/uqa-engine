//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Selected type display borrows immutable catalog definitions and admits only its projected names.

use super::super::type_names::{
    catalog_user_type_identity_with_control, catalog_user_type_name_with_control,
    CATALOG_NAMED_TYPES,
};
use crate::catalog::{context::CatalogContext, CatalogReadView};
use uqa_core::memory::{Produced, ProductionControl};
use uqa_sql::{
    ast::{UserTypeIdentity, UserTypeKind},
    ColumnType, SQLError,
};

pub fn format_type_name_with_control(
    context: &CatalogContext<'_>,
    ty: &ColumnType,
    control: &ProductionControl<'_>,
) -> Result<Produced<String>, SQLError> {
    control.check()?;
    let oid = uqa_sql::catalog::type_metadata::pg_type_oid(ty);
    if oid == 0 {
        return ty.regtype_name_with_control(control).map_err(Into::into);
    }
    let array = matches!(ty, ColumnType::Array(_));
    let mut scalar = ty;
    while let ColumnType::Array(element) = scalar {
        scalar = element;
    }
    let scalar_oid = uqa_sql::catalog::type_metadata::pg_type_oid(scalar);
    let builtin = uqa_sql::catalog::type_metadata::builtin_scalar_type(
        u32::try_from(scalar_oid).unwrap_or(0),
    );
    let selected;
    let catalog = context.catalog.refreshed_catalog_snapshot()?;
    let identity = match scalar {
        ColumnType::Shell(reference) => Some((UserTypeKind::Shell, reference.oid)),
        ColumnType::Enum(reference) => Some((UserTypeKind::Enum, reference.oid)),
        ColumnType::Composite(reference) => Some((UserTypeKind::Composite, reference.oid)),
        ColumnType::Domain { oid, .. } => Some((UserTypeKind::Domain, *oid)),
        ColumnType::DeclaredRange(reference) => Some((UserTypeKind::Range, reference.oid)),
        ColumnType::DeclaredMultirange(reference) => {
            Some((UserTypeKind::Multirange, reference.oid))
        }
        _ => None,
    };
    let scalar = if let Some((kind, oid)) = identity {
        selected = catalog_user_type_identity_with_control(
            &catalog,
            UserTypeIdentity {
                kind,
                oid,
                dimensions: 0,
            },
            control,
        )?;
        let Some(selected) = selected.as_deref() else {
            return control.copy_text("???").map_err(Into::into);
        };
        selected
    } else if let Some(builtin) = builtin {
        builtin
    } else {
        return control.copy_text("???").map_err(Into::into);
    };
    let (schema, name) = type_namespace(scalar);
    // format_type's SQL keyword spellings are independent of namespace shadowing and ignore declaration typmods.
    let keyword = matches!(
        scalar,
        ColumnType::Boolean
            | ColumnType::BigInteger
            | ColumnType::SmallInteger
            | ColumnType::Integer
            | ColumnType::Real
            | ColumnType::DoublePrecision
            | ColumnType::Bit(_)
            | ColumnType::Bpchar
            | ColumnType::Character(_)
            | ColumnType::Varchar(_)
            | ColumnType::Numeric { .. }
            | ColumnType::Time
            | ColumnType::TimeTz
            | ColumnType::Timestamp
            | ColumnType::TimestampTz
            | ColumnType::Interval
    );
    let output = if keyword {
        scalar.regtype_name_with_control(control)?
    } else {
        let local = if schema == uqa_sql::catalog::PG_CATALOG_SCHEMA {
            scalar.regtype_name_with_control(control)?
        } else {
            uqa_sql::expr::quote_ident_with_control(name, control)?
        };
        let resolution = context
            .session
            .relation_name_resolution_with_control(control)?;
        let names = crate::catalog::namespaces::current_schema_names_with_control(
            &catalog,
            &resolution,
            &context.current_role(),
            true,
            control,
        )?;
        let mut visible = false;
        for candidate in names.iter() {
            if name_exists(&catalog, candidate, name, control)? {
                visible = candidate == schema;
                break;
            }
        }
        let keyword_alias = if !visible && schema == uqa_sql::catalog::PG_CATALOG_SCHEMA {
            uqa_sql::parse_regtype_name_with_control(&local, control)?
                .is_some_and(|parsed| parsed.names == [uqa_sql::catalog::PG_CATALOG_SCHEMA, name])
        } else {
            false
        };
        if visible || keyword_alias {
            local
        } else {
            let schema = uqa_sql::expr::quote_ident_with_control(schema, control)?;
            control.format(format_args!("{}.{}", schema.as_str(), local.as_str()))?
        }
    };
    if array {
        control
            .format(format_args!("{}[]", output.as_str()))
            .map_err(Into::into)
    } else {
        Ok(output)
    }
}

fn name_exists(
    catalog: &CatalogReadView,
    schema: &str,
    name: &str,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    control.check()?;
    if schema == uqa_sql::catalog::PG_CATALOG_SCHEMA
        && uqa_sql::catalog::type_metadata::builtin_scalar_type_by_name(name).is_some()
    {
        return Ok(true);
    }
    for shell in catalog.shells() {
        control.check()?;
        if shell.identity.schema == schema && shell.identity.name == name {
            return Ok(true);
        }
    }
    for ty in CATALOG_NAMED_TYPES.iter() {
        control.check()?;
        if matches!(ty, ColumnType::Domain { schema: owner, name: local, .. } if owner == schema && local == name)
        {
            return Ok(true);
        }
    }
    Ok(catalog_user_type_name_with_control(catalog, schema, name, control)?.is_some())
}

fn type_namespace(scalar: &ColumnType) -> (&str, &str) {
    match scalar {
        ColumnType::Domain { schema, name, .. } => (schema.as_str(), name.as_str()),
        ColumnType::Shell(reference) => (reference.schema.as_str(), reference.name.as_str()),
        ColumnType::Enum(reference) => (reference.schema.as_str(), reference.name.as_str()),
        ColumnType::Composite(reference) => (reference.schema.as_str(), reference.name.as_str()),
        ColumnType::DeclaredRange(reference) | ColumnType::DeclaredMultirange(reference) => {
            (reference.schema.as_str(), reference.name.as_str())
        }
        _ => (
            uqa_sql::catalog::PG_CATALOG_SCHEMA,
            uqa_sql::catalog::type_metadata::builtin_type_name(scalar)
                .expect("implemented builtin type"),
        ),
    }
}
