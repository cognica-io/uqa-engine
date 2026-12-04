//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::catalog::test_support::NoRoutines;
use crate::physical::run_to_rows;
use crate::query::ordering::identity_order_columns;
use crate::query::relational::limit::resolved_sort_keys;
use crate::query::relational::ordering::prepare_deferred_order_projection;
use crate::relational::WindowSpec;
use crate::{ColumnSelection, Limit, PhysicalOperator, Project, Sort, Window, WindowKind};
use uqa_core::Value;
use uqa_sql::plan::{QueryPlan, RelationalPlan};

struct NoSetFunctions;

impl uqa_sql::FunctionTypeResolver for NoSetFunctions {
    fn resolve_function_type(
        &self,
        _: &str,
        _: Option<&uqa_sql::ast::FunctionBinding>,
        _: &[Option<String>],
        _: &[Option<uqa_sql::ColumnType>],
        _: bool,
    ) -> Result<Option<uqa_sql::ColumnType>, SQLError> {
        Ok(None)
    }
}

impl uqa_sql::routines::RoutineResolution for NoSetFunctions {}

impl uqa_sql::plan::AggregateClassifier for NoSetFunctions {
    fn is_registered_aggregate(&self, _: &str) -> bool {
        false
    }
}

#[test]
fn aggregate_output_schema_admits_names_and_keeps_positional_types() {
    use uqa_core::memory::{MemoryBudget, ProductionControl};
    use uqa_core::CancellationToken;
    use uqa_sql::ColumnType;

    let evaluator = crate::relational::DefaultExpressionEvaluator::shared(Vec::new());
    let input = RowSchema::with_types(vec!["key".into()], vec![Some(ColumnType::Integer)]);
    let mut projections: Vec<_> = ["key", "absent"]
        .into_iter()
        .map(|name| ProjectionPlan {
            expr: ScalarExpr::Column(name.into()),
            alias: Some("same".into()),
        })
        .collect();
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let memory = MemoryBudget::new(64 << 10);
    let control = ProductionControl::new(&memory, &original, &invoking);
    let build = |targets: &[ProjectionPlan]| {
        aggregate_output_schema(targets, &input, evaluator.as_ref(), &control)
    };
    let schema = build(&projections).unwrap();
    assert!(schema.column_is_ambiguous("same"));
    assert_eq!(schema.column_type(0), Some(&ColumnType::Integer));
    assert_eq!(schema.column_type(1), None);
    drop(schema);
    assert_eq!(memory.used(), 0);

    projections[0].alias = Some("x".repeat(4 << 20));
    let allocations = allocation_counter::measure(|| {
        assert_eq!(build(&projections).unwrap_err().sqlstate(), Some("53200"));
    });
    assert!(allocations.bytes_total < 256 << 10, "{allocations:?}");
    assert_eq!(memory.used(), 0);
    invoking.cancel();
    assert_eq!(build(&projections).unwrap_err().sqlstate(), Some("57014"));
    assert_eq!(memory.used(), 0);
}

#[test]
fn hidden_aggregate_key_is_admitted_once_for_repeated_order_terms() {
    use uqa_core::memory::{MemoryBudget, ProductionControl};
    use uqa_core::CancellationToken;

    let sql = "SELECT count(*) AS n FROM t ORDER BY max('x'), max('x') DESC";
    let uqa_sql::Statement::Select(select) = uqa_sql::compile(sql).unwrap().remove(0) else {
        panic!("expected SELECT");
    };
    let RelationalPlan::QueryBlock(mut statement) = QueryPlan::lower(*select).root else {
        panic!("expected query block");
    };
    let bytes = 4 << 20;
    for term in &mut statement.order_by {
        let ScalarExpr::Func { args, .. } = &mut term.expr else {
            panic!("expected aggregate");
        };
        args[0] = ScalarExpr::Literal(Value::Str("s".repeat(bytes)));
    }
    let labels = identity_order_columns(&["n".into()]);
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let memory = MemoryBudget::new(32 << 20);
    let control = ProductionControl::new(&memory, &original, &invoking);
    let build = || native_aggregate_keys(&statement, &labels, &control);
    let occupied = memory.reserve(memory.available() - (64 << 10)).unwrap();
    let mut rejected = None;
    let allocation = allocation_counter::measure(|| rejected = Some(build()));
    assert_eq!(rejected.unwrap().err().unwrap().sqlstate(), Some("53200"));
    assert!(allocation.bytes_total < 256 << 10, "{allocation:?}");
    assert_eq!(memory.used(), occupied.bytes());
    drop(occupied);

    let keys = build().unwrap().unwrap();
    assert_eq!(keys.statement.projections.len(), 2);
    assert_eq!(keys.targets.len(), 1);
    assert_eq!(keys.order_by[0].1, keys.order_by[1].1);
    assert_eq!(
        keys.statement.order_by[0].expr,
        keys.statement.order_by[1].expr
    );
    assert!(keys.statement.order_by[1].descending);
    assert!(
        (bytes..bytes * 2).contains(&memory.used()),
        "{}",
        memory.used()
    );
    drop(keys);
    assert_eq!(memory.used(), 0);

    for cancel_original in [false, true] {
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        if cancel_original {
            original.cancel();
        } else {
            invoking.cancel();
        }
        let control = ProductionControl::new(&memory, &original, &invoking);
        assert_eq!(
            native_aggregate_keys(&statement, &labels, &control)
                .err()
                .unwrap()
                .sqlstate(),
            Some("57014")
        );
        assert_eq!(memory.used(), 0);
    }
}

