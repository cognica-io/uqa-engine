//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Relation names survive empty descriptors and preserve lexical scope.

use super::*;
use crate::{ast::CompositeTypeReference, schema::ScalarTypeSchema, ScalarExpr};

fn row_type(name: &str, oid: u32) -> ColumnType {
    ColumnType::Composite(CompositeTypeReference {
        schema: "public".into(),
        name: name.into(),
        oid,
        array_oid: oid + 1,
        relation_oid: oid + 2,
    })
}

fn source(name: &str, oid: u32, columns: &[&str]) -> RowSchema {
    RowSchema::with_qualified_types(
        name,
        columns.iter().map(|column| (*column).into()).collect(),
        vec![Some(ColumnType::Integer); columns.len()],
    )
    .with_relation_row_type(name, row_type(name, oid))
    .unwrap()
}

#[test]
fn named_whole_rows_preserve_empty_scopes_and_ordinary_column_precedence() {
    for columns in [vec![], vec!["n"], vec!["t"]] {
        let schema = source("t", 20_000, &columns);
        assert!(schema.has_qualifier("t"));
        assert_eq!(schema.len(), columns.len());
        assert_eq!(schema.physical_width(), columns.len());
        assert_eq!(schema.whole_row_type("t"), Some(&row_type("t", 20_000)));
        for expression in [
            ScalarExpr::Column("t".into()),
            ScalarExpr::QualifiedStar("t".into()),
        ] {
            let expected = if columns == ["t"] && matches!(expression, ScalarExpr::Column(_)) {
                ColumnType::Integer
            } else {
                row_type("t", 20_000)
            };
            assert_eq!(
                crate::scalar_type(&expression, &schema, &[]).unwrap(),
                Some(expected)
            );
        }
    }
    assert!(RowSchema::default()
        .with_relation_row_type("t", ColumnType::Record)
        .is_err());
    assert!(RowSchema::new(vec!["n".into()])
        .with_relation_row_type("t", row_type("t", 20_000))
        .is_err());
}

#[test]
fn relation_row_types_follow_aliases_and_scope_boundaries() {
    let schema = source("t", 20_000, &["n"]);
    assert!(schema.names_relation_in_schema("public", "t"));
    assert!(!schema.names_relation_in_schema("other", "t"));
    let identical = RowSchema::with_relation_qualifier(&schema, "t");
    let control = uqa_core::memory::ProductionControl::uncontrolled();
    let admitted = RowSchema::with_relation_qualifier_with_control(&schema, "t", &control).unwrap();
    for aliased in [&identical, &admitted] {
        assert_eq!(aliased.whole_row_type("t"), schema.whole_row_type("t"));
        assert!(!aliased.names_relation_in_schema("public", "t"));
    }
    let alias = RowSchema::with_relation_qualifier(&schema, "renamed");
    assert_eq!(alias.whole_row_type("renamed"), schema.whole_row_type("t"));
    assert!(!alias.has_qualifier("t"));
    let projection = RowSchema::select(&schema, &[("n".into(), "n".into())]);
    assert!(!projection.has_qualifier("t"));
    assert_eq!(projection.whole_row_type("t"), None);
    let hidden = RowSchema::append_hidden_typed(&schema, &[Some(ColumnType::Text)]);
    assert!(Arc::ptr_eq(
        schema.index.cold.row_types.0.as_ref().unwrap(),
        hidden.index.cold.row_types.0.as_ref().unwrap()
    ));
    let (canonical, _) = hidden.canonical_projection();
    assert_eq!(canonical.whole_row_type("t"), schema.whole_row_type("t"));
    let extended = RowSchema::append_typed(&schema, &[("extra".into(), Some(ColumnType::Text))]);
    let alias = RowSchema::with_relation_qualifier(&extended, "extended");
    assert_eq!(alias.whole_row_type("extended"), None);
}

