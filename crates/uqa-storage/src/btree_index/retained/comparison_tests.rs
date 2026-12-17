//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Independent semantic order over opaque typed keys, including representation-distinct ties.

use super::{
    ComparisonIndex, IndexPublication, IndexRecipe, KeyComparison, OrderedEdit, OrderedRows,
    RangeSearch, StorageReadControl, Value,
};
use std::{cmp::Ordering, ops::Bound};
use uqa_core::{DatumValue, DocId};

fn key(number: i64) -> Value {
    Value::Datum(DatumValue::new(18015, 0, number.to_le_bytes().to_vec()))
}

fn magnitude(value: &Value) -> u64 {
    match value {
        Value::Datum(datum) => {
            assert_eq!(datum.type_oid(), 18015);
            i64::from_le_bytes(datum.bytes().try_into().unwrap()).unsigned_abs()
        }
        Value::Null => u64::MAX,
        _ => panic!("unexpected key {value:?}"),
    }
}

fn order(keys: &KeyComparison<'_>) -> Ordering {
    magnitude(keys.search).cmp(&magnitude(keys.stored))
}

fn prepare(mut edit: OrderedEdit<'_>) -> IndexRecipe<'_> {
    while let Some(keys) = edit.comparison() {
        let result = order(&keys);
        edit = edit.answer(result).unwrap();
    }
    edit.finish().unwrap()
}

fn replace(
    index: &mut ComparisonIndex,
    id: DocId,
    value: Option<&Value>,
    control: &StorageReadControl,
) {
    let recipe = prepare(index.edit(id, value, control).unwrap());
    assert!(matches!(
        recipe.publish(index).unwrap(),
        IndexPublication::Applied
    ));
}

fn range(mut seek: RangeSearch<'_>) -> OrderedRows {
    while let Some(keys) = seek.comparison() {
        let result = order(&keys);
        seek = seek.answer(result).unwrap();
    }
    seek.finish().unwrap()
}

fn ids(rows: OrderedRows) -> Vec<DocId> {
    let count = rows.remaining();
    let found = rows.collect::<Result<Vec<_>, _>>().unwrap();
    assert_eq!(found.len(), count);
    found
}

fn all(index: &ComparisonIndex, control: &StorageReadControl) -> Vec<DocId> {
    ids(range(
        index
            .range(Bound::Unbounded, Bound::Unbounded, control)
            .unwrap(),
    ))
}

#[test]
fn spilled_comparison_keys_obey_semantic_bounds_and_tie_identity_in_every_snapshot() {
    let control = StorageReadControl::with_limit(2 << 20);
    for bytes in [0, 1 << 20] {
        let mut index = ComparisonIndex::new(bytes);
        let values = [
            (8, key(-1)),
            (3, key(1)),
            (4, key(-256)),
            (u64::MAX, Value::Null),
            (2, key(256)),
            (0, key(0)),
            (7, key(7)),
        ];
        for (id, value) in &values {
            replace(&mut index, *id, Some(value), &control);
        }
        let mut sorted = values.iter().collect::<Vec<_>>();
        sorted.sort_by_key(|(id, value)| (magnitude(value), *id));
        let mut endpoints = vec![Bound::Unbounded];
        for value in values.iter().map(|(_, v)| v) {
            endpoints.extend([Bound::Included(value), Bound::Excluded(value)]);
        }
        for &low in &endpoints {
            for &high in &endpoints {
                let expected = sorted
                    .iter()
                    .filter_map(|(id, value)| {
                        let n = magnitude(value);
                        let bounds = (low.map(magnitude), high.map(magnitude));
                        std::ops::RangeBounds::contains(&bounds, &n).then_some(*id)
                    })
                    .collect::<Vec<_>>();
                let rows = range(index.range(low, high, &control).unwrap());
                assert_eq!(ids(rows), expected, "{low:?}..{high:?}");
            }
        }
        let one = key(1);
        let saved = index
            .range(Bound::Included(&one), Bound::Included(&one), &control)
            .unwrap();
        let captured = index.capture(&control).unwrap();
        let mut branch = index.clone();
        replace(&mut index, 3, Some(&key(260)), &control);
        replace(&mut index, 8, None, &control);
        replace(&mut branch, 8, Some(&key(-257)), &control);
        let rows = range(saved);
        assert!(rows
            .value(8)
            .unwrap()
            .unwrap()
            .has_same_representation(&key(-1)));
        assert_eq!(ids(rows), [3, 8]);
        assert!(captured
            .get(3, &control)
            .unwrap()
            .unwrap()
            .has_same_representation(&one));
        assert_eq!(all(&index, &control), [0, 7, 2, 4, 3, u64::MAX]);
        assert_eq!(all(&branch, &control), [0, 3, 7, 2, 4, 8, u64::MAX]);
    }
    assert_eq!(control.memory().used(), 0);
}

#[test]
fn stale_paths_can_reuse_evaluated_values_but_cannot_overwrite_a_changed_target() {
    let control = StorageReadControl::with_limit(1 << 20);
    let mut index = ComparisonIndex::new(0);
    let other = &mut ComparisonIndex::new(0);
    let original = key(-8);
    let new = key(17);
    let wrong_owner = prepare(index.edit(1, Some(&original), &control).unwrap());
    assert!(wrong_owner.publish(other).is_err());
    assert!(other.is_empty());
    replace(&mut index, 1, Some(&original), &control);
    let removal = index.edit(1, None, &control).unwrap();
    assert!(removal.comparison().is_none());
    drop(removal);
    replace(&mut index, 2, Some(&key(2)), &control);
    let suspended = index.edit(1, Some(&new), &control).unwrap();
    assert!(suspended.comparison().is_some());
    for id in 3..12_u32 {
        replace(
            &mut index,
            u64::from(id),
            Some(&key(i64::from(id))),
            &control,
        );
    }
    let IndexPublication::Stale(change) = prepare(suspended).publish(&mut index).unwrap() else {
        panic!("old path replaced a concurrent root");
    };
    let mut edit = change.retry(&index).unwrap().unwrap();
    let mut saw_new = false;
    while let Some(keys) = edit.comparison() {
        if keys.search.has_same_representation(&new) {
            assert!(std::ptr::eq(keys.search, std::ptr::from_ref(&new)));
            saw_new = true;
        } else {
            assert!(!saw_new && keys.search.has_same_representation(&original));
        }
        let result = order(&keys);
        edit = edit.answer(result).unwrap();
    }
    assert!(saw_new);
    assert!(matches!(
        edit.finish().unwrap().publish(&mut index).unwrap(),
        IndexPublication::Applied
    ));
    assert_eq!(all(&index, &control), [2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 1]);
    let remove = prepare(index.edit(1, None, &control).unwrap());
    replace(&mut index, 1, Some(&original), &control);
    replace(&mut index, 1, Some(&new), &control);
    let IndexPublication::Stale(change) = remove.publish(&mut index).unwrap() else {
        panic!("a replacement with the same representation reused an old edit");
    };
    assert!(change.retry(&index).unwrap().is_none());
    assert!(index
        .get(1, &control)
        .unwrap()
        .unwrap()
        .has_same_representation(&new));
    assert_eq!(control.memory().used(), 0);
}

#[test]
fn failed_or_abandoned_requests_preserve_the_published_root_and_release_admission() {
    let control = StorageReadControl::with_limit(1 << 20);
    let mut index = ComparisonIndex::new(0);
    replace(&mut index, 1, Some(&key(1)), &control);
    let other = key(-2);
    let first = index.edit(2, Some(&other), &control).unwrap();
    assert!(first.finish().is_err());
    let pending = index
        .range(Bound::Included(&other), Bound::Unbounded, &control)
        .unwrap();
    assert!(pending.finish().is_err());
    let denied = StorageReadControl::with_limit(0);
    assert!(index.edit(2, Some(&other), &denied).is_err());
    let interrupted = StorageReadControl::with_limit(1 << 20);
    let suspended = index.edit(2, Some(&other), &interrupted).unwrap();
    let ready = prepare(index.edit(2, Some(&other), &interrupted).unwrap());
    let mut rows = range(
        index
            .range(Bound::Unbounded, Bound::Unbounded, &interrupted)
            .unwrap(),
    );
    interrupted.cancellation().cancel();
    assert!(suspended.answer(Ordering::Greater).is_err());
    assert!(ready.publish(&mut index).is_err());
    assert!(rows.next().unwrap().is_err());
    assert!(rows.next().is_none());
    drop(rows);
    assert_eq!(interrupted.memory().used(), 0);
    assert_eq!(all(&index, &control), [1]);
    assert_eq!(control.memory().used(), 0);
}

fn rebuild(
    index: &mut ComparisonIndex,
    snapshot: &super::RetainedValueIndexSnapshot,
    control: &StorageReadControl,
) {
    snapshot
        .visit_values_owned(control, &mut |id, value| {
            replace(index, id, Some(&value), control);
            Ok(true)
        })
        .unwrap();
}

#[test]
fn captured_changes_and_direct_rebuild_keep_the_same_order_and_original_values() {
    let control = StorageReadControl::with_limit(1 << 20);
    for allowance in [0, 1 << 20] {
        let mut index = ComparisonIndex::new(allowance);
        for (id, n) in [(5, -9), (2, 7), (9, -1), (3, 5)] {
            replace(&mut index, id, Some(&key(n)), &control);
        }
        let initial = index.capture(&control).unwrap();
        let touched = [
            (2, Some(key(-7))),
            (9, None),
            (5, Some(key(3))),
            (7, Some(key(-3))),
        ];
        for (id, value) in &touched {
            replace(&mut index, *id, value.as_ref(), &control);
        }
        let last = index.capture(&control).unwrap();
        drop(index);
        let mut incremental = ComparisonIndex::new(allowance);
        rebuild(&mut incremental, &initial, &control);
        assert_eq!(all(&incremental, &control), [9, 3, 2, 5]);
        for (id, _) in touched {
            let value = last.get(id, &control).unwrap();
            replace(&mut incremental, id, value.as_deref(), &control);
        }
        let mut full = ComparisonIndex::new(allowance);
        rebuild(&mut full, &last, &control);
        drop((initial, last));
        for tree in [&incremental, &full] {
            assert_eq!(all(tree, &control), [5, 7, 3, 2]);
            for (id, n) in [(2, -7), (3, 5), (5, 3), (7, -3)] {
                assert!(tree
                    .get(id, &control)
                    .unwrap()
                    .unwrap()
                    .has_same_representation(&key(n)));
            }
            assert!(tree.get(9, &control).unwrap().is_none());
        }
    }
    assert_eq!(control.memory().used(), 0);
}

#[test]
fn a_paused_comparison_releases_the_writer_and_can_rebase_after_an_independent_commit() {
    let control = StorageReadControl::with_limit(1 << 20);
    let mut base = ComparisonIndex::new(0);
    replace(&mut base, 7, Some(&key(-3)), &control);
    let saved = base.clone();
    let index = std::sync::Mutex::new(base);
    let outer = key(8);
    let suspended = index
        .lock()
        .unwrap()
        .edit(5, Some(&outer), &control)
        .unwrap();
    let keys = suspended.comparison().unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let inner = key(-8);
            let edit = index
                .lock()
                .unwrap()
                .edit(4, Some(&inner), &control)
                .unwrap();
            let recipe = prepare(edit);
            assert!(matches!(
                recipe.publish(&mut index.lock().unwrap()).unwrap(),
                IndexPublication::Applied
            ));
        });
    });
    let result = order(&keys);
    let first = prepare(suspended.answer(result).unwrap());
    let IndexPublication::Stale(change) = first.publish(&mut index.lock().unwrap()).unwrap() else {
        panic!("the newer root was not preserved");
    };
    let rebased = change.retry(&index.lock().unwrap()).unwrap().unwrap();
    let second = prepare(rebased);
    let mut writer = index.into_inner().unwrap();
    assert!(matches!(
        second.publish(&mut writer).unwrap(),
        IndexPublication::Applied
    ));
    assert_eq!(all(&writer, &control), [7, 4, 5]);
    assert_eq!(all(&saved, &control), [7]);
    assert_eq!(control.memory().used(), 0);
}
