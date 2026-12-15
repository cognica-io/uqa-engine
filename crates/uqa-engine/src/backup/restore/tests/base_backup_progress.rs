//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{
    providers::compare_full_and_incremental_restores, repository, BackupCaptureStep, BackupOptions,
    Engine, StorageReadControl, Value,
};
use crate::tests::providers::Provider;

fn reports(db: &Engine) -> Vec<uqa_sql::ResultRow> {
    db.sql(
        "SELECT p.*, r.datid::bigint AS raw_database, r.relid::bigint AS raw_relation,
                   r.param2 AS raw_total, a.datid AS activity_database, a.datname,
                   a.backend_type, a.state, a.application_name, w.state AS replication_state, w.sent_lsn,
                   w.sync_priority, w.sync_state
            FROM pg_catalog.pg_stat_progress_basebackup p
            JOIN pg_catalog.pg_stat_get_progress_info('BASEBACKUP') r USING (pid)
            JOIN pg_catalog.pg_stat_activity a USING (pid)
            JOIN pg_catalog.pg_stat_replication w USING (pid) ORDER BY p.pid",
        &[],
    )
    .unwrap()
    .rows
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn base_backup_progress_follows_full_and_incremental_writes(#[case] provider: Provider) {
    let dir = tempfile::tempdir().unwrap();
    let db = provider.open(&dir.path().join("source"));
    let store = repository(&dir.path().join("repository"));
    let control = StorageReadControl::with_limit(32 << 20);
    let mut options = BackupOptions::new(32 << 20, 16 << 20);
    db.sql("SET application_name='capture'; CREATE TABLE payload(k int); INSERT INTO payload SELECT i FROM generate_series(1,15) g(i)", &[]).unwrap();
    for change in [None, Some("UPDATE payload SET k=-3 WHERE k=3"), None] {
        if let Some(change) = change {
            db.sql(change, &[]).unwrap();
        }
        let mut job = db.begin_backup(&store, options, &control).unwrap();
        let active = reports(&db);
        assert_eq!(active.len(), 1);
        let r = &active[0];
        assert_ne!(r["pid"], Value::Int(i64::from(db.backend_process_id())));
        assert_eq!(r["phase"], Value::Str("streaming database files".into()));
        assert_eq!(r["replication_state"], Value::Str("backup".into()));
        assert_eq!(r["sent_lsn"], Value::Null);
        assert_eq!(r["sync_priority"], Value::Int(0));
        assert_eq!(r["sync_state"], Value::Str("async".into()));
        assert_eq!(r["activity_database"], Value::Null);
        assert_eq!(r["datname"], Value::Null);
        assert_eq!(r["backend_type"], Value::Str("walsender".into()));
        assert_eq!(r["state"], Value::Str("active".into()));
        assert_eq!(r["application_name"], Value::Str("capture".into()));
        assert_eq!(r["raw_database"], Value::Int(0));
        assert_eq!(r["raw_relation"], Value::Int(0));
        assert_eq!(r["backup_total"], Value::Null);
        assert_eq!(r["raw_total"], Value::Int(-1));
        assert_eq!(r["tablespaces_total"], Value::Int(1));
        assert_eq!(r["tablespaces_streamed"], Value::Int(0));
        db.sql("SET ROLE pg_read_all_data", &[]).unwrap();
        let limited = reports(&db).remove(0);
        assert_eq!(limited["pid"], r["pid"]);
        assert_eq!(limited["raw_database"], Value::Int(0));
        for column in [
            "phase",
            "backup_total",
            "backup_streamed",
            "tablespaces_total",
            "tablespaces_streamed",
            "raw_relation",
            "backend_type",
            "replication_state",
            "sync_priority",
            "sync_state",
        ] {
            assert_eq!(limited[column], Value::Null, "{column}");
        }
        db.sql("RESET ROLE; SET ROLE pg_read_all_stats", &[])
            .unwrap();
        assert_eq!(reports(&db), active);
        db.sql("RESET ROLE", &[]).unwrap();
        let mut bytes = 0;
        loop {
            let step = job.advance(16, 4096).unwrap();
            let written = job.progress().image.written_object_bytes;
            if bytes != written || step == BackupCaptureStep::Prepared {
                let current = reports(&db).remove(0);
                assert!(written >= bytes);
                assert_eq!(
                    current["backup_streamed"],
                    Value::Int(written.cast_signed())
                );
                bytes = written;
                if step == BackupCaptureStep::Prepared {
                    assert_eq!(current["tablespaces_streamed"], Value::Int(1));
                    break;
                }
            }
        }
        assert!(bytes > 0);
        let root = job.publish().unwrap();
        assert_eq!(root.parent(), options.parent);
        assert!(reports(&db).is_empty());
        options.parent = Some(root.backup());
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn base_backup_progress_retires_failed_cancelled_and_dropped_jobs(#[case] provider: Provider) {
    let dir = tempfile::tempdir().unwrap();
    let db = provider.open(&dir.path().join("source"));
    let store = repository(&dir.path().join("repository"));
    let control = StorageReadControl::with_limit(32 << 20);
    let options = BackupOptions::new(32 << 20, 16 << 20);
    let mut first = db.begin_backup(&store, options, &control).unwrap();
    let first_pid = reports(&db).remove(0)["pid"].clone();
    let mut second = db.begin_backup(&store, options, &control).unwrap();
    assert_eq!(reports(&db).len(), 2);
    assert!(second.advance(0, 1024).is_err());
    let remaining = reports(&db);
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0]["pid"], first_pid);
    assert!(first.cancel().unwrap().is_none());
    assert!(reports(&db).is_empty());
    let abandoned = db.begin_backup(&store, options, &control).unwrap();
    assert_eq!(reports(&db).len(), 1);
    drop(abandoned);
    assert!(reports(&db).is_empty());
    db.sql("SET track_activities=off", &[]).unwrap();
    let mut disabled = db.begin_backup(&store, options, &control).unwrap();
    db.sql("SET track_activities=on", &[]).unwrap();
    assert!(reports(&db).is_empty());
    assert!(disabled.cancel().unwrap().is_none());
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn base_backup_progress_views_and_grants_restore_without_active_senders(
    #[case] provider: Provider,
) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE ROLE backup_reader; CREATE VIEW saved_progress AS SELECT pid,phase FROM pg_stat_progress_basebackup; GRANT SELECT ON saved_progress TO backup_reader", &[]).unwrap();
        },
        |db| {
            db.sql("DROP VIEW saved_progress; CREATE VIEW saved_progress AS SELECT backup_streamed,backup_total FROM pg_stat_progress_basebackup", &[]).unwrap();
        },
        |db| {
            let result = db.sql("SELECT * FROM saved_progress", &[]).unwrap();
            assert!(result.rows.is_empty());
            let granted = db
                .sql(
                    "SELECT has_table_privilege('backup_reader', 'saved_progress','SELECT') AS ok",
                    &[],
                )
                .unwrap()
                .rows
                .remove(0);
            (result.columns, granted["ok"].clone())
        },
    );
    assert_eq!(
        initial,
        (vec!["pid".into(), "phase".into()], Value::Bool(true))
    );
    assert_eq!(
        changed,
        (
            vec!["backup_streamed".into(), "backup_total".into()],
            Value::Bool(false)
        )
    );
}
