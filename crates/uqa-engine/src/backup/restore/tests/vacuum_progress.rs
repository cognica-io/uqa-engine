//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_full_and_incremental_restores;
use crate::tests::providers::Provider;
use crate::Engine;
use uqa_core::Value;
use uqa_planner::statement_planning::PlannerStatisticsCatalog;

/// Verify the restored procedure still skips a busy table. Once this transaction owns the lock,
/// its second invocation must analyze the table even when automatic statistics are due.
fn call_restored_procedure(db: &Engine, provider: Provider) {
    let blocker = (!matches!(provider, Provider::Memory)).then(|| db.new_session().unwrap());
    db.sql("BEGIN", &[]).unwrap();
    db.take_sql_notices();
    if let Some(blocker) = blocker {
        blocker
            .sql(
                "BEGIN; LOCK TABLE backup_vacuum_rows IN SHARE UPDATE EXCLUSIVE MODE",
                &[],
            )
            .unwrap();
        let distributions = || {
            db.sql("SELECT histogram_bounds::text FROM pg_catalog.pg_stats WHERE schemaname='public' AND tablename='backup_vacuum_rows' AND attname='id'", &[]).unwrap().rows
        };
        let before = distributions();
        db.sql(
            "SET LOCAL lock_timeout='2s'; CALL collect_vacuum_statistics()",
            &[],
        )
        .unwrap();
        assert_eq!(
            db.take_sql_notices(),
            [uqa_sql::SQLNotice::warning(
                "skipping analyze of \"backup_vacuum_rows\" --- lock not available",
            )
            .with_sqlstate("55P03")]
        );
        assert_eq!(distributions(), before);
        blocker.sql("ROLLBACK", &[]).unwrap();
        db.sql("SET LOCAL lock_timeout TO DEFAULT", &[]).unwrap();
    }
    db.sql("LOCK TABLE backup_vacuum_rows IN SHARE UPDATE EXCLUSIVE MODE; CALL collect_vacuum_statistics()", &[]).unwrap();
    assert!(db.take_sql_notices().is_empty());
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restore_vacuum_progress_view_and_maintenance_routine(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE ROLE progress_reader;
                CREATE VIEW vacuum_work AS SELECT phase,heap_blks_scanned,dead_tuple_bytes,indexes_total,indexes_processed
                    FROM pg_catalog.pg_stat_progress_vacuum WHERE pid=pg_backend_pid();
                GRANT SELECT ON vacuum_work TO progress_reader;
                CREATE TABLE backup_vacuum_rows(id integer);
                CREATE INDEX vacuum_column ON backup_vacuum_rows(id);
                CREATE INDEX vacuum_expression ON backup_vacuum_rows((id+1));
                INSERT INTO backup_vacuum_rows VALUES (1),(2);
                CREATE PROCEDURE collect_vacuum_statistics() LANGUAGE plpgsql AS
                    $$BEGIN ANALYZE (SKIP_LOCKED) backup_vacuum_rows; END$$",
                &[],
            )
            .unwrap();
            db.sql("VACUUM (INDEX_CLEANUP OFF) backup_vacuum_rows", &[])
                .unwrap();
        },
        |db| {
            db.sql("REVOKE SELECT ON vacuum_work FROM progress_reader;
                ALTER INDEX vacuum_expression RENAME TO vacuum_renamed;
                DROP INDEX vacuum_column;
                CREATE INDEX vacuum_first ON backup_vacuum_rows(id);
                CREATE INDEX vacuum_second ON backup_vacuum_rows(id);
                UPDATE backup_vacuum_rows SET id=3 WHERE id=2;
                DELETE FROM backup_vacuum_rows WHERE id=1; INSERT INTO backup_vacuum_rows VALUES (4),(5)", &[]).unwrap();
            db.sql("VACUUM (INDEX_CLEANUP ON) backup_vacuum_rows", &[])
                .unwrap();
        },
        |db| {
            let measured = db.measured_relation_rows("backup_vacuum_rows").unwrap();
            call_restored_procedure(db, provider);
            let query = db.sql("SELECT has_table_privilege('progress_reader','vacuum_work','SELECT') AS granted,
                (SELECT count(*) FROM vacuum_work) AS active, histogram_bounds::text AS bounds
                FROM pg_catalog.pg_stats WHERE schemaname='public' AND tablename='backup_vacuum_rows' AND attname='id'", &[]).unwrap();
            let indexes = db
                .sql(
                    "SELECT c.relname AS name FROM pg_catalog.pg_index i
                JOIN pg_catalog.pg_class c ON c.oid=i.indexrelid
                WHERE i.indrelid='backup_vacuum_rows'::regclass ORDER BY c.relname",
                    &[],
                )
                .unwrap();
            let values = db
                .sql(
                    "SELECT id FROM backup_vacuum_rows WHERE id+1 IN (2,4,6) ORDER BY id",
                    &[],
                )
                .unwrap();
            db.sql("ROLLBACK", &[]).unwrap();
            db.sql("VACUUM (INDEX_CLEANUP ON) backup_vacuum_rows", &[])
                .unwrap();
            let [row] = &query.rows[..] else {
                panic!("expected one distribution")
            };
            (
                row["granted"].clone(),
                row["active"].clone(),
                row["bounds"].clone(),
                measured,
                indexes
                    .rows
                    .into_iter()
                    .map(|row| row["name"].clone())
                    .collect::<Vec<_>>(),
                values
                    .rows
                    .into_iter()
                    .map(|row| row["id"].clone())
                    .collect::<Vec<_>>(),
            )
        },
    );
    assert_eq!(
        initial,
        (
            Value::Bool(true),
            Value::Int(0),
            Value::Str("{1,2}".into()),
            Some(2),
            ["vacuum_column", "vacuum_expression"]
                .map(|name| Value::Str(name.into()))
                .to_vec(),
            vec![Value::Int(1)],
        )
    );
    assert_eq!(
        changed,
        (
            Value::Bool(false),
            Value::Int(0),
            Value::Str("{3,4,5}".into()),
            Some(3),
            ["vacuum_first", "vacuum_renamed", "vacuum_second"]
                .map(|name| Value::Str(name.into()))
                .to_vec(),
            vec![Value::Int(3), Value::Int(5)],
        )
    );
}
