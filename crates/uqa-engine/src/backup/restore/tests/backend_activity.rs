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
    let parked = std::cell::RefCell::new(None);
    let (parent, child) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE ROLE kept; CREATE ROLE removed; CREATE ROLE added;
                GRANT pg_read_all_stats TO kept,removed;
                REVOKE EXECUTE ON FUNCTION pg_catalog.pg_stat_clear_snapshot() FROM PUBLIC;
                GRANT EXECUTE ON FUNCTION pg_catalog.pg_stat_clear_snapshot() TO kept,removed;
                CREATE TABLE peers(id integer PRIMARY KEY, address inet);
                INSERT INTO peers VALUES (1,'192.0.2.1'),(2,'10.0.0.1/8'),(3,'2001:db8::a');
                CREATE VIEW saved_activity AS SELECT client_addr,query FROM pg_catalog.pg_stat_activity WHERE pid=pg_backend_pid();
                CREATE VIEW saved_clear AS SELECT pg_catalog.pg_stat_clear_snapshot()::text AS result;
                GRANT SELECT ON saved_clear TO kept,removed,added;
                GRANT SELECT ON saved_activity TO kept,removed,added", &[]).unwrap();
            if !matches!(provider, Provider::Memory) {
                let session = db.new_session().unwrap();
                session.sql("SET application_name='backup horizon'; BEGIN; DECLARE held CURSOR FOR SELECT 1", &[]).unwrap();
                parked.replace(Some(session));
            }
        },
        |db| {
            if let Some(session) = parked.borrow().as_ref() {
                session
                    .sql(
                        "CLOSE held; COMMIT; BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT 1",
                        &[],
                    )
                    .unwrap();
            }
            db.sql(
                "REVOKE pg_read_all_stats FROM removed; GRANT pg_read_all_stats TO added;
                REVOKE EXECUTE ON FUNCTION pg_catalog.pg_stat_clear_snapshot() FROM removed;
                GRANT EXECUTE ON FUNCTION pg_catalog.pg_stat_clear_snapshot() TO added;
                UPDATE peers SET address='192.0.2.2/24' WHERE id=1;
                DELETE FROM peers WHERE id=3; INSERT INTO peers VALUES (4,'2001:db8::4/64')",
                &[],
            )
            .unwrap();
        },
        |db| {
            let peer = db.sql("SELECT backend_xid, backend_xmin FROM pg_stat_activity WHERE application_name='backup horizon'", &[]).unwrap();
            let source_has_peer = parked
                .borrow()
                .as_ref()
                .is_some_and(|session| db.shares_database_with(session));
            assert_eq!(peer.rows.len(), usize::from(source_has_peer));
            if let Some(row) = peer.rows.first() {
                assert_eq!(row["backend_xid"], Value::Null);
                assert!(matches!(row["backend_xmin"], Value::Int(_)));
            }
            let own = db.sql("SELECT backend_xid IS NULL AND backend_xmin IS NOT NULL AS reading FROM pg_stat_activity WHERE pid=pg_backend_pid()", &[]).unwrap();
            assert_eq!(own.rows[0]["reading"], Value::Bool(true));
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
                let clear = db.sql("SELECT result FROM saved_clear", &[]);
                match clear {
                    Ok(result) => {
                        assert_eq!(result.rows[0]["result"], Value::Str(String::new()));
                        assert_eq!(hidden, Value::Bool(false));
                    }
                    Err(error) => {
                        assert_eq!(error.sqlstate(), Some("42501"));
                        assert_eq!(hidden, Value::Bool(true));
                    }
                }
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
