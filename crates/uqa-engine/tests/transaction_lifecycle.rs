//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Engine-level transaction lifecycle convenience methods for begin, commit,
//! rollback, and savepoint operations.

use uqa_engine::Engine;
use uqa_sql::ast::ColumnType;
use uqa_storage::document_store::Document;

#[path = "transaction_lifecycle/text_commit.rs"]
mod text_commit;

fn shown(engine: &Engine, name: &str) -> String {
    let result = engine.sql(&format!("SHOW {name}"), &[]).unwrap();
    let uqa_core::Value::Str(value) = &result.rows[0][name] else {
        panic!("SHOW {name} did not return text");
    };
    value.clone()
}

fn integer_column(result: &uqa_sql::SQLResult, name: &str) -> Vec<i64> {
    result
        .rows
        .iter()
        .map(|row| match row.get(name) {
            Some(uqa_core::Value::Int(value)) => *value,
            other => panic!("expected integer column {name}, got {other:?}"),
        })
        .collect()
}

fn assert_integer_query<const N: usize>(
    engine: &Engine,
    sql: &str,
    column: &str,
    expected: [i64; N],
) {
    assert_eq!(
        integer_column(&engine.sql(sql, &[]).unwrap(), column),
        expected
    );
}

#[test]
fn begin_commit_round_trip() {
    let eng = Engine::new();
    assert_eq!(eng.transaction_depth(), 0);
    eng.begin().unwrap();
    assert_eq!(eng.transaction_depth(), 1);
    eng.commit().unwrap();
    assert_eq!(eng.transaction_depth(), 0);
}

#[test]
fn nested_begin_commit_pops_one_frame_at_a_time() {
    let eng = Engine::new();
    eng.begin().unwrap();
    eng.begin().unwrap();
    assert_eq!(eng.transaction_depth(), 2);
    eng.commit().unwrap();
    assert_eq!(eng.transaction_depth(), 1);
    eng.rollback().unwrap();
    assert_eq!(eng.transaction_depth(), 0);
}

#[test]
fn user_savepoint_names_cannot_alias_nested_transaction_checkpoints() {
    let directory = tempfile::tempdir().unwrap();
    let eng = Engine::open(&directory.path().join("savepoint-identity.db")).unwrap();
    eng.sql("CREATE TABLE savepoint_rows (id INTEGER)", &[])
        .unwrap();
    eng.begin().unwrap();
    eng.sql("INSERT INTO savepoint_rows VALUES (1)", &[])
        .unwrap();
    eng.begin().unwrap();
    eng.sql("INSERT INTO savepoint_rows VALUES (2)", &[])
        .unwrap();
    eng.savepoint("__uqa_nested_tx_1").unwrap();
    eng.sql("INSERT INTO savepoint_rows VALUES (3)", &[])
        .unwrap();

    eng.rollback().unwrap();
    eng.commit().unwrap();

    let rows = eng
        .sql("SELECT id FROM savepoint_rows ORDER BY id", &[])
        .unwrap();
    assert_eq!(rows.rows.len(), 1);
    assert_eq!(rows.rows[0]["id"], uqa_core::Value::Int(1));
}

#[test]
fn savepoint_release_round_trip() {
    let eng = Engine::new();
    eng.begin().unwrap();
    eng.savepoint("sp1").unwrap();
    eng.release_savepoint("sp1").unwrap();
    eng.commit().unwrap();
    assert_eq!(eng.transaction_depth(), 0);
}

#[test]
fn rollback_to_savepoint_keeps_frame_open() {
    let eng = Engine::new();
    eng.begin().unwrap();
    eng.savepoint("sp1").unwrap();
    eng.rollback_to_savepoint("sp1").unwrap();
    assert_eq!(eng.transaction_depth(), 1);
    eng.rollback().unwrap();
    assert_eq!(eng.transaction_depth(), 0);
}

#[path = "transaction_lifecycle/fixed_snapshot_changes.rs"]
mod fixed_snapshot_changes;
#[path = "transaction_lifecycle/pg18_cursors.rs"]
mod pg18_cursors;
#[path = "transaction_lifecycle/pg18_isolation.rs"]
mod pg18_isolation;
#[path = "transaction_lifecycle/pg18_vacuum_xmin.rs"]
mod pg18_vacuum_xmin;
#[path = "transaction_lifecycle/tuple_headers.rs"]
mod tuple_headers;

