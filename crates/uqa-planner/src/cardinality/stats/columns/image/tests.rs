//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_core::image_io::tagged::{encode_field_header, WireType};

fn fixture() -> ColumnStatistics {
    [(
        "x".into(),
        ColumnStats {
            distinct_count: 2,
            null_count: 3,
            row_count: 7,
            min_value: Some(Value::Int(-1)),
            max_value: Some(Value::Int(4)),
            histogram: vec![Value::Int(-1), Value::Int(4)],
            mcv_values: vec![Value::Int(4)],
            mcv_frequencies: vec![0.5],
            ..ColumnStats::default()
        },
    )]
    .into_iter()
    .collect()
}

fn encode(source: &ColumnStatistics, size: usize) -> Vec<u8> {
    let memory = MemoryBudget::new(1 << 20);
    let token = CancellationToken::new();
    let mut reader = source.image_reader(&memory, &token).unwrap();
    let mut bytes = Vec::new();
    let mut buffer = vec![0; size];
    loop {
        let count = reader.read(&mut buffer).unwrap();
        assert!(count <= 16384);
        if count == 0 {
            break;
        }
        bytes.extend_from_slice(&buffer[..count]);
    }
    assert_eq!(memory.used(), 0);
    token.cancel();
    assert_eq!(reader.read(&mut buffer).unwrap(), 0);
    bytes
}

