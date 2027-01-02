//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Unwritten transactions retain their observed definitions. After undo of
//! actual changes the next statement reuses the restored catalog until a
//! different committed view requires a refresh.

use std::sync::Arc;

use super::mutation_failures::persistent_engine;
use crate::Value;

fn value(engine: &super::Engine, table: &str) -> Value {
    engine
        .sql(&format!("SELECT v FROM {table} WHERE id = 1"), &[])
        .unwrap()
        .rows[0]["v"]
        .clone()
}

#[test]
fn the_statement_after_a_rollback_keeps_the_tables_the_rollback_reloaded() {
    for provider in 0..3 {
        let directory = tempfile::tempdir().unwrap();
        let engine = persistent_engine(provider, &directory.path().join("rollback-reload.db"));
        engine
            .sql(
                "CREATE TABLE items (id INTEGER PRIMARY KEY, v INTEGER); INSERT INTO items VALUES (1, 1)",
                &[],
            )
            .unwrap();
        for rollback in [
            "BEGIN; UPDATE items SET v = 2 WHERE id = 1; ROLLBACK",
            "INSERT INTO items VALUES (2, 2), (1, 9)",
            "BEGIN; SAVEPOINT attempt; UPDATE items SET v = 3 WHERE id = 1; ROLLBACK TO attempt",
        ] {
            let _ = engine.sql(rollback, &[]);
            let reloaded = engine.try_table("items").unwrap().unwrap();
            assert_eq!(
                value(&engine, "items"),
                Value::Int(1),
                "{provider}: {rollback}"
            );
            let after = engine.try_table("items").unwrap().unwrap();
            assert!(
                Arc::ptr_eq(&reloaded, &after),
                "{provider}: the statement after `{rollback}` reloaded the catalog again"
            );
        }
        engine.sql("COMMIT", &[]).unwrap();
    }
}

#[test]
fn commits_of_another_session_after_a_rollback_reach_the_next_statement() {
    for provider in 0..3 {
        let directory = tempfile::tempdir().unwrap();
        let engine = persistent_engine(provider, &directory.path().join("rollback-commits.db"));
        engine
            .sql(
                "CREATE TABLE items (id INTEGER PRIMARY KEY, v INTEGER); INSERT INTO items VALUES (1, 1)",
                &[],
            )
            .unwrap();
        let other = engine.new_session().unwrap();
        engine
            .sql("BEGIN; UPDATE items SET v = 2 WHERE id = 1; ROLLBACK", &[])
            .unwrap();
        other
            .sql(
                "UPDATE items SET v = 5 WHERE id = 1; CREATE TABLE added (id INTEGER PRIMARY KEY, v INTEGER); INSERT INTO added VALUES (1, 50)",
                &[],
            )
            .unwrap();
        assert_eq!(value(&engine, "items"), Value::Int(5), "{provider}");
        assert_eq!(value(&engine, "added"), Value::Int(50), "{provider}");
        // A savepoint rollback leaves a READ COMMITTED transaction open; its next statement sees the other session's later commit.
        engine
            .sql(
                "BEGIN; SAVEPOINT attempt; UPDATE items SET v = 6 WHERE id = 1; ROLLBACK TO attempt",
                &[],
            )
            .unwrap();
        other
            .sql("UPDATE items SET v = 7 WHERE id = 1; DROP TABLE added", &[])
            .unwrap();
        assert_eq!(value(&engine, "items"), Value::Int(7), "{provider}");
        assert_eq!(
            engine
                .sql("SELECT v FROM added", &[])
                .unwrap_err()
                .sqlstate(),
            Some("42P01"),
            "{provider}"
        );
        engine.sql("ROLLBACK", &[]).unwrap();
        // Undo rewinds to before both locks and the peer's DDL. The next command must discover the table committed between the two header writes.
        engine
            .sql(
                "BEGIN; SAVEPOINT before_locks; SELECT id FROM items WHERE id = 1 FOR SHARE",
                &[],
            )
            .unwrap();
        other
            .sql("CREATE TABLE between_locks (id INTEGER PRIMARY KEY, v INTEGER); INSERT INTO between_locks VALUES (1, 17)", &[])
            .unwrap();
        engine
            .sql(
                "SELECT id FROM items WHERE id = 1 FOR UPDATE; ROLLBACK TO before_locks",
                &[],
            )
            .unwrap();
        assert_eq!(
            value(&engine, "between_locks"),
            Value::Int(17),
            "{provider}"
        );
        engine.sql("ROLLBACK", &[]).unwrap();
        // A rolled-back definition is gone, and a restored one is back.
        engine
            .sql(
                "BEGIN; CREATE TABLE fleeting (id INTEGER PRIMARY KEY); ALTER TABLE items RENAME COLUMN v TO w; ROLLBACK",
                &[],
            )
            .unwrap();
        assert_eq!(value(&engine, "items"), Value::Int(7), "{provider}");
        assert_eq!(
            engine
                .sql("SELECT * FROM fleeting", &[])
                .unwrap_err()
                .sqlstate(),
            Some("42P01"),
            "{provider}"
        );
    }
}

