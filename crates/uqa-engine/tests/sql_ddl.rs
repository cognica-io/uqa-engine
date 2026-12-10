//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL DDL coverage.

use uqa_core::Value;
use uqa_engine::Engine;

fn exec(engine: &Engine, sql: &str) {
    engine.sql(sql, &[]).unwrap();
}

fn query(engine: &Engine, sql: &str) -> uqa_sql::SQLResult {
    engine.sql(sql, &[]).unwrap()
}

fn assert_err_contains(engine: &Engine, sql: &str, needle: &str) {
    let err = engine.sql(sql, &[]).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains(needle),
        "expected error containing `{needle}`, got `{msg}`"
    );
}

fn assert_err_with_sqlstate(engine: &Engine, sql: &str, sqlstate: &str, message: &str) {
    let error = engine.sql(sql, &[]).unwrap_err();
    assert_eq!(
        error.sqlstate(),
        Some(sqlstate),
        "unexpected error: {error}"
    );
    assert_eq!(error.to_string(), message);
}

fn assert_err_sqlstate(engine: &Engine, sql: &str, sqlstate: &str) {
    let error = engine.sql(sql, &[]).unwrap_err();
    assert_eq!(
        error.sqlstate(),
        Some(sqlstate),
        "unexpected error: {error}"
    );
}

fn engine_with_users() -> Engine {
    let engine = Engine::new();
    exec(
        &engine,
        "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT, age INTEGER)",
    );
    exec(
        &engine,
        "INSERT INTO users (id, name, age) VALUES (1, 'Alice', 30)",
    );
    exec(
        &engine,
        "INSERT INTO users (id, name, age) VALUES (2, 'Bob', 25)",
    );
    exec(
        &engine,
        "INSERT INTO users (id, name, age) VALUES (3, 'Carol', 35)",
    );
    engine
}

#[test]
fn create_table_if_not_exists_checks_the_relation_before_its_definition() {
    let engine = Engine::new();
    engine
        .sql(
            "CREATE TABLE existing_definition_target(marker integer);
             CREATE TABLE IF NOT EXISTS existing_definition_target(id missing_type PRIMARY KEY CHECK (missing_column > 0)) WITH (fillfactor = 70);",
            &[],
        )
        .unwrap();
    for sql in [
        "CREATE TABLE IF NOT EXISTS existing_definition_target(id integer, id text)",
        "CREATE TABLE IF NOT EXISTS existing_definition_target(id integer PRIMARY KEY, other integer PRIMARY KEY)",
        "CREATE TABLE IF NOT EXISTS existing_definition_target(id integer) INHERITS (missing_parent)",
        "CREATE TABLE IF NOT EXISTS existing_definition_target OF missing_type",
        "CREATE TABLE IF NOT EXISTS existing_definition_target(id serial)",
        "CREATE TABLE IF NOT EXISTS existing_definition_target(id integer) USING missing_access_method",
        "CREATE TABLE IF NOT EXISTS existing_definition_target(id integer) TABLESPACE missing_tablespace",
    ] {
        engine.sql(sql, &[]).unwrap();
    }
    let notices = engine.take_sql_notices();
    assert_eq!(notices.len(), 8);
    assert!(notices.iter().all(|notice| notice
        == &uqa_engine::SQLNotice::notice(
            "relation \"existing_definition_target\" already exists, skipping"
        )
        .with_sqlstate("42P07")));
    let columns = engine
        .describe_table("existing_definition_target")
        .unwrap()
        .unwrap();
    assert_eq!(columns.len(), 1);
    assert_eq!(columns[0].name, "marker");
    assert!(engine
        .sequence_state("existing_definition_target_id_seq")
        .unwrap()
        .is_none());

    engine
        .sql(
            "CREATE SEQUENCE existing_definition_sequence;
             CREATE TABLE IF NOT EXISTS existing_definition_sequence(id missing_type)",
            &[],
        )
        .unwrap();
    assert_eq!(
        engine.take_sql_notices(),
        vec![uqa_engine::SQLNotice::notice(
            "relation \"existing_definition_sequence\" already exists, skipping"
        )
        .with_sqlstate("42P07")]
    );

    let error = engine
        .sql(
            "CREATE TABLE IF NOT EXISTS absent_definition_target(id missing_type)",
            &[],
        )
        .expect_err("a free target must analyze its definition");
    assert_eq!(error.sqlstate(), Some("42704"));
    assert!(error.to_string().contains("missing_type"));
    let error = engine
        .sql(
            "CREATE TABLE IF NOT EXISTS absent_option_target(id integer) WITH (fillfactor = 70)",
            &[],
        )
        .expect_err("unsupported options must still fail for a free target");
    assert_eq!(error.sqlstate(), Some("0A000"));
    assert!(error.to_string().contains("storage options"));

    let create = "CREATE TABLE IF NOT EXISTS cached_definition_target(id integer)";
    engine.sql(create, &[]).unwrap();
    engine.sql(create, &[]).unwrap();
    assert_eq!(
        engine.take_sql_notices(),
        vec![uqa_engine::SQLNotice::notice(
            "relation \"cached_definition_target\" already exists, skipping"
        )
        .with_sqlstate("42P07")]
    );
}

