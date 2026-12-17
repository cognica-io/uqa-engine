//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use std::{path::Path, sync::Arc};
use uqa_engine::backup::{
    BackupId, BackupLimits, BackupOptions, LocalRepository, Protection, RestoreConfiguration,
    RestoreDestination, RestoreOptions, SQLiteBackupMapping, SQLiteBackupTarget,
    StorageReadControl,
};
use uqa_storage_redb::{RedbBackupTarget, RedbStorage};
use uqa_storage_sqlite::{ManagedConnection, SQLiteKeyValueStorage};

mod completion;
mod failures;

#[derive(Clone, Copy, Debug)]
pub(super) enum Provider {
    Memory,
    SQLiteNative,
    SQLiteKV,
    Redb,
}

impl Provider {
    pub(super) fn open(
        self,
        path: &Path,
        config: DatabaseStartup,
    ) -> Result<Engine, Box<dyn std::error::Error>> {
        Ok(match self {
            Self::Memory => config.in_memory()?,
            Self::SQLiteNative => config.open_with_connection(ManagedConnection::open(path)?)?,
            Self::SQLiteKV => config.from_persistent_provider(
                Arc::new(SQLiteKeyValueStorage::open(path)?),
                None,
                &[],
            )?,
            Self::Redb => {
                config.from_persistent_provider(Arc::new(RedbStorage::open(path)?), None, &[])?
            }
        })
    }
    fn target(self, path: &Path) -> RestoreDestination {
        match self {
            Self::Memory => RestoreDestination::Memory,
            Self::SQLiteNative => RestoreDestination::persistent(
                path,
                SQLiteBackupTarget::new(SQLiteBackupMapping::Native),
            ),
            Self::SQLiteKV => RestoreDestination::persistent(
                path,
                SQLiteBackupTarget::new(SQLiteBackupMapping::KeyValue),
            ),
            Self::Redb => RestoreDestination::persistent(path, RedbBackupTarget::default()),
        }
    }
}

#[rstest::rstest]
fn public_package_reopens_and_restores_all_logical_indexes(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKV,
        Provider::Redb
    )]
    provider: Provider,
) {
    compare_images(
        provider,
        || startup().unwrap(),
        |source| {
            run(source).unwrap();
            rows(source, ANALYZE);
        },
        |source| {
            for command in [MORE, REMOVE, UPGRADE, GRADED, ANALYZE] {
                rows(source, command);
            }
        },
        observed,
        |provider, path| {
            let mut incompatible = manifest();
            incompatible.extensions[0].models[0]
                .semantic_revision
                .push_str("-changed");
            let mismatched = configured(MODEL, incompatible, Series, ARTIFACT).unwrap();
            assert!(provider.open(path, mismatched).is_err());
        },
    );
}

pub(super) fn compare_images<T: std::fmt::Debug + PartialEq>(
    provider: Provider,
    startup: impl Fn() -> DatabaseStartup,
    create: impl FnOnce(&Engine),
    mutate: impl FnOnce(&Engine),
    observed: impl Fn(&Engine) -> T,
    check: impl FnOnce(Provider, &Path),
) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("models");
    let source = provider.open(&path, startup()).unwrap();
    create(&source);
    let control = StorageReadControl::with_limit(64 << 20);
    let repository = LocalRepository::create(
        dir.path().join("repository"),
        Protection::Plaintext,
        BackupLimits::new(4096, 4096).unwrap(),
        &control,
    )
    .unwrap();
    let capture = |parent: Option<BackupId>| {
        let options = BackupOptions {
            parent,
            ..BackupOptions::default()
        };
        source
            .begin_backup(&repository, options, &control)
            .unwrap()
            .finish()
            .unwrap()
            .backup()
    };
    let initial = observed(&source);
    let base = capture(None);
    let untouched = capture(Some(base));
    rows(&source, "BEGIN");
    mutate(&source);
    rows(&source, "COMMIT");
    let changed = observed(&source);
    assert_ne!(initial, changed);
    let child = capture(Some(untouched));
    let full = capture(None);
    source.close().unwrap();
    drop(source);
    if !matches!(provider, Provider::Memory) {
        assert!(provider.open(&path, DatabaseStartup::default()).is_err());
        check(provider, &path);
        let reopened = provider.open(&path, startup()).unwrap();
        assert_eq!(observed(&reopened), changed);
        reopened.close().unwrap();
    }
    let admin = Engine::new();
    for (name, id, expected) in [
        ("base", base, &initial),
        ("untouched", untouched, &initial),
        ("child", child, &changed),
        ("full", full, &changed),
    ] {
        let destination = provider.target(&dir.path().join(name));
        let config =
            RestoreConfiguration::from(RestoreOptions::default()).with_database_startup(startup());
        let mut restore = admin
            .begin_restore(&repository, id, destination, config, &control)
            .unwrap();
        let restored = restore.finish().unwrap();
        assert_eq!(&observed(&restored), expected, "{name}");
    }
}

