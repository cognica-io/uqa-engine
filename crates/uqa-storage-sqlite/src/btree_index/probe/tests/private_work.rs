//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::btree_index::probe::private_work::{COUNTERPARTS, DECODES, SEEKS, VISITS};
use uqa_core::{
    io_usage::{IOContext, IOObservation, IOOptions},
    memory::MemoryBudget,
};

fn observe_blocks() -> IOObservation {
    IOObservation::new(
        &MemoryBudget::new(4096),
        IOOptions {
            buffers: true,
            ..IOOptions::default()
        },
        std::sync::Arc::default(),
        None,
    )
    .unwrap()
}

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
    let io = observe_blocks();
    let _scope = IOContext::new(Some(io.clone())).enter();
    let mut previous = 0;
    let mut block_reads = || {
        let current = io.snapshot().unwrap().temporary.reads;
        let delta = current - previous;
        previous = current;
        delta
    };
    for id in 1..=1024 {
        let value = Value::Str(format!("bulk-{id:05}"));
        documents
            .put(id, [("payload".into(), Value::Str(payload.clone()))].into())
            .unwrap();
        index
            .apply_write("items", id, Some(&[("key".into(), value.clone())].into()))
            .unwrap();
        if [64, 128, 512, 1024].contains(&id) {
            staged_blocks += block_reads();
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
                    block_reads(),
                ));
            }
        }
    }
    eprintln!("private work (population, seeks, entries, counterparts, decodes, blocks): {measurements:?}; staging blocks: {staged_blocks}");
    assert!(
        staged_blocks > 0,
        "the larger population must exercise spill"
    );
    for (id, seeks, entries, counterparts, decodes, blocks) in measurements {
        assert!(seeks == 4 && entries == 0 && counterparts <= 1 && decodes == 0 && blocks <= 8,
                "{id} private rows: {seeks} point reads, {entries} cursor entries, {counterparts} counterparts, {decodes} decoded values, {blocks} spill blocks");
    }
    connection.rollback_transaction().unwrap();
}

#[rstest::rstest]
#[case::small(64)]
#[case::large(512)]
fn the_first_private_equality_hit_skips_removed_documents(#[case] count: DocId) {
    let (connection, index) = fixture(&[(900, Value::Int(0))]);
    connection
        .bind_native_records(VersionedSessionOptions {
            retained_bytes: 1 << 20,
        })
        .unwrap();
    connection.begin_transaction().unwrap();
    let mut documents = SQLiteDocumentStore::new(connection.clone(), "items");
    let field = "key".into();
    let equal = [("key".into(), Value::Int(1))].into();
    let moved = [("key".into(), Value::Int(2))].into();
    for id in 0..count {
        documents
            .put(id, [("payload".into(), Value::Int(0))].into())
            .unwrap();
        index.apply_write("items", id, Some(&equal)).unwrap();
    }
    for id in 0..count - 2 {
        index.apply_write("items", id, Some(&moved)).unwrap();
    }
    let io = observe_blocks();
    let _scope = IOContext::new(Some(io.clone())).enter();
    VISITS.set(0);
    let mut found = Vec::new();
    assert!(index
        .visit_equal("items", &field, &Value::Int(1), &mut |id| {
            found.push(id);
            false
        })
        .unwrap());
    assert_eq!(found, [count - 2]);
    let entries = VISITS.get();
    let blocks = io.snapshot().unwrap().temporary.reads;
    eprintln!(
        "{count} original matches: {entries} entries and {blocks} physical reads for the first hit"
    );
    assert!(
        entries <= 1 && blocks <= 32,
        "{count} original matches: {entries} entries, {blocks} blocks"
    );
    assert_eq!(
        index.probe_equal("items", &field, &Value::Int(1)).unwrap(),
        Some(vec![count - 2, count - 1])
    );
    connection.rollback_transaction().unwrap();
}
