//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{
    begin, capture, prepare, repository, BackupRoot, Engine, LocalRepository, RestoredEngine,
    StorageReadControl, Value,
};
use uqa_storage::{DocumentMetadata, TupleLocation};

fn restore(
    repository: &LocalRepository,
    root: BackupRoot,
    control: &StorageReadControl,
) -> RestoredEngine {
    let mut job = begin(repository, root, control);
    prepare(&mut job);
    job.publish().unwrap()
}

fn versions(engine: &Engine, rows: [(u64, i64); 3]) -> [(u64, i64, DocumentMetadata); 3] {
    rows.map(|(id, value)| {
        let metadata = engine
            .get_query_document_metadata("located", id)
            .unwrap()
            .unwrap();
        assert!(metadata.tuple_xmin().is_some() && metadata.tuple_location().is_some());
        (id, value, metadata)
    })
}

#[test]
fn memory_backups_restore_writable_versioned_rows_and_statistics() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(&directory.path().join("archive"));
    let control = StorageReadControl::with_limit(128 << 20);
    let source = Engine::new();
    source
        .sql(
            "CREATE TABLE located(id integer PRIMARY KEY, value integer);
        CREATE INDEX located_value ON located(value);
        INSERT INTO located VALUES (1,11), (2,22), (3,33); ANALYZE located",
            &[],
        )
        .unwrap();
    let original = versions(&source, [(1, 11), (2, 22), (3, 33)]);
    let parent = capture(&source, &repo, None);
    let unchanged = capture(&source, &repo, Some(parent.backup()));
    source
        .sql(
            "UPDATE located SET value=12 WHERE id=1; DELETE FROM located WHERE id=3;
        INSERT INTO located VALUES (7,77); ANALYZE located",
            &[],
        )
        .unwrap();
    let changed = versions(&source, [(1, 12), (2, 22), (7, 77)]);
    assert_ne!(
        original[0].2.tuple_location(),
        changed[0].2.tuple_location()
    );
    assert_eq!(original[1].2, changed[1].2);
    let child = capture(&source, &repo, Some(unchanged.backup()));
    let independent = capture(&source, &repo, None);
    drop(source);
    for (root, expected) in [
        (parent, &original),
        (unchanged, &original),
        (child, &changed),
        (independent, &changed),
    ] {
        let db = restore(&repo, root, &control);
        db.sql("BEGIN READ ONLY", &[]).unwrap();
        let result = db
            .sql("SELECT id, value FROM located ORDER BY id", &[])
            .unwrap();
        assert_eq!(result.rows.len(), expected.len());
        for (row, &(doc, value, metadata)) in result.rows.iter().zip(expected) {
            assert_eq!(row["id"], Value::Int(i64::try_from(doc).unwrap()));
            assert_eq!(row["value"], Value::Int(value));
            assert_eq!(
                db.get_query_document_metadata("located", doc).unwrap(),
                Some(metadata)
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
        assert!(expected
            .iter()
            .all(|(_, _, row)| next > row.tuple_location().unwrap()));

        verify_recaptured_update(&db, &repo, &control, next);
    }
    assert_eq!(control.memory().used(), 0);
}

fn verify_recaptured_update(
    db: &Engine,
    repo: &LocalRepository,
    control: &StorageReadControl,
    original: TupleLocation,
) {
    let full = capture(db, repo, None);
    db.sql("UPDATE located SET value=101 WHERE id=10", &[])
        .unwrap();
    let updated = db
        .get_query_document_metadata("located", 10)
        .unwrap()
        .unwrap()
        .tuple_location()
        .unwrap();
    assert!(updated > original);
    let child = capture(db, repo, Some(full.backup()));
    for (root, value, location) in [(full, 100, original), (child, 101, updated)] {
        let restored = restore(repo, root, control);
        let rows = restored
            .sql("SELECT value FROM located WHERE id = 10", &[])
            .unwrap()
            .rows;
        assert_eq!(rows[0]["value"], Value::Int(value));
        assert_eq!(
            restored
                .get_query_document_metadata("located", 10)
                .unwrap()
                .unwrap()
                .tuple_location(),
            Some(location)
        );
    }
}
