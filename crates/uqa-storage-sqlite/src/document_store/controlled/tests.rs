//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::document_store::{blob as ordinary, typed_value::StoredValue};
use std::collections::BTreeMap;
use uqa_core::{
    ArrayValue, DecimalValue, EnumLabelKey, EnumValue, LegacyVectorKind, LegacyVectorValue,
    TemporalValue,
};

mod identities;
mod native;
mod rows;

#[test]
fn typed_temporal_readers_preserve_old_epochs_and_new_second_precision_payloads() {
    for source in [
        r#"{"kind":"temporal","value":{"$uqa_type":"timestamp","micros":0}}"#,
        r#"{"kind":"temporal","value":{"$uqa_type":"timestamp_tz","micros":-9223372036854775807}}"#,
        r#"{"kind":"temporal","value":{"$uqa_type":"time_tz","micros":86400000000,"offset_minutes":-959}}"#,
        r#"{"kind":"temporal","value":{"$uqa_type":"postgres_timestamp","postgres_micros":9223371331199999999}}"#,
        r#"{"kind":"temporal","value":{"$uqa_type":"postgres_timestamp_tz","postgres_micros":-211813488000000000}}"#,
        r#"{"kind":"temporal","value":{"$uqa_type":"time_tz_seconds","micros":86400000000,"offset_seconds":-57599}}"#,
    ] {
        parity(source.as_bytes());
        let value = serde_json::from_str::<StoredValue>(source)
            .unwrap()
            .into_value();
        let current = encoded(value);
        parity(&current);
        let control = StorageReadControl::with_limit(0);
        assert!(typed::decode(source.as_bytes(), &control, 127, false).is_err());
        assert_eq!(control.memory().used(), 0);
    }
}

fn encoded(value: Value) -> Vec<u8> {
    serde_json::to_vec(&StoredValue::from_value(value)).unwrap()
}

fn parity(input: &[u8]) {
    let expected = serde_json::from_slice::<StoredValue>(input).map(StoredValue::into_value);
    let control = StorageReadControl::with_limit(8 << 20);
    let actual = typed::decode(input, &control, 127, false);
    match (expected, actual) {
        (Ok(expected), Ok(actual)) => {
            assert_eq!(
                encoded(expected),
                encoded((*actual).clone()),
                "input={input:?}"
            );
            drop(actual);
        }
        (Err(_), Err(JsonReadError::InvalidJson | JsonReadError::Malformed { .. })) => {}
        (expected, actual) => {
            panic!("typed parity failed for {input:?}: {expected:?} / {actual:?}")
        }
    }
    assert_eq!(control.memory().used(), 0);
}

fn expanded_record() -> Value {
    Value::Datum(
        uqa_core::DatumValue::new(16_384, u32::MAX, vec![0]).with_record_fields(vec![
            uqa_core::RecordDatumField {
                name: "retained".into(),
                type_oid: 23,
                type_modifier: -1,
                collation_oid: None,
                length: 4,
                alignment: b'i',
                dropped: false,
            },
        ]),
    )
}

