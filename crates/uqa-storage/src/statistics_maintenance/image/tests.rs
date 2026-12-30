//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_core::image_io::tagged::{encode_field_header, WireType};

fn fixture() -> StatisticsMaintenance {
    StatisticsMaintenance {
        object_id: Some([7; 16]),
        generation: 8,
        changes: 9,
        covered_changes: 15,
        dirty_since_ms: 10,
        analyzed_rows: Some(11),
        statistics_format: 12,
        analyzed_at: Some(13),
        analysis_generation: Some(14),
        relation_rows: None,
        relation_pages: None,
        visible_pages: None,
        visible_at_changes: None,
        heap_writes: 0,
        attribute_bytes: AttributeBytes::default(),
        sampled_writes: 0,
        tail_free: None,
    }
}

fn encode(value: &StatisticsMaintenance, size: usize) -> Vec<u8> {
    let token = CancellationToken::new();
    let mut reader = value.image_reader(&token).unwrap();
    let mut bytes = Vec::new();
    let mut buffer = vec![0; size];
    loop {
        let count = reader.read(&mut buffer).unwrap();
        if count == 0 {
            break;
        }
        bytes.extend_from_slice(&buffer[..count]);
    }
    token.cancel();
    assert_eq!(reader.read(&mut buffer).unwrap(), 0);
    bytes
}

#[test]
fn native_statistics_maintenance_images_match_independent_inline_bytes() {
    let source = fixture();
    let mut expected = b"UQASMT01".to_vec();
    expected.extend_from_slice(&9u64.to_le_bytes());
    expected.extend_from_slice(&encode_field_header(1, true, WireType::Bytes));
    expected.extend_from_slice(&16u64.to_le_bytes());
    expected.extend_from_slice(&[7; 16]);
    for (tag, value) in [(2, 8u64), (3, 9), (4, 10), (5, 11)] {
        expected.extend_from_slice(&encode_field_header(tag, true, WireType::U64));
        expected.extend_from_slice(&value.to_le_bytes());
    }
    expected.extend_from_slice(&encode_field_header(6, true, WireType::Bytes));
    expected.extend_from_slice(&4u64.to_le_bytes());
    expected.extend_from_slice(&12u32.to_le_bytes());
    for (tag, value) in [(7, 13u64), (8, 14), (11, 15)] {
        expected.extend_from_slice(&encode_field_header(tag, true, WireType::U64));
        expected.extend_from_slice(&value.to_le_bytes());
    }
    for size in [1, 17, 4096] {
        assert_eq!(encode(&source, size), expected);
    }
    let memory = MemoryBudget::new(0);
    let token = CancellationToken::new();
    let restored =
        StatisticsMaintenance::read_image(&mut expected.as_slice(), &memory, &token).unwrap();
    assert_eq!(restored, source);
    assert_eq!(
        restored.next_due_at(false, 100, 12),
        source.next_due_at(false, 100, 12)
    );
    assert_eq!(restored.covers(Some(13)), source.covers(Some(13)));
    let mut bytes = [0; BUFFER_CAPACITY];
    let expected_len = expected.len();
    let allocation = allocation_counter::measure(|| {
        let mut reader = source.image_reader(&token).unwrap();
        let read = reader.read(&mut bytes).unwrap();
        assert_eq!(read, expected_len);
        assert_eq!(
            StatisticsMaintenance::read_image(&mut &bytes[..read], &memory, &token).unwrap(),
            source
        );
    });
    assert_eq!(allocation.bytes_total, 0);
    assert_eq!(memory.used(), 0);
}

