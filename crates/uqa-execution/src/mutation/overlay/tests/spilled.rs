//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_storage::DocumentStore;

#[test]
fn narrow_rows_spill_using_retained_bytes_beside_large_plan_owners() {
    let control = StorageReadControl::with_limit(4 << 20);
    let held = control.memory().reserve(3 << 20).unwrap();
    let mut overlays = [CommandMutationOverlay::default()];
    let fields = |id| {
        ["a", "b", "c", "d", "e", "f", "g"]
            .into_iter()
            .map(|name| (name.into(), Value::Int(id as i64)))
            .collect()
    };
    for _ in 0..2_000 {
        stage(&mut overlays[0], 1, fields(1), &control);
    }
    assert!(
        !spills(&overlays[0]),
        "replacing a row does not accumulate its old reservation"
    );
    let metadata = |id| {
        DocumentMetadata::with_tuple_xmin(17).with_tuple_location(
            uqa_storage::TupleLocation::new(123, u16::try_from(id).unwrap()).unwrap(),
        )
    };
    for id in 1..=4_000 {
        overlays[0]
            .stage(
                "items",
                id,
                Some((Arc::new(fields(id)), metadata(id))),
                &control,
            )
            .unwrap_or_else(|error| panic!("stage narrow row {id}: {error}"));
        if id == 1 {
            assert_eq!(find_a(&mut overlays, 1, &control), Some(1));
        }
    }
    assert!(spills(&overlays[0]));
    for id in [1, 2_000, 4_000] {
        let row = staged(&overlays[0], id);
        assert_eq!(row.fields.len(), 7);
        assert_eq!(row.fields.get("g"), Some(&Value::Int(id as i64)));
        assert_eq!(row.metadata, metadata(id));
        assert_eq!(find_a(&mut overlays, id as i64, &control), Some(id));
    }
    drop(overlays);
    assert_eq!(control.memory().used(), held.bytes());
}

#[test]
fn wide_rows_spill_with_the_original_unpressured_allowance() {
    for indexed in [false, true] {
        let control = StorageReadControl::with_limit(4 << 20);
        let mut overlays = [CommandMutationOverlay::default()];
        for id in 1..=512 {
            let fields = document(i64::try_from(id).unwrap(), &"x".repeat(32 << 10));
            overlays[0]
                .stage(
                    "items",
                    id,
                    Some((Arc::new(fields), DocumentMetadata::with_tuple_xmin(17))),
                    &control,
                )
                .unwrap_or_else(|error| panic!("stage row {id}, indexed={indexed}: {error}"));
            if indexed && id == 1 {
                assert_eq!(find_a(&mut overlays, 1, &control), Some(1));
            }
        }
        assert!(spills(&overlays[0]));
        for id in [1, 255, 512] {
            let row = staged(&overlays[0], id);
            assert_eq!(row.fields.get("a"), Some(&Value::Int(id as i64)));
            assert_eq!(row.fields.get("z"), Some(&Value::Str("x".repeat(32 << 10))));
            assert_eq!(row.metadata.tuple_xmin(), Some(17));
            assert_eq!(find_a(&mut overlays, id as i64, &control), Some(id));
        }
        drop(overlays);
        assert_eq!(control.memory().used(), 0);
    }
}

