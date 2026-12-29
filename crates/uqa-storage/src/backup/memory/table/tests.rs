//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_core::image_io::tagged::{encode_field_header, WireType};

mod input;

fn properties() -> MemoryTableProperties {
    MemoryTableProperties {
        object_id: [0x11; 16],
        storage_generation: [0x22; 16],
        catalog_oids: Some(MemoryRelationIdentities {
            relation: 42,
            row_type: None,
            array_type: Some(43),
            rule: Some(44),
        }),
        persistence: 1,
        on_commit: 0,
        columns_declared: true,
        maps_integer_keys: false,
        statistics: MemoryTableStatistics {
            loaded: true,
            dirty: true,
        },
        next_id: 1_u128 << 64,
        last_tuple_location: None,
        has_row_security: false,
    }
}

fn push_bytes(out: &mut Vec<u8>, tag: u16, critical: bool, payload: &[u8]) {
    out.extend_from_slice(&encode_field_header(tag, critical, WireType::Bytes));
    out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    out.extend_from_slice(payload);
}

fn wire() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"UQAMTM01");
    out.extend_from_slice(&13u64.to_le_bytes());
    push_bytes(&mut out, 1, true, &[0x11; 16]);
    push_bytes(&mut out, 2, true, &[0x22; 16]);
    out.extend_from_slice(&encode_field_header(3, true, WireType::Record));
    out.extend_from_slice(&3u64.to_le_bytes());
    push_bytes(&mut out, 1, true, &42u32.to_le_bytes());
    push_bytes(&mut out, 3, true, &43u32.to_le_bytes());
    push_bytes(&mut out, 4, true, &44u32.to_le_bytes());
    push_bytes(&mut out, 4, true, &[1]);
    push_bytes(&mut out, 5, true, &[0]);
    push_bytes(&mut out, 6, true, &[1]);
    push_bytes(&mut out, 7, true, &[0]);
    push_bytes(&mut out, 8, true, &[1]);
    push_bytes(&mut out, 9, true, &[1]);
    push_bytes(&mut out, 10, true, &(1_u128 << 64).to_le_bytes());
    out.extend_from_slice(&encode_field_header(11, true, WireType::BytesList));
    out.extend_from_slice(&2u64.to_le_bytes());
    for field in ["body", "한글"] {
        out.extend_from_slice(&(field.len() as u64).to_le_bytes());
        out.extend_from_slice(field.as_bytes());
    }
    push_bytes(&mut out, 12, true, &[0, 1, 255]);
    push_bytes(&mut out, 13, true, &[]);
    out
}

fn metadata<'a>(fields: &'a [String], analyzer: &'a [u8]) -> MemoryTableMetadata<'a> {
    MemoryTableMetadata {
        properties: properties(),
        fts_fields: fields,
        storage_options: &[],
        analyzer,
        row_type_array_name: Some(""),
    }
}

fn encode(value: MemoryTableMetadata<'_>, window: usize) -> Vec<u8> {
    let control = StorageReadControl::with_limit(4096);
    let mut reader = memory_table_metadata_reader(value, &control).unwrap();
    let mut bytes = Vec::new();
    let mut buffer = vec![0; window];
    loop {
        let count = reader.read(&mut buffer).unwrap();
        if count == 0 {
            break;
        }
        assert!(count <= 16 * 1024);
        bytes.extend_from_slice(&buffer[..count]);
    }
    drop(reader);
    assert_eq!(control.memory().used(), 0);
    bytes
}

#[test]
fn memory_table_metadata_preserves_independent_wire_and_native_optional_values() {
    let fields = vec!["body".into(), "한글".into()];
    for window in [1, 7, 8192, 32768] {
        assert_eq!(encode(metadata(&fields, &[0, 1, 255]), window), wire());
    }
    let control = StorageReadControl::with_limit(4096);
    let decoded = read_memory_table_metadata(&mut wire().as_slice(), &control).unwrap();
    assert_eq!(decoded.properties, properties());
    assert!(decoded
        .fts_fields
        .iter()
        .map(String::as_str)
        .eq(["body", "한글"]));
    assert_eq!(**decoded.analyzer, [0, 1, 255]);
    assert_eq!(
        decoded.row_type_array_name.as_ref().map(String::as_str),
        Some("")
    );
    drop(decoded);
    assert_eq!(control.memory().used(), 0);
    for name in [None, Some(""), Some("saved_array")] {
        let mut value = metadata(&[], &[]);
        value.properties.catalog_oids = None;
        value.properties.next_id = u128::MAX;
        value.row_type_array_name = name;
        let bytes = encode(value, 1);
        let decoded = read_memory_table_metadata(&mut bytes.as_slice(), &control).unwrap();
        assert_eq!(decoded.properties.catalog_oids, None);
        assert_eq!(decoded.properties.next_id, u128::MAX);
        assert_eq!(
            decoded.row_type_array_name.as_ref().map(String::as_str),
            name
        );
        assert!(decoded.fts_fields.is_empty());
        assert!(decoded.analyzer.is_empty());
        drop(decoded);
        assert_eq!(control.memory().used(), 0);
    }
}