#[test]
fn savepoint_order_invalidates_descendants_and_preserves_shadowed_names() {
    let eng = Engine::new();
    eng.begin().unwrap();
    eng.savepoint("dup").unwrap();
    eng.sql("CREATE SCHEMA first_level", &[]).unwrap();
    eng.savepoint("dup").unwrap();
    eng.sql("CREATE SCHEMA second_level", &[]).unwrap();

    eng.rollback_to_savepoint("dup").unwrap();
    assert!(eng.has_schema("first_level").unwrap());
    assert!(!eng.has_schema("second_level").unwrap());
    eng.release_savepoint("dup").unwrap();
    eng.rollback_to_savepoint("dup").unwrap();
    assert!(!eng.has_schema("first_level").unwrap());

    eng.savepoint("outer").unwrap();
    eng.savepoint("inner").unwrap();
    eng.rollback_to_savepoint("outer").unwrap();
    assert!(eng.release_savepoint("inner").is_err());
    // PostgreSQL 18: a failed savepoint command aborts the transaction, so commands report 25P02 until ROLLBACK TO an earlier savepoint clears it.
    let error = eng.release_savepoint("outer").unwrap_err();
    assert_eq!(error.sqlstate(), Some("25P02"));
    eng.rollback_to_savepoint("outer").unwrap();
    eng.release_savepoint("outer").unwrap();
    eng.commit().unwrap();
    assert!(!eng.has_schema("first_level").unwrap());
}

#[test]
fn close_drops_open_transactions() {
    let eng = Engine::new();
    eng.begin().unwrap();
    eng.begin().unwrap();
    assert_eq!(eng.transaction_depth(), 2);
    eng.close().unwrap();
    assert_eq!(eng.transaction_depth(), 0);
}

#[test]
fn commit_without_begin_errors() {
    let eng = Engine::new();
    assert!(eng.commit().is_err());
}

#[test]
fn sql_commit_and_rollback_without_begin_warn_instead_of_erroring() {
    let eng = Engine::new();
    eng.sql("COMMIT", &[]).unwrap();
    eng.sql("ROLLBACK", &[]).unwrap();
    assert_eq!(
        eng.take_sql_notices(),
        vec![
            uqa_engine::SQLNotice::warning("there is no transaction in progress")
                .with_sqlstate("25P01"),
            uqa_engine::SQLNotice::warning("there is no transaction in progress")
                .with_sqlstate("25P01"),
        ]
    );
}