#[test]
fn failure_after_multiple_spill_batches_preserves_the_previous_view_and_writer() {
    use crate::mutation::overlay::spilled::{row_key, SpilledRows, WriteBatch};

    let control = StorageReadControl::with_limit(4 << 20);
    let mut spilled = SpilledRows::new(&control).unwrap();
    spilled
        .transact(&control, |writer| {
            let mut batch = WriteBatch::new(&control);
            batch.push((row_key(1), Some(b"original".to_vec())));
            writer.write(&mut batch)
        })
        .unwrap();
    let previous = Arc::clone(spilled.view());
    let error = spilled
        .transact(&control, |writer| {
            let mut batch = WriteBatch::new(&control);
            for id in 1..=64 {
                batch.push((row_key(id), Some(vec![b'x'; 32 << 10])));
                if batch.is_full() {
                    writer.write(&mut batch)?;
                }
            }
            writer.write(&mut batch)?;
            Err(SQLError::Internal("failure after evaluated writes".into()))
        })
        .unwrap_err();
    assert!(error.to_string().contains("failure after evaluated writes"));
    // A subsequent successful publication must not expose any of the failed batches.
    spilled
        .transact(&control, |writer| {
            let mut batch = WriteBatch::new(&control);
            batch.push((row_key(65), Some(b"later".to_vec())));
            writer.write(&mut batch)
        })
        .unwrap();
    for view in [&previous, spilled.view()] {
        assert_eq!(
            view.get(&row_key(1), &control).unwrap().unwrap().value(),
            Some(b"original".as_slice())
        );
        assert!(view.get(&row_key(2), &control).unwrap().is_none());
        assert!(view.get(&row_key(64), &control).unwrap().is_none());
    }
    assert!(previous.get(&row_key(65), &control).unwrap().is_none());
    assert_eq!(
        spilled
            .view()
            .get(&row_key(65), &control)
            .unwrap()
            .unwrap()
            .value(),
        Some(b"later".as_slice())
    );
    drop(previous);
    drop(spilled);
    assert_eq!(control.memory().used(), 0);
}

#[test]
fn nested_publication_and_undo_restore_spilled_rows_and_cached_keys() {
    let (control, held) = pressured();
    let mut overlays = [CommandMutationOverlay::default()];
    stage_rows(&mut overlays[0], 1..=2_000, &control);
    assert!(spills(&overlays[0]));
    assert_eq!(find_a(&mut overlays, 1, &control), Some(1));
    let checkpoint = overlays[0].checkpoint();
    CommandMutationOverlay::published(
        &mut overlays,
        "items",
        1,
        Some((
            Arc::new(spilled_row(-1, 1)),
            DocumentMetadata::with_tuple_xmin(23),
        )),
        &control,
    )
    .unwrap();
    CommandMutationOverlay::published(&mut overlays, "items", 2, None, &control).unwrap();
    stage_rows(&mut overlays[0], 2_001..=4_000, &control);
    assert!(overlays[0]
        .table("items")
        .unwrap()
        .rows
        .memory
        .get(&1)
        .is_none());
    assert!(staged(&overlays[0], 1).published);
    assert_eq!(find_a(&mut overlays, -1, &control), Some(1));
    assert_eq!(find_a(&mut overlays, 1, &control), None);
    assert_eq!(find_a(&mut overlays, 2, &control), None);
    assert!(overlays[0]
        .was_published("items", 1, true, control.cancellation())
        .unwrap());
    overlays[0].restore(&checkpoint);
    assert_eq!(find_a(&mut overlays, 1, &control), Some(1));
    assert_eq!(find_a(&mut overlays, -1, &control), None);
    assert_eq!(find_a(&mut overlays, 2, &control), Some(2));
    assert!(!overlays[0]
        .was_published("items", 1, true, control.cancellation())
        .unwrap());
    assert_eq!(staged(&overlays[0], 1).metadata.tuple_xmin(), Some(17));
    drop(checkpoint);
    drop(overlays);
    assert_eq!(control.memory().used(), held.bytes());
}

/// An allowance that a held reservation keeps more than half used, so that staged rows spill once they hold a sixteenth of it.
fn pressured() -> (StorageReadControl, uqa_core::memory::MemoryReservation) {
    let control = StorageReadControl::with_limit(4 << 20);
    let held = control.memory().reserve((4 << 20) * 9 / 16).unwrap();
    (control, held)
}

/// A row whose `a` is `a`, whose `g` groups it with every tenth row, and whose payload makes it worth spilling.
fn spilled_row(a: i64, id: DocId) -> Document {
    BTreeMap::from([
        ("a".into(), Value::Int(a)),
        ("g".into(), Value::Int(i64::try_from(id % 10).unwrap())),
        (
            "z".into(),
            Value::Str(format!("row {id} {}", "x".repeat(200))),
        ),
    ])
}

fn spills(overlay: &CommandMutationOverlay) -> bool {
    overlay
        .table("items")
        .is_some_and(|table| table.rows.spilled.is_some())
}

fn find_a(
    overlays: &mut [CommandMutationOverlay],
    a: i64,
    control: &StorageReadControl,
) -> Option<DocId> {
    find(
        overlays,
        &["a"],
        &[Value::Int(a)],
        FieldPresence::Required,
        control,
    )
    .unwrap()
}

