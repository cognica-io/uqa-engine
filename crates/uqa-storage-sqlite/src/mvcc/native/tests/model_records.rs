//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::super::model_records::NativeModelCounters;
use super::*;
use std::num::NonZeroU32;
use uqa_storage::{
    model_records::{ModelNamespace, ModelRecordKey, ModelRecordKind, ModelSection},
    mvcc::RecordDeltaLayout,
};

fn section(kind: ModelRecordKind) -> ModelSection {
    ModelSection {
        namespace: ModelNamespace::new([2; 16], [3; 16]).unwrap(),
        section: NonZeroU32::MIN,
        kind,
    }
}

fn encode(
    address: &[u8],
    payload: &[u8],
    control: &StorageReadControl,
) -> Result<NativeRecord, VersionError> {
    encode_for(DatabaseId::from_bytes([1; 16]), address, payload, control)
}

fn encode_for(
    database: DatabaseId,
    address: &[u8],
    payload: &[u8],
    control: &StorageReadControl,
) -> Result<NativeRecord, VersionError> {
    NativeRecord::encode(
        NativeRecordFamily::ModelRecords,
        NativeRecordOwner::Database(database),
        &[ValueRef::Blob(address), ValueRef::Blob(payload)],
        control,
    )
}

#[test]
fn addresses_preserve_binary_order_and_distinguish_the_storage_generation() {
    let control = StorageReadControl::with_limit(1 << 18);
    let part = section(ModelRecordKind::Data);
    let prefix = ModelRecordKey::key(part, &[], &control).unwrap();
    let identity = NativeRecordIdentity::new(
        NativeRecordFamily::ModelRecords,
        NativeRecordOwner::Database(DatabaseId::from_bytes([1; 16])),
    )
    .unwrap();
    let physical = identity.encode_blob_prefix(&prefix, &control).unwrap();
    let mut previous = None::<NativeRecord>;
    for suffix in [
        &[][..],
        &[0],
        &[0, 0],
        &[0, 255],
        &[1],
        &[255, 0],
        &[255, 255],
    ] {
        let key = ModelRecordKey::key(part, suffix, &control).unwrap();
        let record = encode(&key, suffix, &control).unwrap();
        assert!(record.key().starts_with(&physical));
        if let Some(prior) = previous {
            assert!(prior.key() < record.key());
            assert!(decode_record(prior.key(), record.row(), &control).is_err());
        }
        let (_, values) = decode_record(record.key(), record.row(), &control).unwrap();
        assert_eq!(values[1], ValueRef::Blob(suffix));
        assert!(NativeModelCounters
            .decode(record.key(), record.row(), &control)
            .is_err());
        previous = Some(record);
    }
    for other in [
        ModelSection {
            namespace: ModelNamespace::new([2; 16], [4; 16]).unwrap(),
            ..part
        },
        ModelSection {
            namespace: ModelNamespace::new([5; 16], [3; 16]).unwrap(),
            ..part
        },
        ModelSection {
            section: NonZeroU32::MAX,
            ..part
        },
        section(ModelRecordKind::Counter),
    ] {
        let key = ModelRecordKey::key(other, &[], &control).unwrap();
        assert!(!encode(&key, &[0; 8], &control)
            .unwrap()
            .key()
            .starts_with(&physical));
    }
}

#[test]
fn counter_rebase_preserves_the_native_address_and_checks_encoding() {
    let control = StorageReadControl::with_limit(1 << 18);
    let address = ModelRecordKey::key(
        section(ModelRecordKind::Counter),
        b"count\x00\xff",
        &control,
    )
    .unwrap();
    let record = encode(&address, &42_i64.to_be_bytes(), &control).unwrap();
    assert_eq!(
        NativeModelCounters
            .decode(record.key(), record.row(), &control)
            .unwrap(),
        42
    );
    for n in [i64::MIN, -1, 0, i64::MAX] {
        let updated = NativeModelCounters
            .encode(record.key(), record.row(), &n, &control)
            .unwrap();
        assert_eq!(
            NativeModelCounters
                .decode(record.key(), &updated, &control)
                .unwrap(),
            n
        );
        assert_eq!(
            encode(&address, &n.to_be_bytes(), &control).unwrap().row(),
            &updated[..]
        );
    }
    assert!(encode(&address, &[0; 7], &control).is_err());
    assert!(encode(&address, &[0; 9], &control).is_err());
    assert!(encode(b"", &[0; 8], &control).is_err());
}