#[test]
fn row_security_presence_is_an_ordered_critical_table_field() {
    let fields = vec!["body".into(), "한글".into()];
    let mut value = metadata(&fields, &[0, 1, 255]);
    value.properties.has_row_security = true;
    let mut reference = wire();
    reference[8..16].copy_from_slice(&14u64.to_le_bytes());
    push_bytes(&mut reference, 15, true, &[1]);
    assert_eq!(encode(value, 1), reference);
    let control = StorageReadControl::with_limit(4096);
    let restored = read_memory_table_metadata(&mut reference.as_slice(), &control).unwrap();
    assert!(restored.properties.has_row_security);
    drop(restored);
    *reference.last_mut().unwrap() = 2;
    assert!(read_memory_table_metadata(&mut reference.as_slice(), &control).is_err());
    assert_eq!(control.memory().used(), 0);
}

#[test]
fn memory_table_metadata_skips_unknown_non_critical_and_rejects_unknown_critical_fields() {
    let control = StorageReadControl::with_limit(4096);
    let mut with_optional = wire();
    with_optional[8..16].copy_from_slice(&14u64.to_le_bytes());
    push_bytes(&mut with_optional, 50, false, b"future-advisory-metadata");
    let decoded = read_memory_table_metadata(&mut with_optional.as_slice(), &control).unwrap();
    assert_eq!(decoded.properties, properties());
    assert_eq!(&**decoded.analyzer, &[0, 1, 255]);
    assert_eq!(decoded.row_type_array_name.as_deref(), Some(""));
    drop(decoded);
    assert_eq!(control.memory().used(), 0);

    let mut with_critical = wire();
    with_critical[8..16].copy_from_slice(&14u64.to_le_bytes());
    push_bytes(&mut with_critical, 50, true, b"future-critical-metadata");
    assert!(read_memory_table_metadata(&mut with_critical.as_slice(), &control).is_err());
    assert_eq!(control.memory().used(), 0);
}

#[test]
fn memory_table_metadata_rejects_truncation_tags_trailing_bytes_and_unadmitted_counts() {
    let bytes = wire();
    let control = StorageReadControl::with_limit(4096);
    for length in 0..bytes.len() {
        assert!(
            read_memory_table_metadata(&mut &bytes[..length], &control).is_err(),
            "prefix {length}"
        );
        assert_eq!(control.memory().used(), 0);
    }
    let mut bad_magic = bytes.clone();
    bad_magic[0] = 255;
    assert!(read_memory_table_metadata(&mut bad_magic.as_slice(), &control).is_err());
    let mut trailing = bytes.clone();
    trailing.push(0);
    assert!(read_memory_table_metadata(&mut trailing.as_slice(), &control).is_err());
    // Oversized BytesList count triggers memory budget denial without allocating.
    let mut no_trailing = metadata(&[], &[]);
    no_trailing.row_type_array_name = None;
    let mut oversized = encode(no_trailing, 4096);
    let count = u64::from_le_bytes(oversized[8..16].try_into().unwrap());
    oversized[8..16].copy_from_slice(&(count + 1).to_le_bytes());
    oversized.extend_from_slice(&encode_field_header(11, true, WireType::BytesList));
    oversized.extend_from_slice(&u64::MAX.to_le_bytes());
    assert!(matches!(
        read_memory_table_metadata(&mut oversized.as_slice(), &control),
        Err(StorageBackendError::Memory(_))
    ));
    assert_eq!(control.memory().used(), 0);
    // Missing required core field (TAG_NEXT_ID) is rejected.
    let mut missing = Vec::new();
    missing.extend_from_slice(b"UQAMTM01");
    missing.extend_from_slice(&1u64.to_le_bytes());
    push_bytes(&mut missing, 1, true, &[0x11; 16]);
    assert!(read_memory_table_metadata(&mut missing.as_slice(), &control).is_err());
    assert_eq!(control.memory().used(), 0);
}

