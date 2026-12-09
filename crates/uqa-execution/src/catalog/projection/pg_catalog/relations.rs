//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Relation, view, database, and stable OID catalog projection.

#[cfg(test)]
mod tests;

use uqa_core::{RelationIdentity, Value};
use uqa_sql::{ResultRow, SQLError};

use crate::catalog::{CatalogReadView, RelationNameResolution};

use super::super::helpers::acl::acl_identifier;
use super::super::helpers::oids::{
    current_user_oid, namespace_oid, relation_oid, split_schema_name, stable_oid,
};
use super::super::helpers::rows::{
    bool_value, catalog_array, catalog_name, int_value, row, str_value,
};

pub fn build_pg_tables(
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
) -> Result<Vec<ResultRow>, SQLError> {
    let mut out: Vec<ResultRow> = Vec::new();
    for name in catalog.table_names() {
        let (schema, table) = split_schema_name(&name)?;
        let table_snapshot = catalog
            .table(resolution, &name)?
            .ok_or_else(|| SQLError::UnknownTable(name.clone()))?;
        out.push(row([
            ("schemaname", str_value(schema.clone())),
            ("tablename", str_value(table)),
            (
                "tableowner",
                str_value(
                    catalog
                        .relation_security_names(&table_snapshot.security)?
                        .role_owner,
                ),
            ),
            ("tablespace", Value::Null),
            (
                "hasindexes",
                bool_value(
                    catalog
                        .catalog_indexes()
                        .any(|index| index.table_name == name)
                        || !table_snapshot.keys.is_empty(),
                ),
            ),
            (
                "hasrules",
                bool_value(catalog.table_has_rules(resolution, &name)?),
            ),
            (
                "hastriggers",
                bool_value(catalog.relation_has_triggers(resolution, &name)?),
            ),
            (
                "rowsecurity",
                bool_value(table_snapshot.row_security.enabled),
            ),
            ("table_catalog", catalog_name()),
            ("table_schema", str_value(schema)),
            ("table_type", str_value("BASE TABLE")),
        ]));
    }
    Ok(out)
}

pub fn table_relation_oid_from(
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    table: &str,
) -> Result<i64, SQLError> {
    if let Some(table_state) = catalog.table(resolution, table)? {
        return Ok(i64::from(table_state.catalog_oids.relation));
    }
    if let Some((_, table)) = catalog.foreign_table_entry_resolved(resolution, table)? {
        return Ok(crate::catalog::projection::foreign_table_relation_oid(
            &table,
        ));
    }
    Err(SQLError::UnknownTable(table.to_string()))
}

/// The relation that holds `oid`, as `regclassout` finds it: a table, view, sequence, foreign table, index or system relation of the catalog.
pub fn relation_identity_for_oid(
    catalog: &CatalogReadView,
    oid: i64,
) -> Result<Option<RelationIdentity>, SQLError> {
    if let Some(relation) =
        uqa_sql::catalog::SystemRelation::all().find(|relation| relation.oid() == oid)
    {
        return Ok(Some(RelationIdentity::new(
            relation.namespace(),
            relation.name(),
        )));
    }
    let snapshot = catalog.snapshot();
    if let Some((identity, _)) = snapshot
        .tables
        .iter()
        .find(|(_, table)| i64::from(table.catalog_oids.relation) == oid)
    {
        return Ok(Some(identity.clone()));
    }
    if let Some((identity, _)) = snapshot
        .definitions
        .views
        .iter()
        .find(|(_, view)| i64::from(view.definition.relation_oids().relation) == oid)
    {
        return Ok(Some(identity.clone()));
    }
    if let Some((identity, _)) =
        snapshot
            .definitions
            .sequences
            .object_ids()
            .find(|(_, object_id)| {
                crate::catalog::sequence::catalog_oids::sequence_catalog_oid(
                    snapshot.definitions.sequences.catalog_oids(),
                    object_id,
                ) == oid
            })
    {
        return Ok(Some(identity.clone()));
    }
    if let Some((identity, _)) = snapshot
        .definitions
        .foreign_tables
        .iter()
        .find(|(_, table)| crate::catalog::projection::foreign_table_relation_oid(table) == oid)
    {
        return Ok(Some(identity.clone()));
    }
    Ok(super::catalog_index_by_oid(catalog, oid)?.map(|index| index.relation.clone()))
}

pub fn table_rowtype_oid_from(
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    table: &str,
) -> Result<i64, SQLError> {
    let table_state = catalog
        .table(resolution, table)?
        .ok_or_else(|| SQLError::UnknownTable(table.to_string()))?;
    Ok(i64::from(table_state.catalog_oids.reltype()))
}

pub fn pg_class_row(
    catalog: &CatalogReadView,
    schema: &str,
    name: &str,
    relkind: &str,
    natts: i64,
    tuples: f64,
    has_index: bool,
) -> ResultRow {
    pg_class_row_with_lifecycle(
        catalog,
        schema,
        name,
        relkind,
        natts,
        tuples,
        has_index,
        uqa_sql::ast::RelationPersistence::Permanent,
        true,
        &[],
    )
}

