//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::super::providers::compare_full_and_incremental_restores;
use crate::tests::providers::Provider;
use uqa_core::Value;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn index_adoption_keeps_the_existing_storage_and_foreign_key(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE TABLE inventory(id integer, code integer, note text);
                    INSERT INTO inventory VALUES (1,10,'a'),(2,20,'b');
                    CREATE UNIQUE INDEX original ON inventory(id) INCLUDE (note);
                    CREATE INDEX unchanged ON inventory(code);
                    CREATE UNIQUE INDEX removed ON inventory(note);
                    CREATE TABLE referenced(id integer REFERENCES inventory(id));
                    INSERT INTO referenced VALUES (2);
                    CREATE TABLE saved AS SELECT oid,relfilenode FROM pg_class WHERE oid='original'::regclass;", &[]).unwrap();
        },
        |db| {
            db.sql("ALTER TABLE inventory ADD CONSTRAINT inventory_key PRIMARY KEY USING INDEX original;
                    DROP INDEX removed;
                    CREATE UNIQUE INDEX by_code ON inventory(code);
                    ALTER TABLE inventory ADD UNIQUE USING INDEX by_code;
                    UPDATE inventory SET note='new' WHERE id=1;
                    INSERT INTO inventory VALUES (3,30,'c');", &[]).unwrap();
        },
        |db| {
            let keys = db
                .sql(
                    "SELECT r.relname::text AS name, r.oid=s.oid AS same_id,
                     r.relfilenode=s.relfilenode AS same_file, i.indisprimary AS pk,
                     c.conname::text AS owner, i.indnatts::int AS width, i.indnkeyatts::int AS keys
                 FROM pg_class r JOIN pg_index i ON r.oid=i.indexrelid
                 LEFT JOIN pg_constraint c ON c.conindid=r.oid AND c.conrelid=i.indrelid
                 CROSS JOIN saved s WHERE i.indrelid='inventory'::regclass ORDER BY 1",
                    &[],
                )
                .unwrap();
            let data = db
                .sql("SELECT id,code,note FROM inventory ORDER BY id", &[])
                .unwrap();
            let duplicate = db
                .sql("INSERT INTO inventory VALUES (2,40,'d')", &[])
                .unwrap_err();
            assert_eq!(duplicate.sqlstate(), Some("23505"));
            let referenced = db.sql("DELETE FROM inventory WHERE id=2", &[]).unwrap_err();
            assert_eq!(referenced.sqlstate(), Some("23503"));
            (keys.rows, data.rows, duplicate.to_string())
        },
    );
    assert_eq!(before.0.len(), 3);
    assert_eq!(after.0.len(), 3);
    assert_eq!(before.1.len(), 2);
    assert_eq!(after.1.len(), 3);
    for (observed, name) in [(&before, "original"), (&after, "inventory_key")] {
        let row = observed
            .0
            .iter()
            .find(|row| row["name"] == Value::Str(name.into()))
            .unwrap();
        assert_eq!(row["same_id"], Value::Bool(true));
        assert_eq!(row["same_file"], Value::Bool(true));
        assert_eq!(row["width"], Value::Int(2));
        assert_eq!(row["keys"], Value::Int(1));
        assert!(observed.2.contains(name));
    }
    assert_eq!(after.0[0]["owner"], Value::Str("by_code".into()));
    assert_eq!(after.0[1]["owner"], Value::Str("inventory_key".into()));
    assert_eq!(after.0[1]["pk"], Value::Bool(true));
    assert_eq!(after.0[2]["name"], Value::Str("unchanged".into()));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_references_require_each_key_column_once(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE TABLE parent(a integer,b integer);
                    CREATE UNIQUE INDEX repeated ON parent(a,a);
                    CREATE UNIQUE INDEX reversed ON parent(b,a);
                    CREATE TABLE child(x integer, y integer, CONSTRAINT link FOREIGN KEY(x,y) REFERENCES parent(a,b));
                    INSERT INTO parent VALUES(1,2);
                    INSERT INTO child VALUES(1,2)",&[]).unwrap();
        },
        |db| {
            db.sql(
                "ALTER TABLE parent ADD CONSTRAINT adopted UNIQUE USING INDEX reversed;
                    DROP INDEX repeated;
                    CREATE UNIQUE INDEX repeated_second ON parent(b,b);
                    INSERT INTO parent VALUES(3,4);
                    INSERT INTO child VALUES(3,4)",
                &[],
            )
            .unwrap();
        },
        |db| {
            let selected=db.sql("SELECT conindid::regclass::text AS idx FROM pg_constraint WHERE conname='link'", &[]).unwrap();
            let rows = db.sql("SELECT x,y FROM child ORDER BY x", &[]).unwrap();
            let error = db.sql("INSERT INTO child VALUES(2,1)", &[]).unwrap_err();
            assert_eq!(error.sqlstate(), Some("23503"));
            (selected.rows, rows.rows)
        },
    );
    assert_eq!(before.0[0]["idx"], Value::Str("reversed".into()));
    assert_eq!(after.0[0]["idx"], Value::Str("adopted".into()));
    assert_eq!(before.1.len(), 1);
    assert_eq!(after.1.len(), 2);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn constraint_membership_follows_key_replacement_and_rename(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE pairs(a int, b int, c int, d int,
                    CONSTRAINT first_key UNIQUE(a), CONSTRAINT second_key UNIQUE(b),
                    CONSTRAINT retained UNIQUE(c), CONSTRAINT removed UNIQUE(d));
                 INSERT INTO pairs VALUES (1,2,3,4)",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "BEGIN;
                 ALTER INDEX first_key RENAME TO first_new;
                 SAVEPOINT s;
                 ALTER INDEX second_key RENAME TO discarded;
                 ROLLBACK TO s;
                 ALTER TABLE pairs RENAME CONSTRAINT second_key TO second_new;
                 COMMIT;
                 ALTER TABLE pairs DROP CONSTRAINT removed, ADD CONSTRAINT added UNIQUE(a,d)",
                &[],
            )
            .unwrap();
        },
        |db| {
            let keys = db.sql(
                "SELECT c.conname::text AS name, c.oid, c.conindid, i.relname::text AS index_name
                 FROM pg_constraint AS c JOIN pg_class AS i ON i.oid=c.conindid
                 WHERE c.conrelid='pairs'::regclass ORDER BY c.conname",
                &[],
            ).unwrap().rows;
            for row in &keys {
                assert_eq!(row["name"], row["index_name"]);
            }
            let conflict = db
                .sql("INSERT INTO pairs VALUES (5,2,6,7)", &[])
                .unwrap_err();
            assert_eq!(conflict.sqlstate(), Some("23505"));
            keys
        },
    );
    for (rows, names) in [
        (&before, ["first_key", "removed", "retained", "second_key"]),
        (&after, ["added", "first_new", "retained", "second_new"]),
    ] {
        assert_eq!(rows.len(), names.len());
        for (row, name) in rows.iter().zip(names) {
            assert_eq!(row["name"], Value::Str(name.into()));
        }
    }
    for (old, new) in [(0, 1), (2, 2), (3, 3)] {
        for id in ["oid", "conindid"] {
            assert_eq!(before[old][id], after[new][id]);
        }
    }
}
