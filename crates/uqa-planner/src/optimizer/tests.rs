//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use std::collections::BTreeSet;

use uqa_sql::compile;

use super::*;

mod aggregate_identity;
mod plan_ownership;
mod retained_rows;

#[test]
fn cte_initialization_charges_reachability_and_checks_unread_recursive_cycles() {
    use uqa_core::{
        memory::{MemoryBudget, ProductionControl},
        CancellationToken,
    };

    let mut differences = Vec::new();
    for root in ["SELECT 1 AS n", "DELETE FROM target"] {
        for (definitions, limit, expected) in [
            ("unused AS (VALUES (1 / 0))", 0, Some("53200")),
            ("unused AS (VALUES (1 / 0))", 64 * 1024, None),
            (
                "RECURSIVE a AS (SELECT * FROM b), b AS (SELECT * FROM a)",
                64 * 1024,
                Some("0A000"),
            ),
        ] {
            let sql = format!("WITH {definitions} {root}");
            let plan = UnifiedPlan::lower(compile(&sql).unwrap().remove(0));
            let token = CancellationToken::new();
            let memory = MemoryBudget::new(limit);
            let mut config =
                OptimizerConfig::new(uqa_execution::scalar::eval_constant_scalar_with_control);
            config.production = ProductionControl::new(&memory, &token, &token);
            let result = owned::Context::caller(&config, &api::NoRegisteredAggregates)
                .plan(uqa_sql::plan::MutableExecutablePlan::uncontrolled(plan));
            if result.as_ref().err().and_then(uqa_sql::SQLError::sqlstate) != expected {
                differences.push(format!(
                    "{sql} with {limit} bytes: {result:?}, expected {expected:?}"
                ));
            }
            drop(result);
            assert_eq!(memory.used(), 0);
        }
    }
    assert!(differences.is_empty(), "{}", differences.join("\n"));
}

#[test]
fn unused_command_ctes_are_not_constant_evaluated() {
    for sql in [
        "WITH unused AS (VALUES(1/0)) INSERT INTO target VALUES(7)",
        "WITH unused AS (VALUES(1/0)) UPDATE target SET n=7",
        "WITH unused AS (VALUES(1/0)) DELETE FROM target",
        "WITH unused AS (VALUES(1/0)) MERGE INTO target USING (VALUES(7)) source(n) ON true WHEN MATCHED THEN DELETE",
    ] {
        optimized(sql);
    }
    for sql in [
        "WITH used AS (VALUES(1/0)) INSERT INTO target SELECT * FROM used",
        "WITH used AS (VALUES(1/0)),effect AS (INSERT INTO target SELECT * FROM used) DELETE FROM target",
    ] {
        let result = optimize(UnifiedPlan::lower(compile(sql).unwrap().remove(0)), &OptimizerConfig::new(uqa_execution::scalar::eval_constant_scalar_with_control));
        assert!(matches!(&result, Err(OptimizerError::Expression(error)) if error.sqlstate() == Some("22012")), "{sql}: {result:?}");
    }
}

fn optimized(sql: &str) -> UnifiedPlan {
    let mut statements = compile(sql).expect("SQL compiles");
    optimize(
        UnifiedPlan::lower(statements.remove(0)),
        &OptimizerConfig::new(uqa_execution::scalar::eval_constant_scalar_with_control),
    )
    .map(uncontrolled)
    .expect("optimizer succeeds")
}

fn optimized_with_rows(sql: &str, rows: &[(&str, u64)]) -> UnifiedPlan {
    let mut statements = compile(sql).expect("SQL compiles");
    optimize_plan_with_rows(UnifiedPlan::lower(statements.remove(0)), rows)
}

fn optimize_plan_with_rows(plan: UnifiedPlan, rows: &[(&str, u64)]) -> UnifiedPlan {
    let rows = rows.iter().copied().collect::<BTreeMap<_, _>>();
    optimize_with_statistics(
        plan,
        &OptimizerConfig::new(uqa_execution::scalar::eval_constant_scalar_with_control),
        &|table: &str| {
            rows.get(table).copied().map(|row_count| {
                let column = || crate::ColumnStats {
                    distinct_count: row_count,
                    row_count,
                    ..crate::ColumnStats::default()
                };
                crate::RelationStats::new(row_count)
                    .with_column("id", column())
                    .with_column("a_id", column())
                    .with_column("b_id", column())
            })
        },
    )
    .map(uncontrolled)
    .expect("optimizer succeeds")
}