#[expect(clippy::too_many_arguments, reason = "keeps catalog metadata aligned")]
pub fn pg_class_row_with_lifecycle(
    catalog: &CatalogReadView,
    schema: &str,
    name: &str,
    relkind: &str,
    natts: i64,
    tuples: f64,
    has_index: bool,
    persistence: uqa_sql::ast::RelationPersistence,
    populated: bool,
    options: &[(String, String)],
) -> ResultRow {
    let oid = relation_oid(relkind, schema, name);
    let reltype = if matches!(relkind, "r" | "v" | "m" | "c" | "f" | "p") {
        stable_oid("rowtype", &format!("{schema}.{name}"))
    } else {
        0
    };
    let mut row = pg_class_catalog_row(
        catalog, oid, reltype, schema, name, relkind, natts, tuples, has_index,
    );
    row.insert(
        "relpersistence".into(),
        str_value(persistence.catalog_code()),
    );
    row.insert("relispopulated".into(), bool_value(populated));
    if !options.is_empty() {
        let values = options
            .iter()
            .map(|(name, value)| str_value(format!("{name}={value}")))
            .collect();
        row.insert(
            "reloptions".into(),
            catalog_array(values, "pg_class.reloptions").unwrap_or(Value::Null),
        );
    }
    row
}

#[expect(clippy::too_many_arguments, reason = "keeps catalog metadata aligned")]
pub fn pg_class_catalog_row(
    catalog: &CatalogReadView,
    oid: i64,
    reltype: i64,
    schema: &str,
    name: &str,
    relkind: &str,
    natts: i64,
    tuples: f64,
    has_index: bool,
) -> ResultRow {
    use uqa_sql::catalog::{index::system::SystemKey, VirtualRelation};
    let shared =
        schema == "pg_catalog"
            && match relkind {
                "i" => SystemKey::named(schema, name)
                    .is_some_and(|key| key.relation.is_shared_catalog()),
                "r" => VirtualRelation::at(schema, name)
                    .is_some_and(VirtualRelation::is_shared_catalog),
                _ => false,
            };
    row([
        ("oid", int_value(oid)),
        ("relname", str_value(name)),
        ("relnamespace", int_value(namespace_oid(catalog, schema))),
        ("reltype", int_value(reltype)),
        ("reloftype", int_value(0)),
        ("relowner", int_value(current_user_oid())),
        (
            "relam",
            int_value(if matches!(relkind, "r" | "m" | "t") {
                i64::from(uqa_sql::catalog::access_methods::HEAP.oid.0)
            } else {
                0
            }),
        ),
        ("relfilenode", int_value(0)),
        (
            "reltablespace",
            int_value(if shared {
                i64::from(uqa_sql::catalog::tablespaces::GLOBAL_TABLESPACE)
            } else {
                0
            }),
        ),
        ("relpages", int_value(0)),
        ("reltuples", Value::Float(tuples)),
        ("relallvisible", int_value(0)),
        ("relallfrozen", int_value(0)),
        ("reltoastrelid", int_value(0)),
        ("relhasindex", bool_value(has_index)),
        ("relisshared", bool_value(shared)),
        ("relpersistence", str_value("p")),
        ("relkind", str_value(relkind)),
        ("relnatts", int_value(natts)),
        ("relchecks", int_value(0)),
        ("relhasrules", bool_value(matches!(relkind, "v" | "m"))),
        ("relhastriggers", bool_value(false)),
        ("relhassubclass", bool_value(false)),
        ("relrowsecurity", bool_value(false)),
        ("relforcerowsecurity", bool_value(false)),
        ("relispopulated", bool_value(true)),
        (
            "relreplident",
            str_value(if matches!(relkind, "r" | "m" | "p") {
                "d"
            } else {
                "n"
            }),
        ),
        ("relispartition", bool_value(false)),
        ("relrewrite", int_value(0)),
        ("relfrozenxid", int_value(0)),
        ("relminmxid", int_value(0)),
        ("relacl", Value::Null),
        ("reloptions", Value::Null),
        ("relpartbound", Value::Null),
    ])
}

pub fn build_pg_views(
    output: Option<&dyn uqa_sql::expr::EngineHook>,
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
) -> Result<Vec<ResultRow>, SQLError> {
    use uqa_sql::catalog::{
        security::system_relations::SystemRelationSecurityCatalog, SystemRelation, VirtualRelation,
    };
    let mut rows = Vec::new();
    for &relation in VirtualRelation::ALL {
        if let Some(view) = relation.record_function_view() {
            let definition = super::super::view_definition::query_definition(
                output,
                catalog,
                resolution,
                &view.query(),
                None,
                false,
                0,
            )?;
            let owner = catalog
                .system_relation_security(SystemRelation::Projected(relation))
                .role_owner;
            rows.push(row([
                ("schemaname", str_value(relation.namespace())),
                ("viewname", str_value(relation.name())),
                (
                    "viewowner",
                    str_value(uqa_sql::catalog::roles::inquiry::role_name_by_oid(
                        &catalog.snapshot().definitions.roles,
                        owner.oid,
                    )),
                ),
                ("definition", str_value(definition)),
            ]));
        }
    }
    for (name, stored) in catalog.views_of_kind(crate::catalog::view::StoredViewKind::View) {
        let (schema, view) = split_schema_name(&name)?;
        let definition = crate::catalog::projection::view_definition::view_definition(
            output, catalog, resolution, &stored, false, 0,
        )?;
        rows.push(row([
            ("schemaname", str_value(schema)),
            ("viewname", str_value(view)),
            (
                "viewowner",
                str_value(
                    catalog
                        .relation_security_names(&stored.security)?
                        .role_owner,
                ),
            ),
            ("definition", str_value(definition)),
        ]));
    }
    Ok(rows)
}