#[test]
fn sql_begin_inside_a_transaction_block_warns_and_the_first_commit_commits() {
    let eng = Engine::new();
    eng.sql("CREATE TABLE nested_begin (a integer)", &[])
        .unwrap();
    for sql in [
        "BEGIN",
        "INSERT INTO nested_begin VALUES (1)",
        "BEGIN",
        "SAVEPOINT s",
        "BEGIN",
        "ROLLBACK TO SAVEPOINT s",
        "COMMIT",
        "ROLLBACK",
    ] {
        eng.sql(sql, &[])
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
    let in_progress = uqa_engine::SQLNotice::warning("there is already a transaction in progress")
        .with_sqlstate("25001");
    assert_eq!(
        eng.take_sql_notices(),
        vec![
            in_progress.clone(),
            in_progress,
            uqa_engine::SQLNotice::warning("there is no transaction in progress")
                .with_sqlstate("25P01"),
        ]
    );
    assert_eq!(eng.transaction_depth(), 0);
    assert_integer_query(
        &eng,
        "SELECT count(*) AS count FROM nested_begin",
        "count",
        [1],
    );
}

#[test]
fn set_local_and_set_transaction_outside_a_transaction_block_warn_and_last_one_statement() {
    let eng = Engine::new();
    let search_path = shown(&eng, "search_path");
    let not_in_block = |command: &str| {
        uqa_engine::SQLNotice::warning(format!("{command} can only be used in transaction blocks"))
            .with_sqlstate("25P01")
    };
    eng.sql("SET LOCAL search_path = pg_catalog", &[]).unwrap();
    assert_eq!(eng.take_sql_notices(), vec![not_in_block("SET LOCAL")]);
    assert_eq!(shown(&eng, "search_path"), search_path);
    eng.sql("SET TRANSACTION ISOLATION LEVEL SERIALIZABLE", &[])
        .unwrap();
    assert_eq!(
        eng.take_sql_notices(),
        vec![not_in_block("SET TRANSACTION")]
    );
    assert_eq!(shown(&eng, "transaction_isolation"), "read committed");
    // A multi-statement query runs in an implicit transaction block, and a function in its caller's transaction.
    let batch = eng
        .sql("SET LOCAL search_path = pg_catalog; SHOW search_path", &[])
        .unwrap();
    assert_eq!(
        batch.rows[0]["search_path"],
        uqa_core::Value::Str("pg_catalog".into())
    );
    eng.sql(
        "DO $$ BEGIN SET LOCAL search_path = pg_catalog; END $$",
        &[],
    )
    .unwrap();
    eng.sql("BEGIN; SET LOCAL search_path = pg_catalog", &[])
        .unwrap();
    assert_eq!(shown(&eng, "search_path"), "pg_catalog");
    eng.sql("COMMIT", &[]).unwrap();
    assert_eq!(eng.take_sql_notices().len(), 0);
    assert_eq!(shown(&eng, "search_path"), search_path);
}

#[test]
fn side_effecting_selects_use_statement_rollback_in_memory() {
    let eng = Engine::new();

    // The inner graph function determines the zero denominator before
    // the division fails. The failed SELECT must still remove the graph it created.
    let graph_error = eng
        .sql(
            "SELECT 1 / CASE WHEN graph_create('transient_graph')
                    THEN 0 ELSE 1 END",
            &[],
        )
        .unwrap_err();
    assert_ne!(graph_error.to_string(), "");
    assert!(!eng.has_graph("transient_graph").unwrap());

    // Mutating table functions live in SourcePlan rather than ScalarExpr.
    // Their source row feeds the failing cast, proving creation happened
    // before the outer projection failed and was rolled back.
    let analyzer_error = eng
        .sql(
            "SELECT CAST(created AS INTEGER)
             FROM create_analyzer(
                'transient_analyzer',
                '{\"tokenizer\":\"keyword\"}'
             ) AS made(created)",
            &[],
        )
        .unwrap_err();
    assert!(analyzer_error
        .to_string()
        .to_ascii_lowercase()
        .contains("integer"));
    assert!(!eng
        .list_named_analyzers()
        .unwrap()
        .contains(&"transient_analyzer".to_string()));

    // Scalar mutators nested under both a subquery source and a CTE must be
    // discovered by the same classifier.
    eng.sql("CREATE TABLE udf_rows (id INTEGER PRIMARY KEY)", &[])
        .unwrap();
    let nested_error = eng
        .sql(
            "WITH nested AS (
                SELECT changed
                FROM (SELECT graph_create('nested_graph') AS changed) AS child
             )
             SELECT 1 / CASE WHEN changed THEN 0 ELSE 1 END FROM nested",
            &[],
        )
        .unwrap_err();
    assert_ne!(nested_error.to_string(), "");
    assert!(!eng.has_graph("nested_graph").unwrap());

    // A registered routine can hide DML behind an ordinary Func node. The
    // outer division error happens after the INSERT and must roll it back.
    eng.sql(
        "CREATE FUNCTION mutate_then_return() RETURNS INTEGER AS $$
         BEGIN
           INSERT INTO udf_rows (id) VALUES (1);
           RETURN 1;
         END;
         $$ LANGUAGE plpgsql",
        &[],
    )
    .unwrap();
    eng.sql(
        "SELECT 1 / CASE WHEN mutate_then_return() = 1 THEN 0 ELSE 1 END",
        &[],
    )
    .unwrap_err();
    let count = eng.sql("SELECT count(*) AS n FROM udf_rows", &[]).unwrap();
    assert_eq!(count.rows[0]["n"], uqa_core::Value::Int(0));

    // cypher() can mutate an existing graph from a SourcePlan::Function.
    // Returning the created property makes the outer cast fail only after
    // the graph write has happened.
    eng.sql("SELECT ag_catalog.create_graph('cypher_tx')", &[])
        .unwrap();
    eng.sql(
        "SELECT CAST(name AS INTEGER)
         FROM cypher('cypher_tx', $$
            CREATE (n:Person {name: 'not-an-integer'})
            RETURN n.name
         $$) AS (name text)",
        &[],
    )
    .unwrap_err();
    let cypher_rows = eng
        .sql(
            "SELECT * FROM cypher('cypher_tx', $$
                MATCH (n:Person) RETURN n.name
             $$) AS (name text)",
            &[],
        )
        .unwrap();
    assert_eq!(cypher_rows.rows.len(), 0);

    // PostgreSQL's per-session RNG is nontransactional. A failed outer
    // expression leaves each draw consumed even though SQL mutations roll back.
    assert_failed_random_draws_remain_consumed(&eng);
}

