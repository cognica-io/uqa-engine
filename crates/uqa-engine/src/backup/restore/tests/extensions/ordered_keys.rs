//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Declared index keys retain their selected classes through lookup, dependency changes and restore.

use super::{
    compare_live_and_restored, execute, fails, DatabaseStartup, Engine, Provider, ResultRow, Value,
};

const CREATE_CLASS: &str = "CREATE OPERATOR CLASS custom.rev FOR TYPE integer USING btree AS OPERATOR 1 >, OPERATOR 2 >=, OPERATOR 3 =, OPERATOR 4 <=, OPERATOR 5 <, FUNCTION 1 custom.reverse_int(int,int)";
const CREATE_INDEX: &str =
    "CREATE INDEX selected ON numbered (n custom.rev, label pg_catalog.text_pattern_ops)";
const DEFINITION: &str = "SELECT pg_get_indexdef('selected'::regclass) AS def";
const IDENTITY: &str = "SELECT i.indexrelid, i.indclass::text AS classes, c.oid AS selected_oid, c.opcname FROM pg_index i JOIN pg_depend d ON i.indexrelid=d.objid JOIN pg_opclass c ON d.refobjid=c.oid WHERE d.classid='pg_class'::regclass AND d.refclassid='pg_opclass'::regclass AND d.deptype='n' AND i.indexrelid='selected'::regclass";

fn schema(db: &Engine) {
    execute(db, "CREATE SCHEMA custom");
    execute(db, "CREATE TABLE numbered(n int, label text)");
    execute(db, "CREATE FUNCTION custom.reverse_int(a int,b int) RETURNS int LANGUAGE SQL STRICT IMMUTABLE AS $$ SELECT btint4cmp(b, a) $$");
    execute(db, CREATE_CLASS);
}

mod ranges;

fn replace_class(db: &Engine) {
    execute(
        db,
        "ALTER OPERATOR CLASS custom.rev USING btree RENAME TO other_order",
    );
    execute(db, "CREATE OPERATOR FAMILY custom.new_family USING btree");
    execute(db, "CREATE OPERATOR CLASS custom.rev FOR TYPE integer USING btree FAMILY custom.new_family AS FUNCTION 1 btint4cmp(int,int)");
}

fn definition(db: &Engine) -> String {
    let rows = execute(db, DEFINITION);
    let Value::Str(text) = &rows[0]["def"] else {
        panic!("missing index definition")
    };
    text.clone()
}

fn selected(db: &Engine) -> Vec<ResultRow> {
    let rows = execute(db, IDENTITY);
    assert_eq!(rows.len(), 1, "{rows:?}");
    let pattern = execute(db, "SELECT oid FROM pg_opclass WHERE opcname='text_pattern_ops' AND opcmethod=(SELECT oid FROM pg_am WHERE amname='btree')");
    let (Value::Int(first), Value::Int(second)) = (&rows[0]["selected_oid"], &pattern[0]["oid"])
    else {
        panic!("expected class OIDs")
    };
    assert_eq!(rows[0]["classes"], Value::Str(format!("{first} {second}")));
    rows
}