#[test]
fn named_empty_relations_shadow_outer_relation_types_and_qualified_fields() {
    let outer = source("t", 20_000, &["n"]);
    let inner = source("t", 30_000, &[]);
    let scope = RowSchema::with_outer_schema(&inner, &outer);
    assert_eq!(scope.whole_row_type("t"), inner.whole_row_type("t"));
    assert!(!scope.has_qualified_column("t", "n"));
    let scope = RowSchema::with_outer_schema(&RowSchema::default(), &outer);
    assert_eq!(scope.whole_row_type("t"), outer.whole_row_type("t"));
    assert!(scope.has_qualified_column("t", "n"));
    let alias = RowSchema::with_relation_qualifier(&scope, "local");
    assert_eq!(alias.whole_row_type("local"), None);
}

#[test]
fn joins_keep_independent_relation_types_without_inventing_a_combined_named_row() {
    let left = source("a", 20_000, &[]);
    let two_empty_sources = left
        .clone()
        .with_relation_row_type("b", row_type("b", 30_000))
        .unwrap();
    assert_eq!(
        two_empty_sources.whole_row_type("a"),
        left.whole_row_type("a")
    );
    assert_eq!(
        two_empty_sources.whole_row_type("b"),
        Some(&row_type("b", 30_000))
    );
    let alias = RowSchema::with_relation_qualifier(&two_empty_sources, "combined");
    assert_eq!(alias.whole_row_type("combined"), None);
    let right = source("b", 30_000, &["n"]);
    let joined = RowSchema::join(&left, &right, Vec::new());
    assert_eq!(joined.whole_row_type("a"), left.whole_row_type("a"));
    assert_eq!(joined.whole_row_type("b"), right.whole_row_type("b"));
    let alias = RowSchema::with_relation_qualifier(&joined, "joined");
    assert_eq!(alias.whole_row_type("joined"), None);
    assert_eq!(
        crate::scalar_type(&ScalarExpr::QualifiedStar("joined".into()), &alias, &[]).unwrap(),
        Some(ColumnType::Record)
    );
    for anonymous in [
        RowSchema::default(),
        RowSchema::with_qualified_types(
            "anonymous",
            vec!["extra".into()],
            vec![Some(ColumnType::Text)],
        ),
    ] {
        let joined = RowSchema::join(&right, &anonymous, Vec::new());
        let alias = RowSchema::with_relation_qualifier(&joined, "joined");
        assert_eq!(alias.whole_row_type("joined"), None);
    }
}

#[test]
fn anonymous_empty_sources_keep_names_without_claiming_a_named_type() {
    for schema in [
        RowSchema::with_qualified_types("q", Vec::new(), Vec::new()),
        RowSchema::with_column_metadata(Some("q"), std::iter::empty()),
        RowSchema::with_relation_qualifier(&RowSchema::default(), "q"),
    ] {
        assert!(schema.has_sql_bindings());
        assert!(schema.has_qualifier("q"));
        assert_eq!(schema.len(), 0);
        assert_eq!(schema.physical_width(), 0);
        assert_eq!(schema.whole_row_type("q"), None);
        assert_eq!(
            crate::scalar_type(&ScalarExpr::Column("q".into()), &schema, &[]).unwrap(),
            Some(ColumnType::Record)
        );
        let copied = schema.clone();
        assert!(schema.shares_index(&copied));
        let alias = RowSchema::with_relation_qualifier(&schema, "renamed");
        assert!(alias.has_qualifier("renamed"));
        assert!(!alias.has_qualifier("q"));
        assert_eq!(alias.whole_row_type("renamed"), None);
        let joined = RowSchema::join(&schema, &alias, []);
        assert!(joined.has_qualifier("q"));
        assert!(joined.has_qualifier("renamed"));
        let joined_alias = RowSchema::with_relation_qualifier(&joined, "j");
        assert!(joined_alias.has_qualifier("j"));
        assert!(!joined_alias.has_qualifier("q"));
        assert_eq!(joined_alias.whole_row_type("j"), None);
        let (canonical, _) = schema.canonical_projection();
        assert!(canonical.has_qualifier("q"));
        assert!(!RowSchema::select(&schema, &[]).has_qualifier("q"));
    }
    assert!(RowSchema::default().index.cold.row_types.0.is_none());
    let ordinary = RowSchema::with_qualified_types("q", vec!["k".into()], vec![None]);
    assert!(ordinary.index.cold.row_types.0.is_none());
}

