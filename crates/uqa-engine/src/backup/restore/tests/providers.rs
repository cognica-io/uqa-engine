//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::tests::providers::Provider;
use std::{path::Path, sync::Arc};
use uqa_storage::PersistentStorageProvider;

pub(super) fn destination(provider: Provider, path: &Path) -> RestoreDestination {
    use uqa_storage_sqlite::{SQLiteBackupMapping, SQLiteBackupTarget};
    let target: Arc<dyn PersistentBackupTarget> = match provider {
        Provider::Memory => return RestoreDestination::Memory,
        Provider::SQLiteNative => Arc::new(SQLiteBackupTarget::new(SQLiteBackupMapping::Native)),
        Provider::SQLiteKeyValue => {
            Arc::new(SQLiteBackupTarget::new(SQLiteBackupMapping::KeyValue))
        }
        Provider::Redb => Arc::new(uqa_storage_redb::RedbBackupTarget::default()),
    };
    RestoreDestination::Persistent {
        directory: path.to_path_buf(),
        target,
    }
}

pub(super) fn capture_provider(
    provider: &dyn PersistentStorageProvider,
    repository: &LocalRepository,
) -> BackupRoot {
    capture_provider_since(provider, repository, None)
}

pub(super) fn capture_provider_since(
    provider: &dyn PersistentStorageProvider,
    repository: &LocalRepository,
    parent: Option<BackupId>,
) -> BackupRoot {
    let control = StorageReadControl::with_limit(32 << 20);
    let image = provider.capture_backup_image(&control).unwrap();
    let mut job = repository
        .begin_image_backup(image, parent, 32 << 20, 16 << 20, &control)
        .unwrap();
    while job.advance(8, 4096).unwrap() == BackupCaptureStep::Pending {}
    let root = job.publish().unwrap();
    drop(job);
    assert_eq!(control.memory().used(), 0);
    root
}

/// Compare both snapshots, including an unchanged child and a changed child restored after parent retirement.
pub(super) fn compare_full_and_incremental_restores<T: std::fmt::Debug + PartialEq>(
    provider: Provider,
    setup: impl FnOnce(&Engine),
    change: impl FnOnce(&Engine),
    observe: impl Fn(&Engine) -> T,
) -> (T, T) {
    compare_source_restores(
        provider,
        |path| {
            let source = provider.open(path);
            setup(&source);
            source
        },
        change,
        observe,
    )
}

