//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_full_and_incremental_restores;
use crate::tests::providers::Provider;
use uqa_core::Value;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn stored_table_counter_bindings_use_the_restored_database(#[case] provider: Provider) {
    let source = std::cell::OnceCell::new();
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            source
                .set(std::sync::Arc::downgrade(&db.statistics))
                .unwrap();
            db.sql(
                "CREATE ROLE previous; CREATE ROLE incoming;
                GRANT EXECUTE ON FUNCTION pg_stat_reset_single_table_counters(oid) TO previous;
                CREATE SCHEMA tracked;
                CREATE TABLE tracked.events (id int, v int);
                INSERT INTO tracked.events VALUES (1,10),(2,20),(3,30);
                CREATE VIEW tracked.activity AS SELECT
                    pg_stat_get_tuples_inserted('tracked.events'::regclass) AS published,
                    pg_stat_get_xact_tuples_inserted('tracked.events'::regclass) AS pending;
                SELECT pg_stat_force_next_flush()",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "REVOKE EXECUTE ON FUNCTION pg_stat_reset_single_table_counters(oid) FROM previous;
                GRANT EXECUTE ON FUNCTION pg_stat_reset_single_table_counters(oid) TO incoming;
                DELETE FROM tracked.events WHERE id=1;
                UPDATE tracked.events SET v=25 WHERE id=2;
                INSERT INTO tracked.events VALUES (4,40);
                SELECT pg_stat_force_next_flush()",
                &[],
            )
            .unwrap();
        },
        |db| {
            let original = source
                .get()
                .unwrap()
                .ptr_eq(&std::sync::Arc::downgrade(&db.statistics));
            let rows = db
                .sql("SELECT id,v FROM tracked.events ORDER BY id", &[])
                .unwrap()
                .rows;
            let values: Vec<_> = rows.into_iter().map(|row| row["v"].clone()).collect();
            let access = ["previous","incoming"].map(|role|db.sql(&format!("SELECT has_function_privilege('{role}','pg_stat_reset_single_table_counters(oid)','EXECUTE') AS allowed"), &[]).unwrap().rows[0]["allowed"].clone());

            let read = || {
                db.sql("SELECT * FROM tracked.activity", &[])
                    .unwrap()
                    .rows
                    .remove(0)
            };
            let initial = read();
            assert_eq!(initial["pending"], Value::Int(0));
            assert_eq!(initial["published"] != Value::Int(0), original);
            db.sql(
                "SELECT pg_stat_reset_single_table_counters('tracked.events'::regclass);
                BEGIN; INSERT INTO tracked.events VALUES (5,50)",
                &[],
            )
            .unwrap();
            let active = read();
            assert_eq!(active["published"], Value::Int(0));
            assert_eq!(active["pending"], Value::Int(1));
            db.sql("ROLLBACK; SELECT pg_stat_force_next_flush()", &[])
                .unwrap();
            let after = read();
            assert_eq!(after["published"], Value::Int(1));
            assert_eq!(after["pending"], Value::Int(0));
            (values, access)
        },
    );
    assert_eq!(initial.0, [10, 20, 30].map(Value::Int));
    assert_eq!(changed.0, [25, 30, 40].map(Value::Int));
    assert_eq!(initial.1, [true, false].map(Value::Bool));
    assert_eq!(changed.1, [false, true].map(Value::Bool));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_index_views_follow_the_snapshot_and_count_new_scans(#[case] provider: Provider) {
    let source = std::cell::OnceCell::new();
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            source
                .set(std::sync::Arc::downgrade(&db.statistics))
                .unwrap();
            // Keep the heap unmeasured until the later index build.
            db.sql(
                "CREATE SCHEMA usage;
                 CREATE TABLE usage.events(id integer PRIMARY KEY, v integer, k integer)
                 WITH (autovacuum_enabled=false);
                 CREATE INDEX earlier ON usage.events(v);
                 CREATE INDEX retained ON usage.events(k);
                 CREATE VIEW usage.activity AS
                     SELECT indexrelid, indexrelname, idx_scan, idx_tup_read, idx_tup_fetch,
                            pg_stat_get_numscans(indexrelid) AS scans
                     FROM pg_catalog.pg_stat_user_indexes
                     WHERE schemaname = 'usage' AND relname = 'events';
                 INSERT INTO usage.events VALUES (1,10,70), (2,20,80);
                 SELECT v FROM usage.events WHERE id=1;
                 SELECT pg_stat_force_next_flush()",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "DROP INDEX usage.earlier;
                 ALTER INDEX usage.retained RENAME TO renamed;
                 CREATE INDEX later ON usage.events(v);
                 DELETE FROM usage.events WHERE id=1;
                 UPDATE usage.events SET v=25 WHERE id=2;
                 INSERT INTO usage.events VALUES (3,30,90);
                 SELECT v FROM usage.events WHERE id=3;
                 SELECT pg_stat_force_next_flush()",
                &[],
            )
            .unwrap();
        },
        |db| {
            let original = source
                .get()
                .unwrap()
                .ptr_eq(&std::sync::Arc::downgrade(&db.statistics));
            let read = || {
                db.sql("SELECT * FROM usage.activity ORDER BY indexrelname", &[])
                    .unwrap()
                    .rows
            };
            let before = read();
            assert_eq!(before.len(), 3);
            let primary = before
                .iter()
                .find(|record| record["indexrelname"] == Value::Str("events_pkey".into()))
                .unwrap();
            assert_eq!(primary["idx_scan"] != Value::Int(0), original);
            if !original {
                for row in &before {
                    assert_eq!(row["scans"], Value::Int(0));
                    assert_eq!(row["idx_scan"], Value::Int(0));
                    assert_eq!(row["idx_tup_read"], Value::Int(0));
                    assert_eq!(row["idx_tup_fetch"], Value::Int(0));
                }
            }
            db.sql(
                "SELECT pg_stat_reset_single_table_counters(indexrelid) FROM usage.activity",
                &[],
            )
            .unwrap();
            // Building the new index measures the populated heap. PostgreSQL
            // then prefers a sequential scan of this single page. The original
            // indexes were built while the table was empty.
            let measured = before
                .iter()
                .any(|row| row["indexrelname"] == Value::Str("later".into()));
            let explanation = db
                .sql(
                    "EXPLAIN (COSTS OFF) SELECT v FROM usage.events WHERE id=2",
                    &[],
                )
                .unwrap();
            let node = if measured {
                "Seq Scan on events"
            } else {
                "Index Scan using events_pkey on events"
            };
            assert_eq!(explanation.rows[0]["QUERY PLAN"], Value::Str(node.into()));
            let result = db
                .sql("SELECT v FROM usage.events WHERE id=2", &[])
                .unwrap();
            db.sql("SELECT pg_stat_force_next_flush()", &[]).unwrap();
            let observed = read();
            for record in &observed {
                let expected = Value::Int(i64::from(
                    !measured && record["indexrelid"] == primary["indexrelid"],
                ));
                for column in ["idx_scan", "scans", "idx_tup_read", "idx_tup_fetch"] {
                    assert_eq!(record[column], expected, "{record:?}");
                }
            }
            let names: Vec<_> = observed
                .iter()
                .map(|row| row["indexrelname"].clone())
                .collect();
            let identities: Vec<_> = observed
                .iter()
                .map(|row| row["indexrelid"].clone())
                .collect();
            (names, identities, result.rows[0]["v"].clone())
        },
    );
    assert_eq!(
        initial.0,
        ["earlier", "events_pkey", "retained"].map(|name| Value::Str(name.into()))
    );
    assert_eq!(
        changed.0,
        ["events_pkey", "later", "renamed"].map(|name| Value::Str(name.into()))
    );
    assert_eq!(initial.1[1], changed.1[0]);
    assert_eq!(initial.1[2], changed.1[2]);
    assert_ne!(initial.1[0], changed.1[1]);
    assert_eq!((initial.2, changed.2), (Value::Int(20), Value::Int(25)));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_io_views_keep_sequence_and_vector_bindings_but_start_new_counters(
    #[case] provider: Provider,
) {
    let source = std::cell::OnceCell::new();
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            source
                .set(std::sync::Arc::downgrade(&db.statistics))
                .unwrap();
            create_io_sources(db);
        },
        |db| {
            db.sql(
                "DROP SEQUENCE io.before_change;
                 CREATE SEQUENCE io.after_change;
                 SELECT setval('io.s', 12);
                 INSERT INTO io.embeddings VALUES (3,ARRAY[-1.0,0.0]);
                 SELECT pg_stat_force_next_flush()",
                &[],
            )
            .unwrap();
        },
        |db| {
            let original = source
                .get()
                .unwrap()
                .ptr_eq(&std::sync::Arc::downgrade(&db.statistics));
            let positions = || {
                db.sql("SELECT * FROM io.positions ORDER BY relname", &[])
                    .unwrap()
                    .rows
            };
            let pages = || db.sql("SELECT * FROM io.pages", &[]).unwrap().rows;
            let before = positions();
            let index = pages();
            assert_eq!(index.len(), 1);
            assert_eq!(before.len(), 3);
            if !original {
                for entry in &before {
                    assert_eq!(entry["requests"], Value::Int(0));
                    assert_eq!(entry["hits"], Value::Int(0));
                }
                assert_eq!(index[0]["idx_blks_read"], Value::Int(0));
                assert_eq!(index[0]["idx_blks_hit"], Value::Int(0));
            }
            db.sql(
                "SET track_io_timing=on;
                 SELECT pg_stat_reset_shared('io');
                 SELECT pg_stat_reset_backend_stats(pg_backend_pid());
                 SELECT pg_stat_reset_single_table_counters(relid) FROM io.positions;
                    SELECT pg_stat_reset_single_table_counters(indexrelid) FROM io.pages",
                &[],
            )
            .unwrap();
            let position = db.sql("SELECT last_value FROM io.s", &[]).unwrap();
            let result = db
                .sql(
                    "SELECT id FROM io.embeddings WHERE knn_match(v, ARRAY[1.0,0.0],3) ORDER BY id",
                    &[],
                )
                .unwrap();
            db.sql("SELECT pg_stat_force_next_flush()", &[]).unwrap();
            let observed = pages();
            let entry = &observed[0];
            assert_eq!(entry["idx_blks_read"], entry["total_read"]);
            assert_eq!(entry["idx_blks_hit"], entry["total_hit"]);
            assert!(entry["total_read"] != Value::Int(0) || entry["total_hit"] != Value::Int(0));
            let bytes = uqa_storage::diskann_index::format::PAGE_BYTES;
            for report in [
                "pg_catalog.pg_stat_io",
                "pg_catalog.pg_stat_get_backend_io(pg_backend_pid())",
            ] {
                let usage=db.sql(&format!("SELECT reads,hits,read_bytes=reads*{bytes} AS units,
                     (read_time>0)=(reads>0) AS timed,stats_reset IS NOT NULL AS reset
                     FROM {report} WHERE backend_type='client backend' AND object='relation' AND context='normal'"),&[]).unwrap().rows;
                assert_eq!(usage.len(), 1);
                assert_eq!(usage[0]["reads"], entry["idx_blks_read"]);
                let Value::Int(hits) = entry["idx_blks_hit"] else {
                    panic!("index hit count")
                };
                assert_eq!(usage[0]["hits"], Value::Int(hits + 1));
                for field in ["units", "timed", "reset"] {
                    assert_eq!(usage[0][field], Value::Bool(true), "{field} in {report}");
                }
            }
            let rows = positions();
            for row in &rows {
                let expected = Value::Int(i64::from(row["relname"] == Value::Str("s".into())));
                for field in ["hits", "requests", "blks_hit"] {
                    assert_eq!(row[field], expected);
                }
                assert_eq!(row["blks_read"], Value::Int(0));
            }
            (
                rows,
                entry["indexrelid"].clone(),
                position.rows[0]["last_value"].clone(),
                result.rows,
            )
        },
    );
    assert_eq!(initial.0[0]["relname"], Value::Str("before_change".into()));
    assert_eq!(changed.0[0]["relname"], Value::Str("after_change".into()));
    assert_eq!(initial.0[2], changed.0[2]);
    assert_eq!(initial.1, changed.1);
    assert_eq!(initial.2, Value::Int(1));
    assert_eq!(changed.2, Value::Int(12));
    assert_eq!(initial.3.len(), 2);
    assert_eq!(changed.3.len(), 3);
}

