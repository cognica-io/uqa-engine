//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Base type identity and support function behavior through catalog publication.

use super::{
    compare_live_and_restored, execute, fails, install, startup, Arc, AtomicUsize, Engine,
    Provider, ResultRow, Value,
};

const COMPLETE:&str="CREATE TYPE public.item (input=public.read_text, output=public.show_item, internallength=variable, storage=extended, category='Thing', preferred=true, delimiter='|', default='a/b')";

fn metadata(db: &Engine) -> Vec<ResultRow> {
    execute(db,"SELECT oid, typname, typisdefined, typcategory, typdelim, typlen, typstorage, typalign, typtype, typinput, typoutput, typbyval, typdefault, typdefaultbin, typispreferred, typarray, typelem FROM pg_type WHERE typname IN ('item','_item','changed','_changed') ORDER BY typname")
}

fn external_call(db: &Engine) {
    assert_eq!(
        execute(db, "SELECT show_item(read_text('hello')) AS rendered")[0]["rendered"],
        Value::Str("hello".into())
    );
}

#[test]
fn complete_in_place_and_rollback() {
    let calls = Arc::new(AtomicUsize::new(0));
    let db = startup("1", b"test", &calls).in_memory().unwrap();
    fails(&db, COMPLETE, "42710");
    install(&db);
    let shell = metadata(&db);
    execute(&db, "BEGIN");
    execute(&db, COMPLETE);
    let rows = metadata(&db);
    assert_eq!(rows.len(), 2);
    let (array, element) = (&rows[0], &rows[1]);
    assert_eq!(shell[0]["oid"], element["oid"]);
    assert_eq!(array["typelem"], element["oid"]);
    assert_eq!(array["oid"], element["typarray"]);
    assert_eq!(element["typisdefined"], Value::Bool(true));
    assert_eq!(element["typbyval"], Value::Bool(false));
    assert_eq!(element["typispreferred"], Value::Bool(true));
    assert_eq!(element["typdefault"], Value::Str("a/b".into()));
    assert_eq!(element["typdefaultbin"], Value::Null);
    for (row, category) in [(array, "A"), (element, "T")] {
        assert_eq!(row["typcategory"], Value::Str(category.into()));
        assert_eq!(row["typdelim"], Value::Str("|".into()));
        assert_eq!(row["typalign"], Value::Str("i".into()));
        assert_eq!(row["typstorage"], Value::Str("x".into()));
        assert_eq!(row["typlen"], Value::Int(-1));
    }
    external_call(&db);
    execute(&db, "ROLLBACK");
    assert_eq!(metadata(&db), shell);
    fails(&db, "SELECT read_text('hello')", "42704");
    execute(&db, COMPLETE);
    fails(&db, COMPLETE, "42710");
    external_call(&db);
}

#[rstest::rstest]
#[case::missing_input("output=show_item", "42P17")]
#[case::missing_output("input=read_text", "42P17")]
#[case::duplicate("input=read_text,input=other,output=show_item", "42601")]
#[case::lookup("input=missing,output=show_item", "42883")]
#[case::variable_value("input=read_text,output=show_item,passedbyvalue", "42P17")]
#[case::variable_alignment("input=read_text,output=show_item,alignment=char", "42P17")]
#[case::fixed_storage(
    "input=read_text,output=show_item,internallength=2,storage=extended",
    "42P17"
)]
#[case::array_handler(
    "input=read_text,output=show_item,subscript=pg_catalog.array_subscript_handler",
    "42P17"
)]
fn rejection_leaves_the_selected_shell_intact(#[case] options: &str, #[case] state: &str) {
    let calls = Arc::new(AtomicUsize::new(0));
    let db = startup("1", b"test", &calls).in_memory().unwrap();
    install(&db);
    let shell = metadata(&db);
    fails(&db, &format!("CREATE TYPE item ({options})"), state);
    assert_eq!(metadata(&db), shell);
}

#[derive(Debug, Clone, Copy)]
enum Cut {
    Add,
    Complete,
    Rename,
    Drop,
    Unchanged,
}

