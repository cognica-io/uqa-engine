//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Catalog identity, dependencies and restoration of classes, families and members.

use super::{
    compare_live_and_restored, execute, fails, with_install, DatabaseStartup, Engine, Provider,
    ResultRow, Value, INSTALL, UNINSTALL,
};

const FAMILY: &str = "CREATE OPERATOR FAMILY arithmetic.numbers USING btree";
const CLASS:&str="CREATE OPERATOR CLASS arithmetic.whole FOR TYPE integer USING btree FAMILY arithmetic.numbers AS OPERATOR 1 <, OPERATOR 3 =, FUNCTION 1 pg_catalog.btint4cmp(integer,integer)";
const ADD:&str="ALTER OPERATOR FAMILY arithmetic.numbers USING btree ADD OPERATOR 1 <(integer,bigint), FUNCTION 1 pg_catalog.btint48cmp(integer,bigint)";
const REMOVE:&str="ALTER OPERATOR FAMILY arithmetic.numbers USING btree DROP OPERATOR 1(integer,bigint), FUNCTION 1(integer,bigint)";
const DROP: &str = "DROP OPERATOR CLASS arithmetic.whole USING btree";
const DROP_FAMILY: &str = "DROP OPERATOR FAMILY arithmetic.numbers USING btree";
const NOTE: &str = "COMMENT ON OPERATOR CLASS arithmetic.whole USING btree IS 'whole numbers'";
const RENAME: &str = "ALTER OPERATOR FAMILY arithmetic.numbers USING btree RENAME TO renamed";
const FAMILIES:&str="SELECT oid, opfmethod, opfname, opfowner FROM pg_catalog.pg_opfamily WHERE opfnamespace = 'arithmetic'::regnamespace ORDER BY oid";
const CLASSES:&str="SELECT oid, opcmethod, opcname, opcowner, opcfamily, opcintype, opcdefault, opckeytype, obj_description(oid, 'pg_opclass') AS note FROM pg_catalog.pg_opclass WHERE opcnamespace = 'arithmetic'::regnamespace ORDER BY oid";
const OPERATORS:&str="SELECT m.oid,amopfamily,amopstrategy,amoplefttype,amoprighttype,amopopr,amopmethod,amopsortfamily FROM pg_catalog.pg_amop m JOIN pg_catalog.pg_opfamily f ON m.amopfamily=f.oid WHERE f.opfnamespace='arithmetic'::regnamespace ORDER BY m.oid";
const PROCEDURES:&str="SELECT m.oid,amprocfamily,amprocnum,amproclefttype,amprocrighttype,amproc FROM pg_catalog.pg_amproc m JOIN pg_catalog.pg_opfamily f ON m.amprocfamily=f.oid WHERE f.opfnamespace='arithmetic'::regnamespace ORDER BY m.oid";

fn install(db: &Engine) {
    execute(db, FAMILY);
    execute(db, CLASS);
    execute(db, NOTE);
}

fn snapshot(db: &Engine) -> [Vec<ResultRow>; 4] {
    [FAMILIES, CLASSES, OPERATORS, PROCEDURES].map(|stmt| execute(db, stmt))
}

fn counts(rows: &[Vec<ResultRow>; 4]) -> [usize; 4] {
    rows.each_ref().map(Vec::len)
}