#[test]
fn reads_and_own_data_commits_keep_the_table_states_on_every_provider() {
    for provider in 0..3 {
        let directory = tempfile::tempdir().unwrap();
        let engine = persistent_engine(provider, &directory.path().join("statement-reload.db"));
        engine
            .sql(
                "CREATE TABLE items (id INTEGER PRIMARY KEY, v INTEGER); INSERT INTO items VALUES (1, 1); CREATE TABLE others (id INTEGER PRIMARY KEY, v INTEGER); INSERT INTO others VALUES (1, 10)",
                &[],
            )
            .unwrap();
        assert_eq!(value(&engine, "items"), Value::Int(1));
        let state = engine.try_table("others").unwrap().unwrap();
        for statement in [
            "SELECT v FROM items WHERE id = 1",
            "UPDATE items SET v = 2 WHERE id = 1",
            "SELECT v FROM items WHERE id = 1",
            "INSERT INTO items VALUES (2, 20)",
            "BEGIN; UPDATE items SET v = 3 WHERE id = 1; COMMIT",
        ] {
            engine.sql(statement, &[]).unwrap();
            assert_eq!(value(&engine, "others"), Value::Int(10));
            assert!(
                Arc::ptr_eq(&state, &engine.try_table("others").unwrap().unwrap()),
                "{provider}: `{statement}` reloaded the table states"
            );
        }
        assert_eq!(value(&engine, "items"), Value::Int(3), "{provider}");
        // Another session's commit still reaches the next statement.
        let other = engine.new_session().unwrap();
        other
            .sql("UPDATE others SET v = 11 WHERE id = 1", &[])
            .unwrap();
        assert_eq!(value(&engine, "others"), Value::Int(11), "{provider}");
    }
}

#[test]
fn failed_batches_without_writes_retain_the_observed_catalog() {
    for provider in 0..3 {
        let directory = tempfile::tempdir().unwrap();
        let db = persistent_engine(provider, &directory.path().join("failed-batch.db"));
        db.sql(
            "CREATE TABLE one (id text PRIMARY KEY, n bigint NOT NULL);
             INSERT INTO one VALUES ('a',1);
             CREATE TABLE untouched (id text PRIMARY KEY, owner_id text NOT NULL, n bigint NOT NULL, body text);
             CREATE INDEX by_owner ON untouched (owner_id)",
            &[],
        ).unwrap();
        let marker = db.try_table("untouched").unwrap().unwrap();
        let outside = db.snapshot_session_state();
        assert!(matches!(
            db.rollback_work(&outside),
            crate::transactions::RollbackWork::Restore
        ));
        let mut replaced = Vec::new();
        for (sql, state) in [
            ("SELECT 1/0 AS x", "22012"),
            ("INSERT INTO one VALUES ('a',2)", "23505"),
            ("SELECT 1 FROM nothing", "42P01"),
            ("SELECT 'x'::bigint AS x", "22P02"),
            ("SELEC 1", "42601"),
        ] {
            let before = db.catalog_definition_revision();
            let error = db.sql_batch_for_binding(&[(sql, &[])]).unwrap_err();
            assert_eq!(error.sqlstate(), Some(state), "{provider} {sql}");
            assert_eq!(db.transaction_depth(), 0);
            if db.catalog_definition_revision() != before {
                replaced.push(sql);
            }
            assert_eq!(
                db.sql("SELECT n FROM one WHERE id='a'", &[])
                    .unwrap()
                    .value_at(0, 0),
                Some(&Value::Int(1))
            );
        }
        assert!(
            replaced.is_empty(),
            "{provider} replaced catalog definitions on {replaced:?}"
        );
        assert!(Arc::ptr_eq(
            &marker,
            &db.try_table("untouched").unwrap().unwrap()
        ));
    }
}