fn query_block(plan: &UnifiedPlan) -> &QueryBlockPlan {
    let UnifiedPlan::Query(query) = plan else {
        panic!("query plan expected");
    };
    let RelationalPlan::QueryBlock(block) = &query.root else {
        panic!("query block expected");
    };
    block
}

#[test]
fn computed_integer_order_keys_keep_values_instead_of_output_positions() {
    let output = vec![("v".into(), ScalarExpr::Column("v".into()))];
    for (sql, expected) in [
        ("SELECT v FROM t ORDER BY 0 + 0, v", 0),
        ("SELECT v FROM t ORDER BY 1 + 1, v", 2),
        ("SELECT v FROM t ORDER BY -1 + 0, v", -1),
        (
            "SELECT v FROM t ORDER BY CASE WHEN true THEN 0 ELSE 1 END, v",
            0,
        ),
        ("SELECT v FROM t ORDER BY coalesce(NULL::integer, 0), v", 0),
        ("SELECT v FROM (VALUES (0)) AS input(v) ORDER BY v", 0),
    ] {
        let mut config =
            OptimizerConfig::new(uqa_execution::scalar::eval_constant_scalar_with_control);
        config.coerced_conditionals = true;
        let plan = optimize(UnifiedPlan::lower(compile(sql).unwrap().remove(0)), &config).unwrap();
        let key = uqa_execution::query::ordering::resolve_order_expression(
            &query_block(&plan).order_by[0].expr,
            &output,
        )
        .unwrap();
        assert_eq!(
            uqa_execution::scalar::eval_constant_scalar(&key).unwrap(),
            Value::Int(expected),
        );
    }
    let ordinal = optimized("SELECT v FROM t ORDER BY 1");
    assert_eq!(
        uqa_execution::query::ordering::resolve_order_expression(
            &query_block(&ordinal).order_by[0].expr,
            &output,
        )
        .unwrap(),
        ScalarExpr::Column("v".into()),
    );
}

fn source_aliases(source: &SourcePlan) -> BTreeSet<String> {
    match source {
        SourcePlan::Table { name, alias, .. } => {
            BTreeSet::from([alias.clone().unwrap_or_else(|| name.clone())])
        }
        SourcePlan::Join { left, right, .. } => {
            let mut aliases = source_aliases(left);
            aliases.extend(source_aliases(right));
            aliases
        }
        SourcePlan::RetainedRows(_)
        | SourcePlan::Values { .. }
        | SourcePlan::Function { .. }
        | SourcePlan::FunctionGroup { .. }
        | SourcePlan::Subquery { .. } => BTreeSet::new(),
    }
}

fn conjunct_count(expression: &ScalarExpr) -> usize {
    match expression {
        ScalarExpr::And(items) => items.iter().map(conjunct_count).sum(),
        _ => 1,
    }
}

fn source_predicate_count(source: &SourcePlan) -> usize {
    match source {
        SourcePlan::Join {
            left, right, on, ..
        } => {
            source_predicate_count(left)
                + source_predicate_count(right)
                + on.as_ref().map_or(0, conjunct_count)
        }
        SourcePlan::RetainedRows(_)
        | SourcePlan::Table { .. }
        | SourcePlan::Values { .. }
        | SourcePlan::Function { .. }
        | SourcePlan::FunctionGroup { .. }
        | SourcePlan::Subquery { .. } => 0,
    }
}

fn source_hash_join_count(source: &SourcePlan) -> usize {
    match source {
        SourcePlan::Join {
            left,
            right,
            strategy,
            ..
        } => {
            usize::from(strategy.hash_build_left().is_some())
                + source_hash_join_count(left)
                + source_hash_join_count(right)
        }
        SourcePlan::RetainedRows(_)
        | SourcePlan::Table { .. }
        | SourcePlan::Values { .. }
        | SourcePlan::Function { .. }
        | SourcePlan::FunctionGroup { .. }
        | SourcePlan::Subquery { .. } => 0,
    }
}

#[test]
fn simplifies_boolean_expressions_after_lowering() {
    let UnifiedPlan::Query(query) = optimized("SELECT x FROM t WHERE true AND x = 1") else {
        panic!("query plan expected");
    };
    let RelationalPlan::QueryBlock(block) = &query.root else {
        panic!("query block expected");
    };
    assert!(matches!(
        block.r#where,
        Some(ScalarExpr::Binary {
            op: BinaryOp::Equal,
            ..
        })
    ));
}

