//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The same type OID acquires its selected support procedures and array at completion.

use super::{
    bool_value, int_value, namespace_oid, pg_type_catalog_row, special_pg_type_catalog_row,
    str_value, type_acl_value, CatalogReadView, PgTypeCatalogMetadata, PgTypeRoutineOids,
};
use uqa_sql::{ColumnType, ResultRow, SQLError};

pub(super) fn rows(catalog: &CatalogReadView) -> Result<Vec<ResultRow>, SQLError> {
    let mut rows = Vec::new();
    for definition in catalog.shells() {
        let namespace = namespace_oid(catalog, &definition.identity.schema);
        let owner = int_value(definition.owner.oid);
        let (mut row, array) = if let Some(base) = &definition.definition {
            let ty = definition
                .column_type_with_control(&uqa_core::memory::ProductionControl::uncontrolled())?
                .into_uncontrolled()
                .expect("uncontrolled catalog row");
            let metadata = base.metadata;
            let category = char::from(metadata.category).to_string();
            let delimiter = char::from(metadata.delimiter).to_string();
            let mut row =
                pg_type_catalog_row(&ty, namespace, "b", &category, metadata.preferred, 0, -1);
            let mut array = pg_type_catalog_row(
                &ColumnType::Array(Box::new(ty)),
                namespace,
                "b",
                "A",
                false,
                0,
                -1,
            );
            array.insert("typname".into(), str_value(base.array_name.clone()));
            array.insert("typowner".into(), owner.clone());
            array.insert("typdelim".into(), str_value(delimiter.clone()));
            row.insert("typdelim".into(), str_value(delimiter));
            if let Some(value) = &base.default {
                row.insert("typdefault".into(), str_value(value.clone()));
            }
            (row, Some(array))
        } else {
            let mut row = special_pg_type_catalog_row(PgTypeCatalogMetadata {
                oid: i64::from(definition.oid),
                name: definition.identity.name.as_str().into(),
                namespace_oid: namespace,
                len: 4,
                by_value: true,
                kind: "p",
                category: "P",
                preferred: false,
                delimiter: ",",
                relation_oid: 0,
                subscript: 0,
                element_oid: 0,
                array_oid: 0,
                routines: PgTypeRoutineOids::SHELL,
                align: "i",
                storage: "p",
                base_oid: 0,
                type_modifier: -1,
                collation_oid: 0,
            });
            row.insert("typisdefined".into(), bool_value(false));
            (row, None)
        };
        row.insert("typowner".into(), owner);
        row.insert(
            "typacl".into(),
            type_acl_value(catalog, definition.usage_acl.as_deref())?,
        );
        rows.push(row);
        rows.extend(array);
    }
    Ok(rows)
}
