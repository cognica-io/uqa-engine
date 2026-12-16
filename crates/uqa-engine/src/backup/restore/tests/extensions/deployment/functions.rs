//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A type declaration can span transactions. Its procedures retain both
//! their host selections and their references to the same catalog object.

use super::super::fails;
use super::{
    compare_live_and_restored, execute, startup, Arc, AtomicUsize, Ordering, Provider, PACKAGE,
};
use crate::Engine;
use uqa_core::Value;
use uqa_sql::ResultRow;

fn support_functions(db: &Engine) -> Vec<ResultRow> {
    execute(db, "SELECT p.oid, p.proname, p.procost, p.prosrc, p.probin, p.proargtypes, p.prorettype, pg_get_functiondef(p.oid) AS ddl FROM pg_proc p WHERE p.proname IN ('read_text','show_item') ORDER BY p.proname")
}

fn install(db: &Engine) {
    execute(db, "CREATE TYPE item");
    execute(db, &format!("CREATE FUNCTION public.read_text(cstring) RETURNS public.item AS '{PACKAGE}' LANGUAGE c STRICT IMMUTABLE"));
    execute(db, &format!("CREATE FUNCTION show_item(item) RETURNS cstring LANGUAGE c AS '{PACKAGE}', 'write_text'"));
}

#[rstest::rstest]
fn declarations_and_completion_survive_each_backup_cut(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
    #[values(Change::Add, Change::Complete, Change::Unchanged, Change::Drop)] change: Change,
) {
    let calls = Arc::new(AtomicUsize::new(0));
    let (before, after) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open_with_startup(path, startup("1", b"test", &calls));
            if !matches!(change, Change::Add) {
                install(&db);
            }
            (db, ())
        },
        |db| match change {
            Change::Add => install(db),
            Change::Complete => {
                execute(db, "CREATE TYPE item AS ENUM ('one','two')");
                execute(db, "ALTER TYPE item RENAME TO changed");
            }
            Change::Drop => {
                execute(db, "DROP TYPE item CASCADE");
            }
            Change::Unchanged => {
                execute(db, "CREATE TABLE other(x int)");
            }
        },
        |db, _| support_functions(db),
    );
    assert_eq!(
        before.len(),
        if matches!(change, Change::Add) { 0 } else { 2 }
    );
    if matches!(change, Change::Drop) {
        assert!(after.is_empty());
    } else {
        assert_eq!(after.len(), 2);
        for (row, symbol) in after.iter().zip(["read_text", "write_text"]) {
            assert_eq!(row["procost"], Value::Float(1.0));
            assert_eq!(row["probin"], Value::Str(PACKAGE.into()));
            assert_eq!(row["prosrc"], Value::Str(symbol.into()));
            let Value::Str(ddl) = &row["ddl"] else {
                panic!("function definition")
            };
            assert!(ddl.contains(PACKAGE) && ddl.contains(symbol), "{ddl}");
            assert!(
                ddl.contains(if matches!(change, Change::Complete) {
                    "changed"
                } else {
                    "item"
                }),
                "{ddl}"
            );
        }
        for (old, new) in before.iter().zip(&after) {
            for key in ["oid", "prorettype", "proargtypes"] {
                assert_eq!(old[key], new[key]);
            }
        }
    }
    assert_eq!(calls.load(Ordering::Relaxed), 0);
}

#[derive(Debug, Clone, Copy)]
enum Change {
    Add,
    Complete,
    Unchanged,
    Drop,
}