fn engine_with_parents() -> Engine {
    let engine = Engine::new();
    exec(
        &engine,
        "CREATE TABLE parents (id INT PRIMARY KEY, name TEXT)",
    );
    exec(&engine, "INSERT INTO parents VALUES (1, 'Parent1')");
    exec(&engine, "INSERT INTO parents VALUES (2, 'Parent2')");
    engine
}

fn create_children(engine: &Engine) {
    exec(
        engine,
        "CREATE TABLE children \
         (id INT PRIMARY KEY, parent_id INT REFERENCES parents(id), val TEXT)",
    );
}

#[test]
fn alter_table_add_column() {
    let engine = engine_with_users();
    exec(&engine, "ALTER TABLE users ADD COLUMN email TEXT");
    exec(
        &engine,
        "UPDATE users SET email = 'alice@test.com' WHERE id = 1",
    );
    let result = query(&engine, "SELECT email FROM users WHERE id = 1");
    assert_eq!(result.rows[0]["email"], Value::Str("alice@test.com".into()));
}

#[test]
fn alter_table_add_column_duplicate_raises() {
    let engine = engine_with_users();
    assert_err_contains(
        &engine,
        "ALTER TABLE users ADD COLUMN name TEXT",
        "already exists",
    );
}

#[test]
fn alter_table_add_column_with_default() {
    let engine = engine_with_users();
    exec(
        &engine,
        "ALTER TABLE users ADD COLUMN active BOOLEAN DEFAULT TRUE",
    );
    exec(
        &engine,
        "INSERT INTO users (id, name, age) VALUES (4, 'Dave', 28)",
    );
    let result = query(&engine, "SELECT active FROM users WHERE id = 4");
    assert_eq!(result.rows[0]["active"], Value::Bool(true));
}

#[test]
fn boolean_type_is_enforced_and_survives_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("boolean.sqlite");
    {
        let engine = Engine::open(&path).unwrap();
        exec(
            &engine,
            "CREATE TABLE flags (id INTEGER PRIMARY KEY, enabled BOOLEAN)",
        );
        exec(&engine, "INSERT INTO flags VALUES (1, true), (2, 'false')");
        assert_err_contains(
            &engine,
            "INSERT INTO flags VALUES (3, 1)",
            "column \"enabled\" is of type boolean but expression is of type integer",
        );
    }

    let reopened = Engine::open(&path).unwrap();
    let columns = reopened.describe_table("flags").unwrap().unwrap();
    assert!(matches!(columns[1].ty, uqa_sql::ast::ColumnType::Boolean));
    let result = query(&reopened, "SELECT enabled FROM flags ORDER BY id");
    assert_eq!(result.rows[0]["enabled"], Value::Bool(true));
    assert_eq!(result.rows[1]["enabled"], Value::Bool(false));
}

