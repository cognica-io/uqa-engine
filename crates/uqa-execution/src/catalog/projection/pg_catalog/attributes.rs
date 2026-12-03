//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Attribute and default catalog projection.

use uqa_core::{ArrayValue, Value};
use uqa_sql::ast::{ColumnDef as SQLColumnDef, ColumnType};
use uqa_sql::{ResultRow, SQLError};

use crate::catalog::context::CatalogContext;
use crate::catalog::{CatalogReadView, RelationNameResolution};

use super::super::helpers::information_schema_types::array_dimension_count;
use super::super::helpers::oids::stable_oid;
use super::super::helpers::rows::{
    bool_value, catalog_ordinal, catalog_usize, column_ordinal, int_value, row, str_value,
};
use super::super::helpers::type_metadata::pg_type_modifier;
use super::super::helpers::views::view_columns_for;
use super::table_relation_oid_from;

#[expect(
    clippy::too_many_lines,
    reason = "preserves catalog column and OID order"
)]
pub fn build_pg_attribute(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
) -> Result<Vec<ResultRow>, SQLError> {
    let mut out = vec![row([
        ("attrelid", int_value(13_313)),
        ("attname", str_value("catalog_name")),
        ("atttypid", int_value(13_312)),
        ("attstattarget", Value::Null),
        ("attlen", int_value(64)),
        ("attnum", int_value(1)),
        ("attndims", int_value(0)),
        ("atttypmod", int_value(-1)),
        ("attbyval", bool_value(false)),
        ("attalign", str_value("c")),
        ("attstorage", str_value("p")),
        ("attcompression", str_value("")),
        ("attnotnull", bool_value(false)),
        ("atthasdef", bool_value(false)),
        ("atthasmissing", bool_value(false)),
        ("attidentity", str_value("")),
        ("attgenerated", str_value("")),
        ("attisdropped", bool_value(false)),
        ("attislocal", bool_value(true)),
        ("attinhcount", int_value(0)),
        ("attcollation", int_value(950)),
        ("attacl", Value::Null),
        ("attoptions", Value::Null),
        ("attfdwoptions", Value::Null),
        ("attmissingval", Value::Null),
    ])];
    for table_name in catalog.table_names() {
        let relid = table_relation_oid_from(catalog, resolution, &table_name)?;
        let table = catalog
            .table(resolution, &table_name)?
            .ok_or_else(|| SQLError::UnknownTable(table_name.clone()))?;
        let security = catalog.relation_security_names(&table.security)?;
        let hierarchy = &table.hierarchy;
        let mut inherited_columns = Vec::new();
        for parent in &hierarchy.parents {
            inherited_columns.push(
                catalog
                    .table(resolution, parent)?
                    .ok_or_else(|| SQLError::UnknownTable(parent.clone()))?
                    .columns
                    .clone(),
            );
        }
        out.extend(
            table
                .dropped_attributes
                .iter()
                .map(|attribute| dropped_attribute_row(relid, attribute)),
        );
        for (idx, col) in table.columns.iter().enumerate() {
            let inheritance_count = inherited_columns
                .iter()
                .filter(|columns| columns.iter().any(|parent| parent.name == col.name))
                .count();
            let mut attribute = pg_attribute_row(relid, column_ordinal(idx, col)?, col);
            attribute.insert(
                "attacl".into(),
                super::super::relation_catalog::table_acl_catalog_value(
                    &security.role_owner,
                    security.column_acls.get(&col.name),
                )?,
            );
            attribute.insert(
                "attinhcount".into(),
                int_value(catalog_usize(
                    inheritance_count,
                    "pg_attribute inheritance count",
                )?),
            );
            let is_local = if hierarchy.local_columns.is_empty() {
                inheritance_count == 0
            } else {
                hierarchy
                    .local_columns
                    .iter()
                    .any(|local| local == &col.name)
            };
            attribute.insert("attislocal".into(), bool_value(is_local));
            out.push(attribute);
        }
    }
    for (_, stored) in catalog.views_of_kind(crate::catalog::view::StoredViewKind::View) {
        let security = catalog.relation_security_names(&stored.security)?;
        let relid = crate::catalog::projection::view_relation_oid(&stored);
        let columns = view_columns_for(context, catalog, resolution, &stored)?;
        for (idx, col) in columns.iter().enumerate() {
            let mut attribute = pg_attribute_row(
                relid,
                catalog_ordinal(idx, "pg_attribute view column")?,
                col,
            );
            attribute.insert(
                "attacl".into(),
                super::super::relation_catalog::table_acl_catalog_value(
                    &security.role_owner,
                    security.column_acls.get(&col.name),
                )?,
            );
            out.push(attribute);
        }
    }
    for (_, stored) in catalog.views_of_kind(crate::catalog::view::StoredViewKind::Materialized) {
        let security = catalog.relation_security_names(&stored.security)?;
        let relid = crate::catalog::projection::view_relation_oid(&stored);
        let columns = view_columns_for(context, catalog, resolution, &stored)?;
        for (idx, col) in columns.iter().enumerate() {
            let mut attribute = pg_attribute_row(
                relid,
                catalog_ordinal(idx, "pg_attribute materialized-view column")?,
                col,
            );
            attribute.insert(
                "attacl".into(),
                super::super::relation_catalog::table_acl_catalog_value(
                    &security.role_owner,
                    security.column_acls.get(&col.name),
                )?,
            );
            out.push(attribute);
        }
    }
    for (table_name, foreign_table) in catalog.foreign_tables() {
        let relid = crate::catalog::projection::foreign_table_relation_oid(&foreign_table);
        let security = catalog.foreign_table_security(&table_name)?;
        out.extend(
            foreign_table
                .dropped_attributes
                .iter()
                .map(|attribute| dropped_attribute_row(relid, attribute)),
        );
        for (idx, column) in foreign_table.columns.into_iter().enumerate() {
            let mut attribute = pg_attribute_row(relid, column_ordinal(idx, &column)?, &column);
            attribute.insert(
                "attacl".into(),
                super::super::relation_catalog::table_acl_catalog_value(
                    &security.role_owner,
                    security.column_acls.get(&column.name),
                )?,
            );
            out.push(attribute);
        }
    }
    for (_, _, object_id, _) in catalog.sequences()? {
        let relid = catalog.sequence_catalog_oid(&object_id);
        for (idx, column) in sequence_attribute_columns().iter().enumerate() {
            out.push(pg_attribute_row(
                relid,
                catalog_ordinal(idx, "pg_attribute sequence column")?,
                column,
            ));
        }
    }
    out.extend(super::composites::composite_attribute_rows(catalog));
    out.extend(super::languages::language_attribute_rows()?);
    out.extend(super::extensions::extension_attribute_rows()?);
    out.extend(super::descriptors::attribute_rows(catalog)?);
    out.extend(index_attributes(catalog, resolution)?);
    out.extend(super::super::ag_catalog::age_pg_attribute_rows(catalog)?);
    Ok(out)
}

