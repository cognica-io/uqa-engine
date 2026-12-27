//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::super::{decode_stored_document_value, encode_stored_document_value};
use super::*;
use crate::document_store::StoredDocument;
use crate::key_value::DOCUMENT_VALUE_V2_PREFIX;
use crate::StorageBackendError;
use uqa_core::{memory::MemoryError, Value};

fn encoded(prefix: &[u8], body: &str) -> Vec<u8> {
    [prefix, body.as_bytes()].concat()
}

#[test]
fn located_records_preserve_the_address_and_reject_truncated_or_invalid_locations() {
    use crate::key_value::{codec::decode_stored_document_slots, DOCUMENT_VALUE_V3_PREFIX};
    use crate::TupleLocation;

    let location = TupleLocation::new(u32::MAX - 1, 17).unwrap();
    let metadata = DocumentMetadata::with_tuple_xmin(u32::MAX)
        .with_tuple_location(location)
        .with_tuple_command_id(17);
    let source = StoredDocument::with_metadata(
        Document::from([("tuple_location".into(), Value::Int(-4))]),
        metadata,
    );
    let encoded = encode_stored_document_value(&source).unwrap();
    assert!(encoded.starts_with(DOCUMENT_VALUE_V3_PREFIX));
    let stored = parity(&encoded).unwrap();
    assert_eq!(stored.metadata(), metadata);
    let control = StorageReadControl::with_limit(1 << 20);
    let slots = decode_stored_document_slots(&encoded, &["tuple_location"], &control).unwrap();
    assert_eq!(slots.get(0), Some(&Value::Int(-4)));
    for address in [
        &[][..],
        &[1, 2, 3, 4, 5],
        &[0; 6],
        &[255, 255, 255, 255, 1, 0],
    ] {
        let mut invalid = [DOCUMENT_VALUE_V3_PREFIX, address].concat();
        if address.len() == 6 {
            invalid.extend_from_slice(br#"{"fields":{}}"#);
        }
        assert!(parity(&invalid).is_none());
        assert!(decode_stored_document_slots(&invalid, &[], &control).is_err());
    }
}

#[test]
fn heap_only_successors_keep_their_index_root_in_complete_and_projected_reads() {
    use crate::document_store::TupleScan;
    use crate::key_value::{
        codec::{decode_stored_document_slots, document_location},
        DOCUMENT_VALUE_V4_PREFIX,
    };
    use crate::TupleLocation;

    let location = TupleLocation::new(2, 17).unwrap();
    let metadata = DocumentMetadata::with_tuple_xmin(4)
        .with_tuple_location(location)
        .with_index_root_offset(3)
        .unwrap();
    let source =
        StoredDocument::with_metadata(Document::from([("x".into(), Value::Int(33))]), metadata);
    let mut bytes = encode_stored_document_value(&source).unwrap();
    assert!(bytes.starts_with(DOCUMENT_VALUE_V4_PREFIX));
    assert_eq!(parity(&bytes).unwrap().metadata(), metadata);
    let control = StorageReadControl::with_limit(1 << 20);
    assert_eq!(
        decode_stored_document_slots(&bytes, &["x"], &control)
            .unwrap()
            .get(0),
        Some(&Value::Int(33))
    );
    assert_eq!(
        document_location(&bytes, TupleScan::Heap).unwrap(),
        Some(location)
    );
    assert_eq!(
        document_location(&bytes, TupleScan::Index).unwrap(),
        TupleLocation::new(2, 3)
    );
    let start = DOCUMENT_VALUE_V4_PREFIX.len();
    for length in start..start + 8 {
        assert!(document_location(&bytes[..length], TupleScan::Index).is_err());
    }
    for root in [0u16, location.offset(), u16::MAX] {
        bytes[start..start + 2].copy_from_slice(&root.to_le_bytes());
        assert!(parity(&bytes).is_none());
        assert!(document_location(&bytes, TupleScan::Heap).is_err());
        assert!(decode_stored_document_slots(&bytes, &[], &control).is_err());
    }
}

fn parity(bytes: &[u8]) -> Option<RetainedStoredDocument> {
    let expected = decode_stored_document_value(bytes);
    let control = StorageReadControl::with_limit(8 * 1024 * 1024);
    let actual = decode_retained_stored_document_value(bytes, &control);
    match (expected, actual) {
        (Ok(expected), Ok(actual)) => {
            assert_eq!(actual.metadata(), expected.metadata());
            assert_eq!(
                serde_json::to_vec(actual.fields()).unwrap(),
                serde_json::to_vec(expected.fields()).unwrap(),
                "{bytes:?}"
            );
            assert!(control.memory().used() > 0);
            Some(actual)
        }
        (Err(_), Err(_)) => {
            assert_eq!(control.memory().used(), 0);
            None
        }
        (expected, actual) => {
            panic!("codec parity for {bytes:?}: ordinary={expected:?}, retained={actual:?}")
        }
    }
}

#[test]
fn current_records_preserve_user_fields_metadata_and_sequence_envelopes() {
    for body in [
        r#"{"fields":{}}"#,
        r#"{"fields":{"x":[1,2]},"tuple_xmin":null}"#,
        r#"{"fields":{"xmin":71,"\u0000uqa.system.xmin":7},"tuple_xmin":4294967295}"#,
        r#"{"tuple_xmin":0,"fields":{"$uqa_type":"void"}}"#,
        r#"{"tuple_command_id":0,"fields":{"tuple_command_id":17}}"#,
        r#"{"fields":{},"tuple_xmin":5,"tuple_command_id":4294967295}"#,
        r#"{"fields":{},"tuple_command_id":null,"tuple_command_id":0}"#,
        r#"{"fields":{},"tuple_command_id":-1}"#,
        r#"{"fields":{},"tuple_command_id":4294967296}"#,
        "[{},0,4294967295]",
        "[{},0,null,9]",
        r#"[{"$uqa_type":"row","values":[1,2]},9]"#,
        "[{},null]",
        r#"{"unknown":1e999999999,"fields":{"body":"x"}}"#,
        r#"{"unknown":{"$serde_json::private::Number":false},"fields":{}}"#,
        r#"{"fields":{"x":1},"fields":{"x":2}}"#,
        r#"{"fields":{},"tuple_xmin":null,"tuple_xmin":null}"#,
        r#"{"fields":{},"tuple_xmin":-0}"#,
        r#"{"fields":{},"tuple_xmin":1.0}"#,
        r#"{"fields":{},"tuple_xmin":1e0}"#,
        r#"{"fields":{},"tuple_xmin":-1}"#,
        r#"{"fields":{},"tuple_xmin":4294967296}"#,
        r#"{"fields":[],"tuple_xmin":1}"#,
        r#"{"tuple_xmin":1}"#,
        "[]",
        "[{}]",
        "[{},null,0]",
        "null",
    ] {
        parity(&encoded(DOCUMENT_VALUE_V2_PREFIX, body));
    }
    let fields = [
        ("bytes".into(), Value::Bytes(vec![1, 2, 3])),
        (
            "row".into(),
            Value::Row(vec![Value::Int(1), Value::Null].into()),
        ),
        (
            "typed_row".into(),
            Value::Row(
                uqa_core::RowValue::typed(
                    vec![Value::Int(1), Value::Null],
                    vec![
                        uqa_core::RecordFieldType {
                            collation_oid: None,
                            oid: 20,
                            type_modifier: -1,
                        },
                        uqa_core::RecordFieldType {
                            collation_oid: None,
                            oid: 23,
                            type_modifier: -1,
                        },
                    ],
                )
                .unwrap(),
            ),
        ),
        (
            "list".into(),
            Value::List(vec![Value::Int(1), Value::Int(2)]),
        ),
    ]
    .into();
    let source = StoredDocument::with_metadata(fields, DocumentMetadata::with_tuple_xmin(37));
    parity(&encode_stored_document_value(&source).unwrap()).unwrap();
}

#[test]
fn document_records_retain_nonfinite_float_bits_and_tuple_metadata() {
    for bits in [
        0x7ff0_0000_0000_0000,
        0xfff0_0000_0000_0000,
        0xfff8_0000_0000_0001,
    ] {
        let value = Value::Float(f64::from_bits(bits));
        let source = StoredDocument::with_metadata(
            [
                ("scalar".into(), value.clone()),
                ("nested".into(), Value::Row(vec![value].into())),
            ]
            .into(),
            DocumentMetadata::with_tuple_xmin(37),
        );
        let bytes = encode_stored_document_value(&source).unwrap();
        let ordinary = decode_stored_document_value(&bytes).unwrap();
        let retained = parity(&bytes).unwrap();
        for fields in [ordinary.fields(), retained.fields()] {
            let Value::Float(scalar) = fields["scalar"] else {
                panic!("lost float carrier")
            };
            assert_eq!(scalar.to_bits(), bits);
            let Value::Row(row) = &fields["nested"] else {
                panic!("lost row carrier")
            };
            let Value::Float(nested) = row[0] else {
                panic!("lost nested float carrier")
            };
            assert_eq!(nested.to_bits(), bits);
        }
        assert_eq!(retained.metadata().tuple_xmin(), Some(37));
    }
}

#[test]
fn previous_formats_preserve_array_rules_and_migrate_only_storage_metadata() {
    let body = r#"{"bytes":[1,2],"empty":[],"list":[1,300],"nested":[[3,4]],"xmin":51,"\u0000uqa.system.xmin":9,"\u0000uqa.user.xmin":true}"#;
    let legacy = parity(body.as_bytes()).unwrap();
    let modern = parity(&encoded(DOCUMENT_VALUE_V1_PREFIX, body)).unwrap();
    assert!(matches!(&legacy.fields()["bytes"], Value::Bytes(_)));
    assert!(matches!(&legacy.fields()["empty"], Value::Bytes(_)));
    assert!(matches!(&modern.fields()["bytes"], Value::List(_)));
    assert!(matches!(&modern.fields()["empty"], Value::List(_)));
    for value in [legacy, modern] {
        assert_eq!(value.metadata().tuple_xmin(), Some(9));
        assert_eq!(value.fields()["xmin"], Value::Int(51));
        assert!(!value.fields().contains_key("\0uqa.system.xmin"));
        assert!(!value.fields().contains_key("\0uqa.user.xmin"));
    }
    for body in [
        r#"{"$uqa_type":"bytes","hex":"0102"}"#,
        r#"{"\u0000uqa.system.xmin":-1}"#,
        r#"{"\u0000uqa.system.xmin":4294967296}"#,
        r#"{"\u0000uqa.system.xmin":"7"}"#,
        r#"{"\u0000uqa.system.xmin":3,"xmin":3}"#,
    ] {
        parity(body.as_bytes());
        parity(&encoded(DOCUMENT_VALUE_V1_PREFIX, body));
    }
}

#[test]
fn legacy_tags_convert_modern_children_before_falling_back_to_original_subtrees() {
    for value in [
        r#"{"$uqa_type":"row","values":[1,2]}"#,
        r#"{"$uqa_type":"row","values":[[1,2],[]]}"#,
        r#"{"$uqa_type":"record","fields":[["a",[1,2]],["b",[]]]}"#,
        r#"{"$uqa_type":"array","lower_bounds":[2],"values":[1,2]}"#,
        r#"{"$uqa_type":"array","lower_bounds":[0,1],"values":[[],[]]}"#,
        r#"{"$uqa_type":"row","values":[1,2],"extra":true}"#,
        r#"{"$uqa_type":"bytes","hex":"not hex","values":[1,2]}"#,
        r#"{"$uqa_type":"unknown","values":[[1,2],[]]}"#,
        r#"{"$uqa_type":"row","values":[18446744073709551616]}"#,
        r#"{"$uqa_type":"row","values":[-9223372036854775809]}"#,
        r#"{"$uqa_type":"row","values":[1e400]}"#,
        r#"{"$uqa_type":"unknown","values":[1e400]}"#,
        r#"{"$uqa_type":"row","values":[1e200000],"values":[1,2]}"#,
    ] {
        parity(format!(r#"{{"v":{value}}}"#).as_bytes());
    }
}

#[test]
fn legacy_normalization_preserves_private_envelopes_and_duplicate_validation_order() {
    for body in [
        r#"{"v":{"$serde_json::private::Number":"1"}}"#,
        r#"{"v":{"$serde_json::private::Number":"1e400"}}"#,
        r#"{"v":{"$serde_json::private::Number":" 1"}}"#,
        r#"{"v":{"$serde_json::private::Number":"1 "}}"#,
        r#"{"v":{"$serde_json::private::Number":"01"}}"#,
        r#"{"v":{"$serde_json::private::Number":1}}"#,
        r#"{"v":{"$serde_json::private::Number":"1","x":2}}"#,
        r#"{"v":{"x":2,"$serde_json::private::Number":"1"}}"#,
        r#"{"v":{"$serde_json::private::RawValue":"[1,2]"}}"#,
        r#"{"v":{"$serde_json::private::RawValue":"invalid"}}"#,
        r#"{"$serde_json::private::RawValue":"{\"x\":[1,2]}"}"#,
        r#"{"$serde_json::private::RawValue":"3"}"#,
        r#"{"$serde_json::private::Number":"1"}"#,
        r#"{"v":{"$uqa_type":"row","values":[{"$serde_json::private::RawValue":"[1,2]"}]}}"#,
        r#"{"v":1e400,"v":[1,2]}"#,
        r#"{"v":1e400,"\u0076":[1,2]}"#,
        r#"{"v":{"$serde_json::private::Number":"invalid"},"v":1}"#,
        r#"{"v":{"$serde_json::private::RawValue":"invalid"},"v":1}"#,
    ] {
        parity(body.as_bytes());
    }
}

#[test]
fn numeric_semantics_and_invalid_inputs_match_each_document_format() {
    for number in [
        "0",
        "-0",
        "1.0",
        "1e0",
        "-1e-99999",
        "9223372036854775807",
        "9223372036854775808",
        "18446744073709551615",
        "18446744073709551616",
        "-9223372036854775809",
        "340282366920938463463374607431768211456",
        "1e400",
        "1e131072",
    ] {
        let body = format!(r#"{{"v":{number}}}"#);
        parity(body.as_bytes());
        parity(&encoded(DOCUMENT_VALUE_V1_PREFIX, &body));
        parity(&encoded(
            DOCUMENT_VALUE_V2_PREFIX,
            &format!(r#"{{"fields":{body}}}"#),
        ));
    }
    for body in [
        "",
        " ",
        "[]",
        "[1,2]",
        "false",
        "{",
        r#"{"x":1,}"#,
        r#"{"x":"\uD800"}"#,
    ] {
        parity(body.as_bytes());
        parity(&encoded(DOCUMENT_VALUE_V1_PREFIX, body));
        parity(&encoded(DOCUMENT_VALUE_V2_PREFIX, body));
    }
    parity(&[0xff]);
}

#[test]
fn known_fields_keep_the_old_depth_limit_while_ignored_envelopes_are_iterative() {
    for depth in [125, 126, 127, 128] {
        let body = format!(r#"{{"v":{}0{}}}"#, "[".repeat(depth), "]".repeat(depth));
        parity(body.as_bytes());
        parity(&encoded(DOCUMENT_VALUE_V1_PREFIX, &body));
        parity(&encoded(
            DOCUMENT_VALUE_V2_PREFIX,
            &format!(r#"{{"fields":{body}}}"#),
        ));
    }
    let ignored = format!(
        r#"{{"unknown":{}0{},"fields":{{}}}}"#,
        "[".repeat(1024),
        "]".repeat(1024)
    );
    parity(&encoded(DOCUMENT_VALUE_V2_PREFIX, &ignored)).unwrap();
    parity(&encoded(
        DOCUMENT_VALUE_V2_PREFIX,
        r#"{"unknown":"\uD800","fields":{}}"#,
    ))
    .unwrap();
}

#[test]
fn current_unknown_strings_preserve_the_byte_input_compatibility_boundary() {
    for body in [
        &b"{\"unknown\":\"\xff\",\"fields\":{}}"[..],
        &b"{\"unknown\":{\"\xff\":[\"\xc3\"]},\"fields\":{}}"[..],
        &b"{\"\xff\":null,\"fields\":{}}"[..],
        &b"{\"fields\":{\"value\":\"\xff\"}}"[..],
        &b"{\"fields\":{},\"tuple_xmin\":\"\xff\"}"[..],
        &b"{\"unknown\":\"\\\xff\",\"fields\":{}}"[..],
        &b"{\"unknown\":\"\x1f\",\"fields\":{}}"[..],
        &b"{\"unknown\":\xff,\"fields\":{}}"[..],
    ] {
        parity(&[DOCUMENT_VALUE_V2_PREFIX, body].concat());
    }
}

#[test]
fn quota_and_cancellation_failures_release_scratch_and_preserve_existing_readers() {
    let control = StorageReadControl::with_limit(4096);
    let prior = decode_retained_stored_document_value(br#"{"body":"prior"}"#, &control).unwrap();
    let sibling = prior.clone();
    let retained = control.memory().used();
    let large = format!(r#"{{"body":"{}"}}"#, "x".repeat(8192));
    for prefix in [&[][..], DOCUMENT_VALUE_V1_PREFIX, DOCUMENT_VALUE_V2_PREFIX] {
        let body = if prefix == DOCUMENT_VALUE_V2_PREFIX {
            format!(r#"{{"fields":{large}}}"#)
        } else {
            large.clone()
        };
        assert!(matches!(
            decode_retained_stored_document_value(&encoded(prefix, &body), &control),
            Err(StorageBackendError::Memory(MemoryError::Limit { .. }))
        ));
        assert_eq!(control.memory().used(), retained);
    }
    assert!(decode_retained_stored_document_value(br#"{"bad":{"x":[1,2],}}"#, &control).is_err());
    assert_eq!(control.memory().used(), retained);
    control.cancellation().cancel();
    assert!(matches!(
        decode_retained_stored_document_value(b"{}", &control),
        Err(StorageBackendError::Cancelled(_))
    ));
    assert_eq!(control.memory().used(), retained);
    drop(prior);
    assert_eq!(control.memory().used(), retained);
    assert_eq!(sibling.fields()["body"], Value::Str("prior".into()));
    drop(sibling);
    assert_eq!(control.memory().used(), 0);
}

#[test]
fn legacy_migration_releases_removed_payload_and_unique_outputs_move_storage_fields() {
    let control = StorageReadControl::with_limit(1 << 20);
    let input = format!(
        r#"{{"body":"kept","\u0000uqa.user.xmin":"{}","\u0000uqa.system.xmin":7}}"#,
        "x".repeat(8192)
    );
    let retained = decode_retained_stored_document_value(input.as_bytes(), &control).unwrap();
    assert!(control.memory().used() < 8192);
    assert_eq!(retained.metadata().tuple_xmin(), Some(7));
    let Value::Str(text) = &retained.fields()["body"] else {
        panic!()
    };
    let address = text.as_ptr();
    let output = retained.into_stored();
    let Value::Str(text) = &output.fields()["body"] else {
        panic!()
    };
    assert_eq!(text.as_ptr(), address);
    assert_eq!(output.metadata().tuple_xmin(), Some(7));
    assert_eq!(control.memory().used(), 0);
}
