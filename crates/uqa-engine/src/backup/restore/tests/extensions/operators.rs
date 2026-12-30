//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` operator lookup and dependency identity across catalog generations.

mod aliases;
mod alteration;

use super::{
    compare_live_and_restored, execute, fails, with_install, DatabaseStartup, Engine, Provider,
    ResultRow, Value, INSTALL, UNINSTALL,
};

const FUNCTION: &str = "CREATE FUNCTION arithmetic.blend(integer,integer) RETURNS integer LANGUAGE SQL IMMUTABLE AS $$SELECT $1 * 10 + $2$$";
const CREATE: &str = "CREATE OPERATOR arithmetic.+# (leftarg=integer,rightarg=integer,function=arithmetic.blend,commutator=operator(arithmetic.#+))";
const COMPLETE: &str = "CREATE OPERATOR arithmetic.#+ (leftarg=integer,rightarg=integer,function=int4mi,commutator=operator(arithmetic.+#))";
const DROP: &str = "DROP OPERATOR arithmetic.+#(integer,integer)";
const RENAME: &str = "ALTER FUNCTION arithmetic.blend(integer,integer) RENAME TO changed";
const READ: &str = "SELECT 4 OPERATOR(arithmetic.+#) 2 AS v";
const REVERSE: &str = "SELECT 2 OPERATOR(arithmetic.#+) 4 AS v";

fn declarations(db: &Engine) {
    execute(db, "CREATE SCHEMA arithmetic");
    execute(db, FUNCTION);
}

fn rows(db: &Engine) -> Vec<ResultRow> {
    execute(db, "SELECT oid,oprname,oprkind,oprleft,oprright,oprresult,oprcode,oprcom,oprnegate FROM pg_operator WHERE oprnamespace='arithmetic'::regnamespace ORDER BY oprname")
}

fn value(db: &Engine, query: &str, expected: i64) {
    assert_eq!(execute(db, query)[0]["v"], Value::Int(expected), "{query}");
}

fn view(db: &Engine) {
    execute(db, "CREATE TABLE arithmetic.inputs(a int,b int)");
    execute(db, "INSERT INTO arithmetic.inputs VALUES (4,2),(9,0)");
    execute(db, "CREATE VIEW arithmetic.numbers AS SELECT a OPERATOR(arithmetic.+#) b AS k FROM arithmetic.inputs");
}

#[test]
fn shell_completion_keeps_the_referenced_oid_and_drop_unlinks_the_other_side() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    declarations(&db);
    execute(&db, CREATE);
    let shell = rows(&db);
    assert_eq!(shell.len(), 2);
    assert_eq!(shell[0]["oid"], shell[1]["oprcom"]);
    assert_eq!(shell[0]["oprcom"], shell[1]["oid"]);
    fails(&db, CREATE, "42723");
    fails(&db, REVERSE, "42883");
    execute(&db, COMPLETE);
    assert_eq!(rows(&db)[0]["oid"], shell[0]["oid"]);
    value(&db, REVERSE, -2);
    execute(
        &db,
        "CREATE OPERATOR arithmetic.!! (rightarg=integer,function=int4um)",
    );
    value(&db, "SELECT OPERATOR(arithmetic.!!) 9 AS v", -9);
    execute(&db, "SET search_path=arithmetic,public");
    value(&db, "SELECT !! 9 AS v", -9);
    value(&db, "SELECT 4 +# 2 AS v", 42);
    execute(&db, DROP);
    assert_eq!(rows(&db)[1]["oprcom"], Value::Int(0));
    value(&db, REVERSE, -2);
    db.close().unwrap();
}

