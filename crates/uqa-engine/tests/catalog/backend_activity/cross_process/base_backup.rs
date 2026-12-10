//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{next_command, open_database, Client, Engine, Path, Value};
use uqa_engine::backup::{
    BackupLimits, BackupOptions, LocalRepository, Protection, StorageReadControl,
};

fn repository(database: &Path, control: &StorageReadControl) -> LocalRepository {
    LocalRepository::create(
        &database.with_extension("repository"),
        Protection::Plaintext,
        BackupLimits::default(),
        control,
    )
    .unwrap()
}

fn capture_after_disconnect<'a>(
    owner: &Engine,
    repo: &'a LocalRepository,
    control: &StorageReadControl,
) -> uqa_engine::backup::BackupJob<'a> {
    let source = owner
        .new_session_for_connection("reporter", uqa_engine::ClientConnection::default())
        .unwrap();
    source
        .set_client_parameter("application_name", "detached backup")
        .unwrap();
    let job = source
        .begin_backup(repo, BackupOptions::new(32 << 20, 16 << 20), control)
        .unwrap();
    source.close().unwrap();
    drop(source);
    job
}

pub(super) fn capture_in_peer(owner: &Engine, database: &Path) {
    let control = StorageReadControl::with_limit(32 << 20);
    let repo = repository(database, &control);
    let mut job = capture_after_disconnect(owner, &repo, &control);
    std::fs::write(database.with_extension("backup_streaming"), []).unwrap();
    assert_eq!(next_command().as_deref(), Some("finish_backup"));
    job.finish().unwrap();
    std::fs::write(database.with_extension("backup_published"), []).unwrap();
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
fn base_backup_progress_survives_the_source_session_and_keeps_the_observer_snapshot(
    #[case] provider: usize,
) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("database");
    let observer = open_database(provider, &path, false);
    observer
        .sql("CREATE ROLE reporter SUPERUSER LOGIN", &[])
        .unwrap();
    let mut worker = Client::start(provider, &path, false);
    worker.wait_for(&path.with_extension("ready"));
    observe_snapshot(&observer, || {
        worker.command("base_backup");
        worker.wait_for(&path.with_extension("backup_streaming"));
        || {
            worker.command("finish_backup");
            worker.wait_for(&path.with_extension("backup_published"));
        }
    });
    worker.command("exit");
    assert!(worker.0.wait().unwrap().success());
}

#[test]
fn redb_base_backup_progress_outlives_its_source_in_the_owning_process() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("database");
    let owner = open_database(3, &path, false);
    owner
        .sql("CREATE ROLE reporter SUPERUSER LOGIN", &[])
        .unwrap();
    let observer = owner.new_session().unwrap();
    let control = StorageReadControl::with_limit(32 << 20);
    let repo = repository(&path, &control);
    observe_snapshot(&observer, || {
        let mut job = capture_after_disconnect(&owner, &repo, &control);
        move || {
            job.finish().unwrap();
        }
    });
}

fn observe_snapshot<F: FnOnce()>(observer: &Engine, start: impl FnOnce() -> F) {
    let view = || {
        observer.sql("SELECT p.phase, a.usename, a.application_name FROM pg_stat_progress_basebackup p JOIN pg_stat_activity a USING (pid)", &[]).unwrap().rows
    };
    observer
        .sql("BEGIN ISOLATION LEVEL REPEATABLE READ", &[])
        .unwrap();
    assert!(view().is_empty());
    let publish = start();
    assert!(view().is_empty());
    observer
        .sql("SELECT pg_stat_clear_snapshot()", &[])
        .unwrap();
    let stream = view();
    assert_eq!(stream.len(), 1);
    assert_eq!(
        stream[0]["phase"],
        Value::Str("streaming database files".into())
    );
    assert_eq!(stream[0]["usename"], Value::Str("reporter".into()));
    assert_eq!(
        stream[0]["application_name"],
        Value::Str("detached backup".into())
    );
    publish();
    assert_eq!(view(), stream);
    observer
        .sql("SELECT pg_stat_clear_snapshot()", &[])
        .unwrap();
    assert!(view().is_empty());
    observer.sql("COMMIT", &[]).unwrap();
}