#[rstest::rstest]
fn dictionary_predicates_and_point_reads_survive_restore(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKV,
        Provider::Redb
    )]
    provider: Provider,
) {
    use crate::dictionary;
    let set = |item, weight| {
        format!(
            r#"CALL uqa_data_model.apply('catalogue','edit','{{"action":"set","item":{item},"weight":{weight}}}')"#
        )
    };
    let observe = |db: &Engine| {
        let mut found = vec![];
        for item in [-8, 0, 13] {
            let sql = format!("SELECT * FROM uqa_data_model.scan('catalogue','find',{item})");
            let plan = super::optimizer::access(db, &sql);
            assert_eq!(plan["Predicate"], "Equality", "{plan}");
            assert_eq!(plan["Maximum Rows"], 1);
            assert_eq!(plan["Unique Key"], "[0]");
            assert_eq!(plan["Access Payload Bytes"], size_of::<i64>());
            found.extend(rows(db, &sql));
        }
        found
    };
    compare_images(
        provider,
        || dictionary::startup().unwrap(),
        |db| {
            dictionary::run(db).unwrap();
            rows(db, &set(0, 3));
            assert_eq!(observe(db).len(), 2);
        },
        |db| {
            rows(db, &set(-8, 49));
            rows(db, &set(13, 41));
            rows(
                db,
                r#"CALL uqa_data_model.apply('catalogue','edit','{"action":"remove","item":0}')"#,
            );
            let data = observe(db);
            assert_eq!(data.len(), 2);
            assert_eq!(data[0]["weight"], Value::Int(49));
            assert_eq!(data[1]["item"], Value::Int(13));
        },
        observe,
        |provider, path| assert!(provider.open(path, startup().unwrap()).is_err()),
    );
}

fn append(sequence: i64) -> String {
    format!(
        r#"CALL uqa_data_model.apply('readings','append',
        '[{{"series_id":7,"timestamp_ns":100,"sequence":{sequence},"value":21.25}}]')"#
    )
}

#[rstest::rstest]
fn independent_writers_and_repeatable_reads(
    #[values(Provider::SQLiteNative, Provider::SQLiteKV, Provider::Redb)] provider: Provider,
) {
    let dir = tempfile::tempdir().unwrap();
    let source = provider
        .open(&dir.path().join("series"), startup().unwrap())
        .unwrap();
    run(&source).unwrap();
    let other = source.new_session().unwrap();
    for db in [&source, &other] {
        rows(db, "SET lock_timeout = '2s'");
    }
    rows(&source, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    let snapshot = observed(&source);
    rows(&other, MORE);
    assert_eq!(observed(&source), snapshot);
    rows(&source, "SAVEPOINT local_edits");
    rows(&source, &append(9));
    let private = observed(&source);
    assert_eq!(private.0.len(), 3);
    assert_eq!(private.0[1]["sequence"], Value::Int(9));
    assert_eq!(observed(&other).0[1]["sequence"], Value::Int(1));
    rows(&source, ANALYZE);
    let statistics = rows(&source, STATS);
    assert_eq!(statistics.len(), 4);
    for section in &statistics {
        let is_counter = section["section_id"] == Value::Int(i64::from(layout::TOTAL.0.get()));
        assert_eq!(
            section["record_count"],
            Value::Int(if is_counter { 1 } else { 3 })
        );
    }
    rows(&source, "ROLLBACK TO local_edits");
    assert_eq!(observed(&source), snapshot);
    rows(&source, "COMMIT");
    assert_eq!(observed(&source).0.len(), 3);

    rows(&source, "BEGIN");
    rows(&other, "BEGIN");
    rows(&source, &append(2));
    rows(&other, &append(3));
    rows(&other, "COMMIT");
    rows(&source, "COMMIT");
    let both = observed(&source);
    assert_eq!(both.0.len(), 5);
    assert_eq!(both, observed(&other));

    for db in [&source, &other] {
        rows(db, "BEGIN ISOLATION LEVEL REPEATABLE READ");
        assert_eq!(observed(db), both);
    }
    let duplicate = append(4);
    rows(&source, &duplicate);
    rows(&source, "COMMIT");
    let collision = other
        .sql(&duplicate, &[])
        .and_then(|_| other.sql("COMMIT", &[]))
        .unwrap_err();
    assert_eq!(collision.sqlstate(), Some("40001"), "{collision:?}");
    rows(&other, "ROLLBACK");
    assert_eq!(observed(&other).0.len(), 6);
    assert_eq!(observed(&source), observed(&other));
}

#[rstest::rstest]
fn disjoint_commits_reopen_with_the_same_relational_contents(
    #[values(Provider::SQLiteNative, Provider::SQLiteKV, Provider::Redb)] provider: Provider,
    #[values(true, false)] first_writer_commits_first: bool,
) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("disjoint");
    let db = provider.open(&path, startup().unwrap()).unwrap();
    run(&db).unwrap();
    rows(&db, "CREATE TABLE samples_reference (series_id bigint, timestamp_ns bigint, sequence bigint, value double precision NOT NULL, PRIMARY KEY (series_id,timestamp_ns,sequence))");
    rows(
        &db,
        "INSERT INTO samples_reference VALUES (7,100,0,21.5),(7,200,0,22)",
    );
    let other = db.new_session().unwrap();
    let check = |engine: &Engine| {
        let expected = rows(engine, "SELECT series_id, timestamp_ns, sequence, value FROM samples_reference ORDER BY timestamp_ns,sequence");
        let actual = observed(engine).0;
        assert_eq!(actual.len(), expected.len());
        for (sample, samples_reference) in actual.iter().zip(&expected) {
            for field in ["series_id", "timestamp_ns", "sequence", "value"] {
                assert_eq!(sample[field], samples_reference[field]);
            }
        }
    };
    check(&db);
    for (session, sequence) in [(&db, 1), (&other, 2)] {
        rows(session, "SET lock_timeout='2s'");
        rows(session, "BEGIN");
        rows(
            session,
            &format!("INSERT INTO samples_reference VALUES (7,100,{sequence},21.25)"),
        );
        rows(session, &append(sequence));
        check(session);
    }
    let (first, second) = if first_writer_commits_first {
        (&db, &other)
    } else {
        (&other, &db)
    };
    rows(first, "COMMIT");
    check(first);
    check(second);
    rows(second, "COMMIT");
    check(first);
    drop(other);
    db.close().unwrap();
    drop(db);
    let reopened = provider.open(&path, startup().unwrap()).unwrap();
    check(&reopened);
    assert_eq!(observed(&reopened).0.len(), 4);
}