#[test]
fn operator_search_path_masks_only_the_identical_signature() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    declarations(&db);
    execute(
        &db,
        "CREATE OPERATOR arithmetic.+ (leftarg=integer,rightarg=integer,function=int4mi)",
    );
    execute(&db, "SET search_path=arithmetic,public");
    value(&db, "SELECT 8 + 3 AS v", 11);
    value(&db, "SELECT 8 OPERATOR(arithmetic.+) 3 AS v", 5);
    execute(&db, "SET search_path=arithmetic,pg_catalog,public");
    value(&db, "SELECT 8 + 3 AS v", 5);
    value(&db, "SELECT 8 + '3' AS v", 5);
    value(&db, "SELECT 8 OPERATOR(pg_catalog.+) 3 AS v", 11);
    value(&db, "SELECT 8::bigint + 3::bigint AS v", 11);
    value(&db, "SELECT int4pl(8,3) AS v", 11);
    fails(&db, "SELECT int4pl(2147483647,1)", "22003");
    fails(&db, "SELECT 1 OPERATOR(public.+) 2", "42883");
    db.close().unwrap();
}

#[test]
fn view_tracks_one_operator_even_when_its_procedure_is_shared() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    declarations(&db);
    execute(&db, CREATE);
    execute(
        &db,
        "CREATE OPERATOR arithmetic.#? (leftarg=int,rightarg=int,function=arithmetic.blend)",
    );
    view(&db);
    execute(&db, "DROP OPERATOR arithmetic.#?(int,int)");
    execute(&db, RENAME);
    let definition = "SELECT pg_get_viewdef('arithmetic.numbers'::regclass) AS v";
    assert_eq!(
        execute(&db, definition)[0]["v"],
        Value::Str(" SELECT (a OPERATOR(arithmetic.+#) b) AS k\n   FROM arithmetic.inputs;".into())
    );
    execute(&db, "SET search_path=arithmetic,public");
    assert_eq!(
        execute(&db, definition)[0]["v"],
        Value::Str(" SELECT (a +# b) AS k\n   FROM inputs;".into())
    );
    value(&db, "SELECT max(k) AS v FROM numbers", 90);
    fails(&db, DROP, "2BP01");
    fails(&db, "DROP FUNCTION changed(int,int)", "2BP01");
    execute(&db, "DROP OPERATOR +#(int,int) CASCADE");
    fails(&db, "SELECT * FROM numbers", "42P01");
    value(&db, "SELECT changed(4,2) AS v", 42);
    db.close().unwrap();
}

#[test]
fn extension_membership_controls_drop_and_removal() {
    let db = with_install(
        "CREATE TABLE package_log(v text); CREATE OPERATOR public.+# (leftarg=integer,rightarg=integer,function=pg_catalog.int4pl)",
    )
    .in_memory()
    .unwrap();
    execute(&db, INSTALL);
    value(&db, "SELECT 4 +# 2 AS v", 6);
    fails(&db, "DROP OPERATOR +#(integer,integer)", "2BP01");
    execute(
        &db,
        r#"ALTER EXTENSION "Pack.test" DROP OPERATOR public.+#(int,int)"#,
    );
    execute(
        &db,
        r#"ALTER EXTENSION "Pack.test" ADD OPERATOR public.+#(int,int)"#,
    );
    execute(&db, UNINSTALL);
    fails(&db, "SELECT 4 +# 2", "42883");
    db.close().unwrap();
}

#[derive(Clone, Copy, Debug)]
enum Change {
    Add,
    Complete,
    Rename,
    Remove,
    Unchanged,
    Rollback,
}

