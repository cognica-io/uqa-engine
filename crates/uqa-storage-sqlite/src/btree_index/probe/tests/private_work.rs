//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::btree_index::probe::private_work::{COUNTERPARTS, DECODES, SEEKS, VISITS};
use uqa_storage::mvcc::take_private_spill_block_reads;

#[rstest::rstest]
#[case::initially_resident(32 << 20, false)]
#[case::early_spill(1 << 20, true)]
fn private_bulk_equality_work_depends_on_the_selected_key(
    #[case] bytes: usize,
    #[case] spills_by_128: bool,
) {
    let (connection, index) = fixture(&[(0, Value::Str("committed".into()))]);
    connection
        .bind_native_records(VersionedSessionOptions {
            retained_bytes: bytes,
        })
        .unwrap();
    connection.begin_transaction().unwrap();
    let mut documents = SQLiteDocumentStore::new(connection.clone(), "items");
    let payload = "p".repeat(8192);
    let mut staged_blocks = 0;
    let mut measurements = Vec::new();
    take_private_spill_block_reads();
    for id in 1..=1024 {
        let value = Value::Str(format!("bulk-{id:05}"));
        documents
            .put(id, [("payload".into(), Value::Str(payload.clone()))].into())
            .unwrap();
        index
            .apply_write("items", id, Some(&[("key".into(), value.clone())].into()))
            .unwrap();
        if [64, 128, 512, 1024].contains(&id) {
            staged_blocks += take_private_spill_block_reads();
            if id == 128 {
                assert_eq!(staged_blocks > 0, spills_by_128);
            }
            for (target, expected) in [
                (Value::Str("absent".into()), vec![]),
                (value, vec![id]),
                (Value::Str("bulk-00001".into()), vec![1]),
                (Value::Str("committed".into()), vec![0]),
            ] {
                SEEKS.set(0);
                VISITS.set(0);
                COUNTERPARTS.set(0);
                DECODES.set(0);
                assert_eq!(
                    index.probe_equal("items", &"key".into(), &target).unwrap(),
                    Some(expected)
                );
                measurements.push((
                    id,
                    SEEKS.get(),
                    VISITS.get(),
                    COUNTERPARTS.get(),
                    DECODES.get(),
                    take_private_spill_block_reads(),
                ));
            }
        }
    }
    eprintln!("private work (population, seeks, entries, counterparts, decodes, blocks): {measurements:?}; staging blocks: {staged_blocks}");
    assert!(staged_blocks > 0, "the larger population must exercise spill");
    for (id, seeks, entries, counterparts, decodes, blocks) in measurements {
        assert!(seeks == 4 && entries == 0 && counterparts <= 1 && decodes == 0 && blocks <= 40,
                "{id} private rows: {seeks} point reads, {entries} cursor entries, {counterparts} counterparts, {decodes} decoded values, {blocks} spill blocks");
    }
    connection.rollback_transaction().unwrap();
}
