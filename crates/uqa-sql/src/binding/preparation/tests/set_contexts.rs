//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Set-returning calls are placed and checked while statements are analyzed, before planning can fold or move their expressions.

use super::*;

const HINT: &str = "You might be able to move the set-returning function into a LATERAL FROM item.";

fn analyze(sql: &str) -> Result<(), SQLError> {
    let plan = UnifiedPlan::lower(crate::compile(sql).unwrap().remove(0));
    infer_prepared_parameter_types(&NoRoutines, &plan, &[], &assignment_context()).map(drop)
}

fn assert_rejected(sql: &str, sqlstate: &str, message: &str, hint: Option<&str>) {
    let error = analyze(sql).expect_err(sql);
    assert_eq!(error.sqlstate(), Some(sqlstate), "{sql}: {error}");
    assert_eq!(error.to_string(), message, "{sql}");
    assert_eq!(error.hint(), hint, "{sql}");
}

#[test]
fn set_returning_calls_are_rejected_where_postgresql_places_none() {
    for (sql, context) in [
        ("UPDATE assignment_target SET id = generate_series(1, 2)", "UPDATE"),
        ("UPDATE assignment_target SET value[generate_series(1, 2)] = 1", "UPDATE"),
        ("UPDATE assignment_target SET id = 1 WHERE generate_series(1, 2) > 0", "WHERE"),
        ("UPDATE assignment_target SET id = 1 RETURNING generate_series(1, 2)", "RETURNING"),
        ("DELETE FROM assignment_target WHERE regexp_matches('a', 'a') IS NOT NULL", "WHERE"),
        ("DELETE FROM assignment_target RETURNING regexp_matches('a', 'a')", "RETURNING"),
        ("INSERT INTO assignment_target (id) VALUES (1) RETURNING generate_series(1, 2)", "RETURNING"),
        ("INSERT INTO assignment_target (id) VALUES (generate_series(1, 2)), (3)", "VALUES"),
        ("INSERT INTO assignment_target (id) VALUES (1), (generate_series(1, 2))", "VALUES"),
        ("INSERT INTO assignment_target (id) VALUES (1) ON CONFLICT (id) DO UPDATE SET id = generate_series(1, 2)", "UPDATE"),
        ("INSERT INTO assignment_target (id) VALUES (1) ON CONFLICT (id) DO UPDATE SET id = 2 WHERE generate_series(1, 2) > 0", "WHERE"),
        ("INSERT INTO assignment_target (id) VALUES (1) ON CONFLICT ((generate_series(1, 2))) DO NOTHING", "index expressions"),
        ("INSERT INTO assignment_target (id) VALUES (1) ON CONFLICT (id) WHERE generate_series(1, 2) > 0 DO NOTHING", "index predicates"),
        ("MERGE INTO assignment_target t USING (SELECT 1 AS k) s ON generate_series(1, 2) = s.k WHEN MATCHED THEN DO NOTHING", "JOIN conditions"),
        ("MERGE INTO assignment_target t USING (SELECT 1 AS k) s ON t.id = s.k WHEN MATCHED AND generate_series(1, 2) > 0 THEN DO NOTHING", "MERGE WHEN conditions"),
        ("MERGE INTO assignment_target t USING (SELECT 1 AS k) s ON t.id = s.k WHEN MATCHED THEN UPDATE SET id = generate_series(1, 2)", "UPDATE"),
        ("MERGE INTO assignment_target t USING (SELECT 1 AS k) s ON t.id = s.k WHEN MATCHED THEN DO NOTHING RETURNING generate_series(1, 2)", "RETURNING"),
        // Planning would fold these conditions; analysis sees them as written.
        ("SELECT 1 WHERE (generate_series(0, 1)::boolean) OR true", "WHERE"),
        ("SELECT 1 HAVING generate_series(1, 2) > 0", "HAVING"),
        ("SELECT 1 LIMIT generate_series(1, 2)", "LIMIT"),
        ("SELECT 1 OFFSET generate_series(1, 2)", "OFFSET"),
        ("SELECT 1 FROM (SELECT 1) a(x) JOIN (SELECT 1) b(y) ON generate_series(1, 2) > 0", "JOIN conditions"),
        ("SELECT count(*) FILTER (WHERE generate_series(1, 2) > 0)", "FILTER"),
        ("SELECT sum(generate_series(1, 2)) FILTER (WHERE generate_series(1, 2) > 0)", "FILTER"),
        ("SELECT row_number() OVER (ROWS generate_series(1, 2) PRECEDING)", "window definitions"),
        ("VALUES (generate_series(1, 2))", "VALUES"),
        ("SELECT * FROM (VALUES (generate_series(1, 2))) v(x)", "VALUES"),
    ] {
        assert_rejected(
            sql,
            "0A000",
            &format!("set-returning functions are not allowed in {context}"),
            None,
        );
    }
    for sql in [
        "SELECT * FROM generate_series(1, generate_series(1, 2))",
        "SELECT * FROM ROWS FROM (generate_series(1, 2), generate_series(generate_series(1, 2), 3))",
    ] {
        assert_rejected(
            sql,
            "0A000",
            "set-returning functions must appear at top level of FROM",
            None,
        );
    }
}