#[rstest::rstest]
fn serializable_empty_model_ranges_prevent_write_skew(
    #[values(Provider::SQLiteNative, Provider::SQLiteKV, Provider::Redb)] provider: Provider,
) {
    let dir = tempfile::tempdir().unwrap();
    let db = provider
        .open(&dir.path().join("skew"), startup().unwrap())
        .unwrap();
    rows(&db, INSTALL);
    rows(&db, CREATE);
    empty_predicate(
        &db,
        "PREPARE empty AS SELECT * FROM uqa_data_model.scan('readings','range',$1,$2,$3)",
        "EXECUTE empty(7,99,201)",
    );
}

fn empty_predicate(db: &Engine, prepare: &str, execute: &str) {
    let other = db.new_session().unwrap();
    for session in [db, &other] {
        rows(session, "SET lock_timeout='2s'");
        rows(session, prepare);
        rows(session, "BEGIN ISOLATION LEVEL SERIALIZABLE");
        rows(session, "SAVEPOINT predicate");
        assert!(rows(session, execute).is_empty());
        rows(session, "ROLLBACK TO predicate");
    }
    rows(db, &append(1));
    rows(db, "COMMIT");
    let aborted = other
        .sql(&append(2), &[])
        .and_then(|_| other.sql("COMMIT", &[]))
        .unwrap_err();
    assert_eq!(aborted.sqlstate(), Some("40001"), "{aborted:?}");
    rows(&other, "ROLLBACK");
    assert_eq!(observed(&other).0.len(), 1);
}

#[rstest::rstest]
#[case(super::optimizer::FULL, layout::SAMPLES)]
#[case(super::optimizer::TIME, layout::TIMES)]
#[case(super::optimizer::WINDOW, layout::VALUES)]
fn serializable_empty_chosen_access_retains_the_predicate_after_rollback(
    #[case] sql: &str,
    #[case] section: uqa_engine::extensions::models::SectionID,
    #[values(Provider::SQLiteNative, Provider::SQLiteKV, Provider::Redb)] provider: Provider,
) {
    let dir = tempfile::tempdir().unwrap();
    let trace = super::instrumented::Instrumented::default();
    let db = provider
        .open(&dir.path().join("empty"), trace.startup())
        .unwrap();
    super::optimizer::initialize(&db);
    empty_predicate(&db, &format!("PREPARE empty AS {sql}"), "EXECUTE empty");
    let scanned = trace.trace();
    assert_eq!(scanned.selected[..2], [section; 2]);
    assert_eq!(scanned.reads[..2], [section; 2]);
}

#[rstest::rstest]
#[case(super::optimizer::FULL, layout::SAMPLES)]
#[case(super::optimizer::TIME, layout::TIMES)]
#[case(super::optimizer::WINDOW, layout::VALUES)]
fn in_memory_selected_access_tracks_private_rows_and_rollback(
    #[case] sql: &str,
    #[case] section: uqa_engine::extensions::models::SectionID,
) {
    let trace = super::instrumented::Instrumented::default();
    let db = trace.startup().in_memory().unwrap();
    super::optimizer::initialize(&db);
    rows(&db, &format!("PREPARE empty AS {sql}"));
    rows(
        &db,
        "BEGIN ISOLATION LEVEL SERIALIZABLE; SAVEPOINT before_insert",
    );
    assert!(rows(&db, "EXECUTE empty").is_empty());
    rows(&db, &append(1));
    assert_eq!(rows(&db, "EXECUTE empty").len(), 1);
    rows(&db, "ROLLBACK TO before_insert");
    assert!(rows(&db, "EXECUTE empty").is_empty());
    rows(&db, "COMMIT");
    assert_eq!(trace.trace().selected, [section; 3]);
}
