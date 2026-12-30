//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Index relation and catalog projection.

use uqa_core::Value;
use uqa_sql::catalog::resolution::{CatalogRelationKind, RelationKind};
use uqa_sql::{ResultRow, SQLError};

use crate::catalog::index::{index_definition, IndexDefinition};
use crate::catalog::{CatalogReadView, RelationNameResolution};
use uqa_core::RelationIdentity;

use super::super::helpers::index_definitions::{index_columns, indexdef};
use super::super::helpers::oids::{relation_oid, split_schema_name};
use super::super::helpers::rows::{
    bool_value, catalog_int2vector, catalog_oidvector, catalog_usize, int_value, row, str_value,
};
use super::system_indexes;

#[derive(Debug, Clone)]
pub struct CatalogIndexRelation {
    pub(in crate::catalog::projection) system: Option<system_indexes::SystemIndexID>,
    pub relation: RelationIdentity,
    pub table_name: String,
    pub index_type: String,
    pub columns: Vec<uqa_sql::ast::IndexKey>,
    pub definition: IndexDefinition,
    pub constraint_kind: Option<uqa_sql::ast::TableKeyConstraintKind>,
    pub deferrability: uqa_sql::ast::ConstraintDeferrability,
    pub exclusion: bool,
    pub relkind: CatalogRelationKind,
    pub is_partition: bool,
    pub has_children: bool,
    pub parent_index_oid: Option<i64>,
    pub options: Vec<(String, String)>,
}

impl CatalogIndexRelation {
    pub(in crate::catalog::projection) fn btree_fill(
        &self,
    ) -> Result<Option<uqa_sql::schema::indexes::options::BTreeFillFactor>, SQLError> {
        use uqa_sql::catalog::access_methods::{stored_index_method, BTREE};
        if stored_index_method(&self.index_type) != Some(&BTREE) {
            return Ok(None);
        }
        uqa_sql::schema::indexes::options::BTreeFillFactor::from_options(&self.options).map(Some)
    }

    pub(in crate::catalog::projection) fn key_operator_class(
        &self,
        position: usize,
    ) -> Option<u32> {
        self.definition
            .column_order
            .get(position)?
            .operator_class_oid
    }

    fn is_primary(&self) -> bool {
        self.constraint_kind == Some(uqa_sql::ast::TableKeyConstraintKind::PrimaryKey)
    }

    pub fn oid(&self) -> i64 {
        if let Some(system) = self.system {
            return system.key().index_oid;
        }
        self.definition.catalog.as_ref().map_or_else(
            || {
                relation_oid(
                    self.relkind.catalog_code(),
                    &self.relation.schema,
                    &self.relation.name,
                )
            },
            |catalog| catalog.identity.oid,
        )
    }

