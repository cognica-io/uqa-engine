//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::{state::SnapshotCut, Engine};
use std::sync::Arc;
use uqa_core::memory::RetainedValue;
use uqa_execution::catalog::identity::tuple_heap::restoration::ImageRelationPositions;
use uqa_storage::catalog::RelationCatalogPositions;

fn encoded(source: &SnapshotCut, slot: u16, control: &StorageReadControl) -> Vec<u8> {
    let mut reader = crate::backup::memory::catalogs::image(source, slot, control)
        .unwrap()
        .unwrap();
    let mut bytes = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        let count = reader.read(&mut buffer).unwrap();
        if count == 0 {
            break;
        }
        bytes.extend_from_slice(&buffer[..count]);
    }
    bytes
}

#[test]
fn ordered_catalog_input_preserves_all_native_images_without_sql_replay() {
    let source = Engine::new();
    source
        .register_security_label_provider("archive", |_| Ok(()))
        .unwrap();
    for sql in [
        "CREATE TYPE mood AS ENUM ('low', 'high')",
        "CREATE DOMAIN positive AS integer CHECK (VALUE > 0)",
        "CREATE SEQUENCE seq START 11 INCREMENT 3",
        "SELECT nextval('seq')",
        "CREATE VIEW constant_value AS SELECT 7 AS value",
        "CREATE FUNCTION plus_one(x integer) RETURNS integer LANGUAGE SQL AS 'SELECT x + 1'",
        "CREATE ROLE reader",
        "CREATE SERVER archive_server FOREIGN DATA WRAPPER memory_fdw",
        "CREATE USER MAPPING FOR reader SERVER archive_server",
        "SECURITY LABEL FOR archive ON ROLE reader IS 'shared label'",
        "CREATE SCHEMA app AUTHORIZATION reader",
        "COMMENT ON TYPE mood IS 'original metadata'",
    ] {
        source
            .sql(sql, &[])
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
    let source_control = StorageReadControl::with_limit(16 << 20);
    let selected = source.capture_committed_memory(&source_control).unwrap();
    let positions = RetainedValue::new(ImageRelationPositions::new(
        *selected.relation_tuple_ends.get().unwrap(),
    ));
    drop(source);
    let mut destination = Engine::new();
    let registry = destination.storage.memory_capture.as_ref().unwrap();
    let control = StorageReadControl::with_limit(16 << 20);
    let mutations = MemoryBudget::new(16 << 20);
    let mut input = CatalogInput::new();
    let mut expected = Vec::new();
    for slot in 1..=uqa_storage::backup::MEMORY_IMAGE_CATALOG_COUNT {
        let bytes = encoded(&selected, slot, &source_control);
        let mut reader = bytes.as_slice();
        loop {
            let remaining = reader.len();
            let (next, complete) = input
                .read_step(
                    Arc::get_mut(&mut destination.durable).unwrap(),
                    slot,
                    &mut reader,
                    &Destination {
                        relation_positions: &positions,
                        namespace_heap: None,
                        namespace_end: None,
                        registry,
                        mutations: &mutations,
                        control: &control,
                        window: ImageDecodeWindow {
                            bytes: 17,
                            steps: 7,
                        },
                    },
                )
                .unwrap();
            assert!(remaining - reader.len() <= 17);
            input = next;
            if complete {
                break;
            }
        }
        expected.push(bytes);
        if slot == 28 {
            assert_eq!(destination.durable.user_mappings.read().len(), 1);
            assert!(destination.durable.security_labels.read().is_empty());
        }
    }
    input.finish().unwrap();
    assert_eq!(destination.durable.security_labels.read().len(), 1);
    drop(selected);
    assert_eq!(source_control.memory().used(), 0);
    control.cancellation().cancel();
    let full = control
        .memory()
        .reserve(control.memory().available())
        .unwrap();
    let capture_control = StorageReadControl::with_limit(16 << 20);
    let selected = destination
        .capture_committed_memory(&capture_control)
        .unwrap();
    drop((destination, full));
    for (offset, bytes) in expected.iter().enumerate() {
        assert_eq!(
            &encoded(
                &selected,
                u16::try_from(offset + 1).unwrap(),
                &capture_control
            ),
            bytes
        );
    }
    assert!(control.memory().used() > 0);
    drop(selected);
    assert_eq!(control.memory().used(), 0);
    assert_eq!(capture_control.memory().used(), 0);
}

#[test]
fn catalog_input_rejects_missing_and_out_of_order_components_before_completion() {
    assert!(CatalogInput::new().finish().is_err());
    let positions = RetainedValue::new(ImageRelationPositions::new(
        RelationCatalogPositions::default(),
    ));
    let mut destination = Engine::new();
    let control = StorageReadControl::with_limit(65536);
    let mutations = MemoryBudget::new(65536);
    assert!(CatalogInput::new()
        .read_step(
            Arc::get_mut(&mut destination.durable).unwrap(),
            2,
            &mut &[][..],
            &Destination {
                relation_positions: &positions,
                namespace_heap: None,
                namespace_end: None,
                registry: destination.storage.memory_capture.as_ref().unwrap(),
                mutations: &mutations,
                control: &control,
                window: ImageDecodeWindow {
                    bytes: 17,
                    steps: 7
                },
            }
        )
        .is_err());
    assert_eq!(control.memory().used(), 0);
}

fn read_catalog_prefix(
    source: &SnapshotCut,
    control: &StorageReadControl,
    state: &mut DurableCatalogState,
    dest: &Destination<'_>,
    last: u16,
) -> CatalogInput {
    let mut input = CatalogInput::new();
    for slot in 1..=last {
        let bytes = encoded(source, slot, control);
        let mut reader = bytes.as_slice();
        loop {
            let (next, complete) = input.read_step(state, slot, &mut reader, dest).unwrap();
            input = next;
            if complete {
                break;
            }
        }
    }
    input
}

#[test]
fn catalog_input_skips_unknown_optional_slots_and_rejects_unknown_critical_slots() {
    let source = Engine::new();
    let source_control = StorageReadControl::with_limit(16 << 20);
    let selected = source.capture_committed_memory(&source_control).unwrap();
    let positions = RetainedValue::new(ImageRelationPositions::new(
        *selected.relation_tuple_ends.get().unwrap(),
    ));
    drop(source);

    // An older image can omit the default ACLs and transforms and contain an advisory slot.
    let mut destination = Engine::new();
    let control = StorageReadControl::with_limit(16 << 20);
    let mutations = MemoryBudget::new(16 << 20);
    let dest = Destination {
        relation_positions: &positions,
        namespace_heap: None,
        namespace_end: None,
        registry: destination.storage.memory_capture.as_ref().unwrap(),
        mutations: &mutations,
        control: &control,
        window: ImageDecodeWindow { bytes: 7, steps: 2 },
    };
    let mut input = read_catalog_prefix(
        &selected,
        &source_control,
        Arc::get_mut(&mut destination.durable).unwrap(),
        &dest,
        REQUIRED_CORE_CATALOGS,
    );
    let future_payload = vec![0xABu8; 64];
    let mut future_reader = future_payload.as_slice();
    let mut steps = 0;
    loop {
        steps += 1;
        let (next, complete) = input
            .read_step(
                Arc::get_mut(&mut destination.durable).unwrap(),
                uqa_storage::backup::OPTIONAL_CATALOG_SLOT_BIT | 1,
                &mut future_reader,
                &dest,
            )
            .unwrap();
        input = next;
        if complete {
            break;
        }
    }
    assert!(steps > 5);
    assert!(future_reader.is_empty());
    input.finish().unwrap();

    // A reader must reject an unknown critical slot even after every known catalog.
    let mut reject_dest = Engine::new();
    let reject_control = StorageReadControl::with_limit(16 << 20);
    let reject_mutations = MemoryBudget::new(16 << 20);
    let reject_ctx = Destination {
        relation_positions: &positions,
        namespace_heap: None,
        namespace_end: None,
        registry: reject_dest.storage.memory_capture.as_ref().unwrap(),
        mutations: &reject_mutations,
        control: &reject_control,
        window: ImageDecodeWindow {
            bytes: 4096,
            steps: 16,
        },
    };
    let last_known = uqa_storage::backup::MEMORY_IMAGE_CATALOG_COUNT;
    let reject_input = read_catalog_prefix(
        &selected,
        &source_control,
        Arc::get_mut(&mut reject_dest.durable).unwrap(),
        &reject_ctx,
        last_known,
    );
    assert!(reject_input
        .read_step(
            Arc::get_mut(&mut reject_dest.durable).unwrap(),
            last_known + 1,
            &mut b"critical".as_slice(),
            &reject_ctx,
        )
        .is_err());
    drop((selected, destination, reject_dest));
    assert_eq!(source_control.memory().used(), 0);
    assert_eq!(control.memory().used(), 0);
    assert_eq!(reject_control.memory().used(), 0);
}
