//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_core::Value;

#[test]
fn pg18_default_cursor_scroll_follows_native_plan_traversal() {
    let engine = Engine::new();
    for (query, scrollable) in [
        ("SELECT 1 AS n", false),
        ("SELECT count(*) AS n FROM generate_series(1, 2)", false),
        ("SELECT generate_series(1, 2) AS n", false),
        (
            "SELECT row_number() OVER () AS n FROM generate_series(1, 2)",
            false,
        ),
        ("SELECT * FROM (SELECT 1 AS n) AS source", false),
        ("VALUES (1), (2)", true),
        ("SELECT * FROM generate_series(1, 2)", true),
    ] {
        engine.sql("BEGIN", &[]).unwrap();
        engine
            .sql(&format!("DECLARE default_scroll CURSOR FOR {query}"), &[])
            .unwrap();
        assert_ne!(
            engine
                .sql("FETCH ALL FROM default_scroll", &[])
                .unwrap()
                .rows
                .len(),
            0
        );
        let backward = engine.sql("FETCH BACKWARD 1 FROM default_scroll", &[]);
        if scrollable {
            assert_eq!(backward.unwrap().rows.len(), 1, "{query}");
        } else {
            let error = backward.unwrap_err();
            assert_eq!(error.sqlstate(), Some("55000"), "{query}: {error}");
            assert_eq!(error.to_string(), "cursor can only scan forward", "{query}");
        }
        engine.sql("ROLLBACK", &[]).unwrap();
    }
}

#[test]
fn pg18_explicit_scroll_preserves_backward_access_for_materialized_plans() {
    let engine = Engine::new();
    for query in [
        "SELECT 1 AS n",
        "SELECT count(*) AS n FROM generate_series(1, 2)",
        "SELECT generate_series(1, 2) AS n",
    ] {
        engine.sql("BEGIN", &[]).unwrap();
        engine
            .sql(
                &format!("DECLARE explicit_scroll SCROLL CURSOR FOR {query}"),
                &[],
            )
            .unwrap();
        assert_ne!(
            engine
                .sql("FETCH ALL FROM explicit_scroll", &[])
                .unwrap()
                .rows
                .len(),
            0
        );
        assert_eq!(
            engine
                .sql("FETCH BACKWARD 1 FROM explicit_scroll", &[])
                .unwrap()
                .rows
                .len(),
            1,
            "{query}"
        );
        engine.sql("ROLLBACK", &[]).unwrap();
    }
}