fn push_u64(out: &mut Vec<u8>, tag: u16, critical: bool, value: u64) {
    out.extend_from_slice(&encode_field_header(tag, critical, WireType::U64));
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_int_values(out: &mut Vec<u8>, tag: u16, critical: bool, values: &[i64]) {
    out.extend_from_slice(&encode_field_header(tag, critical, WireType::Values));
    out.extend_from_slice(&(values.len() as u64).to_le_bytes());
    for value in values {
        out.extend_from_slice(b"UQAVAL01\x03");
        out.extend_from_slice(&value.to_le_bytes());
    }
}

#[test]
fn native_column_statistics_images_match_independent_distribution_bytes() {
    let source = fixture();
    let mut expected = b"UQACST01".to_vec();
    expected.extend_from_slice(&1u64.to_le_bytes());
    expected.extend_from_slice(&1u64.to_le_bytes());
    expected.push(b'x');
    expected.extend_from_slice(&8u64.to_le_bytes());
    push_u64(&mut expected, 1, true, 2);
    push_u64(&mut expected, 2, true, 3);
    push_u64(&mut expected, 3, true, 7);
    push_int_values(&mut expected, 4, true, &[-1]);
    push_int_values(&mut expected, 5, true, &[4]);
    push_int_values(&mut expected, 6, true, &[-1, 4]);
    push_int_values(&mut expected, 7, true, &[4]);
    expected.extend_from_slice(&encode_field_header(8, true, WireType::F64s));
    expected.extend_from_slice(&1u64.to_le_bytes());
    expected.extend_from_slice(&0.5f64.to_bits().to_le_bytes());

    for size in [1, 17, 4096, 20000] {
        assert_eq!(encode(&source, size), expected);
    }
    let memory = MemoryBudget::new(1 << 20);
    let restored =
        ColumnStatistics::read_image(&mut expected.as_slice(), &memory, &CancellationToken::new())
            .unwrap();
    assert_eq!(encode(&restored, 13), expected);
    assert_eq!(restored["x"].equality_selectivity_for(&Value::Int(4)), 0.5);
    assert_eq!(
        restored["x"].equality_selectivity_for(&Value::Int(-1)),
        source["x"].equality_selectivity_for(&Value::Int(-1))
    );
    let reserved = memory.used();
    assert!(reserved > 0);
    let clone = restored.clone();
    drop(restored);
    assert_eq!(memory.used(), reserved);
    drop(clone);
    assert_eq!(memory.used(), 0);
}

#[test]
fn native_column_statistics_images_preserve_optional_values_and_frequency_bits() {
    for min in [false, true] {
        for max in [false, true] {
            let stats = ColumnStats {
                distinct_count: u64::MAX,
                null_count: 0,
                row_count: u64::MAX,
                min_value: min.then(|| Value::Str("minimum\0한글".into())),
                max_value: max.then(|| Value::Bytes(vec![0, 255])),
                histogram: vec![
                    Value::List(vec![Value::Int(-7), Value::Null]),
                    Value::Float(-0.0),
                ],
                mcv_values: vec![Value::Null],
                mcv_frequencies: vec![-0.0, f64::INFINITY, f64::from_bits(0x7ff8_0000_0000_1234)],
                ..ColumnStats::default()
            };
            let source: ColumnStatistics = [("distribution".into(), stats)].into_iter().collect();
            let bytes = encode(&source, 31);
            let memory = MemoryBudget::new(1 << 20);
            let restored = ColumnStatistics::read_image(
                &mut bytes.as_slice(),
                &memory,
                &CancellationToken::new(),
            )
            .unwrap();
            assert_eq!(encode(&restored, 127), bytes);
            for (left, right) in restored["distribution"]
                .mcv_frequencies
                .iter()
                .zip(&source["distribution"].mcv_frequencies)
            {
                assert_eq!(left.to_bits(), right.to_bits());
            }
            drop(restored);
            assert_eq!(memory.used(), 0);
        }
    }
    let source = ColumnStatistics::default();
    let bytes = encode(&source, 1);
    assert_eq!(bytes, b"UQACST01\0\0\0\0\0\0\0\0");
    let memory = MemoryBudget::new(0);
    assert!(ColumnStatistics::read_image(
        &mut bytes.as_slice(),
        &memory,
        &CancellationToken::new()
    )
    .unwrap()
    .is_empty());
}

#[test]
fn native_column_statistics_skips_unknown_non_critical_and_rejects_unknown_critical_tags() {
    let source = fixture();
    let base = encode(&source, 4096);
    let token = CancellationToken::new();
    let memory = MemoryBudget::new(1 << 20);
    // Column "x" has header at offset 8 (col_count=1) + 8 (name_len=1) + 1 ('x') = 25..33 (field_count=8).
    let mut with_optional = base.clone();
    with_optional[25..33].copy_from_slice(&10u64.to_le_bytes());
    // Tag 20: non-critical unknown Bytes blob (e.g. future PG statistics slot).
    with_optional.extend_from_slice(&encode_field_header(20, false, WireType::Bytes));
    with_optional.extend_from_slice(&16u64.to_le_bytes());
    with_optional.extend_from_slice(b"future-slot-data");
    // Tag 21: non-critical unknown nested Record with Values & F64s.
    with_optional.extend_from_slice(&encode_field_header(21, false, WireType::Record));
    with_optional.extend_from_slice(&2u64.to_le_bytes());
    push_int_values(&mut with_optional, 1, false, &[100, 200]);
    with_optional.extend_from_slice(&encode_field_header(2, false, WireType::F64s));
    with_optional.extend_from_slice(&1u64.to_le_bytes());
    with_optional.extend_from_slice(&0.25f64.to_bits().to_le_bytes());

    let restored =
        ColumnStatistics::read_image(&mut with_optional.as_slice(), &memory, &token).unwrap();
    assert_eq!(encode(&restored, 64), base);
    drop(restored);
    assert_eq!(memory.used(), 0);

    let mut with_critical = base;
    with_critical[25..33].copy_from_slice(&9u64.to_le_bytes());
    push_u64(&mut with_critical, 20, true, 42);
    assert!(ColumnStatistics::read_image(&mut with_critical.as_slice(), &memory, &token).is_err());
    assert_eq!(memory.used(), 0);
}

#[test]
fn native_column_statistics_input_rejects_invalid_order_and_retires_denied_payloads() {
    let bytes = encode(&fixture(), 4096);
    let token = CancellationToken::new();
    let memory = MemoryBudget::new(1 << 20);
    for length in 0..bytes.len() {
        assert!(ColumnStatistics::read_image(&mut &bytes[..length], &memory, &token).is_err());
        assert_eq!(memory.used(), 0);
    }
    let mut trailing = bytes.clone();
    trailing.push(0);
    assert!(ColumnStatistics::read_image(&mut trailing.as_slice(), &memory, &token).is_err());
    let mut bad_magic = bytes.clone();
    bad_magic[0] = 255;
    assert!(ColumnStatistics::read_image(&mut bad_magic.as_slice(), &memory, &token).is_err());
    assert_eq!(memory.used(), 0);
    let mut duplicate = bytes.clone();
    duplicate[8..16].copy_from_slice(&2u64.to_le_bytes());
    duplicate.extend(&bytes[16..]);
    assert!(ColumnStatistics::read_image(&mut duplicate.as_slice(), &memory, &token).is_err());
    assert_eq!(memory.used(), 0);
    // Reject zero distribution_row_count and nested local_stats inside local_stats.
    let mut zero_dist = bytes.clone();
    zero_dist[25..33].copy_from_slice(&9u64.to_le_bytes());
    push_u64(&mut zero_dist, TAG_DISTRIBUTION_ROW_COUNT, false, 0);
    assert!(ColumnStatistics::read_image(&mut zero_dist.as_slice(), &memory, &token).is_err());
    assert_eq!(memory.used(), 0);

    let ample = MemoryBudget::new(1 << 20);
    drop(ColumnStatistics::read_image(&mut bytes.as_slice(), &ample, &token).unwrap());
    for limit in [0, 1, ample.peak() - 1] {
        let denied = MemoryBudget::new(limit);
        assert_eq!(
            ColumnStatistics::read_image(&mut bytes.as_slice(), &denied, &token)
                .unwrap_err()
                .sqlstate(),
            Some("53200")
        );
        assert_eq!(denied.used(), 0);
    }
    let exact = MemoryBudget::new(ample.peak());
    drop(ColumnStatistics::read_image(&mut bytes.as_slice(), &exact, &token).unwrap());
    assert_eq!(exact.used(), 0);
}

#[test]
fn native_column_statistics_output_borrows_payloads_and_retires_active_value_storage() {
    let source: ColumnStatistics = [(
        "x".repeat(1 << 20),
        ColumnStats {
            mcv_values: vec![Value::Str("y".repeat(8 << 20))],
            ..ColumnStats::default()
        },
    )]
    .into_iter()
    .collect();
    let memory = MemoryBudget::new(1 << 20);
    let token = CancellationToken::new();
    let mut buffer = vec![0; 20000];
    let mut written = 0;
    let allocations = allocation_counter::measure(|| {
        let mut reader = source.image_reader(&memory, &token).unwrap();
        assert_eq!(memory.used(), 0);
        loop {
            let count = reader.read(&mut buffer).unwrap();
            assert!(count <= 16384);
            if count == 0 {
                break;
            }
            written += count;
        }
    });
    assert!(written > 9 << 20);
    assert!(allocations.bytes_total < 65536);
    assert_eq!(memory.used(), 0);
    let mut reader = source.image_reader(&memory, &token).unwrap();
    while memory.used() == 0 {
        assert_ne!(reader.read(&mut buffer).unwrap(), 0);
    }
    token.cancel();
    assert!(reader.read(&mut buffer).is_err());
    assert_eq!(memory.used(), 0);
    assert!(reader.read(&mut []).is_err());
    let token = CancellationToken::new();
    let denied = MemoryBudget::new(0);
    let mut reader = source.image_reader(&denied, &token).unwrap();
    loop {
        match reader.read(&mut buffer) {
            Ok(count) => assert_ne!(count, 0),
            Err(error) => {
                assert_eq!(error.sqlstate(), Some("53200"));
                break;
            }
        }
    }
    assert!(reader.read(&mut buffer).is_err());
    assert_eq!(denied.used(), 0);
}

#[test]
fn native_column_statistics_input_retires_io_cancellation_and_unwinding() {
    struct Fault<'a> {
        bytes: &'a [u8],
        offset: usize,
        stop: usize,
        mode: u8,
        token: &'a CancellationToken,
    }
    impl std::io::Read for Fault<'_> {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            if self.offset >= self.stop {
                match self.mode {
                    0 => return Err(std::io::Error::other("statistics input")),
                    1 => self.token.cancel(),
                    _ => panic!("statistics unwind"),
                }
            }
            let n = out
                .len()
                .min(self.bytes.len() - self.offset)
                .min(self.stop.saturating_sub(self.offset).max(1));
            out[..n].copy_from_slice(&self.bytes[self.offset..self.offset + n]);
            self.offset += n;
            Ok(n)
        }
    }
    let bytes = encode(&fixture(), 17);
    let memory = MemoryBudget::new(1 << 20);
    for mode in 0..3 {
        for stop in [17, bytes.len() / 2, bytes.len()] {
            let token = CancellationToken::new();
            let mut input = Fault {
                bytes: &bytes,
                offset: 0,
                stop,
                mode,
                token: &token,
            };
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                ColumnStatistics::read_image(&mut input, &memory, &token)
            }));
            assert!(result.is_err() || result.unwrap().is_err());
            assert_eq!(memory.used(), 0);
        }
    }
}