    pub(in crate::catalog::projection) fn key_metadata<'a>(
        &'a self,
        position: usize,
        columns: &'a [uqa_sql::ast::ColumnDef],
    ) -> uqa_sql::catalog::index::IndexKeyMetadata<'a> {
        uqa_sql::catalog::index::IndexKeyMetadata::from_declaration(
            self.columns[position].column(),
            self.definition.key_types.get(position),
            self.definition.column_order.get(position),
            columns,
        )
    }

    /// Stored key types and included-column types define both `pg_attribute` and storage dependencies.
    pub(crate) fn attributes(
        &self,
        table_columns: &[uqa_sql::ast::ColumnDef],
        columns_declared: bool,
    ) -> Result<Vec<uqa_sql::ast::ColumnDef>, SQLError> {
        // The hash handler stores an int4 code and keeps the input collation.
        use uqa_sql::catalog::access_methods::{stored_index_method, HASH};
        let hash = stored_index_method(&self.index_type) == Some(&HASH);
        let names = self.definition.attribute_names(&self.columns);
        let mut columns = Vec::with_capacity(names.len());
        for (position, key) in self.columns.iter().enumerate() {
            let metadata = self.key_metadata(position, table_columns);
            let ty = metadata
                .ty
                // Document tables have no declared row schema. Their plain fields
                // use the same text catalog type as SQL index binding; predecessor
                // and direct-API declarations need not store key_types.
                .or_else(|| {
                    (!columns_declared && table_columns.is_empty() && key.column().is_some())
                        .then_some(const { &uqa_sql::ast::ColumnType::Text })
                })
                .cloned()
                .ok_or_else(|| {
                    SQLError::Internal("missing expression index attribute type".into())
                })?;
            let mut attribute = uqa_sql::ast::ColumnDef::nullable(
                &names[position],
                if hash {
                    uqa_sql::ColumnType::Integer
                } else {
                    ty
                },
            );
            attribute.collation_oid = metadata.collation_oid;
            if !hash {
                attribute.array_dimensions = metadata.array_dimensions;
            }
            columns.push(attribute);
        }
        for (position, name) in self.definition.included_columns.iter().enumerate() {
            let source = table_columns.iter().find(|column| column.name == *name);
            let ty = source
                .map(|column| &column.ty)
                .or_else(|| {
                    (!columns_declared && table_columns.is_empty())
                        .then_some(const { &uqa_sql::ast::ColumnType::Text })
                })
                .ok_or_else(|| SQLError::UnknownColumn(name.clone()))?;
            let attribute_name = &names[self.columns.len() + position];
            let mut attribute = uqa_sql::ast::ColumnDef::nullable(attribute_name, ty.clone());
            attribute.array_dimensions = source.map_or(0, |c| c.array_dimensions);
            attribute.collation_oid = Some(0);
            columns.push(attribute);
        }
        Ok(columns)
    }
}

#[cfg(test)]
mod attributes_tests;
mod cache;
pub(crate) mod legacy;
pub(in crate::catalog) use cache::IndexRelations;
pub(crate) use cache::{catalog_index_by_name, catalog_index_by_oid, catalog_index_for_constraint};

pub fn catalog_index_relations<'a>(
    catalog: &'a CatalogReadView,
    _resolution: &RelationNameResolution,
) -> Result<&'a [CatalogIndexRelation], SQLError> {
    cache::catalog_index_relations(catalog)
}

fn build_index_relations(catalog: &CatalogReadView) -> Result<Vec<CatalogIndexRelation>, SQLError> {
    let mut rows = Vec::new();
    let mut addresses = std::collections::BTreeMap::new();
    let mut parents = std::collections::BTreeSet::new();
    for row in catalog.catalog_indexes() {
        #[cfg(test)]
        cache::record_decode();
        let definition =
            index_definition(row).map_err(|error| SQLError::Internal(error.to_string()))?;
        let identity = definition.catalog.as_ref().ok_or_else(|| {
            SQLError::Internal(format!(
                "index `{}` has no catalog identity",
                row.relation.qualified_name()
            ))
        })?;
        addresses.insert(identity.identity.object_id, identity.identity.oid);
        parents.extend(definition.relationships.parent_index);
        rows.push((row, definition));
    }
    rows.into_iter()
        .map(|(row, definition)| {
            let table =
                RelationIdentity::from_legacy_name(&row.table_name).map_err(SQLError::Internal)?;
            let table = catalog
                .snapshot()
                .tables
                .get(&table)
                .ok_or_else(|| SQLError::UnknownTable(row.table_name.clone()))?;
            let identity = definition
                .catalog
                .as_ref()
                .expect("validated index identity");
            identity
                .validate(table.object_id)
                .map_err(|error| SQLError::Internal(error.to_string()))?;
            definition
                .relationships
                .validate(identity.identity.object_id)
                .map_err(|error| SQLError::Internal(error.to_string()))?;
            let key = crate::catalog::index::owning_key(table, row, &definition)?;
            let parent_index_oid = definition
                .relationships
                .parent_index
                .map(|parent| {
                    addresses.get(&parent).copied().ok_or_else(|| {
                        SQLError::Internal(format!(
                            "index `{}` has no parent index",
                            row.relation.qualified_name()
                        ))
                    })
                })
                .transpose()?;
            Ok(CatalogIndexRelation {
                system: None,
                relation: row.relation.clone(),
                table_name: row.table_name.clone(),
                index_type: row.index_type.clone(),
                columns: index_columns(&row.columns_json)?,
                constraint_kind: key.map(|key| key.kind),
                deferrability: key.map(|key| key.deferrability).unwrap_or_default(),
                exclusion: key.is_some_and(|key| key.without_overlaps),
                relkind: RelationKind::Index.catalog_kind(table.hierarchy.partition_spec.is_some()),
                is_partition: parent_index_oid.is_some(),
                has_children: parents.contains(&identity.identity.object_id),
                parent_index_oid,
                options: uqa_sql::catalog::index::stored::parameters(&row.parameters_json)?,
                definition,
            })
        })
        .collect()
}

