//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Relation and column identity use catalog attribute numbers, including dropped slots.

use super::super::{descriptions, RelationKind};
use super::{
    input, invalid, quote_ident, regtypes, CatalogContext, CatalogObjects, Identity, ObjectAddress,
    ProductionControl, SQLError, RELATION_CLASS,
};
use uqa_sql::schema::columns::SystemAttribute;

fn relation(objects: &CatalogObjects, oid: u32) -> Option<(RelationKind, &str, &str)> {
    if let Some(row) = objects.relation(oid) {
        return Some((row.kind, &row.identity.schema, &row.identity.name));
    }
    let row = descriptions::system_relation(oid)?;
    Some((row.relation_kind(), row.namespace(), row.name()))
}

pub(super) fn identify(
    objects: &CatalogObjects,
    object: ObjectAddress,
) -> Result<(&'static str, Option<Identity>), SQLError> {
    let Some((kind, schema, local)) = relation(objects, object.object_id) else {
        return Ok(("relation", None));
    };
    let mut names = vec![schema.to_owned(), local.to_owned()];
    let mut identity = format!("{}.{}", quote_ident(schema), quote_ident(local));
    let label = if object.sub_id == 0 {
        kind.description()
    } else {
        let label = kind.catalog_kind(false).column_description();
        let Some(field) = descriptions::column_name(objects, object.object_id, object.sub_id)
        else {
            return Ok((label, None));
        };
        identity.push('.');
        identity.push_str(&quote_ident(&field));
        names.push(field);
        label
    };
    Ok((
        label,
        Some(Identity {
            schema: Some(schema.into()),
            name: Some(local.into()),
            identity,
            names,
            arguments: Vec::new(),
        }),
    ))
}

fn column_number(
    objects: &CatalogObjects,
    oid: u32,
    kind: RelationKind,
    field: &str,
) -> Option<i32> {
    if kind.has_system_columns() {
        if let Some(attribute) = SystemAttribute::from_name(field) {
            return Some(i32::from(attribute as i16));
        }
    }
    if let Some(row) = objects.relation(oid) {
        return row.column_number(field);
    }
    descriptions::system_relation(oid)?
        .column_names()
        .iter()
        .position(|name| name == field)
        .and_then(|n| i32::try_from(n + 1).ok())
}

pub(super) fn lookup(
    context: &CatalogContext<'_>,
    kind: &str,
    names: &[String],
    control: &ProductionControl<'_>,
) -> Result<ObjectAddress, SQLError> {
    let mut requested = None;
    for candidate in [
        RelationKind::Table,
        RelationKind::Index,
        RelationKind::Sequence,
        RelationKind::View,
        RelationKind::MaterializedView,
        RelationKind::ForeignTable,
        RelationKind::CompositeType,
    ] {
        let column = kind == candidate.catalog_kind(false).column_description();
        if column || kind == candidate.description() {
            if candidate == RelationKind::CompositeType
                || column && !matches!(candidate, RelationKind::Table | RelationKind::ForeignTable)
            {
                return Err(invalid(format!("unsupported object type \"{kind}\"")));
            }
            requested = Some((candidate, column));
            break;
        }
    }
    let (target, column) =
        requested.ok_or_else(|| invalid(format!("unrecognized object type \"{kind}\"")))?;
    let (parts, field) = if column {
        let Some((field, parts)) = names.split_last().filter(|(_, parts)| !parts.is_empty()) else {
            return Err(SQLError::Routine {
                sqlstate: "42601".into(),
                message: "column name must be qualified".into(),
            });
        };
        (parts, Some(field))
    } else {
        (names, None)
    };
    let (schema, local) = input::object_name(parts, control)?;
    let oid = super::super::catalog_oid(input::relations::by_components(
        context, schema, local, parts, false, control,
    )?)?;
    let dependencies = regtypes::catalog_dependencies(context)?;
    let objects = &dependencies.objects;
    let (actual, _, _) = relation(objects, oid)
        .ok_or_else(|| SQLError::Internal("missing resolved relation".into()))?;
    if !column && target != actual {
        let article = if target == RelationKind::Index {
            "an"
        } else {
            "a"
        };
        return Err(SQLError::Routine {
            sqlstate: "42809".into(),
            message: format!("\"{local}\" is not {article} {}", target.description()),
        });
    }
    if let Some(field) = field {
        let sub = column_number(objects, oid, actual, field).ok_or_else(|| SQLError::Routine {
            sqlstate: "42703".into(),
            message: format!("column \"{field}\" of relation \"{local}\" does not exist"),
        })?;
        Ok(ObjectAddress::column(oid, sub))
    } else {
        Ok(ObjectAddress::whole(RELATION_CLASS, oid))
    }
}
