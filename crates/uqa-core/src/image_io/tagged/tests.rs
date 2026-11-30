//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::{
    image_io::{decode_image, ImageDecodeWindow, ImageDecoder},
    memory::MemoryBudget,
    value_image::write_value_image,
    CancellationToken, Value,
};
use std::io::Cursor;

#[test]
fn tagged_fields_round_trip_and_skip_unknown_non_critical_wire_types() {
    let mut encoded = Vec::new();
    // 8 fields: known critical tag 1, unknown non-critical tags of every wire type (2..=7), known tag 8.
    encoded.extend_from_slice(&8u64.to_le_bytes());

    let mut head = TaggedBuf::<64>::new();
    head.put_u64(1, true, 42);
    // Tag 2 (non-critical Bytes): 12 KiB blob
    head.put_header(2, false, WireType::Bytes);
    head.put_count(12_288);
    encoded.extend_from_slice(head.as_slice());
    encoded.extend(std::iter::repeat_n(0xAB, 12_288));

    // Tag 3 (non-critical U64)
    let mut mid = TaggedBuf::<128>::new();
    mid.put_u64(3, false, 999);
    // Tag 4 (non-critical F64s): 3 values
    mid.put_f64s_header(4, false, 3);
    for v in [1.5f64, -0.0, f64::INFINITY] {
        mid.put_raw(&v.to_bits().to_le_bytes());
    }
    // Tag 5 (non-critical BytesList): 2 entries
    mid.put_bytes_list_header(5, false, 2);
    mid.put_count(3);
    mid.put_raw(b"abc");
    mid.put_count(2);
    mid.put_raw(b"xy");
    // Tag 6 (non-critical Values): 2 Values
    mid.put_values_header(6, false, 2);
    encoded.extend_from_slice(mid.as_slice());
    let token = CancellationToken::new();
    let write_memory = MemoryBudget::new(1 << 20);
    write_value_image(&Value::Int(-7), &mut encoded, &write_memory, &token).unwrap();
    write_value_image(
        &Value::Str("한글".into()),
        &mut encoded,
        &write_memory,
        &token,
    )
    .unwrap();

    // Tag 7 (non-critical nested Record containing a nested Bytes and U64)
    let mut nested = TaggedBuf::<64>::new();
    nested.put_record_header(7, false, 2);
    nested.put_bytes(1, true, b"inner");
    nested.put_u64(2, false, 12345);
    // Tag 8 (known non-critical i32)
    nested.put_i32(8, false, -55);
    encoded.extend_from_slice(nested.as_slice());

    for (bytes, steps) in [(1, 7), (17, 3), (4096, 16)] {
        let memory = MemoryBudget::new(1 << 20);
        let token = CancellationToken::new();
        let mut decoder =
            ImageDecoder::<(u64, i32)>::new(&memory, &token, |mut reader| async move {
                let mut input = reader.input();
                let count = input.count().await?;
                let mut previous = None;
                let mut first = 0u64;
                let mut last = 0i32;
                for _ in 0..count {
                    let header = read_field_header(&mut input, previous).await?;
                    previous = Some(header.tag);
                    match header.tag {
                        1 => first = read_u64(&mut input, header).await?,
                        8 => last = read_i32(&mut input, header).await?,
                        _ => skip_unknown_field(&mut input, header, 0).await?,
                    }
                }
                input.end().await?;
                Ok((first, last))
            })
            .unwrap();
        let mut cursor = Cursor::new(encoded.as_slice());
        let mut result = None;
        for _ in 0..encoded.len() * 4 + 1024 {
            if let Some(value) = decoder
                .advance(&mut cursor, ImageDecodeWindow { bytes, steps })
                .unwrap()
            {
                result = Some(value);
                break;
            }
        }
        assert_eq!(result, Some((42, -55)));
        assert_eq!(memory.used(), 0);
    }
}

#[test]
fn tagged_fields_reject_unknown_critical_unordered_duplicate_and_overdeep_records() {
    let memory = MemoryBudget::new(1 << 20);
    let token = CancellationToken::new();

    // Unknown critical field rejected.
    let mut critical = TaggedBuf::<32>::new();
    critical.put_count(1);
    critical.put_u64(99, true, 1);
    let err = decode_image(
        &mut critical.as_slice(),
        &memory,
        &token,
        async |mut input| {
            let count = input.count().await?;
            let mut prev = None;
            for _ in 0..count {
                let header = read_field_header(&mut input, prev).await?;
                prev = Some(header.tag);
                skip_unknown_field(&mut input, header, 0).await?;
            }
            Ok::<(), ImageIoError>(())
        },
    );
    assert!(err.is_err());

    // Duplicate tag rejected.
    let mut duplicate = TaggedBuf::<64>::new();
    duplicate.put_count(2);
    duplicate.put_u64(1, false, 1);
    duplicate.put_u64(1, false, 2);
    assert!(decode_image(
        &mut duplicate.as_slice(),
        &memory,
        &token,
        async |mut input| {
            let count = input.count().await?;
            let mut prev = None;
            for _ in 0..count {
                let header = read_field_header(&mut input, prev).await?;
                prev = Some(header.tag);
                skip_unknown_field(&mut input, header, 0).await?;
            }
            Ok::<(), ImageIoError>(())
        },
    )
    .is_err());

    // Out-of-order tag rejected.
    let mut unordered = TaggedBuf::<64>::new();
    unordered.put_count(2);
    unordered.put_u64(2, false, 1);
    unordered.put_u64(1, false, 2);
    assert!(decode_image(
        &mut unordered.as_slice(),
        &memory,
        &token,
        async |mut input| {
            let count = input.count().await?;
            let mut prev = None;
            for _ in 0..count {
                let header = read_field_header(&mut input, prev).await?;
                prev = Some(header.tag);
                skip_unknown_field(&mut input, header, 0).await?;
            }
            Ok::<(), ImageIoError>(())
        },
    )
    .is_err());

    // Nesting beyond MAX_RECORD_DEPTH rejected.
    let mut deep = TaggedBuf::<128>::new();
    deep.put_count(1);
    for _ in 0..=MAX_RECORD_DEPTH {
        deep.put_record_header(1, false, 1);
    }
    deep.put_u64(1, false, 0);
    assert!(
        decode_image(&mut deep.as_slice(), &memory, &token, async |mut input| {
            let count = input.count().await?;
            let mut prev = None;
            for _ in 0..count {
                let header = read_field_header(&mut input, prev).await?;
                prev = Some(header.tag);
                skip_unknown_field(&mut input, header, 0).await?;
            }
            Ok::<(), ImageIoError>(())
        },)
        .is_err()
    );
    assert_eq!(memory.used(), 0);
}
