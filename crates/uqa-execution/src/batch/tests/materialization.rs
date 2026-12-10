//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;

#[test]
fn repeated_borrowed_rows_allocate_only_their_owned_keys_and_values() {
    let columns = (0..24).map(|n| format!("field_{n}")).collect::<Vec<_>>();
    let values = (0..24).map(Value::Int).collect::<Vec<_>>();
    let borrowed = values.iter().collect::<Vec<_>>();
    let mut projection = columns
        .iter()
        .cloned()
        .zip(columns.iter().rev().cloned())
        .collect::<Vec<_>>();
    projection.push((columns[0].clone(), columns[1].clone()));
    projection.push(("missing".into(), "absent".into()));
    let schema = RowSchema::select(&RowSchema::new(columns.clone()), &projection);
    let materializer = ResultRowMaterializer::new(schema);
    let mut first = materializer.materialize_borrowed(&borrowed);
    for (index, name) in columns.iter().enumerate().skip(1) {
        assert_eq!(first[name], values[values.len() - index - 1]);
    }
    assert_eq!(first[&columns[0]], values[1]);
    assert_eq!(first["missing"], Value::Null);

    let mut owned = None;
    let copy = allocation_counter::measure(|| owned = Some(first.clone()));
    let mut next = None;
    let collect = allocation_counter::measure(|| {
        next = Some(materializer.materialize_borrowed(&borrowed));
    });
    assert_eq!(next, owned);
    assert_eq!(collect.count_total, copy.count_total);
    assert_eq!(collect.bytes_total, copy.bytes_total);
    first.clear();
    assert_eq!(next.unwrap().len(), projection.len() - 1);
}

#[test]
fn named_fragmented_output_copies_only_selected_shared_values() {
    let source = RowSchema::new(vec!["selected".into(), "unused".into()]);
    let source = RowSchema::append(&source, &["metadata".into()]);
    let schema = RowSchema::select(&source, &[("selected".into(), "selected".into())]);
    let stored = Arc::new(vec![Value::Int(7), Value::Str("unused".repeat(32768))]);
    let row = PhysicalRow::from_shared_values(Arc::clone(&stored), Arc::from([0, 1]))
        .append_values(vec![Value::Int(99)]);
    let batch = Batch::from_physical_rows(schema, vec![row]);
    let mut output = Vec::new();
    let allocations = allocation_counter::measure(|| output = batch.into_result_rows());

    assert_eq!(
        output,
        vec![BTreeMap::from([("selected".into(), Value::Int(7))])]
    );
    assert_eq!(Arc::strong_count(&stored), 1);
    assert_eq!(stored[1], Value::Str("unused".repeat(32768)));
    assert!(
        allocations.bytes_total <= 8192,
        "selected scalar output copied an unselected shared payload: {} bytes",
        allocations.bytes_total
    );
}

#[test]
fn empty_named_projection_releases_fragments_without_copying_payloads() {
    let source = RowSchema::new(vec!["left".into(), "right".into()]);
    let schema = RowSchema::select(&source, &[]);
    let stored = Arc::new(vec![Value::Str("unselected".repeat(32768))]);
    let row = PhysicalRow::from_shared_values(Arc::clone(&stored), Arc::from([0]))
        .append_values(vec![Value::Str("owned".repeat(32768))]);
    let batch = Batch::from_physical_rows(schema, vec![row]);
    let mut output = Vec::new();
    let allocations = allocation_counter::measure(|| output = batch.into_result_rows());

    assert_eq!(output, vec![BTreeMap::new()]);
    assert_eq!(Arc::strong_count(&stored), 1);
    assert!(
        allocations.bytes_total <= 8192,
        "empty output copied unselected fragmented payloads: {} bytes",
        allocations.bytes_total
    );
}

#[test]
fn named_output_donates_payload_after_discarding_row_local_aliases() {
    let schema = RowSchema::new(vec!["selected".into(), "unused".into(), "alias".into()]);
    let schema = RowSchema::select(&schema, &[("selected".into(), "selected".into())]);
    let payload = "selected".repeat(32768);
    let pointer = payload.as_ptr();
    let source = PhysicalRow::from_values(vec![
        Value::Str(payload),
        Value::Str("unselected".repeat(32768)),
    ]);
    let alias = source.project_slots(&[0]);
    let row = PhysicalRow::concat(&source, &alias);
    drop(source);
    drop(alias);
    let batch = Batch::from_physical_rows(schema, vec![row]);
    let mut output = Vec::new();
    let allocations = allocation_counter::measure(|| output = batch.into_result_rows());

    let Value::Str(value) = &output[0]["selected"] else {
        panic!("selected value must remain text");
    };
    assert_eq!(value.as_ptr(), pointer);
    assert_eq!(value, &"selected".repeat(32768));
    assert!(
        allocations.bytes_total <= 8192,
        "row-local aliases caused retained payload copies: {} bytes",
        allocations.bytes_total
    );
}

#[test]
fn named_output_clones_only_the_repeated_selected_alias() {
    let source_schema = RowSchema::new(vec!["selected".into(), "unused".into(), "alias".into()]);
    let schema = RowSchema::select(
        &source_schema,
        &[
            ("z".into(), "selected".into()),
            ("a".into(), "alias".into()),
        ],
    );
    let payload = "selected".repeat(32768);
    let pointer = payload.as_ptr();
    let payload_bytes = payload.len() as u64;
    let source = PhysicalRow::from_values(vec![
        Value::Str(payload),
        Value::Str("unselected".repeat(32768)),
    ]);
    let alias = source.project_slots(&[0]);
    let row = PhysicalRow::concat(&source, &alias);
    drop(source);
    drop(alias);
    let batch = Batch::from_physical_rows(schema, vec![row]);
    let mut output = Vec::new();
    let allocations = allocation_counter::measure(|| output = batch.into_result_rows());

    let (Value::Str(left), Value::Str(right)) = (&output[0]["a"], &output[0]["z"]) else {
        panic!("selected aliases must remain text");
    };
    assert_eq!(left, right);
    assert_ne!(left.as_ptr(), right.as_ptr());
    assert!(left.as_ptr() == pointer || right.as_ptr() == pointer);
    assert!(
        allocations.bytes_total <= payload_bytes + 8192,
        "two selected aliases must copy only one payload: {} bytes",
        allocations.bytes_total
    );
}