#[test]
fn index_key_diagnostics_and_visibility_use_the_selected_method_and_current_namespace() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    schema(&db);
    for (key, state, diagnostic) in [
        (
            "(n pg_catalog.text_ops)",
            "42804",
            "does not accept data type integer",
        ),
        (
            "(n custom.missing)",
            "42704",
            "does not exist for access method \"btree\"",
        ),
        (
            "USING hash(n custom.rev)",
            "42704",
            "does not exist for access method \"hash\"",
        ),
        (
            "((n+1) custom.missing)",
            "42704",
            "does not exist for access method \"btree\"",
        ),
    ] {
        let error = db
            .sql(&format!("CREATE INDEX bad ON numbered {key}"), &[])
            .unwrap_err();
        assert_eq!(error.sqlstate(), Some(state), "{error:?}");
        assert!(error.to_string().contains(diagnostic), "{error:?}");
    }
    execute(&db, CREATE_INDEX);
    let bound = selected(&db);
    let initial = definition(&db);
    assert!(
        initial.contains("n custom.rev, label text_pattern_ops"),
        "{initial}"
    );
    execute(&db, "SET search_path TO custom, public");
    assert!(definition(&db).contains("n rev, label text_pattern_ops"));
    execute(&db, "CREATE OPERATOR CLASS public.rev FOR TYPE integer USING btree AS FUNCTION 1 btint4cmp(int,int)");
    execute(&db, "SET search_path TO public, custom");
    assert!(definition(&db).contains("n custom.rev, label text_pattern_ops"));
    assert_eq!(selected(&db), bound);
    execute(&db, "DROP OPERATOR CLASS rev USING btree");
    fails(&db, "DROP OPERATOR CLASS custom.rev USING btree", "2BP01");
    execute(&db, "DROP OPERATOR CLASS custom.rev USING btree CASCADE");
    assert!(execute(&db, "SELECT oid FROM pg_class WHERE relname='selected'").is_empty());
    db.close().unwrap();
}

#[rstest::rstest]
fn restored_index_and_class_keep_the_same_binding_when_the_name_is_reused(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
) {
    let (before, after) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open(path);
            schema(&db);
            execute(&db, CREATE_INDEX);
            (db, ())
        },
        replace_class,
        |db, _| (definition(db), selected(db)),
    );
    assert!(before.0.contains("n custom.rev, label text_pattern_ops"));
    assert!(after
        .0
        .contains("n custom.other_order, label text_pattern_ops"));
    assert_eq!(before.1[0]["classes"], after.1[0]["classes"]);
}

#[rstest::rstest]
fn type_rewrite_keeps_nondefault_identity_and_reselects_the_default_after_restore(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
) {
    let (before, after) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open(path);
            schema(&db);
            execute(&db, "ALTER TABLE numbered ADD COLUMN m integer");
            execute(
                &db,
                "CREATE UNIQUE INDEX selected ON numbered(n custom.rev, m pg_catalog.int4_ops)",
            );
            execute(&db, "INSERT INTO numbered VALUES (1,'a',3), (2,'b',4)");
            (db, ())
        },
        |db| {
            replace_class(db);
            execute(db, "ALTER TABLE numbered ALTER m TYPE bigint");
            execute(db, "INSERT INTO numbered VALUES (2,'c',5000000000)");
            let error = db
                .sql("ALTER TABLE numbered ALTER n TYPE bigint", &[])
                .unwrap_err();
            assert_eq!(error.sqlstate(), Some("42804"));
            assert!(error.to_string().contains("custom.other_order"), "{error}");
            execute(
                db,
                "CREATE VIEW shifts AS SELECT (m # 1) << 2 AS l, 1 # m AS r FROM numbered",
            );
        },
        |db, _| {
            let identity = execute(db, IDENTITY);
            assert_eq!(identity.len(), 1);
            let class = execute(db, "SELECT opc.oid FROM pg_opclass opc JOIN pg_am am ON opc.opcmethod=am.oid JOIN pg_attribute a ON opc.opcintype=a.atttypid WHERE a.attrelid='numbered'::regclass AND a.attname='m' AND am.amname='btree' AND opc.opcdefault");
            let (Value::Int(selected), Value::Int(default)) =
                (&identity[0]["selected_oid"], &class[0]["oid"])
            else {
                panic!("expected selected and default class OIDs");
            };
            assert_eq!(
                identity[0]["classes"],
                Value::Str(format!("{selected} {default}"))
            );
            let rows = execute(db, "SELECT n,m FROM numbered ORDER BY n,m");
            fails(db, "INSERT INTO numbered VALUES (1,'duplicate',3)", "23505");
            (
                definition(db),
                *selected,
                *default,
                rows,
                execute(db, "SELECT pg_get_viewdef(to_regclass('shifts')) AS def"),
            )
        },
    );
    assert!(before.0.contains("(n custom.rev, m)"));
    assert!(after.0.contains("(n custom.other_order, m)"));
    assert_eq!(before.1, after.1);
    assert_ne!(before.2, after.2);
    assert_eq!(before.3.len(), 2);
    assert_eq!(after.3[2]["m"], Value::Int(5_000_000_000));
    assert_eq!(
        after.4[0]["def"],
        Value::Str(
            " SELECT ((m # (1)::bigint) << 2) AS l,\n    ((1)::bigint # m) AS r\n   FROM numbered;"
                .into()
        )
    );
}