fn sequence_attribute_columns() -> [SQLColumnDef; 3] {
    [
        sequence_attribute_column("last_value", ColumnType::BigInteger),
        sequence_attribute_column("log_cnt", ColumnType::BigInteger),
        sequence_attribute_column("is_called", ColumnType::Boolean),
    ]
}

fn sequence_attribute_column(name: &str, ty: ColumnType) -> SQLColumnDef {
    attribute_column(name, ty, true)
}

/// A column that has only a name, a type and its nullability, as the attributes of sequences and composite types have.
pub(super) fn attribute_column(name: &str, ty: ColumnType, not_null: bool) -> SQLColumnDef {
    SQLColumnDef {
        collation_oid: None,
        name: name.into(),
        ty,
        object_id: None,
        attribute_number: None,
        missing_value: None,
        primary_key: false,
        not_null,
        not_null_explicit: not_null,
        not_null_name: None,
        not_null_identity: None,
        not_null_validated: true,
        not_null_no_inherit: false,
        not_null_is_local: true,
        auto_increment: None,
        unique: false,
        default: None,
        generated: None,
        check: None,
        check_name: None,
        check_enforced: true,
        check_validated: true,
        check_no_inherit: false,
        check_is_local: true,
        check_object_id: None,
        check_catalog_oid: None,
        default_catalog_oid: None,
        references: None,
    }
}

pub fn pg_attribute_row(relid: i64, attnum: i64, col: &SQLColumnDef) -> ResultRow {
    pg_attribute_row_with_storage(
        relid,
        attnum,
        col,
        super::types::AttributeStorage::declared(&col.ty),
    )
}