#[rstest::rstest]
#[case::sqlite_native(crate::tests::providers::Provider::SQLiteNative)]
#[case::sqlite_kv(crate::tests::providers::Provider::SQLiteKeyValue)]
#[case::redb(crate::tests::providers::Provider::Redb)]
fn unwritten_batch_keeps_committed_changes_observed_after_begin(
    #[case] provider: crate::tests::providers::Provider,
) {
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open(&directory.path().join("published-statistics"));
    db.drive_statistics_manually();
    db.sql("CREATE TABLE items (id int PRIMARY KEY, v int); INSERT INTO items VALUES (1,1); CREATE TABLE untouched (id int PRIMARY KEY)", &[]).unwrap();
    let worker = db.open_test_maintenance_session();
    let original = db.try_table("untouched").unwrap().unwrap();
    db.begin_scoped_frame(crate::TransactionFrameKind::SQLBatch)
        .unwrap();
    assert!(worker.run_automatic_analyze("public.items").unwrap());
    assert_eq!(value(&db, "items"), Value::Int(1));
    assert_eq!(db.column_stats("items").unwrap().len(), 2);
    assert!(Arc::ptr_eq(
        &original,
        &db.try_table("untouched").unwrap().unwrap()
    ));
    assert_eq!(
        db.sql("SELECT 1/0", &[]).unwrap_err().sqlstate(),
        Some("22012")
    );
    db.rollback().unwrap();
    assert_eq!(db.column_stats("items").unwrap().len(), 2);
    assert!(
        Arc::ptr_eq(&original, &db.try_table("untouched").unwrap().unwrap()),
        "rollback discarded the catalog after committed statistics became visible"
    );

    db.begin_scoped_frame(crate::TransactionFrameKind::SQLBatch)
        .unwrap();
    worker.sql("UPDATE items SET v=7 WHERE id=1", &[]).unwrap();
    assert_eq!(value(&db, "items"), Value::Int(7));
    // A peer row write can require a new binding on providers without table
    // generations. The subsequent failure must preserve the observed binding.
    let observed = db.try_table("untouched").unwrap().unwrap();
    assert_eq!(
        db.sql("INSERT INTO items VALUES (1,8)", &[])
            .unwrap_err()
            .sqlstate(),
        Some("23505")
    );
    db.rollback().unwrap();
    assert_eq!(value(&db, "items"), Value::Int(7));
    assert!(Arc::ptr_eq(
        &observed,
        &db.try_table("untouched").unwrap().unwrap()
    ));

    db.begin_scoped_frame(crate::TransactionFrameKind::SQLBatch)
        .unwrap();
    worker
        .sql("ALTER TABLE items ADD COLUMN peer int DEFAULT 9", &[])
        .unwrap();
    db.sql("UPDATE items SET v=8 WHERE id=1", &[]).unwrap();
    assert_eq!(
        db.sql("SELECT 1/0", &[]).unwrap_err().sqlstate(),
        Some("22012")
    );
    db.rollback().unwrap();
    assert_eq!(value(&db, "items"), Value::Int(7));
    assert_eq!(
        db.sql("SELECT peer FROM items", &[])
            .unwrap()
            .value_at(0, 0),
        Some(&Value::Int(9))
    );
}