#[test]
fn native_statistics_maintenance_images_preserve_absence_and_all_counter_bits() {
    const ALL_OPTIONAL_FIELDS: u16 = (1 << 10) - 1;
    let memory = MemoryBudget::new(0);
    let sized = MemoryBudget::new(4096);
    let token = CancellationToken::new();
    for mask in 0..=ALL_OPTIONAL_FIELDS {
        let mut source = StatisticsMaintenance {
            object_id: (mask & 1 != 0).then_some([0; 16]),
            generation: u64::MAX,
            changes: u64::MAX,
            covered_changes: u64::MAX,
            dirty_since_ms: u64::MAX,
            analyzed_rows: (mask & 2 != 0).then_some(0),
            statistics_format: u32::MAX,
            analyzed_at: (mask & 4 != 0).then_some(u64::MAX),
            analysis_generation: (mask & 8 != 0).then_some(0),
            relation_rows: (mask & 16 != 0).then_some(u64::MAX),
            relation_pages: (mask & 32 != 0).then_some(u32::MAX),
            heap_writes: u64::MAX,
            attribute_bytes: AttributeBytes::default(),
            sampled_writes: u64::MAX - 1,
            tail_free: (mask & 256 != 0).then_some(u32::MAX),
            visible_pages: (mask & 64 != 0).then_some(u32::MAX),
            visible_at_changes: (mask & 128 != 0).then_some(u64::MAX),
        };
        let budget = if mask & 512 != 0 {
            source.attribute_bytes.record(&[(1, u64::MAX)]);
            &sized
        } else {
            &memory
        };
        let bytes = encode(&source, 7);
        if mask == ALL_OPTIONAL_FIELDS {
            assert_eq!(
                source.image_reader(&token).unwrap().buf.len(),
                BUFFER_CAPACITY
            );
            assert_eq!(bytes.len(), BUFFER_CAPACITY + size_of::<u64>());
        }
        assert_eq!(
            StatisticsMaintenance::read_image(&mut bytes.as_slice(), budget, &token).unwrap(),
            source
        );
        assert_eq!(budget.used(), 0);
    }
    let default_bytes = encode(&StatisticsMaintenance::default(), 1);
    assert_eq!(
        StatisticsMaintenance::read_image(&mut default_bytes.as_slice(), &memory, &token).unwrap(),
        StatisticsMaintenance::default()
    );
}

#[test]
fn native_statistics_maintenance_skips_unknown_optional_and_rejects_unknown_critical_tags() {
    let memory = MemoryBudget::new(0);
    let token = CancellationToken::new();
    let source = fixture();
    let mut with_optional = encode(&source, 64);
    let count = u64::from_le_bytes(with_optional[8..16].try_into().unwrap());
    with_optional[8..16].copy_from_slice(&(count + 1).to_le_bytes());
    with_optional.extend_from_slice(&encode_field_header(40, false, WireType::U64));
    with_optional.extend_from_slice(&999u64.to_le_bytes());
    let mut restored = None;
    let allocation = allocation_counter::measure(|| {
        restored = Some(
            StatisticsMaintenance::read_image(&mut with_optional.as_slice(), &memory, &token)
                .unwrap(),
        );
    });
    assert_eq!(allocation.bytes_total, 0);
    assert_eq!(restored.unwrap(), source);

    let mut with_critical = encode(&source, 64);
    with_critical[8..16].copy_from_slice(&(count + 1).to_le_bytes());
    with_critical.extend_from_slice(&encode_field_header(40, true, WireType::U64));
    with_critical.extend_from_slice(&999u64.to_le_bytes());
    assert!(
        StatisticsMaintenance::read_image(&mut with_critical.as_slice(), &memory, &token).is_err()
    );
    assert_eq!(memory.used(), 0);
}