fn pg_attribute_row_with_storage(
    relid: i64,
    attnum: i64,
    col: &SQLColumnDef,
    physical: super::types::AttributeStorage,
) -> ResultRow {
    let missing_value = col.missing_value.clone().map_or(Value::Null, |value| {
        Value::Array(
            ArrayValue::try_new(vec![value])
                .expect("a single PostgreSQL missing value always forms a rectangular array"),
        )
    });
    row([
        ("attrelid", int_value(relid)),
        ("attname", str_value(col.name.clone())),
        ("atttypid", int_value(physical.oid)),
        ("attstattarget", Value::Null),
        ("attlen", int_value(physical.len)),
        ("attnum", int_value(attnum)),
        ("attndims", int_value(array_dimension_count(&col.ty))),
        ("atttypmod", int_value(pg_type_modifier(&col.ty))),
        ("attbyval", bool_value(physical.by_value)),
        ("attalign", str_value(physical.align)),
        ("attstorage", str_value(physical.storage)),
        ("attcompression", str_value("")),
        ("attnotnull", bool_value(col.not_null || col.primary_key)),
        (
            "atthasdef",
            bool_value(
                col.default.is_some()
                    || col.generated.is_some()
                    || col
                        .auto_increment
                        .as_ref()
                        .is_some_and(uqa_sql::ast::AutoIncrement::is_legacy),
            ),
        ),
        ("atthasmissing", bool_value(col.missing_value.is_some())),
        (
            "attidentity",
            str_value(match col.auto_increment.as_ref().map(|value| value.kind) {
                Some(uqa_sql::ast::AutoIncrementKind::IdentityAlways) => "a",
                Some(
                    uqa_sql::ast::AutoIncrementKind::IdentityByDefault
                    | uqa_sql::ast::AutoIncrementKind::Legacy,
                ) => "d",
                Some(uqa_sql::ast::AutoIncrementKind::Serial) | None => "",
            }),
        ),
        (
            "attgenerated",
            str_value(
                col.generated
                    .as_ref()
                    .map_or("", |generated| match generated.kind {
                        uqa_sql::ast::GeneratedColumnKind::Virtual => "v",
                        uqa_sql::ast::GeneratedColumnKind::Stored => "s",
                    }),
            ),
        ),
        ("attisdropped", bool_value(false)),
        ("attislocal", bool_value(true)),
        ("attinhcount", int_value(0)),
        (
            "attcollation",
            int_value(uqa_sql::catalog::collations::declarations::column_oid(col)),
        ),
        ("attacl", Value::Null),
        ("attoptions", Value::Null),
        ("attfdwoptions", Value::Null),
        ("attmissingval", missing_value),
    ])
}

fn dropped_attribute_row(
    relid: i64,
    attribute: &uqa_sql::catalog::relation_attributes::DroppedAttribute,
) -> ResultRow {
    row([
        ("attrelid", int_value(relid)),
        ("attname", str_value(attribute.name())),
        ("atttypid", int_value(0)),
        ("attstattarget", Value::Null),
        ("attlen", int_value(attribute.type_length)),
        ("attnum", int_value(i64::from(attribute.number))),
        ("attndims", int_value(attribute.dimensions)),
        ("atttypmod", int_value(attribute.type_modifier)),
        ("attbyval", bool_value(attribute.by_value)),
        ("attalign", str_value(attribute.alignment.clone())),
        ("attstorage", str_value(attribute.storage.clone())),
        ("attcompression", str_value("")),
        ("attnotnull", bool_value(false)),
        ("atthasdef", bool_value(false)),
        ("atthasmissing", bool_value(false)),
        ("attidentity", str_value(attribute.identity.clone())),
        ("attgenerated", str_value("")),
        ("attisdropped", bool_value(true)),
        ("attislocal", bool_value(attribute.is_local)),
        ("attinhcount", int_value(attribute.inheritance_count)),
        ("attcollation", int_value(attribute.collation)),
        ("attacl", Value::Null),
        ("attoptions", Value::Null),
        ("attfdwoptions", Value::Null),
        ("attmissingval", Value::Null),
    ])
}

