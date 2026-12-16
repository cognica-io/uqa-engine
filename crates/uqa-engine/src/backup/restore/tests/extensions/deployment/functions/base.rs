//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Base type identity and support function behavior through catalog publication.

mod casts;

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

fn presented(db: &Engine, sql: &str) -> Vec<ResultRow> {
    let mut result = db
        .sql(sql, &[])
        .unwrap_or_else(|err| panic!("{sql}: {err:?}"));
    db.render_enum_labels(&mut result)
        .unwrap_or_else(|err| panic!("{sql}: {err:?}"));
    result.rows
}

#[rstest::rstest]
#[case::literal("SELECT 'sample'::item AS v", "sample")]
#[case::qualified("SELECT 'sample'::public.item AS v", "sample")]
#[case::function("SELECT read_text('typed') AS v", "typed")]
#[case::output("SELECT 'sample'::item::text AS v", "sample")]
#[case::width("SELECT 'sample'::item::varchar(3) AS v", "sam")]
#[case::explicit("SELECT ('explicit'::text)::item AS v", "explicit")]
#[case::nested("SELECT show_item('nested'::item) AS v", "nested")]
#[case::formatted("SELECT format('[%s]', 'format'::item) AS v", "[format]")]
#[case::json("SELECT to_json('json'::item)::text AS v", "\"json\"")]
#[case::coerce("SELECT show_item('coerce') AS v", "coerce")]
#[case::identity("SELECT ('value'::item)::item AS v", "value")]
#[case::array("SELECT ARRAY['one'::item,'two'::item]::text AS v", "{one|two}")]
fn implicit_io_uses_the_bound_type(#[case] sql: &str, #[case] expected: &str) {
    let calls = Arc::new(AtomicUsize::new(0));
    let db = startup("1", b"test", &calls).in_memory().unwrap();
    install(&db);
    execute(&db, COMPLETE);
    assert_eq!(
        presented(&db, sql)[0]["v"],
        Value::Str(expected.into()),
        "{sql}"
    );
}

#[test]
fn constant_input_precedes_execution_and_output_requires_a_row() {
    let calls = Arc::new(AtomicUsize::new(0));
    let db = startup("1", b"test", &calls).in_memory().unwrap();
    install(&db);
    execute(&db, COMPLETE);
    let excess = "a".repeat(257);
    fails(&db, &format!("SELECT '{excess}'::item LIMIT 0"), "54000");
    assert!(execute(&db, "SELECT 'input'::item LIMIT 0").is_empty());
    let count = calls.load(super::Ordering::Relaxed);
    assert!(count > 0);
    assert_eq!(execute(&db, "SELECT NULL::item AS n")[0]["n"], Value::Null);
    assert_eq!(calls.load(super::Ordering::Relaxed), count);
    fails(&db, "SELECT 'abc'::item = 'abc'::item", "42883");
}

#[test]
fn array_input_output_and_domain_delimiters_share_the_type_declaration() {
    let calls = Arc::new(AtomicUsize::new(0));
    let db = startup("1", b"test", &calls).in_memory().unwrap();
    install(&db);
    execute(&db, COMPLETE);
    execute(&db, "CREATE DOMAIN d AS item");
    for ty in ["item", "d"] {
        let array = format!("SELECT '{{\"a|b\"|c,d|NULL}}'::{ty}[]::text AS v");
        assert_eq!(
            execute(&db, &array)[0]["v"],
            Value::Str("{\"a|b\"|c,d|NULL}".into())
        );
        for invalid in [r#"{"a","b"}"#, "{a||b}", "{|a}"] {
            fails(&db, &format!("SELECT '{invalid}'::{ty}[]"), "22P02");
        }
    }
    let types = execute(
        &db,
        "SELECT typdelim FROM pg_type WHERE typname IN ('item','_item','d','_d')",
    );
    assert_eq!(types.len(), 4);
    assert!(types
        .iter()
        .all(|t| t["typdelim"] == Value::Str("|".into())));
}