#[test]
fn anonymous_empty_namespaces_shadow_named_outer_rows() {
    let outer = source("q", 20_000, &["k"]);
    let local = RowSchema::with_qualified_types("q", Vec::new(), Vec::new());
    let scope = RowSchema::with_outer_schema(&local, &outer);
    assert!(scope.has_qualifier("q"));
    assert_eq!(scope.whole_row_type("q"), None);
    assert!(!scope.has_qualified_column("q", "k"));
    assert!(scope.qualified_star_position_layout("q").is_empty());
}

#[test]
fn admitted_named_row_types_preserve_namespace_replacement_and_last_reader() {
    use uqa_core::{
        memory::{MemoryBudget, ProductionControl},
        CancellationToken,
    };
    let left = source("a", 20_000, &["n"]);
    let right = source("b", 30_000, &["n"]);
    let input = RowSchema::join(&left, &right, []);
    let ty = row_type("replacement", 40_000);
    let expected = input
        .clone()
        .with_relation_row_type("a", ty.clone())
        .unwrap();
    let memory = MemoryBudget::new(1 << 20);
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let control = ProductionControl::new(&memory, &original, &invoking);
    let output = input
        .clone()
        .with_relation_row_type_with_control("a", &ty, &control)
        .unwrap();
    assert_eq!(output, expected);
    let retained = output.clone();
    let held = memory.used();
    drop(output);
    assert_eq!(memory.used(), held);
    drop(retained);
    assert_eq!(memory.used(), 0);
    for token in [&original, &invoking] {
        token.cancel();
        assert_eq!(
            input
                .clone()
                .with_relation_row_type_with_control("a", &ty, &control)
                .unwrap_err()
                .sqlstate(),
            Some("57014")
        );
        assert_eq!(memory.used(), 0);
        token.reset();
    }
    let unique = source("a", 20_000, &["n"]);
    let names = unique.columns().as_ptr();
    let unique = unique
        .with_relation_row_type_with_control("a", &ty, &control)
        .unwrap();
    assert_eq!(unique.columns().as_ptr(), names);
    assert_eq!(unique.whole_row_type("a"), Some(&ty));
    drop(unique);
    assert_eq!(memory.used(), 0);
    let wide = row_type(&"x".repeat(1 << 20), 40_000);
    let occupied = memory.reserve(memory.available() - (32 << 10)).unwrap();
    let allocation = allocation_counter::measure(|| {
        assert_eq!(
            input
                .clone()
                .with_relation_row_type_with_control("a", &wide, &control)
                .unwrap_err()
                .sqlstate(),
            Some("53200")
        );
    });
    assert!(allocation.bytes_total < 128 << 10, "{allocation:?}");
    assert_eq!(memory.used(), occupied.bytes());
}

#[test]
fn scalar_source_types_follow_namespaces_without_flattening_single_column_rows() {
    use uqa_core::{
        memory::{MemoryBudget, ProductionControl},
        CancellationToken,
    };
    let memory = MemoryBudget::new(1 << 20);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&memory, &token, &token);
    let single =
        RowSchema::with_qualified_types("g", vec!["v".into()], vec![Some(ColumnType::Integer)]);
    let function = single
        .clone()
        .with_source_type_with_control("g", &ColumnType::Integer, &control)
        .unwrap();
    for expr in [
        ScalarExpr::Column("g".into()),
        ScalarExpr::QualifiedStar("g".into()),
    ] {
        assert_eq!(
            crate::scalar_type(&expr, &function, &[]).unwrap(),
            Some(ColumnType::Integer)
        );
        assert_eq!(
            crate::scalar_type(&expr, &single, &[]).unwrap(),
            Some(ColumnType::Record)
        );
    }
    let row = source("t", 20_000, &["n"]);
    let joined = RowSchema::join(&function, &row, []);
    assert!(joined.scalar_function_source("g"));
    assert!(!joined.scalar_function_source("t"));
    assert_eq!(joined.whole_row_type("t"), row.whole_row_type("t"));
    let scope = RowSchema::with_outer_schema(&single, &function);
    assert!(!scope.scalar_function_source("g"));
    assert!(
        RowSchema::with_outer_schema(&RowSchema::default(), &function).scalar_function_source("g")
    );
}
