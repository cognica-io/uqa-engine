//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Full and incremental restores of installed and retired heap versions.

use super::{
    capture, compare_full_and_incremental_restores, destination, location, metadata,
    physical_record, prepare, repository, retired_heap_slots, BTreeMap, DocId, Document,
    DocumentMetadata, Engine, Provider, RestoreOptions, StorageReadControl, TupleLocation,
    TupleVersionRecord, Value,
};

fn heap_and_rows(
    db: &Engine,
) -> (
    BTreeMap<TupleLocation, TupleVersionRecord>,
    Vec<uqa_sql::ResultRow>,
) {
    let state = db.require_table("located").unwrap();
    let table = state.document_id_namespace();
    let control = StorageReadControl::with_limit(4 << 20);
    let headers = db.storage.tuple_mark_writer(&state.tuple_versions).unwrap();
    let mut records = BTreeMap::new();
    headers
        .installations()
        .unwrap()
        .visit_records(table, &control, &mut |location, record| {
            assert!(records.insert(location, record).is_none());
            Ok(true)
        })
        .unwrap();
    for (&location, record) in &records {
        assert_eq!(
            headers.read_mark(table, location, &control).unwrap(),
            record.mark()
        );
    }
    let live = db
        .sql("SELECT id,n,ctid,xmin FROM located ORDER BY id", &[])
        .unwrap()
        .rows;
    (records, live)
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restore_preserves_installed_versions_after_statement_and_savepoint_rollback(
    #[case] provider: Provider,
) {
    let mut unpruned = BTreeMap::new();
    let ((initial, before), (changed, after)) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE located(id integer PRIMARY KEY, n integer CHECK(n>0));
                    CREATE INDEX located_n ON located(n); INSERT INTO located VALUES (1,1)",
                &[],
            )
            .unwrap();
            db.add_document(
                "located",
                9,
                Document::from([("id".into(), Value::Int(9)), ("n".into(), Value::Int(1))]),
            )
            .unwrap();
        },
        |db| {
            let fails = |sql, state| {
                assert_eq!(
                    db.sql(sql, &[]).unwrap_err().sqlstate(),
                    Some(state),
                    "{sql}"
                );
            };
            fails("INSERT INTO located VALUES (2,-1)", "23514");
            db.sql("CREATE FUNCTION reject_row() RETURNS trigger LANGUAGE plpgsql AS $$BEGIN RAISE EXCEPTION 'reject installed row'; END$$;
                    CREATE TRIGGER refuse AFTER INSERT ON located FOR EACH ROW EXECUTE FUNCTION reject_row()", &[]).unwrap();
            fails("INSERT INTO located VALUES (3,1)", "P0001");
            db.sql("DROP TRIGGER refuse ON located;
                    BEGIN; SAVEPOINT before_row; INSERT INTO located VALUES (4,1); ROLLBACK TO before_row; COMMIT", &[]).unwrap();
            fails("INSERT INTO located VALUES (5,1),(6,-1)", "23514");
            db.sql("BEGIN; UPDATE located SET n=2 WHERE id=1; UPDATE located SET n=3 WHERE id=1; ROLLBACK;
                    BEGIN; SELECT id FROM located WHERE id=1 FOR UPDATE; COMMIT", &[]).unwrap();
            unpruned = heap_and_rows(db).0;
            db.sql("VACUUM (INDEX_CLEANUP OFF) located", &[]).unwrap();
        },
        heap_and_rows,
    );
    assert_eq!(before, after);
    assert_eq!(initial.len(), 2);
    assert_eq!(changed.len(), unpruned.len());
    let mut replacements = Vec::new();
    let mut abandoned_inserts = Vec::new();
    for (location, record) in unpruned {
        let expected = if initial.contains_key(&location) {
            record
        } else {
            TupleVersionRecord::Dead
        };
        assert_eq!(changed.get(&location), Some(&expected), "{location:?}");
        let origin = record.origin().unwrap();
        if let Some(old) = initial.get(&location) {
            assert_eq!(old.origin(), Some(origin));
            assert!(old.mark().is_none());
            assert_eq!(record.mark().is_some(), origin.document == 1);
        } else if origin.document == 1 {
            replacements.push((origin.xmin.unwrap(), record.mark().is_some()));
        } else {
            assert!(record.mark().is_none());
            assert!(origin.xmin.is_some());
            abandoned_inserts.push(origin.document);
        }
    }
    assert_eq!(replacements.len(), 2);
    assert_eq!(replacements[0], (replacements[1].0, true));
    assert!(!replacements[1].1);
    assert_eq!(abandoned_inserts, [3, 4, 5]);
}

#[rstest::rstest]
#[case::unique("INSERT INTO located VALUES (2,1)", Some("23505"), Some(2))]
#[case::same_document("INSERT INTO located VALUES (1,2)", Some("23505"), Some(1))]
#[case::query_source("INSERT INTO located SELECT 2,1", Some("23505"), Some(2))]
#[case::skip(
    "INSERT INTO located VALUES (2,1) ON CONFLICT (n) DO NOTHING",
    None,
    None
)]
#[case::other_index(
    "INSERT INTO located VALUES (2,1) ON CONFLICT (id) DO NOTHING",
    Some("23505"),
    Some(2)
)]
#[case::check("INSERT INTO located VALUES (2,-1)", Some("23514"), None)]
#[case::expression("INSERT INTO located VALUES (2,0)", Some("22012"), Some(2))]
#[case::view_check("INSERT INTO visible VALUES (2,3)", Some("44000"), Some(2))]
#[case::merge("MERGE INTO located USING (VALUES (2,1)) AS s(id,n) ON false WHEN NOT MATCHED THEN INSERT (id,n) VALUES (s.id,s.n)", Some("23505"), Some(2))]
fn restores_the_heap_insert_at_the_point_of_index_validation(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
    #[case] statement: &str,
    #[case] sqlstate: Option<&str>,
    #[case] installed: Option<DocId>,
) {
    let ((initial, before), (mut changed, after)) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE located(id integer PRIMARY KEY, n integer UNIQUE CHECK(n>=0));
                CREATE INDEX quotient ON located ((1/n)); INSERT INTO located VALUES (1,1);
                CREATE VIEW visible AS SELECT * FROM located WHERE n < 3 WITH CHECK OPTION",
                &[],
            )
            .unwrap();
        },
        |db| {
            let result = db.sql(statement, &[]);
            match sqlstate {
                Some(state) => {
                    assert_eq!(result.unwrap_err().sqlstate(), Some(state), "{statement}");
                }
                None => assert_eq!(result.unwrap().affected_rows, 0),
            }
        },
        heap_and_rows,
    );
    assert_eq!(before, after);
    assert_eq!(initial.len(), 1);
    let (address, original) = initial.first_key_value().unwrap();
    assert_eq!(changed.remove(address), Some(*original));
    assert_eq!(changed.len(), usize::from(installed.is_some()));
    if let Some(document) = installed {
        let (other, record) = changed.pop_first().unwrap();
        assert!(other > *address);
        let origin = record.origin().unwrap();
        assert_eq!(origin.document, document);
        assert!(origin.xmin.is_some());
        assert_ne!(origin.xmin, original.origin().unwrap().xmin);
        assert!(record.mark().is_none());
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restore_preserves_the_locker_inherited_by_a_rolled_back_replacement(#[case] provider: Provider) {
    use uqa_storage::mvcc::{MultiXactStatus, TupleMarkChange, TupleVersionOrigin, TupleXmax};

    let destination = std::cell::OnceCell::new();
    let ((before, absent), (after, physical)) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE TABLE located(id integer PRIMARY KEY, n integer); CREATE INDEX located_n ON located(n); INSERT INTO located VALUES (1,9)", &[]).unwrap();
        },
        |db| {
            db.sql(
                "BEGIN; SELECT id FROM located FOR KEY SHARE; UPDATE located SET n=10 WHERE id=1",
                &[],
            )
            .unwrap();
            let row = metadata(db, 1).unwrap();
            let projected = db
                .sql(
                    "SELECT xmin::text=xmax::text AS inherited FROM located WHERE id=1",
                    &[],
                )
                .unwrap();
            assert_eq!(projected.rows[0]["inherited"], Value::Bool(true));
            destination
                .set((row.tuple_location().unwrap(), row))
                .unwrap();
            db.sql("ROLLBACK", &[]).unwrap();
        },
        |db| {
            let live = db
                .sql("SELECT id,n,ctid,xmin FROM located", &[])
                .unwrap()
                .rows;
            let header = destination
                .get()
                .and_then(|(location, _)| physical_record(db, *location));
            (live, header)
        },
    );
    assert_eq!(before, after);
    assert!(absent.is_none());
    let (_, row) = destination.into_inner().unwrap();
    let record = physical.unwrap();
    assert_eq!(
        record.origin(),
        Some(TupleVersionOrigin::from_document(1, row))
    );
    let locker = TupleXmax::single(
        row.tuple_xmin().unwrap().try_into().unwrap(),
        MultiXactStatus::ForKeyShare,
    );
    assert_eq!(
        record.mark(),
        Some(TupleMarkChange::Lock(locker).apply(None))
    );
}

