//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{encode, Field, Node, SQLError};
use crate::catalog::{
    cache::RegtypeOutputCache,
    test_support::{empty_catalog, CatalogServices},
};

fn encode_projection(sql: &str) -> Result<Node, SQLError> {
    let uqa_sql::Statement::Select(select) = uqa_sql::compile(sql)?.remove(0) else {
        panic!("expected SELECT");
    };
    let mut snapshot = empty_catalog().snapshot().clone();
    snapshot.definitions.roles = uqa_core::memory::RetainedValue::new(
        uqa_sql::catalog::roles::RoleDefinitions::initial_catalog(),
    );
    snapshot.definitions.schemas = uqa_core::memory::RetainedValue::new(
        uqa_sql::catalog::security::BoundSchemaSecurity::initial_catalog(),
    );
    let catalog = crate::catalog::CatalogReadView::new(snapshot);
    let services = CatalogServices::default();
    let cache = RegtypeOutputCache::default();
    let context = services.context(&catalog, &cache);
    encode(
        &context,
        &catalog,
        &[],
        None,
        &select.projections[0].expr,
        None,
    )
}

#[test]
fn catalog_subquery_target_uses_the_selected_set_returning_overload() {
    let node = encode_projection("SELECT (SELECT pg_catalog.generate_series(1,2)) > 0").unwrap();
    let Field::List(args) = node.field("args").unwrap() else {
        panic!("operator arguments");
    };
    let Field::Node(link) = &args[0] else {
        panic!("sublink");
    };
    let Field::Node(query) = link.field("subselect").unwrap() else {
        panic!("query");
    };
    assert!(query.boolean("hasTargetSRFs").unwrap());
    let Field::List(targets) = query.field("targetList").unwrap() else {
        panic!("targets");
    };
    let Field::Node(target) = &targets[0] else {
        panic!("target entry");
    };
    let Field::Node(function) = target.field("expr").unwrap() else {
        panic!("function");
    };
    assert!(function.boolean("funcretset").unwrap());
    let catalog = super::super::builtin_routines::PG18_BUILTIN_ROUTINE_GROUPS;
    let integer = uqa_sql::catalog::type_metadata::pg_type_oid(&uqa_sql::ColumnType::Integer);
    let entry = catalog
        .iter()
        .flat_map(|group| group.iter())
        .find(|entry| entry.name == "generate_series" && entry.argument_types == [integer, integer])
        .unwrap();
    assert_eq!(function.integer("funcid").unwrap(), entry.oid);
    assert_eq!(
        function.integer("funcresulttype").unwrap(),
        entry.return_type
    );
}

#[test]
fn catalog_fallback_respects_the_written_routine_namespace() {
    let error = encode_projection("SELECT (SELECT public.generate_series(1,2))").unwrap_err();
    assert_eq!(error.sqlstate(), Some("42883"));
    assert_eq!(
        error.to_string(),
        "function public.generate_series(integer, integer) does not exist"
    );
}

#[test]
fn a_catalog_call_with_no_arguments_serializes_the_empty_node_list() {
    let node = encode_projection("SELECT pg_catalog.now()").unwrap();
    assert_eq!(node.field("args").unwrap(), &Field::Null);
}
