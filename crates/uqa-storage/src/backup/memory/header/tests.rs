//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_core::image_io::tagged::{encode_field_header, TaggedBuf, WireType};

fn bytes(header: MemoryImageHeader) -> Vec<u8> {
    let control = StorageReadControl::with_limit(4096);
    let mut reader = header.image_reader(&control).unwrap();
    let mut bytes = Vec::new();
    let mut buffer = [0; 3];
    loop {
        let count = reader.read(&mut buffer).unwrap();
        if count == 0 {
            break;
        }
        bytes.extend_from_slice(&buffer[..count]);
    }
    drop(reader);
    assert_eq!(control.memory().used(), 0);
    bytes
}

#[test]
fn memory_header_preserves_absent_zero_and_exhausted_allocator_positions() {
    let control = StorageReadControl::with_limit(4096);
    for position in [None, Some(0), Some(16384), Some(u64::MAX)] {
        let header = MemoryImageHeader {
            source: DatabaseId::from_bytes([17; 16]),
            catalog_oid_position: position,
            namespace_tuple_end: None,
            relation_tuple_ends: RelationCatalogPositions::default(),
        };
        let encoded = bytes(header);
        assert_eq!(&encoded[..8], b"UQAMEM01");
        assert_eq!(
            MemoryImageHeader::read_image(&mut encoded.as_slice(), &control).unwrap(),
            header
        );
    }
    assert_eq!(control.memory().used(), 0);
}

#[test]
fn memory_header_skips_unknown_non_critical_fields_and_rejects_unknown_critical_fields() {
    let control = StorageReadControl::with_limit(4096);
    let source = [17; 16];

    // Forward compatibility: unknown non-critical field (tag 99) is cleanly skipped.
    let mut extended = TaggedBuf::<128>::new();
    extended.put_raw(MAGIC);
    extended.put_count(3);
    extended.put_bytes(TAG_SOURCE, true, &source);
    extended.put_u64(TAG_CATALOG_OID_POSITION, true, 512);
    extended.put_bytes(99, false, b"future-advisory-metadata");
    assert_eq!(
        MemoryImageHeader::read_image(&mut extended.as_slice(), &control).unwrap(),
        MemoryImageHeader {
            source: DatabaseId::from_bytes(source),
            catalog_oid_position: Some(512),
            namespace_tuple_end: None,
            relation_tuple_ends: RelationCatalogPositions::default(),
        }
    );

    // Safety: unknown critical field (tag 99 with critical=true) is rejected.
    let mut critical = TaggedBuf::<128>::new();
    critical.put_raw(MAGIC);
    critical.put_count(2);
    critical.put_bytes(TAG_SOURCE, true, &source);
    critical.put_u64(99, true, 1);
    assert!(MemoryImageHeader::read_image(&mut critical.as_slice(), &control).is_err());

    assert_eq!(control.memory().used(), 0);
}

#[test]
fn memory_header_rejects_invalid_tags_hidden_absent_payloads_and_trailing_bytes() {
    let control = StorageReadControl::with_limit(4096);
    let header = MemoryImageHeader {
        source: DatabaseId::from_bytes([17; 16]),
        catalog_oid_position: None,
        namespace_tuple_end: None,
        relation_tuple_ends: RelationCatalogPositions::default(),
    };
    let encoded = bytes(header);
    for length in 0..encoded.len() {
        assert!(MemoryImageHeader::read_image(&mut &encoded[..length], &control).is_err());
    }
    let mut bad_magic = encoded.clone();
    bad_magic[0] = 0;
    assert!(MemoryImageHeader::read_image(&mut bad_magic.as_slice(), &control).is_err());

    let mut trailing = encoded;
    trailing.push(0);
    assert!(MemoryImageHeader::read_image(&mut trailing.as_slice(), &control).is_err());

    let mut missing_source = TaggedBuf::<32>::new();
    missing_source.put_raw(MAGIC);
    missing_source.put_count(0);
    assert!(MemoryImageHeader::read_image(&mut missing_source.as_slice(), &control).is_err());

    let mut zero_source = TaggedBuf::<64>::new();
    zero_source.put_raw(MAGIC);
    zero_source.put_count(1);
    zero_source.put_bytes(TAG_SOURCE, true, &[0; 16]);
    assert!(MemoryImageHeader::read_image(&mut zero_source.as_slice(), &control).is_err());

    assert!(MemoryImageHeader {
        source: DatabaseId::from_bytes([0; 16]),
        ..header
    }
    .image_reader(&control)
    .is_err());
    assert_eq!(control.memory().used(), 0);
}