#[test]
fn same_type_strategies_belong_to_the_class_and_cross_type_members_survive_its_removal() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    execute(&db, "CREATE SCHEMA arithmetic");
    install(&db);
    let first = snapshot(&db);
    assert_eq!(counts(&first), [1, 1, 2, 1]);
    assert_eq!(first[0][0]["oid"], first[1][0]["opcfamily"]);
    assert_eq!(first[1][0]["note"], Value::Str("whole numbers".into()));
    assert_eq!(first[2][0]["amopfamily"], first[0][0]["oid"]);
    assert_eq!(first[2][0]["amopmethod"], first[1][0]["opcmethod"]);
    let expected=execute(&db,"SELECT '<(integer,integer)'::regoperator::oid AS lt, 'btint4cmp(integer,integer)'::regprocedure::oid AS cmp");
    assert_eq!(first[2][0]["amopopr"], expected[0]["lt"]);
    assert_eq!(first[3][0]["amproc"], expected[0]["cmp"]);
    fails(&db, FAMILY, "42710");
    fails(&db, CLASS, "42710");
    fails(
        &db,
        "ALTER OPERATOR FAMILY arithmetic.numbers USING btree DROP FUNCTION 1(integer)",
        "2BP01",
    );
    fails(
        &db,
        "ALTER OPERATOR FAMILY arithmetic.numbers USING btree DROP OPERATOR 1(integer,integer)",
        "2BP01",
    );
    execute(&db, ADD);
    fails(&db, ADD, "42710");
    execute(
        &db,
        "ALTER OPERATOR FAMILY arithmetic.numbers USING btree ADD OPERATOR 2 <=(integer,integer)",
    );
    fails(
        &db,
        "ALTER OPERATOR FAMILY arithmetic.numbers USING btree DROP OPERATOR 2(integer)",
        "2BP01",
    );
    execute(&db, DROP);
    let left = snapshot(&db);
    assert_eq!(counts(&left), [1, 0, 1, 1]);
    assert_ne!(left[2][0]["amoplefttype"], left[2][0]["amoprighttype"]);
    execute(&db, REMOVE);
    assert_eq!(counts(&snapshot(&db)), [1, 0, 0, 0]);
    fails(&db, REMOVE, "42704");
    execute(&db, DROP_FAMILY);
    assert_eq!(counts(&snapshot(&db)), [0; 4]);
    db.close().unwrap();
}

#[test]
fn associated_type_and_support_function_rules_reject_partial_catalogs() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    execute(&db, "CREATE SCHEMA arithmetic");
    for (method, items, state) in [
        ("btree", "OPERATOR 6 =", "42P17"),
        ("btree", "OPERATOR 1 +", "42P17"),
        ("btree", "FUNCTION 1 int4eq(int,int)", "42P17"),
        ("btree", "FUNCTION 2 int4pl(int,int)", "42P17"),
        ("btree", "FUNCTION 7 btint4cmp(int,int)", "42P17"),
        ("btree", "OPERATOR 1 <, OPERATOR 1 <=", "42P17"),
        ("btree", "OPERATOR 1 <, OPERATOR 2 <", "23505"),
        ("btree", "STORAGE bigint", "42P17"),
        ("btree", "OPERATOR 1 < FOR ORDER BY integer_ops", "42P17"),
        ("hash", "OPERATOR 2 =", "42P17"),
        ("hash", "FUNCTION 1 btint4cmp(int,int)", "42P17"),
        ("hash", "FUNCTION 2 int4pl(int,int)", "42P17"),
        ("heap", "OPERATOR 1 =", "55000"),
        ("absent", "OPERATOR 1 =", "42704"),
    ] {
        fails(
            &db,
            &format!(
                "CREATE OPERATOR CLASS arithmetic.bad FOR TYPE integer USING {method} AS {items}"
            ),
            state,
        );
        assert_eq!(counts(&snapshot(&db)), [0; 4]);
    }
    fails(&db,"CREATE OPERATOR CLASS arithmetic.other DEFAULT FOR TYPE integer USING btree AS OPERATOR 1 <","42710");
    execute(&db, FAMILY);
    fails(
        &db,
        "ALTER OPERATOR FAMILY arithmetic.numbers USING btree ADD OPERATOR 1 <",
        "42601",
    );
    fails(
        &db,
        "ALTER OPERATOR FAMILY arithmetic.numbers USING btree ADD FUNCTION 4 btequalimage(oid)",
        "42P17",
    );
    execute(&db,"ALTER OPERATOR FAMILY arithmetic.numbers USING btree ADD FUNCTION 4(integer) btequalimage(oid)");
    execute(&db, CLASS);
    execute(&db, DROP_FAMILY);
    assert_eq!(counts(&snapshot(&db)), [0; 4]);
    db.close().unwrap();
}

