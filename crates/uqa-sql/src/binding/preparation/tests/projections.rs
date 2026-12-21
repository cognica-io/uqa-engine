//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use uqa_core::{
    image_io::{ImageDecodeWindow, ImageDecoder},
    memory::{MemoryBudget, ProductionControl},
    CancellationToken,
};

struct Selection {
    calls: usize,
    selected: usize,
    most_in_one_call: usize,
    names: Result<Vec<String>, SQLError>,
}

struct WrittenFields<'a> {
    fields: std::slice::Iter<'a, crate::plan::ProjectionPlan>,
    observed: &'a AtomicUsize,
}

impl<'a> Iterator for WrittenFields<'a> {
    type Item = &'a crate::plan::ProjectionPlan;

    fn next(&mut self) -> Option<Self::Item> {
        let field = self.fields.next()?;
        self.observed.fetch_add(1, Ordering::Relaxed);
        Some(field)
    }
}

enum OutputInput {
    Written,
    Block,
}

#[test]
fn scalar_subqueries_take_one_analyzed_output() {
    let context = assignment_context();
    let analyze = |sql: &str| {
        let plan = UnifiedPlan::lower(crate::compile(sql)?.remove(0));
        infer_prepared_parameter_types(&NoRoutines, &plan, &[], &context)
    };
    for sql in [
        "SELECT (SELECT) IS NULL",
        "SELECT (SELECT 1, 2 WHERE false)",
        "SELECT (SELECT s.* FROM (SELECT) s)",
        "SELECT (SELECT s.* FROM (VALUES (1, 2)) s)",
        "SELECT (SELECT 1, 2 UNION ALL SELECT 3, 4)",
        "SELECT EXISTS (SELECT (SELECT 1, 2))",
    ] {
        let error = analyze(sql).unwrap_err();
        assert_eq!(error.sqlstate(), Some("42601"), "{sql}");
        assert_eq!(
            error.to_string(),
            "subquery must return only one column",
            "{sql}"
        );
    }
    let error = analyze("SELECT (SELECT 1, unknown_width)").unwrap_err();
    assert_eq!(error.sqlstate(), Some("42703"));
    assert_eq!(error.to_string(), "column \"unknown_width\" does not exist");
    for sql in [
        "SELECT (SELECT ROW(1, 2)) IS NOT NULL",
        "SELECT (SELECT s.* FROM (VALUES (42)) s)",
        "SELECT EXISTS (SELECT), EXISTS (SELECT 1, 2)",
        "UPDATE assignment_target SET (id, value) = (SELECT 3, ARRAY[4])",
    ] {
        analyze(sql).unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
}

#[test]
fn prepared_merge_describes_assignments_in_their_candidate_scope() {
    let binding = assignment_context();
    let describe = |actions: &str| {
        let statement = format!(
            "MERGE INTO assignment_target a USING (VALUES (1, ARRAY[2])) AS s(k,v)
             ON a.id = s.k {actions} RETURNING a.id, a.value"
        );
        let UnifiedPlan::Command(command) =
            UnifiedPlan::lower(crate::compile(&statement)?.remove(0))
        else {
            panic!("expected MERGE")
        };
        crate::binding::analyze_prepared_command_schema(&NoRoutines, &command, &[], &binding)
    };
    let output = describe(
        "WHEN MATCHED THEN UPDATE SET (id,value) = (SELECT s.k,s.v)
         WHEN NOT MATCHED BY SOURCE THEN UPDATE SET (id,value) = (SELECT a.id,a.value)",
    )
    .unwrap()
    .unwrap();
    assert_eq!(output.columns(), &["id", "value"]);
    assert_eq!(output.column_type(0), Some(&ColumnType::Integer));
    assert_eq!(
        output.column_type(1),
        Some(&ColumnType::Array(Box::new(ColumnType::Integer)))
    );
    for (actions, state, message) in [
        (
            "WHEN MATCHED THEN UPDATE SET id = (SELECT s.k,s.v)",
            "42601",
            "subquery must return only one column",
        ),
        (
            "WHEN MATCHED THEN UPDATE SET (id,value) = (SELECT s.k)",
            "42601",
            "number of columns does not match number of values",
        ),
        (
            "WHEN NOT MATCHED BY SOURCE THEN UPDATE SET (id,value) = (SELECT s.k,s.v)",
            "42P01",
            "invalid reference to FROM-clause entry for table \"s\"",
        ),
    ] {
        let error = describe(actions).unwrap_err();
        assert_eq!(error.sqlstate(), Some(state), "{actions}");
        assert_eq!(error.to_string(), message, "{actions}");
    }
}

#[test]
fn row_sublinks_compare_the_analyzed_output_columns() {
    let context = assignment_context();
    let analyze = |sql: &str| {
        let plan = UnifiedPlan::lower(crate::compile(sql)?.remove(0));
        infer_prepared_parameter_types(&NoRoutines, &plan, &[], &context)
    };
    for sql in [
        "SELECT ROW(1, 2) = (SELECT 1, 2)",
        "SELECT ROW(1, 2) < (SELECT t.* FROM (VALUES (3, 4)) t)",
        "SELECT ROW(ROW(1, 2)) = (SELECT ROW(1, 2))",
        "SELECT (SELECT ROW(1, 2)) = ROW(1, 2)",
        "SELECT ROW(t.*) <> (SELECT 3, 4) FROM (VALUES (1, 2)) t",
    ] {
        analyze(sql).unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
    for (sql, state, message) in [
        (
            "SELECT ROW(1, 2) = (SELECT ROW(1, 2))",
            "42601",
            "subquery has too few columns",
        ),
        (
            "SELECT ROW(1) = (SELECT t.* FROM (VALUES (1, 2)) t WHERE false)",
            "42601",
            "subquery has too many columns",
        ),
        (
            "SELECT ROW() = (SELECT)",
            "0A000",
            "cannot compare rows of zero length",
        ),
        (
            "SELECT ROW(missing_left) = (SELECT missing_right)",
            "42703",
            "column \"missing_right\" does not exist",
        ),
        (
            "SELECT ROW(1) + (SELECT 1)",
            "42804",
            "row comparison operator must yield type boolean, not type integer",
        ),
        (
            "SELECT ROW(1, 1) = (SELECT 1, 'x'::text)",
            "42883",
            "operator does not exist: integer = text",
        ),
    ] {
        let error = analyze(sql).unwrap_err();
        assert_eq!(error.sqlstate(), Some(state), "{sql}");
        assert_eq!(error.to_string(), message, "{sql}");
    }
}

fn select(sql: &str, steps: usize, cancel: Option<bool>, allowance: usize) -> Selection {
    observe(sql, steps, cancel, allowance, OutputInput::Written)
}

fn observe(
    sql: &str,
    steps: usize,
    cancel: Option<bool>,
    allowance: usize,
    input: OutputInput,
) -> Selection {
    let UnifiedPlan::Query(query) = UnifiedPlan::lower(crate::compile(sql).unwrap().remove(0))
    else {
        panic!("expected SELECT");
    };
    let crate::plan::RelationalPlan::QueryBlock(block) = query.root else {
        panic!("expected query block");
    };
    let native = MemoryBudget::new(allowance);
    let retained = native.clone();
    let work = MemoryBudget::new(1 << 20);
    let original = CancellationToken::new();
    let captured = original.clone();
    let invoking = CancellationToken::new();
    let selected = Arc::new(AtomicUsize::new(0));
    let observed = selected.clone();
    let mut decoder = ImageDecoder::new(&work, &invoking, |mut reader| async move {
        let mut channel = reader.input();
        let control = ProductionControl::new(&retained, &captured, channel.cancellation);
        let context = crate::binding::fixture::empty_binding_context();
        let mut scope =
            SchemaScope::for_analysis_with_control(context.copy_with_control(&control)?, &control)?;
        let mut analysis = Preparation {
            bound_condition_queries: None,
            routines: &NoRoutines,
            scope: &mut scope,
            parameters: ParameterTypes::fixed_with_control(&[], &control)?,
            schema_expression: (),
        };
        let row = RowSchema::with_column_metadata_with_control(
            Some("t"),
            [
                ("v", Some(&ColumnType::Integer), None),
                ("x", Some(&ColumnType::JSON), None),
            ],
            &control,
        )?;
        let output = match input {
            OutputInput::Written => {
                let projections = WrittenFields {
                    fields: block.projections.iter(),
                    observed: &observed,
                };
                analysis
                    .projections_with_work(projections, &row, &row, &block.subqueries, &mut channel)
                    .await?
            }
            OutputInput::Block => {
                analysis
                    .block_with_source(&block, &row, None, false, &mut channel)
                    .await?
            }
        };
        Ok::<_, SQLError>(
            output
                .columns
                .iter()
                .map(|name| name.as_str().to_owned())
                .collect(),
        )
    })
    .unwrap();
    let mut calls = 0;
    let mut most_in_one_call = 0;
    let names = loop {
        calls += 1;
        let before = selected.load(Ordering::Relaxed);
        if before >= 3 {
            match cancel {
                Some(true) => original.cancel(),
                Some(false) => invoking.cancel(),
                None => (),
            }
        }
        let result = decoder.advance(&mut std::io::empty(), ImageDecodeWindow { bytes: 1, steps });
        most_in_one_call = most_in_one_call.max(selected.load(Ordering::Relaxed) - before);
        match result {
            Ok(Some(output)) => break Ok(output),
            Ok(None) => (),
            Err(error) => break Err(error),
        }
    };
    drop(decoder);
    assert_eq!(native.used(), 0);
    assert_eq!(work.used(), 0);
    Selection {
        calls,
        selected: selected.load(Ordering::Relaxed),
        most_in_one_call,
        names,
    }
}

#[test]
fn stored_projection_selection_bounds_written_fields_and_preserves_star_and_error_order() {
    let columns = |count, invalid| {
        let fields = (0..count)
            .map(|index| {
                if Some(index) == invalid {
                    "missing.*".to_owned()
                } else {
                    format!("v AS p{index}")
                }
            })
            .collect::<Vec<_>>();
        format!("SELECT {} FROM t", fields.join(","))
    };
    let short = select(&columns(2, None), 1, None, 1 << 20);
    let sql = columns(32, None);
    let wide = select(&sql, 1, None, 1 << 20);
    let batched = select(&sql, 32, None, 1 << 20);
    assert_eq!(short.names.unwrap(), ["p0", "p1"]);
    assert_eq!(wide.selected, 32);
    assert_eq!(wide.most_in_one_call, 1);
    assert!(wide.calls >= short.calls + 30);
    assert!(batched.calls < wide.calls && batched.most_in_one_call <= 32);
    let expected = (0..32).map(|index| format!("p{index}")).collect::<Vec<_>>();
    assert_eq!(wide.names.unwrap(), expected);
    assert_eq!(batched.names.unwrap(), expected);
    let fields = select("SELECT *, t.*, v AS named FROM t", 1, None, 1 << 20);
    assert_eq!(fields.names.unwrap(), ["v", "x", "v", "x", "named"]);
    let first = select(&columns(32, Some(0)), 1, None, 1 << 20);
    let last = select(&columns(32, Some(31)), 1, None, 1 << 20);
    assert_eq!((first.selected, last.selected), (1, 32));
    assert!(last.calls >= first.calls + 31);
    let first = first.names.unwrap_err();
    let last = last.names.unwrap_err();
    assert_eq!(first.sqlstate(), Some("42P01"));
    assert_eq!(first.to_string(), last.to_string());
    for original in [true, false] {
        let interrupted = select(&sql, 1, Some(original), 1 << 20);
        assert_eq!(interrupted.names.unwrap_err().sqlstate(), Some("57014"));
        assert_eq!(interrupted.selected, 3);
    }
    assert_eq!(
        select(&sql, 1, None, 1).names.unwrap_err().sqlstate(),
        Some("53200")
    );
}

#[test]
fn stored_output_keys_schedule_ordering_distinct_positions_and_equality_in_written_order() {
    const WIDTH: usize = 32;
    let cases = [
        (
            "ORDER BY",
            "42P10",
            "ORDER BY position 99 is not in select list",
        ),
        (
            "DISTINCT ON",
            "42P10",
            "DISTINCT ON position 99 is not in select list",
        ),
        (
            "DISTINCT",
            "42883",
            "could not identify an equality operator for type json",
        ),
    ];
    for (clause, code, message) in cases {
        let run = |invalid, steps| {
            let keys = (0..WIDTH)
                .map(|position| if position == invalid { "99" } else { "1" })
                .collect::<Vec<_>>()
                .join(",");
            let columns = (0..WIDTH)
                .map(|position| if position == invalid { "x" } else { "v" })
                .collect::<Vec<_>>()
                .join(",");
            let sql = match clause {
                "ORDER BY" => format!("SELECT v FROM t ORDER BY {keys}"),
                "DISTINCT ON" => format!("SELECT DISTINCT ON ({keys}) v FROM t"),
                _ => format!("SELECT DISTINCT {columns} FROM t"),
            };
            let selection = observe(&sql, steps, None, 1 << 20, OutputInput::Block);
            let error = selection.names.unwrap_err();
            assert_eq!(error.sqlstate(), Some(code), "{clause}");
            assert_eq!(error.to_string(), message, "{clause}");
            selection.calls
        };
        let first = run(0, 1);
        let last = run(WIDTH - 1, 1);
        let batch = run(WIDTH - 1, 32);
        assert!(
            last >= first + WIDTH - 1,
            "{clause}: {first} first, {last} last"
        );
        assert!(batch < last);
    }
}

#[test]
fn composite_stars_expand_in_owned_and_ordinary_statement_inputs() {
    for sql in [
        "SELECT (ROW(1, 'text'::text)).*",
        "SELECT (ROW(1,2)).* AS ignored, (ROW(4,5)).*",
        "SELECT ROW(9, (ROW(1,2)).*, (ROW(3,4)).*)",
        "SELECT (q).* FROM (SELECT 1 AS a, 2 AS b) q",
        "SELECT (q).* FROM (SELECT 1 AS a, 2 AS b) q GROUP BY 1,2",
        "SELECT (ROW(a,b)).* FROM (SELECT 1 AS a, 2 AS b) q GROUP BY GROUPING SETS ((1,2),(1),())",
        "SELECT q.* FROM (SELECT 1 AS a, 2 AS b) q GROUP BY 1,2",
        "SELECT *, 1 FROM (SELECT 1 AS a, 2 AS b) q GROUP BY 2,1",
        "SELECT (q).* FROM (SELECT ROW(1,2) AS q, 3 AS other) q",
        "VALUES ((ROW(1,2)).*), (3, 4)",
        "SELECT * FROM (VALUES ((ROW(1,2)).*), (3,4)) v",
        "SELECT f1, f2 FROM (SELECT (ROW(1,2)).*) s",
    ] {
        let input = UnifiedPlan::lower(crate::compile(sql).unwrap().remove(0));
        let context = crate::binding::fixture::empty_binding_context();
        let mut ordinary = input.clone();
        read_prepared_inputs(&NoRoutines, &mut ordinary, &[], &context, None)
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
        let budget = MemoryBudget::new(4 << 20);
        let token = CancellationToken::new();
        let control = ProductionControl::new(&budget, &token, &token);
        let actual = read_prepared_inputs_owned(
            &NoRoutines,
            input.copy_for_rewrite(&control).unwrap(),
            &[],
            context.copy_with_control(&control).unwrap(),
            None,
            &control,
        )
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
        let crate::plan::PlanRef::Query(actual_query) = actual.plan.as_plan_ref() else {
            panic!("query");
        };
        let UnifiedPlan::Query(ordinary_query) = &ordinary else {
            panic!("query");
        };
        assert_eq!(
            serde_json::to_value(actual_query).unwrap(),
            serde_json::to_value(ordinary_query).unwrap(),
            "{sql}"
        );
        actual_query.visit_scalar_expressions(&mut |value| {
            value.visit(&mut |part| {
                assert!(
                    crate::type_resolution::field_selection::expansion_base(part).is_none(),
                    "{sql}"
                );
            });
        });
        drop(actual);
        assert_eq!(budget.used(), 0, "{sql}");
    }
}

#[test]
fn composite_stars_check_context_and_expanded_width() {
    for sql in [
        "SELECT row_to_json((ROW(1,2)).*)",
        "SELECT ARRAY[(ROW(1,2)).*]",
        "SELECT (ROW(1,2)).* IS NULL",
    ] {
        let error = crate::compile(sql).unwrap_err();
        assert_eq!(error.sqlstate(), Some("0A000"), "{sql}");
        assert!(
            error
                .to_string()
                .contains(r#"row expansion via "*" is not supported here"#),
            "{error}"
        );
    }
    let context = crate::binding::fixture::empty_binding_context();
    for (sql, state) in [
        ("SELECT (1).*", "42809"),
        ("SELECT (NULL::record).*", "42809"),
        ("VALUES ((ROW(1,2)).*), (1)", "42601"),
        ("SELECT (SELECT (ROW(1,2)).*)", "42601"),
    ] {
        let plan = UnifiedPlan::lower(crate::compile(sql).unwrap().remove(0));
        let error = infer_prepared_parameter_types(&NoRoutines, &plan, &[], &context).unwrap_err();
        assert_eq!(error.sqlstate(), Some(state), "{sql}");
    }
}