#[rstest::rstest]
fn stored_values_follow_changes_in_every_backup(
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
            execute(&db, COMPLETE);
            execute(
                &db,
                "CREATE TABLE inventory (id integer PRIMARY KEY, label item)",
            );
            execute(
                &db,
                "INSERT INTO inventory VALUES (1,'first'),(2,'second'),(3,'third'),(4,NULL)",
            );
            (db, ())
        },
        |db| {
            execute(db, "BEGIN");
            execute(db, "UPDATE inventory SET label='discard'");
            execute(db, "ROLLBACK");
            execute(db, "UPDATE inventory SET label='changed' WHERE id=2");
            execute(db, "DELETE FROM inventory WHERE id=3");
            execute(
                db,
                "INSERT INTO inventory VALUES (5,read_text('new')), (6,DEFAULT)",
            );
            execute(db, "ALTER TYPE item RENAME TO changed");
        },
        |db, _| {
            let result = presented(db, "SELECT id,label,show_item(label) AS rendered,pg_typeof(label)::text AS kind FROM inventory ORDER BY id");
            for row in &result {
                assert_eq!(row["label"], row["rendered"]);
            }
            result
        },
    );
    assert_eq!(before.len(), 4);
    assert_eq!(after.len(), 5);
    for (row, expected) in after.iter().zip([
        Some("first"),
        Some("changed"),
        None,
        Some("new"),
        Some("a/b"),
    ]) {
        assert_eq!(row["kind"], Value::Str("changed".into()));
        assert_eq!(
            row["label"],
            expected.map_or(Value::Null, |text| Value::Str(text.into()))
        );
    }
}

#[test]
fn raw_type_defaults_are_inherited_once_and_column_defaults_take_precedence() {
    let calls = Arc::new(AtomicUsize::new(0));
    let db = startup("1", b"test", &calls).in_memory().unwrap();
    install(&db);
    execute(&db, COMPLETE);
    execute(&db, "CREATE DOMAIN child AS item");
    let defaults = execute(
        &db,
        "SELECT typdefault, typdefaultbin FROM pg_type WHERE typname IN ('child','item')",
    );
    assert_eq!(defaults.len(), 2);
    for row in defaults {
        assert_eq!(row["typdefault"], Value::Str("a/b".into()));
        assert_eq!(row["typdefaultbin"], Value::Null);
    }
    execute(
        &db,
        "CREATE TABLE samples(id integer, v item, d child, x item DEFAULT 'column')",
    );
    execute(&db, "INSERT INTO samples(id) VALUES(1)");
    execute(&db, "ALTER DOMAIN child DROP DEFAULT");
    execute(
        &db,
        "PREPARE add_sample AS INSERT INTO samples (id,v,d) VALUES (2,DEFAULT,DEFAULT)",
    );
    execute(&db, "ALTER TYPE item RENAME TO renamed");
    execute(&db, "EXECUTE add_sample");
    execute(&db, "ALTER TABLE samples ADD COLUMN later renamed");
    let rows = presented(&db, "SELECT v, d, x, later FROM samples ORDER BY id");
    assert_eq!(rows.len(), 2);
    for row in &rows {
        assert_eq!(row["v"], Value::Str("a/b".into()));
        assert_eq!(row["later"], row["v"]);
        assert_eq!(row["x"], Value::Str("column".into()));
    }
    assert_eq!(rows[0]["d"], rows[0]["v"]);
    assert_eq!(rows[1]["d"], Value::Null);
}

#[test]
fn an_old_result_cannot_use_a_replacement_types_codec() {
    let calls = Arc::new(AtomicUsize::new(0));
    let db = startup("1", b"test", &calls).in_memory().unwrap();
    install(&db);
    execute(&db, COMPLETE);
    let mut result = db.sql("SELECT 'old'::item AS value", &[]).unwrap();
    let Value::Datum(datum) = &result.rows[0]["value"] else {
        panic!("physical base type")
    };
    let decoded = uqa_sql::expr::datums::read_with_value_catalog_and_control(
        datum,
        Some(&db),
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
    .unwrap();
    let Value::Extension(typed) = &*decoded else {
        panic!("validated payload")
    };
    assert_eq!(typed.payload(), b"old");
    execute(&db, "DROP TYPE item CASCADE");
    install(&db);
    execute(&db, COMPLETE);
    assert!(db.render_enum_labels(&mut result).is_err());
    assert_eq!(
        presented(&db, "SELECT 'new'::item AS v")[0]["v"],
        Value::Str("new".into())
    );
}
