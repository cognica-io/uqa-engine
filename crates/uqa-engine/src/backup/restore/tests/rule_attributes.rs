//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_full_and_incremental_restores;
use crate::tests::providers::Provider;

use uqa_core::Value;
use uqa_sql::schema::columns::SystemAttribute;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn rule_source_attributes_follow_incremental_changes(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE events(id int);
                 CREATE TABLE inventory(id int);
                 CREATE TABLE entries(value text);
                 CREATE RULE retained AS ON UPDATE TO events DO ALSO
                    INSERT INTO entries SELECT tableoid::text FROM inventory;
                 CREATE RULE removed AS ON UPDATE TO events DO ALSO
                    INSERT INTO entries SELECT xmin::text FROM inventory;
                 CREATE RULE revised AS ON UPDATE TO events DO ALSO
                    INSERT INTO entries SELECT i.id::text FROM inventory i;",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "ALTER TABLE inventory RENAME COLUMN id TO item;
                 DROP RULE removed ON events;
                 CREATE OR REPLACE RULE revised AS ON UPDATE TO events DO ALSO
                    INSERT INTO entries SELECT i.ctid::text FROM inventory i;
                 CREATE RULE added AS ON UPDATE TO events DO ALSO
                    INSERT INTO entries SELECT i.item::text FROM inventory i;",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "SELECT r.rulename::text AS rule_name, d.refobjsubid::integer AS attribute
                 FROM pg_depend d
                 JOIN pg_rewrite r ON d.classid='pg_rewrite'::regclass AND d.objid=r.oid
                 WHERE d.refclassid='pg_class'::regclass AND d.refobjid='inventory'::regclass
                 ORDER BY 1",
                &[],
            )
            .unwrap()
            .rows
        },
    );
    let fixed = |attribute: SystemAttribute| Value::Int(i64::from(attribute as i16));
    assert_eq!(initial.len(), 3);
    assert_eq!(changed.len(), 3);
    assert_eq!(
        initial[0]["attribute"],
        fixed(SystemAttribute::InsertingTransaction)
    );
    assert_eq!(initial[1], changed[1]);
    assert_eq!(initial[1]["attribute"], fixed(SystemAttribute::TableOID));
    assert_eq!(initial[2]["attribute"], Value::Int(1));
    assert_eq!(changed[0]["attribute"], initial[2]["attribute"]);
    assert_eq!(
        changed[2]["attribute"],
        fixed(SystemAttribute::TupleLocation)
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn event_row_inputs_survive_incremental_catalog_changes(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE source_rows(id int PRIMARY KEY, payload int);
                 INSERT INTO source_rows VALUES (1,10),(2,NULL),(3,30);
                 CREATE TABLE log_entries(kind text, entity int);
                 CREATE FUNCTION log_change() RETURNS trigger LANGUAGE plpgsql AS $$
                    BEGIN INSERT INTO log_entries VALUES (TG_NAME,NEW.id); RETURN NEW; END $$;
                 CREATE TRIGGER retained AFTER UPDATE ON source_rows FOR EACH ROW
                    WHEN (OLD.ctid <> NEW.ctid AND OLD.tableoid = NEW.tableoid) EXECUTE FUNCTION log_change();
                 CREATE TRIGGER removed AFTER UPDATE ON source_rows FOR EACH ROW
                    WHEN (OLD IS DISTINCT FROM NEW) EXECUTE FUNCTION log_change();
                 CREATE RULE revised AS ON UPDATE TO source_rows WHERE OLD.xmin = NEW.xmin
                    DO ALSO INSERT INTO log_entries VALUES ('original', NEW.id);
                 CREATE RULE discarded AS ON UPDATE TO source_rows WHERE OLD.tableoid IS NOT NULL
                    DO ALSO INSERT INTO log_entries VALUES ('discarded', OLD.id)",
                &[],
            ).unwrap();
        },
        |db| {
            db.sql(
                "DROP TRIGGER removed ON source_rows;
                 DROP RULE discarded ON source_rows;
                 CREATE TRIGGER added BEFORE UPDATE ON source_rows FOR EACH ROW
                    WHEN (OLD.ctid IS NOT NULL AND NEW.payload IS NOT NULL) EXECUTE FUNCTION log_change();
                 CREATE OR REPLACE RULE revised AS ON UPDATE TO source_rows WHERE OLD.ctid = NEW.ctid
                    DO ALSO INSERT INTO log_entries VALUES ('replacement', NEW.id);
                 CREATE RULE added AS ON UPDATE TO source_rows WHERE OLD.xmin IS NOT NULL
                    DO ALSO INSERT INTO log_entries VALUES ('added_rule', NEW.id);
                 DELETE FROM source_rows WHERE id=3;
                 INSERT INTO source_rows VALUES (4,40)",
                &[],
            ).unwrap();
        },
        |db| {
            db.sql("BEGIN; UPDATE source_rows SET payload=20 WHERE id=1", &[])
                .unwrap();
            let rows = db
                .sql(
                    "SELECT kind FROM log_entries WHERE entity=1 ORDER BY kind",
                    &[],
                )
                .unwrap()
                .rows;
            db.sql("ROLLBACK", &[]).unwrap();
            rows.into_iter()
                .map(|row| row.get("kind").unwrap().clone())
                .collect::<Vec<_>>()
        },
    );
    assert_eq!(
        initial,
        ["discarded", "original", "removed", "retained"].map(|s| Value::Str(s.into()))
    );
    assert_eq!(
        changed,
        ["added", "added_rule", "replacement", "retained"].map(|s| Value::Str(s.into()))
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_triggers_hold_relations_only_while_executing(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE TABLE protected_rows(n int);
                    CREATE FUNCTION change_definition() RETURNS trigger LANGUAGE plpgsql AS $$
                        BEGIN ALTER TABLE protected_rows ADD COLUMN new_value int; RETURN NEW; END $$;
                    CREATE TRIGGER protect_insert BEFORE INSERT ON protected_rows FOR EACH ROW EXECUTE FUNCTION change_definition();
                    CREATE TRIGGER protect_update AFTER UPDATE ON protected_rows FOR EACH STATEMENT EXECUTE FUNCTION change_definition();",
                   &[]).unwrap();
        },
        |db| {
            db.sql("DROP TRIGGER protect_insert ON protected_rows;
                    INSERT INTO protected_rows VALUES(1);
                    ALTER TABLE protected_rows ADD COLUMN extra int;
                    CREATE TRIGGER protect_delete BEFORE DELETE ON protected_rows FOR EACH ROW EXECUTE FUNCTION change_definition();",
                   &[]).unwrap();
        },
        |db| {
            [
                "INSERT INTO protected_rows(n) VALUES(2)",
                "UPDATE protected_rows SET n=0",
                "DELETE FROM protected_rows",
            ]
            .map(|statement| {
                db.sql("BEGIN", &[]).unwrap();
                let result = db
                    .sql(statement, &[])
                    .err()
                    .map(|error| error.sqlstate().unwrap().to_string());
                db.sql("ROLLBACK", &[]).unwrap();
                db.sql(
                    "BEGIN; ALTER TABLE protected_rows ADD COLUMN new_value int; ROLLBACK",
                    &[],
                )
                .unwrap();
                result
            })
        },
    );
    let in_use = Some("55006".to_owned());
    assert_eq!(before, [in_use.clone(), in_use.clone(), None]);
    assert_eq!(after, [None, in_use.clone(), in_use]);
}
