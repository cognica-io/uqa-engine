//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::{compare_live_and_restored, Observation};
use crate::tests::providers::Provider;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn retained_slots_and_progress_survive_unchanged_and_changed_increments(
    #[case] provider: Provider,
) {
    let (before, after) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open(path);
            db.sql(
                "SELECT pg_create_logical_replication_slot('changes','pgoutput',false,true,true);
                    SELECT pg_create_physical_replication_slot('stable',true);
                    SELECT pg_create_physical_replication_slot('retired');
                    SELECT pg_create_logical_replication_slot('temporary','pgoutput',true)",
                &[],
            )
            .unwrap();
            (db, ())
        },
        |db| {
            db.sql(
                "SELECT pg_drop_replication_slot('retired');
                    SELECT pg_copy_logical_replication_slot('changes','added');
                    SELECT pg_replication_slot_advance('changes','FFFFFFFF/FFFFFFFF')",
                &[],
            )
            .unwrap();
        },
        |db, side| {
            for sql in [
                "SELECT slot_name FROM pg_replication_slots WHERE temporary",
                "SELECT slot_name FROM pg_stat_replication_slots WHERE slot_name='temporary'",
            ] {
                assert_eq!(
                    db.sql(sql, &[]).unwrap().rows.len(),
                    usize::from(side == Observation::Live)
                );
            }
            [
            "SELECT * FROM pg_replication_slots WHERE NOT temporary ORDER BY slot_name",
            "SELECT * FROM pg_replication_slots WHERE slot_name='stable'",
            "SELECT confirmed_flush_lsn FROM pg_replication_slots WHERE slot_name='changes'",
            "SELECT * FROM pg_stat_replication_slots WHERE slot_name<>'temporary' ORDER BY slot_name",
        ].map(|query|db.sql(query,&[]).unwrap().rows)
        },
    );
    assert_eq!(before[0].len(), 3);
    assert_eq!(after[0].len(), 3);
    assert_eq!(before[1], after[1]);
    assert_ne!(before[2], after[2]);
    assert_eq!(before[3].len(), 1);
    assert_eq!(after[3].len(), 2);
}