fn create_io_sources(db: &crate::Engine) {
    db.sql(
        "CREATE SCHEMA io;
                 CREATE SEQUENCE io.s;
                 CREATE SEQUENCE io.before_change;
                 CREATE SEQUENCE io.unchanged;
                 CREATE TABLE io.embeddings(id int, v vector(2));
                 INSERT INTO io.embeddings VALUES (1,ARRAY[1.0,0.0]),(2,ARRAY[0.0,1.0]);
                 CREATE INDEX embeddings_search ON io.embeddings USING diskann (v);
                 CREATE VIEW io.positions AS SELECT relid, relname, blks_read, blks_hit,
                       pg_stat_get_blocks_fetched(relid) AS requests,
                       pg_stat_get_blocks_hit(relid) AS hits
                    FROM pg_catalog.pg_statio_user_sequences WHERE schemaname='io';
                 CREATE VIEW io.pages AS SELECT i.indexrelid, i.idx_blks_read, i.idx_blks_hit,
                        t.idx_blks_read AS total_read, t.idx_blks_hit AS total_hit
                    FROM pg_catalog.pg_statio_all_indexes i JOIN pg_catalog.pg_statio_user_tables t
                    ON i.relid=t.relid WHERE i.schemaname='io' AND i.relname='embeddings';
                 SELECT nextval('io.s'); SELECT pg_stat_force_next_flush()",
        &[],
    )
    .unwrap();
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_database_counters_track_the_new_database_and_retain_reset_grants(
    #[case] provider: Provider,
) {
    let source = std::cell::OnceCell::new();
    let (first, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            source
                .set(std::sync::Arc::downgrade(&db.statistics))
                .unwrap();
            db.sql("CREATE ROLE old_reader;
                    CREATE ROLE new_reader;
                    GRANT EXECUTE ON FUNCTION pg_stat_reset() TO old_reader;
                    CREATE TABLE events (id int primary key);
                    INSERT INTO events VALUES (1),(2);
                    CREATE VIEW activity AS SELECT datid,tup_inserted,pg_stat_get_db_tuples_inserted(datid) AS received
                        FROM pg_catalog.pg_stat_database WHERE datname=current_database();
                    CREATE VIEW cancellations AS SELECT datname,confl_deadlock FROM pg_catalog.pg_stat_database_conflicts;
                    SELECT pg_stat_force_next_flush()", &[]).unwrap();
        },
        |db| {
            db.sql(
                "REVOKE EXECUTE ON FUNCTION pg_stat_reset() FROM old_reader;
                    GRANT EXECUTE ON FUNCTION pg_stat_reset() TO new_reader;
                    DELETE FROM events WHERE id=1;
                    INSERT INTO events VALUES (3);
                    SELECT pg_stat_force_next_flush()",
                &[],
            )
            .unwrap();
        },
        |db| {
            let original = source
                .get()
                .unwrap()
                .ptr_eq(&std::sync::Arc::downgrade(&db.statistics));
            let access = ["old_reader","new_reader"].map(|role|db.sql(&format!("SELECT has_function_privilege('{role}','pg_stat_reset()','EXECUTE') AS allowed"), &[]).unwrap().rows[0]["allowed"].clone());
            let read = || {
                let observed = db.sql("SELECT * FROM activity", &[]).unwrap().rows;
                assert_eq!(observed.len(), 1);
                assert_eq!(observed[0]["tup_inserted"], observed[0]["received"]);
                observed[0]["received"].clone()
            };
            assert_eq!(read() != Value::Int(0), original);
            let conflicts = db
                .sql("SELECT * FROM cancellations ORDER BY datname", &[])
                .unwrap()
                .rows;
            let events = db
                .sql("SELECT id FROM events ORDER BY id", &[])
                .unwrap()
                .rows;
            db.sql("SELECT pg_stat_reset(); BEGIN; INSERT INTO events VALUES (4); SELECT pg_stat_force_next_flush(); ROLLBACK",&[]).unwrap();
            assert_eq!(read(), Value::Int(1));
            (access, conflicts, events)
        },
    );
    assert_eq!(first.0, [Value::Bool(true), Value::Bool(false)]);
    assert_eq!(changed.0, [Value::Bool(false), Value::Bool(true)]);
    assert_eq!(first.1, changed.1);
    assert_eq!(first.2[0]["id"], Value::Int(1));
    assert_eq!(changed.2[0]["id"], Value::Int(2));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_server_reports_bind_to_new_owners_and_preserve_grants(#[case] provider: Provider) {
    let (first, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE ROLE first_observer; CREATE ROLE next_observer;
                GRANT EXECUTE ON FUNCTION pg_stat_reset_shared(text) TO first_observer;
                CREATE VIEW traffic AS SELECT backend_type,object,context,stats_reset IS NOT NULL AS active FROM pg_catalog.pg_stat_io;
                CREATE VIEW archive AS SELECT archived_count,failed_count FROM pg_catalog.pg_stat_archiver;
                CREATE VIEW cache AS SELECT name,blks_read FROM pg_stat_get_slru();
                CREATE VIEW journal AS SELECT wal_records,wal_fpi,wal_bytes FROM pg_catalog.pg_stat_wal;
                SELECT pg_stat_reset_shared(NULL)",&[]).unwrap();
        },
        |db| {
            db.sql("DROP VIEW archive;
                CREATE VIEW prefetch AS SELECT prefetch,wal_distance FROM pg_catalog.pg_stat_recovery_prefetch;
                REVOKE EXECUTE ON FUNCTION pg_stat_reset_shared(text) FROM first_observer;
                GRANT EXECUTE ON FUNCTION pg_stat_reset_shared(text) TO next_observer;
                CREATE OR REPLACE VIEW journal AS SELECT wal_records,wal_fpi,wal_bytes,wal_buffers_full FROM pg_catalog.pg_stat_get_wal();
                SELECT pg_stat_reset_slru('transaction')",&[]).unwrap();
        },
        |db| {
            let read = |sql: &str| db.sql(sql, &[]).unwrap().rows;
            let allowed=["first_observer","next_observer"].map(|role|read(&format!("SELECT has_function_privilege('{role}','pg_stat_reset_shared(text)','EXECUTE') AS allowed"))[0]["allowed"].clone());
            let traffic = read("SELECT * FROM traffic ORDER BY 1,2,3");
            let slru = read("SELECT * FROM cache ORDER BY name");
            let journal = read("SELECT * FROM journal");
            let current=read("SELECT relname FROM pg_class WHERE relname IN ('archive','prefetch') ORDER BY relname");
            let previous = read("SELECT stats_reset FROM pg_stat_checkpointer");
            db.sql("SELECT pg_stat_reset_shared('checkpointer')", &[])
                .unwrap();
            let updated = read("SELECT pg_stat_get_checkpointer_stat_reset_time() AS stats_reset");
            assert_ne!(updated, previous);
            (allowed, traffic, slru, journal, current)
        },
    );
    assert_eq!(first.0, [Value::Bool(true), Value::Bool(false)]);
    assert_eq!(changed.0, [Value::Bool(false), Value::Bool(true)]);
    assert_eq!(first.1, changed.1);
    assert_eq!(first.2, changed.2);
    assert!(!first.3[0].contains_key("wal_buffers_full"));
    assert!(changed.3[0].contains_key("wal_buffers_full"));
    assert_eq!(first.4[0]["relname"], Value::Str("archive".into()));
    assert_eq!(changed.4[0]["relname"], Value::Str("prefetch".into()));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn visible_counts_follow_restored_inserts_updates_and_deletes(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE counted(id int PRIMARY KEY, body text);
                 INSERT INTO counted VALUES (1, 'old'), (2, NULL), (3, 'stable');
                 CREATE TABLE untouched(id int);
                 INSERT INTO untouched VALUES (1);
                 CREATE TABLE emptied(id int);
                 INSERT INTO emptied VALUES (1), (2)",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "UPDATE counted SET body = NULL WHERE id = 1;
                 DELETE FROM counted WHERE id = 2;
                 INSERT INTO counted VALUES (4, repeat('x', 24576)), (5, NULL);
                 DELETE FROM emptied",
                &[],
            )
            .unwrap();
        },
        |db| {
            let count = |sql| db.sql(sql, &[]).unwrap().rows[0]["n"].clone();
            [
                count("SELECT count(*) AS n FROM counted"),
                count("SELECT pg_catalog.count(*) AS n FROM counted"),
                count("SELECT count(body) AS n FROM counted"),
                count("SELECT count(*) FILTER (WHERE body IS NULL) AS n FROM counted"),
                count("SELECT count(*) AS n FROM counted WHERE id > 2"),
                count("SELECT count(*) AS n FROM untouched"),
                count("SELECT count(*) AS n FROM emptied"),
            ]
        },
    );
    assert_eq!(initial, [3, 3, 2, 1, 1, 1, 2].map(Value::Int));
    assert_eq!(changed, [4, 4, 2, 2, 3, 1, 0].map(Value::Int));
}
