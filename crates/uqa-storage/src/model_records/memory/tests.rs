//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::model_records::{ModelChange, ModelEdit, ModelRecordKind, ModelSection};
use std::num::NonZeroU32;

fn section() -> ModelSection {
    ModelSection {
        namespace: ModelNamespace::new([91; 16], [75; 16]).unwrap(),
        section: NonZeroU32::MIN,
        kind: ModelRecordKind::Data,
    }
}
fn edit<'a>(key: &'a [u8], before: Option<&'a [u8]>, after: Option<&'a [u8]>) -> ModelChange<'a> {
    ModelChange {
        section: section().section,
        key,
        edit: ModelEdit::Replace {
            expected: before,
            replacement: after,
        },
    }
}
fn visible(db: &MemoryModelRecords) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut rows = vec![];
    let request = ModelRead {
        section: section(),
        start: Bound::Unbounded,
        end: Bound::Unbounded,
        limit: NonZeroU32::MAX,
    };
    db.visit(
        request,
        &StorageReadControl::with_limit(1 << 16),
        &mut |key, value| {
            rows.push((key.to_vec(), value.to_vec()));
            Ok(true)
        },
    )
    .unwrap();
    rows
}
fn bytes(root: &CapturedModelRecords) -> Vec<u8> {
    let control = StorageReadControl::with_limit(4096);
    let mut reader = root.image_reader(&control).unwrap();
    let mut out = Vec::new();
    let mut part = [0; 7];
    loop {
        let count = reader.read(&mut part).unwrap();
        if count == 0 {
            break;
        }
        out.extend_from_slice(&part[..count]);
    }
    out
}

#[test]
fn binary_images_keep_the_captured_root_while_writes_and_retirement_proceed() {
    let control = StorageReadControl::with_limit(1 << 20);
    let capture = StorageReadControl::with_limit(1 << 20);
    let mut records = MemoryModelRecords::new(control.memory());
    let owner = section().namespace;
    let key = b"\x00\xff";
    let payload = b"\xff\x80\0";
    records
        .apply(
            owner,
            ModelWrite::Stage(&[edit(key, None, Some(payload)), edit(b"", None, Some(b""))]),
            &control,
        )
        .unwrap();
    let earlier = records.clone();
    let image = records.capture(&capture).unwrap();
    records
        .apply(
            owner,
            ModelWrite::Stage(&[
                edit(key, Some(payload), Some(b"new")),
                edit(b"", Some(b""), None),
            ]),
            &control,
        )
        .unwrap();
    assert_eq!(visible(&records), vec![(key.to_vec(), b"new".to_vec())]);
    records.apply(owner, ModelWrite::Retire, &control).unwrap();
    assert!(visible(&records).is_empty());
    let mut stream = bytes(&image);
    let decoded = MemoryModelRecords::read_image(&mut stream.as_slice(), &control).unwrap();
    assert_eq!(visible(&decoded), visible(&earlier));
    assert_eq!(
        visible(&decoded),
        vec![(vec![], vec![]), (key.to_vec(), payload.to_vec())]
    );
    assert_eq!(bytes(&decoded.capture(&control).unwrap()), stream);
    drop(image);
    assert_eq!(capture.memory().used(), 0);
    let start = stream
        .windows(ModelRecordKey::PREFIX.len())
        .position(|v| v == ModelRecordKey::PREFIX)
        .unwrap();
    stream[start] ^= 1;
    assert!(MemoryModelRecords::read_image(&mut stream.as_slice(), &control).is_err());
    drop((records, earlier, decoded));
    assert_eq!(control.memory().used(), 0);
}

#[test]
fn refusal_during_staging_preserves_old_keys_and_releases_the_candidate() {
    let control = StorageReadControl::with_limit(1 << 16);
    let source = StorageReadControl::with_limit(1 << 13);
    let mut db = MemoryModelRecords::new(source.memory());
    let owner = section().namespace;
    db.apply(
        owner,
        ModelWrite::Stage(&[edit(b"a", None, Some(b"original"))]),
        &control,
    )
    .unwrap();
    let retained = source.memory().used();
    let large = vec![3; 1 << 14];
    for last in [
        edit(b"b", None, Some(&large)),
        edit(b"a", Some(b"stale"), None),
    ] {
        let request = [edit(b"a", Some(b"original"), Some(b"new")), last];
        assert!(db
            .apply(owner, ModelWrite::Stage(&request), &control)
            .is_err());
        assert_eq!(visible(&db), vec![(b"a".to_vec(), b"original".to_vec())]);
        assert_eq!(source.memory().used(), retained);
        assert_eq!(control.memory().used(), 0);
    }
}