#[test]
fn binding_observes_authority_symbol_case_and_implicit_shell_rollback() {
    let directory = tempfile::tempdir().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let db = Provider::Memory
        .open_with_startup(&directory.path().join("db"), startup("1", b"test", &calls));
    execute(&db, "CREATE ROLE ordinary");
    execute(&db, "CREATE SCHEMA s AUTHORIZATION ordinary");
    execute(&db, "SET ROLE ordinary");
    let missing = "CREATE FUNCTION s.f(cstring) RETURNS s.missing LANGUAGE c AS 'unknown'";
    fails(&db, missing, "42501");
    execute(&db, "RESET ROLE");
    execute(&db, "SET check_function_bodies = off");
    fails(&db, missing, "58P01");
    fails(&db,&format!("CREATE FUNCTION s.\"Read_text\"(cstring) RETURNS s.missing LANGUAGE c AS '{PACKAGE}', '-'"),"42883");
    assert!(execute(&db, "SELECT oid FROM pg_type WHERE typname='missing'").is_empty());
    execute(
        &db,
        &format!(
            "CREATE FUNCTION s.read_text(cstring) RETURNS s.item LANGUAGE c AS '{PACKAGE}', '-'"
        ),
    );
    let row = &support_functions(&db)[0];
    assert_eq!(row["prosrc"], Value::Str("read_text".into()));
    assert_eq!(
        row["prorettype"],
        execute(&db, "SELECT oid FROM pg_type WHERE typname='item'")[0]["oid"]
    );
    fails(&db, "DROP TYPE s.item", "2BP01");
    execute(&db, "DROP TYPE s.item CASCADE");
    assert!(support_functions(&db).is_empty());
    assert_eq!(calls.load(Ordering::Relaxed), 0);
}

#[test]
fn a_qualified_user_type_named_like_a_pseudo_type_is_ordinary() {
    let directory = tempfile::tempdir().unwrap();
    let db = Provider::Memory.open(&directory.path().join("db"));
    execute(&db, "CREATE SCHEMA s");
    execute(&db, "CREATE TYPE s.cstring AS ENUM ('ok')");
    execute(
        &db,
        "CREATE FUNCTION s.f(s.cstring) RETURNS text LANGUAGE sql AS 'SELECT $1::text'",
    );
    assert_eq!(
        execute(&db, "SELECT s.f('ok') AS x")[0]["x"],
        Value::Str("ok".into())
    );
    fails(
        &db,
        "CREATE FUNCTION s.f(pg_catalog.cstring) RETURNS text LANGUAGE sql AS 'SELECT $1::text'",
        "42P13",
    );
}

#[test]
fn a_qualified_user_type_with_an_integer_name_has_no_integer_operator() {
    let directory = tempfile::tempdir().unwrap();
    let db = Provider::Memory.open(&directory.path().join("db"));
    execute(&db, "CREATE SCHEMA app");
    execute(&db, "CREATE TYPE app.int2 AS ENUM ('e')");
    fails(&db, "SELECT 'e'::app.int2 + 'e'::app.int2", "42883");
    assert_eq!(
        execute(
            &db,
            "SELECT '1'::pg_catalog.int2 + '1'::pg_catalog.int2 AS n"
        )[0]["n"],
        Value::Int(2)
    );
}

#[test]
fn support_is_selected_by_its_catalog_signature() {
    let directory = tempfile::tempdir().unwrap();
    let db = Provider::Memory.open(&directory.path().join("db"));
    for name in [
        "public.textlike_support",
        "pg_catalog.pg_typeof",
        "pg_catalog.\"TextLike_Support\"",
    ] {
        fails(&db,&format!("CREATE FUNCTION public.probe(int) RETURNS int LANGUAGE SQL SUPPORT {name} AS 'SELECT $1'"),"42883");
    }
    execute(&db,"CREATE FUNCTION public.probe(int) RETURNS int LANGUAGE SQL SUPPORT pg_catalog.array_subscript_handler_support AS 'SELECT $1'");
    let observed = execute(
        &db,
        "SELECT prosupport::oid AS selected FROM pg_proc WHERE proname='probe'",
    );
    assert_eq!(
        observed[0]["selected"],
        execute(
            &db,
            "SELECT oid FROM pg_proc WHERE proname='array_subscript_handler_support'"
        )[0]["oid"]
    );
}

