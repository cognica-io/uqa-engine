//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A committed row and retirement of its transaction IDs cross one snapshot boundary.

use super::TransactionStmt;
use crate::tests::{providers::Provider, waits::COMPLETION};
use uqa_core::Value;
use uqa_storage::read_control::StorageReadControl;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn published_changes_retire_writer_ids_before_portal_cleanup(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let writer = provider.open(&directory.path().join("publication.db"));
    writer
        .sql(
            "CREATE TABLE changes(id integer PRIMARY KEY, v integer);
             INSERT INTO changes VALUES (1, 0), (2, 0)",
            &[],
        )
        .unwrap();
    writer
        .sql("BEGIN ISOLATION LEVEL SERIALIZABLE", &[])
        .unwrap();
    let update = |id| {
        let sql = format!("UPDATE changes SET v = v + 1 WHERE id = {id} RETURNING xmin");
        let Value::Int(xid) = writer.sql(&sql, &[]).unwrap().rows[0]["xmin"] else {
            panic!("updated row has no xmin");
        };
        u32::try_from(xid).unwrap()
    };
    let outer = update(1);
    writer.savepoint("inner_write").unwrap();
    let inner = update(2);
    writer.release_savepoint("inner_write").unwrap();
    assert_ne!(outer, inner);
    let visible_writers = || {
        let gate = writer
            .row_locks
            .begin_change_snapshot(&writer.runtime.cancellation)
            .unwrap();
        let running = gate
            .running_transactions(&StorageReadControl::with_limit(1 << 20))
            .unwrap();
        [outer, inner].map(|xid| running.contains(&xid))
    };
    assert_eq!(visible_writers(), [true, true]);
    let ready = writer
        .prepare_transaction_completion(&TransactionStmt::Commit)
        .unwrap();
    assert!(ready);
    let epoch = writer.row_locks.current_change_epoch();
    std::thread::scope(|scope| {
        // Preparation has materialized any holdable cursors. Keep final portal
        // cleanup pending while a reader enters the next snapshot gate.
        let portals = writer.session.portals.lock();
        let commit = scope.spawn(|| {
            writer.commit_transaction_frame(&mut writer.session.transactions.lock(), ready)
        });
        let deadline = std::time::Instant::now() + COMPLETION;
        while writer.row_locks.current_change_epoch() == epoch {
            assert!(!commit.is_finished(), "commit ended before publication");
            assert!(
                std::time::Instant::now() < deadline,
                "no row change was published"
            );
            std::thread::yield_now();
        }
        let running = visible_writers();
        drop(portals);
        commit.join().unwrap().unwrap();
        assert_eq!(running, [false, false]);
    });
}