/// Stage rows `ids` with `a` equal to their identity, which moves the rows in memory into the spilled tier.
fn stage_rows(
    overlay: &mut CommandMutationOverlay,
    ids: std::ops::RangeInclusive<DocId>,
    control: &StorageReadControl,
) {
    for id in ids {
        stage(
            overlay,
            id,
            spilled_row(i64::try_from(id).unwrap(), id),
            control,
        );
    }
}

#[test]
fn spilled_rows_read_back_from_both_tiers_and_keep_their_keys_across_moves() {
    let (control, held) = pressured();
    let mut overlays = [CommandMutationOverlay::default()];
    stage_rows(&mut overlays[0], 1..=2_000, &control);
    assert!(spills(&overlays[0]));
    for id in [1, 777, 2_000] {
        assert_eq!(
            staged(&overlays[0], id).fields.get("a"),
            Some(&Value::Int(i64::try_from(id).unwrap()))
        );
    }
    // The first probe indexes the spilled rows as well as the rows in memory.
    assert_eq!(find_a(&mut overlays, 777, &control), Some(777));
    assert_eq!(find_a(&mut overlays, 2_001, &control), None);
    stage_rows(&mut overlays[0], 2_001..=4_000, &control);
    assert_eq!(find_a(&mut overlays, 3_333, &control), Some(3_333));
    // A row in memory shadows its spilled version and that version's key.
    stage(&mut overlays[0], 5, spilled_row(-5, 5), &control);
    overlays[0].stage("items", 6, None, &control).unwrap();
    assert_eq!(find_a(&mut overlays, 5, &control), None);
    assert_eq!(find_a(&mut overlays, -5, &control), Some(5));
    assert_eq!(find_a(&mut overlays, 6, &control), None);
    // Once the replacements spill too, their spilled keys replace the old ones.
    stage_rows(&mut overlays[0], 4_001..=6_000, &control);
    assert!(overlays[0]
        .table("items")
        .unwrap()
        .rows
        .memory
        .get(&5)
        .is_none());
    assert_eq!(find_a(&mut overlays, 5, &control), None);
    assert_eq!(find_a(&mut overlays, -5, &control), Some(5));
    assert_eq!(find_a(&mut overlays, 6, &control), None);
    assert!(matches!(
        CommandMutationOverlay::row(&overlays, "items", 6, &control).unwrap(),
        Some(None)
    ));
    // Restoring the original key restores its entry.
    stage(&mut overlays[0], 5, spilled_row(5, 5), &control);
    stage_rows(&mut overlays[0], 6_001..=8_000, &control);
    assert_eq!(find_a(&mut overlays, 5, &control), Some(5));
    assert_eq!(find_a(&mut overlays, -5, &control), None);
    drop(overlays);
    assert_eq!(control.memory().used(), held.bytes());
}

#[test]
fn shared_spilled_keys_count_their_rows_and_match_every_visible_one() {
    let (control, held) = pressured();
    let mut overlays = [CommandMutationOverlay::default()];
    stage_rows(&mut overlays[0], 1..=3_000, &control);
    assert!(spills(&overlays[0]));
    let group = |overlays: &mut [CommandMutationOverlay]| {
        let (ids, _memory) = CommandMutationOverlay::matches(
            overlays,
            "items",
            &["g".into()],
            &[Value::Int(3)],
            &control,
        )
        .unwrap()
        .into_parts();
        let mut ids = ids;
        ids.sort_unstable();
        ids
    };
    assert_eq!(group(&mut overlays).len(), 300);
    assert_eq!(
        find(
            &mut overlays,
            &["g"],
            &[Value::Int(3)],
            FieldPresence::Required,
            &control
        )
        .unwrap(),
        Some(3)
    );
    overlays[0].stage("items", 3, None, &control).unwrap();
    overlays[0].stage("items", 13, None, &control).unwrap();
    stage(&mut overlays[0], 23, spilled_row(23, 24), &control);
    assert_eq!(
        find(
            &mut overlays,
            &["g"],
            &[Value::Int(3)],
            FieldPresence::Required,
            &control
        )
        .unwrap(),
        Some(33)
    );
    stage_rows(&mut overlays[0], 3_001..=5_000, &control);
    let ids = group(&mut overlays);
    assert_eq!(ids.len(), 497);
    assert_eq!(ids[..2], [33, 43]);
    drop(overlays);
    assert_eq!(control.memory().used(), held.bytes());
}