#[test]
fn a_shell_value_can_flow_between_its_input_and_output_functions() {
    let calls = Arc::new(AtomicUsize::new(0));
    let db = startup("1", b"test", &calls).in_memory().unwrap();
    install(&db);
    assert_eq!(
        execute(&db, "SELECT show_item(read_text('héllo')) AS x")[0]["x"],
        Value::Str("héllo".into())
    );
    assert_ne!(calls.load(Ordering::Relaxed), 0);
    fails(&db, "SELECT read_text('abc')", "42704");
    fails(&db, "SELECT show_item('abc')", "0A000");
}

#[test]
fn shell_output_is_selected_only_for_an_observed_row() {
    let calls = Arc::new(AtomicUsize::new(0));
    let db = startup("1", b"test", &calls).in_memory().unwrap();
    install(&db);
    fails(&db, "SELECT read_text(NULL)", "42704");
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    execute(&db, &format!("CREATE FUNCTION read_volatile(cstring) RETURNS item AS '{PACKAGE}', 'read_text' LANGUAGE c STRICT VOLATILE"));
    assert!(execute(&db, "SELECT read_volatile('abc') LIMIT 0").is_empty());
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    // PostgreSQL folds an immutable call before applying LIMIT. Input and
    // validation each run once, but no row needs a client output function.
    assert!(execute(&db, "SELECT read_text('abc') LIMIT 0").is_empty());
    assert_eq!(calls.load(Ordering::Relaxed), 2);
    assert_eq!(
        execute(&db, "SELECT read_text('abc') IS NULL AS empty")[0]["empty"],
        Value::Bool(false)
    );
    assert_eq!(
        execute(&db, "SELECT pg_typeof(read_text('abc'))::text AS name")[0]["name"],
        Value::Str("item".into())
    );
}

#[rstest::rstest]
#[case::null("SELECT show_item(NULL)", "0A000")]
#[case::cast("SELECT read_text('abc')::text", "42704")]
#[case::comparison("SELECT read_text('abc') = read_text('abc')", "42883")]
#[case::distinct("SELECT DISTINCT read_text('abc')", "42704")]
#[case::sort("SELECT read_text('abc') ORDER BY 1", "42704")]
fn shell_diagnostics_follow_the_selected_operation(#[case] query: &str, #[case] state: &str) {
    let calls = Arc::new(AtomicUsize::new(0));
    let db = startup("1", b"test", &calls).in_memory().unwrap();
    install(&db);
    fails(&db, query, state);
}

#[test]
fn output_selection_is_part_of_statement_execution() {
    let calls = Arc::new(AtomicUsize::new(0));
    let db = startup("1", b"test", &calls).in_memory().unwrap();
    install(&db);
    let query = "SELECT read_text(NULL)";
    let mut delivered = false;
    let error = db
        .sql_simple_query(query, &[], |_| {
            delivered = true;
            Ok(())
        })
        .unwrap_err();
    assert_eq!(error.sqlstate(), Some("42704"));
    assert!(!delivered);
    let prepared = db.prepare_statement(query, &[]).unwrap();
    let error = db.execute_prepared_statement(&prepared, &[]).unwrap_err();
    assert_eq!(error.sqlstate(), Some("42704"));
    db.finalize_prepared_statement(&prepared);
    let Err(error) = db.sql_cursor(query, &[]) else {
        panic!("cursor delivered an undefined type")
    };
    assert_eq!(error.sqlstate(), Some("42704"));
    execute(&db, "CREATE TABLE output_log(n int)");
    fails(
        &db,
        "INSERT INTO output_log VALUES (1) RETURNING read_text(NULL)",
        "42704",
    );
    assert!(execute(&db, "SELECT n FROM output_log").is_empty());
    execute(&db, "BEGIN");
    fails(&db, query, "42704");
    fails(&db, "SELECT 1", "25P02");
    execute(&db, "ROLLBACK");
    assert_eq!(calls.load(Ordering::Relaxed), 0);
}