#[test]
fn create_index_using_ivf_accepts_vector_columns() {
    let engine = Engine::new();
    exec(
        &engine,
        "CREATE TABLE docs (id INTEGER PRIMARY KEY, embedding VECTOR(3))",
    );
    exec(
        &engine,
        "CREATE INDEX docs_embedding_ivf ON docs USING ivf (embedding) \
         WITH (lists = 4, probes = 2, train_threshold = 4)",
    );
}

#[test]
fn create_index_using_hnsw_accepts_graph_parameters() {
    let engine = Engine::new();
    exec(
        &engine,
        "CREATE TABLE docs (id INTEGER PRIMARY KEY, embedding VECTOR(3))",
    );
    exec(
        &engine,
        "CREATE INDEX docs_embedding_hnsw ON docs USING hnsw (embedding) \
         WITH (m = 4, ef_construction = 24, ef_search = 12, \
               rebuild_threshold = 32, seed = 7)",
    );
}

#[test]
fn hnsw_rejects_ivf_options_and_invalid_graph_bounds() {
    let engine = Engine::new();
    exec(
        &engine,
        "CREATE TABLE docs (id INTEGER PRIMARY KEY, embedding VECTOR(3))",
    );
    assert_err_contains(
        &engine,
        "CREATE INDEX bad_hnsw ON docs USING hnsw (embedding) WITH (lists = 4)",
        "option `lists` is not supported",
    );
    assert_err_contains(
        &engine,
        "CREATE INDEX bad_hnsw ON docs USING hnsw (embedding) \
         WITH (m = 8, ef_construction = 4)",
        "ef_construction",
    );
    assert_err_contains(
        &engine,
        "CREATE INDEX bad_hnsw ON docs USING hnsw (embedding) \
         WITH (ef_search = 8, ef_search = 16)",
        "duplicates `ef_search`",
    );
}

#[test]
fn vector_field_rejects_a_second_physical_index() {
    let engine = Engine::new();
    exec(
        &engine,
        "CREATE TABLE docs (id INTEGER PRIMARY KEY, embedding VECTOR(3))",
    );
    exec(
        &engine,
        "CREATE INDEX docs_embedding_ivf ON docs USING ivf (embedding)",
    );
    assert_err_contains(
        &engine,
        "CREATE INDEX docs_embedding_hnsw ON docs USING hnsw (embedding)",
        "already has physical vector index",
    );
}

#[test]
fn partition_vector_index_creation_preserves_the_owner_of_each_field() {
    let engine = Engine::new();
    exec(
        &engine,
        "CREATE TABLE p(k int, embedding vector(2)) PARTITION BY RANGE(k);
         CREATE TABLE c PARTITION OF p FOR VALUES FROM (0) TO (10);
         CREATE INDEX child_ivf ON c USING ivf(embedding)",
    );
    assert_err_contains(
        &engine,
        "CREATE INDEX root_hnsw ON p USING hnsw(embedding)",
        "multiple physical vector indexes target",
    );
    assert!(engine.catalog_index("root_hnsw").unwrap().is_none());
    exec(&engine, "CREATE INDEX root_ivf ON p USING ivf(embedding)");
    let attached = query(
        &engine,
        "SELECT count(*) AS n FROM pg_inherits
         WHERE inhrelid = 'child_ivf'::regclass AND inhparent = 'root_ivf'::regclass",
    );
    assert_eq!(attached.rows[0]["n"], Value::Int(1));
}

#[test]
fn alter_table_add_not_null_column_with_default_backfills_existing_rows() {
    let engine = engine_with_users();
    exec(
        &engine,
        "ALTER TABLE users ADD COLUMN retrieval_top_k INTEGER NOT NULL DEFAULT 0",
    );
    exec(&engine, "UPDATE users SET age = age + 1 WHERE id = 1");

    let result = query(&engine, "SELECT retrieval_top_k FROM users WHERE id = 1");
    assert_eq!(result.rows[0]["retrieval_top_k"], Value::Int(0));
}

