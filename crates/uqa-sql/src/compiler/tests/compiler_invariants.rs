//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Compiler-wide parser, administrative-command, and malformed-AST invariants.

use super::*;
use crate::ast::{VacuumOption, VacuumOptionValue, VacuumTarget};

#[test]
fn vacuum_index_cleanup_uses_the_last_explicit_policy() {
    use crate::maintenance::{analyze_vacuum, IndexCleanup};
    let policy = |sql: &str| {
        let Statement::Vacuum(statement) = first(sql) else {
            panic!("expected VACUUM")
        };
        analyze_vacuum(&statement).map(|options| options.index_cleanup)
    };
    for (sql, expected) in [
        ("VACUUM docs", IndexCleanup::Auto),
        ("VACUUM (INDEX_CLEANUP) docs", IndexCleanup::Auto),
        (
            "VACUUM (INDEX_CLEANUP 0, INDEX_CLEANUP AUTO) docs",
            IndexCleanup::Auto,
        ),
        (
            "VACUUM (INDEX_CLEANUP true, INDEX_CLEANUP OFF) docs",
            IndexCleanup::Off,
        ),
        (
            "VACUUM (INDEX_CLEANUP false, INDEX_CLEANUP 1) docs",
            IndexCleanup::On,
        ),
        ("VACUUM (INDEX_CLEANUP ON) docs", IndexCleanup::On),
    ] {
        assert_eq!(policy(sql).unwrap(), expected, "{sql}");
    }
    for value in ["yes", "no", "bad"] {
        let sql = format!("VACUUM (INDEX_CLEANUP {value}) docs");
        let error = policy(&sql).unwrap_err();
        assert_eq!(error.sqlstate(), Some("42601"));
    }
}

#[test]
fn analyze_preserves_relation_lists_columns_and_inheritance() {
    let Statement::Analyze { table } = first("ANALYZE app.docs") else {
        panic!("not ANALYZE");
    };
    assert_eq!(table.as_deref(), Some("app.docs"));
    let Statement::Analyze { table } = first("ANALYZE") else {
        panic!("not ANALYZE");
    };
    assert!(table.is_none());

    let Statement::AnalyzeTargets(targets) =
        first("ANALYZE ONLY app.docs (title), app.posts (\"Title\", rank)")
    else {
        panic!("missing ANALYZE targets");
    };
    assert_eq!(
        targets,
        vec![
            VacuumTarget {
                catalog: None,
                table: "app.docs".into(),
                include_descendants: false,
                columns: vec!["title".into()]
            },
            VacuumTarget {
                catalog: None,
                table: "app.posts".into(),
                include_descendants: true,
                columns: vec!["Title".into(), "rank".into()]
            },
        ]
    );
    assert!(matches!(
        compile("ANALYZE (VERBOSE) docs"),
        Err(SQLError::Unsupported(_))
    ));
    let Statement::Vacuum(vacuum) = first("VACUUM (ANALYZE, PARALLEL 2) ONLY app.docs (title)")
    else {
        panic!("not VACUUM");
    };
    assert_eq!(
        vacuum.options,
        vec![
            VacuumOption {
                name: "analyze".into(),
                value: None,
            },
            VacuumOption {
                name: "parallel".into(),
                value: Some(VacuumOptionValue::Integer(2)),
            },
        ]
    );
    assert_eq!(
        vacuum.targets,
        vec![VacuumTarget {
            catalog: None,
            table: "app.docs".into(),
            include_descendants: false,
            columns: vec!["title".into()],
        }]
    );
}

#[test]
fn malformed_type_cast_never_degrades_to_the_uncast_expression() {
    let cast = Node {
        node: Some(NodeEnum::TypeCast(Box::new(pg_query::protobuf::TypeCast {
            arg: Some(Box::new(null_literal_node())),
            type_name: None,
            ..Default::default()
        }))),
    };

    let error = compile_expr(&cast).unwrap_err();
    assert!(error.to_string().contains("without a target type"));
}

#[test]
fn malformed_operator_name_is_not_silently_discarded() {
    let expression = Node {
        node: Some(NodeEnum::AExpr(Box::new(pg_query::protobuf::AExpr {
            kind: pg_query::protobuf::AExprKind::AexprOp as i32,
            name: vec![Node::default()],
            lexpr: Some(Box::new(null_literal_node())),
            rexpr: Some(Box::new(null_literal_node())),
            ..Default::default()
        }))),
    };

    let error = compile_expr(&expression).unwrap_err();
    assert!(error.to_string().contains("missing string node"));
}

#[test]
fn prefix_minus_preserves_the_cast_operand() {
    let Statement::Select(select) = first("SELECT -1::smallint") else {
        panic!("expected SELECT");
    };
    let [projection] = select.projections.as_slice() else {
        panic!("expected one projection");
    };
    assert!(matches!(
        &projection.expr,
        Expr::UnaryMinus(inner)
            if matches!(inner.as_ref(), Expr::Cast { ty, .. } if ty == "pg_catalog.\"int2\"")
    ));
}