#[test]
fn native_column_statistics_writer_failure_retires_active_traversal() {
    struct Fault(bool);
    impl Write for Fault {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            assert!(!self.0, "statistics output unwind");
            Err(std::io::Error::other("statistics output failure"))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let source: ColumnStatistics = [(
        "x".into(),
        ColumnStats {
            min_value: Some(Value::Str("z".repeat(1 << 20))),
            ..ColumnStats::default()
        },
    )]
    .into_iter()
    .collect();
    let memory = MemoryBudget::new(1 << 20);
    let token = CancellationToken::new();
    for unwind in [false, true] {
        let mut reader = source.image_reader(&memory, &token).unwrap();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            reader.write_to(&mut Fault(unwind))
        }));
        assert!(result.is_err() || result.unwrap().is_err());
        assert_eq!(memory.used(), 0);
        assert!(reader.read(&mut []).is_err());
    }
}

#[test]
fn native_column_statistics_tagged_images_preserve_width_inheritance_and_local_stats() {
    let local = ColumnStats {
        distinct_count: 2,
        null_count: 0,
        row_count: 2,
        avg_width: Some(4),
        inherited: Some(false),
        pg_stadistinct: Some(-1.0),
        correlation: Some(1.0),
        min_value: Some(Value::Int(1)),
        max_value: Some(Value::Int(2)),
        histogram: vec![Value::Int(1), Value::Int(2)],
        ..ColumnStats::default()
    };
    let inherited = ColumnStats {
        distinct_count: 5,
        null_count: 1,
        row_count: 0,
        distribution_row_count: Some(6),
        avg_width: Some(12),
        inherited: Some(true),
        pg_stadistinct: Some(-0.833_333_3),
        correlation: Some(-0.5),
        min_value: Some(Value::Int(1)),
        max_value: Some(Value::Int(30)),
        histogram: vec![
            Value::Int(2),
            Value::Int(10),
            Value::Int(20),
            Value::Int(30),
        ],
        mcv_values: vec![Value::Int(1)],
        mcv_frequencies: vec![2.0 / 6.0],
        local_stats: Some(Box::new(local)),
    };
    let source: ColumnStatistics = [("id".into(), inherited)].into_iter().collect();
    let bytes = encode(&source, 17);
    assert!(bytes.starts_with(b"UQACST01"));
    let memory = MemoryBudget::new(1 << 20);
    let restored =
        ColumnStatistics::read_image(&mut bytes.as_slice(), &memory, &CancellationToken::new())
            .unwrap();
    assert_eq!(encode(&restored, 127), bytes);
    let col = &restored["id"];
    assert_eq!(col.row_count, 0);
    assert_eq!(col.distribution_row_count, Some(6));
    assert_eq!(col.effective_distribution_row_count(), 6);
    assert_eq!(col.avg_width, Some(12));
    assert_eq!(col.inherited, Some(true));
    assert_eq!(col.pg_stadistinct, Some(-0.833_333_3));
    assert_eq!(col.correlation, Some(-0.5));
    let restored_local = col.local_stats.as_deref().expect("local population");
    assert_eq!(restored_local.row_count, 2);
    assert_eq!(restored_local.avg_width, Some(4));
    assert_eq!(restored_local.inherited, Some(false));
    assert_eq!(restored_local.pg_stadistinct, Some(-1.0));
    assert_eq!(restored_local.correlation, Some(1.0));
    assert_eq!(restored_local.histogram, [Value::Int(1), Value::Int(2)]);
    drop(restored);
    assert_eq!(memory.used(), 0);
}

