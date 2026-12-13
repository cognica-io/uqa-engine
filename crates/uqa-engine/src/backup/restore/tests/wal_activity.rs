//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::{compare_live_and_restored, Observation};
use crate::{
    tests::{providers::Provider, wal_activity::source},
    ClientConnection,
};
use uqa_core::Value;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn only_persistent_slots_and_catalog_bindings_survive_restoration(#[case] provider: Provider) {
    let (before, after) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open(path);
            db.sql(
                "SELECT pg_create_physical_replication_slot('worker',true);
                CREATE ROLE monitor;
                CREATE VIEW current_senders AS SELECT pid,state FROM pg_stat_get_wal_senders();
                CREATE VIEW current_receiver AS SELECT pid,status FROM pg_stat_wal_receiver;
                GRANT SELECT ON current_senders TO monitor;
                REVOKE EXECUTE ON FUNCTION pg_stat_get_wal_receiver() FROM PUBLIC",
                &[],
            )
            .unwrap();
            let sender = db
                .start_wal_sender(ClientConnection::default(), Some("worker"))
                .unwrap();
            let receiver = db.start_wal_receiver(source()).unwrap();
            (db, (sender, receiver))
        },
        |db| {
            db.sql("REVOKE SELECT ON current_senders FROM monitor;
                GRANT EXECUTE ON FUNCTION pg_stat_get_wal_receiver() TO monitor;
                CREATE OR REPLACE VIEW current_senders AS SELECT pid,state FROM pg_stat_replication;
                CREATE OR REPLACE VIEW current_receiver AS SELECT pid,status FROM pg_stat_get_wal_receiver() WHERE pid IS NOT NULL",&[]).unwrap();
        },
        |db, side| {
            let live = side == Observation::Live;
            for query in [
                "SELECT pid FROM current_senders",
                "SELECT pid FROM current_receiver",
                "SELECT active_pid FROM pg_replication_slots WHERE slot_name='worker' AND active",
            ] {
                assert_eq!(
                    db.sql(query, &[]).unwrap().rows.len(),
                    usize::from(live),
                    "{query}"
                );
            }
            let rows=db.sql("SELECT slot_name,restart_lsn,
                has_table_privilege('monitor','current_senders','SELECT') AS read_view,
                has_function_privilege('monitor','pg_stat_get_wal_receiver()','EXECUTE') AS read_receiver
                FROM pg_replication_slots",&[]).unwrap().rows;
            assert_eq!(rows.len(), 1);
            rows
        },
    );
    assert_eq!(before[0]["read_view"], Value::Bool(true));
    assert_eq!(before[0]["read_receiver"], Value::Bool(false));
    assert_eq!(after[0]["read_view"], Value::Bool(false));
    assert_eq!(after[0]["read_receiver"], Value::Bool(true));
}