fn index_key_ordinals(
    index: &CatalogIndexRelation,
    table_cols: &[uqa_sql::ast::ColumnDef],
) -> Result<Vec<i64>, SQLError> {
    index
        .columns
        .iter()
        .map(uqa_sql::ast::IndexKey::column)
        .chain(
            index
                .definition
                .included_columns
                .iter()
                .map(|name| Some(name.as_str())),
        )
        .map(|column| {
            column
                .and_then(|name| table_cols.iter().position(|item| item.name == name))
                .map(|position| {
                    super::super::helpers::rows::column_ordinal(position, &table_cols[position])
                })
                .transpose()
                .map(|ordinal| ordinal.unwrap_or(0))
        })
        .collect()
}

pub fn build_pg_index(
    context: &crate::catalog::context::CatalogContext<'_>,
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    request: &super::super::CatalogRequest,
) -> Result<Vec<ResultRow>, SQLError> {
    let mut rows = Vec::new();
    for index in catalog_index_relations(catalog, resolution)?
        .iter()
        .chain(system_indexes::indexes())
    {
        let table = system_indexes::index_table(index, catalog, resolution)?;
        let table_cols = table.columns;
        let keys = index_key_ordinals(index, table_cols)?;
        let expressions = if request.includes("indexprs") {
            super::super::expression_nodes::encode_list(
                context,
                catalog,
                table_cols,
                index.columns.iter().filter_map(|key| match key {
                    uqa_sql::ast::IndexKey::Expression(expression) => Some(expression.as_ref()),
                    uqa_sql::ast::IndexKey::Column(_) => None,
                }),
            )?
        } else {
            Value::Null
        };
        let column_count = catalog_usize(index.columns.len(), "pg_index column count")?;
        let total_count = catalog_usize(
            index.columns.len() + index.definition.included_columns.len(),
            "pg_index total column count",
        )?;
        rows.push(row([
            ("indexrelid", int_value(index.oid())),
            ("indrelid", int_value(table.oid)),
            ("indnatts", int_value(total_count)),
            ("indnkeyatts", int_value(column_count)),
            ("indisunique", bool_value(index.definition.unique)),
            (
                "indnullsnotdistinct",
                bool_value(index.definition.nulls_not_distinct),
            ),
            ("indisprimary", bool_value(index.is_primary())),
            ("indisexclusion", bool_value(index.exclusion)),
            (
                "indimmediate",
                bool_value(!index.deferrability.is_deferrable()),
            ),
            ("indisclustered", bool_value(index.definition.clustered)),
            ("indisvalid", bool_value(index.definition.state.valid())),
            ("indcheckxmin", bool_value(false)),
            ("indisready", bool_value(index.definition.state.ready())),
            ("indislive", bool_value(index.definition.state.live())),
            ("indisreplident", bool_value(false)),
            (
                "indkey",
                catalog_int2vector(
                    keys.into_iter().map(Value::Int).collect(),
                    "pg_index.indkey",
                )?,
            ),
            ("indcollation", index_collations(index, table_cols)?),
            (
                "indclass",
                index_operator_classes(index, table.operator_classes)?,
            ),
            ("indoption", index_options(index)?),
            ("indexprs", expressions),
            (
                "indpred",
                index
                    .definition
                    .predicate
                    .as_deref()
                    .filter(|_| request.includes("indpred"))
                    .map(|predicate| {
                        super::super::expression_nodes::encode(
                            context,
                            catalog,
                            table_cols,
                            None,
                            predicate,
                            Some(&uqa_sql::ColumnType::Boolean),
                        )
                        .map(|node| node.to_string())
                    })
                    .transpose()?
                    .map_or(Value::Null, Value::Str),
            ),
        ]));
    }
    Ok(rows)
}

