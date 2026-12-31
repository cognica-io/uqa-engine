//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;

#[test]
fn a_heap_rewrite_invalidates_the_sample_without_advancing_the_row_threshold() {
    let object = [7; 16];
    let mut state = StatisticsMaintenance::default();
    state.analyzed(object, 20000, 1, None).unwrap();
    state.record_changes(object, 0, None, 100).unwrap();
    let mut loaded: StatisticsMaintenance =
        serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
    assert!(loaded.invalidates_existing_statistics());
    assert_eq!(loaded.changes, 0);
    assert_eq!(loaded.dirty_since_ms, 0);
    assert!(!loaded.due(false, u64::MAX, 1));
    loaded.analyzed(object, 0, 1, None).unwrap();
    assert!(!loaded.invalidates_existing_statistics());
}

#[test]
fn captured_statistics_maintenance_keeps_all_inline_state_without_payload_allocation() {
    let source = StatisticsMaintenance {
        object_id: Some([7; 16]),
        generation: 8,
        changes: 9,
        covered_changes: 7,
        dirty_since_ms: 10,
        analyzed_rows: Some(11),
        statistics_format: 12,
        analyzed_at: Some(13),
        analysis_generation: Some(14),
        relation_rows: Some(15),
        relation_pages: Some(u32::MAX),
        heap_writes: 17,
        attribute_bytes: AttributeBytes::default(),
        sampled_writes: 16,
        tail_free: Some(125),
        visible_pages: Some(1),
        visible_at_changes: Some(u64::MAX),
    };
    let memory = uqa_core::memory::MemoryBudget::new(0);
    let cancellation = uqa_core::CancellationToken::new();
    let control = uqa_core::memory::ProductionControl::new(&memory, &cancellation, &cancellation);
    let allocation = allocation_counter::measure(|| {
        let captured = source
            .clone_with_control(&control)
            .unwrap()
            .into_budgeted()
            .unwrap();
        assert_eq!(&*captured, &source);
        assert_eq!(captured.reserved_bytes(), 0);
    });
    assert_eq!(allocation.bytes_max, 0);
    cancellation.cancel();
    assert!(matches!(
        source.clone_with_control(&control),
        Err(uqa_core::ValueRetentionError::Cancelled(_))
    ));
}

#[test]
fn automatic_refresh_requires_more_changes_than_the_analyze_threshold() {
    let mut state = StatisticsMaintenance::default();
    assert!(state.due(true, 0, 1));
    state.analyzed([1; 16], 20_000, 1, Some(1)).unwrap();
    assert_eq!(state.next_due_at(false, 100, 1), None);
    assert_eq!(state.next_due_at(true, 100, 1), Some(100));
    assert_eq!(state.next_due_at(false, 100, 2), Some(100));
    state.record_changes([1; 16], 1, None, 100).unwrap();
    for now in [100, 60_099, 60_100, u64::MAX] {
        assert!(!state.due(false, now, 1), "one change at {now}");
        assert_eq!(state.next_due_at(false, now, 1), None);
    }
    state.record_changes([1; 16], 2_049, None, 101).unwrap();
    assert!(!state.due(false, u64::MAX, 1));
    assert!(!state.defers(1, u64::MAX));
    state.record_changes([1; 16], 1, None, 102).unwrap();
    assert_eq!(state.next_due_at(false, 102, 1), Some(102));
}

#[test]
fn an_empty_sample_is_invalidated_by_its_first_row() {
    let mut state = StatisticsMaintenance::default();
    state.analyzed([1; 16], 0, 1, None).unwrap();
    assert!(!state.due(false, u64::MAX, 1));
    state.record_changes([1; 16], 1, None, 100).unwrap();
    assert!(state.due(false, 100, 1));
}

#[test]
fn worker_admission_tracks_the_first_change_and_threshold_crossing() {
    let mut state = StatisticsMaintenance::default();
    state.analyzed([1; 16], 1_000, 1, None).unwrap();
    assert!(!state.defers(1, 100));
    state.record_changes([1; 16], 1, None, 100).unwrap();
    assert!(state.defers(149, 200));
    assert!(!state.defers(150, 200));
    state.record_changes([1; 16], 149, None, 201).unwrap();
    assert!(!state.defers(1, u64::MAX));
    state.record_changes([1; 16], 1, None, 202).unwrap();
    assert!(state.defers(1, 203));
    assert!(state.due(false, 203, 1));
}