#[rstest::rstest]
#[case::plain(0)]
#[case::encrypted(1)]
#[case::compressed(2)]
#[case::compressed_encrypted(3)]
fn a_lost_reply_cannot_publish_part_of_a_generation_change(#[case] mode: usize) {
    use super::{
        materialization::{assert_materialized, records},
        persistence::connection,
    };
    use crate::SQLiteRecordStore;
    use std::sync::Arc;
    use uqa_storage::{
        key_value::conformance::CommitFaults,
        mvcc::{
            CommitFailure, CommitStatus, PreparedRecordCommit, RecordWrite, VersionedPersistence,
        },
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("model-receipt.db");
    let control = StorageReadControl::with_limit(1 << 24);
    let initial = connection(&path, mode);
    Catalog::open(initial.clone()).unwrap();
    let store = SQLiteRecordStore::for_native(&initial, &control).unwrap();
    let owner = store.native_namespace().unwrap();
    let build = |part: ModelSection, payload: &[u8]| {
        let address = ModelRecordKey::key(part, b"sample", &control).unwrap();
        encode_for(owner, &address, payload, &control).unwrap()
    };
    let data = section(ModelRecordKind::Data);
    let old = build(data, b"original");
    let first = store.allocate_transaction(&control).unwrap();
    let before = store
        .commit(
            first,
            &PreparedRecordCommit::new(&[old.write(None)], &control).unwrap(),
            &control,
        )
        .unwrap();
    let next = ModelSection {
        namespace: ModelNamespace::new(data.namespace.object(), [4; 16]).unwrap(),
        ..data
    };
    let changed = build(next, b"upgraded");
    let count = build(
        ModelSection {
            kind: ModelRecordKind::Counter,
            section: NonZeroU32::MAX,
            ..next
        },
        &1_i64.to_be_bytes(),
    );
    let batch = PreparedRecordCommit::new(
        &[
            RecordWrite {
                key: old.key(),
                expected: Some(before.sequence),
                value: None,
            },
            changed.write(None),
            count.write(None),
        ],
        &control,
    )
    .unwrap();
    let transaction = store.allocate_transaction(&control).unwrap();
    let faults = CommitFaults::new(Arc::new(store));
    faults.lose_next_commit_reply();
    assert!(
        matches!(faults.commit(transaction,&batch,&control),Err(CommitFailure::Indeterminate{transaction:lost,..}) if lost==transaction)
    );
    drop(faults);
    drop(initial);
    let reopened = connection(&path, mode);
    let store = SQLiteRecordStore::for_native(&reopened, &control).unwrap();
    let status = store.commit_status(transaction, &control).unwrap();
    let CommitStatus::Committed(receipt) = status else {
        panic!("{status:?}")
    };
    assert_eq!(receipt.transaction, transaction);
    assert_eq!(
        store.commit(transaction, &batch, &control).unwrap(),
        receipt
    );
    assert_eq!(
        records(
            &reopened,
            &store,
            NativeRecordFamily::ModelRecords,
            &control
        )
        .len(),
        2
    );
    for row in [changed, count] {
        assert_materialized(&reopened, &store, &row, &control);
    }
    assert!(store
        .snapshot(&control)
        .unwrap()
        .get(old.key(), &control)
        .unwrap()
        .is_none_or(|row| row.value().is_none()));
}
