//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A data image carries row versions independently of the original lock coordinator.

use super::{
    compare_full_and_incremental_restores, DocumentMetadata, Engine, Provider, StoredDocument,
    Value,
};

fn creator(value: &Value) -> u32 {
    let Value::Str(text) = value else {
        panic!("expected xid text, got {value:?}");
    };
    text.parse().unwrap()
}

fn seed(db: &Engine) {
    db.sql(
        "CREATE TABLE items (id text PRIMARY KEY, value int);
            CREATE TABLE others (id int PRIMARY KEY);
            INSERT INTO items VALUES ('keep',1),('update',2),('delete',3)",
        &[],
    )
    .unwrap();
    db.sql("INSERT INTO others SELECT generate_series(1,128)", &[])
        .unwrap();
    db.sql("INSERT INTO others VALUES (129)", &[]).unwrap();
}

fn check_first_write(db: &Engine) -> Vec<u32> {
    let rows = db
        .sql("SELECT xmin::text AS creator FROM items ORDER BY id", &[])
        .unwrap();
    let mut prior: Vec<_> = rows
        .rows
        .iter()
        .map(|row| creator(&row["creator"]))
        .collect();
    let tail = db
        .sql("SELECT xmin::text AS creator FROM others WHERE id=129", &[])
        .unwrap();
    prior.push(creator(&tail.rows[0]["creator"]));
    db.sql("BEGIN", &[]).unwrap();
    let updated = db
        .sql(
            "UPDATE items SET value=value+1 WHERE id='update' RETURNING xmin::text AS creator",
            &[],
        )
        .unwrap();
    let fresh = creator(&updated.rows[0]["creator"]);
    assert!(
        prior.iter().all(|&old| old < fresh),
        "{fresh} follows {prior:?}"
    );
    let removed = db
        .sql("DELETE FROM items WHERE id='delete' RETURNING value", &[])
        .unwrap();
    assert_eq!(removed.rows[0]["value"], Value::Int(3));
    db.sql("ROLLBACK", &[]).unwrap();
    prior
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn live_creators_precede_first_write_after_full_and_incremental_restore(
    #[case] provider: Provider,
) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        seed,
        |db| {
            db.sql(
                "UPDATE items SET value=10 WHERE id='update';
                    DELETE FROM others WHERE id=1;
                    INSERT INTO items VALUES ('added',4)",
                &[],
            )
            .unwrap();
        },
        check_first_write,
    );
    assert_eq!(initial.len() + 1, changed.len());
    assert_eq!(initial.last(), changed.last());
}

// The stored document and physical tuple record must identify the same creator.
fn install_version(db: &Engine, xid: u32) {
    db.sql("BEGIN", &[]).unwrap();
    db.prepare_explicit_transaction_writer().unwrap();
    let table = db.require_table("located").unwrap();
    let location = db.allocate_tuple_location("located", &table).unwrap();
    let header = DocumentMetadata::with_tuple_xmin(xid).with_tuple_location(location);
    db.put_document_version(
        &table,
        table.document_store.write().as_mut(),
        1,
        StoredDocument::with_metadata(super::document(1), header),
        None,
    )
    .unwrap();
    db.note_row_changed("located", 1).unwrap();
    db.sql("COMMIT", &[]).unwrap();
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn portable_restores_seed_the_cursor_from_high_creators(#[case] provider: Provider) {
    use super::super::providers::{compare_live_and_restored, Observation};
    use uqa_sql::catalog::type_metadata::FIRST_TRANSACTION_XID;

    let high = FIRST_TRANSACTION_XID.wrapping_add(i32::MIN.cast_unsigned());
    let (initial, changed) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open(path);
            db.sql("CREATE TABLE located(value integer)", &[]).unwrap();
            install_version(&db, high);
            (db, ())
        },
        |db| {
            db.sql("TRUNCATE located", &[]).unwrap();
            install_version(db, u32::MAX);
        },
        |db, state| {
            let row = db
                .sql("SELECT xmin::text AS creator FROM located", &[])
                .unwrap();
            let prior = creator(&row.rows[0]["creator"]);
            if state == Observation::Restored {
                let result = db
                    .sql(
                        "UPDATE located SET value = value + 1 RETURNING xmin::text AS creator",
                        &[],
                    )
                    .unwrap();
                assert_eq!(
                    creator(&result.rows[0]["creator"]),
                    prior.checked_add(1).unwrap_or(FIRST_TRANSACTION_XID)
                );
            }
            prior
        },
    );
    assert_eq!((initial, changed), (high, u32::MAX));
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn file_copy_without_locks_recovers_creators_without_command_ids(#[case] provider: Provider) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("source");
    let copy = dir.path().join("copy");
    {
        let db = provider.open(&path);
        seed(&db);
        // Earlier headers stored the inserting transaction without its command.
        db.sql("BEGIN", &[]).unwrap();
        db.prepare_explicit_transaction_writer().unwrap();
        let table = db.require_table("items").unwrap();
        {
            let mut store = table.document_store.write();
            for id in store.doc_ids().unwrap() {
                let (fields, old) = store.get_stored(id).unwrap().unwrap().into_parts();
                let header = DocumentMetadata::with_tuple_xmin(old.tuple_xmin().unwrap())
                    .with_tuple_location(old.tuple_location().unwrap());
                store
                    .put_stored(id, StoredDocument::with_metadata(fields, header))
                    .unwrap();
            }
        }
        db.sql("COMMIT", &[]).unwrap();
    }
    std::fs::copy(path, &copy).unwrap();
    {
        let db = provider.open(&copy);
        let prior = check_first_write(&db);
        let writer = db.new_session().unwrap();
        let updated = writer
            .sql(
                "UPDATE items SET value=42 WHERE id='update' RETURNING xmin::text AS creator",
                &[],
            )
            .unwrap();
        assert!(!prior.contains(&creator(&updated.rows[0]["creator"])));
        writer
            .sql("DELETE FROM items WHERE id='delete'", &[])
            .unwrap();
    }
    let reopened = provider.open(&copy);
    let rows = reopened
        .sql("SELECT value FROM items ORDER BY id", &[])
        .unwrap()
        .rows;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["value"], Value::Int(1));
    assert_eq!(rows[1]["value"], Value::Int(42));
}