#[test]
fn overloaded_catalog_names_and_function_replacement_keep_distinct_dependencies() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    execute(&db, "CREATE SCHEMA arithmetic");
    execute(&db,"CREATE FUNCTION arithmetic.compare_it(integer,integer) RETURNS integer LANGUAGE SQL IMMUTABLE AS $$SELECT $1-$2$$");
    execute(&db, "SET search_path=arithmetic,public");
    execute(&db,"CREATE OPERATOR CLASS whole FOR TYPE integer USING btree AS OPERATOR 1 <, FUNCTION 1 compare_it(integer,integer)");
    execute(&db,"CREATE OPERATOR CLASS whole FOR TYPE integer USING hash AS OPERATOR 1 =, FUNCTION 1 hashint4(integer)");
    assert_eq!(counts(&snapshot(&db)), [2, 2, 2, 2]);
    fails(&db, "DROP FUNCTION compare_it(integer,integer)", "2BP01");
    execute(
        &db,
        "ALTER FUNCTION compare_it(integer,integer) RENAME TO changed",
    );
    execute(&db,"CREATE FUNCTION arithmetic.compare_it(integer,integer) RETURNS integer LANGUAGE SQL AS $$SELECT 0$$");
    execute(&db, "DROP FUNCTION compare_it(integer,integer)");
    assert_eq!(counts(&snapshot(&db)), [2, 2, 2, 2]);
    execute(&db, "DROP FUNCTION changed(integer,integer) CASCADE");
    assert_eq!(counts(&snapshot(&db)), [2, 1, 1, 1]);
    execute(
        &db,
        "ALTER OPERATOR CLASS whole USING hash SET SCHEMA public",
    );
    execute(
        &db,
        "ALTER OPERATOR FAMILY whole USING hash SET SCHEMA public",
    );
    assert_eq!(counts(&snapshot(&db)), [1, 0, 0, 0]);
    execute(&db, "DROP OPERATOR FAMILY public.whole USING hash");
    db.close().unwrap();
}