#[test]
fn pg18_default_scroll_tracks_outer_ordering_and_cte_materialization() {
    let engine = Engine::new();
    let mut mismatches = Vec::new();
    for (query, expected) in [
        ("SELECT row_number() OVER () AS n FROM generate_series(1, 2) ORDER BY 1", true),
        ("SELECT generate_series(1, 2) AS n ORDER BY 1", true),
        ("SELECT x, generate_series(1, 2) FROM generate_series(1, 2) x ORDER BY x", false),
        ("SELECT DISTINCT x FROM generate_series(1, 2) x ORDER BY x", false),
        ("SELECT * FROM generate_series(1, 2) UNION ALL SELECT * FROM generate_series(3, 4) ORDER BY 1", true),
        ("SELECT * FROM generate_series(1, 2) UNION SELECT * FROM generate_series(3, 4) ORDER BY 1", false),
        ("WITH c AS (SELECT 1) SELECT * FROM c", false),
        ("WITH c AS MATERIALIZED (SELECT 1) SELECT * FROM c", true),
        ("SELECT x, row_number() OVER (ORDER BY x) FROM generate_series(1, 2) x ORDER BY x", false),
        ("SELECT x, row_number() OVER (ORDER BY x) FROM generate_series(1, 2) x ORDER BY x DESC", true),
        ("SELECT x, row_number() OVER (PARTITION BY x) FROM generate_series(1, 2) x ORDER BY x", false),
        ("SELECT row_number() OVER () AS n FROM generate_series(1, 2) ORDER BY n", true),
        ("SELECT generate_series(1, 2) AS n ORDER BY n", true),
        ("SELECT generate_series(1, 2) AS n ORDER BY generate_series(1, 2)", true),
        ("SELECT generate_series(1, 2), generate_series(3, 4) ORDER BY 1", true),
        ("SELECT *, generate_series(1, 2) FROM (VALUES (10, 20)) source(a, b) ORDER BY 3", true),
        ("SELECT *, generate_series(1, 2) FROM (VALUES (10, 20)) source(a, b) ORDER BY 2", false),
        ("SELECT 1 ORDER BY 1", false),
        ("WITH c AS (SELECT 1) SELECT * FROM c ORDER BY 1", false),
        ("SELECT 1 UNION ALL SELECT 2 ORDER BY 1", true),
        ("WITH c AS (SELECT * FROM generate_series(1, 2)) SELECT * FROM c", true),
        ("WITH c AS (SELECT count(*) FROM generate_series(1, 2)) SELECT * FROM c", false),
        ("WITH c AS (SELECT random()) SELECT * FROM c", true),
        ("WITH c AS NOT MATERIALIZED (SELECT random()) SELECT * FROM c", true),
        ("WITH c AS NOT MATERIALIZED (SELECT 1) SELECT * FROM c", false),
        ("WITH z AS (SELECT 1), a AS (SELECT * FROM z) SELECT * FROM a", false),
        ("WITH RECURSIVE c(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM c WHERE n < 2) SELECT * FROM c", true),
        ("WITH c AS (SELECT 1) SELECT * FROM c UNION ALL SELECT * FROM c", true),
        ("WITH c AS NOT MATERIALIZED (SELECT 1) SELECT * FROM c UNION ALL SELECT * FROM c", false),
    ] {
        engine.sql("BEGIN", &[]).unwrap();
        engine.sql(&format!("DECLARE shaped_cursor CURSOR FOR {query}"), &[]).unwrap();
        let metadata = engine.sql("SELECT is_scrollable FROM pg_cursors WHERE name = 'shaped_cursor'", &[]).unwrap();
        let Some(Value::Bool(actual)) = metadata.value_at(0, 0) else {
            panic!("missing cursor metadata for {query}");
        };
        if *actual == expected {
            let all = engine.sql("FETCH ALL FROM shaped_cursor", &[]).unwrap_or_else(|error| panic!("{query}: {error}"));
            assert!(!all.rows.is_empty(), "{query}");
            let backward = engine.sql("FETCH BACKWARD 1 FROM shaped_cursor", &[]);
            if expected {
                let backward = backward.unwrap();
                assert_eq!(backward.rows.len(), 1, "{query}");
                for column in 0..all.columns.len() {
                    assert_eq!(backward.value_at(0, column), all.value_at(all.rows.len() - 1, column), "{query}");
                }
            } else {
                assert_eq!(backward.unwrap_err().sqlstate(), Some("55000"), "{query}");
            }
        } else {
            mismatches.push((query, *actual, expected));
        }
        engine.sql("ROLLBACK", &[]).unwrap();
    }
    assert!(
        mismatches.is_empty(),
        "default scroll differences: {mismatches:?}"
    );
}

#[test]
fn pg18_cursor_target_sets_preserve_sorting_zip_and_output_slicing() {
    let engine = Engine::new();
    engine.sql("CREATE SEQUENCE srf_order", &[]).unwrap();
    for (query, expected) in [
        ("SELECT generate_series(2, 4) AS n ORDER BY 1 OFFSET 1 LIMIT 1", vec![vec![Some(3)]]),
        ("SELECT generate_series(1, 2) AS a, generate_series(10, 12) AS b ORDER BY 2", vec![vec![Some(1), Some(10)], vec![Some(2), Some(11)], vec![None, Some(12)]]),
        ("SELECT x, generate_series(1, 2) AS n FROM (VALUES (2), (1)) t(x) ORDER BY x OFFSET 1 LIMIT 2", vec![vec![Some(1), Some(2)], vec![Some(2), Some(1)]]),
        ("SELECT x, generate_series(1, 2) AS n FROM (VALUES (1), (1), (2)) t(x) ORDER BY x FETCH FIRST 1 ROW WITH TIES", vec![vec![Some(1), Some(1)], vec![Some(1), Some(2)], vec![Some(1), Some(1)], vec![Some(1), Some(2)]]),
        ("SELECT x, generate_series(nextval('srf_order'), nextval('srf_order')) AS n FROM (VALUES (2), (1)) t(x) ORDER BY x", vec![vec![Some(1), Some(1)], vec![Some(1), Some(2)], vec![Some(2), Some(3)], vec![Some(2), Some(4)]]),
    ] {
        engine.sql("BEGIN", &[]).unwrap();
        engine.sql(&format!("DECLARE set_cursor CURSOR FOR {query}"), &[]).unwrap();
        let result = engine.sql("FETCH ALL FROM set_cursor", &[]).unwrap_or_else(|error| panic!("{query}: {error}"));
        assert_eq!(result.rows.len(), expected.len(), "{query}");
        for (row, expected) in expected.into_iter().enumerate() {
            assert_eq!(result.columns.len(), expected.len(), "{query}");
            for (column, expected) in expected.into_iter().enumerate() {
                assert_eq!(result.value_at(row, column), Some(&expected.map_or(Value::Null, Value::Int)), "{query}: row {row}, column {column}");
            }
        }
        engine.sql("ROLLBACK", &[]).unwrap();
    }
}