#[test]
fn memory_table_metadata_streams_large_borrowed_configuration_without_payload_scratch() {
    let fields = vec!["body".repeat(16384), String::new()];
    let analyzer = vec![37; 4 << 20];
    let control = StorageReadControl::with_limit(4096);
    let mut reader = memory_table_metadata_reader(metadata(&fields, &analyzer), &control).unwrap();
    let retained = control.memory().used();
    let mut bytes = 0;
    let mut buffer = vec![0; 32768];
    let usage = allocation_counter::measure(|| loop {
        let count = reader.read(&mut buffer).unwrap();
        if count == 0 {
            break;
        }
        assert!(count <= 16 * 1024);
        bytes += count;
    });
    assert_eq!(usage.count_total, 0);
    assert!(retained < 4096);
    // Verify exact tagged byte count: prefix + fts_fields + analyzer + row_type_array_name.
    let small_len = encode(metadata(&[], &[]), 4096).len();
    let expected =
        small_len + (3 + 8 + 8 + fields[0].len() + 8 + fields[1].len()) + (3 + 8 + analyzer.len());
    assert_eq!(bytes, expected);
    assert_eq!(control.memory().used(), 0);
}

#[test]
fn memory_table_metadata_cancellation_and_unwind_release_private_payloads() {
    struct Failing<'a> {
        bytes: &'a [u8],
        read: usize,
    }
    impl Read for Failing<'_> {
        fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
            assert!(self.read < 240, "input unwound after field admission");
            let count = self.bytes.read(output)?;
            self.read += count;
            Ok(count)
        }
    }
    let control = StorageReadControl::with_limit(4096);
    let mut reader = memory_table_metadata_reader(metadata(&[], &[]), &control).unwrap();
    reader.read(&mut [0; 7]).unwrap();
    control.cancellation().cancel();
    assert!(reader.read(&mut [0; 7]).is_err());
    assert_eq!(control.memory().used(), 0);
    assert!(reader.read(&mut [0; 7]).is_err());

    let control = StorageReadControl::with_limit(4096);
    let bytes = wire();
    let mut input = Failing {
        bytes: &bytes,
        read: 0,
    };
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        read_memory_table_metadata(&mut input, &control).unwrap();
    }))
    .is_err());
    assert_eq!(control.memory().used(), 0);
    let denied = StorageReadControl::with_limit(0);
    assert!(matches!(
        read_memory_table_metadata(&mut bytes.as_slice(), &denied),
        Err(StorageBackendError::Memory(_))
    ));
    assert_eq!(denied.memory().used(), 0);
}

#[test]
fn memory_table_metadata_names_keep_native_allocations_after_parent_retirement() {
    let fields = vec!["x".repeat(1 << 20), "second".into()];
    let mut value = metadata(&fields, &[1, 2, 3]);
    value.row_type_array_name = Some("saved_array");
    let bytes = encode(value, 8192);
    drop(fields);
    let control = StorageReadControl::with_limit(2 << 20);
    let mut decoded = None;
    let allocations = allocation_counter::measure(|| {
        decoded = Some(read_memory_table_metadata(&mut bytes.as_slice(), &control).unwrap());
    });
    assert!(
        allocations.bytes_total < (1 << 20) + 4096,
        "{allocations:?}"
    );
    let (decoded, parent_memory) = decoded.unwrap().into_parts();
    let DecodedMemoryTableMetadata {
        fts_fields,
        row_type_array_name,
        analyzer,
        ..
    } = decoded;
    assert_eq!(
        fts_fields.reserved_bytes(),
        fts_fields.capacity() * size_of::<String>()
            + fts_fields.iter().map(String::capacity).sum::<usize>()
    );
    assert_eq!(
        row_type_array_name.reserved_bytes(),
        row_type_array_name.as_ref().unwrap().capacity()
    );
    drop((parent_memory, analyzer, bytes));
    assert_eq!(
        control.memory().used(),
        fts_fields.reserved_bytes() + row_type_array_name.reserved_bytes()
    );
    std::thread::spawn(move || {
        assert_eq!(fts_fields[0].len(), 1 << 20);
        assert!(fts_fields[0].bytes().all(|byte| byte == b'x'));
        assert_eq!(fts_fields[1], "second");
        assert_eq!(row_type_array_name.as_deref(), Some("saved_array"));
    })
    .join()
    .unwrap();
    assert_eq!(control.memory().used(), 0);
}
