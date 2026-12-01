//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::RowSchemaExecution;
use std::collections::BTreeMap;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};

use uqa_core::{ArrayValue, DecimalValue, TemporalValue, Value};
use uqa_sql::expr::RowLookup as _;

use super::*;
use crate::ColumnIdentity;

mod collations;
mod datums;
mod enums;
mod legacy_vectors;
mod presence;
mod schemas;

pub(crate) fn temporary_reads(operation: impl FnOnce()) -> u64 {
    use std::sync::atomic::AtomicBool;
    use uqa_core::io_usage::{IOContext, IOObservation, IOOptions};
    use uqa_core::memory::MemoryBudget;
    let observation = IOObservation::new(
        &MemoryBudget::new(16 * 1024),
        IOOptions {
            buffers: true,
            wal: false,
        },
        Arc::new(AtomicBool::new(false)),
        None,
    )
    .unwrap();
    let _scope = IOContext::new(Some(observation.clone())).enter();
    operation();
    observation.snapshot().unwrap().temporary.reads
}

fn dummy_batch(start: usize, n: usize) -> Batch {
    let schema = RowSchema::new(vec!["x".into()]);
    let rows = (start..start + n)
        .map(|value| BTreeMap::from([("x".into(), Value::Int(value as i64))]))
        .collect();
    Batch::new(schema, rows)
}

#[test]
fn retained_shared_spill_encrypts_values_and_keeps_its_key_until_the_last_reader() {
    const SECRET: &str = "retained-shared-mutation-tuple-secret-marker";
    let schema = RowSchema::new(vec!["payload".into()]);
    let mut buffer = SpillBuffer::new(0);
    buffer
        .push(Batch::from_physical_rows(
            schema.clone(),
            vec![PhysicalRow::from_values(vec![Value::Str(SECRET.into())])],
        ))
        .unwrap();
    let path = buffer.spill_path().unwrap().to_owned();
    let bytes = std::fs::read(&path).unwrap();
    assert!(!bytes
        .windows(SECRET.len())
        .any(|bytes| bytes == SECRET.as_bytes()));
    let shared = buffer.into_shared(schema).unwrap();
    let retained = shared.clone();
    let mut reader = shared.reader().unwrap();
    drop(shared);
    drop(retained);
    assert!(path.exists());
    let batch = reader.next().unwrap().unwrap();
    assert_eq!(batch.rows[0].value(0), Some(&Value::Str(SECRET.into())));
    drop(reader);
    assert!(!path.exists());
}

#[test]
fn low_budget_creates_file_and_round_trips_in_order() {
    let mut buffer = SpillBuffer::new(1);
    assert!(buffer.push(dummy_batch(0, 2)).unwrap());

    let path = buffer.spill_path().unwrap().to_path_buf();
    assert!(path.is_file());
    assert!(std::fs::metadata(&path).unwrap().len() > SPILL_MAGIC.len() as u64);
    assert_eq!(buffer.rows(), 2);
    assert_eq!(buffer.in_memory_rows(), 0);
    assert_eq!(buffer.in_memory_bytes(), 0);
    assert_eq!(buffer.spilled_rows(), 2);
    assert_eq!(buffer.spilled_batches(), 1);
    assert!(buffer.spilled_bytes() > 1);
    let mut header = [0_u8; SPILL_MAGIC.len()];
    buffer
        .spill_file
        .as_mut()
        .unwrap()
        .as_file_mut()
        .seek(SeekFrom::Start(0))
        .unwrap();
    buffer
        .spill_file
        .as_mut()
        .unwrap()
        .as_file_mut()
        .read_exact(&mut header)
        .unwrap();
    assert_eq!(&header, b"UQA-SPILL\x02\n");

    buffer.push(dummy_batch(2, 1)).unwrap();
    let restored = buffer.drain_all().unwrap();
    assert_eq!(restored.len(), 2);
    assert_eq!(restored[0].schema.columns(), ["x"]);
    assert_eq!(
        restored[0].clone().into_result_rows(),
        dummy_batch(0, 2).into_result_rows()
    );
    assert_eq!(
        restored[1].clone().into_result_rows(),
        dummy_batch(2, 1).into_result_rows()
    );
    assert!(!path.exists());
    assert_eq!(buffer.rows(), 0);
}