#[test]
fn not_null_default_survives_engine_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("default.db");
    {
        let engine = Engine::open(&db).unwrap();
        exec(
            &engine,
            "CREATE TABLE conversations (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                retrieval_top_k INTEGER NOT NULL DEFAULT 0
            )",
        );
    }
    let engine = Engine::open(&db).unwrap();
    let columns = engine
        .describe_table("conversations")
        .unwrap()
        .expect("conversation schema");
    let retrieval_col = columns
        .iter()
        .find(|col| col.name == "retrieval_top_k")
        .unwrap();
    assert!(retrieval_col.default.is_some());

    exec(
        &engine,
        "INSERT INTO conversations (id, title) VALUES ('c1', 'hello')",
    );
    let result = query(
        &engine,
        "SELECT retrieval_top_k FROM conversations WHERE id = 'c1'",
    );
    assert_eq!(result.rows[0]["retrieval_top_k"], Value::Int(0));
}

#[test]
fn alter_table_add_not_null_defaults_backfill_persistent_rows_and_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("conversations.db");
    {
        let engine = Engine::open(&db).unwrap();
        exec(
            &engine,
            "CREATE TABLE conversations (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                enabled_tools TEXT NOT NULL DEFAULT '[]'
            )",
        );
        exec(
            &engine,
            "INSERT INTO conversations (id, title) VALUES ('c1', 'hello')",
        );
    }

    {
        let engine = Engine::open(&db).unwrap();
        exec(
            &engine,
            "ALTER TABLE conversations ADD COLUMN retrieval_top_k INTEGER NOT NULL DEFAULT 0",
        );
        exec(
            &engine,
            "ALTER TABLE conversations ADD COLUMN retrieval_max_context_tokens INTEGER NOT NULL DEFAULT 0",
        );
        exec(
            &engine,
            "UPDATE conversations SET enabled_tools = '[\"web_search\"]' WHERE id = 'c1'",
        );

        let result = query(
            &engine,
            "SELECT retrieval_top_k, retrieval_max_context_tokens
             FROM conversations WHERE id = 'c1'",
        );
        assert_eq!(result.rows[0]["retrieval_top_k"], Value::Int(0));
        assert_eq!(
            result.rows[0]["retrieval_max_context_tokens"],
            Value::Int(0)
        );
    }

    let engine = Engine::open(&db).unwrap();
    exec(
        &engine,
        "UPDATE conversations SET title = 'still ok' WHERE id = 'c1'",
    );
    let result = query(
        &engine,
        "SELECT retrieval_top_k, retrieval_max_context_tokens
         FROM conversations WHERE id = 'c1'",
    );
    assert_eq!(result.rows[0]["retrieval_top_k"], Value::Int(0));
    assert_eq!(
        result.rows[0]["retrieval_max_context_tokens"],
        Value::Int(0)
    );
}

#[test]
fn alter_table_drop_column() {
    let engine = engine_with_users();
    exec(&engine, "ALTER TABLE users DROP COLUMN age");
    let result = query(&engine, "SELECT name FROM users WHERE id = 1");
    assert_eq!(result.rows[0]["name"], Value::Str("Alice".into()));
    let result = query(&engine, "SELECT * FROM users WHERE id = 1");
    assert!(!result.rows[0].contains_key("age"));
}

#[test]
fn alter_table_drop_column_nonexistent_raises() {
    let engine = engine_with_users();
    assert_err_sqlstate(
        &engine,
        "ALTER TABLE users DROP COLUMN nonexistent",
        "42703",
    );
}

#[test]
fn alter_table_drop_column_if_exists() {
    let engine = engine_with_users();
    exec(
        &engine,
        "ALTER TABLE users DROP COLUMN IF EXISTS nonexistent",
    );
}