#[test]
fn nested_row_marks_allow_explicit_cursor_options_and_disable_implicit_scrolling() {
    let engine = Engine::new();
    engine
        .sql(
            "CREATE TABLE marked(n integer PRIMARY KEY); INSERT INTO marked VALUES (1)",
            &[],
        )
        .unwrap();
    let queries = [
        ("SELECT (SELECT n FROM marked FOR UPDATE)",1),
        ("VALUES ((SELECT n FROM marked FOR UPDATE))",1),
        ("SELECT 10 AS n UNION ALL SELECT 20 ORDER BY 1 LIMIT (SELECT n FROM marked FOR UPDATE)",10),
        ("SELECT 10 AS n UNION ALL SELECT 20 ORDER BY 1 OFFSET (SELECT n FROM marked FOR UPDATE)",20),
        ("SELECT * FROM (SELECT n FROM marked FOR UPDATE) AS x",1),
        ("WITH c AS (SELECT n FROM marked FOR UPDATE) SELECT * FROM c",1),
    ];
    for (query, first) in queries {
        for (options, scrollable) in [
            ("SCROLL CURSOR", true),
            ("CURSOR WITH HOLD", false),
            ("CURSOR", false),
        ] {
            let declare = format!("DECLARE c {options} FOR {query}");
            engine.sql("BEGIN", &[]).unwrap();
            engine
                .sql(&declare, &[])
                .unwrap_or_else(|error| panic!("{declare} failed with {error}"));
            let metadata = engine
                .sql("SELECT is_scrollable FROM pg_cursors WHERE name = 'c'", &[])
                .unwrap();
            assert_eq!(
                metadata.value_at(0, 0),
                Some(&Value::Bool(scrollable)),
                "{declare}"
            );
            let row = engine.sql("FETCH FIRST FROM c", &[]).unwrap();
            assert_eq!(row.value_at(0, 0), Some(&Value::Int(first)), "{declare}");
            engine.sql("ROLLBACK", &[]).unwrap();
        }
    }
}

#[test]
fn cursor_row_marks_keep_target_order_and_use_the_strongest_lock_per_target() {
    let db = Engine::new();
    db.sql(
        "CREATE TABLE marks(n int PRIMARY KEY); INSERT INTO marks VALUES (1)",
        &[],
    )
    .unwrap();
    let cases = [
        (
            "SELECT 1 FROM marks a, marks b FOR SHARE OF b, a FOR UPDATE OF a",
            "FOR SHARE",
        ),
        (
            "SELECT 1 FROM marks a, marks b FOR KEY SHARE OF b, a FOR NO KEY UPDATE OF b",
            "FOR NO KEY UPDATE",
        ),
        ("SELECT 1 FROM marks FOR KEY SHARE", "FOR KEY SHARE"),
        (
            "SELECT 1 FROM marks a, marks b FOR SHARE OF b, a FOR UPDATE",
            "FOR UPDATE",
        ),
        (
            "SELECT * FROM (SELECT n FROM marks FOR UPDATE) AS t FOR SHARE",
            "FOR SHARE",
        ),
        (
            "SELECT * FROM (VALUES (1)) AS x(n) FOR KEY SHARE OF x",
            "FOR KEY SHARE",
        ),
    ];
    for (query, strength) in cases {
        for (options, label, detail) in [
            (
                "SCROLL CURSOR",
                "SCROLL CURSOR",
                "Scrollable cursors must be READ ONLY.",
            ),
            (
                "CURSOR WITH HOLD",
                "CURSOR WITH HOLD",
                "Holdable cursors must be READ ONLY.",
            ),
            (
                "SCROLL CURSOR WITH HOLD",
                "CURSOR WITH HOLD",
                "Holdable cursors must be READ ONLY.",
            ),
        ] {
            let sql = format!("DECLARE c {options} FOR {query}");
            db.sql("BEGIN READ ONLY", &[]).unwrap();
            let error = db.sql(&sql, &[]).expect_err(&sql);
            db.sql("ROLLBACK", &[]).unwrap();
            assert_eq!(error.sqlstate(), Some("0A000"), "{sql}");
            assert_eq!(
                error.to_string(),
                format!("DECLARE {label} ... {strength} is not supported"),
                "{sql}"
            );
            assert_eq!(error.detail(), Some(detail), "{sql}");
        }
    }
}

