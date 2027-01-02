//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_core::io_usage::{BlockUsage, IOContext, IOObservation, IOOptions};
use uqa_core::memory::MemoryBudget;

fn observe(operation: impl FnOnce()) -> (usize, BlockUsage) {
    let observation = IOObservation::new(
        &MemoryBudget::new(4096),
        IOOptions {
            buffers: true,
            ..IOOptions::default()
        },
        std::sync::Arc::default(),
        None,
    )
    .unwrap();
    let _scope = IOContext::new(Some(observation.clone())).enter();
    loading::RESTORED_GRAPHS.set(0);
    operation();
    (
        loading::RESTORED_GRAPHS.get(),
        observation.finish().unwrap().temporary,
    )
}

#[test]
fn native_spilled_graph_survives_consecutive_two_row_transactions() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("history.db");
    let bind = || {
        let connection = ManagedConnection::open(&path).unwrap();
        connection
            .bind_native_records(VersionedSessionOptions {
                retained_bytes: 2 << 20,
            })
            .unwrap();
        connection
    };
    let params = HNSWIndexParams {
        m: 4,
        ef_construction: 12,
        ..HNSWIndexParams::default()
    };
    let index = |connection: &ManagedConnection| {
        SQLiteHNSWIndex::open_existing(connection.clone(), "wide", "embedding", 768, params)
    };
    let vector = |id: u64| {
        (0..768)
            .map(|coordinate| (((coordinate + 53) * (id + 31)) % 1009) as f32 / 1009.0)
            .collect::<Vec<_>>()
    };
    {
        let connection = ManagedConnection::open(&path).unwrap();
        Catalog::open(connection.clone()).unwrap();
        let mut raw = SQLiteVectorIndex::new(connection.clone(), "wide", "embedding", 768);
        for id in 1..=32 {
            raw.add(id, vector(id)).unwrap();
        }
        let mut seed = SQLiteHNSWIndex::with_params(connection, "wide", "embedding", 768, params);
        seed.initialize().unwrap();
    }

    let database = bind();
    let writer = database.new_session();
    let control = writer.retention_control().unwrap();
    let mut first = index(&writer);
    let peer = database.new_session();
    let mut second = index(&peer);
    let write =
        |session: &ManagedConnection, graph: &mut SQLiteHNSWIndex, start: u64, rollback: bool| {
            observe(|| {
                session.begin_transaction().unwrap();
                for id in start..start + 2 {
                    install_header(graph, id);
                    graph.add(id, vector(id)).unwrap();
                }
                if rollback {
                    session.rollback_transaction().unwrap();
                } else {
                    session.prepare_transaction_commit().unwrap();
                    session.commit_transaction().unwrap();
                }
            })
        };
    let (restores, cold) = write(&writer, &mut first, 33, false);
    assert_eq!(restores, 1);
    assert!(cold.reads > 0 && cold.written > 0);
    let check = |(restores, blocks): (usize, BlockUsage)| {
        assert_eq!(restores, 0);
        assert!(blocks.reads > 0);
        assert!(blocks.written < cold.written, "{blocks:?} vs {cold:?}");
    };
    check(write(&writer, &mut first, 35, false));
    let retained = first.snapshot().unwrap();
    check(write(&peer, &mut second, 37, false));
    check(write(&writer, &mut first, 39, true));
    check(write(&writer, &mut first, 41, false));
    check(write(&writer, &mut first, 43, false));
    assert_eq!(retained.count().unwrap(), 36);
    assert_eq!(nearest(&*retained, &vector(36)), vec![36]);
    let verify = |graph: &SQLiteHNSWIndex| {
        assert_eq!(graph.count().unwrap(), 42);
        for id in 33..=44 {
            if (39..=40).contains(&id) {
                assert!(!graph.contains_document(id).unwrap());
            } else {
                assert_eq!(nearest(graph, &vector(id)), vec![id]);
            }
        }
    };
    verify(&first);
    verify(&second);
    assert!(control.memory().peak() <= control.memory().limit());
    drop((first, writer, second, peer, retained, database));
    assert_eq!(control.memory().used(), 0);
    let reopened = index(&bind());
    let (restores, blocks) = observe(|| verify(&reopened));
    assert_eq!(restores, 1);
    assert!(blocks.written > 0);
}