#[test]
fn selects_operator_tree_access_and_pushes_relational_limit() {
    let UnifiedPlan::Query(query) = optimized(
        "SELECT id FROM docs WHERE text_match(body, 'rust') \
         ORDER BY _score DESC LIMIT 5",
    ) else {
        panic!("query plan expected");
    };
    let RelationalPlan::QueryBlock(block) = &query.root else {
        panic!("query block expected");
    };
    assert!(matches!(
        block.access,
        AccessPathPlan::OperatorTree {
            score_limit_pushdown: true
        }
    ));
}

#[test]
fn analyzed_membership_retains_posting_access() {
    for predicate in ["id IN (1, 2)", "id NOT IN (1, 2)", "id IN (1, NULL)"] {
        let mut plan = UnifiedPlan::lower(
            compile(&format!("SELECT id FROM docs WHERE {predicate}"))
                .unwrap()
                .remove(0),
        );
        let UnifiedPlan::Query(query) = &mut plan else {
            unreachable!()
        };
        let RelationalPlan::QueryBlock(block) = &mut query.root else {
            unreachable!()
        };
        block.r#where = Some(uqa_sql::bind_type_introspection(
            block.r#where.take().unwrap(),
            &uqa_sql::RowSchema::with_types(
                vec!["id".into()],
                vec![Some(uqa_sql::ColumnType::Integer)],
            ),
            &[],
        ));
        assert!(matches!(block.r#where, Some(ScalarExpr::Func { .. })));
        let plan = optimize(
            plan,
            &OptimizerConfig::new(uqa_execution::scalar::eval_constant_scalar_with_control),
        )
        .unwrap();
        assert!(
            matches!(
                query_block(&plan).access,
                AccessPathPlan::OperatorTree {
                    score_limit_pushdown: false
                }
            ),
            "{predicate}"
        );
    }
}

#[test]
fn parameter_expression_operands_select_access_without_plan_time_evaluation() {
    for predicate in [
        "id = $1 + 1",
        "$1 + 1 = id",
        "$1 - 1 < id",
        "id BETWEEN $1 - 1 AND $2 + 1",
        "id IN ($1 + 1, $2 - 1)",
        "id = CAST($1 + 1 AS bigint)",
        "id = CASE WHEN $1 THEN $2 + 1 ELSE $3 / $4 END",
    ] {
        let plan = optimized(&format!("SELECT id FROM docs WHERE {predicate}"));
        let block = query_block(&plan);
        assert!(
            matches!(
                block.access,
                AccessPathPlan::OperatorTree {
                    score_limit_pushdown: false
                }
            ),
            "{predicate}: {:?}",
            block.access
        );
        let mut has_parameter = false;
        block.r#where.as_ref().unwrap().visit(&mut |expression| {
            has_parameter |= matches!(expression, ScalarExpr::Param(_));
        });
        assert!(
            has_parameter,
            "{predicate}: parameter was folded into the plan"
        );
    }
}

#[test]
fn row_dependent_and_function_operands_keep_relational_access() {
    for predicate in [
        "id = other + $1",
        "id + 1 = $1",
        "id = random() + $1",
        "id = abs($1)",
        "id = (SELECT other FROM source_rows WHERE other = $1)",
        "_doc_id = $1 + 1",
        "_meta.doc_id = $1 + 1",
    ] {
        let plan = optimized(&format!("SELECT id FROM docs WHERE {predicate}"));
        assert!(
            matches!(query_block(&plan).access, AccessPathPlan::Row),
            "{predicate}: {:?}",
            query_block(&plan).access
        );
    }
}

#[test]
fn fetch_with_ties_keeps_the_complete_retrieval_score_boundary() {
    let plan = optimized(
        "SELECT id FROM docs WHERE text_match(body, 'rust') ORDER BY _score DESC FETCH FIRST 5 ROWS WITH TIES",
    );
    let block = query_block(&plan);
    assert!(block.with_ties);
    assert!(matches!(
        block.access,
        AccessPathPlan::OperatorTree {
            score_limit_pushdown: false
        }
    ));
}

#[test]
fn implicitly_fuses_mixed_text_and_vector_retrieval() {
    let plan = optimized(
        "SELECT id, _score FROM docs \
         WHERE text_match(body, 'rust') \
           AND knn_match(embedding, ARRAY[1.0, 0.0], 10) \
         ORDER BY _score DESC LIMIT 5",
    );
    let block = query_block(&plan);
    let Some(ScalarExpr::Func { name, args, .. }) = block.r#where.as_ref() else {
        panic!("implicit fusion function expected");
    };
    assert_eq!(name, "fuse_bayesian_evidence");
    assert_eq!(args.len(), 2);
    assert!(matches!(
        &args[0],
        ScalarExpr::Func { name, .. } if name == "bayesian_match"
    ));
    assert!(matches!(
        &args[1],
        ScalarExpr::Func { name, .. } if name == "knn_match"
    ));
    assert!(matches!(
        block.access,
        AccessPathPlan::OperatorTree {
            score_limit_pushdown: false
        }
    ));
}

