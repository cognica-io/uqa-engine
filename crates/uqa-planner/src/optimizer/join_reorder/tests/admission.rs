//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::{optimizer::OptimizerConfig, UnifiedPlan};
use uqa_core::{memory::MemoryBudget, memory::ProductionControl, CancellationToken};

#[test]
fn set_limit_and_offset_plan_their_scalar_queries_in_the_declaring_scope() {
    #[derive(Default)]
    struct Observed(std::cell::RefCell<Vec<String>>);

    impl crate::SourceStatistics for Observed {
        fn relation_statistics(&self, _: &str) -> Option<crate::RelationStats> {
            Some(crate::RelationStats::default())
        }

        fn heap_estimate(
            &self,
            table: &str,
            _: u64,
            _: &str,
        ) -> Result<Option<crate::cardinality::HeapEstimate>, uqa_sql::SQLError> {
            self.0.borrow_mut().push(table.into());
            Ok(None)
        }
    }

    let sql = "SELECT 1 UNION ALL SELECT 2
               LIMIT (SELECT n FROM limits WHERE n = 2)
               OFFSET (SELECT n FROM offsets WHERE n = 1)";
    let statistics = Observed::default();
    let config = OptimizerConfig::new(uqa_execution::scalar::eval_constant_scalar_with_control);
    for (prefix, expected) in [
        ("", &["limits", "offsets"][..]),
        ("WITH limits AS (SELECT 2 AS n) ", &["offsets"][..]),
    ] {
        let parsed = uqa_sql::compile(&format!("{prefix}{sql}"))
            .unwrap()
            .remove(0);
        let plan = UnifiedPlan::lower(parsed);
        crate::optimize_with_statistics(plan, &config, &statistics).unwrap();
        assert_eq!(statistics.0.take(), expected);
    }
}

#[test]
fn optimizer_routes_nested_join_search_through_request_admission() {
    for sql in [
        "SELECT a.id FROM a JOIN b ON a.id = b.id",
        "WITH joined AS MATERIALIZED (SELECT a.id FROM a JOIN b ON a.id = b.id) SELECT * FROM joined",
        "SELECT (SELECT a.id FROM a JOIN b ON a.id = b.id) FROM outer_table",
        "INSERT INTO target SELECT a.id FROM a JOIN b ON a.id = b.id",
        "UPDATE target SET id = a.id FROM a JOIN b ON a.id = b.id",
        "DELETE FROM target USING a JOIN b ON a.id = b.id",
        "MERGE INTO target USING (SELECT a.id FROM a JOIN b ON a.id = b.id) AS source ON target.id = source.id WHEN MATCHED THEN DELETE",
        "DECLARE c CURSOR FOR SELECT a.id FROM a JOIN b ON a.id = b.id",
    ] {
        let input = UnifiedPlan::lower(uqa_sql::compile(sql).unwrap().remove(0));
        let expected = crate::optimize(
            input.clone(),
            &OptimizerConfig::new(uqa_execution::scalar::eval_constant_scalar_with_control),
        ).unwrap();
        for failure in 0..4 {
            let budget = MemoryBudget::new(if failure == 0 { 0 } else { 128 * 1024 });
            let original = CancellationToken::new();
            let invoking = CancellationToken::new();
            if failure == 1 {
                original.cancel();
            } else if failure == 2 {
                invoking.cancel();
            }
            let mut config = OptimizerConfig::new(uqa_execution::scalar::eval_constant_scalar_with_control);
            config.production = ProductionControl::new(&budget, &original, &invoking);
            let result = crate::optimize(input.clone(), &config);
            if failure == 3 {
                let actual = result.unwrap();
                assert_eq!(format!("{:?}", actual.as_ref()), format!("{:?}", expected.as_ref()), "{sql}");
                assert!(budget.peak() > 0, "join search bypassed admission: {sql}");
                drop(actual);
            } else {
                let error = result.unwrap_err();
                let crate::optimizer::OptimizerError::Expression(error) = error else {
                    panic!("lost typed production failure: {error}");
                };
                assert_eq!(error.sqlstate(), Some(if failure == 0 { "53200" } else { "57014" }), "{sql}: {error}");
            }
            assert_eq!(budget.used(), 0, "{sql}");
        }
    }
}

#[test]
fn deep_join_planning_retains_both_input_orders_and_releases_work() {
    use uqa_sql::plan::{RelationalPlan, SourcePlan};
    let depth = 64;
    for nested_right in [false, true] {
        // Compose independently lowered sources so the optimizer depth does
        // not depend on the parser's Protobuf message nesting limit.
        let mut plan = UnifiedPlan::lower(uqa_sql::compile("SELECT * FROM t0").unwrap().remove(0));
        let UnifiedPlan::Query(query) = &mut plan else {
            panic!("query")
        };
        let RelationalPlan::QueryBlock(block) = &mut query.root else {
            panic!("block")
        };
        for i in 1..=depth {
            let sql = format!("SELECT * FROM t0 LEFT JOIN t{i} USING (id)");
            let UnifiedPlan::Query(step) =
                UnifiedPlan::lower(uqa_sql::compile(&sql).unwrap().remove(0))
            else {
                panic!("query")
            };
            let RelationalPlan::QueryBlock(step) = step.root else {
                panic!("block")
            };
            let mut source = step.from.unwrap();
            let SourcePlan::Join { left, right, .. } = &mut source else {
                panic!("join")
            };
            **left = block.from.take().unwrap();
            if nested_right {
                std::mem::swap(left, right);
            }
            block.from = Some(source);
        }
        let (output, budget) = std::thread::Builder::new()
            .stack_size(1 << 20)
            .spawn(move || {
                let budget = MemoryBudget::new(4 << 20);
                let token = CancellationToken::new();
                let mut config =
                    OptimizerConfig::new(uqa_execution::scalar::eval_constant_scalar_with_control);
                config.production = ProductionControl::new(&budget, &token, &token);
                let output = crate::optimize(plan, &config).unwrap();
                (output, budget)
            })
            .unwrap()
            .join()
            .unwrap();
        let UnifiedPlan::Query(query) = output.as_ref() else {
            panic!("query")
        };
        let RelationalPlan::QueryBlock(block) = &query.root else {
            panic!("block")
        };
        let mut source = block.from.as_ref().unwrap();
        for i in (1..=depth).rev() {
            let SourcePlan::Join { left, right, .. } = source else {
                panic!("join")
            };
            let (next, leaf) = if nested_right {
                (right, left)
            } else {
                (left, right)
            };
            let SourcePlan::Table { qualifier, .. } = &**leaf else {
                panic!("table")
            };
            assert_eq!(qualifier, &format!("t{i}"));
            source = next;
        }
        assert!(matches!(source, SourcePlan::Table { qualifier, .. } if qualifier == "t0"));
        assert!(budget.peak() > 0);
        drop(output);
        assert_eq!(budget.used(), 0);
    }
}
