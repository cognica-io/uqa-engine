//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Physical hash codes, collisions and operator class identity across restore.

use super::{
    compare_live_and_restored, execute, DatabaseStartup, Engine, Provider, ResultRow, Value,
};

fn schema(db: &Engine) {
    execute(db, "CREATE TABLE buckets(id integer, k text, v integer)");
    execute(
        db,
        "INSERT INTO buckets VALUES (1,'x',5), (2,'x',6), (3,'y',7), (4,NULL,NULL)",
    );
}

// A single heap page makes a sequential read cheaper than a hash probe.
// Keep filler rows outside every predicate, including the collision pair.
fn populate_hash_probes(db: &Engine) {
    execute(db, "INSERT INTO buckets SELECT -i, repeat('q', 1500) || i, NULL FROM generate_series(1,96) AS g(i)");
    execute(db, "ANALYZE buckets");
}

fn install(db: &Engine) {
    execute(
        db,
        "CREATE INDEX h_key ON buckets USING hash(k) WITH (fillfactor=73)",
    );
    execute(
        db,
        "CREATE INDEX h_expr ON buckets USING hash(lower(k)) WHERE id > 1",
    );
    execute(db, "CREATE FUNCTION collision(integer) RETURNS integer LANGUAGE SQL IMMUTABLE STRICT AS $$ SELECT 7 $$");
    execute(db, "CREATE OPERATOR CLASS collision_ops FOR TYPE integer USING hash AS OPERATOR 1 =, FUNCTION 1 collision(integer)");
    execute(
        db,
        "CREATE INDEX h_custom ON buckets USING hash(v collision_ops)",
    );
}

fn stats(db: &Engine, index: &str) -> i64 {
    execute(db, "SELECT pg_stat_force_next_flush()");
    let rows = execute(
        db,
        &format!("SELECT idx_scan FROM pg_stat_all_indexes WHERE indexrelid='{index}'::regclass"),
    );
    let Value::Int(n) = rows[0]["idx_scan"] else {
        panic!("missing scan count {rows:?}")
    };
    n
}

fn probe(db: &Engine, index: &str, predicate: &str) -> Vec<i64> {
    let before = stats(db, index);
    let rows = execute(
        db,
        &format!("SELECT id FROM buckets WHERE {predicate} ORDER BY id"),
    );
    assert!(
        stats(db, index) > before,
        "{index} did not serve {predicate}"
    );
    rows.iter()
        .map(|row| match row["id"] {
            Value::Int(n) => n,
            _ => panic!("{row:?}"),
        })
        .collect()
}

fn catalog(db: &Engine) -> Vec<ResultRow> {
    execute(db, "SELECT c.relname, c.reloptions::text AS opts, am.amname, opc.opcname, a.atttypid::regtype::text AS key_type, pg_get_indexdef(c.oid) AS def
        FROM pg_class c JOIN pg_index i ON i.indexrelid=c.oid
        JOIN pg_am am ON am.oid=c.relam JOIN pg_opclass opc ON opc.oid=i.indclass[0]
        JOIN pg_attribute a ON a.attrelid=c.oid AND a.attnum=1 WHERE i.indrelid='buckets'::regclass ORDER BY c.relname")
}

#[test]
fn scalar_and_index_hashes_share_postgresql_type_support() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    let rows = execute(
        &db,
        "SELECT pg_catalog.hashtext('x') AS t, hashbpchar('x  '::bpchar) AS padded,
        hashint2(-1::smallint) AS s,hashint4(-1) AS i,hashint8(4294967295) AS b,
        hashtextextended('x',123) AS ext, hashbpcharextended('x  '::bpchar,123) AS padded_ext,
        hashbytea('test'::bytea) AS bytes, hashtext(NULL::text) AS absent",
    );
    assert_eq!(rows[0]["t"], Value::Int(1_074_944_137));
    assert_eq!(rows[0]["t"], rows[0]["padded"]);
    for field in ["s", "i", "b"] {
        assert_eq!(rows[0][field], Value::Int(385_747_274));
    }
    assert_eq!(rows[0]["ext"], Value::Int(-1_425_097_903_161_291_658));
    assert_eq!(rows[0]["ext"], rows[0]["padded_ext"]);
    assert_eq!(rows[0]["bytes"], Value::Int(1_771_415_073));
    assert_eq!(rows[0]["absent"], Value::Null);

    // PostgreSQL 18.4 assigns the same signed 32-bit code to both strings.
    schema(&db);
    execute(
        &db,
        "INSERT INTO buckets VALUES (11,'133665',10),(12,'27472',11)",
    );
    execute(&db, "CREATE INDEX h_native ON buckets USING hash(k)");
    populate_hash_probes(&db);
    execute(&db,"CREATE FUNCTION public.hashtext(text) RETURNS integer LANGUAGE SQL IMMUTABLE AS $$SELECT 42$$");
    execute(&db, "SET search_path=public,pg_catalog");
    let rows = execute(
        &db,
        "SELECT hashtext(k) AS shadowed, pg_catalog.hashtext(k) AS code FROM buckets WHERE id>10",
    );
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert_eq!(row["shadowed"], Value::Int(42));
        assert_eq!(row["code"], Value::Int(-780_159_761));
    }
    assert_eq!(probe(&db, "h_native", "k='133665'"), [11]);
    assert_eq!(probe(&db, "h_native", "k='27472'"), [12]);
    db.close().unwrap();
}