#[test]
fn extension_owns_the_named_pair_and_moves_it_without_detaching_the_members() {
    let db=with_install("CREATE TABLE package_log(v text);CREATE OPERATOR CLASS whole FOR TYPE integer USING btree AS OPERATOR 1 <,FUNCTION 1 btint4cmp(int,int)").in_memory().unwrap();
    execute(&db, "CREATE SCHEMA arithmetic");
    execute(&db, INSTALL);
    fails(&db, "DROP OPERATOR CLASS public.whole USING btree", "2BP01");
    execute(
        &db,
        r#"ALTER EXTENSION "Pack.test" DROP OPERATOR CLASS public.whole USING btree"#,
    );
    execute(
        &db,
        r#"ALTER EXTENSION "Pack.test" ADD OPERATOR CLASS public.whole USING btree"#,
    );
    execute(&db, r#"ALTER EXTENSION "Pack.test" SET SCHEMA arithmetic"#);
    assert_eq!(counts(&snapshot(&db)), [1, 1, 1, 1]);
    execute(&db, UNINSTALL);
    assert_eq!(counts(&snapshot(&db)), [0; 4]);
    db.close().unwrap();
}

#[derive(Debug, Clone, Copy)]
enum Change {
    Install,
    Add,
    Rename,
    Remove,
    DropClass,
    DropFamily,
    Unchanged,
    Rollback,
}

#[rstest::rstest]
fn family_and_member_addresses_survive_each_snapshot(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
    #[values(
        Change::Install,
        Change::Add,
        Change::Rename,
        Change::Remove,
        Change::DropClass,
        Change::DropFamily,
        Change::Unchanged,
        Change::Rollback
    )]
    change: Change,
) {
    let (before, after) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open(path);
            execute(&db, "CREATE SCHEMA arithmetic");
            if !matches!(change, Change::Install) {
                install(&db);
            }
            if !matches!(change, Change::Install | Change::Add) {
                execute(&db, ADD);
            }
            (db, ())
        },
        |db| match change {
            Change::Install => install(db),
            Change::Add => {
                execute(db, ADD);
            }
            Change::Rename => {
                execute(db, RENAME);
            }
            Change::Remove => {
                execute(db, REMOVE);
            }
            Change::DropClass => {
                execute(db, DROP);
            }
            Change::DropFamily => {
                execute(db, DROP_FAMILY);
            }
            Change::Unchanged => {
                execute(db, "CREATE TABLE other_data(n integer)");
            }
            Change::Rollback => {
                execute(db, "BEGIN");
                execute(db, DROP_FAMILY);
                execute(db, "ROLLBACK");
            }
        },
        |db, _| snapshot(db),
    );
    match change {
        Change::Install => {
            assert_eq!(counts(&before), [0; 4]);
            assert_eq!(counts(&after), [1, 1, 2, 1]);
        }
        Change::Add => assert_eq!(counts(&after), [1, 1, 3, 2]),
        Change::Rename => {
            assert_eq!(before[0][0]["oid"], after[0][0]["oid"]);
            assert_eq!(after[0][0]["opfname"], Value::Str("renamed".into()));
        }
        Change::Remove => assert_eq!(counts(&after), [1, 1, 2, 1]),
        Change::DropClass => assert_eq!(counts(&after), [1, 0, 1, 1]),
        Change::DropFamily => assert_eq!(counts(&after), [0; 4]),
        Change::Rollback | Change::Unchanged => assert_eq!(before, after),
    }
}

fn visibility(db: &Engine) -> Vec<ResultRow> {
    execute(db,"SELECT c.oid, c.opcnamespace AS n, c.opcmethod, pg_opclass_is_visible(c.oid) AS class_visible, pg_opfamily_is_visible(f.oid) AS family_visible, pg_describe_object('pg_opclass'::regclass,c.oid,0) AS description FROM pg_opclass c JOIN pg_opfamily f ON c.opcfamily=f.oid WHERE c.opcname='whole' ORDER BY c.oid")
}

#[test]
fn visibility_is_scoped_by_method_and_kind_in_the_active_path() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    execute(&db, "CREATE SCHEMA arithmetic");
    execute(&db, "CREATE SCHEMA matching");
    execute(&db, "SET search_path=arithmetic,matching,public");
    execute(&db,"CREATE OPERATOR CLASS arithmetic.whole FOR TYPE int USING btree AS OPERATOR 1 <,FUNCTION 1 btint4cmp(int,int)");
    execute(&db,"CREATE OPERATOR CLASS arithmetic.whole FOR TYPE int USING hash AS OPERATOR 1 =,FUNCTION 1 hashint4(int)");
    execute(&db,"CREATE OPERATOR CLASS matching.whole FOR TYPE int USING btree AS OPERATOR 1 <,FUNCTION 1 btint4cmp(int,int)");
    let before = visibility(&db);
    execute(&db, "SET search_path=matching,arithmetic,public");
    let after = visibility(&db);
    assert_eq!(before.len(), 3);
    assert_eq!(after.len(), 3);
    for (index, (first, second)) in [(true, false), (true, true), (false, true)]
        .into_iter()
        .enumerate()
    {
        assert_eq!(before[index]["oid"], after[index]["oid"]);
        for column in ["class_visible", "family_visible"] {
            assert_eq!(before[index][column], Value::Bool(first));
            assert_eq!(after[index][column], Value::Bool(second));
        }
    }
    assert_eq!(
        after[0]["description"],
        Value::Str("operator class arithmetic.whole for access method btree".into())
    );
    assert_eq!(
        after[1]["description"],
        Value::Str("operator class whole for access method hash".into())
    );
    let missing = execute(
        &db,
        "SELECT pg_opclass_is_visible(0) AS c,pg_opfamily_is_visible(0) AS f",
    );
    assert_eq!(missing[0]["c"], Value::Null);
    assert_eq!(missing[0]["f"], Value::Null);
    db.close().unwrap();
}

