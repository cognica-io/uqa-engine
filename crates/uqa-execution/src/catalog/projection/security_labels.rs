//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Project label storage directly and join the public view to the corresponding object catalogs.

use super::{
    helpers::rows::{int_value, row, str_value},
    project_catalog_rows, CatalogRequest,
};
use crate::catalog::{
    context::CatalogContext, services::CatalogSession, CatalogReadView, RelationNameResolution,
};
use std::collections::{BTreeMap, BTreeSet};
use uqa_core::Value;
use uqa_sql::{
    catalog::{
        dependencies::{
            ObjectAddress, DATABASE_CLASS, EVENT_TRIGGER_CLASS, LANGUAGE_CLASS, LARGE_OBJECT_CLASS,
            NAMESPACE_CLASS, PROCEDURE_CLASS, PUBLICATION_CLASS, RELATION_CLASS, ROLE_CLASS,
            SUBSCRIPTION_CLASS, TABLESPACE_CLASS, TYPE_CLASS,
        },
        security_labels::{SecurityLabel, SecurityLabelKey},
        VirtualRelation,
    },
    expr::quote_ident,
    ColumnType, ResultRow, SQLError,
};

fn label_row(key: &SecurityLabelKey, label: &SecurityLabel, include_subobject: bool) -> ResultRow {
    let mut row = row([
        ("objoid", int_value(i64::from(key.object.object_id))),
        ("classoid", int_value(i64::from(key.object.class_id))),
        ("provider", str_value(&key.provider)),
        ("label", str_value(&label.text)),
    ]);
    if include_subobject {
        row.insert("objsubid".into(), int_value(i64::from(key.object.sub_id)));
    }
    row
}

pub(super) fn storage_rows(catalog: &CatalogReadView, shared: bool) -> Vec<ResultRow> {
    catalog
        .snapshot()
        .definitions
        .security_labels
        .iter()
        .filter(|(key, _)| key.is_shared() == shared)
        .map(|(key, label)| label_row(key, label, !shared))
        .collect()
}

struct LabelViewObjects {
    rows: BTreeMap<(u32, i64), ResultRow>,
    attributes: BTreeMap<(i64, i64), String>,
}

const SOURCES: &[(u32, &str, &[&str])] = &[
    (RELATION_CLASS, "pg_class", &["relkind", "relnamespace"]),
    (
        TYPE_CLASS,
        "pg_type",
        &["typtype", "typnamespace", "typname"],
    ),
    (PROCEDURE_CLASS, "pg_proc", &["prokind", "pronamespace"]),
    (NAMESPACE_CLASS, "pg_namespace", &["nspname"]),
    (LANGUAGE_CLASS, "pg_language", &["lanname"]),
    (ROLE_CLASS, "pg_authid", &["rolname"]),
    (DATABASE_CLASS, "pg_database", &["datname"]),
    (TABLESPACE_CLASS, "pg_tablespace", &["spcname"]),
    (LARGE_OBJECT_CLASS, "pg_largeobject_metadata", &[]),
    (EVENT_TRIGGER_CLASS, "pg_event_trigger", &["evtname"]),
    (PUBLICATION_CLASS, "pg_publication", &["pubname"]),
    (SUBSCRIPTION_CLASS, "pg_subscription", &["subname"]),
];