fn persisted_value_samples() -> Vec<Value> {
    vec![
        Value::Null,
        Value::Void,
        Value::Bool(true),
        Value::Int(i64::MIN),
        Value::TupleIdentifier(uqa_core::TupleIdentifier {
            block: u32::MAX,
            offset: u16::MAX,
        }),
        Value::Float(f64::from_bits(0x7ff8_0000_0000_0042)),
        Value::Float(-0.0),
        Value::Str("한글\u{0000}あ".into()),
        Value::FixedChar("space  ".into()),
        Value::Bytes(vec![0, 255]),
        Value::BitString(uqa_core::BitStringValue::try_from_packed(vec![0x80], 1).unwrap()),
        Value::BitString(uqa_core::BitStringValue::try_from_packed(vec![0x80], 8).unwrap()),
        Value::Decimal(DecimalValue::parse("1.234e1000").unwrap()),
        Value::Json("{\"a\":1}".into()),
        Value::JsonB("{\"b\":2}".into()),
        Value::Temporal(TemporalValue::Date { days: i32::MIN }),
        Value::Temporal(TemporalValue::Time { micros: i64::MAX }),
        Value::Temporal(TemporalValue::TimeTz {
            micros: -1,
            offset_seconds: -3300,
        }),
        Value::Temporal(TemporalValue::Timestamp {
            postgres_micros: i64::MIN,
        }),
        Value::Temporal(TemporalValue::TimestampTz {
            postgres_micros: i64::MAX,
        }),
        Value::Temporal(TemporalValue::Interval {
            months: -3,
            days: 5,
            micros: 7,
        }),
        Value::Array(
            ArrayValue::with_lower_bounds(vec![Value::Int(1), Value::Int(2)], vec![-2]).unwrap(),
        ),
        Value::Array(ArrayValue::with_lower_bounds(Vec::new(), Vec::new()).unwrap()),
        Value::Array(
            ArrayValue::with_lower_bounds(vec![Value::Int(1)], vec![-3])
                .unwrap()
                .with_element_type_oid(Some(23)),
        ),
        Value::LegacyVector(
            LegacyVectorValue::try_new(LegacyVectorKind::SmallInteger, Vec::new()).unwrap(),
        ),
        Value::LegacyVector(
            LegacyVectorValue::try_new(
                LegacyVectorKind::Oid,
                vec![Value::Int(0), Value::Int(4_294_967_295)],
            )
            .unwrap(),
        ),
        Value::Array(
            ArrayValue::try_new(vec![
                Value::Float(f64::NAN),
                Value::Float(f64::INFINITY),
                Value::Float(f64::NEG_INFINITY),
            ])
            .unwrap(),
        ),
        Value::Datum(uqa_core::DatumValue::new(
            1700,
            0,
            vec![2, 0, 0, 0, 3, b'x'],
        )),
        expanded_record(),
        Value::Enum(EnumValue::new(
            16_390,
            EnumLabelKey::from_bytes(vec![0, 255, 7]).unwrap(),
        )),
        Value::Enum(
            EnumValue::new(16_390, EnumLabelKey::from_bytes(vec![0, 255, 7]).unwrap())
                .with_label_oid(Some(16_400)),
        ),
        Value::Array(
            ArrayValue::try_new(vec![
                Value::Enum(EnumValue::new(
                    u32::MAX,
                    EnumLabelKey::from_bytes(vec![64]).unwrap(),
                )),
                Value::Null,
            ])
            .unwrap(),
        ),
    ]
}

#[test]
fn typed_blob_round_trips_every_persisted_variant() {
    let scalars = persisted_value_samples();
    for value in &scalars {
        parity(&encoded(value.clone()));
    }
    for value in [
        Value::List(scalars.clone()),
        Value::Row(scalars.into()),
        Value::Record(
            vec![
                ("duplicate".into(), Value::Int(1)),
                ("duplicate".into(), Value::Int(2)),
            ]
            .into(),
        ),
        Value::Map(BTreeMap::from([(
            "nested".into(),
            Value::List(vec![Value::Bytes(vec![1])]),
        )])),
    ] {
        parity(&encoded(value));
    }
}

#[test]
fn typed_compact_carriers_retain_indirect_metadata_and_release_failed_reads() {
    for value in [
        expanded_record(),
        Value::BitString(uqa_core::BitStringValue::try_from_packed(Vec::new(), 0).unwrap()),
        Value::BitString(uqa_core::BitStringValue::try_from_packed(vec![0x80], 1).unwrap()),
        Value::Enum(EnumValue::new(
            16_390,
            EnumLabelKey::from_bytes(vec![64]).unwrap(),
        )),
        Value::Enum(
            EnumValue::new(16_390, EnumLabelKey::from_bytes(vec![64]).unwrap())
                .with_label_oid(Some(u32::MAX)),
        ),
    ] {
        let input = encoded(value.clone());
        let control = StorageReadControl::with_limit(4096);
        let decoded = typed::decode(&input, &control, 127, false).unwrap();
        assert!(decoded.has_same_representation(&value));
        let retained = decoded
            .retained_payload_bytes(control.memory(), control.cancellation())
            .unwrap();
        assert_eq!(control.memory().used(), retained);
        drop(decoded);
        assert_eq!(control.memory().used(), 0);

        let limited = StorageReadControl::with_limit(retained - 1);
        assert!(typed::decode(&input, &limited, 127, false).is_err());
        assert_eq!(limited.memory().used(), 0);
    }
}