#[rstest::rstest]
#[case::update("UPDATE located SET n=2 WHERE id=1", "23505", Some(1))]
#[case::primary_key("UPDATE located SET id=2 WHERE id=1", "23505", Some(2))]
#[case::merge("MERGE INTO located USING (VALUES(1,2)) AS s(id,n) ON located.id=s.id WHEN MATCHED THEN UPDATE SET n=s.n", "23505", Some(1))]
#[case::upsert(
    "INSERT INTO located VALUES(1,2) ON CONFLICT(id) DO UPDATE SET n=EXCLUDED.n",
    "23505",
    Some(1)
)]
#[case::view("UPDATE visible SET n=3 WHERE id=1", "44000", Some(1))]
#[case::check("UPDATE located SET n=-1 WHERE id=1", "23514", None)]
fn restores_both_physical_versions_of_a_rejected_update(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
    #[case] statement: &str,
    #[case] sqlstate: &str,
    #[case] replacement: Option<DocId>,
) {
    let ((initial, before), (mut changed, after)) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE located(id int PRIMARY KEY, n int UNIQUE CHECK(n>=0));
                 INSERT INTO located VALUES(1,1),(2,2);
                 CREATE VIEW visible AS SELECT * FROM located WHERE n<3 WITH CHECK OPTION",
                &[],
            )
            .unwrap();
        },
        |db| {
            assert_eq!(
                db.sql(statement, &[]).unwrap_err().sqlstate(),
                Some(sqlstate)
            );
        },
        heap_and_rows,
    );
    assert_eq!(before, after);
    let mut retiring_xid = None;
    for (location, original) in initial {
        let record = changed.remove(&location).unwrap();
        assert_eq!(record.origin(), original.origin());
        let retirement = record.mark().filter(|mark| mark.retiring_command.is_some());
        if original.origin().unwrap().document == 1 && replacement.is_some() {
            retiring_xid = Some(retirement.unwrap().xmax.raw().get());
        } else {
            assert!(retirement.is_none());
        }
    }
    assert_eq!(changed.len(), usize::from(replacement.is_some()));
    if let Some(document) = replacement {
        let (_, record) = changed.pop_first().unwrap();
        let origin = record.origin().unwrap();
        assert_eq!(origin.document, document);
        assert_eq!(origin.xmin, retiring_xid);
        assert!(record
            .mark()
            .is_none_or(|mark| mark.retiring_command.is_none()));
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn index_evaluation_precedes_view_checks_and_survives_restore(
    #[case] provider: Provider,
    #[values(false, true)] partial: bool,
) {
    let calls = |db: &Engine| {
        db.sql("SELECT last_value FROM calls", &[]).unwrap().rows[0]["last_value"].clone()
    };
    let ((_, before), (_, after)) = compare_full_and_incremental_restores(
        provider,
        |db| {
            // ANALYZE samples index expressions in a separate session. Count the writing session's invocations.
            db.sql("SET application_name='index writer'; CREATE SEQUENCE calls;
                CREATE FUNCTION retained_key(n integer) RETURNS integer LANGUAGE plpgsql IMMUTABLE AS $$BEGIN
                    IF current_setting('application_name')='index writer' THEN PERFORM nextval('calls'); END IF;
                    RETURN 100/n; END$$;
                CREATE TABLE located(id integer PRIMARY KEY, n integer)", &[]).unwrap();
            let index = if partial {
                "CREATE INDEX keyed ON located(id) WHERE retained_key(n)>0"
            } else {
                "CREATE INDEX keyed ON located(retained_key(n))"
            };
            db.sql(index, &[]).unwrap();
            db.sql("CREATE VIEW positive AS SELECT * FROM located WHERE n>0 WITH CHECK OPTION;
                CREATE VIEW unseen AS SELECT * FROM located t WHERE NOT EXISTS (SELECT FROM located old WHERE old.id=t.id) WITH CHECK OPTION;
                INSERT INTO positive VALUES(1,1)", &[]).unwrap();
            assert_eq!(calls(db), Value::Int(1));
        },
        |db| {
            db.sql("UPDATE positive SET n=2 WHERE id=1", &[]).unwrap();
            assert_eq!(calls(db), Value::Int(2));
            for (sql, state, expected_calls) in [
                ("INSERT INTO positive VALUES(2,0)", "22012", 3),
                ("UPDATE positive SET n=0 WHERE id=1", "22012", 4),
                ("INSERT INTO positive VALUES(2,-1)", "44000", 5),
            ] {
                assert_eq!(
                    db.sql(sql, &[]).unwrap_err().sqlstate(),
                    Some(state),
                    "{sql}"
                );
                assert_eq!(calls(db), Value::Int(expected_calls), "{sql}");
            }
            db.sql("INSERT INTO unseen VALUES(3,3)", &[]).unwrap();
            assert_eq!(calls(db), Value::Int(6));
        },
        |db| {
            let rows = db
                .sql("SELECT id,n FROM located ORDER BY id", &[])
                .unwrap()
                .rows;
            let boundary = db
                .sql("SELECT last_value + log_cnt AS logged FROM calls", &[])
                .unwrap();
            (boundary.rows[0]["logged"].clone(), rows)
        },
    );
    assert_eq!(before.len(), 1);
    assert_eq!(after.len(), 2);
    assert_eq!(
        (&after[0]["id"], &after[0]["n"]),
        (&Value::Int(1), &Value::Int(2))
    );
    assert_eq!(
        (&after[1]["id"], &after[1]["n"]),
        (&Value::Int(3), &Value::Int(3))
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn savepoint_rollback_preserves_installed_heap_versions_through_restore(
    #[case] provider: Provider,
) {
    let abandoned = std::cell::Cell::new(None);
    let ((initial, _, before), (changed, records, after)) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE TABLE located(id integer PRIMARY KEY, n integer); INSERT INTO located VALUES(1,10)", &[]).unwrap();
        },
        |db| {
            db.sql("BEGIN; SAVEPOINT before_changes; INSERT INTO located VALUES(2,20); UPDATE located SET n=11 WHERE id=1", &[]).unwrap();
            abandoned.set(Some([metadata(db, 2).unwrap(), metadata(db, 1).unwrap()]));
            db.sql("ROLLBACK TO before_changes; COMMIT", &[]).unwrap();
        },
        |db| {
            let live = physical_record(db, location(db, 1));
            let installed = abandoned.get().map_or([None; 2], |headers| {
                headers.map(|header| physical_record(db, header.tuple_location().unwrap()))
            });
            let rows = db
                .sql("SELECT id,n,ctid,xmin FROM located ORDER BY id", &[])
                .unwrap()
                .rows;
            (live, installed, rows)
        },
    );
    assert_eq!(before, after);
    let initial = initial.expect("the original insertion has a physical origin");
    assert!(initial.mark().is_none());
    let changed = changed.unwrap();
    assert_eq!(changed.origin(), initial.origin());
    assert!(changed.mark().unwrap().retiring_command.is_some());
    for ((document, header), record) in [2, 1]
        .into_iter()
        .zip(abandoned.get().unwrap())
        .zip(records)
    {
        let expected = uqa_storage::mvcc::TupleVersionOrigin::from_document(document, header);
        assert_eq!(record, Some(TupleVersionRecord::Installed(expected)));
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn rejected_unique_update_retains_the_source_header_through_restore(#[case] provider: Provider) {
    let ((before, original), (after, retired)) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE located(id int PRIMARY KEY, n int UNIQUE);
                 INSERT INTO located VALUES(1,1),(2,2)",
                &[],
            )
            .unwrap();
        },
        |db| {
            assert_eq!(
                db.sql("UPDATE located SET n=2 WHERE id=1", &[])
                    .unwrap_err()
                    .sqlstate(),
                Some("23505")
            );
        },
        |db| {
            let rows = db
                .sql("SELECT id,n,ctid,xmin FROM located ORDER BY id", &[])
                .unwrap()
                .rows;
            (rows, physical_record(db, location(db, 1)))
        },
    );
    assert_eq!(before, after);
    assert!(original.and_then(TupleVersionRecord::mark).is_none());
    let header = retired.unwrap();
    let origin = header.origin().unwrap();
    assert_eq!(origin.document, 1);
    let mark = header.mark().unwrap();
    assert!(mark.retiring_command.is_some());
    assert_ne!(origin.xmin.unwrap(), mark.xmax.raw().get());
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn vacuum_keeps_live_origins_and_prunes_rolled_back_indexed_versions_through_restore(
    #[case] provider: Provider,
) {
    use std::cell::OnceCell;
    use uqa_storage::mvcc::TupleVersionOrigin;

    let originals = OnceCell::new();
    let replacement = OnceCell::new();
    let ((before, before_replacement), (after, after_replacement)) =
        compare_full_and_incremental_restores(
            provider,
            |db| {
                db.sql("CREATE TABLE located(id integer PRIMARY KEY, n integer); CREATE INDEX located_n ON located(n); INSERT INTO located VALUES (10,7),(20,7),(30,7),(40,7)", &[]).unwrap();
                originals
                    .set([10, 20, 30, 40].map(|id| {
                        let metadata = metadata(db, id).unwrap();
                        (
                            metadata.tuple_location().unwrap(),
                            TupleVersionOrigin {
                                document: id,
                                xmin: metadata.tuple_xmin(),
                            },
                        )
                    }))
                    .unwrap();
            },
            |db| {
                db.sql("BEGIN; UPDATE located SET n=8 WHERE id=10", &[])
                    .unwrap();
                let document = originals.get().unwrap()[0].1.document;
                let header = metadata(db, document).unwrap();
                replacement
                    .set((
                        header.tuple_location().unwrap(),
                        TupleVersionOrigin {
                            document,
                            xmin: header.tuple_xmin(),
                        },
                    ))
                    .unwrap();
                db.sql(
                    "UPDATE located SET n=11 WHERE id=10; ROLLBACK;
                    BEGIN; SELECT id FROM located WHERE id=10 FOR UPDATE; COMMIT;
                    UPDATE located SET n=9 WHERE id=20; DELETE FROM located WHERE id=30",
                    &[],
                )
                .unwrap();
                db.sql("VACUUM (INDEX_CLEANUP OFF) located", &[]).unwrap();
            },
            |db| {
                let table = db.require_table("located").unwrap();
                let directory = db.storage.tuple_mark_writer(&table.tuple_versions).unwrap();
                let control = StorageReadControl::with_limit(4 << 20);
                let read = |location| {
                    directory
                        .read_record(table.document_id_namespace(), location, &control)
                        .unwrap()
                };
                let rows = originals.get().unwrap().map(|(location, origin)| {
                    let current =
                        metadata(db, origin.document).and_then(DocumentMetadata::tuple_location);
                    (read(location), current)
                });
                (
                    rows,
                    replacement.get().and_then(|&(location, _)| read(location)),
                )
            },
        );
    let originals = originals.into_inner().unwrap();
    assert_eq!(
        before,
        originals.map(|(location, origin)| (
            Some(TupleVersionRecord::Installed(origin)),
            Some(location)
        ))
    );
    let locked = after[0].0.unwrap();
    assert_eq!(locked.origin(), Some(originals[0].1));
    assert!(locked.mark().is_some());
    assert_eq!(after[1].0, Some(TupleVersionRecord::Dead));
    assert_eq!(after[2].0, Some(TupleVersionRecord::Dead));
    assert_eq!(after[0].1, Some(originals[0].0));
    assert!(after[1].1.is_some() && after[1].1 != Some(originals[1].0));
    assert_eq!(after[2].1, None);
    assert_eq!(after[3], before[3]);
    let (address, origin) = replacement.into_inner().unwrap();
    assert_ne!(address, originals[0].0);
    assert_ne!(origin.xmin, originals[0].1.xmin);
    assert_eq!(before_replacement, None);
    assert_eq!(
        after_replacement,
        Some(uqa_storage::mvcc::TupleVersionRecord::Dead)
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn direct_deletes_retain_the_same_heap_headers_as_sql_through_restore(#[case] provider: Provider) {
    use uqa_storage::mvcc::{MultiXactStatus, TupleXmax};

    let ((originals, before, initial_retirements), (headers, after, retirements)) =
        compare_full_and_incremental_restores(
            provider,
            |db| {
                db.sql(
                    "CREATE TABLE located(id int PRIMARY KEY, n int);
                 CREATE INDEX located_expression ON located ((n + 1));
                 INSERT INTO located VALUES (1,10),(2,20),(3,30),(4,40),(5,50)",
                    &[],
                )
                .unwrap();
            },
            |db| {
                let delete_pair = |direct, sql| {
                    let address = location(db, direct);
                    db.delete_document("located", direct).unwrap();
                    let deleted = db
                        .sql(
                            "DELETE FROM located WHERE id=$1 RETURNING old.xmax AS writer",
                            &[uqa_sql::SQLParam::Scalar(Value::Int(sql))],
                        )
                        .unwrap();
                    let mark = physical_record(db, address)
                        .unwrap()
                        .mark()
                        .expect("direct DELETE must retire the source tuple");
                    let TupleXmax::Transaction(member) = mark.xmax else {
                        panic!("single deleting transaction expected")
                    };
                    assert_eq!(member.status, MultiXactStatus::Update);
                    assert_eq!(
                        Value::Int(i64::from(member.xid.get())),
                        deleted.rows[0]["writer"]
                    );
                    assert!(mark.retiring_command.is_some());
                };
                db.sql(
                    "BEGIN; SAVEPOINT s; SELECT id FROM located WHERE id IN (1,2) FOR KEY SHARE",
                    &[],
                )
                .unwrap();
                delete_pair(1, 2);
                db.sql("ROLLBACK TO s; RELEASE s", &[]).unwrap();
                delete_pair(3, 4);
                db.delete_document("located", 99).unwrap();
                db.sql("COMMIT", &[]).unwrap();
            },
            |db| {
                let (headers, rows) = heap_and_rows(db);
                let retirements = retired_heap_slots(db, "located", headers.keys().copied());
                (headers, rows, retirements)
            },
        );
    assert!(initial_retirements.is_empty());
    assert_eq!(
        after,
        [&before[0], &before[1], &before[4]].map(Clone::clone)
    );
    assert_eq!(headers.len(), originals.len());
    for (location, original) in originals {
        let header = headers[&location];
        assert_eq!(header.origin(), original.origin());
        assert!(original.mark().is_none());
        assert_eq!(
            header.mark().is_some(),
            original.origin().unwrap().document != 5
        );
        let expected = match original.origin().unwrap().document {
            3 | 4 => {
                let TupleXmax::Transaction(member) = header.mark().unwrap().xmax else {
                    panic!("expected one deleting writer")
                };
                Some(member.xid)
            }
            _ => None,
        };
        assert_eq!(retirements.get(&location).copied(), expected);
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn online_backup_publishes_heap_retirements_only_with_committed_rows(#[case] provider: Provider) {
    let files = tempfile::tempdir().unwrap();
    let repo = repository(&files.path().join("archive"));
    let db = provider.open(&files.path().join("source"));
    db.sql(
        "CREATE TABLE located(id int PRIMARY KEY, n int); INSERT INTO located VALUES (1,1),(2,2)",
        &[],
    )
    .unwrap();
    let first = location(&db, 1);
    let unchanged = location(&db, 2);
    db.sql("BEGIN; UPDATE located SET n=3 WHERE id=1", &[])
        .unwrap();
    let middle = location(&db, 1);
    db.sql("SAVEPOINT restore_middle; DELETE FROM located WHERE id=1; ROLLBACK TO restore_middle; RELEASE restore_middle; UPDATE located SET n=4 WHERE id=1", &[]).unwrap();
    let newest = location(&db, 1);
    let addresses = [first, middle, newest, unchanged];
    let before_commit = capture(&db, &repo, None);
    let headers = addresses.map(|address| physical_record(&db, address));
    let xid = metadata(&db, 1).unwrap().tuple_xmin().unwrap();
    db.sql("COMMIT", &[]).unwrap();
    assert_eq!(
        headers,
        addresses.map(|address| physical_record(&db, address))
    );
    let after_commit = capture(&db, &repo, Some(before_commit.backup()));
    let full = capture(&db, &repo, None);
    drop(db);
    let control = StorageReadControl::with_limit(32 << 20);
    for (name, backup, committed) in [
        ("parent", before_commit, false),
        ("incremental", after_commit, true),
        ("full", full, true),
    ] {
        let mut job = Engine::new()
            .begin_restore(
                &repo,
                backup.backup(),
                destination(provider, &files.path().join(name)),
                RestoreOptions::new(32 << 20, 8 << 20),
                &control,
            )
            .unwrap();
        prepare(&mut job);
        let restored = job.publish().unwrap();
        assert_eq!(
            location(&restored, 1),
            if committed { newest } else { first }
        );
        assert_eq!(location(&restored, 2), unchanged);
        let retirements = retired_heap_slots(&restored, "located", addresses);
        let expected = if committed {
            [first, middle]
                .into_iter()
                .map(|address| (address, std::num::NonZeroU32::new(xid).unwrap()))
                .collect()
        } else {
            BTreeMap::new()
        };
        assert_eq!(retirements, expected, "{name}");
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn heap_retirements_follow_the_table_generation_through_ddl(#[case] provider: Provider) {
    let original = std::cell::OnceCell::new();
    let only_location = |engine: &Engine, name: &str| {
        let [id] = engine.table_doc_ids(name).unwrap()[..] else {
            panic!("expected one document in {name}");
        };
        engine
            .get_query_document_metadata(name, id)
            .unwrap()
            .unwrap()
            .tuple_location()
            .unwrap()
    };
    let observe = |engine: &Engine| {
        let &(located, neighbor) = original.get().unwrap();
        (
            retired_heap_slots(engine, "located", [located]),
            retired_heap_slots(engine, "neighbor", [neighbor]),
        )
    };
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine
                .sql(
                    "CREATE TABLE located(id int PRIMARY KEY);
                 CREATE TABLE neighbor(id int PRIMARY KEY);
                 INSERT INTO located VALUES (1); INSERT INTO neighbor VALUES (1)",
                    &[],
                )
                .unwrap();
            original
                .set((
                    only_location(engine, "located"),
                    only_location(engine, "neighbor"),
                ))
                .unwrap();
            engine
                .sql("DELETE FROM located; DELETE FROM neighbor", &[])
                .unwrap();
        },
        |engine| {
            let before = observe(engine);
            let old = engine
                .require_table("located")
                .unwrap()
                .document_id_namespace();
            engine.sql("BEGIN; TRUNCATE located", &[]).unwrap();
            assert!(observe(engine).0.is_empty());
            engine.sql("ROLLBACK", &[]).unwrap();
            assert_eq!(observe(engine), before);
            engine.sql("ALTER TABLE located RENAME TO previous; TRUNCATE previous; ALTER TABLE previous RENAME TO located; INSERT INTO located VALUES (2)", &[]).unwrap();
            let current = engine
                .require_table("located")
                .unwrap()
                .document_id_namespace();
            assert_eq!(old.object, current.object);
            assert_ne!(old.generation, current.generation);
            let replacement = only_location(engine, "located");
            engine.sql("DELETE FROM located", &[]).unwrap();
            assert!(retired_heap_slots(engine, "located", [replacement]).contains_key(&replacement));
            engine
                .sql(
                    "DROP TABLE located; CREATE TABLE located(id int PRIMARY KEY)",
                    &[],
                )
                .unwrap();
            if let Some(catalog) = engine.storage.catalog.as_deref() {
                let control = StorageReadControl::with_limit(4 << 20);
                let previous = original.get().unwrap().0;
                for (namespace, location) in [(old, previous), (current, replacement)] {
                    assert!(uqa_storage::mvcc::HeapRetirementKeys::for_table(namespace)
                        .read(catalog, location, None, &control)
                        .unwrap()
                        .is_none());
                }
            }
        },
        observe,
    );
    let (located, neighbor) = original.into_inner().unwrap();
    assert!(before.0.contains_key(&located));
    assert!(before.1.contains_key(&neighbor));
    assert!(after.0.is_empty());
    assert_eq!(after.1, before.1);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn backups_follow_vacuum_of_committed_heap_retirements(
    #[case] provider: Provider,
    #[values(false, true)] full: bool,
) {
    let obsolete = std::cell::OnceCell::new();
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE TABLE located(id int PRIMARY KEY,n int); INSERT INTO located VALUES (1,10),(2,20),(3,30)", &[]).unwrap();
            obsolete.set([location(db, 1), location(db, 2)]).unwrap();
            db.sql(
                "UPDATE located SET n=11 WHERE id=1; DELETE FROM located WHERE id=2",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                if full {
                    "VACUUM (FULL, INDEX_CLEANUP OFF) located"
                } else {
                    "VACUUM (INDEX_CLEANUP ON) located"
                },
                &[],
            )
            .unwrap();
        },
        |db| {
            let obsolete = *obsolete.get().unwrap();
            let current = db
                .sql("SELECT id,n,xmin FROM located ORDER BY id", &[])
                .unwrap()
                .rows;
            (
                current,
                retired_heap_slots(db, "located", obsolete),
                heap_and_rows(db).0,
            )
        },
    );
    assert_eq!(before.0, after.0);
    assert_eq!(before.1.len(), 2);
    assert!(after.1.is_empty());
    assert_eq!(before.2.len(), 4);
    assert_eq!(after.2.len(), 2);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn retained_heap_scans_and_backups_observe_each_line_pointer_transition(
    #[case] provider: Provider,
) {
    use uqa_storage::mvcc::HeapPrune;
    let addresses = std::cell::OnceCell::new();
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE located(id int PRIMARY KEY); INSERT INTO located VALUES (1),(2),(3)",
                &[],
            )
            .unwrap();
            let slots = [1, 2, 3].map(|id| location(db, id));
            addresses.set(slots).unwrap();
            db.sql("DELETE FROM located WHERE id < 3", &[]).unwrap();
        },
        |db| {
            let table = db.require_table("located").unwrap();
            let namespace = table.document_id_namespace();
            let directory = table.tuple_versions.installations().unwrap();
            let control = StorageReadControl::with_limit(4 << 20);
            let [first, second, live] = *addresses.get().unwrap();
            let original = [first, second, live].map(|slot| physical_record(db, slot).unwrap());
            let mut previous = directory.scan_records(namespace, &control).unwrap();
            assert!(!directory
                .prune_record(namespace, first, original[1], HeapPrune::Free, &control)
                .unwrap());
            for (slot, expected) in [(first, original[0]), (second, original[1])] {
                assert!(directory
                    .prune_record(namespace, slot, expected, HeapPrune::MarkDead, &control)
                    .unwrap());
                assert_eq!(physical_record(db, slot), Some(TupleVersionRecord::Dead));
            }
            assert!(!directory
                .prune_record(namespace, second, original[1], HeapPrune::Free, &control)
                .unwrap());
            assert!(directory
                .prune_record(
                    namespace,
                    second,
                    TupleVersionRecord::Dead,
                    HeapPrune::Free,
                    &control
                )
                .unwrap());
            assert!(!directory
                .prune_record(
                    namespace,
                    second,
                    TupleVersionRecord::Dead,
                    HeapPrune::Free,
                    &control
                )
                .unwrap());
            let mut captured = Vec::new();
            while previous
                .visit_next(
                    std::num::NonZeroUsize::MIN,
                    &control,
                    &mut |slot, record| {
                        captured.push((slot, record));
                        Ok(true)
                    },
                )
                .unwrap()
            {}
            assert_eq!(
                captured,
                [first, second, live]
                    .into_iter()
                    .zip(original)
                    .collect::<Vec<_>>()
            );
        },
        |db| (*addresses.get().unwrap()).map(|slot| physical_record(db, slot)),
    );
    assert!(before.iter().all(Option::is_some));
    assert_eq!(after, [Some(TupleVersionRecord::Dead), None, before[2]]);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn rolled_back_sql_writes_keep_the_retiring_headers_in_full_and_incremental_backups(
    #[case] provider: Provider,
) {
    let mut written = None;
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE TABLE located(id integer PRIMARY KEY, n integer); INSERT INTO located VALUES (1,10),(2,20),(3,30),(4,40)", &[]).unwrap();
        },
        |db| {
            db.sql("BEGIN; UPDATE located SET n=0 WHERE FALSE", &[])
                .unwrap();
            let updated = db.sql("UPDATE located SET n=n+1 WHERE id=1 RETURNING old.xmax AS retired, new.xmin AS writer, new.xmax AS fresh, old.cmax AS cmd", &[]).unwrap().rows.remove(0);
            let deleted = db
                .sql(
                    "DELETE FROM located WHERE id=2 RETURNING old.xmax AS retired, old.cmax AS cmd",
                    &[],
                )
                .unwrap()
                .rows
                .remove(0);
            assert_eq!(updated["retired"], updated["writer"]);
            assert_ne!(updated["writer"], Value::Int(0));
            assert_eq!(updated["fresh"], Value::Int(0));
            assert_eq!(deleted["retired"], updated["writer"]);
            assert_ne!(updated["cmd"], deleted["cmd"]);
            db.sql("UPDATE located SET n=301 WHERE id=3", &[]).unwrap();
            let replacement = db
                .sql("SELECT n,xmin,cmin FROM located WHERE id=3", &[])
                .unwrap()
                .rows
                .remove(0);
            assert_eq!(replacement["n"], Value::Int(301));
            assert_eq!(replacement["xmin"], updated["writer"]);
            assert_ne!(replacement["cmin"], deleted["cmd"]);
            written = Some([
                (updated["retired"].clone(), updated["cmd"].clone()),
                (deleted["retired"].clone(), deleted["cmd"].clone()),
                (replacement["xmin"].clone(), replacement["cmin"].clone()),
            ]);
            db.sql("ROLLBACK", &[]).unwrap();
        },
        |db| {
            db.sql(
                "SELECT id,n,ctid,xmin,xmax,cmin,cmax FROM located ORDER BY id",
                &[],
            )
            .unwrap()
            .rows
        },
    );
    assert_eq!(initial.len(), 4);
    assert_eq!(changed.len(), initial.len());
    assert!(initial.iter().all(|row| row["xmax"] == Value::Int(0)));
    for (index, (writer, command)) in written.unwrap().into_iter().enumerate() {
        for field in ["id", "n", "ctid", "xmin"] {
            assert_eq!(changed[index][field], initial[index][field]);
        }
        assert_eq!(changed[index]["xmax"], writer);
        assert_eq!(changed[index]["cmin"], command);
        assert_eq!(changed[index]["cmax"], command);
    }
    assert_eq!(changed[3], initial[3]);
}
