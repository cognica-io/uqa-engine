//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use std::collections::BTreeSet;
use uqa_sql::{
    ast::{FunctionBinding, FunctionVolatility},
    plan::{AnalyzedSource, QueryPlan, UnifiedPlan},
    ColumnType,
};

mod singleton_joins;

struct Catalog;
impl uqa_sql::FunctionTypeResolver for Catalog {
    fn resolve_function_type(
        &self,
        _: &str,
        _: Option<&FunctionBinding>,
        _: &[Option<String>],
        _: &[Option<ColumnType>],
        _: bool,
    ) -> Result<Option<ColumnType>, SQLError> {
        Ok(None)
    }
}
impl uqa_sql::routines::RoutineResolution for Catalog {}
impl uqa_sql::semantics::volatility::VolatilityCatalog for Catalog {
    fn host_function_volatility(&self, _: &str) -> Option<FunctionVolatility> {
        None
    }
    fn routine_volatilities(
        &self,
        _: &str,
        _: Option<&FunctionBinding>,
    ) -> Option<Vec<FunctionVolatility>> {
        None
    }
    fn view_query(&self, _: &str) -> Result<Option<QueryPlan>, SQLError> {
        Ok(None)
    }
}

fn analyzed(body: &str, predicate: &str) -> QueryPlan {
    let UnifiedPlan::Query(mut query) = UnifiedPlan::lower(
        uqa_sql::compile(&format!("SELECT * FROM ({body}) s WHERE {predicate}"))
            .unwrap()
            .remove(0),
    ) else {
        panic!("query")
    };
    let RelationalPlan::QueryBlock(block) = &mut query.root else {
        panic!("block")
    };
    let Some(SourcePlan::Subquery { body, .. }) = &mut block.from else {
        panic!("derived")
    };
    let RelationalPlan::QueryBlock(inner) = &body.root else {
        panic!("inner block")
    };
    let columns = uqa_sql::semantics::projection_columns(&inner.projections);
    let types = vec![Some(ColumnType::Integer); columns.len()];
    body.analyzed_output = Some(RowSchema::with_types(columns.clone(), types.clone()));
    body.analyzed_source = Some(
        std::sync::Arc::new(AnalyzedSource {
            schema: RowSchema::with_qualified_types(
                "v",
                vec!["x".into()],
                vec![Some(ColumnType::Integer)],
            ),
            children: None,
        })
        .into(),
    );
    query.analyzed_output = Some(RowSchema::with_types(columns.clone(), types.clone()));
    query.analyzed_source = Some(
        std::sync::Arc::new(AnalyzedSource {
            schema: RowSchema::with_qualified_types("s", columns, types),
            children: None,
        })
        .into(),
    );
    *query
}

fn context() -> Context<'static> {
    Context {
        routines: &Catalog,
        volatility: &Catalog,
        relations_bound: false,
    }
}

fn lift(query: QueryPlan) -> QueryPlan {
    let control = ProductionControl::uncontrolled();
    query_block(MutableQueryPlan::uncontrolled(query), &context(), &control)
        .unwrap()
        .finish(&control)
        .unwrap()
        .into_uncontrolled()
        .unwrap()
}

fn push_predicate(query: QueryPlan) -> QueryPlan {
    let control = ProductionControl::uncontrolled();
    predicates::push(MutableQueryPlan::uncontrolled(query), &context(), &control)
        .unwrap()
        .finish(&control)
        .unwrap()
        .into_uncontrolled()
        .unwrap()
}

fn qualify(sql: &str, schema: &RowSchema) -> (MutableQueryPlan, bool) {
    let UnifiedPlan::Query(query) = UnifiedPlan::lower(uqa_sql::compile(sql).unwrap().remove(0))
    else {
        panic!("query")
    };
    transforms::qualify(
        MutableQueryPlan::uncontrolled(*query),
        schema,
        &ProductionControl::uncontrolled(),
    )
    .unwrap()
}