#[test]
fn alter_table_rename_column() {
    let engine = engine_with_users();
    exec(&engine, "ALTER TABLE users RENAME COLUMN name TO full_name");
    let result = query(&engine, "SELECT full_name FROM users WHERE id = 1");
    assert_eq!(result.rows[0]["full_name"], Value::Str("Alice".into()));
}

#[test]
fn alter_table_rename_column_nonexistent_raises() {
    let engine = engine_with_users();
    assert_err_contains(
        &engine,
        "ALTER TABLE users RENAME COLUMN xyz TO abc",
        "does not exist",
    );
}

#[test]
fn alter_table_rename_column_duplicate_raises() {
    let engine = engine_with_users();
    assert_err_contains(
        &engine,
        "ALTER TABLE users RENAME COLUMN name TO age",
        "already exists",
    );
}

#[test]
fn alter_table_rename_table() {
    let engine = engine_with_users();
    exec(&engine, "ALTER TABLE users RENAME TO people");
    let result = query(&engine, "SELECT COUNT(*) AS cnt FROM people");
    assert_eq!(result.rows[0]["cnt"], Value::Int(3));
    assert_err_contains(&engine, "SELECT * FROM users", "does not exist");
}

#[test]
fn alter_table_rename_table_duplicate_raises() {
    let engine = engine_with_users();
    exec(&engine, "CREATE TABLE other (id INTEGER)");
    assert_err_contains(
        &engine,
        "ALTER TABLE users RENAME TO other",
        "already exists",
    );
}

#[test]
fn alter_table_set_default() {
    let engine = engine_with_users();
    exec(&engine, "ALTER TABLE users ALTER COLUMN age SET DEFAULT 18");
    exec(&engine, "INSERT INTO users (id, name) VALUES (4, 'Dave')");
    let result = query(&engine, "SELECT age FROM users WHERE id = 4");
    assert_eq!(result.rows[0]["age"], Value::Int(18));
}

#[test]
fn alter_table_drop_default() {
    let engine = engine_with_users();
    exec(&engine, "ALTER TABLE users ALTER COLUMN age SET DEFAULT 18");
    exec(&engine, "ALTER TABLE users ALTER COLUMN age DROP DEFAULT");
    exec(&engine, "INSERT INTO users (id, name) VALUES (5, 'Eve')");
    let result = query(&engine, "SELECT age FROM users WHERE id = 5");
    assert!(matches!(
        result.rows[0].get("age"),
        None | Some(Value::Null)
    ));
}

#[test]
fn alter_table_set_not_null() {
    let engine = engine_with_users();
    exec(&engine, "ALTER TABLE users ALTER COLUMN name SET NOT NULL");
    assert_err_sqlstate(
        &engine,
        "INSERT INTO users (id, age) VALUES (4, 28)",
        "23502",
    );
}

#[test]
fn alter_table_set_not_null_with_existing_nulls_raises() {
    let engine = Engine::new();
    exec(&engine, "CREATE TABLE t (id INTEGER, val TEXT)");
    exec(&engine, "INSERT INTO t (id) VALUES (1)");
    assert_err_with_sqlstate(
        &engine,
        "ALTER TABLE t ALTER COLUMN val SET NOT NULL",
        "23502",
        "column \"val\" of relation \"t\" contains null values",
    );
}

#[test]
fn alter_table_drop_not_null() {
    let engine = Engine::new();
    exec(&engine, "CREATE TABLE t (id INTEGER, val TEXT NOT NULL)");
    exec(&engine, "ALTER TABLE t ALTER COLUMN val DROP NOT NULL");
    exec(&engine, "INSERT INTO t (id) VALUES (1)");
    let result = query(&engine, "SELECT val FROM t WHERE id = 1");
    assert!(matches!(
        result.rows[0].get("val"),
        None | Some(Value::Null)
    ));
}

#[test]
fn truncate_table_basic() {
    let engine = engine_with_users();
    exec(&engine, "TRUNCATE TABLE users");
    let result = query(&engine, "SELECT COUNT(*) AS cnt FROM users");
    assert_eq!(result.rows[0]["cnt"], Value::Int(0));
}

