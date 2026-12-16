//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Exercise the database-owned model record adapter on the same session
//! as an ordinary SQL write. No callback is needed on the restore path.

use super::{compare_live_and_restored, execute, Engine, Provider};
use std::{num::NonZeroU32, ops::Bound};
use uqa_storage::{
    model_records::{
        decode_counter, ModelChange, ModelEdit, ModelNamespace, ModelRead, ModelRecordKind,
        ModelSection, ModelWrite,
    },
    read_control::StorageReadControl,
};

fn owner() -> ModelNamespace {
    ModelNamespace::new([41; 16], [59; 16]).unwrap()
}
fn change<'a>(
    key: &'a [u8],
    expected: Option<&'a [u8]>,
    replacement: Option<&'a [u8]>,
) -> ModelChange<'a> {
    ModelChange {
        section: NonZeroU32::MIN,
        key,
        edit: ModelEdit::Replace {
            expected,
            replacement,
        },
    }
}
fn count(delta: i64) -> ModelChange<'static> {
    ModelChange {
        section: NonZeroU32::MAX,
        key: b"total",
        edit: ModelEdit::Add(delta),
    }
}

fn apply(db: &Engine, write: ModelWrite<'_>) {
    let control = StorageReadControl::with_limit(1 << 20);
    if let Some(session) = &db.storage.backend {
        session
            .model_store()
            .unwrap()
            .apply(owner(), write, &control)
            .unwrap();
    } else {
        db.durable
            .model_records
            .write()
            .apply(owner(), write, &control)
            .unwrap();
    }
}

type Rows = Vec<(Vec<u8>, Vec<u8>)>;

fn scan(db: &Engine, section: NonZeroU32, kind: ModelRecordKind) -> Rows {
    scan_instance(db, owner(), section, kind)
}

pub(super) fn scan_instance(
    db: &Engine,
    namespace: ModelNamespace,
    section: NonZeroU32,
    kind: ModelRecordKind,
) -> Rows {
    let control = StorageReadControl::with_limit(1 << 20);
    let request = ModelRead {
        section: ModelSection {
            namespace,
            section,
            kind,
        },
        start: Bound::Unbounded,
        end: Bound::Unbounded,
        limit: NonZeroU32::MAX,
    };
    let mut out = Vec::new();
    let mut read = |key: &[u8], value: &[u8]| {
        out.push((key.to_owned(), value.to_owned()));
        Ok(true)
    };
    if let Some(session) = &db.storage.backend {
        session
            .model_store()
            .unwrap()
            .visit(request, &control, &mut read)
            .unwrap();
    } else {
        db.durable
            .model_records
            .read()
            .visit(request, &control, &mut read)
            .unwrap();
    }
    out
}

fn observe(db: &Engine) -> (Rows, i64) {
    let rows = scan(db, NonZeroU32::MIN, ModelRecordKind::Data);
    let totals = scan(db, NonZeroU32::MAX, ModelRecordKind::Counter);
    assert_eq!(totals.len(), 1);
    assert_eq!(totals[0].0, b"total");
    (rows, decode_counter(&totals[0].1).unwrap())
}

#[rstest::rstest]
fn model_records_and_counters_survive_every_backup_cut(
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
            execute(
                &db,
                "CREATE TABLE samples(stamp int);BEGIN; INSERT INTO samples VALUES (1)",
            );
            apply(
                &db,
                ModelWrite::Stage(&[
                    change(b"", None, Some(b"stable")),
                    change(b"a\0", None, Some(b"before")),
                    change(b"b", None, Some(b"deleted")),
                    count(3),
                ]),
            );
            execute(&db, "COMMIT");
            (db, ())
        },
        |db| {
            execute(
                db,
                "BEGIN; UPDATE samples SET stamp=2; SAVEPOINT checkpoint",
            );
            apply(db, ModelWrite::Retire);
            assert!(scan(db, NonZeroU32::MIN, ModelRecordKind::Data).is_empty());
            execute(db, "ROLLBACK TO checkpoint");
            assert_eq!(observe(db).1, 3);
            apply(
                db,
                ModelWrite::Stage(&[
                    change(b"a\0", Some(b"before"), Some(b"after")),
                    change(b"b", Some(b"deleted"), None),
                    change(b"\xff", None, Some(b"\xff\x00")),
                    change(b"c", None, Some(b"")),
                    count(1),
                ]),
            );
            execute(db, "COMMIT");
        },
        |db, _| observe(db),
    );
    assert_eq!(before.1, 3);
    assert_eq!(after.1, 4);
    assert_eq!(
        before.0,
        [
            (vec![], b"stable".to_vec()),
            (b"a\0".to_vec(), b"before".to_vec()),
            (b"b".to_vec(), b"deleted".to_vec())
        ]
    );
    assert_eq!(
        after.0,
        [
            (vec![], b"stable".to_vec()),
            (b"a\0".to_vec(), b"after".to_vec()),
            (b"c".to_vec(), vec![]),
            (vec![255], vec![255, 0])
        ]
    );
}