#[test]
fn hash_index_requires_the_family_support_procedure() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    schema(&db);
    execute(
        &db,
        "CREATE OPERATOR CLASS no_procedure_ops FOR TYPE integer USING hash AS OPERATOR 1 =",
    );
    let error = db
        .sql(
            "CREATE INDEX h_missing ON buckets USING hash(v no_procedure_ops)",
            &[],
        )
        .unwrap_err();
    assert_eq!(error.sqlstate(), Some("XX000"), "{error}");
    assert_eq!(
        error.to_string(),
        r#"missing support function 1 for attribute 1 of index "h_missing""#
    );
    assert!(catalog(&db).is_empty());
    db.close().unwrap();
}

#[test]
fn hash_index_declarations_check_access_method_capabilities() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    schema(&db);
    for (spec, message) in [
        ("INDEX h ON buckets USING hash(k,id)", "multicolumn indexes"),
        ("UNIQUE INDEX h ON buckets USING hash(k)", "unique indexes"),
        (
            "INDEX h ON buckets USING hash(k) INCLUDE(v)",
            "included columns",
        ),
        ("INDEX h ON buckets USING hash(k DESC)", "ASC/DESC options"),
        ("INDEX h ON buckets USING hash(k ASC)", "ASC/DESC options"),
        (
            "INDEX h ON buckets USING hash(k NULLS LAST)",
            "NULLS FIRST/LAST options",
        ),
        (
            "INDEX h ON buckets USING hash(k NULLS FIRST)",
            "NULLS FIRST/LAST options",
        ),
    ] {
        let error = db.sql(&format!("CREATE {spec}"), &[]).unwrap_err();
        assert_eq!(error.sqlstate(), Some("0A000"), "{spec} {error}");
        assert_eq!(
            error.to_string(),
            format!(r#"access method "hash" does not support {message}"#),
            "{spec}"
        );
    }
    let error = db
        .sql(
            "CREATE INDEX h ON buckets USING hash(k) WITH (fillfactor=5)",
            &[],
        )
        .unwrap_err();
    assert_eq!(error.sqlstate(), Some("22023"), "{error}");
    assert!(catalog(&db).is_empty());
    install(&db);
    let rows = catalog(&db);
    assert_eq!(rows.len(), 3, "{rows:?}");
    for row in &rows {
        assert_eq!(row["amname"], Value::Str("hash".into()));
        assert_eq!(row["key_type"], Value::Str("integer".into()));
    }
    assert_eq!(rows[0]["opcname"], Value::Str("collision_ops".into()));
    assert_eq!(rows[2]["opcname"], Value::Str("text_ops".into()));
    assert_eq!(rows[0]["opts"], Value::Null);
    assert_eq!(rows[2]["opts"], Value::Str("{fillfactor=73}".into()));
    assert_eq!(
        rows[2]["def"],
        Value::Str(
            "CREATE INDEX h_key ON public.buckets USING hash (k) WITH (fillfactor='73')".into()
        )
    );
    db.close().unwrap();
}