#[test]
fn cursor_locks_follow_cte_scopes_and_physical_tables() {
    let db = Engine::new();
    db.sql(
        "CREATE TABLE marks(n int PRIMARY KEY); INSERT INTO marks VALUES (1);
            CREATE TEMP TABLE local_marks(n int); INSERT INTO local_marks VALUES (2)",
        &[],
    )
    .unwrap();
    let cases = [
        "WITH marks AS (SELECT n FROM local_marks) SELECT n FROM marks FOR UPDATE",
        "WITH marks AS (SELECT n FROM local_marks) SELECT (SELECT n FROM marks FOR SHARE)",
        "SELECT 1 FOR SHARE",
        "SELECT n FROM generate_series(1,1) AS n FOR NO KEY UPDATE",
    ];
    for query in cases {
        let sql = format!("DECLARE c SCROLL CURSOR FOR {query}");
        db.sql("BEGIN READ ONLY", &[]).unwrap();
        db.sql(&sql, &[])
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
        db.sql("FETCH FIRST FROM c", &[]).unwrap();
        db.sql("ROLLBACK", &[]).unwrap();
    }
    let cases = [
        (
            "SELECT 1 FROM marks a, local_marks b FOR SHARE OF b FOR KEY SHARE OF a",
            "FOR SHARE",
        ),
        (
            "SELECT * FROM (SELECT * FROM marks) v FOR SHARE OF v",
            "FOR SHARE",
        ),
        (
            "SELECT n FROM marks FOR SHARE FOR NO KEY UPDATE",
            "FOR NO KEY UPDATE",
        ),
        (
            "WITH marks AS (SELECT * FROM marks FOR UPDATE) SELECT * FROM marks",
            "FOR UPDATE",
        ),
        (
            "WITH marks AS (SELECT * FROM local_marks) SELECT * FROM public.marks FOR KEY SHARE",
            "FOR KEY SHARE",
        ),
    ];
    for (query, strength) in cases {
        db.sql("BEGIN READ ONLY", &[]).unwrap();
        let error = db.sql(query, &[]).expect_err(query);
        db.sql("ROLLBACK", &[]).unwrap();
        assert_eq!(error.sqlstate(), Some("25006"), "{query}");
        assert_eq!(
            error.to_string(),
            format!("cannot execute SELECT {strength} in a read-only transaction"),
            "{query}"
        );
    }
}

#[test]
fn procedural_scroll_checks_physical_targets_and_preserves_the_query_position() {
    let db = Engine::new();
    db.sql(
        "CREATE TABLE marks(n int PRIMARY KEY); INSERT INTO marks VALUES (1)",
        &[],
    )
    .unwrap();
    let open = |query: &str| {
        db.sql(
            &format!("DO $$ DECLARE c refcursor; BEGIN OPEN c SCROLL FOR {query}; END $$"),
            &[],
        )
    };
    open("SELECT * FROM (VALUES (1)) AS x(n) FOR KEY SHARE OF x").unwrap();
    let error = open("SELECT (SELECT n FROM marks FOR SHARE)").unwrap_err();
    assert_eq!(error.sqlstate(), Some("0A000"));
    assert_eq!(
        error.to_string(),
        "DECLARE SCROLL CURSOR ... FOR UPDATE/SHARE is not supported"
    );
    assert_eq!(
        error.detail(),
        Some("Scrollable cursors must be READ ONLY.")
    );
    let query = "SELECT n FROM marks FOR NO KEY UPDATE OF absent";
    let error = open(query).unwrap_err();
    assert_eq!(error.sqlstate(), Some("42P01"));
    assert_eq!(error.position(), None);
    assert_eq!(error.internal_query(), Some(query));
    assert_eq!(error.internal_position(), Some(42));
}