#[test]
fn typed_envelopes_preserve_serde_sequence_duplicate_and_ignored_field_rules() {
    for input in [
        r#"{"kind":"null"}"#,
        r#"{"kind":"null","value":null}"#,
        r#"["void",null]"#,
        r#"["null"]"#,
        r#"["int",7]"#,
        r#"{"kind":"bit_string","value":{"bytes":[128],"bit_len":1}}"#,
        r#"{"kind":"bit_string","value":[[128],1]}"#,
        r#"{"value":{"bit_len":1,"bytes":[128]},"kind":"bit_string"}"#,
        r#"{"kind":"bit_string","value":{"bytes":[128],"bit_len":8}}"#,
        r#"{"kind":"bit_string","value":{"bytes":[129],"bit_len":1}}"#,
        r#"{"kind":"bit_string","value":{"bytes":[128],"bit_len":9}}"#,
        r#"{"kind":"bit_string","value":{"bytes":[128],"bit_len":-1}}"#,
        r#"{"kind":"bit_string","value":{"bytes":[128],"bit_len":1,"bit_len":8}}"#,
        r#"{"kind":"bit_string","value":{"bytes":[128],"bit_len":1,"unknown":7}}"#,
        r#"{"value":7,"kind":"int"}"#,
        r#"{"kind":"int","value":7,"unknown":"\uD800"}"#,
        r#"{"value":7,"unknown":"\uD800","kind":"int"}"#,
        r#"{"kind":"int","value":1,"value":2}"#,
        r#"{"kind":"int","kind":"int","value":1}"#,
        r#"{"kind":"map","value":{"a":{"kind":"str","value":"old"},"a":{"kind":"str","value":"new"}}}"#,
        r#"{"kind":"decimal","value":{"$uqa_type":"decimal","value":"1e100"}}"#,
        r#"{"kind":"decimal","value":["decimal","1e-10"]}"#,
        r#"{"kind":"decimal","value":{"$uqa_type":"decimal","value":"0","extra":"\uD800"}}"#,
        r#"{"kind":"array","value":[[1,2],[-1]]}"#,
        r#"{"kind":"array","value":[[1,2],[-1],23]}"#,
        r#"{"kind":"array","value":[[1,2],[-1],null]}"#,
        r#"{"kind":"array","value":{"elements":[1],"lower_bounds":[1],"element_type_oid":23}}"#,
        r#"{"kind":"array","value":{"elements":[1],"lower_bounds":[1],"element_type_oid":-1}}"#,
        r#"{"kind":"array","value":{"elements":[1],"lower_bounds":[1],"element_type_oid":4294967296}}"#,
        r#"{"kind":"array","value":{"elements":[1],"lower_bounds":[1],"element_type_oid":23,"element_type_oid":25}}"#,
        r#"{"kind":"array","value":{"elements":[1],"lower_bounds":[1],"unknown":"\uD800"}}"#,
        r#"{"kind":"temporal","value":["date",1]}"#,
        r#"{"kind":"temporal","value":{"$uqa_type":"date","days":1,"micros":2}}"#,
        r#"{"kind":"temporal","value":{"$uqa_type":"date","days":1,"unknown":2}}"#,
        r#"{"kind":"bytes","value":[256]}"#,
        r#"{"kind":"int","value":1.0}"#,
        r#"{"kind":"float_bits","value":18446744073709551615}"#,
        r#"{"kind":"enum","value":{"type_oid":7,"key":"40"}}"#,
        r#"{"kind":"enum","value":[7,"40"]}"#,
        r#"{"kind":"enum","value":[7,"40",4294967295]}"#,
        r#"{"kind":"enum","value":[7,"40",null]}"#,
        r#"{"kind":"enum","value":[7,"40",1,2]}"#,
        r#"{"kind":"enum","value":{"type_oid":7,"key":"40","label_oid":0}}"#,
        r#"{"kind":"enum","value":{"type_oid":7,"key":"40","label_oid":null}}"#,
        r#"{"kind":"enum","value":{"type_oid":7,"key":"40","label_oid":4294967296}}"#,
        r#"{"kind":"enum","value":{"type_oid":7,"key":"40","label_oid":-1}}"#,
        r#"{"kind":"enum","value":{"type_oid":7,"key":"40","label_oid":"9"}}"#,
        r#"{"kind":"enum","value":{"type_oid":7,"key":"40","label_oid":null,"label_oid":9}}"#,
        r#"{"kind":"enum","value":{"key":"40","type_oid":7}}"#,
        r#"{"kind":"enum","value":{"type_oid":7,"key":"40","extra":1}}"#,
        r#"{"kind":"enum","value":{"type_oid":7}}"#,
        r#"{"kind":"enum","value":{"type_oid":4294967296,"key":"40"}}"#,
        r#"{"kind":"enum","value":{"type_oid":-1,"key":"40"}}"#,
        r#"{"kind":"enum","value":{"type_oid":7,"key":"4000"}}"#,
        r#"{"kind":"enum","value":{"type_oid":7,"key":""}}"#,
        r#"{"kind":"enum","value":{"type_oid":7,"key":"zz"}}"#,
        r#"{"kind":"enum","value":{"type_oid":7,"key":"40","key":"41"}}"#,
    ] {
        parity(input.as_bytes());
    }
}