#[test]
fn ownership_allows_rename_but_member_changes_require_superuser() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    execute(&db, "CREATE SCHEMA arithmetic");
    install(&db);
    execute(&db, "CREATE ROLE plain");
    execute(&db, "GRANT USAGE,CREATE ON SCHEMA arithmetic TO plain");
    execute(
        &db,
        "ALTER OPERATOR FAMILY arithmetic.numbers USING btree OWNER TO plain",
    );
    execute(&db, "SET ROLE plain");
    fails(&db, ADD, "42501");
    fails(
        &db,
        "CREATE OPERATOR FAMILY arithmetic.other USING btree",
        "42501",
    );
    fails(
        &db,
        "ALTER OPERATOR CLASS arithmetic.whole USING btree RENAME TO denied",
        "42501",
    );
    execute(&db, RENAME);
    execute(&db, "RESET ROLE");
    let rows = snapshot(&db);
    assert_eq!(counts(&rows), [1, 1, 2, 1]);
    assert_eq!(rows[0][0]["opfname"], Value::Str("renamed".into()));
    let plain = execute(&db, "SELECT 'plain'::regrole::oid AS role_id");
    assert_eq!(rows[0][0]["opfowner"], plain[0]["role_id"]);
    execute(&db, "REASSIGN OWNED BY plain TO CURRENT_USER");
    let transferred = snapshot(&db);
    assert_eq!(transferred[0][0]["opfowner"], transferred[1][0]["opcowner"]);
    assert_eq!(transferred[0][0]["oid"], rows[0][0]["oid"]);
    db.close().unwrap();
}

#[test]
fn declaration_errors_follow_the_written_types_and_member_order() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    execute(&db, "CREATE SCHEMA arithmetic");
    execute(&db, "SET search_path = arithmetic, public");
    execute(
        &db,
        "CREATE OPERATOR CLASS whole FOR TYPE integer USING btree AS FUNCTION 1 btint4cmp",
    );
    fails(
        &db,
        "DROP OPERATOR FAMILY IF EXISTS absent USING missing",
        "42704",
    );
    fails(
        &db,
        "CREATE OPERATOR CLASS whole FOR TYPE integer USING btree AS OPERATOR 1 +",
        "42P17",
    );
    fails(
        &db,
        "CREATE OPERATOR CLASS whole FOR TYPE integer USING btree AS OPERATOR 1 +, STORAGE absent",
        "42P17",
    );
    fails(
        &db,
        "CREATE OPERATOR CLASS whole FOR TYPE integer USING btree AS STORAGE absent, OPERATOR 1 +",
        "42704",
    );
    for kind in ["CLASS", "FAMILY"] {
        let query = format!("ALTER OPERATOR {kind} whole USING btree RENAME TO whole");
        let error = db.sql(&query, &[]).unwrap_err();
        assert_eq!(error.sqlstate(), Some("42710"));
        assert!(
            error
                .to_string()
                .contains("already exists in schema \"arithmetic\""),
            "{error:?}"
        );
    }
    let error = db.sql("CREATE OPERATOR CLASS other DEFAULT FOR TYPE integer USING hash AS FUNCTION 1 hashint4(int)", &[]).unwrap_err();
    assert_eq!(error.sqlstate(), Some("42710"));
    assert!(
        error
            .to_string()
            .contains("be default for type pg_catalog.int4"),
        "{error:?}"
    );
    assert_eq!(
        error.detail(),
        Some("Operator class \"int4_ops\" already is the default.")
    );
    assert_eq!(counts(&snapshot(&db)), [1, 1, 0, 1]);
    db.close().unwrap();
}

