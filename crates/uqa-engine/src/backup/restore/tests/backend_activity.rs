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
fn activity_visibility_and_stored_addresses_follow_the_restored_snapshot(
    #[case] provider: Provider,
) {
    let (parent, child) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE ROLE kept; CREATE ROLE removed; CREATE ROLE added;
                GRANT pg_read_all_stats TO kept,removed;
                CREATE TABLE peers(id integer PRIMARY KEY, address inet);
                INSERT INTO peers VALUES (1,'192.0.2.1'),(2,'10.0.0.1/8'),(3,'2001:db8::a');
                CREATE VIEW saved_activity AS SELECT client_addr,query FROM pg_catalog.pg_stat_activity WHERE pid=pg_backend_pid();
                GRANT SELECT ON saved_activity TO kept,removed,added", &[]).unwrap();
        },
        |db| {
            db.sql(
                "REVOKE pg_read_all_stats FROM removed; GRANT pg_read_all_stats TO added;
                UPDATE peers SET address='192.0.2.2/24' WHERE id=1;
                DELETE FROM peers WHERE id=3; INSERT INTO peers VALUES (4,'2001:db8::4/64')",
                &[],
            )
            .unwrap();
        },
        |db| {
            let peers = db
                .sql("SELECT address::text AS addr FROM peers ORDER BY id", &[])
                .unwrap()
                .rows
                .into_iter()
                .map(|row| row["addr"].clone())
                .collect::<Vec<_>>();
            let hidden = ["kept","removed","added"].map(|role| {
                db.sql(&format!("SET ROLE {role}"), &[]).unwrap();
                let result = db.sql("SELECT query='<insufficient privilege>' AS hidden, pg_typeof(client_addr)::text AS ty FROM saved_activity", &[]).unwrap();
                assert_eq!(result.rows.len(), 1);
                assert_eq!(result.rows[0]["ty"], Value::Str("inet".into()));
                let hidden = result.rows[0]["hidden"].clone();
                db.sql("RESET ROLE", &[]).unwrap();
                hidden
            });
            (peers, hidden)
        },
    );
    assert_eq!(
        parent.0,
        ["192.0.2.1/32", "10.0.0.1/8", "2001:db8::a/128"].map(|s| Value::Str(s.into()))
    );
    assert_eq!(
        child.0,
        ["192.0.2.2/24", "10.0.0.1/8", "2001:db8::4/64"].map(|s| Value::Str(s.into()))
    );
    assert_eq!(parent.1, [false, false, true].map(Value::Bool));
    assert_eq!(child.1, [false, true, false].map(Value::Bool));
}