#[test]
fn integer_support_routines_dispatch_on_the_selected_signature() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    let row = &execute(&db, "SELECT pg_catalog.btint2cmp('-32768'::int2,32767::int2) AS s, btint4cmp('-2147483648'::int,2147483647) AS i,btint8cmp('9223372036854775807'::bigint,'-9223372036854775808'::bigint) AS b,btint4cmp(NULL, 2) AS n;")[0];
    assert_eq!(row["s"], Value::Int(-65535));
    assert_eq!(row["i"], Value::Int(-1));
    assert_eq!(row["b"], Value::Int(1));
    assert_eq!(row["n"], Value::Null);
    let row = &execute(&db, "SELECT btint24cmp(4::int2,4),btint28cmp(3::int2,9::bigint),btint42cmp(3,2::int2),btint48cmp(8,11::bigint),btint82cmp(5::bigint,3::int2),btint84cmp(4::bigint,4);")[0];
    for (name, expected) in [
        ("btint24cmp", 0),
        ("btint28cmp", -1),
        ("btint42cmp", 1),
        ("btint48cmp", -1),
        ("btint82cmp", 1),
        ("btint84cmp", 0),
    ] {
        assert_eq!(row[name], Value::Int(expected), "{name}");
    }
    execute(&db, "CREATE SCHEMA custom;");
    execute(&db, "CREATE FUNCTION custom.btint4cmp(a int,b int) RETURNS int LANGUAGE SQL AS $$ SELECT a+b $$;");
    execute(&db, "CREATE FUNCTION custom.btint4cmp(a bigint,b bigint) RETURNS int LANGUAGE SQL AS $$ SELECT (a-b)::integer $$;");
    execute(&db, "SET search_path TO custom, pg_catalog;");
    let row = &execute(&db, "SELECT btint4cmp(4, 6) AS local_cmp, pg_catalog.btint4cmp(4, 6) AS system_cmp, btint4cmp(4::bigint, 6::bigint) AS overloaded;")[0];
    assert_eq!(row["local_cmp"], Value::Int(10));
    assert_eq!(row["system_cmp"], Value::Int(-1));
    assert_eq!(row["overloaded"], Value::Int(-2));
    db.close().unwrap();
}

const MAGNITUDE: &str = "CREATE UNIQUE INDEX magnitude_key ON magnitudes (n magnitude_ops);";

fn magnitudes(db: &Engine) {
    for statement in [
        "CREATE TABLE magnitudes(n integer);",
        "CREATE FUNCTION compare_magnitude(a int,b int) RETURNS int LANGUAGE SQL STRICT IMMUTABLE AS $$ SELECT pg_catalog.btint4cmp(abs(a),abs(b)) $$;",
        "CREATE FUNCTION magnitude_equal(a int,b int) RETURNS boolean LANGUAGE SQL STRICT IMMUTABLE AS $$ SELECT abs(a) = abs(b) $$;",
        "CREATE OPERATOR === (LEFTARG=int, RIGHTARG=int, FUNCTION=magnitude_equal);",
        "CREATE FUNCTION magnitude_less(a int,b int) RETURNS boolean LANGUAGE SQL STRICT IMMUTABLE AS $$ SELECT abs(a) < abs(b) $$;",
        "CREATE OPERATOR <<< (LEFTARG=int, RIGHTARG=int, FUNCTION=magnitude_less);",
        "CREATE OPERATOR CLASS magnitude_ops FOR TYPE int USING btree AS OPERATOR 1 <<<, OPERATOR 3 ===, FUNCTION 1 compare_magnitude(int,int);"
    ] {
        execute(db,statement);
    }
}

