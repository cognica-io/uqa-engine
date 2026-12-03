//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_execution::query::cte::context::QueryOutputRewriter;
use uqa_execution::query::sources::build_join_operator_with_ctes;
use uqa_sql::{plan::RelationalPlan, ScalarExpr};

const FUNCTION: &str = "unnest(ARRAY['seed'::text]) AS f(v)";
const ORDINALITY: &str = "unnest(ARRAY['seed'::text]) WITH ORDINALITY AS f(v,n)";
const ZIPPED: &str =
    "ROWS FROM (unnest(ARRAY['seed'::text]), generate_series(1,2)) WITH ORDINALITY AS f(v,n,i)";
const LATERAL: &str =
    "(VALUES (1)) AS t(n) CROSS JOIN LATERAL unnest(ARRAY['seed'::text || t.n::text]) AS f(v)";
const ROUTINE: &str = "source_rows() WITH ORDINALITY AS f(v,n)";
const RUNTIME_HOST: &str = "runtime_result() WITH ORDINALITY AS f(v,n)";

fn function_source_with_large_output_name(from: &str) -> uqa_sql::plan::SourcePlan {
    let sql = format!("SELECT * FROM {from}");
    let UnifiedPlan::Query(query) = UnifiedPlan::lower(uqa_sql::compile(&sql).unwrap().remove(0))
    else {
        panic!("query")
    };
    let RelationalPlan::QueryBlock(block) = query.root else {
        panic!("query block")
    };
    let mut source = block.from.unwrap();
    let (uqa_sql::plan::SourcePlan::FunctionGroup { column_aliases, .. }
    | uqa_sql::plan::SourcePlan::Function { column_aliases, .. }) = &mut source
    else {
        panic!("expected a table-function source")
    };
    column_aliases[0] = "x".repeat(4 << 20);
    source
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn function_output_names_belong_to_the_last_schema_reader(
    #[case] provider: Provider,
    #[values(ZIPPED, ORDINALITY, ROUTINE, RUNTIME_HOST)] from: &str,
) {
    let directory = tempfile::tempdir().unwrap();
    let engine = provider.open(&directory.path().join("rows-from.db"));
    engine
        .sql(
            "CREATE FUNCTION source_rows() RETURNS SETOF integer LANGUAGE SQL AS 'SELECT 1'",
            &[],
        )
        .unwrap();
    if from == RUNTIME_HOST {
        engine
            .register_table_function_with_options(
                "runtime_result",
                crate::SQLFunctionOptions::read_only(crate::SQLFunctionVolatility::Volatile),
                |_arguments: &[Value]| {
                    Ok(crate::SQLTableFunctionResult::new(
                        ["runtime_column"],
                        vec![vec![Value::Int(1)]],
                    ))
                },
            )
            .unwrap();
    }
    let source = function_source_with_large_output_name(from);
    let context = engine.source_execution_context();
    let mut scope = crate::capabilities::query_scope::new_for_statement(&engine, None).unwrap();
    let retention = engine.query_retention_control().unwrap();
    let memory = retention.memory();
    let baseline = memory.used();
    let mut build =
        || build_join_operator_with_ctes(&context, &source, &[], &mut scope, None, None);
    let occupied = memory.reserve(memory.available() - (64 << 10)).unwrap();
    let mut result = None;
    let allocations = allocation_counter::measure(|| result = Some(build()));
    let error = result.unwrap().err();
    assert_eq!(
        error.as_ref().and_then(uqa_sql::SQLError::sqlstate),
        Some("53200"),
        "{provider:?}: {allocations:?}"
    );
    assert!(
        allocations.bytes_total < 256 << 10,
        "{provider:?}: {allocations:?}"
    );
    assert_eq!(memory.used(), baseline + occupied.bytes());
    drop(occupied);
    for token in [
        retention.cancellation(),
        engine.query_runtime_view().cancellation,
    ] {
        token.cancel();
        assert_eq!(build().err().unwrap().sqlstate(), Some("57014"));
        assert_eq!(memory.used(), baseline);
        token.reset();
    }
    let mut operator = build().unwrap();
    let schema = operator.row_schema().clone();
    assert_eq!(schema.public_name(0).unwrap().len(), 4 << 20);
    assert_eq!(schema.qualified_slot("f", "n"), Some(1));
    operator.close().unwrap();
    drop(operator);
    assert!(memory.used() >= baseline + (4 << 20));
    drop(schema);
    assert_eq!(memory.used(), baseline);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn deferred_function_first_pull_admits_result_names(
    #[case] provider: Provider,
    #[values(ORDINALITY, ROUTINE)] from: &str,
) {
    let directory = tempfile::tempdir().unwrap();
    let engine = provider.open(&directory.path().join("first-pull.db"));
    engine
        .sql(
            "CREATE FUNCTION source_rows() RETURNS SETOF integer LANGUAGE SQL AS 'SELECT 1'",
            &[],
        )
        .unwrap();
    let source = function_source_with_large_output_name(from);
    let context = engine.source_execution_context();
    let mut scope = crate::capabilities::query_scope::new_for_statement(&engine, None).unwrap();
    let retention = engine.query_retention_control().unwrap();
    let memory = retention.memory();
    let cold = memory.used();
    let mut open = || {
        let mut operator =
            build_join_operator_with_ctes(&context, &source, &[], &mut scope, None, None).unwrap();
        operator.open().unwrap();
        operator
    };
    let demand = std::num::NonZeroUsize::MIN;
    let mut operator = open();
    let first = operator
        .next_with_demand(demand)
        .unwrap()
        .unwrap()
        .into_owned_rows();
    let value = if from == ROUTINE {
        Value::Int(1)
    } else {
        Value::Str("seed".into())
    };
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].physical_value_at(0), Some(&value));
    assert_eq!(first[0].physical_value_at(1), Some(&Value::Int(1)));
    assert!(operator.next_with_demand(demand).unwrap().is_none());
    operator.close().unwrap();
    drop(operator);
    drop(first);
    // The session retains a SQL routine's analyzed body across otherwise independent scans.
    let baseline = memory.used();
    let mut operator = open();
    let occupied = memory.reserve(memory.available() - (64 << 10)).unwrap();
    let mut error = None;
    let allocation = allocation_counter::measure(|| {
        error = operator.next_with_demand(demand).err();
    });
    assert!(
        matches!(&error, Some(uqa_execution::ExecError::SQL(error)) if error.sqlstate() == Some("53200")),
        "{provider:?} {from}: {error:?}, {allocation:?}"
    );
    assert!(
        allocation.bytes_total < 256 << 10,
        "{provider:?} {from}: {allocation:?}"
    );
    operator.close().unwrap();
    drop(operator);
    drop(occupied);
    assert_eq!(memory.used(), baseline);
    for token in [
        retention.cancellation(),
        engine.query_runtime_view().cancellation,
    ] {
        let mut operator = open();
        token.cancel();
        let error = operator.next_with_demand(demand).err();
        assert!(
            matches!(error, Some(uqa_execution::ExecError::SQL(error)) if error.sqlstate() == Some("57014"))
        );
        operator.close().unwrap();
        drop(operator);
        token.reset();
        assert_eq!(memory.used(), baseline);
    }
    if from == ROUTINE {
        assert!(baseline > cold);
        engine.invalidate_prepared_analysis();
    }
    assert_eq!(memory.used(), cold);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn function_sources_admit_arguments_before_capture(
    #[case] provider: Provider,
    #[values(FUNCTION, ORDINALITY, ZIPPED, LATERAL)] from: &str,
) {
    let directory = tempfile::tempdir().unwrap();
    let engine = provider.open(&directory.path().join("function-source.db"));
    let sql = format!("SELECT * FROM {from}");
    let UnifiedPlan::Query(mut query) =
        UnifiedPlan::lower(uqa_sql::compile(&sql).unwrap().remove(0))
    else {
        panic!("query")
    };
    let mut replaced = 0;
    query.rewrite_scalar_expressions(&mut |expression| {
        if matches!(expression, ScalarExpr::Literal(Value::Str(value)) if value == "seed") {
            *expression = ScalarExpr::Literal(Value::Str("x".repeat(4 << 20)));
            replaced += 1;
        }
    });
    assert_eq!(replaced, 1);
    let RelationalPlan::QueryBlock(block) = &query.root else {
        panic!("query block")
    };
    let source = block.from.as_ref().unwrap();
    let context = engine.source_execution_context();
    let mut scope = crate::capabilities::query_scope::new_for_statement(&engine, None).unwrap();
    let retention = engine.query_retention_control().unwrap();
    let memory = retention.memory();
    let baseline = memory.used();
    let mut build = || build_join_operator_with_ctes(&context, source, &[], &mut scope, None, None);
    let occupied = memory.reserve(memory.available() - (64 << 10)).unwrap();
    let mut result = None;
    let allocation = allocation_counter::measure(|| result = Some(build()));
    let error = result.unwrap().err();
    assert_eq!(
        error.as_ref().and_then(uqa_sql::SQLError::sqlstate),
        Some("53200"),
        "{provider:?} {from}: {error:?}, {allocation:?}"
    );
    assert!(
        allocation.bytes_total < 256 << 10,
        "{provider:?} {from}: {allocation:?}"
    );
    assert_eq!(memory.used(), baseline + occupied.bytes());
    drop(occupied);
    for token in [
        retention.cancellation(),
        engine.query_runtime_view().cancellation,
    ] {
        token.cancel();
        assert_eq!(build().err().unwrap().sqlstate(), Some("57014"));
        assert_eq!(memory.used(), baseline);
        token.reset();
    }
    let mut operator = build().unwrap();
    assert!(memory.used() >= baseline + (4 << 20), "{provider:?} {from}");
    operator.open().unwrap();
    assert!(operator.next().unwrap().is_some());
    operator.close().unwrap();
    drop(operator);
    assert_eq!(memory.used(), baseline);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn native_owned_source_optimization_preserves_input_allocations(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let engine = provider.open(&directory.path().join("source-ownership.db"));
    engine.sql("SELECT 1", &[]).unwrap();
    let UnifiedPlan::Query(mut query) =
        UnifiedPlan::lower(uqa_sql::compile("VALUES ($1)").unwrap().remove(0))
    else {
        panic!("query")
    };
    let RelationalPlan::Values { rows, .. } = &mut query.root else {
        panic!("values")
    };
    rows.resize_with(8192, || vec![ScalarExpr::Param(1)]);
    let retention = engine.query_retention_control().unwrap();
    let memory = retention.memory();
    let baseline = memory.used();
    let control = uqa_core::memory::ProductionControl::new(
        memory,
        retention.cancellation(),
        retention.cancellation(),
    );
    let query = query.copy_for_rewrite(&control).unwrap();
    let RelationalPlan::Values { rows, .. } = &query.root else {
        panic!("values")
    };
    let pointer = rows.as_ptr();
    let row_pointers: Vec<_> = rows.iter().map(Vec::as_ptr).collect();
    let occupied = memory.reserve(memory.available() - 64 * 1024).unwrap();
    let mut output = None;
    let allocation = allocation_counter::measure(|| {
        output = Some(engine.optimize_retained_query(query, &control).unwrap());
    });
    assert!(
        allocation.bytes_total < 16 * 1024,
        "{provider:?}: {allocation:?}"
    );
    let output = output.unwrap();
    let RelationalPlan::Values { rows, .. } = &output.root else {
        panic!("values")
    };
    assert_eq!(rows.as_ptr(), pointer);
    assert_eq!(rows.len(), row_pointers.len());
    for (row, pointer) in rows.iter().zip(row_pointers) {
        assert_eq!(row.as_ptr(), pointer);
        assert_eq!(row, &[ScalarExpr::Param(1)]);
    }
    drop(output);
    drop(occupied);
    assert_eq!(memory.used(), baseline);
    engine.close().unwrap();
    drop(engine);
    assert_eq!(memory.used(), 0);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn native_borrowed_source_optimization_preserves_private_destinations(#[case] provider: Provider) {
    use uqa_execution::schema::ctas::TableAsQuerySource;
    let directory = tempfile::tempdir().unwrap();
    let engine = provider.open(&directory.path().join("borrowed-source.db"));
    let UnifiedPlan::Query(mut query) = UnifiedPlan::lower(
        uqa_sql::compile("VALUES ($1), ($2), ($3)")
            .unwrap()
            .remove(0),
    ) else {
        panic!("query")
    };
    let RelationalPlan::Values { rows: original, .. } = &query.root else {
        panic!("values")
    };
    let output = TableAsQuerySource::optimize(&engine, &query).unwrap();
    let RelationalPlan::Values { rows, .. } = &output.root else {
        panic!("values")
    };
    assert_eq!(rows, original);
    assert_ne!(rows.as_ptr(), original.as_ptr());
    for (row, input) in rows.iter().zip(original) {
        assert_ne!(row.as_ptr(), input.as_ptr());
    }
    query.rewrite_scalar_expressions(&mut |expression| {
        if matches!(expression, ScalarExpr::Param(1)) {
            *expression = ScalarExpr::Literal(Value::Null);
        }
    });
    assert_eq!(rows[0], [ScalarExpr::Param(1)]);
    drop(output);
    let output = TableAsQuerySource::optimize(&engine, &query).unwrap();
    let RelationalPlan::Values { rows, .. } = &output.root else {
        panic!("values")
    };
    let RelationalPlan::Values { rows: original, .. } = &query.root else {
        panic!("values");
    };
    assert_eq!(rows, original);
    engine.close().unwrap();
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn filtered_lateral_source_retains_one_specialized_body(
    #[case] provider: Provider,
    #[values("", "::text")] cast: &str,
) {
    let directory = tempfile::tempdir().unwrap();
    let engine = provider.open(&directory.path().join("lateral-source.db"));
    let payload = "x".repeat(2 << 20);
    let sql = format!("SELECT * FROM (VALUES(7)) l(n) CROSS JOIN LATERAL (SELECT v.id AS k, '{payload}'{cast} AS payload, l.n AS outer_n FROM (VALUES(1),(2)) v(id)) q WHERE q.k=2");
    let UnifiedPlan::Query(mut query) =
        UnifiedPlan::lower(uqa_sql::compile(&sql).unwrap().remove(0))
    else {
        panic!("query")
    };
    let RelationalPlan::QueryBlock(block) = &mut query.root else {
        panic!("query block")
    };
    let source = block.from.as_ref().unwrap();
    let predicate = block.r#where.take().unwrap();
    let uqa_sql::plan::SourcePlan::Join { right, .. } = source else {
        panic!("join")
    };
    let uqa_sql::plan::SourcePlan::Subquery {
        body,
        column_aliases,
        ..
    } = right.as_ref()
    else {
        panic!("lateral subquery")
    };
    assert!(engine
        .push_derived_output_filter(body, "q", &predicate, Some(column_aliases))
        .unwrap()
        .is_some());
    let filters =
        uqa_sql::plan::source_projection::QualifierFilters::from([("q".into(), vec![predicate])]);
    let context = engine.source_execution_context();
    let mut scope = crate::capabilities::query_scope::new_for_statement(&engine, None).unwrap();
    let resources = engine.query_retention_control().unwrap();
    let memory = resources.memory();
    let baseline = memory.used();
    // One payload plus space for its schema and predicates. A second retained copy exceeds this allowance.
    let occupied = memory
        .reserve(memory.available() - payload.len() - (512 << 10))
        .unwrap();
    let mut operator =
        build_join_operator_with_ctes(&context, source, &[], &mut scope, None, Some(&filters))
            .unwrap();
    drop(occupied);
    let key = operator.row_schema().qualified_slot("q", "k").unwrap();
    let text = operator
        .row_schema()
        .qualified_slot("q", "payload")
        .unwrap();
    let outer = operator
        .row_schema()
        .qualified_slot("q", "outer_n")
        .unwrap();
    operator.open().unwrap();
    let rows = operator.next().unwrap().unwrap().rows;
    assert_eq!(rows.len(), 1);
    let values = rows.into_iter().next().unwrap().into_physical_values();
    assert_eq!(values.get(key), Some(&Value::Int(2)));
    assert_eq!(values.get(outer), Some(&Value::Int(7)));
    assert_eq!(values.get(text), Some(&Value::Str(payload)));
    assert!(operator.next().unwrap().is_none());
    operator.close().unwrap();
    drop(operator);
    assert_eq!(memory.used(), baseline);
}
