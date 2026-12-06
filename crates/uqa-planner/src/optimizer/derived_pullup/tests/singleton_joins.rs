//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{
    context, AnalyzedSource, ColumnType, MutableQueryPlan, ProductionControl, QueryPlan,
    RelationalPlan, RowSchema, ScalarExpr, SourcePlan, UnifiedPlan,
};
use uqa_core::memory::MemoryBudget;
use uqa_core::CancellationToken;
use uqa_sql::ColumnIdentity;

fn query(sql: &str, control: &ProductionControl<'_>) -> QueryPlan {
    let UnifiedPlan::Query(mut query) =
        UnifiedPlan::lower(uqa_sql::compile(sql).unwrap().remove(0))
    else {
        panic!("expected SELECT")
    };
    let schema = |qualifier: &str, column: &str| {
        RowSchema::with_qualified_types(
            qualifier,
            vec![column.into()],
            vec![Some(ColumnType::Integer)],
        )
    };
    let left = schema("s", "k");
    let right = schema("v", "x");
    query.analyzed_source = Some(
        std::sync::Arc::new(AnalyzedSource {
            schema: RowSchema::join(&left, &right, []),
            children: Some(Box::new((
                AnalyzedSource {
                    schema: left,
                    children: None,
                },
                AnalyzedSource {
                    schema: right,
                    children: None,
                },
            ))),
        })
        .into(),
    );
    query.analyzed_output = Some(RowSchema::with_types(
        vec!["result".into()],
        vec![Some(ColumnType::Integer)],
    ));
    super::super::singleton_joins::rewrite(
        MutableQueryPlan::uncontrolled(*query),
        &context(),
        control,
    )
    .unwrap()
    .finish(&ProductionControl::uncontrolled())
    .unwrap()
    .into_uncontrolled()
    .unwrap()
}

#[test]
fn lateral_singleton_retains_dependency_on_the_selected_outer_field() {
    let budget = MemoryBudget::new(1 << 20);
    let token = CancellationToken::default();
    let control = ProductionControl::new(&budget, &token, &token);
    for (sql, used) in [
        (
            "SELECT 42 AS result FROM sample s CROSS JOIN LATERAL (SELECT s.k AS x) v",
            false,
        ),
        (
            "SELECT v.x AS result FROM sample s CROSS JOIN LATERAL (SELECT s.k AS x) v",
            true,
        ),
    ] {
        let query = query(sql, &control);
        let RelationalPlan::QueryBlock(block) = &query.root else {
            panic!("query block")
        };
        assert!(matches!(block.from, Some(SourcePlan::Table { .. })));
        assert!(block
            .privilege_columns
            .contains(&ColumnIdentity::qualified("s", "k")));
        assert_eq!(block.projections[0].alias.as_deref(), Some("result"));
        assert_eq!(
            matches!(&block.projections[0].expr, ScalarExpr::QualifiedColumn { qualifier, column } if qualifier=="s" && column=="k"),
            used
        );
        drop(query);
        assert_eq!(budget.used(), 0);
    }
}

#[test]
fn join_elimination_preserves_cardinality_filters_and_outer_null_extension() {
    for (sql, eliminated, filter) in [
        (
            "SELECT s.k FROM sample s JOIN (VALUES (1)) v(x) ON v.x=s.k",
            true,
            true,
        ),
        (
            "SELECT s.k FROM sample s CROSS JOIN (VALUES (1),(2)) v(x)",
            false,
            false,
        ),
        (
            "SELECT s.k FROM sample s CROSS JOIN (SELECT 1 WHERE false) v(x)",
            false,
            false,
        ),
        (
            "SELECT s.k FROM sample s CROSS JOIN (SELECT 1 OFFSET 0) v(x)",
            false,
            false,
        ),
        (
            "SELECT s.k FROM sample s LEFT JOIN (VALUES (1)) v(x) ON false",
            true,
            false,
        ),
        (
            "SELECT v.x FROM sample s LEFT JOIN (VALUES (1)) v(x) ON false",
            false,
            false,
        ),
    ] {
        let query = query(sql, &ProductionControl::uncontrolled());
        let RelationalPlan::QueryBlock(block) = &query.root else {
            panic!("query block")
        };
        assert_eq!(
            matches!(block.from, Some(SourcePlan::Table { .. })),
            eliminated,
            "{sql}"
        );
        assert_eq!(block.r#where.is_some(), filter, "{sql}");
    }
}