#[test]
fn build_checks_comparator_equivalence_and_reports_the_original_spelling() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    magnitudes(&db);
    execute(&db, "INSERT INTO magnitudes VALUES (3),(-3);");
    let error = db.sql(MAGNITUDE, &[]).unwrap_err();
    assert_eq!(error.sqlstate(), Some("23505"), "{error:?}");
    assert!(format!("{error:?}").contains("(n)=(3)"), "{error:?}");
    execute(&db, "DELETE FROM magnitudes WHERE n=-3;");
    execute(&db, MAGNITUDE);
    db.close().unwrap();
}

#[test]
fn a_missing_comparator_fails_at_the_first_comparison() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    execute(&db, "CREATE TABLE magnitudes(n integer);");
    execute(
        &db,
        "CREATE OPERATOR CLASS no_support FOR TYPE integer USING btree AS OPERATOR 3 =;",
    );
    execute(&db, "INSERT INTO magnitudes VALUES (3),(-3);");
    let error = db
        .sql("CREATE INDEX missing ON magnitudes(n no_support);", &[])
        .unwrap_err();
    assert_eq!(error.sqlstate(), Some("XX000"), "{error:?}");
    assert!(
        error
            .to_string()
            .contains("missing support function 1 for attribute 1 of index \"missing\""),
        "{error:?}"
    );
    db.close().unwrap();
}

#[test]
fn clustering_keeps_heap_order_for_equal_keys_and_honors_comparator_and_nulls() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    magnitudes(&db);
    execute(
        &db,
        "INSERT INTO magnitudes VALUES (3),(NULL),(-1),(8),(-3),(NULL)",
    );
    execute(
        &db,
        "CREATE INDEX magnitude_key ON magnitudes (n magnitude_ops)",
    );
    execute(&db, "CLUSTER magnitudes USING magnitude_key;");
    let rows = execute(&db, "SELECT n FROM magnitudes ORDER BY ctid;");
    assert_eq!(
        rows.iter().map(|row| row["n"].clone()).collect::<Vec<_>>(),
        vec![
            Value::Int(-1),
            Value::Int(3),
            Value::Int(-3),
            Value::Int(8),
            Value::Null,
            Value::Null
        ]
    );
    db.close().unwrap();
}

#[rstest::rstest]
fn graph_keys_preserve_selected_families_and_uniqueness_across_restores(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
) {
    use Value::Int;

    let (initial, changed) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open(path);
            execute(
                &db,
                "CREATE TABLE graph_keys (item integer, g ag_catalog.graphid, n ag_catalog.agtype);
                INSERT INTO graph_keys VALUES (1,'11','2'),(2,'3','10'),(3,'9','-3');
                CREATE UNIQUE INDEX gid ON graph_keys(g ag_catalog.graphid_ops);
                CREATE UNIQUE INDEX numbers ON graph_keys(n)",
            );
            (db, ())
        },
        |db| {
            execute(
                db,
                "UPDATE graph_keys SET g='6',n='20' WHERE item=1;
                DELETE FROM graph_keys WHERE item=2;
                INSERT INTO graph_keys VALUES (4,'11','10');
                DROP INDEX gid;
                CREATE UNIQUE INDEX gids ON graph_keys(g)",
            );
        },
        |db, _| {
            fails(db, "INSERT INTO graph_keys VALUES (5,'9','1')", "23505");
            fails(db, "INSERT INTO graph_keys VALUES (6,'12','10.0')", "23505");
            let ordering = |order| {
                execute(db, &format!("SELECT item FROM graph_keys ORDER BY {order}"))
                    .into_iter()
                    .map(|row| row["item"].clone())
                    .collect::<Vec<_>>()
            };
            let indexes=execute(db,"SELECT indexrelid::regclass::text AS name,indclass::text AS classes FROM pg_index WHERE indrelid='graph_keys'::regclass ORDER BY 1");
            assert_eq!(indexes.len(), 2);
            (ordering("g"), ordering("n"), indexes)
        },
    );
    assert_eq!(initial.0, [Int(2), Int(3), Int(1)]);
    assert_eq!(initial.1, [Int(3), Int(1), Int(2)]);
    assert_eq!(changed.0, [Int(1), Int(3), Int(4)]);
    assert_eq!(changed.1, [Int(3), Int(4), Int(1)]);
    assert_eq!(initial.2[0]["classes"], changed.2[0]["classes"]);
    assert_eq!(initial.2[1], changed.2[1]);
    assert_ne!(initial.2[0]["classes"], initial.2[1]["classes"]);
}