#[test]
fn window_ordering_keys_survive_projection_before_sort_and_limit() {
    // Expected identities and row numbers were captured independently from PostgreSQL 18.6 using the same VALUES fixture and SELECT statements.
    for (target, ordering, limit, expected) in [
        ("rn", "price DESC NULLS LAST,id", 2, vec![2, 3]),
        ("rn", "price+1 DESC NULLS LAST,id", 2, vec![2, 3]),
        ("rn", "price DESC,id", 2, vec![4, 2]),
        ("rn", "price ASC NULLS FIRST,id", 3, vec![4, 1, 3]),
        ("price", "price DESC,id", 2, vec![4, 3]),
        ("rn", "2 DESC,id", 2, vec![4, 3]),
    ] {
        let sql = format!(
            "SELECT id,row_number() OVER (ORDER BY id) AS {target} FROM sample ORDER BY {ordering} LIMIT {limit}"
        );
        let uqa_sql::Statement::Select(select) = uqa_sql::compile(&sql).unwrap().remove(0) else {
            panic!("expected SELECT");
        };
        let RelationalPlan::QueryBlock(statement) = QueryPlan::lower(*select).root else {
            panic!("expected query block");
        };
        for deferred in [false, true] {
            let (columns, rows) = ordered_window_rows(&statement, target, limit, deferred);
            assert_eq!(columns, ["id", target], "{sql}");
            assert_eq!(rows.len(), expected.len(), "{sql}");
            for (row, id) in rows.iter().zip(&expected) {
                assert_eq!(row.len(), 2, "hidden ordering keys leaked: {sql}");
                assert_eq!(row["id"], Value::Int(*id), "{sql}");
                assert_eq!(row[target], Value::Int(*id), "{sql}");
            }
        }
    }
}

fn window_fixture() -> Window<'static> {
    let schema = RowSchema::with_types(
        vec!["id".into(), "price".into()],
        vec![Some(uqa_sql::ColumnType::Integer); 2],
    );
    let rows = [Some(10), Some(30), Some(20), None]
        .into_iter()
        .enumerate()
        .map(|(index, price)| {
            [
                ("id".into(), Value::Int(i64::try_from(index + 1).unwrap())),
                ("price".into(), price.map_or(Value::Null, Value::Int)),
            ]
            .into_iter()
            .collect()
        })
        .collect();
    let scan = crate::scan::TableScan::from_rows_with_schema(schema, rows);
    Window::new(
        Box::new(scan),
        WindowSpec {
            partition_by: Vec::new(),
            order_by: vec![crate::SortKey {
                expr: ScalarExpr::Column("id".into()),
                descending: false,
                nulls_first: None,
            }],
        },
        vec![("rn".into(), WindowKind::RowNumber)],
        Vec::new(),
    )
}

fn ordered_window_rows(
    statement: &QueryBlockPlan,
    target: &str,
    limit: u64,
    deferred: bool,
) -> (Vec<String>, Vec<uqa_sql::ResultRow>) {
    let window = window_fixture();
    let output = identity_order_columns(&["id".into(), target.into()]);
    let mut projections = vec![
        (
            ProjectionTarget::Column("id".into()),
            ScalarExpr::Column("id".into()),
        ),
        (
            ProjectionTarget::Column(target.into()),
            ScalarExpr::Column("rn".into()),
        ),
    ];
    let (prepared, hidden) = prepare_order_set_projections(
        &NoSetFunctions,
        &NoRoutines,
        statement,
        &output,
        &mut projections,
        window.row_schema(),
        &[],
    )
    .unwrap();
    let statement = prepared.as_ref().unwrap_or(statement);
    let evaluator = crate::relational::DefaultExpressionEvaluator::shared(Vec::new());
    let ordered: Box<dyn PhysicalOperator> = if deferred {
        let control = uqa_core::memory::ProductionControl::uncontrolled();
        let prepared =
            prepare_deferred_order_projection(statement, &output, projections, &control).unwrap();
        let projection = Project::appending_owned_targets(
            Box::new(window),
            prepared.sort_projections,
            evaluator.clone(),
            &control,
        )
        .unwrap();
        let ordering = crate::query::relational::limit::OrderedSlice {
            replacements: &prepared.replacements,
            ..statement.into()
        };
        let keys = crate::query::relational::limit::resolved_order_keys(
            ordering.keys(),
            &[],
            Some(projection.row_schema()),
            evaluator.as_ref(),
            &control,
        )
        .unwrap();
        let sorted = crate::ExternalSort::new_with_control(
            Box::new(projection),
            keys.iter().copied(),
            evaluator.clone(),
            None,
            1,
            crate::relational::SortComparisonDomain::SQLOrdering,
            &control,
        )
        .unwrap();
        let limited = Limit::new(sorted, 0, Some(limit));
        Box::new(Project::with_targets(
            Box::new(limited),
            prepared.projections,
            Vec::new(),
        ))
    } else {
        let projection = Project::with_targets(Box::new(window), projections, Vec::new());
        let keys = resolved_sort_keys(
            statement,
            &output,
            Some(projection.row_schema()),
            evaluator.as_ref(),
        )
        .unwrap();
        let sorted = Sort::with_work_mem(Box::new(projection), keys, Vec::new(), 1);
        Box::new(Limit::new(Box::new(sorted), 0, Some(limit)))
    };
    let mut result = ColumnSelection::dropping_internal_attributes(
        ordered,
        &hidden
            .into_iter()
            .map(|(_, column)| column)
            .collect::<Vec<_>>(),
    );
    run_to_rows(&mut result).unwrap()
}