fn assert_failed_random_draws_remain_consumed(eng: &Engine) {
    let baseline = Engine::new();
    baseline.sql("SELECT setseed(0.25)", &[]).unwrap();
    baseline.sql("SELECT random()", &[]).unwrap();
    let expected = baseline.sql("SELECT random() AS value", &[]).unwrap();
    eng.sql("SELECT setseed(0.25)", &[]).unwrap();
    eng.sql("SELECT 1 / (random() * 0)::integer", &[])
        .unwrap_err();
    let actual = eng.sql("SELECT random() AS value", &[]).unwrap();
    assert_eq!(actual.rows[0]["value"], expected.rows[0]["value"]);

    let baseline = Engine::new();
    baseline.sql("SELECT setseed(0.25)", &[]).unwrap();
    baseline
        .sql("SELECT random(-10::bigint, 10::bigint)", &[])
        .unwrap();
    let expected = baseline.sql("SELECT random() AS value", &[]).unwrap();
    eng.sql("SELECT setseed(0.25)", &[]).unwrap();
    eng.sql("SELECT 1 / (random(-10::bigint, 10::bigint) * 0)", &[])
        .unwrap_err();
    let actual = eng.sql("SELECT random() AS value", &[]).unwrap();
    assert_eq!(actual.rows[0]["value"], expected.rows[0]["value"]);
}

#[test]
fn side_effecting_select_rollback_matches_memory_and_catalog_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("side_effecting_select.db");

    {
        let eng = Engine::open(&path).unwrap();
        eng.sql(
            "SELECT 1 / CASE WHEN graph_create('transient_graph')
                    THEN 0 ELSE 1 END",
            &[],
        )
        .unwrap_err();
        assert!(!eng.has_graph("transient_graph").unwrap());
    }

    let reopened = Engine::open(&path).unwrap();
    assert!(!reopened.has_graph("transient_graph").unwrap());
}