fn observe(db: &Engine) -> (Vec<ResultRow>, Vec<ResultRow>, Vec<ResultRow>) {
    let definitions = rows(db);
    let identities = execute(
        db,
        "SELECT s.signature::text AS selected, i.identity, \
         a.object_names::text AS names, a.object_args::text AS arguments, \
         o.classid='pg_operator'::regclass \
         AND o.objid=s.signature::oid AND o.objsubid=0 AS matches \
         FROM arithmetic.operator_ids s \
         CROSS JOIN LATERAL pg_identify_object('pg_operator'::regclass,s.signature,0) i \
         CROSS JOIN LATERAL pg_identify_object_as_address('pg_operator'::regclass,s.signature,0) a \
         CROSS JOIN LATERAL pg_get_object_address(a.type,a.object_names,a.object_args) o",
    );
    for identity in &identities {
        assert_eq!(identity["matches"], Value::Bool(true));
        assert_eq!(identity["selected"], identity["identity"]);
    }

    let aliases = execute(
        db,
        "SELECT short::text AS short, signature::text AS signature FROM arithmetic.operator_ids",
    );
    assert_eq!(identities.len(), aliases.len());
    if let Some(alias) = aliases.first() {
        let symbol = if definitions.iter().any(|row| {
            row["oprname"] == Value::Str("#+".into()) && row["oprresult"] != Value::Int(0)
        }) {
            "#+"
        } else {
            "+#"
        };
        assert_eq!(alias["short"], Value::Str(format!("arithmetic.{symbol}")));
        assert_eq!(
            alias["signature"],
            Value::Str(format!("arithmetic.{symbol}(integer,integer)"))
        );
    }
    if !definitions
        .iter()
        .any(|row| row["oprname"] == Value::Str("+#".into()))
    {
        fails(db, READ, "42883");
        assert!(aliases.is_empty());
        return (definitions, Vec::new(), identities);
    }
    value(db, READ, 42);
    assert_eq!(aliases.len(), 1);
    let read = execute(db, "SELECT k FROM arithmetic.numbers ORDER BY k");
    assert_eq!(read[0]["k"], Value::Int(42));
    assert_eq!(read[1]["k"], Value::Int(90));
    (definitions, read, identities)
}

#[rstest::rstest]
fn additions_links_and_views_restore_from_the_same_snapshot(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
    #[values(
        Change::Add,
        Change::Complete,
        Change::Rename,
        Change::Remove,
        Change::Unchanged,
        Change::Rollback
    )]
    change: Change,
) {
    let add = |db: &Engine| {
        execute(db, CREATE);
        execute(db,"INSERT INTO arithmetic.operator_ids VALUES ('arithmetic.+#'::regoper,'arithmetic.+#(int,int)'::regoperator)");
        view(db);
    };
    let (before, after) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open(path);
            declarations(&db);
            execute(
                &db,
                "CREATE TABLE arithmetic.operator_ids(short regoper, signature regoperator)",
            );
            if !matches!(change, Change::Add) {
                add(&db);
            }
            (db, ())
        },
        |db| match change {
            Change::Add => add(db),
            Change::Complete => {
                execute(db, COMPLETE);
                execute(db,"UPDATE arithmetic.operator_ids SET short='arithmetic.#+',signature='arithmetic.#+(int,int)'");
            }
            Change::Rename => {
                execute(db, RENAME);
            }
            Change::Remove => {
                execute(db, "DELETE FROM arithmetic.operator_ids");
                execute(
                    db,
                    "DROP FUNCTION arithmetic.blend(integer,integer) CASCADE",
                );
            }
            Change::Unchanged => {
                execute(db, "CREATE TABLE other_data(n int)");
            }
            Change::Rollback => {
                execute(db, "BEGIN");
                execute(db, COMPLETE);
                execute(db, "ROLLBACK");
            }
        },
        |db, _| {
            let result = observe(db);
            if let Some(reverse) = result
                .0
                .iter()
                .find(|row| row["oprname"] == Value::Str("#+".into()))
            {
                if reverse["oprresult"] == Value::Int(0) {
                    fails(db, REVERSE, "42883");
                } else {
                    value(db, REVERSE, -2);
                }
            }
            result
        },
    );
    match change {
        Change::Add => assert!(before.0.is_empty() && after.0.len() == 2),
        Change::Complete => {
            assert_eq!(before.0[0]["oid"], after.0[0]["oid"]);
            assert_ne!(before.0[0]["oprcode"], after.0[0]["oprcode"]);
        }
        Change::Remove => assert!(after.1.is_empty()),
        Change::Rename | Change::Unchanged | Change::Rollback => assert_eq!(before, after),
    }
}

