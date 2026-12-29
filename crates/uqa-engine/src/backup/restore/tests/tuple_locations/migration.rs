//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::super::providers::compare_source_restores;
use super::{document, location, metadata, DocumentMetadata, Provider, StoredDocument};
use std::collections::BTreeMap;

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn open_assigns_missing_locations_before_full_and_incremental_backup(#[case] provider: Provider) {
    let header = DocumentMetadata::with_tuple_xmin(42).with_tuple_command_id(5);
    let (original, changed) = compare_source_restores(
        provider,
        |path| {
            let source = provider.open(path);
            source
                .sql("CREATE TABLE located(value integer)", &[])
                .unwrap();
            source.add_document("located", 11, document(11)).unwrap();
            let existing = location(&source, 11);
            source.sql("BEGIN", &[]).unwrap();
            source.prepare_explicit_transaction_writer().unwrap();
            for (id, value) in [(7, 7), (3, 3)] {
                source
                    .require_table("located")
                    .unwrap()
                    .document_store
                    .write()
                    .put_stored(id, StoredDocument::with_metadata(document(value), header))
                    .unwrap();
            }
            source
                .storage
                .catalog
                .as_ref()
                .unwrap()
                .delete_metadata("uqa.storage.tuple_locations")
                .unwrap();
            source.sql("COMMIT", &[]).unwrap();
            drop(source);

            let reopened = provider.open(path);
            assert_eq!(location(&reopened, 11), existing);
            let first = location(&reopened, 3);
            let second = location(&reopened, 7);
            assert!(existing < first && first < second);
            // get_document projects xmin. Compare raw fields and version metadata separately.
            for (id, assigned, value) in [(3, first, 3), (7, second, 7)] {
                assert_eq!(
                    metadata(&reopened, id),
                    Some(header.with_tuple_location(assigned))
                );
                assert_eq!(
                    reopened.get_raw_live_document("located", id).unwrap(),
                    Some(document(value))
                );
            }
            drop(reopened);
            let warm = provider.open(path);
            assert_eq!(location(&warm, 3), first);
            assert_eq!(location(&warm, 7), second);
            warm
        },
        |db| {
            let last = location(db, 7);
            db.add_document("located", 14, document(14)).unwrap();
            assert!(location(db, 14) > last);
            db.delete_document("located", 7).unwrap();
            assert!(db
                .update_document_fields("located", 11, document(12), BTreeMap::new())
                .unwrap());
        },
        |db| {
            [3, 7, 11, 14].map(|id| {
                (
                    metadata(db, id),
                    db.get_raw_live_document("located", id).unwrap(),
                )
            })
        },
    );
    assert_eq!(original[0], changed[0]);
    assert_eq!(changed[1], (None, None));
    assert_eq!(changed[2].1, Some(document(12)));
    assert_eq!(changed[3].1, Some(document(14)));
}