#[test]
fn implicit_fusion_keeps_relational_conjuncts_as_filters() {
    let plan = optimized(
        "SELECT id FROM docs \
         WHERE text_match(body, 'rust') \
           AND kind = 'article' \
           AND knn_match(embedding, ARRAY[1.0, 0.0], 10)",
    );
    let block = query_block(&plan);
    let Some(ScalarExpr::And(parts)) = block.r#where.as_ref() else {
        panic!("fusion plus relational filter expected");
    };
    assert_eq!(parts.len(), 2);
    assert!(matches!(
        &parts[0],
        ScalarExpr::Func { name, .. } if name == "fuse_bayesian_evidence"
    ));
    assert!(matches!(&parts[1], ScalarExpr::Binary { .. }));
}

#[test]
fn implicit_fusion_flattens_parenthesized_conjunctions() {
    let plan = optimized(
        "SELECT id FROM docs \
         WHERE text_match(body, 'rust') \
           AND (knn_match(embedding, ARRAY[1.0, 0.0], 10) AND kind = 'article')",
    );
    let block = query_block(&plan);
    let Some(ScalarExpr::And(parts)) = block.r#where.as_ref() else {
        panic!("fusion plus flattened filter expected");
    };
    assert_eq!(parts.len(), 2);
    assert!(matches!(
        &parts[0],
        ScalarExpr::Func { name, .. } if name == "fuse_bayesian_evidence"
    ));
}

#[test]
fn explicit_fusion_is_not_wrapped_by_implicit_fusion() {
    let plan = optimized(
        "SELECT id FROM docs WHERE fuse_bayesian_evidence(\
             bayesian_match(body, 'rust'), \
             knn_match(embedding, ARRAY[1.0, 0.0], 10)\
         )",
    );
    let block = query_block(&plan);
    let Some(ScalarExpr::Func { name, args, .. }) = block.r#where.as_ref() else {
        panic!("explicit fusion function expected");
    };
    assert_eq!(name, "fuse_bayesian_evidence");
    assert_eq!(args.len(), 2);
}

#[test]
fn explicit_fusion_suppresses_inference_for_its_complete_conjunction() {
    let plan = optimized(
        "SELECT id FROM docs \
         WHERE pool_positive_evidence(\
             bayesian_match(body, 'rust'), \
             knn_match(embedding, ARRAY[1.0, 0.0], 10)\
         ) \
           AND text_match(title, 'database') \
           AND knn_match(title_embedding, ARRAY[0.0, 1.0], 10)",
    );
    let block = query_block(&plan);
    let Some(ScalarExpr::And(parts)) = block.r#where.as_ref() else {
        panic!("explicit fusion conjunction expected");
    };
    assert_eq!(parts.len(), 3);
    assert_eq!(
        parts
            .iter()
            .filter(|part| matches!(
                part,
                ScalarExpr::Func { name, .. } if name == "pool_positive_evidence"
            ))
            .count(),
        1
    );
    assert!(parts.iter().any(|part| matches!(
        part,
        ScalarExpr::Func { name, .. } if name == "text_match"
    )));
}

#[test]
fn retrieval_signals_from_different_relations_are_not_implicitly_fused() {
    let plan = optimized(
        "SELECT d.id FROM docs d JOIN vectors v ON d.id = v.id \
         WHERE text_match(d.body, 'rust') \
           AND knn_match(v.embedding, ARRAY[1.0, 0.0], 10)",
    );
    let block = query_block(&plan);
    let Some(ScalarExpr::And(parts)) = block.r#where.as_ref() else {
        panic!("independent retrieval predicates expected");
    };
    assert_eq!(parts.len(), 2);
    assert!(parts.iter().all(|part| {
        matches!(part, ScalarExpr::Func { name, .. } if name != "fuse_bayesian_evidence")
    }));
}

#[test]
fn unqualified_retrieval_signals_in_a_join_are_not_implicitly_fused() {
    let plan = optimized(
        "SELECT d.id FROM docs d JOIN vectors v ON d.id = v.id \
         WHERE text_match(body, 'rust') \
           AND knn_match(embedding, ARRAY[1.0, 0.0], 10)",
    );
    let block = query_block(&plan);
    let Some(ScalarExpr::And(parts)) = block.r#where.as_ref() else {
        panic!("independent unqualified retrieval predicates expected");
    };
    assert_eq!(parts.len(), 2);
    assert!(parts.iter().all(|part| {
        matches!(part, ScalarExpr::Func { name, .. } if name != "fuse_bayesian_evidence")
    }));
}