impl LabelViewObjects {
    fn collect(
        context: &CatalogContext<'_>,
        catalog: &CatalogReadView,
        resolution: &RelationNameResolution,
        session: &dyn CatalogSession,
    ) -> Result<Self, SQLError> {
        let labels = &catalog.snapshot().definitions.security_labels;
        let mut needed: BTreeMap<u32, BTreeSet<i64>> = BTreeMap::new();
        let mut columns = BTreeSet::new();
        for (key, _) in labels.iter() {
            let oid = i64::from(key.object.object_id);
            needed.entry(key.object.class_id).or_default().insert(oid);
            if key.object.sub_id != 0 {
                columns.insert((oid, i64::from(key.object.sub_id)));
            }
        }
        let mut rows = BTreeMap::new();
        for &(class, name, fields) in SOURCES {
            let Some(wanted) = needed.get(&class) else {
                continue;
            };
            let name = format!("pg_catalog.{name}");
            let request = CatalogRequest::columns(
                std::iter::once("oid")
                    .chain(fields.iter().copied())
                    .map(str::to_owned),
            );
            for value in source_rows(context, catalog, resolution, session, &name, &request)? {
                if let Some(oid) = integer(&value, "oid").filter(|oid| wanted.contains(oid)) {
                    rows.insert((class, oid), value);
                }
            }
        }
        let mut attributes = BTreeMap::new();
        if !columns.is_empty() {
            let request =
                CatalogRequest::columns(["attrelid", "attnum", "attname"].map(str::to_owned));
            for attribute in project_catalog_rows(
                context,
                catalog,
                resolution,
                session,
                VirtualRelation::PgAttribute,
                &request,
            )? {
                if let (Some(rel), Some(number), Some(name)) = (
                    integer(&attribute, "attrelid"),
                    integer(&attribute, "attnum"),
                    text(&attribute, "attname"),
                ) {
                    if columns.contains(&(rel, number)) {
                        attributes.insert((rel, number), name.to_owned());
                    }
                }
            }
        }
        Ok(Self { rows, attributes })
    }

    fn describe(
        &self,
        context: &CatalogContext<'_>,
        address: ObjectAddress,
    ) -> Result<Option<LabelDescription>, SQLError> {
        let oid = i64::from(address.object_id);
        let Some(object) = self.rows.get(&(address.class_id, oid)) else {
            return Ok(None);
        };
        let simple = |kind, column| {
            text(object, column)
                .map(|name| LabelDescription::new(Some(kind), None, quote_ident(name)))
        };
        Ok(match address.class_id {
            RELATION_CLASS => {
                let Some(mut name) = output(context, ColumnType::Regclass, oid)? else {
                    return Ok(None);
                };
                let kind = if address.sub_id == 0 {
                    match text(object, "relkind") {
                        Some("r" | "p") => Some("table"),
                        Some("v") => Some("view"),
                        Some("m") => Some("materialized view"),
                        Some("S") => Some("sequence"),
                        Some("f") => Some("foreign table"),
                        _ => None,
                    }
                } else {
                    let Some(column) = self.attributes.get(&(oid, i64::from(address.sub_id)))
                    else {
                        return Ok(None);
                    };
                    name.push('.');
                    name.push_str(column);
                    Some("column")
                };
                Some(LabelDescription::new(
                    kind,
                    integer(object, "relnamespace"),
                    name,
                ))
            }
            TYPE_CLASS => {
                let (Some(name), Some(namespace)) =
                    (text(object, "typname"), integer(object, "typnamespace"))
                else {
                    return Ok(None);
                };
                let local = quote_ident(name);
                let visible = super::resolve_type_object_oid(context, &local)? == Some(oid);
                let name = if visible {
                    local
                } else {
                    let Some(schema) = output(context, ColumnType::Regnamespace, namespace)? else {
                        return Ok(None);
                    };
                    format!("{schema}.{local}")
                };
                let kind = if text(object, "typtype") == Some("d") {
                    "domain"
                } else {
                    "type"
                };
                Some(LabelDescription::new(Some(kind), Some(namespace), name))
            }
            PROCEDURE_CLASS => {
                return routine_description(context, oid, object);
            }
            NAMESPACE_CLASS => text(object, "nspname")
                .map(|name| LabelDescription::new(Some("schema"), Some(oid), quote_ident(name))),
            ROLE_CLASS => simple("role", "rolname"),
            DATABASE_CLASS => simple("database", "datname"),
            LANGUAGE_CLASS => simple("language", "lanname"),
            TABLESPACE_CLASS => simple("tablespace", "spcname"),
            PUBLICATION_CLASS => simple("publication", "pubname"),
            SUBSCRIPTION_CLASS => simple("subscription", "subname"),
            EVENT_TRIGGER_CLASS => simple("event trigger", "evtname"),
            LARGE_OBJECT_CLASS => Some(LabelDescription::new(
                Some("large object"),
                None,
                oid.to_string(),
            )),
            _ => None,
        })
    }
}