#[rstest::rstest]
fn uniqueness_uses_the_same_equivalence_before_and_after_restore(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
) {
    let (before, after) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open(path);
            magnitudes(&db);
            execute(&db, "INSERT INTO magnitudes VALUES (3)");
            execute(&db, MAGNITUDE);
            (db, ())
        },
        |db| {
            fails(db, "INSERT INTO magnitudes VALUES (-3);", "23505");
            execute(db, "INSERT INTO magnitudes VALUES (NULL),(NULL),(-1),(8);");
            fails(db, "UPDATE magnitudes SET n=-8 WHERE n=3;", "23505");
            execute(
                db,
                "INSERT INTO magnitudes VALUES (1) ON CONFLICT(n magnitude_ops) DO NOTHING;",
            );
        },
        |db, _| {
            fails(db, "INSERT INTO magnitudes VALUES (-3);", "23505");
            execute(db, "SELECT n FROM magnitudes ORDER BY n NULLS LAST")
        },
    );
    assert_eq!(before.len(), 1);
    assert_eq!(
        after.iter().map(|row| row["n"].clone()).collect::<Vec<_>>(),
        vec![
            Value::Int(-1),
            Value::Int(3),
            Value::Int(8),
            Value::Null,
            Value::Null
        ]
    );
}

#[test]
fn explicit_arbiters_match_the_selected_family_and_input_in_the_current_namespace() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    magnitudes(&db);
    execute(&db, MAGNITUDE);
    execute(&db, "INSERT INTO magnitudes VALUES(5)");
    fails(
        &db,
        "INSERT INTO magnitudes VALUES (9) ON CONFLICT(n pg_catalog.int4_ops) DO NOTHING;",
        "42P10",
    );
    fails(
        &db,
        "INSERT INTO magnitudes VALUES (9) ON CONFLICT(n absent) DO NOTHING;",
        "42704",
    );
    fails(
        &db,
        "INSERT INTO magnitudes VALUES (9) ON CONFLICT(n text_ops) DO NOTHING;",
        "42P10",
    );
    execute(&db,"CREATE OPERATOR CLASS same_family FOR TYPE int USING btree FAMILY magnitude_ops AS OPERATOR 2 <=;");
    execute(
        &db,
        "INSERT INTO magnitudes VALUES (-5) ON CONFLICT(n same_family) DO NOTHING;",
    );
    execute(&db, "CREATE SCHEMA other;");
    execute(&db,"CREATE OPERATOR CLASS other.magnitude_ops FOR TYPE int USING btree AS FUNCTION 1 btint4cmp(int,int);");
    execute(&db, "SET search_path TO other, public;");
    fails(
        &db,
        "INSERT INTO magnitudes VALUES (10) ON CONFLICT(n magnitude_ops) DO NOTHING;",
        "42P10",
    );
    execute(
        &db,
        "INSERT INTO magnitudes VALUES (-5) ON CONFLICT(n public.magnitude_ops) DO NOTHING;",
    );
    assert_eq!(
        execute(&db, "SELECT n FROM magnitudes ORDER BY n;").len(),
        1
    );
    db.close().unwrap();
}

#[test]
fn conflict_rows_in_the_same_statement_use_comparator_equivalence() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    magnitudes(&db);
    execute(&db, MAGNITUDE);
    execute(
        &db,
        "INSERT INTO magnitudes VALUES (5),(-5),(7) ON CONFLICT(n magnitude_ops) DO NOTHING;",
    );
    fails(&db,"INSERT INTO magnitudes VALUES (1),(-1) ON CONFLICT(n magnitude_ops) DO UPDATE SET n=excluded.n;","21000");
    let rows = execute(&db, "SELECT n FROM magnitudes ORDER BY n;");
    assert_eq!(
        rows.iter().map(|row| row["n"].clone()).collect::<Vec<_>>(),
        vec![Value::Int(5), Value::Int(7)]
    );
    db.close().unwrap();
}

