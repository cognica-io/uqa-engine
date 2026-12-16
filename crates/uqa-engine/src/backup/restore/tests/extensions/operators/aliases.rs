//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Operator names and signatures resolve and format against the same visible catalog.

use super::*;

fn text(db: &Engine, query: &str, expected: &str) {
    assert_eq!(
        execute(db, query)[0]["v"],
        Value::Str(expected.into()),
        "{query}"
    );
}

#[test]
fn operator_aliases_keep_unary_positions_and_distinguish_missing_from_ambiguous() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    text(
        &db,
        "SELECT 'pg_catalog.+(integer, integer)'::regoperator::text AS v",
        "+(integer,integer)",
    );
    text(
        &db,
        "SELECT ' + ( NONE , int4 ) '::regoperator::text AS v",
        "+(NONE,integer)",
    );
    text(
        &db,
        "SELECT 'pg_catalog.+(int,int)'::regoperator::regoper::text AS v",
        "pg_catalog.+",
    );
    for ty in ["regoper", "regoperator"] {
        text(&db, &format!("SELECT '0'::{ty}::text AS v"), "0");
        text(
            &db,
            &format!("SELECT '4294967295'::{ty}::text AS v"),
            "4294967295",
        );
    }
    for (input, code) in [
        ("'-'::regoper", "42725"),
        ("'pg_catalog.+'::regoper", "42725"),
        ("'-'::regoperator", "22P02"),
        ("'foo'::regoper", "42883"),
        ("'missing.+(int,int)'::regoperator", "42883"),
        ("'+(int)'::regoperator", "42P02"),
        ("'+()'::regoperator", "54023"),
        ("'+(int,int,int)'::regoperator", "54023"),
        ("'+(int, missing)'::regoperator", "42704"),
        ("'+(int,NONE)'::regoperator", "42883"),
        (r#"'+(int,  "NONE")'::regoperator"#, "42704"),
        ("'+(none,none)'::regoperator", "42883"),
        ("'other.public.+(int,int)'::regoperator", "0A000"),
    ] {
        fails(&db, &format!("SELECT {input}"), code);
    }
    for expression in [
        "to_regoper('+')",
        "to_regoperator('+')",
        "to_regoperator('+(int)')",
        "to_regoperator('+(int,missing)')",
        "pg_operator_is_visible(0)",
        "pg_operator_is_visible(4294967295::oid)",
    ] {
        assert_eq!(
            execute(&db, &format!("SELECT {expression} AS v"))[0]["v"],
            Value::Null,
            "{expression}"
        );
    }
    fails(&db, "SELECT to_regoper('other.public.+')", "0A000");
    db.close().unwrap();
}

const NAMES: &str = r#"SELECT oprname,oid::regoper::text AS short,oid::regoperator::text AS signature,pg_operator_is_visible(oid) AS visible FROM pg_operator WHERE oprnamespace='"AB.c"'::regnamespace ORDER BY oprname, oprleft"#;
const FIRST: &str = r#"CREATE OPERATOR "AB.c".+# (leftarg=int,rightarg=int,function=int4mi)"#;
const SECOND: &str =
    r#"CREATE OPERATOR "AB.c".+# (leftarg=bigint,rightarg=bigint,function=int8pl)"#;

#[test]
fn a_hidden_signature_can_be_found_by_qualified_name_and_a_visible_name_may_be_ambiguous() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    execute(&db, r#"CREATE SCHEMA "AB.c""#);
    execute(&db, FIRST);
    let rows = execute(&db, NAMES);
    assert_eq!(rows[0]["visible"], Value::Bool(false));
    assert_eq!(
        rows[0]["signature"],
        Value::Str(r#""AB.c".+#(integer,integer)"#.into())
    );
    text(
        &db,
        r#"SELECT to_regoper('"AB.c".+#')::text AS v"#,
        r#""AB.c".+#"#,
    );
    execute(&db, r#"SET search_path="AB.c",public"#);
    text(&db, "SELECT to_regoper('+#')::text AS v", "+#");
    execute(&db, SECOND);
    fails(&db, "SELECT '+#'::regoper", "42725");
    let rows = execute(&db, NAMES);
    assert_eq!(rows.len(), 2);
    for row in &rows {
        assert_eq!(row["short"], Value::Str(r#""AB.c".+#"#.into()));
        assert_eq!(row["visible"], Value::Bool(true));
    }
    text(
        &db,
        "SELECT to_regoperator('+#(int,int)')::text AS v",
        "+#(integer,integer)",
    );
    execute(
        &db,
        "CREATE VIEW operator_reference AS SELECT '+#(int,int)'::regoperator AS item",
    );
    fails(&db, "DROP OPERATOR +#(int,int)", "2BP01");
    execute(&db, "DROP OPERATOR +#(bigint,bigint)");
    text(
        &db,
        "SELECT item::text AS v FROM operator_reference",
        "+#(integer,integer)",
    );
    db.close().unwrap();
}