#[test]
fn implementation_privileges_are_checked_at_definition_and_at_call() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    execute(&db,"CREATE FUNCTION public.subtract_two(integer,integer) RETURNS integer LANGUAGE SQL AS $$SELECT $1 - $2$$");
    execute(&db, "CREATE ROLE appop");
    execute(&db, "CREATE SCHEMA arithmetic AUTHORIZATION appop");
    execute(
        &db,
        "REVOKE EXECUTE ON FUNCTION public.subtract_two(int,int) FROM PUBLIC",
    );
    execute(&db, "SET ROLE appop");
    let define="CREATE OPERATOR arithmetic.+# (leftarg=integer,rightarg=integer,function=public.subtract_two)";
    fails(&db, define, "42501");
    assert!(rows(&db).is_empty());
    execute(&db, "RESET ROLE");
    execute(
        &db,
        "GRANT EXECUTE ON FUNCTION public.subtract_two(int,int) TO appop",
    );
    execute(&db, "SET ROLE appop");
    execute(&db, define);
    value(&db, READ, 2);
    execute(
        &db,
        "CREATE VIEW arithmetic.result AS SELECT 4 OPERATOR(arithmetic.+#) 2 AS v",
    );
    execute(&db, "RESET ROLE");
    execute(
        &db,
        "REVOKE EXECUTE ON FUNCTION public.subtract_two(int,int) FROM appop",
    );
    execute(&db, "SET ROLE appop");
    fails(&db, READ, "42501");
    fails(&db, "SELECT * FROM arithmetic.result", "42501");
    fails(&db, DROP, "2BP01");
    execute(&db, "DROP OPERATOR arithmetic.+#(int,int) CASCADE");
    db.close().unwrap();
}

#[test]
fn sql_standard_body_references_the_operator_and_preserves_its_implementation() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    declarations(&db);
    execute(&db, CREATE);
    execute(&db,"CREATE FUNCTION calculate(int,int) RETURNS integer LANGUAGE SQL RETURN $1 OPERATOR(arithmetic.+#) $2");
    execute(&db, RENAME);
    let query = "SELECT calculate(4,2) AS v";
    value(&db, query, 42);
    fails(&db, DROP, "2BP01");
    execute(&db, "DROP OPERATOR arithmetic.+#(int,int) CASCADE");
    fails(&db, query, "42883");
    value(&db, "SELECT arithmetic.changed(4,2) AS v", 42);
    db.close().unwrap();
}

fn declare_symbol(db: &Engine, symbol: &str) {
    execute(db,&format!("CREATE OPERATOR arithmetic.{symbol} (leftarg=int,rightarg=int,function=arithmetic.blend)"));
}

#[rstest::rstest]
fn scalar_operator_overloads_use_the_declared_function(
    #[values(
        "&&", "<@", "@>", "@@", "@?", "-|-", "#-", "?", "?|", "?&", "->", "->>", "#>", "#>>"
    )]
    symbol: &str,
) {
    let db = DatabaseStartup::default().in_memory().unwrap();
    declarations(&db);
    execute(&db,"CREATE FUNCTION arithmetic.contains_op(integer,integer) RETURNS integer LANGUAGE SQL IMMUTABLE AS $$SELECT $1 + $2$$");
    execute(&db, "SET search_path = arithmetic,public");
    declare_symbol(&db, symbol);
    value(&db, &format!("SELECT 4 {symbol} 2 AS v"), 42);
    db.close().unwrap();
}

