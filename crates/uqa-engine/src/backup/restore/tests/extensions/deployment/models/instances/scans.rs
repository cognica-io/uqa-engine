//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{execute, fails, open, Provider, APPLY, CREATE, DROP, UPGRADE};
use uqa_core::Value;

pub(super) const PERMIT_READ: &str =
    r#"CALL uqa_data_model.grant_operation('"Live:sample.v1"','readings','reader')"#;
pub(super) const SCAN: &str = r#"SELECT label, units FROM uqa_data_model.scan('public."Live:sample.v1"','readings', 1) ORDER BY label"#;
pub(super) const CREATE_VIEW: &str = r#"CREATE VIEW current_readings AS SELECT * FROM uqa_data_model.scan('public."Live:sample.v1"','readings', 1)"#;

#[rstest::rstest]
fn typed_records_are_read_from_the_sql_snapshot(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
) {
    let dir = tempfile::tempdir().unwrap();
    let db = open(provider, &dir.path().join("db"));
    execute(&db, CREATE);
    let first = execute(&db, SCAN);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0]["label"], Value::Str("seed".into()));
    assert_eq!(first[0]["units"], Value::Int(6));
    execute(&db, "BEGIN; SAVEPOINT one");
    execute(&db, APPLY);
    let both = execute(&db, SCAN);
    assert_eq!(both.len(), 2);
    assert_eq!(both[0]["label"], Value::Str("item".into()));
    assert_eq!(both[0]["units"], Value::Int(9));
    assert_eq!(both[1], first[0]);
    execute(&db, "ROLLBACK TO one; COMMIT");
    assert_eq!(execute(&db, SCAN), first);
    execute(&db, APPLY);
    assert_eq!(execute(&db, SCAN), both);
    execute(&db, "BEGIN READ ONLY");
    assert_eq!(execute(&db, SCAN), both);
    execute(&db, "COMMIT");
    execute(&db, UPGRADE);
    let upgraded = execute(&db, SCAN);
    assert_eq!(upgraded.len(), 1);
    assert_eq!(upgraded[0]["units"], Value::Int(9));
}

#[test]
fn select_privileges_and_source_identity_are_independent_of_spelling() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(Provider::Memory, &dir.path().join("db"));
    execute(&db, CREATE);
    execute(&db, "CREATE ROLE reader; SET ROLE reader");
    fails(&db, SCAN, "42501");
    execute(&db, "RESET ROLE");
    execute(&db, PERMIT_READ);
    execute(&db, "SET ROLE reader");
    assert_eq!(execute(&db, SCAN).len(), 1);
    execute(&db, "RESET ROLE");
    execute(
        &db,
        r#"CALL uqa_data_model.revoke_operation('"Live:sample.v1"','readings','reader')"#,
    );
    execute(&db, "SET ROLE reader");
    fails(&db, SCAN, "42501");
    execute(&db, "RESET ROLE");
    fails(
        &db,
        r#"SELECT * FROM uqa_data_model.scan('"Live:sample.v1"','append','{}'::jsonb)"#,
        "42809",
    );
    fails(
        &db,
        r#"SELECT * FROM uqa_data_model.scan('"Live:sample.v1"','readings',false)"#,
        "42883",
    );
    execute(&db,"CREATE FUNCTION public.scan(text,text,integer) RETURNS TABLE (n int) LANGUAGE SQL AS 'SELECT 41'");
    assert_eq!(
        execute(&db, "SELECT n FROM public.scan('x','y',1)")[0]["n"],
        Value::Int(41)
    );
}

#[test]
fn parameters_aliases_and_outer_references_feed_the_selected_operation() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(Provider::Memory, &dir.path().join("db"));
    execute(&db, CREATE);
    execute(&db, APPLY);
    execute(
        &db,
        r#"PREPARE reading AS SELECT sum(units) AS n FROM uqa_data_model.scan('"Live:sample.v1"', 'readings', $1)"#,
    );
    let first = execute(&db, "EXECUTE reading(1)");
    let second = execute(&db, "EXECUTE reading(2)");
    assert_ne!(first, second);
    let rows = execute(
        &db,
        r#"SELECT t.v, r.n, r.pos FROM (VALUES (5),(8)) AS t(v)
        CROSS JOIN LATERAL uqa_data_model.scan('"Live:sample.v1"', 'readings', t.v) WITH ORDINALITY AS r(k,n,pos)
        WHERE r.k = 'seed' ORDER BY t.v"#,
    );
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["n"], Value::Int(10));
    assert_eq!(rows[1]["n"], Value::Int(13));
    assert_eq!(rows[0]["pos"], Value::Int(2));
    fails(
        &db,
        "PREPARE unknown_model(text) AS SELECT * FROM uqa_data_model.scan($1,'readings',1)",
        "42P18",
    );
}

#[test]
fn views_retain_instance_identity_and_block_restricted_drop() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(Provider::Memory, &dir.path().join("db"));
    execute(&db, CREATE);
    execute(&db, CREATE_VIEW);
    let rows = execute(&db, SCAN);
    assert_eq!(execute(&db, "SELECT * FROM current_readings"), rows);
    fails(&db, DROP, "2BP01");
    execute(
        &db,
        r#"CALL uqa_data_model.rename_instance('"Live:sample.v1"','renamed')"#,
    );
    execute(&db, CREATE);
    execute(&db, APPLY);
    assert_eq!(execute(&db, "SELECT * FROM current_readings"), rows);

    let view = execute(
        &db,
        "SELECT pg_get_viewdef('current_readings'::regclass) AS definition",
    );
    let Value::Str(definition) = &view[0]["definition"] else {
        panic!("missing definition")
    };
    assert!(definition.contains("renamed"), "{definition}");
    assert!(!definition.contains("Live:sample"), "{definition}");
    assert_eq!(execute(&db, definition), rows);
    execute(&db, "CALL uqa_data_model.drop_instance('renamed',true)");
    fails(&db, "SELECT * FROM current_readings", "42P01");
}

#[test]
fn breaking_changes_depend_on_retained_operations_and_views() {
    const CHANGE: &str = r#"CALL uqa_data_model.upgrade_instance('"Live:sample.v1"', 3, '{}')"#;
    let dir = tempfile::tempdir().unwrap();
    let db = open(Provider::Memory, &dir.path().join("db"));
    execute(&db, CREATE);
    execute(&db, APPLY);
    let before = super::instance(&db);
    let data = execute(&db, SCAN);
    execute(&db, CREATE_VIEW);
    fails(&db, CHANGE, "2BP01");
    assert_eq!(
        execute(&db, "SELECT * FROM current_readings ORDER BY label"),
        data
    );
    execute(&db, "DROP VIEW current_readings; CREATE ROLE reader");
    execute(&db, PERMIT_READ);
    fails(&db, CHANGE, "2BP01");
    execute(
        &db,
        r#"CALL uqa_data_model.revoke_operation('"Live:sample.v1"','readings','reader')"#,
    );
    assert_eq!(super::instance(&db), before);
    execute(&db, CHANGE);
    assert_ne!(
        super::instance(&db).schema_generation,
        before.schema_generation
    );
    let result = execute(
        &db,
        r#"SELECT width FROM uqa_data_model.scan('"Live:sample.v1"', 'readings', 2)"#,
    );
    assert_eq!(result[0]["width"], Value::Int(10));
}