#[test]
fn constructs_that_cannot_contain_a_set_report_postgresql_diagnostics() {
    for (sql, message) in [
        (
            "SELECT CASE WHEN true THEN generate_series(1, 2) END",
            "set-returning functions are not allowed in CASE",
        ),
        (
            "SELECT CASE generate_series(1, 2) WHEN 1 THEN 1 END",
            "set-returning functions are not allowed in CASE",
        ),
        (
            "SELECT CASE WHEN true THEN 1 ELSE generate_series(1, 2) END",
            "set-returning functions are not allowed in CASE",
        ),
        (
            "SELECT coalesce(generate_series(1, 2), 0)",
            "set-returning functions are not allowed in COALESCE",
        ),
        (
            "SELECT sum(generate_series(1, 2))",
            "aggregate function calls cannot contain set-returning function calls",
        ),
        (
            "SELECT array_agg(1 ORDER BY generate_series(1, 2))",
            "aggregate function calls cannot contain set-returning function calls",
        ),
        (
            "SELECT lag(generate_series(1, 2)) OVER ()",
            "window function calls cannot contain set-returning function calls",
        ),
    ] {
        assert_rejected(sql, "0A000", message, Some(HINT));
    }
    for (sql, message) in [
        (
            "SELECT NOT (generate_series(0, 1)::boolean)",
            "argument of NOT must not return a set",
        ),
        (
            "SELECT (generate_series(0, 1)::boolean) AND true",
            "argument of AND must not return a set",
        ),
        (
            "SELECT (generate_series(0, 1)::boolean) OR true",
            "argument of OR must not return a set",
        ),
        (
            "SELECT generate_series(1, 2) BETWEEN 1 AND 2",
            "argument of AND must not return a set",
        ),
        (
            "SELECT 1 BETWEEN generate_series(1, 2) AND 2",
            "argument of AND must not return a set",
        ),
        (
            "SELECT generate_series(1, 2) NOT BETWEEN 1 AND 1",
            "argument of OR must not return a set",
        ),
        (
            "SELECT generate_series(1, 2) BETWEEN SYMMETRIC 1 AND 2",
            "argument of AND must not return a set",
        ),
        (
            "SELECT CASE WHEN generate_series(0, 1)::boolean THEN 1 END",
            "argument of CASE/WHEN must not return a set",
        ),
        (
            "SELECT CASE 1 WHEN generate_series(1, 2) THEN 1 END",
            "argument of CASE/WHEN must not return a set",
        ),
        (
            "SELECT 1 IN (generate_series(1, 2))",
            "argument of IN must not return a set",
        ),
        (
            "SELECT generate_series(0, 1)::boolean IS TRUE",
            "argument of IS TRUE must not return a set",
        ),
        (
            "SELECT (generate_series(1, 2), 1) = (1, 1)",
            "row comparison operator must not return a set",
        ),
        (
            "SELECT generate_series(1, 2) IN (SELECT 1)",
            "row comparison operator must not return a set",
        ),
    ] {
        assert_rejected(sql, "42804", message, None);
    }
}