#[test]
fn truncate_table_defaults_to_continue_identity_and_can_restart() {
    let engine = Engine::new();
    exec(&engine, "CREATE TABLE t (id SERIAL PRIMARY KEY, val TEXT)");
    exec(&engine, "INSERT INTO t (val) VALUES ('a')");
    exec(&engine, "INSERT INTO t (val) VALUES ('b')");
    exec(&engine, "TRUNCATE TABLE t");
    exec(&engine, "INSERT INTO t (val) VALUES ('c')");
    let result = query(&engine, "SELECT id FROM t");
    assert_eq!(result.rows[0]["id"], Value::Int(3));
    exec(&engine, "TRUNCATE TABLE t RESTART IDENTITY");
    exec(&engine, "INSERT INTO t (val) VALUES ('d')");
    let result = query(&engine, "SELECT id FROM t");
    assert_eq!(result.rows[0]["id"], Value::Int(1));
}

#[test]
fn truncate_table_preserves_schema() {
    let engine = engine_with_users();
    exec(&engine, "TRUNCATE TABLE users");
    exec(
        &engine,
        "INSERT INTO users (id, name, age) VALUES (1, 'New', 20)",
    );
    let result = query(&engine, "SELECT name FROM users WHERE id = 1");
    assert_eq!(result.rows[0]["name"], Value::Str("New".into()));
}

#[test]
fn truncate_table_nonexistent_raises() {
    let engine = Engine::new();
    assert_err_contains(&engine, "TRUNCATE TABLE nonexistent", "does not exist");
}

#[test]
fn unique_constraint_basic() {
    let engine = Engine::new();
    exec(&engine, "CREATE TABLE t (id INTEGER, email TEXT UNIQUE)");
    exec(
        &engine,
        "INSERT INTO t (id, email) VALUES (1, 'a@test.com')",
    );
    assert_err_contains(
        &engine,
        "INSERT INTO t (id, email) VALUES (2, 'a@test.com')",
        "duplicate key value violates unique constraint \"t_email_key\"",
    );
}

#[test]
fn unique_constraint_allows_different_values() {
    let engine = Engine::new();
    exec(&engine, "CREATE TABLE t (id INTEGER, email TEXT UNIQUE)");
    exec(
        &engine,
        "INSERT INTO t (id, email) VALUES (1, 'a@test.com')",
    );
    exec(
        &engine,
        "INSERT INTO t (id, email) VALUES (2, 'b@test.com')",
    );
    let result = query(&engine, "SELECT COUNT(*) AS cnt FROM t");
    assert_eq!(result.rows[0]["cnt"], Value::Int(2));
}

#[test]
fn unique_constraint_allows_null() {
    let engine = Engine::new();
    exec(&engine, "CREATE TABLE t (id INTEGER, email TEXT UNIQUE)");
    exec(
        &engine,
        "INSERT INTO t (id, email) VALUES (1, 'a@test.com')",
    );
    exec(&engine, "INSERT INTO t (id) VALUES (2)");
    exec(&engine, "INSERT INTO t (id) VALUES (3)");
    let result = query(&engine, "SELECT COUNT(*) AS cnt FROM t");
    assert_eq!(result.rows[0]["cnt"], Value::Int(3));
}

#[test]
fn primary_key_enforces_uniqueness() {
    let engine = Engine::new();
    exec(&engine, "CREATE TABLE t (id INTEGER PRIMARY KEY, val TEXT)");
    exec(&engine, "INSERT INTO t (id, val) VALUES (1, 'a')");
    assert_err_contains(
        &engine,
        "INSERT INTO t (id, val) VALUES (1, 'b')",
        "duplicate key value violates unique constraint \"t_pkey\"",
    );
}

