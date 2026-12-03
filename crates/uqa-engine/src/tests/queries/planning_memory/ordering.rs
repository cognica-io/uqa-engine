//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use std::sync::Arc;
use uqa_execution::{query::relational::limit::attach_order_limit, RowSchema, TableScan};
use uqa_sql::{plan::RelationalPlan, ScalarExpr};

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn locking_projections_admit_their_targets_before_copying(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let engine = provider.open(&directory.path().join("lock-projection.db"));
    engine
        .sql("CREATE TABLE t(n integer PRIMARY KEY)", &[])
        .unwrap();
    engine.sql("INSERT INTO t VALUES (2), (1)", &[]).unwrap();
    let context = engine.relational_context();
    let scope = crate::capabilities::query_scope::new_for_current_routine(&engine).unwrap();
    let resources = engine.query_retention_control().unwrap();
    let memory = resources.memory();
    for sql in [
        "SELECT 'label' AS label FROM t LIMIT 1 FOR UPDATE",
        "SELECT 'label' AS label FROM t ORDER BY n LIMIT 1 FOR UPDATE",
    ] {
        let UnifiedPlan::Query(mut query) =
            UnifiedPlan::lower(uqa_sql::compile(sql).unwrap().remove(0))
        else {
            panic!("expected SELECT");
        };
        let RelationalPlan::QueryBlock(block) = &mut query.root else {
            panic!("expected query block");
        };
        block.projections[0].expr = ScalarExpr::Literal(Value::Str("x".repeat(4 << 20)));
        let input = TableScan::from_physical_rows(
            RowSchema::with_types(vec!["n".into()], vec![Some(uqa_sql::ColumnType::Integer)]),
            Vec::new(),
        );
        let baseline = memory.used();
        let occupied = memory.reserve(memory.available() - (64 << 10)).unwrap();
        let mut result = None;
        let allocations = allocation_counter::measure(|| {
            result = Some(uqa_execution::query::relational::build_relational_operator(
                context,
                Box::new(input),
                None,
                block,
                &[],
                &scope,
                context.runtime,
            ));
        });
        assert_eq!(result.unwrap().err().unwrap().sqlstate(), Some("53200"));
        assert!(
            allocations.bytes_total < 256 << 10,
            "{provider:?}: {sql}: {allocations:?}"
        );
        drop(occupied);
        assert_eq!(memory.used(), baseline);
        let result = engine.sql(sql, &[]).unwrap();
        assert_eq!(result.rows.len(), 1);
        assert_eq!(result.value_at(0, 0), Some(&Value::Str("label".into())));
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn set_expansion_admits_large_arguments_before_copy_and_retires_them_with_the_operator(
    #[case] provider: Provider,
) {
    let directory = tempfile::tempdir().unwrap();
    let engine = provider.open(&directory.path().join("set-target.db"));
    let scope = crate::capabilities::query_scope::new_for_current_routine(&engine).unwrap();
    let context = engine.relational_context();
    let storage = engine.query_retention_control().unwrap();
    let memory = storage.memory();
    let baseline = memory.used();
    for sql in [
        "SELECT unnest(ARRAY['seed'::text]) AS label",
        "SELECT unnest(ARRAY['seed'::text]) AS label ORDER BY label",
        "SELECT unnest(ARRAY['seed'::text]) AS label, count(*) AS tally GROUP BY label ORDER BY label",
    ] {
        let UnifiedPlan::Query(mut query) =
            UnifiedPlan::lower(uqa_sql::compile(sql).unwrap().remove(0))
        else {
            panic!("query")
        };
        let RelationalPlan::QueryBlock(block) = &mut query.root else {
            panic!("query block")
        };
        let mut literals = 0;
        block.projections[0].expr.visit_mut(&mut |node| {
            if matches!(node, ScalarExpr::Literal(Value::Str(value)) if value == "seed") {
                *node = ScalarExpr::Literal(Value::Str("x".repeat(4 << 20)));
                literals += 1;
            }
        });
        assert_eq!(literals, 1);
        let build = || {
            uqa_execution::query::relational::build_relational_operator(
                context,
                Box::new(TableScan::from_physical_rows(
                    RowSchema::default(),
                    Vec::new(),
                )),
                None,
                block,
                &[],
                &scope,
                context.runtime,
            )
        };
        let occupied = memory.reserve(memory.available() - (64 << 10)).unwrap();
        let mut result = None;
        let measured = allocation_counter::measure(|| result = Some(build()));
        let error = result
            .unwrap()
            .err()
            .expect("set argument exceeds planning memory");
        assert_eq!(error.sqlstate(), Some("53200"), "{provider:?}: {sql}");
        assert!(
            measured.bytes_total < 256 << 10,
            "{provider:?}: {sql}: {measured:?}"
        );
        assert_eq!(memory.used(), baseline + occupied.bytes());
        drop(occupied);
        let (operator, _) = build().unwrap();
        assert!(memory.used() >= baseline + (4 << 20), "{provider:?}: {sql}");
        drop(operator);
        assert_eq!(memory.used(), baseline);
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn grouped_and_wildcard_order_borrow_the_applied_predicate(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let engine = provider.open(&directory.path().join("aggregate-order.db"));
    let scope = crate::capabilities::query_scope::new_for_current_routine(&engine).unwrap();
    let context = engine.relational_context();
    let storage = engine.query_retention_control().unwrap();
    let memory = storage.memory();
    let baseline = memory.used();
    let mut measured = Vec::new();
    for sql in [
        "SELECT * FROM t WHERE n = 3 ORDER BY n FETCH FIRST ROW WITH TIES",
        "SELECT count(*) AS k FROM t WHERE n = 3 ORDER BY max(n) FETCH FIRST ROW WITH TIES",
        "SELECT count(*) AS k FROM t WHERE n = 3 GROUP BY n ORDER BY max(n) FETCH FIRST ROW WITH TIES",
    ] {
        let UnifiedPlan::Query(mut query) =
            UnifiedPlan::lower(uqa_sql::compile(sql).unwrap().remove(0))
        else {
            panic!("query")
        };
        let RelationalPlan::QueryBlock(block) = &mut query.root else {
            panic!("query block")
        };
        // The input has already applied WHERE. Aggregate and ordering own the remaining clauses.
        block.r#where = Some(ScalarExpr::IsNull {
            expr: Box::new(ScalarExpr::Literal(Value::Str("p".repeat(4 << 20)))), negated: true,
        });
        let input = TableScan::from_physical_rows(
            RowSchema::with_types(vec!["n".into()], vec![Some(uqa_sql::ColumnType::Integer)]),
            Vec::new(),
        );
        let occupied = memory.reserve(memory.available() - (64 << 10)).unwrap();
        let mut result = None;
        let allocation = allocation_counter::measure(|| {
            result = Some(uqa_execution::query::relational::build_relational_operator(
                context,
                Box::new(input),
                None,
                block,
                &[],
                &scope,
                context.runtime,
            ));
        });
        let (operator, _) = result.unwrap().unwrap();
        drop(operator);
        drop(occupied);
        assert_eq!(memory.used(), baseline);
        measured.push((sql, allocation.bytes_total));
    }
    assert!(
        measured.iter().all(|(_, actual)| *actual < 256 << 10),
        "{provider:?}: {measured:?}"
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn unchanged_grouping_borrows_unused_window_definitions(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let engine = provider.open(&directory.path().join("grouped-window.db"));
    let scope = crate::capabilities::query_scope::new_for_current_routine(&engine).unwrap();
    let context = engine.relational_context();
    let storage = engine.query_retention_control().unwrap();
    let memory = storage.memory();
    let UnifiedPlan::Query(mut query) = UnifiedPlan::lower(
        uqa_sql::compile("SELECT n, count(*) FROM t GROUP BY n WINDOW unused AS ()")
            .unwrap()
            .remove(0),
    ) else {
        panic!("query")
    };
    let RelationalPlan::QueryBlock(block) = &mut query.root else {
        panic!("query block")
    };
    block.windows[0].name = Some("w".repeat(4 << 20));
    let input = TableScan::from_physical_rows(
        RowSchema::with_types(vec!["n".into()], vec![Some(uqa_sql::ColumnType::Integer)]),
        Vec::new(),
    );
    let baseline = memory.used();
    let occupied = memory.reserve(memory.available() - (64 << 10)).unwrap();
    let mut result = None;
    let allocations = allocation_counter::measure(|| {
        result = Some(uqa_execution::query::relational::build_relational_operator(
            context,
            Box::new(input),
            None,
            block,
            &[],
            &scope,
            context.runtime,
        ));
    });
    let (operator, _) = result.unwrap().unwrap();
    assert!(
        allocations.bytes_total < 256 << 10,
        "{provider:?}: {allocations:?}"
    );
    drop(operator);
    drop(occupied);
    assert_eq!(memory.used(), baseline);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn cursor_order_analysis_borrows_unselected_outputs(#[case] provider: Provider) {
    use uqa_execution::query::statement::directional_support::query_plan_backward_scan_support;
    let directory = tempfile::tempdir().unwrap();
    let engine = provider.open(&directory.path().join("cursor-order.db"));
    engine
        .sql("CREATE TABLE cursor_order (n integer)", &[])
        .unwrap();
    let scope = crate::capabilities::query_scope::new_for_current_routine(&engine).unwrap();
    let resources = engine
        .cte_execution_context()
        .production_resources()
        .unwrap();
    let control = resources.control();
    let storage = engine.query_retention_control().unwrap();
    let memory = storage.memory();
    let baseline = memory.used();
    let mut measured = Vec::new();
    for select in ["n", "cursor_order.*"] {
        let sql = format!("SELECT {select}, 'x' AS unused FROM cursor_order ORDER BY 1");
        let UnifiedPlan::Query(mut query) =
            UnifiedPlan::lower(uqa_sql::compile(&sql).unwrap().remove(0))
        else {
            panic!("query")
        };
        let RelationalPlan::QueryBlock(block) = &mut query.root else {
            panic!("query block")
        };
        block.projections[1].expr = ScalarExpr::Literal(Value::Str("p".repeat(4 << 20)));
        let occupied = memory.reserve(memory.available() - (64 << 10)).unwrap();
        let mut result = None;
        let allocation = allocation_counter::measure(|| {
            result = Some(query_plan_backward_scan_support(
                &engine,
                &engine,
                &query,
                &[],
                &scope,
                control,
            ));
        });
        assert_eq!(
            result.unwrap().unwrap(),
            uqa_execution::BackwardScanSupport::Native
        );
        drop(occupied);
        assert_eq!(memory.used(), baseline);
        measured.push((select, allocation.bytes_total));
    }
    assert!(
        measured.iter().all(|(_, actual)| *actual < 256 << 10),
        "{provider:?}: {measured:?}"
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn native_ordered_slice_rejects_oversized_keys_before_copying(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let engine = provider.open(&directory.path().join("ordering-memory.db"));
    let scope = crate::capabilities::query_scope::new_for_current_routine(&engine).unwrap();
    let context = engine.relational_context();
    let evaluator = context.evaluator(&[], &scope).unwrap();
    let resources = engine.query_retention_control().unwrap();
    let memory = resources.memory();
    let UnifiedPlan::Query(mut query) = UnifiedPlan::lower(
        uqa_sql::compile("SELECT 1 ORDER BY 1 FETCH FIRST 2 ROWS WITH TIES")
            .unwrap()
            .remove(0),
    ) else {
        panic!("query")
    };
    let RelationalPlan::QueryBlock(block) = &mut query.root else {
        panic!("query block")
    };
    let bytes = 4 << 20;
    block.order_by[0].expr = ScalarExpr::Literal(Value::Str("s".repeat(bytes)));
    let schema = RowSchema::new(vec!["v".into()]);
    let attach = || {
        attach_order_limit(
            Box::new(TableScan::from_physical_rows(schema.clone(), Vec::new())),
            block,
            &[],
            context,
            &[],
            &scope,
            context.runtime,
            Arc::clone(&evaluator),
            None,
        )
    };
    let before = memory.used();
    let occupied = memory.reserve(memory.available() - (64 << 10)).unwrap();
    let mut rejected = None;
    let allocated = allocation_counter::measure(|| rejected = Some(attach()));
    let error = rejected
        .unwrap()
        .err()
        .expect("ORDER BY keys exceeded the available planning memory");
    assert_eq!(error.sqlstate(), Some("53200"), "{provider:?}: {error}");
    assert!(
        allocated.bytes_total < 256 << 10,
        "{provider:?}: {allocated:?}"
    );
    assert_eq!(memory.used(), before + occupied.bytes());
    drop(occupied);
    let operator = attach().unwrap();
    assert!(memory.used() >= before + bytes, "{provider:?}");
    drop(operator);
    assert_eq!(memory.used(), before);
    drop((evaluator, scope));
    let result = engine
        .sql(
            "SELECT v FROM (VALUES (2), (1)) AS t(v) ORDER BY v FETCH FIRST ROW WITH TIES",
            &[],
        )
        .unwrap();
    assert_eq!(result.value_at(0, 0), Some(&Value::Int(1)));
    assert_eq!(result.rows.len(), 1);
    drop(result);
    engine.close().unwrap();
    drop(engine);
    assert_eq!(memory.used(), 0);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn streaming_order_borrows_an_unrelated_predicate(#[case] provider: Provider) {
    check_ordering_predicate(provider, false);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn hidden_order_target_borrows_an_unrelated_predicate(#[case] provider: Provider) {
    check_ordering_predicate(provider, true);
}

fn check_ordering_predicate(provider: Provider, hidden: bool) {
    use uqa_execution::query::relational::ordering::{
        attach_final_projection_order, FinalProjectionExecution,
    };
    let directory = tempfile::tempdir().unwrap();
    let engine = provider.open(&directory.path().join("streaming-order.db"));
    let mut scope = crate::capabilities::query_scope::new_for_current_routine(&engine).unwrap();
    if !hidden {
        scope.enable_command_progress_streaming();
    }
    let context = engine.relational_context();
    let evaluator = context.evaluator(&[], &scope).unwrap();
    let resources = engine.query_retention_control().unwrap();
    let memory = resources.memory();
    let UnifiedPlan::Query(mut query) = UnifiedPlan::lower(
        uqa_sql::compile(if hidden {
            "SELECT n FROM t WHERE n = 'x' ORDER BY n || '!' FETCH FIRST ROW WITH TIES"
        } else {
            "SELECT n FROM t WHERE n = 'x' ORDER BY n LIMIT 1"
        })
        .unwrap()
        .remove(0),
    ) else {
        panic!("query")
    };
    let RelationalPlan::QueryBlock(block) = &mut query.root else {
        panic!("query block")
    };
    // Predicate execution belongs to the input. The ordering stage only reads its own clauses.
    let Some(ScalarExpr::Binary { rhs, .. }) = block.r#where.as_mut() else {
        panic!("comparison predicate")
    };
    **rhs = ScalarExpr::Literal(Value::Str("p".repeat(4 << 20)));
    let input = TableScan::from_physical_rows(
        RowSchema::with_types(vec!["n".into()], vec![Some(uqa_sql::ColumnType::Text)]),
        Vec::new(),
    );
    let output = vec![("n".into(), ScalarExpr::Column("n".into()))];
    let projections = vec![(
        uqa_execution::ProjectionTarget::Column("n".into()),
        ScalarExpr::Column("n".into()),
    )];
    let baseline = memory.used();
    let occupied = memory.reserve(memory.available() - (64 << 10)).unwrap();
    let mut result = None;
    let allocation = allocation_counter::measure(|| {
        result = Some(if hidden {
            uqa_execution::query::relational::build_relational_operator(
                context,
                Box::new(input),
                None,
                block,
                &[],
                &scope,
                context.runtime,
            )
            .map(|(operator, _)| operator)
        } else {
            attach_final_projection_order(
                Box::new(input),
                (block, &output),
                projections,
                FinalProjectionExecution {
                    context,
                    params: &[],
                    ctes: &scope,
                    runtime: context.runtime,
                    evaluator: Arc::clone(&evaluator),
                },
            )
        });
    });
    let operator = result.unwrap().unwrap();
    assert!(
        allocation.bytes_total < 256 << 10,
        "{provider:?}: {allocation:?}"
    );
    drop(operator);
    drop(occupied);
    assert_eq!(memory.used(), baseline);
}