#[test]
fn set_returning_calls_expand_where_postgresql_processes_a_target_list() {
    for sql in [
        "SELECT generate_series(generate_series(1, 2), 3)",
        "SELECT 1 GROUP BY generate_series(1, 2)",
        "SELECT 1 ORDER BY generate_series(1, 2)",
        "SELECT DISTINCT ON (generate_series(1, 2)) 1",
        "SELECT row_number() OVER (PARTITION BY generate_series(1, 2) ORDER BY generate_series(1, 3))",
        "SELECT NOT (row_number() OVER (PARTITION BY generate_series(1, 2)) > 1)",
        "SELECT generate_series(1, 2) IN (1, 2)",
        "SELECT 1 IN (generate_series(1, 2), 3)",
        "SELECT nullif(generate_series(1, 2), 1)",
        "SELECT CASE WHEN (SELECT generate_series(1, 1)) = 1 THEN 1 END",
        "SELECT NOT EXISTS (SELECT generate_series(1, 2))",
        "SELECT * FROM generate_series(1, 2) g, LATERAL generate_series(g, 3)",
        "INSERT INTO assignment_target (id) VALUES (generate_series(1, 3))",
        "INSERT INTO assignment_target (id) SELECT generate_series(1, 3)",
        "UPDATE assignment_target SET id = (SELECT generate_series(1, 1))",
    ] {
        analyze(sql).unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
}

#[test]
fn distinct_predicates_keep_set_inputs_outside_written_boolean_contexts() {
    for sql in [
        "SELECT generate_series(1,2) IS NOT DISTINCT FROM 1",
        "SELECT 1 IS NOT DISTINCT FROM generate_series(1,2)",
        "SELECT ROW(generate_series(1,2), 1) IS DISTINCT FROM ROW(1, 1)",
        "SELECT ROW(generate_series(1,2), 1) IS NOT DISTINCT FROM ROW(1, 1)",
    ] {
        analyze(sql).unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
    for (sql, context) in [
        (
            "SELECT NOT (generate_series(1,2) IS DISTINCT FROM 1)",
            "NOT",
        ),
        (
            "SELECT (ROW(generate_series(1,2), 1) IS DISTINCT FROM ROW(1, 1)) OR false",
            "OR",
        ),
        (
            "SELECT (generate_series(1,2) IS NOT DISTINCT FROM 1) AND true",
            "AND",
        ),
    ] {
        assert_rejected(
            sql,
            "42804",
            &format!("argument of {context} must not return a set"),
            None,
        );
    }
}

#[test]
fn from_functions_coerce_unknown_inputs_before_fetching() {
    for sql in [
        "SELECT * FROM jsonb_each('{bad') LIMIT 0",
        "SELECT * FROM json_each('{bad') LIMIT 0",
        "SELECT * FROM jsonb_array_elements('[1,') LIMIT 0",
        "SELECT * FROM jsonb_object_keys('{\"a\":1') LIMIT 0",
    ] {
        let mut plan = UnifiedPlan::lower(crate::compile(sql).unwrap().remove(0));
        let UnifiedPlan::Query(query) = &mut plan else {
            panic!("query");
        };
        query.visit_sources_mut(&mut |source| {
            if let crate::plan::SourcePlan::Function { name, binding, .. } = source {
                *binding = Some(FunctionBinding {
                    object_id: None,
                    builtin_oid: None,
                    name: format!("pg_catalog.{name}").into_boxed_str(),
                    argument_types: vec![if name.starts_with("jsonb") {
                        "jsonb"
                    } else {
                        "json"
                    }
                    .into()],
                    builtin: true,
                    dispatch: None,
                    invocation: None,
                    value_binding: None,
                    resolution_error: None,
                    input_collation: None,
                });
            }
        });
        let error = read_prepared_inputs(&NoRoutines, &mut plan, &[], &assignment_context(), None)
            .expect_err(sql);
        assert_eq!(error.sqlstate(), Some("22P02"), "{sql}: {error}");
    }
}

#[test]
fn aggregate_and_window_diagnostics_point_at_the_call_in_the_owning_clause() {
    for (sql, name, state, message) in [
        (
            "SELECT '한글' WHERE count(*) > 0",
            "count",
            "42803",
            "aggregate functions are not allowed in WHERE",
        ),
        (
            "SELECT 1 WHERE pg_catalog.row_number() OVER () > 0",
            "pg_catalog",
            "42P20",
            "window functions are not allowed in WHERE",
        ),
        (
            "SELECT 1 WINDOW w AS (ORDER BY row_number() OVER missing)",
            "row_number",
            "42P20",
            "window functions are not allowed in window definitions",
        ),
        (
            "SELECT 1 WHERE row_number() OVER missing = 1",
            "row_number",
            "42P20",
            "window functions are not allowed in WHERE",
        ),
        (
            "SELECT 1 WINDOW w AS (ORDER BY row_number() OVER w)",
            "row_number",
            "42P20",
            "window functions are not allowed in window definitions",
        ),
        (
            "SELECT row_number() OVER (PARTITION BY row_number() OVER ())",
            "row_number() OVER ()",
            "42P20",
            "window functions are not allowed in window definitions",
        ),
        (
            "SELECT sum(min(1))",
            "min",
            "42803",
            "aggregate function calls cannot be nested",
        ),
        (
            "SELECT sum(row_number() OVER ())",
            "row_number",
            "42803",
            "aggregate function calls cannot contain window function calls",
        ),
        (
            "SELECT sum(rank() OVER ()) OVER ()",
            "rank",
            "42P20",
            "window function calls cannot be nested",
        ),
        (
            "SELECT count(*) FILTER (WHERE max(1) > 0)",
            "max",
            "42803",
            "aggregate functions are not allowed in FILTER",
        ),
        (
            "SELECT count(*) OVER (ORDER BY rank() OVER ())",
            "rank",
            "42P20",
            "window functions are not allowed in window definitions",
        ),
        (
            "SELECT 1 FROM assignment_target o WHERE EXISTS (SELECT sum(o.id))",
            "sum",
            "42803",
            "aggregate functions are not allowed in WHERE",
        ),
        (
            "SELECT 1 FROM assignment_target o, LATERAL (SELECT sum(o.id)) s",
            "sum",
            "42803",
            "aggregate functions are not allowed in FROM clause of their own query level",
        ),
    ] {
        let error = analyze(sql).expect_err(sql);
        assert_eq!(error.sqlstate(), Some(state), "{sql} returned {error:?}");
        assert_eq!(error.to_string(), message, "{sql}");
        let prefix = sql.split_once(name).unwrap().0;
        assert_eq!(
            error.position(),
            Some(u32::try_from(prefix.chars().count() + 1).unwrap()),
            "{sql}"
        );
    }
}

#[test]
fn aggregate_ownership_follows_variables_and_window_boundaries() {
    for sql in [
        "SELECT 1 FROM assignment_target o WHERE EXISTS (SELECT sum(i.id) FROM assignment_target i)",
        "SELECT 1 FROM assignment_target o WHERE EXISTS (SELECT sum(o.id+i.id) FROM assignment_target i)",
        "SELECT 1 WHERE (SELECT count(*))>0",
        "SELECT sum((SELECT row_number() OVER ()))",
        "SELECT sum(count(*)) OVER () FROM assignment_target",
    ]{
        analyze(sql).unwrap_or_else(|error|panic!("{sql} returned {error:?}"));
    }
}