#[rstest::rstest]
fn definition_and_host_selection_survive_every_backup_cut(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
    #[values(Cut::Add, Cut::Complete, Cut::Rename, Cut::Drop, Cut::Unchanged)] cut: Cut,
) {
    let calls = Arc::new(AtomicUsize::new(0));
    let (before, after) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open_with_startup(path, startup("1", b"test", &calls));
            if !matches!(cut, Cut::Add) {
                install(&db);
                if !matches!(cut, Cut::Complete) {
                    execute(&db, COMPLETE);
                }
            }
            (db, ())
        },
        |db| match cut {
            Cut::Add => {
                install(db);
                execute(db, COMPLETE);
            }
            Cut::Complete => {
                execute(db, COMPLETE);
            }
            Cut::Rename => {
                execute(db, "ALTER TYPE item RENAME TO changed");
            }
            Cut::Drop => {
                execute(db, "DROP TYPE item CASCADE");
            }
            Cut::Unchanged => {
                execute(db, "CREATE TABLE unrelated(n int)");
            }
        },
        |db, _| {
            let result = metadata(db);
            if result.len() == 2 {
                external_call(db);
            }
            (result, super::support_functions(db))
        },
    );
    let (before, before_functions) = before;
    let (after, after_functions) = after;
    if matches!(cut, Cut::Drop) {
        assert!(after.is_empty() && after_functions.is_empty());
        return;
    }
    assert_eq!(after.len(), 2);
    assert_eq!(after_functions.len(), 2);
    if let Some(old) = before.last() {
        assert_eq!(old["oid"], after[1]["oid"]);
        assert_eq!(before_functions[0]["oid"], after_functions[0]["oid"]);
    }
    if matches!(cut, Cut::Rename) {
        assert_eq!(after[0]["typname"], Value::Str("_changed".into()));
        assert_eq!(after[1]["typname"], Value::Str("changed".into()));
    }
}

#[test]
fn selected_implementation_survives_replacement_and_shadowing() {
    let calls = Arc::new(AtomicUsize::new(0));
    let db = startup("1", b"test", &calls).in_memory().unwrap();
    install(&db);
    execute(&db, "CREATE SCHEMA x");
    execute(
        &db,
        "CREATE FUNCTION public.read_text(int) RETURNS int LANGUAGE SQL AS 'SELECT $1'",
    );
    let other = |schema: &str| {
        format!("CREATE OR REPLACE FUNCTION {schema}.read_text(cstring) RETURNS public.item LANGUAGE c AS '{}', 'other_input'", super::PACKAGE)
    };
    execute(&db, &other("x"));
    execute(&db, "SET search_path = x, public");
    fails(
        &db,
        "CREATE TYPE public.item (input=read_text, output=show_item)",
        "42P17",
    );
    execute(&db, COMPLETE);
    let before = metadata(&db);
    fails(&db, &other("public"), "2BP01");
    execute(&db,&format!("CREATE OR REPLACE FUNCTION public.read_text(cstring) RETURNS public.item LANGUAGE c AS '{}', 'read_text' STRICT STABLE", super::PACKAGE));
    assert_eq!(metadata(&db), before);
    execute(&db, "RESET search_path");
    fails(&db, "SELECT show_item(read_text('hello'))", "42725");
    assert_eq!(
        execute(
            &db,
            "SELECT show_item(read_text('hello'::cstring)) AS rendered"
        )[0]["rendered"],
        Value::Str("hello".into())
    );
    assert_eq!(
        execute(&db, "SELECT read_text(9) AS n")[0]["n"],
        Value::Int(9)
    );
}

#[test]
fn generated_array_and_dependent_procedures_follow_the_element() {
    let calls = Arc::new(AtomicUsize::new(0));
    let db = startup("1", b"test", &calls).in_memory().unwrap();
    install(&db);
    execute(&db, "CREATE ROLE ordinary");
    execute(&db, "SET ROLE ordinary");
    fails(&db, COMPLETE, "42501");
    execute(&db, "RESET ROLE");
    execute(&db, COMPLETE);
    fails(&db, "DROP TYPE _item", "2BP01");
    fails(&db, "ALTER TYPE _item RENAME TO relocated", "42809");
    fails(&db, "DROP FUNCTION read_text(cstring)", "2BP01");
    fails(&db, "DROP TYPE item", "2BP01");
    let before = metadata(&db);
    execute(&db, "CREATE TYPE _item AS ENUM ('abc')");
    execute(&db, "CREATE SCHEMA s");
    execute(&db, "ALTER TYPE item SET SCHEMA s");
    let moved=execute(&db,"SELECT typname,oid FROM pg_type WHERE typnamespace = 's'::regnamespace AND typname IN ('__item','item') ORDER BY typname");
    assert_eq!(moved.len(), 2);
    assert_eq!(moved[0]["oid"], before[0]["oid"]);
    assert_eq!(moved[1]["oid"], before[1]["oid"]);
    assert_eq!(execute(&db,"SELECT count(*) AS n FROM pg_depend WHERE classid='pg_type'::regclass AND refclassid='pg_proc'::regclass AND objid='s.item'::regtype AND deptype='n'")[0]["n"],Value::Int(2));
    external_call(&db);
    execute(&db, "DROP FUNCTION read_text(cstring) CASCADE");
    assert!(super::support_functions(&db).is_empty());
    assert_eq!(metadata(&db).len(), 1);
}