pub fn build_pg_matviews(
    output: Option<&dyn uqa_sql::expr::EngineHook>,
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
) -> Result<Vec<ResultRow>, SQLError> {
    let mut rows = Vec::new();
    for (name, stored) in catalog.views_of_kind(crate::catalog::view::StoredViewKind::Materialized)
    {
        let (schema, matview) = split_schema_name(&name)?;
        rows.push(row([
            ("schemaname", str_value(schema)),
            ("matviewname", str_value(matview)),
            (
                "matviewowner",
                str_value(
                    catalog
                        .relation_security_names(&stored.security)?
                        .role_owner,
                ),
            ),
            ("tablespace", Value::Null),
            ("hasindexes", bool_value(false)),
            ("ispopulated", bool_value(stored.populated)),
            (
                "definition",
                str_value(
                    crate::catalog::projection::view_definition::view_definition(
                        output, catalog, resolution, &stored, false, 0,
                    )?,
                ),
            ),
        ]));
    }
    Ok(rows)
}

pub(in crate::catalog::projection) fn build_pg_tablespace() -> Vec<ResultRow> {
    uqa_sql::catalog::tablespaces::tablespaces()
        .map(|space| {
            row([
                ("oid", int_value(i64::from(space.oid))),
                ("spcname", str_value(space.name)),
                ("spcowner", int_value(space.owner.oid)),
                ("spcacl", Value::Null),
                ("spcoptions", Value::Null),
            ])
        })
        .collect()
}

pub fn build_pg_database(catalog: &CatalogReadView) -> Result<Vec<ResultRow>, SQLError> {
    let (current, has_login_event_triggers) =
        crate::catalog::security::database_lifecycle::database_row(catalog)?;
    let template = crate::catalog::security::BoundDatabaseSecurity::template();
    uqa_sql::catalog::databases::BOOTSTRAP_DATABASES
        .iter()
        .map(|database| {
            let bound = if database.is_template {
                &template
            } else {
                current.as_ref()
            };
            let security = bound
                .resolve(&catalog.snapshot().definitions.roles)
                .map_err(SQLError::Internal)?;
            Ok(row([
                ("oid", int_value(i64::from(database.oid))),
                ("datname", str_value(database.name)),
                ("datdba", int_value(bound.role_owner.oid)),
                ("encoding", int_value(6)),
                ("datlocprovider", str_value("b")),
                ("datistemplate", bool_value(database.is_template)),
                ("datallowconn", bool_value(database.allows_connections)),
                (
                    "dathasloginevt",
                    bool_value(
                        database.oid == uqa_sql::catalog::databases::CURRENT.oid
                            && has_login_event_triggers,
                    ),
                ),
                ("datconnlimit", int_value(-1)),
                ("datfrozenxid", int_value(0)),
                ("datminmxid", int_value(0)),
                (
                    "dattablespace",
                    int_value(i64::from(uqa_sql::catalog::tablespaces::DEFAULT_TABLESPACE)),
                ),
                ("datcollate", str_value("C")),
                ("datctype", str_value("C")),
                ("datlocale", str_value("PG_UNICODE_FAST")),
                ("daticurules", Value::Null),
                (
                    "datcollversion",
                    str_value(uqa_sql::catalog::collations::BUILTIN_PROVIDER_VERSION),
                ),
                ("datacl", database_acl_catalog_value(&security)?),
            ]))
        })
        .collect()
}

fn database_acl_catalog_value(
    security: &crate::catalog::security::DatabaseSecurity,
) -> Result<Value, SQLError> {
    let Some(acl) = security.acl.as_ref() else {
        return Ok(Value::Null);
    };
    catalog_array(
        acl.iter()
            .map(|entry| {
                let grantee = entry
                    .role
                    .role_name()
                    .map_or_else(String::new, acl_identifier);
                let grantor =
                    acl_identifier(entry.grantor.as_deref().unwrap_or(&security.role_owner));
                let mut privileges = String::new();
                for (enabled, grant_option, code) in [
                    (entry.privileges.create, entry.grant_options.create, 'C'),
                    (
                        entry.privileges.temporary,
                        entry.grant_options.temporary,
                        'T',
                    ),
                    (entry.privileges.connect, entry.grant_options.connect, 'c'),
                ] {
                    if enabled {
                        privileges.push(code);
                        if grant_option {
                            privileges.push('*');
                        }
                    }
                }
                str_value(format!("{grantee}={privileges}/{grantor}"))
            })
            .collect(),
        "pg_database.datacl",
    )
}