#[test]
fn typed_legacy_vectors_validate_kind_elements_and_empty_shape() {
    for content in [
        r#"{"$uqa_type":"int2vector","values":[1,2],"lower_bounds":[1]}"#,
        r#"{"$uqa_type":"oidvector","values":[],"lower_bounds":[]}"#,
        r#"{"$uqa_type":"int2vector","values":[1],"lower_bounds":[]}"#,
        r#"{"$uqa_type":"oidvector","values":[],"lower_bounds":[1,2]}"#,
        r#"{"$uqa_type":"int2vector","values":[]}"#,
        r#"{"$uqa_type":"int2vector","values":[-32768,32767]}"#,
        r#"{"$uqa_type":"oidvector","values":[0,4294967295]}"#,
        r#"{"$uqa_type":"int2vector","values":[32768]}"#,
        r#"{"$uqa_type":"oidvector","values":[-1]}"#,
        r#"{"$uqa_type":"oidvector","values":[4294967296]}"#,
        r#"{"$uqa_type":"int2vector","values":[null]}"#,
        r#"{"$uqa_type":"int2vector","values":[[1]]}"#,
        r#"{"$uqa_type":"oidvector","values":[1.0]}"#,
        r#"{"$uqa_type":"integer","values":[1]}"#,
        r#"{"$uqa_type":"int2vector"}"#,
    ] {
        for encoded in [
            format!(r#"{{"kind":"legacy_vector","value":{content}}}"#),
            format!(r#"{{"value":{content},"kind":"legacy_vector"}}"#),
            format!(r#"["legacy_vector",{content}]"#),
        ] {
            parity(encoded.as_bytes());
        }
    }
}

#[test]
fn typed_integer_fields_keep_their_declared_width_instead_of_canonical_value_casts() {
    for integer in [
        "-2147483649",
        "2147483648",
        "9223372036854775808",
        "18446744073709551615",
        "1.0",
        r#"{"$serde_json::private::Number":"1"}"#,
    ] {
        for template in [
            r#"{"kind":"array","value":{"elements":[1],"lower_bounds":[NUMBER]}}"#,
            r#"{"kind":"temporal","value":{"$uqa_type":"date","days":NUMBER}}"#,
            r#"{"kind":"temporal","value":{"$uqa_type":"time","micros":NUMBER}}"#,
            r#"{"value":{"$uqa_type":"time","micros":NUMBER},"kind":"temporal"}"#,
        ] {
            parity(template.replace("NUMBER", integer).as_bytes());
        }
    }
}

#[test]
fn typed_integer_tokens_and_recursion_limits_match_the_stored_deserializer() {
    for number in [
        "-0",
        "0",
        "-1",
        "1.0",
        "1e0",
        "1e400",
        "18446744073709551615",
    ] {
        for kind in ["int", "float_bits"] {
            parity(format!(r#"{{"kind":"{kind}","value":{number}}}"#).as_bytes());
            parity(format!(r#"{{"value":{number},"kind":"{kind}"}}"#).as_bytes());
        }
        parity(format!(r#"{{"kind":"bytes","value":[{number}]}}"#).as_bytes());
        parity(
            format!(r#"{{"kind":"temporal","value":{{"$uqa_type":"time","micros":{number}}}}}"#)
                .as_bytes(),
        );
    }
    for depth in [0, 1, 62, 63, 64, 126, 127, 128] {
        for leaf in [
            r#"{"kind":"null"}"#,
            r#"{"kind":"native","value":{"$uqa_type":"tuple_identifier","block":0,"offset":0}}"#,
            r#"{"kind":"datum","value":{"$uqa_type":"datum","type_oid":23,"offset":0,"hex":"01"}}"#,
        ] {
            let mut encoded = leaf.to_owned();
            for _ in 0..depth {
                encoded = format!(r#"{{"kind":"list","value":[{encoded}]}}"#);
            }
            parity(encoded.as_bytes());
        }
    }
}

#[test]
fn numeric_blob_decoders_preserve_bits_and_reject_corrupt_lengths() {
    let control = StorageReadControl::with_limit(1 << 20);
    let floats = [
        0.0,
        -0.0,
        f64::INFINITY,
        f64::from_bits(0x7ff8_0000_0000_0007),
    ];
    let bytes = floats
        .iter()
        .flat_map(|n| n.to_le_bytes())
        .collect::<Vec<_>>();
    for encoding in [
        crate::document_store::VALUE_BLOB_F64_LIST,
        crate::document_store::VALUE_BLOB_F64_TENSOR,
    ] {
        let marker_value = ordinary::value_blob_marker("field".into(), encoding);
        let marker = marker(&marker_value).unwrap();
        let mut payload = bytes.clone();
        let expected = if encoding == crate::document_store::VALUE_BLOB_F64_TENSOR {
            payload = [
                2_u32.to_le_bytes().as_slice(),
                2_u32.to_le_bytes().as_slice(),
                &bytes,
            ]
            .concat();
            ordinary::decode_f64_tensor_blob(&payload).unwrap().unwrap()
        } else {
            ordinary::decode_f64_list_blob(&payload).unwrap().unwrap()
        };
        let value = decode_blob(&payload, marker, &control).unwrap();
        assert_eq!(encoded(expected), encoded((*value).clone()));
        drop(value);
        payload.pop();
        assert!(matches!(
            decode_blob(&payload, marker, &control),
            Err(JsonReadError::InvalidJson)
        ));
        assert_eq!(control.memory().used(), 0);
    }
}

#[test]
fn typed_and_binary_quota_failures_preserve_previous_readers_and_release_workspace() {
    let control = StorageReadControl::with_limit(1 << 20);
    let first = typed::decode(
        &encoded(Value::Str("retained".repeat(64))),
        &control,
        127,
        false,
    )
    .unwrap();
    let baseline = control.memory().used();
    let full = control
        .memory()
        .reserve(control.memory().limit() - baseline)
        .unwrap();
    assert!(matches!(
        typed::decode(&encoded(Value::Bytes(vec![1; 1024])), &control, 127, false),
        Err(JsonReadError::Memory(_))
    ));
    let marker_value = ordinary::blob_marker("field".into());
    assert!(matches!(
        decode_blob(&[1; 1024], marker(&marker_value).unwrap(), &control),
        Err(JsonReadError::Memory(_))
    ));
    drop(full);
    assert_eq!(control.memory().used(), baseline);
    control.cancellation().cancel();
    assert!(matches!(
        decode_blob(&[], marker(&marker_value).unwrap(), &control),
        Err(JsonReadError::Cancelled(_))
    ));
    assert_eq!(*first, Value::Str("retained".repeat(64)));
    drop(first);
    assert_eq!(control.memory().used(), 0);
}

#[test]
fn legacy_record_decoding_admits_shared_descriptor_conversion_and_releases_scratch() {
    let input = encoded(Value::Record(
        vec![
            ("name".repeat(256), Value::Str("value".repeat(256))),
            ("name".repeat(256), Value::Null),
        ]
        .into(),
    ));
    let control = StorageReadControl::with_limit(1 << 20);
    let decoded = typed::decode(&input, &control, 127, false).unwrap();
    let exact = decoded
        .retained_payload_bytes(control.memory(), control.cancellation())
        .unwrap();
    assert_eq!(decoded.reserved_bytes(), exact);
    assert_eq!(control.memory().used(), exact);
    assert!(control.memory().peak() > exact);
    let small = StorageReadControl::with_limit(exact - 1);
    assert!(matches!(
        typed::decode(&input, &small, 127, false),
        Err(JsonReadError::Memory(_))
    ));
    assert_eq!(small.memory().used(), 0);
    drop(decoded);
    assert_eq!(control.memory().used(), 0);
    control.cancellation().cancel();
    assert!(matches!(
        typed::decode(&input, &control, 127, false),
        Err(JsonReadError::Cancelled(_))
    ));
}