#[test]
fn qualified_retrieval_signals_from_one_join_relation_are_implicitly_fused() {
    let plan = optimized(
        "SELECT d.id FROM docs d JOIN metadata m ON d.id = m.id \
         WHERE text_match(d.body, 'rust') \
           AND knn_match(d.embedding, ARRAY[1.0, 0.0], 10)",
    );
    let block = query_block(&plan);
    assert!(matches!(
        block.r#where.as_ref(),
        Some(ScalarExpr::Func { name, .. }) if name == "fuse_bayesian_evidence"
    ));
}

#[test]
fn prior_bearing_text_signal_is_not_implicitly_fused() {
    let plan = optimized(
        "SELECT id FROM docs \
         WHERE bayesian_match_with_prior(body, 'rust', authority, 'authority') \
           AND knn_match(embedding, ARRAY[1.0, 0.0], 10)",
    );
    let block = query_block(&plan);
    let Some(ScalarExpr::And(parts)) = block.r#where.as_ref() else {
        panic!("independent prior-bearing predicates expected");
    };
    assert_eq!(parts.len(), 2);
    assert!(parts.iter().all(|part| {
        matches!(part, ScalarExpr::Func { name, .. } if name != "fuse_bayesian_evidence")
    }));
}

#[test]
fn same_modality_conjunctions_are_not_implicitly_fused() {
    for sql in [
        "SELECT id FROM docs \
         WHERE text_match(body, 'rust') AND text_match(title, 'database')",
        "SELECT id FROM docs \
         WHERE knn_match(embedding, ARRAY[1.0, 0.0], 10) \
           AND knn_match(title_embedding, ARRAY[0.0, 1.0], 10)",
    ] {
        let plan = optimized(sql);
        let block = query_block(&plan);
        let Some(ScalarExpr::And(parts)) = block.r#where.as_ref() else {
            panic!("same-modality predicates expected");
        };
        assert_eq!(parts.len(), 2);
        assert!(parts.iter().all(|part| {
            matches!(part, ScalarExpr::Func { name, .. } if name != "fuse_bayesian_evidence")
        }));
    }
}

#[test]
fn optimizes_mutation_and_cte_children() {
    let UnifiedPlan::Command(command) = optimized(
        "WITH q AS (SELECT 1 AS x WHERE true) \
         UPDATE t SET x = 1 + 2 WHERE true AND id = 1",
    ) else {
        panic!("command plan expected");
    };
    let CommandPlan::Update(update) = command.as_ref() else {
        panic!("update plan expected");
    };
    assert_eq!(update.ctes.len(), 1);
    assert!(matches!(
        update.predicate,
        Some(ScalarExpr::Binary {
            op: BinaryOp::Equal,
            ..
        })
    ));
}

