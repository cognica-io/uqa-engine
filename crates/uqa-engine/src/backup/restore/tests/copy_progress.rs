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
fn restore_copy_data_view_bindings_and_progress_function_grants(#[case] provider: Provider) {
    let (parent, child) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE ROLE first_reader; CREATE ROLE next_reader;
                REVOKE EXECUTE ON FUNCTION pg_catalog.pg_stat_get_progress_info(text) FROM PUBLIC;
                GRANT EXECUTE ON FUNCTION pg_catalog.pg_stat_get_progress_info(text) TO first_reader;
                CREATE TABLE imported(id int primary key, value text);
                CREATE VIEW this_copy AS SELECT command,relid,bytes_processed,tuples_processed
                  FROM pg_catalog.pg_stat_progress_copy WHERE pid=pg_backend_pid()", &[]).unwrap();
            assert_eq!(
                db.copy_from(
                    "COPY imported FROM STDIN",
                    &b"1\tone\n2\ttwo\n3\tthree\n"[..]
                )
                .unwrap(),
                3
            );
        },
        |db| {
            db.sql("REVOKE EXECUTE ON FUNCTION pg_catalog.pg_stat_get_progress_info(text) FROM first_reader;
                GRANT EXECUTE ON FUNCTION pg_catalog.pg_stat_get_progress_info(text) TO next_reader;
                UPDATE imported SET value='changed' WHERE id=1; DELETE FROM imported WHERE id=2",&[]).unwrap();
            assert_eq!(
                db.copy_from("COPY imported FROM STDIN", &b"4\tfour\n"[..])
                    .unwrap(),
                1
            );
            let error = db
                .copy_from("COPY imported FROM STDIN", &b"5\tfive\nbad\tbad\n"[..])
                .unwrap_err();
            assert_eq!(error.sqlstate(), Some("22P02"));
        },
        |db| {
            assert!(db
                .sql("SELECT * FROM this_copy", &[])
                .unwrap()
                .rows
                .is_empty());
            let mut current = Vec::new();
            assert_eq!(
                db.copy_to("COPY (SELECT * FROM this_copy) TO STDOUT", &mut current)
                    .unwrap(),
                1
            );
            assert_eq!(current, b"COPY TO\t0\t0\t0\n");
            let mut contents = Vec::new();
            db.copy_to(
                "COPY (SELECT * FROM imported ORDER BY id) TO STDOUT",
                &mut contents,
            )
            .unwrap();
            let allowed = ["first_reader", "next_reader"].map(|role| {
                db.sql(&format!("SET ROLE {role}"), &[]).unwrap();
                let result = db.sql(
                    "SELECT count(*) AS n FROM pg_catalog.pg_stat_get_progress_info('COPY')",
                    &[],
                );
                db.sql("RESET ROLE", &[]).unwrap();
                match result {
                    Ok(rows) => {
                        assert_eq!(rows.rows[0]["n"], Value::Int(0));
                        true
                    }
                    Err(error) => {
                        assert_eq!(error.sqlstate(), Some("42501"));
                        false
                    }
                }
            });
            (String::from_utf8(contents).unwrap(), allowed)
        },
    );
    assert_eq!(parent, ("1\tone\n2\ttwo\n3\tthree\n".into(), [true, false]));
    assert_eq!(
        child,
        ("1\tchanged\n3\tthree\n4\tfour\n".into(), [false, true])
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn filtered_copy_restores_rows_and_consumed_defaults(#[case] provider: Provider) {
    use super::providers::{compare_live_and_restored, Observation};
    use crate::tests::providers::stored_sequence_position;
    let last = |db: &crate::Engine| {
        db.sql("SELECT last_value FROM batch_id_seq", &[])
            .unwrap()
            .rows[0]["last_value"]
            .clone()
    };
    let ((before, _), (after, _)) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open(path);
            db.sql("CREATE TABLE batch(id serial,x integer)", &[])
                .unwrap();
            assert_eq!(
                db.copy_from("COPY batch(x) FROM STDIN WHERE x>0", &b"1\n-1\n2\n3\n"[..])
                    .unwrap(),
                3
            );
            assert_eq!(last(&db), Value::Int(4));
            (db, ())
        },
        |db| {
            db.sql(
                "UPDATE batch SET x=5 WHERE x=2; DELETE FROM batch WHERE x=3",
                &[],
            )
            .unwrap();
            assert_eq!(
                db.copy_from("COPY batch(x) FROM STDIN WHERE x>0", &b"-3\n4\n-4\n"[..])
                    .unwrap(),
                1
            );
            assert_eq!(last(db), Value::Int(7));
        },
        |db, side| {
            let mut data = Vec::new();
            db.copy_to(
                "COPY (SELECT id,x FROM batch ORDER BY id) TO STDOUT",
                &mut data,
            )
            .unwrap();
            let stored = stored_sequence_position(db, "batch_id_seq");
            let state = db.sequence_state("batch_id_seq").unwrap().unwrap().1;
            assert!(state.called);
            if side == Observation::Restored {
                assert_eq!((state.current, state.called, state.log_count), stored);
                assert_eq!(last(db), Value::Int(stored.0));
                let next = db.sql("SELECT nextval('batch_id_seq') AS n", &[]).unwrap();
                assert_eq!(next.rows[0]["n"], Value::Int(stored.0 + state.increment));
            } else if db.is_persistent() {
                assert_eq!(stored.0, state.current + state.log_count * state.increment);
            }
            (String::from_utf8(data).unwrap(), stored)
        },
    );
    assert_eq!(before, "1\t1\n3\t2\n4\t3\n");
    assert_eq!(after, "1\t1\n3\t5\n6\t4\n");
}