pub(super) fn compare_source_restores<T: std::fmt::Debug + PartialEq>(
    provider: Provider,
    open_source: impl FnOnce(&Path) -> Engine,
    change: impl FnOnce(&Engine),
    observe: impl Fn(&Engine) -> T,
) -> (T, T) {
    compare_live_and_restored(
        provider,
        |path| (open_source(path), ()),
        change,
        |db, _| observe(db),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Observation {
    Live,
    Restored,
}

/// Keep backend-owned resources alive across the cuts, then release them before opening any restore.
pub(super) fn compare_live_and_restored<T: std::fmt::Debug + PartialEq, G>(
    provider: Provider,
    open_source: impl FnOnce(&Path) -> (Engine, G),
    change: impl FnOnce(&Engine),
    observe: impl Fn(&Engine, Observation) -> T,
) -> (T, T) {
    compare_configured_restores(
        provider,
        open_source,
        change,
        observe,
        &RestoreOptions::new(32 << 20, 8 << 20).into(),
    )
}

pub(super) fn compare_configured_restores<T: std::fmt::Debug + PartialEq, G>(
    provider: Provider,
    open_source: impl FnOnce(&Path) -> (Engine, G),
    change: impl FnOnce(&Engine),
    observe: impl Fn(&Engine, Observation) -> T,
    configuration: &RestoreConfiguration,
) -> (T, T) {
    let directory = tempfile::tempdir().unwrap();
    let repository = repository(&directory.path().join("repository"));
    let (source, guard) = open_source(&directory.path().join("source"));
    let startup = source.database_startup();
    let initial = observe(&source, Observation::Live);
    let parent = capture(&source, &repository, None);
    let unchanged = capture(&source, &repository, Some(parent.backup()));
    change(&source);
    let changed = observe(&source, Observation::Live);
    let child = capture(&source, &repository, Some(unchanged.backup()));
    let full = capture(&source, &repository, None);
    drop((guard, source));

    let control = StorageReadControl::with_limit(32 << 20);
    for (name, root, expected) in [
        ("parent", parent, &initial),
        ("unchanged", unchanged, &initial),
        ("changed-child", child, &changed),
        ("changed-full", full, &changed),
    ] {
        let path = directory.path().join(name);
        let mut job = Engine::new()
            .begin_restore(
                &repository,
                root.backup(),
                destination(provider, &path),
                configuration.clone().with_database_startup(startup.clone()),
                &control,
            )
            .unwrap();
        prepare(&mut job);
        let restored = job.publish().unwrap();
        assert_eq!(
            &observe(&restored, Observation::Restored),
            expected,
            "{name}"
        );
        drop((restored, job));
        retire_ancestor(&repository, root, &control);
        assert_eq!(control.memory().used(), 0);
    }
    (initial, changed)
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn incremental_restore_preserves_computed_multiranges(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine.sql(r#"CREATE TYPE saved_span AS RANGE (subtype=numeric, multirange_type_name=saved_spans);
             CREATE TYPE prunable_span AS RANGE (subtype=numeric, multirange_type_name=prunable_spans);
             CREATE TYPE saved_bounds AS (r numrange, m saved_spans);
             CREATE VIEW retained_bounds AS
                 SELECT '("[1.25,4.50]","{[1.25,4.50]}")'::saved_bounds AS v;
             CREATE TABLE spans(id integer PRIMARY KEY, span int4multirange);
             INSERT INTO spans VALUES
                 (1, '{[1,4)}'::int4multirange + '{[3,9)}'::int4multirange),
                 (2, '{[10,14)}'::int4multirange * '{[12,15)}'::int4multirange),
                 (3, '{[20,30)}'::int4multirange - '{[22,24)}'::int4multirange)"#, &[]).unwrap();
        },
        |engine| {
            engine
                .sql(
                    "ALTER TYPE saved_bounds ALTER ATTRIBUTE r TYPE saved_span,
                                     ALTER ATTRIBUTE m TYPE nummultirange;
             CREATE OR REPLACE FUNCTION saved_span(numeric,numeric) RETURNS saved_span
                 LANGUAGE sql AS 'SELECT ''empty''::saved_span';
             CREATE OR REPLACE FUNCTION prunable_spans() RETURNS prunable_spans
                 LANGUAGE sql AS 'SELECT ''{}''::prunable_spans';
             DROP FUNCTION prunable_spans();
             UPDATE spans SET span = span - '{[3,6)}'::int4multirange WHERE id = 1;
             DELETE FROM spans WHERE id = 2;
             INSERT INTO spans VALUES (4, '{[4,8)}'::int4multirange * '{[5,9)}'::int4multirange)",
                    &[],
                )
                .unwrap();
        },
        |engine: &Engine| {
            engine
            .sql(
                "SELECT id, span::text AS stored,
                        (span * '{[2,25)}'::int4multirange)::text AS intersection,
                        ((v).r * (v).r)::text AS saved_r, pg_typeof((v).r * (v).r)::text AS r_type,
                        ((v).m + (v).m)::text AS saved_m, pg_typeof((v).m + (v).m)::text AS m_type,
                        to_regprocedure('prunable_spans()') IS NOT NULL AS has_prunable_constructor,
                        saved_span(1.25,4.50)::text AS bounds,
                        saved_span(1.25,4.50,'[]')::text AS flags,
                        saved_spans()::text AS zero_members,
                        saved_spans('[1,3]'::saved_span)::text AS one_member,
                        saved_spans(VARIADIC ARRAY['[1,3]'::saved_span,'[5,7]'::saved_span])::text AS members
                 FROM spans CROSS JOIN retained_bounds ORDER BY id",
                &[],
            )
            .unwrap()
            .rows
        },
    );
    assert_ne!(initial, changed);
    for (rows, r_type, m_type, bounds, has_prunable) in [
        (&initial, "numrange", "saved_spans", "[1.25,4.50)", true),
        (&changed, "saved_span", "nummultirange", "empty", false),
    ] {
        assert_eq!(rows[0]["saved_r"], Value::Str("[1.25,4.50]".into()));
        assert_eq!(rows[0]["saved_m"], Value::Str("{[1.25,4.50]}".into()));
        assert_eq!(rows[0]["r_type"], Value::Str(r_type.into()));
        assert_eq!(rows[0]["m_type"], Value::Str(m_type.into()));
        assert_eq!(
            rows[0]["has_prunable_constructor"],
            Value::Bool(has_prunable)
        );
        for (column, expected) in [
            ("bounds", bounds),
            ("flags", "[1.25,4.50]"),
            ("zero_members", "{}"),
            ("one_member", "{[1,3]}"),
            ("members", "{[1,3],[5,7]}"),
        ] {
            assert_eq!(rows[0][column], Value::Str(expected.into()), "{column}");
        }
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn public_restore_uses_the_requested_window_for_catalog_validation(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let repository = repository(&directory.path().join("repository"));
    let source = provider.open(&directory.path().join("source"));
    source
        .sql(
            "CREATE TABLE items(id integer PRIMARY KEY, parent integer REFERENCES items(id)); INSERT INTO items VALUES (7, 7)",
            &[],
        )
        .unwrap();
    let root = capture(&source, &repository, None);
    drop(source);

    let calls = [1, 64].map(|window| {
        let path = directory.path().join(format!("target-{window}"));
        let control = StorageReadControl::with_limit(32 << 20);
        let mut job = Engine::new()
            .begin_restore(
                &repository,
                root.backup(),
                destination(provider, &path),
                RestoreOptions::new(32 << 20, 8 << 20),
                &control,
            )
            .unwrap();
        while job.phase() == RestorePhase::Reading {
            job.advance(16 << 10).unwrap();
        }
        let mut calls = 0;
        while job.phase() == RestorePhase::Validating {
            job.advance(window).unwrap();
            calls += 1;
        }
        assert_eq!(job.phase(), RestorePhase::Prepared);
        assert!(!path.exists());
        let engine = job.publish().unwrap();
        assert_eq!(
            engine.sql("SELECT parent FROM items", &[]).unwrap().rows[0]["parent"],
            Value::Int(7)
        );
        drop((engine, job));
        assert_eq!(control.memory().used(), 0);
        calls
    });
    assert!(
        calls[0] > 2 * calls[1],
        "validation calls at 1 and 64 steps: {calls:?}"
    );
}