#[test]
fn explicit_memory_rollback_restores_every_sql_owned_registry() {
    let eng = Engine::new();
    eng.sql("SET work_mem = '8MB'", &[]).unwrap();
    eng.create_graph("base_graph").unwrap();

    eng.sql("BEGIN", &[]).unwrap();
    eng.sql("CREATE SCHEMA tx_schema", &[]).unwrap();
    eng.sql("SET search_path TO tx_schema, public", &[])
        .unwrap();
    eng.sql("SET work_mem = '16MB'", &[]).unwrap();
    eng.sql("CREATE VIEW tx_view AS SELECT 1 AS n", &[])
        .unwrap();
    eng.sql("CREATE SEQUENCE tx_sequence", &[]).unwrap();
    eng.sql("PREPARE tx_prepared AS SELECT 1 AS n", &[])
        .unwrap();
    eng.sql(
        "CREATE FUNCTION tx_function() RETURNS INTEGER
         LANGUAGE SQL AS 'SELECT 7'",
        &[],
    )
    .unwrap();
    eng.sql(
        "CREATE SERVER tx_server FOREIGN DATA WRAPPER memory_fdw
         OPTIONS (kind 'memory')",
        &[],
    )
    .unwrap();
    eng.sql(
        "CREATE FOREIGN TABLE tx_remote (id INTEGER)
         SERVER tx_server OPTIONS (source 'memory')",
        &[],
    )
    .unwrap();
    eng.sql("SELECT graph_create('tx_graph')", &[]).unwrap();
    eng.sql(
        "SELECT * FROM create_analyzer(
            'tx_analyzer', '{\"tokenizer\":\"keyword\"}'
         )",
        &[],
    )
    .unwrap();
    eng.build_path_index("tx_path", "base_graph", &[vec!["knows".into()]])
        .unwrap();
    eng.save_scoring_params("tx_score", "{\"alpha\":1}")
        .unwrap();
    eng.save_model(
        "tx_model",
        &uqa_ml::DeepModel {
            layers: Vec::new(),
            alpha: 0.0,
            gating: uqa_ml::GatingSpec::None,
        },
    )
    .unwrap();
    eng.sql("ROLLBACK", &[]).unwrap();

    assert!(!eng.list_schemas().unwrap().contains(&"tx_schema".into()));
    assert!(!eng.list_views().unwrap().contains(&"tx_view".into()));
    assert!(!eng.has_graph("tx_graph").unwrap());
    assert!(!eng
        .list_named_analyzers()
        .unwrap()
        .contains(&"tx_analyzer".into()));
    assert!(!eng
        .list_foreign_servers()
        .unwrap()
        .contains(&"tx_server".into()));
    assert!(!eng
        .list_foreign_tables()
        .unwrap()
        .contains(&"tx_remote".into()));
    assert_eq!(eng.list_path_indexes().unwrap().len(), 0);
    assert!(eng.load_scoring_params("tx_score").unwrap().is_none());
    assert!(eng.load_model("tx_model").unwrap().is_none());
    assert!(eng.sql("SELECT tx_function()", &[]).is_err());
    assert_eq!(
        eng.sql("EXECUTE tx_prepared", &[]).unwrap().rows[0]["n"],
        uqa_core::Value::Int(1)
    );
    assert!(eng.currval("tx_sequence").is_err());

    let work_mem = eng.sql("SHOW work_mem", &[]).unwrap();
    assert_eq!(
        work_mem.rows[0]["work_mem"],
        uqa_core::Value::Str("8MB".into())
    );
    assert_eq!(eng.search_path(), vec!["$user", "public"]);
}

#[test]
fn memory_savepoint_restores_registry_state_without_losing_earlier_changes() {
    let eng = Engine::new();
    eng.sql("BEGIN", &[]).unwrap();
    eng.sql("SELECT graph_create('before_savepoint')", &[])
        .unwrap();
    eng.sql("SAVEPOINT registry_point", &[]).unwrap();
    eng.sql("SELECT graph_create('after_savepoint')", &[])
        .unwrap();
    eng.sql("CREATE SCHEMA after_savepoint_schema", &[])
        .unwrap();

    eng.sql("ROLLBACK TO SAVEPOINT registry_point", &[])
        .unwrap();
    assert!(eng.has_graph("before_savepoint").unwrap());
    assert!(!eng.has_graph("after_savepoint").unwrap());
    assert!(!eng
        .list_schemas()
        .unwrap()
        .contains(&"after_savepoint_schema".into()));
    eng.sql("COMMIT", &[]).unwrap();
    assert!(eng.has_graph("before_savepoint").unwrap());
}

