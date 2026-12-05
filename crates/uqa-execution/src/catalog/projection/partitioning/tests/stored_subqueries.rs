//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::catalog::{
    cache::RegtypeOutputCache,
    test_support::{empty_catalog, table_snapshot, CatalogServices},
};
use uqa_core::{memory::RetainedValue, RelationIdentity};
use uqa_sql::ast::{ColumnDef, TableConstraintSet};
use uqa_sql::catalog::{roles::RoleDefinitions, security::BoundSchemaSecurity};

#[test]
fn stored_range_names_follow_current_attributes_and_search_path() {
    let reference: serde_json::Value =
        serde_json::from_str(include_str!("query_renames.json")).unwrap();
    let oid = |key: &str| reference[key].as_str().unwrap().parse::<u32>().unwrap();
    for state in ["initial", "renamed", "shadowed"] {
        let renamed = state == "renamed";
        let mut snapshot = empty_catalog().snapshot().clone();
        snapshot.definitions.roles = RetainedValue::new(RoleDefinitions::initial_catalog());
        let mut schemas = BoundSchemaSecurity::initial_catalog();
        if state == "shadowed" {
            schemas
                .insert("other".into(), BoundSchemaSecurity::bootstrap("other"))
                .unwrap();
        }
        snapshot.definitions.schemas = RetainedValue::new(schemas);
        let mut services = CatalogServices::default();
        let mut table = |schema: &str, name: &str, oid: u32, attributes: &[(i16, &str)]| {
            let columns = attributes
                .iter()
                .map(|(number, name)| {
                    let mut column = ColumnDef::nullable(*name, ColumnType::Integer);
                    column.attribute_number = Some(*number);
                    column
                })
                .collect();
            let mut key = [0; 16];
            key[..4].copy_from_slice(&oid.to_le_bytes());
            let mut definition = table_snapshot(key, columns, TableConstraintSet::default());
            definition.catalog_oids.relation = oid;
            snapshot
                .tables
                .insert(RelationIdentity::new(schema, name), definition);
        };
        table(
            "public",
            "entries",
            oid("entries_oid"),
            &[(1, if renamed { "Entry Key" } else { "id" })],
        );
        if renamed {
            table(
                "public",
                "Lookup Records",
                oid("lookup_oid"),
                &[(2, "Foreign Key"), (3, "other"), (4, "new field")],
            );
        } else {
            table(
                "public",
                "lookup",
                oid("lookup_oid"),
                &[(2, "k"), (3, "other")],
            );
        }
        if state == "shadowed" {
            table("other", "lookup", 85_000, &[(1, "k")]);
            services.resolution.search_path.insert(0, "other".into());
        }
        let catalog = CatalogReadView::new(snapshot);
        let cache = RegtypeOutputCache::default();
        let context = services.context(&catalog, &cache);
        for policy in reference["cases"].as_array().unwrap() {
            for (index, pretty) in [false, true].into_iter().enumerate() {
                let args = [
                    str_value(policy["node"].as_str().unwrap()),
                    Value::Int(i64::from(oid("entries_oid"))),
                    Value::Bool(pretty),
                ];
                let rendered = pg_get_expr_value(&context, &args).unwrap();
                assert_eq!(
                    rendered,
                    str_value(policy[state][index].as_str().unwrap()),
                    "{state} {}",
                    policy["name"]
                );
            }
        }
    }
}