fn routine_description(
    context: &CatalogContext<'_>,
    oid: i64,
    object: &ResultRow,
) -> Result<Option<LabelDescription>, SQLError> {
    let Some(parts) = super::regtypes::routine_name_parts(context, oid)? else {
        return Ok(None);
    };
    let name = parts
        .iter()
        .map(|name| quote_ident(name))
        .collect::<Vec<_>>()
        .join(".");
    let Value::Str(arguments) =
        super::routine_definitions::pg_get_function_arguments_value(context, &[int_value(oid)])?
    else {
        return Ok(None);
    };
    let kind = match text(object, "prokind") {
        Some("f") => Some("function"),
        Some("p") => Some("procedure"),
        Some("a") => Some("aggregate"),
        Some("w") => Some("window"),
        _ => None,
    };
    Ok(Some(LabelDescription::new(
        kind,
        integer(object, "pronamespace"),
        format!("{name}({arguments})"),
    )))
}

struct LabelDescription {
    kind: Option<&'static str>,
    namespace: Option<i64>,
    name: String,
}
impl LabelDescription {
    fn new(kind: Option<&'static str>, namespace: Option<i64>, name: String) -> Self {
        Self {
            kind,
            namespace,
            name,
        }
    }
}

pub(super) fn view_rows(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    session: &dyn CatalogSession,
) -> Result<Vec<ResultRow>, SQLError> {
    let objects = LabelViewObjects::collect(context, catalog, resolution, session)?;
    let mut result = Vec::new();
    for (key, label) in catalog.snapshot().definitions.security_labels.iter() {
        if let Some(object) = objects.describe(context, key.object)? {
            let mut row = label_row(key, label, true);
            row.insert("objtype".into(), object.kind.map_or(Value::Null, str_value));
            row.insert(
                "objnamespace".into(),
                object.namespace.map_or(Value::Null, int_value),
            );
            row.insert("objname".into(), str_value(object.name));
            result.push(row);
        }
    }
    Ok(result)
}

pub(crate) fn integer(row: &ResultRow, column: &str) -> Option<i64> {
    match row.get(column)? {
        Value::Int(value) => Some(*value),
        _ => None,
    }
}

pub(crate) fn text<'r>(row: &'r ResultRow, column: &str) -> Option<&'r str> {
    match row.get(column)? {
        Value::Str(value) | Value::FixedChar(value) => Some(value),
        _ => None,
    }
}

pub(crate) fn object_rows(
    context: &CatalogContext<'_>,
    relation: &str,
    fields: &[&str],
) -> Result<Vec<ResultRow>, SQLError> {
    let request = CatalogRequest::columns(fields.iter().map(|field| (*field).into()));
    source_rows(
        context,
        &context.catalog_read_view(),
        &context.session.relation_name_resolution(),
        context.session,
        relation,
        &request,
    )
}

fn source_rows(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    session: &dyn CatalogSession,
    name: &str,
    request: &CatalogRequest,
) -> Result<Vec<ResultRow>, SQLError> {
    if let Some(relation) = VirtualRelation::from_qualified_name(name) {
        return project_catalog_rows(context, catalog, resolution, session, relation, request);
    }
    if name == "pg_catalog.pg_tablespace" {
        return Ok(uqa_sql::catalog::tablespaces::BOOTSTRAP_TABLESPACES
            .into_iter()
            .map(|(oid, name)| {
                row([
                    ("oid", int_value(i64::from(oid))),
                    ("spcname", str_value(name)),
                    (
                        "spcowner",
                        int_value(uqa_core::catalog_role::RoleIdentity::BOOTSTRAP.oid),
                    ),
                ])
            })
            .collect());
    }
    Ok(Vec::new())
}

fn output(
    context: &CatalogContext<'_>,
    kind: ColumnType,
    oid: i64,
) -> Result<Option<String>, SQLError> {
    super::resolve_regtype_output(context, &kind, oid).map_err(SQLError::Internal)
}