#[test]
fn check_constraint_basic() {
    let engine = Engine::new();
    exec(
        &engine,
        "CREATE TABLE t (id INTEGER, age INTEGER CHECK (age > 0))",
    );
    exec(&engine, "INSERT INTO t (id, age) VALUES (1, 25)");
    assert_err_with_sqlstate(
        &engine,
        "INSERT INTO t (id, age) VALUES (2, -1)",
        "23514",
        "new row for relation \"t\" violates check constraint \"t_age_check\"",
    );
}

#[test]
fn check_constraint_allows_valid() {
    let engine = Engine::new();
    exec(
        &engine,
        "CREATE TABLE t (id INTEGER, age INTEGER CHECK (age > 0))",
    );
    exec(&engine, "INSERT INTO t (id, age) VALUES (1, 1)");
    exec(&engine, "INSERT INTO t (id, age) VALUES (2, 100)");
    let result = query(&engine, "SELECT COUNT(*) AS cnt FROM t");
    assert_eq!(result.rows[0]["cnt"], Value::Int(2));
}

#[test]
fn check_constraint_with_comparison() {
    let engine = Engine::new();
    exec(
        &engine,
        "CREATE TABLE t (id INTEGER, price REAL CHECK (price >= 0.0))",
    );
    exec(&engine, "INSERT INTO t (id, price) VALUES (1, 9.99)");
    assert_err_with_sqlstate(
        &engine,
        "INSERT INTO t (id, price) VALUES (2, -0.01)",
        "23514",
        "new row for relation \"t\" violates check constraint \"t_price_check\"",
    );
}

#[test]
fn alter_column_type_change_type() {
    let engine = engine_with_users();
    exec(
        &engine,
        "CREATE TABLE t (id INTEGER PRIMARY KEY, val INTEGER, name TEXT)",
    );
    exec(
        &engine,
        "INSERT INTO t (id, val, name) VALUES (1, 10, 'alpha')",
    );
    exec(
        &engine,
        "INSERT INTO t (id, val, name) VALUES (2, 20, 'bravo')",
    );
    exec(
        &engine,
        "INSERT INTO t (id, val, name) VALUES (3, 30, 'charlie')",
    );
    exec(&engine, "ALTER TABLE t ALTER COLUMN val TYPE TEXT");
    let result = query(&engine, "SELECT val FROM t WHERE id = 1");
    assert_eq!(result.rows[0]["val"], Value::Str("10".into()));
}

#[test]
fn alter_column_type_evaluates_using_against_each_old_row() {
    let engine = Engine::new();
    exec(
        &engine,
        "CREATE TABLE metrics (id INTEGER PRIMARY KEY, value INTEGER, delta INTEGER)",
    );
    exec(&engine, "INSERT INTO metrics VALUES (1, 10, 2), (2, 20, 3)");
    exec(
        &engine,
        "ALTER TABLE metrics ALTER COLUMN value TYPE TEXT USING (value + delta)::text",
    );
    let result = query(&engine, "SELECT value FROM metrics ORDER BY id");
    assert_eq!(result.rows[0]["value"], Value::Str("12".into()));
    assert_eq!(result.rows[1]["value"], Value::Str("23".into()));
}