#[test]
fn index_options_keep_input_order_and_postgresql_quoting() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    schema(&db);
    execute(
        &db,
        "CREATE INDEX b_key ON buckets(k) WITH (fillfactor=82, deduplicate_items=false)",
    );
    execute(
        &db,
        "CREATE INDEX b_other ON buckets(id) WITH (deduplicate_items=off)",
    );
    let rows = catalog(&db);
    assert_eq!(
        rows[0]["opts"],
        Value::Str("{fillfactor=82,deduplicate_items=false}".into())
    );
    assert_eq!(rows[0]["def"],Value::Str("CREATE INDEX b_key ON public.buckets USING btree (k) WITH (fillfactor='82', deduplicate_items='false')".into()));
    assert_eq!(
        rows[1]["def"],
        Value::Str(
            "CREATE INDEX b_other ON public.buckets USING btree (id) WITH (deduplicate_items=off)"
                .into()
        )
    );
    let relation = execute(
        &db,
        "SELECT indexdef FROM pg_indexes WHERE tablename='buckets' ORDER BY indexname",
    );
    assert_eq!(relation.len(), rows.len());
    for (lookup, view) in rows.iter().zip(&relation) {
        assert_eq!(lookup["def"], view["indexdef"]);
    }
    db.close().unwrap();
}

#[rstest::rstest]
fn hash_index_matches_logical_values_across_rebuilds_and_collisions(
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
            install(&db);
            populate_hash_probes(&db);
            (db, ())
        },
        |db| {
            execute(db, "BEGIN");
            execute(db, "UPDATE buckets SET k='z' WHERE id=1");
            assert_eq!(execute(db, "SELECT id FROM buckets WHERE k='x'").len(), 1);
            execute(db, "ROLLBACK");
            assert_eq!(probe(db, "h_key", "k='x'"), [1, 2]);
            execute(db, "DELETE FROM buckets WHERE id=1");
            execute(db, "UPDATE buckets SET k='y',v=7 WHERE id=2");
            execute(db, "INSERT INTO buckets VALUES (5,'x',19)");
            execute(db, "DROP INDEX h_expr");
            execute(db, "CREATE INDEX h_new ON buckets USING hash(id)");
            execute(db, "ANALYZE buckets");
            execute(
                db,
                "ALTER OPERATOR CLASS collision_ops USING hash RENAME TO other_ops",
            );
        },
        |db, _| {
            (
                probe(db, "h_key", "k='x'"),
                probe(db, "h_custom", "v=7"),
                probe(db, "h_custom", "v=9"),
                execute(db, "SELECT id FROM buckets WHERE k IS NULL ORDER BY id"),
                catalog(db),
            )
        },
    );
    assert_eq!(before.0, [1, 2]);
    assert_eq!(after.0, [5]);
    assert_eq!(before.1, [3]);
    assert_eq!(after.1, [2, 3]);
    assert!(before.2.is_empty() && after.2.is_empty());
    assert_eq!(before.3, after.3);
    assert_eq!(before.3[0]["id"], Value::Int(4));
    assert_eq!(before.4[0]["opcname"], Value::Str("collision_ops".into()));
    assert_eq!(after.4[0]["opcname"], Value::Str("other_ops".into()));
    assert_eq!(after.4[2]["relname"], Value::Str("h_new".into()));
    let expected = Value::Str("{fillfactor=73}".into());
    assert_eq!(before.4[2]["opts"], expected);
    assert_eq!(after.4[1]["opts"], expected);
}

#[rstest::rstest]
fn declared_hash_operators_match_logical_equality_across_restores(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
) {
    let (initial, changed) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open(path);
            execute(
                &db,
                r#"CREATE TABLE buckets(id integer, g ag_catalog.graphid, v ag_catalog.agtype);
                INSERT INTO buckets VALUES (1,'7','1'), (2,'9','[1]'), (3,'8','{"n":2.0}'), (4,'7','1.0');
                CREATE INDEX ids ON buckets USING hash(g);
                CREATE INDEX values_hash ON buckets USING hash(v)"#,
            );
            (db, ())
        },
        |db| {
            execute(
                db,
                r#"UPDATE buckets SET v='[1.0]', g='7' WHERE id=3;
                DELETE FROM buckets WHERE id=1;
                INSERT INTO buckets VALUES (5,'11','{"n":2}')"#,
            );
        },
        |db, _| {
            execute(db, "SET search_path=public,ag_catalog,pg_catalog");
            (
                probe(db, "ids", "'7'::graphid=g"),
                probe(db, "values_hash", "v='1.0'::agtype"),
                probe(db, "values_hash", "'[1.0]'::agtype=v"),
                probe(db, "values_hash", r#"v='{"n":2}'::agtype"#),
            )
        },
    );
    assert_eq!(initial, (vec![1, 4], vec![1, 4], vec![2], vec![3]));
    assert_eq!(changed, (vec![3, 4], vec![4], vec![2, 3], vec![5]));
}