#[test]
fn query_binding_precedes_row_lock_diagnostics_in_sql_and_procedural_cursors() {
    let db = Engine::new();
    db.sql("CREATE TABLE marks(n int PRIMARY KEY)", &[])
        .unwrap();
    for (query, state, position) in [
        (
            "SELECT n FROM unknown_table FOR UPDATE OF absent",
            "42P01",
            Some(15),
        ),
        ("SELECT n FROM absent FOR SHARE", "42P01", Some(15)),
        (
            "SELECT 1 AS \"수\" FROM public.absent AS a FOR SHARE OF a",
            "42P01",
            Some(22),
        ),
        (
            "SELECT n FROM (SELECT n FROM public.absent) AS v FOR UPDATE OF v",
            "42P01",
            Some(30),
        ),
        (
            "SELECT n FROM marks t, marks s FOR SHARE OF absent",
            "42702",
            Some(8),
        ),
        (
            "SELECT n FROM marks t, marks s FOR SHARE OF public.marks",
            "42702",
            Some(8),
        ),
        (
            "SELECT bad FROM marks FOR UPDATE OF absent",
            "42703",
            Some(8),
        ),
        (
            "SELECT DISTINCT bad FROM marks FOR UPDATE OF absent",
            "42703",
            Some(17),
        ),
        (
            "SELECT bad FROM generate_series(1,2) AS f FOR UPDATE OF f",
            "42703",
            Some(8),
        ),
        (
            "SELECT m.n FROM marks m FOR UPDATE OF missing, public.marks",
            "42P01",
            Some(39),
        ),
        (
            "SELECT DISTINCT n FROM marks FOR UPDATE OF missing",
            "0A000",
            None,
        ),
        (
            "SELECT n FROM marks FOR NO KEY UPDATE OF missing FOR SHARE OF marks",
            "42P01",
            Some(42),
        ),
    ] {
        let direct = db.sql(query, &[]).expect_err(query);
        assert_eq!(direct.sqlstate(), Some(state), "{query}: {direct}");
        assert_eq!(direct.position(), position, "{query}: {direct}");
        let prefix = "DECLARE c SCROLL CURSOR FOR ";
        db.sql("BEGIN", &[]).unwrap();
        let cursor = db.sql(&format!("{prefix}{query}"), &[]).expect_err(query);
        db.sql("ROLLBACK", &[]).unwrap();
        assert_eq!(cursor.sqlstate(), direct.sqlstate(), "{query}");
        assert_eq!(cursor.to_string(), direct.to_string(), "{query}");
        assert_eq!(
            cursor.position(),
            position.map(|p| p + u32::try_from(prefix.len()).unwrap()),
            "{query}"
        );
        for statement in [
            format!("DECLARE c refcursor; BEGIN OPEN c SCROLL FOR {query}; END"),
            format!("DECLARE c SCROLL CURSOR FOR {query}; BEGIN OPEN c; END"),
            format!("DECLARE c refcursor; BEGIN OPEN c SCROLL FOR EXECUTE '{query}'; END"),
            format!("DECLARE r record; BEGIN FOR r IN {query} LOOP NULL; END LOOP; END"),
            format!("DECLARE r record; BEGIN FOR r IN EXECUTE '{query}' LOOP NULL; END LOOP; END"),
            format!("BEGIN EXECUTE '{query}'; END"),
        ] {
            let procedural = db
                .sql(&format!("DO $$ {statement} $$"), &[])
                .expect_err(&statement);
            assert_eq!(procedural.sqlstate(), direct.sqlstate(), "{statement}");
            assert_eq!(procedural.to_string(), direct.to_string(), "{statement}");
            assert_eq!(procedural.position(), None, "{statement}");
            assert_eq!(procedural.internal_position(), position, "{statement}");
            assert_eq!(
                procedural.internal_query(),
                position.map(|_| query),
                "{statement}"
            );
        }
    }
}