#[test]
fn an_analysis_covers_the_commits_up_to_its_sample() {
    let mut state = StatisticsMaintenance::default();
    assert!(!state.covers(Some(1)));
    state.analyzed([1; 16], 10, 1, Some(40)).unwrap();
    assert!(state.covers(Some(40)));
    assert!(state.covers(Some(7)));
    assert!(!state.covers(Some(41)));
    // A session that does not know where its commits lie, or an analysis that does not say where it sampled, covers nothing.
    assert!(!state.covers(None));
    let json = serde_json::to_string(&state).unwrap();
    assert!(json.contains(r#""analyzed_at":40"#));
    // Later changes leave the sample where it was.
    state.record_changes([1; 16], 3, Some(10), 100).unwrap();
    assert!(state.covers(Some(40)));
    state.analyzed([1; 16], 13, 1, None).unwrap();
    assert!(!state.covers(Some(40)));
    // A record without a sample is written as it always was, and one written by an earlier version reads as one.
    assert!(!serde_json::to_string(&state)
        .unwrap()
        .contains("analyzed_at"));
    let old: StatisticsMaintenance =
        serde_json::from_str(r#"{"generation":4,"changes":0,"analyzed_rows":120}"#).unwrap();
    assert!(!old.covers(Some(0)));

    // A merge keeps the sample of the transaction that analyzed, and otherwise the one already recorded.
    let before = StatisticsMaintenance {
        object_id: Some([1; 16]),
        analyzed_rows: Some(10),
        statistics_format: 1,
        ..StatisticsMaintenance::default()
    };
    let mut analysis = before.clone();
    analysis.analyzed([1; 16], 12, 1, Some(9)).unwrap();
    let mut written = before.clone();
    written.record_changes([1; 16], 2, Some(10), 100).unwrap();
    let merged = StatisticsMaintenance::merge(&before, &analysis, &written)
        .unwrap()
        .unwrap();
    assert!(merged.covers(Some(9)));
    let merged = StatisticsMaintenance::merge(&before, &written, &analysis)
        .unwrap()
        .unwrap();
    assert!(merged.covers(Some(9)));
}

#[test]
fn sampled_analysis_keeps_only_changes_after_its_captured_counter() {
    let mut before = StatisticsMaintenance::default();
    before.analyzed([1; 16], 10, 1, Some(4)).unwrap();
    before.record_changes([1; 16], 60, Some(10), 100).unwrap();
    let mut sampled = before.clone();
    sampled.analyzed([1; 16], 70, 1, Some(8)).unwrap();
    let mut current = before.clone();
    current.record_changes([1; 16], 7, Some(10), 200).unwrap();
    let merged = sampled
        .merge_sample(&before, &current, true, 300)
        .unwrap()
        .unwrap();
    assert_eq!(merged.changes, 7);
    assert_eq!(merged.analyzed_rows, Some(70));
    assert!(merged.covers(Some(8)));
    assert!(!merged.covers(Some(9)));
    assert!(merged.dirty());
    assert!(!merged.due(false, 300, 1));
    assert!(!merged.due(false, u64::MAX, 1));
    let restored: StatisticsMaintenance =
        serde_json::from_str(&serde_json::to_string(&merged).unwrap()).unwrap();
    assert_eq!(merged, restored);
}

#[test]
fn sampled_analysis_preserves_unrecorded_writes_without_erasing_known_counts() {
    let mut before = StatisticsMaintenance::default();
    before.record_changes([1; 16], 60, Some(10), 100).unwrap();
    let mut sampled = before.clone();
    sampled.analyzed([1; 16], 70, 1, Some(8)).unwrap();
    for changed in [false, true] {
        let merged = sampled
            .merge_sample(&before, &before, changed, 300)
            .unwrap()
            .unwrap();
        assert_eq!(merged.dirty(), changed);
        assert_eq!(merged.changes, u64::from(changed));
        assert_eq!(merged.dirty_since_ms, if changed { 300 } else { 0 });
    }
    let mut replacement = before.clone();
    replacement.analyzed([2; 16], 70, 1, Some(8)).unwrap();
    assert!(sampled
        .merge_sample(&before, &replacement, true, 300)
        .unwrap()
        .is_none());
}

#[test]
fn identical_analysis_results_still_replace_the_publication_identity() {
    let mut before = StatisticsMaintenance::default();
    before.analyzed([1; 16], 10, 1, None).unwrap();
    let mut written = before.clone();
    written.record_changes([1; 16], 1, Some(10), 100).unwrap();
    assert!(written.same_analysis(&before));
    let mut analyzed = before.clone();
    analyzed.analyzed([1; 16], 10, 1, None).unwrap();
    assert!(!analyzed.same_analysis(&before));
    for (after, current) in [(&written, &analyzed), (&analyzed, &written)] {
        let merged = StatisticsMaintenance::merge(&before, after, current)
            .unwrap()
            .unwrap();
        assert!(merged.same_analysis(&analyzed));
        assert!(!merged.same_analysis(&before));
    }
}

#[test]
fn legacy_statistics_are_refreshed_without_waiting_for_another_write() {
    let old: StatisticsMaintenance =
        serde_json::from_str(r#"{"generation":4,"changes":0,"analyzed_rows":120}"#).unwrap();
    assert!(old.due(false, 0, 1));
}

#[test]
fn merged_changes_reject_overflow_and_incompatible_object_replacements() {
    let before = StatisticsMaintenance {
        object_id: Some([1; 16]),
        ..StatisticsMaintenance::default()
    };
    let mut after = before.clone();
    after.record_changes([1; 16], 1, Some(0), 100).unwrap();
    for field in ["changes", "generation"] {
        let mut current = before.clone();
        if field == "changes" {
            current.changes = u64::MAX;
        } else {
            current.generation = u64::MAX;
        }
        assert!(StatisticsMaintenance::merge(&before, &after, &current).is_err());
    }
    let mut replacement = before.clone();
    replacement.object_id = Some([2; 16]);
    assert!(StatisticsMaintenance::merge(&before, &after, &replacement)
        .unwrap()
        .is_none());
    assert!(StatisticsMaintenance::merge(&before, &replacement, &before)
        .unwrap()
        .is_none());
}

#[test]
fn sampled_publication_survives_rebasing_over_the_writers_it_already_observed() {
    let id = [3; 16];
    for initial in [false, true] {
        let mut before = StatisticsMaintenance::default();
        if initial {
            before.analyzed(id, 1, 1, Some(1)).unwrap();
        }
        before.record_changes(id, 60, None, 100).unwrap();
        let mut sample = before.clone();
        sample.analyzed(id, 61, 1, Some(2)).unwrap();
        let mut writer = before.clone();
        for writes in 1..=3 {
            writer.record_changes(id, 1, None, 200).unwrap();
            let published = sample
                .merge_sample(&before, &writer, true, 300)
                .unwrap()
                .unwrap();
            assert_eq!(published.changes, writes);
            // The automatic worker saves its evaluated publication in a
            // transaction whose baseline already contains the writer.
            let commit = StatisticsMaintenance::merge(&writer, &published, &writer)
                .unwrap()
                .unwrap();
            assert_eq!(commit, published);
            let mut later = writer.clone();
            later.record_changes(id, 2, None, 400).unwrap();
            let commit = StatisticsMaintenance::merge(&writer, &published, &later)
                .unwrap()
                .unwrap();
            assert_eq!(commit.changes, writes + 2);
            assert!(commit.same_analysis(&sample));
            assert_eq!(commit.covered_changes, 60);
        }
    }
}

#[test]
fn a_legacy_sample_acquiring_a_writer_marker_does_not_replace_a_new_analysis() {
    let id = [3; 16];
    let mut legacy: StatisticsMaintenance = serde_json::from_str(
        r#"{"generation":4,"changes":0,"analyzed_rows":12,"statistics_format":1}"#,
    )
    .unwrap();
    legacy.record_relation_size(id, 12, 1);
    let mut writer = legacy.clone();
    writer.record_changes(id, 0, None, 100).unwrap();
    assert!(writer.invalidates_existing_statistics());
    assert!(writer.same_analysis(&legacy));
    let mut newer = legacy.clone();
    newer.analyzed(id, 24, 1, Some(3)).unwrap();
    let merged = StatisticsMaintenance::merge(&legacy, &writer, &newer)
        .unwrap()
        .unwrap();
    assert!(merged.same_analysis(&newer));
    assert!(merged.invalidates_existing_statistics());
}

#[test]
fn independent_analyses_consume_the_common_pending_changes_once() {
    let id = [5; 16];
    let mut before = StatisticsMaintenance::default();
    before.record_changes(id, 2, None, 100).unwrap();
    before.analyzed(id, 2, 1, Some(1)).unwrap();
    before.record_relation_size(id, 2, 1);
    before.record_changes(id, 1, None, 200).unwrap();
    let mut prepared = before.clone();
    prepared.analyzed(id, 3, 1, Some(2)).unwrap();
    let refreshed = prepared.clone();
    let result = StatisticsMaintenance::merge(&before, &prepared, &refreshed)
        .unwrap()
        .unwrap();
    assert_eq!(result.changes, 0);
    assert_eq!(result.covered_changes, 3);
    assert!(!result.invalidates_existing_statistics());
    assert!(!result.same_analysis(&refreshed));

    // The private sample contains its own changes and no concurrent ones,
    // even when the other session has refreshed more than once.
    prepared.record_changes(id, 4, None, 300).unwrap();
    prepared.analyzed(id, 2, 1, None).unwrap();
    prepared.record_relation_size(id, 2, 1);
    prepared.record_changes(id, 3, None, 400).unwrap();
    let mut current = refreshed;
    current.record_changes(id, 5, None, 500).unwrap();
    current.analyzed(id, 8, 1, Some(3)).unwrap();
    current.record_relation_size(id, 8, 2);
    current.record_changes(id, 7, None, 600).unwrap();
    let merged = StatisticsMaintenance::merge(&before, &prepared, &current)
        .unwrap()
        .unwrap();
    assert_eq!(merged.changes, 3 + 5 + 7);
    assert_eq!(merged.covered_changes, 3 + 4);
    assert_eq!(merged.dirty_since_ms, 400);
    assert_eq!(merged.analyzed_rows, Some(2));
    assert_eq!(merged.analyzed_at, None);
    assert_eq!(merged.relation_rows(), Some(2));
    assert_eq!(merged.relation_pages(), Some(1));
    assert!(merged.invalidates_existing_statistics());
    let opposite = StatisticsMaintenance::merge(&before, &current, &prepared)
        .unwrap()
        .unwrap();
    assert_eq!(opposite.changes, 4 + 3 + 7);
    assert_eq!(opposite.total_changes(), merged.total_changes());
    assert_eq!(opposite.analyzed_at, Some(3));
}

#[test]
fn a_writer_rebases_over_an_independent_collection_without_reopening_covered_changes() {
    let id = [5; 16];
    let mut before = StatisticsMaintenance::default();
    before.record_changes(id, 12, None, 100).unwrap();
    let mut current = before.clone();
    current.record_changes(id, 4, None, 200).unwrap();
    current.analyzed(id, 16, 1, Some(4)).unwrap();
    let mut after = before.clone();
    after.record_changes(id, 7, None, 300).unwrap();
    let merged = StatisticsMaintenance::merge(&before, &after, &current)
        .unwrap()
        .unwrap();
    assert_eq!(merged.changes, 7);
    assert_eq!(merged.covered_changes, 16);
    assert!(merged.same_analysis(&current));
    assert!(merged.dirty());
}

#[test]
fn overflowing_statistics_coverage_leaves_the_previous_sample_intact() {
    let id = [5; 16];
    let mut state = StatisticsMaintenance::default();
    state.record_changes(id, u64::MAX, None, 100).unwrap();
    state.analyzed(id, 42, 1, None).unwrap();
    state.record_changes(id, 1, None, 200).unwrap();
    let previous = state.clone();
    assert!(state.analyzed(id, 43, 1, None).is_err());
    assert_eq!(state, previous);
}

#[test]
fn concurrent_statistics_merge_keeps_pages_and_rows_of_the_same_sample() {
    let mut baseline = StatisticsMaintenance::default();
    let id = [5; 16];
    baseline.record_relation_size(id, 90, 6);
    let mut current = baseline.clone();
    current.record_relation_size(id, 120, 8);
    let mut rewritten = baseline.clone();
    rewritten.record_relation_size(id, 90, 1);
    let population = |after| {
        let merged = StatisticsMaintenance::merge(&baseline, after, &current)
            .unwrap()
            .unwrap();
        (merged.relation_rows(), merged.relation_pages())
    };
    assert_eq!(population(&baseline), (Some(120), Some(8)));
    assert_eq!(population(&rewritten), (Some(90), Some(1)));
}

#[test]
fn vacuum_visibility_follows_the_sample_and_not_the_analysis_counter_reset() {
    let id = [81; 16];
    let mut state = StatisticsMaintenance::default();
    state.record_changes(id, 17, None, 1).unwrap();
    state.record_vacuum(id, 17, 3, 2);
    let before = state.clone();
    state.analyzed(id, 17, 1, None).unwrap();
    state.record_relation_size(id, 17, 3);
    assert_eq!(state.visible_pages(), 2);
    let mut writes = before.clone();
    writes.record_changes(id, 1, None, 2).unwrap();
    for (local, committed) in [(&state, &writes), (&writes, &state)] {
        let mut merged = StatisticsMaintenance::merge(&before, local, committed)
            .unwrap()
            .unwrap();
        assert_eq!(merged.visible_pages(), 2);
        merged.analyzed(id, 17, 1, None).unwrap();
        merged.record_relation_size(id, 17, 3);
        assert_eq!(merged.visible_pages(), 0);
        merged.record_vacuum(id, 17, 3, 3);
        merged.record_relation_size(id, 17, 3);
        assert_eq!(merged.visible_pages(), 3);
        merged.record_relation_rows(id, 0);
        assert_eq!(merged.visible_pages(), 0);
    }
}

#[test]
fn rebase_preserves_writes_after_a_heap_sample() {
    let id = [3; 16];
    let mut before = StatisticsMaintenance::default();
    before.record_heap_writes(8).unwrap();
    before.record_heap_sample(id, 8, 1, 200, None);
    let mut writer = before.clone();
    writer.record_changes(id, 4, Some(8), 1).unwrap();
    writer.record_heap_writes(3).unwrap();
    let mut analysis = before.clone();
    analysis.analyzed(id, 8, 1, None).unwrap();
    analysis.record_heap_sample(id, 8, 2, 490, None);
    for (a, b) in [(&writer, &analysis), (&analysis, &writer)] {
        let mut merged = StatisticsMaintenance::merge(&before, a, b)
            .unwrap()
            .unwrap();
        assert_eq!(merged.heap_growth(), Some((2, 490, 3)));
        merged.record_heap_sample(id, 9, 3, 23, None);
        assert_eq!(merged.heap_growth(), Some((3, 23, 0)));
        assert!(merged.record_heap_writes(u64::MAX).is_err());
        assert_eq!(merged.heap_growth(), Some((3, 23, 0)));
        merged.replace_heap(id);
        assert_eq!(merged.heap_growth(), None);
        assert_eq!(merged.relation_rows(), None);
        assert_eq!(merged.relation_pages(), None);
        assert_eq!(merged.visible_pages(), 0);
    }
}

#[test]
fn a_vacuum_can_publish_different_visibility_at_the_same_population() {
    let id = [82; 16];
    let mut before = StatisticsMaintenance::default();
    before.record_relation_size(id, 6, 2);
    let mut after = before.clone();
    after.record_vacuum(id, 6, 2, 1);
    let merged = StatisticsMaintenance::merge(&before, &after, &before)
        .unwrap()
        .unwrap();
    assert_eq!(merged, after);
}

#[test]
fn concurrent_versions_add_only_their_own_heap_attributes() {
    let mut base = StatisticsMaintenance::default();
    let id = [17; 16];
    base.record_changes(id, 1, None, 1).unwrap();
    base.record_version(&[(1, 4), (3, 12)]).unwrap();
    let mut left = base.clone();
    let mut right = base.clone();
    left.record_changes(id, 1, None, 2).unwrap();
    left.record_version(&[(1, 6), (3, 18)]).unwrap();
    right.record_changes(id, 1, None, 3).unwrap();
    right.record_version(&[(1, 5), (3, 3)]).unwrap();
    for (a, b) in [(&left, &right), (&right, &left)] {
        let mut merged = StatisticsMaintenance::merge(&base, a, b).unwrap().unwrap();
        assert_eq!(merged.heap_writes(), 3);
        assert_eq!(merged.attribute_bytes().values(), &[15, 0, 33]);
        assert_eq!(
            merged.attribute_bytes().average(3, merged.heap_writes()),
            Some(11)
        );
        assert_eq!(
            merged.attribute_bytes().average(2, merged.heap_writes()),
            None
        );
        merged.replace_heap(id);
        assert_eq!(merged.heap_writes(), 0);
        assert!(merged.attribute_bytes().values().is_empty());
    }
    assert_eq!(base.attribute_bytes().values(), &[4, 0, 12]);
}

#[test]
fn capture_admits_shared_width_counters_before_publication() {
    use uqa_core::memory::{MemoryBudget, ProductionControl};
    let token = uqa_core::CancellationToken::new();
    let mut state = StatisticsMaintenance::default();
    state.record_version(&[(2, 44)]).unwrap();
    let needed = state.attribute_bytes().retained_bytes();
    let small = MemoryBudget::new(needed - 1);
    let refused = ProductionControl::new(&small, &token, &token);
    assert!(state.clone_with_control(&refused).is_err());
    assert_eq!(small.used(), 0);
    let memory = MemoryBudget::new(needed);
    let control = ProductionControl::new(&memory, &token, &token);
    let captured = state.clone_with_control(&control).unwrap();
    assert_eq!(captured.reserved_bytes(), needed);
    assert!(captured.reserved_bytes() >= 2 * size_of::<u64>());
    state.record_version(&[(2, 18)]).unwrap();
    assert_eq!(captured.attribute_bytes().values(), &[0, 44]);
    drop(captured);
    assert_eq!(memory.used(), 0);
}