#[test]
fn relation_authority_boundaries_retain_their_query_and_qualification() {
    for predicate in ["k>0", "nextval('effect')>k"] {
        let mut query = analyzed(
            "SELECT x AS k,10/x AS z FROM (VALUES(0),(2))v(x)",
            predicate,
        );
        let RelationalPlan::QueryBlock(root) = &mut query.root else {
            panic!("root")
        };
        let Some(SourcePlan::Subquery { body, .. }) = &mut root.from else {
            panic!("source")
        };
        body.relation_privilege_subject = Some("input_reader".into());
        let before = serde_json::to_value(&query).unwrap();
        query = lift(query);
        query = push_predicate(query);
        assert_eq!(serde_json::to_value(&query).unwrap(), before);
    }
}

#[test]
fn volatile_and_subquery_qualifications_precede_pure_outputs() {
    for predicate in ["nextval('effect')%2=0", "k=(SELECT 2)"] {
        let mut query = analyzed(
            "SELECT x AS k,10/x AS z FROM (VALUES(0),(2)) v(x)",
            predicate,
        );
        let descriptor = query.analyzed_output.clone().unwrap();
        query = lift(query);
        let RelationalPlan::QueryBlock(block) = &query.root else {
            panic!("block")
        };
        let Some(SourcePlan::Subquery {
            captured_output: Some(relation),
            ..
        }) = &block.from
        else {
            panic!("captured source")
        };
        assert_eq!(
            block.projections[0].expr,
            ScalarExpr::InternalColumn(relation.column(0))
        );
        assert_eq!(block.projections[1].alias.as_deref(), Some("z"));
        assert_eq!(
            block.subqueries.len(),
            usize::from(predicate.contains("SELECT"))
        );
        assert!(query
            .analyzed_output
            .as_ref()
            .unwrap()
            .has_same_physical_layout(&descriptor));
    }
}

#[test]
fn observable_producer_boundaries_keep_their_query_level() {
    for body in [
        "SELECT x AS k,10/x AS z FROM (VALUES(0),(2)) v(x) OFFSET 0",
        "SELECT x AS k,10/x AS z FROM (VALUES(0),(2)) v(x) LIMIT 1",
        "SELECT DISTINCT x AS k,10/x AS z FROM (VALUES(0),(2)) v(x)",
        "SELECT x AS k,nextval('effect') AS z FROM (VALUES(0),(2)) v(x)",
        "SELECT x AS k,unnest(ARRAY[1,2]) AS z FROM (VALUES(0),(2)) v(x)",
        "SELECT x AS k,row_number() OVER () AS z FROM (VALUES(0),(2)) v(x)",
    ] {
        let mut query = analyzed(body, "k=(SELECT 2)");
        query = lift(query);
        let RelationalPlan::QueryBlock(block) = query.root else {
            panic!("block")
        };
        assert!(
            matches!(block.from, Some(SourcePlan::Subquery { .. })),
            "{body}"
        );
    }
}

#[test]
fn independent_inputs_keep_distinct_structural_identities() {
    let capture = || {
        let query = lift(analyzed(
            "SELECT x AS k,10/x AS z FROM (VALUES(0),(2)) v(x)",
            "k=(SELECT 2)",
        ));
        let RelationalPlan::QueryBlock(block) = query.root else {
            panic!("block")
        };
        let Some(SourcePlan::Subquery {
            captured_output: Some(relation),
            ..
        }) = block.from
        else {
            panic!("captured source")
        };
        assert_eq!(block.projections[0].alias.as_deref(), Some("k"));
        assert_eq!(
            block.projections[0].expr,
            ScalarExpr::InternalColumn(relation.column(0))
        );
        relation
    };
    assert_ne!(capture(), capture());
}