#[rstest::rstest]
fn class_and_members_follow_the_temporary_family_across_snapshots(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
) {
    use super::super::providers::Observation;
    let (before, after) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open(path);
            execute(&db, "CREATE SCHEMA arithmetic");
            execute(&db, "CREATE TEMP TABLE anchor(i int)");
            let names = execute(
                &db,
                "SELECT nspname FROM pg_namespace WHERE oid=pg_my_temp_schema()",
            );
            let Value::Str(schema) = &names[0]["nspname"] else {
                panic!("expected a session namespace")
            };
            execute(
                &db,
                &format!("CREATE OPERATOR FAMILY {schema}.session_numbers USING btree"),
            );
            execute(&db, &format!("CREATE OPERATOR CLASS arithmetic.session_whole FOR TYPE integer USING btree FAMILY {schema}.session_numbers AS OPERATOR 1 <, FUNCTION 1 btint4cmp(int,int)"));
            execute(
                &db,
                "COMMENT ON OPERATOR CLASS arithmetic.session_whole USING btree IS 'local'",
            );
            execute(&db, "CREATE OPERATOR FAMILY arithmetic.kept USING btree");
            execute(&db, &format!("CREATE FUNCTION {schema}.temp_compare(a int,b int) RETURNS int LANGUAGE SQL IMMUTABLE AS $$ SELECT a - b $$"));
            execute(&db, &format!("CREATE OPERATOR CLASS arithmetic.by_function FOR TYPE integer USING btree FAMILY arithmetic.kept AS FUNCTION 1 {schema}.temp_compare(int,int)"));
            execute(&db, &format!("CREATE OPERATOR CLASS arithmetic.by_input FOR TYPE {schema}.anchor USING btree FAMILY arithmetic.kept AS FUNCTION 1 ({schema}.anchor) btrecordcmp(record,record)"));
            assert_eq!(counts(&snapshot(&db)), [1, 3, 0, 2]);
            (db, ())
        },
        |db| {
            install(db);
            assert_eq!(counts(&snapshot(db)), [2, 4, 2, 3]);
        },
        |db, observation| {
            let mut current = snapshot(db);
            if matches!(observation, Observation::Live) {
                let kept = &current[0]
                    .iter()
                    .find(|row| row["opfname"] == Value::Str("kept".into()))
                    .unwrap()["oid"]
                    .clone();
                current[1].retain(|row| row["opcname"] == Value::Str("whole".into()));
                current[3].retain(|row| &row["amprocfamily"] != kept);
            }
            current
        },
    );
    assert_eq!(counts(&before), [1, 0, 0, 0]);
    assert_eq!(counts(&after), [2, 1, 2, 1]);
}

#[test]
fn options_functions_match_the_class_input_before_signature_validation() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    execute(&db, "CREATE SCHEMA arithmetic");
    for definition in [
        "(bigint) pg_catalog.brin_minmax_multi_options(internal)",
        "(bigint, text) pg_catalog.brin_minmax_multi_options(internal)",
        "(bigint) pg_catalog.btint4cmp(integer, integer)",
    ] {
        let sql = format!("CREATE OPERATOR CLASS arithmetic.opts FOR TYPE integer USING brin AS FUNCTION 5 {definition}");
        let error = db.sql(&sql, &[]).unwrap_err();
        assert_eq!(error.sqlstate(), Some("42P17"), "{error:?}");
        assert!(error.to_string().contains("associated data types for operator class options parsing functions must match opclass input type"), "{error:?}");
        assert_eq!(counts(&snapshot(&db)), [0; 4]);
    }
    execute(&db,"CREATE OPERATOR CLASS arithmetic.opts FOR TYPE integer USING brin AS FUNCTION 5 (integer) pg_catalog.brin_minmax_multi_options(internal)");
    assert_eq!(counts(&snapshot(&db)), [1, 1, 0, 1]);
    db.close().unwrap();
}
