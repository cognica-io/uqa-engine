//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;

#[test]
fn bounded_top_k_never_spills_discarded_input_rows() {
    let not_a_directory = tempfile::NamedTempFile::new().unwrap();
    let rows = (0..10_000)
        .rev()
        .map(|value| row(value / 3, value))
        .collect();
    let mut operator = sort(rows, 4096, Some(7)).with_spill_directory(not_a_directory.path());
    let (_, output) = run_to_rows(&mut operator).unwrap();
    assert_eq!(int_column(&output, "key"), [0, 0, 0, 1, 1, 1, 2]);
    assert_eq!(int_column(&output, "input"), [2, 1, 0, 5, 4, 3, 8]);
    assert_eq!(operator.initial_run_count(), 1);
    assert_eq!(operator.merge_pass_count(), 0);
}

#[test]
fn bounded_top_k_matches_complete_sort_with_nulls_ties_and_variable_payloads() {
    for budget in [1, 512, 2048, 1_000_000] {
        for keep in [0, 1, 7, 100] {
            for descending in [false, true] {
                for nulls_first in [false, true] {
                    let rows = (0..73)
                        .map(|i| {
                            let key = if i % 11 == 0 {
                                Value::Null
                            } else {
                                Value::Int((i * 19) % 17)
                            };
                            BTreeMap::from([
                                ("key".into(), key),
                                (
                                    "input".into(),
                                    Value::Str("x".repeat((i % 9 * 64) as usize)),
                                ),
                            ])
                        })
                        .collect::<Vec<_>>();
                    let mut full =
                        sort_by(rows.clone(), budget, None, descending, Some(nulls_first));
                    let mut expected = run_to_rows(&mut full).unwrap().1;
                    expected.truncate(keep);
                    let mut bounded =
                        sort_by(rows, budget, Some(keep), descending, Some(nulls_first));
                    assert_eq!(run_to_rows(&mut bounded).unwrap().1, expected);
                }
            }
        }
    }
}

#[test]
fn replacing_rows_keeps_exact_origin_metadata_budget() {
    let schema = RowSchema::new(vec!["key".into()]);
    let plain = PhysicalRow::from_values(vec![Value::Int(1)]);
    let locked = PhysicalRow::from_values(vec![Value::Int(2)])
        .with_lock_origin(crate::RowLockOrigin::new("t", "public.t", 2));
    let mut size = EncodedBatchSizer::new(&schema).unwrap();
    let mut rows = vec![plain.clone(), locked.clone(), plain.clone(), locked.clone()];
    for row in &rows {
        size.append(row).unwrap();
    }
    for position in [0, 2, 1, 0] {
        size.remove(&rows.remove(position)).unwrap();
        assert_eq!(
            size.bytes(),
            SpillBuffer::encoded_size(&Batch::from_physical_rows(schema.clone(), rows.clone()))
                .unwrap()
        );
    }
    size.append(&plain).unwrap();
    assert_eq!(
        size.bytes(),
        SpillBuffer::encoded_size(&Batch::from_physical_rows(schema, vec![plain])).unwrap()
    );
}

#[test]
fn presorted_groups_share_one_limit_across_memory_and_spilled_runs() {
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
    let expected = [
        row(1, 3),
        row(1, 2),
        row(1, 2),
        row(2, 9),
        row(2, 5),
        row(3, 4),
        row(3, 1),
    ];
    for budget in [1, 4096] {
        for (keep, reads) in [
            (Some(0), 0),
            (Some(1), 4),
            (Some(3), 4),
            (Some(4), 6),
            (Some(5), 6),
            (Some(6), 7),
            (Some(10), 7),
            (None, 7),
        ] {
            let control = ProductionControl::uncontrolled();
            let pulled = AtomicUsize::new(0);
            let rows = [(1, 2), (1, 3), (1, 2), (2, 5), (2, 9), (3, 1), (3, 4)]
                .into_iter()
                .map(|(key, value)| {
                    pulled.fetch_add(1, AtomicOrdering::Relaxed);
                    Ok(PhysicalRow::from_values(vec![
                        Value::Int(key),
                        Value::Int(value),
                    ]))
                });
            let mut child = crate::PhysicalRowIteratorScan::new(
                RowSchema::new(vec!["key".into(), "input".into()]),
                Box::new(rows),
            );
            let order = PhysicalOrder {
                position: 0,
                descending: false,
                nulls_first: None,
                nullable: false,
            };
            child.retain_order(
                control
                    .finish(vec![order], control.empty_reservation())
                    .unwrap(),
                &control,
            );
            let terms = [("key", false), ("input", true)].map(|(name, descending)| SortKey {
                expr: ScalarExpr::Column(name.into()),
                descending,
                nulls_first: None,
            });
            let keys = terms.each_ref().map(SortKey::as_key_ref);
            assert!(SortInput::required(&child, &keys[..1]).is_none());
            let input = SortInput::required(&child, &keys).unwrap();
            let mut sort = ExternalSort::new_with_control(
                Box::new(child),
                keys,
                Arc::new(Columns),
                keep,
                budget,
                input,
                &control,
            )
            .unwrap();
            let (_, actual) = run_to_rows(sort.as_mut()).unwrap();
            let end = keep.unwrap_or(expected.len()).min(expected.len());
            assert_eq!(actual, expected[..end], "budget {budget}, keep {keep:?}");
            // The next prefix is inspected once to identify a group boundary.
            assert_eq!(
                pulled.load(AtomicOrdering::Relaxed),
                reads,
                "budget {budget}, keep {keep:?}"
            );
        }
    }
}