#[test]
fn alter_column_type_preserves_oid_source_width_and_cast_context() {
    let engine = Engine::new();
    exec(
        &engine,
        "CREATE TABLE type_sources (id INTEGER PRIMARY KEY, small_value SMALLINT, big_value BIGINT, text_value TEXT)",
    );
    exec(&engine, "INSERT INTO type_sources VALUES (1, -1, -1, '42')");

    exec(
        &engine,
        "ALTER TABLE type_sources ALTER COLUMN small_value TYPE OID",
    );
    let row = query(
        &engine,
        "SELECT small_value, pg_typeof(small_value) AS small_type FROM type_sources",
    );
    assert_eq!(row.rows[0]["small_value"], Value::Int(i64::from(u32::MAX)));
    assert_eq!(row.rows[0]["small_type"], Value::Int(26));

    let error = engine
        .sql(
            "ALTER TABLE type_sources ALTER COLUMN big_value TYPE OID",
            &[],
        )
        .unwrap_err();
    assert_eq!(error.sqlstate(), Some("22003"));
    let unchanged = query(
        &engine,
        "SELECT big_value, pg_typeof(big_value) AS big_type FROM type_sources",
    );
    assert_eq!(unchanged.rows[0]["big_value"], Value::Int(-1));
    assert_eq!(unchanged.rows[0]["big_type"], Value::Int(20));

    let error = engine
        .sql(
            "ALTER TABLE type_sources ALTER COLUMN text_value TYPE OID",
            &[],
        )
        .unwrap_err();
    assert_eq!(error.sqlstate(), Some("42804"));
    exec(
        &engine,
        "ALTER TABLE type_sources ALTER COLUMN text_value TYPE OID USING text_value::oid",
    );
    let converted = query(&engine, "SELECT text_value FROM type_sources");
    assert_eq!(converted.rows[0]["text_value"], Value::Int(42));
}

#[test]
fn foreign_key_basic_insert() {
    let engine = engine_with_parents();
    create_children(&engine);
    exec(&engine, "INSERT INTO children VALUES (1, 1, 'child1')");
    let result = query(&engine, "SELECT id, parent_id, val FROM children");
    assert_eq!(result.rows.len(), 1);
    assert_eq!(result.rows[0]["parent_id"], Value::Int(1));
}

#[test]
fn foreign_key_insert_violation() {
    let engine = engine_with_parents();
    create_children(&engine);
    assert_err_sqlstate(
        &engine,
        "INSERT INTO children VALUES (1, 999, 'bad')",
        "23503",
    );
}

#[test]
fn foreign_key_null_allowed() {
    let engine = engine_with_parents();
    create_children(&engine);
    exec(&engine, "INSERT INTO children VALUES (1, NULL, 'orphan')");
    let result = query(&engine, "SELECT id, parent_id, val FROM children");
    assert_eq!(result.rows.len(), 1);
    assert_eq!(result.rows[0]["parent_id"], Value::Null);
}

#[test]
fn foreign_key_delete_violation() {
    let engine = engine_with_parents();
    create_children(&engine);
    exec(&engine, "INSERT INTO children VALUES (1, 1, 'child1')");
    assert_err_sqlstate(&engine, "DELETE FROM parents WHERE id = 1", "23503");
}

#[test]
fn foreign_key_delete_unreferenced() {
    let engine = engine_with_parents();
    create_children(&engine);
    exec(&engine, "INSERT INTO children VALUES (1, 1, 'child1')");
    exec(&engine, "DELETE FROM parents WHERE id = 2");
    let result = query(&engine, "SELECT id, name FROM parents");
    assert_eq!(result.rows.len(), 1);
    assert_eq!(result.rows[0]["id"], Value::Int(1));
}

#[test]
fn foreign_key_update_violation() {
    let engine = engine_with_parents();
    create_children(&engine);
    exec(&engine, "INSERT INTO children VALUES (1, 1, 'child1')");
    assert_err_sqlstate(
        &engine,
        "UPDATE children SET parent_id = 999 WHERE id = 1",
        "23503",
    );
}

#[test]
fn foreign_key_update_valid() {
    let engine = engine_with_parents();
    create_children(&engine);
    exec(&engine, "INSERT INTO children VALUES (1, 1, 'child1')");
    exec(&engine, "UPDATE children SET parent_id = 2 WHERE id = 1");
    let result = query(&engine, "SELECT parent_id FROM children WHERE id = 1");
    assert_eq!(result.rows[0]["parent_id"], Value::Int(2));
}

#[test]
fn foreign_key_update_parent_pk_violation() {
    let engine = engine_with_parents();
    create_children(&engine);
    exec(&engine, "INSERT INTO children VALUES (1, 1, 'child1')");
    assert_err_sqlstate(&engine, "UPDATE parents SET id = 99 WHERE id = 1", "23503");
}
