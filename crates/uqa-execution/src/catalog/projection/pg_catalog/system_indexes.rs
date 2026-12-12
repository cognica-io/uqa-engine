//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Read bootstrap primary keys through the same index and constraint projections as stored tables.

use std::sync::LazyLock;
use uqa_core::{catalog_role::RoleIdentity, RelationIdentity};
use uqa_sql::catalog::resolution::CatalogRelationKind;
use uqa_sql::{
    ast::{ColumnDef, IndexKey},
    catalog::{
        catalog_descriptors,
        index::{
            system::{SystemKey, SystemKeyConstraint},
            IndexDefinition,
        },
    },
    SQLError,
};

use super::{descriptors::descriptor_column, CatalogIndexRelation};
use crate::catalog::projection::helpers::constraints::{
    ConstraintCatalogColumn, ConstraintCatalogKind, ConstraintCatalogRow, ConstraintCatalogState,
    ConstraintDeferralState, ConstraintInheritanceState, ConstraintValidationState,
};
use crate::catalog::{CatalogReadView, RelationNameResolution};

struct SystemIndex {
    key: &'static SystemKey,
    index: CatalogIndexRelation,
    table_columns: Vec<ColumnDef>,
    operator_classes: Vec<i64>,
    constraints: Vec<ConstraintCatalogRow>,
}

static INDEXES: LazyLock<Vec<SystemIndex>> =
    LazyLock::new(|| SystemKey::ALL.iter().map(SystemIndex::new).collect());

impl SystemIndex {
    fn new(key: &'static SystemKey) -> Self {
        let relation = key.relation;
        let descriptor = catalog_descriptors()
            .find(|descriptor| descriptor.relation == relation)
            .expect("system key table descriptor");
        let table_columns: Vec<_> = relation
            .schema()
            .into_iter()
            .enumerate()
            .map(|(i, (name, ty))| descriptor_column(descriptor, i, &name, ty))
            .collect();
        let mut constraints = Vec::new();
        let mut key_columns = Vec::new();
        let mut operator_classes = Vec::new();
        for column in key.columns {
            let index = table_columns
                .iter()
                .position(|ty| ty.name == column.name)
                .expect("system key column belongs to its table");
            let class = uqa_sql::catalog::index::operator_classes::default_btree_operator_class(
                &table_columns[index].ty,
            )
            .expect("system index column has a default B-tree operator class");
            operator_classes.push(i64::from(class.oid));
            let column_ref = ConstraintCatalogColumn {
                name: column.name.to_owned(),
                table_ordinal: i64::try_from(index + 1).expect("system key column number"),
            };
            if let Some((oid, name)) = column.not_null_constraint {
                constraints.push(system_constraint(
                    key,
                    oid,
                    name,
                    ConstraintCatalogKind::NotNull,
                    vec![column_ref.clone()],
                ));
            }
            key_columns.push(column_ref);
        }
        let constraint_kind = key.constraint.map(|constraint| {
            use uqa_sql::ast::TableKeyConstraintKind;
            let (kind, catalog_kind) = match constraint {
                SystemKeyConstraint::Primary(_) => (
                    TableKeyConstraintKind::PrimaryKey,
                    ConstraintCatalogKind::PrimaryKey,
                ),
                SystemKeyConstraint::Unique(_) => (
                    TableKeyConstraintKind::Unique,
                    ConstraintCatalogKind::Unique {
                        nulls_not_distinct: false,
                    },
                ),
            };
            constraints.push(system_constraint(
                key,
                constraint.oid(),
                key.name,
                catalog_kind,
                key_columns,
            ));
            kind
        });
        Self {
            key,
            table_columns,
            operator_classes,
            constraints,
            index: CatalogIndexRelation {
                relation: RelationIdentity::new(relation.namespace(), key.name),
                table_name: relation.qualified_name(),
                index_type: "btree".into(),
                columns: key
                    .columns
                    .iter()
                    .map(|column| IndexKey::Column(column.name.into()))
                    .collect(),
                definition: IndexDefinition {
                    unique: key.constraint.is_some(),
                    ..IndexDefinition::default()
                },
                constraint_kind,
                exclusion: false,
                relkind: CatalogRelationKind::Index,
                is_partition: false,
                has_children: false,
                parent_index_oid: None,
                btree_fill: None,
            },
        }
    }
}

fn system_constraint(
    key: &SystemKey,
    oid: i64,
    name: &str,
    kind: ConstraintCatalogKind,
    columns: Vec<ConstraintCatalogColumn>,
) -> ConstraintCatalogRow {
    ConstraintCatalogRow {
        schema: key.relation.namespace().into(),
        table: key.relation.name().into(),
        name: name.into(),
        object_id: None,
        catalog_oid: Some(oid),
        kind,
        columns,
        state: ConstraintCatalogState::new(
            ConstraintValidationState::new(true, true),
            ConstraintDeferralState::NotDeferrable,
            ConstraintInheritanceState::new(matches!(
                kind,
                ConstraintCatalogKind::PrimaryKey | ConstraintCatalogKind::Unique { .. }
            )),
        ),
        period: false,
        foreign_key: None,
        expression: None,
        parent_oid: None,
    }
}

pub(in crate::catalog::projection) fn indexes<'a>() -> impl Iterator<Item = &'a CatalogIndexRelation>
{
    INDEXES.iter().map(|entry| &entry.index)
}

pub(in crate::catalog::projection) fn constraints(
) -> impl Iterator<Item = &'static ConstraintCatalogRow> {
    INDEXES.iter().flat_map(|entry| &entry.constraints)
}

pub(in crate::catalog::projection) struct IndexTable<'a> {
    pub oid: i64,
    pub owner: i64,
    pub columns: &'a [ColumnDef],
    pub declared: bool,
    pub operator_classes: Option<&'a [i64]>,
}

pub(in crate::catalog::projection) fn index_table<'a>(
    index: &CatalogIndexRelation,
    catalog: &'a CatalogReadView,
    resolution: &RelationNameResolution,
) -> Result<IndexTable<'a>, SQLError> {
    if index.relation.schema == "pg_catalog" {
        if let Some(entry) = INDEXES
            .iter()
            .find(|entry| entry.index.relation == index.relation)
        {
            return Ok(IndexTable {
                oid: entry.key.relation.oid(),
                owner: RoleIdentity::BOOTSTRAP.oid,
                columns: &entry.table_columns,
                declared: true,
                operator_classes: Some(&entry.operator_classes),
            });
        }
    }
    let table = catalog
        .table(resolution, &index.table_name)?
        .ok_or_else(|| SQLError::UnknownTable(index.table_name.clone()))?;
    Ok(IndexTable {
        oid: i64::from(table.catalog_oids.relation),
        owner: table.security.role_owner.oid,
        columns: &table.columns,
        declared: table.columns_declared,
        operator_classes: None,
    })
}
