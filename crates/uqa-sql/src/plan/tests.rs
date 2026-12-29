//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::compile;
use crate::ir::ScalarExpr;

use super::{CommandPlan, ComputePlan, RelationalPlan, SourcePlan, UnifiedPlan};

fn one(sql: &str) -> UnifiedPlan {
    let mut statements = compile(sql).expect("SQL compiles");
    assert_eq!(statements.len(), 1);
    UnifiedPlan::lower(statements.remove(0))
}

#[test]
fn source_visitation_preserves_order_and_can_prune_a_command() {
    use super::{PlanRef, SourceTree};
    use crate::ir::observation::Decision;

    let plan = one("WITH input AS (SELECT * FROM stage), changed AS (DELETE FROM log USING history RETURNING log.id) SELECT (SELECT id FROM detail) FROM a JOIN b ON true UNION ALL SELECT id FROM last_input");
    let mut all = Vec::new();
    plan.visit_sources(&mut |source| {
        if let SourcePlan::Table { name, .. } = source {
            all.push(name.as_str());
        }
    });
    assert_eq!(all, ["stage", "history", "a", "b", "detail", "last_input"]);

    let mut selected = Vec::new();
    let stopped = SourceTree::from(PlanRef::from(&plan))
        .try_visit(&mut |entry| match entry {
            SourceTree::Command(_) => Ok(Decision::Prune),
            SourceTree::Source(SourcePlan::Table { name, .. }) => {
                selected.push(name.as_str());
                Ok(if name == "detail" {
                    Decision::Stop
                } else {
                    Decision::Descend
                })
            }
            _ => Ok::<_, std::convert::Infallible>(Decision::Descend),
        })
        .unwrap();
    assert!(stopped);
    assert_eq!(selected, ["stage", "a", "b", "detail"]);
}

#[test]
fn single_source_path_visits_the_table_without_allocating() {
    let mut plan = one("SELECT (SELECT id FROM account)");
    let mut visited = false;
    let allocation = allocation_counter::measure(|| {
        plan.visit_sources(&mut |source| {
            visited |= matches!(source, SourcePlan::Table { name, .. } if name == "account");
        });
    });
    assert!(visited);
    assert_eq!(allocation.count_total, 0);
    visited = false;
    let allocation = allocation_counter::measure(|| {
        plan.visit_sources_mut(&mut |source| {
            visited |= matches!(source, SourcePlan::Table { name, .. } if name == "account");
        });
    });
    assert!(visited);
    assert_eq!(allocation.count_total, 0);
}