#[test]
fn persistent_rollback_restores_transactional_session_state_but_not_random_state() {
    let directory = tempfile::tempdir().unwrap();
    let engine = Engine::open(&directory.path().join("session-state.db")).unwrap();
    engine.sql("CREATE SCHEMA base", &[]).unwrap();
    engine.sql("SET search_path TO base, public", &[]).unwrap();
    engine.sql("SET work_mem = '8MB'", &[]).unwrap();
    engine.sql("SELECT setseed(0.25)", &[]).unwrap();

    let baseline = Engine::new();
    baseline.sql("SELECT setseed(-0.5)", &[]).unwrap();
    let expected_outer = baseline.sql("SELECT random() AS value", &[]).unwrap();

    engine.sql("BEGIN", &[]).unwrap();
    engine.sql("SET search_path TO public", &[]).unwrap();
    engine.sql("SET work_mem = '16MB'", &[]).unwrap();
    engine.sql("SELECT setseed(-0.5)", &[]).unwrap();
    engine
        .sql("PREPARE rolled_back AS SELECT 1 AS value", &[])
        .unwrap();
    engine.sql("ROLLBACK", &[]).unwrap();

    assert_eq!(engine.search_path(), vec!["base", "public"]);
    assert_eq!(
        engine.sql("SHOW work_mem", &[]).unwrap().rows[0]["work_mem"],
        uqa_core::Value::Str("8MB".into())
    );
    assert_eq!(
        engine.sql("EXECUTE rolled_back", &[]).unwrap().rows[0]["value"],
        uqa_core::Value::Int(1)
    );
    assert_eq!(
        engine.sql("SELECT random() AS value", &[]).unwrap().rows[0]["value"],
        expected_outer.rows[0]["value"]
    );

    engine.sql("BEGIN", &[]).unwrap();
    engine.sql("SET work_mem = '12MB'", &[]).unwrap();
    engine.sql("SELECT setseed(0.5)", &[]).unwrap();
    engine.sql("SAVEPOINT session_point", &[]).unwrap();

    let savepoint_baseline = Engine::new();
    savepoint_baseline
        .sql("SELECT setseed(-0.75)", &[])
        .unwrap();
    let expected_savepoint = savepoint_baseline
        .sql("SELECT random() AS value", &[])
        .unwrap();

    engine.sql("SET search_path TO public", &[]).unwrap();
    engine.sql("SET work_mem = '20MB'", &[]).unwrap();
    engine.sql("SELECT setseed(-0.75)", &[]).unwrap();
    engine
        .sql("PREPARE after_savepoint AS SELECT 2 AS value", &[])
        .unwrap();
    engine
        .sql("ROLLBACK TO SAVEPOINT session_point", &[])
        .unwrap();

    assert_eq!(engine.search_path(), vec!["base", "public"]);
    assert_eq!(
        engine.sql("SHOW work_mem", &[]).unwrap().rows[0]["work_mem"],
        uqa_core::Value::Str("12MB".into())
    );
    assert_eq!(
        engine.sql("EXECUTE after_savepoint", &[]).unwrap().rows[0]["value"],
        uqa_core::Value::Int(2)
    );
    let execute_error = engine.sql("EXECUTE absent_statement", &[]).unwrap_err();
    let aborted = engine.sql("SELECT 1", &[]).unwrap_err();
    assert_eq!(aborted.sqlstate(), Some("25P02"), "{execute_error}");
    engine
        .sql("ROLLBACK TO SAVEPOINT session_point", &[])
        .unwrap();
    assert_eq!(
        engine.sql("SELECT random() AS value", &[]).unwrap().rows[0]["value"],
        expected_savepoint.rows[0]["value"]
    );
    engine.sql("ROLLBACK", &[]).unwrap();
}

#[test]
fn persistent_rollback_rebinds_physical_analyzers_from_durable_registry() {
    let directory = tempfile::tempdir().unwrap();
    let engine = Engine::open(&directory.path().join("analyzer-rollback.db")).unwrap();
    engine
        .sql(
            "CREATE TABLE docs (id INTEGER PRIMARY KEY, body TEXT); \
             CREATE INDEX docs_body_fts ON docs USING gin (body); \
             INSERT INTO docs (id, body) VALUES (1, 'hello world')",
            &[],
        )
        .unwrap();
    engine
        .register_named_analyzer("whole_value", r#"{"tokenizer":"keyword"}"#)
        .unwrap();
    assert_eq!(
        engine
            .sql("SELECT id FROM docs WHERE text_match(body, 'hello')", &[])
            .unwrap()
            .rows
            .len(),
        1
    );

    engine.begin().unwrap();
    engine
        .set_table_field_analyzer("docs", "body", "whole_value", "both")
        .unwrap();
    assert_eq!(
        engine
            .sql("SELECT id FROM docs WHERE text_match(body, 'hello')", &[])
            .unwrap()
            .rows
            .len(),
        0
    );
    engine.rollback().unwrap();

    assert_eq!(engine.table_field_analyzer("docs", "body").unwrap(), None);
    assert_eq!(
        engine
            .sql("SELECT id FROM docs WHERE text_match(body, 'hello')", &[])
            .unwrap()
            .rows
            .len(),
        1
    );
}