#[test]
fn speculative_insertion_requires_the_family_equality_operator() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    magnitudes(&db);
    execute(&db, "CREATE SCHEMA other;");
    execute(&db,"CREATE OPERATOR CLASS other.magnitude_ops FOR TYPE int USING btree AS FUNCTION 1 btint4cmp(int,int);");
    execute(
        &db,
        "CREATE UNIQUE INDEX missing_strategy ON magnitudes(n other.magnitude_ops);",
    );
    let error = db
        .sql(
            "INSERT INTO magnitudes VALUES (1) ON CONFLICT DO NOTHING;",
            &[],
        )
        .unwrap_err();
    assert_eq!(error.sqlstate(), Some("XX000"), "{error:?}");
    assert!(
        error
            .to_string()
            .contains("missing operator 3(23,23) in opfamily"),
        "{error:?}"
    );
    db.close().unwrap();
}

#[test]
fn memory_savepoint_retires_only_the_rolled_back_equivalent_key() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    magnitudes(&db);
    execute(&db, MAGNITUDE);
    execute(
        &db,
        "BEGIN; INSERT INTO magnitudes VALUES(3); SAVEPOINT s; INSERT INTO magnitudes VALUES(5)",
    );
    execute(
        &db,
        "ROLLBACK TO s; INSERT INTO magnitudes VALUES(-5); COMMIT",
    );
    fails(&db, "INSERT INTO magnitudes VALUES(-3)", "23505");
    fails(&db, "INSERT INTO magnitudes VALUES(5)", "23505");
    let rows = execute(&db, "SELECT n FROM magnitudes ORDER BY n");
    assert_eq!(
        rows.iter().map(|row| row["n"].clone()).collect::<Vec<_>>(),
        vec![Value::Int(-5), Value::Int(3)]
    );
    db.close().unwrap();
}

#[rstest::rstest]
fn equivalent_writers_follow_index_reservations_across_savepoint_and_commit(
    #[values(Provider::SQLiteNative, Provider::SQLiteKeyValue, Provider::Redb)] provider: Provider,
) {
    use crate::tests::waits::LockWait;
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open(&directory.path().join("claims"));
    magnitudes(&db);
    execute(&db, MAGNITUDE);
    let observer = db.new_session().unwrap();
    let other = db.new_session().unwrap();
    execute(&other, "SET lock_timeout='60s'");
    let waiter = db.new_session().unwrap();
    execute(&waiter, "SET lock_timeout='60s'");
    execute(
        &db,
        "BEGIN; INSERT INTO magnitudes VALUES(3); SAVEPOINT s; INSERT INTO magnitudes VALUES(5)",
    );
    execute(&other, "INSERT INTO magnitudes VALUES(-4)");
    let wait = LockWait::between(&observer, &waiter, &db);
    let worker = std::thread::spawn(move || {
        let result = waiter.sql("INSERT INTO magnitudes VALUES(-5)", &[]);
        (waiter, result)
    });
    let observed = wait.observed(&worker);
    execute(&db, "ROLLBACK TO s");
    let (waiter, result) = worker.join().unwrap();
    result.unwrap();
    assert!(
        observed,
        "a peer did not wait for the uncommitted equivalent of -5"
    );
    let wait = LockWait::between(&observer, &waiter, &db);
    let worker = std::thread::spawn(move || waiter.sql("INSERT INTO magnitudes VALUES(-3)", &[]));
    let observed = wait.observed(&worker);
    execute(&db, "COMMIT");
    let error = worker.join().unwrap().unwrap_err();
    assert_eq!(error.sqlstate(), Some("23505"), "{error:?}");
    assert!(observed, "rollback to a savepoint released an earlier key");
    let rows = execute(&db, "SELECT n FROM magnitudes ORDER BY n");
    assert_eq!(
        rows.iter().map(|row| row["n"].clone()).collect::<Vec<_>>(),
        vec![Value::Int(-5), Value::Int(-4), Value::Int(3)]
    );
    other.close().unwrap();
    observer.close().unwrap();
    db.close().unwrap();
}

