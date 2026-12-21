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
fn transaction_age_keeps_stored_references_across_restore(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE TABLE events(id int PRIMARY KEY, origin xid CHECK (age(origin) IS NOT NULL));
                      INSERT INTO events VALUES (1,'3'),(2,'7'),(3,'9');
                      CREATE VIEW differences AS SELECT id,age(origin)-age('3'::xid) AS delta FROM events;", &[]).unwrap();
        },
        |db| {
            db.sql(
                "UPDATE events SET origin='4' WHERE id=1;
                      DELETE FROM events WHERE id=2;
                      INSERT INTO events VALUES (4,'4294967295');",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql("SELECT id,delta FROM differences ORDER BY id", &[])
                .unwrap()
                .rows
        },
    );
    assert_eq!(before.len(), 3);
    assert_eq!(after.len(), 3);
    assert_eq!(before[0]["delta"], Value::Int(0));
    assert_eq!(after[0]["delta"], Value::Int(-1));
    assert_eq!(before[2], after[1]);
    assert_eq!(after[2]["delta"], Value::Int(4));
}
