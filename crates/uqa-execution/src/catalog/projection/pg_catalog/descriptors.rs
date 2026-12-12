//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Project system catalog descriptors into their relation, attribute and type catalogs.

use super::super::{
    helpers::rows::{catalog_array, catalog_ordinal, str_value},
    relation_catalog::table_acl_catalog_value,
};
use super::{
    attributes::{attribute_column, pg_attribute_row},
    relations::pg_class_catalog_row,
};
use crate::catalog::CatalogReadView;
use uqa_core::{catalog_role::RoleIdentity, RelationIdentity};
use uqa_sql::{
    catalog::{
        catalog_descriptors, relation_oids::RelationCatalogOids, resolution::RelationKind,
        security::system_relations::SystemRelationSecurityCatalog, SystemRelation, VirtualRelation,
    },
    ResultRow, SQLError,
};

pub fn class_rows(catalog: &CatalogReadView) -> Result<Vec<ResultRow>, SQLError> {
    catalog_descriptors()
        .map(|descriptor| {
            let relation = descriptor.relation;
            let is_table = relation.relation_kind() == RelationKind::Table;
            let mut row = pg_class_catalog_row(
                catalog,
                relation.oid(),
                i64::from(descriptor.row_type),
                relation.namespace(),
                relation.name(),
                if is_table { "r" } else { "v" },
                i64::try_from(relation.schema().len()).expect("catalog column count"),
                0.0,
                is_table,
                relation.is_shared_catalog(),
            );
            if let Some(security) = descriptor_security(catalog, relation)? {
                row.insert(
                    "relacl".into(),
                    table_acl_catalog_value(&security.role_owner, security.acl.as_ref())?,
                );
            }
            if matches!(
                relation,
                VirtualRelation::PgStats
                    | VirtualRelation::PgStatsExt
                    | VirtualRelation::PgStatsExtExprs
            ) {
                row.insert(
                    "reloptions".into(),
                    catalog_array(
                        vec![str_value("security_barrier=true")],
                        "pg_class.reloptions",
                    )?,
                );
            }
            Ok(row)
        })
        .collect()
}

fn descriptor_security(
    catalog: &CatalogReadView,
    relation: VirtualRelation,
) -> Result<Option<crate::catalog::security::TableSecurity>, SQLError> {
    if catalog.snapshot().definitions.roles.is_empty() {
        return Ok(None);
    }
    catalog
        .relation_security_names(
            &catalog.system_relation_security(SystemRelation::Projected(relation)),
        )
        .map(Some)
}

pub fn attribute_rows(catalog: &CatalogReadView) -> Result<Vec<ResultRow>, SQLError> {
    let mut rows = Vec::new();
    for descriptor in catalog_descriptors() {
        let security = descriptor_security(catalog, descriptor.relation)?;
        for (index, (name, ty)) in descriptor.relation.schema().into_iter().enumerate() {
            let mut row = pg_attribute_row(
                descriptor.relation.oid(),
                catalog_ordinal(index, "catalog attribute")?,
                &descriptor_column(descriptor, index, &name, ty),
            );
            if let Some(security) = &security {
                if let Some(acl) = security.column_acls.get(&name) {
                    row.insert(
                        "attacl".into(),
                        table_acl_catalog_value(&security.role_owner, Some(acl))?,
                    );
                }
            }
            rows.push(row);
        }
    }
    Ok(rows)
}

pub(super) fn descriptor_column(
    descriptor: &uqa_sql::catalog::SystemCatalogDescriptor,
    index: usize,
    name: &str,
    ty: uqa_sql::ColumnType,
) -> uqa_sql::ast::ColumnDef {
    let collation = descriptor.relation.attribute_collation(name, &ty);
    let mut column = attribute_column(name, ty, descriptor.attribute_is_required(index));
    column.collation_oid = Some(u32::try_from(collation).expect("catalog attribute collation OID"));
    column
}

pub fn type_rows(catalog: &CatalogReadView) -> Vec<ResultRow> {
    let mut rows = Vec::new();
    for descriptor in catalog_descriptors() {
        let relation = descriptor.relation;
        let array_name = format!("_{}", relation.name());
        super::row_types::append_rows(
            &mut rows,
            catalog,
            &RelationIdentity::new(relation.namespace(), relation.name()),
            RelationCatalogOids {
                relation: u32::try_from(relation.oid()).expect("catalog relation OID"),
                row_type: Some(descriptor.row_type),
                array_type: Some(descriptor.array_type),
                rule: None,
            },
            RoleIdentity::BOOTSTRAP,
            Some(&array_name),
        );
    }
    rows
}