#[test]
fn memory_header_read_image_enforces_max_header_bytes_without_truncating() {
    let control = StorageReadControl::with_limit(4096);
    let source = [17; 16];
    let build_with_extension = |payload_len: usize| {
        let mut prefix = TaggedBuf::<64>::new();
        prefix.put_raw(MAGIC);
        prefix.put_count(2);
        prefix.put_bytes(TAG_SOURCE, true, &source);
        let mut out = prefix.as_slice().to_vec();
        out.extend_from_slice(&encode_field_header(99, false, WireType::Bytes));
        out.extend_from_slice(&(payload_len as u64).to_le_bytes());
        out.resize(out.len() + payload_len, 0xAB);
        out
    };

    // Exact MAX_HEADER_BYTES header with optional extension is accepted.
    let empty_overhead = build_with_extension(0).len();
    let max_payload = usize::try_from(MAX_HEADER_BYTES).unwrap() - empty_overhead;
    let exact = build_with_extension(max_payload);
    assert_eq!(exact.len() as u64, MAX_HEADER_BYTES);
    assert_eq!(
        MemoryImageHeader::read_image(&mut exact.as_slice(), &control).unwrap(),
        MemoryImageHeader {
            source: DatabaseId::from_bytes(source),
            catalog_oid_position: None,
            namespace_tuple_end: None,
            relation_tuple_ends: RelationCatalogPositions::default(),
        }
    );

    // Oversized unknown non-critical Bytes extension (MAX_HEADER_BYTES + 1) is rejected.
    let oversized = build_with_extension(max_payload + 1);
    assert_eq!(oversized.len() as u64, MAX_HEADER_BYTES + 1);
    assert!(MemoryImageHeader::read_image(&mut oversized.as_slice(), &control).is_err());

    // Exact MAX_HEADER_BYTES followed by a trailing byte is rejected rather than silently truncated.
    let mut exact_plus_trailing = exact;
    exact_plus_trailing.push(0);
    assert!(MemoryImageHeader::read_image(&mut exact_plus_trailing.as_slice(), &control).is_err());
    assert_eq!(control.memory().used(), 0);
}

#[test]
fn positional_header_preserves_allocator_presence_and_rejects_malformed_images() {
    let control = StorageReadControl::with_limit(4096);
    let mut bytes = [0_u8; 33];
    bytes[..8].copy_from_slice(b"UQAMEM02");
    bytes[8..24].fill(17);
    for position in [None, Some(0_u64), Some(u64::MAX)] {
        bytes[24] = u8::from(position.is_some());
        bytes[25..].copy_from_slice(&position.unwrap_or_default().to_le_bytes());
        let (header, layout) =
            MemoryImageHeader::read_layout(&mut bytes.as_slice(), &control).unwrap();
        assert_eq!(layout, ImageFieldLayout::Positional);
        assert_eq!(header.source.as_bytes(), [17; 16]);
        assert_eq!(header.catalog_oid_position, position);
    }
    for end in 0..bytes.len() {
        assert!(MemoryImageHeader::read_image(&mut &bytes[..end], &control).is_err());
    }
    let mut trailing = bytes.to_vec();
    trailing.push(0);
    assert!(MemoryImageHeader::read_image(&mut trailing.as_slice(), &control).is_err());
    for flag in [0, 2] {
        bytes[24] = flag;
        assert!(MemoryImageHeader::read_image(&mut bytes.as_slice(), &control).is_err());
    }
    bytes[24] = 1;
    bytes[8..24].fill(0);
    assert!(MemoryImageHeader::read_image(&mut bytes.as_slice(), &control).is_err());
}

#[test]
fn namespace_allocation_end_roundtrips_as_a_six_byte_critical_field() {
    let control = StorageReadControl::with_limit(4096);
    let mut header = MemoryImageHeader {
        source: DatabaseId::from_bytes([7; 16]),
        catalog_oid_position: None,
        namespace_tuple_end: crate::TupleLocation::new(1234, 45),
        relation_tuple_ends: RelationCatalogPositions::default(),
    };
    let data = bytes(header);
    assert_eq!(
        MemoryImageHeader::read_image(&mut data.as_slice(), &control).unwrap(),
        header
    );
    for address in [[0; 6], [255; 6], [0, 0, 0, 0, 1, 0]] {
        let mut damaged = data.clone();
        let end = damaged.len() - 6;
        damaged[end..].copy_from_slice(&address);
        assert!(MemoryImageHeader::read_image(&mut damaged.as_slice(), &control).is_err());
    }
    header.namespace_tuple_end = crate::TupleLocation::new(0, 1);
    assert!(header.image_reader(&control).is_err());
}

#[test]
fn relation_and_attribute_high_water_marks_are_independent() {
    let control = StorageReadControl::with_limit(4096);
    for relation in [None, crate::TupleLocation::new(2, 17)] {
        for attribute in [None, crate::TupleLocation::new(4, 23)] {
            let header = MemoryImageHeader {
                source: DatabaseId::from_bytes([3; 16]),
                catalog_oid_position: Some(48_000),
                namespace_tuple_end: crate::TupleLocation::new(1, 7),
                relation_tuple_ends: crate::catalog::RelationCatalogPositions {
                    relation,
                    attribute,
                },
            };
            let data = bytes(header);
            assert_eq!(
                MemoryImageHeader::read_image(&mut data.as_slice(), &control).unwrap(),
                header
            );
        }
    }
}