fn index_operator_classes(
    index: &CatalogIndexRelation,
    classes: Option<&[i64]>,
) -> Result<Value, SQLError> {
    let ids = match classes {
        Some(classes) => classes.iter().copied().map(Value::Int).collect(),
        None => {
            let Some(ids) = (0..index.columns.len())
                .map(|pos| {
                    index
                        .key_operator_class(pos)
                        .map(|oid| Value::Int(i64::from(oid)))
                })
                .collect::<Option<Vec<_>>>()
            else {
                return Ok(Value::Null);
            };
            ids
        }
    };
    catalog_oidvector(ids, "pg_index.indclass")
}

fn index_collations(
    index: &CatalogIndexRelation,
    table_cols: &[uqa_sql::ast::ColumnDef],
) -> Result<Value, SQLError> {
    catalog_oidvector(
        (0..index.columns.len())
            .map(|position| {
                let metadata = index.key_metadata(position, table_cols);
                let oid = metadata.collation_oid.map(i64::from).unwrap_or_else(|| {
                    metadata
                        .ty
                        .map_or(0, uqa_sql::catalog::type_metadata::pg_type_collation_oid)
                });
                Value::Int(oid)
            })
            .collect(),
        "pg_index.indcollation",
    )
}

fn index_options(index: &CatalogIndexRelation) -> Result<Value, SQLError> {
    catalog_int2vector(
        (0..index.columns.len())
            .map(|position| {
                let order = index
                    .definition
                    .column_order
                    .get(position)
                    .copied()
                    .unwrap_or_default();
                Value::Int(i64::from(order.descending) + 2 * i64::from(order.nulls_first))
            })
            .collect(),
        "pg_index.indoption",
    )
}

pub fn build_pg_indexes(
    output: Option<&dyn uqa_sql::expr::EngineHook>,
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Vec<ResultRow>, SQLError> {
    let mut rows = Vec::new();
    for index in catalog_index_relations(catalog, resolution)?
        .iter()
        .chain(system_indexes::indexes())
    {
        let (schema, table) = split_schema_name(&index.table_name)?;
        let qualified_table = format!(
            "{}.{}",
            uqa_sql::expr::quote_ident(if schema.starts_with("pg_temp_") {
                uqa_sql::catalog::temporary_namespace::TEMPORARY_SCHEMA_ALIAS
            } else {
                &schema
            }),
            uqa_sql::expr::quote_ident(&table)
        );
        let index_target = if index.relkind == CatalogRelationKind::PartitionedIndex {
            format!("ONLY {qualified_table}")
        } else {
            qualified_table
        };
        rows.push(row([
            ("schemaname", str_value(schema)),
            ("tablename", str_value(table.clone())),
            ("indexname", str_value(index.relation.name.clone())),
            ("tablespace", Value::Null),
            (
                "indexdef",
                str_value(indexdef(
                    output,
                    catalog,
                    resolution,
                    index,
                    &index_target,
                    false,
                    control,
                )?),
            ),
        ]));
    }
    Ok(rows)
}
