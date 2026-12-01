//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::ast::{ColumnDef, Statement};
use crate::catalog::{languages::SQL_LANGUAGE, transforms::TransformKey};
use std::num::NonZeroU32;

struct Types;

fn domain(name: &str, oid: u32, base: ColumnType) -> ColumnType {
    ColumnType::Domain {
        schema: "public".into(),
        name: name.into(),
        oid,
        array_oid: None,
        collation_oid: None,
        base: Box::new(base),
    }
}

impl RoutineTypeCatalog for Types {
    fn transform_oid(&self, key: TransformKey) -> Option<NonZeroU32> {
        match (key.type_oid.get(), key.language_oid.get()) {
            (3802, SQL_LANGUAGE) => NonZeroU32::new(20_001),
            (23, SQL_LANGUAGE) => NonZeroU32::new(20_002),
            _ => None,
        }
    }
    fn resolve_catalog_column_type(&self, name: &str) -> Option<ColumnType> {
        match name {
            "public.nested_documents" => Some(domain(
                "nested_documents",
                20_011,
                domain(
                    "documents",
                    20_010,
                    ColumnType::Array(Box::new(ColumnType::JsonB)),
                ),
            )),
            "public.document" => Some(domain("document", 20_012, ColumnType::JsonB)),
            name => ColumnType::from_sql_name(name).ok(),
        }
    }
    fn try_describe_table(&self, _: &str) -> Result<Option<Vec<ColumnDef>>, String> {
        Ok(None)
    }
    fn resolve_catalog_column_type_name(&self, name: &str) -> Result<ColumnType, SQLError> {
        ColumnType::from_sql_name(name)
    }
    fn resolve_catalog_user_type_by_oid(&self, _: u32) -> Option<ColumnType> {
        None
    }
    fn require_type_usage(&self, _: &ColumnType) -> Result<(), SQLError> {
        Ok(())
    }
    fn format_type(&self, ty: &ColumnType) -> Result<String, SQLError> {
        Ok(ty.sql_name())
    }
}

fn bind(types: &str, language: &str) -> Result<Vec<u32>, SQLError> {
    let sql = format!(
        "CREATE FUNCTION f() RETURNS integer LANGUAGE {language} TRANSFORM {types} AS 'SELECT 1'"
    );
    let Statement::CreateFunction(def) = crate::compile(&sql)?.remove(0) else {
        panic!("routine declaration");
    };
    bind_transform_types(&Types, &def, &def.attribute_clauses)
}

#[test]
fn routine_transforms_bind_each_scalar_or_array_element_in_written_order() {
    assert_eq!(
        bind(
            "FOR TYPE jsonb, FOR TYPE integer[], FOR TYPE public.nested_documents, FOR TYPE jsonb",
            "sql"
        )
        .unwrap(),
        [3802, 23, 3802, 3802]
    );
    for (types, language, missing) in [
        (
            "FOR TYPE jsonb, FOR TYPE public.document",
            "sql",
            "document",
        ),
        ("FOR TYPE jsonb, FOR TYPE text", "sql", "text"),
        ("FOR TYPE jsonb", "plpgsql", "jsonb"),
    ] {
        let error = bind(types, language).unwrap_err();
        assert_eq!(error.sqlstate(), Some("42704"));
        assert!(error.to_string().contains(missing), "{error}");
        assert!(error.to_string().contains(language), "{error}");
    }
}

#[test]
fn routine_transform_type_order_matches_the_registered_postgresql_caller() {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/parity/pg18/registered_transform_catalog_rows.json"
    )))
    .unwrap();
    let caller = &fixture["routine_caller"];
    let types = bind(caller["clauses"].as_str().unwrap(), "sql").unwrap();
    let values = types
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    assert_eq!(
        format!("{{{values}}}"),
        caller["registered"]["transform_types"].as_str().unwrap()
    );

    let Statement::CreateFunction(replacement) =
        crate::compile(caller["replace"].as_str().unwrap())
            .unwrap()
            .remove(0)
    else {
        panic!("routine replacement");
    };
    assert!(
        bind_transform_types(&Types, &replacement, &replacement.attribute_clauses)
            .unwrap()
            .is_empty()
    );
    assert!(caller["replaced"]["transform_types"].is_null());
}