#[test]
fn positional_spill_preserves_duplicate_logical_columns() {
    let schema = RowSchema::new(vec!["value".into(), "value".into()]);
    let batch = Batch::from_physical_rows(
        schema,
        vec![PhysicalRow::from_values(vec![
            Value::Str("left".into()),
            Value::Str("right".into()),
        ])],
    );
    let mut buffer = SpillBuffer::new(0);
    buffer.push(batch).unwrap();

    let restored = buffer.drain_all().unwrap();
    let view = restored[0].schema.view(&restored[0].rows[0]);
    assert_eq!(restored[0].schema.columns(), ["value", "value"]);
    assert_eq!(view.value_at(0), Some(&Value::Str("left".into())));
    assert_eq!(view.value_at(1), Some(&Value::Str("right".into())));
}

#[test]
fn positional_spill_preserves_hidden_alias_layout() {
    let input = RowSchema::with_qualified_types("source", vec!["id".into()], vec![None]);
    let projected = RowSchema::select(&input, &[("id".into(), "id".into())]);
    let schema = RowSchema::with_identity_aliases(
        &projected,
        &[(ColumnIdentity::qualified("source", "id"), 0)],
    );
    let mut buffer = SpillBuffer::new(0);
    buffer
        .push(Batch::from_physical_rows(
            schema,
            vec![PhysicalRow::from_values(vec![Value::Int(42)])],
        ))
        .unwrap();

    let restored = buffer.drain_all().unwrap();
    let view = restored[0].schema.view(&restored[0].rows[0]);
    assert_eq!(view.column("id"), Some(&Value::Int(42)));
    assert_eq!(view.qualified_column("source", "id"), Some(&Value::Int(42)));
}

#[test]
fn positional_spill_preserves_logical_and_alias_types() {
    let input = RowSchema::with_qualified_types(
        "source",
        vec!["id".into()],
        vec![Some(uqa_sql::ast::ColumnType::SmallInteger)],
    );
    let projected = RowSchema::select(&input, &[("id".into(), "id".into())]);
    let schema = RowSchema::with_identity_aliases(
        &projected,
        &[(ColumnIdentity::qualified("source", "id"), 0)],
    );
    let mut buffer = SpillBuffer::new(0);
    buffer
        .push(Batch::from_physical_rows(
            schema,
            vec![PhysicalRow::from_values(vec![Value::Int(42)])],
        ))
        .unwrap();

    let restored = buffer.drain_all().unwrap();
    let schema = &restored[0].schema;
    assert_eq!(
        schema.type_of("id"),
        Some(&uqa_sql::ast::ColumnType::SmallInteger)
    );
    assert_eq!(
        schema.qualified_type("source", "id"),
        Some(&uqa_sql::ast::ColumnType::SmallInteger)
    );
}

#[test]
fn multiple_spills_preserve_batch_order() {
    let mut buffer = SpillBuffer::new(1);
    buffer.push(dummy_batch(0, 3)).unwrap();
    buffer.push(dummy_batch(3, 2)).unwrap();
    buffer.push(dummy_batch(5, 2)).unwrap();
    buffer.push(dummy_batch(7, 1)).unwrap();

    let restored = buffer.drain_all().unwrap();
    let values: Vec<i64> = restored
        .into_iter()
        .flat_map(Batch::into_result_rows)
        .map(|row| match row.get("x") {
            Some(Value::Int(value)) => *value,
            value => panic!("unexpected restored value: {value:?}"),
        })
        .collect();
    assert_eq!(values, (0..8).collect::<Vec<_>>());
}