#[test]
fn field_and_json_syntax_keep_the_actual_column_types() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    declarations(&db);
    execute(&db,"CREATE FUNCTION arithmetic.contains_op(integer,integer) RETURNS integer LANGUAGE SQL IMMUTABLE AS $$SELECT $1 + $2$$");
    execute(&db, "SET search_path = arithmetic,public");
    declare_symbol(&db, "@@");
    declare_symbol(&db, "->>");
    execute(&db, "CREATE TABLE source(a int,b int)");
    execute(&db, "INSERT INTO source VALUES (4,2)");
    value(&db, "SELECT a @@ b AS v FROM source", 42);
    execute(
        &db,
        "CREATE VIEW combined AS SELECT a @@ b AS v FROM source",
    );
    value(&db, "SELECT v FROM combined", 42);
    value(&db, "SELECT a ->> b AS v FROM source", 42);
    db.close().unwrap();
}

#[test]
fn operator_overloads_preserve_the_callers_syntax_and_bootstrap_signatures() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    declarations(&db);
    execute(&db,"CREATE FUNCTION arithmetic.contains_op(integer,integer) RETURNS integer LANGUAGE SQL IMMUTABLE AS $$SELECT $1 + $2$$");
    execute(&db, "SET search_path = arithmetic,public");
    for symbol in ["@>", "?", "->>"] {
        declare_symbol(&db, symbol);
    }
    value(&db, "SELECT contains_op(4,2) AS v", 6);
    let rows = execute(
        &db,
        r#"SELECT ARRAY[1,2] @> ARRAY[2] AS yes, '{"a":1}'::jsonb ? 'a' AS present, '{"k":"v"}'::jsonb ->> 'k' AS item"#,
    );
    assert_eq!(rows[0]["yes"], Value::Bool(true));
    assert_eq!(rows[0]["present"], Value::Bool(true));
    assert_eq!(rows[0]["item"], Value::Str("v".into()));
    execute(
        &db,
        "CREATE VIEW probe AS SELECT 4 @> 2 AS a,4 ? 2 AS b,4 ->> 2 AS c",
    );
    let row = &execute(&db, "SELECT * FROM probe")[0];
    for key in ["a", "b", "c"] {
        assert_eq!(row[key], Value::Int(42));
    }
    fails(&db, "DROP OPERATOR arithmetic.@>(int,int)", "2BP01");
    db.close().unwrap();
}

#[test]
fn a_deparsed_view_qualifies_only_the_hidden_signature_after_a_path_change() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    execute(&db, "CREATE SCHEMA arithmetic");
    execute(&db, FUNCTION);
    execute(&db, "SET search_path=arithmetic,pg_catalog,public");
    execute(
        &db,
        "CREATE OPERATOR arithmetic.% (leftarg=int,rightarg=int,function=arithmetic.blend)",
    );
    execute(&db,"CREATE VIEW keep_qualified AS SELECT 4 % 2 AS shadowed, 4 OPERATOR(pg_catalog.%) 2 AS explicit");
    for (path, expected) in [
        (
            "arithmetic,pg_catalog,public",
            " SELECT (4 % 2) AS shadowed,\n    (4 OPERATOR(pg_catalog.%) 2) AS explicit;",
        ),
        (
            "pg_catalog,arithmetic,public",
            " SELECT (4 OPERATOR(arithmetic.%) 2) AS shadowed,\n    (4 % 2) AS explicit;",
        ),
    ] {
        execute(&db, &format!("SET search_path={path}"));
        let rows = execute(
            &db,
            "SELECT pg_get_viewdef('keep_qualified'::regclass) AS definition",
        );
        let Value::Str(definition) = &rows[0]["definition"] else {
            panic!("view SQL")
        };
        assert_eq!(definition, expected);
        let actual = execute(&db, definition);
        assert_eq!(actual, execute(&db, "SELECT * FROM keep_qualified"));
        assert_eq!(actual[0]["shadowed"], Value::Int(42));
        assert_eq!(actual[0]["explicit"], Value::Int(0));
    }
    db.close().unwrap();
}
