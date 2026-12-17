//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A producer evaluates a preview once. Commit may change only its physical
//! base. Tests below also pin private readers and exercise receipt recovery.
use super::*;
use std::num::NonZeroU32;
use uqa_storage::model_records::{
    add_counter, decode_counter, ModelNamespace, ModelRecordKey, ModelRecordKind, ModelSection,
};

fn section(kind: ModelRecordKind) -> ModelSection {
    ModelSection {
        namespace: ModelNamespace::new([1; 16], [2; 16]).unwrap(),
        section: NonZeroU32::MIN,
        kind,
    }
}

fn key(store: &VersionedKeyValueStore) -> Vec<u8> {
    ModelRecordKey::key(
        section(ModelRecordKind::Counter),
        b"count",
        &store.retention_control(),
    )
    .unwrap()
    .to_vec()
}

fn read(store: &VersionedKeyValueStore, key: &[u8]) -> Option<i64> {
    store
        .get(key)
        .unwrap()
        .map(|bytes| decode_counter(&bytes).unwrap())
}

fn add(store: &VersionedKeyValueStore, key: &[u8], delta: i64) {
    let preview = add_counter(store.get(key).unwrap().as_deref(), delta).unwrap();
    store
        .with_mutation(&mut |_, batch| batch.replace_model_counter(key, &preview.to_be_bytes()))
        .unwrap();
}

#[test]
fn framed_suffix_preserves_binary_order_and_isolates_each_owner() {
    let store = Persistence::new().session(1 << 20);
    let control = store.retention_control();
    let owner = section(ModelRecordKind::Data);
    let keys: [&[u8]; 5] = [b"", b"\0", b"\0\xff", b"a", b"\xff"];
    let prefix = ModelRecordKey::key(owner, &[], &control).unwrap();
    for n in 0..prefix.len() {
        assert!(ModelRecordKey::address(&prefix[..n]).is_err());
    }
    let mut previous = None;
    for suffix in keys {
        let record = ModelRecordKey::key(owner, suffix, &control).unwrap();
        assert_eq!(ModelRecordKey::address(&record).unwrap(), (owner, suffix));
        assert!(record.starts_with(&prefix));
        if let Some(last) = previous {
            assert!(last < record.to_vec());
        }
        previous = Some(record.to_vec());
    }
    for other in [
        ModelSection {
            namespace: ModelNamespace::new([2; 16], [2; 16]).unwrap(),
            ..owner
        },
        ModelSection {
            namespace: ModelNamespace::new([1; 16], [3; 16]).unwrap(),
            ..owner
        },
        ModelSection {
            section: NonZeroU32::MAX,
            ..owner
        },
        section(ModelRecordKind::Counter),
    ] {
        let record = ModelRecordKey::key(other, b"a", &control).unwrap();
        assert!(!record.starts_with(&prefix));
    }
    assert!(ModelNamespace::new([0; 16], [2; 16]).is_err());
    assert!(ModelNamespace::new([1; 16], [0; 16]).is_err());
}

#[test]
fn two_entity_writers_share_a_counter_in_both_publication_orders() {
    for reverse in [true, false] {
        let persistence = Persistence::new();
        let left = persistence.session(1 << 20);
        let right = persistence.session(1 << 20);
        let count = key(&left);
        for (writer, suffix, n) in [
            (&left, b"left".as_slice(), 3),
            (&right, b"right".as_slice(), 5),
        ] {
            writer.begin_transaction().unwrap();
            let entity = ModelRecordKey::key(
                section(ModelRecordKind::Data),
                suffix,
                &writer.retention_control(),
            )
            .unwrap();
            writer.put(&entity, suffix).unwrap();
            add(writer, &count, n);
            assert_eq!(read(writer, &count), Some(n));
        }
        let (first, last) = if reverse {
            (&right, &left)
        } else {
            (&left, &right)
        };
        first.commit_transaction().unwrap();
        last.commit_transaction().unwrap();
        assert_eq!(read(first, &count), Some(8));
        let prefix = ModelRecordKey::key(
            section(ModelRecordKind::Data),
            b"",
            &left.retention_control(),
        )
        .unwrap();
        assert_eq!(right.scan_prefix(&prefix).unwrap().len(), 2);
    }
}

#[test]
fn command_refresh_savepoint_and_old_reader_see_their_own_counts() {
    let persistence = Persistence::new();
    let left = persistence.session(1 << 20);
    let right = persistence.session(1 << 20);
    let count = key(&left);
    left.begin_transaction().unwrap();
    add(&left, &count, 3);
    let snapshot = left.record_snapshot().unwrap();
    add(&right, &count, 2);
    left.refresh_transaction_snapshot(left.retention_control().cancellation())
        .unwrap();
    assert_eq!(read(&left, &count), Some(5));
    left.savepoint("changes").unwrap();
    add(&left, &count, -4);
    assert_eq!(read(&left, &count), Some(1));
    left.rollback_to_savepoint("changes").unwrap();
    assert_eq!(read(&left, &count), Some(5));
    add(&right, &count, 7);
    left.commit_transaction().unwrap();
    assert_eq!(read(&right, &count), Some(12));
    let old = snapshot
        .get(&count, &left.retention_control())
        .unwrap()
        .unwrap();
    assert_eq!(decode_counter(old.value().unwrap()).unwrap(), 3);
    drop(old);
    drop(snapshot);
    assert_eq!(left.retention_control().memory().used(), 0);
}