#[test]
fn positional_spill_preserves_structural_score_sources() {
    let score_column = uqa_sql::ast::InternalRelationId::allocate().column(0);
    let schema = RowSchema::with_types(
        vec!["id".into(), "_score".into()],
        vec![
            Some(uqa_sql::ast::ColumnType::BigInteger),
            Some(uqa_sql::ast::ColumnType::DoublePrecision),
        ],
    );
    let schema = RowSchema::with_physical_internal_aliases(
        &schema,
        &[(
            score_column,
            1,
            Some(uqa_sql::ast::ColumnType::DoublePrecision),
        )],
    );
    let schema = RowSchema::with_score_source(&schema, Some("hit"), score_column);
    let schema = RowSchema::with_wildcard_hidden_positions(&schema, [1]);
    let mut buffer = SpillBuffer::new(0);
    buffer
        .push(Batch::from_physical_rows(
            schema,
            vec![PhysicalRow::from_values(vec![
                Value::Int(7),
                Value::Float(0.75),
            ])],
        ))
        .unwrap();

    let restored = buffer.drain_all().unwrap();
    let view = restored[0].schema.view(&restored[0].rows[0]);
    assert_eq!(view.score_source(Some("hit")), Some(&Value::Float(0.75)));
    assert_eq!(view.score_source(None), Some(&Value::Float(0.75)));
    assert!(restored[0].schema.wildcard_position_visible(0));
    assert!(!restored[0].schema.wildcard_position_visible(1));
}

#[test]
fn spill_buffer_rejects_counter_overflow_before_writing() {
    let mut total_overflow = SpillBuffer::new(0);
    total_overflow.rows = usize::MAX;
    let error = total_overflow.push(dummy_batch(0, 1)).unwrap_err();
    assert!(error.to_string().contains("row count overflow"));
    assert!(total_overflow.spill_path().is_none());
    assert_eq!(total_overflow.batches.len(), 0);

    let mut spill_stats_overflow = SpillBuffer::unbounded();
    spill_stats_overflow.push(dummy_batch(0, 1)).unwrap();
    spill_stats_overflow.spilled_batches = usize::MAX;
    let error = spill_stats_overflow.spill_pending().unwrap_err();
    assert!(error.to_string().contains("batch count overflow"));
    assert!(spill_stats_overflow.spill_path().is_none());
    assert_eq!(spill_stats_overflow.batches.len(), 1);
}

#[test]
fn exact_value_variants_and_float_bits_round_trip() {
    let decimal = DecimalValue::parse("-12.7500").unwrap();
    let values = BTreeMap::from([
        ("bytes".into(), Value::Bytes(vec![1, 2, 3])),
        (
            "list".into(),
            Value::List(vec![Value::Int(1), Value::Int(2), Value::Int(3)]),
        ),
        (
            "array".into(),
            Value::Array(
                ArrayValue::with_lower_bounds(
                    vec![Value::Int(10), Value::Int(20), Value::Int(30)],
                    vec![-2],
                )
                .unwrap(),
            ),
        ),
        (
            "row".into(),
            Value::Row(vec![Value::Int(1), Value::Null].into()),
        ),
        (
            "record".into(),
            Value::Record(
                vec![
                    ("key".into(), Value::Str("a".into())),
                    ("value".into(), Value::Json("1".into())),
                ]
                .into(),
            ),
        ),
        (
            "nan".into(),
            Value::Float(f64::from_bits(0x7ff8_0000_0000_0042)),
        ),
        ("negative_zero".into(), Value::Float(-0.0)),
        ("fixed_char".into(), Value::FixedChar("x   ".into())),
        ("json".into(), Value::Json("{\"b\":2,\"a\":1}".into())),
        ("jsonb".into(), Value::JsonB("{\"a\": 1, \"b\": 2}".into())),
        ("decimal".into(), Value::Decimal(decimal)),
        (
            "temporal".into(),
            Value::Temporal(TemporalValue::Interval {
                months: 14,
                days: 3,
                micros: 4_000_000,
            }),
        ),
        (
            "tagged_map".into(),
            Value::Map(BTreeMap::from([
                ("$uqa_type".into(), Value::Str("date".into())),
                ("days".into(), Value::Int(3)),
            ])),
        ),
    ]);
    let batch = Batch::new(
        RowSchema::new(values.keys().cloned().collect()),
        vec![values],
    );
    let expected = batch.clone().into_result_rows();

    let mut buffer = SpillBuffer::new(0);
    buffer.push(batch).unwrap();
    let restored = buffer.drain_all().unwrap();
    let actual = restored[0].clone().into_result_rows();

    for key in [
        "bytes",
        "array",
        "list",
        "row",
        "record",
        "fixed_char",
        "decimal",
        "temporal",
        "tagged_map",
    ] {
        assert_eq!(actual[0].get(key), expected[0].get(key));
    }
    for key in ["nan", "negative_zero"] {
        let Some(Value::Float(actual)) = actual[0].get(key) else {
            panic!("missing float {key}");
        };
        let Some(Value::Float(expected)) = expected[0].get(key) else {
            unreachable!();
        };
        assert_eq!(actual.to_bits(), expected.to_bits());
    }
}