#[test]
fn shell_input_is_resolved_before_row_execution() {
    let calls = Arc::new(AtomicUsize::new(0));
    let db = startup("1", b"test", &calls).in_memory().unwrap();
    install(&db);
    fails(&db, "SELECT show_item(NULL) LIMIT 0", "0A000");
    fails(&db, "SELECT show_item('abc'::text)", "42883");
    fails(&db, "SELECT show_item(NULL::text)", "42883");
    fails(&db, "SELECT 'item'::regtype", "42704");
    fails(&db, "SELECT NULL::item", "42704");
    assert_eq!(calls.load(Ordering::Relaxed), 0);
}

#[test]
fn nested_relations_can_pass_a_typed_shell_datum_to_its_output_function() {
    let calls = Arc::new(AtomicUsize::new(0));
    let db = startup("1", b"test", &calls).in_memory().unwrap();
    install(&db);
    assert_eq!(
        execute(&db, "SELECT show_item(read_text(NULL)) IS NULL AS v")[0]["v"],
        Value::Bool(true)
    );
    for query in [
        "SELECT show_item(x) AS v FROM (SELECT read_text('abc') AS x) AS source",
        "WITH source AS (SELECT read_text('abc') AS x) SELECT show_item(x) AS v FROM source",
    ] {
        assert_eq!(execute(&db, query)[0]["v"], Value::Str("abc".into()));
    }
}

#[test]
fn invalid_host_signatures_do_not_enter_the_codec() {
    let calls = Arc::new(AtomicUsize::new(0));
    let db = startup("1", b"test", &calls).in_memory().unwrap();
    install(&db);
    execute(&db, &format!("CREATE FUNCTION invalid_input(text) RETURNS item AS '{PACKAGE}', 'read_text' LANGUAGE c"));
    fails(&db, "SELECT invalid_input('abc') IS NULL", "42P13");
    execute(&db, "CREATE ROLE guest");
    execute(
        &db,
        "REVOKE EXECUTE ON FUNCTION read_text(cstring) FROM PUBLIC",
    );
    execute(&db, "SET ROLE guest");
    fails(&db, "SELECT read_text('abc') IS NULL", "42501");
    assert_eq!(calls.load(Ordering::Relaxed), 0);
}

#[rstest::rstest]
fn restored_bindings_invoke_the_original_operations_after_a_rename(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
) {
    let calls = Arc::new(AtomicUsize::new(0));
    let (before, after) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open_with_startup(path, startup("1", b"test", &calls));
            install(&db);
            (db, ())
        },
        |db| {
            fails(db, "ALTER TYPE item RENAME TO moved", "42704");
            execute(db, "ALTER FUNCTION read_text(cstring) RENAME TO moved");
            execute(db, "CREATE FUNCTION read_text(text) RETURNS text AS $$ SELECT 'shadow'::text $$ LANGUAGE sql");
        },
        |db, _| {
            let moved = !execute(db, "SELECT oid FROM pg_proc WHERE proname='moved'").is_empty();
            let function = if moved { "moved" } else { "read_text" };
            if moved {
                assert_eq!(
                    execute(db, "SELECT read_text('x') AS v")[0]["v"],
                    Value::Str("shadow".into())
                );
            }
            let rows = execute(db, &format!("SELECT show_item({function}('α')) AS data, pg_typeof({function}('β'))::text AS ty"));
            (moved, rows)
        },
    );
    assert!(!before.0 && after.0);
    for rows in [before.1, after.1] {
        assert_eq!(rows[0]["data"], Value::Str("α".into()));
        assert_eq!(rows[0]["ty"], Value::Str("item".into()));
    }
    assert_ne!(calls.load(Ordering::Relaxed), 0);
}
mod base;
