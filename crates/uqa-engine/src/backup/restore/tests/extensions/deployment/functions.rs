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