#[test]
fn typed_rows_keep_field_identities_through_spill() {
    let row = Value::Row(
        uqa_core::RowValue::typed(
            vec![Value::Int(1), Value::Null],
            [20, 23]
                .into_iter()
                .map(|oid| uqa_core::RecordFieldType {
                    collation_oid: None,
                    oid,
                    type_modifier: -1,
                })
                .collect(),
        )
        .unwrap(),
    );
    let mut buffer = SpillBuffer::new(0);
    buffer
        .push(Batch::new(
            RowSchema::new(vec!["record".into()]),
            vec![BTreeMap::from([("record".into(), row.clone())])],
        ))
        .unwrap();
    let restored = buffer.drain_all().unwrap().remove(0).into_result_rows();
    assert!(restored[0]["record"].has_same_representation(&row));
}

#[test]
fn creation_failure_is_returned_without_losing_memory_rows() {
    let not_a_directory = NamedTempFile::new().unwrap();
    let mut buffer = SpillBuffer::new_in(0, not_a_directory.path());
    let error = buffer.push(dummy_batch(0, 1)).unwrap_err();
    assert!(error.to_string().contains("failed to create spill file"));
    assert_eq!(buffer.rows(), 1);
    assert_eq!(buffer.in_memory_rows(), 1);
    assert!(buffer.in_memory_bytes() > 0);
    assert!(!buffer.has_spilled());
    assert_eq!(
        buffer.drain_all().unwrap()[0].clone().into_result_rows(),
        dummy_batch(0, 1).into_result_rows()
    );
}

#[test]
fn corrupted_spill_record_surfaces_decode_error_and_cleans_up() {
    let mut buffer = SpillBuffer::new(0);
    buffer.push(dummy_batch(0, 1)).unwrap();
    let path = buffer.spill_path().unwrap().to_path_buf();
    buffer
        .spill_file
        .as_mut()
        .unwrap()
        .as_file_mut()
        .write_all(&1_u64.to_le_bytes())
        .unwrap();
    buffer
        .spill_file
        .as_mut()
        .unwrap()
        .as_file_mut()
        .write_all(&[0xff])
        .unwrap();
    buffer
        .spill_file
        .as_mut()
        .unwrap()
        .as_file_mut()
        .flush()
        .unwrap();

    let mut drain = buffer.drain().unwrap();
    assert_eq!(
        drain.next().unwrap().unwrap().into_result_rows(),
        dummy_batch(0, 1).into_result_rows()
    );
    let error = drain.next().unwrap().unwrap_err();
    assert!(error
        .to_string()
        .contains("truncated schema physical width"));
    assert!(drain.next().is_none());
    drop(drain);
    assert!(!path.exists());
}

#[test]
fn corrupted_spill_record_is_bounded_by_written_record_metadata() {
    let mut buffer = SpillBuffer::new(0);
    buffer.push(dummy_batch(0, 1)).unwrap();
    let max_record_bytes = buffer.max_spilled_record_bytes;
    assert!(max_record_bytes > 0);
    let file = buffer.spill_file.as_mut().unwrap().as_file_mut();
    file.write_all(&vec![b'x'; max_record_bytes]).unwrap();
    file.write_all(b"\n").unwrap();
    file.flush().unwrap();

    let mut reader = buffer.reader().unwrap();
    assert!(reader.next().unwrap().is_ok());
    let error = reader.next().unwrap().unwrap_err();
    assert!(error.to_string().contains("exceeds recorded maximum"));
    assert!(reader.next().is_none());
}

#[test]
fn truncated_spill_record_is_not_accepted_at_eof() {
    let mut buffer = SpillBuffer::new(0);
    buffer.push(dummy_batch(0, 1)).unwrap();
    let file = buffer.spill_file.as_mut().unwrap().as_file_mut();
    file.write_all(&[1, 2, 3, 4]).unwrap();
    file.flush().unwrap();

    let mut reader = buffer.reader().unwrap();
    assert!(reader.next().unwrap().is_ok());
    let error = reader.next().unwrap().unwrap_err();
    assert!(error
        .to_string()
        .contains("truncated spill batch length prefix"));
    assert!(reader.next().is_none());
}

