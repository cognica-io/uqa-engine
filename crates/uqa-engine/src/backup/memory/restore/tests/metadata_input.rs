//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_core::image_io::ImageDecodeWindow;
use uqa_storage::backup::{MEMORY_IMAGE_ROW_SECURITY_SLOT, MEMORY_IMAGE_TABLE_METADATA_COUNT};

#[test]
fn table_metadata_input_retires_partial_units_before_table_publication() {
    let source = Engine::new();
    source.sql("CREATE TABLE items(id integer PRIMARY KEY, body text DEFAULT '한글'); CREATE POLICY visible ON items USING (id > 0); INSERT INTO items VALUES(1,'original'); ANALYZE items", &[]).unwrap();
    let units = encoded_table(&source);
    drop(source);
    for stop in 1..MEMORY_IMAGE_TABLE_METADATA_COUNT {
        for failure in ["cancel", "order", "drop"] {
            let control = StorageReadControl::with_limit(32 << 20);
            let properties = decoded_header(&units[0], &control).unwrap();
            let mut metadata = metadata::MetadataInput::new(properties);
            for slot in 1..stop {
                let mut reader = std::io::Cursor::new(&units[slot as usize].bytes);
                loop {
                    let (next, complete) = metadata
                        .read(
                            slot,
                            &mut reader,
                            ImageDecodeWindow {
                                bytes: 17,
                                steps: 3,
                            },
                            &control,
                        )
                        .unwrap();
                    metadata = next;
                    if complete {
                        break;
                    }
                }
            }
            let mut reader = std::io::Cursor::new(&units[stop as usize].bytes);
            let (metadata, complete) = metadata
                .read(
                    stop,
                    &mut reader,
                    ImageDecodeWindow {
                        bytes: 1,
                        steps: 64,
                    },
                    &control,
                )
                .unwrap();
            assert!(!complete);
            assert_eq!(reader.position(), 1);
            if failure == "drop" {
                drop(metadata);
            } else {
                let slot = if failure == "order" {
                    stop + 1
                } else {
                    control.cancellation().cancel();
                    stop
                };
                assert!(metadata
                    .read(
                        slot,
                        &mut reader,
                        ImageDecodeWindow { bytes: 1, steps: 1 },
                        &control
                    )
                    .is_err());
            }
            assert_eq!(control.memory().used(), 0, "{stop}: {failure}");
        }
    }
}

#[test]
fn table_metadata_input_defaults_optional_slots_skips_future_optional_and_rejects_future_critical()
{
    let source = Engine::new();
    source
        .sql(
            "CREATE TABLE items(id integer PRIMARY KEY, body text); INSERT INTO items VALUES(1,'a'); ANALYZE items",
            &[],
        )
        .unwrap();
    let units = encoded_table(&source);
    drop(source);

    // Core slots 1..=7 only + future optional slot (0x81) succeeds with defaulted statistics & maintenance.
    let control = StorageReadControl::with_limit(32 << 20);
    let properties = decoded_header(&units[0], &control).unwrap();
    let mut metadata = metadata::MetadataInput::new(properties);
    for slot in 1u8..=7 {
        let mut reader = std::io::Cursor::new(&units[slot as usize].bytes);
        loop {
            let (next, complete) = metadata
                .read(
                    slot,
                    &mut reader,
                    ImageDecodeWindow {
                        bytes: 4096,
                        steps: 16,
                    },
                    &control,
                )
                .unwrap();
            metadata = next;
            if complete {
                break;
            }
        }
    }
    let future_payload = vec![0xCDu8; 40];
    let mut future_reader = future_payload.as_slice();
    let mut steps = 0;
    loop {
        steps += 1;
        let (next, complete) = metadata
            .read(
                uqa_storage::backup::OPTIONAL_TABLE_METADATA_SLOT_BIT | 1,
                &mut future_reader,
                ImageDecodeWindow { bytes: 7, steps: 2 },
                &control,
            )
            .unwrap();
        metadata = next;
        if complete {
            break;
        }
    }
    assert!(steps > 3);
    assert!(future_reader.is_empty());
    let finished = metadata.finish(&control).unwrap();
    assert!(finished.statistics.is_empty());
    assert_eq!(
        finished.maintenance,
        uqa_storage::statistics_maintenance::StatisticsMaintenance::default()
    );
    drop(finished);
    assert_eq!(control.memory().used(), 0);

    let properties = decoded_header(&units[0], &control).unwrap();
    let mut metadata = metadata::MetadataInput::new(properties);
    for slot in 1u8..=9 {
        let mut reader = std::io::Cursor::new(&units[slot as usize].bytes);
        loop {
            let (next, complete) = metadata
                .read(
                    slot,
                    &mut reader,
                    ImageDecodeWindow {
                        bytes: 4096,
                        steps: 16,
                    },
                    &control,
                )
                .unwrap();
            metadata = next;
            if complete {
                break;
            }
        }
    }
    assert!(metadata
        .read(
            MEMORY_IMAGE_TABLE_METADATA_COUNT,
            &mut b"critical".as_slice(),
            ImageDecodeWindow {
                bytes: 4096,
                steps: 16,
            },
            &control,
        )
        .is_err());
    assert_eq!(control.memory().used(), 0);
}

#[test]
fn table_restore_requires_the_policy_definition_advertised_in_the_header() {
    let source = Engine::new();
    source.sql("CREATE TABLE items(id integer)", &[]).unwrap();
    let without_policy = encoded_table(&source);
    source
        .sql("CREATE POLICY visible ON items USING (id > 0)", &[])
        .unwrap();
    let mut protected = encoded_table(&source);
    let destination = Engine::new();
    let input = StorageReadControl::with_limit(8 << 20);
    let has_policy = |unit: &Unit| {
        matches!(
            address(unit, &input).unwrap(),
            DecodedMemoryImageAddress::Table {
                unit: uqa_storage::backup::DecodedMemoryTableUnit::Metadata(
                    MEMORY_IMAGE_ROW_SECURITY_SLOT
                ),
                ..
            }
        )
    };
    assert!(!without_policy.iter().any(has_policy));
    let position = protected.iter().position(has_policy).unwrap();
    let policy = protected.remove(position);
    let incomplete = reconstruct(&destination, &protected, &input).err().unwrap();
    assert!(incomplete
        .to_string()
        .contains("incomplete or unordered memory table metadata"));

    protected.insert(position, policy);
    protected[0].bytes.clone_from(&without_policy[0].bytes);
    let unexpected = reconstruct(&destination, &protected, &input).err().unwrap();
    assert!(unexpected
        .to_string()
        .contains("incomplete or unordered memory table metadata"));
    assert!(destination.storage.tables.read().is_empty());
    assert_eq!(input.memory().used(), 0);
}