#[test]
fn row_lock_discovery_distinguishes_outer_marks_and_visits_every_executable_input() {
    use crate::semantics::locking::{
        query_plan_has_row_locks, query_plan_has_row_locks_with_control, try_visit_row_locks,
    };
    use uqa_core::memory::ProductionControl;

    let cases = [
        ("SELECT x FROM t", false, 0),
        ("SELECT x FROM t FOR UPDATE", true, 1),
        ("SELECT (SELECT x FROM t FOR SHARE)",false,1),
        ("VALUES ((SELECT x FROM t FOR UPDATE))", false,1),
        ("SELECT 1 UNION ALL SELECT 2 LIMIT (SELECT x FROM t FOR UPDATE) OFFSET (SELECT y FROM s FOR SHARE)",false,2),
        ("SELECT * FROM (SELECT x FROM t FOR KEY SHARE) s", false,1),
        ("WITH c AS (SELECT x FROM t FOR NO KEY UPDATE) SELECT * FROM c",false,1),
        ("WITH c AS (DELETE FROM t WHERE x=(SELECT x FROM s FOR SHARE) RETURNING x) SELECT * FROM c",false,1),
    ];
    for (sql, outer, expected) in cases {
        let UnifiedPlan::Query(query) = one(sql) else {
            panic!("expected query")
        };
        assert_eq!(query_plan_has_row_locks(&query), expected != 0, "{sql}");
        let control = ProductionControl::uncontrolled();
        assert_eq!(
            query_plan_has_row_locks_with_control(&query, control).unwrap(),
            expected != 0,
            "{sql}"
        );
        let mut visited = 0;
        let mut marked_root = false;
        try_visit_row_locks(&query, control, |block, root, _| {
            marked_root |= root;
            assert!(!block.locking.is_empty());
            visited += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(marked_root, outer, "{sql}");
        assert_eq!(visited, expected, "{sql}");
    }
}

#[test]
fn row_lock_discovery_admits_siblings_and_checks_both_cancellation_tokens() {
    use crate::semantics::locking::query_plan_has_row_locks_with_control;
    use uqa_core::{
        memory::{MemoryBudget, ProductionControl},
        CancellationToken,
    };

    let UnifiedPlan::Query(single) = one("VALUES ((SELECT n FROM t FOR UPDATE))") else {
        panic!("expected query")
    };
    let UnifiedPlan::Query(siblings) =
        one("SELECT 1 UNION ALL SELECT 2 LIMIT (SELECT n FROM t FOR UPDATE)")
    else {
        panic!("expected query")
    };
    for invoking in [true, false] {
        let request = CancellationToken::new();
        let caller = CancellationToken::new();
        let budget = MemoryBudget::new(0);
        let control = ProductionControl::new(&budget, &request, &caller);
        assert!(query_plan_has_row_locks_with_control(&single, control).unwrap());
        let failure = query_plan_has_row_locks_with_control(&siblings, control).unwrap_err();
        assert_eq!(failure.sqlstate(), Some("53200"));
        if invoking {
            caller.cancel();
        } else {
            request.cancel();
        }
        let cancelled = query_plan_has_row_locks_with_control(&single, control).unwrap_err();
        assert_eq!(cancelled.sqlstate(), Some("57014"));
        assert_eq!(budget.used(), 0);
    }
}

#[test]
fn mutable_visitors_follow_source_replacement_and_respect_executable_table_ownership() {
    let mut plan = one("SELECT * FROM before_rewrite JOIN sibling ON true");
    let UnifiedPlan::Query(mut rewritten) =
        one("SELECT * FROM (SELECT * FROM base_table) AS rewritten")
    else {
        unreachable!()
    };
    let RelationalPlan::QueryBlock(block) = &mut rewritten.root else {
        unreachable!()
    };
    let mut replacement = block.from.take();
    let UnifiedPlan::Query(executable) = one("SELECT 1 FROM prepared_input") else {
        unreachable!()
    };
    let mut executable = Some(executable);
    let mut names = Vec::new();
    plan.visit_sources_mut(&mut |source| {
        if let SourcePlan::Table {
            name,
            executable_query,
            ..
        } = source
        {
            names.push(name.clone());
            match name.as_str() {
                "before_rewrite" => *source = replacement.take().unwrap(),
                "base_table" => *executable_query = executable.take(),
                _ => (),
            }
        }
    });
    assert_eq!(names, ["before_rewrite", "base_table", "sibling"]);
    assert!(replacement.is_none() && executable.is_none());

    let mut roots = 0;
    plan.visit_query_roots_mut(&mut |_| roots += 1);
    assert_eq!(roots, 1);
    let mut visited = 0;
    let error = plan.try_visit_queries_mut(&mut |query| {
        visited += 1;
        if let RelationalPlan::QueryBlock(block) = &query.root {
            if matches!(&block.from, Some(SourcePlan::Table { name, .. }) if name == "prepared_input") {
                return Err("reached the prepared query");
            }
        }
        Ok(())
    });
    assert_eq!(error, Err("reached the prepared query"));
    assert_eq!(visited, 3);
}

#[test]
fn scalar_plan_visitors_preserve_borrowed_inputs_and_stop_at_the_same_root() {
    use crate::catalog::work::{inline, Work};
    use crate::ir::observation::ScalarObserver;
    use crate::SQLError;
    use uqa_core::memory::ProductionControl;

    #[derive(Default)]
    struct Parameters(Vec<usize>);

    impl ScalarObserver for Parameters {
        fn scalar<W: Work + Send>(
            &mut self,
            value: &ScalarExpr,
            _: &mut W,
        ) -> impl std::future::Future<Output = Result<(), SQLError>> + Send {
            if let ScalarExpr::Param(index) = value {
                self.0.push(*index);
            }
            std::future::ready(Ok(()))
        }
    }

    let plan = one("WITH c AS (SELECT $1) SELECT $4 FROM left_fn($2) l JOIN (SELECT $3) q ON true UNION ALL SELECT (SELECT $5) LIMIT $6");
    let mut roots = Vec::new();
    plan.try_visit_scalar_expressions(&mut |root| {
        if let ScalarExpr::Param(index) = root {
            roots.push((root, *index));
        }
        Ok::<(), std::convert::Infallible>(())
    })
    .unwrap();
    let expected = [1, 2, 3, 4, 5, 6];
    assert_eq!(
        roots.iter().map(|(_, index)| *index).collect::<Vec<_>>(),
        expected
    );

    let mut observed = Parameters::default();
    inline(super::visit_scalar_nodes_with_work(
        (&plan).into(),
        &ProductionControl::uncontrolled(),
        &mut (),
        &mut observed,
    ))
    .unwrap();
    assert_eq!(observed.0, expected);

    for (position, (wanted, _)) in roots.iter().enumerate() {
        let mut seen = Vec::new();
        let stop = plan
            .try_visit_scalar_expressions(&mut |root| {
                if let ScalarExpr::Param(index) = root {
                    seen.push(*index);
                }
                if std::ptr::eq(root, *wanted) {
                    Err(root)
                } else {
                    Ok(())
                }
            })
            .expect_err("the visitor returns its original borrowed root");
        assert!(std::ptr::eq(stop, *wanted));
        assert_eq!(seen, expected[..=position]);
    }
}

#[test]
fn command_names_group_analyze_inputs_and_keep_distinct_wire_variants() {
    for (sql, label) in [
        ("ANALYZE", "Analyze"),
        ("ANALYZE t (a)", "Analyze"),
        ("ANALYZE (SKIP_LOCKED) t", "Analyze"),
        ("REINDEX TABLE t", "Reindex"),
        ("CREATE STATISTICS st ON a,b FROM t", "Statistics"),
    ] {
        let plan = one(sql);
        assert_eq!(plan.name(), label, "{sql}");
        let encoded = serde_json::to_vec(&plan).unwrap();
        let restored: UnifiedPlan = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(restored.name(), label);
        let (UnifiedPlan::Command(original), UnifiedPlan::Command(round_trip)) = (plan, restored)
        else {
            panic!("expected a command for {sql}")
        };
        assert_eq!(
            std::mem::discriminant(&*original),
            std::mem::discriminant(&*round_trip)
        );
    }
}

#[test]
fn qualified_aggregates_keep_aggregate_compute_during_lowering() {
    for sql in [
        "SELECT pg_catalog.count(*) FROM t",
        "SELECT pg_catalog.sum(n) FROM t",
        "SELECT coalesce(pg_catalog.count(*), 0) FROM t",
    ] {
        let UnifiedPlan::Query(query) = one(sql) else {
            panic!("expected query: {sql}");
        };
        let RelationalPlan::QueryBlock(block) = &query.root else {
            panic!("expected block: {sql}");
        };
        assert!(matches!(block.compute, ComputePlan::Aggregate), "{sql}");
    }
}

#[test]
fn alter_routine_lowers_as_an_exact_identity_command() {
    let plan = one("ALTER FUNCTION app.f(integer, text) IMMUTABLE STRICT");
    assert_eq!(plan.name(), "AlterRoutine");
    let UnifiedPlan::Command(command) = plan else {
        panic!("ALTER FUNCTION must be a command plan");
    };
    let CommandPlan::AlterRoutine(alter) = command.as_ref() else {
        panic!("expected ALTER routine command");
    };
    assert_eq!(alter.kind, crate::ast::AlterRoutineKind::Function);
    assert_eq!(alter.name, "app.f");
    assert_eq!(
        alter.arg_types.as_deref().unwrap(),
        ["pg_catalog.int4", "text"]
    );
    assert_eq!(alter.arg_type_references.len(), 0);
    assert_eq!(
        alter.volatility,
        Some(crate::ast::FunctionVolatility::Immutable)
    );
    assert_eq!(alter.strict, Some(true));
}

#[test]
fn arithmetic_and_window_are_relational_compute_nodes() {
    let arithmetic = one("SELECT a + 1 AS b FROM t");
    let UnifiedPlan::Query(query) = arithmetic else {
        panic!("expected query plan");
    };
    let RelationalPlan::QueryBlock(block) = &query.root else {
        panic!("expected query block");
    };
    assert!(matches!(block.compute, ComputePlan::Project));

    let window = one("SELECT row_number() OVER (ORDER BY a) AS n FROM t");
    let UnifiedPlan::Query(query) = window else {
        panic!("expected query plan");
    };
    let RelationalPlan::QueryBlock(block) = &query.root else {
        panic!("expected query block");
    };
    assert!(matches!(block.compute, ComputePlan::Window));
}

#[test]
fn query_statements_lower_scalar_subqueries_on_a_small_stack() {
    std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(|| {
            for sql in [
                "SELECT 1 WINDOW w AS (PARTITION BY 1 ORDER BY (SELECT 99))",
                "VALUES ((SELECT 1)), ((SELECT 2))",
            ] {
                let UnifiedPlan::Query(query) = one(sql) else {
                    panic!("expected a query for {sql}");
                };
                match &query.root {
                    RelationalPlan::QueryBlock(block) => {
                        assert_eq!(block.windows.len(), 1);
                        assert_eq!(block.subqueries.len(), 1);
                    }
                    RelationalPlan::Values { rows, subqueries } => {
                        assert_eq!(rows.len(), 2);
                        assert_eq!(subqueries.len(), rows.len());
                    }
                    RelationalPlan::SetOp { .. } => panic!("unexpected set operation"),
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn from_and_scalar_subqueries_own_query_children() {
    let plan = one("SELECT (SELECT max(x) FROM inner_t) AS m FROM (SELECT y FROM outer_t) AS s");
    let UnifiedPlan::Query(query) = plan else {
        panic!("expected query plan");
    };
    let RelationalPlan::QueryBlock(block) = &query.root else {
        panic!("expected query block");
    };
    assert!(matches!(block.from, Some(SourcePlan::Subquery { .. })));
    assert_eq!(block.subqueries.len(), 1);
}

#[test]
fn range_function_groups_lower_each_member_with_an_independent_binding_slot() {
    let UnifiedPlan::Query(query) = one(
        "SELECT * FROM ROWS FROM (f(1) AS (left_id int4, left_label text), g(2)) \
         WITH ORDINALITY AS grouped(a, b, c, sequence)",
    ) else {
        panic!("expected query plan");
    };
    let RelationalPlan::QueryBlock(block) = &query.root else {
        panic!("expected query block");
    };
    let Some(SourcePlan::FunctionGroup {
        functions,
        alias,
        column_aliases,
        ordinality,
    }) = &block.from
    else {
        panic!("expected function group");
    };
    assert_eq!(alias.as_deref(), Some("grouped"));
    assert_eq!(column_aliases.as_slice(), ["a", "b", "c", "sequence"]);
    assert!(*ordinality);
    assert_eq!(functions.len(), 2);
    assert_eq!(functions[0].name, "f");
    assert!(functions[0].binding.is_none());
    assert_eq!(functions[0].args.len(), 1);
    assert_eq!(
        functions[0].column_aliases.as_slice(),
        ["left_id", "left_label"]
    );
    assert_eq!(functions[0].column_types.as_slice(), ["int4", "text"]);
    assert_eq!(functions[1].name, "g");
    assert!(functions[1].binding.is_none());
    assert_eq!(functions[1].args.len(), 1);
    assert_eq!(block.subqueries.len(), 0);
}

#[test]
fn multi_argument_unnest_lowers_as_a_canonical_function_group() {
    let UnifiedPlan::Query(query) = one("SELECT * FROM unnest(ARRAY[1], ARRAY[2])") else {
        panic!("expected query plan");
    };
    let RelationalPlan::QueryBlock(block) = &query.root else {
        panic!("expected query block");
    };
    let source = block.from.as_ref().expect("FROM source");
    assert_eq!(source.visible_qualifier(), Some("unnest"));
    let SourcePlan::FunctionGroup { functions, .. } = source else {
        panic!("expected function group");
    };
    assert_eq!(functions.len(), 2);
    assert!(functions.iter().all(|function| {
        function.name == "pg_catalog.unnest"
            && function.output_name == "unnest"
            && function.binding.is_none()
            && function.args.len() == 1
    }));
}

#[test]
fn set_operations_and_ctes_are_structural_children() {
    let plan = one("WITH q AS (SELECT 1 AS x) SELECT x FROM q UNION SELECT 2");
    let UnifiedPlan::Query(query) = plan else {
        panic!("expected query plan");
    };
    assert_eq!(query.ctes.len(), 1);
    assert!(matches!(query.root, RelationalPlan::SetOp { .. }));
}

#[test]
fn fetch_with_ties_survives_query_block_and_set_operation_lowering() {
    let UnifiedPlan::Query(query) = one("SELECT x FROM t ORDER BY x FETCH FIRST 2 ROWS WITH TIES")
    else {
        panic!("expected query plan");
    };
    let RelationalPlan::QueryBlock(block) = &query.root else {
        panic!("expected query block");
    };
    assert!(block.with_ties);

    let UnifiedPlan::Query(query) = one(
        "SELECT x FROM left_t UNION ALL SELECT x FROM right_t ORDER BY x FETCH FIRST 2 ROWS WITH TIES",
    ) else {
        panic!("expected set-operation query plan");
    };
    assert!(matches!(
        query.root,
        RelationalPlan::SetOp {
            with_ties: true,
            ..
        }
    ));
}

#[test]
fn values_is_a_query_plan_not_a_command_escape_hatch() {
    let plan = one("VALUES (1 + 2), (3 + 4)");
    let UnifiedPlan::Query(query) = plan else {
        panic!("VALUES must be relational");
    };
    assert!(matches!(query.root, RelationalPlan::Values { .. }));
}

#[test]
fn mutations_own_source_and_scalar_query_children() {
    let update = one("WITH limits AS (SELECT max(v) AS v FROM source) \
         UPDATE target SET v = (SELECT v FROM limits) FROM source \
         WHERE target.id = source.id");
    let UnifiedPlan::Command(update) = update else {
        panic!("UPDATE must be a command plan");
    };
    let CommandPlan::Update(update) = update.as_ref() else {
        panic!("expected UPDATE plan");
    };
    assert_eq!(update.ctes.len(), 1);
    assert!(matches!(
        update.source.as_deref(),
        Some(SourcePlan::Table { .. })
    ));
    assert_eq!(update.subqueries.len(), 1);

    let merge = one("MERGE INTO target USING (SELECT id, v FROM source) AS s \
         ON target.id = s.id WHEN MATCHED THEN UPDATE SET v = s.v");
    let UnifiedPlan::Command(merge) = merge else {
        panic!("MERGE must be a command plan");
    };
    let CommandPlan::Merge(merge) = merge.as_ref() else {
        panic!("expected MERGE plan");
    };
    assert!(matches!(merge.source.as_ref(), SourcePlan::Subquery { .. }));
}

#[test]
fn scalar_rewriter_reaches_ctes_subqueries_and_relational_slots() {
    let mut plan = one("WITH q AS (SELECT arg AS x) \
         SELECT arg + (SELECT arg) FROM q \
         WHERE arg > 0 ORDER BY arg LIMIT arg");
    plan.rewrite_scalar_expressions(&mut |expression| {
        if matches!(expression, ScalarExpr::Column(name) if name == "arg") {
            *expression = ScalarExpr::Param(1);
        }
    });

    let mut named = 0;
    let mut parameters = 0;
    plan.rewrite_scalar_expressions(&mut |expression| match expression {
        ScalarExpr::Column(name) if name == "arg" => named += 1,
        ScalarExpr::Param(1) => parameters += 1,
        _ => {}
    });
    assert_eq!(named, 0);
    assert!(parameters >= 6, "all nested scalar slots must be visited");
}

#[test]
fn a_fallible_scalar_rewrite_leaves_later_fields_unvisited() {
    let mut plan = one("WITH input AS (SELECT 'cte')
        INSERT INTO words(label) SELECT 'input' FROM (SELECT 'source') AS s
        ON CONFLICT (label) DO UPDATE SET label = 'stop' || 'unseen' RETURNING 'later'");
    let mut visited = Vec::new();
    let result = plan.try_rewrite_scalar_expressions(&mut |node| {
        if let ScalarExpr::Literal(uqa_core::Value::Str(text)) = node {
            visited.push(text.clone());
            if text == "stop" {
                return Err("stop");
            }
            text.push('!');
        }
        Ok(())
    });
    assert_eq!(result, Err("stop"));
    assert_eq!(visited, ["cte", "source", "input", "stop"]);
    let mut stored = Vec::new();
    plan.rewrite_scalar_expressions(&mut |node| {
        if let ScalarExpr::Literal(uqa_core::Value::Str(text)) = node {
            stored.push(text.clone());
        }
    });
    assert_eq!(
        stored,
        ["cte!", "source!", "input!", "stop", "unseen", "later"]
    );
}

#[test]
fn query_scalar_rewriter_visits_every_node_once() {
    let UnifiedPlan::Query(mut query) = one("SELECT x + 5 FROM (VALUES (1 + 2)) AS v(x) \
         WHERE x + 3 > 0 ORDER BY x + 4 LIMIT 6 + 7")
    else {
        panic!("expected query plan");
    };
    let mut visits = std::collections::BTreeMap::<usize, usize>::new();
    query.rewrite_scalar_expressions(&mut |expression| {
        *visits
            .entry(std::ptr::from_mut::<ScalarExpr>(expression) as usize)
            .or_default() += 1;
    });

    // Five expression roots own 17 nodes in total: the VALUES source,
    // projection, predicate, ordering, and limit. Pointer identity proves
    // that recursive traversal did not invoke the callback twice for any
    // node (including a binary lhs or VALUES cell).
    assert_eq!(visits.len(), 17);
    assert!(visits.values().all(|visits| *visits == 1), "{visits:?}");
}

/// The string literals numbered `m1`, `m2`, ... that a plan's scalar expressions carry, in order, reached through the read-only plan traversal and the pre-order expression visit.
fn visited_markers(plan: &UnifiedPlan) -> Vec<u32> {
    let mut markers = std::collections::BTreeSet::new();
    plan.visit_scalar_expressions(&mut |root| {
        root.visit(&mut |expression| {
            if let ScalarExpr::Literal(uqa_core::Value::Str(text)) = expression {
                if let Some(number) = text.strip_prefix('m') {
                    markers.insert(number.parse::<u32>().expect("marker number"));
                }
            }
        });
    });
    markers.into_iter().collect()
}

#[test]
fn read_only_visits_reach_every_expression_of_a_query() {
    let plan = one(
        "WITH c AS (SELECT 'm1' AS x FROM t WHERE 'm2' IS NOT NULL) \
         (SELECT 'm3', (SELECT 'm4' FROM t) FROM c JOIN (SELECT 'm5' FROM t) AS d ON 'm6' = 'm7' \
          WHERE EXISTS (SELECT 'm8') GROUP BY 'm9' HAVING 'm10' IS NULL ORDER BY 'm11' LIMIT length('m12')) \
         UNION SELECT 'm13' FROM (VALUES ('m14')) AS v, generate_series(1, length('m15')) AS g \
         ORDER BY 1 LIMIT length('m16') OFFSET length('m17')",
    );
    assert_eq!(visited_markers(&plan), (1..=17).collect::<Vec<_>>());
}

#[test]
fn read_only_visits_reach_every_expression_of_a_command() {
    let plan = one(
        "WITH c AS (SELECT 'm1') INSERT INTO t (a) SELECT 'm2' FROM s WHERE 'm3' IS NULL \
         ON CONFLICT (a) WHERE 'm4' IS NULL DO UPDATE SET a = 'm5' WHERE 'm6' IS NULL RETURNING 'm7'",
    );
    assert_eq!(visited_markers(&plan), (1..=7).collect::<Vec<_>>());
    let plan = one(
        "UPDATE t SET a = 'm1' FROM (SELECT 'm2' AS b) AS s JOIN u ON 'm3' = 'm4' WHERE 'm5' IS NULL RETURNING 'm6'",
    );
    assert_eq!(visited_markers(&plan), (1..=6).collect::<Vec<_>>());
}

mod assignment_targets;

#[test]
fn source_visitors_cover_retained_queries_and_data_modifying_ctes() {
    for sql in [
        "CREATE VIEW v AS SELECT * FROM generate_series(1,2)",
        "CREATE TABLE t AS SELECT * FROM generate_series(1,2)",
        "CREATE MATERIALIZED VIEW v AS SELECT * FROM generate_series(1,2)",
        "DECLARE c CURSOR FOR SELECT * FROM generate_series(1,2)",
        "PREPARE p AS SELECT * FROM generate_series(1,2)",
        "EXPLAIN SELECT * FROM generate_series(1,2)",
        "WITH x AS (INSERT INTO t SELECT * FROM generate_series(1,2) RETURNING *) SELECT * FROM x",
        "UPDATE t SET a=1 FROM generate_series(1,2)",
        "DELETE FROM t USING generate_series(1,2)",
        "SELECT EXISTS (SELECT * FROM generate_series(1,2))",
    ] {
        let mut plan = one(sql);
        let mut functions = 0;
        plan.visit_sources(&mut |source| {
            functions += usize::from(matches!(source, SourcePlan::Function { .. }));
        });
        assert_eq!(functions, 1, "{sql}");
        plan.visit_sources_mut(&mut |source| {
            if let SourcePlan::Function { alias, .. } = source {
                *alias = Some("retained".into());
            }
        });
        plan.visit_sources(&mut |source| {
            if let SourcePlan::Function { alias, .. } = source {
                assert_eq!(alias.as_deref(), Some("retained"), "{sql}");
            }
        });
    }
}
#[test]
fn single_expression_classification_rejects_relational_and_window_queries() {
    for (sql, expected) in [
        ("SELECT $1::int / 0", true),
        ("SELECT 1, 2", false),
        ("SELECT 1 WHERE false", false),
        ("SELECT sum(1)", false),
        ("SELECT row_number() OVER ()", false),
        ("SELECT (SELECT 1)", false),
        ("SELECT 1 ORDER BY 1", false),
        ("SELECT 1 LIMIT 0", false),
    ] {
        let UnifiedPlan::Query(query) = UnifiedPlan::lower(crate::compile(sql).unwrap().remove(0))
        else {
            panic!("SELECT")
        };
        let RelationalPlan::QueryBlock(block) = &query.root else {
            panic!("query block")
        };
        assert_eq!(block.is_single_expression(), expected, "{sql}");
    }
}

#[test]
fn scalar_result_borrows_the_selected_input_without_crossing_relational_boundaries() {
    let UnifiedPlan::Query(plan) = one("SELECT (SELECT (SELECT x FROM items) AS value) AS result")
    else {
        panic!("query")
    };
    let RelationalPlan::QueryBlock(top) = &plan.root else {
        panic!("outer projection")
    };
    let RelationalPlan::QueryBlock(middle) = &top.subqueries[0].root else {
        panic!("middle projection")
    };
    let measured = allocation_counter::measure(|| {
        assert!(std::ptr::eq(
            plan.scalar_result_query(&uqa_core::memory::ProductionControl::uncontrolled())
                .unwrap(),
            middle.subqueries.first().expect("inner projection")
        ));
    });
    assert_eq!(measured.count_total, 0);
    for sql in [
        "SELECT (SELECT 1) LIMIT 0",
        "SELECT (SELECT 1) OFFSET 1",
        "SELECT (SELECT 1) WHERE false",
        "SELECT (SELECT 1) FROM items",
        "SELECT DISTINCT (SELECT 1)",
        "SELECT (SELECT 1) ORDER BY 1",
        "SELECT (SELECT 1) + 1",
        "SELECT (SELECT 1), (SELECT 2)",
        "WITH q(x) AS (SELECT 1) SELECT (SELECT x FROM q)",
        "SELECT 1 UNION ALL SELECT 2",
    ] {
        let UnifiedPlan::Query(plan) = one(sql) else {
            panic!("query")
        };
        assert!(
            std::ptr::eq(
                plan.scalar_result_query(&uqa_core::memory::ProductionControl::uncontrolled())
                    .unwrap(),
                plan.as_ref()
            ),
            "{sql}"
        );
    }
}

#[test]
fn scalar_result_respects_lexical_and_authorization_owners() {
    let UnifiedPlan::Query(mut plan) = one("SELECT (SELECT 1)") else {
        panic!("query")
    };
    plan.relations_bound = true;
    assert!(std::ptr::eq(
        plan.scalar_result_query(&uqa_core::memory::ProductionControl::uncontrolled())
            .unwrap(),
        plan.as_ref()
    ));
    plan.relations_bound = false;
    plan.relation_privilege_subject =
        Some(crate::catalog::roles::RoleReference::Named("reader".into()));
    assert!(std::ptr::eq(
        plan.scalar_result_query(&uqa_core::memory::ProductionControl::uncontrolled())
            .unwrap(),
        plan.as_ref()
    ));
    plan.relation_privilege_subject = None;
    let RelationalPlan::QueryBlock(block) = &mut plan.root else {
        panic!("block")
    };
    block.privilege_subqueries.push(0);
    assert!(std::ptr::eq(
        plan.scalar_result_query(&uqa_core::memory::ProductionControl::uncontrolled())
            .unwrap(),
        plan.as_ref()
    ));
}