#[test]
fn rollback_reuses_unchanged_definitions_and_recovers_writes_and_newer_views() {
    for provider in 0..3 {
        let directory = tempfile::tempdir().unwrap();
        let db = persistent_engine(provider, &directory.path().join("rollback-work.db"));
        db.sql(
            "CREATE TABLE items (id int PRIMARY KEY, v int); INSERT INTO items VALUES (1,1)",
            &[],
        )
        .unwrap();
        let other = db.new_session().unwrap();
        assert_eq!(value(&db, "items"), Value::Int(1));
        let original = db.try_table("items").unwrap().unwrap();
        db.sql("BEGIN; SAVEPOINT attempt", &[]).unwrap();
        let definitions = db.catalog_definition_revision();
        assert_eq!(
            db.sql("SELECT 1/0", &[]).unwrap_err().sqlstate(),
            Some("22012")
        );
        assert_eq!(
            db.sql("SELECT 1", &[]).unwrap_err().sqlstate(),
            Some("25P02")
        );
        assert!(
            definitions == db.catalog_definition_revision(),
            "{provider} invalidated the savepoint catalog on error"
        );
        db.sql("ROLLBACK TO attempt", &[]).unwrap();
        assert!(
            definitions == db.catalog_definition_revision(),
            "{provider} invalidated the savepoint catalog on rollback"
        );
        assert_eq!(value(&db, "items"), Value::Int(1));
        assert!(
            Arc::ptr_eq(&original, &db.try_table("items").unwrap().unwrap()),
            "{provider}"
        );
        db.sql("ROLLBACK", &[]).unwrap();
        // A failed batch with earlier data and definition changes must undo both.
        let error = db
            .sql_batch_for_binding(&[
                ("UPDATE items SET v=20 WHERE id=1", &[]),
                ("CREATE TABLE fleeting(n int)", &[]),
                ("SELECT 1/0", &[]),
            ])
            .unwrap_err();
        assert_eq!(error.sqlstate(), Some("22012"));
        assert_eq!(value(&db, "items"), Value::Int(1));
        assert!(db.try_table("fleeting").unwrap().is_none());
        // A later rollback of an already aborted block cannot overwrite a peer's commit.
        db.sql("BEGIN; UPDATE items SET v=22 WHERE id=1", &[])
            .unwrap();
        assert_eq!(
            db.sql("SELECT 1/0", &[]).unwrap_err().sqlstate(),
            Some("22012")
        );
        let restored = db.storage.tables.revision();
        other
            .sql(
                "UPDATE items SET v=7 WHERE id=1;
             CREATE TABLE fresh(id int PRIMARY KEY, v int);
             INSERT INTO fresh VALUES (1,41)",
                &[],
            )
            .unwrap();
        db.sql("ROLLBACK", &[]).unwrap();
        assert!(
            restored == db.storage.tables.revision(),
            "{provider} repeated the completed recovery"
        );
        assert_eq!(value(&db, "items"), Value::Int(7));
        assert_eq!(value(&db, "fresh"), Value::Int(41));
    }
}

#[test]
fn undo_snapshots_capture_temporary_tables_with_shadowed_and_quoted_names() {
    for provider in 0..3 {
        let directory = tempfile::tempdir().unwrap();
        let db = persistent_engine(provider, &directory.path().join("temporary-undo.db"));
        db.sql(
            r#"CREATE TABLE public.items (id int PRIMARY KEY, v int);
               INSERT INTO public.items VALUES (1,10);
               CREATE TEMP TABLE items (id int PRIMARY KEY, v int);
               CREATE TEMP TABLE "x.y" (id int PRIMARY KEY, v int);
               INSERT INTO items VALUES (1,20);
               INSERT INTO "x.y" VALUES (1,30)"#,
            &[],
        )
        .unwrap();
        let error = db
            .sql_batch_for_binding(&[
                ("UPDATE items SET v=40", &[]),
                (r#"DELETE FROM pg_temp."x.y""#, &[]),
                ("SELECT 1/0", &[]),
            ])
            .unwrap_err();
        assert_eq!(error.sqlstate(), Some("22012"));
        assert_eq!(value(&db, "items"), Value::Int(20), "{provider}");
        assert_eq!(value(&db, r#"pg_temp."x.y""#), Value::Int(30), "{provider}");
        db.sql(
            r#"BEGIN; UPDATE items SET v=21; SAVEPOINT attempt;
               DROP TABLE "x.y"; CREATE TEMP TABLE "x.y"(other int);
               UPDATE items SET v=42; ROLLBACK TO attempt; COMMIT"#,
            &[],
        )
        .unwrap();
        assert_eq!(value(&db, "items"), Value::Int(21), "{provider}");
        assert_eq!(value(&db, "public.items"), Value::Int(10), "{provider}");
        assert_eq!(value(&db, r#"pg_temp."x.y""#), Value::Int(30), "{provider}");
    }
}