#[test]
fn default_selection_uses_the_declared_key_type_before_a_binary_relabel() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    execute(&db, "CREATE TABLE classes (i int, o oid, v varchar)");
    execute(&db, "INSERT INTO classes (i) VALUES(-1),(1),(0)");
    execute(&db, "CREATE INDEX int_oid ON classes (i oid_ops)");
    execute(
        &db,
        "CREATE INDEX normal ON classes (i int4_ops, o oid_ops, v text_ops)",
    );
    for (name, fields) in [("int_oid", "i oid_ops"), ("normal", "i, o, v")] {
        let rows = execute(
            &db,
            &format!("SELECT pg_get_indexdef('{name}'::regclass) AS def"),
        );
        assert_eq!(
            rows[0]["def"],
            Value::Str(format!(
                "CREATE INDEX {name} ON public.classes USING btree ({fields})"
            ))
        );
    }
    execute(&db, "CLUSTER classes USING int_oid");
    let rows = execute(&db, "SELECT i FROM classes ORDER BY ctid");
    assert_eq!(
        rows.iter().map(|row| row["i"].clone()).collect::<Vec<_>>(),
        vec![Value::Int(0), Value::Int(1), Value::Int(-1)]
    );
    db.close().unwrap();
}

#[rstest::rstest]
fn retained_expression_inputs_survive_a_function_change(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("stored");
    let db = provider.open(&path);
    magnitudes(&db);
    execute(&db, "CREATE FUNCTION signed_key(a int) RETURNS int LANGUAGE plpgsql IMMUTABLE STRICT AS $$ BEGIN RETURN a+0; END $$");
    execute(&db, "INSERT INTO magnitudes VALUES (3)");
    execute(
        &db,
        "CREATE UNIQUE INDEX signed_idx ON magnitudes ((signed_key(n)) magnitude_ops)",
    );
    execute(&db, "INSERT INTO magnitudes VALUES (9)");
    execute(&db, "CREATE OR REPLACE FUNCTION signed_key(a int) RETURNS int LANGUAGE plpgsql IMMUTABLE STRICT AS $$ BEGIN RETURN CASE WHEN a > 0 THEN a+300 ELSE a END; END $$");
    let db = if matches!(provider, Provider::Memory) {
        db
    } else {
        db.close().unwrap();
        drop(db);
        provider.open(&path)
    };
    fails(&db, "INSERT INTO magnitudes VALUES (-3)", "23505");
    fails(&db, "INSERT INTO magnitudes VALUES (-9)", "23505");
    execute(&db, "INSERT INTO magnitudes VALUES (-303)");
    execute(&db, "UPDATE magnitudes SET n=10 WHERE n=9");
    fails(&db, "INSERT INTO magnitudes VALUES (-310)", "23505");
    execute(&db, "INSERT INTO magnitudes VALUES (-10)");
    execute(&db, "DELETE FROM magnitudes WHERE n=3");
    execute(&db, "INSERT INTO magnitudes VALUES (-3)");
    db.close().unwrap();
}

#[rstest::rstest]
fn comparison_index_changes_on_partial_membership_and_composite_null_keys(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
) {
    let (before, after) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open(path);
            magnitudes(&db);
            execute(&db, "CREATE TABLE tagged(v int, tag text, active boolean)");
            execute(
                &db,
                "INSERT INTO tagged VALUES(2, NULL, true), (-2, NULL, false), (8, 'kept', true)",
            );
            execute(&db, "CREATE UNIQUE INDEX active_keys ON tagged(v magnitude_ops, tag) NULLS NOT DISTINCT WHERE active");
            (db, ())
        },
        |db| {
            fails(db, "UPDATE tagged SET active = true WHERE v = -2", "23505");
            execute(db, "UPDATE tagged SET active = false WHERE v = 2");
            execute(db, "UPDATE tagged SET active = true WHERE v = -2");
            execute(db, "DELETE FROM tagged WHERE v = 2");
            execute(db, "INSERT INTO tagged VALUES(2, 'different', true)");
            fails(
                db,
                "INSERT INTO tagged VALUES(-2, 'different', true)",
                "23505",
            );
        },
        |db, _| {
            fails(db, "INSERT INTO tagged VALUES(-8, 'kept', true)", "23505");
            fails(db, "INSERT INTO tagged VALUES(2, NULL, true)", "23505");
            execute(db, "SELECT v, tag, active FROM tagged ORDER BY v, tag")
        },
    );
    assert_eq!(before.len(), 3);
    assert_eq!(after.len(), 3);
    assert_ne!(before, after);
}

