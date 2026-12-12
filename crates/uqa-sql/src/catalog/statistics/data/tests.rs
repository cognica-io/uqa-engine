//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::{
    catalog::{builtin_routines::bootstrap_routine_by_oid, type_metadata::*},
    expr::{cast_value_from, datums},
    result::{format_postgres_binary_with_catalog_and_control, format_postgres_text},
    ColumnType,
};
use uqa_core::{memory::MemoryBudget, CancellationToken};

fn rows(id: &str) -> Vec<Vec<String>> {
    let data: serde_json::Value = serde_json::from_str(include_str!("data.json")).unwrap();
    let case = data["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == id)
        .unwrap();
    serde_json::from_value(case["results"][0]["rows"].clone()).unwrap()
}

#[test]
fn type_and_io_identities_match_postgresql() {
    let types = rows("types");
    assert_eq!(types.len(), StatisticsKind::ALL.len());
    for fields in types {
        let name = &fields[1];
        let kind = StatisticsKind::from_type_name(name).unwrap();
        let ty = ColumnType::Statistics(kind);
        assert_eq!(
            ColumnType::from_sql_name(&format!("pg_catalog.{name}")).unwrap(),
            ty
        );
        assert_eq!(ColumnType::from_sql_name(name).unwrap(), ty);
        assert_eq!(builtin_type_name(&ty), Some(name.as_str()));
        assert_eq!(catalog_type_name(kind.type_oid()), name);
        assert_eq!(pg_type_oid(&ty).to_string(), fields[0]);
        assert_eq!(builtin_scalar_type(fields[0].parse().unwrap()), Some(&ty));
        assert_eq!(pg_type_len(&ty).to_string(), fields[3]);
        assert_eq!(pg_type_by_value(&ty), fields[4] == "t");
        assert_eq!(pg_type_align(&ty), fields[5]);
        assert_eq!(pg_type_storage(&ty), fields[6]);
        assert_eq!(pg_type_collation_oid(&ty).to_string(), fields[7]);
        assert_eq!(
            crate::schema::composites::type_is_collatable(&ty),
            fields[7] != "0"
        );
        let io = pg_type_routine_oids(&ty);
        assert_eq!(
            [io.input, io.output, io.receive, io.send].map(|oid| oid.to_string()),
            fields[8..]
        );
        assert_eq!(pg_type_array_oid(&ty), 0);
        assert!(ColumnType::from_sql_name(&format!("{name}[]")).is_err());
    }
    for fields in rows("io").into_iter().filter(|row| row[8] == "f") {
        let entry = bootstrap_routine_by_oid(fields[0].parse().unwrap()).unwrap();
        assert_eq!(entry.name, fields[1]);
        assert_eq!(entry.argument_types, &[fields[2].parse::<i64>().unwrap()]);
        assert_eq!(entry.return_type.to_string(), fields[3]);
        assert_eq!(entry.volatility, fields[4]);
        assert_eq!(entry.parallel, fields[5]);
        assert_eq!(entry.leakproof, fields[6] == "t");
        assert_eq!(entry.strict, fields[7] == "t");
        assert_eq!(entry.source, fields[9]);
    }
}

fn sample() -> [Value; 3] {
    let control = ProductionControl::uncontrolled();
    let count = ndistinct([(&[1, 2][..], 3.)].into_iter(), control).unwrap();
    let degree = dependencies(
        [(&[1][..], 2, 0.25), (&[2][..], 1, 1.)].into_iter(),
        control,
    )
    .unwrap();
    let mcv = Value::Bytes(mcv(Value::Int(1), ColumnType::Integer, ColumnType::Integer));
    [
        Value::Bytes(count.into_uncontrolled().unwrap()),
        Value::Bytes(degree.into_uncontrolled().unwrap()),
        mcv,
    ]
}

#[test]
fn typed_text_raw_payload_and_binary_output_match_postgresql() {
    let values = rows("values").pop().unwrap();
    let ctl = ProductionControl::uncontrolled();
    for (index, (value, kind)) in sample().into_iter().zip(StatisticsKind::ALL).enumerate() {
        let ty = ColumnType::Statistics(kind);
        let name = Some(kind.type_name());
        let text = Value::Str(values[index].clone());
        assert_eq!(
            format_postgres_text(&value, &ty, None).unwrap(),
            values[index]
        );
        assert_eq!(cast_value_from(&value, "text", name).unwrap(), text);
        assert_eq!(
            cast_value_from(&value, kind.type_name(), name).unwrap(),
            value
        );
        assert_eq!(cast_value_from(&value, "bytea", name).unwrap(), value);
        let binary =
            format_postgres_binary_with_catalog_and_control(&value, &ty, None, &ctl).unwrap();
        let physical = cast_value_from(
            &Value::Str(format!("\\x{}", values[index + 3])),
            "bytea",
            Some("text"),
        )
        .unwrap();
        assert_eq!(Value::Bytes(binary.into_uncontrolled().unwrap()), physical);
        let Value::Bytes(bytes) = &value else {
            panic!()
        };
        let mut raw = (((bytes.len() + 4) as u32) << 2).to_le_bytes().to_vec();
        raw.extend_from_slice(bytes);
        let datum = uqa_core::DatumValue::new(kind.type_oid() as u32, 0, raw);
        assert_eq!(datums::read(&datum).unwrap(), value);
        assert_eq!(datums::type_name(&datum), kind.type_name());
        assert_eq!(
            format_postgres_text(&Value::Datum(datum), &ty, None).unwrap(),
            values[index]
        );
        let invalid = cast_value_from(&text, kind.type_name(), Some("text")).unwrap_err();
        assert_eq!(invalid.sqlstate(), Some("0A000"));
        assert_eq!(
            invalid.to_string(),
            format!("cannot accept a value of type {}", kind.type_name())
        );
        let error = cast_value_from(&value, kind.type_name(), Some("bytea")).unwrap_err();
        assert_eq!(error.sqlstate(), Some("42846"));
    }
}

#[test]
fn structured_statistics_reject_truncation_trailing_bytes_wrong_tags_and_resource_exhaustion() {
    let ctl = ProductionControl::uncontrolled();
    let budget = MemoryBudget::new(0);
    let token = CancellationToken::new();
    let denied = ProductionControl::new(&budget, &token, &token);
    for (value, kind) in sample().into_iter().zip(StatisticsKind::ALL).take(2) {
        assert_eq!(
            output(kind, &value, &denied).unwrap_err().sqlstate(),
            Some("53200")
        );
        let Value::Bytes(mut bytes) = value else {
            panic!()
        };
        for length in 0..bytes.len() {
            assert_eq!(
                output(kind, &Value::Bytes(bytes[..length].to_vec()), &ctl)
                    .unwrap_err()
                    .sqlstate(),
                Some("XX001")
            );
        }
        bytes.push(0);
        assert!(output(kind, &Value::Bytes(bytes.clone()), &ctl).is_err());
        bytes.pop();
        bytes[0] ^= 1;
        assert!(output(kind, &Value::Bytes(bytes), &ctl).is_err());
    }
    assert_eq!(
        ndistinct([(&[1, 2][..], 3.)].into_iter(), denied)
            .unwrap_err()
            .sqlstate(),
        Some("53200")
    );
    token.cancel();
    assert_eq!(
        dependencies([(&[1][..], 2, 1.)].into_iter(), denied)
            .unwrap_err()
            .sqlstate(),
        Some("57014")
    );
}

#[test]
fn restored_statistics_check_every_field_and_referenced_attribute() {
    let keys = crate::catalog::statistics::StatisticsKeys {
        columns: vec![1, 2],
        expressions: vec![],
        kinds: StatisticsKind::ALL.to_vec(),
    };
    for (value, kind) in sample().into_iter().zip(StatisticsKind::ALL) {
        let Value::Bytes(mut bytes) = value else {
            panic!()
        };
        validate(kind, &bytes, &keys).unwrap();
        for length in 0..bytes.len() {
            assert!(
                validate(kind, &bytes[..length], &keys).is_err(),
                "{kind:?} length {length}"
            );
        }
        bytes.push(0);
        assert!(validate(kind, &bytes, &keys).is_err());
        bytes.pop();
        let last = bytes.len() - size_of::<i16>();
        bytes[last..].copy_from_slice(&i16::MAX.to_le_bytes());
        assert!(validate(kind, &bytes, &keys).is_err());
    }
}

fn groups() -> [common::CommonGroup; 3] {
    let make = |row, left, right, frequency, base_frequency| {
        let mut ranks = [0; MAX_DIMENSIONS];
        ranks[0] = left;
        ranks[1] = right;
        common::CommonGroup {
            row,
            ranks,
            frequency,
            base_frequency,
        }
    };
    [
        make(0, 0, 0, 0.5, 0.375),
        make(2, 0, 2, 0.25, 0.1875),
        make(3, 1, 1, 0.25, 0.0625),
    ]
}

fn mcv(left: Value, left_type: ColumnType, right_type: ColumnType) -> Vec<u8> {
    let a = [left.clone(), left.clone(), left, Value::Null];
    let b = [Value::Int(2), Value::Int(2), Value::Int(4), Value::Int(3)];
    common::encode(
        [(&left_type, &a[..]), (&right_type, &b[..])].into_iter(),
        &groups(),
        None,
        ProductionControl::uncontrolled(),
    )
    .unwrap()
    .into_uncontrolled()
    .unwrap()
}

#[test]
fn common_values_dictionary_and_nulls_match_postgresql() {
    let control = ProductionControl::uncontrolled();
    for (id, first, left, right) in [
        (
            "values",
            Value::Int(1),
            ColumnType::Integer,
            ColumnType::Integer,
        ),
        (
            "text_values",
            Value::Str("가".into()),
            ColumnType::Text,
            ColumnType::SmallInteger,
        ),
    ] {
        let bytes = mcv(first.clone(), left, right);
        let output = cast_value_from(
            &Value::Bytes(bytes.clone()),
            "text",
            Some(StatisticsKind::MCV.type_name()),
        )
        .unwrap();
        assert_eq!(output, Value::Str(rows(id)[0][2].clone()));
        let list = common::CommonList::read(&bytes, None, control).unwrap();
        assert_eq!(list.len(), groups().len());
        for (i, group) in groups().iter().enumerate() {
            let item = list.item(i, None, control).unwrap();
            assert_eq!(item.frequency, group.frequency);
            assert_eq!(item.base_frequency, group.base_frequency);
            assert_eq!(
                item.values[0],
                if group.row == 3 {
                    Value::Null
                } else {
                    first.clone()
                }
            );
            assert_eq!(item.values[1], Value::Int([2, 4, 3][i]));
        }
        for n in 0..bytes.len() {
            assert!(common::CommonList::read(&bytes[..n], None, control).is_err());
        }
        assert!(list.item(list.len(), None, control).is_err());
        let mut invalid = bytes;
        *invalid.last_mut().unwrap() = u8::MAX;
        let corrupt = common::CommonList::read(&invalid, None, control).unwrap();
        assert!(corrupt.item(corrupt.len() - 1, None, control).is_err());
    }
}