#[test]
fn a_read_view_keeps_the_rows_staged_before_it_while_later_rows_spill() {
    let (control, held) = pressured();
    let mut overlays = [CommandMutationOverlay::default()];
    stage_rows(&mut overlays[0], 1..=2_000, &control);
    let view = CommandMutationOverlay::changes(
        &overlays,
        "items",
        crate::query::document_changes::DocumentChanges::default(),
        &control,
    )
    .unwrap();
    stage(&mut overlays[0], 10, spilled_row(-10, 10), &control);
    overlays[0].stage("items", 11, None, &control).unwrap();
    stage_rows(&mut overlays[0], 2_001..=4_000, &control);
    let seen = view.changes().collect::<Result<Vec<_>, _>>().unwrap();
    assert_eq!(seen.len(), 2_000);
    assert!(seen.iter().all(|(_, present)| *present));
    assert_eq!(view.get_field(10, "a").unwrap(), Some(Value::Int(10)));
    assert!(view.contains_doc_id(11).unwrap());
    let later = CommandMutationOverlay::changes(
        &overlays,
        "items",
        crate::query::document_changes::DocumentChanges::default(),
        &control,
    )
    .unwrap();
    assert_eq!(later.get_field(10, "a").unwrap(), Some(Value::Int(-10)));
    assert!(!later.contains_doc_id(11).unwrap());
    assert_eq!(later.len().unwrap(), 3_999);
    assert_eq!(later.next_doc_ids(Some(10), 2).unwrap(), [12, 13]);
    drop((view, later, overlays));
    assert_eq!(control.memory().used(), held.bytes());
}

#[test]
fn a_newer_command_masks_the_spilled_rows_of_an_older_one() {
    let (control, held) = pressured();
    let mut overlays = [
        CommandMutationOverlay::default(),
        CommandMutationOverlay::default(),
    ];
    stage_rows(&mut overlays[0], 1..=2_000, &control);
    assert!(spills(&overlays[0]));
    stage(&mut overlays[1], 7, spilled_row(-7, 7), &control);
    overlays[1].stage("items", 8, None, &control).unwrap();
    assert_eq!(find_a(&mut overlays, 7, &control), None);
    assert_eq!(find_a(&mut overlays, -7, &control), Some(7));
    assert_eq!(find_a(&mut overlays, 8, &control), None);
    assert_eq!(find_a(&mut overlays, 9, &control), Some(9));
    assert!(CommandMutationOverlay::stages(&overlays, "items", 1_999, &control).unwrap());
    assert!(!CommandMutationOverlay::stages(&overlays, "items", 2_001, &control).unwrap());
    let [older, newer] = &mut overlays;
    drop(std::mem::take(newer));
    assert_eq!(find_a(std::slice::from_mut(older), 7, &control), Some(7));
    drop(overlays);
    assert_eq!(control.memory().used(), held.bytes());
}

#[test]
fn large_spilled_rows_are_read_a_bounded_page_at_a_time() {
    let (control, held) = pressured();
    let mut overlays = [CommandMutationOverlay::default()];
    let large = |id: DocId| {
        BTreeMap::from([
            ("a".into(), Value::Int(i64::try_from(id).unwrap())),
            ("z".into(), Value::Str("y".repeat(200 * 1024))),
        ])
    };
    for id in 1..=24 {
        stage(&mut overlays[0], id, large(id), &control);
    }
    assert!(spills(&overlays[0]));
    let view = CommandMutationOverlay::changes(
        &overlays,
        "items",
        crate::query::document_changes::DocumentChanges::default(),
        &control,
    )
    .unwrap();
    let mut seen = 0;
    for row in view.into_rows() {
        let (id, row) = row.unwrap();
        assert_eq!(
            row.unwrap().fields().get("a"),
            Some(&Value::Int(i64::try_from(id).unwrap()))
        );
        seen += 1;
    }
    assert_eq!(seen, 24);
    assert_eq!(find_a(&mut overlays, 3, &control), Some(3));
    drop(overlays);
    assert_eq!(control.memory().used(), held.bytes());
}