#[rstest::rstest]
fn a_removed_key_stays_reserved_until_the_change_is_visible(
    #[values(Provider::SQLiteNative, Provider::SQLiteKeyValue, Provider::Redb)] provider: Provider,
    #[values("UPDATE magnitudes SET n=12", "DELETE FROM magnitudes")] change: &str,
) {
    use crate::tests::waits::LockWait;
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open(&directory.path().join("departures"));
    magnitudes(&db);
    execute(&db, "INSERT INTO magnitudes VALUES (3)");
    execute(&db, MAGNITUDE);
    let observer = db.new_session().unwrap();
    let mut waiter = db.new_session().unwrap();
    execute(&waiter, "SET lock_timeout='60s'");
    for commit in [false, true] {
        execute(&db, "BEGIN");
        execute(&db, change);
        let wait = LockWait::between(&observer, &waiter, &db);
        let worker = std::thread::spawn(move || {
            let result = waiter.sql("INSERT INTO magnitudes VALUES(-3)", &[]);
            (waiter, result)
        });
        let observed = wait.observed(&worker);
        execute(&db, if commit { "COMMIT" } else { "ROLLBACK" });
        let (returned, result) = worker.join().unwrap();
        waiter = returned;
        assert!(observed, "{change}: missing wait on the old key");
        if commit {
            result.unwrap();
        } else {
            let error = result.unwrap_err();
            assert_eq!(error.sqlstate(), Some("23505"), "{error:?}");
        }
    }
    waiter.close().unwrap();
    observer.close().unwrap();
    db.close().unwrap();
}

#[rstest::rstest]
fn cancellation_removes_only_the_waiting_comparison_claim(
    #[values(Provider::SQLiteNative, Provider::SQLiteKeyValue, Provider::Redb)] provider: Provider,
) {
    use crate::tests::waits::LockWait;
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open(&directory.path().join("interrupted"));
    magnitudes(&db);
    execute(&db, MAGNITUDE);
    let observer = db.new_session().unwrap();
    let waiter = db.new_session().unwrap();
    execute(&waiter, "SET lock_timeout='60s'");
    execute(&db, "BEGIN; INSERT INTO magnitudes VALUES (3)");
    let cancel = waiter.cancellation_token();
    let wait = LockWait::between(&observer, &waiter, &db);
    let worker = std::thread::spawn(move || {
        let result = waiter.sql("INSERT INTO magnitudes VALUES (-3)", &[]);
        (waiter, result)
    });
    let observed = wait.observed(&worker);
    cancel.cancel();
    let (waiter, result) = worker.join().unwrap();
    let error = result.unwrap_err();
    assert!(observed, "{error:?}");
    assert_eq!(error.sqlstate(), Some("57014"), "{error:?}");
    waiter.reset_cancellation();
    let wait = LockWait::between(&observer, &waiter, &db);
    let retry = std::thread::spawn(move || {
        execute(&waiter, "INSERT INTO magnitudes VALUES (-3)");
        waiter
    });
    let observed = wait.observed(&retry);
    execute(&db, "ROLLBACK");
    let waiter = retry.join().unwrap();
    assert!(observed, "cancellation released another transaction's key");
    fails(&observer, "INSERT INTO magnitudes VALUES (3)", "23505");
    waiter.close().unwrap();
    observer.close().unwrap();
    db.close().unwrap();
}