#[test]
fn dropping_buffer_or_drain_removes_temporary_file() {
    let path = {
        let mut buffer = SpillBuffer::new(0);
        buffer.push(dummy_batch(0, 1)).unwrap();
        buffer.spill_path().unwrap().to_path_buf()
    };
    assert!(!path.exists());

    let (path, drain) = {
        let mut buffer = SpillBuffer::new(0);
        buffer.push(dummy_batch(0, 1)).unwrap();
        let path = buffer.spill_path().unwrap().to_path_buf();
        let drain = buffer.drain().unwrap();
        (path, drain)
    };
    assert!(path.exists());
    drop(drain);
    assert!(!path.exists());
}

#[test]
fn encoded_byte_budget_never_retains_an_oversized_batch() {
    let small = dummy_batch(0, 1);
    let budget = SpillBuffer::encoded_size(&small).unwrap();
    let mut buffer = SpillBuffer::new(budget);

    assert!(!buffer.push(small).unwrap());
    assert_eq!(buffer.in_memory_bytes(), budget);
    assert!(buffer.in_memory_bytes() <= buffer.budget_bytes());

    assert!(buffer.push(dummy_batch(1, 1)).unwrap());
    assert!(buffer.in_memory_bytes() <= buffer.budget_bytes());

    let oversized = Batch::new(
        RowSchema::new(vec!["x".into()]),
        vec![BTreeMap::from([(
            "x".into(),
            Value::Bytes(vec![7; budget * 2]),
        )])],
    );
    assert!(SpillBuffer::encoded_size(&oversized).unwrap() > budget);
    assert!(buffer.push(oversized).unwrap());
    assert_eq!(buffer.in_memory_bytes(), 0);
    assert!(buffer.has_spilled());
}

#[test]
fn origin_free_batch_size_has_no_per_row_metadata_word() {
    let batch = dummy_batch(0, 3);
    let expected = encoded_batch_overhead_size(&batch.schema)
        .unwrap()
        .checked_add(
            batch
                .rows
                .iter()
                .map(|row| {
                    encoded_physical_row_record_size(row, batch.schema.physical_width()).unwrap()
                })
                .sum(),
        )
        .unwrap();

    assert_eq!(SpillBuffer::encoded_size(&batch).unwrap(), expected);
}

#[test]
fn spill_round_trips_optional_lock_origins() {
    use crate::row_locks::shared_objects::CatalogTupleKey;
    let schema = RowSchema::new(vec!["id".into()]);
    let rebound = crate::RowLockOrigin::new("accounts", "public.accounts", 1);
    let mixed = [
        rebound.clone().into(),
        crate::RowLockTupleOrigin::catalog(
            "r".into(),
            "pg_catalog.pg_authid".into(),
            CatalogTupleKey::Oid {
                class_id: 1260,
                oid: 19_112,
            },
        ),
        crate::RowLockTupleOrigin::catalog(
            "s".into(),
            "pg_catalog.pg_db_role_setting".into(),
            CatalogTupleKey::role_setting(16384, 19_112),
        ),
    ];
    let rows = vec![
        PhysicalRow::from_values(vec![Value::Int(1)])
            .with_lock_origin(rebound)
            .rebind_lock_origin_qualifiers(std::sync::Arc::<str>::from("account_view")),
        PhysicalRow::from_values(vec![Value::Int(2)]),
        PhysicalRow::from_values(vec![Value::Int(3)]).with_tuple_origins(mixed.iter().cloned()),
    ];
    let mut buffer = SpillBuffer::new(0);
    buffer
        .push(Batch::from_physical_rows(schema, rows))
        .unwrap();

    let restored = buffer.drain_all().unwrap();
    assert_eq!(restored[0].rows[0].lock_origins().len(), 1);
    assert_eq!(
        restored[0].rows[0].lock_origins()[0].storage_name.as_ref(),
        "public.accounts"
    );
    assert_eq!(
        restored[0].rows[0].lock_origins()[0].qualifier.as_ref(),
        "account_view"
    );
    assert_eq!(
        restored[0].rows[0].lock_origins()[0]
            .scan_qualifier
            .as_ref(),
        "accounts"
    );
    assert_eq!(restored[0].rows[1].lock_origins().len(), 0);
    assert_eq!(restored[0].rows[2].tuple_origins(), &mixed);
}