#[test]
fn native_statistics_maintenance_input_rejects_malformed_and_truncated_records() {
    let bytes = encode(&fixture(), 7);
    let memory = MemoryBudget::new(0);
    let token = CancellationToken::new();
    for length in 0..bytes.len() {
        assert!(StatisticsMaintenance::read_image(&mut &bytes[..length], &memory, &token).is_err());
    }
    let mut trailing = bytes.clone();
    trailing.push(0);
    assert!(StatisticsMaintenance::read_image(&mut trailing.as_slice(), &memory, &token).is_err());
    let mut bad_magic = bytes.clone();
    bad_magic[0] = 255;
    assert!(StatisticsMaintenance::read_image(&mut bad_magic.as_slice(), &memory, &token).is_err());
    // Missing required core field.
    let mut missing = b"UQASMT01".to_vec();
    missing.extend_from_slice(&1u64.to_le_bytes());
    missing.extend_from_slice(&encode_field_header(2, true, WireType::U64));
    missing.extend_from_slice(&8u64.to_le_bytes());
    assert!(StatisticsMaintenance::read_image(&mut missing.as_slice(), &memory, &token).is_err());
    assert_eq!(memory.used(), 0);
}

#[test]
fn native_statistics_maintenance_output_failure_and_cancellation_are_terminal() {
    struct Fault(bool);
    impl Write for Fault {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            assert!(!self.0, "maintenance output unwind");
            Err(std::io::Error::other("maintenance writer"))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let source = fixture();
    let token = CancellationToken::new();
    let memory = MemoryBudget::new(0);
    for unwind in [false, true] {
        let mut reader = source.image_reader(&token).unwrap();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            reader.write_to(&mut Fault(unwind))
        }));
        assert!(result.is_err() || result.unwrap().is_err());
        assert!(reader.read(&mut []).is_err());
    }
    let mut reader = source.image_reader(&token).unwrap();
    assert_eq!(reader.read(&mut [0; 7]).unwrap(), 7);
    token.cancel();
    assert!(reader.read(&mut [0; 100]).is_err());
    assert!(reader.read(&mut []).is_err());
    assert!(
        StatisticsMaintenance::read_image(&mut encode(&source, 1).as_slice(), &memory, &token)
            .is_err()
    );
}

mod windows;

#[test]
fn index_population_survives_a_native_image_without_marking_columns_analyzed() {
    let mut state = StatisticsMaintenance::default();
    state.record_relation_rows([5; 16], 23);
    let bytes = encode(&state, 3);
    let restored = StatisticsMaintenance::read_image(
        &mut bytes.as_slice(),
        &MemoryBudget::new(0),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(restored.relation_rows(), Some(23));
    assert!(restored.missing(true));
}

#[test]
fn version_widths_keep_their_lease_across_image_and_snapshot_boundaries() {
    let mut source = fixture();
    source.record_version(&[(1, 6), (3, 126)]).unwrap();
    let expected = encode(&source, 1);
    let token = CancellationToken::new();
    let mut streamed = Vec::new();
    let mut image = source.image_reader(&token).unwrap();
    let mut prefix = vec![0; expected.len() - 5];
    assert_eq!(image.read(&mut prefix).unwrap(), prefix.len());
    streamed.extend(prefix);
    assert_eq!(image.write_to(&mut streamed).unwrap(), 5);
    assert_eq!(streamed, expected);
    let budget = MemoryBudget::new(4096);
    let mut restored =
        StatisticsMaintenance::read_image(&mut expected.as_slice(), &budget, &token).unwrap();
    assert_eq!(restored, source);
    assert!(budget.used() > 0);
    let captured = restored.clone();
    restored.record_version(&[(1, 9)]).unwrap();
    assert_eq!(captured, source);
    assert_eq!(restored.attribute_bytes().values(), &[15, 0, 126]);
    drop(captured);
    assert_eq!(budget.used(), 0);
    let small = MemoryBudget::new(1);
    assert!(matches!(
        StatisticsMaintenance::read_image(&mut expected.as_slice(), &small, &token),
        Err(ImageIoError::Memory(_))
    ));
    assert_eq!(small.used(), 0);
    for cut in expected.len() - 24..expected.len() {
        assert!(StatisticsMaintenance::read_image(&mut &expected[..cut], &budget, &token).is_err());
        assert_eq!(budget.used(), 0);
    }
}
