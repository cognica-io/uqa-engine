//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::{AggregateExecutor, Batch, ProjectedRow, ProjectedValueSlot};
use uqa_sql::plan::RelationalPlan;

#[test]
fn native_aggregate_shares_the_output_schema_and_admits_both_boxes() {
    use crate::aggregation::PhysicalAggregateExecutor;
    use crate::{HashAggregate, TableScan};
    use std::cell::Cell;
    use uqa_core::memory::{MemoryBudget, ProductionControl};
    use uqa_core::CancellationToken;

    let uqa_sql::Statement::Select(select) =
        uqa_sql::compile("SELECT count(*) AS n").unwrap().remove(0)
    else {
        panic!("expected SELECT")
    };
    let RelationalPlan::QueryBlock(statement) = QueryPlan::lower(*select).root else {
        panic!("expected query block")
    };
    let memory = MemoryBudget::new(1 << 20);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&memory, &token, &token);
    let output = RowSchema::with_column_metadata_with_control(
        None,
        [("n", Some(&ColumnType::BigInteger), None)],
        &control,
    )
    .unwrap();
    let retained = memory.used();
    let wrappers = size_of::<HashAggregate<'_>>() + size_of::<PhysicalAggregateExecutor<'_>>();
    let calls = Cell::new(0);
    let build = || {
        let input = RowSchema::default();
        let source = TableScan::from_physical_rows(input.clone(), Vec::new());
        HashAggregate::with_native_executor(Box::new(source), output.clone(), &control, |schema| {
            calls.set(calls.get() + 1);
            assert!(schema.shares_index(&output));
            PhysicalAggregateExecutor::new(
                Arc::new(Context::default()),
                &statement,
                &[],
                input,
                schema,
                1 << 20,
            )
        })
    };
    let short = memory.reserve(memory.available() - (wrappers - 1)).unwrap();
    assert_eq!(build().err().unwrap().sqlstate(), Some("53200"));
    assert_eq!(calls.get(), 0);
    drop(short);
    let occupied = memory.reserve(memory.available() - wrappers).unwrap();
    let mut operator = build().unwrap();
    assert_eq!(calls.get(), 1);
    assert_eq!(memory.available(), 0);
    assert!(operator.row_schema().shares_index(&output));
    operator.open().unwrap();
    let batch = operator.next().unwrap().unwrap();
    assert!(batch.schema.shares_index(&output));
    assert!(operator.next().unwrap().is_none());
    operator.close().unwrap();
    drop(operator);
    drop(occupied);
    assert_eq!(memory.used(), retained);
    drop(output);
    assert_eq!(memory.used(), retained);
    assert_eq!(batch.into_result_rows()[0].get("n"), Some(&Value::Int(0)));
    assert_eq!(memory.used(), 0);
}

#[test]
fn aggregate_cast_boundaries_keep_postgresql_integer_overflow_in_borrowed_and_owned_rows() {
    let schema = RowSchema::with_types(
        vec!["price".into(), "quantity".into()],
        vec![Some(ColumnType::Integer); 2],
    );
    let fields = [&Value::Int(2_147_483_647), &Value::Int(2)];
    let slots = [ProjectedValueSlot::Field(0), ProjectedValueSlot::Field(1)];
    for sql in [
        "SELECT SUM((price*quantity)::bigint) AS total FROM t",
        "SELECT SUM(DISTINCT (price*quantity)::bigint) AS total FROM t",
    ] {
        let uqa_sql::Statement::Select(select) = uqa_sql::compile(sql).unwrap().remove(0) else {
            panic!("expected SELECT")
        };
        let RelationalPlan::QueryBlock(statement) = QueryPlan::lower(*select).root else {
            panic!("expected query block")
        };
        for borrowed in [false, true] {
            let mut executor = crate::aggregation::PhysicalAggregateExecutor::new(
                Arc::new(Context::default()),
                &statement,
                &[],
                schema.clone(),
                RowSchema::new(vec!["total".into()]),
                1 << 20,
            )
            .unwrap();
            if borrowed && !executor.supports_projected_rows() {
                continue;
            }
            let result = if borrowed {
                executor.consume_projected_row(&ProjectedRow::new(&schema, &slots, &fields, &[]))
            } else {
                executor.consume(Batch::from_physical_rows(
                    schema.clone(),
                    vec![PhysicalRow::from_values(vec![
                        Value::Int(2_147_483_647),
                        Value::Int(2),
                    ])],
                ))
            }
            .and_then(|()| executor.finish().map(|_| ()));
            // PostgreSQL 18.6 raises 22003 before the outer BIGINT cast and before SUM observes the overflowing product.
            let error = result.expect_err("int4 product must overflow before casting");
            assert!(
                error.to_string().contains("integer out of range"),
                "{sql}: {error}"
            );
        }
    }
}
