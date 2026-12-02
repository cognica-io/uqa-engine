//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The repository fixture was captured by the published 0.7.0 CLI. It contains a full snapshot of an indexed, analyzed table, an unchanged incremental, a child after updating, deleting and inserting rows and analyzing again, and an independent full snapshot of the child state.

use super::{
    begin, capture, prepare, BackupId, BackupLimits, BackupRoot, LocalRepository, Protection,
    RestoredEngine, StorageReadControl, Value,
};
use uqa_storage::TupleLocation;

fn restore(
    repository: &LocalRepository,
    root: BackupRoot,
    control: &StorageReadControl,
) -> RestoredEngine {
    let mut job = begin(repository, root, control);
    prepare(&mut job);
    job.publish().unwrap()
}

#[test]
fn released_memory_full_and_incremental_backups_restore_writable_versioned_rows_and_statistics() {
    let directory = tempfile::tempdir().unwrap();
    tar::Archive::new(include_bytes!("memory-0.7.0.tar").as_slice())
        .unpack(directory.path())
        .unwrap();
    let control = StorageReadControl::with_limit(128 << 20);
    let repo = LocalRepository::open(
        directory.path().join("archive"),
        Protection::Plaintext,
        BackupLimits::default(),
        &control,
    )
    .unwrap();
    let original = [(1, 11, 3), (2, 22, 3), (3, 33, 3)];
    let changed = [(1, 12, 4), (2, 22, 3), (7, 77, 5)];
    for (id, expected) in [
        (0x051b_594f_c244_c29f_6a5c_e120_25e2_34b4_u128, &original),
        (0xb148_74e0_d383_e882_916b_a9f8_734e_c4a7_u128, &original),
        (0x53d7_462f_8480_4a9f_b0e2_1200_3a5a_6b7f_u128, &changed),
        (0x3e0d_87de_bca5_6faf_c5de_a826_fcaf_1152_u128, &changed),
    ] {
        let id = BackupId::from_bytes(id.to_be_bytes()).unwrap();
        let root = repo.open_backup(id, &control).unwrap().root();
        let db = restore(&repo, root, &control);
        db.sql("BEGIN READ ONLY", &[]).unwrap();
        let result = db
            .sql("SELECT id, value FROM located ORDER BY id", &[])
            .unwrap();
        assert_eq!(result.rows.len(), expected.len());
        for (index, (row, &(doc, value, xmin))) in result.rows.iter().zip(expected).enumerate() {
            assert_eq!(row["id"], Value::Int(i64::try_from(doc).unwrap()));
            assert_eq!(row["value"], Value::Int(value));
            let metadata = db
                .get_query_document_metadata("located", doc)
                .unwrap()
                .unwrap();
            assert_eq!(metadata.tuple_xmin(), Some(xmin));
            assert_eq!(
                metadata.tuple_location(),
                TupleLocation::new(0, u16::try_from(index + 1).unwrap())
            );
        }
        let statistics = db.column_stats("located").unwrap();
        let values = &statistics["value"];
        assert_eq!(values.row_count, 3);
        assert_eq!(values.min_value, Some(Value::Int(expected[0].1)));
        assert_eq!(values.max_value, Some(Value::Int(expected[2].1)));
        assert_eq!(
            db.sql(
                "SELECT indexname FROM pg_indexes WHERE indexname = 'located_value'",
                &[]
            )
            .unwrap()
            .rows
            .len(),
            1
        );
        db.sql("COMMIT; INSERT INTO located VALUES (10, 100)", &[])
            .unwrap();
        let next = db
            .get_query_document_metadata("located", 10)
            .unwrap()
            .unwrap()
            .tuple_location()
            .unwrap();
        assert!(next > TupleLocation::new(0, 3).unwrap());

        // A current-format full and its incremental preserve the migrated locations on a second restore.
        let full = capture(&db, &repo, None);
        db.sql("UPDATE located SET value=101 WHERE id=10", &[])
            .unwrap();
        let child = capture(&db, &repo, Some(full.backup()));
        for (new_root, value) in [(full, 100), (child, 101)] {
            let reopened = restore(&repo, new_root, &control);
            let rows = reopened
                .sql("SELECT value FROM located WHERE id = 10", &[])
                .unwrap()
                .rows;
            assert_eq!(rows[0]["value"], Value::Int(value));
            let location = reopened
                .get_query_document_metadata("located", 10)
                .unwrap()
                .unwrap()
                .tuple_location()
                .unwrap();
            if value == 100 {
                assert_eq!(location, next);
            } else {
                assert!(location > next);
            }
        }
    }
    assert_eq!(control.memory().used(), 0);
}
