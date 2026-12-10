//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::{compare_full_and_incremental_restores, destination};
use super::{capture, prepare, repository, Engine, RestoreOptions, StorageReadControl, Value};
use crate::tests::providers::Provider;
use std::collections::BTreeMap;
use uqa_core::DocId;
use uqa_storage::mvcc::TupleVersionRecord;
use uqa_storage::{document_store::Document, DocumentMetadata, StoredDocument, TupleLocation};

fn document(value: i64) -> Document {
    Document::from([("value".into(), Value::Int(value))])
}

#[test]
fn converted_physical_sqlite_headers_survive_full_and_incremental_restore() {
    let read = |db: &Engine| {
        db.sql(
            "SELECT id,n,ctid,xmin,xmax,cmin,cmax FROM located ORDER BY id",
            &[],
        )
        .unwrap()
        .rows
    };
    let (initial, changed) = super::providers::compare_source_restores(
        Provider::SQLiteNative,
        |path| {
            let raw = crate::tests::native_storage::legacy_engine(path);
            raw.sql(
                "CREATE TABLE located(id integer PRIMARY KEY, n integer);
                     INSERT INTO located VALUES (1,10),(2,20),(3,30)",
                &[],
            )
            .unwrap();
            raw.sql("BEGIN; UPDATE located SET n=11 WHERE id=1; ROLLBACK", &[])
                .unwrap();
            let before = read(&raw);
            assert_eq!(before[0]["n"], Value::Int(10));
            assert_ne!(before[0]["xmax"], Value::Int(0));
            drop(raw);
            let native = Engine::open(path).unwrap();
            assert_eq!(read(&native), before);
            native
        },
        |native| {
            native
                .sql(
                    "UPDATE located SET n=12 WHERE id=1; DELETE FROM located WHERE id=2;
                        INSERT INTO located VALUES (4,40)",
                    &[],
                )
                .unwrap();
        },
        read,
    );
    assert_eq!(initial[2], changed[1]);
    assert_eq!(changed[0]["n"], Value::Int(12));
    assert_eq!(changed[2]["id"], Value::Int(4));
    for new in [&changed[0], &changed[2]] {
        assert!(initial.iter().all(|old| old["ctid"] != new["ctid"]));
        assert_eq!(new["xmax"], Value::Int(0));
    }
    assert_ne!(changed[0]["ctid"], changed[2]["ctid"]);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn declared_command_identifiers_survive_full_and_incremental_restore(#[case] provider: Provider) {
    let (original, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine.sql(
                "CREATE TABLE commands(id integer PRIMARY KEY, c cid DEFAULT pg_catalog.cidin('010'), a cid[]);
                 INSERT INTO commands VALUES (1,DEFAULT,ARRAY['-1'::cid]),(2,'2',NULL),(3,'3',NULL);
                 CREATE VIEW command_projection AS
                   SELECT id,c,a,pg_catalog.cidout(c)::text AS printed,
                          encode(pg_catalog.cidsend(c),'hex') AS encoded,
                          pg_catalog.cideq(c,pg_catalog.cidin(pg_catalog.cidout(c))) AS equal
                   FROM commands",
                &[],
            ).unwrap();
        },
        |engine| {
            engine
                .sql(
                    "UPDATE commands SET c='0x100', a=ARRAY['0'::cid] WHERE id=2;
                 DELETE FROM commands WHERE id=3;
                 INSERT INTO commands(id) VALUES (4)",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            let result = engine
                .sql("SELECT * FROM command_projection ORDER BY id", &[])
                .unwrap();
            assert_eq!(result.column_types[1], Some(uqa_sql::ColumnType::CommandId));
            assert_eq!(
                result.column_types[2],
                Some(uqa_sql::ColumnType::Array(Box::new(
                    uqa_sql::ColumnType::CommandId
                )))
            );
            result.rows
        },
    );
    assert_eq!(original[0], changed[0]);
    assert_eq!(
        changed
            .iter()
            .map(|row| (&row["id"], &row["c"]))
            .collect::<Vec<_>>(),
        [
            (&Value::Int(1), &Value::Int(8)),
            (&Value::Int(2), &Value::Int(256)),
            (&Value::Int(4), &Value::Int(8)),
        ]
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn declared_tuple_identifiers_survive_full_and_incremental_restore(#[case] provider: Provider) {
    let (original, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine.sql(
                "CREATE TABLE addresses(id integer PRIMARY KEY, location tid DEFAULT '(0,0)'::tid, copies tid[]);
                 CREATE INDEX addresses_location ON addresses(location);
                 INSERT INTO addresses VALUES (1,'(305419896,39612)',ARRAY['(2,0)'::tid,NULL]),(2,'(0,10)',NULL),(3,DEFAULT,NULL);
                 CREATE FUNCTION move_address(k integer, next_location tid, next_copies tid[]) RETURNS void
                 LANGUAGE SQL BEGIN ATOMIC
                   MERGE INTO addresses a USING (SELECT k, next_location, next_copies) s ON a.id=s.k
                   WHEN MATCHED THEN UPDATE SET (location,copies)=(SELECT s.next_location,s.next_copies);
                 END;
                 CREATE VIEW address_output AS SELECT id,location,copies,pg_catalog.tidout(location)::text AS printed,
                   encode(pg_catalog.tidsend(location),'hex') AS encoded FROM addresses",
                &[],
            ).unwrap();
        },
        |engine| {
            engine
                .sql(
                    "SELECT move_address(2,'(4294967295,65535)'::tid,ARRAY['(0,0)'::tid]);
                 DELETE FROM addresses WHERE id=3;
                 INSERT INTO addresses(id) VALUES (4)",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine
                .sql(
                    "BEGIN; SELECT move_address(2,'(7,3)'::tid,ARRAY['(2,9)'::tid])",
                    &[],
                )
                .unwrap();
            let moved = engine.sql(
                "SELECT location='(7,3)'::tid AND copies[1]='(2,9)'::tid AS applied FROM addresses WHERE id=2",
                &[],
            ).unwrap();
            assert_eq!(moved.rows[0]["applied"], Value::Bool(true));
            engine.sql("ROLLBACK", &[]).unwrap();
            let result = engine
                .sql(
                    "SELECT * FROM address_output WHERE location >= '(0,0)'::tid ORDER BY id",
                    &[],
                )
                .unwrap();
            assert_eq!(
                result.column_types[1],
                Some(uqa_sql::ColumnType::TupleIdentifier)
            );
            assert_eq!(
                result.column_types[2],
                Some(uqa_sql::ColumnType::Array(Box::new(
                    uqa_sql::ColumnType::TupleIdentifier
                )))
            );
            result.rows
        },
    );
    assert_eq!(original[0], changed[0]);
    let observed: Vec<_> = changed
        .iter()
        .map(|row| (&row["id"], &row["location"], &row["encoded"]))
        .collect();
    let location =
        |block, offset| Value::TupleIdentifier(uqa_core::TupleIdentifier { block, offset });
    assert_eq!(
        observed,
        [
            (
                &Value::Int(1),
                &location(0x1234_5678, 0x9abc),
                &Value::Str("123456789abc".into())
            ),
            (
                &Value::Int(2),
                &location(u32::MAX, u16::MAX),
                &Value::Str("ffffffffffff".into())
            ),
            (
                &Value::Int(4),
                &location(0, 0),
                &Value::Str("000000000000".into())
            ),
        ]
    );
}

fn greatest_id(provider: Provider) -> DocId {
    match provider {
        Provider::SQLiteNative => i64::MAX as u64,
        Provider::Memory | Provider::SQLiteKeyValue | Provider::Redb => u64::MAX,
    }
}

fn metadata(db: &Engine, id: DocId) -> Option<DocumentMetadata> {
    db.get_query_document_metadata("located", id).unwrap()
}

fn location(db: &Engine, id: DocId) -> TupleLocation {
    metadata(db, id).unwrap().tuple_location().unwrap()
}

fn physical_record(db: &Engine, location: TupleLocation) -> Option<TupleVersionRecord> {
    let table = db.require_table("located").unwrap();
    let directory = db.storage.tuple_mark_writer(&table.tuple_versions).unwrap();
    let control = StorageReadControl::with_limit(4 << 20);
    directory
        .read_record(table.document_id_namespace(), location, &control)
        .unwrap()
}

fn retired_heap_slots(
    db: &Engine,
    name: &str,
    locations: impl IntoIterator<Item = TupleLocation>,
) -> BTreeMap<TupleLocation, std::num::NonZeroU32> {
    use crate::state::TableTupleVersions;
    let table = db.require_table(name).unwrap();
    let control = StorageReadControl::with_limit(4 << 20);
    let keys = uqa_storage::mvcc::HeapRetirementKeys::for_table(table.document_id_namespace());
    let rows = table.heap_retirements.read().capture(&control).unwrap();
    locations
        .into_iter()
        .filter_map(|location| {
            let writer = match &table.tuple_versions {
                TableTupleVersions::Memory(_) => rows.get(&location).copied(),
                TableTupleVersions::Persistent { .. } => keys
                    .read(
                        db.storage.catalog.as_deref().unwrap(),
                        location,
                        table.tuple_versions.retirement_history(&control).unwrap(),
                        &control,
                    )
                    .unwrap(),
            };
            writer.map(|retirement| (location, retirement.xid()))
        })
        .collect()
}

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

#[test]
fn memory_backup_pins_physical_tuple_marks_while_restoring_committed_rows() {
    use super::{begin, finish_capture, BackupOptions};
    use std::num::NonZeroU32;
    use uqa_storage::mvcc::{TupleMarkChange, TupleXmax};

    let files = tempfile::tempdir().unwrap();
    let store = repository(&files.path().join("archive"));
    let db = Engine::new();
    db.sql(
        "CREATE TABLE located(id integer PRIMARY KEY); INSERT INTO located VALUES (1),(2)",
        &[],
    )
    .unwrap();
    let table = db.require_table("located").unwrap();
    let namespace = table.document_id_namespace();
    let address = location(&db, 1);
    let control = StorageReadControl::with_limit(32 << 20);
    let change = |location, update| {
        db.storage
            .tuple_mark_writer(&table.tuple_versions)
            .unwrap()
            .change_mark(namespace, location, update, &control)
            .unwrap()
    };
    let parent = capture(&db, &store, None);
    db.sql(
        "BEGIN; DELETE FROM located WHERE id=2; INSERT INTO located VALUES (3)",
        &[],
    )
    .unwrap();
    let locker = TupleXmax::single(
        NonZeroU32::new(811).unwrap(),
        uqa_storage::mvcc::MultiXactStatus::ForKeyShare,
    );
    let group = TupleXmax::MultiXact(NonZeroU32::new(31).unwrap());
    let private = location(&db, 3);
    let initial_mark = change(address, TupleMarkChange::Lock(locker));
    change(private, TupleMarkChange::Lock(locker));
    let first = capture(&db, &store, Some(parent.backup()));
    db.sql("INSERT INTO located VALUES (4)", &[]).unwrap();
    let last = location(&db, 4);
    let last_record = TupleVersionRecord::Installed(
        uqa_storage::mvcc::TupleVersionOrigin::from_document(4, metadata(&db, 4).unwrap()),
    );
    db.sql("TRUNCATE located; INSERT INTO located VALUES (8)", &[])
        .unwrap();
    let retired = change(
        address,
        TupleMarkChange::Retire {
            xmax: group,
            command: 0,
        },
    );
    let full = BackupOptions::new(32 << 20, 16 << 20);
    let mut incremental = full;
    incremental.parent = Some(first.backup());
    let child = db.begin_backup(&store, incremental, &control).unwrap();
    let complete = db.begin_backup(&store, full, &control).unwrap();
    let later = change(address, TupleMarkChange::Lock(locker));
    db.sql("ROLLBACK", &[]).unwrap();
    let mark =
        |db: &Engine, location| physical_record(db, location).and_then(TupleVersionRecord::mark);
    assert_eq!(mark(&db, address), Some(later));
    db.sql("INSERT INTO located VALUES (9)", &[]).unwrap();
    let next = location(&db, 9);
    assert!(next > last);
    drop((table, db));
    let child = finish_capture(child);
    let complete = finish_capture(complete);
    for (root, expected, next_address) in [
        (parent, None, private),
        (first, Some(initial_mark), last),
        (child, Some(retired), next),
        (complete, Some(retired), next),
    ] {
        let mut job = begin(&store, root, &control);
        prepare(&mut job);
        let restored = job.publish().unwrap();
        let rows = restored
            .sql("SELECT id FROM located ORDER BY id", &[])
            .unwrap()
            .rows;
        assert_eq!(
            rows.iter().map(|row| &row["id"]).collect::<Vec<_>>(),
            [&Value::Int(1), &Value::Int(2)]
        );
        let restored_table = restored.require_table("located").unwrap();
        assert_eq!(restored_table.document_id_namespace(), namespace);
        assert_eq!(location(&restored, 1), address);
        assert_eq!(mark(&restored, address), expected);
        assert_eq!(mark(&restored, private), expected.map(|_| initial_mark));
        assert_eq!(
            physical_record(&restored, last),
            (next_address > last).then_some(last_record)
        );
        restored.sql("INSERT INTO located VALUES (9)", &[]).unwrap();
        assert_eq!(location(&restored, 9), next_address);
    }
    assert_eq!(control.memory().used(), 0);
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
#[case::memory(Provider::Memory)]
fn tuple_marks_follow_the_physical_generation_through_incremental_restore(
    #[case] provider: Provider,
) {
    use std::num::NonZeroU32;
    use uqa_storage::mvcc::{
        MultiXactMember, MultiXactMembers, MultiXactStatus, TupleMarkChange, TupleVersionMark,
        TupleXmax,
    };
    let control = StorageReadControl::with_limit(4 << 20);
    let locker = TupleXmax::single(NonZeroU32::new(811).unwrap(), MultiXactStatus::ForKeyShare);
    let parent_group = std::cell::Cell::new(None);
    let child_group = std::cell::Cell::new(None);
    let create_group = |db: &Engine, status| {
        let mut members = uqa_core::memory::BudgetedVec::new(control.memory());
        members
            .push(MultiXactMember {
                xid: locker.raw(),
                status: MultiXactStatus::ForKeyShare,
            })
            .unwrap();
        members
            .push(MultiXactMember {
                xid: NonZeroU32::new(812).unwrap(),
                status,
            })
            .unwrap();
        let members = MultiXactMembers::new(members, &control).unwrap();
        db.storage
            .multi_xacts()
            .unwrap()
            .create_multi_xact(&members, &control)
            .unwrap()
    };
    let write = |db: &Engine, id, change| {
        let table = db.require_table("located").unwrap();
        let marks = db.storage.tuple_mark_writer(&table.tuple_versions).unwrap();
        marks
            .change_mark(
                table.document_id_namespace(),
                location(db, id),
                change,
                &control,
            )
            .unwrap()
    };
    let (original, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE TABLE located (id integer PRIMARY KEY); INSERT INTO located VALUES (1),(2),(3),(4)", &[]).unwrap();
            let parent = create_group(db, MultiXactStatus::ForShare);
            parent_group.set(Some(parent));
            db.sql(&format!(
                "CREATE VIEW stored_members AS SELECT xid, mode FROM pg_catalog.pg_get_multixact_members('{parent}'::xid)"
            ), &[]).unwrap();
            write(db, 1, TupleMarkChange::Lock(locker));
            write(
                db,
                3,
                TupleMarkChange::Retire {
                    xmax: locker,
                    command: 7,
                },
            );
        },
        |db| {
            write(
                db,
                1,
                TupleMarkChange::Retire {
                    xmax: locker,
                    command: 0,
                },
            );
            let id = create_group(db, MultiXactStatus::NoKeyUpdate);
            child_group.set(Some(id));
            let group = TupleXmax::MultiXact(id);
            write(db, 2, TupleMarkChange::Lock(group));
            write(db, 3, TupleMarkChange::Lock(group));
            db.sql("DELETE FROM located WHERE id=4", &[]).unwrap();
        },
        |db| {
            let table = db.require_table("located").unwrap();
            let marks = &table.tuple_versions;
            let rows = (1..=4)
                .map(|id| {
                    metadata(db, id).map(|metadata| {
                        marks
                            .read_mark(
                                table.document_id_namespace(),
                                metadata.tuple_location().unwrap(),
                                &control,
                            )
                            .unwrap()
                    })
                })
                .collect::<Vec<_>>();
            let groups = [parent_group.get(), child_group.get()].map(|id| {
                id.and_then(|id| {
                    let members = db.storage.multi_xacts().unwrap()
                        .multi_xact_members(id, &control).unwrap()?;
                    let result = db.sql(
                        "SELECT xid, mode FROM pg_catalog.pg_get_multixact_members(multixid => $1::xid) WITH ORDINALITY ORDER BY ordinality",
                        &[uqa_sql::SQLParam::Scalar(Value::Str(id.to_string()))],
                    ).unwrap();
                    let expected = members.members().iter().map(|member| (
                        Value::Int(i64::from(member.xid.get())), Value::Str(member.status.sql_name().into())
                    )).collect::<Vec<_>>();
                    assert_eq!(result.columns, ["xid", "mode"]);
                    assert_eq!(result.rows.iter().map(|row| (row["xid"].clone(), row["mode"].clone())).collect::<Vec<_>>(), expected);
                    Some(members.members().to_vec())
                })
            });
            let stored = db
                .sql("SELECT mode FROM stored_members ORDER BY xid::text", &[])
                .unwrap();
            assert_eq!(
                stored
                    .rows
                    .iter()
                    .map(|row| &row["mode"])
                    .collect::<Vec<_>>(),
                [&Value::Str("keysh".into()), &Value::Str("sh".into())]
            );
            (rows, groups)
        },
    );
    let mark = |xmax, retiring_command| {
        Some(Some(TupleVersionMark {
            xmax,
            retiring_command,
        }))
    };
    let group = TupleXmax::MultiXact(child_group.get().unwrap());
    assert_ne!(parent_group.get(), child_group.get());
    let expected_members = |status| {
        Some(vec![
            MultiXactMember {
                xid: locker.raw(),
                status: MultiXactStatus::ForKeyShare,
            },
            MultiXactMember {
                xid: NonZeroU32::new(812).unwrap(),
                status,
            },
        ])
    };
    assert_eq!(
        original.1,
        [expected_members(MultiXactStatus::ForShare), None]
    );
    assert_eq!(
        changed.1,
        [
            expected_members(MultiXactStatus::ForShare),
            expected_members(MultiXactStatus::NoKeyUpdate)
        ]
    );
    assert_eq!(
        original.0,
        [
            mark(locker, None),
            Some(None),
            mark(locker, Some(7)),
            Some(None)
        ]
    );
    assert_eq!(
        changed.0,
        [
            mark(locker, Some(0)),
            mark(group, None),
            mark(group, Some(7)),
            None
        ]
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn tuple_output_commands_follow_sql_statement_lifetimes_through_restore(
    #[case] provider: Provider,
) {
    let (original, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE located(id integer PRIMARY KEY, n integer)",
                &[],
            )
            .unwrap();
            db.sql(
                "BEGIN;
                    SELECT count(*) FROM located;
                    INSERT INTO located VALUES(1,10),(2,20);
                    UPDATE located SET n=99 WHERE id=8;
                    SELECT id FROM located;
                    INSERT INTO located VALUES(3,30);
                    SAVEPOINT before_changes;
                    INSERT INTO located VALUES(7,70);
                    UPDATE located SET n=n+1 WHERE id=7;
                    ROLLBACK TO before_changes;
                    SELECT id FROM located WHERE id=1 FOR KEY SHARE;
                    INSERT INTO located VALUES(4,40);
                    COMMIT",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "BEGIN;
                    UPDATE located SET n=30 WHERE id=3;
                    DELETE FROM located WHERE id=2;
                    WITH first_write AS (INSERT INTO located VALUES(5,50) RETURNING id)
                    INSERT INTO located SELECT id+1,60 FROM first_write;
                    COMMIT",
                &[],
            )
            .unwrap();
        },
        located_commands,
    );
    assert_eq!(original, [(1, 0), (2, 0), (3, 2), (4, 6)]);
    assert_eq!(changed, [(1, 0), (3, 0), (4, 6), (5, 2), (6, 2)]);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn tuple_updater_modes_follow_key_images_through_incremental_restore(#[case] provider: Provider) {
    use uqa_storage::mvcc::{
        MultiXactStatus::{NoKeyUpdate, Update},
        TupleXmax,
    };

    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE TABLE located(id integer PRIMARY KEY, code double precision, detail integer);
                    CREATE UNIQUE INDEX code_key ON located(code) INCLUDE (detail);
                    INSERT INTO located VALUES (1,0,10),(2,2,20),(3,3,30),(4,4,40)", &[]).unwrap();
        },
        |db| {
            db.sql(
                "BEGIN;
                    UPDATE located SET code='-0'::double precision WHERE id=1 RETURNING id;
                    UPDATE located SET detail=detail+1 WHERE id=2;
                    UPDATE located SET code=code WHERE id=3 RETURNING id;
                    DELETE FROM located WHERE id=4;
                    ROLLBACK",
                &[],
            )
            .unwrap();
        },
        |db| {
            let table = db.require_table("located").unwrap();
            let marks = &table.tuple_versions;
            let control = StorageReadControl::with_limit(4 << 20);
            [1, 2, 3, 4].map(|id| {
                marks
                    .read_mark(table.document_id_namespace(), location(db, id), &control)
                    .unwrap()
                    .map(|mark| {
                        let TupleXmax::Transaction(member) = mark.xmax else {
                            panic!("single updater expected")
                        };
                        member.status
                    })
            })
        },
    );
    assert_eq!(initial, [None; 4]);
    assert_eq!(
        changed,
        [
            Some(Update),
            Some(NoKeyUpdate),
            Some(NoKeyUpdate),
            Some(Update)
        ]
    );
}

fn located_commands(db: &Engine) -> Vec<(i64, u32)> {
    let rows = db
        .sql(
            "SELECT id, cmin, located.cmax FROM located ORDER BY id",
            &[],
        )
        .unwrap();
    assert_eq!(
        &rows.column_types[1..],
        &[
            Some(uqa_sql::ColumnType::CommandId),
            Some(uqa_sql::ColumnType::CommandId)
        ]
    );
    rows.rows
        .into_iter()
        .map(|row| {
            let Value::Int(id) = row["id"] else {
                panic!("expected an integer row key")
            };
            let header = metadata(db, DocId::try_from(id).unwrap()).unwrap();
            let command = header.tuple_command_id().expect("tuple insertion command");
            assert_eq!(row["cmin"], Value::Int(i64::from(command)));
            assert_eq!(row["cmax"], row["cmin"]);
            (id, command)
        })
        .collect()
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn retiring_versions_supply_the_stored_old_and_new_commands(#[case] provider: Provider) {
    use Value::{Int, Null};

    let (original, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE located(id integer PRIMARY KEY, n integer);
                 CREATE TABLE recorded(id integer PRIMARY KEY, before_min cid, before_max cid, after_min cid)",
                &[],
            ).unwrap();
            db.sql(
                "BEGIN;
                 UPDATE located SET n=0 WHERE FALSE;
                 INSERT INTO located VALUES (1,10),(2,20);
                 SAVEPOINT child;
                 INSERT INTO located VALUES (3,30);
                 RELEASE child;
                 WITH changed AS (UPDATE located SET n=n+1 WHERE id IN (1,2)
                   RETURNING id,old.cmin,old.cmax,new.cmin AS arriving)
                   INSERT INTO recorded SELECT * FROM changed;
                 WITH removed AS (DELETE FROM located WHERE id=3
                   RETURNING id,old.cmin,old.cmax,new.cmin AS arriving)
                   INSERT INTO recorded SELECT * FROM removed;
                 COMMIT",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "BEGIN;
                 DELETE FROM recorded WHERE id=2;
                 WITH removed AS (DELETE FROM located WHERE id=1
                   RETURNING id,old.cmin,old.cmax,new.cmin AS arriving)
                   INSERT INTO recorded SELECT * FROM removed
                   ON CONFLICT (id) DO UPDATE SET before_min=excluded.before_min,
                   before_max=excluded.before_max, after_min=excluded.after_min;
                 INSERT INTO located VALUES (7,70);
                 WITH removed AS (DELETE FROM located WHERE id=7
                   RETURNING id,old.cmin,old.cmax,new.cmin AS arriving)
                   INSERT INTO recorded SELECT * FROM removed;
                 COMMIT",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "SELECT id,before_min,before_max,after_min FROM recorded ORDER BY id",
                &[],
            )
            .unwrap()
            .rows
            .into_iter()
            .map(|row| {
                ["id", "before_min", "before_max", "after_min"].map(|field| row[field].clone())
            })
            .collect::<Vec<_>>()
        },
    );
    assert_eq!(
        original,
        [
            [Int(1), Int(0), Int(0), Int(3)],
            [Int(2), Int(0), Int(0), Int(3)],
            [Int(3), Int(1), Int(1), Null],
        ]
    );
    assert_eq!(
        changed,
        [
            [Int(1), Int(1), Int(1), Null],
            [Int(3), Int(1), Int(1), Null],
            [Int(7), Int(0), Int(0), Null],
        ]
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn catalog_writes_share_the_tuple_command_sequence_through_restore(#[case] provider: Provider) {
    let (original, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE TABLE located(id integer PRIMARY KEY)", &[])
                .unwrap();
            db.sql(
                "BEGIN;
                INSERT INTO located VALUES (1);
                SET LOCAL work_mem = '8MB';
                INSERT INTO located VALUES (2);
                SAVEPOINT before_catalog;
                CREATE TABLE sample(a integer);
                INSERT INTO located VALUES (3);
                CREATE INDEX sample_ix ON sample(a);
                INSERT INTO located VALUES (4);
                ALTER TABLE sample ADD COLUMN b integer;
                INSERT INTO located VALUES (5);
                ROLLBACK TO before_catalog;
                INSERT INTO located VALUES (6);
                COMMIT",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql("DELETE FROM located WHERE id = 2", &[]).unwrap();
            db.sql(
                "BEGIN;
                SELECT 1;
                INSERT INTO located VALUES (100);
                CREATE TABLE IF NOT EXISTS sample(a integer);
                INSERT INTO located VALUES (101);
                CREATE TABLE IF NOT EXISTS sample(a integer);
                INSERT INTO located VALUES (102);
                ALTER TABLE sample ADD COLUMN IF NOT EXISTS b integer;
                INSERT INTO located VALUES (103);
                ALTER TABLE sample ADD COLUMN IF NOT EXISTS b integer;
                INSERT INTO located VALUES (104);
                CREATE INDEX IF NOT EXISTS sample_ix ON sample(a);
                INSERT INTO located VALUES (105);
                CREATE INDEX IF NOT EXISTS sample_ix ON sample(a);
                INSERT INTO located VALUES (106);
                CREATE INDEX sample_second_ix ON sample(b);
                INSERT INTO located VALUES (107);
                INSERT INTO sample VALUES (2,5);
                INSERT INTO located VALUES (108);
                SELECT a FROM sample;
                INSERT INTO located VALUES (109);
                DROP INDEX IF EXISTS absent_ix;
                INSERT INTO located VALUES (110);
                COMMIT",
                &[],
            )
            .unwrap();
        },
        located_commands,
    );
    assert_eq!(original, [(1, 0), (2, 1), (6, 9)]);
    assert_eq!(
        changed,
        [
            (1, 0),
            (6, 9),
            (100, 0),
            (101, 2),
            (102, 3),
            (103, 5),
            (104, 6),
            (105, 9),
            (106, 10),
            (107, 13),
            (108, 15),
            (109, 16),
            (110, 17),
        ]
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn catalog_registry_commands_and_comments_survive_restore(#[case] provider: Provider) {
    let (original, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE located(id integer PRIMARY KEY); CREATE ROLE observed_owner",
                &[],
            )
            .unwrap();
            db.sql(
                "BEGIN;
                INSERT INTO located VALUES (1);
                CREATE SCHEMA IF NOT EXISTS command_space;
                INSERT INTO located VALUES (2);
                CREATE SCHEMA IF NOT EXISTS command_space;
                INSERT INTO located VALUES (3);
                COMMENT ON ROLE observed_owner IS 'original';
                INSERT INTO located VALUES (4);
                COMMENT ON ROLE observed_owner IS 'original';
                INSERT INTO located VALUES (5);
                COMMIT",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "BEGIN;
                COMMENT ON ROLE observed_owner IS NULL;
                INSERT INTO located VALUES (6);
                COMMENT ON ROLE observed_owner IS NULL;
                INSERT INTO located VALUES (7);
                DELETE FROM located WHERE id = 2;
                COMMIT",
                &[],
            )
            .unwrap();
        },
        |db| {
            let comment = db.sql(
                "SELECT shobj_description('observed_owner'::regrole, 'pg_authid') AS description",
                &[],
            ).unwrap().rows[0]["description"].clone();
            (located_commands(db), comment)
        },
    );
    assert_eq!(original.0, [(1, 0), (2, 2), (3, 3), (4, 5), (5, 7)]);
    assert_eq!(original.1, Value::Str("original".into()));
    assert_eq!(changed.0, [(1, 0), (3, 3), (4, 5), (5, 7), (6, 1), (7, 2)]);
    assert_eq!(changed.1, Value::Null);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn returning_observes_the_version_that_the_statement_publishes(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let db = std::sync::Arc::new(provider.open(&directory.path().join("source")));
    db.sql(
        "CREATE TABLE located(id integer PRIMARY KEY, value integer)",
        &[],
    )
    .unwrap();
    let session = std::sync::Arc::downgrade(&db);
    db.register_scalar_function("staged_location", move |args: &[Value]| {
        let [Value::Int(key)] = args else {
            panic!("expected a row key")
        };
        let session = session.upgrade().unwrap();
        let metadata =
            session.get_query_document_metadata("located", DocId::try_from(*key).unwrap())?;
        Ok(metadata
            .and_then(DocumentMetadata::tuple_location)
            .map_or(Value::Null, |location| {
                Value::TupleIdentifier(location.identifier())
            }))
    })
    .unwrap();
    let mut versions = std::collections::BTreeSet::new();
    for (statement, affected) in [
        ("INSERT INTO located VALUES (1,10),(2,20)", 2),
        ("INSERT INTO located SELECT 3,30", 1),
        ("UPDATE located SET value=value+1 WHERE id IN (1,2)", 2),
        ("INSERT INTO located VALUES(2,40) ON CONFLICT(id) DO UPDATE SET value=excluded.value", 1),
        ("UPDATE located SET id=4 WHERE id=3", 1),
        ("MERGE INTO located USING (VALUES(1,90),(5,50)) AS s(k,v) ON located.id=s.k WHEN MATCHED THEN UPDATE SET value=s.v WHEN NOT MATCHED THEN INSERT VALUES(s.k,s.v)", 2),
    ] {
        let result = db.sql(&format!("{statement} RETURNING located.id, staged_location(located.id) AS address"), &[]).unwrap();
        assert_eq!(result.rows.len(), affected, "{statement}");
        for row in result.rows {
            let Value::Int(id) = row["id"] else { panic!("expected a row key") };
            let published = location(&db, DocId::try_from(id).unwrap());
            assert_eq!(row["address"], Value::TupleIdentifier(published.identifier()), "{statement}");
            assert!(versions.insert(published), "{statement} reused a tuple version");
        }
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn online_backups_restore_committed_versions_while_the_source_holds_row_marks(
    #[case] provider: Provider,
) {
    let directory = tempfile::tempdir().unwrap();
    let source = provider.open(&directory.path().join("source"));
    let repo = repository(&directory.path().join("archive"));
    source
        .sql(
            "CREATE TABLE located(value int); INSERT INTO located VALUES (1),(2),(3)",
            &[],
        )
        .unwrap();
    let parent = capture(&source, &repo, None);
    source.sql("DELETE FROM located WHERE value=1; UPDATE located SET value=4 WHERE value=2; INSERT INTO located VALUES (5)", &[]).unwrap();
    source
        .sql(
            "BEGIN; SAVEPOINT child; SELECT value FROM located FOR UPDATE",
            &[],
        )
        .unwrap();
    let ids = "SELECT transactionid FROM pg_locks WHERE locktype='transactionid' AND granted ORDER BY transactionid::text::bigint";
    let held = source.sql(ids, &[]).unwrap().rows;
    assert_eq!(held.len(), 2);
    let incremental = capture(&source, &repo, Some(parent.backup()));
    let full = capture(&source, &repo, None);
    let control = StorageReadControl::with_limit(32 << 20);
    for (name, root) in [("incremental", incremental), ("full", full)] {
        let authority = Engine::new();
        let mut job = authority
            .begin_restore(
                &repo,
                root.backup(),
                destination(provider, &directory.path().join(name)),
                RestoreOptions::new(32 << 20, 8 << 20),
                &control,
            )
            .unwrap();
        prepare(&mut job);
        let restored = job.publish().unwrap();
        assert!(restored.sql(ids, &[]).unwrap().rows.is_empty());
        let rows = restored
            .sql(
                "SELECT value FROM located ORDER BY value FOR UPDATE NOWAIT",
                &[],
            )
            .unwrap()
            .rows;
        assert_eq!(
            rows.iter().map(|row| &row["value"]).collect::<Vec<_>>(),
            [&Value::Int(3), &Value::Int(4), &Value::Int(5)]
        );
    }
    assert_eq!(source.sql(ids, &[]).unwrap().rows, held);
    source.sql("ROLLBACK", &[]).unwrap();
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn stored_tuple_versions_survive_full_and_incremental_restore(#[case] provider: Provider) {
    let maximum = greatest_id(provider);
    let ids = [0, 7, maximum - 1, maximum];
    let (original, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE TABLE located(value integer)", &[]).unwrap();
            for (id, value) in [(maximum, 1), (0, 2), (7, 3)] {
                db.add_document("located", id, document(value)).unwrap();
            }
            assert_eq!(location(db, maximum), TupleLocation::new(0, 1).unwrap());
            assert_ne!(location(db, 0), location(db, 7));
        },
        |db| {
            let original = location(db, 7);
            db.sql("BEGIN; SAVEPOINT before_change", &[]).unwrap();
            assert!(db
                .update_document_fields("located", 7, document(4), BTreeMap::new())
                .unwrap());
            assert_ne!(location(db, 7), original);
            db.sql("ROLLBACK TO before_change; COMMIT", &[]).unwrap();
            assert_eq!(location(db, 7), original);
            db.sql(
                "BEGIN; SELECT value FROM located WHERE value = 3 FOR UPDATE; COMMIT",
                &[],
            )
            .unwrap();
            assert_eq!(location(db, 7), original);
            db.delete_document("located", 0).unwrap();
            db.update_document_fields("located", 7, document(5), BTreeMap::new())
                .unwrap();
            db.add_document("located", maximum - 1, document(6))
                .unwrap();
        },
        |db| {
            let headers = ids.map(|id| metadata(db, id));
            let rows = db
                .sql("SELECT value,ctid FROM located ORDER BY value", &[])
                .unwrap();
            assert_eq!(
                rows.column_types[1],
                Some(uqa_sql::ColumnType::TupleIdentifier)
            );
            assert_eq!(rows.rows.len(), headers.iter().flatten().count());
            for (id, header) in ids.iter().zip(&headers) {
                if let Some(location) = header.and_then(DocumentMetadata::tuple_location) {
                    let fields = db.get_document("located", *id).unwrap().unwrap();
                    assert!(!fields.contains_key("ctid"));
                    let row = rows
                        .rows
                        .iter()
                        .find(|row| row["value"] == fields["value"])
                        .unwrap();
                    assert_eq!(row["ctid"], Value::TupleIdentifier(location.identifier()));
                }
            }
            headers
        },
    );
    assert!(changed[0].is_none());
    assert_ne!(
        original[1].unwrap().tuple_location(),
        changed[1].unwrap().tuple_location()
    );
    assert!(original[2].is_none());
    assert!(changed[2].unwrap().tuple_location().is_some());
    assert_eq!(original[3], changed[3]);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn sql_rewrites_and_storage_replacement_use_the_owning_generation(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open(&directory.path().join("source"));
    db.sql(
        "CREATE TABLE located(id integer PRIMARY KEY, value integer)",
        &[],
    )
    .unwrap();
    db.sql("BEGIN; INSERT INTO located VALUES (1, 10)", &[])
        .unwrap();
    let aborted = location(&db, 1);
    db.sql("ROLLBACK; INSERT INTO located VALUES (1, 20)", &[])
        .unwrap();
    let inserted = location(&db, 1);
    assert_ne!(aborted, inserted);
    db.sql(
        "BEGIN; SELECT * FROM located FOR NO KEY UPDATE; SELECT * FROM located FOR UPDATE",
        &[],
    )
    .unwrap();
    assert_eq!(location(&db, 1), inserted);
    db.sql("UPDATE located SET value = 30 WHERE id = 1", &[])
        .unwrap();
    let updated = location(&db, 1);
    assert_ne!(updated, inserted);
    db.sql(
        "COMMIT; BEGIN; TRUNCATE located; INSERT INTO located VALUES (1, 40)",
        &[],
    )
    .unwrap();
    let first = TupleLocation::new(0, 1).unwrap();
    assert_eq!(location(&db, 1), first);
    db.sql("ROLLBACK", &[]).unwrap();
    assert_eq!(location(&db, 1), updated);
    db.sql("TRUNCATE located; INSERT INTO located VALUES (1, 50)", &[])
        .unwrap();
    assert_eq!(location(&db, 1), first);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn empty_table_restores_its_tuple_allocation_floor(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open(&directory.path().join("source"));
    let repo = repository(&directory.path().join("archive"));
    db.sql("CREATE TABLE located(value integer)", &[]).unwrap();
    db.add_document("located", 0, document(1)).unwrap();
    let deleted = location(&db, 0);
    let parent = capture(&db, &repo, None);
    // Move the source XID beyond a fresh database's first reader.
    for _ in 0..16 {
        db.row_locks.allocate_transaction_xid().unwrap();
    }
    db.delete_document("located", 0).unwrap();
    let retired = retired_heap_slots(&db, "located", [deleted])[&deleted];
    let incremental = capture(&db, &repo, Some(parent.backup()));
    let full = capture(&db, &repo, None);
    let control = StorageReadControl::with_limit(32 << 20);
    let authority = Engine::new();
    let next = [("incremental", incremental), ("full", full)].map(|(name, root)| {
        let path = directory.path().join(name);
        let mut job = authority
            .begin_restore(
                &repo,
                root.backup(),
                destination(provider, &path),
                RestoreOptions::new(32 << 20, 8 << 20),
                &control,
            )
            .unwrap();
        prepare(&mut job);
        let restored = job.publish().unwrap();
        assert!(metadata(&restored, 0).is_none());
        let held = restored
            .row_locks
            .activate_transaction_snapshot(restored.session_id, None, None)
            .unwrap()
            .retain();
        let first = restored.row_locks.allocate_transaction_xid().unwrap();
        assert!(
            first < retired.get(),
            "fresh reader already passed the archived XID"
        );
        for xid in first + 1..=retired.get() {
            assert_eq!(restored.row_locks.allocate_transaction_xid().unwrap(), xid);
        }
        assert!(physical_record(&restored, deleted).is_some());
        restored.sql("VACUUM located", &[]).unwrap();
        assert_eq!(physical_record(&restored, deleted), None);
        assert!(retired_heap_slots(&restored, "located", [deleted]).is_empty());
        drop(held);
        restored.add_document("located", 0, document(2)).unwrap();
        location(&restored, 0)
    });
    assert!(next[0] > deleted);
    assert_eq!(next[0], next[1]);
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn independent_sessions_reserve_different_tuple_blocks_and_reopen(#[case] provider: Provider) {
    let temporary = tempfile::tempdir().unwrap();
    let path = temporary.path().join("source");
    let db = provider.open(&path);
    db.sql("CREATE TABLE located(value integer)", &[]).unwrap();
    let peer = db.new_session().unwrap();
    db.add_document("located", 7, document(1)).unwrap();
    peer.add_document("located", 8, document(2)).unwrap();
    let first = location(&db, 7);
    let second = location(&peer, 8);
    assert_ne!(first.block(), second.block());
    drop((db, peer));
    let reopened = provider.open(&path);
    assert_eq!(location(&reopened, 7), first);
    assert_eq!(location(&reopened, 8), second);
    reopened.delete_document("located", 8).unwrap();
    reopened.add_document("located", 8, document(3)).unwrap();
    assert_ne!(location(&reopened, 8), second);
}

#[test]
fn serialized_provider_reopens_the_tuple_floor_after_deletion() {
    use std::sync::Arc;
    use uqa_storage_sqlite::{Catalog, ManagedConnection, SQLiteStorageBackend};
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("serialized");
    let open = || {
        let connection = ManagedConnection::open(&path).unwrap();
        let catalog = Catalog::open(connection.clone()).unwrap();
        Engine::from_persistent_backends(
            Arc::new(catalog),
            Arc::new(SQLiteStorageBackend::new(connection)),
        )
        .unwrap()
    };
    let db = open();
    db.sql("CREATE TABLE located(value integer)", &[]).unwrap();
    assert!(db
        .storage
        .backend
        .as_ref()
        .unwrap()
        .identifier_allocator()
        .is_none());
    db.add_document("located", 9, document(3)).unwrap();
    let first = location(&db, 9);
    db.delete_document("located", 9).unwrap();
    db.sql("BEGIN; INSERT INTO located VALUES (4)", &[])
        .unwrap();
    let slot = db
        .get_query_document_metadata("located", db.table_doc_ids("located").unwrap()[0])
        .unwrap()
        .unwrap()
        .tuple_location()
        .unwrap();
    db.sql("ROLLBACK", &[]).unwrap();
    db.sql("VACUUM located", &[]).unwrap();
    let state = db.require_table("located").unwrap();
    let reads = StorageReadControl::with_limit(4 << 20);
    let directory = db.storage.tuple_mark_writer(&state.tuple_versions).unwrap();
    assert!(directory
        .read_record(state.document_id_namespace(), slot, &reads)
        .unwrap()
        .is_none());
    drop(db);
    let reopened = open();
    reopened.add_document("located", 18, document(6)).unwrap();
    assert!(location(&reopened, 18) > first);
    reopened.sql("TRUNCATE located", &[]).unwrap();
    reopened.add_document("located", 9, document(7)).unwrap();
    assert_eq!(location(&reopened, 9), first);
}

#[rstest::rstest]
#[case::missing(None, "missing document tuple location")]
#[case::unallocated(TupleLocation::new(1, 1), "outside the captured table allocation")]
fn memory_restore_rejects_a_document_without_an_allocated_location(
    #[case] location: Option<TupleLocation>,
    #[case] diagnostic: &str,
) {
    let directory = tempfile::tempdir().unwrap();
    let repository = repository(&directory.path().join("archive"));
    let source = Engine::new();
    source
        .sql(
            "CREATE TABLE located(value integer); INSERT INTO located VALUES (1)",
            &[],
        )
        .unwrap();
    let parent = capture(&source, &repository, None);
    let table = source.require_table("located").unwrap();
    source.sql("BEGIN", &[]).unwrap();
    source.prepare_explicit_transaction_writer().unwrap();
    let metadata = DocumentMetadata::with_tuple_xmin(42);
    let metadata = location.map_or(metadata, |location| metadata.with_tuple_location(location));
    table
        .document_store
        .write()
        .put_stored(7, StoredDocument::with_metadata(document(2), metadata))
        .unwrap();
    source.sql("COMMIT", &[]).unwrap();
    let child = capture(&source, &repository, Some(parent.backup()));
    let full = capture(&source, &repository, None);
    let control = StorageReadControl::with_limit(32 << 20);
    for root in [child, full] {
        let owner = Engine::new();
        let job = owner
            .begin_restore(
                &repository,
                root.backup(),
                super::RestoreDestination::Memory,
                RestoreOptions::new(32 << 20, 8 << 20),
                &control,
            )
            .unwrap();
        super::assert_unusable(job, diagnostic);
    }
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn missing_or_unknown_tuple_storage_format_rejects_the_private_backup_candidate(
    #[case] provider: Provider,
    #[values("uqa.storage.tuple_locations", "uqa.catalog.relation_tuple_locations")] format: &str,
    #[values(None, Some("2"))] value: Option<&str>,
) {
    let root = tempfile::tempdir().unwrap();
    let repo = repository(&root.path().join("archive"));
    let db = provider.open(&root.path().join("source"));
    db.sql("BEGIN", &[]).unwrap();
    db.prepare_explicit_transaction_writer().unwrap();
    let catalog = db.storage.catalog.as_ref().unwrap();
    let diagnostic = if let Some(value) = value {
        catalog.set_metadata(format, value).unwrap();
        "unsupported tuple location format"
    } else {
        catalog.delete_metadata(format).unwrap();
        "missing tuple location format"
    };
    db.sql("COMMIT", &[]).unwrap();
    let saved = capture(&db, &repo, None);
    let control = StorageReadControl::with_limit(32 << 20);
    let dest = root.path().join("destination");
    let authority = Engine::new();
    let job = authority
        .begin_restore(
            &repo,
            saved.backup(),
            destination(provider, &dest),
            RestoreOptions::new(32 << 20, 8 << 20),
            &control,
        )
        .unwrap();
    super::assert_unusable(job, diagnostic);
    assert!(!dest.join("database").exists());
}