#[test]
fn quoted_column_identity_and_whole_row_references_remain_distinct() {
    let schema = RowSchema::with_qualified_types(
        "s",
        vec!["k".into(), "K".into()],
        vec![Some(ColumnType::Integer); 2],
    );
    let (qualified, complete) = qualify(r#"SELECT "K" FROM s"#, &schema);
    assert!(complete);
    let RelationalPlan::QueryBlock(block) = &qualified.root else {
        panic!("block")
    };
    assert!(
        matches!(&block.projections[0].expr, ScalarExpr::QualifiedColumn { qualifier, column } if qualifier == "s" && column.as_str() == "K")
    );
    assert!(!qualify("SELECT s FROM s", &schema).1);
}

#[test]
fn stored_relation_lookup_modes_keep_their_definition_boundary() {
    let mut query = analyzed(
        "SELECT x AS k,10/x AS z FROM (VALUES(0),(2)) v(x)",
        "k=(SELECT 2)",
    );
    let RelationalPlan::QueryBlock(block) = &mut query.root else {
        panic!("block")
    };
    let Some(SourcePlan::Subquery { body, .. }) = &mut block.from else {
        panic!("derived")
    };
    body.relations_bound = true;
    query = lift(query);
    let RelationalPlan::QueryBlock(block) = query.root else {
        panic!("block")
    };
    assert!(matches!(block.from, Some(SourcePlan::Subquery { .. })));
}

#[test]
fn ordinary_sources_require_no_pullup_workspace() {
    let query = analyzed(
        "SELECT x AS k,10/x AS z FROM (VALUES(0),(2)) v(x) WHERE x>0",
        "k=2",
    );
    let RelationalPlan::QueryBlock(block) = query.root else {
        panic!("block")
    };
    let Some(SourcePlan::Subquery { body, .. }) = block.from else {
        panic!("derived")
    };
    let mut input = Some(*body);
    let allocations = allocation_counter::measure(|| {
        for _ in 0..4 {
            input = Some(lift(input.take().unwrap()));
        }
    });
    assert_eq!(allocations.count_total, 0);
    assert_eq!(allocations.bytes_total, 0);
}

#[test]
fn input_capture_reads_only_demanded_values_and_keeps_producer_filter() {
    let mut query = analyzed(
        "SELECT x AS k,10/x AS z FROM (VALUES(0,99),(2,99)) v(x,unused) WHERE x IS NOT NULL",
        "k=(SELECT 2)",
    );
    let RelationalPlan::QueryBlock(block) = &mut query.root else {
        panic!("block")
    };
    let Some(SourcePlan::Subquery { body, .. }) = &mut block.from else {
        panic!("derived")
    };
    body.analyzed_source = Some(
        std::sync::Arc::new(AnalyzedSource {
            schema: RowSchema::with_qualified_types(
                "v",
                vec!["x".into(), "unused".into()],
                vec![Some(ColumnType::Integer); 2],
            ),
            children: None,
        })
        .into(),
    );
    query = lift(query);
    let RelationalPlan::QueryBlock(block) = &query.root else {
        panic!("block")
    };
    let Some(SourcePlan::Subquery {
        body,
        captured_output: Some(_),
        ..
    }) = &block.from
    else {
        panic!("capture")
    };
    let RelationalPlan::QueryBlock(input) = &body.root else {
        panic!("input")
    };
    assert_eq!(input.projections.len(), 1);
    assert_eq!(
        input.projections[0].expr,
        ScalarExpr::qualified_column("v", "x")
    );
    assert!(input.r#where.is_some());
    assert_eq!(body.analyzed_output.as_ref().unwrap().columns(), ["x"]);
}

#[test]
fn captured_source_keeps_pure_predicates_at_its_scan_without_duplicate_evaluation() {
    let mut query = analyzed("SELECT x AS k,10/x AS z FROM (VALUES(0),(2)) v(x)", "k>0");
    query = lift(query);
    let RelationalPlan::QueryBlock(block) = &query.root else {
        panic!("block")
    };
    assert!(block.r#where.is_none());
    let Some(SourcePlan::Subquery {
        body,
        captured_output: Some(_),
        ..
    }) = &block.from
    else {
        panic!("capture")
    };
    let RelationalPlan::QueryBlock(input) = &body.root else {
        panic!("input")
    };
    assert!(input.r#where.is_some());
    let mut columns = Vec::new();
    input.r#where.as_ref().unwrap().visit(&mut |node| {
        if let ScalarExpr::QualifiedColumn { qualifier, column } = node {
            columns.push((qualifier.clone(), column.to_string()));
        }
        assert!(!matches!(node, ScalarExpr::InternalColumn(_)));
    });
    assert_eq!(columns, [("v".to_owned(), "x".to_owned())]);
}

#[test]
fn stored_query_definitions_never_retain_transient_input_captures() {
    for sql in [
        "CREATE VIEW retained_capture AS SELECT 1",
        "CREATE MATERIALIZED VIEW retained_capture AS SELECT 1",
        "PREPARE retained_capture AS SELECT 1",
    ] {
        let mut plan = UnifiedPlan::lower(uqa_sql::compile(sql).unwrap().remove(0));
        plan.visit_query_roots_mut(&mut |query| {
            *query = analyzed(
                "SELECT x AS k,10/x AS z FROM (VALUES(0),(2)) v(x)",
                "k=(SELECT 2)",
            );
        });
        let before = serde_json::to_value(&plan).unwrap();
        let control = ProductionControl::uncontrolled();
        let plan = rewrite_plan(
            MutableExecutablePlan::uncontrolled(plan),
            &context(),
            &control,
            &control,
        )
        .unwrap()
        .finish(&control)
        .unwrap()
        .into_parts()
        .0;
        assert_eq!(serde_json::to_value(&plan).unwrap(), before, "{sql}");
    }
}

#[test]
fn field_qualification_and_ordering_keep_selected_input_identity() {
    for predicate in [
        "(s).k>0",
        "k=(SELECT 2) ORDER BY k",
        "k=(SELECT 2) ORDER BY 1",
        "k=(SELECT 2) ORDER BY s.k+1",
    ] {
        let mut query = analyzed(
            "SELECT x AS k,10/x AS z FROM (VALUES(0),(2)) v(x)",
            predicate,
        );
        query = lift(query);
        let RelationalPlan::QueryBlock(block) = &query.root else {
            panic!("query block")
        };
        assert!(
            matches!(
                block.from,
                Some(SourcePlan::Subquery {
                    captured_output: Some(_),
                    ..
                })
            ),
            "{predicate}"
        );
        if predicate.ends_with("ORDER BY k") {
            assert!(
                matches!(&block.order_by[0].expr, ScalarExpr::Column(name) if name.as_str()=="k")
            );
        }
        if predicate.ends_with("ORDER BY 1") {
            assert!(matches!(
                &block.order_by[0].expr,
                ScalarExpr::Literal(uqa_core::Value::Int(1)) | ScalarExpr::Position(0)
            ));
        }
    }
}

#[test]
fn ordering_output_alias_wins_over_input_but_compound_expression_uses_input() {
    let schema =
        RowSchema::with_qualified_types("s", vec!["k".into()], vec![Some(ColumnType::Integer)]);
    for (sql, input_reference) in [
        ("SELECT -k AS k FROM s ORDER BY k", false),
        ("SELECT -k AS k FROM s ORDER BY k+1", true),
    ] {
        let (query, complete) = qualify(sql, &schema);
        assert!(complete);
        let RelationalPlan::QueryBlock(block) = &query.root else {
            panic!("block")
        };
        let mut qualified = false;
        block.order_by[0]
            .expr
            .visit(&mut |node| qualified |= matches!(node, ScalarExpr::QualifiedColumn { .. }));
        assert_eq!(qualified, input_reference, "{sql}");
    }
}

#[test]
fn independent_scalar_predicate_moves_once_below_distinct_outputs() {
    let mut query = analyzed(
        "SELECT DISTINCT x AS k,10/x AS z FROM (VALUES(0),(2))v(x)",
        "k=(SELECT 2)",
    );
    query = push_predicate(query);
    let RelationalPlan::QueryBlock(block) = &query.root else {
        panic!("block")
    };
    assert!(block.r#where.is_none());
    assert!(block.subqueries.is_empty());
    let Some(SourcePlan::Subquery { body, .. }) = &block.from else {
        panic!("producer")
    };
    let RelationalPlan::QueryBlock(inner) = &body.root else {
        panic!("producer block")
    };
    assert!(inner.distinct);
    assert_eq!(inner.subqueries.len(), 1);
    let mut ids = BTreeSet::new();
    uqa_sql::semantics::collect_subquery_ids(inner.r#where.as_ref().unwrap(), &mut ids);
    assert_eq!(ids, BTreeSet::from([0]));
}

#[test]
fn correlated_shared_and_sliced_scalar_predicates_keep_their_arenas() {
    for (body, predicate, shared) in [
        (
            "SELECT DISTINCT x AS k,10/x AS z FROM (VALUES(0),(2))v(x)",
            "k=(SELECT s.k)",
            false,
        ),
        (
            "SELECT DISTINCT x AS k,10/x AS z FROM (VALUES(0),(2))v(x) OFFSET 0",
            "k=(SELECT 2)",
            false,
        ),
        (
            "SELECT DISTINCT x AS k,10/x AS z FROM (VALUES(0),(2))v(x)",
            "k=(SELECT 2)",
            true,
        ),
    ] {
        let mut query = analyzed(body, predicate);
        if shared {
            let RelationalPlan::QueryBlock(block) = &mut query.root else {
                panic!("block")
            };
            block.projections[0].expr = ScalarExpr::ScalarSubquery(0);
        }
        let before = serde_json::to_value(&query).unwrap();
        query = push_predicate(query);
        assert_eq!(
            serde_json::to_value(&query).unwrap(),
            before,
            "{body}: {predicate}"
        );
    }
}

#[test]
fn source_free_exists_preserves_three_valued_qualification() {
    for (predicate, expected) in [
        (
            "EXISTS(SELECT 1 WHERE k>0)",
            uqa_sql::ast::BooleanTest::IsTrue,
        ),
        (
            "EXISTS(SELECT 1 WHERE NULLIF(k,0)>0)",
            uqa_sql::ast::BooleanTest::IsTrue,
        ),
    ] {
        let mut query = analyzed(
            "SELECT DISTINCT x AS k,10/x AS z FROM (VALUES(0),(2))v(x)",
            predicate,
        );
        query = push_predicate(query);
        let RelationalPlan::QueryBlock(block) = &query.root else {
            panic!("block")
        };
        assert!(block.r#where.is_none());
        let Some(SourcePlan::Subquery { body, .. }) = &block.from else {
            panic!("producer")
        };
        let RelationalPlan::QueryBlock(inner) = &body.root else {
            panic!("producer block")
        };
        let Some(ScalarExpr::Func {
            binding: Some(binding),
            ..
        }) = &inner.r#where
        else {
            panic!("Boolean qualification")
        };
        assert_eq!(
            binding.dispatch,
            Some(uqa_sql::ast::FunctionDispatch::BooleanTest(expected))
        );
    }
}

#[test]
fn exists_with_cardinality_or_effect_boundaries_is_not_inlined() {
    for predicate in [
        "NOT EXISTS(SELECT 1 WHERE k>0)",
        "EXISTS(SELECT count(*) WHERE k>0)",
        "EXISTS(SELECT unnest(ARRAY[]::int[]) WHERE k>0)",
        "EXISTS(SELECT 1 WHERE k>0 OFFSET 0)",
        "EXISTS(SELECT 1 WHERE k>nextval('effect'))",
    ] {
        let mut query = analyzed(
            "SELECT DISTINCT x AS k,10/x AS z FROM (VALUES(0),(2))v(x)",
            predicate,
        );
        let before = serde_json::to_value(&query).unwrap();
        query = push_predicate(query);
        assert_eq!(serde_json::to_value(&query).unwrap(), before, "{predicate}");
    }
}

#[test]
fn scalar_output_without_a_query_qualification_allocates_no_transfer_workspace() {
    let mut query = analyzed(
        "SELECT DISTINCT x AS k,10/x AS z FROM (VALUES(0),(2))v(x)",
        "k>0",
    );
    let UnifiedPlan::Query(extra) =
        UnifiedPlan::lower(uqa_sql::compile("SELECT (SELECT 1)").unwrap().remove(0))
    else {
        panic!("query")
    };
    let RelationalPlan::QueryBlock(extra) = extra.root else {
        panic!("block")
    };
    let RelationalPlan::QueryBlock(block) = &mut query.root else {
        panic!("block")
    };
    block.subqueries = extra.subqueries;
    block.projections[0].expr = ScalarExpr::ScalarSubquery(0);
    let mut output = None;
    let allocation = allocation_counter::measure(|| {
        output = Some(push_predicate(query));
    });
    assert_eq!(allocation.bytes_total, 0, "{allocation:?}");
}

#[test]
fn ineligible_derived_source_keeps_its_existing_query_without_scratch() {
    assert_no_derived_workspace(analyzed(
        "SELECT DISTINCT x AS k FROM (VALUES(1)) v(x)",
        "k = 1",
    ));
}

#[test]
fn source_free_and_open_producers_keep_the_parent_without_scratch() {
    assert_no_derived_workspace(analyzed("SELECT 1 AS k", "k = 1"));
    let mut input = analyzed("SELECT x AS k FROM (VALUES(1)) v(x)", "k = 1");
    let RelationalPlan::QueryBlock(parent) = &mut input.root else {
        panic!("parent query block");
    };
    let Some(SourcePlan::Subquery { body, .. }) = &mut parent.from else {
        panic!("derived source");
    };
    let analyzed = body.analyzed_source.as_deref().unwrap();
    body.analyzed_source = Some(
        std::sync::Arc::new(AnalyzedSource {
            schema: RowSchema::with_open_columns(&analyzed.schema, Some("v")),
            children: None,
        })
        .into(),
    );
    assert_no_derived_workspace(input);
}

#[test]
fn producer_cardinality_boundaries_keep_subquery_predicates_without_scratch() {
    for clause in ["LIMIT 1", "OFFSET 0", "GROUP BY GROUPING SETS ((x), ())"] {
        assert_no_derived_workspace(analyzed(
            &format!("SELECT x AS k FROM (VALUES(1)) v(x) {clause}"),
            "k = (SELECT 2)",
        ));
    }
}

fn assert_no_derived_workspace(mut input: QueryPlan) {
    use uqa_core::{
        memory::{MemoryBudget, ProductionControl},
        CancellationToken,
    };

    let RelationalPlan::QueryBlock(parent) = &mut input.root else {
        panic!("parent query block");
    };
    let Some(SourcePlan::Subquery { body, .. }) = &mut parent.from else {
        panic!("derived source");
    };
    let RelationalPlan::QueryBlock(child) = &mut body.root else {
        panic!("child query block");
    };
    child.projections[0].expr = ScalarExpr::Literal(uqa_core::Value::Str("v".repeat(4 << 20)));
    let budget = MemoryBudget::new(16 << 20);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let input = input.copy_for_rewrite(&control).unwrap();
    let retained = budget.used();
    let sibling = budget.reserve(budget.available()).unwrap();
    let mut output = None;
    let allocation = allocation_counter::measure(|| {
        let input = query_block(input, &context(), &control).unwrap();
        output = Some(predicates::push(input, &context(), &control).unwrap());
    });
    assert_eq!(allocation.count_total, 0);
    assert_eq!(budget.used(), retained + sibling.bytes());
    let output = output.unwrap();
    let RelationalPlan::QueryBlock(parent) = &output.root else {
        panic!("parent query block");
    };
    assert!(matches!(
        &parent.from,
        Some(SourcePlan::Subquery {
            captured_output: None,
            ..
        })
    ));
    drop((output, sibling));
    assert_eq!(budget.used(), 0);
}

#[test]
fn projection_lifting_requires_a_reversible_qualified_name_for_a_position() {
    let schema = RowSchema::with_qualified_types(
        "s",
        vec!["x".into(), "x".into(), "y".into()],
        vec![Some(ColumnType::Integer); 3],
    );
    for (index, reversible) in [false, false, true].into_iter().enumerate() {
        let mut query = analyzed("SELECT x, x, x AS y FROM v", "true");
        let RelationalPlan::QueryBlock(block) = &mut query.root else {
            panic!("query block")
        };
        block.projections[0].expr = ScalarExpr::Position(index);
        let (query, complete) = transforms::qualify(
            MutableQueryPlan::uncontrolled(query),
            &schema,
            &ProductionControl::uncontrolled(),
        )
        .unwrap();
        assert_eq!(complete, reversible);
        if complete {
            let RelationalPlan::QueryBlock(block) = &query.root else {
                panic!("query block")
            };
            assert!(
                matches!(&block.projections[0].expr,ScalarExpr::QualifiedColumn{qualifier,column} if qualifier=="s" && column.as_str()=="y")
            );
        }
    }
}