#[test]
fn reader_is_repeatable_and_row_stream_does_not_collect_all_batches() {
    let budget = SpillBuffer::encoded_size(&dummy_batch(0, 1)).unwrap();
    let mut buffer = SpillBuffer::new(budget);
    buffer.push(dummy_batch(0, 1)).unwrap();
    buffer.push(dummy_batch(1, 1)).unwrap();
    buffer.push(dummy_batch(2, 1)).unwrap();

    let read = || {
        buffer
            .read_rows()
            .unwrap()
            .map(|row| match row.unwrap().get("x") {
                Some(Value::Int(value)) => *value,
                value => panic!("unexpected streamed value: {value:?}"),
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(read(), vec![0, 1, 2]);
    assert_eq!(read(), vec![0, 1, 2]);
    assert_eq!(buffer.rows(), 3);

    let drained = buffer
        .drain_rows()
        .unwrap()
        .map(|row| row.unwrap())
        .collect::<Vec<_>>();
    assert_eq!(drained.len(), 3);
    assert_eq!(buffer.rows(), 0);
}

#[test]
fn shared_materialization_keeps_in_budget_batches_in_memory() {
    let mut buffer = SpillBuffer::unbounded();
    buffer.push(dummy_batch(0, 2)).unwrap();
    buffer.push(dummy_batch(2, 2)).unwrap();
    let shared = buffer.into_shared(vec!["x".into()]).unwrap();

    assert!(!shared.has_spilled());
    let read = || {
        shared
            .read_rows()
            .unwrap()
            .map(|row| match row.unwrap().get("x") {
                Some(Value::Int(value)) => *value,
                value => panic!("unexpected shared value: {value:?}"),
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(read(), vec![0, 1, 2, 3]);
    assert_eq!(read(), vec![0, 1, 2, 3]);
}

#[test]
fn consuming_unique_shared_materialization_moves_memory_batches() {
    let mut buffer = SpillBuffer::unbounded();
    buffer.push(dummy_batch(0, 2)).unwrap();
    buffer.push(dummy_batch(2, 2)).unwrap();
    let shared = buffer.into_shared(vec!["x".into()]).unwrap();

    let mut reader = shared.into_reader().unwrap();
    assert!(matches!(
        &reader.reader,
        SharedSpillReaderSource::OwnedMemory(_)
    ));
    let values = reader
        .by_ref()
        .flat_map(|batch| batch.unwrap().into_result_rows())
        .map(|row| match row.get("x") {
            Some(Value::Int(value)) => *value,
            value => panic!("unexpected consumed value: {value:?}"),
        })
        .collect::<Vec<_>>();
    assert_eq!(values, vec![0, 1, 2, 3]);
}

#[test]
fn consuming_shared_materialization_preserves_other_readers() {
    let mut buffer = SpillBuffer::unbounded();
    buffer.push(dummy_batch(0, 2)).unwrap();
    let shared = buffer.into_shared(vec!["x".into()]).unwrap();
    let retained = shared.clone();

    let reader = shared.into_reader().unwrap();
    assert!(matches!(
        &reader.reader,
        SharedSpillReaderSource::Memory { .. }
    ));
    assert_eq!(reader.count(), 1);
    assert_eq!(retained.reader().unwrap().count(), 1);
}

#[test]
fn shared_materialization_flushes_in_memory_tail_after_spilling() {
    let budget = SpillBuffer::encoded_size(&dummy_batch(0, 1)).unwrap();
    let mut buffer = SpillBuffer::new(budget);
    buffer.push(dummy_batch(0, 1)).unwrap();
    assert!(buffer.push(dummy_batch(1, 1)).unwrap());
    assert!(buffer.has_spilled());
    assert_eq!(buffer.in_memory_rows(), 1);

    let shared = buffer.into_shared(vec!["x".into()]).unwrap();
    assert!(shared.has_spilled());
    let read = || {
        shared
            .read_rows()
            .unwrap()
            .map(|row| match row.unwrap().get("x") {
                Some(Value::Int(value)) => *value,
                value => panic!("unexpected shared value: {value:?}"),
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(read(), vec![0, 1]);
    assert_eq!(read(), vec![0, 1]);
}