mod windows;

#[test]
fn index_images_preserve_object_identity_empty_populations_and_distribution_values() {
    let control = uqa_core::memory::ProductionControl::uncontrolled();
    let stored = fixture()
        .with_index_statistics(
            [
                Ok((
                    [9; 16],
                    IndexColumnStatistics {
                        rows: 0,
                        btree: None,
                        columns: [(
                            IndexColumnStatistics::attribute_key(2),
                            fixture()["x"].clone(),
                        )]
                        .into_iter()
                        .collect(),
                    },
                )),
                Ok((
                    [3; 16],
                    IndexColumnStatistics {
                        rows: 19,
                        btree: Some(crate::cardinality::BTreeSample {
                            pages: 5,
                            levels: 2,
                            excluded: 11,
                        }),
                        columns: ColumnStatistics::default(),
                    },
                )),
            ],
            control,
        )
        .unwrap();
    let bytes = encode(&stored, 1);
    assert_eq!(encode(&stored, 29), bytes);
    assert_eq!(&bytes[..8], &INDEX_MAGIC);
    let token = CancellationToken::new();
    let budget = MemoryBudget::new(1 << 20);
    let copy = ColumnStatistics::read_image(&mut bytes.as_slice(), &budget, &token).unwrap();
    assert_eq!(copy.index_statistics().count(), 2);
    assert_eq!(copy.index_statistics_for(&[3; 16]).unwrap().rows, 19);
    assert_eq!(
        copy.index_statistics_for(&[3; 16]).unwrap().btree,
        Some(crate::cardinality::BTreeSample {
            pages: 5,
            levels: 2,
            excluded: 11
        })
    );
    let index = copy.index_statistics_for(&[9; 16]).unwrap();
    assert_eq!(index.rows, 0);
    assert_eq!(
        index.attribute(2).unwrap().histogram,
        fixture()["x"].histogram
    );
    let restricted = copy
        .with_replacements(&ColumnStatistics::default(), control)
        .unwrap();
    assert_eq!(encode(&restricted, 7), bytes);
    let retired = restricted.without_index(&[9; 16], control).unwrap();
    assert_eq!(retired.index_statistics().count(), 1);
    assert!(retired.index_statistics_for(&[9; 16]).is_none());
    assert_eq!(
        encode(&retired.without_index(&[3; 16], control).unwrap(), 13),
        encode(&fixture(), 13)
    );
    drop((retired, restricted, copy));
    assert_eq!(budget.used(), 0);
    for tail in [1, 24, 25] {
        assert!(
            ColumnStatistics::read_image(&mut &bytes[..bytes.len() - tail], &budget, &token)
                .is_err()
        );
        assert_eq!(budget.used(), 0);
    }
}