#[test]
fn a_rejected_writer_or_missing_receipt_never_reapplies_the_delta() {
    for failure in [CommitFault::ConcurrentCommit, CommitFault::LoseReply] {
        let persistence = Persistence::new();
        let a = persistence.session(1 << 20);
        let b = persistence.session(1 << 20);
        let count = key(&a);
        a.begin_transaction().unwrap();
        add(&a, &count, 3);
        add(&b, &count, 2);
        persistence.state.lock().commit_fault = failure;
        if failure == CommitFault::LoseReply {
            assert!(a.commit_transaction().is_err());
            assert!(a.pending_commit().is_some());
        }
        a.commit_transaction().unwrap();
        assert_eq!(read(&b, &count), Some(5));
    }
}

#[test]
fn malformed_typed_edits_and_tombstones_cannot_resurrect_owners() {
    let persistence = Persistence::new();
    let a = persistence.session(1 << 20);
    let b = persistence.session(1 << 20);
    let count = key(&a);
    let other = ModelRecordKey::key(
        section(ModelRecordKind::Data),
        b"other",
        &a.retention_control(),
    )
    .unwrap();
    for (target, value) in [
        (&count[..], b"!".as_slice()),
        (&other[..], &1i64.to_be_bytes()),
        (b"arbitrary".as_slice(), &1i64.to_be_bytes()),
    ] {
        a.begin_transaction().unwrap();
        a.with_mutation(&mut |_, batch| batch.replace_model_counter(target, value))
            .unwrap();
        assert!(a.commit_transaction().is_err());
        a.rollback_transaction().unwrap();
        assert!(b.get(target).unwrap().is_none());
    }
    add(&b, &count, 1);
    a.begin_transaction().unwrap();
    add(&a, &count, 3);
    b.delete(&count).unwrap();
    assert!(a.commit_transaction().is_err());
    a.rollback_transaction().unwrap();
    assert!(b.get(&count).unwrap().is_none());
}

#[test]
fn overflowing_a_rebased_count_keeps_the_entire_command_private() {
    for (limit, step) in [(i64::MAX, 1), (i64::MIN, -1)] {
        let persistence = Persistence::new();
        let a = persistence.session(1 << 20);
        let b = persistence.session(1 << 20);
        let count = key(&a);
        a.begin_transaction().unwrap();
        a.put(b"independent", b"private").unwrap();
        add(&a, &count, step);
        add(&b, &count, limit);
        assert!(a.commit_transaction().is_err());
        a.rollback_transaction().unwrap();
        assert_eq!(read(&b, &count), Some(limit));
        assert!(b.get(b"independent").unwrap().is_none());
        assert!(add_counter(Some(&limit.to_be_bytes()), step).is_err());
    }
}

#[test]
fn empty_model_ranges_track_phantoms_at_the_bound_and_only_in_the_read_generation() {
    use std::ops::Bound::{Excluded, Included};
    use uqa_storage::{
        model_records::{ModelChange, ModelEdit, ModelRead, ModelWrite},
        KeyValueStorageBackend, PersistentStorageBackend,
    };
    let primary = section(ModelRecordKind::Data);
    let other = ModelSection {
        namespace: ModelNamespace::new([1; 16], [3; 16]).unwrap(),
        ..primary
    };
    let edge = b"x\0".as_slice();
    for (end, scope, conflicts) in [
        (Included(edge), primary, true),
        (Excluded(edge), primary, false),
        (Included(edge), other, false),
    ] {
        let persistence = Persistence::new();
        let store = || {
            let db = KeyValueStorageBackend::new(Arc::new(persistence.session(1 << 20)));
            db.begin_transaction().unwrap();
            db.serializable_session()
                .unwrap()
                .establish_serializable_snapshot()
                .unwrap();
            db
        };
        let a = store();
        let b = store();
        let control = StorageReadControl::with_limit(1 << 20);
        for (db, section, start, end) in [
            (&a, scope, Included(&b"x"[..]), end),
            (&b, primary, Included(b"y"), Included(b"y")),
        ] {
            db.model_store()
                .unwrap()
                .visit(
                    ModelRead {
                        section,
                        start,
                        end,
                        limit: NonZeroU32::MIN,
                    },
                    &control,
                    &mut |_, _| panic!("expected an empty model section"),
                )
                .unwrap();
        }
        for (db, key) in [(&a, &b"y"[..]), (&b, edge)] {
            db.model_store()
                .unwrap()
                .apply(
                    primary.namespace,
                    ModelWrite::Stage(&[ModelChange {
                        section: primary.section,
                        key,
                        edit: ModelEdit::Replace {
                            expected: None,
                            replacement: Some(b"value"),
                        },
                    }]),
                    &control,
                )
                .unwrap();
        }
        a.commit_transaction().unwrap();
        let outcome = b.commit_transaction();
        if conflicts {
            let error = outcome.unwrap_err();
            assert!(error.to_string().contains("could not serialize"), "{error}");
            b.rollback_transaction().unwrap();
        } else {
            outcome.unwrap();
        }
    }
}