#[test]
fn explained_query_bodies_wait_for_command_execution() {
    let UnifiedPlan::Command(command) = optimized(
        "EXPLAIN SELECT id FROM docs \
         WHERE true AND text_match(body, 'rust') \
         ORDER BY _score DESC LIMIT 3",
    ) else {
        panic!("command plan expected");
    };
    let CommandPlan::Explain { body, .. } = command.as_ref() else {
        panic!("explain plan expected");
    };
    let UnifiedPlan::Query(query) = body.as_ref() else {
        panic!("explained query expected");
    };
    let RelationalPlan::QueryBlock(block) = &query.root else {
        panic!("query block expected");
    };
    assert!(matches!(block.r#where, Some(ScalarExpr::And(_))));
}

#[test]
fn selects_hybrid_access_and_prioritizes_retrieval_candidates() {
    let UnifiedPlan::Query(query) = optimized(
        "SELECT id FROM docs \
         WHERE id + 1 > 2 AND text_match(body, 'rust')",
    ) else {
        panic!("query plan expected");
    };
    let RelationalPlan::QueryBlock(block) = &query.root else {
        panic!("query block expected");
    };
    assert!(matches!(block.access, AccessPathPlan::Hybrid));
    let Some(ScalarExpr::And(parts)) = block.r#where.as_ref() else {
        panic!("conjunctive predicate expected");
    };
    assert!(matches!(
        parts.first(),
        Some(ScalarExpr::Func { name, .. }) if name == "text_match"
    ));
}

#[test]
fn join_conditions_keep_key_order_through_access_planning() {
    fn on(plan: &UnifiedPlan) -> &ScalarExpr {
        match &query_block(plan).from {
            Some(SourcePlan::Join { on: Some(on), .. }) => on,
            _ => panic!("expected a join condition"),
        }
    }
    for condition in [
        "1 / a.a_id = 1 / b.a_id AND a.id = b.id",
        "a.id = b.id AND 1 / a.a_id = 1 / b.a_id",
    ] {
        let sql = format!("SELECT a.id FROM a JOIN b ON {condition}");
        let input = UnifiedPlan::lower(compile(&sql).unwrap().remove(0));
        let plan = optimized_with_rows(&sql, &[("a", 512), ("b", 512)]);
        assert_eq!(on(&plan), on(&input), "{condition}");
    }
}

#[test]
fn dpccp_reorders_inner_join_source_from_relation_statistics() {
    let plan = optimized_with_rows(
        "SELECT a.id FROM a \
         JOIN b ON a.id = b.a_id \
         JOIN c ON b.id = c.b_id",
        &[("a", 1_000_000), ("b", 10_000), ("c", 10)],
    );
    let source = query_block(&plan).from.as_ref().expect("join source");
    let SourcePlan::Join {
        left, right, on, ..
    } = source
    else {
        panic!("top-level join expected");
    };

    let left_aliases = source_aliases(left);
    let right_aliases = source_aliases(right);
    let small_pair = BTreeSet::from(["b".to_string(), "c".to_string()]);
    assert!(
        left_aliases == small_pair || right_aliases == small_pair,
        "unexpected DPccp source: {source:?}"
    );
    assert!(on.is_some(), "a-b predicate must remain on the root join");
    assert_eq!(source_predicate_count(source), 2);
}

#[test]
fn join_reordering_requires_stable_output_bindings() {
    use uqa_sql::{plan::AnalyzedSource, RowSchema};

    let sql = "SELECT * FROM a JOIN b ON a.id = b.id JOIN c ON b.id = c.id";
    let rows = [("a", 1_000_000), ("b", 10_000), ("c", 10)];
    let unbound = optimized_with_rows(sql, &rows);
    let Some(SourcePlan::Join { left, .. }) = &query_block(&unbound).from else {
        panic!("join expected");
    };
    assert_eq!(
        source_aliases(left),
        BTreeSet::from(["a".into(), "b".into()])
    );

    let mut input = UnifiedPlan::lower(compile(sql).unwrap().remove(0));
    let UnifiedPlan::Query(query) = &mut input else {
        panic!("query expected");
    };
    let relation = |name| RowSchema::with_qualified_types(name, vec!["id".into()], vec![None]);
    let pair = RowSchema::join(&relation("a"), &relation("b"), []);
    let schema = RowSchema::join(&pair, &relation("c"), []);
    query.analyzed_output = Some(RowSchema::new(schema.columns().to_vec()));
    query.analyzed_source = Some(
        std::sync::Arc::new(AnalyzedSource {
            schema,
            children: None,
        })
        .into(),
    );
    let bound = optimize_plan_with_rows(input, &rows);
    let block = query_block(&bound);
    let Some(SourcePlan::Join { left, right, .. }) = &block.from else {
        panic!("join expected");
    };
    let small = BTreeSet::from(["b".into(), "c".into()]);
    assert!(source_aliases(left) == small || source_aliases(right) == small);
    let projected = block
        .projections
        .iter()
        .map(|field| {
            let ScalarExpr::QualifiedColumn { qualifier, .. } = &field.expr else {
                panic!("expected a bound range column");
            };
            qualifier.as_ref()
        })
        .collect::<Vec<&str>>();
    assert_eq!(projected, ["a", "b", "c"]);
}

#[test]
fn dpccp_accounts_for_single_relation_filter_selectivity() {
    let plan = optimized_with_rows(
        "SELECT a.id FROM a \
         JOIN b ON a.id = b.a_id \
         JOIN c ON b.id = c.b_id \
         WHERE a.id = 1",
        &[("a", 1_000_000), ("b", 10_000), ("c", 10)],
    );
    let source = query_block(&plan).from.as_ref().expect("join source");
    let SourcePlan::Join { left, right, .. } = source else {
        panic!("top-level join expected");
    };

    let filtered_pair = BTreeSet::from(["a".to_string(), "b".to_string()]);
    assert!(
        source_aliases(left) == filtered_pair || source_aliases(right) == filtered_pair,
        "selective a predicate must make a-b the first join: {source:?}"
    );
    assert_eq!(source_predicate_count(source), 2);
}

#[test]
fn dpccp_uses_literal_knn_k_for_join_cardinality() {
    let plan = optimized_with_rows(
        "SELECT a.id FROM a \
         JOIN b ON a.id = b.a_id \
         JOIN c ON b.id = c.b_id \
         WHERE knn_match(a.embedding, ARRAY[1.0, 0.0], 3)",
        &[("a", 1_000_000), ("b", 10_000), ("c", 100)],
    );
    let source = query_block(&plan).from.as_ref().expect("join source");
    let SourcePlan::Join { left, right, .. } = source else {
        panic!("top-level join expected");
    };

    let knn_pair = BTreeSet::from(["a".to_string(), "b".to_string()]);
    assert!(
        source_aliases(left) == knn_pair || source_aliases(right) == knn_pair,
        "literal KNN k must make a-b the first join: {source:?}"
    );
}

#[test]
fn dpccp_uses_where_equalities_for_comma_join_sources() {
    let plan = optimized_with_rows(
        "SELECT a.id FROM a, b, c \
         WHERE a.id = b.a_id AND b.id = c.b_id AND c.id > 0",
        &[("a", 1_000_000), ("b", 10_000), ("c", 10)],
    );
    let block = query_block(&plan);
    let source = block.from.as_ref().expect("join source");
    let SourcePlan::Join { left, right, .. } = source else {
        panic!("top-level join expected");
    };

    let left_aliases = source_aliases(left);
    let right_aliases = source_aliases(right);
    let small_pair = BTreeSet::from(["b".to_string(), "c".to_string()]);
    assert!(
        left_aliases == small_pair || right_aliases == small_pair,
        "WHERE equalities must drive the comma-join order: {source:?}"
    );
    assert_eq!(source_predicate_count(source), 2);
    assert_eq!(
        source_hash_join_count(source),
        2,
        "every WHERE equality edge must become an executable hash join"
    );
    assert!(block.r#where.is_some(), "the semantic WHERE guard remains");
}

#[test]
fn dpccp_resolves_unique_unqualified_where_join_columns() {
    let mut statements = compile(
        "SELECT a_id FROM a, b, c \
         WHERE a_id = b_a_id AND b_id = c_b_id",
    )
    .expect("SQL compiles");
    let plan = UnifiedPlan::lower(statements.remove(0));
    let plan = optimize_with_statistics(
        plan,
        &OptimizerConfig::new(uqa_execution::scalar::eval_constant_scalar_with_control),
        &|table: &str| {
            let (rows, columns): (u64, &[&str]) = match table {
                "a" => (1_000_000, &["a_id"]),
                "b" => (10_000, &["b_id", "b_a_id"]),
                "c" => (10, &["c_id", "c_b_id"]),
                _ => return None,
            };
            let mut stats = crate::RelationStats::new(rows);
            for column in columns {
                stats = stats.with_column(
                    *column,
                    crate::ColumnStats {
                        distinct_count: rows,
                        row_count: rows,
                        ..crate::ColumnStats::default()
                    },
                );
            }
            Some(stats)
        },
    )
    .map(uncontrolled)
    .expect("optimizer succeeds");
    let source = query_block(&plan).from.as_ref().expect("join source");

    assert_eq!(source_predicate_count(source), 2);
    assert_eq!(source_hash_join_count(source), 2);
    let SourcePlan::Join { left, right, .. } = source else {
        panic!("top-level join expected");
    };
    let small_pair = BTreeSet::from(["b".to_string(), "c".to_string()]);
    assert!(source_aliases(left) == small_pair || source_aliases(right) == small_pair);
}

#[test]
fn dpccp_uses_join_equality_implied_by_every_or_branch() {
    let plan = optimized_with_rows(
        "SELECT a.id FROM a, b \
         WHERE (a.id = b.a_id AND a.id = 1) \
            OR (a.id = b.a_id AND a.id = 2)",
        &[("a", 1_000_000), ("b", 10_000)],
    );
    let source = query_block(&plan).from.as_ref().expect("join source");

    assert_eq!(source_hash_join_count(source), 1);
    assert_eq!(source_predicate_count(source), 1);
    assert!(query_block(&plan).r#where.is_some());
}

#[test]
fn join_reordering_preserves_outer_join_boundary() {
    let plan = optimized_with_rows(
        "SELECT a.id FROM a \
         LEFT JOIN b ON a.id = b.a_id \
         JOIN c ON a.id = c.a_id",
        &[("a", 1_000_000), ("b", 10_000), ("c", 1)],
    );
    let source = query_block(&plan).from.as_ref().expect("join source");
    let SourcePlan::Join {
        left,
        right,
        kind: uqa_sql::ast::JoinKind::Inner,
        lateral: false,
        ..
    } = source
    else {
        panic!("original top-level inner join must remain");
    };
    assert!(matches!(
        left.as_ref(),
        SourcePlan::Join {
            kind: uqa_sql::ast::JoinKind::Left,
            ..
        }
    ));
    assert_eq!(source_aliases(right), BTreeSet::from(["c".to_string()]));
    assert_eq!(source_predicate_count(source), 2);
}

#[test]
fn join_reordering_preserves_lateral_boundary() {
    let mut statements = compile(
        "SELECT a.id FROM a \
         JOIN b ON a.id = b.a_id \
         JOIN c ON b.id = c.b_id",
    )
    .expect("SQL compiles");
    let mut plan = UnifiedPlan::lower(statements.remove(0));
    let UnifiedPlan::Query(query) = &mut plan else {
        panic!("query plan expected");
    };
    let RelationalPlan::QueryBlock(block) = &mut query.root else {
        panic!("query block expected");
    };
    let SourcePlan::Join { lateral, .. } = block.from.as_mut().expect("join source") else {
        panic!("join expected");
    };
    *lateral = true;

    let rows = BTreeMap::from([("a", 1_000_000), ("b", 10_000), ("c", 1)]);
    let plan = optimize_with_statistics(
        plan,
        &OptimizerConfig::new(uqa_execution::scalar::eval_constant_scalar_with_control),
        &|table: &str| {
            rows.get(table).copied().map(|row_count| {
                let column = || crate::ColumnStats {
                    distinct_count: row_count,
                    row_count,
                    ..crate::ColumnStats::default()
                };
                crate::RelationStats::new(row_count)
                    .with_column("id", column())
                    .with_column("a_id", column())
                    .with_column("b_id", column())
            })
        },
    )
    .map(uncontrolled)
    .expect("optimizer succeeds");
    let source = query_block(&plan).from.as_ref().expect("join source");
    let SourcePlan::Join {
        left,
        right,
        lateral: true,
        strategy: JoinExecutionStrategy::Auto,
        ..
    } = source
    else {
        panic!("lateral root boundary must remain unchanged: {source:?}");
    };
    assert_eq!(
        source_aliases(left),
        BTreeSet::from(["a".to_string(), "b".to_string()])
    );
    assert_eq!(source_aliases(right), BTreeSet::from(["c".to_string()]));
    assert!(matches!(
        left.as_ref(),
        SourcePlan::Join {
            strategy: JoinExecutionStrategy::Hash | JoinExecutionStrategy::HashBuildLeft,
            lateral: false,
            ..
        }
    ));
}

#[test]
fn admitted_constant_group_keys_preserve_empty_input_grouping() {
    for sql in [
        "SELECT count(*) FROM (SELECT 4 AS key WHERE false) AS q GROUP BY key",
        "SELECT count(*) FROM (SELECT 4 AS key) AS q GROUP BY key",
        "SELECT 7 FROM (VALUES (1),(2)) AS q(v) GROUP BY CAST('same' AS pg_catalog.text)",
    ] {
        let plan = optimized(sql);
        let block = query_block(&plan);
        assert_eq!(block.group_by, vec![ScalarExpr::Literal(Value::Bool(true))]);
        assert!(matches!(block.compute, ComputePlan::Aggregate));
    }
}

#[test]
fn merge_action_remains_a_row_input_during_constant_folding() {
    let UnifiedPlan::Command(command) = optimized(
        "MERGE INTO target USING source ON target.id = source.id
         WHEN MATCHED THEN DELETE
         RETURNING merge_action(), length(merge_action()), 1 + 2 AS folded",
    ) else {
        panic!("expected command");
    };
    let CommandPlan::Merge(merge) = command.as_ref() else {
        panic!("expected MERGE");
    };
    assert!(matches!(
        &merge.returning[0].expr,
        ScalarExpr::Func { binding: Some(binding), .. }
            if uqa_sql::semantics::function_has_implicit_row_input(binding)
    ));
    assert!(matches!(
        &merge.returning[1].expr,
        ScalarExpr::Func { args, .. }
            if matches!(args.as_slice(), [ScalarExpr::Func { binding: Some(binding), .. }]
                if uqa_sql::semantics::function_has_implicit_row_input(binding))
    ));
    assert!(matches!(
        &merge.returning[2].expr,
        ScalarExpr::TypedLiteral {
            value: Value::Int(3),
            ..
        }
    ));
}

fn uncontrolled(plan: uqa_sql::plan::OwnedExecutablePlan) -> UnifiedPlan {
    let (plan, memory) = plan.into_parts();
    assert_eq!(memory.reserved_bytes(), 0);
    plan
}