pub fn build_pg_attrdef(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    request: &super::super::CatalogRequest,
) -> Result<Vec<ResultRow>, SQLError> {
    let mut out = Vec::new();
    for table_name in catalog.table_names() {
        let relid = table_relation_oid_from(catalog, resolution, &table_name)?;
        let columns = &catalog
            .table(resolution, &table_name)?
            .ok_or_else(|| SQLError::UnknownTable(table_name.clone()))?
            .columns;
        append_pg_attrdef_rows(
            context,
            catalog,
            &mut out,
            &table_name,
            relid,
            columns,
            request,
        )?;
    }
    for (table_name, table) in catalog.foreign_tables() {
        append_pg_attrdef_rows(
            context,
            catalog,
            &mut out,
            &table_name,
            crate::catalog::projection::foreign_table_relation_oid(&table),
            &table.columns,
            request,
        )?;
    }
    Ok(out)
}

/// Default-expression addresses without rendering or evaluating their expressions.
pub fn attribute_default_oids(catalog: &CatalogReadView) -> Vec<i64> {
    let snapshot = catalog.snapshot();
    snapshot
        .tables
        .iter()
        .map(|(name, table)| (name, table.columns.as_slice()))
        .chain(
            snapshot
                .definitions
                .foreign_tables
                .iter()
                .map(|(name, table)| (name, table.columns.as_slice())),
        )
        .flat_map(|(name, columns)| {
            let name = name.qualified_name();
            columns
                .iter()
                .filter(|column| {
                    column.default.is_some()
                        || column.generated.is_some()
                        || column
                            .auto_increment
                            .as_ref()
                            .is_some_and(uqa_sql::ast::AutoIncrement::is_legacy)
                })
                .map(move |column| attrdef_catalog_oid(&name, column))
        })
        .collect()
}

/// The `pg_attrdef` OID of a column's default or generation expression: the recorded one, or for an expression set before OIDs were recorded, the one derived from the qualified names of its table and column.
pub fn attrdef_catalog_oid(table_name: &str, column: &SQLColumnDef) -> i64 {
    column
        .default_catalog_oid
        .unwrap_or_else(|| stable_oid("attrdef", &format!("{table_name}.{}", column.name)))
}

/// Typed retained defaults and generation expressions; identity-only scans do not encode them.
fn append_pg_attrdef_rows(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
    out: &mut Vec<ResultRow>,
    table_name: &str,
    relid: i64,
    columns: &[SQLColumnDef],
    request: &super::super::CatalogRequest,
) -> Result<(), SQLError> {
    for (idx, col) in columns.iter().enumerate() {
        let Some(expression) = col
            .generated
            .as_ref()
            .map(|generated| generated.expression.as_ref())
            .or(col.default.as_ref())
        else {
            continue;
        };
        let default = if request.includes("adbin") {
            str_value(
                super::super::expression_nodes::default_node(
                    context, catalog, columns, expression, &col.ty,
                )?
                .to_string(),
            )
        } else {
            Value::Null
        };
        out.push(row([
            ("oid", int_value(attrdef_catalog_oid(table_name, col))),
            ("adrelid", int_value(relid)),
            ("adnum", int_value(column_ordinal(idx, col)?)),
            ("adbin", default),
        ]));
    }
    Ok(())
}

fn index_attributes(
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
) -> Result<Vec<ResultRow>, SQLError> {
    let mut rows = Vec::new();
    for index in super::catalog_index_relations(catalog, resolution)?
        .iter()
        .chain(super::system_indexes::indexes())
    {
        let table = super::system_indexes::index_table(index, catalog, resolution)?;
        let is_btree = uqa_sql::catalog::access_methods::index_access_method_oid(&index.index_type)
            == i64::from(uqa_sql::catalog::access_methods::BTREE.oid.0);
        for (position, column) in index
            .attributes(table.columns, table.declared)?
            .iter()
            .enumerate()
        {
            let physical = if is_btree && position < index.columns.len() {
                super::types::AttributeStorage::btree_key(&column.ty)?
            } else {
                super::types::AttributeStorage::declared(&column.ty)
            };
            rows.push(pg_attribute_row_with_storage(
                index.oid(),
                catalog_ordinal(position, "index attribute")?,
                column,
                physical,
            ));
        }
    }
    Ok(rows)
}
